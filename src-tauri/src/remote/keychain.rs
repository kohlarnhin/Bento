//! Host passwords Bento keeps in the macOS login keychain (service "Bento SSH", one account per
//! host id). Only hosts imported with 「同时导入密码」 have an entry; everything else keeps the
//! old behaviour of asking when connecting.
//!
//! Items are created by Bento itself, so macOS lets Bento (and the askpass helper, which is the
//! same signed binary) read them back without an authorization prompt.

pub const SERVICE: &str = "Bento SSH";

#[cfg(target_os = "macos")]
mod imp {
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const NOT_FOUND: i32 = -25300; // errSecItemNotFound

    pub fn get(account: &str) -> Result<Option<String>, String> {
        match get_generic_password(super::SERVICE, account) {
            Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
            Err(err) if err.code() == NOT_FOUND => Ok(None),
            Err(err) => Err(format!("读取钥匙串失败：{err}")),
        }
    }

    pub fn set(account: &str, secret: &str) -> Result<(), String> {
        set_generic_password(super::SERVICE, account, secret.as_bytes()).map_err(|err| format!("保存到钥匙串失败：{err}"))
    }

    pub fn delete(account: &str) -> Result<(), String> {
        match delete_generic_password(super::SERVICE, account) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == NOT_FOUND => Ok(()),
            Err(err) => Err(format!("删除钥匙串条目失败：{err}")),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn get(_account: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    pub fn set(_account: &str, _secret: &str) -> Result<(), String> {
        Err("只有 macOS 支持把密码存到钥匙串".into())
    }

    pub fn delete(_account: &str) -> Result<(), String> {
        Ok(())
    }
}

pub use imp::{delete, get, set};

/// A host's saved password, if any. Errors read as "none": connecting then simply asks.
pub fn password(host_id: &str) -> Option<String> {
    get(&super::termius::password_account(host_id)).ok().flatten().filter(|secret| !secret.is_empty())
}

/// The passphrase of a host's imported private key, if any.
pub fn passphrase(host_id: &str) -> Option<String> {
    get(&super::termius::passphrase_account(host_id)).ok().flatten().filter(|secret| !secret.is_empty())
}

/// Removes every secret saved for a host (when the host is deleted).
pub fn forget_host(host_id: &str) -> Result<(), String> {
    delete(&super::termius::password_account(host_id))?;
    delete(&super::termius::passphrase_account(host_id))
}
