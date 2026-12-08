//! The parts of a Termius import that touch this Mac: where the profile lives, the keychain
//! entry holding its key, and the private key files written for Bento. Pure std, so the file
//! handling is tested on any Unix.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// The download from termius.com, data under ~/Library/Application Support.
    Website,
    /// The sandboxed Mac App Store build, data inside its container.
    AppStore,
}

impl Build {
    pub fn label(self) -> &'static str {
        match self {
            Build::Website => "官网版",
            Build::AppStore => "App Store 版",
        }
    }

    /// Keychain services to try, most likely first. Termius names the service after its
    /// executable; the App Store build's entry is "Termius (MAS)". Each extra candidate may cost
    /// another macOS authorization prompt, so the build's own name goes first.
    pub fn services(self) -> &'static [&'static str] {
        match self {
            Build::Website => &["Termius", "Termius (MAS)", "com.termius-dmg.mac", "termius"],
            Build::AppStore => &["Termius (MAS)", "Termius", "com.termius.mac", "termius"],
        }
    }
}

pub const KEYCHAIN_ACCOUNT: &str = "localKey";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub build: Build,
    /// The Termius data directory.
    pub dir: PathBuf,
    /// Its IndexedDB LevelDB directory.
    pub leveldb: PathBuf,
}

fn leveldb_of(dir: &Path) -> Option<PathBuf> {
    let path = dir.join("IndexedDB").join("file__0.indexeddb.leveldb");
    path.join("CURRENT").is_file().then_some(path)
}

/// Every place a Termius profile is looked for, for the "not found" message.
pub fn searched(home: &Path) -> Vec<String> {
    vec![
        home.join("Library/Application Support/Termius").display().to_string(),
        home.join("Library/Containers/<Termius>/Data/Library/Application Support/Termius").display().to_string(),
    ]
}

/// Termius profiles on this Mac: the website build first, then App Store containers (the
/// bundle id is matched loosely because the two builds use different ones, com.termius-dmg.mac
/// and com.termius.mac, and they are Termius's to change).
pub fn find_profiles(home: &Path) -> Vec<Profile> {
    let mut out = Vec::new();
    let website = home.join("Library/Application Support/Termius");
    if let Some(leveldb) = leveldb_of(&website) {
        out.push(Profile { build: Build::Website, dir: website, leveldb });
    }
    let containers = home.join("Library/Containers");
    if let Ok(entries) = fs::read_dir(&containers) {
        let mut names: Vec<String> = entries.filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.to_ascii_lowercase().contains("termius"))
            .collect();
        names.sort();
        for name in names {
            let dir = containers.join(&name).join("Data/Library/Application Support/Termius");
            if let Some(leveldb) = leveldb_of(&dir) {
                let build = if name.contains("dmg") { Build::Website } else { Build::AppStore };
                out.push(Profile { build, dir, leveldb });
            }
        }
    }
    out
}

/// When the profile last changed (the newest file in its LevelDB), to pick the live one when
/// both builds have left data behind.
pub fn last_modified(profile: &Profile) -> Option<std::time::SystemTime> {
    fs::read_dir(&profile.leveldb).ok()?.filter_map(|entry| entry.ok()?.metadata().ok()?.modified().ok()).max()
}

pub enum KeychainError {
    Denied,
    TimedOut,
    Failed(String),
}

impl std::fmt::Display for KeychainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeychainError::Denied => write!(f, "钥匙串访问被拒绝。请重新导入，并在系统弹出的授权框中点「允许」"),
            KeychainError::TimedOut => write!(f, "等待钥匙串授权超时。请重新导入，并在系统弹出的授权框中点「允许」"),
            KeychainError::Failed(message) => write!(f, "读取钥匙串失败：{message}"),
        }
    }
}

