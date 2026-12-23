// Local-only transport for browser-owned session information and capabilities.
import { randomUUID, timingSafeEqual } from 'node:crypto';
import { readFileSync } from 'node:fs';
import https from 'node:https';
import { createRequire } from 'node:module';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const HOST = Symbol.for('rayfin.local.connectorHost');
const GUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const MAX_MESSAGE = 256 * 1024;
const METHODS = new Set([
  'getAppConnections', 'getHttpContext', 'resolveAllowedConnection',
  'applyRemap', 'getGatewayToken', 'evaluateGeospatialPolicy',
]);
const fail = (code) => new Error(`Local connector bridge: ${code}. Reconnect the paired local player.`);
const record = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const exact = (value, required) => record(value)
  && required.every((key) => Object.hasOwn(value, key))
  && Object.keys(value).length === required.length;
const text = (value) => typeof value === 'string' && value.length > 0 && value.length <= 4096;

function validateConfig(config) {
  if (!GUID.test(config.appId) || !GUID.test(config.environmentId) || !GUID.test(config.tenantId)) {
    throw fail('configure app, environment and tenant GUIDs');
  }
  if (config.origin !== 'https://play.local.managedapps.cloud.dev.microsoft') throw fail('unexpected player origin');
  try {
    const url = new URL(config.gatewayOrigin);
    if (url.protocol !== 'https:' || url.origin !== config.gatewayOrigin || url.username || url.password) throw Error();
  } catch {
    throw fail('invalid HTTPS gateway origin configuration');
  }
  if (!/^[A-Za-z0-9_-]{43,}$/.test(config.pairing ?? '') || Buffer.from(config.pairing, 'base64url').length < 32) {
    throw fail('configure a random base64url pairing secret of at least 32 bytes');
  }
}

function expiry(value) {
  const result = typeof value === 'number' ? (value < 1e12 ? value * 1000 : value)
    : typeof value === 'string' ? Date.parse(value) : NaN;
  if (!Number.isFinite(result)) throw fail('invalid expiry');
  return result;
}

