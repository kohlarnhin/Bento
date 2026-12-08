//! 从 Termius 导入: reads a local Termius profile, read-only, and turns it into Bento hosts.
//!
//! Termius has no export, so the data is read where the desktop app keeps it: a Chromium
//! IndexedDB (LevelDB files holding V8 structured clones), with individual fields sealed by a
//! NaCl secretbox whose key sits in the macOS keychain (service "Termius", account
//! "localKey"). Every layer fails loudly: an unknown tag, cipher header or undecryptable field
//! stops the import instead of producing half the data.
//!
//! The format knowledge comes from three MIT-licensed projects, with thanks:
//! github.com/y01and3/termius-export (cipher format, keychain names, the "seven traps"),
//! github.com/Janne6565/wharf-tui (internal/termius: reading the raw LevelDB files, kPadding),
//! github.com/huangzheng2016/termius_exporter. The code here is Bento's own.
//!
//! Nothing in this module depends on Tauri, so it is compiled and tested on its own.

pub mod clone;
pub mod crypto;
pub mod cursor;
pub mod idb;
pub mod leveldb;
pub mod local;
pub mod model;

use super::hosts::{AuthMethod, HostDraft};
use local::{KeychainError, Profile};
use std::path::Path;
use std::time::Duration;

/// How long to wait for the person to answer macOS's keychain authorization dialog.
pub const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(120);

/// A decrypted profile, ready to offer for import.
pub struct Loaded {
    pub profile: Profile,
    pub plan: model::Plan,
}

/// Reads and decodes the tables of one profile (no key needed yet).
pub fn read_tables(profile: &Profile) -> Result<model::Tables, String> {
    let entries = leveldb::read_dir(&profile.leveldb)?;
    idb::read_databases(&entries, model::WANTED)
}

fn host_rows(tables: &model::Tables) -> usize {
    tables.get("hosts").map(Vec::len).unwrap_or(0)
}

/// Finds the profile, picks the keychain entry that decrypts it, and builds the plan.
///
/// `lookup` reads one keychain service's `localKey` (`Ok(None)` when absent). Candidates are
/// tried in order and the first that actually opens an encrypted field wins: a Mac that ran
/// both the website and App Store builds can hold two entries with different keys.
pub fn load(home: &Path, mut lookup: impl FnMut(&str) -> Result<Option<String>, KeychainError>) -> Result<Loaded, String> {
    let profiles = local::find_profiles(home);
    if profiles.is_empty() {
        return Err(format!(
            "没有找到 Termius 的本地数据。请确认这台 Mac 上装过并打开过 Termius（官网版或 App Store 版）。已查找：\n{}",
            local::searched(home).join("\n")
        ));
    }
    let mut readable = Vec::new();
    let mut errors = Vec::new();
    for profile in profiles {
        match read_tables(&profile) {
            Ok(tables) => readable.push((profile, tables)),
            Err(err) => errors.push(format!("{}（{}）：{err}", profile.build.label(), profile.dir.display())),
        }
    }
    // The profile that has hosts and changed most recently is the one in use.
    readable.sort_by_key(|(profile, tables)| std::cmp::Reverse((host_rows(tables) > 0, local::last_modified(profile))));
    let Some((profile, tables)) = readable.into_iter().next() else {
        return Err(format!("无法读取 Termius 的数据：{}", errors.join("；")));
    };
    if host_rows(&tables) == 0 {
        return Err("Termius 里还没有主机".into());
    }

    let sample = model::encrypted_sample(&tables);
    let mut rejected = 0;
    let mut found_any = false;
    let mut key = None;
    for service in profile.build.services() {
        let Some(text) = lookup(service).map_err(|err| err.to_string())? else { continue };
        found_any = true;
        let Some(raw) = crypto::parse_local_key(&text) else { continue };
        let dec = crypto::Decryptor::new(&raw)?;
        if sample.as_deref().is_none_or(|sample| dec.opens(sample)) {
            key = Some(raw);
            break;
        }
        rejected += 1;
    }
    let Some(key) = key else {
        return Err(if rejected > 0 {
            "钥匙串里的 Termius 密钥无法解密这份数据（可能属于另一个版本的 Termius）。请打开正在使用的 Termius 一次后再试".into()
        } else if found_any {
            "钥匙串里的 Termius 密钥格式不认识".into()
        } else {
            "钥匙串中没有找到 Termius 的密钥（服务名 Termius，账户 localKey）。请先打开 Termius 并解锁一次，再重新导入".into()
        });
    };
    let mut dec = crypto::Decryptor::new(&key)?;
    let plan = model::build(tables, &mut dec)?;
    Ok(Loaded { profile, plan })
}

