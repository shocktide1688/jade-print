// Instrument engine.io-client v3 (used by socket.io-client 2.x) so we can see
// exactly which gate stops the socket.io CONNECT from being flushed.
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);

const URL = process.env.HIPRINT_URL || 'http://127.0.0.1:17599';
const transports = process.env.TRANSPORTS ? process.env.TRANSPORTS.split(',') : undefined;

// Patch before any socket is created.
const eioSocket = require('engine.io-client/lib/socket');
const eioPolling = require('engine.io-client/lib/transports/polling');
const eioTransport = require('engine.io-client/lib/transport');

const origFlush = eioSocket.prototype.flush;
eioSocket.prototype.flush = function (...args) {
  console.log(
    `[flush] readyState=${this.readyState} writable=${this.transport?.writable} ` +
      `upgrading=${this.upgrading} bufferLen=${this.writeBuffer.length} ` +
      `transportState=${this.transport?.readyState}`,
  );
  return origFlush.apply(this, args);
};

const origWrite = eioSocket.prototype.write;
eioSocket.prototype.write = function (type, data, ...rest) {
  console.log(`[engine.write] type=${type} data=${JSON.stringify(data)?.slice(0, 80)}`);
  return origWrite.call(this, type, data, ...rest);
};

const origSend = eioTransport.prototype.send;
eioTransport.prototype.send = function (packets) {
  console.log(`[transport.send] ${this.name} state=${this.readyState} packets=${JSON.stringify(packets).slice(0, 120)}`);
  return origSend.call(this, packets);
};

const origPollWrite = eioPolling.prototype.write;
eioPolling.prototype.write = function (packets) {
  console.log(`[polling.write] packets=${JSON.stringify(packets).slice(0, 120)}`);
  return origPollWrite.call(this, packets);
};

const origDoWrite = eioPolling.prototype.doWrite;
eioPolling.prototype.doWrite = function (data, fn) {
  console.log(`[polling.doWrite] POST body=${JSON.stringify(String(data)).slice(0, 120)}`);
  return origDoWrite.call(this, data, fn);
};

const origOnData = eioPolling.prototype.onData;
eioPolling.prototype.onData = function (data) {
  console.log(`[polling.onData] ${JSON.stringify(String(data)).slice(0, 160)}`);
  return origOnData.call(this, data);
};

const io = require('sio2');
const socket = io(URL, { reconnection: false, timeout: 6000, transports });

socket.io.on('open', () => console.log('!!! [engine] open'));
socket.io.on('error', (e) => console.log('!!! [engine] error', e?.message ?? e));
socket.on('connect', () => console.log('!!! [socket] connect', socket.id));
socket.on('connect_error', (e) => console.log('!!! [socket] connect_error', e.message));
socket.on('error', (e) => console.log('!!! [socket] error', e?.message ?? e));

setTimeout(() => {
  console.log('--- giving up ---');
  process.exit(1);
}, 7000);
