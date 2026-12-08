//! IPP/1.x codec, ported from the `ipp@2.0.1` npm package that the Electron
//! client used.
//!
//! The port is intentionally literal: plugin clients reach this through the
//! `ippPrint` / `ippRequest` events and their payloads were shaped by this
//! library's exact behaviours, including its error paths. Where the original
//! throws a JS error we return [`IppError`] with a message matching what the
//! caller used to observe, and where the original silently produces broken
//! output we document it in the specific function.
//!
//! Registry (`ipp-registry.json`) is generated from the package's IANA tables
//! (attributes / enums / keywords / status codes) by a one-time Node script;
//! see `tests/ipp_golden.rs` for the golden fixtures captured from the real
//! library.

use crate::socketio::Value;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Record separator used by the original library inside
/// textWithLanguage/nameWithLanguage values.
const RS: char = '\u{1e}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IppError {
    pub message: String,
}

impl IppError {
    fn new(message: impl Into<String>) -> Self {
        IppError {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for IppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for IppError {}

pub type Result<T> = std::result::Result<T, IppError>;

// --------------------------------------------------------------------- tags

/// Value and delimiter tag names, mirroring the original `lib/tags.js`.
mod tags {
    pub const OPERATION_ATTRIBUTES: u8 = 0x01;
    pub const JOB_ATTRIBUTES: u8 = 0x02;
    pub const END_OF_ATTRIBUTES: u8 = 0x03;
    pub const PRINTER_ATTRIBUTES: u8 = 0x04;
    pub const UNSUPPORTED_ATTRIBUTES: u8 = 0x05;

    pub const INTEGER: u8 = 0x21;
    pub const BOOLEAN: u8 = 0x22;
    pub const ENUM: u8 = 0x23;
    pub const OCTET_STRING: u8 = 0x30;
    pub const DATE_TIME: u8 = 0x31;
    pub const RESOLUTION: u8 = 0x32;
    pub const RANGE_OF_INTEGER: u8 = 0x33;
    pub const BEG_COLLECTION: u8 = 0x34;
    pub const TEXT_WITH_LANGUAGE: u8 = 0x35;
    pub const NAME_WITH_LANGUAGE: u8 = 0x36;
    pub const END_COLLECTION: u8 = 0x37;
    pub const TEXT_WITHOUT_LANGUAGE: u8 = 0x41;
    pub const NAME_WITHOUT_LANGUAGE: u8 = 0x42;
    pub const KEYWORD: u8 = 0x44;
    pub const URI: u8 = 0x45;
    pub const URI_SCHEME: u8 = 0x46;
    pub const CHARSET: u8 = 0x47;
    pub const NATURAL_LANGUAGE: u8 = 0x48;
    pub const MIME_MEDIA_TYPE: u8 = 0x49;
    pub const MEMBER_ATTR_NAME: u8 = 0x4a;
}

fn tag_by_name(name: &str) -> Option<u8> {
    let tag = match name {
        // Delimiter names, which the original's tags table also carries.
        "operation-attributes-tag" => tags::OPERATION_ATTRIBUTES,
        "job-attributes-tag" => tags::JOB_ATTRIBUTES,
        "end-of-attributes-tag" => tags::END_OF_ATTRIBUTES,
        "printer-attributes-tag" => tags::PRINTER_ATTRIBUTES,
        "unsupported-attributes-tag" => tags::UNSUPPORTED_ATTRIBUTES,
        "integer" => tags::INTEGER,
        "boolean" => tags::BOOLEAN,
        "enum" => tags::ENUM,
        "octetString" => tags::OCTET_STRING,
        "dateTime" => tags::DATE_TIME,
        "resolution" => tags::RESOLUTION,
        "rangeOfInteger" => tags::RANGE_OF_INTEGER,
        "begCollection" => tags::BEG_COLLECTION,
        "textWithLanguage" => tags::TEXT_WITH_LANGUAGE,
        "nameWithLanguage" => tags::NAME_WITH_LANGUAGE,
        "endCollection" => tags::END_COLLECTION,
        "textWithoutLanguage" => tags::TEXT_WITHOUT_LANGUAGE,
        "nameWithoutLanguage" => tags::NAME_WITHOUT_LANGUAGE,
        "keyword" => tags::KEYWORD,
        "uri" => tags::URI,
        "uriScheme" => tags::URI_SCHEME,
        "charset" => tags::CHARSET,
        "naturalLanguage" => tags::NATURAL_LANGUAGE,
        "mimeMediaType" => tags::MIME_MEDIA_TYPE,
        "memberAttrName" => tags::MEMBER_ATTR_NAME,
        // Out-of-band tags the original can emit via a syntax's `tag` field.
        "unsupported" => 0x10,
        "default" => 0x11,
        "unknown" => 0x12,
        "no-value" => 0x13,
        "not-settable" => 0x15,
        "delete-attribute" => 0x16,
        "admin-define" => 0x17,
        _ => return None,
    };
    Some(tag)
}

// ----------------------------------------------------------------- registry

#[derive(Debug, Deserialize)]
struct RegistryFile {
    attributes: BTreeMap<String, BTreeMap<String, SyntaxFile>>,
    enums: BTreeMap<String, EnumTableFile>,
    /// Some entries in the source table are arrays of arrays; the original's
    /// `indexOf` only ever searched the top level, so non-string entries are
    /// dropped on load rather than flattened.
    keywords: BTreeMap<String, Vec<serde_json::Value>>,
    #[serde(rename = "statusCodes")]
    status_codes: StatusCodesFile,
    versions: BTreeMap<String, u16>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusCodesFile {
    by_name: BTreeMap<String, u16>,
    by_id: Vec<Option<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnumTableFile {
    by_name: BTreeMap<String, i64>,
    by_id: Vec<Option<String>>,
}

#[derive(Debug, Deserialize)]
struct SyntaxFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r#type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    variants: Option<BTreeMap<String, SyntaxFile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    members: Option<BTreeMap<String, SyntaxFile>>,
}

/// A resolved attribute syntax.
#[derive(Debug, Clone)]
enum Syntax {
    /// A single syntax: direct tag name and/or a `type` that resolves through
    /// the With/WithoutLanguage table.
    Simple {
        tag: Option<String>,
        type_name: Option<String>,
    },
    /// Alternate value syntaxes, keyed the way `resolveAlternates` switches.
    Alternates {
        alts: String,
        variants: BTreeMap<String, Syntax>,
    },
    /// A collection with registered members.
    Collection {
        tag: Option<String>,
        members: BTreeMap<String, Syntax>,
    },
}

impl From<&SyntaxFile> for Syntax {
    fn from(f: &SyntaxFile) -> Syntax {
        if let Some(alts) = &f.alts {
            let variants = f
                .variants
                .as_ref()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), Syntax::from(v))).collect())
                .unwrap_or_default();
            return Syntax::Alternates {
                alts: alts.clone(),
                variants,
            };
        }
        if let Some(members) = &f.members {
            return Syntax::Collection {
                tag: f.tag.clone(),
                members: members
                    .iter()
                    .map(|(k, v)| (k.clone(), Syntax::from(v)))
                    .collect(),
            };
        }
        Syntax::Simple {
            tag: f.tag.clone(),
            type_name: f.r#type.clone(),
        }
    }
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let file: RegistryFile = serde_json::from_str(include_str!("ipp-registry.json"))
            .expect("ipp-registry.json is a build-time generated file and must parse");
        Registry {
            attributes: file
                .attributes
                .into_iter()
                .map(|(g, attrs)| {
                    (
                        g,
                        attrs
                            .into_iter()
                            .map(|(n, s)| (n, Syntax::from(&s)))
                            .collect(),
                    )
                })
                .collect(),
            enums_by_name: file
                .enums
                .iter()
                .map(|(k, t)| (k.clone(), t.by_name.clone()))
                .collect(),
            enums_by_id: file
                .enums
                .iter()
                .map(|(k, t)| (k.clone(), t.by_id.clone()))
                .collect(),
            keywords: file
                .keywords
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.iter()
                            .filter_map(|entry| entry.as_str().map(|s| s.to_string()))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect(),
            status_by_name: file.status_codes.by_name.clone(),
            status_by_id: file.status_codes.by_id.clone(),
            operations_by_name: file
                .enums
                .get("operations-supported")
                .map(|t| t.by_name.clone())
                .unwrap_or_default(),
            operations_by_id: file
                .enums
                .get("operations-supported")
                .map(|t| t.by_id.clone())
                .unwrap_or_default(),
            versions: file.versions.clone(),
        }
    })
}

