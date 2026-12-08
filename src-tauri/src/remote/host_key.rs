//! Host key problems of a terminal's system `ssh`: recognising them in ssh's output, finding the
//! known_hosts records involved, and trusting a new key for one reconnect.
//!
//! Trusting never edits known_hosts before the new key is proven. With OpenSSH 8.5 or newer the
//! reconnect runs ssh with `StrictHostKeyChecking=yes` and a one-off `KnownHostsCommand` (a tiny
//! `/bin/sh` script) that vouches for the server's key only when its fingerprint is the one the
//! user confirmed. ssh asks it during the key exchange, before any authentication, so a different
//! key fails the connection without a password or key ever being offered. Only once the key
//! matched are the old records removed (`ssh-keygen -R`, which keeps `known_hosts.old`) and the
//! new one written. Older OpenSSH lacks the command, so the reconnect uses
//! `StrictHostKeyChecking=accept-new` after removing the old records, and the key ssh writes is
//! checked straight away: a different one is removed again, the old records come back and the
//! terminal is closed.
//!
//! Nothing here depends on Tauri; the module also builds and is tested in a standalone crate.

use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";

/// What ssh's output says went wrong with the host key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detected {
    /// "REMOTE HOST IDENTIFICATION HAS CHANGED": a different key is on record.
    Changed { host: Option<String>, key_type: Option<String>, fingerprint: Option<String>, offending: Vec<(PathBuf, usize)> },
    /// No key on record and the question could not be answered (or was answered no).
    Unknown { host: Option<String>, key_type: Option<String>, fingerprint: Option<String> },
}

/// Removes terminal escape sequences and carriage returns.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&next) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            },
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn clean_fingerprint(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?.trim_end_matches('.');
    (token.starts_with("SHA256:") || token.starts_with("MD5:")).then(|| token.to_string()).filter(|token| token.len() > 7)
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = text.find(start)? + start.len();
    let rest = &text[from..];
    Some(&rest[..rest.find(end)?])
}

/// The line ssh ends with when it refused the host key.
const FAILED: &str = "Host key verification failed.";
/// How many lines before the failure belong to the same connection attempt.
const WINDOW: usize = 40;

/// Reads a host key failure from the end of an ssh terminal's output. Only a failure on the last
/// few lines counts, so an ssh run inside the remote shell earlier is never mistaken for it.
pub fn parse_output(output: &str) -> Option<Detected> {
    let text = strip_ansi(output);
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let tail: Vec<usize> = (0..lines.len()).rev().filter(|&index| !lines[index].trim().is_empty()).take(3).collect();
    let failed = tail.into_iter().find(|&index| lines[index].trim() == FAILED)?;
    let window = &lines[failed.saturating_sub(WINDOW)..failed];
    // Only the last attempt: start after an earlier failure inside the window.
    let start = window.iter().rposition(|line| line.trim() == FAILED).map_or(0, |index| index + 1);
    let window = &window[start..];
    let changed = window.iter().any(|line| line.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || line.ends_with("has changed and you have requested strict checking."));
    if changed {
        let mut host = None;
        let mut key_type = None;
        let mut fingerprint = None;
        let mut offending = Vec::new();
        for (index, line) in window.iter().enumerate() {
            if let Some(name) = between(line, "Host key for ", " has changed and you have requested strict checking") {
                host = Some(name.to_string());
            }
            if line.contains("key sent by the remote host is") {
                key_type = between(line, "The fingerprint for the ", " key sent").map(str::to_string);
                let after = &line[line.find("remote host is").map_or(line.len(), |at| at + "remote host is".len())..];
                fingerprint = clean_fingerprint(after)
                    .or_else(|| window.get(index + 1).and_then(|next| clean_fingerprint(next)));
            }
            if line.starts_with("Offending ") {
                if let Some((_, place)) = line.rsplit_once(" in ") {
                    if let Some((path, number)) = place.trim().rsplit_once(':') {
                        if let Ok(number) = number.trim().parse::<usize>() {
                            offending.push((PathBuf::from(path), number));
                        }
                    }
                }
            }
        }
        return Some(Detected::Changed { host, key_type, fingerprint, offending });
    }
    let mut host = None;
    let mut key_type = None;
    let mut fingerprint = None;
    for line in window {
        if let Some(name) = between(line, "The authenticity of host '", "' can't be established") {
            host = Some(name.split(" (").next().unwrap_or(name).to_string());
        }
        if let Some(at) = line.find(" key fingerprint is ") {
            key_type = line[..at].split_whitespace().last().map(str::to_string);
            fingerprint = clean_fingerprint(&line[at + " key fingerprint is ".len()..]);
        }
        if let (Some(kind), Some(name)) = (between(line, "No ", " host key is known for "), between(line, " host key is known for ", " and you have requested strict checking")) {
            key_type = Some(kind.trim().to_string());
            host = Some(name.to_string());
        }
    }
    Some(Detected::Unknown { host, key_type, fingerprint })
}

/// What `ssh -G` says about where a host's keys are looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub hostname: String,
    pub port: u16,
    pub alias: Option<String>,
    pub user_files: Vec<PathBuf>,
    pub global_files: Vec<PathBuf>,
    pub check_host_ip: bool,
    pub hash: bool,
    /// Reached through ProxyJump or ProxyCommand: ssh has no address of its own to check.
    pub proxied: bool,
}

fn expand(path: &str, home: Option<&str>) -> PathBuf {
    PathBuf::from(super::ssh_args::expand_home(path, home))
}

/// Parses `ssh -G` output.
pub fn parse_config(text: &str, home: Option<&str>) -> Resolved {
    let mut resolved = Resolved {
        hostname: String::new(), port: 22, alias: None,
        user_files: Vec::new(), global_files: Vec::new(), check_host_ip: false, hash: false, proxied: false,
    };
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once(' ') else { continue };
        let value = value.trim();
        match key.to_ascii_lowercase().as_str() {
            "hostname" => resolved.hostname = value.to_string(),
            "port" => resolved.port = value.parse().unwrap_or(22),
            "hostkeyalias" if !value.is_empty() && value != "none" => resolved.alias = Some(value.to_string()),
            "userknownhostsfile" => resolved.user_files = value.split_whitespace().filter(|path| *path != "none").map(|path| expand(path, home)).collect(),
            "globalknownhostsfile" => resolved.global_files = value.split_whitespace().filter(|path| *path != "none").map(|path| expand(path, home)).collect(),
            "checkhostip" => resolved.check_host_ip = matches!(value, "yes" | "true"),
            "hashknownhosts" => resolved.hash = matches!(value, "yes" | "true"),
            "proxyjump" | "proxycommand" if !value.is_empty() && value != "none" => resolved.proxied = true,
            _ => {}
        }
    }
    resolved
}

