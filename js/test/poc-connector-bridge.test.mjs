import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { EventEmitter, once } from 'node:events';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import net from 'node:net';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createConnectorBridge, install } from '../poc-connector-bridge.mjs';

const HOST = Symbol.for('rayfin.local.connectorHost');
const config = {
  appId: '11111111-1111-1111-1111-111111111111',
  environmentId: '22222222-2222-2222-2222-222222222222',
  tenantId: '33333333-3333-3333-3333-333333333333',
  origin: 'https://play.local.managedapps.cloud.dev.microsoft',
  gatewayOrigin: 'https://gateway.example.test',
  pairing: randomBytes(32).toString('base64url'),
};
const context = {
  appId: config.appId,
  environmentId: config.environmentId,
  runtimeSessionId: '44444444-4444-4444-4444-444444444444',
  gatewayOrigin: config.gatewayOrigin,
};
class Player extends EventEmitter {
  constructor(onRequest) {
    super();
    this.requests = [];
    this.onRequest = onRequest;
  }
  send(raw) {
    const message = JSON.parse(raw);
    this.requests.push(message);
    this.onRequest?.(message);
  }
  message(message) { this.emit('message', Buffer.from(JSON.stringify(message)), false); }
  reply(id, result) { this.message({ type: 'response', id, result }); }
  close(code) { this.closeCode = code; this.emit('close'); }
}

function harness(t, options = {}) {
  let time = Date.now();
  const bridge = createConnectorBridge({ config, now: () => time, rpcTimeoutMs: options.rpcTimeoutMs });
  t.after(() => bridge.close());
  const player = new Player(options.onRequest);
  bridge.attachClient(player);
  const pair = (extra = {}) => player.message({
    type: 'session', context: { ...context, expiresAt: time + 7200_000, ...extra },
  });
  pair();
  return { bridge, player, pair, advance: (ms) => { time += ms; } };
}

test('bridge exposes only transport and a stable, readonly pinned session context', (t) => {
  const { bridge, pair } = harness(t);
  assert.deepEqual(Object.keys(bridge).sort(), ['attachClient', 'authorizeUpgrade', 'close', 'getSession']);
  const first = bridge.getSession();
  assert.equal(bridge.getSession(), first);
  assert.ok(Object.isFrozen(first));
  assert.ok(Object.isFrozen(first.context));
  assert.deepEqual(first.context, {
    ...context, tenantId: config.tenantId, expiresAt: first.context.expiresAt,
  });
  assert.equal(typeof first.context.expiresAt, 'number');
  assert.throws(() => { first.context.tenantId = 'other'; }, TypeError);
  pair();
  assert.notEqual(bridge.getSession(), first);
  assert.equal(first.signal.aborted, true);
  assert.throws(() => first.assertActive(), /session changed/);
});

test('all capabilities forward opaque params and results without connector or content assumptions', async (t) => {
  const { bridge, player } = harness(t, {
    onRequest: ({ id, params }) => player.reply(id, { opaque: params, binary: 'AP+A/w==' }),
  });
  const params = {
    method: 'PATCH', operation: 'arbitrary', headers: { 'x-custom': 'opaque' },
    body: 'AP+A/w==', bodyEncoding: 'base64', nested: [{ value: '\u0000\u00ff' }],
  };
  for (const method of [
    'getAppConnections', 'getHttpContext', 'resolveAllowedConnection',
    'applyRemap', 'getGatewayToken', 'evaluateGeospatialPolicy',
  ]) {
    assert.deepEqual(await bridge.getSession().request(method, params), { opaque: params, binary: 'AP+A/w==' });
    assert.equal(player.requests.at(-1).method, method);
    assert.deepEqual(player.requests.at(-1).params, params);
  }
});

test('out-of-order and unknown responses cannot settle a different request', async (t) => {
  const { bridge, player } = harness(t);
  const session = bridge.getSession();
  const first = session.request('getHttpContext', {});
  const second = session.request('applyRemap', {});
  const [a, b] = player.requests;
  player.reply('unknown', 'ignored');
  player.reply(b.id, ['second']);
  player.reply(a.id, null);
  assert.equal(await first, null);
  assert.deepEqual(await second, ['second']);
  session.assertActive();
});

test('player errors reject safely without exposing supplied diagnostic data', async (t) => {
  const { bridge, player } = harness(t);
  const call = bridge.getSession().request('getGatewayToken', {});
  player.message({ type: 'response', id: player.requests[0].id, error: { code: 'sensitive-private-value' } });
  await assert.rejects(call, (error) => {
    assert.match(error.message, /capability request failed/);
    assert.equal(error.message.includes('sensitive-private-value'), false);
    return true;
  });
  bridge.getSession().assertActive();
});

