//! Folder transfers: uploading local files and folders into a remote folder, and downloading a
//! remote folder into a local one, keeping the directory structure (empty folders included).
//!
//! A transfer is planned first: the source is walked (symlinks to folders are never followed, so a
//! link loop cannot run away; links to files are copied as files), then the destination is checked
//! folder by folder for files that already exist, which the user chooses to overwrite or skip. The
//! plan is then run over the one connection the file view already has: folders are created in
//! order, files are copied by a few workers at once, and a file that fails is recorded while the
//! rest go on. Cancelling stops the workers; files already copied stay, and the file being copied is
//! never left half written (uploads go to a hidden temporary file that is renamed into place,
//! downloads to a hidden partial file).
//!
//! Nothing here depends on Tauri. [`Remote`] is the plain SFTP session or sudo on the same
//! connection.

use super::sftp::{self, describe, is_disconnected, join, Progress, CANCELLED};
use super::sudo::{Opener, Sudo};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Folders nested deeper than this are skipped (a guard, not an expected limit).
pub const MAX_DEPTH: usize = 256;
const CHUNK: usize = 256 * 1024;
const MAX_WORKERS: usize = 4;
const REPORT_EVERY: Duration = Duration::from_millis(150);

pub const LINK_TO_DIR: &str = "指向文件夹的链接，已跳过（不跟随，避免循环）";
pub const BROKEN_LINK: &str = "链接指向的目标不存在，已跳过";
pub const SPECIAL: &str = "不是普通文件或文件夹（设备、管道或套接字），已跳过";
pub const TOO_DEEP: &str = "文件夹层级过深，已跳过";
pub const EXISTS_SKIPPED: &str = "目标位置已有同名文件，按你的选择跳过";
/// Finder's folder view settings; never wanted on a server.
const IGNORED: &[&str] = &[".DS_Store"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Dir,
    File,
}

#[derive(Debug, Clone)]
pub struct Item {
    /// Path below the destination folder, `/`-separated (`photos/2024/a.jpg`).
    pub rel: String,
    pub kind: ItemKind,
    /// Absolute local path (upload) or remote path (download).
    pub source: String,
    pub size: u64,
    /// Permission bits of the source, used for new files (keeps the executable bit).
    pub mode: Option<u32>,
}

/// An item that was not transferred, and why.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

fn problem(path: &str, reason: impl Into<String>) -> Problem {
    Problem { path: path.to_string(), reason: reason.into() }
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Parents always come before their children.
    pub items: Vec<Item>,
    /// Links to folders, broken links, special files: left out on purpose.
    pub skipped: Vec<Problem>,
    /// Could not be read, or cannot go where a different kind of item already is.
    pub failed: Vec<Problem>,
    /// Files that already exist at the destination.
    pub conflicts: Vec<String>,
    /// Destination folders that already exist and are merged into.
    pub existing_dirs: HashSet<String>,
}

/// What the confirmation step shows.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanView {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub conflicts: Vec<String>,
    /// Items already known to be left out (skipped or failing), listed in the final summary.
    pub notices: u64,
}

impl Plan {
    pub fn view(&self) -> PlanView {
        let files = self.items.iter().filter(|item| item.kind == ItemKind::File);
        PlanView {
            files: files.clone().count() as u64,
            dirs: self.items.iter().filter(|item| item.kind == ItemKind::Dir).count() as u64,
            bytes: files.map(|item| item.size).sum(),
            conflicts: self.conflicts.clone(),
            notices: (self.skipped.len() + self.failed.len()) as u64,
        }
    }
}

/// The parent of a relative path (`""` for a top-level item) and its last component.
pub fn split_rel(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

/// Whether `rel` is `ancestor` or lies inside it.
pub fn is_within(rel: &str, ancestor: &str) -> bool {
    rel == ancestor || (rel.len() > ancestor.len() && rel.starts_with(ancestor) && rel.as_bytes()[ancestor.len()] == b'/')
}

fn child_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() { name.to_string() } else { format!("{parent}/{name}") }
}

/// A name that can be used as one path component on both sides.
fn usable_name(name: &str) -> bool {
    !(name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0'))
}

// ---------------------------------------------------------------------------------------------
// Scanning the local side (upload)

#[cfg(unix)]
fn local_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn local_mode(_: &std::fs::Metadata) -> Option<u32> {
    None
}

/// Walks the chosen local files and folders. A chosen item that is itself a link is followed (the
/// user picked it); links found inside folders are followed only when they point at a file.
/// `found` is told the number of files seen so far, now and then.
pub fn scan_local(paths: &[PathBuf], cancel: &AtomicBool, found: &mut dyn FnMut(u64, &str)) -> Result<Plan, String> {
    let mut plan = Plan::default();
    let mut names = HashSet::new();
    let mut stack: Vec<(PathBuf, String, usize)> = Vec::new();
    let mut files = 0u64;
    for path in paths {
        let display = path.display().to_string();
        let Some(name) = path.file_name().and_then(|name| name.to_str()).filter(|name| usable_name(name)) else {
            plan.failed.push(problem(&display, "无法上传这个名称"));
            continue;
        };
        if !names.insert(name.to_string()) {
            plan.failed.push(problem(name, "与另一个所选项目同名，已跳过"));
            continue;
        }
        let source = match path.to_str() {
            Some(source) => source.to_string(),
            None => { plan.failed.push(problem(name, "路径不是有效的 UTF-8")); continue; }
        };
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => {
                plan.items.push(Item { rel: name.into(), kind: ItemKind::Dir, source, size: 0, mode: local_mode(&metadata) });
                stack.push((path.clone(), name.to_string(), 1));
            }
            Ok(metadata) if metadata.is_file() => {
                files += 1;
                plan.items.push(Item { rel: name.into(), kind: ItemKind::File, source, size: metadata.len(), mode: local_mode(&metadata) });
            }
            Ok(_) => plan.skipped.push(problem(name, SPECIAL)),
            Err(_) if std::fs::symlink_metadata(path).is_ok() => plan.skipped.push(problem(name, BROKEN_LINK)),
            Err(error) => plan.failed.push(problem(name, format!("无法读取：{error}"))),
        }
    }
    // Depth-first; each folder's children are added when it is listed, so parents come first.
    while let Some((dir, rel, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        found(files, &rel);
        let mut entries: Vec<std::fs::DirEntry> = match std::fs::read_dir(&dir) {
            Ok(entries) => entries.filter_map(Result::ok).collect(),
            Err(error) => {
                plan.failed.push(problem(&rel, format!("无法读取文件夹：{error}")));
                continue;
            }
        };
        entries.sort_by_key(|entry| entry.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                plan.failed.push(problem(&child_rel(&rel, &file_name.to_string_lossy()), "文件名不是有效的 UTF-8，无法上传"));
                continue;
            };
            if IGNORED.contains(&name) || !usable_name(name) {
                continue;
            }
            let path = entry.path();
            let item_rel = child_rel(&rel, name);
            let Some(source) = path.to_str().map(str::to_string) else {
                plan.failed.push(problem(&item_rel, "路径不是有效的 UTF-8，无法上传"));
                continue;
            };
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => { plan.failed.push(problem(&item_rel, format!("无法读取：{error}"))); continue; }
            };
            let metadata = if metadata.file_type().is_symlink() {
                match std::fs::metadata(&path) {
                    Ok(target) if target.is_dir() => { plan.skipped.push(problem(&item_rel, LINK_TO_DIR)); continue; }
                    Ok(target) => target,
                    Err(_) => { plan.skipped.push(problem(&item_rel, BROKEN_LINK)); continue; }
                }
            } else {
                metadata
            };
            if metadata.is_dir() {
                if depth >= MAX_DEPTH {
                    plan.skipped.push(problem(&item_rel, TOO_DEEP));
                    continue;
                }
                plan.items.push(Item { rel: item_rel.clone(), kind: ItemKind::Dir, source: source.clone(), size: 0, mode: local_mode(&metadata) });
                subdirs.push((path, item_rel, depth + 1));
            } else if metadata.is_file() {
                files += 1;
                plan.items.push(Item { rel: item_rel, kind: ItemKind::File, source, size: metadata.len(), mode: local_mode(&metadata) });
            } else {
                plan.skipped.push(problem(&item_rel, SPECIAL));
            }
        }
        // Reverse so the stack visits sub-folders in name order.
        stack.extend(subdirs.into_iter().rev());
    }
    found(files, "");
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// The remote side

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteKind {
    Dir,
    File,
    LinkToDir,
    Broken,
    Special,
}

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub kind: RemoteKind,
    pub size: u64,
    pub mode: Option<u32>,
}

