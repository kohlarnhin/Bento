//! Remote hosts: saved SSH hosts, SSH terminals (the system ssh in a Bento PTY) and SFTP files.

pub mod edit;
pub mod hosts;
pub mod known_hosts;
pub mod sftp;
pub mod ssh_args;
pub mod ssh_config;
pub mod text;

use hosts::{HostDraft, SshHost};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

/// Terminals of a remote host use `ssh:<host id>` where projects use their id.
pub const TERMINAL_PREFIX: &str = "ssh:";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn home() -> Option<PathBuf> {
    dirs::home_dir()
}

fn home_text() -> Option<String> {
    home().map(|path| path.to_string_lossy().into_owned())
}

fn local_user() -> String {
    if let Some(user) = std::env::var("USER").ok().filter(|user| !user.is_empty()) {
        return user;
    }
    // SAFETY: getpwuid returns a pointer into static storage or null; the name is copied at once.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_name.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr((*entry).pw_name).to_string_lossy().into_owned()
    }
}

pub fn host(id: &str) -> Result<SshHost, String> {
    hosts::get(&crate::open_project_db()?, id)
}

/// The directory and the program for a remote host's terminal.
pub fn terminal_launch(project_id: &str) -> Option<Result<(PathBuf, portable_pty::CommandBuilder), String>> {
    let id = project_id.strip_prefix(TERMINAL_PREFIX)?;
    Some(host(id).map(|host| {
        let cwd = home().filter(|path| path.is_dir()).unwrap_or_else(|| PathBuf::from("/"));
        let mut command = portable_pty::CommandBuilder::new(ssh_args::SSH_PROGRAM);
        command.args(ssh_args::ssh_args(&host, home_text().as_deref()));
        (cwd, command)
    }))
}

#[derive(Default)]
pub struct RemoteState {
    sessions: tokio::sync::Mutex<HashMap<String, Arc<sftp::RemoteSession>>>,
    connecting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Passwords and passphrases that worked, kept in memory for this run only.
    secrets: Mutex<HashMap<String, sftp::UsedSecrets>>,
    transfers: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Remote files with unsaved edits in the editor ("host: path"), shown when quitting.
    unsaved: Mutex<Vec<String>>,
}

impl RemoteState {
    async fn session(&self, id: &str) -> Result<Arc<sftp::RemoteSession>, String> {
        let mut sessions = self.sessions.lock().await;
        match sessions.get(id) {
            Some(session) if !session.is_closed() => Ok(session.clone()),
            Some(_) => {
                sessions.remove(id);
                Err(format!("{}，请重新连接", sftp::DISCONNECTED))
            }
            None => Err(format!("{}，请重新连接", sftp::DISCONNECTED)),
        }
    }

    /// Drops the session when an operation found the connection gone.
    async fn checked<T>(&self, id: &str, result: Result<T, String>) -> Result<T, String> {
        if let Err(message) = &result {
            if sftp::is_disconnected(message) {
                if let Some(session) = self.sessions.lock().await.remove(id) {
                    session.close().await;
                }
            }
        }
        result
    }

    async fn disconnect(&self, id: &str) {
        if let Some(session) = self.sessions.lock().await.remove(id) {
            session.close().await;
        }
    }

    fn forget(&self, id: &str) {
        lock(&self.secrets).remove(id);
    }
}

#[tauri::command]
pub async fn remote_hosts_list() -> Result<Vec<SshHost>, String> {
    tauri::async_runtime::spawn_blocking(|| hosts::list(&crate::open_project_db()?)).await
        .map_err(|err| format!("读取远程主机失败：{err}"))?
}

#[tauri::command]
pub async fn remote_host_save(state: State<'_, RemoteState>, id: Option<String>, draft: HostDraft) -> Result<SshHost, String> {
    let (saved, reconnect) = tauri::async_runtime::spawn_blocking(move || {
        let conn = crate::open_project_db()?;
        match id {
            Some(id) => {
                let before = hosts::get(&conn, &id)?;
                let saved = hosts::update(&conn, &id, draft)?;
                let reconnect = (&before.address, before.port, &before.username, before.auth, &before.key_path)
                    != (&saved.address, saved.port, &saved.username, saved.auth, &saved.key_path);
                Ok::<_, String>((saved, reconnect))
            }
            None => Ok((hosts::insert(&conn, draft)?, false)),
        }
    }).await.map_err(|err| format!("保存远程主机失败：{err}"))??;
    if reconnect {
        // A new address, user or key: the file view connects afresh with it.
        state.disconnect(&saved.id).await;
        state.forget(&saved.id);
    }
    Ok(saved)
}

