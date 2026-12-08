//! Termius's per-field encryption.
//!
//! Wire format, reverse-engineered by github.com/y01and3/termius-export (MIT) and confirmed by
//! github.com/Janne6565/wharf-tui (MIT):
//!
//! ```text
//! base64( 0x04 0x01 | nonce[24] | XSalsa20-Poly1305 box (16-byte tag, then ciphertext) )
//! ```
//!
//! i.e. a plain NaCl secretbox with a two-byte version header. The key is the base64-decoded
//! 32-byte `localKey` Termius keeps in the macOS keychain. An encrypted field is recognised by
//! its version header, never by "looks like base64"; an empty plaintext is a valid result (an
//! unnamed host has an encrypted empty label), not a failure.

use base64::Engine;
use crypto_secretbox::aead::{Aead, KeyInit};
use crypto_secretbox::XSalsa20Poly1305;

pub const KEY_LEN: usize = 32;
const HEADER: [u8; 2] = [0x04, 0x01];
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
pub const MIN_ENVELOPE: usize = HEADER.len() + NONCE_LEN + TAG_LEN;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    /// Shaped like an envelope but with another version header: Termius changed its scheme.
    UnknownVersion([u8; 2]),
    /// Poly1305 rejected the box: the key belongs to another profile.
    WrongKey,
    /// The plaintext is not UTF-8 text.
    NotText,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CryptoError::UnknownVersion(header) => write!(f, "加密字段的版本头是 {:02x}{:02x}（只认识 0401），Termius 可能更换了加密方式", header[0], header[1]),
            CryptoError::WrongKey => write!(f, "钥匙串中的 Termius 密钥无法解密这份数据"),
            CryptoError::NotText => write!(f, "解密结果不是文本"),
        }
    }
}

