//! Maps Termius's tables onto hosts and keys Bento can import.
//!
//! Termius relations are `{id, local_id}` references, and either may be the one that resolves.
//! A host's credentials are reached through
//! `host -> ssh_config -> identity (or ssh_config_identities) -> ssh_key -> keys`, and anything
//! a host leaves unset is inherited from its group and that group's parents. Lessons owed to
//! github.com/y01and3/termius-export (MIT, CLAUDE.md "Seven traps") and
//! github.com/Janne6565/wharf-tui (MIT, internal/termius/termius.go).

use super::crypto::{is_envelope, CryptoError, Decryptor};
use super::idb::Record;
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// The IndexedDB databases an import reads. History, snippets, telemetry and the rest are not.
pub const WANTED: &[&str] = &[
    "hosts", "groups", "ssh_configs", "ssh_identities", "ssh_config_identities", "keys", "tags", "tag_hosts", "proxies",
];

type Row = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// Stable id inside the profile ("id/local_id").
    pub entity: String,
    pub label: String,
    pub private_key: String,
    pub passphrase: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub entity: String,
    pub label: String,
    pub address: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// Full "/"-separated group path, outermost first.
    pub group: Option<String>,
    pub tags: Vec<String>,
    /// Index into `Plan::keys`.
    pub key: Option<usize>,
    /// Why the linked key cannot be used (hardware key, unknown format), when that is the case.
    pub key_problem: Option<String>,
    /// Termius routes this host through a proxy or jump setting Bento does not import.
    pub proxy: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub hosts: Vec<Host>,
    pub keys: Vec<Key>,
    /// Hosts and keys that cannot be imported, each with its reason.
    pub skipped: Vec<String>,
}

pub type Tables = HashMap<String, Vec<Record>>;

fn coerce_id(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i.to_string())
            } else {
                n.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0).map(|f| (f as i64).to_string())
            }
        }
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// Gives a row a usable `id` / `local_id`: a row created while sync was off has `id: undefined`
/// (shared by every such row, so meaningless) and may carry `local_id` only as its record key.
fn adopt(record: Record) -> Row {
    let mut row = record.value;
    match coerce_id(row.get("id")) {
        Some(id) => { row.insert("id".into(), Value::String(id)); }
        None => { row.remove("id"); }
    }
    match coerce_id(row.get("local_id")).or_else(|| coerce_id(Some(&record.key))) {
        Some(id) => { row.insert("local_id".into(), Value::String(id)); }
        None => { row.remove("local_id"); }
    }
    row
}

fn compare_updated(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64().partial_cmp(&y.as_f64()).unwrap_or(Ordering::Equal),
        _ => {
            let text = |v: Option<&Value>| match v { Some(Value::String(s)) => s.clone(), Some(Value::Number(n)) => n.to_string(), _ => String::new() };
            text(a).cmp(&text(b))
        }
    }
}

/// One row per business key, keeping the newest `updated_at`; deleted rows dropped.
fn dedupe(records: Vec<Record>) -> Vec<Row> {
    let mut latest: HashMap<String, Row> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut keyless = Vec::new();
    for row in records.into_iter().map(adopt) {
        let key = match (row.get("id"), row.get("local_id")) {
            (Some(Value::String(id)), _) => format!("id:{id}"),
            (_, Some(Value::String(id))) => format!("lid:{id}"),
            _ => { keyless.push(row); continue; }
        };
        match latest.get(&key) {
            Some(previous) if compare_updated(row.get("updated_at"), previous.get("updated_at")) == Ordering::Less => {}
            Some(_) => { latest.insert(key, row); }
            None => { order.push(key.clone()); latest.insert(key, row); }
        }
    }
    let mut rows: Vec<Row> = order.into_iter().filter_map(|key| latest.remove(&key)).collect();
    rows.extend(keyless);
    rows.retain(|row| !matches!(row.get("status"), Some(Value::String(s)) if s.to_ascii_uppercase().contains("DELET")));
    rows
}

fn entity(row: &Row) -> String {
    let part = |key: &str| match row.get(key) { Some(Value::String(s)) => s.clone(), _ => String::new() };
    format!("{}/{}", part("id"), part("local_id"))
}

/// Rows indexed by both `id` and `local_id`.
struct Index<'a> {
    by: HashMap<String, &'a Row>,
}

