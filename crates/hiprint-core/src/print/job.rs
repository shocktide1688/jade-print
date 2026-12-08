//! Print job and render request types, with the default values the Electron
//! client's wire contract promises.
//!
//! Every default here corresponds to a `??` in `src/print.js` or
//! `src/render.js`. They are part of what plugin clients rely on, so they are
//! pinned by tests rather than left to the printing backend.

use hiprint_proto::socketio::Value;

/// Which socket the job arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientType {
    Local,
    Transit,
}

impl ClientType {
    pub fn as_str(self) -> &'static str {
        match self {
            ClientType::Local => "local",
            ClientType::Transit => "transit",
        }
    }
}

/// How the job should be produced. `type` is matched case-insensitively, as in
/// the Electron client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// No `type`, or anything unrecognised: render HTML and print it.
    Html,
    /// Render HTML to a PDF, then spool the PDF.
    Pdf,
    /// Download `pdf_path` (http/https) and spool it.
    UrlPdf,
    /// Spool the binary in `pdf_blob`.
    BlobPdf,
}

impl JobKind {
    pub fn from_type(value: Option<&str>) -> JobKind {
        match value.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("pdf") => JobKind::Pdf,
            Some("url_pdf") => JobKind::UrlPdf,
            Some("blob_pdf") => JobKind::BlobPdf,
            _ => JobKind::Html,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplexMode {
    Simplex,
    ShortEdge,
    LongEdge,
}

impl DuplexMode {
    fn from_str(value: &str) -> Option<DuplexMode> {
        match value {
            "simplex" => Some(DuplexMode::Simplex),
            "shortEdge" => Some(DuplexMode::ShortEdge),
            "longEdge" => Some(DuplexMode::LongEdge),
            _ => None,
        }
    }
}

/// Margin selection, mirroring Electron's `margins` option.
#[derive(Debug, Clone, PartialEq)]
pub enum Margins {
    /// `marginType: "none"` — the default.
    None,
    /// `marginType: "default"`
    Default,
    /// `marginType: "printableArea"`
    PrintableArea,
    /// `marginType: "custom"`, or an object carrying the four values.
    Custom {
        top: f64,
        bottom: f64,
        left: f64,
        right: f64,
    },
}

impl Margins {
    fn from_value(value: Option<&Value>) -> Option<Margins> {
        let value = value?;
        if value == &Value::Null {
            return None;
        }
        let kind = value.get("marginType").and_then(Value::as_str);
        match kind {
            Some("none") => Some(Margins::None),
            Some("default") => Some(Margins::Default),
            Some("printableArea") => Some(Margins::PrintableArea),
            Some("custom") => Some(Margins::Custom {
                top: number(value.get("top"), 0.0),
                bottom: number(value.get("bottom"), 0.0),
                left: number(value.get("left"), 0.0),
                right: number(value.get("right"), 0.0),
            }),
            // No marginType but numeric fields present: treat as custom.
            _ => {
                let has_numbers = ["top", "bottom", "left", "right"]
                    .iter()
                    .any(|k| matches!(value.get(k), Some(Value::Number(_))));
                if has_numbers {
                    Some(Margins::Custom {
                        top: number(value.get("top"), 0.0),
                        bottom: number(value.get("bottom"), 0.0),
                        left: number(value.get("left"), 0.0),
                        right: number(value.get("right"), 0.0),
                    })
                } else {
                    None
                }
            }
        }
    }
}

/// Paper size. Custom sizes arrive in microns because the wire contract
/// multiplies millimetres by 1000.
#[derive(Debug, Clone, PartialEq)]
pub enum PageSize {
    Named(String),
    Custom { width: f64, height: f64 },
}

impl PageSize {
    fn from_value(value: Option<&Value>) -> Option<PageSize> {
        let value = value?;
        match value {
            Value::String(s) if !s.is_empty() => Some(PageSize::Named(s.clone())),
            Value::Object(_) => {
                let width = value.get("width").and_then(Value::as_f64)?;
                let height = value.get("height").and_then(Value::as_f64)?;
                Some(PageSize::Custom { width, height })
            }
            _ => None,
        }
    }
}

/// Parameters for printing rendered HTML, matching `webContents.print`.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintParams {
    pub silent: bool,
    pub print_background: bool,
    pub color: bool,
    pub margins: Margins,
    pub landscape: bool,
    pub scale_factor: f64,
    pub pages_per_sheet: u32,
    pub collate: bool,
    pub copies: u32,
    /// Kept as the raw value: Electron accepts both a string and an object.
    pub page_ranges: Option<Value>,
    pub duplex_mode: Option<DuplexMode>,
    pub dpi: u32,
    pub header: Option<String>,
    pub footer: Option<String>,
    pub page_size: Option<PageSize>,
}

impl PrintParams {
    pub fn from_payload(payload: &Value) -> PrintParams {
        PrintParams {
            silent: truthy(payload.get("silent"), true),
            print_background: truthy(payload.get("printBackground"), true),
            color: truthy(payload.get("color"), true),
            margins: Margins::from_value(payload.get("margins")).unwrap_or(Margins::None),
            landscape: truthy(payload.get("landscape"), false),
            scale_factor: number(payload.get("scaleFactor"), 100.0),
            pages_per_sheet: number(payload.get("pagesPerSheet"), 1.0).max(1.0) as u32,
            collate: truthy(payload.get("collate"), true),
            copies: number(payload.get("copies"), 1.0).max(1.0) as u32,
            page_ranges: non_null(payload.get("pageRanges")).cloned(),
            duplex_mode: payload
                .get("duplexMode")
                .and_then(Value::as_str)
                .and_then(DuplexMode::from_str),
            dpi: number(payload.get("dpi"), 300.0).max(1.0) as u32,
            header: string_field(payload.get("header")),
            footer: string_field(payload.get("footer")),
            page_size: PageSize::from_value(payload.get("pageSize")),
        }
    }
}

/// Parameters for turning HTML into a PDF, matching `webContents.printToPDF`.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfParams {
    pub landscape: bool,
    pub display_header_footer: bool,
    pub print_background: bool,
    pub scale: f64,
    pub page_size: Option<PageSize>,
    pub margins: Option<Margins>,
    pub page_ranges: Option<Value>,
    /// HTML templates. Note that WebView2's PrintToPdf only supports plain text
    /// headers and footers, so these cannot be honoured on Windows.
    pub header_template: Option<String>,
    pub footer_template: Option<String>,
    pub prefer_css_page_size: bool,
}

