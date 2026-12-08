//! Golden tests against bytes and shapes captured from the real `ipp@2.0.1`
//! library (see `tests/fixtures/ipp-goldens.json`, produced by the capture
//! script in the migration notes).

use hiprint_proto::ipp;
use hiprint_proto::socketio::Value;
use serde_json::Value as Json;
use std::collections::BTreeMap;


fn goldens() -> &'static Json {
    static GOLDENS: std::sync::OnceLock<Json> = std::sync::OnceLock::new();
    GOLDENS.get_or_init(|| serde_json::from_str(include_str!("fixtures/ipp-goldens.json")).expect("goldens fixture parses"))
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn to_json(value: &Value) -> Json {
    serde_json::to_value(value.to_json_lossy()).unwrap()
}

fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

// --------------------------------------------------------------- byte level

#[test]
fn raw_get_jobs_is_byte_identical() {
    // Explicit id and insertion order that coincides with key order.
    let raw = obj(vec![
        ("version", Value::String("1.1".into())),
        ("operation", Value::String("Get-Jobs".into())),
        ("id", Value::Number(7.into())),
        (
            "operation-attributes-tag",
            obj(vec![
                ("requesting-user-name", Value::String("hiPrint".into())),
                ("which-jobs", Value::String("completed".into())),
            ]),
        ),
    ]);
    let mine = hex(ipp::serialize(&raw).unwrap());
    let expected = goldens()["cases"]["rawGetJobs"]["hex"].as_str().unwrap();
    assert_eq!(mine, expected);
}

#[test]
fn get_printer_attributes_matches_byte_for_byte_after_the_request_id() {
    // The original generated a random request id here, so the first 8 bytes
    // (version + operation + id) differ; everything after must match.
    let message = obj(vec![("operation-attributes-tag", obj(vec![]))]);
    let msg =
        ipp::printer_execute_message("http://192.168.1.50:631/ipp/print", None, Some("Get-Printer-Attributes"), &message)
            .unwrap();
    let mine = hex(ipp::serialize(&msg).unwrap());
    let expected = goldens()["cases"]["getPrinterAttributes"]["hex"].as_str().unwrap();
    assert_eq!(&mine[16..], &expected[16..], "body bytes");
    // Header shape is still deterministic otherwise: version 2.0, op 0x000b.
    assert!(mine.starts_with("0200000b"), "{mine}");
}

#[test]
fn unknown_groups_are_dropped_silently() {
    let raw = obj(vec![
        ("version", Value::String("2.0".into())),
        ("operation", Value::String("Get-Printer-Attributes".into())),
        ("id", Value::Number(5.into())),
        (
            "operation-attributes-tag",
            obj(vec![
                ("attributes-charset", Value::String("utf-8".into())),
                (
                    "attributes-natural-language",
                    Value::String("en-us".into()),
                ),
                ("printer-uri", Value::String("ipp://p/".into())),
            ]),
        ),
        // subscription-attributes-tag is not one of the four groups the
        // original serialises; it must be dropped, not rejected.
        (
            "subscription-attributes-tag",
            obj(vec![("notify-pull-method", Value::String("ippget".into()))]),
        ),
    ]);
    let mine = hex(ipp::serialize(&raw).unwrap());
    let expected = goldens()["behaviors"]["unknownGroupDropped"].as_str().unwrap();
    assert_eq!(mine, expected);
}

// ------------------------------------------------------------- parse level

fn hex(bytes: Vec<u8>) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn semantic_roundtrip(url: &str, action: &str, incoming: &Value, case: &str) {
    let msg =
        ipp::printer_execute_message(url, None, Some(action), incoming).unwrap();
    let bytes = ipp::serialize(&msg).unwrap();
    let parsed = ipp::parse(&bytes).unwrap();
    let mut mine = to_json(&parsed);
    let mut expected = goldens()["cases"][case]["reparsed"].clone();
    // The request id is random in both implementations; it is not part of the
    // comparison.
    if let Json::Object(map) = &mut mine {
        map.remove("id");
    }
    if let Json::Object(map) = &mut expected {
        map.remove("id");
    }
    assert_eq!(&mine, &expected, "case {case}\nmine:   {mine}\nexpected: {expected}");
}

