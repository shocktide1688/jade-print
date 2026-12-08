//! Wire protocol codec for the hiprint client.
//!
//! Split out from the rest of the app so it can be unit-tested without a
//! webview, a socket, or a platform printing stack.
//!
//! * [`engineio`] — Engine.IO v3 and v4 framing, handshake, ping/pong
//! * [`socketio`] — Socket.IO packets, namespaces, ack ids, binary attachments

pub mod engineio;
pub mod error;
pub mod ipp;
pub mod socketio;

pub use error::{ProtoError, Result};
pub use ipp::{IppError};