impl PdfParams {
    /// `print.js` defaults `margins` to `{marginType:"none"}` while `render.js`
    /// leaves it unset; `default_margins` selects which behaviour applies.
    pub fn from_payload(payload: &Value, default_margins: bool) -> PdfParams {
        PdfParams {
            landscape: truthy(payload.get("landscape"), false),
            display_header_footer: truthy(payload.get("displayHeaderFooter"), false),
            print_background: truthy(payload.get("printBackground"), true),
            scale: number(payload.get("scale"), 1.0),
            page_size: PageSize::from_value(payload.get("pageSize")),
            margins: Margins::from_value(payload.get("margins")).or(if default_margins {
                Some(Margins::None)
            } else {
                None
            }),
            page_ranges: non_null(payload.get("pageRanges")).cloned(),
            header_template: string_field(payload.get("headerTemplate")),
            footer_template: string_field(payload.get("footerTemplate")),
            prefer_css_page_size: truthy(payload.get("preferCSSPageSize"), false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subset {
    Even,
    Odd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfScale {
    NoScale,
    Shrink,
    Fit,
}

/// `side` values, which name duplex modes differently from `duplexMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplexSide {
    Duplex,
    DuplexShort,
    DuplexLong,
    Simplex,
}

/// Parameters for spooling an existing PDF, using the names the Electron client
/// passed through to SumatraPDF / `lp`.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfPrintParams {
    pub pages: Option<String>,
    pub subset: Option<Subset>,
    pub orientation: Option<Orientation>,
    pub scale: Option<PdfScale>,
    pub monochrome: bool,
    pub side: Option<DuplexSide>,
    pub bin: Option<String>,
    pub paper_name: Option<String>,
    pub print_dialog: bool,
    pub copies: Option<u32>,
    /// Extra `lp` arguments, used on non-Windows platforms.
    pub unix_print_options: Vec<String>,
}

impl PdfPrintParams {
    pub fn from_payload(payload: &Value) -> PdfPrintParams {
        PdfPrintParams {
            pages: string_field(payload.get("pages")),
            subset: payload.get("subset").and_then(Value::as_str).and_then(|s| {
                match s {
                    "even" => Some(Subset::Even),
                    "odd" => Some(Subset::Odd),
                    _ => None,
                }
            }),
            orientation: payload
                .get("orientation")
                .and_then(Value::as_str)
                .and_then(|s| match s {
                    "portrait" => Some(Orientation::Portrait),
                    "landscape" => Some(Orientation::Landscape),
                    _ => None,
                }),
            scale: payload.get("scale").and_then(Value::as_str).and_then(|s| {
                match s {
                    "noscale" => Some(PdfScale::NoScale),
                    "shrink" => Some(PdfScale::Shrink),
                    "fit" => Some(PdfScale::Fit),
                    _ => None,
                }
            }),
            monochrome: truthy(payload.get("monochrome"), false),
            side: payload.get("side").and_then(Value::as_str).and_then(|s| {
                match s {
                    "duplex" => Some(DuplexSide::Duplex),
                    "duplexshort" => Some(DuplexSide::DuplexShort),
                    "duplexlong" => Some(DuplexSide::DuplexLong),
                    "simplex" => Some(DuplexSide::Simplex),
                    _ => None,
                }
            }),
            bin: string_field(payload.get("bin")),
            paper_name: string_field(payload.get("paperName")),
            print_dialog: truthy(payload.get("printDialog"), false),
            copies: payload
                .get("copies")
                .and_then(Value::as_f64)
                .map(|n| n.max(1.0) as u32),
            unix_print_options: match payload.get("unixPrintOptions") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.to_string())
                    .collect(),
                _ => Vec::new(),
            },
        }
    }
}

/// A print job ready to hand to the platform layer.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJob {
    pub task_id: String,
    pub client_type: ClientType,
    pub socket_id: Option<String>,
    pub reply_id: Option<Value>,
    pub template_id: Option<String>,
    /// The printer the caller asked for, before default resolution.
    pub requested_printer: Option<String>,
    /// The printer actually selected. Filled in by the event layer.
    pub device_name: String,
    pub kind: JobKind,
    pub html: Option<String>,
    pub pdf_path: Option<String>,
    pub pdf_blob: Option<Vec<u8>>,
    pub params: PrintParams,
    pub pdf_params: PdfParams,
    pub pdf_print_params: PdfPrintParams,
    /// Page count reported by the renderer. `None` on a reprint, which reuses
    /// the value stored with the original job.
    pub page_num: Option<i64>,
    pub re_print_able: bool,
    /// The whole payload as received, for `print_logs.data`. Binary blobs are
    /// stripped, matching the Electron client, which deleted `pdf_blob` before
    /// logging.
    pub raw: Value,
}

