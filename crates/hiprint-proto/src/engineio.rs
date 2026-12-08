//! Engine.IO v3 / v4 wire protocol.
//!
//! The local hiprint server must accept both protocol versions because the
//! installed base of `vue-plugin-hiprint` spans socket.io-client 2.x (EIO3)
//! through 4.x (EIO4). The two differ in three ways that matter here:
//!
//! | | EIO3 (socket.io 2.x) | EIO4 (socket.io 3.x/4.x) |
//! |---|---|---|
//! | polling payload framing | `<utf16_len>:<packet>` repeated | packets joined by `\x1e` |
//! | ping direction | client sends `2`, server answers `3` | server sends `2`, client answers `3` |
//! | open packet | no `maxPayload` field | includes `maxPayload` |
//!
//! Binary message packets carry no type prefix on the wire: a binary frame *is*
//! a message packet. Over polling without binary support they degrade to the
//! string `b<base64>`.

use crate::error::{ProtoError, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;

/// Engine.IO protocol version, decided by the client's `EIO` query parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V3,
    V4,
}

impl Version {
    /// Parse the `EIO` query parameter. Anything we do not recognise is
    /// rejected by the caller; we only claim support for 3 and 4.
    pub fn from_query(value: &str) -> Option<Version> {
        match value {
            "3" => Some(Version::V3),
            "4" => Some(Version::V4),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Version::V3 => "3",
            Version::V4 => "4",
        }
    }
}

/// A message packet body: Socket.IO packets are text, attachments are binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Text(String),
    Binary(Vec<u8>),
}