/// The decoded bytes when `value` is base64 long enough to be an envelope.
fn candidate(value: &str) -> Option<Vec<u8>> {
    if value.len() < 56 || value.len() % 4 != 0 {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD.decode(value).ok()?;
    (raw.len() >= MIN_ENVELOPE).then_some(raw)
}

/// Whether `value` is a field this scheme encrypted.
pub fn is_envelope(value: &str) -> bool {
    candidate(value).is_some_and(|raw| raw[..2] == HEADER)
}

pub struct Decryptor {
    cipher: XSalsa20Poly1305,
    /// Fields that actually decrypted; an import where none did is refused.
    pub decrypted: usize,
}

impl Decryptor {
    pub fn new(key: &[u8]) -> Result<Self, String> {
        if key.len() != KEY_LEN {
            return Err(format!("Termius 密钥长度应为 {KEY_LEN} 字节，实际 {} 字节", key.len()));
        }
        Ok(Decryptor { cipher: XSalsa20Poly1305::new(key.into()), decrypted: 0 })
    }

    /// Decrypts one field; values that are not envelopes are returned as they are (plenty of
    /// Termius columns are stored in the clear).
    pub fn field(&mut self, value: &str) -> Result<String, CryptoError> {
        let Some(raw) = candidate(value) else { return Ok(value.to_string()) };
        if raw[..2] != HEADER {
            // Long, valid base64 with a foreign header is a format change, not plaintext.
            return Err(CryptoError::UnknownVersion([raw[0], raw[1]]));
        }
        let nonce = &raw[HEADER.len()..HEADER.len() + NONCE_LEN];
        let plain = self.cipher.decrypt(nonce.into(), &raw[HEADER.len() + NONCE_LEN..]).map_err(|_| CryptoError::WrongKey)?;
        self.decrypted += 1;
        String::from_utf8(plain).map_err(|_| CryptoError::NotText)
    }

    /// Whether this key opens `sample` (a known-encrypted field).
    pub fn opens(&self, sample: &str) -> bool {
        candidate(sample).is_some_and(|raw| {
            raw[..2] == HEADER
                && self.cipher.decrypt(raw[2..2 + NONCE_LEN].into(), &raw[2 + NONCE_LEN..]).is_ok()
        })
    }
}

/// Parses the keychain value: the key as base64 text.
pub fn parse_local_key(text: &str) -> Option<Vec<u8>> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    (raw.len() == KEY_LEN).then_some(raw)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crypto_secretbox::aead::Aead;

    /// Seals `plain` the way Termius does (for fixtures).
    pub fn seal(key: &[u8], nonce: [u8; 24], plain: &str) -> String {
        let cipher = XSalsa20Poly1305::new(key.into());
        let sealed = cipher.encrypt((&nonce).into(), plain.as_bytes()).unwrap();
        let raw = [&HEADER[..], &nonce, &sealed].concat();
        base64::engine::general_purpose::STANDARD.encode(raw)
    }

    #[test]
    fn nacl_secretbox_reference_vector() {
        // NaCl's own secretbox test (tests/secretbox.c, "firstkey" / "nonce" / the Bernstein
        // message), checked independently against tweetnacl and libsodium when this was written.
        let key: [u8; 32] = [
            0x1b, 0x27, 0x55, 0x64, 0x73, 0xe9, 0x85, 0xd4, 0x62, 0xcd, 0x51, 0x19, 0x7a, 0x9a, 0x46, 0xc7,
            0x60, 0x09, 0x54, 0x9e, 0xac, 0x64, 0x74, 0xf2, 0x06, 0xc4, 0xee, 0x08, 0x44, 0xf6, 0x83, 0x89,
        ];
        let nonce: [u8; 24] = [
            0x69, 0x69, 0x6e, 0xe9, 0x55, 0xb6, 0x2b, 0x73, 0xcd, 0x62, 0xbd, 0xa8, 0x75, 0xfc, 0x73, 0xd6,
            0x82, 0x19, 0xe0, 0x03, 0x6b, 0x7a, 0x0b, 0x37,
        ];
        let cipher = XSalsa20Poly1305::new((&key).into());
        let sealed = cipher.encrypt((&nonce).into(), &REFERENCE_MESSAGE[..]).unwrap();
        assert_eq!(&sealed[..16], &REFERENCE_TAG, "the Poly1305 tag comes first, as in NaCl");
        assert_eq!(&sealed[16..24], &REFERENCE_CIPHERTEXT_START);
    }

    const REFERENCE_MESSAGE: [u8; 131] = [
        0xbe, 0x07, 0x5f, 0xc5, 0x3c, 0x81, 0xf2, 0xd5, 0xcf, 0x14, 0x13, 0x16, 0xeb, 0xeb, 0x0c, 0x7b,
        0x52, 0x28, 0xc5, 0x2a, 0x4c, 0x62, 0xcb, 0xd4, 0x4b, 0x66, 0x84, 0x9b, 0x64, 0x24, 0x4f, 0xfc,
        0xe5, 0xec, 0xba, 0xaf, 0x33, 0xbd, 0x75, 0x1a, 0x1a, 0xc7, 0x28, 0xd4, 0x5e, 0x6c, 0x61, 0x29,
        0x6c, 0xdc, 0x3c, 0x01, 0x23, 0x35, 0x61, 0xf4, 0x1d, 0xb6, 0x6c, 0xce, 0x31, 0x4a, 0xdb, 0x31,
        0x0e, 0x3b, 0xe8, 0x25, 0x0c, 0x46, 0xf0, 0x6d, 0xce, 0xea, 0x3a, 0x7f, 0xa1, 0x34, 0x80, 0x57,
        0xe2, 0xf6, 0x55, 0x6a, 0xd6, 0xb1, 0x31, 0x8a, 0x02, 0x4a, 0x83, 0x8f, 0x21, 0xaf, 0x1f, 0xde,
        0x04, 0x89, 0x77, 0xeb, 0x48, 0xf5, 0x9f, 0xfd, 0x49, 0x24, 0xca, 0x1c, 0x60, 0x90, 0x2e, 0x52,
        0xf0, 0xa0, 0x89, 0xbc, 0x76, 0x89, 0x70, 0x40, 0xe0, 0x82, 0xf9, 0x37, 0x76, 0x38, 0x48, 0x64,
        0x5e, 0x07, 0x05,
    ];
    const REFERENCE_TAG: [u8; 16] = [
        0xf3, 0xff, 0xc7, 0x70, 0x3f, 0x94, 0x00, 0xe5, 0x2a, 0x7d, 0xfb, 0x4b, 0x3d, 0x33, 0x05, 0xd9,
    ];
    const REFERENCE_CIPHERTEXT_START: [u8; 8] = [0x8e, 0x99, 0x3b, 0x9f, 0x48, 0x68, 0x12, 0x73];

    #[test]
    fn fields_round_trip_and_fail_loudly() {
        let key = [7u8; 32];
        let mut dec = Decryptor::new(&key).unwrap();
        let sealed = seal(&key, [1; 24], "生产服务器");
        assert!(is_envelope(&sealed));
        assert!(dec.opens(&sealed));
        assert_eq!(dec.field(&sealed).unwrap(), "生产服务器");
        // An encrypted empty string is a real, empty value.
        assert_eq!(dec.field(&seal(&key, [2; 24], "")).unwrap(), "");
        assert_eq!(dec.decrypted, 2);
        // Plain values pass through.
        assert_eq!(dec.field("example.com").unwrap(), "example.com");
        assert_eq!(dec.field("").unwrap(), "");
        // The wrong key and an unknown version are errors.
        let other = Decryptor::new(&[8u8; 32]).unwrap();
        assert!(!other.opens(&sealed));
        assert_eq!(Decryptor::new(&[8u8; 32]).unwrap().field(&sealed), Err(CryptoError::WrongKey));
        let mut raw = base64::engine::general_purpose::STANDARD.decode(&sealed).unwrap();
        raw[1] = 0x02;
        let changed = base64::engine::general_purpose::STANDARD.encode(raw);
        assert_eq!(dec.field(&changed), Err(CryptoError::UnknownVersion([4, 2])));
        assert!(!is_envelope(&changed));
        assert!(Decryptor::new(&[0; 16]).is_err());
        assert_eq!(parse_local_key(&base64::engine::general_purpose::STANDARD.encode([9u8; 32])).unwrap(), vec![9u8; 32]);
        assert!(parse_local_key("bm90LWEta2V5").is_none());
    }
}
