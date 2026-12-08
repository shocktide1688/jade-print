// Raw capture: a plain Node HTTP server that logs every request socket.io-client
// v2 makes, and replies with a minimal EIO3 handshake. Used to find out whether
// the client ever POSTs its socket.io CONNECT, and what it expects back.
import http from 'node:http';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);

const PORT = Number(process.env.PORT || 17601);
const engineVersion = require('engine.io-client/package.json').version;
console.log(`engine.io-client version under test: ${engineVersion}`);

let sid = 'capturesid1234567890';

const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', () => {
    const body = Buffer.concat(chunks).toString('utf8');
    const url = new URL(req.url, `http://localhost:${PORT}`);
    console.log(
      `\n>>> ${req.method} ${req.url}\n    EIO=${url.searchParams.get('EIO')} ` +
        `transport=${url.searchParams.get('transport')} sid=${url.searchParams.get('sid') ?? '-'} ` +
        `b64=${url.searchParams.get('b64') ?? '-'}` +
        (body ? `\n    body=${JSON.stringify(body.slice(0, 300))}` : ''),
    );

    if (url.searchParams.get('transport') === 'websocket') {
      // Let the upgrade fail; we only care about polling here.
      res.writeHead(400).end();
      return;
    }

    if (req.method === 'GET' && !url.searchParams.get('sid')) {
      // Handshake. EIO3 length-prefixed payload.
      const open = `0{"sid":"${sid}","upgrades":["websocket"],"pingInterval":25000,"pingTimeout":5000}`;
      const payload = `${open.length}:${open}`;
      console.log(`    <<< handshake ${JSON.stringify(payload)}`);
      res.writeHead(200, { 'Content-Type': 'text/plain; charset=UTF-8' }).end(payload);
      return;
    }

    if (req.method === 'POST') {
      console.log(`    <<< ok`);
      res.writeHead(200, { 'Content-Type': 'text/html' }).end('ok');
      return;
    }

    // Polling GET with sid: hold briefly then return whatever is queued.
    const reply = process.env.POLL_REPLY ?? '';
    const payload = reply ? `${reply.length}:${reply}` : '';
    console.log(`    <<< poll ${JSON.stringify(payload)}`);
    res.writeHead(200, { 'Content-Type': 'text/plain; charset=UTF-8' }).end(payload);
  });
});

server.listen(PORT, () => {
  console.log(`capture server on ${PORT}`);
  const io = require('sio2');
  const socket = io(`http://127.0.0.1:${PORT}`, {
    reconnection: false,
    timeout: 5000,
    transports: process.env.TRANSPORTS ? process.env.TRANSPORTS.split(',') : undefined,
  });
  socket.on('connect', () => console.log('!!! [socket] connect', socket.id));
  socket.on('connect_error', (e) => console.log('!!! [socket] connect_error', e.message));
  socket.on('connect_timeout', () => console.log('!!! [socket] connect_timeout'));
  socket.on('error', (e) => console.log('!!! [socket] error', e?.message ?? e));
  socket.io.on('open', () => console.log('!!! [engine] open'));
  socket.io.on('upgrading', (t) => console.log('!!! [engine] upgrading', t.name));
  socket.io.on('upgrade', (t) => console.log('!!! [engine] upgrade', t.name));
  setTimeout(() => {
    console.log('\n--- done ---');
    process.exit(0);
  }, 6000);
});