test('captured invalidation cancels only its own generation and late responses are ignored', async (t) => {
  const { bridge, player, pair } = harness(t);
  const previous = bridge.getSession();
  const call = previous.request('getGatewayToken', {});
  const rejected = assert.rejects(call, /session invalidated/);
  const oldId = player.requests[0].id;
  pair({ runtimeSessionId: '55555555-5555-5555-5555-555555555555' });
  const current = bridge.getSession();
  previous.invalidate();
  player.reply(oldId, 'stale');
  await rejected;
  assert.equal(current.signal.aborted, false);
  current.assertActive();
  await assert.rejects(previous.request('getHttpContext', {}), /session changed/);
  const next = current.request('getHttpContext', {});
  player.reply(player.requests.at(-1).id, 'fresh');
  assert.equal(await next, 'fresh');
  current.invalidate();
  assert.equal(current.signal.aborted, true);
  assert.throws(() => bridge.getSession(), /no paired session/);
});

test('session is checked again after a synchronous response before async completion', async (t) => {
  const { bridge, player, pair } = harness(t, {
    onRequest: ({ id }) => { player.reply(id, 'stale'); pair(); },
  });
  await assert.rejects(bridge.getSession().request('getHttpContext', {}), /session changed/);
});

test('timeout removes correlation without poisoning a live session', async (t) => {
  const { bridge, player } = harness(t, { rpcTimeoutMs: 5 });
  const current = bridge.getSession();
  await assert.rejects(current.request('getHttpContext', {}), /timed out/);
  player.reply(player.requests[0].id, 'late');
  assert.equal(bridge.getSession(), current);
});

test('disconnect, error, close and explicit invalidation abort and reject pending RPC', async (t) => {
  for (const stop of [
    (bridge, player) => player.close(),
    (bridge, player) => player.emit('error', new Error('private-error')),
    (bridge) => bridge.close(),
    (_bridge, player) => player.message({ type: 'invalidate' }),
  ]) {
    const { bridge, player } = harness(t);
    const session = bridge.getSession();
    const pending = session.request('getHttpContext', {});
    stop(bridge, player);
    await assert.rejects(pending, /session invalidated/);
    assert.equal(session.signal.aborted, true);
    assert.throws(() => session.assertActive(), /no paired session/);
    if (player.closeCode !== undefined || player.listenerCount('message') === 0) {
      assert.equal(player.listenerCount('message'), 0);
      assert.equal(player.listenerCount('error'), 0);
      assert.equal(player.listenerCount('close'), 0);
    }
  }
});

test('send failure disconnects, aborts and drops owned listeners', async (t) => {
  const { bridge, player } = harness(t);
  const current = bridge.getSession();
  player.send = () => { throw Error('private-socket-error'); };
  await assert.rejects(current.request('getHttpContext', {}), /player disconnected/);
  assert.equal(current.signal.aborted, true);
  assert.equal(player.listenerCount('message'), 0);
});

test('old socket messages and disconnect cannot invalidate a replacement player', (t) => {
  const { bridge, player } = harness(t);
  player.close();
  const replacement = new Player();
  assert.equal(bridge.attachClient(replacement), true);
  replacement.message({ type: 'session', context: { ...context, expiresAt: Date.now() + 60_000 } });
  const current = bridge.getSession();
  player.message({ type: 'invalidate' });
  player.close();
  assert.equal(bridge.getSession(), current);
});

test('session expiry aborts both lazily and through the expiry timer', async (t) => {
  const { bridge, advance } = harness(t);
  const current = bridge.getSession();
  const pending = current.request('getHttpContext', {});
  advance(7200_001);
  assert.throws(() => bridge.getSession(), /expired/);
  await assert.rejects(pending, /invalidated/);
  assert.equal(current.signal.aborted, true);
  const timed = harness(t);
  timed.pair({ expiresAt: Date.now() + 20 });
  const expires = timed.bridge.getSession();
  await new Promise((resolve) => setTimeout(resolve, 40));
  assert.equal(expires.signal.aborted, true);
  assert.throws(() => timed.bridge.getSession(), /no paired session/);
});

