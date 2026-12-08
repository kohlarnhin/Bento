//! SFTP over a pure-Rust SSH connection (russh + russh-sftp).
//!
//! Nothing here depends on Tauri, so the module also builds in a standalone test crate. Host keys
//! are checked against known_hosts; authentication tries ssh-agent, the default keys and finally a
//! password, and asks the caller for whatever secret is missing instead of failing.

use super::hosts::{AuthMethod, SshHost};
use super::host_key::{display_type, tilde, RecordView};
use super::known_hosts::{self, HostKeyStatus};
use super::ssh_args::{display_target, expand_home};
use russh::client::{self, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{self, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::MethodKind;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileType, OpenFlags, StatusCode};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const AUTH_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK: usize = 256 * 1024;
const MAX_AGENT_KEYS: usize = 5;
const MAX_REMOVE_DEPTH: usize = 64;
/// Errors that mean the connection itself is gone start with this, so callers can offer to reconnect.
pub const DISCONNECTED: &str = "连接已断开";

pub struct ConnectRequest {
    pub host: SshHost,
    pub password: Option<String>,
    pub passphrase: Option<String>,
    /// The SHA256 fingerprint the user accepted for an unknown host.
    pub trust_fingerprint: Option<String>,
    /// The new fingerprint the user accepted for a host whose recorded key differs.
    pub replace_fingerprint: Option<String>,
    /// The user's known_hosts (learned keys are written here) followed by read-only ones.
    pub known_hosts: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub local_user: String,
    pub use_agent: bool,
}

/// Something only the user can answer before the connection can go on.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Prompt {
    #[serde(rename_all = "camelCase")]
    HostKey { host: String, key_type: String, fingerprint: String },
    /// The recorded key differs from the server's: shown with the old records and the risk.
    #[serde(rename_all = "camelCase")]
    HostKeyChanged {
        host: String,
        key_type: String,
        fingerprint: String,
        records: Vec<RecordView>,
        user_file: String,
        can_trust: bool,
        note: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Password { message: Option<String> },
    #[serde(rename_all = "camelCase")]
    Passphrase { key_path: String, message: Option<String> },
}

pub enum Outcome {
    Connected(RemoteSession),
    Prompt(Prompt),
}

/// The secrets that worked, so a reconnect in the same app run does not ask again.
#[derive(Clone, Debug, Default)]
pub struct UsedSecrets {
    pub password: Option<String>,
    pub passphrase: Option<String>,
}

pub struct RemoteSession {
    handle: Handle<Client>,
    pub sftp: SftpSession,
    pub home: String,
    pub secrets: UsedSecrets,
}

impl RemoteSession {
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    pub async fn close(&self) {
        let _ = self.sftp.close().await;
        let _ = self.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }
}

/// sudo commands run on exec channels of the same connection.
impl super::sudo::Opener for RemoteSession {
    async fn open(&self, command: String) -> Result<russh::Channel<client::Msg>, String> {
        let gone = || format!("{DISCONNECTED}，请重新连接");
        let channel = self.handle.channel_open_session().await
            .map_err(|error| if self.handle.is_closed() { gone() } else { format!("无法在服务器上执行 sudo：{error}") })?;
        channel.exec(true, command).await.map_err(|_| gone())?;
        Ok(channel)
    }
}

#[derive(Debug)]
enum Verdict {
    Unknown { key_type: String, fingerprint: String },
    Changed { key_type: String, fingerprint: String, records: Vec<RecordView>, can_trust: bool, note: Option<String> },
    Error(String),
}

struct Client {
    host: String,
    port: u16,
    known_hosts: Vec<PathBuf>,
    trust: Option<String>,
    replace: Option<String>,
    home: Option<String>,
    verdict: Arc<Mutex<Option<Verdict>>>,
}

impl Client {
    fn decide(&self, key: &PublicKey) -> Result<bool, Verdict> {
        let fingerprint = known_hosts::fingerprint(key);
        match known_hosts::status(&self.known_hosts, &self.host, self.port, key).map_err(Verdict::Error)? {
            HostKeyStatus::Trusted => Ok(true),
            HostKeyStatus::Changed { .. } => self.changed(key, fingerprint),
            HostKeyStatus::Unknown if self.trust.as_deref() == Some(fingerprint.as_str()) => {
                let file = self.known_hosts.first().ok_or_else(|| Verdict::Error("找不到 known_hosts 文件位置".into()))?;
                known_hosts::learn(file, &self.host, self.port, key).map_err(Verdict::Error)?;
                Ok(true)
            }
            HostKeyStatus::Unknown => Err(Verdict::Unknown { key_type: known_hosts::key_type(key), fingerprint }),
        }
    }
}

impl Client {
    /// A different key is on record: replaced when the user confirmed this fingerprint and every
    /// conflicting record is in their own known_hosts; otherwise shown to the user.
    fn changed(&self, key: &PublicKey, fingerprint: String) -> Result<bool, Verdict> {
        let key_type = known_hosts::key_type(key);
        let records = known_hosts::records(&self.known_hosts, &self.host, self.port).map_err(Verdict::Error)?;
        let user_file = self.known_hosts.first().cloned();
        let old: Vec<&known_hosts::Recorded> = records.iter().filter(|record| record.fingerprint != fingerprint).collect();
        let blocked = old.iter().find(|record| record.key_type == key_type && Some(&record.path) != user_file.as_ref());
        let home = self.home.as_deref();
        let note = match (&user_file, blocked) {
            (None, _) => Some("找不到可写的 known_hosts 文件".to_string()),
            (Some(user), Some(record)) => Some(format!(
                "旧记录在 {} 第 {} 行，Bento 只修改 {}，不会改动这个文件。请自行删除该行（系统文件需要管理员权限）后再重新连接",
                tilde(&record.path, home), record.line, tilde(user, home))),
            _ => None,
        };
        if note.is_none() && self.replace.as_deref() == Some(fingerprint.as_str()) {
            let file = user_file.as_deref().ok_or_else(|| Verdict::Error("找不到 known_hosts 文件位置".into()))?;
            known_hosts::replace(file, &self.host, self.port, key).map_err(Verdict::Error)?;
            return Ok(true);
        }
        Err(Verdict::Changed {
            key_type: display_type(&key_type),
            fingerprint,
            records: old.iter().map(|record| RecordView {
                file: tilde(&record.path, home), line: record.line, key_type: display_type(&record.key_type),
                fingerprint: record.fingerprint.clone(), editable: Some(&record.path) == user_file.as_ref(),
            }).collect(),
            can_trust: note.is_none(),
            note,
        })
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(certificate) => PublicKey::from(certificate.public_key().clone()),
        };
        match self.decide(&key) {
            Ok(trusted) => Ok(trusted),
            Err(verdict) => {
                *self.verdict.lock().unwrap_or_else(|err| err.into_inner()) = Some(verdict);
                Ok(false)
            }
        }
    }
}