export function createConnectorBridge(options) {
  const config = { ...options.config };
  validateConfig(config);
  const now = options.now ?? Date.now;
  const rpcTimeoutMs = options.rpcTimeoutMs ?? 30_000;
  if (typeof now !== 'function' || !Number.isFinite(rpcTimeoutMs) || rpcTimeoutMs <= 0
    || rpcTimeoutMs > 0x7fffffff) throw fail('invalid RPC configuration');
  let client;
  let detach;
  let session;
  let closed = false;
  const pending = new Map();

  function invalidate(expected = session) {
    if (!expected || session !== expected) return;
    session = undefined;
    clearTimeout(expected.timer);
    expected.abort.abort();
    for (const [id, request] of pending) {
      if (request.current !== expected) continue;
      pending.delete(id);
      clearTimeout(request.timer);
      request.reject(fail('session invalidated'));
    }
  }

  function live(expected) {
    if (!client || !session || closed) throw fail('no paired session');
    if (expected && session !== expected) throw fail('session changed');
    if (session.context.expiresAt <= now()) {
      invalidate(session);
      throw fail('session expired');
    }
    return session;
  }

  async function rpc(current, method, params) {
    live(current);
    if (!METHODS.has(method) || !record(params)) throw fail('unsupported capability request');
    const id = randomUUID();
    let frame;
    try {
      frame = JSON.stringify({ type: 'request', id, method, params });
      if (Buffer.byteLength(frame) > MAX_MESSAGE) throw Error();
    } catch {
      throw fail('invalid capability request');
    }
    const result = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(fail('player request timed out'));
      }, rpcTimeoutMs);
      pending.set(id, { resolve, reject, timer, current });
      try {
        client.send(frame);
      } catch {
        clearTimeout(timer);
        pending.delete(id);
        reject(fail('player disconnected'));
        const socket = client;
        disconnect(socket);
        try { socket?.close(); } catch { /* The transport has already failed. */ }
      }
    });
    live(current);
    return result;
  }

  function disconnect(socket) {
    if (socket !== client) return;
    detach?.();
    detach = undefined;
    client = undefined;
    invalidate();
  }

  function receive(socket, bytes, binary = false) {
    if (socket !== client || closed) return;
    try {
      if (binary || Buffer.byteLength(bytes) > MAX_MESSAGE) throw Error();
      const message = JSON.parse(bytes.toString());
      if (exact(message, ['type']) && message.type === 'invalidate') {
        invalidate();
      } else if (exact(message, ['type', 'context']) && message.type === 'session') {
        invalidate();
        const ctx = message.context;
        if (!exact(ctx, ['appId', 'environmentId', 'runtimeSessionId', 'gatewayOrigin', 'expiresAt'])
          || ctx.appId !== config.appId || ctx.environmentId !== config.environmentId
          || ctx.gatewayOrigin !== config.gatewayOrigin || !GUID.test(ctx.runtimeSessionId)) throw Error();
        const expiresAt = expiry(ctx.expiresAt);
        if (expiresAt <= now() || expiresAt - now() > 0x7fffffff) throw Error();
        const current = {
          context: Object.freeze({ ...ctx, expiresAt, tenantId: config.tenantId }),
          abort: new AbortController(),
        };
        current.public = Object.freeze({
          context: current.context,
          signal: current.abort.signal,
          request: (method, params) => rpc(current, method, params),
          assertActive: () => { live(current); },
          invalidate: () => invalidate(current),
        });
        session = current;
        current.timer = setTimeout(() => invalidate(current), expiresAt - now());
        current.timer.unref?.();
      } else if (record(message) && message.type === 'response' && text(message.id)
        && (exact(message, ['type', 'id', 'result']) || (exact(message, ['type', 'id', 'error'])
          && exact(message.error, ['code']) && text(message.error.code)))) {
        const request = pending.get(message.id);
        if (!request) return;
        live(request.current);
        pending.delete(message.id);
        clearTimeout(request.timer);
        if ('error' in message) request.reject(fail('player capability request failed'));
        else request.resolve(message.result);
      } else throw Error();
    } catch {
      disconnect(socket);
      socket.close(1008, 'Invalid connector bridge message');
    }
  }

  function attachClient(socket) {
    if (closed || client) {
      socket.close(1008, 'A player is already paired');
      return false;
    }
    client = socket;
    const onMessage = (data, binary) => receive(socket, data, binary);
    const onError = () => { disconnect(socket); socket.close(); };
    const onClose = () => disconnect(socket);
    socket.on('message', onMessage);
    socket.on('error', onError);
    socket.on('close', onClose);
    detach = () => {
      socket.removeListener('message', onMessage);
      socket.removeListener('error', onError);
      socket.removeListener('close', onClose);
    };
    return true;
  }

  function authorizeUpgrade(request) {
    const suppliedProtocol = request.headers?.['sec-websocket-protocol'];
    if (typeof suppliedProtocol !== 'string') return false;
    const supplied = Buffer.from(suppliedProtocol);
    const wanted = Buffer.from(`rayfin-connector.${config.pairing}`);
    return !closed && !client
      && ['127.0.0.1:5186', 'localhost:5186'].includes(request.headers.host)
      && request.headers.origin === config.origin && request.url === '/'
      && supplied.length === wanted.length && timingSafeEqual(supplied, wanted);
  }

  return {
    getSession: () => live().public,
    attachClient,
    authorizeUpgrade,
    close() {
      closed = true;
      const socket = client;
      if (socket) disconnect(socket);
      else invalidate();
      socket?.close(1001, 'Connector host stopped');
    },
  };
}

