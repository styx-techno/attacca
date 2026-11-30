//! The `ROON`-magic handshake and the DistributedBroker `ConnectRequest`
//! that precede remoting frames on TCP 9332.
//!
//! ```text
//! C → S  ROON 01 04 <server broker id:16> <client broker id:16>
//! S → C  ROON 01 80
//! C → S  ROON 01 02
//! S → C  ROON 01 82 <session id:16>
//! C → S  ConnectRequest (a SENDMSG frame)
//! S → C  ConnectResponse … then remoting frames
//! ```

use crate::frame::encode_request;

pub const MAGIC: &[u8; 4] = b"ROON";
pub const ACK_LEN: usize = 6;
pub const SESSION_LEN: usize = 22;

/// What the official client sent when the protocol was captured (2026-07).
/// The Core matches it against its own build; if Roon bumps it, the
/// connection fails and the experimental features switch themselves off.
pub const PROTOCOL_VERSION: &str = "28";
pub const PROTOCOL_HASH: &str = "aaedd22e2e6e452231e74dd309ffb9d27a9751ed";
pub const CLIENT_BRANCH: &str = "production";

pub fn hello(server_broker_id: &[u8; 16], client_broker_id: &[u8; 16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(38);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[0x01, 0x04]);
    out.extend_from_slice(server_broker_id);
    out.extend_from_slice(client_broker_id);
    out
}

pub fn protocol_request() -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&[0x01, 0x02]);
    out
}

/// A message field: `len, tag, name, value` where `len` counts the tag byte,
/// the name-length byte, the name, the value and a 4-byte trailer the
/// captured messages always account for. Names are < 128 bytes.
fn field(out: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
    let len = 2 + name.len() + value.len() + 4;
    crate::wire::put_flex_int(out, len as i32);
    out.push(tag);
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(value);
}

fn string_field(out: &mut Vec<u8>, name: &str, value: &str) {
    let mut v = (value.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(value.as_bytes());
    field(out, 0x81, name, &v);
}

/// The `Sooloos.Msg.DistributedBroker.ConnectRequest` frame. With
/// `client_name = "HQ-00452"` this reproduces the captured template
/// byte-for-byte (see the test), so the layout is known-good.
pub fn connect_request(client_broker_id: &[u8; 16], client_name: &str) -> Vec<u8> {
    let mut body = vec![0x00, 0x00, 0x00, 0x01, 0x00, 0x01];
    let type_name = "Sooloos.Msg.DistributedBroker.ConnectRequest";
    body.push(type_name.len() as u8);
    body.extend_from_slice(type_name.as_bytes());
    field(&mut body, 0x84, "ClientBrokerId", client_broker_id);
    string_field(&mut body, "ClientBrokerName", client_name);
    string_field(&mut body, "ProtocolVersion", PROTOCOL_VERSION);
    string_field(&mut body, "ProtocolHash", PROTOCOL_HASH);
    string_field(&mut body, "ClientBranch", CLIENT_BRANCH);
    body.extend_from_slice(&[0x05, 0x03, 0x05, 0x03]);
    encode_request(7, Some(1), &body)
}

/// Turn a SOOD `unique_id` (textual UUID) into the 16 wire bytes of the
/// server broker id: .NET `Guid` order, i.e. the first three groups are
/// byte-reversed and the last two kept.
pub fn broker_id_from_uuid(text: &str) -> Option<[u8; 16]> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, byte) in b.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    b[0..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    Some(b)
}

/// Parse 32 hex characters (an override given verbatim in wire order).
pub fn broker_id_from_hex(text: &str) -> Option<[u8; 16]> {
    let text = text.trim();
    if text.len() != 32 {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, byte) in b.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = "470181670000000100012c536f6f6c6f6f732e4d73672e446973747269627574656442726f6b65722e436f6e6e6563745265717565737424840e436c69656e7442726f6b65724964XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX228110436c69656e7442726f6b65724e616d650000000848512d30303435321b810f50726f746f636f6c56657273696f6e0000000232383e810c50726f746f636f6c48617368000000286161656464323265326536653435323233316537346464333039666662396432376139373531656420810c436c69656e744272616e63680000000a70726f64756374696f6e05030503";

    #[test]
    fn connect_request_matches_captured_template() {
        let id = [0xabu8; 16];
        let expected = TEMPLATE.replace("XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX", &"ab".repeat(16));
        let expected = broker_hex_decode(&expected);
        assert_eq!(connect_request(&id, "HQ-00452"), expected);
    }

    #[test]
    fn connect_request_with_own_name_is_consistent() {
        let f = connect_request(&[0; 16], "Attacca");
        // header + rid + 2-byte length, then the body
        let mut p = crate::frame::FrameParser::default();
        let frames = p.push(&f).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].body.len(), 230);
    }

    #[test]
    fn uuid_to_dotnet_guid_order() {
        let b = broker_id_from_uuid("01234567-89ab-cdef-0123-456789abcdef").unwrap();
        assert_eq!(b, broker_hex_decode("67452301ab89efcd0123456789abcdef")[..]);
        assert!(broker_id_from_uuid("not-a-uuid").is_none());
    }

    fn broker_hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