fn io_message(error: &std::io::Error, target: &str) -> String {
    use std::io::ErrorKind::*;
    match error.kind() {
        ConnectionRefused => format!("无法连接到 {target}：连接被拒绝，请确认地址、端口，以及服务器上的 SSH 服务已启动"),
        TimedOut => format!("连接 {target} 超时，请检查网络或防火墙"),
        HostUnreachable | NetworkUnreachable => format!("无法访问 {target}：网络不可达"),
        ConnectionReset | ConnectionAborted | UnexpectedEof | BrokenPipe => format!("{target} 断开了连接，请稍后重试"),
        _ if error.to_string().contains("lookup") || error.to_string().contains("resolve") =>
            format!("找不到主机 {target}，请检查主机地址"),
        _ => format!("连接 {target} 失败：{error}"),
    }
}

fn connect_message(error: &russh::Error, target: &str) -> String {
    match error {
        russh::Error::IO(io) => io_message(io, target),
        russh::Error::ConnectionTimeout | russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout =>
            format!("连接 {target} 超时，请检查网络或防火墙"),
        russh::Error::Disconnect | russh::Error::HUP => format!("{target} 断开了连接，请稍后重试"),
        russh::Error::NoCommonAlgo { .. } => format!("无法与 {target} 协商加密算法，服务器的 SSH 版本可能过旧"),
        other => format!("连接 {target} 失败：{other}"),
    }
}

enum KeyLoad {
    Loaded(PrivateKey),
    NeedsPassphrase,
    WrongPassphrase,
    Unreadable(String),
}

fn load_key(path: &Path, passphrase: Option<&str>) -> KeyLoad {
    match keys::load_secret_key(path, None) {
        Ok(key) => KeyLoad::Loaded(key),
        Err(keys::Error::KeyIsEncrypted) => match passphrase {
            None => KeyLoad::NeedsPassphrase,
            Some(passphrase) => match keys::load_secret_key(path, Some(passphrase)) {
                Ok(key) => KeyLoad::Loaded(key),
                Err(_) => KeyLoad::WrongPassphrase,
            },
        },
        Err(keys::Error::IO(error)) if error.kind() == std::io::ErrorKind::NotFound =>
            KeyLoad::Unreadable(format!("找不到私钥文件 {}", path.display())),
        Err(keys::Error::IO(error)) if error.kind() == std::io::ErrorKind::PermissionDenied =>
            KeyLoad::Unreadable(format!("没有权限读取私钥文件 {}", path.display())),
        Err(error) => KeyLoad::Unreadable(format!("无法读取私钥 {}：{error}", path.display())),
    }
}

async fn rsa_hash(handle: &Handle<Client>, key: &PublicKey) -> Option<HashAlg> {
    if !key.algorithm().is_rsa() {
        return None;
    }
    match handle.best_supported_rsa_hash().await {
        Ok(Some(hash)) => hash,
        _ => Some(HashAlg::Sha256),
    }
}

async fn try_private_key(handle: &mut Handle<Client>, user: &str, key: PrivateKey) -> Result<bool, russh::Error> {
    let hash = rsa_hash(handle, key.public_key()).await;
    Ok(handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?.success())
}

async fn try_agent(handle: &mut Handle<Client>, user: &str) -> bool {
    let Ok(mut agent) = keys::agent::client::AgentClient::connect_env().await else { return false };
    let Ok(identities) = agent.request_identities().await else { return false };
    let keys = identities.into_iter().filter_map(|identity| match identity {
        keys::agent::AgentIdentity::PublicKey { key, .. } => Some(key),
        _ => None,
    });
    for key in keys.take(MAX_AGENT_KEYS) {
        let hash = rsa_hash(handle, &key).await;
        if let Ok(result) = handle.authenticate_publickey_with(user, key, hash, &mut agent).await {
            if result.success() {
                return true;
            }
        }
    }
    false
}

async fn try_password(handle: &mut Handle<Client>, user: &str, password: &str, methods: &[MethodKind]) -> Result<bool, russh::Error> {
    if methods.contains(&MethodKind::Password) && handle.authenticate_password(user, password).await?.success() {
        return Ok(true);
    }
    if !methods.contains(&MethodKind::KeyboardInteractive) {
        return Ok(false);
    }
    let mut response = handle.authenticate_keyboard_interactive_start(user, None::<String>).await?;
    for _ in 0..4 {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let answers = prompts.iter().map(|_| password.to_string()).collect();
                response = handle.authenticate_keyboard_interactive_respond(answers).await?;
            }
        }
    }
    Ok(false)
}

