//! Host passwords Bento keeps in the macOS login keychain.
//!
//! Every saved secret lives in ONE generic password item (service "Bento SSH", account
//! [`VAULT_ACCOUNT`]) holding a JSON map of `account → secret`, where an account is the host id
//! for its password and `<host id>#passphrase` for its imported key's passphrase.
//!
//! Why one item: macOS asks about each keychain item separately, and Bento's builds are signed
//! without an Apple Team ID, so every item's partition list names the exact build (its cdhash)
//! that wrote it. Up to v0.6.9 there was one item per host and secret, read several times per
//! connection, so a person saw many prompts, and saw them again after each update even after
//! choosing 「始终允许」. With one item read at most once per run (then cached in memory, see
//! [`Vault`]) there is at most one prompt per app version.
//!
//! The first read after upgrading moves the old per-host items into the vault and deletes them
//! ([`Vault::load`]): macOS asks once for each old item, one time only. An item the person
//! declines is kept and tried again on a later run; a secret is never dropped.

use std::collections::BTreeMap;

pub const SERVICE: &str = "Bento SSH";
/// The account of the single item that holds every secret.
pub const VAULT_ACCOUNT: &str = "bento-ssh-vault";
const PASSPHRASE_SUFFIX: &str = "#passphrase";

/// The host a vault account belongs to (`<id>` or `<id>#passphrase`).
pub fn account_host(account: &str) -> &str {
    account.strip_suffix(PASSPHRASE_SUFFIX).unwrap_or(account)
}

/// Where the vault is kept. Only [`Store::get`] reads secret data (and may make macOS ask);
/// [`Store::accounts`] reads item attributes, which never asks.
pub trait Store {
    /// Accounts of every item under [`SERVICE`], without reading their data.
    fn accounts(&self) -> Result<Vec<String>, String>;
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The vault for this run: read from the keychain the first time a secret is needed, then
/// served from memory. Writes go to memory and to the one keychain item.
#[derive(Default)]
pub struct Vault {
    secrets: Option<BTreeMap<String, String>>,
    /// The vault item could not be read this run (declined, or not valid JSON). Connecting then
    /// asks for passwords as usual, and nothing is written over the item.
    unreadable: Option<String>,
}

impl Vault {
    /// Nothing read yet (for a `static`).
    pub const EMPTY: Vault = Vault { secrets: None, unreadable: None };

    pub fn is_loaded(&self) -> bool {
        self.secrets.is_some()
    }

    /// Whether `host_id` may have a saved secret, without reading any secret data: exact once
    /// the vault is loaded, otherwise true when any Bento SSH item exists.
    pub fn may_have(&self, store: &impl Store, host_id: &str) -> bool {
        match &self.secrets {
            Some(secrets) => secrets.keys().any(|account| account_host(account) == host_id),
            None => self.unreadable.is_none() && store.accounts().is_ok_and(|accounts| !accounts.is_empty()),
        }
    }

    /// Reads the vault once per run, moving items left by older versions into it.
    pub fn load(&mut self, store: &impl Store) -> Result<&mut BTreeMap<String, String>, String> {
        if let Some(reason) = &self.unreadable {
            return Err(reason.clone());
        }
        if self.secrets.is_none() {
            let accounts = store.accounts()?;
            let mut secrets = BTreeMap::new();
            if accounts.iter().any(|account| account == VAULT_ACCOUNT) {
                let read = store.get(VAULT_ACCOUNT).and_then(|text| match text {
                    None => Ok(BTreeMap::new()),
                    Some(text) => serde_json::from_str::<BTreeMap<String, String>>(&text)
                        .map_err(|err| format!("钥匙串中的 Bento SSH 数据无法解析：{err}")),
                });
                match read {
                    Ok(saved) => secrets = saved,
                    Err(reason) => {
                        self.unreadable = Some(reason.clone());
                        return Err(reason);
                    }
                }
            }
            let mut moved = Vec::new();
            for account in accounts.iter().filter(|account| account.as_str() != VAULT_ACCOUNT) {
                match store.get(account) {
                    Ok(Some(secret)) => {
                        if !secret.is_empty() {
                            secrets.entry(account.clone()).or_insert(secret);
                        }
                        moved.push(account.clone());
                    }
                    Ok(None) => {}
                    // Declined or locked: keep the old item and try again on a later run.
                    Err(err) => eprintln!("[keychain] 未能迁移旧条目：{err}"),
                }
            }
            if !moved.is_empty() {
                write(store, &secrets)?;
                for account in &moved {
                    if let Err(err) = store.delete(account) {
                        eprintln!("[keychain] {err}");
                    }
                }
            }
            self.secrets = Some(secrets);
        }
        Ok(self.secrets.as_mut().expect("loaded above"))
    }

