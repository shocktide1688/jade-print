// Protocol conformance harness.
//
// Drives real socket.io-client builds (2.x / 3.x / 4.x) against the Rust
// server in `crates/hiprint-core/examples/conformance_server.rs`. This is the
// ground truth for the wire protocol: the unit tests cover the codec, this
// covers whether actual clients can talk to it.
//
// Usage:
//   cargo run --example conformance_server &      # or HIPRINT_PORT=17599
//   npm install && npm test
//
// Environment:
//   HIPRINT_URL    default http://127.0.0.1:17521
//   HIPRINT_TOKEN  default empty (no auth)

const URL = process.env.HIPRINT_URL || 'http://127.0.0.1:17521';
const TOKEN = process.env.HIPRINT_TOKEN || '';

const CLIENTS = [
  { label: 'socket.io-client@2.5.0', spec: 'sio2', major: 2 },
  { label: 'socket.io-client@3.1.2', spec: 'sio3', major: 3 },
  { label: 'socket.io-client@4.8.1', spec: 'sio4', major: 4 },
];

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

async function loadIo(spec) {
  const mod = await import(spec);
  const io = mod.io ?? mod.default?.io ?? mod.default;
  if (typeof io !== 'function') {
    throw new Error(`cannot resolve io() from ${spec}`);
  }
  return io;
}

function withTimeout(promise, ms, label) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`timeout after ${ms}ms: ${label}`)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

function toBuffer(value) {
  if (Buffer.isBuffer(value)) return value;
  if (value instanceof ArrayBuffer) return Buffer.from(value);
  if (ArrayBuffer.isView(value)) {
    return Buffer.from(value.buffer, value.byteOffset, value.byteLength);
  }
  return null;
}

/**
 * Open a socket with listeners already attached.
 *
 * The server pushes `printerList` and `clientInfo` from `on_connect`, i.e.
 * before the client's `connect` event reaches application code. Real plugin
 * clients attach their listeners at socket creation, so the harness must do the
 * same or it races and loses the initial push.
 */
function openSocket(io, opts = {}) {
  const socket = io(URL, { reconnection: false, timeout: 8000, ...opts });
  const pushed = [];
  const successes = [];

  socket.on('printerList', (payload) => pushed.push({ name: 'printerList', payload }));
  socket.on('clientInfo', (payload) => pushed.push({ name: 'clientInfo', payload }));
  socket.on('successs', (payload) => successes.push({ name: 'successs', payload }));
  socket.on('success', (payload) => successes.push({ name: 'success', payload }));

  return { socket, pushed, successes };
}

function whenConnected(socket) {
  return withTimeout(
    new Promise((resolve, reject) => {
      socket.on('connect', resolve);
      socket.on('connect_error', reject);
    }),
    10000,
    'connect',
  );
}

/** Attach the response listener before emitting, so no response is missed. */
function request(socket, emitEvent, responseEvent, args = [], ms = 8000) {
  const pending = withTimeout(
    new Promise((resolve) => socket.once(responseEvent, (...a) => resolve(a))),
    ms,
    `waiting for ${responseEvent}`,
  );
  socket.emit(emitEvent, ...args);
  return pending;
}

async function waitFor(predicate, ms, label) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (predicate()) return true;
    await new Promise((r) => setTimeout(r, 25));
  }
  throw new Error(`timeout after ${ms}ms: ${label}`);
}

