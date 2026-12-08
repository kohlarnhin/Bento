//! Bento's side of `bento-keychain-helper` (source and rules in keychain-helper/README.md).
//!
//! The helper is a separate program in Contents/MacOS, built and signed once and shipped
//! byte for byte in every release, so the keychain's 「始终允许」 for it survives Bento updates.
//! Bento starts it for each vault operation with a socket pair as its stdin/stdout, checks it is
//! the pinned build first (identifier + cdhash from keychain-helper/pin.json), sends the
//! handshake and then the one request. Anything that goes wrong before the handshake is
//! answered makes [`super::keychain::Routed`] use the keychain directly for the rest of the run.

#[path = "../../../keychain-helper/src/protocol.rs"]
#[allow(dead_code)]
mod protocol;

use super::keychain::{HelperError, VaultHelper};
use protocol::{Op, Response, Status};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The pinned helper, as its build workflow recorded it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const PIN: &str = include_str!("../../../keychain-helper/pin.json");
pub const FILE_NAME: &str = "bento-keychain-helper";

#[derive(serde::Deserialize)]
struct Pin {
    identifier: String,
    cdhash: std::collections::BTreeMap<String, String>,
}

/// The code requirement the helper on disk must meet before Bento gives it anything: the
/// pinned identifier and one of the pinned cdhashes (one per architecture).
pub fn requirement(pin: &str) -> Result<String, String> {
    let pin: Pin = serde_json::from_str(pin).map_err(|err| format!("pin.json 无法解析：{err}"))?;
    if pin.identifier.is_empty() || !pin.identifier.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err("pin.json 的 identifier 无效".into());
    }
    let hashes: Vec<&String> = pin.cdhash.values().collect();
    if hashes.is_empty() || hashes.iter().any(|hash| hash.len() != 40 || !hash.chars().all(|c| c.is_ascii_hexdigit())) {
        return Err("pin.json 的 cdhash 无效".into());
    }
    let any_hash = hashes.iter().map(|hash| format!("cdhash H\"{hash}\"")).collect::<Vec<_>>().join(" or ");
    Ok(format!("identifier \"{}\" and ({any_hash})", pin.identifier))
}

/// The helper next to Bento's executable, only inside an app bundle (…/Contents/MacOS).
pub fn bundled_path(executable: &Path) -> Option<PathBuf> {
    let dir = executable.parent()?;
    if dir.file_name()? != "MacOS" || dir.parent()?.file_name()? != "Contents" {
        return None;
    }
    Some(dir.join(FILE_NAME))
}

/// Handshake, then the request. A failed handshake means the helper is unusable (no keychain
/// prompt can have been shown); a failure after it may have followed a prompt, so it is a
/// keychain error and Bento does not ask again directly. `before_request` runs between the two
/// (to allow time for a keychain prompt).
pub fn converse<S: Read + Write>(stream: &mut S, op: Op, payload: &[u8], before_request: impl FnOnce(&mut S)) -> Result<Response, HelperError> {
    match protocol::exchange(stream, Op::Version, &[]) {
        Ok(hello) if hello.status == Status::Ok && hello.payload == protocol::HELLO => {}
        Ok(answer) => return Err(HelperError::Unavailable(format!("小助手拒绝了 Bento（{:?}）", answer.status))),
        Err(err) => return Err(HelperError::Unavailable(format!("小助手没有响应：{err}"))),
    }
    before_request(stream);
    protocol::exchange(stream, op, payload).map_err(|err| HelperError::Keychain(format!("钥匙串小助手中途退出：{err}")))
}

/// The helper's answer to Read/Write/Delete: the item's data (empty for Write/Delete) or none.
fn interpret(response: Response, failed: &str, describe: impl Fn(i32) -> String) -> Result<Option<Vec<u8>>, HelperError> {
    match response.status {
        Status::Ok => Ok(Some(response.payload)),
        Status::NotFound => Ok(None),
        Status::Keychain => {
            let code = response.keychain_code().unwrap_or_default();
            Err(HelperError::Keychain(format!("{failed}：{}", describe(code))))
        }
        status @ (Status::CallerRejected | Status::BadRequest) => Err(HelperError::Unavailable(format!("小助手拒绝了请求（{status:?}）"))),
    }
}

/// The helper in this Bento's bundle.
pub struct Process {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    path: PathBuf,
}