#[tauri::command]
pub async fn remote_host_delete(state: State<'_, RemoteState>, terminals: State<'_, crate::terminal::TerminalManager>, id: String) -> Result<(), String> {
    let terminals = terminals.inner().clone();
    let terminal_id = format!("{TERMINAL_PREFIX}{id}");
    tauri::async_runtime::spawn_blocking({
        let id = id.clone();
        move || {
            terminals.close(&terminal_id);
            hosts::delete(&crate::open_project_db()?, &id)
        }
    }).await.map_err(|err| format!("删除远程主机失败：{err}"))??;
    state.disconnect(&id).await;
    state.forget(&id);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCandidate {
    #[serde(flatten)]
    host: ssh_config::ConfigHost,
    exists: bool,
}

fn config_hosts() -> Result<Vec<ssh_config::ConfigHost>, String> {
    let Some(home) = home() else { return Ok(Vec::new()) };
    let path = home.join(".ssh").join("config");
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(ssh_config::parse(&text, home.to_str())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("读取 ~/.ssh/config 失败：{error}")),
    }
}

fn import_draft(host: &ssh_config::ConfigHost) -> HostDraft {
    HostDraft {
        name: host.alias.clone(),
        address: host.host_name.clone(),
        port: host.port,
        username: host.user.clone().unwrap_or_default(),
        auth: if host.identity_file.is_some() { hosts::AuthMethod::Key } else { hosts::AuthMethod::Auto },
        key_path: host.identity_file.clone(),
        config_alias: Some(host.alias.clone()),
        group: None,
    }
}

#[tauri::command]
pub async fn remote_ssh_config_hosts() -> Result<Vec<ImportCandidate>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let saved = hosts::list(&crate::open_project_db()?)?;
        Ok(config_hosts()?.into_iter().map(|host| {
            let draft = import_draft(&host);
            ImportCandidate { exists: hosts::is_duplicate(&saved, &draft), host }
        }).collect())
    }).await.map_err(|err| format!("读取 ~/.ssh/config 失败：{err}"))?
}

#[tauri::command]
pub async fn remote_hosts_import(aliases: Vec<String>) -> Result<Vec<SshHost>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let drafts = config_hosts()?.iter().filter(|host| aliases.contains(&host.alias)).map(import_draft).collect();
        hosts::import(&crate::open_project_db()?, drafts)
    }).await.map_err(|err| format!("导入失败：{err}"))?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResponse {
    home: Option<String>,
    prompt: Option<sftp::Prompt>,
}

#[tauri::command]
pub async fn sftp_connect(
    state: State<'_, RemoteState>, host_id: String, password: Option<String>, passphrase: Option<String>,
    trust_fingerprint: Option<String>,
) -> Result<ConnectResponse, String> {
    let gate = lock(&state.connecting).entry(host_id.clone()).or_default().clone();
    let _gate = gate.lock().await;
    if let Ok(session) = state.session(&host_id).await {
        return Ok(ConnectResponse { home: Some(session.home.clone()), prompt: None });
    }
    let host = tauri::async_runtime::spawn_blocking({
        let id = host_id.clone();
        move || host(&id)
    }).await.map_err(|err| format!("连接失败：{err}"))??;
    let cached = lock(&state.secrets).get(&host_id).cloned().unwrap_or_default();
    let typed = password.is_some() || passphrase.is_some();
    let home = home();
    let mut known_hosts = Vec::new();
    if let Some(home) = &home {
        known_hosts.push(home.join(".ssh").join("known_hosts"));
    }
    known_hosts.push(PathBuf::from("/etc/ssh/ssh_known_hosts"));
    let request = sftp::ConnectRequest {
        host,
        password: password.or(cached.password),
        passphrase: passphrase.or(cached.passphrase),
        trust_fingerprint,
        known_hosts,
        home,
        local_user: local_user(),
        use_agent: true,
    };
    match sftp::connect(request).await? {
        sftp::Outcome::Connected(session) => {
            lock(&state.secrets).insert(host_id.clone(), session.secrets.clone());
            let home = session.home.clone();
            if let Some(previous) = state.sessions.lock().await.insert(host_id, Arc::new(session)) {
                previous.close().await;
            }
            Ok(ConnectResponse { home: Some(home), prompt: None })
        }
        sftp::Outcome::Prompt(prompt) => {
            if !typed && matches!(prompt, sftp::Prompt::Password { .. } | sftp::Prompt::Passphrase { .. }) {
                // A remembered secret stopped working; ask again.
                state.forget(&host_id);
            }
            Ok(ConnectResponse { home: None, prompt: Some(prompt) })
        }
    }
}

#[tauri::command]
pub async fn sftp_disconnect(state: State<'_, RemoteState>, host_id: String) -> Result<(), String> {
    state.disconnect(&host_id).await;
    Ok(())
}