struct Registry {
    attributes: BTreeMap<String, BTreeMap<String, Syntax>>,
    enums_by_name: BTreeMap<String, BTreeMap<String, i64>>,
    enums_by_id: BTreeMap<String, Vec<Option<String>>>,
    keywords: BTreeMap<String, Vec<String>>,
    status_by_name: BTreeMap<String, u16>,
    status_by_id: Vec<Option<String>>,
    operations_by_name: BTreeMap<String, i64>,
    operations_by_id: Vec<Option<String>>,
    versions: BTreeMap<String, u16>,
}

/// The syntax the original finds for an attribute: the first category that
/// registers the name, per group.
fn group_categories(group: &str) -> &'static [&'static str] {
    match group {
        "operation-attributes-tag" => &["Operation"],
        "job-attributes-tag" => &["Job Template", "Job Description"],
        "printer-attributes-tag" => &["Printer Description"],
        "document-attributes-tag" => &["Document Description"],
        _ => &[],
    }
}

// ---------------------------------------------------------------- serialize

/// A deterministic stand-in for the original's `Math.random()` request id: an
/// incrementing counter that keeps ids unique within the process without
/// pulling in RNG machinery. The value is not protocol-visible beyond matching
/// a response to its request, which this transport handles 1:1.
fn next_request_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(1);
    10_000_000 + (COUNTER.fetch_add(1, Ordering::SeqCst) % 89_999_999)
}

/// Serialise a message in the shape the plugin clients send:
///
/// `{ version: "2.0", operation: "Print-Job", id: 1,
///    "operation-attributes-tag": {...}, "job-attributes-tag": {...}, data: <bytes> }`
///
/// Group order is fixed (operation, job, printer, document) and other groups
/// are dropped silently, as in the original. `attributes-charset` and
/// `attributes-natural-language` always come first within the operation group;
/// the remaining attributes follow key order, which may differ from the
/// original's insertion order — RFC 8010 gives that order no meaning.
pub fn serialize(msg: &Value) -> Result<Vec<u8>> {
    let reg = registry();

    // version: defaults to 2.0.
    let version_name = msg
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("2.0");
    let version = *reg.versions.get(version_name).ok_or_else(|| {
        IppError::new(format!("invalid version: {version_name:?}"))
    })?;

    // operation or statusCode: exactly one path must resolve.
    let has_operation = !matches!(msg.get("operation"), None | Some(Value::Null));
    let code: u16 = if has_operation {
        let op = msg.get("operation").and_then(Value::as_str).ok_or_else(|| {
            IppError::new("operation must be a string operation name")
        })?;
        let id = *reg.operations_by_name.get(op).ok_or_else(|| {
            // The original passed the miss into write2(undefined), which threw
            // deep inside Buffer.
            IppError::new(format!("unknown operation: {op:?}"))
        })?;
        u16::try_from(id).map_err(|_| IppError::new("operation id out of range"))?
    } else {
        let status = msg
            .get("statusCode")
            .and_then(Value::as_str)
            .ok_or_else(|| IppError::new("message requires either operation or statusCode"))?;
        *reg.status_by_name.get(status).ok_or_else(|| {
            IppError::new(format!("unknown statusCode: {status:?}"))
        })?
    };

    // request id: caller-supplied or generated.
    let id = match msg.get("id") {
        Some(Value::Number(n)) => {
            let v = n.as_i64().unwrap_or(0);
            if v <= 0 {
                // `msg.id || random()` — 0 and null both fall through.
                next_request_id()
            } else {
                u32::try_from(v).map_err(|_| IppError::new("request id out of range"))?
            }
        }
        _ => next_request_id(),
    };

    let mut out: Vec<u8> = Vec::with_capacity(256);
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&id.to_be_bytes());

    write_group(&mut out, msg, "operation-attributes-tag", true, reg)?;
    write_group(&mut out, msg, "job-attributes-tag", false, reg)?;
    write_group(&mut out, msg, "printer-attributes-tag", false, reg)?;
    write_group(&mut out, msg, "document-attributes-tag", false, reg)?;

    out.push(tags::END_OF_ATTRIBUTES);

    if let Some(data) = msg.get("data") {
        let bytes = data.as_binary().ok_or_else(|| {
            // Original: `throw "data must be a Buffer"`.
            IppError::new("data must be a Buffer")
        })?;
        out.extend_from_slice(bytes);
    }

    Ok(out)
}