impl PrintJob {
    pub fn params_for_kind(&self) -> &'static str {
        match self.kind {
            JobKind::Html => "HTML",
            JobKind::Pdf => "PDF",
            JobKind::UrlPdf => "URL_PDF",
            JobKind::BlobPdf => "BLOB_PDF",
        }
    }
}

/// A `render-*` request.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderRequest {
    pub task_id: String,
    pub client_type: ClientType,
    pub socket_id: Option<String>,
    pub reply_id: Option<Value>,
    /// Kept as a `Value` because it may come from `template.id`, which is
    /// whatever the template JSON declared — not necessarily a string.
    pub template_id: Option<Value>,
    pub requested_printer: Option<String>,
    pub device_name: Option<String>,
    /// `template` JSON, or `html` when the caller supplies markup directly.
    pub template: Option<Value>,
    pub data: Option<Value>,
    pub html: Option<String>,
    pub params: PrintParams,
    pub pdf_params: PdfParams,
    pub raw: Value,
}

/// What a completed print produced.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintOutcome {
    pub device_name: String,
    pub page_num: Option<i64>,
}

fn non_null(value: Option<&Value>) -> Option<&Value> {
    match value {
        Some(Value::Null) | None => None,
        other => other,
    }
}

fn string_field(value: Option<&Value>) -> Option<String> {
    match non_null(value)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// JavaScript-ish truthiness with a default for absent values, matching `??`
/// followed by the coercion the print APIs applied.
fn truthy(value: Option<&Value>, default: bool) -> bool {
    match non_null(value) {
        None => default,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(default),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Binary(b)) => !b.is_empty(),
        Some(Value::Null) => default,
    }
}