fn default_keys(home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = home else { return Vec::new() };
    ["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|name| home.join(".ssh").join(name)).filter(|path| path.is_file()).collect()
}

enum Auth {
    Done(UsedSecrets),
    Prompt(Prompt),
    Failed(String),
}

async fn authenticate(handle: &mut Handle<Client>, request: &ConnectRequest, user: &str) -> Result<Auth, russh::Error> {
    let methods: Vec<MethodKind> = match handle.authenticate_none(user).await? {
        russh::client::AuthResult::Success => return Ok(Auth::Done(UsedSecrets::default())),
        russh::client::AuthResult::Failure { remaining_methods, .. } => remaining_methods.to_vec(),
    };
    let accepts_key = methods.is_empty() || methods.contains(&MethodKind::PublicKey);
    let accepts_password = methods.contains(&MethodKind::Password) || methods.contains(&MethodKind::KeyboardInteractive);
    let home = request.home.as_deref().and_then(Path::to_str);
    let passphrase = request.passphrase.as_deref();
    let password_attempt = |message: Option<String>| -> Auth {
        if accepts_password {
            Auth::Prompt(Prompt::Password { message })
        } else {
            Auth::Failed("认证失败：服务器不接受密码登录，请改用私钥".into())
        }
    };
    match request.host.auth {
        AuthMethod::Key => {
            let raw = request.host.key_path.clone().unwrap_or_default();
            let path = PathBuf::from(expand_home(&raw, home));
            match load_key(&path, passphrase) {
                KeyLoad::Loaded(key) => {
                    if !accepts_key {
                        return Ok(Auth::Failed("认证失败：服务器不接受密钥登录".into()));
                    }
                    if try_private_key(handle, user, key).await? {
                        return Ok(Auth::Done(UsedSecrets { password: None, passphrase: request.passphrase.clone() }));
                    }
                    Ok(Auth::Failed(format!("认证失败：服务器拒绝了私钥 {raw}，请确认公钥已加入服务器的 authorized_keys，用户名正确")))
                }
                KeyLoad::NeedsPassphrase => Ok(Auth::Prompt(Prompt::Passphrase { key_path: raw, message: None })),
                KeyLoad::WrongPassphrase => Ok(Auth::Prompt(Prompt::Passphrase { key_path: raw, message: Some("密码短语不正确，请重试".into()) })),
                KeyLoad::Unreadable(message) => Ok(Auth::Failed(message)),
            }
        }
        AuthMethod::Password => match request.password.as_deref() {
            None => Ok(password_attempt(None)),
            Some(password) => {
                if try_password(handle, user, password, &methods).await? {
                    return Ok(Auth::Done(UsedSecrets { password: request.password.clone(), passphrase: None }));
                }
                Ok(password_attempt(Some("密码不正确，或用户名有误，请重试".into())))
            }
        },
        AuthMethod::Auto => {
            if let Some(password) = request.password.as_deref() {
                // The user was already asked for a password after the keys failed.
                if try_password(handle, user, password, &methods).await? {
                    return Ok(Auth::Done(UsedSecrets { password: request.password.clone(), passphrase: None }));
                }
                return Ok(password_attempt(Some("密码不正确，或用户名有误，请重试".into())));
            }
            let mut encrypted = None;
            if accepts_key {
                if request.use_agent && try_agent(handle, user).await {
                    return Ok(Auth::Done(UsedSecrets::default()));
                }
                for path in default_keys(request.home.as_deref()) {
                    match load_key(&path, passphrase) {
                        KeyLoad::Loaded(key) => {
                            if try_private_key(handle, user, key).await? {
                                return Ok(Auth::Done(UsedSecrets { password: None, passphrase: request.passphrase.clone() }));
                            }
                        }
                        KeyLoad::NeedsPassphrase => { encrypted.get_or_insert((path, None)); }
                        KeyLoad::WrongPassphrase => { encrypted.get_or_insert((path, Some("密码短语不正确，请重试".to_string()))); }
                        KeyLoad::Unreadable(_) => {}
                    }
                }
            }
            if let Some((path, message)) = encrypted {
                let key_path = home.and_then(|home| path.strip_prefix(home).ok().map(|rest| format!("~/{}", rest.display())))
                    .unwrap_or_else(|| path.display().to_string());
                return Ok(Auth::Prompt(Prompt::Passphrase { key_path, message }));
            }
            if accepts_password {
                return Ok(Auth::Prompt(Prompt::Password { message: None }));
            }
            Ok(Auth::Failed("认证失败：ssh-agent 和 ~/.ssh 中的默认密钥都未被服务器接受，请在主机设置中选择私钥".into()))
        }
    }
}

pub async fn connect(request: ConnectRequest) -> Result<Outcome, String> {
    let host = &request.host;
    let target = display_target(host);
    let verdict = Arc::new(Mutex::new(None));
    let handler = Client {
        host: host.address.clone(),
        port: host.port,
        known_hosts: request.known_hosts.clone(),
        trust: request.trust_fingerprint.clone(),
        replace: request.replace_fingerprint.clone(),
        home: request.home.as_ref().map(|home| home.to_string_lossy().into_owned()),
        verdict: verdict.clone(),
    };
    let config = Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    });
    let connected = tokio::time::timeout(CONNECT_TIMEOUT, client::connect(config, (host.address.as_str(), host.port), handler)).await;
    let mut handle = match connected {
        Err(_) => return Err(format!("连接 {target} 超时，请检查地址、端口和网络")),
        Ok(Ok(handle)) => handle,
        Ok(Err(error)) => {
            let verdict = verdict.lock().unwrap_or_else(|err| err.into_inner()).take();
            return match verdict {
                Some(Verdict::Unknown { key_type, fingerprint }) =>
                    Ok(Outcome::Prompt(Prompt::HostKey { host: target, key_type, fingerprint })),
                Some(Verdict::Changed { key_type, fingerprint, records, can_trust, note }) => Ok(Outcome::Prompt(Prompt::HostKeyChanged {
                    host: target,
                    key_type,
                    fingerprint,
                    records,
                    user_file: request.known_hosts.first().map(|file| tilde(file, request.home.as_ref().and_then(|home| home.to_str()))).unwrap_or_default(),
                    can_trust,
                    note,
                })),
                Some(Verdict::Error(message)) => Err(message),
                None => Err(connect_message(&error, &target)),
            };
        }
    };
    let user = if host.username.is_empty() { request.local_user.clone() } else { host.username.clone() };
    let auth = match tokio::time::timeout(AUTH_TIMEOUT, authenticate(&mut handle, &request, &user)).await {
        Err(_) => Err(format!("{target} 认证超时，请重试")),
        Ok(Err(error)) => Err(connect_message(&error, &target)),
        Ok(Ok(auth)) => Ok(auth),
    };
    let secrets = match auth {
        Ok(Auth::Done(secrets)) => secrets,
        other => {
            let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            return match other {
                Ok(Auth::Prompt(prompt)) => Ok(Outcome::Prompt(prompt)),
                Ok(Auth::Failed(message)) => Err(message),
                Err(message) => Err(message),
                Ok(Auth::Done(_)) => unreachable!(),
            };
        }
    };
    let opened = async {
        let channel = handle.channel_open_session().await.map_err(|error| connect_message(&error, &target))?;
        channel.request_subsystem(true, "sftp").await.map_err(|error| connect_message(&error, &target))?;
        let sftp = SftpSession::new(channel.into_stream()).await
            .map_err(|error| format!("{target} 未启用 SFTP 服务（{error}），文件管理不可用，终端仍可使用"))?;
        sftp.set_timeout(30);
        let home = sftp.canonicalize(".").await.map(|path| path.to_string()).unwrap_or_else(|_| "/".into());
        Ok::<_, String>((sftp, home))
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, opened).await {
        Ok(Ok((sftp, home))) => Ok(Outcome::Connected(RemoteSession { handle, sftp, home, secrets })),
        result => {
            let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            Err(match result { Ok(Err(message)) => message, _ => format!("打开 {target} 的文件服务超时") })
        }
    }
}

