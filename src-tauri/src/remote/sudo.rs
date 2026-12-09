//! Root access for the file view: `sudo` run on an exec channel of the same SSH connection.
//!
//! Every command line is built here from fixed scripts and single-quoted arguments, so a path can
//! never be read as shell syntax. Commands run as `env LC_ALL=C sudo …` (English messages that can
//! be recognised, and `env` works in any login shell). A host whose sudo needs no password runs
//! `sudo -n`; otherwise `sudo -S -k -p ''` reads the password from the first line of stdin. `-k`
//! makes sudo ask every time, so that line is always consumed by sudo and never reaches the
//! command (a cached sudo ticket would otherwise let it leak into a file written with `tee`).

use super::sftp::{join, sort_entries, Entry, Listing, Progress, CANCELLED};
use super::text::{self, MAX_EDIT_BYTES};
use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PREFIX: &str = "env LC_ALL=C sudo";
const MAX_STDERR: usize = 64 * 1024;
const MAX_LISTING: usize = 32 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;
/// A command that produces nothing for this long is given up on.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How sudo is authorised on a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    /// NOPASSWD: `sudo -n`.
    NoPassword,
    /// The user's sudo password, sent on stdin.
    Password(String),
}

/// POSIX shell single quoting: `it's` becomes `'it'\''s'`. Safe for any text without NUL.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// A remote path a sudo command may take: absolute, without NUL.
pub fn checked_path(path: &str) -> Result<&str, String> {
    if !path.starts_with('/') {
        return Err("sudo 操作需要绝对路径".into());
    }
    if path.contains('\0') {
        return Err("路径无效".into());
    }
    Ok(path)
}

/// Paths `rm -rf` must never be given: `/`, or anything with `.` / `..` components.
pub fn removable(path: &str) -> Result<&str, String> {
    let path = checked_path(path)?;
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|part| *part == "." || *part == "..") {
        return Err("不能删除这个目录".into());
    }
    Ok(path)
}

fn sudo_line(auth: &Auth, program_and_args: &str) -> String {
    match auth {
        Auth::NoPassword => format!("{PREFIX} -n -- {program_and_args}"),
        Auth::Password(_) => format!("{PREFIX} -S -k -p '' -- {program_and_args}"),
    }
}

