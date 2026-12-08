//! Wire format between Bento and `bento-keychain-helper`, protocol version 1.
//!
//! This file is compiled into both programs (Bento includes it with `#[path]`). The helper is
//! built and signed once and its bytes are pinned (see keychain-helper/README.md), so this
//! format must never change in place: a new format needs a new [`MAGIC`] and a new helper.
//!
//! Every message is one frame: `MAGIC` (4 bytes), a kind byte, the payload length (u32, big
//! endian, at most [`MAX_PAYLOAD`]) and the payload. A request's kind is an [`Op`], a
//! response's kind a [`Status`]. The payload is opaque bytes: the helper never looks inside
//! what Bento stores, so Bento can change its own data without touching the helper.

use std::io::{self, Read, Write};

pub const VERSION: u32 = 1;
pub const MAGIC: [u8; 4] = *b"BKH1";
/// Largest payload either side accepts (the whole vault item).
pub const MAX_PAYLOAD: usize = 1 << 20;
/// What a [`Op::Version`] answer starts with.
pub const HELLO: &[u8] = b"bento-keychain-helper/1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Handshake: answers [`HELLO`]. Sent first, it proves the helper started and accepted Bento.
    Version,
    /// The item's data.
    Read,
    /// Creates the item or replaces its data (payload: the new data, not empty).
    Write,
    /// Removes the item.
    Delete,
}

impl Op {
    pub fn byte(self) -> u8 {
        match self {
            Op::Version => b'V',
            Op::Read => b'R',
            Op::Write => b'W',
            Op::Delete => b'D',
        }
    }

