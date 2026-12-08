//! Wire-shaped types shared between the event layer and the platform layer.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One entry of the `printerList` payload.
///
/// Field names are part of the wire contract: plugin clients read them
/// directly, so they must match what `webContents.getPrintersAsync()` produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrinterInfo {
    pub name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    pub description: String,
    #[serde(rename = "isDefault")]
    pub is_default: bool,
    pub status: u32,
    /// Windows port name (PORTPROMPT:, USB001, …). Never serialised: the
    /// Electron `printerList` payload did not carry it.
    #[serde(skip)]
    pub port: String,
    /// Hyphenated keys, e.g. `printer-location`, `printer-make-and-model`,
    /// `system_driverinfo`.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl PrinterInfo {
    /// Statuses that must not block a print job.
    ///
    /// Windows allows 0 (ready), 512 and 1024 — the Electron client treats the
    /// latter two as busy/printing and lets the job through rather than failing
    /// it. Everything else is a printer fault.
    pub fn is_printable(&self) -> bool {
        matches!(self.status, 0 | 512 | 1024)
    }
}

/// One `getPaperSizeInfo` entry. Windows only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperSizeInfo {
    #[serde(rename = "PrinterName")]
    pub printer_name: String,
    #[serde(rename = "TaskNumber")]
    pub task_number: i64,
    #[serde(rename = "Status")]
    pub status: u32,
    #[serde(rename = "StatusMsg")]
    pub status_msg: String,
    #[serde(rename = "PaperSizes")]
    pub paper_sizes: Vec<PaperSize>,
}

/// Paper dimensions are in tenths of a millimetre, as `DeviceCapabilities`
/// reports them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperSize {
    #[serde(rename = "Height")]
    pub height: i64,
    #[serde(rename = "Kind")]
    pub kind: i64,
    #[serde(rename = "PaperName")]
    pub paper_name: String,
    #[serde(rename = "RawKind")]
    pub raw_kind: i64,
    #[serde(rename = "Width")]
    pub width: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn printer_info_uses_the_wire_field_names() {
        let p = PrinterInfo {
            name: "XP-58".into(),
            display_name: "XP-58".into(),
            description: "热敏小票打印机".into(),
            is_default: true,
            status: 0,
            port: String::new(),
            options: BTreeMap::from([
                ("printer-location".to_string(), "前台".to_string()),
                ("printer-make-and-model".to_string(), "Xprinter XP-58".to_string()),
                ("system_driverinfo".to_string(), "XP-58".to_string()),
            ]),
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["name"], "XP-58");
        assert_eq!(v["displayName"], "XP-58");
        assert_eq!(v["isDefault"], true);
        assert_eq!(v["status"], 0);
        assert_eq!(v["options"]["printer-location"], "前台");
        assert_eq!(v["options"]["printer-make-and-model"], "Xprinter XP-58");
        assert_eq!(v["options"]["system_driverinfo"], "XP-58");
    }

    #[test]
    fn printable_status_matches_the_windows_whitelist() {
        for status in [0u32, 512, 1024] {
            let p = PrinterInfo {
                name: "p".into(),
                display_name: "p".into(),
                description: String::new(),
                is_default: false,
                status,
                port: String::new(),
                options: BTreeMap::new(),
            };
            assert!(p.is_printable(), "status {status} should be allowed");
        }
        // 2 = error, 128 = offline, 8 = paper jam
        for status in [1u32, 2, 4, 8, 16, 32, 64, 128, 256, 2048] {
            let p = PrinterInfo {
                name: "p".into(),
                display_name: "p".into(),
                description: String::new(),
                is_default: false,
                status,
                port: String::new(),
                options: BTreeMap::new(),
            };
            assert!(!p.is_printable(), "status {status} should block printing");
        }
    }

    #[test]
    fn paper_size_info_keeps_pascal_case_keys() {
        let info = PaperSizeInfo {
            printer_name: "XP-58".into(),
            task_number: 0,
            status: 0,
            status_msg: "准备就绪（Ready）".into(),
            paper_sizes: vec![PaperSize {
                height: 1100,
                kind: 1,
                paper_name: "信纸".into(),
                raw_kind: 1,
                width: 850,
            }],
        };
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["PrinterName"], "XP-58");
        assert_eq!(v["TaskNumber"], 0);
        assert_eq!(v["Status"], 0);
        assert_eq!(v["StatusMsg"], "准备就绪（Ready）");
        assert_eq!(v["PaperSizes"][0]["PaperName"], "信纸");
        assert_eq!(v["PaperSizes"][0]["Height"], 1100);
        assert_eq!(v["PaperSizes"][0]["Width"], 850);
        assert_eq!(v["PaperSizes"][0]["RawKind"], 1);
        assert_eq!(v["PaperSizes"][0]["Kind"], 1);
    }

    #[test]
    fn printer_info_round_trips_through_json() {
        let original = PrinterInfo {
            name: "n".into(),
            display_name: "d".into(),
            description: "desc".into(),
            is_default: false,
            status: 512,
            port: String::new(),
            options: BTreeMap::from([("k".to_string(), "v".to_string())]),
        };
        let text = serde_json::to_string(&original).unwrap();
        let back: PrinterInfo = serde_json::from_str(&text).unwrap();
        assert_eq!(original, back);
        // And it is shaped like what a plugin client expects to parse.
        let as_json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(as_json.get("isDefault").is_some());
        assert_eq!(as_json["options"]["k"], json!("v"));
    }
}
