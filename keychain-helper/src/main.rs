//! bento-keychain-helper: reads and writes Bento's one keychain item for Bento.
//!
//! Why it exists: Bento is signed with a self-made certificate (no Apple Team ID), so macOS
//! files every program that may read a keychain item under its cdhash, which changes with each
//! Bento update; each update then asked for the login keychain password again. This helper is
//! built and signed once and shipped byte for byte in every Bento, so its cdhash never changes:
//! after one 「始终允许」 for it, updates of Bento no longer ask.
//!
//! What it does, and nothing else:
//! - only the generic password item service "Bento SSH", account "bento-ssh-vault";
//! - only for the process that started it, and only when that process is a signed Bento
//!   (`identifier "com.apphub.app"` signed by the pinned certificate), checked by audit token
//!   over the socket Bento gives as stdin/stdout;
//! - requests in protocol 1 (protocol.rs), payloads up to 1 MiB, never logged;
//! - exits when Bento closes the socket, after 30 s without a request, or after 10 minutes.

#[allow(dead_code)] // Bento uses the client half of it.
mod protocol;

fn main() {
    #[cfg(target_os = "macos")]
    std::process::exit(helper::run());
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("bento-keychain-helper only runs on macOS");
        std::process::exit(69);
    }
}

#[cfg(target_os = "macos")]
mod helper {
    use crate::protocol::{self, Op, Request, Response, Status};
    use core_foundation::base::TCFType;
    use core_foundation::data::CFData;
    use security_framework::os::macos::code_signing::{Flags, GuestAttributes, SecCode, SecRequirement};
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};
    use std::fs::File;
    use std::mem::ManuallyDrop;
    use std::os::fd::FromRawFd;

    const SERVICE: &str = "Bento SSH";
    const ACCOUNT: &str = "bento-ssh-vault";
    /// Bento's designated requirement, minus its cdhash (which changes with every Bento build).
    /// The hash is the SHA-1 of the "Kohlarnhin Code Signing" certificate.
    const CALLER: &str = "identifier \"com.apphub.app\" and certificate leaf = H\"0B678E3DB041076E7D182BB2D53C387F0D6542DB\"";
    const NOT_FOUND: i32 = -25300; // errSecItemNotFound
    const IDLE_MS: libc::c_int = 30_000;
    const LIFETIME_SECONDS: libc::c_uint = 600;

    pub fn run() -> i32 {
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        if args.len() == 1 && args[0] == "--version" {
            println!("bento-keychain-helper {} (protocol {})", env!("CARGO_PKG_VERSION"), protocol::VERSION);
            return 0;
        }
        if !args.is_empty() {
            eprintln!("bento-keychain-helper is started by Bento; it takes no arguments");
            return 64;
        }
        // SAFETY: plain libc calls with valid arguments. No core files (they could hold secrets),
        // and SIGALRM's default action ends the process if anything hangs.
        unsafe {
            let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::setrlimit(libc::RLIMIT_CORE, &none);
            libc::alarm(LIFETIME_SECONDS);
        }
        // SAFETY: fds 0 and 1 are ours for the whole run; ManuallyDrop never closes them.
        let mut input = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
        let mut output = ManuallyDrop::new(unsafe { File::from_raw_fd(1) });

        if let Err(reason) = verify_caller() {
            eprintln!("bento-keychain-helper: refused: {reason}");
            let _ = protocol::write_response(&mut *output, &Response::bare(Status::CallerRejected));
            return 3;
        }
        loop {
            if !readable(0, IDLE_MS) {
                return 0;
            }
            let request = match protocol::read_request(&mut *input) {
                Ok(Some(request)) => request,
                Ok(None) => return 0,
                Err(_) => {
                    let _ = protocol::write_response(&mut *output, &Response::bare(Status::BadRequest));
                    return 4;
                }
            };
            let response = handle(request);
            if protocol::write_response(&mut *output, &response).is_err() {
                return 5;
            }
        }
    }

    fn handle(request: Request) -> Response {
        let result = match request.op {
            Op::Version => return Response::ok(protocol::HELLO.to_vec()),
            Op::Read => get_generic_password(SERVICE, ACCOUNT),
            Op::Write => set_generic_password(SERVICE, ACCOUNT, &request.payload).map(|()| Vec::new()),
            Op::Delete => delete_generic_password(SERVICE, ACCOUNT).map(|()| Vec::new()),
        };
        match result {
            Ok(data) => Response::ok(data),
            Err(err) if err.code() == NOT_FOUND => Response::bare(Status::NotFound),
            Err(err) => Response::keychain(err.code()),
        }
    }

    /// Whether fd has data (or EOF) within `timeout_ms`.
    fn readable(fd: libc::c_int, timeout_ms: libc::c_int) -> bool {
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        loop {
            // SAFETY: one valid pollfd.
            let ready = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
            if ready >= 0 {
                return ready > 0;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return false;
            }
        }
    }

    /// The peer of stdin must be the parent process, and the parent must be a signed Bento.
    fn verify_caller() -> Result<(), String> {
        // SAFETY: getppid has no preconditions.
        let parent = unsafe { libc::getppid() };
        if parent <= 1 {
            return Err("no parent process".into());
        }
        let mut attributes = GuestAttributes::new();
        let mut token = [0u32; 8]; // audit_token_t
        let mut length = std::mem::size_of_val(&token) as libc::socklen_t;
        // SAFETY: token is a writable buffer of `length` bytes.
        let status = unsafe {
            libc::getsockopt(0, libc::SOL_LOCAL, libc::LOCAL_PEERTOKEN, token.as_mut_ptr().cast(), &mut length)
        };
        let _token_data; // keeps the CFData alive while the attributes refer to it
        if status == 0 && length as usize == std::mem::size_of_val(&token) {
            // The audit token names the exact process (pid and pid version) at the other end.
            if token[5] as libc::pid_t != parent {
                return Err("the socket's peer is not the parent process".into());
            }
            let bytes: Vec<u8> = token.iter().flat_map(|word| word.to_ne_bytes()).collect();
            let data = CFData::from_buffer(&bytes);
            attributes.set_audit_token(data.as_concrete_TypeRef());
            _token_data = data;
        } else {
            let error = std::io::Error::last_os_error().raw_os_error();
            if error != Some(libc::ENOPROTOOPT) && error != Some(libc::EOPNOTSUPP) {
                return Err("stdin is not a socket from Bento".into());
            }
            // A macOS without LOCAL_PEERTOKEN: the parent's pid (it is still our parent here).
            attributes.set_pid(parent);
        }
        let code = SecCode::copy_guest_with_attribues(None, &attributes, Flags::NONE)
            .map_err(|err| format!("no code for the caller: {err}"))?;
        let requirement: SecRequirement = CALLER.parse().map_err(|err| format!("requirement: {err}"))?;
        code.check_validity(Flags::NONE, &requirement).map_err(|err| format!("caller is not Bento: {err}"))?;
        // SAFETY: getppid has no preconditions.
        if unsafe { libc::getppid() } != parent {
            return Err("the parent process went away".into());
        }
        Ok(())
    }
}