/// `sudo … sh -c '<script>' sh <args>`: the script is fixed, the arguments arrive as $1, $2.
fn script_line(auth: &Auth, script: &str, args: &[&str]) -> String {
    let mut line = format!("sh -c {} sh", quote(script));
    for arg in args {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    sudo_line(auth, &line)
}

/// Bytes sent before the command's own input: the password line, when there is one.
pub fn stdin_prefix(auth: &Auth) -> Result<Vec<u8>, String> {
    match auth {
        Auth::NoPassword => Ok(Vec::new()),
        Auth::Password(password) if password.contains(['\n', '\r', '\0']) => Err("sudo 密码不能包含换行".into()),
        Auth::Password(password) => Ok(format!("{password}\n").into_bytes()),
    }
}

/// Succeeds only when sudo needs no password (cached tickets are ignored).
pub fn probe_line() -> String {
    format!("{PREFIX} -n -k true")
}

/// Checks a password: `true` under `sudo -S -k`.
pub fn check_line(auth: &Auth) -> String {
    sudo_line(auth, "true")
}

const MARK: &str = "bento-sudo:";

const LIST_SCRIPT: &str = r#"if [ ! -d "$1" ]; then
  if [ -e "$1" ]; then echo "bento-sudo:notdir" >&2; else echo "bento-sudo:missing" >&2; fi
  exit 3
fi
cd "$1" || exit 2
pwd -P || exit 2
if find . -mindepth 1 -maxdepth 1 -printf '%y %Y %s %T@ %m %P\0' 2>/dev/null; then exit 0; fi
printf '\001ls\n'
exec ls -lan"#;

const READ_SCRIPT: &str = r#"if [ ! -e "$1" ] && [ ! -L "$1" ]; then echo "bento-sudo:missing" >&2; exit 3; fi
if [ -d "$1" ]; then echo "bento-sudo:dir" >&2; exit 3; fi
if [ ! -f "$1" ]; then echo "bento-sudo:special" >&2; exit 3; fi
if [ -n "$2" ]; then wc -c < "$1" | tr -d ' '; fi
exec cat -- "$1""#;

const EXISTS_SCRIPT: &str = r#"if [ -e "$1" ] || [ -L "$1" ]; then exit 0; fi
exit 1"#;

const MKDIR_SCRIPT: &str = r#"if [ -e "$1" ] || [ -L "$1" ]; then echo "bento-sudo:exists" >&2; exit 3; fi
exec mkdir -- "$1""#;

const RENAME_SCRIPT: &str = r#"if [ -e "$2" ] || [ -L "$2" ]; then echo "bento-sudo:exists" >&2; exit 3; fi
exec mv -- "$1" "$2""#;

/// Moves an uploaded temporary file into place. An existing target is rewritten in place so it
/// keeps its owner and mode; a new file is renamed (and belongs to root).
const COMMIT_SCRIPT: &str = r#"if [ -e "$2" ]; then cat -- "$1" > "$2" && exec rm -f -- "$1"; fi
exec mv -- "$1" "$2""#;

pub fn list_line(auth: &Auth, dir: &str) -> Result<String, String> {
    Ok(script_line(auth, LIST_SCRIPT, &[checked_path(dir)?]))
}

/// `with_size`: the first stdout line is the byte count (for download progress).
pub fn read_line(auth: &Auth, path: &str, with_size: bool) -> Result<String, String> {
    Ok(script_line(auth, READ_SCRIPT, &[checked_path(path)?, if with_size { "1" } else { "" }]))
}

pub fn exists_line(auth: &Auth, path: &str) -> Result<String, String> {
    Ok(script_line(auth, EXISTS_SCRIPT, &[checked_path(path)?]))
}

/// `tee` writes through to the existing file, keeping its owner, mode and any symlink.
pub fn write_line(auth: &Auth, path: &str) -> Result<String, String> {
    Ok(format!("{} > /dev/null", sudo_line(auth, &format!("tee -- {}", quote(checked_path(path)?)))))
}

pub fn mkdir_line(auth: &Auth, path: &str) -> Result<String, String> {
    Ok(script_line(auth, MKDIR_SCRIPT, &[checked_path(path)?]))
}

pub fn rename_line(auth: &Auth, from: &str, to: &str) -> Result<String, String> {
    Ok(script_line(auth, RENAME_SCRIPT, &[checked_path(from)?, checked_path(to)?]))
}

pub fn remove_line(auth: &Auth, path: &str) -> Result<String, String> {
    Ok(sudo_line(auth, &format!("rm -rf -- {}", quote(removable(path)?))))
}

pub fn commit_line(auth: &Auth, temp: &str, target: &str) -> Result<String, String> {
    Ok(script_line(auth, COMMIT_SCRIPT, &[checked_path(temp)?, checked_path(target)?]))
}

/// The path is absolute (never read as an option), so no `--` is needed, which BSD chmod would
/// take for a file name after the mode.
pub fn chmod_line(auth: &Auth, path: &str, mode: u32) -> Result<String, String> {
    Ok(sudo_line(auth, &format!("chmod {:o} {}", mode & 0o7777, quote(checked_path(path)?))))
}

pub fn discard_line(auth: &Auth, path: &str) -> Result<String, String> {
    Ok(sudo_line(auth, &format!("rm -f -- {}", quote(checked_path(path)?))))
}

/// Why a sudo command failed, read from its exit status and (C locale) stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The password was missing or wrong.
    Password,
    /// The account may not use sudo.
    NotAllowed,
    NoSudo,
    NeedsTerminal,
    Other(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::Password => "sudo 密码不正确".into(),
            Failure::NotAllowed => "当前登录账号没有 sudo 权限（不在 sudoers 中，或不允许执行此命令）".into(),
            Failure::NoSudo => "服务器上没有 sudo 命令".into(),
            Failure::NeedsTerminal => "服务器的 sudo 设置要求在终端中输入（requiretty），文件管理无法使用 sudo，请改用 SSH 终端".into(),
            Failure::Other(message) => message.clone(),
        }
    }
}

pub fn classify(status: Option<u32>, stderr: &str) -> Failure {
    let text = stderr.to_ascii_lowercase();
    let has = |needle: &str| text.contains(needle);
    if has("incorrect password") || has("sorry, try again") || has("no password was provided") || has("a password is required") {
        return Failure::Password;
    }
    if has("not in the sudoers") || has("is not allowed to") || has("may not run sudo") || has("not allowed to execute") {
        return Failure::NotAllowed;
    }
    if has("a terminal is required") || has("no tty present") || has("must have a tty") {
        return Failure::NeedsTerminal;
    }
    if status == Some(127) && (has("sudo: not found") || has("sudo: command not found") || has("no such file") && has("sudo")) {
        return Failure::NoSudo;
    }
    let message = if has(&format!("{MARK}missing")) || has("no such file or directory") {
        "文件或目录不存在，可能已被删除或改名".to_string()
    } else if has(&format!("{MARK}exists")) {
        "目标已存在，请换一个名称".to_string()
    } else if has(&format!("{MARK}dir")) {
        "这是一个文件夹，不能在编辑器中打开".to_string()
    } else if has(&format!("{MARK}special")) {
        "这不是普通文件".to_string()
    } else if has(&format!("{MARK}notdir")) || has("not a directory") {
        "这不是文件夹".to_string()
    } else if has("read-only file system") {
        "文件系统是只读的，无法写入".to_string()
    } else if has("no space left") {
        "磁盘空间不足".to_string()
    } else if has("permission denied") || has("operation not permitted") {
        "以 root 身份执行也被拒绝（可能受只读挂载、文件属性或安全策略限制）".to_string()
    } else {
        let line = stderr.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
        let line: String = line.chars().take(200).collect();
        match (line.is_empty(), status) {
            (true, Some(code)) => format!("sudo 操作失败（退出码 {code}）"),
            (true, None) => "sudo 操作失败".to_string(),
            (false, _) => format!("sudo 操作失败：{line}"),
        }
    };
    Failure::Other(message)
}

