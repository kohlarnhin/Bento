//! Opening and saving remote text files for the editor.
//!
//! A save first compares the file on the server with the version the editor opened (size,
//! modification time and a content fingerprint) and reports a conflict instead of overwriting
//! someone else's change. It then writes a hidden temporary file next to the target, gives it the
//! original permissions and owner, and renames it over the target, so the file is never seen half
//! written. When that is not possible (no write access to the directory, the owner cannot be kept,
//! or the server has no atomic rename) it falls back to rewriting the file in place.

use super::sftp::{describe, is_disconnected};
use super::sudo::{Opener, Sudo};
use super::text::{self, LineEnding, MAX_EDIT_BYTES};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the editor opened, used to notice later changes on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub size: u64,
    pub modified: Option<u32>,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextFile {
    pub path: String,
    pub text: String,
    pub eol: LineEnding,
    pub mixed_eol: bool,
    pub bom: bool,
    /// The current user cannot write the file; the editor opens it read-only.
    pub readonly: bool,
    pub permissions: Option<u32>,
    pub version: Version,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum SaveOutcome {
    Saved { version: Version, atomic: bool },
    /// Changed (or deleted) on the server since it was opened; nothing was written.
    Conflict { deleted: bool },
}

fn is_status(error: &SftpError, code: StatusCode) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == code)
}

fn lost(error: &SftpError) -> Option<String> {
    let message = describe(error);
    is_disconnected(&message).then_some(message)
}

/// Reads at most `MAX_EDIT_BYTES + 1` bytes and the version of exactly what was read.
async fn read_capped(sftp: &SftpSession, path: &str) -> Result<(Vec<u8>, Option<u32>), String> {
    let mut file = sftp.open(path).await.map_err(|error| describe(&error))?;
    let mut bytes = Vec::new();
    let read = (&mut file).take(MAX_EDIT_BYTES + 1).read_to_end(&mut bytes).await;
    let modified = file.metadata().await.ok().and_then(|metadata| metadata.mtime);
    let _ = file.shutdown().await;
    read.map_err(|error| describe(&SftpError::from(error)))?;
    Ok((bytes, modified))
}

/// Opens the file for writing without truncating it, which tells whether saving is allowed.
async fn can_write(sftp: &SftpSession, path: &str) -> Result<bool, String> {
    match sftp.open_with_flags(path, OpenFlags::WRITE).await {
        Ok(mut file) => {
            let _ = file.shutdown().await;
            Ok(true)
        }
        Err(error) => match lost(&error) {
            Some(message) => Err(message),
            None => Ok(false),
        },
    }
}

pub async fn open_text(sftp: &SftpSession, path: &str) -> Result<TextFile, String> {
    let metadata = sftp.metadata(path).await.map_err(|error| describe(&error))?;
    if metadata.permissions.is_some() && metadata.file_type() == FileType::Dir {
        return Err("这是一个文件夹，不能在编辑器中打开".into());
    }
    if !is_regular(&metadata) {
        return Err("这不是普通文件，不能在编辑器中打开".into());
    }
    if let Some(size) = metadata.size.filter(|size| *size > MAX_EDIT_BYTES) {
        return Err(text::too_large_message(size));
    }
    let (bytes, modified) = read_capped(sftp, path).await?;
    let decoded = text::decode(&bytes)?;
    let readonly = !can_write(sftp, path).await?;
    Ok(TextFile {
        path: path.to_string(),
        text: decoded.text,
        eol: decoded.eol,
        mixed_eol: decoded.mixed_eol,
        bom: decoded.bom,
        readonly,
        permissions: metadata.permissions.map(|mode| mode & 0o7777),
        version: Version { size: bytes.len() as u64, modified: modified.or(metadata.mtime), hash: text::fingerprint(&bytes) },
    })
}