impl<'a> Index<'a> {
    fn new(rows: &'a [Row]) -> Self {
        let mut by = HashMap::new();
        for row in rows {
            if let Some(Value::String(id)) = row.get("id") { by.insert(format!("id:{id}"), row); }
            if let Some(Value::String(id)) = row.get("local_id") { by.insert(format!("lid:{id}"), row); }
        }
        Index { by }
    }

    fn get(&self, reference: Option<&Value>) -> Option<&'a Row> {
        match reference? {
            Value::Object(map) => coerce_id(map.get("id")).and_then(|id| self.by.get(&format!("id:{id}")).copied())
                .or_else(|| coerce_id(map.get("local_id")).and_then(|id| self.by.get(&format!("lid:{id}")).copied())),
            scalar => coerce_id(Some(scalar)).and_then(|id| {
                self.by.get(&format!("id:{id}")).or_else(|| self.by.get(&format!("lid:{id}"))).copied()
            }),
        }
    }
}

struct Fields<'d> {
    dec: &'d mut Decryptor,
}

impl Fields<'_> {
    /// A field's text, decrypted when it is sealed, trimmed. Missing and non-text values are "".
    fn text(&mut self, row: &Row, field: &str, what: &str) -> Result<String, String> {
        match row.get(field) {
            Some(Value::String(s)) => self.dec.field(s).map(|s| s.trim().to_string()).map_err(|err| match err {
                CryptoError::WrongKey | CryptoError::UnknownVersion(_) => err.to_string(),
                CryptoError::NotText => format!("{what}的「{field}」{err}"),
            }),
            Some(Value::Number(n)) => Ok(n.to_string()),
            _ => Ok(String::new()),
        }
    }

    /// Like `text`, but keeps the value exactly (private keys keep their line breaks).
    fn raw(&mut self, row: &Row, field: &str, what: &str) -> Result<String, String> {
        match row.get(field) {
            Some(Value::String(s)) => self.dec.field(s).map_err(|err| format!("{what}的「{field}」：{err}")),
            _ => Ok(String::new()),
        }
    }
}

/// Termius stores some IPv4 addresses as the packed 32-bit integer ("3221226008").
pub fn expand_packed_ipv4(address: &str) -> String {
    if address.is_empty() || !address.bytes().all(|b| b.is_ascii_digit()) {
        return address.to_string();
    }
    match address.parse::<u64>() {
        Ok(n) if n <= u64::from(u32::MAX) => std::net::Ipv4Addr::from(n as u32).to_string(),
        _ => address.to_string(),
    }
}

/// Any field known to be encrypted, to test candidate keys against.
pub fn encrypted_sample(tables: &Tables) -> Option<String> {
    for name in ["hosts", "ssh_identities", "groups", "keys", "ssh_configs"] {
        for record in tables.get(name).into_iter().flatten() {
            for field in ["address", "label", "username", "password", "private_key"] {
                if let Some(Value::String(s)) = record.value.get(field) {
                    if is_envelope(s) {
                        return Some(s.clone());
                    }
                }
            }
        }
    }
    None
}

