//! **Experimental** client for Roon's internal desktop protocol
//! (`Sooloos.Broker.Remoting`, binary, TCP 9332).
//!
//! Attacca talks to Roon through the official extension API. This crate is
//! the opt-in escape hatch for what that API cannot do, starting with queue
//! editing. The protocol is internal to Roon: it is undocumented, changes
//! between Roon releases without notice, and Roon Labs does not support
//! third-party use of it. Everything here therefore
//!
//! - stays off unless the user enables it,
//! - verifies the Core looks as expected before offering anything, and
//!   switches itself off otherwise (the official API keeps working),
//! - writes only; what the UI shows still comes from the official API.
//!
//! Protocol knowledge comes from Arthur Soares'
//! [roon-api-reverse-engineering](https://github.com/arthursoares/roon-api-reverse-engineering)
//! (MIT), ported to Rust.

pub mod editor;
pub mod favorites;
pub mod frame;
pub mod graph;
pub mod handshake;
pub mod metadata;
pub mod playlists;
pub mod queue;
pub mod radio;
pub mod session;
pub mod signal_path;
pub mod tags;
pub mod wire;

pub use editor::{Editor, Event, Op, Status, Target};
pub use queue::Placement;
pub use session::{Error, Session};

/// The server broker id for a Core, from its SOOD `unique_id` (which the
/// official API also reports as the core id). `ATTACCA_BROKER_ID` (32 hex
/// characters, wire order) overrides it for debugging.
pub fn server_broker_id(core_id: &str) -> Option<[u8; 16]> {
    if let Ok(v) = std::env::var("ATTACCA_BROKER_ID") {
        if let Some(id) = handshake::broker_id_from_hex(&v) {
            return Some(id);
        }
        tracing::warn!("ATTACCA_BROKER_ID is not 32 hex characters; ignoring it");
    }
    handshake::broker_id_from_uuid(core_id)
}

/// Hex of the first `max` bytes, for trace logs.
pub(crate) fn hex_preview(bytes: &[u8], max: usize) -> String {
    let mut s: String = bytes.iter().take(max).map(|b| format!("{b:02x}")).collect();
    if bytes.len() > max {
        s.push('…');
    }
    s
}
