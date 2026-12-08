// Minimal EIO3 probe: logs every engine.io-level detail we can observe so the
// v2 handshake failure can be pinned down.
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const io = require('sio2');

const URL = process.env.HIPRINT_URL || 'http://127.0.0.1:17599';
const mode = process.argv[2] || 'default';

const opts = { reconnection: false, timeout: 6000 };
if (mode === 'ws') opts.transports = ['websocket'];
if (mode === 'polling') opts.transports = ['polling'];

const socket = io(URL, opts);

socket.io.on('open', () => console.log('[engine] open'));
socket.io.on('close', (r) => console.log('[engine] close', r));
socket.io.on('error', (e) => console.log('[engine] error', e?.message ?? e));
socket.io.on('upgrading', (t) => console.log('[engine] upgrading', t?.name));
socket.io.on('upgrade', (t) => console.log('[engine] upgrade', t?.name));
socket.io.on('ping', () => console.log('[engine] ping sent'));
socket.io.on('pong', (ms) => console.log('[engine] pong', ms));

socket.on('connect', () => console.log('[socket] connect', socket.id));
socket.on('connect_error', (e) => console.log('[socket] connect_error', e?.message, JSON.stringify(e?.data ?? null)));
socket.on('connect_timeout', () => console.log('[socket] connect_timeout'));
socket.on('error', (e) => console.log('[socket] error', e));
socket.on('disconnect', (r) => console.log('[socket] disconnect', r));
// socket.io-client v2 has no onAny, so listen for the events we expect.
for (const name of ['printerList', 'clientInfo', 'success', 'successs', 'echo']) {
  socket.on(name, (...args) => console.log('[event]', name, JSON.stringify(args).slice(0, 200)));
}

setTimeout(() => {
  console.log('--- giving up ---');
  console.log('connected:', socket.connected, 'transport:', socket.io.engine?.transport?.name);
  process.exit(1);
}, 7000);