fn port_of(value: Option<&Value>) -> Option<u16> {
    match value? {
        Value::Number(n) => n.as_u64().and_then(|p| u16::try_from(p).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }.filter(|port| *port > 0)
}

fn is_private_key(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("-----BEGIN ") && text.contains("PRIVATE KEY-----")
}

/// Builds the import plan. Any field that fails to decrypt aborts the whole plan: a partly
/// decrypted import would save hosts with garbage names or missing credentials.
pub fn build(tables: Tables, dec: &mut Decryptor) -> Result<Plan, String> {
    let mut tables = tables;
    let mut take = |name: &str| dedupe(tables.remove(name).unwrap_or_default());
    let hosts = take("hosts");
    let groups = take("groups");
    let configs = take("ssh_configs");
    let identities = take("ssh_identities");
    let config_identities = take("ssh_config_identities");
    let keys = take("keys");
    let tags = take("tags");
    let tag_hosts = take("tag_hosts");
    let proxies = take("proxies");

    let group_index = Index::new(&groups);
    let config_index = Index::new(&configs);
    let identity_index = Index::new(&identities);
    let key_index = Index::new(&keys);
    let tag_index = Index::new(&tags);
    let host_index = Index::new(&hosts);
    let proxy_index = Index::new(&proxies);
    let mut f = Fields { dec };
    let mut plan = Plan::default();

    // Keys: decrypt each once; hosts point at them by index.
    let mut key_slots: HashMap<String, Result<usize, String>> = HashMap::new();
    for row in &keys {
        let label = f.text(row, "label", "密钥")?;
        let private_key = f.raw(row, "private_key", "密钥")?;
        let passphrase = f.raw(row, "passphrase", "密钥")?;
        let shown = if label.is_empty() { "未命名密钥".to_string() } else { format!("密钥「{label}」") };
        let slot = if private_key.trim().is_empty() {
            Err(format!("{shown}：私钥不在 Termius 本地数据中（可能是 Secure Enclave 等硬件密钥），无法导出"))
        } else if !is_private_key(&private_key) {
            Err(format!("{shown}：不是 OpenSSH / PEM 格式的私钥"))
        } else {
            let mut private_key = private_key.replace("\r\n", "\n");
            if !private_key.ends_with('\n') {
                private_key.push('\n');
            }
            plan.keys.push(Key { entity: entity(row), label, private_key, passphrase });
            Ok(plan.keys.len() - 1)
        };
        if let Err(reason) = &slot {
            plan.skipped.push(reason.clone());
        }
        key_slots.insert(entity(row), slot);
    }

    // Group labels, decrypted once.
    let mut group_labels: HashMap<String, String> = HashMap::new();
    for row in &groups {
        group_labels.insert(entity(row), f.text(row, "label", "分组")?);
    }

    // Tags through the tag_hosts join table.
    let mut tag_labels: HashMap<String, String> = HashMap::new();
    for row in &tags {
        tag_labels.insert(entity(row), f.text(row, "label", "标签")?);
    }
    let mut host_tags: HashMap<String, Vec<String>> = HashMap::new();
    for link in &tag_hosts {
        let (Some(tag), Some(host)) = (tag_index.get(link.get("tag")), host_index.get(link.get("host"))) else { continue };
        if let Some(label) = tag_labels.get(&entity(tag)).filter(|label| !label.is_empty()) {
            host_tags.entry(entity(host)).or_default().push(label.clone());
        }
    }

    // Newer Termius links a config to its identity through a join table.
    let mut linked_identity: HashMap<String, &Value> = HashMap::new();
    for link in &config_identities {
        if let (Some(config), Some(identity)) = (config_index.get(link.get("ssh_config")), link.get("identity")) {
            linked_identity.insert(entity(config), identity);
        }
    }
    let identity_of = |config: &Row| -> Option<&Row> {
        identity_index.get(config.get("identity")).or_else(|| identity_index.get(linked_identity.get(&entity(config)).copied()))
    };

    let mut seen_hosts: HashSet<String> = HashSet::new();
    for row in &hosts {
        let id = entity(row);
        if !seen_hosts.insert(id.clone()) {
            continue;
        }
        let label = f.text(row, "label", "主机")?;
        let address = expand_packed_ipv4(&f.text(row, "address", "主机")?);
        let shown = if label.is_empty() { address.clone() } else { label.clone() };
        if address.is_empty() {
            plan.skipped.push(format!("主机「{}」：没有地址", if shown.is_empty() { "未命名".into() } else { shown }));
            continue;
        }

        // The host's group, then each parent up to the root.
        let mut chain: Vec<&Row> = Vec::new();
        let mut visited = HashSet::new();
        let mut next = group_index.get(row.get("group"));
        while let Some(group) = next {
            if !visited.insert(entity(group)) {
                break;
            }
            chain.push(group);
            next = group_index.get(group.get("parent_group"));
        }

        let own_config = config_index.get(row.get("ssh_config"));
        let mut chain_configs: Vec<&Row> = own_config.into_iter().collect();
        chain_configs.extend(chain.iter().filter_map(|group| config_index.get(group.get("ssh_config"))));
        let mut idents: Vec<&Row> = Vec::new();
        if let Some(identity) = own_config.and_then(identity_of).or_else(|| identity_index.get(row.get("identity"))) {
            idents.push(identity);
        }
        for config in chain_configs.iter().skip(usize::from(own_config.is_some())) {
            if let Some(identity) = identity_of(config) {
                idents.push(identity);
            }
        }

        // An empty field means "inherit", so the first non-empty value along the chain wins.
        let mut username = String::new();
        let mut password = String::new();
        for identity in &idents {
            if username.is_empty() { username = f.text(identity, "username", "身份")?; }
            if password.is_empty() { password = f.raw(identity, "password", "身份")?; }
        }
        for config in &chain_configs {
            if username.is_empty() { username = f.text(config, "username", "SSH 配置")?; }
            if password.is_empty() { password = f.raw(config, "password", "SSH 配置")?; }
        }
        let port = chain_configs.iter().find_map(|config| port_of(config.get("port"))).unwrap_or(22);

        let key_row = idents.iter().find_map(|identity| key_index.get(identity.get("ssh_key")))
            .or_else(|| chain_configs.iter().find_map(|config| key_index.get(config.get("ssh_key"))));
        let (key, key_problem) = match key_row.map(|key| key_slots.get(&entity(key))) {
            Some(Some(Ok(index))) => (Some(*index), None),
            Some(Some(Err(reason))) => (None, Some(reason.clone())),
            _ => (None, None),
        };

        let proxy = chain_configs.iter().any(|config| proxy_index.get(config.get("proxycommand")).is_some());
        let group_path: Vec<String> = chain.iter().rev()
            .filter_map(|group| group_labels.get(&entity(group)).filter(|label| !label.is_empty()).cloned()).collect();
        let mut tags = host_tags.remove(&id).unwrap_or_default();
        tags.sort();
        tags.dedup();

        plan.hosts.push(Host {
            entity: id,
            label,
            address,
            port,
            username,
            password,
            group: (!group_path.is_empty()).then(|| group_path.join("/")),
            tags,
            key,
            key_problem,
            proxy,
        });
    }

    if f.dec.decrypted == 0 && !plan.hosts.is_empty() {
        return Err("没有任何字段能被解密，钥匙串中的 Termius 密钥可能不属于这份数据".into());
    }
    plan.hosts.sort_by(|a, b| {
        let name = |h: &Host| if h.label.is_empty() { h.address.to_lowercase() } else { h.label.to_lowercase() };
        a.group.cmp(&b.group).then_with(|| name(a).cmp(&name(b)))
    });
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::super::crypto::tests::seal;
    use super::*;
    use serde_json::json;

    const KEY: [u8; 32] = [3; 32];

    fn s(text: &str) -> Value {
        thread_local!(static N: std::cell::Cell<u8> = const { std::cell::Cell::new(0) });
        let n = N.with(|n| { n.set(n.get().wrapping_add(1)); n.get() });
        Value::String(seal(&KEY, [n; 24], text))
    }

    fn rec(key: Value, value: Value) -> Record {
        Record { key, value: value.as_object().unwrap().clone() }
    }

    fn tables() -> Tables {
        let mut t = Tables::new();
        t.insert("hosts".into(), vec![
            rec(json!(1.0), json!({"id": 10, "local_id": 1, "label": s("生产 Web"), "address": s("10.0.0.1"), "group": {"id": 2},
                "ssh_config": {"id": 20}, "updated_at": "2024-01-01T00:00:00"})),
            // An older generation of host 10 loses to the newer one.
            rec(json!(1.0), json!({"id": 10, "local_id": 1, "label": s("old"), "address": s("10.9.9.9"), "updated_at": "2023-01-01T00:00:00"})),
            // Never synced: `id` undefined, local_id only as the record key; packed IPv4; inherits from groups.
            rec(json!(145.0), json!({"id": null, "label": s(""), "address": s("3221226008"), "group": {"local_id": 7}})),
            rec(json!(3.0), json!({"id": 12, "local_id": 3, "label": s("gone"), "address": s("1.1.1.1"), "status": "DELETED"})),
            rec(json!(4.0), json!({"id": 13, "local_id": 4, "label": s("no address"), "address": s("")})),
            rec(json!(5.0), json!({"id": 14, "local_id": 5, "label": s("hw"), "address": s("hw.example.com"), "ssh_config": {"id": 24}})),
        ]);
        t.insert("groups".into(), vec![
            rec(json!(1.0), json!({"id": 1, "label": s("Clients"), "ssh_config": {"id": 21}})),
            rec(json!(2.0), json!({"id": 2, "label": s("Acme"), "parent_group": {"id": 1}})),
            rec(json!(7.0), json!({"id": null, "label": s("本地"), "parent_group": {"id": 1}})),
        ]);
        t.insert("ssh_configs".into(), vec![
            rec(json!(1.0), json!({"id": 20, "port": 2222, "identity": {"id": 30}, "proxycommand": {"id": 60}})),
            rec(json!(2.0), json!({"id": 21, "port": 2200})),
            rec(json!(3.0), json!({"id": 24})),
        ]);
        t.insert("ssh_config_identities".into(), vec![
            rec(json!(1.0), json!({"id": 50, "ssh_config": {"id": 21}, "identity": {"id": 31}})),
            rec(json!(2.0), json!({"id": 51, "ssh_config": {"id": 24}, "identity": {"id": 32}})),
        ]);
        t.insert("ssh_identities".into(), vec![
            rec(json!(1.0), json!({"id": 30, "username": s("deploy"), "password": s(""), "ssh_key": {"id": 40}})),
            rec(json!(2.0), json!({"id": 31, "username": s("root"), "password": s("p@ss 中文")})),
            rec(json!(3.0), json!({"id": 32, "username": s("ops"), "ssh_key": {"id": 41}})),
        ]);
        t.insert("keys".into(), vec![
            rec(json!(1.0), json!({"id": 40, "label": s("id_ed25519"), "private_key": s("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----"), "passphrase": s("pp")})),
            rec(json!(2.0), json!({"id": 41, "label": s("Secure Enclave"), "private_key": s("")})),
        ]);
        t.insert("tags".into(), vec![rec(json!(1.0), json!({"id": 70, "label": s("web")})), rec(json!(2.0), json!({"id": 71, "label": s("prod")}))]);
        t.insert("tag_hosts".into(), vec![
            rec(json!(1.0), json!({"id": 80, "tag": {"id": 71}, "host": {"id": 10}})),
            rec(json!(2.0), json!({"id": 81, "tag": {"id": 70}, "host": {"id": 10}})),
        ]);
        t.insert("proxies".into(), vec![rec(json!(1.0), json!({"id": 60, "hostname": s("proxy"), "port": 8080}))]);
        t
    }

    #[test]
    fn hosts_resolve_credentials_groups_tags_and_keys() {
        let t = tables();
        assert!(encrypted_sample(&t).is_some());
        let mut dec = Decryptor::new(&KEY).unwrap();
        let plan = build(t, &mut dec).unwrap();
        let names: Vec<_> = plan.hosts.iter().map(|h| (h.label.as_str(), h.address.as_str())).collect();
        // Ungrouped first, then by group path.
        assert_eq!(names, [("hw", "hw.example.com"), ("生产 Web", "10.0.0.1"), ("", "192.0.2.24")]);

        let web = &plan.hosts[1];
        assert_eq!((web.port, web.username.as_str(), web.password.as_str()), (2222, "deploy", "p@ss 中文"),
            "an empty password on the host's identity inherits the group's");
        assert_eq!(web.group.as_deref(), Some("Clients/Acme"));
        assert_eq!(web.tags, ["prod", "web"]);
        assert!(web.proxy);
        let key = &plan.keys[web.key.unwrap()];
        assert_eq!((key.label.as_str(), key.passphrase.as_str()), ("id_ed25519", "pp"));
        assert!(key.private_key.ends_with("-----\n"));

        let local = &plan.hosts[2];
        assert_eq!(local.entity, "/145");
        assert_eq!((local.port, local.username.as_str()), (2200, "root"), "inherited from the parent group");
        assert_eq!(local.group.as_deref(), Some("Clients/本地"));
        assert!(local.key.is_none() && !local.proxy);

        let hw = &plan.hosts[0];
        assert!(hw.key.is_none());
        assert!(hw.key_problem.as_deref().unwrap().contains("Secure Enclave"));
        assert_eq!(hw.username, "ops");

        assert_eq!(plan.skipped.len(), 2, "{:?}", plan.skipped);
        assert!(plan.skipped.iter().any(|s| s.contains("没有地址")));
        assert!(plan.skipped.iter().any(|s| s.contains("硬件密钥")));
    }

    #[test]
    fn a_wrong_key_refuses_the_whole_plan() {
        let mut dec = Decryptor::new(&[4; 32]).unwrap();
        let err = build(tables(), &mut dec).unwrap_err();
        assert!(err.contains("无法解密"), "{err}");
    }

    #[test]
    fn packed_ipv4() {
        assert_eq!(expand_packed_ipv4("3221226008"), "192.0.2.24");
        assert_eq!(expand_packed_ipv4("99999999999"), "99999999999");
        assert_eq!(expand_packed_ipv4("10.0.0.1"), "10.0.0.1");
        assert_eq!(expand_packed_ipv4(""), "");
    }
}
