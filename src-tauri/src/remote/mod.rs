//! Remote hosts: saved SSH hosts, SSH terminals (the system ssh in a Bento PTY) and SFTP files.

pub mod askpass;
pub mod edit;
pub mod host_key;
pub mod hosts;
pub mod keychain;
pub mod keychain_helper;
pub mod known_hosts;
pub mod sftp;
pub mod ssh_args;
pub mod ssh_config;
pub mod sudo;
pub mod termius;
pub mod text;
pub mod tree;

use hosts::{AuthMethod, HostDraft, SshHost};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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

/// Keeps a key passphrase the person typed (on a terminal or in the file view) for `host_id`,
/// once it is checked to unlock the host's key file. Every host using the same key file gets it,
/// so hosts imported with one shared key ask only once. False when the host has no encrypted key
/// of its own or the passphrase does not unlock it.
pub fn remember_key_passphrase(host_id: &str, passphrase: &str) -> Result<bool, String> {
    remember_passphrase_for(host_id, None, passphrase)
}

/// Like [`remember_key_passphrase`]; `prompted` is the key file ssh's prompt named, used for a
/// host that has no key file of its own (its keys come from ~/.ssh/config or ssh's defaults).
pub fn remember_passphrase_for(host_id: &str, prompted: Option<&str>, passphrase: &str) -> Result<bool, String> {
    let conn = crate::open_project_db()?;
    let host = hosts::get(&conn, host_id)?;
    let home = home_text();
    let key_of = |host: &SshHost| (host.auth == AuthMethod::Key)
        .then(|| host.key_path.as_deref().filter(|key| !key.is_empty()).map(|key| ssh_args::expand_home(key, home.as_deref())))
        .flatten();
    let own = key_of(&host);
    let Some(key) = own.clone().or_else(|| prompted.map(|path| ssh_args::expand_home(path, home.as_deref()))) else { return Ok(false) };
    if !sftp::passphrase_unlocks(std::path::Path::new(&key), passphrase) {
        return Ok(false);
    }
    let changes: Vec<(String, Option<String>)> = hosts::list(&conn)?.iter()
        .filter(|other| other.id == host.id || key_of(other).as_deref() == Some(key.as_str()))
        .filter(|other| own.is_some() || other.id == host.id || key_of(other).is_some())
        .map(|other| (termius::passphrase_account(&other.id), Some(passphrase.to_string())))
        .collect();
    vault::update(&changes)?;
    Ok(true)
}

/// The directory and the program for a remote host's terminal. `trust` is a pending "trust the
/// new host key and reconnect" for this start (see host_key.rs).
pub fn terminal_launch(project_id: &str, trust: Option<&host_key::Trust>) -> Option<Result<(PathBuf, portable_pty::CommandBuilder), String>> {
    let id = project_id.strip_prefix(TERMINAL_PREFIX)?;
    Some(host(id).map(|host| {
        let cwd = home().filter(|path| path.is_dir()).unwrap_or_else(|| PathBuf::from("/"));
        let home = home_text();
        let mut command = portable_pty::CommandBuilder::new(ssh_args::SSH_PROGRAM);
        let extra = trust.map(host_key::Trust::ssh_options).unwrap_or_default();
        command.args(ssh_args::ssh_args_with(&host, home.as_deref(), &extra));
        for (name, value) in trust.map(host_key::Trust::environment).unwrap_or_default() {
            command.env(name, value);
        }
        // A password saved in the keychain (from a Termius import) is handed to ssh by the
        // askpass helper; see askpass.rs.
        let key = (host.auth == AuthMethod::Key).then(|| host.key_path.as_deref().map(|key| ssh_args::expand_home(key, home.as_deref()))).flatten();
        // Deciding needs no secret data (no keychain prompt); the secret itself is fetched only
        // if ssh actually asks for it.
        let askpass = trust.is_none_or(host_key::Trust::allows_askpass);
        // A host with its own key file always gets the helper, so a passphrase typed on the
        // terminal can be checked and kept even when none is saved yet.
        let channel = (askpass && (key.is_some() || vault::may_have(&host.id))).then(|| vault::askpass_channel(&host.id)).flatten();
        let channel = channel.as_ref().map(|(socket, token)| (socket.as_path(), token.clone()));
        for (name, value) in askpass::environment(&host.id, &host.address, key.as_deref(), channel) {
            command.env(name, value);
        }
        (cwd, command)
    }))
}

/// Host key trusts waiting for their reconnect (by host id), and how finished ones went (by
/// terminal session id) until the banner reads them.
mod trusts {
    use super::host_key::{Outcome, Trust};
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    pub static PENDING: LazyLock<Mutex<HashMap<String, Trust>>> = LazyLock::new(Default::default);
    pub struct Finished {
        pub outcome: Outcome,
        pub host: String,
        pub user_file: String,
    }
    pub static FINISHED: LazyLock<Mutex<HashMap<String, Finished>>> = LazyLock::new(Default::default);
    /// Sessions whose trusted reconnect is still being followed.
    pub static WATCHING: LazyLock<Mutex<std::collections::HashSet<String>>> = LazyLock::new(Default::default);
}

/// Pending trusts expire if the reconnect never comes.
const TRUST_TTL: std::time::Duration = std::time::Duration::from_secs(120);

fn known_hosts_command() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| host_key::supports_known_hosts_command(&host_key::ssh_version(ssh_args::SSH_PROGRAM)))
}

fn trust_scratch() -> PathBuf {
    // SAFETY: getuid has no preconditions.
    std::env::temp_dir().join(format!("bento-hostkey-{}", unsafe { libc::getuid() }))
}

/// A trust taken for one terminal start. Started with the terminal; if the start fails it is
/// dropped and an accept-new trust puts the records it removed back.
pub struct PendingTrust(Option<host_key::Trust>);

