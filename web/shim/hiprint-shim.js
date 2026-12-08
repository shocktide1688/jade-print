/*
 * hiprint-shim: lets the renderer pages migrated from electron-hiprint run
 * unmodified inside a Tauri webview.
 *
 * The pages were written for an Electron renderer with `nodeIntegration: true`
 * and no context isolation, so they call `require("electron")`,
 * `require("electron-store")`, `require("jquery")`, … directly. This script is
 * injected before any page script and provides a whitelist `require()`.
 *
 * Host requirements (provided by the Tauri layer before this file loads):
 *
 *   window.__HIPRINT_CONFIG__    full settings object (plain JSON)
 *   window.__HIPRINT_PLATFORM__  Node-style platform string, e.g. "win32"
 *   window.__HIPRINT_VERSION__   client version string
 *   window.__TAURI__             the Tauri API (core.invoke, event.listen)
 *
 * Event convention: the Rust side emits Tauri events whose payload is the
 * array of Electron send arguments; `ipcRenderer.on` handlers keep their
 * Electron `(event, ...args)` signature.
 *
 * Persisting settings is asynchronous on the Rust side; reads are served from
 * the injected snapshot, which keeps `store.get` / `store.store` synchronous
 * exactly as the pages expect (`set.html` reads `store.store` into a form
 * model directly).
 */
