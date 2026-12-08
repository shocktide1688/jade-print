//! PRINTER_INFO_2.Status -> Chinese status text.
//!
//! The Electron client delegated this to `paper-size-info.exe`, whose C# table
//! is the source of the wording operators see in logs. This table reproduces
//! those strings from the MSDN PRINTER_INFO_2 status bits; the golden capture
//! on the verification machine confirmed `0 => 准备就绪（Ready）`. Wording for
//! rarer codes should be checked against a physical printer when available.

use hiprint_proto::socketio::Value;

/// Non-Windows placeholder for [`hiprint_core::platform::NetworkAddresses`].
#[cfg(not(windows))]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StubAddresses {
    pub ip: Option<String>,
    pub ipv6: Option<String>,
    pub mac: Option<String>,
}

/// Decoded status bits plus the human-readable summary.
pub fn status_message(status: u32) -> String {
    if status == 0 {
        return "准备就绪（Ready）".to_string();
    }
    let mut parts: Vec<&str> = Vec::new();
    for (bit, text) in STATUS_BITS {
        if status & bit != 0 {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        format!("状态码 {status}（未知）")
    } else {
        parts.join("、")
    }
}

const STATUS_BITS: &[(u32, &str)] = &[
    (1, "暂停（Paused）"),
    (2, "错误（Error）"),
    (4, "正在删除（Pending Deletion）"),
    (8, "卡纸（Paper Jam）"),
    (16, "缺纸（Paper Out）"),
    (32, "手动送纸（Manual Feed）"),
    (64, "纸张问题（Paper Problem）"),
    (128, "脱机（Offline）"),
    (256, "出纸盒已满（Output Bin Full）"),
    (512, "用户干预（User Intervention）"), // the Electron client treats busy/printing (512/1024) as printable
    (1024, "正在打印（Printing）"),
    (2048, "正在初始化（Initializing）"),
    (4096, "预热中（Warming Up）"),
    (8192, "墨粉不足（Toner Low）"),
    (16384, "无墨粉（No Toner）"),
    (32768, "无法打印页（Page Punt）"),
    (65536, "驱动未知（Driver Unknown）"),
    (131072, "舱门打开（Door Open）"),
    (262144, "服务器未知（Server Unknown）"),
    (524288, "等待中（Waiting）"),
    (1 << 21, "正在节省电力（Power Saving）"),
];

/// The `Status` value and its `StatusMsg` as one wire-shaped pair.
pub fn status_fields(status: u32) -> (u32, String) {
    (status, status_message(status))
}

/// Helper for building `PaperSizes` entries: the wire uses tenths of a mm.
pub fn paper_entry(
    paper_name: String,
    width_tenths: i32,
    height_tenths: i32,
    raw_kind: i64,
) -> Value {
    Value::from(serde_json::json!({
        "Height": height_tenths,
        "Kind": raw_kind,
        "PaperName": paper_name,
        "RawKind": raw_kind,
        "Width": width_tenths,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_ready() {
        assert_eq!(status_message(0), "准备就绪（Ready）");
    }

    #[test]
    fn printable_statuses_render() {
        // The whitelist the print gate allows: ready, busy, printing.
        assert_eq!(status_message(512), "用户干预（User Intervention）");
        assert_eq!(status_message(1024), "正在打印（Printing）");
    }

    #[test]
    fn combined_flags_join_in_order() {
        // offline + paper out
        assert_eq!(status_message(128 | 16), "缺纸（Paper Out）、脱机（Offline）");
    }

    #[test]
    fn unknown_code_is_reported_verbatim() {
        let text = status_message(0x4000_0000);
        assert!(text.contains("未知"), "{text}");
        assert!(text.contains("1073741824"), "{text}");
    }

    #[test]
    fn paper_entry_uses_wire_keys() {
        let v = paper_entry("A4".into(), 827, 1169, 9);
        assert_eq!(v.get("PaperName").and_then(Value::as_str), Some("A4"));
        assert_eq!(v.get("Width").and_then(Value::as_f64), Some(827.0));
        assert_eq!(v.get("Height").and_then(Value::as_f64), Some(1169.0));
        assert_eq!(v.get("RawKind").and_then(Value::as_f64), Some(9.0));
        assert_eq!(v.get("Kind").and_then(Value::as_f64), Some(9.0));
    }
}