impl Payload {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Payload::Text(s) => Some(s),
            Payload::Binary(_) => None,
        }
    }

    pub fn as_binary(&self) -> Option<&[u8]> {
        match self {
            Payload::Text(_) => None,
            Payload::Binary(b) => Some(b),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// `0` — handshake, JSON body
    Open(String),
    /// `1`
    Close,
    /// `2` — carries `Some("probe")` during a websocket upgrade probe
    Ping(Option<String>),
    /// `3` — carries `Some("probe")` as the probe reply
    Pong(Option<String>),
    /// `4` — the body is a Socket.IO packet (text) or a raw attachment (binary)
    Message(Payload),
    /// `5`
    Upgrade,
    /// `6`
    Noop,
}

impl Packet {
    /// Encode to a single wire frame.
    pub fn encode(&self) -> Payload {
        match self {
            Packet::Open(body) => Payload::Text(format!("0{body}")),
            Packet::Close => Payload::Text("1".into()),
            Packet::Ping(None) => Payload::Text("2".into()),
            Packet::Ping(Some(d)) => Payload::Text(format!("2{d}")),
            Packet::Pong(None) => Payload::Text("3".into()),
            Packet::Pong(Some(d)) => Payload::Text(format!("3{d}")),
            Packet::Message(Payload::Text(t)) => Payload::Text(format!("4{t}")),
            // Binary message packets go out raw: no type prefix on the wire.
            Packet::Message(Payload::Binary(b)) => Payload::Binary(b.clone()),
            Packet::Upgrade => Payload::Text("5".into()),
            Packet::Noop => Payload::Text("6".into()),
        }
    }

    /// Decode a single wire frame.
    pub fn decode(frame: &Payload) -> Result<Packet> {
        match frame {
            // A binary frame is always a message packet carrying an attachment.
            Payload::Binary(b) => Ok(Packet::Message(Payload::Binary(b.clone()))),
            Payload::Text(s) => {
                // Base64 fallback used by polling transports without binary support.
                if let Some(rest) = s.strip_prefix('b') {
                    let bytes = B64
                        .decode(rest)
                        .map_err(|e| ProtoError::Base64(e.to_string()))?;
                    return Ok(Packet::Message(Payload::Binary(bytes)));
                }
                let mut chars = s.chars();
                let ty = chars.next().ok_or(ProtoError::Empty)?;
                let rest: String = chars.collect();
                match ty {
                    '0' => Ok(Packet::Open(rest)),
                    '1' => Ok(Packet::Close),
                    '2' => Ok(Packet::Ping(non_empty(rest))),
                    '3' => Ok(Packet::Pong(non_empty(rest))),
                    '4' => Ok(Packet::Message(Payload::Text(rest))),
                    '5' => Ok(Packet::Upgrade),
                    '6' => Ok(Packet::Noop),
                    other => Err(ProtoError::UnknownType(other)),
                }
            }
        }
    }
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// The handshake body sent in the open packet.
///
/// `maxPayload` is EIO4-only; emitting it to an EIO3 client is harmless but we
/// keep the two shapes separate so the byte-for-byte output matches what
/// socket.io v3 produces.
#[derive(Debug, Clone)]
pub struct Handshake {
    pub sid: String,
    pub upgrades: Vec<String>,
    pub ping_interval: u32,
    pub ping_timeout: u32,
    pub max_payload: Option<u64>,
}

impl Handshake {
    pub fn to_json(&self, version: Version) -> String {
        let upgrades = serde_json::to_string(&self.upgrades).unwrap_or_else(|_| "[]".into());
        let mut out = format!(
            r#"{{"sid":{},"upgrades":{},"pingInterval":{},"pingTimeout":{}"#,
            json_string(&self.sid),
            upgrades,
            self.ping_interval,
            self.ping_timeout
        );
        if version == Version::V4 {
            if let Some(max) = self.max_payload {
                out.push_str(&format!(r#","maxPayload":{max}"#));
            }
        }
        out.push('}');
        out
    }
}

fn json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Encode a batch of packets into a single polling HTTP body.
pub fn encode_payload(version: Version, packets: &[Packet]) -> String {
    let frames: Vec<Payload> = packets.iter().map(Packet::encode).collect();
    encode_frames(version, &frames)
}

/// Encode already-encoded frames into a polling HTTP body.
///
/// The session outbox stores encoded frames, so this is the entry point the
/// server actually uses; [`encode_payload`] is the packet-level convenience.
///
/// EIO4 joins frames with a record separator. EIO3 uses a `<len>:<frame>`
/// framing where `len` counts UTF-16 code units — the same unit JavaScript's
/// `String.prototype.length` uses. Counting bytes or Unicode scalar values
/// would corrupt every payload containing non-ASCII text, which for hiprint
/// means essentially every template.
pub fn encode_frames(version: Version, frames: &[Payload]) -> String {
    let pieces: Vec<String> = frames
        .iter()
        .map(|p| match p {
            Payload::Text(t) => t.clone(),
            // Binary over polling degrades to base64.
            Payload::Binary(b) => format!("b{}", B64.encode(b)),
        })
        .collect();
    match version {
        Version::V4 => pieces.join("\x1e"),
        Version::V3 => {
            let mut out = String::new();
            for piece in &pieces {
                out.push_str(&utf16_len(piece).to_string());
                out.push(':');
                out.push_str(piece);
            }
            out
        }
    }
}

/// Decode a polling HTTP body into packets.
pub fn decode_payload(version: Version, body: &str) -> Result<Vec<Packet>> {
    decode_frames(version, body)?
        .iter()
        .map(Packet::decode)
        .collect()
}

/// Decode a polling HTTP body into raw frames.
///
/// Used by the server so that frames reach the socket.io reassembler without
/// a decode/encode round trip, which would be lossy for binary attachments.
pub fn decode_frames(version: Version, body: &str) -> Result<Vec<Payload>> {
    let pieces = match version {
        Version::V4 => {
            if body.is_empty() {
                Vec::new()
            } else {
                body.split('\x1e').map(|s| s.to_string()).collect()
            }
        }
        Version::V3 => split_v3(body)?,
    };
    Ok(pieces.into_iter().map(Payload::Text).collect())
}

/// Split an EIO3 `<utf16_len>:<packet>` payload.
///
/// Lengths are UTF-16 code unit counts, so we work on `u16` units throughout.
fn split_v3(body: &str) -> Result<Vec<String>> {
    let units: Vec<u16> = body.encode_utf16().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < units.len() {
        // Read the decimal length prefix.
        let start = i;
        while i < units.len() && units[i] != b':' as u16 {
            let c = units[i];
            if !(0x30..=0x39).contains(&c) {
                return Err(ProtoError::MalformedFraming(format!(
                    "non-digit in length prefix at offset {i}"
                )));
            }
            i += 1;
        }
        if i >= units.len() {
            return Err(ProtoError::MalformedFraming(
                "length prefix not terminated by ':'".into(),
            ));
        }
        let len_str = String::from_utf16(&units[start..i])
            .map_err(|_| ProtoError::MalformedFraming("length prefix is not utf-16".into()))?;
        let len: usize = len_str
            .parse()
            .map_err(|_| ProtoError::MalformedFraming(format!("bad length {len_str:?}")))?;
        i += 1; // skip ':'

        if i + len > units.len() {
            return Err(ProtoError::MalformedFraming(format!(
                "packet claims {len} units but only {} remain",
                units.len() - i
            )));
        }
        let piece = String::from_utf16(&units[i..i + len]).map_err(|_| ProtoError::Utf8)?;
        out.push(piece);
        i += len;
    }
    Ok(out)
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_text_packets() {
        for p in [
            Packet::Open(r#"{"sid":"abc"}"#.into()),
            Packet::Close,
            Packet::Ping(None),
            Packet::Ping(Some("probe".into())),
            Packet::Pong(Some("probe".into())),
            Packet::Message(Payload::Text(r#"2["news",{"a":1}]"#.into())),
            Packet::Upgrade,
            Packet::Noop,
        ] {
            let frame = p.encode();
            assert_eq!(Packet::decode(&frame).unwrap(), p, "packet {p:?}");
        }
    }

    #[test]
    fn binary_message_has_no_type_prefix() {
        let p = Packet::Message(Payload::Binary(vec![0x00, 0xff, 0x10]));
        assert_eq!(p.encode(), Payload::Binary(vec![0x00, 0xff, 0x10]));
        // A binary frame decodes straight back to a message carrying those bytes.
        assert_eq!(
            Packet::decode(&Payload::Binary(vec![1, 2, 3])).unwrap(),
            Packet::Message(Payload::Binary(vec![1, 2, 3]))
        );
    }

    #[test]
    fn base64_binary_fallback_decodes() {
        let frame = Payload::Text(format!("b{}", B64.encode([1u8, 2, 3])));
        assert_eq!(
            Packet::decode(&frame).unwrap(),
            Packet::Message(Payload::Binary(vec![1, 2, 3]))
        );
    }

    #[test]
    fn v4_payload_uses_record_separator() {
        let body = encode_payload(
            Version::V4,
            &[Packet::Open("{}".into()), Packet::Ping(None)],
        );
        assert_eq!(body, "0{}\x1e2");
        assert_eq!(
            decode_payload(Version::V4, &body).unwrap(),
            vec![Packet::Open("{}".into()), Packet::Ping(None)]
        );
    }

    /// The critical EIO3 detail: lengths are UTF-16 code units, not bytes and
    /// not scalar values. A CJK character is 3 bytes but 1 UTF-16 unit; an
    /// emoji is 4 bytes but 2 UTF-16 units.
    #[test]
    fn v3_payload_lengths_count_utf16_units() {
        // Encoding prepends the engine.io message type byte, so the wire form
        // is `4中文`: three UTF-16 units but seven UTF-8 bytes.
        let text = Packet::Message(Payload::Text("中文".into()));
        let body = encode_payload(Version::V3, std::slice::from_ref(&text));
        assert_eq!(body, "3:4中文");
        // 2 bytes of prefix + 7 bytes of UTF-8 body = 9 bytes, but the prefix
        // itself must count UTF-16 units.
        assert_eq!(body.len(), 9);
        assert_eq!(decode_payload(Version::V3, &body).unwrap(), vec![text]);
    }

    #[test]
    fn v3_payload_handles_surrogate_pairs() {
        // 😀 is one scalar value but two UTF-16 code units, so the encoded
        // packet `4😀` is three units long.
        let text = Packet::Message(Payload::Text("😀".into()));
        let body = encode_payload(Version::V3, std::slice::from_ref(&text));
        assert_eq!(body, "3:4😀");
        assert_eq!(decode_payload(Version::V3, &body).unwrap(), vec![text]);
    }

    #[test]
    fn v3_payload_round_trips_multiple_packets() {
        let packets = vec![
            Packet::Open(r#"{"sid":"x"}"#.into()),
            Packet::Message(Payload::Text("2[\"news\"]".into())),
            Packet::Noop,
        ];
        let body = encode_payload(Version::V3, &packets);
        assert_eq!(decode_payload(Version::V3, &body).unwrap(), packets);
    }

    #[test]
    fn v3_payload_rejects_truncated_packet() {
        let err = decode_payload(Version::V3, "99:short").unwrap_err();
        assert!(matches!(err, ProtoError::MalformedFraming(_)), "{err:?}");
    }

    #[test]
    fn v3_payload_rejects_non_numeric_length() {
        let err = decode_payload(Version::V3, "x:abc").unwrap_err();
        assert!(matches!(err, ProtoError::MalformedFraming(_)), "{err:?}");
    }

    #[test]
    fn empty_v4_payload_is_no_packets() {
        assert_eq!(decode_payload(Version::V4, "").unwrap(), vec![]);
    }

    #[test]
    fn handshake_shape_differs_by_version() {
        let hs = Handshake {
            sid: "s1".into(),
            upgrades: vec!["websocket".into()],
            ping_interval: 10000,
            ping_timeout: 5000,
            max_payload: Some(1_000_000),
        };
        let v3 = hs.to_json(Version::V3);
        let v4 = hs.to_json(Version::V4);
        assert!(!v3.contains("maxPayload"), "v3 must omit maxPayload: {v3}");
        assert!(v4.contains(r#""maxPayload":1000000"#), "v4: {v4}");
        // Both must be parseable JSON with the fields socket.io clients read.
        for body in [&v3, &v4] {
            let v: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(v["sid"], "s1");
            assert_eq!(v["upgrades"][0], "websocket");
            assert_eq!(v["pingInterval"], 10000);
            assert_eq!(v["pingTimeout"], 5000);
        }
    }

    #[test]
    fn unknown_type_is_rejected() {
        assert_eq!(
            Packet::decode(&Payload::Text("9x".into())).unwrap_err(),
            ProtoError::UnknownType('9')
        );
        assert_eq!(
            Packet::decode(&Payload::Text(String::new())).unwrap_err(),
            ProtoError::Empty
        );
    }

    #[test]
    fn version_from_query() {
        assert_eq!(Version::from_query("3"), Some(Version::V3));
        assert_eq!(Version::from_query("4"), Some(Version::V4));
        assert_eq!(Version::from_query("2"), None);
        assert_eq!(Version::from_query(""), None);
    }
}