/// The operations a folder transfer needs from the server.
pub trait Remote: Sync {
    /// How many files are copied at once.
    fn workers(&self) -> usize;
    fn read_dir(&self, dir: &str) -> impl Future<Output = Result<Vec<RemoteEntry>, String>> + Send;
    fn mkdir(&self, path: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Uploads one file. `replace`: the user chose to overwrite an existing file. `mode`: the
    /// local permission bits, given to a new file.
    fn put(&self, local: &Path, remote: &str, replace: bool, mode: Option<u32>, cancel: &AtomicBool, progress: &mut Progress<'_>)
        -> impl Future<Output = Result<u64, String>> + Send;
    fn get(&self, remote: &str, local: &Path, cancel: &AtomicBool, progress: &mut Progress<'_>) -> impl Future<Output = Result<u64, String>> + Send;
}

/// Makes sure the folder `dir` exists on the server, creating missing parents like `mkdir -p`.
pub async fn ensure_dir<R: Remote>(remote: &R, dir: &str) -> Result<(), String> {
    if remote.read_dir(dir).await.is_ok() {
        return Ok(());
    }
    let absolute = dir.starts_with('/');
    let mut path = String::new();
    for part in dir.split('/').filter(|part| !part.is_empty() && *part != ".") {
        path = if path.is_empty() { if absolute { format!("/{part}") } else { part.to_string() } } else { format!("{path}/{part}") };
        if remote.read_dir(&path).await.is_err() {
            if let Err(error) = remote.mkdir(&path).await {
                if is_disconnected(&error) {
                    return Err(error);
                }
            }
        }
    }
    match remote.read_dir(dir).await {
        Ok(_) => Ok(()),
        Err(error) if is_disconnected(&error) => Err(error),
        Err(error) => Err(format!("无法创建远程目录 {dir}：{error}")),
    }
}

/// The plain SFTP session.
pub struct Plain<'a>(pub &'a SftpSession);

static TAG: AtomicU64 = AtomicU64::new(0);

/// A hidden temporary name next to `path` for an upload in progress.
pub fn upload_temp(path: &str) -> Option<String> {
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (if dir.is_empty() { "/" } else { dir }, name),
        None => (".", path),
    };
    if !usable_name(name) {
        return None;
    }
    let mut short = name.to_string();
    while short.len() > 180 {
        short.pop();
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.subsec_nanos()).unwrap_or(0);
    let tag = format!("{}-{nanos:x}-{}", std::process::id(), TAG.fetch_add(1, Ordering::Relaxed));
    let file = format!(".{short}.bento-upload-{tag}");
    Some(if dir.ends_with('/') { format!("{dir}{file}") } else { format!("{dir}/{file}") })
}

fn lost(error: &SftpError) -> Option<String> {
    let message = describe(error);
    is_disconnected(&message).then_some(message)
}

/// Copies `source` into an open remote file and closes it.
async fn stream(source: &mut tokio::fs::File, mut target: russh_sftp::client::fs::File, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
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
    result
}

enum Atomic {
    Done(u64),
    /// Not possible here (no write access to the folder, or the owner cannot be kept); nothing changed.
    InPlace,
}

impl Plain<'_> {
    /// Writes a hidden temporary file and renames it over the target, so the target is never seen
    /// half written and an interrupted upload leaves the old file as it was.
    async fn put_atomic(&self, source: &mut tokio::fs::File, remote: &str, existing: Option<&FileAttributes>, mode: Option<u32>,
        cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<Atomic, String> {
        let sftp = self.0;
        let Some(temp) = upload_temp(remote) else { return Ok(Atomic::InPlace) };
        let attributes = FileAttributes { permissions: mode, ..FileAttributes::empty() };
        let file = match sftp.open_with_flags_and_attributes(temp.as_str(), OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE, attributes).await {
            Ok(file) => file,
            Err(error) => return match lost(&error) { Some(message) => Err(message), None => Ok(Atomic::InPlace) },
        };
        let temp_path = temp.as_str();
        let discard = move || async move { let _ = sftp.remove_file(temp_path).await; };
        // Replacing someone else's file: keep its owner, or write in place instead.
        if let Some(original) = existing.filter(|attributes| attributes.uid.is_some() && attributes.gid.is_some()) {
            let created = match sftp.metadata(temp.as_str()).await {
                Ok(created) => created,
                Err(error) => { let _ = file.close().await; discard().await; return lost(&error).map_or(Ok(Atomic::InPlace), Err); }
            };
            if (created.uid, created.gid) != (original.uid, original.gid) {
                let owner = FileAttributes { uid: original.uid, gid: original.gid, ..FileAttributes::empty() };
                if sftp.set_metadata(temp.as_str(), owner).await.is_err() {
                    let _ = file.close().await;
                    discard().await;
                    return Ok(Atomic::InPlace);
                }
            }
        }
        let done = match stream(source, file, cancel, progress).await {
            Ok(done) => done,
            Err(error) => {
                if !is_disconnected(&error) {
                    discard().await;
                }
                return Err(error);
            }
        };
        let finish = async {
            // The umask may have narrowed the mode given at creation; chown clears setuid bits.
            if let Some(mode) = mode {
                sftp.set_metadata(temp.as_str(), FileAttributes { permissions: Some(mode), ..FileAttributes::empty() }).await?;
            }
            if existing.is_some() {
                if sftp.posix_rename(temp.as_str(), remote).await? {
                    return Ok(());
                }
                // No atomic rename on this server: remove, then rename.
                sftp.remove_file(remote).await?;
            }
            match sftp.rename(temp.as_str(), remote).await {
                Ok(()) => Ok(()),
                // Created by someone else meanwhile.
                Err(error) => if sftp.posix_rename(temp.as_str(), remote).await.unwrap_or(false) { Ok(()) } else { Err(error) },
            }
        }.await;
        match finish {
            Ok(()) => Ok(Atomic::Done(done)),
            Err(error) => {
                let message = describe(&error);
                if !is_disconnected(&message) {
                    discard().await;
                }
                Err(message)
            }
        }
    }
}

impl Remote for Plain<'_> {
    fn workers(&self) -> usize {
        MAX_WORKERS
    }