impl PendingTrust {
    pub fn get(&self) -> Option<&host_key::Trust> {
        self.0.as_ref()
    }

    /// Follows the reconnect in the background; `alive` says whether ssh still runs, `kill`
    /// ends it when the key is wrong.
    pub fn start(mut self, session_id: String, alive: impl Fn() -> bool + Send + 'static, kill: impl Fn() + Send + 'static) {
        let Some(trust) = self.0.take() else { return };
        lock(&trusts::WATCHING).insert(session_id.clone());
        let watched = session_id.clone();
        let spawned = std::thread::Builder::new().name("host-key-trust".into()).spawn(move || {
            let outcome = host_key::watch(&trust, alive, kill);
            if matches!(outcome, host_key::Outcome::Mismatch { .. } | host_key::Outcome::Failed(_)) {
                let user_file = host_key::tilde(&trust.user_file, home_text().as_deref());
                lock(&trusts::FINISHED).insert(session_id.clone(), trusts::Finished { outcome, host: trust.primary.clone(), user_file });
            }
            lock(&trusts::WATCHING).remove(&session_id);
        });
        if let Err(err) = spawned {
            lock(&trusts::WATCHING).remove(&watched);
            eprintln!("[host-key] {err}");
        }
    }
}

impl Drop for PendingTrust {
    fn drop(&mut self) {
        if let Some(trust) = self.0.take() {
            host_key::restore(&trust);
        }
    }
}

/// The trust waiting for this terminal's host, if any.
pub fn take_trust(project_id: &str) -> PendingTrust {
    let Some(id) = project_id.strip_prefix(TERMINAL_PREFIX) else { return PendingTrust(None) };
    let trust = lock(&trusts::PENDING).remove(id);
    match trust {
        Some(trust) if trust.created.elapsed() > TRUST_TTL => {
            host_key::restore(&trust);
            PendingTrust(None)
        }
        trust => PendingTrust(trust),
    }
}

fn drop_trust(host_id: &str) {
    if let Some(trust) = lock(&trusts::PENDING).remove(host_id) {
        host_key::restore(&trust);
    }
}

/// The ssh arguments, `ssh -G` view and addresses of a host.
fn resolve_host(host_id: &str) -> Result<(Vec<String>, host_key::Resolved, Vec<std::net::IpAddr>), String> {
    let host = host(host_id)?;
    let home = home_text();
    let args = ssh_args::ssh_args(&host, home.as_deref());
    let resolved = host_key::resolve(ssh_args::SSH_PROGRAM, &args, home.as_deref())?;
    let ips = resolved.addresses();
    Ok((args, resolved, ips))
}

/// After a host's terminal ended: the host key problem to show above it, if that is why.
#[tauri::command]
pub async fn remote_terminal_host_key(
    terminals: State<'_, crate::terminal::TerminalManager>, host_id: String, slot: u8, session_id: String,
) -> Result<Option<host_key::Issue>, String> {
    let terminals = terminals.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        // A trusted reconnect that just ended: let its watcher settle first (it notices the end
        // within a poll), so a wrong key is reported as such and not as an ordinary change.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while lock(&trusts::WATCHING).contains(&session_id) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if let Some(finished) = lock(&trusts::FINISHED).remove(&session_id) {
            return Ok(Some(match finished.outcome {
                host_key::Outcome::Mismatch { expected, actual, key_type } =>
                    host_key::mismatch_issue(&finished.host, &expected, &actual, key_type, &finished.user_file),
                host_key::Outcome::Failed(message) => host_key::Issue {
                    note: Some(message),
                    fingerprint: None,
                    expected: None,
                    ..host_key::mismatch_issue(&finished.host, "", "", None, &finished.user_file)
                },
                _ => return Ok(None),
            }));
        }
        let terminal_id = format!("{TERMINAL_PREFIX}{host_id}");
        // The last lines may still be on their way from the terminal's reader when the exit is
        // reported, so look a few times.
        let mut detected = None;
        for attempt in 0..4 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
            let Some((output, exit_code)) = terminals.ended_output(&terminal_id, slot, &session_id) else { return Ok(None) };
            // ssh exits with 255 when it gives up on the connection.
            if exit_code != Some(255) {
                return Ok(None);
            }
            detected = host_key::parse_output(&output);
            if detected.is_some() {
                break;
            }
        }
        let Some(detected) = detected else { return Ok(None) };
        let (args, resolved, ips) = resolve_host(&host_id)?;
        let home = home_text();
        Ok(host_key::inspect(&detected, &resolved, &ips, home.as_deref(), || {
            host_key::probe(ssh_args::SSH_PROGRAM, &args, known_hosts_command())
        }))
    }).await.map_err(|err| format!("检查主机指纹失败：{err}"))?
}

/// The user confirmed `fingerprint`: the next terminal of this host reconnects trusting exactly
/// that key, and only then are the old records replaced (see host_key.rs).
#[tauri::command]
pub async fn remote_terminal_trust_host_key(host_id: String, fingerprint: String, key_type: Option<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        drop_trust(&host_id);
        let (_, resolved, ips) = resolve_host(&host_id)?;
        let trust = host_key::prepare(&fingerprint, key_type.as_deref(), &resolved, &ips, known_hosts_command(), &trust_scratch())?;
        lock(&trusts::PENDING).insert(host_id, trust);
        Ok(())
    }).await.map_err(|err| format!("信任主机指纹失败：{err}"))?
}

/// The reconnect did not start after all.
#[tauri::command]
pub async fn remote_terminal_trust_cancel(host_id: String) {
    let _ = tauri::async_runtime::spawn_blocking(move || drop_trust(&host_id)).await;
}

