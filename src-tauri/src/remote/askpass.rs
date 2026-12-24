//! Lets the system `ssh` in a Bento terminal use a password saved in the keychain.
//!
//! When a host has a saved password (or key passphrase), its terminal starts ssh with
//! `SSH_ASKPASS` pointing at Bento's own executable and `SSH_ASKPASS_REQUIRE=force`. ssh then
//! runs `Bento <prompt>` for every question it would have asked on the terminal; `main` sees
//! the marker variable and calls [`run`] before anything else starts.
//!
//! The helper answers the host's own password prompt (or its key's passphrase prompt) once
//! with the saved secret. It never opens the keychain itself: it asks the running Bento over a
//! private Unix socket ([`channel`]), and Bento answers from its in-memory vault. So the keychain
//! is read once per run, by Bento's main process through its keychain helper (keychain_helper.rs),
//! which is what macOS's 「始终允许」 applies to, and a terminal never causes a prompt of its own. Everything else, and a second attempt after a wrong saved password, is
//! asked on the terminal itself (/dev/tty), so retries behave as they did without the helper.
//!
//! A host key question ("Are you sure you want to continue connecting?") is never answered here:
//! the helper prints it on the terminal and declines, ssh fails with "Host key verification
//! failed", and Bento shows the fingerprint above the terminal to be checked and trusted there
//! (see host_key.rs).

use std::path::{Path, PathBuf};

pub const ENV_HOST: &str = "BENTO_ASKPASS_HOST";
pub const ENV_ADDRESS: &str = "BENTO_ASKPASS_ADDRESS";
pub const ENV_KEY: &str = "BENTO_ASKPASS_KEY";
/// The socket of the running Bento that hands out saved secrets.
pub const ENV_SOCKET: &str = "BENTO_ASKPASS_SOCKET";
/// A random token naming this terminal's host; it is worth one password and one passphrase.
pub const ENV_TOKEN: &str = "BENTO_ASKPASS_TOKEN";

#[derive(Debug, PartialEq, Eq)]
pub enum Question {
    /// The host's password prompt: answer from the keychain the first time.
    Password,
    /// The passphrase prompt of the host's own key file.
    Passphrase,
    /// ssh only wants a yes/no (`SSH_ASKPASS_PROMPT=confirm`).
    Confirm,
    /// Whether to trust a host key: never answered by the helper.
    HostKey,
    /// A notice to show, no answer expected (`SSH_ASKPASS_PROMPT=none`).
    Notice,
    /// Anything else: ask on the terminal, echoing what is typed when it is not a secret.
    Ask { echo: bool },
}

/// Decides what kind of question ssh is asking.
pub fn classify(prompt: &str, mode: Option<&str>, address: &str, key: Option<&str>) -> Question {
    if is_host_key_question(prompt) {
        return Question::HostKey;
    }
    match mode {
        Some("none") => return Question::Notice,
        Some("confirm") => return Question::Confirm,
        _ => {}
    }
    let lower = prompt.to_lowercase();
    if lower.contains("passphrase") {
        match key.filter(|key| !key.is_empty()) {
            Some(key) if prompt.contains(key) => return Question::Passphrase,
            // A host without a key file of its own (keys from ~/.ssh/config or ssh's defaults):
            // whichever key ssh asks about is the one this host uses.
            None if prompt_key(prompt).is_some() => return Question::Passphrase,
            _ => {}
        }
        return Question::Ask { echo: false };
    }
    let trimmed = lower.trim_end();
    if trimmed.ends_with("password:") {
        // "user@host's password:" / "(user@host) Password:" name the host; a bare
        // "Password:" from keyboard-interactive does not. A prompt naming another host (a
        // jump host reached with ProxyJump) never gets this host's password.
        let names_this_host = !address.is_empty() && prompt.contains(&format!("@{address}"));
        if names_this_host || !prompt.contains('@') {
            return Question::Password;
        }
        return Question::Ask { echo: false };
    }
    let echo = lower.contains("yes/no") || lower.contains("(yes") || lower.contains("fingerprint])");
    Question::Ask { echo }
}

