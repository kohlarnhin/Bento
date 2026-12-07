//! Text documents for the remote editor: what can be opened, line endings, the byte order mark and
//! the fingerprint used to notice that someone else changed a file.
//!
//! Pure functions only, so they are unit tested without a server.

use serde::{Deserialize, Serialize};

/// Files larger than this are not opened in the editor (they can still be downloaded).
pub const MAX_EDIT_BYTES: u64 = 5 * 1024 * 1024;
const BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    Lf,
    Crlf,
}

/// A file decoded for editing. `text` always uses `\n`; saving puts `eol` back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub eol: LineEnding,
    /// The file mixed line endings (or used lone `\r`); saving writes `eol` everywhere.
    pub mixed_eol: bool,
    pub bom: bool,
}

pub fn too_large_message(size: u64) -> String {
    format!("文件大小 {} 超过 5 MB，不能在编辑器中打开，可以下载到本地查看", format_size(size))
}

pub const BINARY_MESSAGE: &str = "这是二进制文件，不能用文本编辑器打开，可以下载到本地查看";
pub const NOT_UTF8_MESSAGE: &str = "文件不是 UTF-8 编码的文本，暂不支持编辑，可以下载到本地查看";

fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1024.0 / 1024.0;
    if mb >= 1.0 { format!("{mb:.1} MB") } else { format!("{:.0} KB", bytes as f64 / 1024.0) }
}

/// Decodes file bytes for the editor, refusing binary (any NUL byte) and non-UTF-8 content.
pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    if bytes.len() as u64 > MAX_EDIT_BYTES {
        return Err(too_large_message(bytes.len() as u64));
    }
    if bytes.contains(&0) {
        return Err(BINARY_MESSAGE.into());
    }
    let (bom, body) = match bytes.strip_prefix(BOM) {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let text = std::str::from_utf8(body).map_err(|_| NOT_UTF8_MESSAGE.to_string())?;
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    let lone_cr = text.matches('\r').count() - crlf;
    let eol = if crlf > lf { LineEnding::Crlf } else { LineEnding::Lf };
    let mixed_eol = (crlf > 0 && lf > 0) || lone_cr > 0;
    let text = if crlf > 0 || lone_cr > 0 { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.to_string() };
    Ok(Decoded { text, eol, mixed_eol, bom })
}

/// The bytes to write for editor text: `eol` line endings and the BOM if the file had one.
/// A trailing newline (or its absence) is kept exactly as the text has it.
pub fn encode(text: &str, eol: LineEnding, bom: bool) -> Vec<u8> {
    let normalized = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.to_string() };
    let body = match eol {
        LineEnding::Lf => normalized,
        LineEnding::Crlf => normalized.replace('\n', "\r\n"),
    };
    let mut bytes = Vec::with_capacity(body.len() + 3);
    if bom {
        bytes.extend_from_slice(BOM);
    }
    bytes.extend_from_slice(body.as_bytes());
    bytes
}

/// A content fingerprint (64-bit FNV-1a plus the length). It only has to notice accidental changes
/// that kept the size and the one-second modification time, not resist a deliberate collision.
pub fn fingerprint(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{}-{hash:016x}", bytes.len())
}