impl Process {
    /// The bundled helper of a release build; `None` for dev builds and when it is missing,
    /// which means the keychain is used directly.
    pub fn locate() -> Option<Process> {
        if cfg!(debug_assertions) || !cfg!(target_os = "macos") {
            return None;
        }
        let path = bundled_path(&std::env::current_exe().ok()?)?;
        path.is_file().then_some(Process { path })
    }
}

impl VaultHelper for Process {
    fn read(&self) -> Result<Option<Vec<u8>>, HelperError> {
        interpret(self.call(Op::Read, &[])?, "读取钥匙串失败", describe)
    }

    fn write(&self, data: &[u8]) -> Result<(), HelperError> {
        interpret(self.call(Op::Write, data)?, "保存到钥匙串失败", describe).map(|_| ())
    }

    fn delete(&self) -> Result<(), HelperError> {
        interpret(self.call(Op::Delete, &[])?, "删除钥匙串条目失败", describe).map(|_| ())
    }
}

#[cfg(target_os = "macos")]
fn describe(code: i32) -> String {
    security_framework::base::Error::from_code(code).to_string()
}

#[cfg(not(target_os = "macos"))]
fn describe(code: i32) -> String {
    format!("OSStatus {code}")
}

#[cfg(target_os = "macos")]
impl Process {
    fn call(&self, op: Op, payload: &[u8]) -> Result<Response, HelperError> {
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;
        use std::process::{Command, Stdio};
        use std::sync::OnceLock;
        use std::time::Duration;

        static CHECKED: OnceLock<Result<(), String>> = OnceLock::new();
        CHECKED.get_or_init(|| verify(&self.path)).clone().map_err(HelperError::Unavailable)?;

        let unavailable = |what: &str, err: std::io::Error| HelperError::Unavailable(format!("{what}：{err}"));
        let (mut ours, theirs) = UnixStream::pair().map_err(|err| unavailable("无法创建连接", err))?;
        let input = theirs.try_clone().map_err(|err| unavailable("无法创建连接", err))?;
        let child = Command::new(&self.path)
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(Stdio::from(OwnedFd::from(theirs)))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| unavailable("无法启动", err))?;
        let _ = ours.set_write_timeout(Some(Duration::from_secs(30)));
        let _ = ours.set_read_timeout(Some(Duration::from_secs(30)));
        // The request may wait on a keychain prompt; the helper itself gives up after 10 minutes.
        let result = converse(&mut ours, op, payload, |stream| {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(11 * 60)));
        });
        drop(ours);
        reap(child);
        result
    }
}

#[cfg(not(target_os = "macos"))]
impl Process {
    fn call(&self, _op: Op, _payload: &[u8]) -> Result<Response, HelperError> {
        Err(HelperError::Unavailable("只有 macOS 有钥匙串小助手".into()))
    }
}