    /// A saved secret; any problem reads as "none", so connecting simply asks.
    pub fn secret(&mut self, store: &impl Store, account: &str) -> Option<String> {
        self.load(store).ok()?.get(account).filter(|secret| !secret.is_empty()).cloned()
    }

    /// The current values of `accounts` (to restore them if a later step fails).
    pub fn values(&mut self, store: &impl Store, accounts: &[String]) -> Result<Vec<(String, Option<String>)>, String> {
        let secrets = self.load(store)?;
        Ok(accounts.iter().map(|account| (account.clone(), secrets.get(account).cloned())).collect())
    }

    /// Sets (`Some`) or removes (`None`) secrets with one keychain write; memory and keychain
    /// stay unchanged when the write fails.
    pub fn update(&mut self, store: &impl Store, changes: &[(String, Option<String>)]) -> Result<(), String> {
        let secrets = self.load(store)?;
        let mut next = secrets.clone();
        for (account, secret) in changes {
            match secret.as_ref().filter(|secret| !secret.is_empty()) {
                Some(secret) => { next.insert(account.clone(), secret.clone()); }
                None => { next.remove(account); }
            }
        }
        if next == *secrets {
            return Ok(());
        }
        write(store, &next)?;
        *secrets = next;
        Ok(())
    }

    /// Drops secrets of hosts that no longer exist (removed while the vault was not loaded).
    /// Only acts on a loaded vault, so it never makes macOS ask.
    pub fn prune(&mut self, store: &impl Store, keep_host: impl Fn(&str) -> bool) -> Result<(), String> {
        let Some(secrets) = &self.secrets else { return Ok(()) };
        let stale: Vec<(String, Option<String>)> = secrets.keys()
            .filter(|account| !keep_host(account_host(account)))
            .map(|account| (account.clone(), None)).collect();
        if stale.is_empty() { Ok(()) } else { self.update(store, &stale) }
    }

    /// Forgets a deleted host's secrets. With the vault not loaded yet this does nothing and
    /// the next load's [`Vault::prune`] removes them, so deleting a host never prompts.
    pub fn forget_host(&mut self, store: &impl Store, host_id: &str) -> Result<(), String> {
        if !self.is_loaded() {
            return Ok(());
        }
        self.update(store, &[(host_id.to_string(), None), (format!("{host_id}{PASSPHRASE_SUFFIX}"), None)])
    }
}

fn write(store: &impl Store, secrets: &BTreeMap<String, String>) -> Result<(), String> {
    if secrets.is_empty() {
        return store.delete(VAULT_ACCOUNT);
    }
    let text = serde_json::to_string(secrets).map_err(|err| format!("保存到钥匙串失败：{err}"))?;
    store.set(VAULT_ACCOUNT, &text)
}

/// The login keychain.
pub struct SystemStore;

#[cfg(target_os = "macos")]
mod imp {
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const NOT_FOUND: i32 = -25300; // errSecItemNotFound

    impl super::Store for super::SystemStore {
        fn accounts(&self) -> Result<Vec<String>, String> {
            // Attributes only (no kSecReturnData): this never shows an authorization prompt.
            let found = ItemSearchOptions::new()
                .class(ItemClass::generic_password())
                .service(super::SERVICE)
                .load_attributes(true)
                .limit(Limit::All)
                .search();
            match found {
                Ok(items) => Ok(items.iter().filter_map(|item| item.simplify_dict())
                    .filter_map(|attributes| attributes.get("acct").cloned()).collect()),
                Err(err) if err.code() == NOT_FOUND => Ok(Vec::new()),
                Err(err) => Err(format!("查询钥匙串失败：{err}")),
            }
        }

