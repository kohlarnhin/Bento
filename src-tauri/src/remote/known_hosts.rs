//! Host key checks against OpenSSH's known_hosts files, shared with the ssh command.

use russh::keys::{HashAlg, PublicKey};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// A recorded key for this host matches.
    Trusted,
    /// No key of this type is recorded for this host.
    Unknown,
    /// A different key of the same type is recorded: possibly a man-in-the-middle.
    Changed { path: PathBuf, line: usize },
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

pub fn key_type(key: &PublicKey) -> String {
    key.algorithm().to_string()
}

/// Checks `key` for `host:port` in each file, in order. Missing files are skipped.
pub fn status(paths: &[PathBuf], host: &str, port: u16, key: &PublicKey) -> Result<HostKeyStatus, String> {
    let mut changed = None;
    for path in paths {
        let entries = russh::keys::known_hosts::known_host_keys_path(host, port, path)
            .map_err(|err| format!("读取 {} 失败：{err}", path.display()))?;
        for (line, recorded) in entries {
            if recorded.key_data() == key.key_data() {
                return Ok(HostKeyStatus::Trusted);
            }
            if recorded.algorithm() == key.algorithm() && changed.is_none() {
                changed = Some(HostKeyStatus::Changed { path: path.clone(), line });
            }
        }
    }
    Ok(changed.unwrap_or(HostKeyStatus::Unknown))
}

/// One recorded key of a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub path: PathBuf,
    pub line: usize,
    pub key_type: String,
    pub fingerprint: String,
}

/// Every key recorded for `host:port` in the files (hashed entries included).
pub fn records(paths: &[PathBuf], host: &str, port: u16) -> Result<Vec<Recorded>, String> {
    let mut found = Vec::new();
    for path in paths {
        let entries = russh::keys::known_hosts::known_host_keys_path(host, port, path)
            .map_err(|err| format!("读取 {} 失败：{err}", path.display()))?;
        for (line, key) in entries {
            found.push(Recorded { path: path.clone(), line, key_type: key_type(&key), fingerprint: fingerprint(&key) });
        }
    }
    Ok(found)
}

/// Replaces every record of `host:port` in the user's file with `key`: the old ones are removed
/// with `ssh-keygen -R` (which keeps `known_hosts.old`, the same as the terminal does), then the
/// key is written and read back.
pub fn replace(path: &Path, host: &str, port: u16, key: &PublicKey) -> Result<(), String> {
    super::host_key::remove(path, &super::host_key::host_port(host, port))?;
    learn(path, host, port, key)?;
    match status(&[path.to_path_buf()], host, port, key)? {
        HostKeyStatus::Trusted => Ok(()),
        _ => Err(format!("写入 {} 后核对指纹失败", path.display())),
    }
}