/// The key file named by ssh's passphrase prompt (`Enter passphrase for key '/path':`).
pub fn prompt_key(prompt: &str) -> Option<&str> {
    let start = prompt.find('\'')? + 1;
    let end = start + prompt[start..].rfind('\'')?;
    Some(&prompt[start..end]).filter(|path| !path.is_empty())
}

/// ssh's questions about trusting a host key (new, changed or updated keys).
pub fn is_host_key_question(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    lower.contains("authenticity of host")
        || lower.contains("continue connecting")
        || lower.contains("key fingerprint is")
        || (lower.contains("host key") && (lower.contains("yes/no") || lower.contains("accept")))
}

/// Shown after a typed key passphrase was checked and saved.
pub const REMEMBERED_NOTICE: &str = "Bento：私钥密码短语已验证并保存到钥匙串，下次连接会自动填写。";

/// Shown under a declined host key question.
pub const HOST_KEY_NOTICE: &str = "Bento：主机指纹请在终端上方的提示条中核对，这里不会自动回答。";

/// The environment that makes a terminal's ssh use the helper, when the host may have a saved
/// secret: `channel` is Bento's socket and this terminal's token. `key` is the expanded key path
/// for key authentication.
pub fn environment(host_id: &str, address: &str, key: Option<&str>, channel: Option<(&Path, String)>) -> Vec<(String, String)> {
    let Some((socket, token)) = channel else { return Vec::new() };
    let Ok(exe) = std::env::current_exe() else { return Vec::new() };
    let mut env = vec![
        ("SSH_ASKPASS".to_string(), exe.to_string_lossy().into_owned()),
        ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
        (ENV_HOST.to_string(), host_id.to_string()),
        (ENV_ADDRESS.to_string(), address.to_string()),
        (ENV_SOCKET.to_string(), socket.to_string_lossy().into_owned()),
        (ENV_TOKEN.to_string(), token),
    ];
    if let Some(key) = key {
        env.push((ENV_KEY.to_string(), key.to_string()));
    }
    env
}

/// The kind name a question uses on the socket.
pub fn kind(question: &Question) -> Option<&'static str> {
    match question {
        Question::Password => Some("password"),
        Question::Passphrase => Some("passphrase"),
        _ => None,
    }
}

/// The helper side: asks the Bento named by the environment for the saved secret.
pub fn fetch_from_env(question: &Question) -> Option<String> {
    let socket = std::env::var_os(ENV_SOCKET)?;
    let token = std::env::var(ENV_TOKEN).ok()?;
    channel::fetch(Path::new(&socket), &token, kind(question)?)
}

/// A private Unix socket in the main Bento process that answers askpass helpers.
#[cfg(unix)]
pub mod channel {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Looks up a host's saved secret: `(host id, "password" | "passphrase")`.
    pub type Lookup = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;
    /// Keeps a key passphrase typed on a host's terminal: `(host id, key file named by ssh's
    /// prompt, passphrase)`, true when it unlocked the host's key and was saved.
    pub type Remember = Arc<dyn Fn(&str, Option<&str>, &str) -> bool + Send + Sync>;

    struct Grant {
        host: String,
        used: Vec<String>,
        order: u64,
    }

    const MAX_GRANTS: usize = 512;

    pub struct Server {
        path: PathBuf,
        grants: Arc<Mutex<HashMap<String, Grant>>>,
        counter: Mutex<u64>,
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// 32 random bytes as hex.
    fn random_token() -> std::io::Result<String> {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    /// The directory for the socket: created 0700, and refused unless it is ours and private.
    fn private_dir(dir: &Path) -> std::io::Result<()> {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(dir);
        let meta = std::fs::symlink_metadata(dir)?;
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(std::io::Error::other("askpass 目录不安全"));
        }
        Ok(())
    }

