# web/ — renderer pages

Migrated from the Electron client's `assets/` directory. The pages keep their
Vue + element-ui markup and business logic; the Electron/Node glue is replaced
by `web/shim/hiprint-shim.js` plus the vendored browser builds in `web/vendor/`.

## Files

| path | origin | notes |
|---|---|---|
| `shim/hiprint-shim.js` | new | `require()` whitelist + ipc/store bridges; load before any page script |
| `vendor/jquery-3.6.4.min.js` | npm `jquery@3.6.4` dist | installs `window.jQuery` / `window.$` |
| `vendor/jsbarcode-3.11.6.all.min.js` | npm `jsbarcode@3.11.6` dist | installs `window.JsBarcode` |
| `vendor/bwip-js-4.5.1.js` | npm `bwip-js@4.5.1` browser dist | installs `window.bwipjs`; **`toSVG` is synchronous** and returns the SVG string, same as the Node build the Electron client used — barcode rendering parity confirmed |
| `vendor/nzh-1.0.14.min.js` | npm `nzh@1.0.14` dist | installs `window.Nzh` |
| `index.html` … | from `assets/` | see per-page notes below |

## Host contract (Tauri side)

Before any page script runs, inject:

```js
window.__HIPRINT_CONFIG__   // full settings object (plain JSON)
window.__HIPRINT_PLATFORM__ // Node-style platform: "win32" | "darwin" | "linux"
window.__HIPRINT_VERSION__  // client version
window.__TAURI__            // Tauri API
```

and register these commands (the shim calls them):

| command | called by | payload |
|---|---|---|
| `ipc_send` | `ipcRenderer.send(name, ...args)` | `{ channel, args }` |
| `ipc_invoke` | `ipcRenderer.invoke(name, ...args)` | `{ channel, args }` |
| `store_set` | `store.set(...)` | `{ values }` |
| `store_delete` / `store_clear` | `store.delete` / `store.clear` | `{ key }` / `{}` |

Events flow the other way: emit a Tauri event per `window.send(name, ...args)`
from Rust, with the **payload being the args array** — the shim expands it back
into the Electron `(event, ...args)` handler signature. A three-argument emit
like `address` arrives as `(event, "ip", value, null)`.

## Page migration notes

- `loading.html` — unchanged.
- `index.html` / `set.html` / `printLog.html` — `require(...)` lines work as-is
  through the shim; nothing else changes.
- `print.html` — unchanged apart from the shim; `$.fn.onImgLoaded` (wait for
  every `<img>` before printing) is load-bearing and must be kept.
- `render.html` — the only page with structural edits:
  - drop the `location.href.includes("app.asar")` packaged check; plugin files
    are served under the `hiprint://` custom scheme from a writable
    app-data directory;
  - plugin script/URL becomes
    `hiprint://localhost/plugin/${store.get("pluginVersion")}_vue-plugin-hiprint.js`;
  - keep `window.io = () => {}`, `window.autoConnect = false` and the global
    assignments (`$/jQuery`, `Nzh`, `bwip-js`, `JsBarcode`) — the plugin
    probes for them at load time;
  - the plugin reads `window["vue-plugin-hiprint"].hiprint` and runs template
    formatters through `eval`, so the webview CSP must allow
    `unsafe-eval`/`unsafe-inline`.
