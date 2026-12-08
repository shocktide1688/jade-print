//! Plugin management: version discovery, bundled copy, npmmirror download
//! with HTTP status validation.
//!
//! File naming (wire contract — `render.html` builds the URL from it):
//! `{version}_vue-plugin-hiprint.js` + `{version}_print-lock.css`.
//! Version strings must not contain `_`.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Built-in versions shipped with the app (from the Electron `plugin/` dir).
#[allow(dead_code)]
pub const BUNDLED_VERSIONS: &[&str] = &["0.0.52", "0.0.54-fix", "0.0.56", "0.0.60"];

const JS_SUFFIX: &str = "_vue-plugin-hiprint.js";
const CSS_SUFFIX: &str = "_print-lock.css";

/// A plugin version available for use.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginVersion {
    pub version: String,
    pub has_js: bool,
    pub has_css: bool,
}

/// List versions already in the plugins directory.
pub fn list_versions(plugins_dir: &Path) -> Vec<PluginVersion> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(plugins_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(version) = name.strip_suffix(JS_SUFFIX) {
                let has_css =
                    plugins_dir.join(format!("{version}{CSS_SUFFIX}")).exists();
                out.push(PluginVersion {
                    version: version.to_string(),
                    has_js: true,
                    has_css,
                });
            }
        }
    }
    out.sort_by(|a, b| a.version.cmp(&b.version));
    out.dedup_by(|a, b| a.version == b.version);
    out
}

/// Ensure every bundled version is in the writable plugins dir.
/// Returns the number of files copied (for logging).
#[allow(dead_code)]
pub fn copy_bundled(plugins_dir: &Path, bundled_source: &Path) -> Result<u32, String> {
    std::fs::create_dir_all(plugins_dir).map_err(|e| e.to_string())?;
    let mut copied = 0u32;
    for version in BUNDLED_VERSIONS {
        for suffix in [JS_SUFFIX, CSS_SUFFIX] {
            let file_name = format!("{version}{suffix}");
            let src = bundled_source.join(&file_name);
            let dst = plugins_dir.join(&file_name);
            if src.exists() && !dst.exists() {
                std::fs::copy(&src, &dst).map_err(|e| {
                    format!("copy {file_name}: {e}")
                })?;
                copied += 1;
            }
        }
    }
    Ok(copied)
}

/// Download URL for a plugin file from npmmirror.
pub fn download_url(version: &str, file: &str) -> String {
    format!(
        "https://registry.npmmirror.com/vue-plugin-hiprint/{version}/files/dist/{file}"
    )
}

/// Validate a version string: no underscores (the loader splits on them).
pub fn validate_version(version: &str) -> Result<(), String> {
    if version.contains('_') {
        return Err(format!(
            "版本号不能包含下划线: {version:?} (loader 按 _ 切分文件名)"
        ));
    }
    if version.is_empty() {
        return Err("版本号不能为空".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jade-print-plugins-{name}-test"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validate_rejects_underscore_and_empty() {
        assert!(validate_version("0.0.60").is_ok());
        assert!(validate_version("0.0.54-fix").is_ok());
        assert!(validate_version("0.0.60_beta").is_err());
        assert!(validate_version("").is_err());
    }

    #[test]
    fn list_versions_detects_js_and_css() {
        let dir = temp_dir("list");
        std::fs::write(dir.join("0.0.60_vue-plugin-hiprint.js"), "// v60").unwrap();
        std::fs::write(dir.join("0.0.60_print-lock.css"), "body{}").unwrap();
        std::fs::write(dir.join("0.0.56_vue-plugin-hiprint.js"), "// v56").unwrap();

        let versions = list_versions(&dir);
        assert_eq!(versions.len(), 2);
        let v60 = versions.iter().find(|v| v.version == "0.0.60").unwrap();
        assert!(v60.has_js && v60.has_css);
        let v56 = versions.iter().find(|v| v.version == "0.0.56").unwrap();
        assert!(v56.has_js && !v56.has_css);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn copy_bundled_copies_missing_files_only() {
        let bundled = temp_dir("src");
        let plugins = temp_dir("dst");
        for v in BUNDLED_VERSIONS {
            std::fs::write(bundled.join(format!("{v}{JS_SUFFIX}"), ), "// js").unwrap();
            std::fs::write(bundled.join(format!("{v}{CSS_SUFFIX}")), "/* css */").unwrap();
        }

        let copied = copy_bundled(&plugins, &bundled).unwrap();
        assert_eq!(copied, BUNDLED_VERSIONS.len() as u32 * 2);

        // Second run copies nothing (already there).
        let copied2 = copy_bundled(&plugins, &bundled).unwrap();
        assert_eq!(copied2, 0);

        std::fs::remove_dir_all(&bundled).ok();
        std::fs::remove_dir_all(&plugins).ok();
    }

    #[test]
    fn download_url_has_correct_shape() {
        let url = download_url("0.0.60", "vue-plugin-hiprint.js");
        assert_eq!(
            url,
            "https://registry.npmmirror.com/vue-plugin-hiprint/0.0.60/files/dist/vue-plugin-hiprint.js"
        );
    }
}