    async fn read_dir(&self, dir: &str) -> Result<Vec<RemoteEntry>, String> {
        let mut entries = Vec::new();
        for entry in self.0.read_dir(dir).await.map_err(|error| describe(&error))? {
            let name = entry.file_name().to_string();
            if !usable_name(&name) {
                continue;
            }
            let metadata = entry.metadata();
            let (kind, size, mode) = match metadata.file_type() {
                FileType::Dir => (RemoteKind::Dir, 0, metadata.permissions),
                FileType::File => (RemoteKind::File, metadata.size.unwrap_or(0), metadata.permissions),
                FileType::Other => (RemoteKind::Special, 0, None),
                FileType::Symlink => match self.0.metadata(join(dir, &name)).await {
                    Ok(target) if target.file_type() == FileType::Dir => (RemoteKind::LinkToDir, 0, None),
                    Ok(target) if target.file_type() == FileType::File => (RemoteKind::File, target.size.unwrap_or(0), target.permissions),
                    Ok(_) => (RemoteKind::Special, 0, None),
                    Err(error) => match lost(&error) { Some(message) => return Err(message), None => (RemoteKind::Broken, 0, None) },
                },
            };
            entries.push(RemoteEntry { name, kind, size, mode: mode.map(|mode| mode & 0o7777) });
        }
        Ok(entries)
    }

    async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.0.create_dir(path).await.map_err(|error| describe(&error))
    }

    async fn put(&self, local: &Path, remote: &str, replace: bool, mode: Option<u32>, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        let sftp = self.0;
        let mut source = tokio::fs::File::open(local).await.map_err(|error| format!("无法读取本地文件：{error}"))?;
        let metadata = source.metadata().await.map_err(|error| format!("无法读取本地文件：{error}"))?;
        if !metadata.is_file() {
            return Err(SPECIAL.into());
        }
        progress.total = Some(metadata.len());
        let existing = if replace {
            match sftp.symlink_metadata(remote).await {
                Ok(attributes) => Some(attributes),
                Err(error) => match lost(&error) { Some(message) => return Err(message), None => None },
            }
        } else {
            None
        };
        // Overwriting keeps the existing mode; a new file gets the local one (without setuid bits).
        let new_mode = mode.map(|mode| mode & 0o777);
        let keep_mode = existing.as_ref().and_then(|attributes| attributes.permissions).map(|mode| mode & 0o7777);
        // A link is written through, so the file it points at is updated (like scp).
        let through_link = existing.as_ref().is_some_and(|attributes| attributes.file_type() == FileType::Symlink);
        if !through_link {
            match self.put_atomic(&mut source, remote, existing.as_ref(), keep_mode.or(new_mode), cancel, progress).await? {
                Atomic::Done(done) => {
                    progress.update(done, true);
                    return Ok(done);
                }
                Atomic::InPlace => {}
            }
        }
        // In place (the folder is not writable, the owner must be kept, or a link): the old content
        // is gone once this starts, so a failed copy removes the partial file.
        let target = sftp.open_with_flags(remote, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE).await.map_err(|error| describe(&error))?;
        match stream(&mut source, target, cancel, progress).await {
            Ok(done) => {
                if existing.is_none() {
                    if let Some(mode) = new_mode {
                        let _ = sftp.set_metadata(remote, FileAttributes { permissions: Some(mode), ..FileAttributes::empty() }).await;
                    }
                }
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

    async fn get(&self, remote: &str, local: &Path, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        sftp::download_with(self.0, remote, local, false, cancel, progress).await
    }
}

/// sudo on exec channels of the same connection. Each step is its own short command, so fewer run at once.
impl<O: Opener + Sync> Remote for Sudo<'_, O> {
    fn workers(&self) -> usize {
        2
    }

    async fn read_dir(&self, dir: &str) -> Result<Vec<RemoteEntry>, String> {
        let listing = self.list(dir).await?;
        Ok(listing.entries.into_iter().filter(|entry| usable_name(&entry.name)).map(|entry| {
            let kind = match (entry.kind, entry.link) {
                ("dir", false) => RemoteKind::Dir,
                ("dir", true) => RemoteKind::LinkToDir,
                // A link to a file (a broken one fails when it is read, with its reason).
                ("file", _) | ("link", _) => RemoteKind::File,
                _ => RemoteKind::Special,
            };
            let mode = if entry.link { None } else { entry.permissions.map(|mode| mode & 0o7777) };
            RemoteEntry { name: entry.name, kind, size: entry.size.unwrap_or(0), mode }
        }).collect())
    }

    async fn mkdir(&self, path: &str) -> Result<(), String> {
        Sudo::mkdir(self, path).await
    }

    async fn put(&self, local: &Path, remote: &str, replace: bool, mode: Option<u32>, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        // Overwriting keeps the existing owner and mode (see COMMIT_SCRIPT); a new file gets the local mode.
        let done = self.upload(local, remote, cancel, progress).await?;
        if !replace {
            if let Some(mode) = mode {
                self.chmod(remote, mode & 0o777).await?;
            }
        }
        Ok(done)
    }

    async fn get(&self, remote: &str, local: &Path, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        self.download(remote, local, cancel, progress).await
    }
}

/// Walks a remote folder for download. `name` is the folder's name at the destination.
pub async fn scan_remote<R: Remote>(remote: &R, path: &str, name: &str, cancel: &AtomicBool, found: &mut (dyn FnMut(u64, &str) + Send)) -> Result<Plan, String> {
    let mut plan = Plan::default();
    if !usable_name(name) {
        return Err("无法下载这个文件夹".into());
    }
    plan.items.push(Item { rel: name.into(), kind: ItemKind::Dir, source: path.into(), size: 0, mode: None });
    let mut stack = vec![(path.to_string(), name.to_string(), 1usize)];
    let mut files = 0u64;
    while let Some((dir, rel, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        found(files, &rel);
        let mut entries = match remote.read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) if is_disconnected(&error) => return Err(error),
            // The chosen folder itself must be readable.
            Err(error) if depth == 1 => return Err(error),
            Err(error) => { plan.failed.push(problem(&rel, format!("无法读取文件夹：{error}"))); continue; }
        };
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let mut subdirs = Vec::new();
        for entry in entries {
            let item_rel = child_rel(&rel, &entry.name);
            let source = join(&dir, &entry.name);
            match entry.kind {
                RemoteKind::Dir if depth >= MAX_DEPTH => plan.skipped.push(problem(&item_rel, TOO_DEEP)),
                RemoteKind::Dir => {
                    plan.items.push(Item { rel: item_rel.clone(), kind: ItemKind::Dir, source: source.clone(), size: 0, mode: entry.mode });
                    subdirs.push((source, item_rel, depth + 1));
                }
                RemoteKind::File => {
                    files += 1;
                    plan.items.push(Item { rel: item_rel, kind: ItemKind::File, source, size: entry.size, mode: entry.mode });
                }
                RemoteKind::LinkToDir => plan.skipped.push(problem(&item_rel, LINK_TO_DIR)),
                RemoteKind::Broken => plan.skipped.push(problem(&item_rel, BROKEN_LINK)),
                RemoteKind::Special => plan.skipped.push(problem(&item_rel, SPECIAL)),
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    found(files, "");
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// Checking the destination

/// What already sits at a destination name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Dir,
    File,
    Other,
}

/// Compares the plan's items in folder `dir` (relative, `""` = the destination itself) with what
/// that folder already holds. Returns the existing sub-folders that need the same check.
pub fn classify(plan: &mut Plan, dir: &str, existing: &HashMap<String, Existing>, blocked: &mut Vec<String>) -> Vec<String> {
    let mut next = Vec::new();
    for item in plan.items.iter().filter(|item| split_rel(&item.rel).0 == dir) {
        let name = split_rel(&item.rel).1;
        let reason = match (item.kind, existing.get(name)) {
            (_, None) => continue,
            (ItemKind::Dir, Some(Existing::Dir)) => {
                plan.existing_dirs.insert(item.rel.clone());
                next.push(item.rel.clone());
                continue;
            }
            (ItemKind::File, Some(Existing::File)) => {
                plan.conflicts.push(item.rel.clone());
                continue;
            }
            (ItemKind::Dir, Some(_)) => "目标位置已有同名文件，无法合并文件夹",
            (ItemKind::File, Some(Existing::Dir)) => "目标位置已有同名文件夹",
            (ItemKind::File, Some(Existing::Other)) => "目标位置已有同名的特殊文件",
        };
        plan.failed.push(problem(&item.rel, reason));
        blocked.push(item.rel.clone());
    }
    next
}

/// Drops blocked items and everything inside them; the blocked folder's entry counts what it held.
fn drop_blocked(plan: &mut Plan, blocked: &[String]) {
    if blocked.is_empty() {
        return;
    }
    let mut inside: HashMap<&str, u64> = HashMap::new();
    plan.items.retain(|item| match blocked.iter().find(|root| is_within(&item.rel, root)) {
        Some(root) => {
            if item.kind == ItemKind::File && item.rel != *root {
                *inside.entry(root.as_str()).or_default() += 1;
            }
            false
        }
        None => true,
    });
    for failure in plan.failed.iter_mut() {
        if let Some(count) = inside.get(failure.path.as_str()) {
            failure.reason = format!("{}（其中 {count} 个文件未传输）", failure.reason);
        }
    }
}

/// Finds what already exists in the remote destination folder `dest`.
pub async fn check_remote<R: Remote>(remote: &R, plan: &mut Plan, dest: &str, cancel: &AtomicBool) -> Result<(), String> {
    let mut queue = vec![String::new()];
    let mut blocked = Vec::new();
    while let Some(dir) = queue.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        let path = if dir.is_empty() { dest.to_string() } else { join(dest, &dir) };
        let existing: HashMap<String, Existing> = match remote.read_dir(&path).await {
            Ok(entries) => entries.into_iter().map(|entry| {
                let kind = match entry.kind {
                    RemoteKind::Dir | RemoteKind::LinkToDir => Existing::Dir,
                    RemoteKind::File | RemoteKind::Broken => Existing::File,
                    RemoteKind::Special => Existing::Other,
                };
                (entry.name, kind)
            }).collect(),
            Err(error) if is_disconnected(&error) => return Err(error),
            // An unreadable folder: copies into it report their own errors.
            Err(_) => HashMap::new(),
        };
        queue.extend(classify(plan, &dir, &existing, &mut blocked));
    }
    drop_blocked(plan, &blocked);
    Ok(())
}

/// Finds what already exists in the local destination folder `dest`.
pub fn check_local(plan: &mut Plan, dest: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut queue = vec![String::new()];
    let mut blocked = Vec::new();
    while let Some(dir) = queue.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        let path = if dir.is_empty() { dest.to_path_buf() } else { dest.join(&dir) };
        let mut existing = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(&path) {
            for entry in entries.filter_map(Result::ok) {
                let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
                let kind = match std::fs::metadata(entry.path()) {
                    Ok(metadata) if metadata.is_dir() => Existing::Dir,
                    Ok(metadata) if metadata.is_file() => Existing::File,
                    Ok(_) => Existing::Other,
                    Err(_) => Existing::File,
                };
                existing.insert(name, kind);
            }
        }
        queue.extend(classify(plan, &dir, &existing, &mut blocked));
    }
    drop_blocked(plan, &blocked);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Running a plan

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TreeProgress {
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// The file being copied (relative path).
    pub current: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    /// Files copied.
    pub files: u64,
    /// Files that were to be copied.
    pub files_total: u64,
    /// Folders created (existing ones are merged into and not counted).
    pub dirs: u64,
    pub bytes: u64,
    pub skipped: Vec<Problem>,
    pub failed: Vec<Problem>,
    pub cancelled: bool,
}

/// Where a plan's items go.
pub trait Sink: Sync {
    fn workers(&self) -> usize;
    fn mkdir(&self, item: &Item) -> impl Future<Output = Result<(), String>> + Send;
    fn copy(&self, item: &Item, replace: bool, cancel: &AtomicBool, progress: &mut Progress<'_>) -> impl Future<Output = Result<u64, String>> + Send;
}

pub struct UploadTo<'a, R: Remote> {
    pub remote: &'a R,
    pub dest: String,
}

impl<R: Remote> Sink for UploadTo<'_, R> {
    fn workers(&self) -> usize {
        self.remote.workers()
    }

    async fn mkdir(&self, item: &Item) -> Result<(), String> {
        self.remote.mkdir(&join(&self.dest, &item.rel)).await
    }

    async fn copy(&self, item: &Item, replace: bool, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        self.remote.put(Path::new(&item.source), &join(&self.dest, &item.rel), replace, item.mode, cancel, progress).await
    }
}

pub struct DownloadTo<'a, R: Remote> {
    pub remote: &'a R,
    pub dest: PathBuf,
}