#[tauri::command]
pub async fn sftp_list(state: State<'_, RemoteState>, host_id: String, path: String) -> Result<sftp::Listing, String> {
    let session = state.session(&host_id).await?;
    let result = sftp::list(&session.sftp, &path).await;
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_mkdir(state: State<'_, RemoteState>, host_id: String, dir: String, name: String) -> Result<String, String> {
    let session = state.session(&host_id).await?;
    let result = sftp::mkdir(&session.sftp, &dir, &name).await;
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_rename(state: State<'_, RemoteState>, host_id: String, path: String, name: String) -> Result<String, String> {
    let session = state.session(&host_id).await?;
    let result = sftp::rename(&session.sftp, &path, &name).await;
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_remove(state: State<'_, RemoteState>, host_id: String, path: String) -> Result<(), String> {
    let session = state.session(&host_id).await?;
    let result = sftp::remove(&session.sftp, &path).await;
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_read_text(state: State<'_, RemoteState>, host_id: String, path: String) -> Result<edit::TextFile, String> {
    let session = state.session(&host_id).await?;
    let result = edit::open_text(&session.sftp, &path).await;
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_write_text(
    state: State<'_, RemoteState>, host_id: String, path: String, text: String, eol: text::LineEnding, bom: bool,
    expected: Option<edit::Version>,
) -> Result<edit::SaveOutcome, String> {
    let session = state.session(&host_id).await?;
    let result = edit::save_text(&session.sftp, &path, &text, eol, bom, expected.as_ref()).await;
    state.checked(&host_id, result).await
}

/// The editor reports its unsaved files, so quitting can warn about them.
#[tauri::command]
pub fn remote_editor_unsaved(state: State<'_, RemoteState>, files: Vec<String>) {
    *lock(&state.unsaved) = files;
}

/// Remote files with unsaved edits, for the quit confirmation.
pub fn unsaved_files(app: &AppHandle) -> Vec<String> {
    app.try_state::<RemoteState>().map(|state| lock(&state.unsaved).clone()).unwrap_or_default()
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferProgress {
    transfer_id: String,
    host_id: String,
    done: u64,
    total: Option<u64>,
}

struct TransferGuard<'a> {
    state: &'a RemoteState,
    id: String,
}

impl Drop for TransferGuard<'_> {
    fn drop(&mut self) {
        lock(&self.state.transfers).remove(&self.id);
    }
}

fn start_transfer<'a>(state: &'a RemoteState, id: &str) -> Result<(TransferGuard<'a>, Arc<AtomicBool>), String> {
    let mut transfers = lock(&state.transfers);
    if transfers.contains_key(id) {
        return Err("传输编号重复".into());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    transfers.insert(id.to_string(), cancel.clone());
    Ok((TransferGuard { state, id: id.to_string() }, cancel))
}

fn progress<'a>(app: &'a AppHandle, host_id: &'a str, transfer_id: &'a str) -> sftp::Progress<'a> {
    sftp::Progress::new(move |done, total| {
        let _ = app.emit("sftp-transfer", TransferProgress { transfer_id: transfer_id.into(), host_id: host_id.into(), done, total });
    })
}

#[tauri::command]
pub async fn sftp_download(
    app: AppHandle, state: State<'_, RemoteState>, host_id: String, transfer_id: String, remote: String, local: String,
) -> Result<u64, String> {
    let local = PathBuf::from(crate::expand_tilde(&local));
    if !local.is_absolute() || local.file_name().is_none() {
        return Err("请选择保存位置".into());
    }
    let session = state.session(&host_id).await?;
    let (_guard, cancel) = start_transfer(&state, &transfer_id)?;
    let result = sftp::download(&session.sftp, &remote, &local, &cancel, &mut progress(&app, &host_id, &transfer_id)).await;
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_upload(
    app: AppHandle, state: State<'_, RemoteState>, host_id: String, transfer_id: String, local: String, remote_dir: String,
) -> Result<String, String> {
    let local = PathBuf::from(crate::expand_tilde(&local));
    let name = local.file_name().map(|name| name.to_string_lossy().into_owned()).ok_or("请选择要上传的文件")?;
    let remote = sftp::join(&remote_dir, sftp::validate_name(&name)?);
    let session = state.session(&host_id).await?;
    let (_guard, cancel) = start_transfer(&state, &transfer_id)?;
    let result = sftp::upload(&session.sftp, &local, &remote, &cancel, &mut progress(&app, &host_id, &transfer_id)).await;
    state.checked(&host_id, result.map(|_| remote)).await
}

#[tauri::command]
pub fn sftp_cancel(state: State<'_, RemoteState>, transfer_id: String) {
    if let Some(cancel) = lock(&state.transfers).get(&transfer_id) {
        cancel.store(true, Ordering::Relaxed);
    }
}

/// Closes every SFTP connection when Bento quits.
pub fn shutdown(app: &AppHandle) {
    if let Some(state) = app.try_state::<RemoteState>() {
        for cancel in lock(&state.transfers).values() {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Ok(mut sessions) = state.sessions.try_lock() {
            sessions.clear();
        }
    }
}
