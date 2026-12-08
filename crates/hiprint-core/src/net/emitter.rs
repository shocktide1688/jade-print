//! The one thing the event layer needs from a connection: the ability to emit.
//!
//! The local server hands out a [`SessionCtx`] and the transit client a
//! [`ClientCtx`]. Both queue frames into an [`Outbox`] drained by whichever
//! transport owns the connection, so the event logic can be written once
//! against this trait and reused by both sides.

use super::client::ClientCtx;
use super::session::{Outbox, SessionCtx};
use hiprint_proto::socketio::{self, Packet as SiPacket, Value};

pub trait Emitter {
    /// The socket.io session id, used for `socketId` in log rows.
    fn sid(&self) -> &str;

    fn outbox(&self) -> &Outbox;

    /// Emit an event. Binary values inside `args` become socket.io attachments.
    fn emit(&self, name: &str, args: Vec<Value>) {
        self.emit_packet(SiPacket::Event {
            ns: socketio::DEFAULT_NS.to_string(),
            ack: None,
            name: name.to_string(),
            args,
        });
    }

    /// Emit a packet. Synchronous, so emit order is preserved — which
    /// `successs` before `success` depends on.
    fn emit_packet(&self, packet: SiPacket) {
        let outbox = self.outbox();
        if outbox.is_closed() {
            return;
        }
        let encoded = packet.encode();
        outbox.push(hiprint_proto::engineio::Packet::Message(
            hiprint_proto::engineio::Payload::Text(encoded.header),
        )
        .encode());
        for attachment in encoded.attachments {
            outbox.push(
                hiprint_proto::engineio::Packet::Message(
                    hiprint_proto::engineio::Payload::Binary(attachment),
                )
                .encode(),
            );
        }
    }
}

impl Emitter for SessionCtx {
    fn sid(&self) -> &str {
        &self.sid
    }

    fn outbox(&self) -> &Outbox {
        &self.outbox
    }
}

impl Emitter for ClientCtx {
    fn sid(&self) -> &str {
        &self.sid
    }

    fn outbox(&self) -> &Outbox {
        &self.outbox
    }
}