    pub fn from_byte(byte: u8) -> Option<Op> {
        Some(match byte {
            b'V' => Op::Version,
            b'R' => Op::Read,
            b'W' => Op::Write,
            b'D' => Op::Delete,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// There is no item (Read/Delete).
    NotFound,
    /// The process that started the helper is not a signed Bento; nothing else is answered.
    CallerRejected,
    /// The request was not valid protocol 1; the helper stops.
    BadRequest,
    /// The keychain returned an error; payload: the OSStatus (i32, big endian).
    Keychain,
}

impl Status {
    pub fn byte(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::NotFound => 1,
            Status::CallerRejected => 2,
            Status::BadRequest => 3,
            Status::Keychain => 4,
        }
    }

    pub fn from_byte(byte: u8) -> Option<Status> {
        Some(match byte {
            0 => Status::Ok,
            1 => Status::NotFound,
            2 => Status::CallerRejected,
            3 => Status::BadRequest,
            4 => Status::Keychain,
            _ => return None,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub op: Op,
    pub payload: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    pub status: Status,
    pub payload: Vec<u8>,
}

impl Response {
    pub fn ok(payload: Vec<u8>) -> Response {
        Response { status: Status::Ok, payload }
    }

    pub fn bare(status: Status) -> Response {
        Response { status, payload: Vec::new() }
    }

    pub fn keychain(code: i32) -> Response {
        Response { status: Status::Keychain, payload: code.to_be_bytes().to_vec() }
    }

    /// The OSStatus of a [`Status::Keychain`] answer.
    pub fn keychain_code(&self) -> Option<i32> {
        match (self.status, <[u8; 4]>::try_from(self.payload.as_slice())) {
            (Status::Keychain, Ok(bytes)) => Some(i32::from_be_bytes(bytes)),
            _ => None,
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn write_frame(writer: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "payload too large"));
    }
    let mut frame = Vec::with_capacity(9 + payload.len());
    frame.extend_from_slice(&MAGIC);
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    writer.write_all(&frame)?;
    writer.flush()
}

/// One frame, or `None` at a clean end of stream (nothing read).
fn read_frame(reader: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 9];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => filled += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    if header[..4] != MAGIC {
        return Err(invalid("not protocol 1"));
    }
    let length = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as usize;
    if length > MAX_PAYLOAD {
        return Err(invalid("payload too large"));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload)?;
    Ok(Some((header[4], payload)))
}

pub fn write_request(writer: &mut impl Write, op: Op, payload: &[u8]) -> io::Result<()> {
    check_request(op, payload).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
    write_frame(writer, op.byte(), payload)
}

fn check_request(op: Op, payload: &[u8]) -> io::Result<()> {
    match (op, payload.is_empty()) {
        (Op::Write, false) | (Op::Version | Op::Read | Op::Delete, true) => Ok(()),
        (Op::Write, true) => Err(invalid("write needs data")),
        _ => Err(invalid("unexpected payload")),
    }
}

/// The next request, or `None` when Bento closed its end.
pub fn read_request(reader: &mut impl Read) -> io::Result<Option<Request>> {
    let Some((kind, payload)) = read_frame(reader)? else { return Ok(None) };
    let op = Op::from_byte(kind).ok_or_else(|| invalid("unknown operation"))?;
    check_request(op, &payload)?;
    Ok(Some(Request { op, payload }))
}

pub fn write_response(writer: &mut impl Write, response: &Response) -> io::Result<()> {
    write_frame(writer, response.status.byte(), &response.payload)
}

pub fn read_response(reader: &mut impl Read) -> io::Result<Response> {
    let (kind, payload) = read_frame(reader)?.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    let status = Status::from_byte(kind).ok_or_else(|| invalid("unknown status"))?;
    let response = Response { status, payload };
    if status == Status::Keychain && response.keychain_code().is_none() {
        return Err(invalid("keychain status without a code"));
    }
    Ok(response)
}

/// Sends one request and reads its answer.
pub fn exchange<S: Read + Write>(stream: &mut S, op: Op, payload: &[u8]) -> io::Result<Response> {
    write_request(stream, op, payload)?;
    read_response(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, kind, payload).unwrap();
        bytes
    }

    #[test]
    fn requests_round_trip() {
        for (op, payload) in [(Op::Version, &b""[..]), (Op::Read, b""), (Op::Write, b"{\"h1\":\"pw\"}"), (Op::Delete, b"")] {
            let mut bytes = Vec::new();
            write_request(&mut bytes, op, payload).unwrap();
            assert_eq!(&bytes[..4], b"BKH1");
            assert_eq!(bytes.len(), 9 + payload.len());
            let mut cursor = Cursor::new(bytes);
            assert_eq!(read_request(&mut cursor).unwrap(), Some(Request { op, payload: payload.to_vec() }));
            assert_eq!(read_request(&mut cursor).unwrap(), None, "clean end of stream");
        }
    }

    #[test]
    fn responses_round_trip() {
        for response in [Response::ok(b"data".to_vec()), Response::ok(Vec::new()), Response::bare(Status::NotFound),
            Response::bare(Status::CallerRejected), Response::bare(Status::BadRequest), Response::keychain(-25293)] {
            let mut bytes = Vec::new();
            write_response(&mut bytes, &response).unwrap();
            assert_eq!(read_response(&mut Cursor::new(bytes)).unwrap(), response);
        }
        assert_eq!(Response::keychain(-128).keychain_code(), Some(-128));
        assert_eq!(Response::ok(vec![0; 4]).keychain_code(), None);
    }

    #[test]
    fn the_format_is_fixed() {
        // The pinned helper speaks exactly these bytes; changing them breaks it.
        let mut bytes = Vec::new();
        write_request(&mut bytes, Op::Write, b"ab").unwrap();
        assert_eq!(bytes, b"BKH1W\x00\x00\x00\x02ab");
        let mut bytes = Vec::new();
        write_response(&mut bytes, &Response::keychain(-25300)).unwrap();
        assert_eq!(bytes, [b'B', b'K', b'H', b'1', 4, 0, 0, 0, 4, 0xff, 0xff, 0x9d, 0x2c]);
        assert_eq!(HELLO, b"bento-keychain-helper/1");
    }

    #[test]
    fn oversized_payloads_are_refused_both_ways() {
        let big = vec![b'x'; MAX_PAYLOAD + 1];
        assert!(write_request(&mut Vec::new(), Op::Write, &big).is_err());
        assert!(write_response(&mut Vec::new(), &Response::ok(big)).is_err());
        let mut header = MAGIC.to_vec();
        header.push(b'W');
        header.extend_from_slice(&((MAX_PAYLOAD + 1) as u32).to_be_bytes());
        // No allocation of the claimed size: refused from the header alone.
        assert_eq!(read_request(&mut Cursor::new(header)).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let exact = vec![b'x'; MAX_PAYLOAD];
        let mut bytes = Vec::new();
        write_request(&mut bytes, Op::Write, &exact).unwrap();
        assert_eq!(read_request(&mut Cursor::new(bytes)).unwrap().unwrap().payload.len(), MAX_PAYLOAD);
    }

    #[test]
    fn malformed_requests_are_errors() {
        let mut wrong_magic = frame(b'R', b"");
        wrong_magic[3] = b'2';
        assert!(read_request(&mut Cursor::new(wrong_magic)).is_err());
        assert!(read_request(&mut Cursor::new(frame(b'X', b""))).is_err(), "unknown op");
        assert!(read_request(&mut Cursor::new(frame(b'W', b""))).is_err(), "write without data");
        assert!(read_request(&mut Cursor::new(frame(b'R', b"x"))).is_err(), "read with data");
        assert!(write_request(&mut Vec::new(), Op::Delete, b"x").is_err());
        let truncated = frame(b'W', b"abcdef");
        assert!(read_request(&mut Cursor::new(&truncated[..7])).is_err(), "cut inside the header");
        assert!(read_request(&mut Cursor::new(&truncated[..12])).is_err(), "cut inside the payload");
    }

    #[test]
    fn malformed_responses_are_errors() {
        assert!(read_response(&mut Cursor::new(Vec::new())).is_err(), "no answer at all");
        assert!(read_response(&mut Cursor::new(frame(9, b""))).is_err(), "unknown status");
        assert!(read_response(&mut Cursor::new(frame(4, b"ab"))).is_err(), "keychain status needs a code");
    }

    #[test]
    fn exchange_writes_then_reads() {
        struct Duplex { input: Cursor<Vec<u8>>, output: Vec<u8> }
        impl Read for Duplex { fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> { self.input.read(buf) } }
        impl Write for Duplex {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> { self.output.write(buf) }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let mut answer = Vec::new();
        write_response(&mut answer, &Response::bare(Status::NotFound)).unwrap();
        let mut duplex = Duplex { input: Cursor::new(answer), output: Vec::new() };
        assert_eq!(exchange(&mut duplex, Op::Read, b"").unwrap(), Response::bare(Status::NotFound));
        assert_eq!(duplex.output, b"BKH1R\x00\x00\x00\x00");
    }
}