#[test]
fn print_job_roundtrips_like_the_original() {
    let incoming = obj(vec![
        (
            "operation-attributes-tag",
            obj(vec![
                ("requesting-user-name", Value::String("hiPrint".into())),
                ("job-name", Value::String("订单小票".into())),
                ("document-format", Value::String("application/pdf".into())),
            ]),
        ),
        (
            "job-attributes-tag",
            obj(vec![
                ("copies", Value::Number(2.into())),
                ("sides", Value::String("one-sided".into())),
                ("print-quality", Value::String("high".into())),
            ]),
        ),
        (
            "data",
            Value::Binary(
                const_hex("JVBERi0xLjQK"),
            ),
        ),
    ]);
    semantic_roundtrip(
        "http://192.168.1.50:631/ipp/print",
        "Print-Job",
        &incoming,
        "printJob",
    );
}

#[test]
fn collections_and_enums_roundtrip_like_the_original() {
    let incoming = obj(vec![
        (
            "operation-attributes-tag",
            obj(vec![("requesting-user-name", Value::String("hiPrint".into()))]),
        ),
        (
            "job-attributes-tag",
            obj(vec![
                (
                    "media-col",
                    obj(vec![(
                        "media-size",
                        obj(vec![
                            ("x-dimension", Value::Number(580.into())),
                            ("y-dimension", Value::Number(1000.into())),
                        ]),
                    )]),
                ),
                (
                    "finishings",
                    Value::Array(vec![
                        Value::String("staple".into()),
                        Value::String("punch".into()),
                    ]),
                ),
                (
                    "orientation-requested",
                    Value::String("portrait".into()),
                ),
            ]),
        ),
        ("data", Value::Binary(b"hello".to_vec())),
    ]);
    semantic_roundtrip(
        "http://192.168.1.50:631/ipp/print",
        "Print-Job",
        &incoming,
        "printJobCollection",
    );
}

#[test]
fn job_uri_replaces_printer_uri() {
    let incoming = obj(vec![(
        "operation-attributes-tag",
        obj(vec![
            ("requesting-user-name", Value::String("hiPrint".into())),
            (
                "job-uri",
                Value::String("ipp://192.168.1.50:631/jobs/42".into()),
            ),
        ]),
    )]);
    semantic_roundtrip(
        "http://192.168.1.50:631/ipp/print",
        "Get-Job-Attributes",
        &incoming,
        "jobUri",
    );
}

#[test]
fn cancel_job_message_shape() {
    // cancelJob has no reparsed fixture; assert the group contents directly.
    let incoming = obj(vec![(
        "operation-attributes-tag",
        obj(vec![
            ("requesting-user-name", Value::String("hiPrint".into())),
            ("job-id", Value::Number(42.into())),
        ]),
    )]);
    let msg = ipp::printer_execute_message(
        "http://192.168.1.50:631/ipp/print",
        None,
        Some("Cancel-Job"),
        &incoming,
    )
    .unwrap();
    let bytes = ipp::serialize(&msg).unwrap();
    let parsed = ipp::parse(&bytes).unwrap();
    assert_eq!(
        parsed.get("operation").and_then(Value::as_str),
        Some("Cancel-Job")
    );
    let attrs = parsed.get("operation-attributes-tag").unwrap();
    assert_eq!(attrs.get("job-id").and_then(Value::as_f64), Some(42.0));
    assert_eq!(
        attrs.get("printer-uri").and_then(Value::as_str),
        Some("ipp://192.168.1.50:631/ipp/print")
    );
}

// ---------------------------------------------------------------- responses

#[test]
fn response_parses_to_the_exact_res_shape() {
    let bytes = unhex(goldens()["response"]["hex"].as_str().unwrap());
    let parsed = ipp::parse(&bytes).unwrap();
    let mine = to_json(&parsed);
    let expected = &goldens()["response"]["res"];
    assert_eq!(&mine, expected);
}

#[test]
fn overlapping_operation_and_status() {
    let bytes = ipp::serialize(&obj(vec![
        ("version", Value::String("2.0".into())),
        ("statusCode", Value::String("successful-ok".into())),
        ("id", Value::Number(1.into())),
    ]))
    .unwrap();
    let parsed = to_json(&ipp::parse(&bytes).unwrap());
    assert_eq!(&parsed, &goldens()["behaviors"]["overlappingOpAndStatus"]);
}

#[test]
fn print_job_response_parses_with_job_group() {
    let bytes = ipp::serialize(&obj(vec![
        ("version", Value::String("2.0".into())),
        ("statusCode", Value::String("successful-ok".into())),
        ("id", Value::Number(3.into())),
        (
            "operation-attributes-tag",
            obj(vec![("attributes-charset", Value::String("utf-8".into()))]),
        ),
        (
            "job-attributes-tag",
            obj(vec![
                ("job-id", Value::Number(42.into())),
                ("job-state", Value::String("processing".into())),
            ]),
        ),
    ]))
    .unwrap();
    let parsed = to_json(&ipp::parse(&bytes).unwrap());
    assert_eq!(&parsed, &goldens()["behaviors"]["printJobResponse"]);
}

