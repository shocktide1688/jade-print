//! Socket.IO packet layer (v2 / v3 / v4 compatible).
//!
//! Wire format: `<type>[<attachments>-][<namespace>,][<ack_id>]<payload>`
//!
//! ```text
//! 2["news",{"html":"..."}]          EVENT on the default namespace
//! 2/admin,7["news",{}]              EVENT on /admin with ack id 7
//! 51-["render-jpeg-success",{...}]  BINARY_EVENT, one attachment follows
//! 0{"token":"secret"}               CONNECT carrying handshake auth
//! 4{"message":"...","data":{...}}   CONNECT_ERROR
//! ```
//!
//! Binary values are replaced in the JSON tree by `{"_placeholder":true,"num":N}`
//! and shipped as separate frames. Because placeholders may appear at any depth
//! (`{buffer:{_placeholder":true,"num":0}}` is common), the tree type here has a
//! native `Binary` variant rather than trying to smuggle bytes through
//! `serde_json::Value`.

use crate::error::{ProtoError, Result};
use serde_json::Value as Json;
use std::collections::BTreeMap;

pub const DEFAULT_NS: &str = "/";

/// A JSON-like tree that can also hold raw binary, which is what socket.io
/// attachments require.
///
/// Objects are stored in a [`BTreeMap`] rather than an insertion-ordered list.
/// JSON object key order carries no meaning for socket.io clients, for the
/// `print_logs.data` column, or for anything else here, and canonical ordering
/// means a value survives a wire round-trip unchanged — which is what makes
/// `decode(encode(x)) == x` hold and keeps the conformance harness stable.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
    Binary(Vec<u8>),
}

impl Value {
    /// Convenience for building payloads without going through
    /// `serde_json::json!`.
    pub fn number(n: impl Into<serde_json::Number>) -> Value {
        Value::Number(n.into())
    }

    pub fn from_json(v: Json) -> Value {
        match v {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(b),
            Json::Number(n) => Value::Number(n),
            Json::String(s) => Value::String(s),
            Json::Array(a) => Value::Array(a.into_iter().map(Value::from_json).collect()),
            Json::Object(o) => Value::Object(
                o.into_iter()
                    .map(|(k, v)| (k, Value::from_json(v)))
                    .collect(),
            ),
        }
    }

    /// Convert back to plain JSON.
    ///
    /// Binary becomes Node's `Buffer` JSON shape (`{"type":"Buffer","data":[..]}`)
    /// so that persisting a payload to `print_logs.data` produces the same text
    /// the Electron client wrote.
    pub fn to_json_lossy(&self) -> Json {
        match self {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(*b),
            Value::Number(n) => Json::Number(n.clone()),
            Value::String(s) => Json::String(s.clone()),
            Value::Array(a) => Json::Array(a.iter().map(Value::to_json_lossy).collect()),
            Value::Object(o) => Json::Object(
                o.iter()
                    .map(|(k, v)| (k.clone(), v.to_json_lossy()))
                    .collect(),
            ),
            Value::Binary(b) => {
                let mut m = serde_json::Map::new();
                m.insert("type".into(), Json::String("Buffer".into()));
                m.insert(
                    "data".into(),
                    Json::Array(b.iter().map(|byte| Json::from(*byte)).collect()),
                );
                Json::Object(m)
            }
        }
    }

    /// Build the JSON that goes on the wire, hoisting every `Binary` into
    /// `attachments` and leaving a placeholder behind.
    fn to_wire_json(&self, attachments: &mut Vec<Vec<u8>>) -> Json {
        match self {
            Value::Binary(b) => {
                let num = attachments.len();
                attachments.push(b.clone());
                let mut m = serde_json::Map::new();
                m.insert("_placeholder".into(), Json::Bool(true));
                m.insert("num".into(), Json::from(num));
                Json::Object(m)
            }
            Value::Array(a) => {
                Json::Array(a.iter().map(|v| v.to_wire_json(attachments)).collect())
            }
            Value::Object(o) => Json::Object(
                o.iter()
                    .map(|(k, v)| (k.clone(), v.to_wire_json(attachments)))
                    .collect(),
            ),
            other => other.to_json_lossy(),
        }
    }

