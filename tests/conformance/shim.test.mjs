// Smoke test for web/shim/hiprint-shim.js.
//
// Runs the shim in a Node-simulated window with a fake Tauri bridge and checks
// every require() target the migrated pages use, plus the ipc and store
// bridges. Run with: node shim.test.mjs
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const require = createRequire(import.meta.url);
const assert = require('node:assert');

const shimPath = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '../../web/shim/hiprint-shim.js',
);

const CONFIG = {
  mainTitle: 'Jade Print',
  port: 17521,
  pluginVersion: '0.0.60',
  closeType: 'tray',
  defaultPrinter: '',
  token: '',
  nickName: '前台一号',
};

function makeEnv() {
  const calls = { invoke: [], listeners: {}, clipboard: [] };

  const window = {
    __HIPRINT_CONFIG__: JSON.parse(JSON.stringify(CONFIG)),
    __HIPRINT_PLATFORM__: 'win32',
    __HIPRINT_VERSION__: '1.1.0',
    jQuery: function jqueryStub() {},
    $: undefined,
    JsBarcode: function jsbarcodeStub() {},
    bwipjs: { toSVG: () => '<svg/>' },
    Nzh: { cn: {} },
    navigator: {
      clipboard: {
        writeText: (t) => calls.clipboard.push(t),
      },
    },
    __TAURI__: {
      core: {
        invoke: (command, args) => {
          calls.invoke.push([command, args]);
          // The fake bridge stores settings so the snapshot contract is
          // observable from the test.
          if (command === 'store_set') {
            Object.assign(window.__HIPRINT_CONFIG__, args.values);
          }
          if (command === 'ipc_invoke') {
            return Promise.resolve({ channel: args.channel, args: args.args });
          }
          return Promise.resolve(null);
        },
      },
      event: {
        listen: (channel, handler) => {
          calls.listeners[channel] = calls.listeners[channel] || [];
          calls.listeners[channel].push(handler);
          return Promise.resolve(() => {
            calls.listeners[channel] = calls.listeners[channel].filter((h) => h !== handler);
          });
        },
      },
    },
  };
  window.$ = window.jQuery;

  return { window, calls };
}

function loadShim(env) {
  const source = readFileSync(shimPath, 'utf8');
  // Execute in a scope where `window` is the simulated object.
  new Function('window', 'navigator', source + '\n')(env.window, env.window.navigator);
}

