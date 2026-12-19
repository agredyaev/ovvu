//! Quick codec and optional WebSocket transport over caller-owned streams.

pub mod codec;
#[cfg(feature = "quick-ws")]
pub mod ws;
