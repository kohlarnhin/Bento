//! Saved SSH hosts: the rows behind the sidebar's 远程主机 list.
//!
//! This module only depends on serde and rusqlite, so it can be compiled and tested on its own.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_PORT: u16 = 22;
const MAX_NAME: usize = 60;
const MAX_GROUP: usize = 40;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AuthMethod {
    /// ssh-agent and the default keys in ~/.ssh, then a password if the server asks for one.
    #[default]
    Auto,
    /// One private key file.
    Key,
    /// A password typed when connecting (never stored on disk).
    Password,
}

impl AuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMethod::Auto => "auto",
            AuthMethod::Key => "key",
            AuthMethod::Password => "password",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "key" => AuthMethod::Key,
            "password" => AuthMethod::Password,
            _ => AuthMethod::Auto,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SshHost {
    pub id: String,
    pub name: String,
    /// Host name or IP address that is dialled.
    pub address: String,
    pub port: u16,
    /// Empty means "the local user name", the same default as the ssh command.
    pub username: String,
    pub auth: AuthMethod,
    #[serde(default)]
    pub key_path: Option<String>,
    /// The `Host` alias in ~/.ssh/config this entry was imported from. The terminal connects
    /// through the alias so ProxyJump and other config options keep applying.
    #[serde(default)]
    pub config_alias: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostDraft {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub auth: AuthMethod,
    #[serde(default)]
    pub key_path: Option<String>,
    #[serde(default)]
    pub config_alias: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
}

pub fn create_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ssh_hosts (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            address TEXT NOT NULL,
            port INTEGER NOT NULL DEFAULT 22,
            username TEXT NOT NULL DEFAULT '',
            auth TEXT NOT NULL DEFAULT 'auto',
            key_path TEXT,
            config_alias TEXT,
            group_name TEXT,
            sort_order INTEGER NOT NULL DEFAULT 0,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        )",
    )
}