/// Whether the file on the server still is the version the editor opened.
async fn unchanged(sftp: &SftpSession, path: &str, expected: &Version, current: &FileAttributes) -> Result<bool, String> {
    if current.size != Some(expected.size) || (expected.modified.is_some() && current.mtime != expected.modified) {
        return Ok(false);
    }
    // Same size and second: compare the content too.
    let (bytes, _) = read_capped(sftp, path).await?;
    Ok(text::fingerprint(&bytes) == expected.hash)
}

async fn write_file(mut file: russh_sftp::client::fs::File, data: &[u8]) -> Result<(), SftpError> {
    let written = async {
        file.write_all(data).await?;
        file.flush().await?;
        Ok::<_, std::io::Error>(())
    }.await;
    let synced = if written.is_ok() { file.sync_all().await } else { Ok(()) };
    let closed = file.shutdown().await;
    written.map_err(SftpError::from)?;
    synced?;
    closed.map_err(SftpError::from)
}

enum Atomic {
    Done,
    /// Not possible here; nothing was changed, so the caller may write in place.
    Fallback,
}

fn unique_tag() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.subsec_nanos()).unwrap_or(0);
    format!("{}-{nanos:x}", std::process::id())
}

async fn save_atomic(sftp: &SftpSession, path: &str, original: Option<&FileAttributes>, data: &[u8]) -> Result<Atomic, String> {
    let Some(temp) = text::temp_sibling(path, &unique_tag()) else { return Ok(Atomic::Fallback) };
    let mode = original.and_then(|attributes| attributes.permissions).map(|mode| mode & 0o7777);
    let attributes = FileAttributes { permissions: mode, ..FileAttributes::empty() };
    let created = sftp.open_with_flags_and_attributes(temp.as_str(), OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE, attributes).await;
    let file = match created {
        Ok(file) => file,
        Err(error) => return match lost(&error) {
            Some(message) => Err(message),
            // Typically no write access to the directory; the file itself may still be writable.
            None => Ok(Atomic::Fallback),
        },
    };
    if let Err(error) = write_file(file, data).await {
        let _ = sftp.remove_file(temp.as_str()).await;
        return Err(match lost(&error) {
            Some(message) => message,
            None => format!("保存失败：{}，服务器上的文件没有改动", describe(&error)),
        });
    }
    let finish = async {
        // The umask may have narrowed the mode given at creation.
        if let Some(mode) = mode {
            sftp.set_metadata(temp.as_str(), FileAttributes { permissions: Some(mode), ..FileAttributes::empty() }).await?;
        }
        // A rename would hand the file to the current user; keep the owner or write in place.
        if let Some(original) = original.filter(|attributes| attributes.uid.is_some() && attributes.gid.is_some()) {
            let created = sftp.metadata(temp.as_str()).await?;
            if (created.uid, created.gid) != (original.uid, original.gid) {
                let owner = FileAttributes { uid: original.uid, gid: original.gid, ..FileAttributes::empty() };
                sftp.set_metadata(temp.as_str(), owner).await?;
                if let Some(mode) = mode {
                    // chown clears setuid/setgid on most systems.
                    sftp.set_metadata(temp.as_str(), FileAttributes { permissions: Some(mode), ..FileAttributes::empty() }).await?;
                }
            }
        }
        sftp.posix_rename(temp.as_str(), path).await
    }.await;
    match finish {
        Ok(true) => Ok(Atomic::Done),
        Ok(false) => {
            let _ = sftp.remove_file(temp.as_str()).await;
            Ok(Atomic::Fallback)
        }
        Err(error) => {
            if let Some(message) = lost(&error) {
                return Err(message);
            }
            let _ = sftp.remove_file(temp.as_str()).await;
            Ok(Atomic::Fallback)
        }
    }
}

async fn save_in_place(sftp: &SftpSession, path: &str, data: &[u8]) -> Result<(), String> {
    let file = match sftp.open_with_flags(path, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE).await {
        Err(error) if is_status(&error, StatusCode::PermissionDenied) => return Err("权限不足：当前用户不能修改这个文件".into()),
        Err(error) => return Err(describe(&error)),
        Ok(file) => file,
    };
    write_file(file, data).await.map_err(|error| match lost(&error) {
        Some(message) => format!("{message}。文件可能只写入了一部分，请重新连接后再次保存"),
        None => format!("保存中断：{}。服务器上的文件可能只写入了一部分，请再次保存", describe(&error)),
    })
}