test('wrong context, extra tenant, invalid and out-of-range expiry close the player', (t) => {
  for (const extra of [
    { appId: config.tenantId }, { environmentId: config.tenantId },
    { gatewayOrigin: 'https://other.example.test' }, { runtimeSessionId: 'bad' },
    { tenantId: config.tenantId }, { expiresAt: 1 }, { expiresAt: null },
    { expiresAt: 'invalid' }, { expiresAt: Date.now() + 0x7fffffff + 60_000 },
  ]) {
    const { bridge, pair, player } = harness(t);
    const current = bridge.getSession();
    pair(extra);
    assert.throws(() => bridge.getSession(), /no paired session/);
    assert.equal(current.signal.aborted, true);
    assert.equal(player.closeCode, 1008);
  }
});

test('malformed, binary and oversized messages invalidate and reject pending work', async (t) => {
  for (const [bytes, binary] of [
    [Buffer.from('null'), false], [Buffer.from('{'), false],
    [Buffer.from('{"type":"unexpected","secret":"private"}'), false],
    [Buffer.from('{}'), true], [Buffer.alloc(256 * 1024 + 1), false],
    [Buffer.from('{"type":"response","id":"unknown","error":{"code":"x","message":"private"}}'), false],
  ]) {
    const { bridge, player } = harness(t);
    const current = bridge.getSession();
    const pending = current.request('getHttpContext', {});
    player.emit('message', bytes, binary);
    await assert.rejects(pending, /invalidated/);
    assert.equal(current.signal.aborted, true);
    assert.equal(player.closeCode, 1008);
    assert.equal(player.listenerCount('message'), 0);
  }
});

test('RPC excludes execution methods, non-record params and oversized or unserializable frames', async (t) => {
  const { bridge, player } = harness(t);
  const current = bridge.getSession();
  for (const method of ['http', 'sendHttpRequest', 'execute', 'unknown', null]) {
    await assert.rejects(current.request(method, {}), /unsupported capability/);
  }
  for (const params of [null, [], 'x', 1]) {
    await assert.rejects(current.request('getHttpContext', params), /unsupported capability/);
  }
  const circular = {};
  circular.self = circular;
  for (const params of [{ body: 'x'.repeat(256 * 1024) }, circular, { number: 1n }]) {
    await assert.rejects(current.request('getHttpContext', params), /invalid capability/);
  }
  assert.equal(player.requests.length, 0);
  current.assertActive();
});

test('upgrade requires exact loopback Host, player Origin, one protocol, path and one player', (t) => {
  const bridge = createConnectorBridge({ config });
  t.after(() => bridge.close());
  const upgrade = {
    url: '/', headers: {
      host: '127.0.0.1:5186', origin: config.origin,
      'sec-websocket-protocol': `rayfin-connector.${config.pairing}`,
    },
  };
  assert.equal(bridge.authorizeUpgrade(upgrade), true);
  assert.equal(bridge.authorizeUpgrade({ ...upgrade, headers: { ...upgrade.headers, host: 'localhost:5186' } }), true);
  for (const [name, value] of [
    ['host', 'evil.test:5186'], ['host', '127.0.0.1:5187'],
    ['origin', 'https://play.managedapps.cloud.dev.microsoft'],
    ['sec-websocket-protocol', 'rayfin-connector.wrong'],
    ['sec-websocket-protocol', `${upgrade.headers['sec-websocket-protocol']}, extra`],
    ['sec-websocket-protocol', undefined], ['sec-websocket-protocol', ['not-a-string']],
  ]) {
    assert.equal(bridge.authorizeUpgrade({ ...upgrade, headers: { ...upgrade.headers, [name]: value } }), false);
  }
  assert.equal(bridge.authorizeUpgrade({ ...upgrade, url: '/?pairing=private' }), false);
  bridge.attachClient(new Player());
  assert.equal(bridge.authorizeUpgrade(upgrade), false);
  const second = new Player();
  assert.equal(bridge.attachClient(second), false);
  assert.equal(second.closeCode, 1008);
  bridge.close();
  assert.equal(bridge.authorizeUpgrade(upgrade), false);
  assert.equal(bridge.attachClient(new Player()), false);
});

test('invalid pins, RPC configuration, production and relative install paths fail closed', async () => {
  for (const extra of [
    { appId: 'bad' }, { environmentId: 'bad' }, { tenantId: 'bad' },
    { origin: 'https://other.example.test' }, { gatewayOrigin: 'http://gateway.test' },
    { gatewayOrigin: 'https://gateway.test/path' }, { pairing: 'short' },
  ]) assert.throws(() => createConnectorBridge({ config: { ...config, ...extra } }));
  assert.throws(() => createConnectorBridge({ config, rpcTimeoutMs: -1 }), /RPC configuration/);
  await assert.rejects(install({ env: { NODE_ENV: 'production' } }), /disabled in production/);
  await assert.rejects(install({ env: {} }), /GUIDs/);
  assert.equal(globalThis[HOST], undefined);
});