fn bad_token(value: &str) -> bool {
    // A leading '-' would be read by ssh as an option; whitespace and control characters never
    // belong in a host or user name.
    value.starts_with('-') || value.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Validates and trims a draft. Errors are shown to the user as-is.
pub fn normalize(draft: HostDraft) -> Result<HostDraft, String> {
    let mut address = draft.address.trim().to_string();
    if address.starts_with('[') && address.ends_with(']') && address.len() > 2 {
        address = address[1..address.len() - 1].to_string();
    }
    if address.is_empty() {
        return Err("请输入主机地址".into());
    }
    if bad_token(&address) || address.contains('@') || address.contains('/') {
        return Err("主机地址只能是域名或 IP，不能包含空格、@ 或 /，也不能以 - 开头".into());
    }
    let port = draft.port.unwrap_or(DEFAULT_PORT);
    if port == 0 {
        return Err("端口需在 1–65535 之间".into());
    }
    let username = draft.username.trim().to_string();
    if !username.is_empty() && (bad_token(&username) || username.contains('@') || username.contains(':')) {
        return Err("用户名不能包含空格、@ 或 :，也不能以 - 开头".into());
    }
    let key_path = draft.key_path.map(|path| path.trim().to_string()).filter(|path| !path.is_empty());
    if draft.auth == AuthMethod::Key && key_path.is_none() {
        return Err("请选择私钥文件".into());
    }
    if key_path.as_deref().is_some_and(|path| path.chars().any(char::is_control)) {
        return Err("私钥路径无效".into());
    }
    let config_alias = draft.config_alias.map(|alias| alias.trim().to_string()).filter(|alias| !alias.is_empty());
    if config_alias.as_deref().is_some_and(bad_token) {
        return Err("SSH 配置别名无效".into());
    }
    let group = draft.group.map(|group| group.trim().to_string()).filter(|group| !group.is_empty());
    if group.as_ref().is_some_and(|group| group.chars().count() > MAX_GROUP) {
        return Err(format!("分组名称最多 {MAX_GROUP} 个字符"));
    }
    let mut name = draft.name.trim().to_string();
    if name.is_empty() {
        name = config_alias.clone().unwrap_or_else(|| address.clone());
    }
    if name.chars().count() > MAX_NAME {
        return Err(format!("名称最多 {MAX_NAME} 个字符"));
    }
    if name.chars().any(char::is_control) {
        return Err("名称不能包含控制字符".into());
    }
    Ok(HostDraft {
        name,
        address,
        port: Some(port),
        username,
        auth: draft.auth,
        // A key path only means something for key authentication.
        key_path: if draft.auth == AuthMethod::Key { key_path } else { None },
        config_alias,
        group,
    })
}

fn row_to_host(row: &rusqlite::Row<'_>) -> rusqlite::Result<SshHost> {
    let port: i64 = row.get(3)?;
    let auth: String = row.get(5)?;
    Ok(SshHost {
        id: row.get(0)?,
        name: row.get(1)?,
        address: row.get(2)?,
        port: u16::try_from(port).ok().filter(|port| *port > 0).unwrap_or(DEFAULT_PORT),
        username: row.get(4)?,
        auth: AuthMethod::parse(&auth),
        key_path: row.get(6)?,
        config_alias: row.get(7)?,
        group: row.get(8)?,
    })
}

const COLUMNS: &str = "id, name, address, port, username, auth, key_path, config_alias, group_name";

pub fn list(conn: &Connection) -> Result<Vec<SshHost>, String> {
    let mut statement = conn
        .prepare(&format!("SELECT {COLUMNS} FROM ssh_hosts ORDER BY sort_order, created_at, id"))
        .map_err(|err| format!("读取远程主机失败：{err}"))?;
    let rows = statement.query_map([], row_to_host).map_err(|err| format!("读取远程主机失败：{err}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|err| format!("读取远程主机失败：{err}"))
}

pub fn get(conn: &Connection, id: &str) -> Result<SshHost, String> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM ssh_hosts WHERE id = ?1"), [id], row_to_host)
        .optional()
        .map_err(|err| format!("读取远程主机失败：{err}"))?
        .ok_or_else(|| "该远程主机已被删除，请刷新".to_string())
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn new_id(conn: &Connection) -> Result<String, String> {
    loop {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
        let id = format!("h{:x}{:x}", nanos, NEXT_ID.fetch_add(1, Ordering::Relaxed));
        let exists: bool = conn
            .query_row("SELECT EXISTS(SELECT 1 FROM ssh_hosts WHERE id = ?1)", [&id], |row| row.get(0))
            .map_err(|err| format!("生成主机编号失败：{err}"))?;
        if !exists {
            return Ok(id);
        }
    }
}

pub fn insert(conn: &Connection, draft: HostDraft) -> Result<SshHost, String> {
    let draft = normalize(draft)?;
    let id = new_id(conn)?;
    conn.execute(
        "INSERT INTO ssh_hosts (id, name, address, port, username, auth, key_path, config_alias, group_name, sort_order)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM ssh_hosts))",
        params![id, draft.name, draft.address, draft.port.unwrap_or(DEFAULT_PORT), draft.username,
            draft.auth.as_str(), draft.key_path, draft.config_alias, draft.group],
    ).map_err(|err| format!("保存远程主机失败：{err}"))?;
    get(conn, &id)
}

pub fn update(conn: &Connection, id: &str, draft: HostDraft) -> Result<SshHost, String> {
    let draft = normalize(draft)?;
    let changed = conn.execute(
        "UPDATE ssh_hosts SET name = ?2, address = ?3, port = ?4, username = ?5, auth = ?6, key_path = ?7,
         config_alias = ?8, group_name = ?9 WHERE id = ?1",
        params![id, draft.name, draft.address, draft.port.unwrap_or(DEFAULT_PORT), draft.username,
            draft.auth.as_str(), draft.key_path, draft.config_alias, draft.group],
    ).map_err(|err| format!("保存远程主机失败：{err}"))?;
    if changed == 0 {
        return Err("该远程主机已被删除，请刷新".into());
    }
    get(conn, id)
}

pub fn delete(conn: &Connection, id: &str) -> Result<(), String> {
    conn.execute("DELETE FROM ssh_hosts WHERE id = ?1", [id])
        .map_err(|err| format!("删除远程主机失败：{err}"))?;
    Ok(())
}

/// True when an equivalent host is already saved (same config alias, or same user@address:port).
pub fn is_duplicate(existing: &[SshHost], draft: &HostDraft) -> bool {
    existing.iter().any(|host| {
        let same_alias = draft.config_alias.is_some() && host.config_alias == draft.config_alias;
        let same_target = host.address.eq_ignore_ascii_case(draft.address.trim())
            && host.port == draft.port.unwrap_or(DEFAULT_PORT)
            && host.username == draft.username.trim();
        same_alias || same_target
    })
}

/// Saves the drafts that are not already present. Returns the hosts that were added.
pub fn import(conn: &Connection, drafts: Vec<HostDraft>) -> Result<Vec<SshHost>, String> {
    import_with(conn, drafts, |_| Ok(()))
}

/// Like [`import`], but runs `before_commit` with each added host and the index of the draft
/// it came from while the transaction is still open: when it fails, nothing is saved.
pub fn import_with(
    conn: &Connection, drafts: Vec<HostDraft>, before_commit: impl FnOnce(&[(usize, SshHost)]) -> Result<(), String>,
) -> Result<Vec<SshHost>, String> {
    let transaction = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(|err| format!("导入失败：{err}"))?;
    let mut existing = list(&transaction)?;
    let mut added = Vec::new();
    for (index, draft) in drafts.into_iter().enumerate() {
        let draft = normalize(draft)?;
        if is_duplicate(&existing, &draft) {
            continue;
        }
        let host = insert(&transaction, draft)?;
        existing.push(host.clone());
        added.push((index, host));
    }
    before_commit(&added)?;
    transaction.commit().map_err(|err| format!("导入失败：{err}"))?;
    Ok(added.into_iter().map(|(_, host)| host).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        create_table(&conn).unwrap();
        create_table(&conn).unwrap();
        conn
    }

    fn draft(address: &str) -> HostDraft {
        HostDraft { address: address.into(), ..HostDraft::default() }
    }

    #[test]
    fn normalize_fills_defaults_and_trims() {
        let host = normalize(HostDraft { address: "  example.com ".into(), username: " deploy ".into(), group: Some("  ".into()), ..HostDraft::default() }).unwrap();
        assert_eq!(host.address, "example.com");
        assert_eq!(host.name, "example.com");
        assert_eq!(host.username, "deploy");
        assert_eq!(host.port, Some(22));
        assert_eq!(host.group, None);
        let ipv6 = normalize(draft("[::1]")).unwrap();
        assert_eq!(ipv6.address, "::1");
        let alias = normalize(HostDraft { config_alias: Some("prod".into()), ..draft("10.0.0.2") }).unwrap();
        assert_eq!(alias.name, "prod");
    }

    #[test]
    fn normalize_rejects_option_injection_and_bad_values() {
        for address in ["", "-oProxyCommand=x", "a b", "user@host", "a/b", "bad\nhost"] {
            assert!(normalize(draft(address)).is_err(), "{address:?}");
        }
        assert!(normalize(HostDraft { username: "-l".into(), ..draft("h") }).is_err());
        assert!(normalize(HostDraft { username: "a b".into(), ..draft("h") }).is_err());
        assert!(normalize(HostDraft { port: Some(0), ..draft("h") }).is_err());
        assert!(normalize(HostDraft { auth: AuthMethod::Key, ..draft("h") }).unwrap_err().contains("私钥"));
        assert!(normalize(HostDraft { config_alias: Some("-x".into()), ..draft("h") }).is_err());
        assert!(normalize(HostDraft { name: "x".repeat(61), ..draft("h") }).is_err());
        // A key path is dropped for other methods.
        let host = normalize(HostDraft { key_path: Some("~/.ssh/id".into()), ..draft("h") }).unwrap();
        assert_eq!(host.key_path, None);
    }

    #[test]
    fn crud_round_trip_keeps_order() {
        let conn = db();
        let first = insert(&conn, HostDraft { name: "Web".into(), ..draft("web.example.com") }).unwrap();
        let second = insert(&conn, HostDraft {
            auth: AuthMethod::Key, key_path: Some("~/.ssh/id_ed25519".into()), port: Some(2222),
            username: "root".into(), group: Some("生产".into()), ..draft("10.0.0.5")
        }).unwrap();
        assert_ne!(first.id, second.id);
        let hosts = list(&conn).unwrap();
        assert_eq!(hosts.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), [first.id.as_str(), second.id.as_str()]);
        assert_eq!(hosts[1].auth, AuthMethod::Key);
        assert_eq!(hosts[1].port, 2222);
        assert_eq!(hosts[1].group.as_deref(), Some("生产"));
        let updated = update(&conn, &first.id, HostDraft { name: "Web 2".into(), auth: AuthMethod::Password, ..draft("web2.example.com") }).unwrap();
        assert_eq!((updated.name.as_str(), updated.address.as_str(), updated.auth), ("Web 2", "web2.example.com", AuthMethod::Password));
        delete(&conn, &first.id).unwrap();
        assert!(get(&conn, &first.id).is_err());
        assert!(update(&conn, &first.id, draft("x")).is_err());
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn import_skips_duplicates() {
        let conn = db();
        insert(&conn, HostDraft { username: "root".into(), ..draft("a.example.com") }).unwrap();
        let added = import(&conn, vec![
            HostDraft { username: "root".into(), ..draft("A.example.com") },
            HostDraft { config_alias: Some("b".into()), ..draft("b.example.com") },
            HostDraft { config_alias: Some("b".into()), ..draft("b2.example.com") },
            draft("c.example.com"),
        ]).unwrap();
        assert_eq!(added.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["b", "c.example.com"]);
        assert_eq!(list(&conn).unwrap().len(), 3);
        // A bad draft rolls the whole import back.
        assert!(import(&conn, vec![draft("d.example.com"), draft("-bad")]).is_err());
        assert_eq!(list(&conn).unwrap().len(), 3);
    }

    #[test]
    fn import_with_reports_draft_indexes_and_can_veto() {
        let conn = db();
        insert(&conn, draft("a.example.com")).unwrap();
        let mut seen = Vec::new();
        let added = import_with(&conn, vec![draft("a.example.com"), draft("x.example.com"), draft("y.example.com")], |added| {
            seen = added.iter().map(|(index, host)| (*index, host.address.clone())).collect();
            Ok(())
        }).unwrap();
        assert_eq!(seen, [(1, "x.example.com".to_string()), (2, "y.example.com".to_string())]);
        assert_eq!(added.len(), 2);
        // A failing callback (say, the keychain refused) saves nothing.
        assert!(import_with(&conn, vec![draft("z.example.com")], |_| Err("钥匙串".into())).is_err());
        assert_eq!(list(&conn).unwrap().len(), 3);
    }
}
