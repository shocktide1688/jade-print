//! Configuration store, compatible with the `electron-store` file the Electron
//! client reads and writes.
//!
//! The on-disk shape is a flat JSON object, so an existing
//! `%APPDATA%\electron-hiprint\config.json` can be loaded as-is. Key names,
//! defaults and validation mirror the schema in `tools/utils.js` of the
//! Electron client.
//!
//! Two deliberate departures from the original, both chosen to avoid
//! regressions rather than to "improve" behaviour:
//!
//! * `port` is parsed as a wide integer and only checked against the old
//!   schema's `minimum: 10000` at load time. A port above 65535 cannot be
//!   bound, but the Electron client still started in that case (the socket
//!   server simply failed to listen), so rejecting it at load would turn a
//!   degraded-but-running install into a dead one. [`Config::bindable_port`]
//!   reports it when the server actually needs it.
//! * Unknown keys are preserved on save rather than dropped. Downstream forks
//!   ("二开") inject their own keys through `config.json`, and the settings
//!   window round-trips the whole object (`store.set(this.formData)`), so
//!   silently discarding them would break those deployments.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const DEFAULT_PORT: u16 = 17521;
pub const DEFAULT_PLUGIN_VERSION: &str = "0.0.60";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot read config at {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write config at {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("config at {path} is not valid JSON: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

/// Platform-specific fallbacks for the two path-valued settings. The Electron
/// client resolves these from `app.getPath("logs")` and `app.getPath("temp")`,
/// which have no Rust equivalent, so the caller supplies them.
#[derive(Debug, Clone)]
pub struct PlatformDefaults {
    pub log_dir: PathBuf,
    pub pdf_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "mainTitle")]
    pub main_title: String,
    #[serde(rename = "nickName")]
    pub nick_name: String,
    #[serde(rename = "openAtLogin")]
    pub open_at_login: bool,
    #[serde(rename = "openAsHidden")]
    pub open_as_hidden: bool,
    #[serde(rename = "connectTransit")]
    pub connect_transit: bool,
    #[serde(rename = "transitUrl")]
    pub transit_url: String,
    #[serde(rename = "transitToken")]
    pub transit_token: String,
    #[serde(rename = "allowNotify")]
    pub allow_notify: bool,
    #[serde(rename = "closeType")]
    pub close_type: String,
    /// Parsed wide on purpose: see the module docs.
    pub port: u32,
    /// Empty string means "no authentication", matching the Electron client.
    pub token: String,
    #[serde(rename = "pluginVersion")]
    pub plugin_version: String,
    #[serde(rename = "logPath")]
    pub log_path: Option<String>,
    #[serde(rename = "pdfPath")]
    pub pdf_path: Option<String>,
    #[serde(rename = "defaultPrinter")]
    pub default_printer: String,
    #[serde(rename = "disabledGpu")]
    pub disabled_gpu: bool,
    #[serde(rename = "rePrint")]
    pub re_print: bool,

    /// Keys we do not know about, kept so that saving does not destroy them.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            main_title: "Jade Print".into(),
            nick_name: String::new(),
            open_at_login: true,
            open_as_hidden: true,
            connect_transit: false,
            transit_url: String::new(),
            transit_token: String::new(),
            allow_notify: true,
            close_type: "tray".into(),
            port: u32::from(DEFAULT_PORT),
            token: String::new(),
            plugin_version: DEFAULT_PLUGIN_VERSION.into(),
            log_path: None,
            pdf_path: None,
            default_printer: String::new(),
            disabled_gpu: false,
            re_print: true,
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Load from disk, filling in defaults for absent keys and resolving the
    /// two path settings against `defaults` when they were never set.
    ///
    /// A missing file is not an error: it yields the defaults, which is what a
    /// first run looks like.
    pub fn load(path: &Path, defaults: &PlatformDefaults) -> Result<Config, ConfigError> {
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(text) => {
                // An empty or whitespace-only file is treated as "no config yet";
                // electron-store tolerates this too.
                if text.trim().is_empty() {
                    Config::default()
                } else {
                    serde_json::from_str(&text).map_err(|source| ConfigError::Parse {
                        path: path.to_path_buf(),
                        source,
                    })?
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.to_path_buf(),
                    source,
                })
            }
        };
        cfg.apply_platform_defaults(defaults);
        cfg.validate()?;
        Ok(cfg)
    }

    /// Parse a full settings object as submitted by the settings window.
    /// The window round-trips the entire store, so this replaces all known
    /// keys while keeping unknown ones.
    pub fn from_settings_json(
        value: Value,
        defaults: &PlatformDefaults,
    ) -> Result<Config, ConfigError> {
        let mut cfg: Config =
            serde_json::from_value(value).map_err(|e| ConfigError::Invalid(e.to_string()))?;
        cfg.apply_platform_defaults(defaults);
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn apply_platform_defaults(&mut self, defaults: &PlatformDefaults) {
        if self.log_path.as_deref().unwrap_or("").is_empty() {
            self.log_path = Some(defaults.log_dir.to_string_lossy().into_owned());
        }
        if self.pdf_path.as_deref().unwrap_or("").is_empty() {
            self.pdf_path = Some(defaults.pdf_dir.to_string_lossy().into_owned());
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.port < 10_000 {
            return Err(ConfigError::Invalid(format!(
                "port must be at least 10000, got {}",
                self.port
            )));
        }
        if !matches!(self.close_type.as_str(), "tray" | "quit") {
            return Err(ConfigError::Invalid(format!(
                r#"closeType must be "tray" or "quit", got {:?}"#,
                self.close_type
            )));
        }
        if self.plugin_version.contains('_') {
            // The plugin loader derives the version from the filename by
            // splitting on the first underscore, so an underscore in the
            // version would make it unloadable.
            return Err(ConfigError::Invalid(format!(
                "pluginVersion must not contain '_', got {:?}",
                self.plugin_version
            )));
        }
        if self.connect_transit
            && (self.transit_url.is_empty() || self.transit_token.is_empty())
        {
            return Err(ConfigError::Invalid(
                "connectTransit requires both transitUrl and transitToken".into(),
            ));
        }
        Ok(())
    }

    /// The port to actually bind, checked separately from [`Config::validate`]
    /// so that an out-of-range value degrades the socket server rather than
    /// preventing the app from starting.
    pub fn bindable_port(&self) -> Result<u16, ConfigError> {
        u16::try_from(self.port).map_err(|_| {
            ConfigError::Invalid(format!(
                "port {} cannot be bound; choose a value between 10000 and 65535",
                self.port
            ))
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| ConfigError::Invalid(e.to_string()))?;
        std::fs::write(path, json).map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Whether an incoming handshake token is acceptable.
    ///
    /// An empty configured token disables authentication entirely, which is the
    /// Electron client's behaviour and is relied on by existing deployments.
    pub fn token_matches(&self, provided: Option<&str>) -> bool {
        if self.token.is_empty() {
            return true;
        }
        provided == Some(self.token.as_str())
    }

    /// Whether the transit client should connect at all.
    pub fn transit_enabled(&self) -> bool {
        self.connect_transit && !self.transit_url.is_empty() && !self.transit_token.is_empty()
    }

    pub fn log_dir(&self) -> PathBuf {
        PathBuf::from(self.log_path.clone().unwrap_or_default())
    }

    pub fn pdf_dir(&self) -> PathBuf {
        PathBuf::from(self.pdf_path.clone().unwrap_or_default())
    }

    /// The object the settings window expects from `store.store`: every known
    /// key with defaults applied, plus any unknown keys.
    pub fn to_settings_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("mainTitle".into(), Value::String(self.main_title.clone()));
        map.insert("nickName".into(), Value::String(self.nick_name.clone()));
        map.insert("openAtLogin".into(), Value::Bool(self.open_at_login));
        map.insert("openAsHidden".into(), Value::Bool(self.open_as_hidden));
        map.insert("connectTransit".into(), Value::Bool(self.connect_transit));
        map.insert("transitUrl".into(), Value::String(self.transit_url.clone()));
        map.insert(
            "transitToken".into(),
            Value::String(self.transit_token.clone()),
        );
        map.insert("allowNotify".into(), Value::Bool(self.allow_notify));
        map.insert("closeType".into(), Value::String(self.close_type.clone()));
        map.insert("port".into(), Value::from(self.port));
        map.insert("token".into(), Value::String(self.token.clone()));
        map.insert(
            "pluginVersion".into(),
            Value::String(self.plugin_version.clone()),
        );
        map.insert(
            "logPath".into(),
            Value::String(self.log_path.clone().unwrap_or_default()),
        );
        map.insert(
            "pdfPath".into(),
            Value::String(self.pdf_path.clone().unwrap_or_default()),
        );
        map.insert(
            "defaultPrinter".into(),
            Value::String(self.default_printer.clone()),
        );
        map.insert("disabledGpu".into(), Value::Bool(self.disabled_gpu));
        map.insert("rePrint".into(), Value::Bool(self.re_print));
        for (k, v) in &self.extra {
            map.insert(k.clone(), v.clone());
        }
        Value::Object(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn defaults() -> PlatformDefaults {
        PlatformDefaults {
            log_dir: PathBuf::from("/var/log/hiprint"),
            pdf_dir: PathBuf::from("/tmp"),
        }
    }

    #[test]
    fn defaults_match_the_electron_schema() {
        let c = Config::default();
        assert_eq!(c.main_title, "Jade Print");
        assert_eq!(c.port, 17521);
        assert_eq!(c.plugin_version, "0.0.60");
        assert_eq!(c.close_type, "tray");
        assert!(c.open_at_login);
        assert!(c.open_as_hidden);
        assert!(c.allow_notify);
        assert!(c.re_print);
        assert!(!c.connect_transit);
        assert!(!c.disabled_gpu);
        assert_eq!(c.token, "");
        assert_eq!(c.default_printer, "");
    }

    #[test]
    fn reads_an_existing_electron_store_file() {
        let dir = std::env::temp_dir().join(format!("hiprint-cfg-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            serde_json::to_string(&json!({
                "mainTitle": "收银打印",
                "port": 18000,
                "token": "secret",
                "pluginVersion": "0.0.56",
                "closeType": "quit",
                "defaultPrinter": "XP-58",
                "logPath": "D:\\logs",
                "pdfPath": "D:\\pdf"
            }))
            .unwrap(),
        )
        .unwrap();

        let cfg = Config::load(&path, &defaults()).unwrap();
        assert_eq!(cfg.main_title, "收银打印");
        assert_eq!(cfg.port, 18000);
        assert_eq!(cfg.token, "secret");
        assert_eq!(cfg.plugin_version, "0.0.56");
        assert_eq!(cfg.close_type, "quit");
        assert_eq!(cfg.default_printer, "XP-58");
        // Explicit paths win over platform defaults.
        assert_eq!(cfg.log_dir(), PathBuf::from("D:\\logs"));
        assert_eq!(cfg.pdf_dir(), PathBuf::from("D:\\pdf"));
        // Absent keys fall back to schema defaults.
        assert!(cfg.open_at_login);
        assert!(cfg.re_print);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_file_yields_defaults_with_platform_paths() {
        let path = std::env::temp_dir().join("hiprint-does-not-exist/config.json");
        let cfg = Config::load(&path, &defaults()).unwrap();
        assert_eq!(cfg.port, u32::from(DEFAULT_PORT));
        assert_eq!(cfg.log_dir(), PathBuf::from("/var/log/hiprint"));
        assert_eq!(cfg.pdf_dir(), PathBuf::from("/tmp"));
    }

    #[test]
    fn empty_file_yields_defaults() {
        let dir = std::env::temp_dir().join(format!("hiprint-cfg-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "   \n").unwrap();
        let cfg = Config::load(&path, &defaults()).unwrap();
        assert_eq!(cfg.port, u32::from(DEFAULT_PORT));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preserves_unknown_keys_through_a_save_round_trip() {
        let dir = std::env::temp_dir().join(format!("hiprint-cfg-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            serde_json::to_string(&json!({
                "port": 17521,
                "customForkSetting": {"a": 1},
                "anotherOne": "keep me"
            }))
            .unwrap(),
        )
        .unwrap();

        let cfg = Config::load(&path, &defaults()).unwrap();
        assert_eq!(cfg.extra.get("anotherOne").unwrap(), &json!("keep me"));

        // The settings window writes the whole object back.
        let submitted = cfg.to_settings_json();
        let reloaded = Config::from_settings_json(submitted, &defaults()).unwrap();
        assert_eq!(
            reloaded.extra.get("customForkSetting").unwrap(),
            &json!({"a": 1})
        );
        assert_eq!(reloaded.extra.get("anotherOne").unwrap(), &json!("keep me"));

        reloaded.save(&path).unwrap();
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk["anotherOne"], json!("keep me"));
        assert_eq!(on_disk["customForkSetting"], json!({"a": 1}));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_invalid_values() {
        let c = Config {
            port: 9999,
            ..Config::default()
        };
        assert!(matches!(c.validate(), Err(ConfigError::Invalid(_))));

        let c = Config {
            close_type: "minimise".into(),
            ..Config::default()
        };
        assert!(matches!(c.validate(), Err(ConfigError::Invalid(_))));

        let c = Config {
            plugin_version: "0.0.60_beta".into(),
            ..Config::default()
        };
        assert!(matches!(c.validate(), Err(ConfigError::Invalid(_))));

        let c = Config {
            connect_transit: true,
            ..Config::default()
        };
        assert!(matches!(c.validate(), Err(ConfigError::Invalid(_))));
    }

    /// A port above 65535 could never have bound in the Electron client either,
    /// but that client still started. Config loading must not regress that into
    /// a startup failure; only binding reports the problem.
    #[test]
    fn unbindable_port_loads_but_fails_at_bind_time() {
        let dir = std::env::temp_dir().join(format!("hiprint-cfg-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"port":70000}"#).unwrap();

        let cfg = Config::load(&path, &defaults()).expect("config must still load");
        assert_eq!(cfg.port, 70_000);
        assert!(matches!(
            cfg.bindable_port(),
            Err(ConfigError::Invalid(_))
        ));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bindable_port_accepts_normal_values() {
        let cfg = Config::default();
        assert_eq!(cfg.bindable_port().unwrap(), 17521);
    }

    #[test]
    fn token_gating() {
        let mut c = Config::default();
        // Empty token disables auth, as in the Electron client.
        assert!(c.token_matches(None));
        assert!(c.token_matches(Some("anything")));

        c.token = "secret".into();
        assert!(c.token_matches(Some("secret")));
        assert!(!c.token_matches(Some("wrong")));
        assert!(!c.token_matches(None));
    }

    #[test]
    fn transit_requires_all_three_settings() {
        let mut c = Config::default();
        assert!(!c.transit_enabled());
        c.connect_transit = true;
        assert!(!c.transit_enabled());
        c.transit_url = "http://transit".into();
        assert!(!c.transit_enabled());
        c.transit_token = "t".into();
        assert!(c.transit_enabled());
    }

    #[test]
    fn settings_json_contains_every_schema_key() {
        let cfg = Config::default();
        let v = cfg.to_settings_json();
        for key in [
            "mainTitle",
            "nickName",
            "openAtLogin",
            "openAsHidden",
            "connectTransit",
            "transitUrl",
            "transitToken",
            "allowNotify",
            "closeType",
            "port",
            "token",
            "pluginVersion",
            "logPath",
            "pdfPath",
            "defaultPrinter",
            "disabledGpu",
            "rePrint",
        ] {
            assert!(v.get(key).is_some(), "missing key {key}");
        }
    }
}