        fn get(&self, account: &str) -> Result<Option<String>, String> {
            match get_generic_password(super::SERVICE, account) {
                Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
                Err(err) if err.code() == NOT_FOUND => Ok(None),
                Err(err) => Err(format!("读取钥匙串失败：{err}")),
            }
        }

        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            set_generic_password(super::SERVICE, account, secret.as_bytes()).map_err(|err| format!("保存到钥匙串失败：{err}"))
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            match delete_generic_password(super::SERVICE, account) {
                Ok(()) => Ok(()),
                Err(err) if err.code() == NOT_FOUND => Ok(()),
                Err(err) => Err(format!("删除钥匙串条目失败：{err}")),
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    impl super::Store for super::SystemStore {
        fn accounts(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn get(&self, _account: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn set(&self, _account: &str, _secret: &str) -> Result<(), String> {
            Err("只有 macOS 支持把密码存到钥匙串".into())
        }
        fn delete(&self, _account: &str) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;

    /// A keychain in memory that counts data reads (each one could be a macOS prompt).
    #[derive(Default)]
    struct Memory {
        items: RefCell<BTreeMap<String, String>>,
        reads: RefCell<Vec<String>>,
        writes: RefCell<usize>,
        declined: RefCell<HashSet<String>>,
        fail_writes: RefCell<bool>,
    }

    impl Memory {
        fn with(items: &[(&str, &str)]) -> Self {
            let store = Memory::default();
            for (account, secret) in items {
                store.items.borrow_mut().insert(account.to_string(), secret.to_string());
            }
            store
        }
        fn vault(&self) -> BTreeMap<String, String> {
            self.items.borrow().get(VAULT_ACCOUNT).map(|text| serde_json::from_str(text).unwrap()).unwrap_or_default()
        }
    }

    impl Store for Memory {
        fn accounts(&self) -> Result<Vec<String>, String> {
            Ok(self.items.borrow().keys().cloned().collect())
        }
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.reads.borrow_mut().push(account.to_string());
            if self.declined.borrow().contains(account) {
                return Err("用户取消".into());
            }
            Ok(self.items.borrow().get(account).cloned())
        }
        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            if *self.fail_writes.borrow() {
                return Err("写入失败".into());
            }
            *self.writes.borrow_mut() += 1;
            self.items.borrow_mut().insert(account.to_string(), secret.to_string());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.items.borrow_mut().remove(account);
            Ok(())
        }
    }

    #[test]
    fn nothing_saved_means_no_reads_at_all() {
        let store = Memory::default();
        let mut vault = Vault::default();
        assert!(!vault.may_have(&store, "h1"));
        assert_eq!(vault.secret(&store, "h1"), None);
        assert!(store.reads.borrow().is_empty(), "with no item there is nothing to ask about");
    }

    #[test]
    fn vault_is_read_once_per_run_and_cached() {
        let store = Memory::with(&[(VAULT_ACCOUNT, r#"{"h1":"pw1","h2":"pw2","h2#passphrase":"pp2"}"#)]);
        let mut vault = Vault::default();
        assert!(vault.may_have(&store, "h9"), "unknown until loaded: any item may hold it");
        assert!(store.reads.borrow().is_empty(), "checking existence reads attributes only");
        assert_eq!(vault.secret(&store, "h1").as_deref(), Some("pw1"));
        assert_eq!(vault.secret(&store, "h2").as_deref(), Some("pw2"));
        assert_eq!(vault.secret(&store, "h2#passphrase").as_deref(), Some("pp2"));
        assert_eq!(vault.secret(&store, "h3"), None);
        assert_eq!(*store.reads.borrow(), vec![VAULT_ACCOUNT.to_string()], "one read for every lookup of the run");
        assert!(vault.may_have(&store, "h2") && !vault.may_have(&store, "h9"));
    }

    #[test]
    fn old_per_host_items_move_into_the_vault_once() {
        let store = Memory::with(&[("h1", "pw1"), ("h1#passphrase", "pp1"), ("h2", "pw2")]);
        let mut vault = Vault::default();
        assert_eq!(vault.secret(&store, "h2").as_deref(), Some("pw2"));
        assert_eq!(store.reads.borrow().len(), 3, "each old item is read once");
        let items: Vec<String> = store.items.borrow().keys().cloned().collect();
        assert_eq!(items, vec![VAULT_ACCOUNT.to_string()], "old items are deleted after the move");
        assert_eq!(store.vault().len(), 3);
        // A new run reads only the vault.
        store.reads.borrow_mut().clear();
        let mut next_run = Vault::default();
        assert_eq!(next_run.secret(&store, "h1#passphrase").as_deref(), Some("pp1"));
        assert_eq!(*store.reads.borrow(), vec![VAULT_ACCOUNT.to_string()]);
    }

    #[test]
    fn migration_keeps_vault_values_and_declined_items() {
        let store = Memory::with(&[(VAULT_ACCOUNT, r#"{"h1":"new"}"#), ("h1", "old"), ("h2", "pw2"), ("h3", "pw3")]);
        store.declined.borrow_mut().insert("h3".into());
        let mut vault = Vault::default();
        assert_eq!(vault.secret(&store, "h1").as_deref(), Some("new"), "the vault wins over a leftover old item");
        assert_eq!(vault.secret(&store, "h2").as_deref(), Some("pw2"));
        assert_eq!(vault.secret(&store, "h3"), None);
        assert!(store.items.borrow().contains_key("h3"), "a declined item is kept, never dropped");
        assert!(!store.items.borrow().contains_key("h1") && !store.items.borrow().contains_key("h2"));
        // The next run tries the declined one again.
        store.declined.borrow_mut().clear();
        let mut next_run = Vault::default();
        assert_eq!(next_run.secret(&store, "h3").as_deref(), Some("pw3"));
        assert_eq!(store.items.borrow().len(), 1);
    }

    #[test]
    fn a_declined_vault_is_not_asked_again_or_overwritten() {
        let store = Memory::with(&[(VAULT_ACCOUNT, r#"{"h1":"pw1"}"#)]);
        store.declined.borrow_mut().insert(VAULT_ACCOUNT.into());
        let mut vault = Vault::default();
        assert_eq!(vault.secret(&store, "h1"), None);
        assert_eq!(vault.secret(&store, "h1"), None);
        assert_eq!(store.reads.borrow().len(), 1, "declining once is remembered for the run");
        assert!(!vault.may_have(&store, "h1"));
        assert!(vault.update(&store, &[("h2".into(), Some("x".into()))]).is_err(), "never write over a vault it could not read");
        assert_eq!(store.vault().get("h1").map(String::as_str), Some("pw1"));
    }

    #[test]
    fn corrupt_vault_is_left_alone() {
        let store = Memory::with(&[(VAULT_ACCOUNT, "not json")]);
        let mut vault = Vault::default();
        assert!(vault.load(&store).is_err());
        assert!(vault.update(&store, &[("h1".into(), Some("x".into()))]).is_err());
        assert_eq!(store.items.borrow().get(VAULT_ACCOUNT).map(String::as_str), Some("not json"));
    }

    #[test]
    fn updates_write_one_item_and_roll_back_on_failure() {
        let store = Memory::default();
        let mut vault = Vault::default();
        vault.update(&store, &[("h1".into(), Some("pw1".into())), ("h1#passphrase".into(), Some("pp1".into()))]).unwrap();
        assert_eq!(*store.writes.borrow(), 1, "several secrets, one keychain write");
        assert_eq!(store.vault().len(), 2);
        let before = vault.values(&store, &["h1".into(), "h2".into()]).unwrap();
        assert_eq!(before, vec![("h1".into(), Some("pw1".into())), ("h2".into(), None)]);
        *store.fail_writes.borrow_mut() = true;
        assert!(vault.update(&store, &[("h1".into(), Some("changed".into()))]).is_err());
        assert_eq!(vault.secret(&store, "h1").as_deref(), Some("pw1"), "memory unchanged after a failed write");
        *store.fail_writes.borrow_mut() = false;
        vault.update(&store, &[("h1".into(), Some("changed".into())), ("h2".into(), Some("pw2".into()))]).unwrap();
        vault.update(&store, &before).unwrap();
        assert_eq!(store.vault(), BTreeMap::from([("h1".into(), "pw1".into()), ("h1#passphrase".into(), "pp1".into())]));
        let writes = *store.writes.borrow();
        vault.update(&store, &before).unwrap();
        assert_eq!(*store.writes.borrow(), writes, "no change, no write");
    }

    #[test]
    fn forgetting_hosts_never_reads_the_keychain() {
        let store = Memory::with(&[(VAULT_ACCOUNT, r#"{"h1":"pw1","h1#passphrase":"pp1","h2":"pw2"}"#)]);
        let mut vault = Vault::default();
        vault.forget_host(&store, "h1").unwrap();
        assert!(store.reads.borrow().is_empty(), "deleting a host before the vault is loaded asks nothing");
        // The next load prunes hosts that are gone.
        vault.load(&store).unwrap();
        vault.prune(&store, |host| host == "h2").unwrap();
        assert_eq!(store.vault(), BTreeMap::from([("h2".into(), "pw2".into())]));
        vault.forget_host(&store, "h2").unwrap();
        assert!(!store.items.borrow().contains_key(VAULT_ACCOUNT), "an empty vault removes its item");
    }

    #[test]
    fn passphrase_accounts_belong_to_their_host() {
        assert_eq!(account_host("abc"), "abc");
        assert_eq!(account_host("abc#passphrase"), "abc");
    }
}