fn write_group(
    out: &mut Vec<u8>,
    msg: &Value,
    group: &str,
    is_operation: bool,
    reg: &Registry,
) -> Result<()> {
    let Some(attrs) = msg.get(group) else {
        return Ok(());
    };
    let Value::Object(map) = attrs else {
        return Err(IppError::new(format!("{group} must be an object")));
    };

    // The operation group puts charset and natural language first; everything
    // else follows in key order.
    let mut names: Vec<&String> = map.keys().collect();
    if is_operation {
        names.sort_by_key(|name| match name.as_str() {
            "attributes-charset" => 1,
            "attributes-natural-language" => 2,
            _ => 3,
        });
    }

    out.push(tag_by_name(group).expect("group tag names are constants"));
    for name in names {
        let value = &map[name];
        write_attr(out, group, name, value, reg)?;
    }
    Ok(())
}

fn write_attr(out: &mut Vec<u8>, group: &str, name: &str, value: &Value, reg: &Registry) -> Result<()> {
    let categories = group_categories(group);
    let mut found: Option<&Syntax> = None;
    for category in categories {
        if let Some(table) = reg.attributes.get(*category) {
            if let Some(syntax) = table.get(name) {
                found = Some(syntax);
                break;
            }
        }
    }
    let Some(syntax) = found else {
        // Original: `throw "Unknown attribute: " + name` (a string throw whose
        // `.name`/`.message` the caller observed as undefined).
        return Err(IppError::new(format!("Unknown attribute: {name}")));
    };

    let values: Vec<Value> = match value {
        Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    };

    for (i, value) in values.iter().enumerate() {
        let resolved = match syntax {
            Syntax::Alternates { alts, variants } => resolve_alternates(alts, variants, name, value, reg)?,
            other => other,
        };
        let tag = get_tag(resolved, name, value, reg)?;
        let mut value = value.clone();
        if tag == tags::ENUM {
            let mapped = enum_value_to_id(name, &value, reg)?;
            value = Value::Number(mapped.into());
        }

        out.push(tag);
        if i == 0 {
            write_16_len(out, name.as_bytes())?;
        } else {
            out.extend_from_slice(&0u16.to_be_bytes());
        }
        write_value(out, tag, &value, resolved, name, reg)?;
    }
    Ok(())
}

fn resolve_alternates<'s>(
    alts: &str,
    variants: &'s BTreeMap<String, Syntax>,
    name: &str,
    value: &Value,
    reg: &Registry,
) -> Result<&'s Syntax> {
    let pick = |key: &str| -> Result<&'s Syntax> {
        variants.get(key).ok_or_else(|| {
            IppError::new(format!("alternates for {name:?} lack a {key:?} variant"))
        })
    };
    match alts {
        "keyword,name" | "keyword,name,novalue" => {
            if matches!(value, Value::Null) && variants.contains_key("novalue") {
                return pick("novalue");
            }
            let keyword_list = reg.keywords.get(name).ok_or_else(|| {
                IppError::new(format!("keywords table lacks {name:?}"))
            })?;
            let is_keyword = value
                .as_str()
                .map(|s| keyword_list.iter().any(|k| k == s))
                .unwrap_or(false);
            if is_keyword {
                pick("keyword")
            } else {
                pick("name")
            }
        }
        "integer,rangeOfInteger" => {
            if matches!(value, Value::Array(_)) {
                pick("rangeOfInteger")
            } else {
                pick("integer")
            }
        }
        // The remaining alternate sets hit undefined helpers in the original
        // (`IsNaN` / `date.parse` are not defined), so any caller reaching them
        // got a ReferenceError. We refuse the value instead.
        "dateTime,novalue" | "integer,novalue" => Err(IppError::new(format!(
            "alternates {alts:?} on {name:?} throw in the original library (undefined IsNaN/date.parse)"
        ))),
        "name,novalue" => {
            if matches!(value, Value::Null) {
                pick("novalue")
            } else {
                pick("name")
            }
        }
        "novalue,uri" => {
            if matches!(value, Value::Null) {
                pick("novalue")
            } else {
                pick("uri")
            }
        }
        "enumeration,unknown" => {
            if enum_value_to_id(name, value, reg).is_ok() {
                pick("enumeration")
            } else {
                pick("unknown")
            }
        }
        "enumeration,novalue" => {
            if matches!(value, Value::Null) {
                pick("novalue")
            } else {
                pick("enumeration")
            }
        }
        // Preserved typo: the original maps the non-null branch to
        // `enumeration` here, not `collection`.
        "collection,novalue" => {
            if matches!(value, Value::Null) {
                pick("novalue")
            } else {
                pick("enumeration")
            }
        }
        // Original: `throw "Unknown atlernates"` — typo included.
        other => Err(IppError::new(format!("Unknown atlernates: {other}"))),
    }
}

