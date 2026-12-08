//! Lets the system `ssh` in a Bento terminal use a password saved in the keychain.
//!
//! When a host has a saved password (or key passphrase), its terminal starts ssh with
//! `SSH_ASKPASS` pointing at Bento's own executable and `SSH_ASKPASS_REQUIRE=force`. ssh then
//! runs `Bento <prompt>` for every question it would have asked on the terminal; `main` sees
//! the marker variable and calls [`run`] before anything else starts.
//!
//! The helper answers the host's own password prompt (or its key's passphrase prompt) once
//! from the keychain. Everything else, and a second attempt after a wrong saved password, is
//! asked on the terminal itself (/dev/tty), so host-key confirmations and retries behave as
//! they did without the helper.

use std::path::{Path, PathBuf};

pub const ENV_HOST: &str = "BENTO_ASKPASS_HOST";
pub const ENV_ADDRESS: &str = "BENTO_ASKPASS_ADDRESS";
pub const ENV_KEY: &str = "BENTO_ASKPASS_KEY";

#[derive(Debug, PartialEq, Eq)]
pub enum Question {
    /// The host's password prompt: answer from the keychain the first time.
    Password,
    /// The passphrase prompt of the host's own key file.
    Passphrase,
    /// ssh only wants a yes/no (`SSH_ASKPASS_PROMPT=confirm`).
    Confirm,
    /// A notice to show, no answer expected (`SSH_ASKPASS_PROMPT=none`).
    Notice,
    /// Anything else: ask on the terminal, echoing what is typed when it is not a secret.
    Ask { echo: bool },
}

/// Decides what kind of question ssh is asking.
pub fn classify(prompt: &str, mode: Option<&str>, address: &str, key: Option<&str>) -> Question {
    match mode {
        Some("none") => return Question::Notice,
        Some("confirm") => return Question::Confirm,
        _ => {}
    }
    let lower = prompt.to_lowercase();
    if lower.contains("passphrase") {
        if let Some(key) = key.filter(|key| !key.is_empty()) {
            if prompt.contains(key) {
                return Question::Passphrase;
            }
        }
        return Question::Ask { echo: false };
    }
    let trimmed = lower.trim_end();
    if trimmed.ends_with("password:") {
        // "user@host's password:" / "(user@host) Password:" name the host; a bare
        // "Password:" from keyboard-interactive does not. A prompt naming another host (a
        // jump host reached with ProxyJump) never gets this host's password.
        let names_this_host = !address.is_empty() && prompt.contains(&format!("@{address}"));
        if names_this_host || !prompt.contains('@') {
            return Question::Password;
        }
        return Question::Ask { echo: false };
    }
    let echo = lower.contains("yes/no") || lower.contains("(yes") || lower.contains("fingerprint])");
    Question::Ask { echo }
}

/// The environment that makes a terminal's ssh use the helper, when the host has a saved
/// secret. `key` is the expanded key path for key authentication.
pub fn environment(host_id: &str, address: &str, key: Option<&str>, has_secret: bool) -> Vec<(String, String)> {
    if !has_secret {
        return Vec::new();
    }
    let Ok(exe) = std::env::current_exe() else { return Vec::new() };
    let mut env = vec![
        ("SSH_ASKPASS".to_string(), exe.to_string_lossy().into_owned()),
        ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
        (ENV_HOST.to_string(), host_id.to_string()),
        (ENV_ADDRESS.to_string(), address.to_string()),
    ];
    if let Some(key) = key {
        env.push((ENV_KEY.to_string(), key.to_string()));
    }
    env
}

/// Marks that the saved secret was handed to this ssh process once; true the first time.
fn first_use(kind: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        // SAFETY: getuid/getppid have no preconditions.
        let (uid, ppid) = unsafe { (libc::getuid(), libc::getppid()) };
        let dir: PathBuf = std::env::temp_dir().join(format!("bento-askpass-{uid}"));
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        prune(&dir);
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(dir.join(format!("{ppid}-{kind}"))).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = kind;
        true
    }
}

/// Removes markers older than a day (left by ssh processes long gone).
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let day = std::time::Duration::from_secs(24 * 3600);
    for entry in entries.flatten() {
        let old = entry.metadata().ok().and_then(|meta| meta.modified().ok())
            .and_then(|time| time.elapsed().ok()).is_some_and(|age| age > day);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(unix)]
mod tty {
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::io::AsRawFd;