/// A user-facing message for an SFTP failure. Lost connections start with [`DISCONNECTED`].
pub fn describe(error: &SftpError) -> String {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => "文件或目录不存在，可能已被删除或改名".into(),
            StatusCode::PermissionDenied => PERMISSION_DENIED.into(),
            StatusCode::OpUnsupported => "服务器不支持此操作".into(),
            StatusCode::NoConnection | StatusCode::ConnectionLost => format!("{DISCONNECTED}，请重新连接"),
            StatusCode::Failure if status.error_message.trim().is_empty() || status.error_message == "Failure" =>
                "操作失败：目标可能已存在、目录不为空，或磁盘已满".into(),
            _ => format!("操作失败：{}", status.error_message),
        },
        SftpError::Timeout => "服务器响应超时，请稍后重试".into(),
        SftpError::Limited(message) => format!("超出服务器限制：{message}"),
        SftpError::IO(_) | SftpError::UnexpectedPacket | SftpError::UnexpectedBehavior(_) => format!("{DISCONNECTED}，请重新连接"),
    }
}

pub fn is_disconnected(message: &str) -> bool {
    message.starts_with(DISCONNECTED)
}

/// The SFTP permission error; the file view offers sudo when it sees this prefix.
pub const PERMISSION_DENIED: &str = "权限不足：当前用户无权执行此操作";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub path: String,
    /// "dir", "file", "link" (a link to a file or a broken link) or "other".
    pub kind: &'static str,
    /// A symlink; `kind` is "dir" when it points at a directory.
    pub link: bool,
    pub size: Option<u64>,
    pub modified: Option<u32>,
    pub permissions: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
}

/// `~` and `~/…` typed in the path bar, relative to the login directory.
pub fn expand_remote_home(path: &str, home: &str) -> String {
    let path = path.trim();
    match path.strip_prefix('~') {
        Some("") => home.to_string(),
        Some(rest) if rest.starts_with('/') => join(home.trim_end_matches('/'), rest.trim_start_matches('/')),
        _ => path.to_string(),
    }
}

/// A path typed into the path bar: absolute, or starting with `~`.
pub fn validate_typed_path(path: &str) -> Result<&str, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("请输入路径".into());
    }
    if !(path.starts_with('/') || path == "~" || path.starts_with("~/")) {
        return Err("请输入以 / 或 ~ 开头的完整路径".into());
    }
    if path.contains('\0') {
        return Err("路径无效".into());
    }
    Ok(path)
}

/// Folders first, then by name ignoring case.
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| (a.kind != "dir").cmp(&(b.kind != "dir")).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
}

/// Joins a remote directory and a name with exactly one `/`.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

/// A single path component the user typed for a new folder or a rename.
pub fn validate_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("请输入名称".into());
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains('/') || trimmed.contains('\0') {
        return Err("名称不能是 . 或 ..，也不能包含 /".into());
    }
    if trimmed.len() > 255 {
        return Err("名称过长".into());
    }
    Ok(trimmed)
}

