//! Byte-level encoding of the remoting protocol: big-endian base-128 varints
//! ("flex" ints) and the primitive readers/writers of `RemotingUtils`.
//!
//! Every read is bounds-checked and returns [`WireError`] instead of
//! panicking: the protocol is internal and changes between Roon builds, so
//! malformed input is an expected condition, not a bug.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WireError {
    #[error("unexpected end of data")]
    Eof,
    #[error("varint longer than 10 bytes")]
    VarintTooLong,
    #[error("invalid length {0}")]
    BadLength(i32),
}

/// Append a 32-bit flex int. Negative values (the `-1` "null" length) are
/// written as their uint32 bit pattern, like C#'s `(uint)i`.
pub fn put_flex_int(out: &mut Vec<u8>, value: i32) {
    put_flex_long(out, value as u32 as u64);
}

/// Append a 64-bit flex long (object ids).
pub fn put_flex_long(out: &mut Vec<u8>, mut value: u64) {
    let mut groups = [0u8; 10];
    let mut n = 0;
    loop {
        groups[n] = (value & 0x7f) as u8;
        n += 1;
        value >>= 7;
        if value == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(if i == 0 { groups[i] } else { 0x80 | groups[i] });
    }
}

/// Builder for argument blocks and request bodies.
#[derive(Default, Debug, Clone)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(bytes);
        self
    }

    pub fn flex_int(&mut self, v: i32) -> &mut Self {
        put_flex_int(&mut self.buf, v);
        self
    }

    pub fn flex_long(&mut self, v: u64) -> &mut Self {
        put_flex_long(&mut self.buf, v);
        self
    }

    /// `WriteString`: flexInt(utf8 length) + bytes.
    pub fn string(&mut self, s: &str) -> &mut Self {
        self.flex_int(s.len() as i32);
        self.raw(s.as_bytes())
    }

    /// A by-ref object argument is its object id.
    pub fn object_ref(&mut self, oid: u64) -> &mut Self {
        self.flex_long(oid)
    }

    pub fn enum_value(&mut self, v: i32) -> &mut Self {
        self.flex_int(v)
    }

    /// `IEnumerable<T>` of pre-encoded elements (e.g. inline structs):
    /// flexInt(bodyLen) + flexInt(count) + elements.
    pub fn collection(&mut self, elements: &[Vec<u8>]) -> &mut Self {
        let mut inner = Vec::new();
        put_flex_int(&mut inner, elements.len() as i32);
        for e in elements {
            inner.extend_from_slice(e);
        }
        self.flex_int(inner.len() as i32);
        self.raw(&inner)
    }

    /// `WriteSooid`: flexInt(len) + bytes.
    pub fn sooid(&mut self, bytes: &[u8]) -> &mut Self {
        self.flex_int(bytes.len() as i32);
        self.raw(bytes)
    }

    /// `IEnumerable<by-ref>`: flexInt(bodyLen) + flexInt(count) + flexLong(oid)*.
    /// Byte-for-byte confirmed against the official client's
    /// `Queue::RemoveItems` by the roon-api-reverse-engineering project.
    pub fn ref_collection(&mut self, oids: &[u64]) -> &mut Self {
        let mut inner = Vec::new();
        put_flex_int(&mut inner, oids.len() as i32);
        for &oid in oids {
            put_flex_long(&mut inner, oid);
        }
        self.flex_int(inner.len() as i32);
        self.raw(&inner)
    }
}

/// Encode an inline by-value struct (see `Session::inline_struct`).
pub fn inline_struct(type_id: u32, fields: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (idx, value) in fields {
        put_flex_int(&mut body, *idx as i32);
        body.extend_from_slice(value);
    }
    put_flex_int(&mut body, 0);
    let mut out = Vec::new();
    put_flex_long(&mut out, 1);
    put_flex_int(&mut out, type_id as i32);
    put_flex_int(&mut out, body.len() as i32);
    out.extend_from_slice(&body);
    out
}