// ----------------------------------------------------------------- printers

#[test]
fn printer_payload_matches_socket_io_serialisation() {
    let cases = &goldens()["printers"];
    let urls = [
        ("plain", "http://192.168.1.50:631/ipp/print", None),
        (
            "withOpts",
            "ipp://printer.local/ipp/print",
            Some(obj(vec![
                ("version", Value::String("1.1".into())),
                ("charset", Value::String("gbk".into())),
                ("language", Value::String("zh-cn".into())),
            ])),
        ),
        ("bareHost", "http://printer:631", None),
        ("noPort", "http://printer/ipp/print", None),
        ("ippScheme", "ipp://10.0.0.9/ipp", None),
    ];
    for (name, url, opt) in urls {
        let payload = ipp::printer_connected_payload(url, opt.as_ref());
        let mine = to_json(&payload);
        let expected = &cases[name];
        assert_eq!(&mine, expected, "printer case {name}\nmine: {mine}");
    }
}

// ------------------------------------------------------------ error paths

#[test]
fn unregistered_attributes_are_rejected_with_the_original_message() {
    // media-source is absent from this library's 2013-era IANA snapshot, so a
    // client sending it got "Unknown attribute: media-source" back.
    let incoming = obj(vec![
        (
            "operation-attributes-tag",
            obj(vec![("requesting-user-name", Value::String("hiPrint".into()))]),
        ),
        (
            "job-attributes-tag",
            obj(vec![("media-source", Value::String("tray-1".into()))]),
        ),
    ]);
    let msg = ipp::printer_execute_message(
        "http://192.168.1.50:631/ipp/print",
        None,
        Some("Print-Job"),
        &incoming,
    )
    .unwrap();
    let err = ipp::serialize(&msg).unwrap_err();
    assert_eq!(err.message, "Unknown attribute: media-source");
}

#[test]
fn missing_operation_attributes_tag_reports_the_original_type_error() {
    let incoming = obj(vec![]);
    let err = ipp::printer_execute_message(
        "http://192.168.1.50:631/ipp/print",
        None,
        Some("Get-Printer-Attributes"),
        &incoming,
    )
    .unwrap_err();
    // The original dereferenced msg['operation-attributes-tag']['job-id'].
    assert!(err.message.contains("reading 'job-id'"), "{}", err.message);
}

#[test]
fn non_buffer_data_is_rejected() {
    let raw = obj(vec![
        ("operation", Value::String("Print-Job".into())),
        (
            "operation-attributes-tag",
            obj(vec![
                ("attributes-charset", Value::String("utf-8".into())),
                (
                    "attributes-natural-language",
                    Value::String("en-us".into()),
                ),
                ("printer-uri", Value::String("ipp://p/".into())),
            ]),
        ),
        ("data", Value::String("not bytes".into())),
    ]);
    let err = ipp::serialize(&raw).unwrap_err();
    assert_eq!(err.message, "data must be a Buffer");
}

#[test]
fn unknown_operation_names_are_rejected() {
    let raw = obj(vec![
        ("operation", Value::String("Not-A-Real-Operation".into())),
        ("id", Value::Number(1.into())),
    ]);
    let err = ipp::serialize(&raw).unwrap_err();
    assert!(err.message.contains("unknown operation"), "{}", err.message);
}

#[test]
fn unregistered_collection_members_are_rejected() {
    let raw = obj(vec![
        ("operation", Value::String("Print-Job".into())),
        (
            "job-attributes-tag",
            obj(vec![(
                "media-col",
                obj(vec![(
                    "media-size",
                    obj(vec![(
                        "media-size-x-dimension",
                        Value::Number(580.into()),
                    )]),
                )]),
            )]),
        ),
    ]);
    let err = ipp::serialize(&raw).unwrap_err();
    assert!(
        err.message.contains("Unknown collection member"),
        "{}",
        err.message
    );
}

fn const_hex(base64: &str) -> Vec<u8> {
    // Tiny base64 decoder for the fixed fixture string; avoids a dependency.
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for c in base64.bytes() {
        if c == b'=' {
            break;
        }
        let value = TABLE.iter().position(|t| *t == c).unwrap() as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    out
}