function installer(t, runtimeSource = `
  export function createLocalConnectorHost({bridge}) {
    globalThis.__bridgeTest = bridge;
    return Object.freeze({
      getAppConnections() {}, sendHttpRequest() {},
      close() { globalThis.__runtimeClosed = true; }
    });
  }`) {
  const dir = path.join(path.dirname(fileURLToPath(import.meta.url)), `.bridge-test-${randomBytes(8).toString('hex')}`);
  mkdirSync(dir);
  t.after(() => {
    rmSync(dir, { recursive: true, force: true });
    delete globalThis.__bridgeTest;
    delete globalThis.__runtimeClosed;
  });
  const runtime = path.join(dir, 'runtime.mjs');
  writeFileSync(runtime, runtimeSource);
  const ws = path.join(dir, 'ws.cjs');
  writeFileSync(ws, `exports.WebSocketServer = class {
    constructor(options) { this.options = options; this.clients = new Set(); }
    close() { globalThis.__wssClosed = true; }
    handleUpgrade(request, socket, head, callback) { callback(socket); }
  };`);
  const cert = path.join(dir, 'cert.pem');
  writeFileSync(cert, 'synthetic-private-content');
  const env = {
    NODE_ENV: 'development',
    RAYFIN_LOCAL_CONNECTOR_RUNTIME_MODULE: runtime,
    RAYFIN_LOCAL_CONNECTOR_WS_MODULE: ws,
    RAYFIN_LOCAL_CONNECTOR_CERT: cert,
    RAYFIN_LOCAL_CONNECTOR_KEY: cert,
  };
  for (const [key, suffix] of [
    ['appId', 'APP_ID'], ['environmentId', 'ENVIRONMENT_ID'], ['tenantId', 'TENANT_ID'],
    ['origin', 'ORIGIN'], ['gatewayOrigin', 'GATEWAY_ORIGIN'], ['pairing', 'PAIRING'],
  ]) env[`RAYFIN_LOCAL_CONNECTOR_${suffix}`] = config[key];
  const server = new EventEmitter();
  server.listen = (port, host, callback) => {
    server.bound = { port, host };
    server.listening = true;
    queueMicrotask(callback);
  };
  server.close = (callback) => { server.listening = false; server.closed = true; callback(); };
  server.closeAllConnections = () => { server.connectionsClosed = true; };
  let created = 0;
  t.mock.method(https, 'createServer', (options) => {
    created++;
    assert.equal(options.minVersion, 'TLSv1.2');
    return server;
  });
  t.after(() => { delete globalThis.__wssClosed; });
  return { env, server, created: () => created };
}

test('install validates every absolute path before loading runtime or creating a listener', async (t) => {
  const { env, created } = installer(t);
  for (const name of ['CERT', 'KEY', 'RUNTIME_MODULE']) {
    for (const value of [undefined, 'relative.mjs']) {
      await assert.rejects(install({ env: { ...env, [`RAYFIN_LOCAL_CONNECTOR_${name}`]: value } }), /absolute/);
    }
    for (const value of ['', 'relative.cjs']) {
      await assert.rejects(install({ env: { ...env, RAYFIN_LOCAL_CONNECTOR_WS_MODULE: value } }), /absolute WS_MODULE/);
    }
  }
  assert.equal(created(), 0);
  assert.equal(globalThis.__bridgeTest, undefined);
  assert.equal(globalThis[HOST], undefined);
});

test('missing, invalid and failing runtime modules never open a listener or expose diagnostics', async (t) => {
  const { env, created } = installer(t, 'export const createLocalConnectorHost = 1;');
  for (const runtime of [env.RAYFIN_LOCAL_CONNECTOR_RUNTIME_MODULE, path.join(path.dirname(env.RAYFIN_LOCAL_CONNECTOR_RUNTIME_MODULE), 'missing.mjs')]) {
    await assert.rejects(install({ env: { ...env, RAYFIN_LOCAL_CONNECTOR_RUNTIME_MODULE: runtime } }), /could not install/);
  }
  assert.equal(created(), 0);
  assert.equal(globalThis[HOST], undefined);
});

