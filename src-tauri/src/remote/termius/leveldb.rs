//! A read-only reader for the raw files of a LevelDB directory.
//!
//! Why not open the database with a LevelDB library: Chromium's IndexedDB uses its own key
//! comparator ("idb_cmp1"), which decodes key prefixes and orders them numerically. A library
//! opened with a byte-wise stand-in does not fail; it silently mis-merges the tables and drops
//! records (measured by the wharf-tui and termius-export authors: the whole `hosts` store went
//! missing). Ordering does not matter for a full scan, so this reader walks every live table
//! file (`.ldb` / `.sst`, snappy-compressed blocks) and the write-ahead log (`.log`) itself and
//! merges entries by sequence number: the newest write of a key wins, and a deletion marker
//! removes the key.
//!
//! Nothing is ever opened for writing, and no lock is taken, so Termius may keep running.

use super::cursor::{crc32c, unmask_crc, Cursor};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

const TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const FOOTER_LEN: usize = 48;
const LOG_BLOCK: usize = 32 * 1024;
const LOG_HEADER: usize = 7;

const TYPE_DELETION: u8 = 0;
const TYPE_VALUE: u8 = 1;

/// One write as LevelDB recorded it.
struct Write {
    seq: u64,
    value: Option<Vec<u8>>,
}

/// Newest write per key, so later files may arrive in any order.
#[derive(Default)]
struct Merge {
    writes: HashMap<Vec<u8>, Write>,
}

impl Merge {
    fn apply(&mut self, key: Vec<u8>, seq: u64, value: Option<Vec<u8>>) {
        match self.writes.get(&key) {
            Some(existing) if existing.seq >= seq => {}
            _ => {
                self.writes.insert(key, Write { seq, value });
            }
        }
    }