export async function install({ env = process.env } = {}) {
  if (env.NODE_ENV === 'production') throw fail('the connector PoC is disabled in production');
  const config = Object.fromEntries([
    ['appId', 'APP_ID'], ['environmentId', 'ENVIRONMENT_ID'], ['tenantId', 'TENANT_ID'],
    ['origin', 'ORIGIN'], ['gatewayOrigin', 'GATEWAY_ORIGIN'], ['pairing', 'PAIRING'],
  ].map(([key, suffix]) => [key, env[`RAYFIN_LOCAL_CONNECTOR_${suffix}`]]));
  validateConfig(config);
  for (const name of ['CERT', 'KEY', 'RUNTIME_MODULE']) {
    if (!path.isAbsolute(env[`RAYFIN_LOCAL_CONNECTOR_${name}`] ?? '')) throw fail(`configure an absolute ${name} path`);
  }
  if (env.RAYFIN_LOCAL_CONNECTOR_WS_MODULE !== undefined
    && !path.isAbsolute(env.RAYFIN_LOCAL_CONNECTOR_WS_MODULE)) throw fail('configure an absolute WS_MODULE path');
  if (HOST in globalThis) throw fail('a connector host is already installed');
  const bridge = createConnectorBridge({ config });
  let host;
  let server;
  let wss;
  let closing;
  const sockets = new Set();
  function close() {
    return closing ??= (async () => {
      let failed = false;
      const attempt = (action) => {
        try { return action(); } catch { failed = true; }
      };
      attempt(() => {
        if (host && globalThis[HOST] === host) delete globalThis[HOST];
      });
      attempt(() => bridge.close());
      for (const socket of sockets) attempt(() => socket.destroy());
      for (const socket of wss?.clients ?? []) attempt(() => socket.terminate());
      const stopped = server?.listening
        ? new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()))
        : Promise.resolve();
      attempt(() => wss?.close());
      attempt(() => server?.closeAllConnections());
      const results = await Promise.allSettled([stopped, Promise.resolve().then(() => host?.close?.())]);
      if (failed || results.some((result) => result.status === 'rejected')) {
        throw fail('connector cleanup failed; restart the local host');
      }
    })();
  }
  try {
    const runtime = await import(pathToFileURL(env.RAYFIN_LOCAL_CONNECTOR_RUNTIME_MODULE).href);
    if (typeof runtime.createLocalConnectorHost !== 'function') throw Error();
    host = await runtime.createLocalConnectorHost({ bridge });
    if (!Object.isFrozen(host) || typeof host?.getAppConnections !== 'function'
      || typeof host?.sendHttpRequest !== 'function') throw Error();
    const require = createRequire(import.meta.url);
    const { WebSocketServer } = require(env.RAYFIN_LOCAL_CONNECTOR_WS_MODULE ?? 'ws');
    server = https.createServer({
      cert: readFileSync(env.RAYFIN_LOCAL_CONNECTOR_CERT),
      key: readFileSync(env.RAYFIN_LOCAL_CONNECTOR_KEY),
      minVersion: 'TLSv1.2',
    }, (_request, response) => response.writeHead(404).end());
    wss = new WebSocketServer({ noServer: true, maxPayload: MAX_MESSAGE, perMessageDeflate: false });
    server.on('connection', (socket) => {
      sockets.add(socket);
      socket.once('close', () => sockets.delete(socket));
    });
    server.on('upgrade', (request, socket, head) => {
      if (!bridge.authorizeUpgrade(request)) {
        socket.end('HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
        return;
      }
      try {
        wss.handleUpgrade(request, socket, head, (client) => bridge.attachClient(client));
      } catch {
        socket.destroy();
      }
    });
    server.on('tlsClientError', () => {});
    await new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(5186, '127.0.0.1', () => {
        server.removeListener('error', reject);
        server.on('error', () => {
          void close().catch(() => {
            process.stderr.write('Local connector bridge: cleanup failed after listener error; restart the local host.\n');
          });
        });
        resolve();
      });
    });
    // Another installer may have completed while this one awaited the runtime or listener.
    if (HOST in globalThis) throw Error();
    globalThis[HOST] = host;
    return { close };
  } catch {
    // Installation errors retain the same sanitized diagnostic even if cleanup also fails.
    await close().catch(() => {});
    throw fail('could not install connector runtime or loopback listener; check local configuration');
  }
}
