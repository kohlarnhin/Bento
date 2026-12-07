//! A small reader for ~/.ssh/config, used to offer its `Host` entries for import.
//!
//! It follows ssh's rule that the first value obtained for each option wins, applied over every
//! `Host` block whose patterns match the alias (including `Host *` defaults). `Match` blocks and
//! `Include` are skipped. Pure std; tested on its own.

use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHost {
    pub alias: String,
    /// HostName, or the alias itself when the config does not set one.
    pub host_name: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity_file: Option<String>,
    /// ProxyJump / ProxyCommand: the terminal works through ssh, file management cannot.
    pub proxy: bool,
}

#[derive(Default)]
struct Block {
    patterns: Vec<String>,
    options: Vec<(String, String)>,
}

/// Splits `Key value`, `Key=value` and `Key = "quoted value"`.
fn split_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let key = line[..end].to_ascii_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(stripped) = rest.strip_prefix('=') {
        rest = stripped.trim_start();
    }
    Some((key, rest.trim().to_string()))
}

/// Splits a value into words, honouring double quotes.
fn words(value: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut has_word = false;
    for c in value.chars() {
        match c {
            '"' => { quoted = !quoted; has_word = true; }
            c if c.is_whitespace() && !quoted => {
                if has_word { result.push(std::mem::take(&mut current)); has_word = false; }
            }
            c => { current.push(c); has_word = true; }
        }
    }
    if has_word { result.push(current); }
    result
}

fn glob(pattern: &str, text: &str) -> bool {
    fn matches(p: &[char], t: &[char]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some('*'), _) => matches(&p[1..], t) || (!t.is_empty() && matches(p, &t[1..])),
            (Some('?'), Some(_)) => matches(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => matches(&p[1..], &t[1..]),
            _ => false,
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    matches(&p, &t)
}

/// ssh's pattern-list semantics: any positive match, and no negated match.
fn block_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pattern in patterns {
        if let Some(negated) = pattern.strip_prefix('!') {
            if glob(negated, alias) {
                return false;
            }
        } else if glob(pattern, alias) {
            matched = true;
        }
    }
    matched
}

fn is_concrete(pattern: &str) -> bool {
    !pattern.is_empty() && !pattern.contains(['*', '?', '!', ',']) && !pattern.starts_with('-')
}

fn expand_tokens(value: &str, alias: &str, home: Option<&str>) -> String {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') | Some('n') => out.push_str(alias),
            Some('d') => out.push_str(home.unwrap_or("~")),
            Some('%') => out.push('%'),
            Some(other) => { out.push('%'); out.push(other); }
            None => out.push('%'),
        }
    }
    out
}

pub fn parse(text: &str, home: Option<&str>) -> Vec<ConfigHost> {
    let mut blocks: Vec<Block> = vec![Block { patterns: vec!["*".into()], options: Vec::new() }];
    let mut in_match = false;
    for line in text.lines() {
        let Some((key, value)) = split_line(line) else { continue };
        match key.as_str() {
            "host" => {
                in_match = false;
                blocks.push(Block { patterns: words(&value), options: Vec::new() });
            }
            "match" => in_match = true,
            "include" => {}
            _ if in_match => {}
            _ => {
                if let Some(block) = blocks.last_mut() {
                    block.options.push((key, value));
                }
            }
        }
    }
    let mut aliases: Vec<String> = Vec::new();
    for block in &blocks[1..] {
        for pattern in &block.patterns {
            if is_concrete(pattern) && !aliases.iter().any(|alias| alias == pattern) {
                aliases.push(pattern.clone());
            }
        }
    }
    aliases.into_iter().map(|alias| {
        let mut host = ConfigHost { alias: alias.clone(), ..ConfigHost::default() };
        let mut seen: Vec<&str> = Vec::new();
        let mut host_name = None;
        for block in blocks.iter().filter(|block| block_matches(&block.patterns, &alias)) {
            for (key, value) in &block.options {
                if seen.contains(&key.as_str()) {
                    continue;
                }
                seen.push(key);
                let first = words(value).into_iter().next().unwrap_or_default();
                match key.as_str() {
                    "hostname" => host_name = Some(expand_tokens(&first, &alias, home)),
                    "port" => host.port = first.parse().ok().filter(|port: &u16| *port > 0),
                    "user" => host.user = Some(first).filter(|user| !user.is_empty()),
                    "identityfile" => host.identity_file = Some(expand_tokens(&first, &alias, home)).filter(|path| !path.is_empty()),
                    "proxyjump" | "proxycommand" => host.proxy = !first.eq_ignore_ascii_case("none"),
                    _ => {}
                }
            }
        }
        host.host_name = host_name.filter(|name| !name.is_empty()).unwrap_or(alias);
        host
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_concrete_hosts_with_first_value_winning() {
        let config = "\
# comment
Host *
  User fallback
  ServerAliveInterval 30

Host web web-alias
    HostName 203.0.113.7
    Port 2222
    User deploy
    IdentityFile ~/.ssh/web_ed25519

Host db
  HostName=%h.internal
  ProxyJump bastion

Host *.example.com !skip.example.com
  Port 2200

Host app.example.com
  Port 9999

Host = \"quoted host\"
  User \"name\"

Match host db
  User ignored

Host bastion
  HostName bastion.example.com
  ProxyCommand none
";
        let hosts = parse(config, Some("/Users/me"));
        let aliases: Vec<_> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, ["web", "web-alias", "db", "app.example.com", "quoted host", "bastion"]);
        let web = &hosts[0];
        // `Host *` comes first, so its User wins over the later block — ssh's rule.
        assert_eq!(web.user.as_deref(), Some("fallback"));
        assert_eq!((web.host_name.as_str(), web.port), ("203.0.113.7", Some(2222)));
        assert_eq!(web.identity_file.as_deref(), Some("~/.ssh/web_ed25519"));
        assert!(!web.proxy);
        assert_eq!(hosts[1].host_name, "203.0.113.7");
        let db = &hosts[2];
        assert_eq!(db.host_name, "db.internal");
        assert!(db.proxy);
        assert_eq!(hosts[3].port, Some(2200), "an earlier wildcard block wins");
        assert_eq!(hosts[4].host_name, "quoted host");
        assert!(!hosts[5].proxy, "ProxyCommand none is no proxy");
    }

    #[test]
    fn negated_and_wildcard_patterns() {
        assert!(block_matches(&["*.example.com".into()], "a.example.com"));
        assert!(!block_matches(&["*.example.com".into(), "!a.example.com".into()], "a.example.com"));
        assert!(block_matches(&["db?".into()], "db1"));
        assert!(!block_matches(&["db?".into()], "db12"));
        assert!(!block_matches(&["!x".into()], "y"), "only negations never match");
        assert!(parse("Host *\n  User x\n", None).is_empty());
    }

    #[test]
    fn identity_file_tokens() {
        let hosts = parse("Host a\n IdentityFile %d/.ssh/%h_key\n", Some("/home/u"));
        assert_eq!(hosts[0].identity_file.as_deref(), Some("/home/u/.ssh/a_key"));
        assert_eq!(hosts[0].host_name, "a");
        assert_eq!(hosts[0].port, None);
    }
}