/// The id of the macOS keychain account under which Bento keeps a host's secret.
pub fn password_account(host_id: &str) -> String {
    host_id.to_string()
}

pub fn passphrase_account(host_id: &str) -> String {
    format!("{host_id}#passphrase")
}

/// The host's display name: its Termius label, or its address for an unnamed host.
pub fn display_name(host: &model::Host) -> String {
    let name = if host.label.is_empty() { host.address.clone() } else { host.label.clone() };
    name.chars().filter(|c| !c.is_control()).take(60).collect()
}

/// The import source a Termius host is recorded under, so importing it again updates that host.
pub fn source(host: &model::Host) -> String {
    format!("termius:{}", host.entity)
}

/// Keychain entries an import saves for a Bento host: the Termius password and the key's
/// passphrase, each only when Termius has one. An empty secret is never listed, so importing
/// over an existing host never clears a password it already has.
pub fn secrets(host: &model::Host, key: Option<&model::Key>, host_id: &str) -> Vec<(String, String)> {
    let mut secrets = Vec::new();
    if !host.password.is_empty() {
        secrets.push((password_account(host_id), host.password.clone()));
    }
    if let Some(key) = key.filter(|key| !key.passphrase.is_empty()) {
        secrets.push((passphrase_account(host_id), key.passphrase.clone()));
    }
    secrets
}