fn enum_value_to_id(name: &str, value: &Value, reg: &Registry) -> Result<i64> {
    let key = value.as_str().ok_or_else(|| {
        // The original looked the raw value up in the enum table; numbers and
        // other types miss and blow up inside write4.
        IppError::new(format!("enum value for {name:?} must be a name"))
    })?;
    let table = reg.enums_by_name.get(name).ok_or_else(|| {
        IppError::new(format!("enum table lacks {name:?}"))
    })?;
    table.get(key).copied().ok_or_else(|| {
        IppError::new(format!("unknown enum value for {name:?}: {key:?}"))
    })
}

/// Resolve the wire tag for a syntax, mirroring `getTag`: an explicit `tag`
/// wins, otherwise `type` resolves through the With/WithoutLanguage table.
fn get_tag(syntax: &Syntax, name: &str, value: &Value, reg: &Registry) -> Result<u8> {
    if let Syntax::Collection { tag, .. } = syntax {
        if let Some(tag) = tag {
            return tag_by_name(tag).ok_or_else(|| {
                IppError::new(format!("unknown tag name {tag:?} for collection {name:?}"))
            });
        }
        return Ok(tags::BEG_COLLECTION);
    }
    let Syntax::Simple { tag, type_name } = syntax else {
        return Err(IppError::new(format!("unsupported syntax for {name:?}")));
    };
    if let Some(tag) = tag {
        return tag_by_name(tag).ok_or_else(|| {
            IppError::new(format!("unknown tag name {tag:?} for {name:?}"))
        });
    }
    let Some(type_name) = type_name else {
        return Err(IppError::new(format!("syntax for {name:?} has neither tag nor type")));
    };
    let has_rs = match value {
        Value::String(s) => s.contains(RS),
        _ => false,
    };
    let composed = format!(
        "{type_name}{}Language",
        if has_rs { "With" } else { "Without" }
    );
    let _ = reg; // kept for symmetry with the original's lookup shape
    tag_by_name(&composed).ok_or_else(|| {
        // Original: tags[...] is undefined and write1(undefined) throws.
        IppError::new(format!("no tag for syntax type {type_name:?} on {name:?}"))
    })
}

fn write_value(
    out: &mut Vec<u8>,
    tag: u8,
    value: &Value,
    syntax: &Syntax,
    name: &str,
    reg: &Registry,
) -> Result<()> {
    match tag {
        tags::ENUM | tags::INTEGER => {
            let n = match &value {
                Value::Number(n) => n
                    .as_i64()
                    .ok_or_else(|| IppError::new(format!("{name:?} value is not an integer")))?,
                _ => {
                    return Err(IppError::new(format!(
                        "{name:?} value must be a number"
                    )))
                }
            };
            if !(0..=u32::MAX as i64).contains(&n) {
                // writeUInt32BE throws on negative or overflowing values.
                return Err(IppError::new(format!("{name:?} value out of range: {n}")));
            }
            out.extend_from_slice(&4u16.to_be_bytes());
            out.extend_from_slice(&(n as u32).to_be_bytes());
        }
        tags::BOOLEAN => {
            let byte = match value {
                Value::Bool(true) => 1u8,
                Value::Bool(false) => 0u8,
                // Number(value): only a numeric value is meaningful; the rest
                // is NaN, which threw inside write1.
                Value::Number(n) => {
                    let f = n.as_f64().unwrap_or(f64::NAN);
                    if !(0.0..=255.0).contains(&f) || f.fract() != 0.0 {
                        return Err(IppError::new(format!("{name:?} boolean byte out of range")));
                    }
                    f as u8
                }
                _ => return Err(IppError::new(format!("{name:?} value must be boolean"))),
            };
            out.extend_from_slice(&1u16.to_be_bytes());
            out.push(byte);
        }
        tags::RANGE_OF_INTEGER => {
            let items = match value {
                Value::Array(items) if items.len() == 2 => items,
                _ => {
                    return Err(IppError::new(format!(
                        "{name:?} range must be [low, high]"
                    )))
                }
            };
            out.extend_from_slice(&8u16.to_be_bytes());
            for item in items {
                let n = item
                    .as_f64()
                    .ok_or_else(|| IppError::new(format!("{name:?} range bound must be a number")))?;
                if !(i32::MIN as f64..=i32::MAX as f64).contains(&n) {
                    return Err(IppError::new(format!("{name:?} range bound out of range")));
                }
                out.extend_from_slice(&(n as i32).to_be_bytes());
            }
        }
        tags::RESOLUTION => {
            let items = match value {
                Value::Array(items) if items.len() == 3 => items,
                _ => {
                    return Err(IppError::new(format!(
                        "{name:?} resolution must be [x, y, unit]"
                    )))
                }
            };
            let unit = items[2].as_str().ok_or_else(|| {
                IppError::new(format!("{name:?} resolution unit must be a string"))
            })?;
            let unit_byte: u8 = match unit {
                "dpi" => 0x03,
                _ => 0x04,
            };
            out.extend_from_slice(&9u16.to_be_bytes());
            for item in &items[..2] {
                let n = item
                    .as_f64()
                    .ok_or_else(|| IppError::new(format!("{name:?} resolution must be numeric")))?;
                if !(i32::MIN as f64..=i32::MAX as f64).contains(&n) {
                    return Err(IppError::new(format!("{name:?} resolution out of range")));
                }
                out.extend_from_slice(&(n as i32).to_be_bytes());
            }
            out.push(unit_byte);
        }
        // The original dereferences an undefined `parts` variable here, so
        // reaching this tag always threw a ReferenceError.
        tags::TEXT_WITH_LANGUAGE | tags::NAME_WITH_LANGUAGE => {
            return Err(IppError::new(format!(
                "{name:?}: withLanguage values throw in the original library (undefined parts)"
            )));
        }
        tags::DATE_TIME => {
            // The original called Date methods on the value; over socket.io the
            // value arrives as JSON and has none, so this always threw too.
            return Err(IppError::new(format!(
                "{name:?}: dateTime values throw in the original library (JSON has no Date)"
            )));
        }
        tags::NAME_WITHOUT_LANGUAGE
        | tags::TEXT_WITHOUT_LANGUAGE
        | tags::OCTET_STRING
        | tags::MEMBER_ATTR_NAME => {
            write_utf8_value(out, value, name)?;
        }
        tags::KEYWORD
        | tags::URI
        | tags::URI_SCHEME
        | tags::CHARSET
        | tags::NATURAL_LANGUAGE
        | tags::MIME_MEDIA_TYPE => {
            write_ascii_value(out, value, name)?;
        }
        tags::BEG_COLLECTION => {
            out.extend_from_slice(&0u16.to_be_bytes());
            let Syntax::Collection { members, .. } = syntax else {
                return Err(IppError::new(format!(
                    "{name:?} is not a registered collection"
                )));
            };
            write_collection(out, value, members, name, reg)?;
        }
        // no-value: the original wrote an empty value with a comment that it
        // could not find where this is defined.
        0x13 => {
            out.extend_from_slice(&0u16.to_be_bytes());
        }
        other => {
            // Original: console.error(tag, "not handled") and no value bytes —
            // corrupt output. We refuse instead.
            return Err(IppError::new(format!(
                "{name:?}: tag {other:#04x} is not handled (the original wrote no value)"
            )));
        }
    }
    Ok(())
}