/// The text of a failed command, for an error shown to the user.
pub fn failure_message(status: Option<u32>, stderr: &[u8]) -> String {
    classify(status, &String::from_utf8_lossy(stderr)).message()
}

fn kind_and_mode(kind: char, target: char, octal: &str) -> (&'static str, bool, Option<u32>) {
    let bits = u32::from_str_radix(octal, 8).ok();
    let (kind, link, type_bits) = match kind {
        'd' => ("dir", false, 0o040000),
        'f' => ("file", false, 0o100000),
        'l' => (if target == 'd' { "dir" } else { "link" }, true, 0o120000),
        _ => ("other", false, 0),
    };
    (kind, link, bits.map(|bits| bits | type_bits))
}

/// `drwxr-xr-x` → permission bits.
fn mode_from_text(text: &str) -> Option<u32> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 10 {
        return None;
    }
    let mut mode = 0u32;
    for (index, c) in chars[1..10].iter().enumerate() {
        let bit = 1 << (8 - index);
        match (index % 3, c) {
            (_, '-') => {}
            (2, 's') | (2, 't') => mode |= bit | if index == 2 { 0o4000 } else if index == 5 { 0o2000 } else { 0o1000 },
            (2, 'S') | (2, 'T') => mode |= if index == 2 { 0o4000 } else if index == 5 { 0o2000 } else { 0o1000 },
            _ => mode |= bit,
        }
    }
    Some(mode)
}

fn parse_ls(dir: &str, body: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    for line in body.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 9 || fields[0] == "total" {
            continue;
        }
        let mode_text = fields[0];
        // mode links uid gid size month day time|year name…
        let Some(name_start) = nth_field_offset(line, 8) else { continue };
        let mut name = &line[name_start..];
        let type_char = mode_text.chars().next().unwrap_or('-');
        if type_char == 'l' {
            if let Some((link_name, _)) = name.split_once(" -> ") {
                name = link_name;
            }
        }
        if name == "." || name == ".." || name.is_empty() {
            continue;
        }
        let (kind, link, type_bits) = match type_char {
            'd' => ("dir", false, 0o040000),
            '-' => ("file", false, 0o100000),
            'l' => ("link", true, 0o120000),
            _ => ("other", false, 0),
        };
        entries.push(Entry {
            name: name.to_string(),
            path: join(dir, name),
            kind,
            link,
            size: fields[4].parse().ok(),
            modified: None,
            permissions: mode_from_text(mode_text).map(|mode| mode | type_bits),
        });
    }
    entries
}

/// Byte offset of the `n`th (0-based) whitespace-separated field of `line`.
fn nth_field_offset(line: &str, n: usize) -> Option<usize> {
    let mut count = 0;
    let mut in_field = false;
    for (offset, c) in line.char_indices() {
        if c.is_whitespace() {
            in_field = false;
        } else if !in_field {
            if count == n {
                return Some(offset);
            }
            count += 1;
            in_field = true;
        }
    }
    None
}

/// Parses what [`LIST_SCRIPT`] prints: the canonical directory, then NUL-terminated
/// `type target size mtime mode name` records from find, or `\x01ls` and `ls -lan` output.
pub fn parse_listing(output: &[u8]) -> Result<Listing, String> {
    let text = String::from_utf8_lossy(output);
    let (dir, body) = text.split_once('\n').ok_or("sudo 列目录的输出无法识别")?;
    let dir = dir.to_string();
    if !dir.starts_with('/') {
        return Err("sudo 列目录的输出无法识别".into());
    }
    let mut entries = if let Some(rest) = body.strip_prefix("\u{1}ls\n") {
        parse_ls(&dir, rest)
    } else {
        body.split('\0').filter(|record| !record.is_empty()).filter_map(|record| {
            let mut parts = record.splitn(6, ' ');
            let (kind, target, size, mtime, mode, name) =
                (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            if name.is_empty() {
                return None;
            }
            let (kind, link, permissions) = kind_and_mode(kind.chars().next()?, target.chars().next().unwrap_or('N'), mode);
            Some(Entry {
                name: name.to_string(),
                path: join(&dir, name),
                kind,
                link,
                size: size.parse().ok(),
                modified: mtime.split('.').next().and_then(|seconds| seconds.parse().ok()),
                permissions,
            })
        }).collect()
    };
    sort_entries(&mut entries);
    Ok(Listing { path: dir, entries })
}

/// What a finished command left.
#[derive(Debug, Default)]
pub struct Output {
    pub status: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// More stdout than `limit` arrived; the command was stopped.
    pub truncated: bool,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.status == Some(0)
    }

    pub fn into_result(self) -> Result<Output, String> {
        if self.ok() { Ok(self) } else { Err(failure_message(self.status, &self.stderr)) }
    }
}