#[cfg(unix)]
fn set_local_mode(path: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o777));
    }
}

#[cfg(not(unix))]
fn set_local_mode(_: &Path, _: Option<u32>) {}

impl<R: Remote> Sink for DownloadTo<'_, R> {
    fn workers(&self) -> usize {
        self.remote.workers()
    }

    async fn mkdir(&self, item: &Item) -> Result<(), String> {
        tokio::fs::create_dir(self.dest.join(&item.rel)).await.map_err(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => "权限不足：无法在本地创建文件夹".to_string(),
            _ => format!("无法在本地创建文件夹：{error}"),
        })
    }

    async fn copy(&self, item: &Item, _replace: bool, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
        let local = self.dest.join(&item.rel);
        let done = self.remote.get(&item.source, &local, cancel, progress).await?;
        set_local_mode(&local, item.mode);
        Ok(done)
    }
}

struct Tally {
    files_done: u64,
    bytes_done: u64,
    in_flight: [u64; MAX_WORKERS],
    current: String,
    last: Option<Instant>,
    failed: Vec<Problem>,
    fatal: Option<String>,
}

/// Runs a plan. `overwrite`: the conflicts to overwrite (`None` = all of them; the rest are
/// skipped). Returns `Err` only when the connection is lost; per-file failures are in the summary.
pub async fn run<S: Sink>(sink: &S, plan: Plan, overwrite: Option<&HashSet<String>>, cancel: &AtomicBool, report: &(dyn Fn(TreeProgress) + Sync)) -> Result<Summary, String> {
    let mut summary = Summary { skipped: plan.skipped, failed: plan.failed, ..Summary::default() };
    let conflicts: HashSet<&str> = plan.conflicts.iter().map(String::as_str).collect();
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for item in &plan.items {
        match item.kind {
            ItemKind::Dir => dirs.push(item),
            ItemKind::File if conflicts.contains(item.rel.as_str()) && overwrite.is_some_and(|chosen| !chosen.contains(&item.rel)) =>
                summary.skipped.push(problem(&item.rel, EXISTS_SKIPPED)),
            ItemKind::File => files.push(item),
        }
    }
    // Folders first, parents before children, so every file has its folder.
    let mut failed_dirs: Vec<(String, usize)> = Vec::new();
    for dir in dirs {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        if plan.existing_dirs.contains(&dir.rel) || failed_dirs.iter().any(|(root, _)| is_within(&dir.rel, root)) {
            continue;
        }
        match sink.mkdir(dir).await {
            Ok(()) => summary.dirs += 1,
            Err(error) if is_disconnected(&error) => return Err(error),
            Err(error) => {
                failed_dirs.push((dir.rel.clone(), summary.failed.len()));
                summary.failed.push(problem(&dir.rel, error));
            }
        }
    }
    if !failed_dirs.is_empty() {
        let mut lost = vec![0u64; failed_dirs.len()];
        files.retain(|file| match failed_dirs.iter().position(|(root, _)| is_within(&file.rel, root)) {
            Some(index) => { lost[index] += 1; false }
            None => true,
        });
        for ((_, at), count) in failed_dirs.iter().zip(lost) {
            if count > 0 {
                let failure = &mut summary.failed[*at];
                failure.reason = format!("{}（其中 {count} 个文件未传输）", failure.reason);
            }
        }
    }

    summary.files_total = files.len() as u64;
    let bytes_total: u64 = files.iter().map(|item| item.size).sum();
    let conflicts = &conflicts;
    let tally = Mutex::new(Tally { files_done: 0, bytes_done: 0, in_flight: [0; MAX_WORKERS], current: String::new(), last: None, failed: Vec::new(), fatal: None });
    let lock = || tally.lock().unwrap_or_else(|error| error.into_inner());
    let files_total = summary.files_total;
    let emit = |tally: &mut Tally, force: bool| {
        if force || tally.last.is_none_or(|at| at.elapsed() >= REPORT_EVERY) {
            tally.last = Some(Instant::now());
            report(TreeProgress {
                files_done: tally.files_done,
                files_total,
                bytes_done: tally.bytes_done + tally.in_flight.iter().sum::<u64>(),
                bytes_total,
                current: tally.current.clone(),
            });
        }
    };
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(summary.cancelled);
    let workers = sink.workers().clamp(1, MAX_WORKERS);
    let files = &files;
    let worker = |slot: usize| {
        let (lock, emit, next, stop) = (&lock, &emit, &next, &stop);
        async move {
            if slot >= workers {
                return;
            }
            loop {
                if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                    return;
                }
                let Some(item) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { return };
                {
                    let mut tally = lock();
                    tally.current = item.rel.clone();
                    emit(&mut tally, false);
                }
                let mut progress = Progress::new(move |done, _| {
                    let mut tally = lock();
                    tally.in_flight[slot] = done;
                    emit(&mut tally, false);
                });
                let replace = conflicts.contains(item.rel.as_str());
                let result = sink.copy(item, replace, cancel, &mut progress).await;
                drop(progress);
                let mut tally = lock();
                tally.in_flight[slot] = 0;
                match result {
                    Ok(bytes) => {
                        tally.files_done += 1;
                        tally.bytes_done += bytes;
                        emit(&mut tally, false);
                    }
                    Err(error) if error == CANCELLED => return,
                    Err(error) if is_disconnected(&error) => {
                        tally.fatal.get_or_insert(error);
                        stop.store(true, Ordering::Relaxed);
                        return;
                    }
                    Err(error) => tally.failed.push(problem(&item.rel, error)),
                }
            }
        }
    };
    tokio::join!(worker(0), worker(1), worker(2), worker(3));
    let mut tally = lock();
    if let Some(error) = tally.fatal.take() {
        return Err(error);
    }
    emit(&mut tally, true);
    summary.cancelled |= cancel.load(Ordering::Relaxed);
    summary.files = tally.files_done;
    summary.bytes = tally.bytes_done;
    let mut failed = std::mem::take(&mut tally.failed);
    failed.sort_by(|a, b| a.path.cmp(&b.path));
    summary.failed.extend(failed);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(plan: &Plan) -> Vec<(String, ItemKind)> {
        plan.items.iter().map(|item| (item.rel.clone(), item.kind)).collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bento-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn relative_paths() {
        assert_eq!(split_rel("a/b/c.txt"), ("a/b", "c.txt"));
        assert_eq!(split_rel("top"), ("", "top"));
        assert!(is_within("a/b", "a") && is_within("a", "a"));
        assert!(!is_within("ab", "a") && !is_within("a", "a/b"));
        let temp = upload_temp("/srv/app/新 文件.txt").unwrap();
        assert!(temp.starts_with("/srv/app/.新 文件.txt.bento-upload-"), "{temp}");
        assert_ne!(temp, upload_temp("/srv/app/新 文件.txt").unwrap());
        assert!(upload_temp("/srv/..").is_none());
        assert!(upload_temp(&format!("/x/{}", "长".repeat(100))).unwrap().len() < 255 + 3);
    }

    #[cfg(unix)]
    #[test]
    fn local_scan_keeps_structure_and_skips_links_to_folders() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = scratch("scan");
        let top = root.join("项目 A");
        std::fs::create_dir_all(top.join("src/深 层")).unwrap();
        std::fs::create_dir_all(top.join("空文件夹")).unwrap();
        std::fs::write(top.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(top.join("src/深 层/数据 1.txt"), "12345").unwrap();
        std::fs::write(top.join("run.sh"), "#!/bin/sh").unwrap();
        std::fs::set_permissions(top.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(top.join(".DS_Store"), "x").unwrap();
        symlink(&top, top.join("src/loop")).unwrap();
        symlink(top.join("run.sh"), top.join("link.sh")).unwrap();
        symlink(root.join("missing"), top.join("broken")).unwrap();
        let fifo = std::ffi::CString::new(top.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        let single = root.join("single.txt");
        std::fs::write(&single, "one").unwrap();

        let cancel = AtomicBool::new(false);
        let mut reports = 0;
        let plan = scan_local(&[top.clone(), single.clone(), root.join("gone")], &cancel, &mut |_, _| reports += 1).unwrap();
        use ItemKind::*;
        assert_eq!(items(&plan), [
            ("项目 A".into(), Dir), ("single.txt".into(), File),
            ("项目 A/link.sh".into(), File), ("项目 A/run.sh".into(), File), ("项目 A/src".into(), Dir), ("项目 A/空文件夹".into(), Dir),
            ("项目 A/src/main.rs".into(), File), ("项目 A/src/深 层".into(), Dir),
            ("项目 A/src/深 层/数据 1.txt".into(), File),
        ]);
        assert!(reports >= 2);
        let run = plan.items.iter().find(|item| item.rel.ends_with("run.sh")).unwrap();
        assert_eq!(run.mode, Some(0o755));
        let link = plan.items.iter().find(|item| item.rel.ends_with("link.sh")).unwrap();
        assert_eq!((link.size, link.source.ends_with("link.sh")), (9, true));
        let reasons: HashMap<&str, &str> = plan.skipped.iter().map(|p| (p.path.as_str(), p.reason.as_str())).collect();
        assert_eq!(reasons["项目 A/src/loop"], LINK_TO_DIR);
        assert_eq!(reasons["项目 A/broken"], BROKEN_LINK);
        assert_eq!(reasons["项目 A/pipe"], SPECIAL);
        assert_eq!(plan.failed.len(), 1, "{:?}", plan.failed);
        assert!(plan.failed[0].path.ends_with("gone"));
        let view = plan.view();
        assert_eq!((view.files, view.dirs, view.bytes, view.notices), (5, 4, 3 + 9 + 9 + 12 + 5, 4));

        // The same name chosen twice; a cancelled scan stops.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("single.txt"), "two").unwrap();
        let twice = scan_local(&[single.clone(), other.join("single.txt")], &cancel, &mut |_, _| {}).unwrap();
        assert_eq!(twice.items.len(), 1);
        assert!(twice.failed[0].reason.contains("同名"));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(scan_local(&[top], &cancel, &mut |_, _| {}).unwrap_err(), CANCELLED);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn item(rel: &str, kind: ItemKind) -> Item {
        Item { rel: rel.into(), kind, source: format!("/src/{rel}"), size: 1, mode: None }
    }

    #[test]
    fn destination_check_merges_folders_and_flags_conflicts() {
        use ItemKind::*;
        let mut plan = Plan { items: vec![
            item("site", Dir), item("site/index.html", File), item("site/css", Dir), item("site/css/a.css", File),
            item("site/img", Dir), item("site/img/1.png", File), item("site/img/2.png", File), item("site/new.txt", File),
            item("notes.txt", File), item("logs", File),
        ], ..Plan::default() };
        let listings: HashMap<&str, HashMap<String, Existing>> = HashMap::from([
            ("", HashMap::from([("site".into(), Existing::Dir), ("notes.txt".into(), Existing::File), ("logs".into(), Existing::Dir)])),
            ("site", HashMap::from([("index.html".into(), Existing::File), ("css".into(), Existing::Dir), ("img".into(), Existing::File)])),
            ("site/css", HashMap::from([("a.css".into(), Existing::File)])),
        ]);
        let mut queue = vec![String::new()];
        let mut blocked = Vec::new();
        let mut listed = Vec::new();
        while let Some(dir) = queue.pop() {
            listed.push(dir.clone());
            let existing = listings.get(dir.as_str()).cloned().unwrap_or_default();
            queue.extend(classify(&mut plan, &dir, &existing, &mut blocked));
        }
        drop_blocked(&mut plan, &blocked);
        listed.sort();
        assert_eq!(listed, ["", "site", "site/css"], "only folders that exist are listed");
        let mut conflicts = plan.conflicts.clone();
        conflicts.sort();
        assert_eq!(conflicts, ["notes.txt", "site/css/a.css", "site/index.html"]);
        assert!(plan.existing_dirs.contains("site") && plan.existing_dirs.contains("site/css"));
        assert!(items(&plan).iter().all(|(rel, _)| !rel.starts_with("site/img") && rel != "logs"));
        let failed: HashMap<&str, &str> = plan.failed.iter().map(|p| (p.path.as_str(), p.reason.as_str())).collect();
        assert_eq!(failed["site/img"], "目标位置已有同名文件，无法合并文件夹（其中 2 个文件未传输）");
        assert_eq!(failed["logs"], "目标位置已有同名文件夹");
    }

    /// A sink that records calls and fails on request, for the scheduling logic.
    struct Fake {
        calls: Mutex<Vec<String>>,
        fail: Vec<&'static str>,
        cancel_after: Option<usize>,
        cancel: AtomicBool,
    }

    impl Sink for Fake {
        fn workers(&self) -> usize { 3 }
        async fn mkdir(&self, item: &Item) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("mkdir {}", item.rel));
            if self.fail.contains(&item.rel.as_str()) { Err("权限不足：当前用户无权执行此操作".into()) } else { Ok(()) }
        }
        async fn copy(&self, item: &Item, replace: bool, cancel: &AtomicBool, progress: &mut Progress<'_>) -> Result<u64, String> {
            tokio::task::yield_now().await;
            if cancel.load(Ordering::Relaxed) { return Err(CANCELLED.into()); }
            let count = { let mut calls = self.calls.lock().unwrap(); calls.push(format!("copy {}{}", item.rel, if replace { " (replace)" } else { "" })); calls.len() };
            progress.update(item.size, true);
            if self.cancel_after.is_some_and(|after| count >= after) { self.cancel.store(true, Ordering::Relaxed); }
            if self.fail.contains(&item.rel.as_str()) { return Err("权限不足：当前用户无权执行此操作".into()); }
            if item.rel == "lost" { return Err(format!("{}，请重新连接", sftp::DISCONNECTED)); }
            Ok(item.size)
        }
    }

    fn fake(fail: Vec<&'static str>) -> Fake {
        Fake { calls: Mutex::new(Vec::new()), fail, cancel_after: None, cancel: AtomicBool::new(false) }
    }

    #[test]
    fn run_creates_folders_first_and_keeps_going_after_failures() {
        use ItemKind::*;
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let plan = || Plan {
            items: vec![
                item("a", Dir), item("a/x.txt", File), item("a/empty", Dir), item("a/locked", Dir), item("a/locked/1", File),
                item("a/locked/sub", Dir), item("a/locked/sub/2", File), item("a/bad.txt", File), item("a/old.txt", File), item("a/keep.txt", File),
            ],
            conflicts: vec!["a/old.txt".into(), "a/keep.txt".into()],
            existing_dirs: HashSet::from(["a".to_string()]),
            skipped: vec![problem("a/loop", LINK_TO_DIR)],
            ..Plan::default()
        };
        let sink = fake(vec!["a/locked", "a/bad.txt"]);
        let reports = Mutex::new(Vec::new());
        let overwrite = HashSet::from(["a/old.txt".to_string()]);
        let summary = runtime.block_on(run(&sink, plan(), Some(&overwrite), &sink.cancel, &|progress| reports.lock().unwrap().push(progress))).unwrap();
        let calls = sink.calls.lock().unwrap().clone();
        assert_eq!(&calls[..2], ["mkdir a/empty", "mkdir a/locked"], "existing folders are not created; nothing under a failed one");
        let mut copies: Vec<&String> = calls[2..].iter().collect();
        copies.sort();
        assert_eq!(copies, ["copy a/bad.txt", "copy a/old.txt (replace)", "copy a/x.txt"]);
        assert_eq!((summary.files, summary.files_total, summary.dirs, summary.bytes, summary.cancelled), (2, 3, 1, 2, false));
        let failed: Vec<(&str, &str)> = summary.failed.iter().map(|p| (p.path.as_str(), p.reason.as_str())).collect();
        assert_eq!(failed, [("a/locked", "权限不足：当前用户无权执行此操作（其中 2 个文件未传输）"), ("a/bad.txt", "权限不足：当前用户无权执行此操作")]);
        let skipped: Vec<&str> = summary.skipped.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(skipped, ["a/loop", "a/keep.txt"]);
        let last = reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!((last.files_done, last.files_total, last.bytes_done, last.bytes_total), (2, 3, 2, 3));

        // None = overwrite every conflict.
        let sink = fake(vec![]);
        let summary = runtime.block_on(run(&sink, plan(), None, &sink.cancel, &|_| {})).unwrap();
        assert_eq!(summary.files, 6);
        assert!(sink.calls.lock().unwrap().contains(&"copy a/keep.txt (replace)".to_string()));
    }

    #[test]
    fn run_stops_on_cancel_and_on_a_lost_connection() {
        use ItemKind::*;
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let many = Plan { items: (0..40).map(|index| item(&format!("f{index:02}"), File)).collect(), ..Plan::default() };
        let sink = Fake { cancel_after: Some(5), ..fake(vec![]) };
        let summary = runtime.block_on(run(&sink, many, None, &sink.cancel, &|_| {})).unwrap();
        assert!(summary.cancelled);
        assert!(summary.files >= 5 && summary.files < 10, "{}", summary.files);
        assert!(summary.failed.is_empty());

        let lost = Plan { items: vec![item("lost", File), item("b", File), item("c", File), item("d", File), item("e", File)], ..Plan::default() };
        let sink = fake(vec![]);
        let error = runtime.block_on(run(&sink, lost, None, &sink.cancel, &|_| {})).unwrap_err();
        assert!(is_disconnected(&error));
    }

    // -----------------------------------------------------------------------------------------
    // Against a real sshd (`BENTO_SFTP_TEST`, see sftp.rs). The server is on this machine, so the
    // remote side is checked with std::fs.

    #[cfg(unix)]
    fn tree_files(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                if metadata.is_dir() { stack.push(path); out.push((rel, None)); }
                else if metadata.is_file() { out.push((rel, Some(std::fs::read(&path).unwrap()))); }
                else { out.push((format!("{rel} (link/special)"), None)); }
            }
        }
        out.sort();
        out
    }

    #[cfg(unix)]
    fn build_source(root: &Path) -> PathBuf {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let top = root.join("网站 v2");
        for dir in ["css", "js/vendor", "空 目录", "a/b/c/d"] { std::fs::create_dir_all(top.join(dir)).unwrap(); }
        std::fs::write(top.join("index.html"), "<h1>新</h1>").unwrap();
        std::fs::write(top.join("css/样式 表.css"), "body{}").unwrap();
        std::fs::write(top.join("js/vendor/lib.js"), vec![b'x'; 700_000]).unwrap();
        std::fs::write(top.join("a/b/c/d/deep.txt"), "deep").unwrap();
        std::fs::write(top.join("deploy.sh"), "#!/bin/sh\necho hi\n").unwrap();
        std::fs::set_permissions(top.join("deploy.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(top.join("old.txt"), "new content").unwrap();
        std::fs::write(top.join("keep.txt"), "new content").unwrap();
        symlink(&top, top.join("js/loop")).unwrap();
        symlink("index.html", top.join("home.html")).unwrap();
        top
    }

    #[cfg(unix)]
    #[test]
    fn live_tree_round_trip() {
        use super::super::hosts::{AuthMethod, SshHost};
        use super::super::sftp::{connect, ConnectRequest, Outcome, Prompt};
        use std::os::unix::fs::PermissionsExt;
        let Ok(spec) = std::env::var("BENTO_SFTP_TEST") else { return };
        let parts: Vec<&str> = spec.splitn(5, ':').collect();
        let [address, port, user, key, dir] = parts[..] else { panic!("bad BENTO_SFTP_TEST") };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let known = PathBuf::from(dir).join("known_hosts_tree");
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
            let remote = Plain(&session.sftp);
            let cancel = AtomicBool::new(false);

            let local = scratch("live-local");
            let top = build_source(&local);
            let dest = PathBuf::from(dir).join(format!("bento-tree-dest-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dest);
            // Existing content: a folder to merge into with two files already there and a file where a folder goes.
            std::fs::create_dir_all(dest.join("网站 v2/css")).unwrap();
            std::fs::write(dest.join("网站 v2/old.txt"), "old").unwrap();
            std::fs::write(dest.join("网站 v2/keep.txt"), "old").unwrap();
            std::fs::set_permissions(dest.join("网站 v2/old.txt"), std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::write(dest.join("网站 v2/空 目录"), "a file in the way").unwrap();
            std::fs::write(dest.join("unrelated.txt"), "stay").unwrap();
            let dest_text = dest.to_str().unwrap().to_string();

            let mut plan = scan_local(&[top.clone()], &cancel, &mut |_, _| {}).unwrap();
            check_remote(&remote, &mut plan, &dest_text, &cancel).await.unwrap();
            let mut conflicts = plan.conflicts.clone();
            conflicts.sort();
            assert_eq!(conflicts, ["网站 v2/keep.txt", "网站 v2/old.txt"]);
            assert!(plan.failed.iter().any(|p| p.path == "网站 v2/空 目录" && p.reason.contains("同名文件")));
            let overwrite = HashSet::from(["网站 v2/old.txt".to_string()]);
            let reports = Mutex::new(0);
            let summary = run(&UploadTo { remote: &remote, dest: dest_text.clone() }, plan, Some(&overwrite), &cancel, &|_| *reports.lock().unwrap() += 1).await.unwrap();
            assert!(!summary.cancelled);
            assert_eq!((summary.files, summary.files_total), (7, 7), "{summary:?}");
            assert_eq!(summary.failed.len(), 1, "{:?}", summary.failed);
            let skipped: HashSet<&str> = summary.skipped.iter().map(|p| p.path.as_str()).collect();
            assert_eq!(skipped, HashSet::from(["网站 v2/js/loop", "网站 v2/keep.txt"]));
            assert!(*reports.lock().unwrap() >= 1);
            let site = dest.join("网站 v2");
            assert_eq!(std::fs::read_to_string(site.join("old.txt")).unwrap(), "new content");
            assert_eq!(std::fs::metadata(site.join("old.txt")).unwrap().permissions().mode() & 0o777, 0o600, "overwrite keeps the mode");
            assert_eq!(std::fs::read_to_string(site.join("keep.txt")).unwrap(), "old");
            assert_eq!(std::fs::metadata(site.join("deploy.sh")).unwrap().permissions().mode() & 0o777, 0o755, "new file keeps the executable bit");
            assert_eq!(std::fs::read(site.join("js/vendor/lib.js")).unwrap().len(), 700_000);
            assert_eq!(std::fs::read_to_string(site.join("a/b/c/d/deep.txt")).unwrap(), "deep");
            assert_eq!(std::fs::read_to_string(site.join("home.html")).unwrap(), "<h1>新</h1>", "a link to a file is copied as a file");
            assert!(std::fs::symlink_metadata(site.join("home.html")).unwrap().is_file());
            assert!(!site.join("js/loop").exists());
            assert_eq!(std::fs::read_to_string(dest.join("unrelated.txt")).unwrap(), "stay");
            assert!(tree_files(&dest).iter().all(|(rel, _)| !rel.contains(".bento-upload-")));

            // Permission failure: one folder is read-only on the server; the rest still goes.
            let again = scratch("live-again");
            std::fs::create_dir_all(again.join("box/locked")).unwrap();
            std::fs::create_dir_all(again.join("box/open")).unwrap();
            std::fs::write(again.join("box/locked/x.txt"), "x").unwrap();
            std::fs::write(again.join("box/open/y.txt"), "y").unwrap();
            std::fs::create_dir_all(dest.join("box/locked")).unwrap();
            std::fs::set_permissions(dest.join("box/locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
            let mut plan = scan_local(&[again.join("box")], &cancel, &mut |_, _| {}).unwrap();
            check_remote(&remote, &mut plan, &dest_text, &cancel).await.unwrap();
            let summary = run(&UploadTo { remote: &remote, dest: dest_text.clone() }, plan, None, &cancel, &|_| {}).await.unwrap();
            assert_eq!((summary.files, summary.files_total), (1, 2));
            assert_eq!(summary.failed.len(), 1);
            assert_eq!(summary.failed[0].path, "box/locked/x.txt");
            assert!(summary.failed[0].reason.starts_with("权限不足"), "{}", summary.failed[0].reason);
            assert_eq!(std::fs::read_to_string(dest.join("box/open/y.txt")).unwrap(), "y");
            std::fs::set_permissions(dest.join("box/locked"), std::fs::Permissions::from_mode(0o755)).unwrap();

            // Download the uploaded folder (plus a link loop and a FIFO on the server) into a local
            // folder that already has a copy of one file.
            std::os::unix::fs::symlink(&site, site.join("css/up")).unwrap();
            let fifo = std::ffi::CString::new(site.join("fifo").to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
            let back = scratch("live-back");
            std::fs::create_dir_all(back.join("网站 v2")).unwrap();
            std::fs::write(back.join("网站 v2/index.html"), "local").unwrap();
            let mut found = 0;
            let mut plan = scan_remote(&remote, site.to_str().unwrap(), "网站 v2", &cancel, &mut |files, _| found = files).await.unwrap();
            assert_eq!(found, 9, "the file left in the way of 空 目录 is a file on the server");
            check_local(&mut plan, &back, &cancel).unwrap();
            assert_eq!(plan.conflicts, ["网站 v2/index.html"]);
            let reasons: HashMap<&str, &str> = plan.skipped.iter().map(|p| (p.path.as_str(), p.reason.as_str())).collect();
            assert_eq!(reasons["网站 v2/css/up"], LINK_TO_DIR);
            assert_eq!(reasons["网站 v2/fifo"], SPECIAL);
            let summary = run(&DownloadTo { remote: &remote, dest: back.clone() }, plan, Some(&HashSet::new()), &cancel, &|_| {}).await.unwrap();
            assert_eq!((summary.files, summary.files_total, summary.failed.len()), (8, 8, 0), "{summary:?}");
            assert_eq!(std::fs::read_to_string(back.join("网站 v2/index.html")).unwrap(), "local", "skipped");
            let got = back.join("网站 v2");
            assert_eq!(std::fs::read_to_string(got.join("空 目录")).unwrap(), "a file in the way");
            assert!(got.join("a/b/c/d").is_dir());
            assert_eq!(std::fs::read(got.join("js/vendor/lib.js")).unwrap(), std::fs::read(site.join("js/vendor/lib.js")).unwrap());
            assert_eq!(std::fs::metadata(got.join("deploy.sh")).unwrap().permissions().mode() & 0o777, 0o755);
            assert!(tree_files(&back).iter().all(|(rel, _)| !rel.contains(".bento-download")));
            std::fs::remove_file(site.join("fifo")).unwrap();
            std::fs::remove_file(site.join("css/up")).unwrap();

            // Cancel during a big file: what was copied stays complete, nothing half written remains.
            let big = scratch("live-big");
            std::fs::create_dir_all(big.join("bulk")).unwrap();
            std::fs::write(big.join("bulk/0-big.bin"), vec![7u8; 96 * 1024 * 1024]).unwrap();
            for index in 0..30 { std::fs::write(big.join(format!("bulk/s{index:02}.txt")), format!("small {index}")).unwrap(); }
            let mut plan = scan_local(&[big.join("bulk")], &cancel, &mut |_, _| {}).unwrap();
            check_remote(&remote, &mut plan, &dest_text, &cancel).await.unwrap();
            let stop = AtomicBool::new(false);
            let summary = run(&UploadTo { remote: &remote, dest: dest_text.clone() }, plan, None, &stop, &|progress| {
                if progress.bytes_done > 0 && progress.files_done >= 3 { stop.store(true, Ordering::Relaxed); }
            }).await.unwrap();
            assert!(summary.cancelled, "{summary:?}");
            assert!(summary.files < summary.files_total);
            let uploaded = tree_files(&dest.join("bulk"));
            assert!(uploaded.iter().all(|(rel, _)| !rel.contains(".bento-upload-")), "{uploaded:?}");
            for (rel, data) in &uploaded {
                let data = data.as_ref().unwrap();
                assert_eq!(data, &std::fs::read(big.join("bulk").join(rel)).unwrap(), "{rel} is complete");
            }
            assert!(!uploaded.iter().any(|(rel, _)| rel == "0-big.bin"), "the big file was cancelled");

            // A single file into an existing name, replaced in place of a link (written through).
            std::fs::write(dest.join("target.txt"), "t").unwrap();
            std::os::unix::fs::symlink("target.txt", dest.join("alias.txt")).unwrap();
            let one = scratch("live-one");
            std::fs::write(one.join("alias.txt"), "через ссылку").unwrap();
            let mut plan = scan_local(&[one.join("alias.txt")], &cancel, &mut |_, _| {}).unwrap();
            check_remote(&remote, &mut plan, &dest_text, &cancel).await.unwrap();
            assert_eq!(plan.conflicts, ["alias.txt"]);
            let summary = run(&UploadTo { remote: &remote, dest: dest_text.clone() }, plan, None, &cancel, &|_| {}).await.unwrap();
            assert_eq!(summary.files, 1);
            assert!(std::fs::symlink_metadata(dest.join("alias.txt")).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_to_string(dest.join("target.txt")).unwrap(), "через ссылку");

            session.close().await;
            for path in [&local, &again, &back, &big, &one] { let _ = std::fs::remove_dir_all(path); }
            let _ = std::fs::remove_dir_all(&dest);
        });
    }

    /// The same through sudo (`BENTO_SUDO_TEST`, see sudo.rs; the fake sudo runs as this user).
    #[cfg(unix)]
    #[test]
    fn live_sudo_tree() {
        use super::super::hosts::{AuthMethod, SshHost};
        use super::super::sftp::{connect, ConnectRequest, Outcome, Prompt};
        use super::super::sudo::{Auth, Sudo};
        use std::os::unix::fs::PermissionsExt;
        let Ok(spec) = std::env::var("BENTO_SUDO_TEST") else { return };
        let parts: Vec<&str> = spec.splitn(6, ':').collect();
        let [address, port, user, key, dir, _fake] = parts[..] else { panic!("bad BENTO_SUDO_TEST") };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let known = PathBuf::from(dir).join("known_hosts_sudo_tree");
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
            let su = Sudo { opener: &session, auth: Auth::Password("bento-sudo".into()) };
            let cancel = AtomicBool::new(false);
            let local = scratch("sudo-local");
            let top = build_source(&local);
            let dest = PathBuf::from(dir).join(format!("bento-sudo-tree-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dest);
            std::fs::create_dir_all(dest.join("网站 v2")).unwrap();
            std::fs::write(dest.join("网站 v2/old.txt"), "old").unwrap();
            std::fs::set_permissions(dest.join("网站 v2/old.txt"), std::fs::Permissions::from_mode(0o600)).unwrap();
            let dest_text = dest.to_str().unwrap().to_string();
            let mut plan = scan_local(&[top], &cancel, &mut |_, _| {}).unwrap();
            check_remote(&su, &mut plan, &dest_text, &cancel).await.unwrap();
            assert_eq!(plan.conflicts, ["网站 v2/old.txt"]);
            let summary = run(&UploadTo { remote: &su, dest: dest_text.clone() }, plan, None, &cancel, &|_| {}).await.unwrap();
            assert_eq!((summary.files, summary.files_total, summary.failed.len()), (8, 8, 0), "{summary:?}");
            let site = dest.join("网站 v2");
            assert!(site.join("空 目录").is_dir() && site.join("a/b/c/d").is_dir());
            assert_eq!(std::fs::read_to_string(site.join("old.txt")).unwrap(), "new content");
            assert_eq!(std::fs::metadata(site.join("old.txt")).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(site.join("deploy.sh")).unwrap().permissions().mode() & 0o777, 0o755);
            assert_eq!(std::fs::read(site.join("js/vendor/lib.js")).unwrap().len(), 700_000);
            assert!(tree_files(&dest).iter().all(|(rel, _)| !rel.contains(".bento-save-")));

            let back = scratch("sudo-back");
            let mut plan = scan_remote(&su, site.to_str().unwrap(), "网站 v2", &cancel, &mut |_, _| {}).await.unwrap();
            check_local(&mut plan, &back, &cancel).unwrap();
            let summary = run(&DownloadTo { remote: &su, dest: back.clone() }, plan, None, &cancel, &|_| {}).await.unwrap();
            assert_eq!((summary.files, summary.failed.len()), (8, 0), "{summary:?}");
            assert_eq!(tree_files(&back.join("网站 v2")), tree_files(&site));
            session.close().await;
            for path in [&local, &back, &dest] { let _ = std::fs::remove_dir_all(path); }
        });
    }
}