async function main() {
  let passed = 0;
  const test = async (name, fn) => {
    try {
      await fn();
      passed++;
      console.log(`  ✓ ${name}`);
    } catch (err) {
      console.log(`  ✗ ${name}\n      ${err.message}`);
      process.exitCode = 1;
    }
  };

  await test('require("electron") provides ipcRenderer and clipboard', async () => {
    const env = makeEnv();
    loadShim(env);
    const electron = env.window.require('electron');
    assert.strictEqual(typeof electron.ipcRenderer.send, 'function');
    assert.strictEqual(typeof electron.ipcRenderer.on, 'function');
    assert.strictEqual(typeof electron.clipboard.writeText, 'function');
  });

  await test('ipcRenderer.send bridges to the ipc_send command', async () => {
    const env = makeEnv();
    loadShim(env);
    const { ipcRenderer } = env.window.require('electron');
    ipcRenderer.send('do', { html: '<div>中文</div>' }, 42);
    const [command, args] = env.calls.invoke[0];
    assert.strictEqual(command, 'ipc_send');
    assert.strictEqual(args.channel, 'do');
    assert.strictEqual(args.args[0].html, '<div>中文</div>');
    assert.strictEqual(args.args[1], 42);
  });

  await test('ipcRenderer.on adapts array payloads to (event, ...args)', async () => {
    const env = makeEnv();
    loadShim(env);
    const { ipcRenderer } = env.window.require('electron');
    const received = [];
    ipcRenderer.on('address', (event, type, value, extra) => received.push([type, value, extra]));

    const handler = env.calls.listeners['address'][0];
    // Rust emits the payload as an args array.
    handler({ payload: ['ip', '192.168.1.10', null] });
    assert.deepStrictEqual(received[0], ['ip', '192.168.1.10', null]);
    assert.strictEqual(received[0].length, 3);
  });

  await test('ipcRenderer.on passes non-array payloads through', async () => {
    const env = makeEnv();
    loadShim(env);
    const { ipcRenderer } = env.window.require('electron');
    const received = [];
    ipcRenderer.on('printTask', (event, busy) => received.push(busy));
    env.calls.listeners['printTask'][0]({ payload: true });
    assert.strictEqual(received[0], true);
  });

  await test('ipcRenderer.once fires exactly once', async () => {
    const env = makeEnv();
    loadShim(env);
    const { ipcRenderer } = env.window.require('electron');
    let count = 0;
    ipcRenderer.once('openDialog', () => count++);
    const handlers = env.calls.listeners['openDialog'];
    handlers.forEach((h) => h({ payload: [] }));
    await new Promise((r) => setTimeout(r, 10));
    assert.strictEqual(count, 1);
  });

  await test('ipcRenderer.removeAllListeners unsubscribes', async () => {
    const env = makeEnv();
    loadShim(env);
    const { ipcRenderer } = env.window.require('electron');
    ipcRenderer.on('machineId', () => {});
    await new Promise((r) => setTimeout(r, 10));
    assert.ok(env.calls.listeners['machineId'].length === 1);
    ipcRenderer.removeAllListeners('machineId');
    assert.ok(env.calls.listeners['machineId'].length === 0);
    // set.html calls removeAllListeners with no channel on teardown.
    ipcRenderer.on('machineId', () => {});
    await new Promise((r) => setTimeout(r, 10));
    ipcRenderer.removeAllListeners();
    assert.ok(env.calls.listeners['machineId'].length === 0);
  });

  await test('electron-store reads the injected config synchronously', async () => {
    const env = makeEnv();
    loadShim(env);
    const Store = env.window.require('electron-store');
    const store = new Store();
    assert.strictEqual(store.get('port'), 17521);
    assert.strictEqual(store.get('pluginVersion'), '0.0.60');
    assert.strictEqual(store.get('nickName'), '前台一号');
    // Two-argument default: absent key uses the fallback, present key ignores it.
    assert.strictEqual(store.get('missing', 'fallback'), 'fallback');
    assert.strictEqual(store.get('port', 'fallback'), 17521);
  });

  await test('electron-store .store exposes the full snapshot', async () => {
    const env = makeEnv();
    loadShim(env);
    const store = new (env.window.require('electron-store'))();
    const snapshot = store.store;
    assert.strictEqual(snapshot.mainTitle, 'Jade Print');
    assert.ok('closeType' in snapshot);
  });

  await test('electron-store set updates the snapshot and persists via invoke', async () => {
    const env = makeEnv();
    loadShim(env);
    const store = new (env.window.require('electron-store'))();
    store.set('port', 18000);
    assert.strictEqual(store.get('port'), 18000);
    store.set({ closeType: 'quit' });
    assert.strictEqual(store.get('closeType'), 'quit');
    await new Promise((r) => setTimeout(r, 10));
    const setCalls = env.calls.invoke.filter(([c]) => c === 'store_set');
    assert.strictEqual(setCalls.length, 2);
    assert.strictEqual(setCalls[1][1].values.closeType, 'quit');
    // The fake bridge merged into the config, so a fresh Store sees it.
    const store2 = new (env.window.require('electron-store'))();
    assert.strictEqual(store2.get('port'), 18000);
  });

  await test('jquery/jsbarcode/bwip-js/nzh resolve to the vendor globals', async () => {
    const env = makeEnv();
    loadShim(env);
    const w = env.window;
    assert.strictEqual(w.require('jquery'), w.jQuery);
    assert.strictEqual(w.require('jsbarcode'), w.JsBarcode);
    assert.strictEqual(w.require('bwip-js').toSVG(), '<svg/>');
    assert.strictEqual(w.require('nzh').cn, w.Nzh.cn);
    // The socket.io stub keeps the plugin's auto-connect disabled.
    assert.strictEqual(typeof w.require('socket.io-client').io, 'function');
  });

  await test('missing vendor globals produce actionable errors', async () => {
    const env = makeEnv();
    delete env.window.jQuery;
    delete env.window.$;
    loadShim(env);
    assert.throws(() => env.window.require('jquery'), /vendor script is not loaded/);
    assert.throws(() => env.window.require('unknown-module'), /module not available/);
  });

  await test('process.platform and package.json version are injected', async () => {
    const env = makeEnv();
    loadShim(env);
    assert.strictEqual(env.window.process.platform, 'win32');
    assert.strictEqual(env.window.require('../package.json').version, '1.1.0');
  });

  await test('clipboard.writeText bridges to the browser clipboard', async () => {
    const env = makeEnv();
    loadShim(env);
    env.window.require('electron').clipboard.writeText('version info');
    assert.deepStrictEqual(env.calls.clipboard, ['version info']);
  });

  console.log(`\n${passed} passed`);
  if (process.exitCode) {
    console.log('FAILURES above');
  }
}

main();
