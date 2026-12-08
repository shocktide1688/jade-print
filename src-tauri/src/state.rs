//! Shared app state: the config snapshot for page injection and the live
//! config for the server/print paths. Writes go through `store_set` etc.,
//! which update both.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct AppState {
    pub config_path: PathBuf,
    /// Latest known config JSON, kept in sync for new-window injection.
    pub config_json: Arc<Mutex<String>>,
}

impl AppState {
    pub fn load(config_path: PathBuf) -> Result<(Self, hiprint_core::config::Config), String> {
        let defaults = hiprint_core::config::PlatformDefaults {
            log_dir: config_path
                .parent()
                .map(|p| p.join("logs"))
                .unwrap_or_else(|| PathBuf::from("logs")),
            pdf_dir: std::env::var("TEMP")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("pdf")),
        };
        let config = hiprint_core::config::Config::load(&config_path, &defaults)
            .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&config.to_settings_json())
            .map_err(|e| e.to_string())?;
        Ok((
            AppState {
                config_path,
                config_json: Arc::new(Mutex::new(json)),
            },
            config,
        ))
    }

    pub fn snapshot(&self) -> String {
        self.config_json
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "{}".into())
    }

    pub fn update_from(&self, config: &hiprint_core::config::Config) {
        if let Ok(json) = serde_json::to_string(&config.to_settings_json()) {
            if let Ok(mut guard) = self.config_json.lock() {
                *guard = json;
            }
        }
    }
}