    /// True when the peer runs as this user (where the platform can tell).
    fn same_user(stream: &UnixStream) -> bool {
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        {
            use std::os::unix::io::AsRawFd;
            let (mut uid, mut gid) = (0, 0);
            // SAFETY: valid descriptor and out pointers.
            let ok = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
            ok && uid == unsafe { libc::getuid() }
        }
        #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
        {
            // The socket sits in a 0700 directory, so only this user can connect anyway.
            let _ = stream;
            true
        }
    }

    impl Server {
        /// Listens on `<dir>/<pid>.sock` and answers each helper on its own thread, since a
        /// lookup may wait for the person to answer a keychain prompt.
        pub fn start(dir: &Path, lookup: Lookup, remember: Remember) -> std::io::Result<Server> {
            private_dir(dir)?;
            let path = dir.join(format!("{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            let grants: Arc<Mutex<HashMap<String, Grant>>> = Arc::default();
            let served = grants.clone();
            std::thread::Builder::new().name("bento-askpass".into()).spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (grants, lookup, remember) = (served.clone(), lookup.clone(), remember.clone());
                    let _ = std::thread::Builder::new().name("bento-askpass-answer".into())
                        .spawn(move || answer(stream, &grants, &lookup, &remember));
                }
            })?;
            Ok(Server { path, grants, counter: Mutex::new(0) })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        /// A new token for a terminal of `host`.
        pub fn grant(&self, host: &str) -> std::io::Result<String> {
            let token = random_token()?;
            let order = { let mut counter = lock(&self.counter); *counter += 1; *counter };
            let mut grants = lock(&self.grants);
            if grants.len() >= MAX_GRANTS {
                if let Some(oldest) = grants.iter().min_by_key(|(_, grant)| grant.order).map(|(token, _)| token.clone()) {
                    grants.remove(&oldest);
                }
            }
            grants.insert(token.clone(), Grant { host: host.to_string(), used: Vec::new(), order });
            Ok(token)
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn answer(stream: UnixStream, grants: &Mutex<HashMap<String, Grant>>, lookup: &Lookup, remember: &Remember) {
        if !same_user(&stream) {
            return;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut line = String::new();
        if BufReader::new((&stream).take(4096)).read_line(&mut line).is_err() {
            return;
        }
        let line = line.strip_suffix('\n').unwrap_or(&line);
        let mut parts = line.splitn(4, ' ');
        let (token, kind) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if kind == REMEMBER_PASSPHRASE {
            // A passphrase typed on the terminal: kept only if it unlocks the host's key (checked
            // by `remember`), and at most once per token. A wrong one typed first does not use
            // the token up, so the right one typed after it is still kept.
            let key = parts.next().filter(|key| *key != "-").and_then(unhex);
            let secret = parts.next().unwrap_or("");
            let host = lock(grants).get(token)
                .filter(|grant| !secret.is_empty() && !grant.used.iter().any(|used| used == REMEMBER_PASSPHRASE))
                .map(|grant| grant.host.clone());
            let saved = host.is_some_and(|host| remember(&host, key.as_deref(), secret));
            if saved {
                if let Some(grant) = lock(grants).get_mut(token) {
                    grant.used.push(REMEMBER_PASSPHRASE.to_string());
                }
            }
            let mut stream = stream;
            let _ = stream.write_all(if saved { b"+\n" } else { b"-\n" });
            return;
        }
        // Each token is worth one password and one passphrase answer.
        let host = if matches!(kind, "password" | "passphrase") {
            let mut grants = lock(grants);
            grants.get_mut(token).filter(|grant| !grant.used.iter().any(|used| used == kind)).map(|grant| {
                grant.used.push(kind.to_string());
                grant.host.clone()
            })
        } else {
            None
        };
        let secret = host.and_then(|host| lookup(&host, kind));
        let reply = match secret {
            Some(secret) => format!("+{secret}\n"),
            None => "-\n".to_string(),
        };
        let mut stream = stream;
        let _ = stream.write_all(reply.as_bytes());
    }

    /// The request that hands Bento a passphrase typed on the terminal.
    pub const REMEMBER_PASSPHRASE: &str = "remember-passphrase";

    /// The helper side: gives Bento the passphrase typed on the terminal to keep; true when saved.
    fn hex(text: &str) -> String {
        text.bytes().map(|byte| format!("{byte:02x}")).collect()
    }

    fn unhex(text: &str) -> Option<String> {
        if text.len() % 2 != 0 {
            return None;
        }
        let bytes = (0..text.len()).step_by(2).map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
        String::from_utf8(bytes).ok()
    }

    pub fn remember(socket: &Path, token: &str, key: Option<&str>, secret: &str) -> bool {
        if secret.is_empty() || secret.contains('\n') {
            return false;
        }
        let Ok(mut stream) = UnixStream::connect(socket) else { return false };
        // Saving may wait on a keychain prompt.
        if stream.set_read_timeout(Some(Duration::from_secs(120))).is_err() {
            return false;
        }
        let key = key.filter(|key| !key.is_empty()).map(hex).unwrap_or_else(|| "-".to_string());
        if stream.write_all(format!("{token} {REMEMBER_PASSPHRASE} {key} {secret}\n").as_bytes()).is_err() {
            return false;
        }
        let mut reply = String::new();
        stream.read_to_string(&mut reply).is_ok() && reply.starts_with('+')
    }

    /// The helper side: one request, one answer. Waits up to five minutes, since Bento may be
    /// showing a keychain prompt.
    pub fn fetch(socket: &Path, token: &str, kind: &str) -> Option<String> {
        let mut stream = UnixStream::connect(socket).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(300))).ok()?;
        stream.write_all(format!("{token} {kind}\n").as_bytes()).ok()?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply).ok()?;
        let secret = reply.strip_prefix('+')?;
        Some(secret.strip_suffix('\n').unwrap_or(secret).to_string()).filter(|secret| !secret.is_empty())
    }
}

#[cfg(not(unix))]
pub mod channel {
    use std::path::Path;
    pub fn fetch(_socket: &Path, _token: &str, _kind: &str) -> Option<String> { None }
    pub fn remember(_socket: &Path, _token: &str, _key: Option<&str>, _secret: &str) -> bool { false }
}

/// The helper side: keeps a passphrase the person typed for the host's own key, so the next
/// connection does not ask again. Bento checks it against the key file before saving.
pub fn remember_from_env(prompt: &str, secret: &str) -> bool {
    let (Some(socket), Ok(token)) = (std::env::var_os(ENV_SOCKET), std::env::var(ENV_TOKEN)) else { return false };
    channel::remember(Path::new(&socket), &token, prompt_key(prompt), secret)
}

/// Marks that the saved secret was handed to this ssh process once; true the first time.
fn first_use(kind: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        // SAFETY: getuid/getppid have no preconditions.
        let (uid, ppid) = unsafe { (libc::getuid(), libc::getppid()) };
        let dir: PathBuf = std::env::temp_dir().join(format!("bento-askpass-{uid}"));
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        prune(&dir);
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(dir.join(format!("{ppid}-{kind}"))).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = kind;
        true
    }
}

