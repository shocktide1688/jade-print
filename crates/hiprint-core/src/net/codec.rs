//! Reassembly of socket.io packets that span multiple engine.io frames.
//!
//! A `BINARY_EVENT` arrives as a text header declaring how many attachments
//! follow, then that many binary frames. The polling transport delivers the
//! whole batch in one HTTP body while the websocket delivers frames one at a
//! time, so both go through this state machine.

use hiprint_proto::engineio::{Packet as EiPacket, Payload};
use hiprint_proto::socketio::{self, Decoded, Packet as SiPacket};
use hiprint_proto::Result;

#[derive(Debug)]
pub enum Fed {
    /// A complete socket.io packet.
    SocketIo(SiPacket),
    /// An engine.io control packet (ping, pong, upgrade, close, noop, open).
    Engine(EiPacket),
    /// An attachment arrived but the packet is still incomplete.
    AttachmentPending,
}

#[derive(Default)]
pub struct Reassembler {
    pending: Option<(Decoded, Vec<Vec<u8>>)>,
}

impl Reassembler {
    pub fn new() -> Self {
        Reassembler::default()
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Feed one engine.io frame.
    pub fn feed(&mut self, frame: Payload) -> Result<Fed> {
        let packet = EiPacket::decode(&frame)?;
        match packet {
            EiPacket::Message(Payload::Text(text)) => {
                if self.pending.is_some() {
                    // A new header while attachments are outstanding means the
                    // client is out of sync; drop the half-built packet rather
                    // than mis-associating its attachments.
                    self.pending = None;
                }
                let decoded = socketio::decode(&text)?;
                if decoded.attachment_count == 0 {
                    return Ok(Fed::SocketIo(decoded.resolve(Vec::new())?));
                }
                self.pending = Some((decoded, Vec::new()));
                Ok(Fed::AttachmentPending)
            }
            EiPacket::Message(Payload::Binary(bytes)) => {
                let Some((decoded, mut collected)) = self.pending.take() else {
                    // A binary frame with no header outstanding is not something
                    // socket.io produces; ignore it.
                    return Ok(Fed::AttachmentPending);
                };
                collected.push(bytes);
                if collected.len() < decoded.attachment_count {
                    self.pending = Some((decoded, collected));
                    return Ok(Fed::AttachmentPending);
                }
                Ok(Fed::SocketIo(decoded.resolve(collected)?))
            }
            other => Ok(Fed::Engine(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hiprint_proto::socketio::Value;

    #[test]
    fn plain_event_passes_straight_through() {
        let mut r = Reassembler::new();
        let frame = Payload::Text(r#"4"#.to_string() + r#"2["news",{"a":1}]"#);
        match r.feed(frame).unwrap() {
            Fed::SocketIo(SiPacket::Event { name, args, .. }) => {
                assert_eq!(name, "news");
                assert_eq!(args.len(), 1);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(!r.is_pending());
    }

    #[test]
    fn binary_event_collects_attachments_across_frames() {
        let mut r = Reassembler::new();
        let header = Payload::Text(
            r#"451-["ev",{"_placeholder":true,"num":0}]"#.to_string(),
        );
        assert!(matches!(r.feed(header).unwrap(), Fed::AttachmentPending));
        assert!(r.is_pending());

        let attachment = Payload::Binary(vec![1, 2, 3]);
        match r.feed(attachment).unwrap() {
            Fed::SocketIo(SiPacket::Event { name, args, .. }) => {
                assert_eq!(name, "ev");
                assert_eq!(args[0], Value::Binary(vec![1, 2, 3]));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(!r.is_pending());
    }

    #[test]
    fn base64_attachment_from_polling_is_accepted() {
        // Polling without binary support delivers attachments as `b<base64>`.
        let mut r = Reassembler::new();
        let header = Payload::Text(r#"451-["ev",{"_placeholder":true,"num":0}]"#.into());
        r.feed(header).unwrap();
        let b64 = Payload::Text(format!("b{}", base64_encode(&[7, 8])));
        match r.feed(b64).unwrap() {
            Fed::SocketIo(SiPacket::Event { args, .. }) => {
                assert_eq!(args[0], Value::Binary(vec![7, 8]));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn engine_control_packets_are_reported() {
        let mut r = Reassembler::new();
        assert!(matches!(
            r.feed(Payload::Text("2".into())).unwrap(),
            Fed::Engine(EiPacket::Ping(None))
        ));
        assert!(matches!(
            r.feed(Payload::Text("3probe".into())).unwrap(),
            Fed::Engine(EiPacket::Pong(Some(_)))
        ));
    }

    #[test]
    fn header_during_pending_attachments_drops_the_stale_packet() {
        let mut r = Reassembler::new();
        r.feed(Payload::Text(r#"451-["a",{"_placeholder":true,"num":0}]"#.into()))
            .unwrap();
        // A fresh header arrives before the attachment: the old packet is void.
        r.feed(Payload::Text(r#"42["b"]"#.into())).unwrap();
        assert!(!r.is_pending());
    }

    fn base64_encode(bytes: &[u8]) -> String {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;
        STANDARD.encode(bytes)
    }
}
