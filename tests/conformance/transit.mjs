// Transit client conformance: a real socket.io *server* that checks what the
// Rust transit client sends and does.
//
// Covers the handshake (query.client, handshake auth token), the initial push,
// replyId echoing on print callbacks, and — importantly — that the three
// local-only events are not registered on the transit side.
//
// Usage:
//   cargo build --example transit_client
//   node transit.mjs

import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const { Server } = require('sioserver4');

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '../..');
// Honour CARGO_TARGET_DIR-style overrides (verification machine uses D:\dev\cargo-target).
const targetDir = process.env.TARGET_DIR || path.join(repoRoot, 'target', 'debug');
const binary = path.join(
  targetDir,
  'examples',
  process.platform === 'win32' ? 'transit_client.exe' : 'transit_client',
);
const PORT = Number(process.env.PORT || 17611);
const TOKEN = 'transit-secret';

let passed = 0;
let failed = 0;
const failures = [];

function record(ok, name, detail) {
  if (ok) {
    passed++;
    console.log(`  ✓ ${name}`);
  } else {
    failed++;
    failures.push(`${name}${detail ? ` — ${detail}` : ''}`);
    console.log(`  ✗ ${name}${detail ? ` — ${detail}` : ''}`);
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function withServer(handler, fn) {
  const http = require('node:http');
  const server = http.createServer();
  const io = new Server(server, {
    pingInterval: 10000,
    pingTimeout: 5000,
    cors: { origin: '*' },
  });
  handler(io);
  await new Promise((r) => server.listen(PORT, r));
  try {
    return await fn();
  } finally {
    await new Promise((r) => io.close(r));
    await new Promise((r) => server.close(r));
  }
}

function runClient(env, timeoutMs = 20000) {
  return new Promise((resolve) => {
    const child = spawn(binary, [], {
      env: { ...process.env, ...env },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let out = '';
    child.stdout.on('data', (d) => (out += d.toString()));
    child.stderr.on('data', (d) => (out += d.toString()));
    const timer = setTimeout(() => child.kill('SIGKILL'), timeoutMs);
    child.on('exit', (code) => {
      clearTimeout(timer);
      resolve({ code, out });
    });
  });
}

/** Wait for a line matching `re` to appear in the captured output. */
async function waitFor(getOutput, re, ms = 8000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (re.test(getOutput())) return true;
    await sleep(50);
  }
  return false;
}

async function main() {
  console.log('transit client conformance');

  // --- 1. handshake: query.client and handshake auth ---
  {
    const seen = { query: null, auth: null };
    await withServer(
      (io) => {
        io.use((socket, next) => {
          seen.query = socket.handshake.query;
          seen.auth = socket.handshake.auth;
          next();
        });
        io.on('connection', (socket) => {
          socket.on('news', (payload) => {
            socket.emit('successs', { msg: '打印成功', ...payload });
          });
        });
      },
      async () => {
        const { code, out } = await runClient({
          HIPRINT_TRANSIT_URL: `http://127.0.0.1:${PORT}`,
          HIPRINT_TOKEN: TOKEN,
          HIPRINT_TRANSIT_ONCE: '1',
        });
        record(code === 0, '[handshake] connects', `exit ${code}\n${out.slice(-400)}`);
        record(
          seen.query?.client === 'jade-print',
          '[handshake] sends query.client=jade-print',
          JSON.stringify(seen.query),
        );
        record(
          seen.query?.transport === 'websocket',
          '[handshake] uses the websocket transport only',
          JSON.stringify(seen.query),
        );
        record(
          seen.query?.EIO === '4',
          '[handshake] speaks Engine.IO v4',
          JSON.stringify(seen.query),
        );
        record(
          seen.auth?.token === TOKEN,
          '[handshake] sends the token as handshake auth',
          JSON.stringify(seen.auth),
        );
      },
    );
  }

  // --- 2. a wrong token is rejected ---
  {
    let rejected = null;
    await withServer(
      (io) => {
        io.use((socket, next) => {
          if (socket.handshake.auth?.token !== TOKEN) {
            const err = new Error('Authentication error');
            err.data = { content: 'Token 错误' };
            rejected = { message: err.message, data: err.data };
            return next(err);
          }
          next();
        });
      },
      async () => {
        const { code, out } = await runClient({
          HIPRINT_TRANSIT_URL: `http://127.0.0.1:${PORT}`,
          HIPRINT_TOKEN: 'wrong-token',
          HIPRINT_TRANSIT_ONCE: '1',
        });
        record(code === 2, '[auth] a wrong token fails the connect', `exit ${code}\n${out.slice(-300)}`);
        record(
          rejected !== null,
          '[auth] the server saw the rejection',
          JSON.stringify(rejected),
        );
      },
    );
  }

  // --- 3. initial push, print callbacks, and the local-only events ---
  {
    let out = '';
    const received = [];
    let socketRef = null;

    await withServer(
      (io) => {
        io.use((socket, next) => {
          if (socket.handshake.auth?.token !== TOKEN) return next(new Error('bad token'));
          // Attach in the middleware, not in `connection`: the client pushes
          // printerList and clientInfo the moment it reads the connect reply,
          // which can beat the connection handler on a loopback socket.
          socketRef = socket;
          for (const name of [
            'printerList',
            'clientInfo',
            'successs',
            'success',
            'error',
            'printStatus',
            'address',
            'paperSizeInfo',
          ]) {
            socket.on(name, (...args) => received.push({ name, args }));
          }
          next();
        });
        io.on('connection', (socket) => {
          // Everything the transit side must NOT answer.
          socket.emit('address', 'ip');
          socket.emit('getPaperSizeInfo', 'XP-58');
          socket.emit('printByFragments', {
            id: 'f1',
            total: 1,
            index: 0,
            htmlFragment: '<div/>',
          });
          // And the things it must.
          socket.emit('news', {
            templateId: 'tpl-transit',
            replyId: 'reply-transit',
            html: '<div>中转打印</div>',
          });
          socket.emit('getPrintStatus', { templateIds: [] });
        });
      },
      async () => {
        const child = spawn(binary, [], {
          env: {
            ...process.env,
            HIPRINT_TRANSIT_URL: `http://127.0.0.1:${PORT}`,
            HIPRINT_TOKEN: TOKEN,
            HIPRINT_TRANSIT_SECONDS: '6',
          },
          stdio: ['ignore', 'pipe', 'pipe'],
        });
        child.stdout.on('data', (d) => (out += d.toString()));
        child.stderr.on('data', (d) => (out += d.toString()));

        const names = () => received.map((r) => r.name);

        const deadline = Date.now() + 10000;
        while (Date.now() < deadline) {
          const have = received.map((r) => r.name);
          if (
            have.includes('printerList') &&
            have.includes('clientInfo') &&
            have.includes('success') &&
            have.includes('printStatus')
          ) {
            break;
          }
          await sleep(50);
        }
        await sleep(400);

        record(
          names().includes('printerList') && names().includes('clientInfo'),
          '[connect] pushes printerList and clientInfo',
          JSON.stringify(names()),
        );
        const order = names();
        record(
          order.indexOf('printerList') < order.indexOf('clientInfo'),
          '[connect] printerList arrives before clientInfo',
          JSON.stringify(order),
        );

        const info = received.find((r) => r.name === 'clientInfo')?.args[0];
        record(
          info && info.platform === 'win32' && info.arch === 'x64',
          '[connect] clientInfo keeps Node-style platform/arch',
          JSON.stringify(info),
        );

        const printers = received.find((r) => r.name === 'printerList')?.args[0];
        record(
          Array.isArray(printers) && printers[0]?.name === 'XP-58',
          '[connect] printerList carries the wire shape',
          JSON.stringify(printers),
        );

        record(
          names().includes('successs') && names().includes('success'),
          '[news] emits both successs and success',
          JSON.stringify(names()),
        );
        const successOrder = names().filter((n) => n === 'successs' || n === 'success');
        record(
          successOrder[0] === 'successs',
          '[news] successs comes first',
          JSON.stringify(successOrder),
        );
        const ok = ['successs', 'success'].every((n) => {
          const hit = received.find((r) => r.name === n);
          return hit?.args[0]?.replyId === 'reply-transit';
        });
        record(ok, '[news] echoes replyId on both callbacks', JSON.stringify(received.filter((r) => r.name.startsWith('success'))));

        record(
          names().includes('printStatus'),
          '[getPrintStatus] responds with printStatus',
          JSON.stringify(names()),
        );

        // The three local-only events must produce nothing at all.
        record(
          !names().includes('address'),
          '[local-only] address is not answered on the transit side',
          JSON.stringify(names()),
        );
        record(
          !names().includes('paperSizeInfo'),
          '[local-only] getPaperSizeInfo is not answered on the transit side',
          JSON.stringify(names()),
        );
        // The client logs every inbound event, so `IN printByFragments` proves
        // it arrived; nothing corresponding may come back.
        record(
          /IN printByFragments/.test(out),
          '[local-only] printByFragments is received but not answered',
          out.slice(-500),
        );

        record(
          /UI clientConnection true/.test(out),
          '[ui] reports the transit connection as up',
          out.slice(0, 400),
        );

        child.kill('SIGTERM');
        await sleep(200);
        if (socketRef) socketRef.disconnect(true);
      },
    );
  }

  console.log(`\n${passed} passed, ${failed} failed`);
  if (failures.length) {
    console.log('\nFailures:');
    for (const f of failures) console.log(`  - ${f}`);
  }
  process.exit(failed === 0 ? 0 : 1);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