fn kind_of(file_type: FileType) -> &'static str {
    match file_type {
        FileType::Dir => "dir",
        FileType::File => "file",
        FileType::Symlink => "link",
        FileType::Other => "other",
    }
}

pub async fn list(sftp: &SftpSession, path: &str) -> Result<Listing, String> {
    let path = if path.trim().is_empty() { "." } else { path };
    let canonical = sftp.canonicalize(path).await.map_err(|error| describe(&error))?.to_string();
    if let Ok(metadata) = sftp.metadata(canonical.as_str()).await {
        if metadata.permissions.is_some() && metadata.file_type() != FileType::Dir {
            return Err(format!("「{canonical}」不是文件夹"));
        }
    }
    let mut entries = Vec::new();
    for entry in sftp.read_dir(canonical.as_str()).await.map_err(|error| describe(&error))? {
        let name = entry.file_name().to_string();
        let metadata = entry.metadata();
        let full = join(&canonical, &name);
        let mut item = Entry {
            kind: kind_of(metadata.file_type()),
            link: false,
            size: metadata.size,
            modified: metadata.mtime,
            permissions: metadata.permissions,
            name,
            path: full,
        };
        if item.kind == "link" {
            item.link = true;
            // Follow the link so a linked directory can be opened.
            if let Ok(target) = sftp.metadata(item.path.as_str()).await {
                item.kind = if target.file_type() == FileType::Dir { "dir" } else { "link" };
                item.size = target.size.or(item.size);
            }
        }
        entries.push(item);
    }
    sort_entries(&mut entries);
    Ok(Listing { path: canonical, entries })
}

pub async fn mkdir(sftp: &SftpSession, dir: &str, name: &str) -> Result<String, String> {
    let path = join(dir, validate_name(name)?);
    if sftp.try_exists(path.as_str()).await.unwrap_or(false) {
        return Err(format!("「{}」已存在", name.trim()));
    }
    sftp.create_dir(path.as_str()).await.map_err(|error| describe(&error))?;
    Ok(path)
}

/// The directory holding `path`.
pub fn parent_dir(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) => "/",
        Some((parent, _)) => parent,
        None => ".",
    }
}

pub async fn rename(sftp: &SftpSession, from: &str, new_name: &str) -> Result<String, String> {
    let name = validate_name(new_name)?;
    let to = join(parent_dir(from), name);
    if to == from {
        return Ok(to);
    }
    if sftp.try_exists(to.as_str()).await.unwrap_or(false) {
        return Err(format!("「{name}」已存在，请换一个名称"));
    }
    sftp.rename(from, to.as_str()).await.map_err(|error| describe(&error))?;
    Ok(to)
}

/// Deletes a file, link or directory tree. Links are removed, never followed.
pub async fn remove(sftp: &SftpSession, path: &str) -> Result<(), String> {
    if matches!(path.trim_end_matches('/'), "" | "." | "..") {
        return Err("不能删除这个目录".into());
    }
    let metadata = sftp.symlink_metadata(path).await.map_err(|error| describe(&error))?;
    if metadata.file_type() != FileType::Dir {
        return sftp.remove_file(path).await.map_err(|error| describe(&error));
    }
    // Iterative post-order walk: (path, children listed?)
    let mut stack = vec![(path.to_string(), false, 0usize)];
    while let Some((current, listed, depth)) = stack.pop() {
        if listed {
            sftp.remove_dir(current.as_str()).await.map_err(|error| describe(&error))?;
            continue;
        }
        if depth > MAX_REMOVE_DEPTH {
            return Err("目录层级过深，已停止删除".into());
        }
        stack.push((current.clone(), true, depth));
        for entry in sftp.read_dir(current.as_str()).await.map_err(|error| describe(&error))? {
            let child = join(&current, &entry.file_name().to_string());
            if entry.file_type() == FileType::Dir {
                stack.push((child, false, depth + 1));
            } else {
                sftp.remove_file(child.as_str()).await.map_err(|error| describe(&error))?;
            }
        }
    }
    Ok(())
}

/// Reports bytes moved at most every 150 ms, plus once at the end.
pub struct Progress<'a> {
    pub total: Option<u64>,
    report: Box<dyn FnMut(u64, Option<u64>) + Send + 'a>,
    last: Option<Instant>,
}

impl<'a> Progress<'a> {
    pub fn new(report: impl FnMut(u64, Option<u64>) + Send + 'a) -> Self {
        Self { total: None, report: Box::new(report), last: None }
    }

    pub fn update(&mut self, done: u64, force: bool) {
        if force || self.last.is_none_or(|at| at.elapsed() >= Duration::from_millis(150)) {
            self.last = Some(Instant::now());
            (self.report)(done, self.total);
        }
    }
}

pub const CANCELLED: &str = "已取消";

pub fn partial_path(local: &Path) -> PathBuf {
    let name = local.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "download".into());
    local.with_file_name(format!(".{name}.bento-download"))
}