(function () {
  "use strict";

  var tauri = window.__TAURI__;

  function invoke(command, args) {
    // Fire-and-forget for the send-style calls the pages make.
    try {
      Promise.resolve(tauri.core.invoke(command, args)).catch(function (err) {
        console.error("[hiprint-shim] " + command + " failed:", err);
      });
    } catch (err) {
      console.error("[hiprint-shim] " + command + " threw:", err);
    }
  }

  // ------------------------------------------------------------- ipcRenderer

  // channel -> Array<{ callback, unlisten }>
  var registrations = new Map();

  function remember(channel, callback, unlisten) {
    if (!registrations.has(channel)) registrations.set(channel, []);
    registrations.get(channel).push({ callback, unlisten });
  }

  function unregister(channel, callback) {
    var entries = registrations.get(channel) || [];
    var idx = entries.findIndex((entry) => entry.callback === callback);
    if (idx >= 0) {
      try {
        entries[idx].unlisten();
      } catch (_) {}
      entries.splice(idx, 1);
    }
  }

  var ipcRenderer = {
    /**
     * Electron signature: on(channel, (event, ...args) => void).
     * The Rust side emits Tauri events whose payload is the args array.
     */
    on: function (channel, callback) {
      var unlistenPromise = tauri.event.listen(channel, function (tauriEvent) {
        var payload = tauriEvent.payload;
        var fakeEvent = { sender: { id: "tauri" }, channel: channel };
        if (Array.isArray(payload)) {
          callback.apply(null, [fakeEvent].concat(payload));
        } else {
          callback(fakeEvent, payload);
        }
      });
      // Tauri hands back a Promise<() => void>.
      Promise.resolve(unlistenPromise)
        .then(function (unlisten) {
          remember(channel, callback, unlisten);
        })
        .catch(function () {});
      return window; // Electron returns the ipcRenderer for chaining.
    },

    once: function (channel, callback) {
      var wrapped = function (event) {
        ipcRenderer.removeListener(channel, wrapped);
        callback.apply(null, arguments);
      };
      return ipcRenderer.on(channel, wrapped);
    },

    send: function (channel) {
      var args = Array.prototype.slice.call(arguments, 1);
      invoke("ipc_send", { channel: channel, args: args });
    },

    removeListener: function (channel, callback) {
      unregister(channel, callback);
    },

    /**
     * Electron's removeAllListeners(channel?) — channel is optional; without
     * one, every channel is cleared.
     */
    removeAllListeners: function (channel) {
      var channels = channel === undefined ? Array.from(registrations.keys()) : [channel];
      channels.forEach(function (name) {
        (registrations.get(name) || []).forEach(function (entry) {
          try {
            entry.unlisten();
          } catch (_) {}
        });
        registrations.delete(name);
      });
    },

    sendSync: function () {
      throw new Error("[hiprint-shim] ipcRenderer.sendSync is not supported");
    },
    invoke: function (channel) {
      var args = Array.prototype.slice.call(arguments, 1);
      return tauri.core.invoke("ipc_invoke", { channel: channel, args: args });
    },
  };

  // ------------------------------------------------------------------ Store

  function clone(value) {
    return value === undefined || value === null
      ? value
      : JSON.parse(JSON.stringify(value));
  }

  function Store() {
    // Pages treat `store.store` as a snapshot (`this.formData = store.store`).
    var snapshot = clone(window.__HIPRINT_CONFIG__) || {};
    var self = this;

    this.get = function (key, fallback) {
      if (arguments.length === 0) return clone(snapshot);
      var value = snapshot[key];
      return value === undefined ? fallback : clone(value);
    };

    this.set = function (keyOrObject, maybeValue) {
      var updates =
        typeof keyOrObject === "string"
          ? ((function () {
              var single = {};
              single[keyOrObject] = maybeValue;
              return single;
            })())
          : keyOrObject;
      Object.keys(updates).forEach(function (key) {
        snapshot[key] = clone(updates[key]);
      });
      invoke("store_set", { values: clone(updates) });
      return self;
    };

    this.delete = function (key) {
      delete snapshot[key];
      invoke("store_delete", { key: key });
    };

    this.clear = function () {
      snapshot = {};
      invoke("store_clear", {});
    };

    this.has = function (key) {
      return Object.prototype.hasOwnProperty.call(snapshot, key);
    };

    this.path = "";
    this.size = Object.keys(snapshot).length;
  }

  Object.defineProperty(Store.prototype, "store", {
    get: function () {
      // Rebuild from the injected config on first access per Store instance.
      return clone(window.__HIPRINT_CONFIG__) || {};
    },
  });

  // --------------------------------------------------------------- clipboard

  var clipboard = {
    writeText: function (text) {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        Promise.resolve(navigator.clipboard.writeText(text)).catch(function (err) {
          console.error("[hiprint-shim] clipboard.writeText failed:", err);
        });
      }
    },
    readText: function () {
      return navigator.clipboard ? navigator.clipboard.readText() : "";
    },
  };

  // ----------------------------------------------------------------- modules

  var jquery = function () {
    var jQ = window.jQuery || window.$;
    if (!jQ) throw new Error("[hiprint-shim] jquery vendor script is not loaded");
    return jQ;
  };

  var modules = {
    electron: function () {
      return { ipcRenderer: ipcRenderer, clipboard: clipboard };
    },
    "electron-store": function () {
      return Store;
    },
    jquery: jquery,
    jsbarcode: function () {
      if (!window.JsBarcode) {
        throw new Error("[hiprint-shim] jsbarcode vendor script is not loaded");
      }
      return window.JsBarcode;
    },
    "bwip-js": function () {
      if (!window.bwipjs) {
        throw new Error("[hiprint-shim] bwip-js vendor script is not loaded");
      }
      return window.bwipjs;
    },
    nzh: function () {
      if (!window.Nzh) {
        throw new Error("[hiprint-shim] nzh vendor script is not loaded");
      }
      return window.Nzh;
    },
    "socket.io-client": function () {
      // render.html stubs the plugin's socket.io auto-connect with
      // `window.io = () => {}`; require("socket.io-client") must stay a stub.
      return { io: function () {} };
    },
    "socket.io": function () {
      return { io: function () {} };
    },
    "../package.json": function () {
      return { version: window.__HIPRINT_VERSION__ || "" };
    },
  };

  window.require = function (name) {
    var loader = modules[name];
    if (!loader) {
      throw new Error("[hiprint-shim] module not available: " + name);
    }
    return loader();
  };

  // Node globals the pages read directly.
  window.process = window.process || {};
  window.process.platform = window.__HIPRINT_PLATFORM__ || "win32";
  window.process.env = window.process.env || {};

  // electron-store's renderer-side API is `Store.initRenderer()` + new Store();
  // pages just do `const Store = require("electron-store"); new Store()`.
})();
