//! Chromium IndexedDB on top of LevelDB: key prefixes, database names and record values.
//!
//! Key layout (Chromium `indexed_db_leveldb_coding.cc`): every key opens with a prefix whose
//! first byte packs the byte lengths of the database id (3 bits), object store id (3 bits) and
//! index id (2 bits), followed by those three little-endian integers. Index id 1 marks an
//! object store's own records; the all-zero prefix holds global metadata, among it the
//! "database name -> id" rows (type byte 201).

use super::clone;
use super::cursor::Cursor;
use serde_json::{Map, Value};
use std::collections::HashMap;

const DATABASE_NAME_TYPE: u8 = 201;
const OBJECT_STORE_DATA: u64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyPrefix {
    pub database: u64,
    pub store: u64,
    pub index: u64,
}

fn le_int(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
}

pub fn parse_prefix(key: &[u8]) -> Option<(KeyPrefix, &[u8])> {
    let first = *key.first()?;
    let database_len = usize::from((first >> 5) & 0x07) + 1;
    let store_len = usize::from((first >> 2) & 0x07) + 1;
    let index_len = usize::from(first & 0x03) + 1;
    let end = 1 + database_len + store_len + index_len;
    if key.len() < end {
        return None;
    }
    let database = le_int(&key[1..1 + database_len]);
    let store = le_int(&key[1 + database_len..1 + database_len + store_len]);
    let index = le_int(&key[1 + database_len + store_len..end]);
    Some((KeyPrefix { database, store, index }, &key[end..]))
}

/// Chromium's metadata string: varint character count, then big-endian UTF-16.
fn string_with_length(c: &mut Cursor<'_>) -> Result<String, String> {
    let chars = usize::try_from(c.varint()?).map_err(|_| "字符串长度无效".to_string())?;
    let bytes = c.take(chars.checked_mul(2).ok_or("字符串长度无效")?)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect();
    String::from_utf16(&units).map_err(|_| "字符串不是有效的 UTF-16".to_string())
}

/// The record's own IndexedDB key: a number (such as Termius's `local_id`) or a string.
fn record_key(bytes: &[u8]) -> Value {
    let mut c = Cursor::new(bytes);
    match c.byte() {
        Ok(1) => string_with_length(&mut c).map(Value::String).unwrap_or(Value::Null),
        Ok(3) => c.f64_le().ok().and_then(serde_json::Number::from_f64).map(Value::Number).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// One object-store record: its decoded value and its IndexedDB key.
#[derive(Debug, Clone)]
pub struct Record {
    pub key: Value,
    pub value: Map<String, Value>,
}

/// Database id -> name, from the global metadata rows.
pub fn database_names(entries: &[(Vec<u8>, Vec<u8>)]) -> HashMap<u64, String> {
    let mut names = HashMap::new();
    for (key, value) in entries {
        let Some((prefix, rest)) = parse_prefix(key) else { continue };
        if prefix != (KeyPrefix { database: 0, store: 0, index: 0 }) || rest.first() != Some(&DATABASE_NAME_TYPE) {
            continue;
        }
        let mut c = Cursor::new(&rest[1..]);
        let (Ok(_origin), Ok(name)) = (string_with_length(&mut c), string_with_length(&mut c)) else { continue };
        if value.is_empty() || value.len() > 8 {
            continue;
        }
        names.insert(le_int(value), name);
    }
    names
}

/// The records of the named databases, decoded. A value that cannot be decoded is an error:
/// skipping it would quietly drop a host, which is worse than refusing the import.
pub fn read_databases(entries: &[(Vec<u8>, Vec<u8>)], wanted: &[&str]) -> Result<HashMap<String, Vec<Record>>, String> {
    let names = database_names(entries);
    if names.is_empty() {
        return Err("没有在 IndexedDB 中找到数据库目录，可能不是 Termius 的数据，或 Termius 版本过新".into());
    }
    let mut out: HashMap<String, Vec<Record>> = HashMap::new();
    for (key, value) in entries {
        let Some((prefix, rest)) = parse_prefix(key) else { continue };
        if prefix.database == 0 || prefix.index != OBJECT_STORE_DATA {
            continue;
        }
        let Some(name) = names.get(&prefix.database).filter(|name| wanted.contains(&name.as_str())) else { continue };
        let decoded = clone::decode_record(value).map_err(|err| format!("无法解析 Termius 的「{name}」数据：{err}"))?;
        match decoded {
            Value::Object(map) => out.entry(name.clone()).or_default().push(Record { key: record_key(rest), value: map }),
            _ => return Err(format!("Termius 的「{name}」中有一条记录不是对象")),
        }
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Encodes a key prefix the way Chromium does (minimal little-endian byte lengths).
    pub fn prefix(database: u64, store: u64, index: u64) -> Vec<u8> {
        fn bytes(mut value: u64) -> Vec<u8> {
            let mut out = Vec::new();
            loop {
                out.push(value as u8);
                value >>= 8;
                if value == 0 {
                    return out;
                }
            }
        }
        let (d, s, i) = (bytes(database), bytes(store), bytes(index));
        let mut out = vec![(((d.len() - 1) << 5) | ((s.len() - 1) << 2) | (i.len() - 1)) as u8];
        out.extend(d);
        out.extend(s);
        out.extend(i);
        out
    }

    pub fn utf16_be(text: &str) -> Vec<u8> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut out = vec![units.len() as u8];
        for unit in units {
            out.extend_from_slice(&unit.to_be_bytes());
        }
        out
    }

    #[test]
    fn prefixes_with_wide_ids() {
        let key = [prefix(300, 1, 1), vec![3, 0, 0, 0, 0, 0, 0, 0x45, 0x40]].concat();
        let (p, rest) = parse_prefix(&key).unwrap();
        assert_eq!(p, KeyPrefix { database: 300, store: 1, index: 1 });
        assert_eq!(record_key(rest), serde_json::json!(42.0));
        assert_eq!(parse_prefix(&[0x00, 1, 2, 3, 9]).unwrap().0, KeyPrefix { database: 1, store: 2, index: 3 });
        assert!(parse_prefix(&[0xff, 1]).is_none());
    }

    #[test]
    fn database_names_are_read_from_metadata() {
        let key = [prefix(0, 0, 0), vec![DATABASE_NAME_TYPE], utf16_be("file__0"), utf16_be("hosts")].concat();
        let names = database_names(&[(key, vec![0x2c, 0x01])]);
        assert_eq!(names.get(&300).map(String::as_str), Some("hosts"));
        assert!(read_databases(&[], &["hosts"]).is_err());
    }
}