    /// Writes `prompt` to the controlling terminal and reads one line, optionally without echo.
    pub fn ask(prompt: &str, echo: bool) -> Option<String> {
        let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty").ok()?;
        tty.write_all(prompt.as_bytes()).ok()?;
        tty.flush().ok()?;
        let fd = tty.as_raw_fd();
        // SAFETY: termios is plain data filled by tcgetattr on a valid descriptor.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        let have_termios = unsafe { libc::tcgetattr(fd, &mut saved) } == 0;
        if !echo && have_termios {
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            quiet.c_lflag |= libc::ECHONL;
            unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) };
        }
        let mut line = String::new();
        let read = BufReader::new(tty.try_clone().ok()?).read_line(&mut line);
        if !echo && have_termios {
            unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &saved) };
        }
        read.ok().filter(|n| *n > 0)?;
        Some(line.trim_end_matches(['\r', '\n']).to_string())
    }

    pub fn say(text: &str) {
        if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
            let _ = writeln!(tty, "{text}");
        }
    }
}

#[cfg(not(unix))]
mod tty {
    pub fn ask(_prompt: &str, _echo: bool) -> Option<String> { None }
    pub fn say(_text: &str) {}
}

fn answer(text: &str) -> i32 {
    use std::io::Write;
    let mut out = std::io::stdout();
    if writeln!(out, "{text}").and_then(|_| out.flush()).is_ok() { 0 } else { 1 }
}

/// The askpass entry point. `None` when this process is not running as the helper.
pub fn run(lookup: impl Fn(&str, Question) -> Option<String>) -> Option<i32> {
    let host = std::env::var(ENV_HOST).ok().filter(|host| !host.is_empty())?;
    let prompt = std::env::args().nth(1).unwrap_or_default();
    let address = std::env::var(ENV_ADDRESS).unwrap_or_default();
    let key = std::env::var(ENV_KEY).ok();
    let mode = std::env::var("SSH_ASKPASS_PROMPT").ok();
    let question = classify(&prompt, mode.as_deref(), &address, key.as_deref());
    let code = match question {
        Question::Notice => {
            tty::say(prompt.trim_end());
            0
        }
        Question::Confirm => match tty::ask(&format!("{} (yes/no) ", prompt.trim_end()), true) {
            Some(reply) if matches!(reply.trim().to_lowercase().as_str(), "y" | "yes") => 0,
            _ => 1,
        },
        Question::Password | Question::Passphrase => {
            let kind = if question == Question::Password { "password" } else { "passphrase" };
            let saved = if first_use(kind) { lookup(&host, question) } else { None };
            match saved.or_else(|| tty::ask(&prompt, false)) {
                Some(secret) => answer(&secret),
                None => 1,
            }
        }
        Question::Ask { echo } => match tty::ask(&prompt, echo) {
            Some(reply) => answer(&reply),
            None => 1,
        },
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_are_classified() {
        let key = Some("/Users/me/.ssh/bento-termius/deploy");
        assert_eq!(classify("root@10.0.0.1's password: ", None, "10.0.0.1", None), Question::Password);
        assert_eq!(classify("(root@db.example.com) Password: ", None, "db.example.com", None), Question::Password);
        assert_eq!(classify("Password:", None, "h", None), Question::Password);
        assert_eq!(classify("root@jump.example.com's password: ", None, "10.0.0.1", None), Question::Ask { echo: false },
            "a jump host never gets this host's password");
        assert_eq!(classify("Enter passphrase for key '/Users/me/.ssh/bento-termius/deploy': ", None, "h", key), Question::Passphrase);
        assert_eq!(classify("Enter passphrase for key '/Users/me/.ssh/id_rsa': ", None, "h", key), Question::Ask { echo: false });
        assert_eq!(classify("Are you sure you want to continue connecting (yes/no/[fingerprint])? ", None, "h", None), Question::Ask { echo: true });
        assert_eq!(classify("Verification code: ", None, "h", None), Question::Ask { echo: false });
        assert_eq!(classify("Allow use of key?", Some("confirm"), "h", None), Question::Confirm);
        assert_eq!(classify("Confirm user presence", Some("none"), "h", None), Question::Notice);
    }

    #[test]
    fn environment_only_when_a_secret_exists() {
        assert!(environment("h1", "10.0.0.1", None, false).is_empty());
        let env = environment("h1", "10.0.0.1", Some("/k"), true);
        let get = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert_eq!(get("SSH_ASKPASS_REQUIRE"), Some("force"));
        assert_eq!(get(ENV_HOST), Some("h1"));
        assert_eq!(get(ENV_KEY), Some("/k"));
        assert!(get("SSH_ASKPASS").is_some_and(|exe| !exe.is_empty()));
    }

    #[test]
    fn not_the_helper_without_the_marker() {
        std::env::remove_var(ENV_HOST);
        assert_eq!(run(|_, _| None), None);
    }
}