/// The Bento host a Termius host becomes. `key_path` is where its private key was written.
pub fn draft(host: &model::Host, key_path: Option<String>) -> HostDraft {
    let auth = if key_path.is_some() {
        AuthMethod::Key
    } else if !host.password.is_empty() {
        AuthMethod::Password
    } else {
        AuthMethod::Auto
    };
    HostDraft {
        name: display_name(host),
        address: host.address.clone(),
        port: Some(host.port),
        username: host.username.clone(),
        auth,
        key_path,
        config_alias: None,
        group: host.group.as_ref().map(|group| group.chars().take(40).collect::<String>().trim().to_string()).filter(|g| !g.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::Host;

    fn host() -> Host {
        Host {
            entity: "1/1".into(), label: String::new(), address: "10.0.0.1".into(), port: 22, username: "root".into(),
            password: String::new(), group: Some("一个非常非常非常非常非常非常非常非常非常非常非常非常长的分组名称/子分组".into()),
            tags: vec![], key: None, key_problem: None, proxy: false,
        }
    }

    #[test]
    fn drafts_pick_the_auth_method_and_fit_bento_limits() {
        let plain = draft(&host(), None);
        assert_eq!((plain.name.as_str(), plain.auth), ("10.0.0.1", AuthMethod::Auto));
        assert!(plain.group.as_ref().unwrap().chars().count() <= 40);
        assert!(super::super::hosts::normalize(plain).is_ok());
        let with_password = draft(&Host { password: "x".into(), label: "名".repeat(80), ..host() }, None);
        assert_eq!(with_password.auth, AuthMethod::Password);
        assert_eq!(with_password.name.chars().count(), 60);
        let keyed = draft(&host(), Some("~/.ssh/bento-termius/k".into()));
        assert_eq!((keyed.auth, keyed.key_path.as_deref()), (AuthMethod::Key, Some("~/.ssh/bento-termius/k")));
        assert_eq!(passphrase_account("h1"), "h1#passphrase");
    }

    #[test]
    fn secrets_skip_what_termius_does_not_have() {
        assert_eq!(source(&host()), "termius:1/1");
        assert!(secrets(&host(), None, "h1").is_empty());
        let key = model::Key { entity: "k".into(), label: String::new(), private_key: "PRIVATE".into(), passphrase: String::new() };
        assert!(secrets(&host(), Some(&key), "h1").is_empty());
        let locked = model::Key { passphrase: "短语".into(), ..key };
        assert_eq!(secrets(&Host { password: "pw".into(), ..host() }, Some(&locked), "h1"),
            [("h1".to_string(), "pw".to_string()), ("h1#passphrase".to_string(), "短语".to_string())]);
    }

    fn fixture() -> std::path::PathBuf {
        Path::new(file!()).parent().unwrap().join("testdata/profile")
    }

    fn fixture_key() -> Vec<u8> {
        (0..32u32).map(|i| ((i * 7 + 1) & 0xff) as u8).collect()
    }

    /// testdata/profile was written by a real LevelDB (classic-level), Node's v8.serialize and
    /// tweetnacl; see testdata/make-fixture.mjs.
    #[test]
    fn fixture_profile_end_to_end() {
        let dir = fixture();
        let profile = Profile { build: local::Build::Website, dir: dir.clone(), leveldb: dir };
        let tables = read_tables(&profile).unwrap();
        assert!(!tables.contains_key("history_commands"), "only the stores an import needs are decoded");
        assert_eq!(tables["hosts"].len(), 4, "the deleted host is gone and host 10 has one generation");
        let mut dec = crypto::Decryptor::new(&fixture_key()).unwrap();
        let plan = model::build(tables, &mut dec).unwrap();
        let summary: Vec<_> = plan.hosts.iter()
            .map(|h| (display_name(h), h.address.as_str(), h.port, h.username.as_str(), h.group.as_deref()))
            .collect();
        assert_eq!(summary, [
            ("café-db".to_string(), "db.example.com", 22, "ops", None),
            ("新主机".to_string(), "new.example.com", 22, "", None),
            ("192.0.2.24".to_string(), "192.0.2.24", 2200, "root", Some("Clients")),
            ("生产 Web".to_string(), "10.0.0.1", 2222, "deploy", Some("Clients/Acme")),
        ]);
        let web = &plan.hosts[3];
        assert_eq!(web.password, "pa55 中文");
        assert_eq!(web.tags, ["prod", "web"]);
        let key = &plan.keys[web.key.unwrap()];
        assert_eq!(key.label, "fixture ed25519");
        assert!(key.private_key.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
        assert!(plan.hosts[0].key_problem.as_deref().unwrap().contains("硬件密钥"));
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.keys.len(), 1);
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }

    #[test]
    fn load_tries_keychain_entries_until_one_decrypts() {
        use base64::Engine;
        let home = std::env::temp_dir().join(format!("bento-termius-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        copy_dir(&fixture(), &home.join("Library/Application Support/Termius/IndexedDB/file__0.indexeddb.leveldb"));
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let right = b64(&fixture_key());
        let wrong = b64(&[9u8; 32]);
        let mut asked = Vec::new();
        let loaded = load(&home, |service| {
            asked.push(service.to_string());
            Ok(match service { "Termius" => Some(wrong.clone()), "Termius (MAS)" => Some(right.clone()), _ => None })
        }).unwrap();
        assert_eq!(asked, ["Termius", "Termius (MAS)"], "stops at the first key that decrypts");
        assert_eq!(loaded.plan.hosts.len(), 4);
        assert_eq!(loaded.profile.build, local::Build::Website);

        let err = load(&home, |_| Ok(Some(wrong.clone()))).err().unwrap();
        assert!(err.contains("无法解密"), "{err}");
        let err = load(&home, |_| Ok(None)).err().unwrap();
        assert!(err.contains("没有找到 Termius 的密钥"), "{err}");
        let err = load(&home, |_| Err(KeychainError::Denied)).err().unwrap();
        assert!(err.contains("允许"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_missing_profile_explains_where_it_looked() {
        let home = std::env::temp_dir().join(format!("bento-no-termius-{}", std::process::id()));
        let err = load(&home, |_| Ok(None)).err().unwrap();
        assert!(err.contains("没有找到 Termius") && err.contains("Application Support/Termius"), "{err}");
    }
}