fn write_collection(
    out: &mut Vec<u8>,
    value: &Value,
    members: &BTreeMap<String, Syntax>,
    name: &str,
    reg: &Registry,
) -> Result<()> {
    let Value::Object(map) = value else {
        return Err(IppError::new(format!("{name:?} collection must be an object")));
    };
    for (key, subvalue) in map {
        let subsyntax = members.get(key).ok_or_else(|| {
            // Original: subsyntax is undefined and getTag throws a TypeError.
            IppError::new(format!("Unknown collection member: {key}"))
        })?;
        let resolved = match subsyntax {
            Syntax::Alternates { alts, variants } => {
                resolve_alternates(alts, variants, key, subvalue, reg)?
            }
            other => other,
        };
        let tag = get_tag(resolved, key, subvalue, reg)?;
        let mut subvalue = subvalue.clone();
        if tag == tags::ENUM {
            let mapped = enum_value_to_id(key, &subvalue, reg)?;
            subvalue = Value::Number(mapped.into());
        }

        out.push(tags::MEMBER_ATTR_NAME);
        out.extend_from_slice(&0u16.to_be_bytes());
        write_value(out, tags::MEMBER_ATTR_NAME, &Value::String(key.clone()), resolved, key, reg)?;

        out.push(tag);
        out.extend_from_slice(&0u16.to_be_bytes());
        write_value(out, tag, &subvalue, resolved, key, reg)?;
    }
    out.push(tags::END_COLLECTION);
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    Ok(())
}

