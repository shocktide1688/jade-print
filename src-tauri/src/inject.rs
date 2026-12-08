//! Per-page initialization: host variables + the require() shim.
//!
//! Injected as an initialization script so the migrated pages in `web/`
//! stay byte-identical to the Electron originals. The config snapshot is
//! serialised into the script directly, keeping `store.get` / `store.store`
//! synchronous exactly as the pages expect; writes go through the
//! `store_set` / `store_delete` / `store_clear` commands.

pub fn initialization_script(config_json: &str, platform: &str, version: &str) -> String {
    let shim = include_str!("../../web/shim/hiprint-shim.js");
    format!(
        r#"(function() {{
    window.__HIPRINT_CONFIG__ = {config_json};
    window.__HIPRINT_PLATFORM__ = "{platform}";
    window.__HIPRINT_VERSION__ = "{version}";
}})();
{shim}
"#,
        config_json = config_json,
        platform = platform,
        version = version,
        shim = shim,
    )
}