    fn live(self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out: Vec<_> = self.writes.into_iter().filter_map(|(key, write)| write.value.map(|value| (key, value))).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

fn block_handle(c: &mut Cursor<'_>) -> Result<(usize, usize), String> {
    let offset = usize::try_from(c.varint()?).map_err(|_| "块位置无效".to_string())?;
    let size = usize::try_from(c.varint()?).map_err(|_| "块大小无效".to_string())?;
    Ok((offset, size))
}

/// The contents of one table block, checksum verified and decompressed.
fn read_block(data: &[u8], (offset, size): (usize, usize)) -> Result<Vec<u8>, String> {
    let end = offset.checked_add(size).and_then(|end| end.checked_add(5)).filter(|end| *end <= data.len())
        .ok_or("表文件中的块越界")?;
    let contents = &data[offset..offset + size];
    let kind = data[offset + size];
    let stored = u32::from_le_bytes(data[end - 4..end].try_into().unwrap());
    if crc32c(&[contents, &[kind]]) != unmask_crc(stored) {
        return Err("表文件块校验失败".into());
    }
    match kind {
        0 => Ok(contents.to_vec()),
        1 => snap::raw::Decoder::new().decompress_vec(contents).map_err(|err| format!("snappy 解压失败：{err}")),
        other => Err(format!("不认识的块压缩类型 {other}")),
    }
}

/// Key/value entries of a block (prefix-compressed keys, restart array at the end).
fn block_entries(block: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    if block.len() < 4 {
        return Err("块太短".into());
    }
    let restarts = u32::from_le_bytes(block[block.len() - 4..].try_into().unwrap()) as usize;
    let limit = restarts.checked_mul(4).and_then(|n| block.len().checked_sub(4 + n)).ok_or("块的重启点数组无效")?;
    let mut c = Cursor::new(&block[..limit]);
    let mut key: Vec<u8> = Vec::new();
    let mut out = Vec::new();
    while !c.is_empty() {
        let shared = c.varint()? as usize;
        let unshared = c.varint_len()?;
        let value_len = c.varint()? as usize;
        if shared > key.len() {
            return Err("块中的键前缀无效".into());
        }
        key.truncate(shared);
        key.extend_from_slice(c.take(unshared)?);
        let value = c.take(value_len)?.to_vec();
        out.push((key.clone(), value));
    }
    Ok(out)
}

/// Splits an internal key into the user key, sequence number and entry type.
fn internal_key(key: &[u8]) -> Result<(&[u8], u64, u8), String> {
    if key.len() < 8 {
        return Err("内部键太短".into());
    }
    let (user, trailer) = key.split_at(key.len() - 8);
    let tag = u64::from_le_bytes(trailer.try_into().unwrap());
    Ok((user, tag >> 8, (tag & 0xff) as u8))
}

fn read_table(data: &[u8], merge: &mut Merge) -> Result<(), String> {
    if data.len() < FOOTER_LEN {
        return Err("表文件太短".into());
    }
    let footer = &data[data.len() - FOOTER_LEN..];
    if u64::from_le_bytes(footer[40..].try_into().unwrap()) != TABLE_MAGIC {
        return Err("不是 LevelDB 表文件".into());
    }
    let mut c = Cursor::new(footer);
    let _meta_index = block_handle(&mut c)?;
    let index = block_handle(&mut c)?;
    for (_, handle) in block_entries(&read_block(data, index)?)? {
        let handle = block_handle(&mut Cursor::new(&handle))?;
        for (key, value) in block_entries(&read_block(data, handle)?)? {
            let (user, seq, kind) = internal_key(&key)?;
            match kind {
                TYPE_VALUE => merge.apply(user.to_vec(), seq, Some(value)),
                TYPE_DELETION => merge.apply(user.to_vec(), seq, None),
                other => return Err(format!("不认识的条目类型 {other}")),
            }
        }
    }
    Ok(())
}

/// Reassembles the records of a LevelDB log file (also the format of MANIFEST files).
///
/// The tail of a live log is routinely a half-written record; reading stops there, and the
/// records before it stay valid. A record whose checksum fails is skipped, as LevelDB does.
pub fn log_records(data: &[u8]) -> Vec<Vec<u8>> {
    let mut records = Vec::new();
    let mut pending: Option<Vec<u8>> = None;
    let mut pos = 0;
    while pos < data.len() {
        let block_left = LOG_BLOCK - pos % LOG_BLOCK;
        if block_left < LOG_HEADER {
            pos += block_left;
            continue;
        }
        if pos + LOG_HEADER > data.len() {
            break;
        }
        let header = &data[pos..pos + LOG_HEADER];
        let crc = u32::from_le_bytes(header[..4].try_into().unwrap());
        let len = u16::from_le_bytes([header[4], header[5]]) as usize;
        let kind = header[6];
        if kind == 0 && len == 0 {
            // Pre-allocated zeros: nothing more in this block.
            pos += block_left;
            continue;
        }
        let start = pos + LOG_HEADER;
        if len > block_left - LOG_HEADER || start + len > data.len() {
            break; // a torn tail
        }
        let payload = &data[start..start + len];
        pos = start + len;
        if crc32c(&[&[kind], payload]) != unmask_crc(crc) {
            pending = None;
            continue;
        }
        match kind {
            1 => {
                records.push(payload.to_vec());
                pending = None;
            }
            2 => pending = Some(payload.to_vec()),
            3 => {
                if let Some(buffer) = pending.as_mut() {
                    buffer.extend_from_slice(payload);
                }
            }
            4 => {
                if let Some(mut buffer) = pending.take() {
                    buffer.extend_from_slice(payload);
                    records.push(buffer);
                }
            }
            _ => pending = None,
        }
    }
    records
}

/// Applies one write batch: sequence number, count, then put / delete entries.
fn apply_batch(batch: &[u8], merge: &mut Merge) -> Result<(), String> {
    let mut c = Cursor::new(batch);
    let seq = c.u64_le()?;
    let count = c.u32_le()?;
    for i in 0..u64::from(count) {
        let kind = c.byte()?;
        let key_len = c.varint_len()?;
        let key = c.take(key_len)?.to_vec();
        match kind {
            TYPE_VALUE => {
                let value_len = c.varint_len()?;
                let value = c.take(value_len)?.to_vec();
                merge.apply(key, seq + i, Some(value));
            }
            TYPE_DELETION => merge.apply(key, seq + i, None),
            other => return Err(format!("日志中不认识的条目类型 {other}")),
        }
    }
    if !c.is_empty() {
        return Err("日志批次的条目数与内容不符".into());
    }
    Ok(())
}

/// The files the MANIFEST says are part of the database right now.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    pub tables: BTreeSet<u64>,
    pub log_number: u64,
    pub prev_log_number: u64,
}

pub fn parse_manifest(data: &[u8]) -> Result<Manifest, String> {
    let mut manifest = Manifest::default();
    let records = log_records(data);
    if records.is_empty() {
        return Err("MANIFEST 为空".into());
    }
    for record in records {
        let mut c = Cursor::new(&record);
        while !c.is_empty() {
            match c.varint()? {
                1 => { let len = c.varint_len()?; c.take(len)?; } // comparator name
                2 => manifest.log_number = c.varint()?,
                3 | 4 => { c.varint()?; } // next file number, last sequence
                5 => { c.varint()?; let len = c.varint_len()?; c.take(len)?; } // compact pointer
                6 => { c.varint()?; let number = c.varint()?; manifest.tables.remove(&number); }
                7 => {
                    c.varint()?; // level
                    let number = c.varint()?;
                    c.varint()?; // file size
                    for _ in 0..2 { let len = c.varint_len()?; c.take(len)?; } // smallest, largest
                    manifest.tables.insert(number);
                }
                9 => manifest.prev_log_number = c.varint()?,
                tag => return Err(format!("MANIFEST 中不认识的字段 {tag}")),
            }
        }
    }
    Ok(manifest)
}

fn file_number(name: &str, ext: &str) -> Option<u64> {
    name.strip_suffix(ext)?.parse().ok()
}

fn list_files(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| format!("读取 {} 失败：{err}", dir.display()))? {
        let entry = entry.map_err(|err| format!("读取 {} 失败：{err}", dir.display()))?;
        if entry.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The table and log files to read, from the MANIFEST when it can be read, otherwise every one.
fn plan(dir: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>, bool), String> {
    let names = list_files(dir)?;
    let manifest = fs::read_to_string(dir.join("CURRENT")).ok()
        .map(|current| current.trim().to_string())
        .filter(|name| name.starts_with("MANIFEST-") && !name.contains('/'))
        .and_then(|name| fs::read(dir.join(name)).ok())
        .and_then(|data| parse_manifest(&data).ok());
    let mut tables = Vec::new();
    let mut logs = Vec::new();
    match &manifest {
        Some(manifest) => {
            for number in &manifest.tables {
                let ldb = format!("{number:06}.ldb");
                let sst = format!("{number:06}.sst");
                let name = if names.contains(&ldb) { ldb } else if names.contains(&sst) { sst } else {
                    return Err(format!("缺少表文件 {number:06}.ldb"));
                };
                tables.push(dir.join(name));
            }
            let oldest = if manifest.prev_log_number > 0 { manifest.prev_log_number.min(manifest.log_number) } else { manifest.log_number };
            for name in &names {
                if file_number(name, ".log").is_some_and(|number| number >= oldest) {
                    logs.push(dir.join(name));
                }
            }
        }
        None => {
            for name in &names {
                if file_number(name, ".ldb").is_some() || file_number(name, ".sst").is_some() {
                    tables.push(dir.join(name));
                } else if file_number(name, ".log").is_some() {
                    logs.push(dir.join(name));
                }
            }
        }
    }
    // Older logs first, so a crash-recovered pair of logs replays in order (sequence numbers
    // decide anyway; this only keeps reads predictable).
    logs.sort();
    Ok((tables, logs, manifest.is_some()))
}

fn read_once(dir: &Path) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    let (tables, logs, _) = plan(dir)?;
    if tables.is_empty() && logs.is_empty() {
        return Err(format!("{} 中没有 LevelDB 数据文件", dir.display()));
    }
    let mut merge = Merge::default();
    for path in &tables {
        let data = fs::read(path).map_err(|err| format!("读取 {} 失败：{err}", path.display()))?;
        read_table(&data, &mut merge).map_err(|err| format!("{}：{err}", file_name(path)))?;
    }
    for path in &logs {
        let data = fs::read(path).map_err(|err| format!("读取 {} 失败：{err}", path.display()))?;
        for record in log_records(&data) {
            apply_batch(&record, &mut merge).map_err(|err| format!("{}：{err}", file_name(path)))?;
        }
    }
    Ok(merge.live())
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Every live key/value pair of the LevelDB at `dir`, in byte order of the keys.
///
/// A running Termius may compact while we read, replacing files under us; the whole read is
/// retried a few times before an error is reported.
pub fn read_dir(dir: &Path) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    let mut last = String::new();
    for attempt in 0..3 {
        match read_once(dir) {
            Ok(entries) => return Ok(entries),
            Err(err) => last = err,
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    Err(last)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push((value as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn masked(parts: &[&[u8]]) -> u32 {
        crc32c(parts).rotate_right(15).wrapping_add(0xa282_ead8)
    }

    /// One data block holding `entries` (already sorted), with a single restart point.
    fn block(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut previous: Vec<u8> = Vec::new();
        for (key, value) in entries {
            let shared = previous.iter().zip(key).take_while(|(a, b)| a == b).count();
            varint(&mut out, shared as u64);
            varint(&mut out, (key.len() - shared) as u64);
            varint(&mut out, value.len() as u64);
            out.extend_from_slice(&key[shared..]);
            out.extend_from_slice(value);
            previous = key.clone();
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out
    }

    fn put_block(file: &mut Vec<u8>, contents: &[u8], snappy: bool) -> (u64, u64) {
        let offset = file.len() as u64;
        let (body, kind) = if snappy { (snap::raw::Encoder::new().compress_vec(contents).unwrap(), 1u8) } else { (contents.to_vec(), 0u8) };
        file.extend_from_slice(&body);
        file.push(kind);
        file.extend_from_slice(&masked(&[&body, &[kind]]).to_le_bytes());
        (offset, body.len() as u64)
    }

    pub fn internal(user: &[u8], seq: u64, kind: u8) -> Vec<u8> {
        let mut key = user.to_vec();
        key.extend_from_slice(&((seq << 8) | u64::from(kind)).to_le_bytes());
        key
    }

    /// A minimal but well-formed table file: one data block, an empty meta index, an index.
    pub fn table(entries: &[(Vec<u8>, Vec<u8>)], snappy: bool) -> Vec<u8> {
        let mut file = Vec::new();
        let data = put_block(&mut file, &block(entries), snappy);
        let meta = put_block(&mut file, &block(&[]), false);
        let mut handle = Vec::new();
        varint(&mut handle, data.0);
        varint(&mut handle, data.1);
        let last = entries.last().map(|entry| entry.0.clone()).unwrap_or_default();
        let index = put_block(&mut file, &block(&[(last, handle)]), false);
        let mut footer = Vec::new();
        for value in [meta.0, meta.1, index.0, index.1] {
            varint(&mut footer, value);
        }
        footer.resize(40, 0);
        footer.extend_from_slice(&TABLE_MAGIC.to_le_bytes());
        file.extend_from_slice(&footer);
        file
    }

    pub fn batch(seq: u64, ops: &[(&[u8], Option<&[u8]>)]) -> Vec<u8> {
        let mut out = seq.to_le_bytes().to_vec();
        out.extend_from_slice(&(ops.len() as u32).to_le_bytes());
        for (key, value) in ops {
            out.push(if value.is_some() { TYPE_VALUE } else { TYPE_DELETION });
            varint(&mut out, key.len() as u64);
            out.extend_from_slice(key);
            if let Some(value) = value {
                varint(&mut out, value.len() as u64);
                out.extend_from_slice(value);
            }
        }
        out
    }

    /// Writes records in log format, fragmenting across 32 KiB blocks like LevelDB does.
    pub fn log(records: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            let mut rest: &[u8] = record;
            let mut first = true;
            loop {
                let left = LOG_BLOCK - out.len() % LOG_BLOCK;
                if left < LOG_HEADER {
                    out.resize(out.len() + left, 0);
                    continue;
                }
                let room = left - LOG_HEADER;
                let take = rest.len().min(room);
                let last = take == rest.len();
                let kind = match (first, last) { (true, true) => 1u8, (true, false) => 2, (false, false) => 3, (false, true) => 4 };
                out.extend_from_slice(&masked(&[&[kind], &rest[..take]]).to_le_bytes());
                out.extend_from_slice(&(take as u16).to_le_bytes());
                out.push(kind);
                out.extend_from_slice(&rest[..take]);
                rest = &rest[take..];
                first = false;
                if last {
                    break;
                }
            }
        }
        out
    }

    #[test]
    fn tables_and_logs_merge_by_sequence_with_deletions() {
        let dir = std::env::temp_dir().join(format!("bento-ldb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let old = table(&[
            (internal(b"a", 1, TYPE_VALUE), b"a1".to_vec()),
            (internal(b"b", 2, TYPE_VALUE), b"b1".to_vec()),
            (internal(b"c", 3, TYPE_VALUE), b"c1".to_vec()),
        ], true);
        let newer = table(&[
            (internal(b"a", 10, TYPE_VALUE), b"a2".to_vec()),
            (internal(b"c", 11, TYPE_DELETION), Vec::new()),
        ], false);
        fs::write(dir.join("000005.ldb"), old).unwrap();
        fs::write(dir.join("000007.sst"), newer).unwrap();
        // A big value crosses log blocks; a torn tail is ignored.
        let big = vec![b'x'; 70_000];
        let mut log_data = log(&[
            batch(20, &[(b"b", None), (b"d", Some(b"d1"))]),
            batch(22, &[(b"e", Some(&big)), (b"a", Some(b"a3"))]),
        ]);
        log_data.extend_from_slice(&[1, 2, 3, 4, 200, 0, 1]);
        fs::write(dir.join("000008.log"), log_data).unwrap();
        // A stale log older than the manifest's log number is not replayed.
        fs::write(dir.join("000003.log"), log(&[batch(99, &[(b"zombie", Some(b"z"))])])).unwrap();
        let mut edit = Vec::new();
        varint(&mut edit, 1); varint(&mut edit, 8); edit.extend_from_slice(b"idb_cmp1");
        varint(&mut edit, 2); varint(&mut edit, 8);
        for number in [5u64, 7, 4] {
            varint(&mut edit, 7); varint(&mut edit, 0); varint(&mut edit, number); varint(&mut edit, 100);
            varint(&mut edit, 1); edit.push(b'a'); varint(&mut edit, 1); edit.push(b'z');
        }
        varint(&mut edit, 6); varint(&mut edit, 0); varint(&mut edit, 4);
        fs::write(dir.join("MANIFEST-000009"), log(&[edit])).unwrap();
        fs::write(dir.join("CURRENT"), "MANIFEST-000009\n").unwrap();
        // An orphan table the manifest does not list must not resurrect anything.
        fs::write(dir.join("000002.ldb"), table(&[(internal(b"c", 50, TYPE_VALUE), b"ghost".to_vec())], false)).unwrap();

        let live = read_dir(&dir).unwrap();
        let keys: Vec<_> = live.iter().map(|(k, v)| (String::from_utf8_lossy(k).into_owned(), v.len())).collect();
        assert_eq!(keys, [("a".to_string(), 2), ("d".to_string(), 2), ("e".to_string(), 70_000)]);
        assert_eq!(live[0].1, b"a3");

        // Without a readable manifest every file is read (the orphan included).
        fs::write(dir.join("CURRENT"), "MANIFEST-000404\n").unwrap();
        let live = read_dir(&dir).unwrap();
        assert!(live.iter().any(|(k, _)| k == b"zombie"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_tables_are_errors() {
        let mut data = table(&[(internal(b"k", 1, TYPE_VALUE), b"v".to_vec())], true);
        let mut merge = Merge::default();
        read_table(&data, &mut merge).unwrap();
        data[2] ^= 0xff;
        assert!(read_table(&data, &mut Merge::default()).unwrap_err().contains("校验"));
        assert!(read_table(b"short", &mut Merge::default()).is_err());
    }

    #[test]
    fn manifest_with_unknown_tag_is_rejected() {
        let mut edit = Vec::new();
        varint(&mut edit, 42);
        assert!(parse_manifest(&log(&[edit])).is_err());
    }
}
