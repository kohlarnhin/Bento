//! Decodes an IndexedDB record value: Blink's envelope around a V8 structured clone.
//!
//! Only the tags Termius's records use are implemented. Any other tag is an error, never a
//! skip: past an unknown tag the cursor is misaligned and every value read after it would be
//! fiction. One rule matters more than the rest: V8 writes `kPadding` (0x00) bytes so that a
//! two-byte string's payload starts at an even offset, and those bytes may appear wherever a
//! tag is expected. A reader that does not skip them misreads the rest of the record (the
//! wharf-tui author lost 45 of 69 host rows to exactly this).
//!
//! Format knowledge: V8 `src/objects/value-serializer.cc`, Blink
//! `v8_script_value_serializer.cc` / `idb_value_wrapping.cc`, and the MIT-licensed readers in
//! github.com/Janne6565/wharf-tui (internal/termius/clone.go) and ccl_chromium_reader.

use super::cursor::Cursor;
use serde_json::{Map, Number, Value};

const VERSION: u8 = 0xff;
const PADDING: u8 = 0x00;
const TRAILER_OFFSET: u8 = 0xfe;
const VERIFY_OBJECT_COUNT: u8 = b'?';
const THE_HOLE: u8 = b'-';
const UNDEFINED: u8 = b'_';
const NULL: u8 = b'0';
const TRUE: u8 = b'T';
const FALSE: u8 = b'F';
const INT32: u8 = b'I';
const UINT32: u8 = b'U';
const DOUBLE: u8 = b'N';
const DATE: u8 = b'D';
const ONE_BYTE_STRING: u8 = b'"';
const TWO_BYTE_STRING: u8 = b'c';
const UTF8_STRING: u8 = b'S';
const BEGIN_OBJECT: u8 = b'o';
const END_OBJECT: u8 = b'{';
const BEGIN_DENSE_ARRAY: u8 = b'A';
const END_DENSE_ARRAY: u8 = b'$';
const BEGIN_SPARSE_ARRAY: u8 = b'a';
const END_SPARSE_ARRAY: u8 = b'@';
const OBJECT_REFERENCE: u8 = b'^';
const TRUE_OBJECT: u8 = b'y';
const FALSE_OBJECT: u8 = b'x';
const NUMBER_OBJECT: u8 = b'n';
const STRING_OBJECT: u8 = b's';

/// Blink's "this value needs processing" pseudo version, then what kind of wrapping follows.
const REQUIRES_PROCESSING: u8 = 0x11;
const REPLACE_WITH_BLOB: u8 = 0x01;
const COMPRESSED_WITH_SNAPPY: u8 = 0x02;

const MAX_DEPTH: usize = 64;

struct Decoder<'a> {
    c: Cursor<'a>,
    /// Back-reference table: `^n` names the n-th object created during decoding. A slot is
    /// filled once its object is complete; a reference to an unfinished one (a cycle) is null.
    objects: Vec<Option<Value>>,
    depth: usize,
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
    }
}

fn key_text(value: &Value) -> Result<String, String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(n) => Ok(n.to_string()),
        other => Err(format!("对象的键不是字符串或数字：{other}")),
    }
}

impl<'a> Decoder<'a> {
    fn skip_padding(&mut self) {
        while self.c.peek() == Some(PADDING) {
            self.c.pos += 1;
        }
    }

    fn peek_tag(&mut self) -> Result<u8, String> {
        self.skip_padding();
        self.c.peek().ok_or_else(|| format!("数据在第 {} 字节处意外结束", self.c.pos))
    }

    fn reserve(&mut self) -> usize {
        self.objects.push(None);
        self.objects.len() - 1
    }

    fn string(&mut self, tag: u8) -> Result<String, String> {
        let len = self.c.varint_len()?;
        let bytes = self.c.take(len)?;
        match tag {
            // One-byte strings are Latin-1, not UTF-8.
            ONE_BYTE_STRING => Ok(bytes.iter().map(|byte| char::from(*byte)).collect()),
            UTF8_STRING => Ok(String::from_utf8_lossy(bytes).into_owned()),
            _ => {
                if len % 2 != 0 {
                    return Err("双字节字符串长度为奇数".into());
                }
                let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
                Ok(String::from_utf16_lossy(&units))
            }
        }
    }

    /// Key/value pairs up to `end`, then V8's property count.
    fn properties(&mut self, end: u8, map: &mut Map<String, Value>) -> Result<(), String> {
        loop {
            if self.peek_tag()? == end {
                self.c.pos += 1;
                self.c.varint()?;
                return Ok(());
            }
            let key = key_text(&self.value()?)?;
            let value = self.value()?;
            map.insert(key, value);
        }
    }

