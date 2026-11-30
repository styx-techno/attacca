//! Remoting frames: `[header] [flexInt rid?] [flexInt bodyLen] [body]`.
//!
//! Header bit 0x80 marks a response; on a response 0x40 means "final chunk"
//! and a request id always follows. On a request 0x40 means "expects a
//! response" and the request id follows; the low six bits are the command.

use crate::wire::{put_flex_int, Reader, WireError};

/// Client → server commands.
pub mod cmd {
    pub const PING: u8 = 1;
    pub const GETSVC: u8 = 2;
    pub const CALL: u8 = 3;
    pub const DEFTYPE: u8 = 5;
    pub const DEFMETHOD: u8 = 6;
}

/// Server → client pushes (requests from the server's side).
pub mod push {
    pub const PUSHOBJ: u8 = 3;
    pub const PUSHSTUB: u8 = 4;
    pub const UPDATEOBJ: u8 = 5;
    pub const DEFTYPE: u8 = 7;
}

/// Refuse absurd frames rather than buffering without bound.
const MAX_BODY: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub is_response: bool,
    /// Request command (meaningless on responses).
    pub cmd: u8,
    /// Present on responses and on requests that expect one.
    pub rid: Option<u32>,
    /// Responses only.
    pub is_final: bool,
    pub body: Vec<u8>,
}

pub fn encode_request(cmd: u8, rid: Option<u32>, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    match rid {
        Some(rid) => {
            out.push((cmd & 0x3f) | 0x40);
            put_flex_int(&mut out, rid as i32);
        }
        None => out.push(cmd & 0x3f),
    }
    put_flex_int(&mut out, body.len() as i32);
    out.extend_from_slice(body);
    out
}

pub fn encode_response(rid: u32, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0xc0];
    put_flex_int(&mut out, rid as i32);
    put_flex_int(&mut out, body.len() as i32);
    out.extend_from_slice(body);
    out
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame body of {0} bytes exceeds the limit")]
    TooLarge(usize),
    #[error(transparent)]
    Wire(#[from] WireError),
}

/// Incremental parser: feed socket reads, take complete frames out.
#[derive(Default)]
pub struct FrameParser {
    buf: Vec<u8>,
}

impl FrameParser {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Frame>, FrameError> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut consumed = 0;
        loop {
            match parse_one(&self.buf[consumed..])? {
                Some((frame, used)) => {
                    consumed += used;
                    frames.push(frame);
                }
                None => break,
            }
        }
        self.buf.drain(..consumed);
        Ok(frames)
    }
}

/// `Ok(None)` when the buffer holds only part of a frame.
fn parse_one(buf: &[u8]) -> Result<Option<(Frame, usize)>, FrameError> {
    let mut r = Reader::new(buf);
    let header = match r.u8() {
        Ok(b) => b,
        Err(_) => return Ok(None),
    };
    let incomplete = |e: WireError| match e {
        WireError::Eof => Ok(None),
        e => Err(FrameError::Wire(e)),
    };
    let is_response = header & 0x80 != 0;
    let has_rid = is_response || header & 0x40 != 0;
    let rid = if has_rid {
        match r.flex_uint() {
            Ok(v) => Some(v),
            Err(e) => return incomplete(e),
        }
    } else {
        None
    };
    let len = match r.flex_uint() {
        Ok(v) => v as usize,
        Err(e) => return incomplete(e),
    };
    if len > MAX_BODY {
        return Err(FrameError::TooLarge(len));
    }
    let header_len = buf.len() - r.remaining();
    let body = match r.bytes(len) {
        Ok(b) => b.to_vec(),
        Err(e) => return incomplete(e),
    };
    let frame = Frame {
        is_response,
        cmd: header & 0x3f,
        rid,
        is_final: is_response && header & 0x40 != 0,
        body,
    };
    Ok(Some((frame, header_len + len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_split_and_coalesced() {
        let a = encode_request(cmd::CALL, Some(300), b"hello");
        let b = encode_request(cmd::DEFMETHOD, None, &[1, 2, 3]);
        let c = encode_response(7, b"ok");
        let all: Vec<u8> = [a.clone(), b, c].concat();

        // One byte at a time must yield the same frames as one big read.
        let mut p = FrameParser::default();
        let mut frames = Vec::new();
        for byte in &all {
            frames.extend(p.push(std::slice::from_ref(byte)).unwrap());
        }
        let mut p2 = FrameParser::default();
        assert_eq!(p2.push(&all).unwrap(), frames);

        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].cmd, cmd::CALL);
        assert_eq!(frames[0].rid, Some(300));
        assert_eq!(frames[0].body, b"hello");
        assert!(!frames[0].is_response);
        assert_eq!(frames[1].rid, None);
        assert!(frames[2].is_response && frames[2].is_final);
        assert_eq!(frames[2].rid, Some(7));
    }

    #[test]
    fn captured_connect_request_header() {
        // SENDMSG (7) expecting a response, rid 1, body length 231.
        let f = encode_request(7, Some(1), &[0u8; 231]);
        assert_eq!(&f[..4], &[0x47, 0x01, 0x81, 0x67]);
    }
}