fn number(value: Option<&Value>, default: f64) -> f64 {
    match non_null(value) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.parse().unwrap_or(default),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn obj(pairs: &[(&str, Value)]) -> Value {
        Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    #[test]
    fn job_kind_is_case_insensitive() {
        assert_eq!(JobKind::from_type(None), JobKind::Html);
        assert_eq!(JobKind::from_type(Some("")), JobKind::Html);
        assert_eq!(JobKind::from_type(Some("html")), JobKind::Html);
        assert_eq!(JobKind::from_type(Some("PDF")), JobKind::Pdf);
        assert_eq!(JobKind::from_type(Some("Pdf")), JobKind::Pdf);
        assert_eq!(JobKind::from_type(Some("URL_PDF")), JobKind::UrlPdf);
        assert_eq!(JobKind::from_type(Some("Blob_Pdf")), JobKind::BlobPdf);
        // Anything unrecognised falls through to HTML, as in print.js.
        assert_eq!(JobKind::from_type(Some("something-else")), JobKind::Html);
    }

    #[test]
    fn print_params_apply_every_contract_default() {
        let p = PrintParams::from_payload(&Value::Null);
        assert!(p.silent);
        assert!(p.print_background);
        assert!(p.color);
        assert_eq!(p.margins, Margins::None);
        assert!(!p.landscape);
        assert_eq!(p.scale_factor, 100.0);
        assert_eq!(p.pages_per_sheet, 1);
        assert!(p.collate);
        assert_eq!(p.copies, 1);
        assert_eq!(p.page_ranges, None);
        assert_eq!(p.duplex_mode, None);
        assert_eq!(p.dpi, 300);
        assert_eq!(p.header, None);
        assert_eq!(p.footer, None);
        assert_eq!(p.page_size, None);
    }

    #[test]
    fn print_params_read_supplied_values() {
        let payload = obj(&[
            ("silent", Value::Bool(false)),
            ("printBackground", Value::Bool(false)),
            ("color", Value::Bool(false)),
            ("landscape", Value::Bool(true)),
            ("scaleFactor", Value::from(150u32)),
            ("pagesPerSheet", Value::from(2u32)),
            ("collate", Value::Bool(false)),
            ("copies", Value::from(3u32)),
            ("duplexMode", Value::String("longEdge".into())),
            ("dpi", Value::from(203u32)),
            ("header", Value::String("页头".into())),
            ("footer", Value::String("页尾".into())),
            ("pageSize", Value::String("A4".into())),
            (
                "margins",
                obj(&[
                    ("marginType", Value::String("custom".into())),
                    ("top", Value::from(10u32)),
                    ("bottom", Value::from(11u32)),
                    ("left", Value::from(12u32)),
                    ("right", Value::from(13u32)),
                ]),
            ),
        ]);
        let p = PrintParams::from_payload(&payload);
        assert!(!p.silent);
        assert!(!p.print_background);
        assert!(!p.color);
        assert!(p.landscape);
        assert_eq!(p.scale_factor, 150.0);
        assert_eq!(p.pages_per_sheet, 2);
        assert!(!p.collate);
        assert_eq!(p.copies, 3);
        assert_eq!(p.duplex_mode, Some(DuplexMode::LongEdge));
        assert_eq!(p.dpi, 203);
        assert_eq!(p.header.as_deref(), Some("页头"));
        assert_eq!(p.footer.as_deref(), Some("页尾"));
        assert_eq!(p.page_size, Some(PageSize::Named("A4".into())));
        assert_eq!(
            p.margins,
            Margins::Custom {
                top: 10.0,
                bottom: 11.0,
                left: 12.0,
                right: 13.0
            }
        );
    }

    #[test]
    fn explicit_false_is_not_replaced_by_the_default() {
        // `silent ?? true` only defaults on null/undefined, so `false` sticks.
        let payload = obj(&[("silent", Value::Bool(false))]);
        assert!(!PrintParams::from_payload(&payload).silent);
    }

    #[test]
    fn custom_page_size_keeps_the_micron_scale() {
        // The wire contract multiplies millimetres by 1000, so a 58mm roll
        // arrives as 58000.
        let payload = obj(&[(
            "pageSize",
            obj(&[
                ("width", Value::from(58_000u32)),
                ("height", Value::from(100_000u32)),
            ]),
        )]);
        assert_eq!(
            PrintParams::from_payload(&payload).page_size,
            Some(PageSize::Custom {
                width: 58_000.0,
                height: 100_000.0
            })
        );
    }

    #[test]
    fn zero_and_negative_counts_are_clamped() {
        let payload = obj(&[
            ("copies", Value::from(0u32)),
            ("pagesPerSheet", Value::from(0u32)),
            ("dpi", Value::from(0u32)),
        ]);
        let p = PrintParams::from_payload(&payload);
        assert_eq!(p.copies, 1);
        assert_eq!(p.pages_per_sheet, 1);
        assert_eq!(p.dpi, 1);
    }

    #[test]
    fn pdf_params_defaults_differ_between_print_and_render() {
        let p = PdfParams::from_payload(&Value::Null, true);
        assert!(!p.landscape);
        assert!(!p.display_header_footer);
        assert!(p.print_background);
        assert_eq!(p.scale, 1.0);
        assert_eq!(p.margins, Some(Margins::None));
        assert!(!p.prefer_css_page_size);

        // render.js leaves margins unset.
        let r = PdfParams::from_payload(&Value::Null, false);
        assert_eq!(r.margins, None);
    }

    #[test]
    fn pdf_params_read_templates_and_css_page_size() {
        let payload = obj(&[
            ("landscape", Value::Bool(true)),
            ("displayHeaderFooter", Value::Bool(true)),
            ("scale", Value::from(2u32)),
            ("preferCSSPageSize", Value::Bool(true)),
            ("headerTemplate", Value::String("<div>头</div>".into())),
            ("footerTemplate", Value::String("<div>尾</div>".into())),
            ("pageRanges", Value::String("1-5, 8".into())),
        ]);
        let p = PdfParams::from_payload(&payload, false);
        assert!(p.landscape);
        assert!(p.display_header_footer);
        assert_eq!(p.scale, 2.0);
        assert!(p.prefer_css_page_size);
        assert_eq!(p.header_template.as_deref(), Some("<div>头</div>"));
        assert_eq!(p.footer_template.as_deref(), Some("<div>尾</div>"));
        assert_eq!(p.page_ranges, Some(Value::String("1-5, 8".into())));
    }

    #[test]
    fn pdf_print_params_use_the_sumatra_names() {
        let payload = obj(&[
            ("pages", Value::String("1-3".into())),
            ("subset", Value::String("odd".into())),
            ("orientation", Value::String("landscape".into())),
            ("scale", Value::String("shrink".into())),
            ("monochrome", Value::Bool(true)),
            ("side", Value::String("duplexlong".into())),
            ("bin", Value::String("2".into())),
            ("paperName", Value::String("A4".into())),
            ("printDialog", Value::Bool(true)),
            ("copies", Value::from(4u32)),
            (
                "unixPrintOptions",
                Value::Array(vec![
                    Value::String("-o".into()),
                    Value::String("media=A4".into()),
                ]),
            ),
        ]);
        let p = PdfPrintParams::from_payload(&payload);
        assert_eq!(p.pages.as_deref(), Some("1-3"));
        assert_eq!(p.subset, Some(Subset::Odd));
        assert_eq!(p.orientation, Some(Orientation::Landscape));
        assert_eq!(p.scale, Some(PdfScale::Shrink));
        assert!(p.monochrome);
        assert_eq!(p.side, Some(DuplexSide::DuplexLong));
        assert_eq!(p.bin.as_deref(), Some("2"));
        assert_eq!(p.paper_name.as_deref(), Some("A4"));
        assert!(p.print_dialog);
        assert_eq!(p.copies, Some(4));
        assert_eq!(p.unix_print_options, vec!["-o", "media=A4"]);
    }

    #[test]
    fn pdf_print_params_defaults() {
        let p = PdfPrintParams::from_payload(&Value::Null);
        assert_eq!(p.pages, None);
        assert_eq!(p.subset, None);
        assert_eq!(p.orientation, None);
        assert_eq!(p.scale, None);
        assert!(!p.monochrome);
        assert_eq!(p.side, None);
        assert!(!p.print_dialog);
        assert_eq!(p.copies, None);
        assert!(p.unix_print_options.is_empty());
    }

    #[test]
    fn unrecognised_enum_values_are_ignored_rather_than_guessed() {
        let payload = obj(&[
            ("duplexMode", Value::String("sideways".into())),
            ("subset", Value::String("sometimes".into())),
            ("side", Value::String("both".into())),
            ("scale", Value::String("enlarge".into())),
        ]);
        assert_eq!(PrintParams::from_payload(&payload).duplex_mode, None);
        let p = PdfPrintParams::from_payload(&payload);
        assert_eq!(p.subset, None);
        assert_eq!(p.side, None);
        assert_eq!(p.scale, None);
    }

    #[test]
    fn margins_without_a_type_but_with_numbers_are_custom() {
        let payload = obj(&[(
            "margins",
            obj(&[
                ("top", Value::from(1u32)),
                ("bottom", Value::from(2u32)),
                ("left", Value::from(3u32)),
                ("right", Value::from(4u32)),
            ]),
        )]);
        assert_eq!(
            PrintParams::from_payload(&payload).margins,
            Margins::Custom {
                top: 1.0,
                bottom: 2.0,
                left: 3.0,
                right: 4.0
            }
        );
    }

    #[test]
    fn truthiness_matches_javascript_coercion() {
        assert!(truthy(Some(&Value::Bool(true)), false));
        assert!(!truthy(Some(&Value::Bool(false)), true));
        assert!(truthy(Some(&Value::from(1u32)), false));
        assert!(!truthy(Some(&Value::from(0u32)), true));
        assert!(truthy(Some(&Value::String("x".into())), false));
        assert!(!truthy(Some(&Value::String(String::new())), true));
        // Absent and null both fall back to the default.
        assert!(truthy(None, true));
        assert!(truthy(Some(&Value::Null), true));
    }

    #[test]
    fn page_ranges_object_survives_unchanged() {
        // Electron accepts an object for pageRanges; keep the shape intact.
        let payload = obj(&[(
            "pageRanges",
            obj(&[("from", Value::from(1u32)), ("to", Value::from(5u32))]),
        )]);
        let p = PrintParams::from_payload(&payload);
        assert_eq!(
            p.page_ranges,
            Some(obj(&[
                ("from", Value::from(1u32)),
                ("to", Value::from(5u32))
            ]))
        );
    }
}