/// Removes markers older than a day (left by ssh processes long gone).
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let day = std::time::Duration::from_secs(24 * 3600);
    for entry in entries.flatten() {
        let old = entry.metadata().ok().and_then(|meta| meta.modified().ok())
            .and_then(|time| time.elapsed().ok()).is_some_and(|age| age > day);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(unix)]
mod tty {
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::io::AsRawFd;

    /// Writes `prompt` to the controlling terminal and reads one line, optionally without echo.
    pub fn ask(prompt: &str, echo: bool) -> Option<String> {
        let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty").ok()?;
        tty.write_all(prompt.as_bytes()).ok()?;
        tty.flush().ok()?;
        let fd = tty.as_raw_fd();
        // SAFETY: termios is plain data filled by tcgetattr on a valid descriptor.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        let have_termios = unsafe { libc::tcgetattr(fd, &mut saved) } == 0;
        if !echo && have_termios {
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            quiet.c_lflag |= libc::ECHONL;
            unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) };
        }
        let mut line = String::new();
        let read = BufReader::new(tty.try_clone().ok()?).read_line(&mut line);
        if !echo && have_termios {
            unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &saved) };
        }
        read.ok().filter(|n| *n > 0)?;
        Some(line.trim_end_matches(['\r', '\n']).to_string())
    }

    pub fn say(text: &str) {
        if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
            let _ = writeln!(tty, "{text}");
        }
    }
}