/// The run's keychain vault (see keychain.rs) and the askpass socket that serves it.
pub mod vault {
    use super::{askpass, keychain, keychain_helper, lock};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, OnceLock};

    static VAULT: Mutex<keychain::Vault> = Mutex::new(keychain::Vault::EMPTY);
    static CHANNEL: OnceLock<Option<askpass::channel::Server>> = OnceLock::new();

    /// The vault item through the bundled keychain helper when it is usable, else directly.
    type Store = keychain::Routed<keychain_helper::Process, keychain::SystemStore>;

    fn store() -> &'static Store {
        static STORE: OnceLock<Store> = OnceLock::new();
        STORE.get_or_init(|| keychain::Routed::new(keychain_helper::Process::locate(), keychain::SystemStore))
    }

    fn with<T>(run: impl FnOnce(&mut keychain::Vault, &Store) -> T) -> T {
        let store = store();
        let mut vault = lock(&VAULT);
        let first = !vault.is_loaded();
        let result = run(&mut vault, store);
        if first && vault.is_loaded() {
            // Secrets of hosts deleted while the vault was not loaded go now.
            if let Ok(ids) = crate::open_project_db().and_then(|conn| super::hosts::list(&conn)).map(|hosts| hosts.into_iter().map(|host| host.id).collect::<Vec<_>>()) {
                if let Err(err) = vault.prune(store, |id| ids.iter().any(|known| known == id)) {
                    eprintln!("[keychain] {err}");
                }
            }
        }
        result
    }

    /// Whether a host may have a saved secret; reads no secret data.
    pub fn may_have(host_id: &str) -> bool {
        match VAULT.try_lock() {
            Ok(vault) => vault.may_have(store(), host_id),
            Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner().may_have(store(), host_id),
            // Being read right now (maybe waiting on a keychain prompt): let ssh ask Bento later.
            Err(std::sync::TryLockError::WouldBlock) => true,
        }
    }

    pub fn password(host_id: &str) -> Option<String> {
        with(|vault, store| vault.secret(store, &super::termius::password_account(host_id)))
    }

    pub fn passphrase(host_id: &str) -> Option<String> {
        with(|vault, store| vault.secret(store, &super::termius::passphrase_account(host_id)))
    }

    pub fn values(accounts: &[String]) -> Result<Vec<(String, Option<String>)>, String> {
        with(|vault, store| vault.values(store, accounts))
    }

    pub fn update(changes: &[(String, Option<String>)]) -> Result<(), String> {
        with(|vault, store| vault.update(store, changes))
    }

    pub fn forget_host(host_id: &str) -> Result<(), String> {
        lock(&VAULT).forget_host(store(), host_id)
    }

    /// The socket and a fresh token for one terminal of `host_id`; None if the socket could
    /// not be set up (ssh then simply asks on the terminal).
    pub fn askpass_channel(host_id: &str) -> Option<(PathBuf, String)> {
        #[cfg(unix)]
        {
            let server = CHANNEL.get_or_init(|| {
                // SAFETY: getuid has no preconditions.
                let dir = std::env::temp_dir().join(format!("bento-askpass-{}", unsafe { libc::getuid() }));
                let lookup: askpass::channel::Lookup = Arc::new(|host: &str, kind: &str| match kind {
                    "password" => password(host),
                    "passphrase" => passphrase(host),
                    _ => None,
                });
                let remember: askpass::channel::Remember = Arc::new(|host: &str, prompted: Option<&str>, passphrase: &str| {
                    super::remember_passphrase_for(host, prompted, passphrase).map_err(|err| eprintln!("[askpass] {err}")).unwrap_or(false)
                });
                askpass::channel::Server::start(&dir, lookup, remember).map_err(|err| eprintln!("[askpass] {err}")).ok()
            }).as_ref()?;
            let token = server.grant(host_id).map_err(|err| eprintln!("[askpass] {err}")).ok()?;
            Some((server.path().to_path_buf(), token))
        }
        #[cfg(not(unix))]
        {
            let _ = host_id;
            None
        }
    }
}

#[derive(Default)]
pub struct RemoteState {
    sessions: tokio::sync::Mutex<HashMap<String, Arc<sftp::RemoteSession>>>,
    connecting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Passwords and passphrases that worked, kept in memory for this run only.
    secrets: Mutex<HashMap<String, sftp::UsedSecrets>>,
    transfers: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Folder transfers planned and waiting for the user's choice about existing files, by transfer id.
    plans: Mutex<HashMap<String, StoredPlan>>,
    /// Remote files with unsaved edits in the editor ("host: path"), shown when quitting.
    unsaved: Mutex<Vec<String>>,
    /// The Termius profile read for the import dialog, secrets included; dropped once imported
    /// or when the dialog closes.
    termius: Mutex<Option<TermiusSession>>,
    /// Hosts whose file view is in sudo mode, tied to the connection it was turned on for.
    sudo: Mutex<HashMap<String, SudoGrant>>,
    /// sudo passwords the user chose to remember for this run (never written to disk).
    sudo_passwords: Mutex<HashMap<String, String>>,
}

struct StoredPlan {
    host_id: String,
    sudo: bool,
    target: PlanTarget,
    plan: tree::Plan,
    at: Instant,
}

enum PlanTarget {
    /// Into this remote folder.
    Upload(String),
    /// Into this local folder.
    Download(PathBuf),
}

/// Plans the user walked away from are dropped beyond this many.
const MAX_PLANS: usize = 16;

struct SudoGrant {
    auth: sudo::Auth,
    /// The connection sudo was confirmed on; a new connection needs a new confirmation.
    session: usize,
}

fn session_key(session: &Arc<sftp::RemoteSession>) -> usize {
    Arc::as_ptr(session) as usize
}