/// Reads one generic password with /usr/bin/security (`find-generic-password -s … -a … -w`).
///
/// macOS shows an authorization dialog for another app's item and the command waits for it,
/// so the wait is bounded. `Ok(None)` means there is no such item.
pub fn keychain_password(service: &str, account: &str, timeout: Duration) -> Result<Option<String>, KeychainError> {
    let mut child = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|err| KeychainError::Failed(err.to_string()))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(KeychainError::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(err) => return Err(KeychainError::Failed(err.to_string())),
        }
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() { let _ = out.read_to_string(&mut stdout); }
    if let Some(mut err) = child.stderr.take() { let _ = err.read_to_string(&mut stderr); }
    match status.code() {
        Some(0) => Ok(Some(stdout.trim().to_string())),
        Some(44) => Ok(None), // errSecItemNotFound
        _ => {
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("cancel") || lower.contains("denied") || lower.contains("interaction is not allowed") || lower.contains("user interaction") {
                Err(KeychainError::Denied)
            } else {
                Err(KeychainError::Failed(stderr.trim().to_string()))
            }
        }
    }
}

/// Where imported private keys go, relative to the home directory.
pub const KEY_DIR: &str = ".ssh/bento-termius";

/// A file name for a key label: ASCII letters, digits, `.`, `_` and `-` only, never hidden,
/// never `.`/`..`, never starting with `-`. Anything that strips to nothing uses `fallback`.
pub fn file_stem(label: &str, fallback: &str) -> String {
    let mut out = String::new();
    for c in label.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' };
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    let trimmed: String = out.trim_matches(|c| matches!(c, '.' | '_' | '-')).chars().take(64).collect();
    let trimmed = trimmed.trim_end_matches(|c| matches!(c, '.' | '_' | '-')).to_string();
    if trimmed.is_empty() { fallback.to_string() } else { trimmed }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

/// One key to place on disk.
pub struct KeyFile<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub contents: &'a str,
}

/// The result of placing keys: where each one is, and which files this call created (so a
/// failed import can remove them again).
#[derive(Debug, Default)]
pub struct Written {
    pub paths: HashMap<String, PathBuf>,
    pub created: Vec<PathBuf>,
}

impl Written {
    pub fn rollback(&self) {
        for path in &self.created {
            let _ = fs::remove_file(path);
        }
    }
}

/// Writes private keys to ~/.ssh/bento-termius (directory 0700, files 0600). A key whose exact
/// contents already sit in that directory reuses that file instead of writing a copy; a name
/// taken by a different key gets a numbered suffix, so nothing is ever overwritten.
pub fn write_keys(home: &Path, keys: &[KeyFile<'_>]) -> Result<Written, String> {
    let mut written = Written::default();
    if keys.is_empty() {
        return Ok(written);
    }
    let ssh = home.join(".ssh");
    if !ssh.exists() {
        fs::create_dir(&ssh).map_err(|err| format!("创建 ~/.ssh 失败：{err}"))?;
        set_mode(&ssh, 0o700).map_err(|err| format!("设置 ~/.ssh 权限失败：{err}"))?;
    }
    let dir = home.join(KEY_DIR);
    fs::create_dir_all(&dir).map_err(|err| format!("创建 ~/{KEY_DIR} 失败：{err}"))?;
    set_mode(&dir, 0o700).map_err(|err| format!("设置 ~/{KEY_DIR} 权限失败：{err}"))?;

    let mut existing: HashMap<String, PathBuf> = HashMap::new();
    for entry in fs::read_dir(&dir).map_err(|err| format!("读取 ~/{KEY_DIR} 失败：{err}"))?.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Ok(contents) = fs::read_to_string(&path) {
                existing.entry(contents).or_insert(path);
            }
        }
    }

    let result = (|| {
        for key in keys {
            if let Some(path) = existing.get(key.contents) {
                written.paths.insert(key.id.to_string(), path.clone());
                continue;
            }
            let stem = file_stem(key.label, &format!("termius-key-{}", file_stem(key.id, "x")));
            let mut attempt = 1;
            let path = loop {
                let name = if attempt == 1 { stem.clone() } else { format!("{stem}-{attempt}") };
                let path = dir.join(&name);
                // `.pub` names are left to public keys.
                if !name.ends_with(".pub") && !path.exists() {
                    break path;
                }
                attempt += 1;
                if attempt > 999 {
                    return Err(format!("~/{KEY_DIR} 中同名文件太多"));
                }
            };
            let mut file = create_private(&path).map_err(|err| format!("写入私钥 {} 失败：{err}", path.display()))?;
            written.created.push(path.clone());
            file.write_all(key.contents.as_bytes()).and_then(|_| file.sync_all())
                .map_err(|err| format!("写入私钥 {} 失败：{err}", path.display()))?;
            existing.insert(key.contents.to_string(), path.clone());
            written.paths.insert(key.id.to_string(), path);
        }
        Ok(())
    })();
    if let Err(err) = result {
        written.rollback();
        return Err(err);
    }
    Ok(written)
}