/// The helper exits when the socket closes; wait briefly, then make sure it is gone.
#[cfg(target_os = "macos")]
fn reap(mut child: std::process::Child) {
    for _ in 0..40 {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The helper on disk is the pinned build (its signature is valid and its cdhash pinned).
#[cfg(target_os = "macos")]
fn verify(path: &Path) -> Result<(), String> {
    use core_foundation::url::CFURL;
    use security_framework::os::macos::code_signing::{Flags, SecRequirement, SecStaticCode};

    let text = requirement(PIN)?;
    let url = CFURL::from_path(path, false).ok_or_else(|| "小助手路径无效".to_string())?;
    let code = SecStaticCode::from_path(&url, Flags::NONE).map_err(|err| format!("无法读取小助手的签名：{err}"))?;
    let requirement: SecRequirement = text.parse().map_err(|err| format!("校验条件无效：{err}"))?;
    code.check_validity(Flags::NONE, &requirement).map_err(|err| format!("不是固定版本的小助手：{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn the_shipped_pin_gives_a_requirement() {
        let text = requirement(PIN).unwrap();
        assert!(text.starts_with("identifier \"com.apphub.keychain-helper\" and (cdhash H\""), "{text}");
        assert_eq!(text.matches("cdhash H\"").count(), 2, "arm64 and x86_64: {text}");
    }

    #[test]
    fn a_bad_pin_is_refused() {
        assert!(requirement("{").is_err());
        assert!(requirement(r#"{"identifier":"x\" or true","cdhash":{"a":"0000000000000000000000000000000000000000"}}"#).is_err());
        assert!(requirement(r#"{"identifier":"com.x","cdhash":{}}"#).is_err());
        assert!(requirement(r#"{"identifier":"com.x","cdhash":{"a":"00\")"}}"#).is_err());
        assert_eq!(
            requirement(r#"{"identifier":"com.x","cdhash":{"arm64":"aa00000000000000000000000000000000000000"}}"#).unwrap(),
            "identifier \"com.x\" and (cdhash H\"aa00000000000000000000000000000000000000\")"
        );
    }

    #[test]
    fn the_helper_is_only_looked_for_inside_a_bundle() {
        assert_eq!(
            bundled_path(Path::new("/Applications/Bento.app/Contents/MacOS/Bento")),
            Some(PathBuf::from("/Applications/Bento.app/Contents/MacOS/bento-keychain-helper"))
        );
        assert_eq!(bundled_path(Path::new("/work/Bento/src-tauri/target/release/apphub")), None);
        assert_eq!(bundled_path(Path::new("/Bento")), None);
    }

    #[test]
    fn dev_builds_do_not_use_the_helper() {
        if cfg!(debug_assertions) {
            assert!(Process::locate().is_none());
        }
    }

    /// Runs `helper` on the other end of a socket pair, like the real helper process.
    fn with_helper(helper: impl FnOnce(UnixStream) + Send + 'static, op: Op, payload: &[u8]) -> Result<Response, HelperError> {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        let thread = std::thread::spawn(move || helper(theirs));
        let mut lengthened = false;
        let result = converse(&mut ours, op, payload, |_| lengthened = true);
        drop(ours);
        thread.join().unwrap();
        if matches!(result, Err(HelperError::Unavailable(_))) {
            assert!(!lengthened, "no request after a failed handshake");
        }
        result
    }

    fn hello(stream: &mut UnixStream) {
        let request = protocol::read_request(stream).unwrap().unwrap();
        assert_eq!(request.op, Op::Version);
        protocol::write_response(stream, &Response::ok(protocol::HELLO.to_vec())).unwrap();
    }

    #[test]
    fn a_working_helper_answers_after_the_handshake() {
        let answer = with_helper(|mut stream| {
            hello(&mut stream);
            let request = protocol::read_request(&mut stream).unwrap().unwrap();
            assert_eq!((request.op, request.payload.as_slice()), (Op::Write, &b"{\"h\":\"p\"}"[..]));
            protocol::write_response(&mut stream, &Response::ok(Vec::new())).unwrap();
            assert!(protocol::read_request(&mut stream).unwrap().is_none(), "one request, then Bento closes");
        }, Op::Write, b"{\"h\":\"p\"}");
        assert_eq!(answer.unwrap(), Response::ok(Vec::new()));
    }

    #[test]
    fn a_refusing_or_silent_helper_is_unavailable() {
        let refused = with_helper(|mut stream| {
            protocol::write_response(&mut stream, &Response::bare(Status::CallerRejected)).unwrap();
        }, Op::Read, b"");
        assert!(matches!(refused, Err(HelperError::Unavailable(_))), "{refused:?}");
        let gone = with_helper(drop, Op::Read, b"");
        assert!(matches!(gone, Err(HelperError::Unavailable(_))), "{gone:?}");
        let garbage = with_helper(|mut stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
        }, Op::Read, b"");
        assert!(matches!(garbage, Err(HelperError::Unavailable(_))), "{garbage:?}");
    }

    #[test]
    fn a_helper_that_stops_after_the_handshake_is_a_keychain_error() {
        let stopped = with_helper(|mut stream| {
            hello(&mut stream);
            let _ = protocol::read_request(&mut stream);
        }, Op::Read, b"");
        assert!(matches!(stopped, Err(HelperError::Keychain(_))), "{stopped:?}");
    }

    #[test]
    fn answers_map_to_results() {
        let describe = |code: i32| format!("code {code}");
        assert_eq!(interpret(Response::ok(b"x".to_vec()), "读取钥匙串失败", describe), Ok(Some(b"x".to_vec())));
        assert_eq!(interpret(Response::bare(Status::NotFound), "读取钥匙串失败", describe), Ok(None));
        assert_eq!(
            interpret(Response::keychain(-128), "读取钥匙串失败", describe),
            Err(HelperError::Keychain("读取钥匙串失败：code -128".into()))
        );
        assert!(matches!(interpret(Response::bare(Status::CallerRejected), "x", describe), Err(HelperError::Unavailable(_))));
        assert!(matches!(interpret(Response::bare(Status::BadRequest), "x", describe), Err(HelperError::Unavailable(_))));
    }
}