#[cfg(not(unix))]
mod tty {
    pub fn ask(_prompt: &str, _echo: bool) -> Option<String> { None }
    pub fn say(_text: &str) {}
}

fn answer(text: &str) -> i32 {
    use std::io::Write;
    let mut out = std::io::stdout();
    if writeln!(out, "{text}").and_then(|_| out.flush()).is_ok() { 0 } else { 1 }
}

/// The askpass entry point. `None` when this process is not running as the helper.
pub fn run(lookup: impl Fn(&str, Question) -> Option<String>) -> Option<i32> {
    let host = std::env::var(ENV_HOST).ok().filter(|host| !host.is_empty())?;
    let prompt = std::env::args().nth(1).unwrap_or_default();
    let address = std::env::var(ENV_ADDRESS).unwrap_or_default();
    let key = std::env::var(ENV_KEY).ok();
    let mode = std::env::var("SSH_ASKPASS_PROMPT").ok();
    let question = classify(&prompt, mode.as_deref(), &address, key.as_deref());
    let code = match question {
        Question::HostKey => {
            // Printed so the fingerprint is in the terminal's output, then declined.
            tty::say(prompt.trim_end());
            tty::say(HOST_KEY_NOTICE);
            1
        }
        Question::Notice => {
            tty::say(prompt.trim_end());
            0
        }
        Question::Confirm => match tty::ask(&format!("{} (yes/no) ", prompt.trim_end()), true) {
            Some(reply) if matches!(reply.trim().to_lowercase().as_str(), "y" | "yes") => 0,
            _ => 1,
        },
        Question::Password | Question::Passphrase => {
            let kind = if question == Question::Password { "password" } else { "passphrase" };
            let saved = if first_use(kind) { lookup(&host, question) } else { None };
            match saved {
                Some(secret) => answer(&secret),
                None => match tty::ask(&prompt, false) {
                    Some(secret) => {
                        // A typed passphrase for the host's key (none saved, or the saved one
                        // was wrong) is kept so the next connection fills it in.
                        if kind == "passphrase" && remember_from_env(&prompt, &secret) {
                            tty::say(REMEMBERED_NOTICE);
                        }
                        answer(&secret)
                    }
                    None => 1,
                },
            }
        }
        Question::Ask { echo } => match tty::ask(&prompt, echo) {
            Some(reply) => answer(&reply),
            None => 1,
        },
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_are_classified() {
        let key = Some("/Users/me/.ssh/bento-termius/deploy");
        assert_eq!(classify("root@10.0.0.1's password: ", None, "10.0.0.1", None), Question::Password);
        assert_eq!(classify("(root@db.example.com) Password: ", None, "db.example.com", None), Question::Password);
        assert_eq!(classify("Password:", None, "h", None), Question::Password);
        assert_eq!(classify("root@jump.example.com's password: ", None, "10.0.0.1", None), Question::Ask { echo: false },
            "a jump host never gets this host's password");
        assert_eq!(classify("Enter passphrase for key '/Users/me/.ssh/bento-termius/deploy': ", None, "h", key), Question::Passphrase);
        assert_eq!(classify("Enter passphrase for key '/Users/me/.ssh/id_rsa': ", None, "h", key), Question::Ask { echo: false });
        assert_eq!(classify("Enter passphrase for key '/Users/me/.ssh/id_rsa': ", None, "h", None), Question::Passphrase,
            "a host using ~/.ssh/config keys takes whichever key ssh asks about");
        assert_eq!(prompt_key("Enter passphrase for key '/Users/me/my keys/id rsa': "), Some("/Users/me/my keys/id rsa"));
        assert_eq!(prompt_key("Enter passphrase: "), None);
        assert_eq!(classify("Are you sure you want to continue connecting (yes/no/[fingerprint])? ", None, "h", None), Question::HostKey);
        let full = "The authenticity of host '[127.0.0.1]:2222 ([127.0.0.1]:2222)' can't be established.\nED25519 key fingerprint is SHA256:Ro.\n\
This key is not known by any other names\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert_eq!(classify(full, None, "127.0.0.1", None), Question::HostKey, "a host key question is never answered, even if it ends like a password prompt");
        assert_eq!(classify(full, Some("confirm"), "127.0.0.1", None), Question::HostKey);
        assert_eq!(kind(&Question::HostKey), None, "never asks Bento for a secret");
        assert_eq!(classify("Verification code: ", None, "h", None), Question::Ask { echo: false });
        assert_eq!(classify("Allow use of key?", Some("confirm"), "h", None), Question::Confirm);
        assert_eq!(classify("Confirm user presence", Some("none"), "h", None), Question::Notice);
    }

    #[test]
    fn environment_only_with_a_channel() {
        assert!(environment("h1", "10.0.0.1", None, None).is_empty());
        let env = environment("h1", "10.0.0.1", Some("/k"), Some((Path::new("/tmp/x.sock"), "tok".into())));
        let get = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert_eq!(get("SSH_ASKPASS_REQUIRE"), Some("force"));
        assert_eq!(get(ENV_HOST), Some("h1"));
        assert_eq!(get(ENV_KEY), Some("/k"));
        assert_eq!(get(ENV_SOCKET), Some("/tmp/x.sock"));
        assert_eq!(get(ENV_TOKEN), Some("tok"));
        assert!(env.iter().all(|(_, value)| !value.contains("secret")), "no secret ever goes in the environment");
        assert!(get("SSH_ASKPASS").is_some_and(|exe| !exe.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn channel_answers_each_token_once_per_kind() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let dir = std::env::temp_dir().join(format!("bento-askpass-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lookups = Arc::new(AtomicUsize::new(0));
        let counted = lookups.clone();
        let server = channel::Server::start(&dir, Arc::new(move |host: &str, kind: &str| {
            counted.fetch_add(1, Ordering::SeqCst);
            match (host, kind) {
                ("h1", "password") => Some("p@ss word".to_string()),
                ("h1", "passphrase") => Some("pp".to_string()),
                _ => None,
            }
        }), Arc::new(|host: &str, _key: Option<&str>, secret: &str| host == "h1" && secret == "right pass")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let token = server.grant("h1").unwrap();
        assert_eq!(token.len(), 64);
        let socket = server.path().to_path_buf();
        assert_eq!(channel::fetch(&socket, &token, "password").as_deref(), Some("p@ss word"));
        assert_eq!(channel::fetch(&socket, &token, "password"), None, "a second attempt goes to the terminal");
        assert_eq!(channel::fetch(&socket, &token, "passphrase").as_deref(), Some("pp"));
        assert_eq!(channel::fetch(&socket, "forged", "password"), None);
        assert_eq!(channel::fetch(&socket, &token, "other"), None);
        let other = server.grant("h2").unwrap();
        assert_eq!(channel::fetch(&socket, &other, "password"), None);
        assert_eq!(lookups.load(Ordering::SeqCst), 3, "forged tokens and used kinds never reach the vault");
        let typed = server.grant("h1").unwrap();
        assert!(!channel::remember(&socket, &typed, None, "wrong"), "a passphrase that does not unlock the key is not kept");
        assert!(channel::remember(&socket, &typed, None, "right pass"), "the right one typed after a wrong one is kept");
        assert!(!channel::remember(&socket, &typed, None, "right pass"), "once per token");
        assert!(!channel::remember(&socket, "forged", None, "right pass"));
        assert!(!channel::remember(&socket, &other, None, "right pass"), "only for the token's own host");
        drop(server);
        assert!(!socket.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn not_the_helper_without_the_marker() {
        std::env::remove_var(ENV_HOST);
        assert_eq!(run(|_, _| None), None);
    }
}