    fn value(&mut self) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("数据嵌套过深".into());
        }
        let result = self.value_inner();
        self.depth -= 1;
        result
    }

    fn value_inner(&mut self) -> Result<Value, String> {
        self.skip_padding();
        let at = self.c.pos;
        let tag = self.c.byte()?;
        match tag {
            VERIFY_OBJECT_COUNT => {
                self.c.varint()?;
                self.value_inner()
            }
            UNDEFINED | NULL | THE_HOLE => Ok(Value::Null),
            TRUE => Ok(Value::Bool(true)),
            FALSE => Ok(Value::Bool(false)),
            INT32 => {
                let raw = self.c.varint()?;
                let zigzag = ((raw >> 1) as i64) ^ -((raw & 1) as i64);
                Ok(Value::from(zigzag))
            }
            UINT32 => Ok(Value::from(self.c.varint()?)),
            DOUBLE => Ok(number(self.c.f64_le()?)),
            DATE => {
                let id = self.reserve();
                let value = number(self.c.f64_le()?);
                self.objects[id] = Some(value.clone());
                Ok(value)
            }
            ONE_BYTE_STRING | TWO_BYTE_STRING | UTF8_STRING => Ok(Value::String(self.string(tag)?)),
            TRUE_OBJECT | FALSE_OBJECT => {
                let id = self.reserve();
                let value = Value::Bool(tag == TRUE_OBJECT);
                self.objects[id] = Some(value.clone());
                Ok(value)
            }
            NUMBER_OBJECT => {
                let id = self.reserve();
                let value = number(self.c.f64_le()?);
                self.objects[id] = Some(value.clone());
                Ok(value)
            }
            STRING_OBJECT => {
                let id = self.reserve();
                let inner = self.value()?;
                if !inner.is_string() {
                    return Err("String 包装对象里不是字符串".into());
                }
                self.objects[id] = Some(inner.clone());
                Ok(inner)
            }
            BEGIN_OBJECT => {
                let id = self.reserve();
                let mut map = Map::new();
                self.properties(END_OBJECT, &mut map)?;
                let value = Value::Object(map);
                self.objects[id] = Some(value.clone());
                Ok(value)
            }
            BEGIN_DENSE_ARRAY => {
                let id = self.reserve();
                let len = self.c.varint_len()?;
                let mut items = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    items.push(self.value()?);
                }
                // Extra named properties on an array are read and dropped.
                let mut extra = Map::new();
                self.properties(END_DENSE_ARRAY, &mut extra)?;
                self.c.varint()?; // length again
                let value = Value::Array(items);
                self.objects[id] = Some(value.clone());
                Ok(value)
            }
            BEGIN_SPARSE_ARRAY => {
                let id = self.reserve();
                self.c.varint()?; // declared length
                let mut map = Map::new();
                self.properties(END_SPARSE_ARRAY, &mut map)?;
                self.c.varint()?;
                let value = Value::Object(map);
                self.objects[id] = Some(value.clone());
                Ok(value)
            }
            OBJECT_REFERENCE => {
                let id = usize::try_from(self.c.varint()?).map_err(|_| "对象引用无效".to_string())?;
                match self.objects.get(id) {
                    Some(slot) => Ok(slot.clone().unwrap_or(Value::Null)),
                    None => Err(format!("对象引用 {id} 超出范围")),
                }
            }
            other => Err(format!(
                "遇到不认识的结构化克隆标记 0x{other:02x}（第 {at} 字节），Termius 可能更换了存储格式"
            )),
        }
    }
}

/// Decodes the serialized value itself (after the IndexedDB version varint).
fn decode_value(bytes: &[u8]) -> Result<Value, String> {
    let mut decoder = Decoder { c: Cursor::new(bytes), objects: Vec::new(), depth: 0 };
    // Envelope: Blink's version, optionally its trailer offset, then V8's own version.
    loop {
        decoder.skip_padding();
        match decoder.c.peek() {
            Some(VERSION) => {
                decoder.c.pos += 1;
                decoder.c.varint()?;
            }
            Some(TRAILER_OFFSET) => {
                decoder.c.pos += 1;
                decoder.c.take(12)?; // u64 offset + u32 size of the trailer
            }
            _ => break,
        }
    }
    decoder.value()
}