/// A hidden sibling for an atomic save: `.<name>.bento-save-<tag>` in the same directory.
pub fn temp_sibling(path: &str, tag: &str) -> Option<String> {
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (if dir.is_empty() { "/" } else { dir }, name),
        None => (".", path),
    };
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    // Keep the temporary name within the usual 255-byte limit.
    let mut short = name.to_string();
    while short.len() > 200 {
        short.pop();
    }
    let file = format!(".{short}.bento-save-{tag}");
    Some(if dir.ends_with('/') { format!("{dir}{file}") } else { format!("{dir}/{file}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_lf_and_keeps_the_final_newline() {
        let decoded = decode(b"a\nb\n").unwrap();
        assert_eq!(decoded, Decoded { text: "a\nb\n".into(), eol: LineEnding::Lf, mixed_eol: false, bom: false });
        assert_eq!(encode(&decoded.text, decoded.eol, decoded.bom), b"a\nb\n");
        let no_final = decode(b"a\nb").unwrap();
        assert_eq!(encode(&no_final.text, no_final.eol, no_final.bom), b"a\nb");
        assert_eq!(decode(b"").unwrap().text, "");
    }

    #[test]
    fn crlf_round_trips() {
        let decoded = decode(b"[core]\r\n\tx = 1\r\n").unwrap();
        assert_eq!(decoded.text, "[core]\n\tx = 1\n");
        assert_eq!(decoded.eol, LineEnding::Crlf);
        assert!(!decoded.mixed_eol);
        let edited = format!("{}y = 2\n", decoded.text);
        assert_eq!(encode(&edited, decoded.eol, decoded.bom), b"[core]\r\n\tx = 1\r\ny = 2\r\n");
    }

    #[test]
    fn mixed_endings_follow_the_majority_and_are_flagged() {
        let decoded = decode(b"a\r\nb\r\nc\n").unwrap();
        assert_eq!((decoded.eol, decoded.mixed_eol), (LineEnding::Crlf, true));
        let decoded = decode(b"a\nb\nc\r\n").unwrap();
        assert_eq!((decoded.eol, decoded.mixed_eol), (LineEnding::Lf, true));
        let lone = decode(b"a\rb\n").unwrap();
        assert_eq!(lone.text, "a\nb\n");
        assert!(lone.mixed_eol);
        // Text coming back with stray CRs is still written with one style.
        assert_eq!(encode("x\r\ny\n", LineEnding::Lf, false), b"x\ny\n");
    }

    #[test]
    fn bom_is_kept() {
        let decoded = decode(b"\xEF\xBB\xBFname=1\n").unwrap();
        assert!(decoded.bom);
        assert_eq!(decoded.text, "name=1\n");
        assert_eq!(encode(&decoded.text, decoded.eol, true), b"\xEF\xBB\xBFname=1\n");
    }

    #[test]
    fn binary_and_other_encodings_are_refused() {
        assert_eq!(decode(b"\x7fELF\x02\x01\x00\x00").unwrap_err(), BINARY_MESSAGE);
        assert_eq!(decode(b"PNG\x00").unwrap_err(), BINARY_MESSAGE);
        assert_eq!(decode("中文".as_bytes()).unwrap().text, "中文");
        // GBK "中文"
        assert_eq!(decode(b"\xd6\xd0\xce\xc4").unwrap_err(), NOT_UTF8_MESSAGE);
        let big = vec![b'a'; MAX_EDIT_BYTES as usize + 1];
        assert!(decode(&big).unwrap_err().contains("超过 5 MB"));
        assert!(decode(&big[..MAX_EDIT_BYTES as usize]).is_ok());
    }

    #[test]
    fn fingerprints_change_with_content() {
        assert_eq!(fingerprint(b"abc"), fingerprint(b"abc"));
        assert_ne!(fingerprint(b"abc"), fingerprint(b"abd"));
        assert!(fingerprint(b"abc").starts_with("3-"));
    }

    #[test]
    fn temp_files_sit_next_to_the_target() {
        assert_eq!(temp_sibling("/etc/nginx/nginx.conf", "1").unwrap(), "/etc/nginx/.nginx.conf.bento-save-1");
        assert_eq!(temp_sibling("/a.txt", "x").unwrap(), "/.a.txt.bento-save-x");
        assert_eq!(temp_sibling("rel.txt", "x").unwrap(), "./.rel.txt.bento-save-x");
        assert!(temp_sibling("/etc/", "x").is_none());
        assert!(temp_sibling(&format!("/d/{}", "名".repeat(80)), "x").unwrap().len() < 255);
    }
}