/// Sends `input`, then reads until the channel closes. stdout beyond `limit` stops the command.
/// `sink` receives stdout instead of buffering it when given.
pub async fn run(
    channel: Channel<Msg>, input: &[u8], limit: usize, mut sink: Option<&mut (dyn FnMut(&[u8]) -> Result<(), String> + Send)>,
    cancel: Option<&AtomicBool>,
) -> Result<Output, String> {
    let (mut reader, writer) = channel.split();
    let send = async {
        let mut stream = writer.make_writer();
        // A command that exits early (a refused password) closes the channel; that shows in its status.
        let _ = stream.write_all(input).await;
        let _ = stream.flush().await;
        let _ = writer.eof().await;
    };
    let receive = async {
        let mut output = Output::default();
        let mut sink_error = None;
        loop {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
                return Err(CANCELLED.to_string());
            }
            let message = match tokio::time::timeout(IDLE_TIMEOUT, reader.wait()).await {
                Err(_) => return Err("服务器长时间没有响应，sudo 操作已停止".to_string()),
                Ok(None) => break,
                Ok(Some(message)) => message,
            };
            match message {
                ChannelMsg::Data { data } => {
                    if output.truncated || sink_error.is_some() {
                        continue;
                    }
                    match sink.as_mut() {
                        Some(sink) => if let Err(error) = (**sink)(&data) { sink_error = Some(error); },
                        None if output.stdout.len() + data.len() > limit => output.truncated = true,
                        None => output.stdout.extend_from_slice(&data),
                    }
                    if output.truncated || sink_error.is_some() {
                        break;
                    }
                }
                ChannelMsg::ExtendedData { data, ext: 1 } if output.stderr.len() < MAX_STDERR => output.stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => output.status = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        if let Some(error) = sink_error {
            return Err(error);
        }
        Ok(output)
    };
    let ((), output) = tokio::join!(send, receive);
    output
}

/// The steps the file view runs as root. `Opener` opens an exec channel for a command line.
pub trait Opener {
    fn open(&self, command: String) -> impl std::future::Future<Output = Result<Channel<Msg>, String>> + Send;
}

pub struct Sudo<'a, O: Opener> {
    pub opener: &'a O,
    pub auth: Auth,
}