fn write_16_len(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len =
        u16::try_from(bytes.len()).map_err(|_| IppError::new("value longer than 65535 bytes"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_utf8_value(out: &mut Vec<u8>, value: &Value, name: &str) -> Result<()> {
    let bytes = match value {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Binary(b) => b.clone(),
        Value::Null => Vec::new(),
        _ => return Err(IppError::new(format!("{name:?} value must be a string"))),
    };
    write_16_len(out, &bytes)
}

/// The original wrote these tags with an `ascii` encoding but measured the
/// length in UTF-8 bytes, so non-ASCII content produced corrupt frames. For
/// ASCII input — the only case that ever worked — this is byte-identical.
fn write_ascii_value(out: &mut Vec<u8>, value: &Value, name: &str) -> Result<()> {
    let s = value
        .as_str()
        .ok_or_else(|| IppError::new(format!("{name:?} value must be a string")))?;
    write_16_len(out, s.as_bytes())
}

// ------------------------------------------------------------------- parse

/// Parse a response into the shape the plugin clients receive:
///
/// `{ version, statusCode?, operation?, id, "operation-attributes-tag": {...}, ... }`
///
/// Values follow the original's parse rules: enums become their registered
/// names (numbers if unknown), booleans become bools, ranges become `[low,
/// high]` pairs, additional values become arrays, and collections become
/// objects.
pub fn parse(bytes: &[u8]) -> Result<Value> {
    let reg = registry();
    let mut p = Parser { bytes, pos: 0, reg };
    p.message()
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    reg: &'static Registry,
}

impl<'a> Parser<'a> {
    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn read1(&mut self) -> Result<u8> {
        let b = self.peek(0).ok_or_else(|| IppError::new("unexpected end of message"))?;
        self.pos += 1;
        Ok(b)
    }

    /// The original reads 16-bit fields with readInt16BE (signed).
    fn read2(&mut self) -> Result<i16> {
        let hi = self.read1()? as i16;
        let lo = self.read1()? as i16;
        Ok((hi << 8) | (lo & 0xff))
    }

    /// The original reads 32-bit fields with readInt32BE (signed).
    fn read4(&mut self) -> Result<i32> {
        let mut v: i32 = 0;
        for _ in 0..4 {
            v = (v << 8) | self.read1()? as i32;
        }
        Ok(v)
    }

    fn read_str(&mut self, length: usize, ascii: bool) -> Result<String> {
        if length == 0 {
            return Ok(String::new());
        }
        if self.pos + length > self.bytes.len() {
            return Err(IppError::new("unexpected end of message"));
        }
        let slice = &self.bytes[self.pos..self.pos + length];
        self.pos += length;
        Ok(if ascii {
            // Node's toString('ascii') masks every byte with 0x7F.
            slice.iter().map(|b| (b & 0x7f) as char).collect()
        } else {
            String::from_utf8_lossy(slice).into_owned()
        })
    }

    fn message(&mut self) -> Result<Value> {
        let mut obj: BTreeMap<String, Value> = BTreeMap::new();

        let major = self.read1()?;
        let minor = self.read1()?;
        obj.insert("version".into(), Value::String(format!("{major}.{minor}")));

        let bytes2and3 = self.read2()? as i32;
        // The original's condition is always true, so `operation` is set for
        // every code; unknown codes yield undefined, i.e. no key in JSON.
        if (0x02..=0x3d).contains(&bytes2and3) || bytes2and3 < 0x02 {
            if let Some(Some(name)) = self.reg.operations_by_id.get(bytes2and3.max(0) as usize) {
                obj.insert("operation".into(), Value::String(name.clone()));
            }
        }
        if bytes2and3 <= 0x0007 || bytes2and3 >= 0x0400 {
            if let Some(Some(name)) = self.reg.status_by_id.get(bytes2and3.max(0) as usize) {
                obj.insert("statusCode".into(), Value::String(name.clone()));
            }
        }
        obj.insert("id".into(), Value::Number(self.read4()?.into()));

        // Attribute groups, until the end-of-attributes tag.
        while self.pos < self.bytes.len() {
            let group = self.read1()?;
            if group == tags::END_OF_ATTRIBUTES {
                break;
            }
            self.read_group(group, &mut obj)?;
        }

        // Trailing data: the original hands back lossy UTF-8 text.
        if self.pos < self.bytes.len() {
            let data = String::from_utf8_lossy(&self.bytes[self.pos..]).into_owned();
            obj.insert("data".into(), Value::String(data));
        }

        Ok(Value::Object(obj))
    }

    fn read_group(&mut self, group_tag: u8, obj: &mut BTreeMap<String, Value>) -> Result<()> {
        let name = match self.group_name(group_tag) {
            Some(name) => name,
            // Unknown delimiters end up keyed `undefined` in the original;
            // refusing beats writing JSON with an "undefined" key.
            None => return Err(IppError::new(format!("unknown group tag {group_tag:#04x}"))),
        };

        let mut group: BTreeMap<String, Value> = BTreeMap::new();
        // Attributes follow until the next delimiter (0x00-0x0F).
        while self.pos < self.bytes.len() && self.peek(0).is_some_and(|b| b >= 0x0F) {
            self.read_attr(&mut group)?;
        }

        match obj.get_mut(&name) {
            Some(Value::Array(existing)) => existing.push(Value::Object(group)),
            Some(existing) => {
                let first = existing.clone();
                *existing = Value::Array(vec![first, Value::Object(group)]);
            }
            None => {
                obj.insert(name, Value::Object(group));
            }
        }
        Ok(())
    }

    fn group_name(&self, tag: u8) -> Option<String> {
        let name = match tag {
            tags::OPERATION_ATTRIBUTES => "operation-attributes-tag",
            tags::JOB_ATTRIBUTES => "job-attributes-tag",
            tags::PRINTER_ATTRIBUTES => "printer-attributes-tag",
            tags::UNSUPPORTED_ATTRIBUTES => "unsupported-attributes-tag",
            0x06 => "subscription-attributes-tag",
            0x07 => "event-notification-attributes-tag",
            0x08 => "resource-attributes-tag",
            0x09 => "document-attributes-tag",
            _ => return None,
        };
        Some(name.to_string())
    }

    fn read_attr(&mut self, group: &mut BTreeMap<String, Value>) -> Result<()> {
        let mut tag = self.read1()?;
        if tag == 0x7f {
            // tags.extension: a 4-byte tag follows.
            tag = u8::try_from(self.read4()?)
                .map_err(|_| IppError::new("extended tag out of range"))?;
        }
        let name_len = self.read2()?;
        let name = self.read_str(name_len.max(0) as usize, false)?;
        let value = self.read_values(tag, &name)?;
        group.insert(name, value);
        Ok(())
    }

    fn has_additional_value(&self) -> bool {
        let current = match self.peek(0) {
            Some(b) => b,
            None => return false,
        };
        current != tags::MEMBER_ATTR_NAME
            && current != tags::END_COLLECTION
            && current != tags::END_OF_ATTRIBUTES
            && self.peek(1) == Some(0x00)
            && self.peek(2) == Some(0x00)
    }

    fn read_values(&mut self, tag: u8, name: &str) -> Result<Value> {
        let value = self.read_value(tag, name)?;
        if !self.has_additional_value() {
            return Ok(value);
        }
        let mut values = vec![value];
        loop {
            let ty = self.read1()?;
            let _ = self.read2()?; // empty name
            values.push(self.read_value(ty, name)?);
            if !self.has_additional_value() {
                break;
            }
        }
        Ok(Value::Array(values))
    }

    fn read_value(&mut self, tag: u8, name: &str) -> Result<Value> {
        let length = self.read2()?;
        let _ = length; // length is consumed inside each branch via read_str
        match tag {
            tags::ENUM => {
                let val = self.read4()?;
                let mapped = self
                    .reg
                    .enums_by_id
                    .get(name)
                    .and_then(|table| table.get(val.max(0) as usize))
                    .and_then(|x| x.clone());
                Ok(match mapped {
                    Some(name) => Value::String(name),
                    None => Value::Number(val.into()),
                })
            }
            tags::INTEGER => Ok(Value::Number(self.read4()?.into())),
            tags::BOOLEAN => Ok(Value::Bool(self.read1()? != 0)),
            tags::RANGE_OF_INTEGER => {
                let low = self.read4()?;
                let high = self.read4()?;
                Ok(Value::Array(vec![Value::Number(low.into()), Value::Number(high.into())]))
            }
            tags::RESOLUTION => {
                let x = self.read4()?;
                let y = self.read4()?;
                let unit = self.read1()?;
                Ok(Value::Array(vec![
                    Value::Number(x.into()),
                    Value::Number(y.into()),
                    Value::String(
                        if unit == 0x03 { "dpi" } else { "dpcm" }.to_string(),
                    ),
                ]))
            }
            // The original builds a JS Date; over socket.io that reaches the
            // plugin as an ISO string. We render the same fields as text.
            tags::DATE_TIME => {
                let year = self.read2()?;
                let month = self.read1()?;
                let day = self.read1()?;
                let hour = self.read1()?;
                let minute = self.read1()?;
                let second = self.read1()?;
                let milli = self.read1()?;
                let sign = self.read1()?;
                let tz_hour = self.read1()?;
                let tz_minute = self.read1()?;
                Ok(Value::String(format!(
                    "{year:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}{:02}:{:02}",
                    month, day, hour, minute, second, milli,
                    sign as char, tz_hour, tz_minute
                )))
            }
            tags::TEXT_WITH_LANGUAGE | tags::NAME_WITH_LANGUAGE => {
                let lang_len = self.read2()?;
                let lang = self.read_str(lang_len.max(0) as usize, false)?;
                let val_len = self.read2()?;
                let val = self.read_str(val_len.max(0) as usize, false)?;
                Ok(Value::String(format!("{lang}{RS}{val}")))
            }
            tags::NAME_WITHOUT_LANGUAGE
            | tags::TEXT_WITHOUT_LANGUAGE
            | tags::OCTET_STRING
            | tags::MEMBER_ATTR_NAME => {
                self.read_str(length.max(0) as usize, false).map(Value::String)
            }
            tags::KEYWORD
            | tags::URI
            | tags::URI_SCHEME
            | tags::CHARSET
            | tags::NATURAL_LANGUAGE
            | tags::MIME_MEDIA_TYPE => self
                .read_str(length.max(0) as usize, true)
                .map(Value::String),
            tags::BEG_COLLECTION => {
                let _ = self.read_str(length.max(0) as usize, false)?;
                self.read_collection()
            }
            // The original logs and returns undefined for anything else,
            // including no-value. JSON drops undefined keys.
            _ => {
                if length > 0 {
                    let _ = self.read_str(length as usize, false)?;
                }
                Ok(Value::Null)
            }
        }
    }

    fn read_collection(&mut self) -> Result<Value> {
        let mut collection: BTreeMap<String, Value> = BTreeMap::new();
        loop {
            let tag = self.read1()?;
            if tag == tags::END_COLLECTION {
                break;
            }
            if tag != tags::MEMBER_ATTR_NAME {
                // Original: logs "unexpected:" and returns undefined.
                return Ok(Value::Null);
            }
            let _ = self.read2()?; // nametag name, discarded
            let member_name = self.read_value(tags::MEMBER_ATTR_NAME, "")?;
            let member_name = member_name.as_str().unwrap_or_default().to_string();
            let value = self.read_collection_item_value(&member_name)?;
            collection.insert(member_name, value);
        }
        let _ = self.read2()?; // endCollection name, discarded
        let _ = self.read2()?; // endCollection value, discarded
        Ok(Value::Object(collection))
    }

    fn read_collection_item_value(&mut self, name: &str) -> Result<Value> {
        let mut tag = self.read1()?;
        if tag == 0x7f {
            tag = u8::try_from(self.read4()?)
                .map_err(|_| IppError::new("extended tag out of range"))?;
        }
        let _ = self.read2()?; // value-tag name, discarded
        self.read_values(tag, name)
    }
}

// ------------------------------------------------------------------- printer

/// Parse a printer URL into the legacy `url.parse` shape the original
/// `ipp.Printer` stores on `this.url` and socket.io serialises into the
/// `ippPrinterConnected` payload. Only the shapes IPP printer URLs take are
/// handled: `scheme://[auth@]host[:port][/path][?query]`.
pub fn printer_connected_payload(url: &str, opt: Option<&Value>) -> Value {
    let (parts, href) = parse_url(url);
    let opt = opt.cloned().unwrap_or(Value::Null);
    let opt_str = |key: &str| -> Option<String> {
        match opt.get(key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        }
    };

    let uri = match opt_str("uri") {
        Some(uri) => uri,
        None => format!("ipp://{}{}", parts.host, parts.path),
    };

    let url_obj = obj(vec![
        ("protocol", Value::String(parts.protocol)),
        ("slashes", Value::Bool(true)),
        ("auth", opt_string_value(parts.auth)),
        ("host", Value::String(parts.host)),
        ("port", opt_string_value(parts.port)),
        ("hostname", Value::String(parts.hostname)),
        ("hash", opt_string_value(parts.hash)),
        ("search", opt_string_value(parts.search)),
        ("query", opt_string_value(parts.query)),
        ("pathname", Value::String(parts.pathname)),
        ("path", Value::String(parts.path)),
        ("href", Value::String(href)),
    ]);

    obj(vec![
        ("url", url_obj),
        (
            "version",
            Value::String(opt_str("version").unwrap_or_else(|| "2.0".into())),
        ),
        ("uri", Value::String(uri)),
        (
            "charset",
            Value::String(opt_str("charset").unwrap_or_else(|| "utf-8".into())),
        ),
        (
            "language",
            Value::String(opt_str("language").unwrap_or_else(|| "en-us".into())),
        ),
    ])
}

struct UrlParts {
    protocol: String,
    auth: Option<String>,
    host: String,
    port: Option<String>,
    hostname: String,
    hash: Option<String>,
    search: Option<String>,
    query: Option<String>,
    pathname: String,
    path: String,
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn opt_string_value(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Null)
}

fn parse_url(raw: &str) -> (UrlParts, String) {
    let (protocol, rest) = match raw.split_once("://") {
        Some((scheme, rest)) if !scheme.is_empty() => {
            (format!("{scheme}:"), rest.to_string())
        }
        _ => (
            "http:".to_string(),
            raw.trim_start_matches('/').to_string(),
        ),
    };

    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.clone(), String::new()),
    };

    let (auth, hostport) = match authority.rsplit_once('@') {
        Some((a, h)) => (Some(a.to_string()), h.to_string()),
        None => (None, authority),
    };
    let (hostname, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            (h.to_string(), Some(p.to_string()))
        }
        _ => (hostport.to_string(), None),
    };
    let host = match &port {
        Some(p) => format!("{hostname}:{p}"),
        None => hostname.clone(),
    };

    let (before_hash, hash) = match tail.split_once('#') {
        Some((b, h)) => (b.to_string(), Some(format!("#{h}"))),
        None => (tail, None),
    };
    let (path, search, query) = match before_hash.split_once('?') {
        Some((p, q)) => (
            p.to_string(),
            Some(format!("?{q}")),
            Some(q.to_string()),
        ),
        None => (before_hash.to_string(), None, None),
    };
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path
    };
    let full_path = match &search {
        Some(s) => format!("{path}{s}"),
        None => path.clone(),
    };

    // url.parse normalises href to protocol + '//' + host + path, which is
    // how e.g. http://printer:631 gains its trailing slash.
    let mut href = format!("{protocol}//{host}{full_path}");
    if let Some(hash) = &hash {
        href.push_str(hash);
    }

    (
        UrlParts {
            protocol,
            auth,
            host,
            port,
            hostname,
            hash,
            search,
            query,
            pathname: path.clone(),
            path: full_path,
        },
        href,
    )
}

