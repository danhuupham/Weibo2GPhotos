//! Google Photos RPC wire protocol, transport, gating, backend trait, and high-level client.

pub mod backend;
pub mod client;
pub mod gate;
mod library_masks;
pub mod protocol;
pub mod search_proto;
pub mod transport;
