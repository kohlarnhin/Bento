//! Saved SSH hosts: the rows behind the sidebar's 远程主机 list.
//!
//! This module only depends on serde and rusqlite, so it can be compiled and tested on its own.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
    )?;
    // Added in 0.6.7: which import entry a host came from (`termius:<entity>`), so importing the
    // same entry again updates the host even after its address changed at the source.
    let has_source: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ssh_hosts') WHERE name = 'import_source')", [], |row| row.get(0),
    )?;
    if !has_source {
        conn.execute("ALTER TABLE ssh_hosts ADD COLUMN import_source TEXT", [])?;
    }
    Ok(())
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

/// Import source of each saved host that has one, by host id.
pub fn sources(conn: &Connection) -> Result<HashMap<String, String>, String> {
    let mut statement = conn
        .prepare("SELECT id, import_source FROM ssh_hosts WHERE import_source IS NOT NULL")
        .map_err(|err| format!("读取远程主机失败：{err}"))?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|err| format!("读取远程主机失败：{err}"))?;
    rows.collect::<rusqlite::Result<HashMap<_, _>>>().map_err(|err| format!("读取远程主机失败：{err}"))
}

/// The saved host an import draft stands for: the one imported from the same `source` entry,
/// else the one with the same ssh config alias, else the one with the same user@address:port.
pub fn find_match<'a>(
    existing: &'a [SshHost], sources: &HashMap<String, String>, draft: &HostDraft, source: Option<&str>,
) -> Option<&'a SshHost> {
    let by_source = source.and_then(|source| existing.iter().find(|host| sources.get(&host.id).map(String::as_str) == Some(source)));
    let by_alias = || draft.config_alias.as_ref().and_then(|alias| existing.iter().find(|host| host.config_alias.as_ref() == Some(alias)));
    let by_target = || existing.iter().find(|host| {
        host.address.eq_ignore_ascii_case(draft.address.trim())
            && host.port == draft.port.unwrap_or(DEFAULT_PORT)
            && host.username == draft.username.trim()
    });
    by_source.or_else(by_alias).or_else(by_target)
}

/// One entry to import: the draft, and the source entry it came from (`termius:<entity>`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportItem {
    pub draft: HostDraft,
    pub source: Option<String>,
}

impl From<HostDraft> for ImportItem {
    fn from(draft: HostDraft) -> Self {
        ImportItem { draft, source: None }
    }
}

/// A host an import added or updated. `previous` is the host before the update (None when added).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedHost {
    /// Index of the import item it came from.
    pub index: usize,
    pub host: SshHost,
    pub previous: Option<SshHost>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub added: Vec<SshHost>,
    pub updated: Vec<SshHost>,
}

impl ImportResult {
    pub fn from_imported(imported: Vec<ImportedHost>) -> Self {
        let mut result = ImportResult::default();
        for item in imported {
            if item.previous.is_some() { result.updated.push(item.host) } else { result.added.push(item.host) }
        }
        result
    }
}

/// Upsert (tests use it; the commands call [`import_with`]): adds the items that match no saved host, and updates the ones that do from the
/// source (address, port, user, authentication, key, ssh alias, and the group when the source
/// has one) while keeping the Bento id, name, order and keychain secrets. An item matching a
/// host this import already added or updated is skipped, so nothing is ever duplicated.
#[cfg(test)]
pub fn import(conn: &Connection, items: Vec<ImportItem>) -> Result<ImportResult, String> {
    import_with(conn, items, |_| Ok(())).map(ImportResult::from_imported)
}

/// Like [`import`], but runs `before_commit` with each added or updated host while the
/// transaction is still open: when it fails, nothing is saved.
pub fn import_with(
    conn: &Connection, items: Vec<ImportItem>, before_commit: impl FnOnce(&[ImportedHost]) -> Result<(), String>,
) -> Result<Vec<ImportedHost>, String> {
    let transaction = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(|err| format!("导入失败：{err}"))?;
    let mut existing = list(&transaction)?;
    let mut sources = sources(&transaction)?;
    let mut touched = HashSet::new();
    let mut imported = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        let draft = normalize(item.draft)?;
        let source = item.source.filter(|source| !source.is_empty());
        let host = match find_match(&existing, &sources, &draft, source.as_deref()).cloned() {
            Some(previous) => {
                if !touched.insert(previous.id.clone()) {
                    continue;
                }
                let host = update(&transaction, &previous.id, HostDraft {
                    name: previous.name.clone(),
                    group: draft.group.clone().or_else(|| previous.group.clone()),
                    ..draft
                })?;
                if let Some(source) = source.filter(|_| !sources.contains_key(&host.id)) {
                    set_source(&transaction, &host.id, &source)?;
                    sources.insert(host.id.clone(), source);
                }
                if let Some(slot) = existing.iter_mut().find(|saved| saved.id == host.id) {
                    *slot = host.clone();
                }
                ImportedHost { index, host, previous: Some(previous) }
            }
            None => {
                let host = insert(&transaction, draft)?;
                if let Some(source) = source {
                    set_source(&transaction, &host.id, &source)?;
                    sources.insert(host.id.clone(), source);
                }
                touched.insert(host.id.clone());
                existing.push(host.clone());
                ImportedHost { index, host, previous: None }
            }
        };
        imported.push(host);
    }
    before_commit(&imported)?;
    transaction.commit().map_err(|err| format!("导入失败：{err}"))?;
    Ok(imported)
}

