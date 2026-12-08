// Focused reproduction: socket.io-client v4 over websocket-only, running the
// sequence that fails in the full suite (echo → binary → big payload → news).
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);

const URL = process.env.HIPRINT_URL || 'http://127.0.0.1:17599';
const SKIP_BIG = process.env.SKIP_BIG === '1';

const io = require('sio4').io;
const socket = io(URL, {
  reconnection: false,
  timeout: 8000,
  transports: ['websocket'],
});

const successes = [];
socket.on('successs', (p) => { successes.push('successs'); console.log('  <- successs', JSON.stringify(p)); });
socket.on('success', (p) => { successes.push('success'); console.log('  <- success', JSON.stringify(p)); });
socket.on('echo', (p) => console.log('  <- echo len', p.html?.length));
socket.on('binaryEcho', (p) => console.log('  <- binaryEcho', Buffer.isBuffer(p.buffer) ? p.buffer.length : typeof p.buffer));
socket.on('bigPayload', (p) => console.log('  <- bigPayload len', p.html?.length));

socket.on('connect', () => console.log('connected', socket.id, 'transport', socket.io.engine.transport.name));
socket.on('connect_error', (e) => console.log('connect_error', e.message));
socket.on('disconnect', (r) => console.log('!!! disconnect', r));
socket.io.on('close', (r) => console.log('!!! engine close', r));
socket.io.on('error', (e) => console.log('!!! engine error', e?.message ?? e));

function req(event, args, responseEvent, ms = 20000) {
  return new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`timeout waiting ${responseEvent}`)), ms);
    socket.once(responseEvent, (...a) => { clearTimeout(t); resolve(a); });
    socket.emit(event, ...args);
  });
}

const step = async (label, fn) => {
  const t0 = Date.now();
  try {
    await fn();
    console.log(`OK   ${label} (${Date.now() - t0}ms)`);
  } catch (err) {
    console.log(`FAIL ${label}: ${err.message}`);
    console.log('     connected:', socket.connected, 'engine state:', socket.io.engine?.readyState);
    process.exit(1);
  }
};

setTimeout(() => { console.log('--- overall timeout ---'); process.exit(1); }, 60000);

(async () => {
  await new Promise((r) => socket.on('connect', r));

  await step('echo', () => req('echo', [{ html: '中文' }], 'echo'));
  await step('binaryEcho', () =>
    req('binaryEcho', [{ buffer: Buffer.from([1, 2, 3]) }], 'binaryEcho'));

  if (!SKIP_BIG) {
    await step('bigPayload', () =>
      req('bigPayload', [{ html: '中'.repeat(1_000_000) }], 'bigPayload', 40000));
  }

  // Inspect the engine state after the large exchange: if the client's write
  // buffer is non-empty and stays that way, the client never flushed.
  const engine = socket.io.engine;
  console.log(
    `  engine after big: readyState=${engine.readyState} ` +
      `transport=${engine.transport.name} writable=${engine.transport.writable} ` +
      `writeBuffer=${engine.writeBuffer.length} upgrading=${engine.upgrading}`,
  );

  await step('news double emit', async () => {
    socket.emit('news', { templateId: 't', replyId: 'r' });
    console.log(
      `  after emit: writeBuffer=${engine.writeBuffer.length} ` +
        `writable=${engine.transport.writable}`,
    );
    const deadline = Date.now() + 8000;
    while (Date.now() < deadline) {
      if (successes.includes('successs') && successes.includes('success')) return;
      await new Promise((r) => setTimeout(r, 25));
    }
    console.log(
      `  at timeout: writeBuffer=${engine.writeBuffer.length} ` +
        `writable=${engine.transport.writable} readyState=${engine.readyState}`,
    );
    throw new Error(`only got ${JSON.stringify(successes)}`);
  });

  console.log('\nALL OK');
  process.exit(0);
})();