/// How known_hosts names a host: `host` on port 22, `[host]:port` otherwise (OpenSSH's put_host_port).
pub fn host_port(host: &str, port: u16) -> String {
    if port == 22 || port == 0 { host.to_string() } else { format!("[{host}]:{port}") }
}

impl Resolved {
    /// The name ssh looks the key up under: the HostKeyAlias as is, otherwise host and port.
    pub fn primary(&self) -> String {
        self.alias.clone().unwrap_or_else(|| host_port(&self.hostname, self.port))
    }

    /// Every name a record of this host may be under: the alias, the HostName (with the port
    /// when it is not 22), and with CheckHostIP the addresses `ips`.
    pub fn names(&self, ips: &[std::net::IpAddr]) -> Vec<String> {
        let mut names = Vec::new();
        let mut add = |name: String| {
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        };
        if let Some(alias) = &self.alias {
            add(alias.clone());
        }
        add(host_port(&self.hostname, self.port));
        if self.check_host_ip && !self.proxied {
            for ip in ips {
                add(host_port(&ip.to_string(), self.port));
            }
        }
        names
    }

    /// The file Bento may change: the first UserKnownHostsFile.
    pub fn user_file(&self) -> Option<&Path> {
        self.user_files.first().map(PathBuf::as_path)
    }

    /// Addresses the host name resolves to, for CheckHostIP records.
    pub fn addresses(&self) -> Vec<std::net::IpAddr> {
        if !self.check_host_ip || self.proxied {
            return Vec::new();
        }
        if let Ok(ip) = self.hostname.parse() {
            return vec![ip];
        }
        use std::net::ToSocketAddrs;
        let mut ips: Vec<std::net::IpAddr> = Vec::new();
        for address in (self.hostname.as_str(), self.port).to_socket_addrs().map(|found| found.collect::<Vec<_>>()).unwrap_or_default() {
            if !ips.contains(&address.ip()) {
                ips.push(address.ip());
            }
        }
        ips
    }
}