/// Decodes one object-store record body: the IndexedDB version varint, then the value
/// (possibly snappy-compressed by Blink's value wrapping).
pub fn decode_record(raw: &[u8]) -> Result<Value, String> {
    let mut c = Cursor::new(raw);
    c.varint()?;
    let body = c.rest();
    if body.len() >= 3 && body[0] == VERSION && body[1] == REQUIRES_PROCESSING {
        return match body[2] {
            COMPRESSED_WITH_SNAPPY => {
                let inflated = snap::raw::Decoder::new().decompress_vec(&body[3..]).map_err(|err| format!("snappy 解压失败：{err}"))?;
                decode_value(&inflated)
            }
            REPLACE_WITH_BLOB => Err("记录存放在外部 blob 文件中，暂不支持".into()),
            other => Err(format!("不认识的值封装类型 0x{other:02x}")),
        };
    }
    decode_value(body)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    /// IndexedDB version varint + Blink version 20 + V8 version 15, as Chromium writes them.
    pub fn record(body: &[u8]) -> Vec<u8> {
        [&[0x01, VERSION, 20, VERSION, 15][..], body].concat()
    }

    pub fn one_byte(text: &str) -> Vec<u8> {
        let mut out = vec![ONE_BYTE_STRING, text.len() as u8];
        out.extend_from_slice(text.as_bytes());
        out
    }

    #[test]
    fn objects_scalars_and_numbers() {
        let mut body = vec![BEGIN_OBJECT];
        body.extend(one_byte("id"));
        body.extend([INT32, 0x08]);
        body.extend(one_byte("neg"));
        body.extend([INT32, 0x03]);
        body.extend(one_byte("big"));
        body.extend([UINT32, 0xac, 0x02]);
        body.extend(one_byte("local_id"));
        body.push(DOUBLE);
        body.extend(145.0f64.to_le_bytes());
        body.extend(one_byte("half"));
        body.push(DOUBLE);
        body.extend(0.5f64.to_le_bytes());
        for (key, tag) in [("t", TRUE), ("f", FALSE), ("n", NULL), ("u", UNDEFINED)] {
            body.extend(one_byte(key));
            body.push(tag);
        }
        body.extend([END_OBJECT, 9]);
        let value = decode_record(&record(&body)).unwrap();
        assert_eq!(value, json!({"id": 4, "neg": -2, "big": 300, "local_id": 145, "half": 0.5, "t": true, "f": false, "n": null, "u": null}));
    }

    #[test]
    fn padding_before_two_byte_strings_is_skipped() {
        let mut body = vec![BEGIN_OBJECT];
        body.extend(one_byte("label"));
        body.extend([PADDING, TWO_BYTE_STRING, 4]);
        body.extend("中文".encode_utf16().flat_map(|unit| unit.to_le_bytes()));
        body.extend(one_byte("after"));
        body.extend(one_byte("ok"));
        body.extend([END_OBJECT, 2]);
        let value = decode_record(&record(&body)).unwrap();
        assert_eq!(value, json!({"label": "中文", "after": "ok"}));
    }

    #[test]
    fn latin1_arrays_references_and_trailer() {
        let mut body = vec![BEGIN_OBJECT];
        body.extend(one_byte("name"));
        body.extend([ONE_BYTE_STRING, 4, b'c', b'a', b'f', 0xe9]);
        body.extend(one_byte("ref"));
        body.push(BEGIN_OBJECT);
        body.extend(one_byte("id"));
        body.extend([INT32, 0x02, END_OBJECT, 1]);
        body.extend(one_byte("same"));
        body.extend([OBJECT_REFERENCE, 1]);
        body.extend(one_byte("list"));
        body.extend([BEGIN_DENSE_ARRAY, 2, INT32, 0x02, THE_HOLE, END_DENSE_ARRAY, 0, 2]);
        body.extend(one_byte("sparse"));
        body.extend([BEGIN_SPARSE_ARRAY, 5, INT32, 0x08]);
        body.extend(one_byte("x"));
        body.extend([END_SPARSE_ARRAY, 1, 5]);
        body.extend([END_OBJECT, 5]);
        // Blink version 21 carries a trailer offset before V8's version.
        let raw = [&[0x01, VERSION, 21, TRAILER_OFFSET][..], &[0; 12], &[VERSION, 15], &body].concat();
        let value = decode_record(&raw).unwrap();
        assert_eq!(value, json!({"name": "café", "ref": {"id": 1}, "same": {"id": 1}, "list": [1, null], "sparse": {"4": "x"}}));
    }

    #[test]
    fn snappy_wrapped_values() {
        let mut inner = vec![VERSION, 20, VERSION, 15, BEGIN_OBJECT];
        inner.extend(one_byte("k"));
        inner.extend(one_byte("v"));
        inner.extend([END_OBJECT, 1]);
        let packed = snap::raw::Encoder::new().compress_vec(&inner).unwrap();
        let raw = [&[0x01, VERSION, REQUIRES_PROCESSING, COMPRESSED_WITH_SNAPPY][..], &packed].concat();
        assert_eq!(decode_record(&raw).unwrap(), json!({"k": "v"}));
        assert!(decode_record(&[0x01, VERSION, REQUIRES_PROCESSING, REPLACE_WITH_BLOB, 0]).unwrap_err().contains("blob"));
    }

    #[test]
    fn unknown_tags_and_truncation_are_errors() {
        let mut body = vec![BEGIN_OBJECT];
        body.extend(one_byte("k"));
        body.push(b'Q');
        body.extend([END_OBJECT, 1]);
        assert!(decode_record(&record(&body)).unwrap_err().contains("0x51"));
        let mut cut = vec![BEGIN_OBJECT];
        cut.extend(one_byte("k"));
        assert!(decode_record(&record(&cut)).is_err());
        assert!(decode_record(&record(&[OBJECT_REFERENCE, 7])).is_err());
    }
}