impl<O: Opener + Sync> Sudo<'_, O> {
    async fn exec(&self, line: String, input: &[u8], limit: usize) -> Result<Output, String> {
        let mut stdin = stdin_prefix(&self.auth)?;
        stdin.extend_from_slice(input);
        let channel = self.opener.open(line).await?;
        run(channel, &stdin, limit, None, None).await
    }

    /// Checks that sudo works with this authorisation.
    pub async fn check(&self) -> Result<(), Failure> {
        // NOPASSWD is probed with -k, so a sudo ticket cached by a terminal does not count.
        let line = if self.auth == Auth::NoPassword { probe_line() } else { check_line(&self.auth) };
        let output = self.exec(line, &[], 1024).await.map_err(Failure::Other)?;
        if output.ok() { Ok(()) } else { Err(classify(output.status, &String::from_utf8_lossy(&output.stderr))) }
    }

    pub async fn list(&self, dir: &str) -> Result<Listing, String> {
        let output = self.exec(list_line(&self.auth, dir)?, &[], MAX_LISTING).await?;
        if output.truncated {
            return Err("目录中的文件太多，无法显示".into());
        }
        parse_listing(&output.into_result()?.stdout)
    }

    /// Reads a whole file of at most `MAX_EDIT_BYTES`.
    pub async fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let output = self.exec(read_line(&self.auth, path, false)?, &[], MAX_EDIT_BYTES as usize).await?;
        if output.truncated {
            return Err(text::too_large_message(MAX_EDIT_BYTES + 1));
        }
        Ok(output.into_result()?.stdout)
    }

    pub async fn exists(&self, path: &str) -> Result<bool, String> {
        let output = self.exec(exists_line(&self.auth, path)?, &[], 1024).await?;
        match output.status {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            status => Err(failure_message(status, &output.stderr)),
        }
    }

    pub async fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.exec(write_line(&self.auth, path)?, data, 1024).await?.into_result().map(|_| ())
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.exec(mkdir_line(&self.auth, path)?, &[], 1024).await?.into_result().map(|_| ())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        self.exec(rename_line(&self.auth, from, to)?, &[], 1024).await?.into_result().map(|_| ())
    }

    pub async fn chmod(&self, path: &str, mode: u32) -> Result<(), String> {
        self.exec(chmod_line(&self.auth, path, mode)?, &[], 1024).await?.into_result().map(|_| ())
    }

    pub async fn remove(&self, path: &str) -> Result<(), String> {
        self.exec(remove_line(&self.auth, path)?, &[], 1024).await?.into_result().map(|_| ())
    }

    /// Streams a remote file to `local` through a hidden partial file.
    pub async fn download(&self, remote: &str, local: &Path, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        let partial = super::sftp::partial_path(local);
        let mut file = std::fs::File::create(&partial).map_err(|error| format!("无法写入 {}：{error}", local.display()))?;
        let mut done = 0u64;
        let mut header = Some(Vec::new());
        progress.update(0, true);
        let channel = self.opener.open(read_line(&self.auth, remote, true)?).await;
        let result = match channel {
            Err(error) => Err(error),
            Ok(channel) => {
                let stdin = stdin_prefix(&self.auth)?;
                let mut sink = |mut data: &[u8]| -> Result<(), String> {
                    use std::io::Write;
                    if let Some(buffer) = header.as_mut() {
                        // The first line is the size.
                        match data.iter().position(|byte| *byte == b'\n') {
                            Some(end) => {
                                buffer.extend_from_slice(&data[..end]);
                                progress.total = String::from_utf8_lossy(buffer).trim().parse().ok();
                                header = None;
                                data = &data[end + 1..];
                            }
                            None => {
                                buffer.extend_from_slice(data);
                                return Ok(());
                            }
                        }
                    }
                    file.write_all(data).map_err(|error| format!("写入本地文件失败：{error}"))?;
                    done += data.len() as u64;
                    progress.update(done, false);
                    Ok(())
                };
                run(channel, &stdin, usize::MAX, Some(&mut sink), Some(cancel)).await.and_then(Output::into_result)
            }
        };
        let result = result.and_then(|_| {
            file.sync_all().map_err(|error| format!("写入本地文件失败：{error}"))?;
            drop(file);
            std::fs::rename(&partial, local).map_err(|error| format!("保存 {} 失败：{error}", local.display()))
        });
        match result {
            Ok(()) => {
                progress.update(done, true);
                Ok(done)
            }
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                Err(error)
            }
        }
    }

    /// Uploads `local` to a hidden temporary file next to `remote` and then moves it into place,
    /// so a cancelled upload never leaves a half-written target. Overwriting keeps the existing
    /// file's owner and mode; a new file belongs to root.
    pub async fn upload(&self, local: &Path, remote: &str, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        let mut source = tokio::fs::File::open(local).await.map_err(|error| format!("无法读取 {}：{error}", local.display()))?;
        let metadata = source.metadata().await.map_err(|error| format!("无法读取 {}：{error}", local.display()))?;
        if metadata.is_dir() {
            return Err("暂不支持上传文件夹，请选择文件".into());
        }
        progress.total = Some(metadata.len());
        let tag = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        let temp = text::temp_sibling(remote, &tag).ok_or("路径无效")?;
        let channel = self.opener.open(write_line(&self.auth, &temp)?).await?;
        let (mut reader, writer) = channel.split();
        let stdin = stdin_prefix(&self.auth)?;
        let send = async {
            let mut stream = writer.make_writer();
            if stream.write_all(&stdin).await.is_err() {
                return Ok(None);
            }
            let mut buffer = vec![0u8; CHUNK];
            let mut done = 0u64;
            progress.update(0, true);
            loop {
                if cancel.load(Ordering::Relaxed) {
                    // EOF ends tee; the temporary file is removed below.
                    let _ = writer.eof().await;
                    return Err(CANCELLED.to_string());
                }
                let read = match source.read(&mut buffer).await {
                    Ok(read) => read,
                    Err(error) => {
                        let _ = writer.eof().await;
                        return Err(format!("读取本地文件失败：{error}"));
                    }
                };
                if read == 0 {
                    break;
                }
                // A refused password ends the command; its status explains why.
                if stream.write_all(&buffer[..read]).await.is_err() {
                    return Ok(None);
                }
                done += read as u64;
                progress.update(done, false);
            }
            let _ = stream.flush().await;
            let _ = writer.eof().await;
            Ok(Some(done))
        };
        let receive = async {
            let mut output = Output::default();
            while let Some(message) = reader.wait().await {
                match message {
                    ChannelMsg::ExtendedData { data, ext: 1 } if output.stderr.len() < MAX_STDERR => output.stderr.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => output.status = Some(exit_status),
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            output
        };
        let (sent, output) = tokio::join!(send, receive);
        let sent = match sent {
            Ok(Some(done)) if output.ok() => Ok(done),
            Ok(_) => Err(failure_message(output.status, &output.stderr)),
            Err(error) => Err(error),
        };
        let result = match sent {
            Ok(done) => match self.exec(commit_line(&self.auth, &temp, remote)?, &[], 1024).await.and_then(Output::into_result) {
                Ok(_) => Ok(done),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        match result {
            Ok(done) => {
                progress.update(done, true);
                Ok(done)
            }
            Err(error) => {
                if !super::sftp::is_disconnected(&error) {
                    let _ = self.exec(discard_line(&self.auth, &temp)?, &[], 1024).await;
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_any_path() {
        assert_eq!(quote("/etc/nginx"), "'/etc/nginx'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        // Round trip through a real shell: every hostile name reaches the program unchanged.
        let names = ["a b", "it's", "$(touch pwned)", "`id`", "a;rm -rf x", "-rf", "新建 文件\n第二行", "\\'\"*?[]{}~!#&|<>"];
        for name in names {
            let output = std::process::Command::new("sh").arg("-c").arg(format!("printf %s {}", quote(name))).output().unwrap();
            assert_eq!(String::from_utf8(output.stdout).unwrap(), name);
        }
    }

    #[test]
    fn paths_must_be_absolute_and_removals_safe() {
        assert!(checked_path("relative").is_err());
        assert!(checked_path("~/x").is_err());
        assert!(checked_path("/a\0b").is_err());
        assert_eq!(checked_path("/etc").unwrap(), "/etc");
        for bad in ["/", "//", "/a/../", "/a/./b", "/.."] {
            assert!(removable(bad).is_err(), "{bad:?}");
        }
        assert!(removable("/var/www/old site").is_ok());
    }

    #[test]
    fn command_lines_quote_every_argument() {
        let pw = Auth::Password("p".into());
        let line = remove_line(&Auth::NoPassword, "/srv/a'b; rm -rf /").unwrap();
        assert_eq!(line, r"env LC_ALL=C sudo -n -- rm -rf -- '/srv/a'\''b; rm -rf /'");
        assert_eq!(write_line(&pw, "/etc/hosts").unwrap(), "env LC_ALL=C sudo -S -k -p '' -- tee -- '/etc/hosts' > /dev/null");
        assert!(rename_line(&pw, "/a", "/b c").unwrap().ends_with("sh '/a' '/b c'"));
        assert!(list_line(&pw, "/root").unwrap().starts_with("env LC_ALL=C sudo -S -k -p '' -- sh -c 'if [ ! -d \"$1\" ]"));
        assert!(list_line(&pw, "/root").unwrap().ends_with("ls -lan' sh '/root'"));
        assert_eq!(probe_line(), "env LC_ALL=C sudo -n -k true");
        assert_eq!(stdin_prefix(&pw).unwrap(), b"p\n");
        assert!(stdin_prefix(&Auth::NoPassword).unwrap().is_empty());
        assert!(stdin_prefix(&Auth::Password("a\nb".into())).is_err());
        assert!(mkdir_line(&pw, "x").is_err());
    }

    #[test]
    fn failures_are_recognised() {
        assert_eq!(classify(Some(1), "Sorry, try again.\nsudo: 3 incorrect password attempts\n"), Failure::Password);
        assert_eq!(classify(Some(1), "sudo: no password was provided\n"), Failure::Password);
        assert_eq!(classify(Some(1), "sudo: a password is required\n"), Failure::Password);
        assert_eq!(classify(Some(1), "ubuntu is not in the sudoers file.  This incident will be reported.\n"), Failure::NotAllowed);
        assert_eq!(classify(Some(1), "Sorry, user ubuntu is not allowed to execute '/bin/true' as root on h.\n"), Failure::NotAllowed);
        assert_eq!(classify(Some(1), "sudo: sorry, you must have a tty to run sudo\n"), Failure::NeedsTerminal);
        assert_eq!(classify(Some(127), "sh: 1: sudo: not found\n"), Failure::NoSudo);
        let other = |stderr| classify(Some(1), stderr).message();
        assert!(other("bento-sudo:missing\n").contains("不存在"));
        assert!(other("sh: 1: cd: can't cd to /x: No such file or directory").contains("不存在"));
        assert!(other("bento-sudo:exists\n").contains("已存在"));
        assert!(other("bento-sudo:notdir\n").contains("不是文件夹"));
        assert!(other("sh: 1: cd: can't cd to /etc/hosts: Not a directory").contains("不是文件夹"));
        assert!(other("tee: /proc/x: Permission denied").contains("root"));
        assert!(other("mv: cannot move: Read-only file system").contains("只读"));
        assert!(other("weird failure").contains("weird failure"));
        assert!(classify(Some(5), "").message().contains("5"));
    }

    #[test]
    fn find_and_ls_listings_parse() {
        let mut output = b"/root\n".to_vec();
        for record in ["d d 4096 1700000000.5 700 .ssh", "f f 12 1700000100.0000000000 600 a file.txt", "l d 4 1 777 www",
            "l N 9 1 777 broken", "p p 0 1 644 fifo", "f f 1 1 644 名字 有空格"] {
            output.extend_from_slice(record.as_bytes());
            output.push(0);
        }
        let listing = parse_listing(&output).unwrap();
        assert_eq!(listing.path, "/root");
        let summary: Vec<_> = listing.entries.iter().map(|e| (e.name.as_str(), e.kind, e.link)).collect();
        assert_eq!(summary, [(".ssh", "dir", false), ("www", "dir", true), ("a file.txt", "file", false), ("broken", "link", true),
            ("fifo", "other", false), ("名字 有空格", "file", false)]);
        let file = listing.entries.iter().find(|e| e.name == "a file.txt").unwrap();
        assert_eq!((file.path.as_str(), file.size, file.modified, file.permissions), ("/root/a file.txt", Some(12), Some(1700000100), Some(0o100600)));

        let ls = "/srv\n\u{1}ls\ntotal 8\ndrwxr-xr-x 2 0 0 4096 Dec  8 03:42 .\ndrwxr-xr-x 3 0 0 4096 Dec  8 03:42 ..\n-rw-r----- 1 0 0 120 Dec  8 03:42 my notes.txt\nlrwxrwxrwx 1 0 0 4 Jan  1  2025 cur -> /tmp\ndrwsr-sr-t 2 0 0 4096 Dec  8 03:42 s\n";
        let listing = parse_listing(ls.as_bytes()).unwrap();
        let summary: Vec<_> = listing.entries.iter().map(|e| (e.name.as_str(), e.kind, e.size, e.permissions.map(|m| m & 0o7777))).collect();
        assert_eq!(summary, [("s", "dir", Some(4096), Some(0o7755)), ("cur", "link", Some(4), Some(0o777)), ("my notes.txt", "file", Some(120), Some(0o640))]);
        assert!(parse_listing(b"garbage").is_err());
    }

    /// End-to-end against a real sshd whose PATH has a fake `sudo` (password "bento-sudo"; a file
    /// `nopasswd` next to it switches to NOPASSWD). Runs only with `BENTO_SUDO_TEST` set to
    /// `host:port:user:private_key:work_dir:fake_sudo_dir`; the server must be this machine. A fake
    /// `find` there that refuses `-printf` while a file `nofind` exists exercises the ls fallback.
    #[test]
    fn live_sudo_round_trip() {
        use crate::remote::edit::{open_text_sudo, save_text_sudo, SaveOutcome};
        use crate::remote::hosts::{AuthMethod, SshHost};
        use crate::remote::sftp::{connect, ConnectRequest, Outcome, Prompt};
        use crate::remote::text::LineEnding;
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;
        let Ok(spec) = std::env::var("BENTO_SUDO_TEST") else { return };
        let parts: Vec<&str> = spec.splitn(6, ':').collect();
        let [address, port, user, key, dir, fake] = parts[..] else { panic!("bad BENTO_SUDO_TEST") };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let known = PathBuf::from(dir).join("known_hosts_sudo");
            let _ = std::fs::remove_file(&known);
            let host = SshHost {
                id: "t".into(), name: "t".into(), address: address.into(), port: port.parse().unwrap(), username: user.into(),
                auth: AuthMethod::Key, key_path: Some(key.into()), config_alias: None, group: None,
            };
            let request = |trust: Option<String>| ConnectRequest {
                host: host.clone(), password: None, passphrase: None, trust_fingerprint: trust, replace_fingerprint: None,
                known_hosts: vec![known.clone()], home: None, local_user: user.into(), use_agent: false,
            };
            let Outcome::Prompt(Prompt::HostKey { fingerprint, .. }) = connect(request(None)).await.unwrap() else { panic!("expected host key prompt") };
            let Outcome::Connected(session) = connect(request(Some(fingerprint))).await.unwrap() else { panic!("not connected") };
            let nopasswd = Path::new(fake).join("nopasswd");
            let _ = std::fs::remove_file(&nopasswd);

            let with = |auth: Auth| Sudo { opener: &session, auth };
            assert_eq!(with(Auth::NoPassword).check().await, Err(Failure::Password));
            assert_eq!(with(Auth::Password("wrong".into())).check().await, Err(Failure::Password));
            let su = with(Auth::Password("bento-sudo".into()));
            su.check().await.unwrap();

            let root = join(dir, &format!("bento-sudo-test-{}", std::process::id()));
            let _ = su.remove(&root).await;
            su.mkdir(&root).await.unwrap();
            let hostile = "a'b $(touch pwned) `touch pwned2`;touch pwned3 \"q\" 新";
            let folder = join(&root, hostile);
            su.mkdir(&folder).await.unwrap();
            assert!(su.mkdir(&folder).await.unwrap_err().contains("已存在"));
            let file = join(&folder, "f.txt");
            su.write(&file, b"hello\n").await.unwrap();
            // The password line went to sudo, not into the file.
            assert_eq!(su.read(&file).await.unwrap(), b"hello\n");
            assert_eq!(std::fs::read(&file).unwrap(), b"hello\n");

            let listing = su.list(&root).await.unwrap();
            assert_eq!(listing.path, std::fs::canonicalize(&root).unwrap().to_str().unwrap());
            assert_eq!(listing.entries.iter().map(|e| (e.name.as_str(), e.kind)).collect::<Vec<_>>(), [(hostile, "dir")]);
            let inner = su.list(&folder).await.unwrap();
            assert_eq!((inner.entries[0].name.as_str(), inner.entries[0].size), ("f.txt", Some(6)));
            assert!(inner.entries[0].modified.is_some());

            // Editor: open, save, conflict when changed underneath.
            let opened = open_text_sudo(&su, &file).await.unwrap();
            assert_eq!((opened.text.as_str(), opened.readonly), ("hello\n", false));
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
            let saved = save_text_sudo(&su, &file, "hi\n", LineEnding::Crlf, false, Some(&opened.version)).await.unwrap();
            let SaveOutcome::Saved { version, .. } = saved else { panic!("not saved") };
            assert_eq!(std::fs::read(&file).unwrap(), b"hi\r\n");
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777, 0o640, "tee keeps the mode");
            std::fs::write(&file, b"someone else\n").unwrap();
            assert_eq!(save_text_sudo(&su, &file, "mine", LineEnding::Lf, false, Some(&version)).await.unwrap(), SaveOutcome::Conflict { deleted: false });

            let renamed = join(&folder, "g h.txt");
            su.rename(&file, &renamed).await.unwrap();
            assert!(!su.exists(&file).await.unwrap() && su.exists(&renamed).await.unwrap());
            assert!(su.rename(&renamed, &renamed).await.unwrap_err().contains("已存在"));

            // Upload (new file, then over an existing one keeping its mode) and download.
            let local_dir = std::env::temp_dir().join(format!("bento-sudo-local-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&local_dir);
            std::fs::create_dir_all(&local_dir).unwrap();
            let original = local_dir.join("payload.bin");
            let data: Vec<u8> = (0..1_500_000u32).map(|i| (i * 13 % 251) as u8).collect();
            std::fs::write(&original, &data).unwrap();
            let cancel = AtomicBool::new(false);
            let remote = join(&folder, "up.bin");
            let mut reports = 0;
            assert_eq!(su.upload(&original, &remote, &cancel, &mut Progress::new(|_, _| reports += 1)).await.unwrap(), 1_500_000);
            assert!(reports >= 2);
            assert_eq!(std::fs::read(&remote).unwrap(), data);
            std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o600)).unwrap();
            su.upload(&original, &remote, &cancel, &mut Progress::new(|_, _| {})).await.unwrap();
            assert_eq!(std::fs::metadata(&remote).unwrap().permissions().mode() & 0o7777, 0o600);
            let copy = local_dir.join("copy.bin");
            let mut total = None;
            assert_eq!(su.download(&remote, &copy, &cancel, &mut Progress::new(|_, t| total = t)).await.unwrap(), 1_500_000);
            assert_eq!(total, Some(1_500_000));
            assert_eq!(std::fs::read(&copy).unwrap(), data);
            cancel.store(true, Ordering::Relaxed);
            let partial = join(&folder, "cancelled.bin");
            assert_eq!(su.upload(&original, &partial, &cancel, &mut Progress::new(|_, _| {})).await.unwrap_err(), CANCELLED);
            assert!(!su.exists(&partial).await.unwrap());
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2, "no temporary file is left behind");
            cancel.store(false, Ordering::Relaxed);

            // Errors read well.
            assert!(su.read(&join(&root, "missing")).await.unwrap_err().contains("不存在"));
            assert!(su.read(&folder).await.unwrap_err().contains("文件夹"));
            assert!(su.list(&remote).await.unwrap_err().contains("不是文件夹"));
            assert!(su.list(&join(&root, "missing")).await.unwrap_err().contains("不存在"));
            assert!(su.remove("/").await.is_err());

            // Without GNU find's -printf the listing falls back to `ls -lan`.
            let nofind = Path::new(fake).join("nofind");
            if Path::new(fake).join("find").exists() {
                std::fs::write(&nofind, "").unwrap();
                let fallback = su.list(&folder).await;
                std::fs::remove_file(&nofind).unwrap();
                let fallback = fallback.unwrap();
                assert_eq!(fallback.entries.iter().map(|e| (e.name.as_str(), e.kind, e.size)).collect::<Vec<_>>(),
                    [("g h.txt", "file", Some(13)), ("up.bin", "file", Some(1_500_000))]);
                assert_eq!(fallback.entries[1].permissions.map(|mode| mode & 0o7777), Some(0o600));
            }

            // NOPASSWD.
            std::fs::write(&nopasswd, "").unwrap();
            let free = with(Auth::NoPassword);
            free.check().await.unwrap();
            assert_eq!(free.list(&root).await.unwrap().entries.len(), 1);
            std::fs::remove_file(&nopasswd).unwrap();

            su.remove(&root).await.unwrap();
            assert!(!Path::new(&root).exists());
            let home = PathBuf::from(std::env::var("HOME").unwrap());
            for name in ["pwned", "pwned2", "pwned3"] {
                assert!(!home.join(name).exists() && !Path::new(dir).join(name).exists(), "{name} was created: quoting failed");
            }
            let _ = std::fs::remove_dir_all(&local_dir);
            session.close().await;
        });
    }
}
