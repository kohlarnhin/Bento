//! Arguments for the system `ssh` started in a Bento terminal.
//!
//! The list is passed to the program directly (never through a shell), and `--` ends the options
//! so a host value can never be read as one. Pure std; tested on its own.

use super::hosts::{AuthMethod, SshHost};

pub const SSH_PROGRAM: &str = "/usr/bin/ssh";

/// Expands a leading `~` against `home`.
pub fn expand_home(path: &str, home: Option<&str>) -> String {
    match (path, home) {
        ("~", Some(home)) => home.to_string(),
        (path, Some(home)) if path.starts_with("~/") => format!("{}/{}", home.trim_end_matches('/'), &path[2..]),
        (path, _) => path.to_string(),
    }
}

pub fn ssh_args(host: &SshHost, home: Option<&str>) -> Vec<String> {
    ssh_args_with(host, home, &[])
}

/// `ssh_args` with extra options (such as a one-off host key check) placed before the `--`.
pub fn ssh_args_with(host: &SshHost, home: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut args = vec!["-p".to_string(), host.port.to_string()];
    if !host.username.is_empty() {
        args.extend(["-l".to_string(), host.username.clone()]);
    }
    match host.auth {
        AuthMethod::Key => {
            if let Some(key) = host.key_path.as_deref().filter(|key| !key.is_empty()) {
                args.extend(["-i".to_string(), expand_home(key, home)]);
                args.extend(["-o".to_string(), "IdentitiesOnly=yes".to_string()]);
            }
        }
        AuthMethod::Password => {
            args.extend(["-o".to_string(), "PreferredAuthentications=keyboard-interactive,password".to_string()]);
            args.extend(["-o".to_string(), "PubkeyAuthentication=no".to_string()]);
        }
        AuthMethod::Auto => {}
    }
    args.extend(extra.iter().cloned());
    args.push("--".to_string());
    args.push(host.config_alias.clone().unwrap_or_else(|| host.address.clone()));
    args
}

/// The `user@host:port` line shown under a host's name.
pub fn display_target(host: &SshHost) -> String {
    let address = if host.address.contains(':') { format!("[{}]", host.address) } else { host.address.clone() };
    let user = if host.username.is_empty() { String::new() } else { format!("{}@", host.username) };
    if host.port == 22 { format!("{user}{address}") } else { format!("{user}{address}:{}", host.port) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> SshHost {
        SshHost {
            id: "h1".into(), name: "web".into(), address: "203.0.113.7".into(), port: 22,
            username: String::new(), auth: AuthMethod::Auto, key_path: None, config_alias: None, group: None,
        }
    }

    #[test]
    fn auto_uses_plain_ssh_with_separator() {
        assert_eq!(ssh_args(&host(), Some("/Users/me")), ["-p", "22", "--", "203.0.113.7"]);
        let named = SshHost { username: "deploy".into(), port: 2222, config_alias: Some("web".into()), ..host() };
        assert_eq!(ssh_args(&named, None), ["-p", "2222", "-l", "deploy", "--", "web"]);
    }

    #[test]
    fn key_and_password_methods() {
        let key = SshHost { auth: AuthMethod::Key, key_path: Some("~/.ssh/id ed25519".into()), ..host() };
        assert_eq!(ssh_args(&key, Some("/Users/me/")),
            ["-p", "22", "-i", "/Users/me/.ssh/id ed25519", "-o", "IdentitiesOnly=yes", "--", "203.0.113.7"]);
        let password = SshHost { auth: AuthMethod::Password, ..host() };
        let args = ssh_args(&password, None);
        assert!(args.contains(&"PubkeyAuthentication=no".to_string()));
        assert_eq!(args.last().unwrap(), "203.0.113.7");
    }

    #[test]
    fn extra_options_come_before_the_separator() {
        let args = ssh_args_with(&host(), None, &["-o".into(), "StrictHostKeyChecking=yes".into()]);
        assert_eq!(args, ["-p", "22", "-o", "StrictHostKeyChecking=yes", "--", "203.0.113.7"]);
    }

    #[test]
    fn display_and_home_expansion() {
        assert_eq!(display_target(&host()), "203.0.113.7");
        assert_eq!(display_target(&SshHost { username: "root".into(), port: 2200, address: "::1".into(), ..host() }), "root@[::1]:2200");
        assert_eq!(expand_home("~", Some("/h")), "/h");
        assert_eq!(expand_home("~/k", None), "~/k");
        assert_eq!(expand_home("/abs/k", Some("/h")), "/abs/k");
    }
}