struct TermiusSession {
    token: String,
    plan: termius::model::Plan,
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
        lock(&self.sudo).remove(id);
        if let Some(session) = self.sessions.lock().await.remove(id) {
            session.close().await;
        }
    }

    /// The sudo authorisation for this host's current connection, when sudo mode is on.
    fn sudo_auth(&self, id: &str, session: &Arc<sftp::RemoteSession>) -> Result<sudo::Auth, String> {
        match lock(&self.sudo).get(id) {
            Some(grant) if grant.session == session_key(session) => Ok(grant.auth.clone()),
            _ => Err(SUDO_EXPIRED.into()),
        }
    }

    fn forget(&self, id: &str) {
        lock(&self.secrets).remove(id);
        lock(&self.sudo_passwords).remove(id);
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
            drop_trust(&id);
            hosts::delete(&crate::open_project_db()?, &id)?;
            if let Err(err) = vault::forget_host(&id) {
                eprintln!("[remote] {err}");
            }
            Ok::<_, String>(())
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
        let conn = crate::open_project_db()?;
        let (saved, sources) = (hosts::list(&conn)?, hosts::sources(&conn)?);
        Ok(config_hosts()?.into_iter().map(|host| {
            let exists = hosts::normalize(import_draft(&host))
                .is_ok_and(|draft| hosts::find_match(&saved, &sources, &draft, None).is_some());
            ImportCandidate { exists, host }
        }).collect())
    }).await.map_err(|err| format!("读取 ~/.ssh/config 失败：{err}"))?
}

/// After an import updated hosts: drops file connections whose address, user or key changed, and
/// the passwords remembered for this run, so the next connection uses the imported values.
async fn refresh_updated(state: &RemoteState, imported: &[hosts::ImportedHost]) {
    for item in imported {
        let Some(before) = &item.previous else { continue };
        let saved = &item.host;
        if (&before.address, before.port, &before.username, before.auth, &before.key_path)
            != (&saved.address, saved.port, &saved.username, saved.auth, &saved.key_path)
        {
            state.disconnect(&saved.id).await;
        }
        state.forget(&saved.id);
    }
}