/// Streams a remote file to `local`, through a hidden partial file that is renamed at the end.
pub async fn download(sftp: &SftpSession, remote: &str, local: &Path, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
    let mut source = sftp.open(remote).await.map_err(|error| describe(&error))?;
    progress.total = source.metadata().await.ok().and_then(|metadata| metadata.size);
    let partial = partial_path(local);
    let copy = async {
        let mut target = tokio::fs::File::create(&partial).await.map_err(|error| format!("无法写入 {}：{error}", local.display()))?;
        let mut buffer = vec![0u8; CHUNK];
        let mut done = 0u64;
        progress.update(0, true);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.to_string());
            }
            let read = source.read(&mut buffer).await.map_err(|error| describe(&SftpError::from(error)))?;
            if read == 0 {
                break;
            }
            target.write_all(&buffer[..read]).await.map_err(|error| format!("写入本地文件失败：{error}"))?;
            done += read as u64;
            progress.update(done, false);
        }
        target.flush().await.map_err(|error| format!("写入本地文件失败：{error}"))?;
        target.sync_all().await.map_err(|error| format!("写入本地文件失败：{error}"))?;
        Ok(done)
    };
    let result = copy.await;
    let _ = source.close().await;
    match result {
        Ok(done) => {
            tokio::fs::rename(&partial, local).await.map_err(|error| format!("保存 {} 失败：{error}", local.display()))?;
            progress.update(done, true);
            Ok(done)
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&partial).await;
            Err(error)
        }
    }
}

