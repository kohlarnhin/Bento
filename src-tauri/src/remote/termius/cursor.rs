//! A bounds-checked byte cursor shared by the LevelDB, IndexedDB and structured-clone readers.
//!
//! Every read reports where it ran out instead of panicking: these bytes come from another
//! application's files, so a short or odd record is an error to report, never a crash.

#[derive(Clone)]
pub struct Cursor<'a> {
    bytes: &'a [u8],
    pub pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Cursor { bytes, pos: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.bytes[self.pos.min(self.bytes.len())..]
    }

    pub fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    pub fn byte(&mut self) -> Result<u8, String> {
        let value = *self.bytes.get(self.pos).ok_or_else(|| format!("数据在第 {} 字节处意外结束", self.pos))?;
        self.pos += 1;
        Ok(value)
    }

    pub fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(len).filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| format!("数据不完整：第 {} 字节处需要 {len} 字节，只剩 {}", self.pos, self.remaining()))?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// LevelDB / protobuf style base-128 varint, least significant group first.
    pub fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(format!("变长整数过长（第 {} 字节）", self.pos))
    }

    pub fn varint_len(&mut self) -> Result<usize, String> {
        let value = self.varint()?;
        usize::try_from(value).ok().filter(|len| *len <= self.remaining())
            .ok_or_else(|| format!("长度 {value} 超出剩余数据（第 {} 字节）", self.pos))
    }

    pub fn u32_le(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64_le(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }

    pub fn f64_le(&mut self) -> Result<f64, String> {
        Ok(f64::from_bits(self.u64_le()?))
    }
}

/// CRC-32C (Castagnoli), the checksum LevelDB puts on table blocks and log records.
pub fn crc32c(parts: &[&[u8]]) -> u32 {
    const fn table() -> [u32; 256] {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    }
    static TABLE: [u32; 256] = table();
    let mut crc = !0u32;
    for part in parts {
        for byte in *part {
            crc = TABLE[((crc ^ u32::from(*byte)) & 0xff) as usize] ^ (crc >> 8);
        }
    }
    !crc
}

/// LevelDB stores checksums "masked" so a CRC of data that itself holds CRCs stays well mixed.
pub fn unmask_crc(masked: u32) -> u32 {
    let rot = masked.wrapping_sub(0xa282_ead8);
    rot.rotate_left(15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_and_bounds() {
        let mut c = Cursor::new(&[0x96, 0x01, 0x05, 0xff]);
        assert_eq!(c.varint().unwrap(), 150);
        assert_eq!(c.varint().unwrap(), 5);
        assert!(c.varint().is_err(), "an unterminated varint is an error");
        assert!(Cursor::new(&[1, 2]).take(3).is_err());
        assert!(Cursor::new(&[9]).varint_len().is_err(), "a length beyond the data is refused");
    }

    #[test]
    fn crc32c_matches_the_reference_value() {
        // RFC 3720 B.4: 32 bytes of zeros.
        assert_eq!(crc32c(&[&[0u8; 32]]), 0x8a91_36aa);
        assert_eq!(crc32c(&[b"123456789"]), 0xe306_9283);
        let crc = crc32c(&[b"abc"]);
        let masked = (crc.rotate_right(15)).wrapping_add(0xa282_ead8);
        assert_eq!(unmask_crc(masked), crc);
    }
}