/// Imports the chosen ~/.ssh/config hosts: new ones are added, already saved ones updated.
#[tauri::command]
pub async fn remote_hosts_import(state: State<'_, RemoteState>, aliases: Vec<String>) -> Result<hosts::ImportResult, String> {
    let imported = tauri::async_runtime::spawn_blocking(move || {
        let items = config_hosts()?.iter().filter(|host| aliases.contains(&host.alias)).map(|host| import_draft(host).into()).collect();
        hosts::import_with(&crate::open_project_db()?, items, |_| Ok(()))
    }).await.map_err(|err| format!("导入失败：{err}"))??;
    refresh_updated(&state, &imported).await;
    Ok(hosts::ImportResult::from_imported(imported))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermiusCandidate {
    id: String,
    name: String,
    address: String,
    port: u16,
    username: String,
    group: Option<String>,
    tags: Vec<String>,
    has_password: bool,
    key_label: Option<String>,
    /// What will not come along (a hardware key, a proxy), shown under the host.
    notes: Vec<String>,
    exists: bool,
    /// False when the host cannot be saved in Bento (the reason is in `notes`).
    importable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermiusScan {
    token: String,
    /// Which Termius the data came from ("Termius 官网版").
    source: String,
    candidates: Vec<TermiusCandidate>,
    keys: usize,
    skipped: Vec<String>,
}

/// Where an imported key will be written; only used to validate drafts before writing.
const KEY_PLACEHOLDER: &str = "~/.ssh/bento-termius/key";

/// Reads the Termius profile (read-only). macOS asks once whether Bento may read Termius's
/// keychain entry; the decrypted data stays in memory until it is imported or discarded.
#[tauri::command]
pub async fn remote_termius_scan(state: State<'_, RemoteState>) -> Result<TermiusScan, String> {
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    let home = home().ok_or("找不到用户主目录")?;
    lock(&state.termius).take();
    let (loaded, saved, sources) = tauri::async_runtime::spawn_blocking(move || {
        let loaded = termius::load(&home, |service| {
            termius::local::keychain_password(service, termius::local::KEYCHAIN_ACCOUNT, termius::KEYCHAIN_TIMEOUT)
        })?;
        let conn = crate::open_project_db()?;
        Ok::<_, String>((loaded, hosts::list(&conn)?, hosts::sources(&conn)?))
    }).await.map_err(|err| format!("读取 Termius 失败：{err}"))??;
    let plan = loaded.plan;
    let mut skipped = plan.skipped.clone();
    let mut candidates = Vec::new();
    for host in &plan.hosts {
        let name = termius::display_name(host);
        let draft = termius::draft(host, host.key.map(|_| KEY_PLACEHOLDER.to_string()));
        let mut notes = Vec::new();
        if let Some(problem) = &host.key_problem {
            notes.push(format!("{problem}；导入后请在主机设置中另选私钥"));
        }
        if host.proxy {
            notes.push("Termius 中的代理设置不会导入".to_string());
        }
        let (exists, importable) = match hosts::normalize(draft) {
            Ok(draft) => (hosts::find_match(&saved, &sources, &draft, Some(&termius::source(host))).is_some(), true),
            Err(reason) => {
                skipped.push(format!("主机「{name}」：{reason}"));
                notes.push(reason);
                (false, false)
            }
        };
        candidates.push(TermiusCandidate {
            id: host.entity.clone(),
            name,
            address: host.address.clone(),
            port: host.port,
            username: host.username.clone(),
            group: host.group.clone(),
            tags: host.tags.clone(),
            has_password: !host.password.is_empty(),
            key_label: host.key.map(|index| {
                let label = &plan.keys[index].label;
                if label.is_empty() { "私钥".to_string() } else { label.clone() }
            }),
            notes,
            exists,
            importable,
        });
    }
    let token = format!("t{}", NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
    let scan = TermiusScan {
        token: token.clone(),
        source: format!("Termius {}", loaded.profile.build.label()),
        candidates,
        keys: plan.keys.len(),
        skipped,
    };
    *lock(&state.termius) = Some(TermiusSession { token, plan });
    Ok(scan)
}

/// Forgets the Termius data read for the dialog (it holds passwords and private keys).
#[tauri::command]
pub fn remote_termius_discard(state: State<'_, RemoteState>) {
    lock(&state.termius).take();
}

fn import_termius(plan: &termius::model::Plan, ids: &[String], with_passwords: bool) -> Result<Vec<hosts::ImportedHost>, String> {
    let home = home().ok_or("找不到用户主目录")?;
    let conn = crate::open_project_db()?;
    // Chosen and valid hosts; new ones are added and saved ones updated by hosts::import_with.
    let selected: Vec<&termius::model::Host> = plan.hosts.iter()
        .filter(|host| ids.contains(&host.entity))
        .filter(|host| hosts::normalize(termius::draft(host, host.key.map(|_| KEY_PLACEHOLDER.to_string()))).is_ok())
        .collect();
    let mut key_indexes: Vec<usize> = selected.iter().filter_map(|host| host.key).collect();
    key_indexes.sort_unstable();
    key_indexes.dedup();
    let files: Vec<termius::local::KeyFile<'_>> = key_indexes.iter().map(|index| {
        let key = &plan.keys[*index];
        termius::local::KeyFile { id: &key.entity, label: &key.label, contents: &key.private_key }
    }).collect();
    let written = termius::local::write_keys(&home, &files)?;
    let items: Vec<hosts::ImportItem> = selected.iter().map(|host| {
        let key_path = host.key.and_then(|index| written.paths.get(&plan.keys[index].entity)).map(|path| termius::local::tilde(path, &home));
        hosts::ImportItem { draft: termius::draft(host, key_path), source: Some(termius::source(host)) }
    }).collect();
    // Secrets the import replaced, restored if it fails after writing them.
    let mut replaced: Option<Vec<(String, Option<String>)>> = None;
    let result = hosts::import_with(&conn, items, |imported| {
        if !with_passwords {
            return Ok(());
        }
        let mut changes: Vec<(String, Option<String>)> = Vec::new();
        for item in imported {
            let source = selected[item.index];
            let key = source.key.map(|index| &plan.keys[index]);
            for (account, secret) in termius::secrets(source, key, &item.host.id) {
                changes.push((account, Some(secret)));
            }
        }
        if changes.is_empty() {
            return Ok(());
        }
        // All secrets go into the one vault item with a single keychain write.
        let accounts: Vec<String> = changes.iter().map(|(account, _)| account.clone()).collect();
        let before = vault::values(&accounts)?;
        vault::update(&changes)?;
        replaced = Some(before);
        Ok(())
    });
    match result {
        Ok(imported) => {
            // Keys written for hosts that turned out to be duplicates are removed again.
            let used: Vec<String> = imported.iter().filter_map(|item| item.host.key_path.clone()).collect();
            for path in &written.created {
                if !used.contains(&termius::local::tilde(path, &home)) {
                    let _ = std::fs::remove_file(path);
                }
            }
            Ok(imported)
        }
        Err(err) => {
            if let Some(before) = &replaced {
                let _ = vault::update(before);
            }
            written.rollback();
            Err(format!("{err}。本次没有导入任何主机"))
        }
    }
}

/// Imports the chosen Termius hosts (new ones are added, saved ones updated): private keys go to ~/.ssh/bento-termius, passwords to the
/// keychain when `with_passwords`, and either everything is saved or nothing is.
#[tauri::command]
pub async fn remote_termius_import(
    state: State<'_, RemoteState>, token: String, ids: Vec<String>, with_passwords: bool,
) -> Result<hosts::ImportResult, String> {
    let session = lock(&state.termius).take().filter(|session| session.token == token)
        .ok_or("导入数据已过期，请重新读取 Termius")?;
    let (session, result) = tauri::async_runtime::spawn_blocking(move || {
        let result = import_termius(&session.plan, &ids, with_passwords);
        (session, result)
    }).await.map_err(|err| format!("导入失败：{err}"))?;
    match result {
        Ok(imported) => {
            refresh_updated(&state, &imported).await;
            Ok(hosts::ImportResult::from_imported(imported))
        }
        Err(err) => {
            // Keep the data so the person can retry without another keychain prompt.
            *lock(&state.termius) = Some(session);
            Err(err)
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResponse {
    home: Option<String>,
    prompt: Option<sftp::Prompt>,
    /// sudo mode is still on for this connection (the file view was reopened on a live session).
    sudo: bool,
}

#[tauri::command]
pub async fn sftp_connect(
    state: State<'_, RemoteState>, host_id: String, password: Option<String>, passphrase: Option<String>,
    trust_fingerprint: Option<String>, replace_fingerprint: Option<String>,
) -> Result<ConnectResponse, String> {
    let gate = lock(&state.connecting).entry(host_id.clone()).or_default().clone();
    let _gate = gate.lock().await;
    if let Ok(session) = state.session(&host_id).await {
        let sudo = state.sudo_auth(&host_id, &session).is_ok();
        return Ok(ConnectResponse { home: Some(session.home.clone()), prompt: None, sudo });
    }
    let cached = lock(&state.secrets).get(&host_id).cloned().unwrap_or_default();
    let typed = password.is_some() || passphrase.is_some();
    let typed_passphrase = passphrase.clone();
    // Secrets saved in the keychain (by a Termius import) come after typed and remembered ones.
    let (need_password, need_passphrase) = (password.is_none() && cached.password.is_none(), passphrase.is_none() && cached.passphrase.is_none());
    let (host, saved_password, saved_passphrase) = tauri::async_runtime::spawn_blocking({
        let id = host_id.clone();
        move || host(&id).map(|host| {
            let saved_password = if need_password { vault::password(&id) } else { None };
            let saved_passphrase = if need_passphrase { vault::passphrase(&id) } else { None };
            (host, saved_password, saved_passphrase)
        })
    }).await.map_err(|err| format!("连接失败：{err}"))??;
    let home = home();
    let mut known_hosts = Vec::new();
    if let Some(home) = &home {
        known_hosts.push(home.join(".ssh").join("known_hosts"));
    }
    known_hosts.push(PathBuf::from("/etc/ssh/ssh_known_hosts"));
    let request = sftp::ConnectRequest {
        host,
        password: password.or(cached.password).or(saved_password),
        passphrase: passphrase.or(cached.passphrase).or(saved_passphrase),
        trust_fingerprint,
        replace_fingerprint,
        known_hosts,
        home,
        local_user: local_user(),
        use_agent: true,
    };
    match sftp::connect(request).await? {
        sftp::Outcome::Connected(session) => {
            lock(&state.secrets).insert(host_id.clone(), session.secrets.clone());
            if let Some(passphrase) = typed_passphrase {
                // The typed passphrase worked: keep it so later runs (and the terminal) fill it in.
                let id = host_id.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if let Err(err) = remember_key_passphrase(&id, &passphrase) {
                        eprintln!("[keychain] {err}");
                    }
                });
            }
            let home = session.home.clone();
            lock(&state.sudo).remove(&host_id);
            if let Some(previous) = state.sessions.lock().await.insert(host_id, Arc::new(session)) {
                previous.close().await;
            }
            Ok(ConnectResponse { home: Some(home), prompt: None, sudo: false })
        }
        sftp::Outcome::Prompt(prompt) => {
            if !typed && matches!(prompt, sftp::Prompt::Password { .. } | sftp::Prompt::Passphrase { .. }) {
                // A remembered secret stopped working; ask again.
                state.forget(&host_id);
            }
            Ok(ConnectResponse { home: None, prompt: Some(prompt), sudo: false })
        }
    }
}

#[tauri::command]
pub async fn sftp_disconnect(state: State<'_, RemoteState>, host_id: String) -> Result<(), String> {
    state.disconnect(&host_id).await;
    Ok(())
}

/// Shown when a sudo operation arrives after sudo mode ended (reconnected, or turned off).
const SUDO_EXPIRED: &str = "sudo 模式已失效（连接已重连或已关闭 sudo 模式），请重新开启";

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum SudoBegin {
    Ready,
    /// sudo needs a password that was not given or did not work.
    Password { message: Option<String> },
}

/// Turns on sudo mode for the host's file view (after the user confirmed it). Tries, in order:
/// no password (NOPASSWD), the typed password, one remembered for this run, the password saved
/// in the keychain, and the login password of this connection.
#[tauri::command]
pub async fn sftp_sudo_begin(
    state: State<'_, RemoteState>, host_id: String, password: Option<String>, remember: Option<bool>,
) -> Result<SudoBegin, String> {
    let session = state.session(&host_id).await?;
    let check = |auth: sudo::Auth| {
        let session = session.clone();
        async move { sudo::Sudo { opener: session.as_ref(), auth }.check().await }
    };
    let grant = |auth: sudo::Auth| {
        lock(&state.sudo).insert(host_id.clone(), SudoGrant { auth, session: session_key(&session) });
        Ok(SudoBegin::Ready)
    };
    match check(sudo::Auth::NoPassword).await {
        Ok(()) => return grant(sudo::Auth::NoPassword),
        Err(sudo::Failure::Password) => {}
        Err(sudo::Failure::Other(message)) if sftp::is_disconnected(&message) => return state.checked(&host_id, Err(message)).await,
        Err(failure) => return Err(failure.message()),
    }
    let typed = password.filter(|password| !password.is_empty());
    let candidates: Vec<String> = match &typed {
        Some(password) => vec![password.clone()],
        None => {
            let remembered = lock(&state.sudo_passwords).get(&host_id).cloned();
            let saved = tauri::async_runtime::spawn_blocking({ let id = host_id.clone(); move || vault::password(&id) })
                .await.ok().flatten();
            let login = lock(&state.secrets).get(&host_id).and_then(|secrets| secrets.password.clone());
            let mut list = Vec::new();
            for password in [remembered, saved, login].into_iter().flatten() {
                if !list.contains(&password) {
                    list.push(password);
                }
            }
            list
        }
    };
    for password in candidates {
        match check(sudo::Auth::Password(password.clone())).await {
            Ok(()) => {
                if typed.is_some() && remember == Some(true) {
                    lock(&state.sudo_passwords).insert(host_id.clone(), password.clone());
                }
                return grant(sudo::Auth::Password(password));
            }
            Err(sudo::Failure::Password) => {
                if typed.is_none() {
                    lock(&state.sudo_passwords).remove(&host_id);
                }
            }
            Err(sudo::Failure::Other(message)) if sftp::is_disconnected(&message) => return state.checked(&host_id, Err(message)).await,
            Err(failure) => return Err(failure.message()),
        }
    }
    Ok(SudoBegin::Password { message: typed.map(|_| "sudo 密码不正确，请重试".to_string()) })
}

/// Turns sudo mode off (the user switched it off or the file view closed).
#[tauri::command]
pub fn sftp_sudo_end(state: State<'_, RemoteState>, host_id: String) {
    lock(&state.sudo).remove(&host_id);
}

/// The session and, in sudo mode, the sudo authorisation for an operation.
async fn operation(state: &RemoteState, host_id: &str, sudo: Option<bool>) -> Result<(Arc<sftp::RemoteSession>, Option<sudo::Auth>), String> {
    let session = state.session(host_id).await?;
    let auth = if sudo == Some(true) { Some(state.sudo_auth(host_id, &session)?) } else { None };
    Ok((session, auth))
}

#[tauri::command]
pub async fn sftp_list(state: State<'_, RemoteState>, host_id: String, path: String, sudo: Option<bool>) -> Result<sftp::Listing, String> {
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let path = if matches!(path.trim(), "" | ".") { session.home.clone() } else { sftp::expand_remote_home(sftp::validate_typed_path(&path)?, &session.home) };
    let result = match auth {
        Some(auth) => sudo::Sudo { opener: session.as_ref(), auth }.list(&path).await,
        None => sftp::list(&session.sftp, &path).await,
    };
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_mkdir(state: State<'_, RemoteState>, host_id: String, dir: String, name: String, sudo: Option<bool>) -> Result<String, String> {
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let result = match auth {
        Some(auth) => async {
            let path = sftp::join(&dir, sftp::validate_name(&name)?);
            sudo::Sudo { opener: session.as_ref(), auth }.mkdir(&path).await.map(|_| path)
        }.await,
        None => sftp::mkdir(&session.sftp, &dir, &name).await,
    };
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_rename(state: State<'_, RemoteState>, host_id: String, path: String, name: String, sudo: Option<bool>) -> Result<String, String> {
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let result = match auth {
        Some(auth) => async {
            let to = sftp::join(sftp::parent_dir(&path), sftp::validate_name(&name)?);
            if to == path {
                return Ok(to);
            }
            sudo::Sudo { opener: session.as_ref(), auth }.rename(&path, &to).await.map(|_| to)
        }.await,
        None => sftp::rename(&session.sftp, &path, &name).await,
    };
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_remove(state: State<'_, RemoteState>, host_id: String, path: String, sudo: Option<bool>) -> Result<(), String> {
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let result = match auth {
        Some(auth) => sudo::Sudo { opener: session.as_ref(), auth }.remove(&path).await,
        None => sftp::remove(&session.sftp, &path).await,
    };
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_read_text(state: State<'_, RemoteState>, host_id: String, path: String, sudo: Option<bool>) -> Result<edit::TextFile, String> {
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let result = match auth {
        Some(auth) => edit::open_text_sudo(&sudo::Sudo { opener: session.as_ref(), auth }, &path).await,
        None => edit::open_text(&session.sftp, &path).await,
    };
    state.checked(&host_id, result).await
}

#[tauri::command]
pub async fn sftp_write_text(
    state: State<'_, RemoteState>, host_id: String, path: String, text: String, eol: text::LineEnding, bom: bool,
    expected: Option<edit::Version>, sudo: Option<bool>,
) -> Result<edit::SaveOutcome, String> {
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let result = match auth {
        Some(auth) => edit::save_text_sudo(&sudo::Sudo { opener: session.as_ref(), auth }, &path, &text, eol, bom, expected.as_ref()).await,
        None => edit::save_text(&session.sftp, &path, &text, eol, bom, expected.as_ref()).await,
    };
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
    /// Folder transfers: files done and files in all (while scanning: files found so far, 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<[u64; 2]>,
    /// Folder transfers: the file being copied, or the folder being scanned.
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<String>,
    /// Still finding out what to transfer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    scanning: bool,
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
        let _ = app.emit("sftp-transfer", TransferProgress {
            transfer_id: transfer_id.into(), host_id: host_id.into(), done, total, files: None, current: None, scanning: false,
        });
    })
}

#[tauri::command]
pub async fn sftp_download(
    app: AppHandle, state: State<'_, RemoteState>, host_id: String, transfer_id: String, remote: String, local: String,
    sudo: Option<bool>,
) -> Result<u64, String> {
    let local = PathBuf::from(crate::expand_tilde(&local));
    if !local.is_absolute() || local.file_name().is_none() {
        return Err("请选择保存位置".into());
    }
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let (_guard, cancel) = start_transfer(&state, &transfer_id)?;
    let mut progress = progress(&app, &host_id, &transfer_id);
    let result = match auth {
        Some(auth) => sudo::Sudo { opener: session.as_ref(), auth }.download(&remote, &local, &cancel, &mut progress).await,
        None => sftp::download(&session.sftp, &remote, &local, &cancel, &mut progress).await,
    };
    state.checked(&host_id, result).await
}

/// Reports how a folder scan is going, at most every 150 ms.
fn scan_reporter<'a>(app: &'a AppHandle, host_id: &'a str, transfer_id: &'a str) -> impl FnMut(u64, &str) + Send + 'a {
    let mut last: Option<Instant> = None;
    move |found, current| {
        if last.is_none_or(|at| at.elapsed() >= Duration::from_millis(150)) {
            last = Some(Instant::now());
            let _ = app.emit("sftp-transfer", TransferProgress {
                transfer_id: transfer_id.into(), host_id: host_id.into(), done: 0, total: None,
                files: Some([found, 0]), current: Some(current.to_string()), scanning: true,
            });
        }
    }
}

impl RemoteState {
    fn keep_plan(&self, transfer_id: String, plan: StoredPlan) {
        let mut plans = lock(&self.plans);
        while plans.len() >= MAX_PLANS {
            let Some(oldest) = plans.iter().min_by_key(|(_, plan)| plan.at).map(|(id, _)| id.clone()) else { break };
            plans.remove(&oldest);
        }
        plans.insert(transfer_id, plan);
    }
}

/// Plans uploading local files and folders into `remote_dir`: walks them and finds the files that
/// already exist on the server. The transfer runs with [`sftp_tree_run`] once the user chose what
/// to do with those.
#[tauri::command]
pub async fn sftp_upload_prepare(
    app: AppHandle, state: State<'_, RemoteState>, host_id: String, transfer_id: String, paths: Vec<String>, remote_dir: String,
    sudo: Option<bool>, create_dir: Option<bool>,
) -> Result<tree::PlanView, String> {
    let paths: Vec<PathBuf> = paths.iter().map(|path| PathBuf::from(crate::expand_tilde(path))).collect();
    if paths.is_empty() || paths.iter().any(|path| !path.is_absolute()) {
        return Err("请选择要上传的文件或文件夹".into());
    }
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let (_guard, cancel) = start_transfer(&state, &transfer_id)?;
    if create_dir.unwrap_or(false) {
        // A project's files go to the same relative folder under its target, which may not exist yet.
        let made = match &auth {
            Some(auth) => tree::ensure_dir(&sudo::Sudo { opener: session.as_ref(), auth: auth.clone() }, &remote_dir).await,
            None => tree::ensure_dir(&tree::Plain(&session.sftp), &remote_dir).await,
        };
        state.checked(&host_id, made).await?;
    }
    let scan = {
        let (app, host, id, cancel) = (app.clone(), host_id.clone(), transfer_id.clone(), cancel.clone());
        tokio::task::spawn_blocking(move || tree::scan_local(&paths, &cancel, &mut scan_reporter(&app, &host, &id)))
    };
    let mut plan = scan.await.map_err(|error| format!("读取本地文件失败：{error}"))??;
    let checked = match &auth {
        Some(auth) => tree::check_remote(&sudo::Sudo { opener: session.as_ref(), auth: auth.clone() }, &mut plan, &remote_dir, &cancel).await,
        None => tree::check_remote(&tree::Plain(&session.sftp), &mut plan, &remote_dir, &cancel).await,
    };
    state.checked(&host_id, checked).await?;
    let view = plan.view();
    state.keep_plan(transfer_id, StoredPlan { host_id, sudo: auth.is_some(), target: PlanTarget::Upload(remote_dir), plan, at: Instant::now() });
    Ok(view)
}

/// Plans downloading the remote folder `remote` into the local folder `local_dir` (as
/// `local_dir/<folder name>`, merged into when it exists).
#[tauri::command]
pub async fn sftp_download_prepare(
    app: AppHandle, state: State<'_, RemoteState>, host_id: String, transfer_id: String, remote: String, local_dir: String,
    sudo: Option<bool>,
) -> Result<tree::PlanView, String> {
    let local_dir = PathBuf::from(crate::expand_tilde(&local_dir));
    if !local_dir.is_absolute() || !local_dir.is_dir() {
        return Err("请选择保存位置".into());
    }
    let name = sftp::validate_name(remote.trim_end_matches('/').rsplit('/').next().unwrap_or_default())
        .map_err(|_| "无法下载这个文件夹".to_string())?.to_string();
    let (session, auth) = operation(&state, &host_id, sudo).await?;
    let (_guard, cancel) = start_transfer(&state, &transfer_id)?;
    let mut found = scan_reporter(&app, &host_id, &transfer_id);
    let scanned = match &auth {
        Some(auth) => tree::scan_remote(&sudo::Sudo { opener: session.as_ref(), auth: auth.clone() }, &remote, &name, &cancel, &mut found).await,
        None => tree::scan_remote(&tree::Plain(&session.sftp), &remote, &name, &cancel, &mut found).await,
    };
    drop(found);
    let mut plan = state.checked(&host_id, scanned).await?;
    tree::check_local(&mut plan, &local_dir, &cancel)?;
    let view = plan.view();
    state.keep_plan(transfer_id, StoredPlan { host_id, sudo: auth.is_some(), target: PlanTarget::Download(local_dir), plan, at: Instant::now() });
    Ok(view)
}

/// Runs a planned folder transfer. `overwrite`: the existing files to replace (`None` = all of
/// them); the other existing files are skipped.
#[tauri::command]
pub async fn sftp_tree_run(
    app: AppHandle, state: State<'_, RemoteState>, host_id: String, transfer_id: String, overwrite: Option<Vec<String>>,
) -> Result<tree::Summary, String> {
    let stored = lock(&state.plans).remove(&transfer_id).filter(|plan| plan.host_id == host_id).ok_or("这次传输已失效，请重新开始")?;
    let (session, auth) = operation(&state, &host_id, Some(stored.sudo)).await?;
    let (_guard, cancel) = start_transfer(&state, &transfer_id)?;
    let overwrite: Option<HashSet<String>> = overwrite.map(|chosen| chosen.into_iter().collect());
    let report = |progress: tree::TreeProgress| {
        let _ = app.emit("sftp-transfer", TransferProgress {
            transfer_id: transfer_id.clone(), host_id: host_id.clone(), done: progress.bytes_done, total: Some(progress.bytes_total),
            files: Some([progress.files_done, progress.files_total]), current: Some(progress.current), scanning: false,
        });
    };
    let (plan, overwrite) = (stored.plan, overwrite.as_ref());
    let result = match (auth, stored.target) {
        (Some(auth), PlanTarget::Upload(dest)) => {
            let remote = sudo::Sudo { opener: session.as_ref(), auth };
            tree::run(&tree::UploadTo { remote: &remote, dest }, plan, overwrite, &cancel, &report).await
        }
        (None, PlanTarget::Upload(dest)) => {
            let remote = tree::Plain(&session.sftp);
            tree::run(&tree::UploadTo { remote: &remote, dest }, plan, overwrite, &cancel, &report).await
        }
        (Some(auth), PlanTarget::Download(dest)) => {
            let remote = sudo::Sudo { opener: session.as_ref(), auth };
            tree::run(&tree::DownloadTo { remote: &remote, dest }, plan, overwrite, &cancel, &report).await
        }
        (None, PlanTarget::Download(dest)) => {
            let remote = tree::Plain(&session.sftp);
            tree::run(&tree::DownloadTo { remote: &remote, dest }, plan, overwrite, &cancel, &report).await
        }
    };
    state.checked(&host_id, result).await
}

/// The user closed the existing-files question without transferring.
#[tauri::command]
pub fn sftp_tree_discard(state: State<'_, RemoteState>, transfer_id: String) {
    lock(&state.plans).remove(&transfer_id);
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
        lock(&state.plans).clear();
        if let Ok(mut sessions) = state.sessions.try_lock() {
            sessions.clear();
        }
    }
}
