# hiprint-tauri

Rust + Tauri rewrite of [electron-hiprint](https://github.com/CcSimple/electron-hiprint),
the silent-print client for `vue-plugin-hiprint`.

Windows first. The rendering engine stays in a webview (WebView2 on Windows), so
`vue-plugin-hiprint` templates keep rendering exactly as before; Rust takes over
the process, the socket.io protocol, printing, and OS integration.

## Status

| Area | State |
|---|---|
| Engine.IO v3 + v4 codec | done, unit tested |
| Socket.IO packet codec (incl. binary attachments) | done, unit tested |
| Local socket.io server (polling + websocket, both protocol versions) | done, conformance tested |
| Config store (`electron-store` compatible) | done, unit tested |
| Print log database + migration | done, unit tested |
| Event surface (`news`, `printByFragments`, `render-*`, `ipp*`, `getPrintStatus`) | done, unit tested |
| IPP codec (serialize/parse/Printer, `ipp@2.0.1` faithful port) | done, golden tested against the real library |
| `ippPrint` / `ippRequest` end to end (HTTP transport behind `Platform`) | done, unit tested |
| Serial print/render queues with task timeout | done, unit tested |
| Transit client (websocket-only, handshake auth, reconnect) | done, conformance tested |
| Renderer shim + vendored browser libs (`web/`) | done, smoke tested |
| Webview wiring (pages load in Tauri, plugin URI scheme) | not started — needs Windows |
| Windows printing (WebView2 → WinRT → GDI) | not started — needs Windows |
| Tauri app shell (windows, tray, commands, `hiprint://`) | not started — needs Windows |

The event layer talks to the platform through the `Platform` and `UiSink`
traits in `crates/hiprint-core/src/platform.rs`, so all of the above is tested
without a webview or a spooler. Everything that remains needs a Windows
machine (WebView2, WinRT rasterisation, GDI spooling, NSIS).

## Layout

```
crates/hiprint-proto   wire codec: Engine.IO v3/v4 + Socket.IO. No I/O.
crates/hiprint-core    server, config, (later) db, queue, event dispatch.
src-tauri              Tauri app + platform printing (not created yet).
web/                   renderer pages migrated from assets/ (not created yet).
tests/conformance      real socket.io-client builds against the Rust server.
```

## Tests

Unit tests:

```sh
cargo test
```

Protocol conformance — this is the important one, because it drives real
`socket.io-client` 2.x / 3.x / 4.x against the server:

```sh
cargo run --example conformance_server &     # HIPRINT_PORT=17521 by default
cd tests/conformance && npm install && npm test
```

With handshake auth enabled:

```sh
HIPRINT_TOKEN=vue-plugin-hiprint cargo run --example conformance_server &
cd tests/conformance && HIPRINT_TOKEN=vue-plugin-hiprint npm test
```

Transit client — a real `socket.io` **server** that checks what the Rust client
sends, including that the three local-only events are not answered:

```sh
cargo build --example transit_client
cd tests/conformance && npm run test:transit
```

Renderer shim — runs the shim in a Node-simulated window with a fake Tauri
bridge and checks every `require()` target the pages use:

```sh
cd tests/conformance && node shim.test.mjs
```

The IPP codec is golden-tested against bytes and shapes captured from the real
`ipp@2.0.1` library (`crates/hiprint-proto/tests/fixtures/ipp-goldens.json`),
including the `ipp.Printer` socket.io serialisation the `ippPrinterConnected`
event carries.

`tests/conformance/debug/` holds the scripts used to diagnose protocol
problems (raw request capture, engine.io instrumentation, focused repros).

## Protocol notes worth knowing

These cost real debugging time and are easy to reintroduce:

- **socket.io v2 never sends a CONNECT packet for the default namespace.** Its
  `onopen` only writes one when `nsp !== '/'`, so the server must establish the
  namespace itself as soon as the engine.io connection opens. v3/v4 do send
  CONNECT and carry handshake auth in its payload.
- **EIO3 polling length prefixes count UTF-16 code units**, not bytes and not
  Unicode scalar values. Counting bytes corrupts every payload containing
  non-ASCII text — which for hiprint is essentially every template.
- **Only advertise `upgrades: ["websocket"]` when the handshake happened over
  polling.** A client already on websocket that is told it can upgrade will
  probe, receive the probe pong, set `engine.upgrading = true`, and then wedge
  its write buffer forever waiting to pause a transport that cannot pause.
  Every event it sends afterwards is silently lost.
- **The websocket writer must not drain the shared outbox until the upgrade
  packet arrives.** During the probe, polling is still the live transport;
  draining early steals frames the client is still waiting for over HTTP.
- **Engine.IO v3 and v4 ping in opposite directions**: v3 clients ping and the
  server answers; v4 the server pings and the client answers.
- **Emit order is part of the contract.** `success` and `successs` are both
  emitted (the latter for `vue-plugin-hiprint` < 0.0.56), and `printerList` is
  expected before `clientInfo`, so the outbox must be a synchronous queue rather
  than a spawned task per emit.
- **Never drain the outbox for logging.** The transport writer drains the same
  queue; a debug helper that reads it steals frames that were never sent.
- **The transit side registers fewer events.** `address`, `getPaperSizeInfo` and
  `printByFragments` exist only on the local server. `printByFragments` still
  *arrives* from a transit service and must be ignored, not answered.
- **`getPaperSizeInfo` answers with silence, not `null`.** Clients wait on it,
  and a null payload would be read as "this printer has no paper sizes".
- **IPP is validated against a 2013-era IANA snapshot.** `ipp@2.0.1` rejects
  attribute names it does not know ("Unknown attribute: media-source") and so
  does this port; registering newer attributes would change what clients
  observe. The `ippPrinterConnected` payload is the JSON of the legacy
  `url.parse` shape with the scheme rewritten to `ipp://`, captured in the
  golden fixtures.
- **bwip-js `toSVG` is synchronous** in both the Node and browser builds of
  4.5.1 (it returns the SVG string), so plugin barcode rendering behaves
  identically after the migration.