test('runtime creation failure cleans its bridge and suppresses sensitive errors', async (t) => {
  const { env, created } = installer(t, `
    export function createLocalConnectorHost({bridge}) {
      globalThis.__bridgeTest = bridge;
      throw Error('synthetic-private-content');
    }`);
  await assert.rejects(install({ env }), (error) => {
    assert.equal(error.message.includes('synthetic-private-content'), false);
    return true;
  });
  assert.equal(created(), 0);
  assert.equal(globalThis.__bridgeTest.attachClient(new Player()), false);
});

test('invalid host shape is cleaned up before opening a listener', async (t) => {
  const { env, created } = installer(t, `
    export function createLocalConnectorHost() {
      return { close() { globalThis.__runtimeClosed = true; } };
    }`);
  await assert.rejects(install({ env }), /could not install/);
  assert.equal(created(), 0);
  assert.equal(globalThis.__runtimeClosed, true);
});

test('install publishes only after readiness; close cleans runtime, sockets, global and bridge', async (t) => {
  const { env, server } = installer(t);
  server.listen = (port, host, callback) => {
    assert.equal(globalThis[HOST], undefined);
    server.bound = { port, host };
    server.listening = true;
    queueMicrotask(callback);
  };
  const handle = await install({ env });
  t.after(() => handle.close());
  assert.deepEqual(server.bound, { port: 5186, host: '127.0.0.1' });
  const host = globalThis[HOST];
  assert.ok(Object.isFrozen(host));
  const socket = new Player();
  globalThis.__bridgeTest.attachClient(socket);
  socket.message({ type: 'session', context: { ...context, expiresAt: Date.now() + 60_000 } });
  const session = globalThis.__bridgeTest.getSession();
  const tcp = new EventEmitter();
  tcp.destroy = () => { tcp.destroyed = true; };
  server.emit('connection', tcp);
  await handle.close();
  await handle.close();
  assert.equal(globalThis[HOST], undefined);
  assert.equal(globalThis.__runtimeClosed, true);
  assert.equal(globalThis.__wssClosed, true);
  assert.equal(server.closed, true);
  assert.equal(tcp.destroyed, true);
  assert.equal(session.signal.aborted, true);
  assert.equal(socket.listenerCount('message'), 0);
});

test('listener, TLS and ws dependency failures clean up runtime and never publish', async (t) => {
  for (const failure of ['listen', 'tls', 'ws']) {
    await t.test(failure, async (t) => {
      const { env, server } = installer(t);
      if (failure === 'listen') {
        server.listen = () => queueMicrotask(() => server.emit('error', new Error('private-listener-error')));
      } else if (failure === 'tls') {
        t.mock.method(https, 'createServer', () => { throw Error('synthetic-private-content'); });
      } else env.RAYFIN_LOCAL_CONNECTOR_WS_MODULE = `${env.RAYFIN_LOCAL_CONNECTOR_WS_MODULE}.missing`;
      await assert.rejects(install({ env }), /could not install/);
      assert.equal(globalThis.__runtimeClosed, true);
      assert.equal(globalThis[HOST], undefined);
      assert.equal(globalThis.__bridgeTest.attachClient(new Player()), false);
    });
  }
});

test('rejecting runtime close surfaces a sanitized failure after all other cleanup', async (t) => {
  const { env, server } = installer(t, `
    export function createLocalConnectorHost({bridge}) {
      globalThis.__bridgeTest = bridge;
      return Object.freeze({
        getAppConnections() {}, sendHttpRequest() {},
        async close() { globalThis.__runtimeClosed = true; throw Error('private-cleanup-error'); }
      });
    }`);
  const handle = await install({ env });
  const tcp = new EventEmitter();
  tcp.destroy = () => { tcp.destroyed = true; throw Error('private-socket-error'); };
  server.emit('connection', tcp);
  for (let i = 0; i < 2; i++) {
    await assert.rejects(handle.close(), (error) => {
      assert.match(error.message, /connector cleanup failed/);
      assert.equal(error.message.includes('private-'), false);
      return true;
    });
  }
  assert.equal(globalThis[HOST], undefined);
  assert.equal(globalThis.__runtimeClosed, true);
  assert.equal(globalThis.__wssClosed, true);
  assert.equal(tcp.destroyed, true);
  assert.equal(server.closed, true);
  assert.equal(server.connectionsClosed, true);
  assert.equal(globalThis.__bridgeTest.attachClient(new Player()), false);
});