    /// Reverse of [`Value::to_wire_json`], substituting placeholders with the
    /// attachments that followed the packet.
    fn resolve_placeholders(self, attachments: &[Vec<u8>]) -> Result<Value> {
        Ok(match self {
            Value::Array(a) => Value::Array(
                a.into_iter()
                    .map(|v| v.resolve_placeholders(attachments))
                    .collect::<Result<Vec<_>>>()?,
            ),
            Value::Object(o) => {
                // Detect a placeholder object before recursing.
                if let Some(idx) = placeholder_index(&o) {
                    let bytes = attachments.get(idx).ok_or(ProtoError::AttachmentCount {
                        expected: idx + 1,
                        got: attachments.len(),
                    })?;
                    return Ok(Value::Binary(bytes.clone()));
                }
                Value::Object(
                    o.into_iter()
                        .map(|(k, v)| Ok((k, v.resolve_placeholders(attachments)?)))
                        .collect::<Result<BTreeMap<_, _>>>()?,
                )
            }
            other => other,
        })
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_binary(&self) -> Option<&[u8]> {
        match self {
            Value::Binary(b) => Some(b),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(o) => o.get(key),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

fn placeholder_index(entries: &BTreeMap<String, Value>) -> Option<usize> {
    if !matches!(entries.get("_placeholder"), Some(Value::Bool(true))) {
        return None;
    }
    match entries.get("num") {
        Some(Value::Number(n)) => n.as_u64().map(|n| n as usize),
        _ => None,
    }
}

macro_rules! from_number {
    ($($t:ty),*) => {
        $(impl From<$t> for Value {
            fn from(n: $t) -> Value {
                Value::Number(n.into())
            }
        })*
    };
}
from_number!(u8, u16, u32, u64, i8, i16, i32, i64);

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::String(s)
    }
}

impl From<Vec<u8>> for Value {
    fn from(b: Vec<u8>) -> Value {
        Value::Binary(b)
    }
}

impl From<Json> for Value {
    fn from(v: Json) -> Value {
        Value::from_json(v)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    /// `0`
    Connect { ns: String, payload: Option<Value> },
    /// `1`
    Disconnect { ns: String },
    /// `2` / `5`
    Event {
        ns: String,
        ack: Option<u64>,
        name: String,
        args: Vec<Value>,
    },
    /// `3` / `6`
    Ack { ns: String, ack: u64, args: Vec<Value> },
    /// `4`
    ConnectError { ns: String, payload: Value },
}

/// A packet that has been parsed but whose binary placeholders are still
/// unresolved. The caller must collect `attachment_count` binary frames and
/// then call [`Decoded::resolve`].
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    pub packet: Packet,
    pub attachment_count: usize,
}

impl Decoded {
    pub fn resolve(self, attachments: Vec<Vec<u8>>) -> Result<Packet> {
        if attachments.len() != self.attachment_count {
            return Err(ProtoError::AttachmentCount {
                expected: self.attachment_count,
                got: attachments.len(),
            });
        }
        Ok(match self.packet {
            Packet::Event { ns, ack, name, args } => Packet::Event {
                ns,
                ack,
                name,
                args: args
                    .into_iter()
                    .map(|a| a.resolve_placeholders(&attachments))
                    .collect::<Result<Vec<_>>>()?,
            },
            Packet::Ack { ns, ack, args } => Packet::Ack {
                ns,
                ack,
                args: args
                    .into_iter()
                    .map(|a| a.resolve_placeholders(&attachments))
                    .collect::<Result<Vec<_>>>()?,
            },
            other => other,
        })
    }
}

/// A packet encoded for the wire: the text header plus any attachments that
/// must be sent as separate binary frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Encoded {
    pub header: String,
    pub attachments: Vec<Vec<u8>>,
}

impl Packet {
    pub fn encode(&self) -> Encoded {
        let mut attachments: Vec<Vec<u8>> = Vec::new();
        let (ty, ns, ack, payload) = match self {
            Packet::Connect { ns, payload } => (
                0u8,
                ns.as_str(),
                None,
                payload.as_ref().map(|p| p.to_wire_json(&mut attachments)),
            ),
            Packet::Disconnect { ns } => (1u8, ns.as_str(), None, None),
            Packet::Event { ns, ack, name, args } => {
                let mut arr = vec![Json::String(name.clone())];
                arr.extend(args.iter().map(|a| a.to_wire_json(&mut attachments)));
                (2u8, ns.as_str(), *ack, Some(Json::Array(arr)))
            }
            Packet::Ack { ns, ack, args } => {
                let arr = args
                    .iter()
                    .map(|a| a.to_wire_json(&mut attachments))
                    .collect();
                (3u8, ns.as_str(), Some(*ack), Some(Json::Array(arr)))
            }
            Packet::ConnectError { ns, payload } => (
                4u8,
                ns.as_str(),
                None,
                Some(payload.to_wire_json(&mut attachments)),
            ),
        };

        // Events and acks carrying attachments switch to their binary variants.
        let ty = match ty {
            2 if !attachments.is_empty() => 5,
            3 if !attachments.is_empty() => 6,
            other => other,
        };

        let mut header = String::new();
        header.push((b'0' + ty) as char);
        if !attachments.is_empty() {
            header.push_str(&attachments.len().to_string());
            header.push('-');
        }
        if ns != DEFAULT_NS {
            header.push_str(ns);
            header.push(',');
        }
        if let Some(id) = ack {
            header.push_str(&id.to_string());
        }
        if let Some(p) = payload {
            header.push_str(&serde_json::to_string(&p).expect("json serialisation cannot fail"));
        }

        Encoded {
            header,
            attachments,
        }
    }
}

pub fn decode(text: &str) -> Result<Decoded> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Err(ProtoError::Empty);
    }
    let ty = match bytes[0] {
        b'0'..=b'6' => bytes[0] - b'0',
        other => return Err(ProtoError::UnknownSocketType(other)),
    };
    let mut i = 1usize;

    // Attachment count, present only on the binary variants.
    let mut attachment_count = 0usize;
    if ty == 5 || ty == 6 {
        let start = i;
        while i < bytes.len() && bytes[i] != b'-' {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(ProtoError::MalformedHeader(
                "attachment count not terminated by '-'".into(),
            ));
        }
        attachment_count = text[start..i]
            .parse()
            .map_err(|_| ProtoError::MalformedHeader("bad attachment count".into()))?;
        i += 1;
    }

    // Namespace, present only when it is not the default.
    let mut ns = DEFAULT_NS.to_string();
    if i < bytes.len() && bytes[i] == b'/' {
        let start = i;
        while i < bytes.len() && bytes[i] != b',' {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(ProtoError::MalformedHeader(
                "namespace not terminated by ','".into(),
            ));
        }
        ns = text[start..i].to_string();
        i += 1;
    }

    // Optional ack id: a run of digits immediately before the payload.
    let mut ack = None;
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > start {
        ack = Some(
            text[start..i]
                .parse::<u64>()
                .map_err(|_| ProtoError::MalformedHeader("bad ack id".into()))?,
        );
    }

    let payload = &text[i..];
    let parse_json = |s: &str| -> Result<Value> {
        if s.is_empty() {
            return Ok(Value::Null);
        }
        let v: Json = serde_json::from_str(s)?;
        Ok(Value::from_json(v))
    };

    let packet = match ty {
        0 => Packet::Connect {
            ns,
            payload: if payload.is_empty() {
                None
            } else {
                Some(parse_json(payload)?)
            },
        },
        1 => Packet::Disconnect { ns },
        2 | 5 => {
            let v = parse_json(payload)?;
            let Value::Array(arr) = v else {
                return Err(ProtoError::MalformedHeader(
                    "event payload must be a JSON array".into(),
                ));
            };
            let mut it = arr.into_iter();
            let name = match it.next() {
                Some(Value::String(s)) => s,
                _ => {
                    return Err(ProtoError::MalformedHeader(
                        "event payload must start with the event name".into(),
                    ))
                }
            };
            Packet::Event {
                ns,
                ack,
                name,
                args: it.collect(),
            }
        }
        3 | 6 => {
            let v = parse_json(payload)?;
            let Value::Array(arr) = v else {
                return Err(ProtoError::MalformedHeader(
                    "ack payload must be a JSON array".into(),
                ));
            };
            Packet::Ack {
                ns,
                ack: ack.ok_or_else(|| {
                    ProtoError::MalformedHeader("ack packet requires an ack id".into())
                })?,
                args: arr,
            }
        }
        4 => Packet::ConnectError {
            ns,
            payload: parse_json(payload)?,
        },
        other => return Err(ProtoError::UnknownSocketType(other)),
    };

    Ok(Decoded {
        packet,
        attachment_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(pairs: &[(&str, Value)]) -> Value {
        Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    fn str_arg(s: &str) -> Value {
        Value::String(s.to_string())
    }

    #[test]
    fn encodes_and_decodes_a_plain_event() {
        let p = Packet::Event {
            ns: DEFAULT_NS.into(),
            ack: None,
            name: "news".into(),
            args: vec![obj(&[("html", str_arg("<div>中文</div>"))])],
        };
        let enc = p.encode();
        assert!(enc.attachments.is_empty());
        assert_eq!(enc.header, r#"2["news",{"html":"<div>中文</div>"}]"#);

        let dec = decode(&enc.header).unwrap();
        assert_eq!(dec.attachment_count, 0);
        assert_eq!(dec.resolve(vec![]).unwrap(), p);
    }

    #[test]
    fn encodes_namespace_and_ack() {
        let p = Packet::Event {
            ns: "/admin".into(),
            ack: Some(7),
            name: "news".into(),
            args: vec![],
        };
        let enc = p.encode();
        assert_eq!(enc.header, r#"2/admin,7["news"]"#);
        assert_eq!(decode(&enc.header).unwrap().resolve(vec![]).unwrap(), p);
    }

    #[test]
    fn hoists_binary_into_attachments() {
        let p = Packet::Event {
            ns: DEFAULT_NS.into(),
            ack: None,
            name: "render-jpeg-success".into(),
            args: vec![obj(&[
                ("msg", str_arg("获取 jpeg 成功")),
                ("buffer", Value::Binary(vec![0xff, 0xd8, 0xff])),
            ])],
        };
        let enc = p.encode();
        assert_eq!(enc.attachments, vec![vec![0xff, 0xd8, 0xff]]);
        // Object keys come out in sorted order because `serde_json::Map` is a
        // BTreeMap. Key order carries no meaning for socket.io clients or for
        // the `print_logs.data` column, and deterministic output keeps the
        // conformance harness stable.
        assert_eq!(
            enc.header,
            r#"51-["render-jpeg-success",{"buffer":{"_placeholder":true,"num":0},"msg":"获取 jpeg 成功"}]"#
        );

        let dec = decode(&enc.header).unwrap();
        assert_eq!(dec.attachment_count, 1);
        assert_eq!(dec.resolve(enc.attachments.clone()).unwrap(), p);
    }

    #[test]
    fn resolves_placeholders_nested_deeply() {
        let wire = r#"51-["ev",{"a":{"b":[{"c":{"_placeholder":true,"num":0}}]}}]"#;
        let dec = decode(wire).unwrap();
        assert_eq!(dec.attachment_count, 1);
        let resolved = dec.resolve(vec![vec![1, 2, 3]]).unwrap();
        let Packet::Event { args, .. } = resolved else {
            panic!("expected event")
        };
        let expected = obj(&[(
            "a",
            obj(&[(
                "b",
                Value::Array(vec![obj(&[("c", Value::Binary(vec![1, 2, 3]))])]),
            )]),
        )]);
        assert_eq!(args[0], expected);
    }

    #[test]
    fn multiple_attachments_keep_their_order() {
        let p = Packet::Event {
            ns: DEFAULT_NS.into(),
            ack: None,
            name: "ev".into(),
            args: vec![
                Value::Binary(vec![1]),
                obj(&[("x", Value::Binary(vec![2]))]),
                Value::Binary(vec![3]),
            ],
        };
        let enc = p.encode();
        assert_eq!(enc.attachments, vec![vec![1], vec![2], vec![3]]);
        let dec = decode(&enc.header).unwrap();
        assert_eq!(dec.attachment_count, 3);
        assert_eq!(dec.resolve(enc.attachments).unwrap(), p);
    }

    #[test]
    fn attachment_count_mismatch_is_an_error() {
        let dec = decode(r#"51-["ev",{"_placeholder":true,"num":0}]"#).unwrap();
        let err = dec.resolve(vec![]).unwrap_err();
        assert_eq!(err, ProtoError::AttachmentCount { expected: 1, got: 0 });
    }

    #[test]
    fn parses_connect_with_auth_payload() {
        let dec = decode(r#"0{"token":"vue-plugin-hiprint"}"#).unwrap();
        assert_eq!(
            dec.packet,
            Packet::Connect {
                ns: DEFAULT_NS.into(),
                payload: Some(obj(&[("token", str_arg("vue-plugin-hiprint"))])),
            }
        );
    }

    #[test]
    fn parses_bare_connect() {
        let dec = decode("0").unwrap();
        assert_eq!(
            dec.packet,
            Packet::Connect {
                ns: DEFAULT_NS.into(),
                payload: None
            }
        );
    }

    #[test]
    fn parses_connect_error() {
        let dec =
            decode(r#"4{"message":"Authentication error","data":{"content":"Token 错误"}}"#)
                .unwrap();
        let Packet::ConnectError { payload, .. } = dec.packet else {
            panic!("expected connect error")
        };
        assert_eq!(payload.get("message").and_then(Value::as_str), Some("Authentication error"));
        assert_eq!(
            payload
                .get("data")
                .and_then(|d| d.get("content"))
                .and_then(Value::as_str),
            Some("Token 错误")
        );
    }

    #[test]
    fn encodes_disconnect() {
        let p = Packet::Disconnect { ns: DEFAULT_NS.into() };
        assert_eq!(p.encode().header, "1");
        assert_eq!(decode("1").unwrap().packet, p);
    }

    #[test]
    fn round_trips_ack() {
        let p = Packet::Ack {
            ns: DEFAULT_NS.into(),
            ack: 42,
            args: vec![Value::Bool(true)],
        };
        let enc = p.encode();
        assert_eq!(enc.header, r#"342[true]"#);
        assert_eq!(decode(&enc.header).unwrap().resolve(vec![]).unwrap(), p);
    }

    #[test]
    fn binary_ack_uses_type_six() {
        let p = Packet::Ack {
            ns: DEFAULT_NS.into(),
            ack: 3,
            args: vec![Value::Binary(vec![9])],
        };
        let enc = p.encode();
        assert!(enc.header.starts_with("61-3["), "{}", enc.header);
        assert_eq!(decode(&enc.header).unwrap().resolve(enc.attachments).unwrap(), p);
    }

    #[test]
    fn rejects_malformed_packets() {
        assert_eq!(decode("").unwrap_err(), ProtoError::Empty);
        assert!(matches!(
            decode("9x").unwrap_err(),
            ProtoError::UnknownSocketType(_)
        ));
        assert!(matches!(
            decode("51[").unwrap_err(),
            ProtoError::MalformedHeader(_)
        ));
        assert!(matches!(
            decode("2{}").unwrap_err(),
            ProtoError::MalformedHeader(_)
        ));
        assert!(matches!(
            decode("2[123]").unwrap_err(),
            ProtoError::MalformedHeader(_)
        ));
        assert!(matches!(
            decode("2/admin[\"ev\"]").unwrap_err(),
            ProtoError::MalformedHeader(_)
        ));
        assert!(matches!(
            decode("3[true]").unwrap_err(),
            ProtoError::MalformedHeader(_)
        ));
    }

    /// `print_logs.data` is `JSON.stringify(payload)` in the Electron client,
    /// so a Buffer becomes Node's `{"type":"Buffer","data":[..]}` shape.
    #[test]
    fn binary_serialises_like_node_buffer() {
        let v = Value::Binary(vec![1, 2]);
        assert_eq!(
            v.to_json_lossy(),
            serde_json::json!({"type": "Buffer", "data": [1, 2]})
        );
    }

    #[test]
    fn large_payload_survives_round_trip() {
        // Exercises the 10MB-ish payloads hiprint sends for big templates.
        let html = "中".repeat(200_000);
        let p = Packet::Event {
            ns: DEFAULT_NS.into(),
            ack: None,
            name: "news".into(),
            args: vec![obj(&[("html", Value::String(html.clone()))])],
        };
        let enc = p.encode();
        let dec = decode(&enc.header).unwrap().resolve(vec![]).unwrap();
        assert_eq!(dec, p);
    }
}