async function runSuite(client) {
  const io = await loadIo(client.spec);
  console.log(`\n${client.label}`);

  // socket.io v2 has no handshake auth, so with a token configured it can never
  // connect. Only the auth assertion below applies to it.
  const canAuthenticate = !TOKEN || client.major >= 3;

  for (const transportMode of canAuthenticate ? ['default', 'websocket-only'] : []) {
    const tag = `[${transportMode}]`;
    const opts = transportMode === 'websocket-only' ? { transports: ['websocket'] } : {};
    if (TOKEN && client.major >= 3) {
      opts.auth = { token: TOKEN };
    }

    const { socket, pushed, successes } = openSocket(io, opts);
    try {
      await whenConnected(socket);
    } catch (err) {
      record(false, `${tag} connects`, err.message);
      socket.close();
      continue;
    }
    record(true, `${tag} connects`);

    // --- initial push: printerList must arrive before clientInfo ---
    try {
      await waitFor(
        () => pushed.some((p) => p.name === 'printerList') && pushed.some((p) => p.name === 'clientInfo'),
        5000,
        'initial push',
      );
    } catch (err) {
      record(false, `${tag} pushes printerList and clientInfo on connect`, err.message);
      socket.close();
      continue;
    }
    const order = pushed.map((p) => p.name);
    record(
      order.indexOf('printerList') < order.indexOf('clientInfo'),
      `${tag} pushes printerList before clientInfo`,
      `order was ${JSON.stringify(order)}`,
    );

    // --- clientInfo shape ---
    {
      const info = pushed.find((p) => p.name === 'clientInfo').payload;
      const keys = [
        'hostname', 'version', 'platform', 'arch', 'mac',
        'ip', 'ipv6', 'clientUrl', 'machineId', 'nickName',
      ];
      const missing = keys.filter((k) => !(k in info));
      record(
        missing.length === 0,
        `${tag} clientInfo has all 10 fields`,
        missing.length ? `missing ${missing.join(', ')}` : '',
      );
      record(
        info.platform === 'win32' && info.arch === 'x64',
        `${tag} clientInfo uses Node-style platform/arch`,
        `got platform=${info.platform} arch=${info.arch}`,
      );
      record(
        typeof info.clientUrl === 'string' && /^http:\/\/.+:\d+$/.test(info.clientUrl),
        `${tag} clientUrl is http://{ip}:{port}`,
        `got ${info.clientUrl}`,
      );
    }

    // --- printerList shape ---
    {
      const list = pushed.find((p) => p.name === 'printerList').payload;
      const p = Array.isArray(list) ? list[0] : null;
      const ok =
        p &&
        ['name', 'displayName', 'description', 'isDefault', 'status', 'options'].every(
          (k) => k in p,
        );
      record(ok, `${tag} printerList keeps the wire field names`, ok ? '' : JSON.stringify(list));
      record(
        p && p.options && 'printer-location' in p.options && 'printer-make-and-model' in p.options,
        `${tag} printerList options keeps its hyphenated keys`,
        p ? JSON.stringify(p.options) : '',
      );
    }

    // --- CJK round trip (EIO3 length prefixes count UTF-16 units) ---
    {
      const html = '<div class="hiprint-printPaper">中文测试 😀 合计：¥1,234.56</div>';
      const [payload] = await request(socket, 'echo', 'echo', [{ html }]);
      record(
        payload.html === html,
        `${tag} round-trips CJK + surrogate pairs`,
        payload.html === html ? '' : `got ${JSON.stringify(payload.html)}`,
      );
    }

    // --- binary attachment round trip ---
    {
      const buf = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46]);
      const [payload] = await request(socket, 'binaryEcho', 'binaryEcho', [
        { msg: '获取 jpeg 成功', buffer: buf },
      ]);
      const got = toBuffer(payload.buffer);
      const ok = got !== null && got.equals(buf);
      record(
        ok,
        `${tag} round-trips a binary attachment`,
        ok ? '' : `got ${got ? got.toString('hex') : typeof payload.buffer}`,
      );
    }

    // --- large payload ---
    {
      const big = '中'.repeat(1_000_000); // ~3 MB of UTF-8
      const [payload] = await request(socket, 'bigPayload', 'bigPayload', [{ html: big }], 30000);
      record(
        payload.html === big,
        `${tag} round-trips a ~3MB CJK payload`,
        payload.html === big ? '' : `length ${payload.html?.length}`,
      );
    }

    // --- success + successs double emit, replyId echoed ---
    {
      socket.emit('news', { templateId: 'tpl-1', replyId: 'reply-9' });
      try {
        await waitFor(
          () => successes.some((s) => s.name === 'successs') && successes.some((s) => s.name === 'success'),
          5000,
          'double emit',
        );
        const names = successes.map((s) => s.name);
        record(true, `${tag} emits both successs and success`);
        record(
          names[0] === 'successs',
          `${tag} emits successs first (legacy plugin order)`,
          `order ${JSON.stringify(names)}`,
        );
        const ok = successes.every((s) => s.payload?.replyId === 'reply-9');
        record(ok, `${tag} echoes replyId on every callback`, JSON.stringify(successes.map((s) => s.payload)));
      } catch (err) {
        record(false, `${tag} emits both successs and success`, err.message);
      }
    }

    // --- on-demand events ---
    {
      const [list] = await request(socket, 'refreshPrinterList', 'printerList');
      record(Array.isArray(list) && list.length > 0, `${tag} refreshPrinterList responds`);

      const [paper] = await request(socket, 'getPaperSizeInfo', 'paperSizeInfo', ['XP-58']);
      const ok =
        paper &&
        paper.PrinterName === 'XP-58' &&
        typeof paper.StatusMsg === 'string' &&
        Array.isArray(paper.PaperSizes) &&
        paper.PaperSizes[0].PaperName === '信纸';
      record(
        ok,
        `${tag} getPaperSizeInfo returns the documented shape`,
        ok ? '' : JSON.stringify(paper),
      );
    }

    socket.close();
    await new Promise((r) => setTimeout(r, 100));
  }

  // --- token authentication ---
  if (TOKEN) {
    if (client.major >= 3) {
      try {
        const { socket } = openSocket(io, { auth: { token: 'definitely-wrong' } });
        await whenConnected(socket);
        socket.close();
        record(false, `[auth] rejects a wrong token`, 'connection succeeded');
      } catch (err) {
        const content = err?.data?.content ?? err?.data?.data?.content;
        record(
          content === 'Token 错误',
          `[auth] rejects a wrong token with data.content`,
          `got ${JSON.stringify({ message: err.message, data: err.data })}`,
        );
      }
    } else {
      // socket.io v2 has no handshake auth, so it cannot authenticate at all.
      // This matches the Electron client, which reads `handshake.auth.token`.
      try {
        const { socket } = openSocket(io, {});
        await whenConnected(socket);
        socket.close();
        record(false, `[auth] v2 client is rejected when a token is configured`, 'connection succeeded');
      } catch {
        record(true, `[auth] v2 client is rejected when a token is configured`);
      }
    }
  }
}

async function main() {
  console.log(`target ${URL} token=${TOKEN ? 'set' : 'none'}`);
  for (const client of CLIENTS) {
    try {
      await runSuite(client);
    } catch (err) {
      record(false, `${client.label} suite crashed`, err.stack || err.message);
    }
  }

  console.log(`\n${passed} passed, ${failed} failed`);
  if (failures.length) {
    console.log('\nFailures:');
    for (const f of failures) console.log(`  - ${f}`);
  }
  process.exit(failed === 0 ? 0 : 1);
}

main();