/// Runs `ssh -G <args>` (the terminal's own arguments) in the C locale.
pub fn resolve(ssh: &str, args: &[String], home: Option<&str>) -> Result<Resolved, String> {
    let output = Command::new(ssh).arg("-G").args(args).env("LC_ALL", "C").stdin(Stdio::null()).output()
        .map_err(|err| format!("无法运行 ssh -G：{err}"))?;
    if !output.status.success() {
        return Err(format!("ssh -G 失败：{}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    let resolved = parse_config(&String::from_utf8_lossy(&output.stdout), home);
    if resolved.hostname.is_empty() {
        return Err("ssh -G 没有给出主机名".into());
    }
    Ok(resolved)
}

/// Whether `ssh -V` output is OpenSSH 8.5 or newer (KnownHostsCommand).
pub fn supports_known_hosts_command(version: &str) -> bool {
    let Some(rest) = version.split("OpenSSH_").nth(1) else { return false };
    let mut parts = rest.split(|c: char| !c.is_ascii_digit());
    let major: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    (major, minor) >= (8, 5)
}

pub fn ssh_version(ssh: &str) -> String {
    Command::new(ssh).arg("-V").env("LC_ALL", "C").stdin(Stdio::null()).output()
        .map(|output| format!("{}{}", String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

/// One known_hosts record of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub file: PathBuf,
    pub line: usize,
    pub name: String,
    pub key_type: String,
    pub fingerprint: String,
}

/// Parses `ssh-keygen -F name -f file -l`: "# Host NAME found: line N" then "NAME TYPE FP".
pub fn parse_find(output: &str, file: &Path) -> Vec<Record> {
    let mut records = Vec::new();
    let mut line_number = None;
    for line in output.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("# Host ") {
            line_number = rest.rsplit_once("found: line ").and_then(|(_, number)| number.trim().parse::<usize>().ok());
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let (Some(number), [name, key_type, fingerprint, ..]) = (line_number.take(), parts.as_slice()) {
            if fingerprint.starts_with("SHA256:") || fingerprint.starts_with("MD5:") {
                records.push(Record { file: file.to_path_buf(), line: number, name: name.to_string(), key_type: key_type.to_string(), fingerprint: fingerprint.to_string() });
            }
        }
    }
    records
}

fn keygen(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new(SSH_KEYGEN).args(args).env("LC_ALL", "C").stdin(Stdio::null()).output()
        .map_err(|err| format!("无法运行 ssh-keygen：{err}"))
}

/// The records for `name` in `file` (hashed ones included). A missing file has none.
pub fn find(file: &Path, name: &str) -> Vec<Record> {
    if !file.is_file() {
        return Vec::new();
    }
    let Some(path) = file.to_str() else { return Vec::new() };
    keygen(&["-F", name, "-f", path, "-l"]).map(|output| parse_find(&String::from_utf8_lossy(&output.stdout), file)).unwrap_or_default()
}

/// The raw lines for `name` in `file`, as written (hashed or not).
pub fn find_raw(file: &Path, name: &str) -> Vec<String> {
    if !file.is_file() {
        return Vec::new();
    }
    let Some(path) = file.to_str() else { return Vec::new() };
    keygen(&["-F", name, "-f", path]).map(|output| {
        String::from_utf8_lossy(&output.stdout).lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#')).map(str::to_string).collect()
    }).unwrap_or_default()
}

/// Removes every record of `name` from `file` with `ssh-keygen -R` (which keeps `file.old`).
pub fn remove(file: &Path, name: &str) -> Result<(), String> {
    if find(file, name).is_empty() {
        return Ok(());
    }
    let path = file.to_str().ok_or("known_hosts 路径无效")?;
    let output = keygen(&["-R", name, "-f", path])?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("从 {} 删除 {name} 的旧记录失败：{}", file.display(), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// The fingerprint and type of one line of a known_hosts file.
pub fn record_at(file: &Path, line: usize) -> Option<Record> {
    let text = std::fs::read_to_string(file).ok()?;
    let entry = text.lines().nth(line.checked_sub(1)?)?.trim().to_string();
    if entry.is_empty() || entry.starts_with('#') {
        return None;
    }
    let mut child = Command::new(SSH_KEYGEN).args(["-l", "-f", "-"]).env("LC_ALL", "C")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    child.stdin.take()?.write_all(format!("{entry}\n").as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let parts: Vec<&str> = text.split_whitespace().collect();
    // "256 SHA256:… name (ED25519)"
    let fingerprint = parts.get(1)?.to_string();
    let key_type = parts.last()?.trim_matches(['(', ')']).to_string();
    let name = entry.split_whitespace().next().unwrap_or_default().to_string();
    Some(Record { file: file.to_path_buf(), line, name, key_type, fingerprint })
}

/// Appends lines to the user's known_hosts, creating ~/.ssh (0700) and the file (0600) if needed.
pub fn append(file: &Path, lines: &[String]) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(parent) = file.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|err| format!("创建 {} 失败：{err}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
    }
    let needs_newline = std::fs::read(file).map(|bytes| !bytes.is_empty() && !bytes.ends_with(b"\n")).unwrap_or(false);
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut handle = options.open(file).map_err(|err| format!("写入 {} 失败：{err}", file.display()))?;
    let mut text = if needs_newline { "\n".to_string() } else { String::new() };
    for line in lines {
        text.push_str(line.trim_end());
        text.push('\n');
    }
    handle.write_all(text.as_bytes()).map_err(|err| format!("写入 {} 失败：{err}", file.display()))
}

/// Hashes host names the way `HashKnownHosts yes` would, using a scratch file.
pub fn hash_lines(lines: &[String], scratch: &Path) -> Result<Vec<String>, String> {
    let file = scratch.join(format!("hash-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
    std::fs::write(&file, lines.join("\n") + "\n").map_err(|err| format!("写入临时文件失败：{err}"))?;
    let output = keygen(&["-H", "-f", file.to_str().unwrap_or_default()]);
    let hashed = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(file.with_file_name(format!("{}.old", file.file_name().unwrap_or_default().to_string_lossy())));
    match output {
        Ok(output) if output.status.success() => Ok(hashed.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')).map(str::to_string).collect()),
        Ok(output) => Err(format!("ssh-keygen -H 失败：{}", String::from_utf8_lossy(&output.stderr).trim())),
        Err(err) => Err(err),
    }
}

/// `ssh -v` names the key the server offered: "debug1: Server host key: ssh-ed25519 SHA256:…".
pub fn parse_probe(output: &str) -> Option<(String, String)> {
    output.lines().find_map(|line| {
        let rest = line.split("Server host key: ").nth(1)?;
        let mut parts = rest.split_whitespace();
        let algorithm = parts.next()?;
        let fingerprint = clean_fingerprint(parts.next()?)?;
        Some((display_type(algorithm), fingerprint))
    })
}

/// "ssh-ed25519" → "ED25519", the way ssh prints key types in its warnings.
pub fn display_type(algorithm: &str) -> String {
    let lower = algorithm.to_ascii_lowercase();
    let name = if lower.starts_with("sk-ssh-ed25519") { "ED25519-SK" }
        else if lower.starts_with("sk-ecdsa") { "ECDSA-SK" }
        else if lower.contains("ed25519") { "ED25519" }
        else if lower.contains("ecdsa") { "ECDSA" }
        else if lower.contains("rsa") { "RSA" }
        else if lower.contains("dss") { "DSA" }
        else { return algorithm.to_ascii_uppercase() };
    name.to_string()
}

/// The host key algorithms of a key type, so the reconnect negotiates the confirmed key.
pub fn algorithms(key_type: &str) -> Option<&'static str> {
    match key_type.to_ascii_uppercase().as_str() {
        "ED25519" => Some("ssh-ed25519,ssh-ed25519-cert-v01@openssh.com"),
        "ECDSA" => Some("ecdsa-sha2-nistp256,ecdsa-sha2-nistp384,ecdsa-sha2-nistp521,ecdsa-sha2-nistp256-cert-v01@openssh.com,ecdsa-sha2-nistp384-cert-v01@openssh.com,ecdsa-sha2-nistp521-cert-v01@openssh.com"),
        "RSA" => Some("rsa-sha2-512,rsa-sha2-256,ssh-rsa,rsa-sha2-512-cert-v01@openssh.com,rsa-sha2-256-cert-v01@openssh.com"),
        "ED25519-SK" => Some("sk-ssh-ed25519@openssh.com"),
        "ECDSA-SK" => Some("sk-ecdsa-sha2-nistp256@openssh.com"),
        _ => None,
    }
}

/// Asks the server for its key without trusting anything: no known_hosts, no prompts, and the
/// connection stops at the key check, before authentication. Works through ProxyJump.
pub fn probe(ssh: &str, args: &[String], known_hosts_command: bool) -> Option<(String, String)> {
    let mut command = Command::new(ssh);
    command.arg("-v").args(["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "UserKnownHostsFile=/dev/null",
        "-o", "GlobalKnownHostsFile=/dev/null", "-o", "UpdateHostKeys=no", "-o", "ConnectTimeout=10"]);
    if known_hosts_command {
        command.args(["-o", "KnownHostsCommand=none"]);
    }
    command.args(args).env("LC_ALL", "C").env_remove("SSH_ASKPASS").env_remove("SSH_ASKPASS_REQUIRE")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let mut stderr = child.stderr.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
        text
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    parse_probe(&reader.join().unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordView {
    pub file: String,
    pub line: usize,
    pub key_type: String,
    pub fingerprint: String,
    /// In the file Bento may change (the first UserKnownHostsFile).
    pub editable: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum IssueKind {
    Changed,
    Unknown,
    /// The reconnect after trusting met a different key than the one confirmed.
    Mismatch,
}

/// A host key problem shown above a terminal.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub kind: IssueKind,
    /// The name ssh used ("web.example.com", "[10.0.0.5]:2222").
    pub host: String,
    pub key_type: Option<String>,
    pub fingerprint: Option<String>,
    /// For a mismatch: the fingerprint the user confirmed.
    pub expected: Option<String>,
    /// Records with a different key (the ones a trust replaces).
    pub records: Vec<RecordView>,
    pub user_file: String,
    pub can_trust: bool,
    /// Why trusting is not offered, or what else to know.
    pub note: Option<String>,
}

/// `~/…` for paths under home.
pub fn tilde(path: &Path, home: Option<&str>) -> String {
    if let Some(home) = home.filter(|home| !home.is_empty()) {
        if let Ok(rest) = path.strip_prefix(home) {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

/// Whether the name in ssh's message is this host (an ssh run inside the remote shell is not).
pub fn names_match(reported: Option<&str>, names: &[String]) -> bool {
    match reported {
        None => true,
        Some(reported) => names.iter().any(|name| name.eq_ignore_ascii_case(reported)),
    }
}

/// The records of `names` in all known_hosts files, the user's first file marked editable.
pub fn collect_records(resolved: &Resolved, names: &[String], home: Option<&str>) -> Vec<(Record, bool)> {
    let editable = resolved.user_file().map(Path::to_path_buf);
    let mut found: Vec<(Record, bool)> = Vec::new();
    for file in resolved.user_files.iter().chain(&resolved.global_files) {
        for name in names {
            for record in find(file, name) {
                if !found.iter().any(|(other, _)| other.file == record.file && other.line == record.line) {
                    let is_editable = editable.as_deref() == Some(file.as_path());
                    found.push((record, is_editable));
                }
            }
        }
    }
    let _ = home;
    found
}

/// Builds the banner for what ssh reported. `probe` asks the server for its key when ssh's
/// output did not show it. None when the failure is not about this host.
pub fn inspect(detected: &Detected, resolved: &Resolved, ips: &[std::net::IpAddr], home: Option<&str>,
    probe: impl FnOnce() -> Option<(String, String)>) -> Option<Issue> {
    let names = resolved.names(ips);
    let (kind, host, key_type, fingerprint, offending) = match detected {
        Detected::Changed { host, key_type, fingerprint, offending } => (IssueKind::Changed, host, key_type, fingerprint, offending.clone()),
        Detected::Unknown { host, key_type, fingerprint } => (IssueKind::Unknown, host, key_type, fingerprint, Vec::new()),
    };
    if !names_match(host.as_deref(), &names) {
        return None;
    }
    let (mut key_type, mut fingerprint) = (key_type.clone(), fingerprint.clone());
    if fingerprint.is_none() {
        if let Some((probed_type, probed)) = probe() {
            key_type = Some(probed_type);
            fingerprint = Some(probed);
        }
    }
    let mut records = collect_records(resolved, &names, home);
    // Offending lines ssh named that the names above did not find (a CheckHostIP record, say).
    for (file, line) in offending {
        if !records.iter().any(|(record, _)| record.file == file && record.line == line) {
            if let Some(record) = record_at(&file, line) {
                let editable = resolved.user_file() == Some(file.as_path());
                records.push((record, editable));
            }
        }
    }
    records.retain(|(record, _)| Some(&record.fingerprint) != fingerprint.as_ref());
    let same_type = |record: &Record| key_type.as_deref().is_none_or(|kind| record.key_type.eq_ignore_ascii_case(kind));
    let blocking: Vec<&Record> = records.iter().filter(|(record, editable)| !editable && same_type(record)).map(|(record, _)| record).collect();
    let user_file = resolved.user_file().map(|file| tilde(file, home)).unwrap_or_default();
    let note = if fingerprint.is_none() {
        Some("没能读到服务器的指纹（可能需要先通过跳板机认证），请在服务器上核对后用 ssh-keygen -R 手动处理".to_string())
    } else if user_file.is_empty() {
        Some("ssh 配置没有可写的 UserKnownHostsFile，Bento 无法记录指纹".to_string())
    } else if let Some(record) = blocking.first() {
        Some(format!("旧记录在 {} 第 {} 行，Bento 只修改 {user_file}，不会改动这个文件。请自行删除该行（系统文件需要管理员权限）后再重新连接", tilde(&record.file, home), record.line))
    } else {
        None
    };
    let can_trust = note.is_none();
    let records = records.into_iter().map(|(record, editable)| RecordView {
        file: tilde(&record.file, home), line: record.line, key_type: record.key_type, fingerprint: record.fingerprint, editable,
    }).collect();
    Some(Issue {
        kind,
        host: host.clone().unwrap_or_else(|| resolved.primary()),
        key_type,
        fingerprint,
        expected: None,
        records,
        user_file,
        can_trust,
        note,
    })
}

/// How the reconnect proves the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// OpenSSH 8.5+: a KnownHostsCommand writes what it saw to `result`.
    Command { result: PathBuf },
    /// Older OpenSSH: accept-new after removing `removed` (restored if the key is wrong).
    AcceptNew { removed: Vec<String> },
}

/// One pending "trust the new key and reconnect".
#[derive(Debug, Clone)]
pub struct Trust {
    pub fingerprint: String,
    pub key_type: Option<String>,
    pub user_file: PathBuf,
    /// Names whose old records go once the key is proven.
    pub names: Vec<String>,
    pub primary: String,
    pub hash: bool,
    pub mode: Mode,
    pub scratch: PathBuf,
    pub created: Instant,
}

pub const ENV_FINGERPRINT: &str = "BENTO_TRUST_FINGERPRINT";
pub const ENV_RESULT: &str = "BENTO_TRUST_RESULT";

/// The KnownHostsCommand script. ssh runs it with `%f %H %t %K` (fingerprint, known_hosts name,
/// key type, base64 key); it vouches for the key only when the fingerprint is the confirmed one
/// and notes what it saw for Bento. ssh percent-expands the whole value, so it holds no `%`.
const SCRIPT: &str = r#"[ "$1" = NONE ] && exit 0; if [ "$1" = "$BENTO_TRUST_FINGERPRINT" ]; then echo "$2 $3 $4"; echo "ok $2 $3 $4" >> "$BENTO_TRUST_RESULT"; else echo "mismatch $2 $3 $1" >> "$BENTO_TRUST_RESULT"; fi"#;

impl Trust {
    /// Options for the reconnect, inserted before ssh's `--`.
    pub fn ssh_options(&self) -> Vec<String> {
        let mut options = vec!["-o".to_string(), "UpdateHostKeys=no".to_string()];
        if let Some(list) = self.key_type.as_deref().and_then(algorithms) {
            options.extend(["-o".to_string(), format!("HostKeyAlgorithms={list}")]);
        }
        match &self.mode {
            Mode::Command { .. } => {
                options.extend(["-o".to_string(), "StrictHostKeyChecking=yes".to_string()]);
                options.extend(["-o".to_string(), format!("KnownHostsCommand=/bin/sh -c '{SCRIPT}' bento-trust %f %H %t %K")]);
            }
            Mode::AcceptNew { .. } => options.extend(["-o".to_string(), "StrictHostKeyChecking=accept-new".to_string()]),
        }
        options
    }

    pub fn environment(&self) -> Vec<(String, String)> {
        match &self.mode {
            Mode::Command { result } => vec![
                (ENV_FINGERPRINT.to_string(), self.fingerprint.clone()),
                (ENV_RESULT.to_string(), result.to_string_lossy().into_owned()),
            ],
            Mode::AcceptNew { .. } => Vec::new(),
        }
    }

    /// With accept-new the key is checked only after ssh wrote it, so saved passwords are not
    /// handed out on this reconnect (ssh asks on the terminal instead).
    pub fn allows_askpass(&self) -> bool {
        matches!(self.mode, Mode::Command { .. })
    }
}

/// A private directory (0700) for result files and scratch copies.
pub fn private_dir(base: &Path) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        if !base.exists() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(base).map_err(|err| format!("创建 {} 失败：{err}", base.display()))?;
        }
        let meta = std::fs::symlink_metadata(base).map_err(|err| format!("读取 {} 失败：{err}", base.display()))?;
        // SAFETY: getuid has no preconditions.
        if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
            return Err(format!("{} 不是当前用户的目录", base.display()));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700)).map_err(|err| format!("设置 {} 权限失败：{err}", base.display()))?;
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(base).map_err(|err| format!("创建 {} 失败：{err}", base.display()))?;
    Ok(base.to_path_buf())
}

fn random_name() -> String {
    let mut bytes = [0u8; 12];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut file, &mut bytes);
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{}-{nanos}", bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

/// Prepares a trust for the confirmed `fingerprint`. With old OpenSSH this already removes the
/// old records (they come back if the reconnect does not prove the key).
pub fn prepare(fingerprint: &str, key_type: Option<&str>, resolved: &Resolved, ips: &[std::net::IpAddr],
    known_hosts_command: bool, scratch: &Path) -> Result<Trust, String> {
    let fingerprint = clean_fingerprint(fingerprint).ok_or("指纹格式不正确")?;
    let user_file = resolved.user_file().ok_or("ssh 配置没有可写的 UserKnownHostsFile")?.to_path_buf();
    let scratch = private_dir(scratch)?;
    let names = resolved.names(ips);
    let mode = if known_hosts_command {
        let result = scratch.join(format!("{}.result", random_name()));
        let _ = std::fs::remove_file(&result);
        Mode::Command { result }
    } else {
        let mut removed = Vec::new();
        for name in &names {
            removed.extend(find_raw(&user_file, name));
        }
        for name in &names {
            remove(&user_file, name)?;
        }
        Mode::AcceptNew { removed }
    };
    Ok(Trust {
        fingerprint,
        key_type: key_type.map(str::to_string),
        user_file,
        primary: resolved.primary(),
        names,
        hash: resolved.hash,
        mode,
        scratch,
        created: Instant::now(),
    })
}

/// How a trusted reconnect ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The confirmed key is now in known_hosts.
    Trusted,
    /// The server showed a different key; nothing was trusted.
    Mismatch { expected: String, actual: String, key_type: Option<String> },
    /// The connection ended before the key was checked; known_hosts is as it was.
    Unfinished,
    Failed(String),
}

/// What the KnownHostsCommand noted: `ok NAME TYPE KEY` / `mismatch NAME TYPE FP` lines.
pub fn read_result(text: &str) -> (Vec<String>, Option<(String, String)>) {
    let mut accepted = Vec::new();
    let mut mismatch = None;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["ok", name, key_type, key] => {
                let entry = format!("{name} {key_type} {key}");
                if !accepted.contains(&entry) {
                    accepted.push(entry);
                }
            }
            ["mismatch", _, key_type, fingerprint] if mismatch.is_none() => mismatch = Some((display_type(key_type), fingerprint.to_string())),
            _ => {}
        }
    }
    (accepted, mismatch)
}

/// The key ssh proved: the old records go (`ssh-keygen -R`, backup in .old), the new lines are
/// written (hashed when HashKnownHosts is on) and read back to check the fingerprint.
pub fn commit(trust: &Trust, lines: &[String]) -> Outcome {
    for name in &trust.names {
        if let Err(err) = remove(&trust.user_file, name) {
            return Outcome::Failed(err);
        }
    }
    let written = if trust.hash { hash_lines(lines, &trust.scratch) } else { Ok(lines.to_vec()) };
    let written = match written {
        Ok(written) => written,
        Err(err) => return Outcome::Failed(err),
    };
    if let Err(err) = append(&trust.user_file, &written) {
        return Outcome::Failed(err);
    }
    let names: Vec<&str> = lines.iter().filter_map(|line| line.split_whitespace().next()).collect();
    let records: Vec<Record> = names.iter().flat_map(|name| find(&trust.user_file, name)).collect();
    if records.iter().any(|record| record.fingerprint == trust.fingerprint) && records.iter().all(|record| record.fingerprint == trust.fingerprint) {
        Outcome::Trusted
    } else {
        for name in names {
            let _ = remove(&trust.user_file, name);
        }
        Outcome::Failed("写入 known_hosts 后核对指纹不一致，已撤销".into())
    }
}

/// With accept-new: checks what ssh wrote for the host. None while nothing is written yet.
pub fn check_written(trust: &Trust) -> Option<Outcome> {
    let records = find(&trust.user_file, &trust.primary);
    if records.is_empty() {
        return None;
    }
    if records.iter().all(|record| record.fingerprint == trust.fingerprint) {
        return Some(Outcome::Trusted);
    }
    let actual = records.iter().find(|record| record.fingerprint != trust.fingerprint).map(|record| (record.key_type.clone(), record.fingerprint.clone()));
    let _ = remove(&trust.user_file, &trust.primary);
    restore(trust);
    let (key_type, actual) = actual.unwrap_or_default();
    Some(Outcome::Mismatch { expected: trust.fingerprint.clone(), actual, key_type: Some(key_type) })
}

/// Puts back the records an accept-new trust removed.
pub fn restore(trust: &Trust) {
    if let Mode::AcceptNew { removed } = &trust.mode {
        let missing: Vec<String> = match std::fs::read_to_string(&trust.user_file) {
            Ok(text) => removed.iter().filter(|line| !text.lines().any(|existing| existing.trim() == line.trim())).cloned().collect(),
            Err(_) => removed.clone(),
        };
        let _ = append(&trust.user_file, &missing);
    }
}

/// Follows the reconnect until the key is settled or the program ends. `alive` says whether ssh
/// still runs; `kill` ends it (used when the key turned out wrong).
pub fn watch(trust: &Trust, alive: impl Fn() -> bool, kill: impl Fn()) -> Outcome {
    let interval = Duration::from_millis(50);
    loop {
        let running = alive();
        let outcome = match &trust.mode {
            Mode::Command { result } => {
                let text = std::fs::read_to_string(result).unwrap_or_default();
                let (accepted, mismatch) = read_result(&text);
                if !accepted.is_empty() {
                    Some(commit(trust, &accepted))
                } else if let Some((key_type, actual)) = mismatch {
                    Some(Outcome::Mismatch { expected: trust.fingerprint.clone(), actual, key_type: Some(key_type) })
                } else {
                    None
                }
            }
            Mode::AcceptNew { .. } => check_written(trust),
        };
        if let Some(outcome) = outcome {
            if let Mode::Command { result } = &trust.mode {
                let _ = std::fs::remove_file(result);
            }
            if matches!(outcome, Outcome::Mismatch { .. } | Outcome::Failed(_)) && running {
                kill();
            }
            return outcome;
        }
        if !running {
            if let Mode::Command { result } = &trust.mode {
                let _ = std::fs::remove_file(result);
            }
            restore(trust);
            return Outcome::Unfinished;
        }
        std::thread::sleep(interval);
    }
}

/// The banner for a reconnect that met a different key.
pub fn mismatch_issue(host: &str, expected: &str, actual: &str, key_type: Option<String>, user_file: &str) -> Issue {
    Issue {
        kind: IssueKind::Mismatch,
        host: host.to_string(),
        key_type,
        fingerprint: Some(actual.to_string()),
        expected: Some(expected.to_string()),
        records: Vec::new(),
        user_file: user_file.to_string(),
        can_trust: false,
        note: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGED: &str = "\x1b[0m@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\r
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\r
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\r
Someone could be eavesdropping on you right now (man-in-the-middle attack)!\r
It is also possible that a host key has just been changed.\r
The fingerprint for the ED25519 key sent by the remote host is\r
SHA256:RoYDG7iAbFlNuUqDR1msxrzIYyMPJEjQT3GHfMAJzaA.\r
Please contact your system administrator.\r
Add correct host key in /Users/me/.ssh/known_hosts to get rid of this message.\r
Offending ED25519 key in /Users/me/.ssh/known_hosts:12\r
  remove with:\r
  ssh-keygen -f \"/Users/me/.ssh/known_hosts\" -R \"[10.0.0.5]:2222\"\r
Host key for [10.0.0.5]:2222 has changed and you have requested strict checking.\r
Host key verification failed.\r
";

    #[test]
    fn changed_key_output() {
        let detected = parse_output(CHANGED).unwrap();
        assert_eq!(detected, Detected::Changed {
            host: Some("[10.0.0.5]:2222".into()),
            key_type: Some("ED25519".into()),
            fingerprint: Some("SHA256:RoYDG7iAbFlNuUqDR1msxrzIYyMPJEjQT3GHfMAJzaA".into()),
            offending: vec![(PathBuf::from("/Users/me/.ssh/known_hosts"), 12)],
        });
    }

    #[test]
    fn other_algorithms_and_ip_records() {
        let text = "WARNING: POSSIBLE DNS SPOOFING DETECTED!\nThe RSA host key for web.example.com has changed,\n\
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
The fingerprint for the RSA key sent by the remote host is\nSHA256:abcDEF+/123=.\n\
Offending RSA key in /Users/me/.ssh/known_hosts:3\nOffending key for IP in /Users/me/.ssh/known_hosts:4\n\
Host key for web.example.com has changed and you have requested strict checking.\nHost key verification failed.\n";
        let Some(Detected::Changed { host, key_type, fingerprint, offending }) = parse_output(text) else { panic!() };
        assert_eq!(host.as_deref(), Some("web.example.com"));
        assert_eq!(key_type.as_deref(), Some("RSA"));
        assert_eq!(fingerprint.as_deref(), Some("SHA256:abcDEF+/123="));
        assert_eq!(offending.len(), 2);
        let ecdsa = CHANGED.replace("ED25519", "ECDSA");
        assert!(matches!(parse_output(&ecdsa), Some(Detected::Changed { key_type: Some(ref kind), .. }) if kind == "ECDSA"));
    }

    #[test]
    fn unknown_host_outputs() {
        // The question our askpass helper printed and refused.
        let refused = "The authenticity of host '[127.0.0.1]:2222 ([127.0.0.1]:2222)' can't be established.\r\n\
ED25519 key fingerprint is SHA256:RoYDG7iAbFlNuUqDR1msxrzIYyMPJEjQT3GHfMAJzaA.\r\nThis key is not known by any other names\r\n\
Are you sure you want to continue connecting (yes/no/[fingerprint])? \r\nHost key verification failed.\r\n";
        assert_eq!(parse_output(refused), Some(Detected::Unknown {
            host: Some("[127.0.0.1]:2222".into()), key_type: Some("ED25519".into()),
            fingerprint: Some("SHA256:RoYDG7iAbFlNuUqDR1msxrzIYyMPJEjQT3GHfMAJzaA".into()),
        }));
        let strict = "No ECDSA host key is known for db.example.com and you have requested strict checking.\nHost key verification failed.\n";
        assert_eq!(parse_output(strict), Some(Detected::Unknown { host: Some("db.example.com".into()), key_type: Some("ECDSA".into()), fingerprint: None }));
        assert_eq!(parse_output("Host key verification failed.\n"), Some(Detected::Unknown { host: None, key_type: None, fingerprint: None }));
    }

    #[test]
    fn only_a_failure_at_the_end_counts() {
        let nested = format!("{CHANGED}user@remote:~$ exit\r\nlogout\r\nConnection to 10.0.0.5 closed.\r\n");
        assert_eq!(parse_output(&nested), None);
        assert_eq!(parse_output("Permission denied (publickey).\r\n"), None);
        // An earlier failure in the same output does not leak into the last attempt.
        let twice = format!("{CHANGED}No ED25519 host key is known for x and you have requested strict checking.\nHost key verification failed.\n");
        assert!(matches!(parse_output(&twice), Some(Detected::Unknown { host: Some(ref host), .. }) if host == "x"));
    }

    #[test]
    fn ssh_config_and_names() {
        let text = "user ubuntu\nhostname web.example.com\nport 2222\ncheckhostip yes\nhashknownhosts yes\nhostkeyalias myalias\n\
globalknownhostsfile /etc/ssh/ssh_known_hosts /etc/ssh/ssh_known_hosts2\nuserknownhostsfile ~/.ssh/known_hosts ~/.ssh/known_hosts2\n";
        let resolved = parse_config(text, Some("/Users/me"));
        assert_eq!(resolved.user_file(), Some(Path::new("/Users/me/.ssh/known_hosts")));
        assert_eq!(resolved.global_files.len(), 2);
        assert!(resolved.hash && resolved.check_host_ip && !resolved.proxied);
        assert_eq!(resolved.primary(), "myalias", "HostKeyAlias is used without the port");
        let ip: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(resolved.names(&[ip]), ["myalias", "[web.example.com]:2222", "[203.0.113.7]:2222"]);
        let plain = parse_config("hostname 10.0.0.5\nport 22\ncheckhostip no\nuserknownhostsfile /k\nproxyjump jump\n", None);
        assert_eq!(plain.primary(), "10.0.0.5");
        assert!(plain.proxied);
        assert_eq!(plain.names(&[ip]), ["10.0.0.5"], "no IP records without CheckHostIP");
        assert_eq!(host_port("::1", 2200), "[::1]:2200");
        assert!(names_match(Some("MyAlias"), &resolved.names(&[])));
        assert!(!names_match(Some("other.example.com"), &resolved.names(&[])));
    }

    #[test]
    fn keygen_find_output() {
        let output = "# Host [127.0.0.1]:2222 found: line 1 \n[127.0.0.1]:2222 ED25519 SHA256:etCEeK0aQ0ZQ5uPiyfe0tTu0al+m5SpE4qZrjmdbHYQ\n\
# Host [127.0.0.1]:2222 found: line 7 \n[127.0.0.1]:2222 RSA SHA256:abc\n";
        let records = parse_find(output, Path::new("/k"));
        assert_eq!(records.len(), 2);
        assert_eq!((records[0].line, records[0].key_type.as_str()), (1, "ED25519"));
        assert_eq!(records[1].line, 7);
    }

    #[test]
    fn versions_probe_and_types() {
        assert!(supports_known_hosts_command("OpenSSH_9.8p1, LibreSSL 3.3.6"));
        assert!(supports_known_hosts_command("OpenSSH_8.9p1 Ubuntu-3ubuntu0.18, OpenSSL 3.0.2"));
        assert!(!supports_known_hosts_command("OpenSSH_8.1p1, LibreSSL 2.7.3"));
        assert!(!supports_known_hosts_command("garbage"));
        assert_eq!(parse_probe("debug1: kex: host key algorithm: ssh-ed25519\ndebug1: Server host key: ssh-ed25519 SHA256:Ro.\n"),
            Some(("ED25519".into(), "SHA256:Ro".into())));
        assert_eq!(display_type("ecdsa-sha2-nistp256"), "ECDSA");
        assert_eq!(display_type("rsa-sha2-512"), "RSA");
        assert!(algorithms("ed25519").unwrap().starts_with("ssh-ed25519"));
    }

    #[test]
    fn result_lines() {
        let (accepted, mismatch) = read_result("ok [h]:2222 ssh-ed25519 AAAA\nok [h]:2222 ssh-ed25519 AAAA\nmismatch h ssh-rsa SHA256:x\n");
        assert_eq!(accepted, ["[h]:2222 ssh-ed25519 AAAA"]);
        assert_eq!(mismatch, Some(("RSA".into(), "SHA256:x".into())));
    }

    #[test]
    fn the_script_has_no_percent_signs() {
        assert!(!SCRIPT.contains('%'), "ssh percent-expands KnownHostsCommand");
        let trust = Trust {
            fingerprint: "SHA256:x".into(), key_type: Some("ED25519".into()), user_file: "/k".into(), names: vec![], primary: "h".into(),
            hash: false, mode: Mode::Command { result: "/tmp/r".into() }, scratch: "/tmp".into(), created: Instant::now(),
        };
        let options = trust.ssh_options();
        assert!(options.contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(options.iter().any(|option| option.starts_with("KnownHostsCommand=/bin/sh -c '") && option.ends_with("%f %H %t %K")));
        assert!(options.iter().any(|option| option.starts_with("HostKeyAlgorithms=ssh-ed25519")));
        assert_eq!(trust.environment()[0], (ENV_FINGERPRINT.to_string(), "SHA256:x".to_string()));
    }

    fn keygen_available() -> bool {
        Path::new(SSH_KEYGEN).exists()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bento-host-key-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const KEY_A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFUX78VIyrwCSiqvqmbWlraimQBYMCSQHr8ShA5mIztA";
    const FP_A: &str = "SHA256:jDUfodfaVeQCg2elbW1Rl0Dp6kwF35V5LXRmCGJPyFg";
    const KEY_B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHM3CIpc3X3wVUY8EJeFXDrYbvgCwwhxardbrn6rgvJD";

    fn resolved(dir: &Path, port: u16, alias: Option<&str>, hash: bool) -> Resolved {
        Resolved {
            hostname: "web.example.com".into(), port, alias: alias.map(str::to_string),
            user_files: vec![dir.join("known_hosts")], global_files: vec![dir.join("global")],
            check_host_ip: false, hash, proxied: false,
        }
    }

    #[test]
    fn records_across_files_default_port_alias_and_hashed() {
        if !keygen_available() { return; }
        let dir = temp("records");
        std::fs::write(dir.join("known_hosts"), format!("other {KEY_B}\nweb.example.com {KEY_B}\n[web.example.com]:2222 {KEY_B}\nmyalias {KEY_B}\n")).unwrap();
        std::fs::write(dir.join("global"), format!("web.example.com {KEY_B}\n")).unwrap();
        // Default port: the plain name, in both files; the global one is not editable.
        let default = resolved(&dir, 22, None, false);
        let found = collect_records(&default, &default.names(&[]), None);
        assert_eq!(found.iter().map(|(record, editable)| (record.line, *editable)).collect::<Vec<_>>(), [(2, true), (1, false)]);
        // Other port: only [host]:port.
        let other = resolved(&dir, 2222, None, false);
        assert_eq!(collect_records(&other, &other.names(&[]), None).iter().map(|(record, _)| record.line).collect::<Vec<_>>(), [3]);
        // HostKeyAlias plus HostName.
        let alias = resolved(&dir, 2222, Some("myalias"), false);
        let lines: Vec<usize> = collect_records(&alias, &alias.names(&[]), None).iter().map(|(record, _)| record.line).collect();
        assert_eq!(lines, [4, 3]);
        // Hashed entries are found too.
        let hashed = dir.join("known_hosts");
        Command::new(SSH_KEYGEN).args(["-H", "-f", hashed.to_str().unwrap()]).output().unwrap();
        assert!(!std::fs::read_to_string(&hashed).unwrap().contains("web.example.com"));
        assert_eq!(find(&hashed, "[web.example.com]:2222").len(), 1);
        // An issue for the changed key names the editable old record; the global one blocks trusting.
        let detected = Detected::Changed { host: Some("web.example.com".into()), key_type: Some("ED25519".into()), fingerprint: Some(FP_A.into()), offending: vec![] };
        let issue = inspect(&detected, &default, &[], None, || None).unwrap();
        assert_eq!(issue.records.len(), 2);
        assert!(!issue.can_trust && issue.note.as_deref().unwrap().contains("global"));
        std::fs::write(dir.join("global"), "").unwrap();
        let issue = inspect(&detected, &default, &[], None, || None).unwrap();
        assert!(issue.can_trust, "{:?}", issue.note);
        assert!(issue.records.iter().all(|record| record.fingerprint != FP_A && record.key_type == "ED25519"));
        // A failure about another host is not this host's problem.
        let elsewhere = Detected::Unknown { host: Some("db.example.com".into()), key_type: None, fingerprint: None };
        assert!(inspect(&elsewhere, &default, &[], None, || None).is_none());
        // A missing fingerprint is asked from the server.
        let unknown = Detected::Unknown { host: None, key_type: None, fingerprint: None };
        let issue = inspect(&unknown, &default, &[], None, || Some(("ED25519".into(), FP_A.into()))).unwrap();
        assert_eq!(issue.fingerprint.as_deref(), Some(FP_A));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_replaces_old_records_and_checks_the_fingerprint() {
        if !keygen_available() { return; }
        let dir = temp("commit");
        let file = dir.join("known_hosts");
        std::fs::write(&file, format!("keep {KEY_B}\n[web.example.com]:2222 {KEY_B}")).unwrap();
        let resolved = resolved(&dir, 2222, None, true);
        let trust = prepare(FP_A, Some("ED25519"), &resolved, &[], true, &dir.join("scratch")).unwrap();
        // Nothing changes before the key is proven.
        assert_eq!(find(&file, "[web.example.com]:2222").len(), 1);
        let outcome = commit(&trust, &[format!("[web.example.com]:2222 {KEY_A}")]);
        assert_eq!(outcome, Outcome::Trusted);
        let records = find(&file, "[web.example.com]:2222");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].fingerprint, FP_A);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("keep "), "other hosts stay");
        assert!(!text.contains("[web.example.com]"), "HashKnownHosts: the new line is hashed");
        assert!(dir.join("known_hosts.old").exists(), "ssh-keygen -R keeps a backup");
        // A line whose key is not the confirmed one is written, found wrong and removed again.
        let wrong = commit(&trust, &[format!("[web.example.com]:2222 {KEY_B}")]);
        assert!(matches!(wrong, Outcome::Failed(_)));
        assert!(find(&file, "[web.example.com]:2222").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accept_new_mismatch_rolls_back() {
        if !keygen_available() { return; }
        let dir = temp("legacy");
        let file = dir.join("known_hosts");
        std::fs::write(&file, format!("web.example.com {KEY_B}\n")).unwrap();
        let resolved = resolved(&dir, 22, None, false);
        let trust = prepare(FP_A, Some("ED25519"), &resolved, &[], false, &dir.join("scratch")).unwrap();
        assert!(find(&file, "web.example.com").is_empty(), "accept-new needs the old record gone first");
        assert!(!trust.allows_askpass());
        // ssh wrote a key that is not the confirmed one: removed, old record back, terminal killed.
        append(&file, &[format!("web.example.com {KEY_B}")]).unwrap();
        let killed = std::cell::Cell::new(false);
        let outcome = watch(&trust, || true, || killed.set(true));
        assert!(matches!(outcome, Outcome::Mismatch { ref expected, .. } if expected == FP_A), "{outcome:?}");
        assert!(killed.get());
        let records = find(&file, "web.example.com");
        assert_eq!(records.len(), 1, "the old record is back exactly once");
        // The confirmed key written: trusted.
        let trust = prepare(FP_A, Some("ED25519"), &resolved, &[], false, &dir.join("scratch")).unwrap();
        append(&file, &[format!("web.example.com {KEY_A}")]).unwrap();
        assert_eq!(watch(&trust, || true, || {}), Outcome::Trusted);
        // Ended before anything was written: the removed records come back.
        let trust = prepare(FP_A, Some("ED25519"), &resolved, &[], false, &dir.join("scratch")).unwrap();
        assert!(find(&file, "web.example.com").is_empty());
        assert_eq!(watch(&trust, || false, || {}), Outcome::Unfinished);
        assert_eq!(find(&file, "web.example.com")[0].fingerprint, FP_A);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_mode_mismatch_changes_nothing() {
        if !keygen_available() { return; }
        let dir = temp("command");
        let file = dir.join("known_hosts");
        std::fs::write(&file, format!("web.example.com {KEY_B}\n")).unwrap();
        let resolved = resolved(&dir, 22, None, false);
        let trust = prepare(FP_A, None, &resolved, &[], true, &dir.join("scratch")).unwrap();
        let Mode::Command { result } = &trust.mode else { panic!() };
        std::fs::write(result, "mismatch web.example.com ssh-ed25519 SHA256:other\n").unwrap();
        let outcome = watch(&trust, || false, || {});
        assert_eq!(outcome, Outcome::Mismatch { expected: FP_A.into(), actual: "SHA256:other".into(), key_type: Some("ED25519".into()) });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("web.example.com {KEY_B}\n"));
        assert!(!result.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