/// Bounds-checked cursor over a received body.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }

    pub fn u8(&mut self) -> Result<u8, WireError> {
        let b = *self.buf.get(self.pos).ok_or(WireError::Eof)?;
        self.pos += 1;
        Ok(b)
    }

    fn varint(&mut self) -> Result<u64, WireError> {
        let mut num: u64 = 0;
        for _ in 0..10 {
            let b = self.u8()?;
            num = (num << 7) | u64::from(b & 0x7f);
            if b & 0x80 == 0 {
                return Ok(num);
            }
        }
        Err(WireError::VarintTooLong)
    }

    /// 32-bit flex int as the unsigned bit pattern.
    pub fn flex_uint(&mut self) -> Result<u32, WireError> {
        Ok(self.varint()? as u32)
    }

    /// `ReadInteger`: a flex int interpreted as signed (0xFFFFFFFF → -1).
    pub fn integer(&mut self) -> Result<i32, WireError> {
        Ok(self.flex_uint()? as i32)
    }

    pub fn flex_long(&mut self) -> Result<u64, WireError> {
        self.varint()
    }

    pub fn bool(&mut self) -> Result<bool, WireError> {
        Ok(self.u8()? != 0)
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if self.remaining() < n {
            return Err(WireError::Eof);
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn len_prefixed(&mut self) -> Result<Option<&'a [u8]>, WireError> {
        let len = self.integer()?;
        if len == -1 {
            return Ok(None);
        }
        if len < 0 {
            return Err(WireError::BadLength(len));
        }
        self.bytes(len as usize).map(Some)
    }

    /// `ReadString`; `None` for the null string.
    pub fn string(&mut self) -> Result<Option<String>, WireError> {
        Ok(self
            .len_prefixed()?
            .map(|b| String::from_utf8_lossy(b).into_owned()))
    }

    /// `ReadByteArray` / `ReadSooid` (length-prefixed raw bytes).
    pub fn byte_array(&mut self) -> Result<Option<Vec<u8>>, WireError> {
        Ok(self.len_prefixed()?.map(<[u8]>::to_vec))
    }

    pub fn double(&mut self) -> Result<f64, WireError> {
        let b = self.bytes(8)?;
        Ok(f64::from_le_bytes(b.try_into().map_err(|_| WireError::Eof)?))
    }

    pub fn float(&mut self) -> Result<f32, WireError> {
        let b = self.bytes(4)?;
        Ok(f32::from_le_bytes(b.try_into().map_err(|_| WireError::Eof)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_int(v: i32) -> Vec<u8> {
        let mut out = Vec::new();
        put_flex_int(&mut out, v);
        out
    }

    #[test]
    fn flex_int_matches_remoting_utils() {
        assert_eq!(enc_int(0), [0x00]);
        assert_eq!(enc_int(0x7f), [0x7f]);
        assert_eq!(enc_int(143), [0x81, 0x0f]);
        assert_eq!(enc_int(231), [0x81, 0x67]);
        assert_eq!(enc_int(-1), [0x8f, 0xff, 0xff, 0xff, 0x7f]);
    }

    #[test]
    fn flex_roundtrip() {
        for v in [0i32, 1, 127, 128, 16383, 16384, 1 << 21, i32::MAX, -1, -42] {
            let b = enc_int(v);
            assert_eq!(Reader::new(&b).integer().unwrap(), v);
        }
        for v in [0u64, 1, 300, u32::MAX as u64 + 7, u64::MAX] {
            let mut b = Vec::new();
            put_flex_long(&mut b, v);
            assert_eq!(Reader::new(&b).flex_long().unwrap(), v);
        }
    }

    #[test]
    fn reads_fail_cleanly() {
        assert_eq!(Reader::new(&[0x81]).integer(), Err(WireError::Eof));
        assert_eq!(Reader::new(&[0x05, b'a']).string(), Err(WireError::Eof));
        assert_eq!(Reader::new(&[0xff; 12]).flex_long(), Err(WireError::VarintTooLong));
        let mut null = Vec::new();
        put_flex_int(&mut null, -1);
        assert_eq!(Reader::new(&null).string(), Ok(None));
    }

    #[test]
    fn inline_struct_layout() {
        // type 3, member 1 = flexLong(300), terminator
        assert_eq!(inline_struct(3, &[(1, vec![0x82, 0x2c])]), [0x01, 0x03, 0x04, 0x01, 0x82, 0x2c, 0x00]);
    }

    #[test]
    fn ref_collection_layout() {
        let mut w = Writer::new();
        w.ref_collection(&[5, 300]);
        // body = count(2) + 05 + 82 2c  → 4 bytes
        assert_eq!(w.into_bytes(), [0x04, 0x02, 0x05, 0x82, 0x2c]);
    }
}