test('a later listener failure explicitly reports background cleanup rejection safely', async (t) => {
  const { env, server } = installer(t, `
    export function createLocalConnectorHost({bridge}) {
      globalThis.__bridgeTest = bridge;
      return Object.freeze({
        getAppConnections() {}, sendHttpRequest() {},
        async close() { globalThis.__runtimeClosed = true; throw Error('private-cleanup-error'); }
      });
    }`);
  const handle = await install({ env });
  let diagnostic = '';
  t.mock.method(process.stderr, 'write', (message) => { diagnostic += message; return true; });
  server.emit('error', new Error('private-listener-error'));
  await assert.rejects(handle.close(), /connector cleanup failed/);
  assert.match(diagnostic, /cleanup failed after listener error/);
  assert.equal(diagnostic.includes('private-'), false);
  assert.equal(globalThis[HOST], undefined);
  assert.equal(globalThis.__runtimeClosed, true);
  assert.equal(server.closed, true);
  assert.equal(globalThis.__bridgeTest.attachClient(new Player()), false);
});

test('install failure stays sanitized when cleanup also rejects', async (t) => {
  const { env, server } = installer(t, `
    export function createLocalConnectorHost() {
      return Object.freeze({
        getAppConnections() {}, sendHttpRequest() {},
        async close() { globalThis.__runtimeClosed = true; throw Error('private-cleanup-error'); }
      });
    }`);
  server.listen = () => queueMicrotask(() => server.emit('error', new Error('private-listener-error')));
  await assert.rejects(install({ env }), (error) => {
    assert.match(error.message, /could not install connector runtime or loopback listener/);
    assert.equal(error.message.includes('private-'), false);
    return true;
  });
  assert.equal(globalThis[HOST], undefined);
  assert.equal(globalThis.__runtimeClosed, true);
  assert.equal(globalThis.__wssClosed, true);
});

test('existing global is never overwritten or removed, including a concurrent installation', async (t) => {
  const { env, server, created } = installer(t);
  const existing = Object.freeze({});
  globalThis[HOST] = existing;
  t.after(() => { delete globalThis[HOST]; });
  await assert.rejects(install({ env }), /already installed/);
  assert.equal(created(), 0);
  assert.equal(globalThis[HOST], existing);
  delete globalThis[HOST];
  server.listen = (_port, _host, callback) => {
    globalThis[HOST] = existing;
    server.listening = true;
    queueMicrotask(callback);
  };
  await assert.rejects(install({ env }), /could not install/);
  assert.equal(globalThis[HOST], existing);
  assert.equal(server.closed, true);
  assert.equal(globalThis.__runtimeClosed, true);
});

test('function host has no implicit provider and rejects relative/production opt-ins', async (t) => {
  const host = fileURLToPath(new URL('../function-host.mjs', import.meta.url));
  const entry = fileURLToPath(new URL('../poc-connector-bridge.mjs', import.meta.url));
  for (const env of [
    { NODE_ENV: 'development' },
    { NODE_ENV: 'development', RAYFIN_LOCAL_CONNECTOR_PROVIDER_MODULE: 'relative.mjs' },
    { NODE_ENV: 'production', RAYFIN_LOCAL_CONNECTOR_PROVIDER_MODULE: entry },
  ]) {
    const inherited = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('RAYFIN_LOCAL_CONNECTOR_')));
    const child = spawn(process.execPath, [host, '--entry', entry], {
      env: { ...inherited, ...env, RAYFIN_LOCAL_FUNCTION_HOST_SECRET: 'synthetic-host-secret' },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    t.after(() => { if (child.exitCode === null) child.kill(); });
    const exited = once(child, 'exit');
    let output = '';
    const announcement = await new Promise((resolve, reject) => {
      child.on('error', reject);
      child.stdout.on('data', (data) => {
        output += data.toString();
        if (output.includes('\n')) resolve(output.split('\n')[0]);
      });
    });
    if (!env.RAYFIN_LOCAL_CONNECTOR_PROVIDER_MODULE) {
      assert.match(announcement, /:ready/);
      const { port } = JSON.parse(announcement.slice(announcement.indexOf('{')));
      const socket = net.connect(port, '127.0.0.1', () => socket.end(`${JSON.stringify({
        type: 'shutdown', secret: 'synthetic-host-secret', drainMs: 0,
      })}\n`));
      socket.resume();
      assert.equal((await exited)[0], 0);
    } else {
      assert.match(announcement, /:load-error/);
      assert.match(announcement, /non-production host and an absolute module path/);
      assert.equal((await exited)[0], 1);
    }
  }
});