fn is_regular(attributes: &FileAttributes) -> bool {
    // A server that sends no mode at all is trusted to be pointing at a file.
    attributes.permissions.is_none() || attributes.file_type() == FileType::File
}

/// Saves `text` with the file's line endings and BOM. With `expected`, a file changed or deleted on
/// the server since then is reported as a conflict and left alone; without it the save overwrites.
pub async fn save_text(
    sftp: &SftpSession, path: &str, text: &str, eol: LineEnding, bom: bool, expected: Option<&Version>,
) -> Result<SaveOutcome, String> {
    let current = match sftp.metadata(path).await {
        Ok(attributes) => Some(attributes),
        Err(error) if is_status(&error, StatusCode::NoSuchFile) => None,
        Err(error) => return Err(describe(&error)),
    };
    if let Some(expected) = expected {
        match &current {
            None => return Ok(SaveOutcome::Conflict { deleted: true }),
            Some(current) if !unchanged(sftp, path, expected, current).await? => return Ok(SaveOutcome::Conflict { deleted: false }),
            Some(_) => {}
        }
    }
    if current.as_ref().is_some_and(|attributes| !is_regular(attributes)) {
        return Err("目标不是普通文件，无法保存".into());
    }
    if current.is_some() && !can_write(sftp, path).await? {
        return Err("这个文件是只读的（当前用户没有写权限），无法保存".into());
    }
    let data = text::encode(text, eol, bom);
    // Write through a symlink to the file it points at, keeping the link.
    let target = match &current {
        Some(_) => sftp.canonicalize(path).await.map(|real| real.to_string()).unwrap_or_else(|_| path.to_string()),
        None => path.to_string(),
    };
    let atomic = match save_atomic(sftp, &target, current.as_ref(), &data).await? {
        Atomic::Done => true,
        Atomic::Fallback => {
            save_in_place(sftp, &target, &data).await?;
            false
        }
    };
    let modified = sftp.metadata(target.as_str()).await.ok().and_then(|attributes| attributes.mtime);
    Ok(SaveOutcome::Saved {
        version: Version { size: data.len() as u64, modified, hash: text::fingerprint(&data) },
        atomic,
    })
}

/// Opens a file as root (sudo mode). The editor can always save it; its version has no time,
/// so a later save compares the content.
pub async fn open_text_sudo<O: Opener + Sync>(sudo: &Sudo<'_, O>, path: &str) -> Result<TextFile, String> {
    let bytes = sudo.read(path).await?;
    let decoded = text::decode(&bytes)?;
    Ok(TextFile {
        path: path.to_string(),
        text: decoded.text,
        eol: decoded.eol,
        mixed_eol: decoded.mixed_eol,
        bom: decoded.bom,
        readonly: false,
        permissions: None,
        version: Version { size: bytes.len() as u64, modified: None, hash: text::fingerprint(&bytes) },
    })
}