fn set_source(conn: &Connection, id: &str, source: &str) -> Result<(), String> {
    conn.execute("UPDATE ssh_hosts SET import_source = ?2 WHERE id = ?1", params![id, source])
        .map_err(|err| format!("保存远程主机失败：{err}"))?;
    Ok(())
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

    fn names(hosts: &[SshHost]) -> Vec<&str> {
        hosts.iter().map(|h| h.name.as_str()).collect()
    }

    fn termius(draft: HostDraft, entity: &str) -> ImportItem {
        ImportItem { draft, source: Some(format!("termius:{entity}")) }
    }

    #[test]
    fn import_adds_new_hosts_and_never_duplicates() {
        let conn = db();
        insert(&conn, HostDraft { username: "root".into(), ..draft("a.example.com") }).unwrap();
        let result = import(&conn, vec![
            HostDraft { username: "root".into(), ..draft("A.example.com") }.into(),
            HostDraft { config_alias: Some("b".into()), ..draft("b.example.com") }.into(),
            HostDraft { config_alias: Some("b".into()), ..draft("b2.example.com") }.into(),
            draft("c.example.com").into(),
        ]).unwrap();
        assert_eq!(names(&result.added), ["b", "c.example.com"]);
        // The first item updated the saved a.example.com (same target); the second "b" was skipped.
        assert_eq!(result.updated.len(), 1);
        assert_eq!(list(&conn).unwrap().len(), 3);
        assert_eq!(list(&conn).unwrap()[1].address, "b.example.com");
        // Importing everything again only updates: still three hosts.
        let again = import(&conn, vec![
            HostDraft { username: "root".into(), ..draft("a.example.com") }.into(),
            HostDraft { config_alias: Some("b".into()), ..draft("b.example.com") }.into(),
            draft("c.example.com").into(),
        ]).unwrap();
        assert_eq!((again.added.len(), again.updated.len()), (0, 3));
        assert_eq!(list(&conn).unwrap().len(), 3);
        // A bad draft rolls the whole import back.
        assert!(import(&conn, vec![draft("d.example.com").into(), draft("-bad").into()]).is_err());
        assert_eq!(list(&conn).unwrap().len(), 3);
    }

    #[test]
    fn import_updates_from_the_source_and_keeps_local_fields() {
        let conn = db();
        let first = import(&conn, vec![termius(HostDraft {
            name: "Termius 名".into(), username: "root".into(), auth: AuthMethod::Password, group: Some("生产".into()), ..draft("10.0.0.1")
        }, "1")]).unwrap().added.remove(0);
        insert(&conn, draft("other.example.com")).unwrap();
        // Renamed in Bento, regrouped in Bento.
        let renamed = update(&conn, &first.id, HostDraft {
            name: "我的服务器".into(), username: "root".into(), auth: AuthMethod::Password, group: Some("自定义".into()), ..draft("10.0.0.1")
        }).unwrap();
        // Termius changed the address, port, user and switched to a key; the entry has no group now.
        let result = import(&conn, vec![termius(HostDraft {
            name: "Termius 新名".into(), username: "deploy".into(), port: Some(2222), auth: AuthMethod::Key,
            key_path: Some("~/.ssh/bento-termius/k".into()), ..draft("10.9.9.9")
        }, "1")]).unwrap();
        assert!(result.added.is_empty());
        let updated = &result.updated[0];
        assert_eq!(updated.id, first.id);
        assert_eq!(updated.name, "我的服务器");
        assert_eq!((updated.address.as_str(), updated.port, updated.username.as_str()), ("10.9.9.9", 2222, "deploy"));
        assert_eq!((updated.auth, updated.key_path.as_deref()), (AuthMethod::Key, Some("~/.ssh/bento-termius/k")));
        assert_eq!(updated.group, renamed.group);
        // Order is kept: still first.
        assert_eq!(list(&conn).unwrap()[0].id, first.id);
        assert_eq!(list(&conn).unwrap().len(), 2);
        // A source group replaces the Bento one.
        let regrouped = import(&conn, vec![termius(HostDraft { group: Some("测试".into()), ..draft("10.9.9.9") }, "1")]).unwrap();
        assert_eq!(regrouped.updated[0].group.as_deref(), Some("测试"));
        assert_eq!(regrouped.updated[0].auth, AuthMethod::Auto);
    }

    #[test]
    fn hosts_imported_before_sources_were_recorded_are_adopted_by_target() {
        let conn = db();
        let old = insert(&conn, HostDraft { username: "root".into(), ..draft("10.0.0.1") }).unwrap();
        let result = import(&conn, vec![termius(HostDraft { username: "root".into(), ..draft("10.0.0.1") }, "7")]).unwrap();
        assert_eq!(result.updated[0].id, old.id);
        assert_eq!(sources(&conn).unwrap().get(&old.id).map(String::as_str), Some("termius:7"));
        // From now on the entry follows its source id, not its address.
        let moved = import(&conn, vec![termius(HostDraft { username: "root".into(), ..draft("10.0.0.2") }, "7")]).unwrap();
        assert_eq!(moved.updated[0].id, old.id);
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn find_match_prefers_source_then_alias_then_target() {
        let conn = db();
        let a = insert(&conn, HostDraft { config_alias: Some("a".into()), ..draft("a.example.com") }).unwrap();
        let b = insert(&conn, draft("b.example.com")).unwrap();
        set_source(&conn, &b.id, "termius:b").unwrap();
        let saved = list(&conn).unwrap();
        let sources = sources(&conn).unwrap();
        let by = |draft: HostDraft, source: Option<&str>| find_match(&saved, &sources, &normalize(draft).unwrap(), source).map(|h| h.id.clone());
        assert_eq!(by(draft("a.example.com"), Some("termius:b")), Some(b.id.clone()));
        assert_eq!(by(HostDraft { config_alias: Some("a".into()), ..draft("b.example.com") }, None), Some(a.id.clone()));
        assert_eq!(by(draft("B.example.com"), None), Some(b.id.clone()));
        assert_eq!(by(draft("c.example.com"), Some("termius:c")), None);
        // Deleting a host makes its entry new again.
        delete(&conn, &a.id).unwrap();
        let saved = list(&conn).unwrap();
        assert!(find_match(&saved, &sources, &normalize(HostDraft { config_alias: Some("a".into()), ..draft("a.example.com") }).unwrap(), None).is_none());
    }

    #[test]
    fn create_table_migrates_an_old_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE ssh_hosts (id TEXT PRIMARY KEY, name TEXT NOT NULL, address TEXT NOT NULL,
            port INTEGER NOT NULL DEFAULT 22, username TEXT NOT NULL DEFAULT '', auth TEXT NOT NULL DEFAULT 'auto', key_path TEXT,
            config_alias TEXT, group_name TEXT, sort_order INTEGER NOT NULL DEFAULT 0, created_at DATETIME DEFAULT CURRENT_TIMESTAMP);
            INSERT INTO ssh_hosts (id, name, address) VALUES ('h1', 'old', 'old.example.com');").unwrap();
        create_table(&conn).unwrap();
        create_table(&conn).unwrap();
        assert_eq!(list(&conn).unwrap()[0].name, "old");
        assert!(sources(&conn).unwrap().is_empty());
    }

    #[test]
    fn import_with_reports_items_and_can_veto() {
        let conn = db();
        insert(&conn, draft("a.example.com")).unwrap();
        let mut seen = Vec::new();
        let imported = import_with(&conn, vec![draft("a.example.com").into(), draft("x.example.com").into(), draft("y.example.com").into()], |imported| {
            seen = imported.iter().map(|item| (item.index, item.host.address.clone(), item.previous.is_some())).collect();
            Ok(())
        }).unwrap();
        assert_eq!(seen, [(0, "a.example.com".to_string(), true), (1, "x.example.com".to_string(), false), (2, "y.example.com".to_string(), false)]);
        assert_eq!(imported.len(), 3);
        // A failing callback (say, the keychain refused) saves nothing, updates included.
        assert!(import_with(&conn, vec![draft("z.example.com").into(), HostDraft { port: Some(2200), ..draft("x.example.com") }.into()], |_| Err("钥匙串".into())).is_err());
        assert_eq!(list(&conn).unwrap().len(), 3);
        assert!(list(&conn).unwrap().iter().all(|host| host.port == 22));
    }
}