/// Appends `key` for `host:port` to the user's known_hosts, creating ~/.ssh (0700) when needed.
pub fn learn(path: &Path, host: &str, port: u16, key: &PublicKey) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|err| format!("创建 {} 失败：{err}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
    }
    russh::keys::known_hosts::learn_known_hosts_path(host, port, key, path)
        .map_err(|err| format!("写入 {} 失败：{err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFUX78VIyrwCSiqvqmbWlraimQBYMCSQHr8ShA5mIztA";
    const KEY_B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHM3CIpc3X3wVUY8EJeFXDrYbvgCwwhxardbrn6rgvJD";
    const KEY_C: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBMG06H+U8dBxUsjhxPClWC/K0cKJRVDs93OG2z8YpOu24UUpCSZDxN4PlFbymnqrbZK+/mqjMY4hfxwKHsl96PI=";
    // `ssh-keygen -H` of "web.example.com KEY_A".
    const HASHED_A: &str = "|1|TBTLHAu43iUyFF0W0WKP3h4dwN8=|Wv8AFDWqqto0tI0mj1FMUCws4zo= ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFUX78VIyrwCSiqvqmbWlraimQBYMCSQHr8ShA5mIztA";

    fn key(text: &str) -> PublicKey {
        PublicKey::from_openssh(text).unwrap()
    }

    fn temp(name: &str, contents: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bento-known-hosts-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known_hosts");
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn trusted_unknown_and_changed() {
        let path = temp("status", &format!("# comment\nother.example.com {KEY_B}\nweb.example.com {KEY_A}\n[web.example.com]:2222 {KEY_B}\n"));
        let paths = [path.clone()];
        assert_eq!(status(&paths, "web.example.com", 22, &key(KEY_A)).unwrap(), HostKeyStatus::Trusted);
        assert_eq!(status(&paths, "new.example.com", 22, &key(KEY_A)).unwrap(), HostKeyStatus::Unknown);
        assert!(matches!(status(&paths, "web.example.com", 22, &key(KEY_B)).unwrap(), HostKeyStatus::Changed { path: ref changed, .. } if *changed == path));
        // A different key type for a known host is unknown, not changed (same as OpenSSH).
        assert_eq!(status(&paths, "web.example.com", 22, &key(KEY_C)).unwrap(), HostKeyStatus::Unknown);
        // Non-standard ports are recorded as [host]:port.
        assert_eq!(status(&paths, "web.example.com", 2222, &key(KEY_B)).unwrap(), HostKeyStatus::Trusted);
        assert!(matches!(status(&paths, "web.example.com", 2222, &key(KEY_A)).unwrap(), HostKeyStatus::Changed { .. }));
    }

    #[test]
    fn hashed_entries_and_missing_files() {
        let path = temp("hashed", &format!("{HASHED_A}\n"));
        let missing = path.with_file_name("does-not-exist");
        let paths = [missing, path];
        assert_eq!(status(&paths, "web.example.com", 22, &key(KEY_A)).unwrap(), HostKeyStatus::Trusted);
        assert!(matches!(status(&paths, "web.example.com", 22, &key(KEY_B)).unwrap(), HostKeyStatus::Changed { .. }));
        assert_eq!(status(&paths, "db.example.com", 22, &key(KEY_A)).unwrap(), HostKeyStatus::Unknown);
    }

    #[test]
    fn learning_a_key_makes_it_trusted() {
        let path = temp("learn", "web.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFUX78VIyrwCSiqvqmbWlraimQBYMCSQHr8ShA5mIztA");
        let nested = path.parent().unwrap().join("nested/.ssh/known_hosts");
        for file in [&path, &nested] {
            learn(file, "db.example.com", 2200, &key(KEY_B)).unwrap();
            assert_eq!(status(&[file.clone()], "db.example.com", 2200, &key(KEY_B)).unwrap(), HostKeyStatus::Trusted);
        }
        // The file that lacked a trailing newline keeps its first entry intact.
        assert_eq!(status(&[path.clone()], "web.example.com", 22, &key(KEY_A)).unwrap(), HostKeyStatus::Trusted);
        assert!(fingerprint(&key(KEY_A)).starts_with("SHA256:"));
        assert_eq!(fingerprint(&key(KEY_A)), "SHA256:jDUfodfaVeQCg2elbW1Rl0Dp6kwF35V5LXRmCGJPyFg");
        assert_eq!(key_type(&key(KEY_A)), "ssh-ed25519");
    }

    #[test]
    fn records_and_replace() {
        let path = temp("replace", &format!("keep.example.com {KEY_A}\n[web.example.com]:2222 {KEY_B}\n[web.example.com]:2222 {KEY_C}\n{HASHED_A}\n"));
        let found = records(&[path.clone()], "web.example.com", 2222).unwrap();
        assert_eq!(found.iter().map(|record| record.line).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(found[0].fingerprint, fingerprint(&key(KEY_B)));
        assert_eq!(records(&[path.clone()], "web.example.com", 22).unwrap().len(), 1, "hashed entry on port 22");
        if !std::path::Path::new(super::super::host_key::SSH_KEYGEN).exists() { return; }
        replace(&path, "web.example.com", 2222, &key(KEY_A)).unwrap();
        let after = records(&[path.clone()], "web.example.com", 2222).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].fingerprint, fingerprint(&key(KEY_A)));
        assert_eq!(status(&[path.clone()], "keep.example.com", 22, &key(KEY_A)).unwrap(), HostKeyStatus::Trusted);
        assert_eq!(records(&[path.clone()], "web.example.com", 22).unwrap().len(), 1, "other ports untouched");
        assert!(path.with_file_name("known_hosts.old").exists());
    }
}