/// Saves as root with `sudo tee`, which rewrites the file in place and so keeps its owner, mode
/// and symlinks. A file changed or deleted since `expected` is reported as a conflict.
pub async fn save_text_sudo<O: Opener + Sync>(
    sudo: &Sudo<'_, O>, path: &str, text: &str, eol: LineEnding, bom: bool, expected: Option<&Version>,
) -> Result<SaveOutcome, String> {
    if let Some(expected) = expected {
        if !sudo.exists(path).await? {
            return Ok(SaveOutcome::Conflict { deleted: true });
        }
        let current = sudo.read(path).await?;
        if current.len() as u64 != expected.size || text::fingerprint(&current) != expected.hash {
            return Ok(SaveOutcome::Conflict { deleted: false });
        }
    }
    let data = text::encode(text, eol, bom);
    sudo.write(path, &data).await?;
    Ok(SaveOutcome::Saved { version: Version { size: data.len() as u64, modified: None, hash: text::fingerprint(&data) }, atomic: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::hosts::{AuthMethod, SshHost};
    use crate::remote::sftp::{self, ConnectRequest, Outcome, Prompt};
    use std::path::PathBuf;

    #[test]
    fn outcomes_serialize_for_the_editor() {
        let version = Version { size: 3, modified: Some(9), hash: "3-x".into() };
        let saved = serde_json::to_value(SaveOutcome::Saved { version, atomic: true }).unwrap();
        assert_eq!(saved["status"], "saved");
        assert_eq!(saved["version"]["modified"], 9);
        let conflict = serde_json::to_value(SaveOutcome::Conflict { deleted: true }).unwrap();
        assert_eq!((conflict["status"].as_str(), conflict["deleted"].as_bool()), (Some("conflict"), Some(true)));
        let eol: LineEnding = serde_json::from_str("\"crlf\"").unwrap();
        assert_eq!(eol, LineEnding::Crlf);
    }

    async fn raw(sftp: &SftpSession, path: &str) -> Vec<u8> {
        sftp.read(path).await.unwrap()
    }

    async fn mode(sftp: &SftpSession, path: &str) -> u32 {
        sftp.metadata(path).await.unwrap().permissions.unwrap() & 0o7777
    }

    async fn chmod(sftp: &SftpSession, path: &str, mode: u32) {
        sftp.set_metadata(path, FileAttributes { permissions: Some(mode), ..FileAttributes::empty() }).await.unwrap();
    }

    fn saved(outcome: SaveOutcome) -> (Version, bool) {
        match outcome {
            SaveOutcome::Saved { version, atomic } => (version, atomic),
            other => panic!("expected a save, got {other:?}"),
        }
    }

    /// Edits files on a real sshd. Runs only with `BENTO_SFTP_TEST=host:port:user:private_key:work_dir`
    /// (see `sftp::tests::live_sftp_round_trip`); the user must not be root, so read-only checks hold.
    #[test]
    fn live_edit_round_trip() {
        let Ok(spec) = std::env::var("BENTO_SFTP_TEST") else { return };
        let parts: Vec<&str> = spec.splitn(5, ':').collect();
        let [address, port, user, key, dir] = parts[..] else { panic!("bad BENTO_SFTP_TEST") };
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let known = PathBuf::from(dir).join("known_hosts_edit");
            let _ = std::fs::remove_file(&known);
            let host = SshHost {
                id: "e".into(), name: "e".into(), address: address.into(), port: port.parse().unwrap(), username: user.into(),
                auth: AuthMethod::Key, key_path: Some(key.into()), config_alias: None, group: None,
            };
            let request = |trust: Option<String>| ConnectRequest {
                host: host.clone(), password: None, passphrase: None, trust_fingerprint: trust, replace_fingerprint: None,
                known_hosts: vec![known.clone()], home: None, local_user: user.into(), use_agent: false,
            };
            let Outcome::Prompt(Prompt::HostKey { fingerprint, .. }) = sftp::connect(request(None)).await.unwrap() else { panic!("no host key prompt") };
            let Outcome::Connected(session) = sftp::connect(request(Some(fingerprint))).await.unwrap() else { panic!("not connected") };
            let sftp = &session.sftp;
            let root = sftp::join(dir, &format!("bento-edit-test-{}", std::process::id()));
            let _ = sftp::remove(sftp, &root).await;
            sftp.create_dir(root.as_str()).await.unwrap();

            // CRLF and permissions survive an edit; the save is atomic and leaves no temp file.
            let conf = sftp::join(&root, "app.conf");
            sftp.write(conf.as_str(), b"a = 1\r\nb = 2\r\n").await.unwrap();
            chmod(sftp, &conf, 0o640).await;
            let opened = open_text(sftp, &conf).await.unwrap();
            assert_eq!((opened.text.as_str(), opened.eol, opened.mixed_eol, opened.bom, opened.readonly), ("a = 1\nb = 2\n", LineEnding::Crlf, false, false, false));
            assert_eq!(opened.permissions, Some(0o640));
            let (version, atomic) = saved(save_text(sftp, &conf, "a = 1\nb = 3\nc = 4\n", opened.eol, opened.bom, Some(&opened.version)).await.unwrap());
            assert!(atomic);
            assert_eq!(raw(sftp, &conf).await, b"a = 1\r\nb = 3\r\nc = 4\r\n");
            assert_eq!(mode(sftp, &conf).await, 0o640);
            assert_eq!(version.size, 21);
            // Saving again from the returned version is not a conflict.
            let (version, _) = saved(save_text(sftp, &conf, "a = 1\nb = 3\nc = 5", LineEnding::Crlf, false, Some(&version)).await.unwrap());
            assert_eq!(raw(sftp, &conf).await, b"a = 1\r\nb = 3\r\nc = 5", "no trailing newline is added");
            let names: Vec<String> = sftp.read_dir(root.as_str()).await.unwrap().map(|entry| entry.file_name().to_string()).collect();
            assert_eq!(names, ["app.conf"]);

            // Someone else changed it: same size, same second, different bytes.
            sftp.write(conf.as_str(), b"a = 1\r\nb = 3\r\nc = 9").await.unwrap();
            sftp.set_metadata(conf.as_str(), FileAttributes { atime: version.modified, mtime: version.modified, ..FileAttributes::empty() }).await.unwrap();
            assert_eq!(sftp.metadata(conf.as_str()).await.unwrap().size, Some(version.size));
            assert_eq!(save_text(sftp, &conf, "mine\n", LineEnding::Crlf, false, Some(&version)).await.unwrap(), SaveOutcome::Conflict { deleted: false });
            assert_eq!(raw(sftp, &conf).await, b"a = 1\r\nb = 3\r\nc = 9", "a conflict writes nothing");
            // Changed size is a conflict too; overwriting (no expected version) wins.
            sftp.write(conf.as_str(), b"longer content here\r\n").await.unwrap();
            assert!(matches!(save_text(sftp, &conf, "x", LineEnding::Lf, false, Some(&version)).await.unwrap(), SaveOutcome::Conflict { deleted: false }));
            saved(save_text(sftp, &conf, "mine\n", LineEnding::Crlf, false, None).await.unwrap());
            assert_eq!(raw(sftp, &conf).await, b"mine\r\n");
            assert_eq!(mode(sftp, &conf).await, 0o640);
            // Deleted meanwhile.
            let reopened = open_text(sftp, &conf).await.unwrap();
            sftp.remove_file(conf.as_str()).await.unwrap();
            assert_eq!(save_text(sftp, &conf, "x\n", LineEnding::Lf, false, Some(&reopened.version)).await.unwrap(), SaveOutcome::Conflict { deleted: true });
            saved(save_text(sftp, &conf, "back\n", LineEnding::Lf, false, None).await.unwrap());
            assert_eq!(raw(sftp, &conf).await, b"back\n");

            // BOM and mixed line endings.
            let bom = sftp::join(&root, "bom.txt");
            sftp.write(bom.as_str(), b"\xEF\xBB\xBFx\r\ny\n").await.unwrap();
            let opened = open_text(sftp, &bom).await.unwrap();
            assert!(opened.bom && opened.mixed_eol);
            saved(save_text(sftp, &bom, &opened.text, opened.eol, opened.bom, Some(&opened.version)).await.unwrap());
            assert!(raw(sftp, &bom).await.starts_with(b"\xEF\xBB\xBFx"));

            // Executable scripts keep their mode.
            let script = sftp::join(&root, "run.sh");
            sftp.write(script.as_str(), b"#!/bin/sh\necho hi\n").await.unwrap();
            chmod(sftp, &script, 0o755).await;
            let opened = open_text(sftp, &script).await.unwrap();
            saved(save_text(sftp, &script, "#!/bin/sh\necho bye\n", opened.eol, false, Some(&opened.version)).await.unwrap());
            assert_eq!(mode(sftp, &script).await, 0o755);

            // Through a symlink: the target changes, the link stays a link.
            let link = sftp::join(&root, "link.conf");
            // OpenSSH's sftp-server takes SSH_FXP_SYMLINK arguments in reverse order (target first).
            sftp.symlink(conf.as_str(), link.as_str()).await.unwrap();
            let opened = open_text(sftp, &link).await.unwrap();
            assert_eq!(opened.text, "back\n");
            saved(save_text(sftp, &link, "via link\n", opened.eol, false, Some(&opened.version)).await.unwrap());
            assert_eq!(raw(sftp, &conf).await, b"via link\n");
            assert_eq!(sftp.symlink_metadata(link.as_str()).await.unwrap().file_type(), FileType::Symlink);

            // Read-only file: opened read-only, saving refused, content kept.
            let locked = sftp::join(&root, "locked.txt");
            sftp.write(locked.as_str(), b"keep\n").await.unwrap();
            chmod(sftp, &locked, 0o444).await;
            let opened = open_text(sftp, &locked).await.unwrap();
            assert!(opened.readonly);
            assert!(save_text(sftp, &locked, "no\n", LineEnding::Lf, false, Some(&opened.version)).await.unwrap_err().contains("只读"));
            assert_eq!(raw(sftp, &locked).await, b"keep\n");

            // A directory the user cannot write into: falls back to rewriting the file in place.
            let sealed = sftp::join(&root, "sealed");
            sftp.create_dir(sealed.as_str()).await.unwrap();
            let inner = sftp::join(&sealed, "inner.txt");
            sftp.write(inner.as_str(), b"old\n").await.unwrap();
            chmod(sftp, &inner, 0o600).await;
            chmod(sftp, &sealed, 0o555).await;
            let opened = open_text(sftp, &inner).await.unwrap();
            let (_, atomic) = saved(save_text(sftp, &inner, "new content\n", opened.eol, false, Some(&opened.version)).await.unwrap());
            assert!(!atomic);
            assert_eq!(raw(sftp, &inner).await, b"new content\n");
            assert_eq!(mode(sftp, &inner).await, 0o600);
            let names: Vec<String> = sftp.read_dir(sealed.as_str()).await.unwrap().map(|entry| entry.file_name().to_string()).collect();
            assert_eq!(names, ["inner.txt"]);
            chmod(sftp, &sealed, 0o755).await;

            // Refused: too large, binary, not UTF-8, a folder.
            let big = sftp::join(&root, "big.log");
            sftp.write(big.as_str(), &vec![b'a'; MAX_EDIT_BYTES as usize + 1]).await.unwrap();
            assert!(open_text(sftp, &big).await.unwrap_err().contains("超过 5 MB"));
            let exact = sftp::join(&root, "exact.log");
            sftp.write(exact.as_str(), &vec![b'a'; MAX_EDIT_BYTES as usize]).await.unwrap();
            assert_eq!(open_text(sftp, &exact).await.unwrap().text.len(), MAX_EDIT_BYTES as usize);
            let binary = sftp::join(&root, "a.out");
            sftp.write(binary.as_str(), b"\x7fELF\x02\x01\x01\x00").await.unwrap();
            assert_eq!(open_text(sftp, &binary).await.unwrap_err(), text::BINARY_MESSAGE);
            let gbk = sftp::join(&root, "gbk.txt");
            sftp.write(gbk.as_str(), b"\xd6\xd0\xce\xc4\n").await.unwrap();
            assert_eq!(open_text(sftp, &gbk).await.unwrap_err(), text::NOT_UTF8_MESSAGE);
            assert!(open_text(sftp, &sealed).await.unwrap_err().contains("文件夹"));
            assert!(open_text(sftp, &sftp::join(&root, "missing")).await.unwrap_err().contains("不存在"));

            chmod(sftp, &locked, 0o644).await;
            sftp::remove(sftp, &root).await.unwrap();
            session.close().await;
        });
    }
}