/// `~/…` form of a path under `home`, as Bento stores key paths.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bento-termius-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn stems_are_safe_file_names() {
        assert_eq!(file_stem("id_ed25519", "f"), "id_ed25519");
        assert_eq!(file_stem("My Key (prod)", "f"), "My_Key_prod");
        assert_eq!(file_stem("生产密钥", "fallback"), "fallback");
        assert_eq!(file_stem("..", "f"), "f");
        assert_eq!(file_stem("-rf", "f"), "rf");
        assert_eq!(file_stem(".hidden", "f"), "hidden");
        assert_eq!(file_stem("a/../b", "f"), "a_.._b");
        assert!(file_stem(&"x".repeat(200), "f").len() <= 64);
    }

    #[test]
    fn keys_are_written_privately_once() {
        let home = temp("keys");
        let a = "-----BEGIN OPENSSH PRIVATE KEY-----\nA\n-----END OPENSSH PRIVATE KEY-----\n";
        let b = "-----BEGIN OPENSSH PRIVATE KEY-----\nB\n-----END OPENSSH PRIVATE KEY-----\n";
        let first = write_keys(&home, &[
            KeyFile { id: "1/1", label: "deploy", contents: a },
            KeyFile { id: "2/2", label: "deploy", contents: b },
            KeyFile { id: "3/3", label: "copy of a", contents: a },
            KeyFile { id: "4/4", label: "中文", contents: "-----BEGIN RSA PRIVATE KEY-----\nC\n" },
        ]).unwrap();
        let dir = home.join(KEY_DIR);
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(home.join(".ssh")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(first.paths["1/1"], dir.join("deploy"));
        assert_eq!(first.paths["2/2"], dir.join("deploy-2"));
        assert_eq!(first.paths["3/3"], dir.join("deploy"), "same contents reuse the file");
        assert_eq!(first.paths["4/4"], dir.join("termius-key-4_4"));
        assert_eq!(first.created.len(), 3);
        for path in &first.created {
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(fs::read_to_string(dir.join("deploy-2")).unwrap(), b);
        // Importing again writes nothing new.
        let again = write_keys(&home, &[KeyFile { id: "9", label: "other name", contents: b }]).unwrap();
        assert!(again.created.is_empty());
        assert_eq!(again.paths["9"], dir.join("deploy-2"));
        assert_eq!(tilde(&dir.join("deploy"), &home), "~/.ssh/bento-termius/deploy");
        first.rollback();
        assert!(!dir.join("deploy").exists());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn profiles_are_found_for_both_builds() {
        let home = temp("profiles");
        assert!(find_profiles(&home).is_empty());
        let website = home.join("Library/Application Support/Termius/IndexedDB/file__0.indexeddb.leveldb");
        let store = home.join("Library/Containers/com.termius.mac/Data/Library/Application Support/Termius/IndexedDB/file__0.indexeddb.leveldb");
        for dir in [&website, &store] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("CURRENT"), "MANIFEST-000001\n").unwrap();
        }
        fs::create_dir_all(home.join("Library/Containers/com.apple.Notes")).unwrap();
        let found = find_profiles(&home);
        assert_eq!(found.iter().map(|p| p.build).collect::<Vec<_>>(), [Build::Website, Build::AppStore]);
        assert_eq!(found[1].leveldb, store);
        assert!(last_modified(&found[0]).is_some());
        assert_eq!(Build::AppStore.services()[0], "Termius (MAS)");
        let _ = fs::remove_dir_all(&home);
    }
}