/// Replicates `ipp.Printer#_message`: builds the base message and deep-merges
/// the caller's payload into it, hoisting `job-id`/`job-uri` and dropping
/// `printer-uri` when `job-uri` is present.
///
/// `message` must carry an `operation-attributes-tag` object, which is exactly
/// the invariant electron-hiprint's `Object.assign` default established before
/// calling `Printer.execute`. The original dereferenced the key before any
/// check, so a miss was a TypeError; the error message here matches what that
/// TypeError looked like in the callback.
pub fn printer_execute_message(
    url: &str,
    opt: Option<&Value>,
    action: Option<&str>,
    message: &Value,
) -> Result<Value> {
    let printer = printer_connected_payload(url, opt);
    let version = printer
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("2.0")
        .to_string();
    let charset = printer
        .get("charset")
        .and_then(Value::as_str)
        .unwrap_or("utf-8")
        .to_string();
    let language = printer
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("en-us")
        .to_string();
    let uri = printer
        .get("uri")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let op_attrs_value = message.get("operation-attributes-tag");
    let op_attrs = match op_attrs_value {
        Some(attrs @ Value::Object(_)) => attrs,
        _ => {
            return Err(IppError::new(
                "Cannot read properties of undefined (reading 'job-id')",
            ))
        }
    };

    // Base group in the original's insertion order: charset, language,
    // printer-uri, then the hoisted job id/uri.
    let mut base: BTreeMap<String, Value> = BTreeMap::new();
    base.insert("attributes-charset".into(), Value::String(charset));
    base.insert("attributes-natural-language".into(), Value::String(language));
    base.insert("printer-uri".into(), Value::String(uri));

    let job_id = op_attrs.get("job-id").filter(|v| !matches!(v, Value::Null));
    let job_uri = op_attrs.get("job-uri").filter(|v| !matches!(v, Value::Null));
    if let Some(job_id) = job_id {
        base.insert("job-id".into(), job_id.clone());
    } else if let Some(job_uri) = job_uri {
        base.insert("job-uri".into(), job_uri.clone());
    }

    let mut msg: BTreeMap<String, Value> = BTreeMap::new();
    msg.insert("version".into(), Value::String(version));
    if let Some(action) = action {
        msg.insert("operation".into(), Value::String(action.to_string()));
    }
    msg.insert("id".into(), Value::Null);
    msg.insert(
        "operation-attributes-tag".into(),
        deep_merge(&Value::Object(base), op_attrs),
    );
    if let Value::Object(entries) = message {
        for (key, value) in entries {
            if key == "operation-attributes-tag" {
                continue;
            }
            let base = msg.get(key).cloned().unwrap_or(Value::Null);
            msg.insert(key.clone(), deep_merge(&base, value));
        }
    }
    if job_uri.is_some() {
        if let Some(Value::Object(attrs)) = msg.get_mut("operation-attributes-tag") {
            attrs.remove("printer-uri");
        }
    }

    Ok(Value::Object(msg))
}

/// `util.extend(destination, source)`: plain objects merge recursively,
/// everything else (arrays, scalars) overwrites.
fn deep_merge(destination: &Value, source: &Value) -> Value {
    match (destination, source) {
        (Value::Object(dest), Value::Object(src)) => {
            let mut merged = dest.clone();
            for (key, value) in src {
                let base = dest.get(key).cloned().unwrap_or(Value::Null);
                merged.insert(key.clone(), deep_merge(&base, value));
            }
            Value::Object(merged)
        }
        (_, source) => source.clone(),
    }
}
