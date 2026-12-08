//! CI smoke test: starts the helper the way Bento does (a socket pair as stdin/stdout) and runs
//! write → read → write → read → delete → read against the default keychain.
//!
//!   smoke <helper> accept   # this program must be signed as Bento (identifier com.apphub.app)
//!   smoke <helper> reject   # this program is signed some other way: the helper must refuse it
//!
//! Run it with a throwaway keychain as the default keychain: it creates and deletes the item
//! "Bento SSH" / "bento-ssh-vault".

#[path = "../src/protocol.rs"]
#[allow(dead_code)]
mod protocol;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("macOS only");
    std::process::exit(69);
}

#[cfg(target_os = "macos")]
fn main() {
    use protocol::{Op, Response, Status, HELLO, MAGIC, MAX_PAYLOAD};
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let args: Vec<String> = std::env::args().collect();
    let (helper, mode) = match args.as_slice() {
        [_, helper, mode] if mode == "accept" || mode == "reject" => (helper.clone(), mode.clone()),
        _ => {
            eprintln!("usage: smoke <helper> accept|reject");
            std::process::exit(64);
        }
    };

    let start = || {
        let (ours, theirs) = UnixStream::pair().expect("socketpair");
        let input = theirs.try_clone().expect("dup");
        let child = Command::new(&helper)
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(Stdio::from(OwnedFd::from(theirs)))
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start helper");
        ours.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        (ours, child)
    };
    let mut failures = 0;
    let mut check = |label: &str, ok: bool| {
        println!("{} {label}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };

    let (mut stream, mut child) = start();
    if mode == "reject" {
        // The helper answers before reading anything (and may be gone before a request is sent).
        let answer = protocol::read_response(&mut stream);
        check("unsigned caller is refused", matches!(answer, Ok(Response { status: Status::CallerRejected, .. })));
        let status = child.wait().expect("wait");
        check("helper exits after refusing", status.code() == Some(3));
        std::process::exit(if failures == 0 { 0 } else { 1 });
    }
    let hello = protocol::exchange(&mut stream, Op::Version, b"");
    check("handshake", matches!(&hello, Ok(response) if response.status == Status::Ok && response.payload == HELLO));
    let mut call = |op: Op, payload: &[u8]| protocol::exchange(&mut stream, op, payload).expect("answer");
    let _ = call(Op::Delete, b"");
    check("read with no item is NotFound", call(Op::Read, b"").status == Status::NotFound);
    check("write creates the item", call(Op::Write, b"{\"smoke\":\"one\"}").status == Status::Ok);
    check("read returns it", call(Op::Read, b"") == Response::ok(b"{\"smoke\":\"one\"}".to_vec()));
    check("write replaces it", call(Op::Write, b"{\"smoke\":\"two\"}").status == Status::Ok);
    check("read returns the new data", call(Op::Read, b"") == Response::ok(b"{\"smoke\":\"two\"}".to_vec()));
    check("delete removes it", call(Op::Delete, b"").status == Status::Ok);
    check("read after delete is NotFound", call(Op::Read, b"").status == Status::NotFound);
    check("delete again is NotFound", call(Op::Delete, b"").status == Status::NotFound);
    drop(stream);
    check("helper exits when Bento closes the socket", child.wait().map(|status| status.success()).unwrap_or(false));

    // A frame claiming more than the limit is refused from its header.
    let (mut stream, mut child) = start();
    let _ = protocol::exchange(&mut stream, Op::Version, b"");
    let mut header = MAGIC.to_vec();
    header.push(b'W');
    header.extend_from_slice(&((MAX_PAYLOAD + 1) as u32).to_be_bytes());
    stream.write_all(&header).unwrap();
    let answer = protocol::read_response(&mut stream);
    check("oversized request is BadRequest", matches!(answer, Ok(Response { status: Status::BadRequest, .. })));
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    check("helper stops after a bad request", child.wait().map(|status| status.code() == Some(4)).unwrap_or(false));

    // Arguments other than --version are refused.
    let refused = Command::new(&helper).args(["--service", "x"]).stdin(Stdio::null()).output().expect("run");
    check("other arguments are refused", refused.status.code() == Some(64));
    let version = Command::new(&helper).arg("--version").output().expect("run");
    check("--version", String::from_utf8_lossy(&version.stdout).contains("protocol 1"));

    std::process::exit(if failures == 0 { 0 } else { 1 });
}