/// Streams `local` to the remote path. A partly written remote file is removed on failure.
pub async fn upload(sftp: &SftpSession, local: &Path, remote: &str, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
    let mut source = tokio::fs::File::open(local).await.map_err(|error| format!("无法读取 {}：{error}", local.display()))?;
    let metadata = source.metadata().await.map_err(|error| format!("无法读取 {}：{error}", local.display()))?;
    if metadata.is_dir() {
        return Err("暂不支持上传文件夹，请选择文件".into());
    }
    progress.total = Some(metadata.len());
    let mut target = sftp.open_with_flags(remote, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
        .await.map_err(|error| describe(&error))?;
    let copy = async {
        let mut buffer = vec![0u8; CHUNK];
        let mut done = 0u64;
        progress.update(0, true);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.to_string());
            }
            let read = source.read(&mut buffer).await.map_err(|error| format!("读取本地文件失败：{error}"))?;
            if read == 0 {
                break;
            }
            target.write_all(&buffer[..read]).await.map_err(|error| describe(&SftpError::from(error)))?;
            done += read as u64;
            progress.update(done, false);
        }
        target.shutdown().await.map_err(|error| describe(&SftpError::from(error)))?;
        Ok(done)
    };
    let result = copy.await;
    let _ = target.close().await;
    match result {
        Ok(done) => {
            progress.update(done, true);
            Ok(done)
        }
        Err(error) => {
            if !is_disconnected(&error) {
                let _ = sftp.remove_file(remote).await;
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_and_validates_names() {
        assert_eq!(join("/", "etc"), "/etc");
        assert_eq!(join("/home/u", "a b"), "/home/u/a b");
        assert_eq!(join("/home/u/", "x"), "/home/u/x");
        assert_eq!(validate_name("  新建文件夹 ").unwrap(), "新建文件夹");
        for bad in ["", " ", ".", "..", "a/b", "a\0b"] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name(&"x".repeat(256)).is_err());
    }

    #[test]
    fn errors_are_friendly_and_flag_lost_connections() {
        use russh_sftp::protocol::Status;
        let status = |code, message: &str| SftpError::Status(Status { id: 1, status_code: code, error_message: message.into(), language_tag: "en".into() });
        assert!(describe(&status(StatusCode::PermissionDenied, "Permission denied")).contains("权限不足"));
        assert!(describe(&status(StatusCode::NoSuchFile, "No such file")).contains("不存在"));
        assert!(describe(&status(StatusCode::Failure, "Failure")).contains("已存在"));
        assert!(is_disconnected(&describe(&SftpError::IO("broken pipe".into()))));
        assert!(is_disconnected(&describe(&status(StatusCode::ConnectionLost, ""))));
        assert!(!is_disconnected(&describe(&SftpError::Timeout)));
    }

    #[test]
    fn typed_paths_expand_home() {
        assert_eq!(expand_remote_home("~", "/home/u"), "/home/u");
        assert_eq!(expand_remote_home("~/", "/home/u"), "/home/u/");
        assert_eq!(expand_remote_home(" ~/logs/a ", "/home/u/"), "/home/u/logs/a");
        assert_eq!(expand_remote_home("/etc", "/home/u"), "/etc");
        assert_eq!(expand_remote_home("~other", "/home/u"), "~other");
        assert!(validate_typed_path("etc").is_err());
        assert!(validate_typed_path("  ").is_err());
        assert!(validate_typed_path("~other").is_err());
        assert_eq!(validate_typed_path(" /var/log ").unwrap(), "/var/log");
        assert!(PERMISSION_DENIED.starts_with("权限不足"));
    }

    #[test]
    fn partial_download_is_hidden_next_to_target() {
        assert_eq!(partial_path(Path::new("/tmp/a.tar.gz")), Path::new("/tmp/.a.tar.gz.bento-download"));
    }

    #[test]
    fn connection_errors_are_friendly() {
        let refused = russh::Error::IO(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert!(connect_message(&refused, "h:22").contains("连接被拒绝"));
        assert!(connect_message(&russh::Error::ConnectionTimeout, "h").contains("超时"));
        let prompt = serde_json::to_value(Prompt::HostKey { host: "h".into(), key_type: "ssh-ed25519".into(), fingerprint: "SHA256:x".into() }).unwrap();
        assert_eq!(prompt["kind"], "hostKey");
        assert_eq!(prompt["keyType"], "ssh-ed25519");
        let passphrase = serde_json::to_value(Prompt::Passphrase { key_path: "~/.ssh/id".into(), message: None }).unwrap();
        assert_eq!(passphrase["kind"], "passphrase");
        assert_eq!(passphrase["keyPath"], "~/.ssh/id");
    }

    /// A changed host key against a real sshd (same `BENTO_SFTP_TEST` as below): shown with the
    /// old record, replaced only with the confirmed fingerprint, blocked by a read-only file.
    #[test]
    fn live_changed_host_key() {
        let Ok(spec) = std::env::var("BENTO_SFTP_TEST") else { return };
        let parts: Vec<&str> = spec.splitn(5, ':').collect();
        let [address, port, user, key, dir] = parts[..] else { panic!("bad BENTO_SFTP_TEST") };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let known = PathBuf::from(dir).join("known_hosts_changed");
            let global = PathBuf::from(dir).join("known_hosts_global");
            let _ = std::fs::remove_file(known.with_file_name("known_hosts_changed.old"));
            let name = super::super::host_key::host_port(address, port.parse().unwrap());
            let old = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHM3CIpc3X3wVUY8EJeFXDrYbvgCwwhxardbrn6rgvJD";
            std::fs::write(&known, format!("other.example.com {old}\n{name} {old}\n")).unwrap();
            std::fs::write(&global, "").unwrap();
            let host = SshHost {
                id: "t".into(), name: "t".into(), address: address.into(), port: port.parse().unwrap(), username: user.into(),
                auth: AuthMethod::Key, key_path: Some(key.into()), config_alias: None, group: None,
            };
            let request = |replace: Option<String>| ConnectRequest {
                host: host.clone(), password: None, passphrase: None, trust_fingerprint: None, replace_fingerprint: replace,
                known_hosts: vec![known.clone(), global.clone()], home: None, local_user: user.into(), use_agent: false,
            };
            let Outcome::Prompt(Prompt::HostKeyChanged { fingerprint, records, can_trust, key_type, .. }) = connect(request(None)).await.unwrap()
                else { panic!("expected a changed host key prompt") };
            assert!(can_trust);
            assert_eq!(key_type, "ED25519");
            assert_eq!((records.len(), records[0].line, records[0].editable), (1, 2, true));
            assert_ne!(records[0].fingerprint, fingerprint);
            // The trusted-new-host answer never replaces a changed key, nor does a wrong fingerprint.
            assert!(matches!(connect(ConnectRequest { trust_fingerprint: Some(fingerprint.clone()), ..request(None) }).await.unwrap(), Outcome::Prompt(Prompt::HostKeyChanged { .. })));
            assert!(matches!(connect(request(Some("SHA256:wrong".into()))).await.unwrap(), Outcome::Prompt(Prompt::HostKeyChanged { .. })));
            assert!(std::fs::read_to_string(&known).unwrap().contains(&format!("{name} {old}")), "nothing changed yet");
            let Outcome::Connected(session) = connect(request(Some(fingerprint.clone()))).await.unwrap() else { panic!("not connected") };
            session.close().await;
            let text = std::fs::read_to_string(&known).unwrap();
            assert!(text.starts_with("other.example.com"), "other hosts stay");
            assert!(!text.contains(&format!("{name} {old}")));
            assert!(known.with_file_name("known_hosts_changed.old").exists(), "ssh-keygen -R backup");
            let Outcome::Connected(session) = connect(request(None)).await.unwrap() else { panic!("replaced key must connect") };
            session.close().await;
            // A conflicting record in a file Bento does not change: explained, never replaced.
            std::fs::write(&known, "").unwrap();
            std::fs::write(&global, format!("{name} {old}\n")).unwrap();
            let Outcome::Prompt(Prompt::HostKeyChanged { can_trust, note, records, .. }) = connect(request(Some(fingerprint.clone()))).await.unwrap()
                else { panic!("expected a changed host key prompt") };
            assert!(!can_trust && !records[0].editable);
            assert!(note.unwrap().contains("known_hosts_global"));
            for file in [&known, &global] { let _ = std::fs::remove_file(file); }
            let _ = std::fs::remove_file(known.with_file_name("known_hosts_changed.old"));
        });
    }

    /// End-to-end check against a real sshd. Runs only when `BENTO_SFTP_TEST` is set to
    /// `host:port:user:private_key:work_dir`, e.g. a throwaway user-level sshd on 127.0.0.1.
    /// `work_dir` must be writable both locally (known_hosts) and on the server (test files).
    #[test]
    fn live_sftp_round_trip() {
        let Ok(spec) = std::env::var("BENTO_SFTP_TEST") else { return };
        let parts: Vec<&str> = spec.splitn(5, ':').collect();
        let [address, port, user, key, dir] = parts[..] else { panic!("bad BENTO_SFTP_TEST") };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let known = PathBuf::from(dir).join("known_hosts");
            let _ = std::fs::remove_file(&known);
            let host = SshHost {
                id: "t".into(), name: "t".into(), address: address.into(), port: port.parse().unwrap(), username: user.into(),
                auth: AuthMethod::Key, key_path: Some(key.into()), config_alias: None, group: None,
            };
            let request = |trust: Option<String>| ConnectRequest {
                host: host.clone(), password: None, passphrase: None, trust_fingerprint: trust, replace_fingerprint: None,
                known_hosts: vec![known.clone()], home: None, local_user: user.into(), use_agent: false,
            };
            // Unknown host: asks, then remembers once trusted.
            let fingerprint = match connect(request(None)).await.unwrap() {
                Outcome::Prompt(Prompt::HostKey { fingerprint, .. }) => fingerprint,
                _ => panic!("expected a host key prompt"),
            };
            assert!(matches!(connect(request(Some("SHA256:wrong".into()))).await.unwrap(), Outcome::Prompt(Prompt::HostKey { .. })));
            let Outcome::Connected(session) = connect(request(Some(fingerprint))).await.unwrap() else { panic!("not connected") };
            let Outcome::Connected(again) = connect(request(None)).await.unwrap() else { panic!("known host must connect") };
            again.close().await;

            let sftp = &session.sftp;
            assert!(session.home.starts_with('/'));
            let root = join(dir, &format!("bento-sftp-test-{}", std::process::id()));
            let _ = remove(sftp, &root).await;
            sftp.create_dir(root.as_str()).await.unwrap();
            let folder = mkdir(sftp, &root, "子目录").await.unwrap();
            assert!(mkdir(sftp, &root, "子目录").await.unwrap_err().contains("已存在"));

            let local_dir = std::env::temp_dir().join(format!("bento-sftp-local-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&local_dir);
            std::fs::create_dir_all(&local_dir).unwrap();
            let original = local_dir.join("payload.bin");
            let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
            std::fs::write(&original, &data).unwrap();
            let cancel = AtomicBool::new(false);
            let mut reports = 0;
            let remote_file = join(&folder, "payload.bin");
            let sent = upload(sftp, &original, &remote_file, &cancel, &mut Progress::new(|_, total| { reports += 1; assert_eq!(total, Some(3_000_000)); })).await.unwrap();
            assert_eq!(sent, 3_000_000);
            assert!(reports >= 2);

            let listing = list(sftp, &root).await.unwrap();
            assert_eq!(listing.entries.iter().map(|e| (e.name.as_str(), e.kind)).collect::<Vec<_>>(), [("子目录", "dir")]);
            let inner = list(sftp, &folder).await.unwrap();
            assert_eq!(inner.entries[0].size, Some(3_000_000));

            let renamed = rename(sftp, &remote_file, "renamed.bin").await.unwrap();
            assert!(renamed.ends_with("/子目录/renamed.bin"));
            let copy = local_dir.join("copy.bin");
            let received = download(sftp, &renamed, &copy, &cancel, &mut Progress::new(|_, _| {})).await.unwrap();
            assert_eq!(received, 3_000_000);
            assert_eq!(std::fs::read(&copy).unwrap(), data);

            cancel.store(true, Ordering::Relaxed);
            let cancelled = local_dir.join("cancelled.bin");
            assert_eq!(download(sftp, &renamed, &cancelled, &cancel, &mut Progress::new(|_, _| {})).await.unwrap_err(), CANCELLED);
            assert!(!cancelled.exists() && !partial_path(&cancelled).exists());
            let partial_remote = join(&root, "partial.bin");
            assert_eq!(upload(sftp, &original, &partial_remote, &cancel, &mut Progress::new(|_, _| {})).await.unwrap_err(), CANCELLED);
            assert!(!sftp.try_exists(partial_remote.as_str()).await.unwrap());

            assert!(list(sftp, &join(&root, "missing")).await.unwrap_err().contains("不存在"));
            remove(sftp, &root).await.unwrap();
            assert!(!sftp.try_exists(root.as_str()).await.unwrap());
            session.close().await;
            let _ = std::fs::remove_dir_all(&local_dir);

            // Auto: the default key in ~/.ssh is found without any setting.
            let fake_home = PathBuf::from(dir).join(format!("home-{}", std::process::id()));
            std::fs::create_dir_all(fake_home.join(".ssh")).unwrap();
            std::fs::copy(key, fake_home.join(".ssh/id_ed25519")).unwrap();
            let auto = ConnectRequest { host: SshHost { auth: AuthMethod::Auto, key_path: None, ..host.clone() }, home: Some(fake_home.clone()), ..request(None) };
            let Outcome::Connected(session) = connect(auto).await.unwrap() else { panic!("default key not used") };
            session.close().await;
            // A passphrase-protected key (`<key>_enc`, passphrase "bento-pass") asks for it.
            let encrypted = format!("{key}_enc");
            if Path::new(&encrypted).exists() {
                let with = |passphrase: Option<&str>| ConnectRequest {
                    host: SshHost { key_path: Some(encrypted.clone()), ..host.clone() },
                    passphrase: passphrase.map(str::to_string), ..request(None)
                };
                assert!(matches!(connect(with(None)).await.unwrap(), Outcome::Prompt(Prompt::Passphrase { message: None, .. })));
                assert!(matches!(connect(with(Some("wrong"))).await.unwrap(), Outcome::Prompt(Prompt::Passphrase { message: Some(_), .. })));
                let Outcome::Connected(session) = connect(with(Some("bento-pass"))).await.unwrap() else { panic!("passphrase rejected") };
                assert_eq!(session.secrets.passphrase.as_deref(), Some("bento-pass"));
                session.close().await;
            }
            let _ = std::fs::remove_dir_all(&fake_home);
            // A wrong user is refused with a readable message.
            let stranger = ConnectRequest { host: SshHost { username: "no-such-user-bento".into(), ..host.clone() }, ..request(None) };
            match connect(stranger).await { Err(error) => assert!(error.contains("认证失败"), "{error}"), Ok(_) => panic!("wrong user accepted") }
            // Nothing listening: refused quickly.
            let closed = ConnectRequest { host: SshHost { port: 1, ..host.clone() }, ..request(None) };
            match connect(closed).await { Err(error) => assert!(error.contains("连接被拒绝"), "{error}"), Ok(_) => panic!() }

            // A changed key for the same host is not accepted; the user is shown both keys.
            std::fs::write(&known, format!("[{address}]:{port} ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHM3CIpc3X3wVUY8EJeFXDrYbvgCwwhxardbrn6rgvJD\n")).unwrap();
            assert!(matches!(connect(request(None)).await, Ok(Outcome::Prompt(Prompt::HostKeyChanged { .. }))), "changed key accepted");
        });
    }
}
