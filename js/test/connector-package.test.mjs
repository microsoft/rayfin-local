import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import { createRequire } from 'node:module';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { packDirectory, stagePackage } from '../../scripts/pack-npm.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
const specifier = '@microsoft/rayfin-local/_internal/connector-bridge';
const manifest = JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8'));

function packageFixture(directory) {
  const basePackage = path.join(directory, 'base');
  mkdirSync(basePackage);
  const server = { import: './server.mjs', require: './server.cjs' };
  writeFileSync(path.join(basePackage, 'package.json'), JSON.stringify({
    name: '@microsoft/rayfin-local', version: manifest.version, main: './server.cjs', types: './server.d.cts',
    exports: {
      '.': server, './server': server,
      './binary': { import: './binary.mjs', require: './binary.cjs' },
    },
    files: ['*.cjs', '*.mjs', '*.cts', '*.mts', 'bin/', 'native-build.json'],
  }));
  const binaryRelative = `bin/${process.platform}-${process.arch}/${process.platform === 'win32' ? 'rayfin-local.exe' : 'rayfin-local'}`;
  const files = {
    'binary.cjs': `exports.binaryPath = require('node:path').join(__dirname, '${binaryRelative}');`,
    'binary.mjs': `import binary from './binary.cjs'; export const binaryPath = binary.binaryPath;`,
    'server.cjs': 'exports.startRayfinLocal = function startRayfinLocal() {};',
    'server.mjs': `import server from './server.cjs'; export const startRayfinLocal = server.startRayfinLocal;`,
    'binary.d.cts': 'export declare const binaryPath: string;',
    'binary.d.mts': `export { binaryPath } from './binary.cjs';`,
    'server.d.cts': 'export declare function startRayfinLocal(): void;',
    'server.d.mts': `export { startRayfinLocal } from './server.cjs';`,
    'events.d.cts': 'export {};',
    LICENSE: 'MIT fixture',
    'README.md': 'Released Node wrapper fixture',
  };
  for (const [file, contents] of Object.entries(files)) writeFileSync(path.join(basePackage, file), contents);
  const binary = path.join(directory, 'source-built-binary');
  writeFileSync(binary, 'native fixture; never executed');
  return { basePackage, binary };
}

const nativeVersion = () => ({ status: 0, stdout: JSON.stringify({ version: manifest.version, contract: 1 }) });

function npm(args, cwd) {
  const command = process.platform === 'win32' ? process.env.ComSpec || 'cmd.exe' : 'npm';
  const argv = process.platform === 'win32'
    ? ['/d', '/s', '/c', `npm ${args.map((arg) => `"${arg}"`).join(' ')}`] : args;
  const result = spawnSync(command, argv, {
    cwd, encoding: 'utf8', windowsVerbatimArguments: process.platform === 'win32',
  });
  assert.equal(result.status, 0, `npm ${args[0]} failed: ${result.error ?? result.stderr}\n${result.stdout}`);
  return result.stdout;
}

test('packed bridge resolves and installs with its own ws, without sample paths or a WS_MODULE override', async (t) => {
  const target = path.join(root, 'target');
  mkdirSync(target, { recursive: true });
  const directory = mkdtempSync(path.join(target, 'connector-package-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const fixture = packageFixture(directory);
  const stage = path.join(directory, 'package');
  stagePackage({ ...fixture, destination: stage }, { runNative: nativeVersion });
  const [packed] = packDirectory(stage, directory);
  const archive = path.join(directory, packed.filename);
  assert.ok(packed.files.some(({ path }) => path === 'js/poc-connector-bridge.mjs'));
  assert.ok(packed.files.some(({ path }) => path.startsWith('bin/')));
  assert.ok(packed.files.some(({ path }) => path === 'binary.cjs'));
  assert.ok(packed.files.some(({ path }) => path === 'server.cjs'));
  assert.ok(packed.files.every(({ path }) => !path.startsWith('scripts/') && !path.includes('/test/')));
  const consumer = path.join(directory, 'consumer');
  mkdirSync(consumer);
  writeFileSync(path.join(consumer, 'package.json'), '{"private":true,"type":"module"}');
  npm(['install', archive, '--offline', '--ignore-scripts', '--no-audit', '--no-fund', '--logs-max=0'], consumer);

  const require = createRequire(path.join(consumer, 'package.json'));
  const resolved = require.resolve(specifier);
  assert.equal(resolved, path.join(consumer, 'node_modules', '@microsoft', 'rayfin-local', 'js', 'poc-connector-bridge.mjs'));
  const esm = spawnSync(process.execPath, ['--input-type=module', '-e', `console.log(import.meta.resolve('${specifier}'))`], {
    cwd: consumer, encoding: 'utf8',
  });
  assert.equal(esm.status, 0, esm.stderr);
  assert.equal(esm.stdout.trim(), pathToFileURL(resolved).href);
  const installed = JSON.parse(readFileSync(path.join(path.dirname(resolved), '..', 'package.json'), 'utf8'));
  const installedBinary = require('@microsoft/rayfin-local/binary').binaryPath;
  assert.ok(installedBinary.startsWith(path.dirname(path.dirname(resolved)) + path.sep));
  assert.deepEqual(readFileSync(installedBinary), readFileSync(fixture.binary));
  assert.equal(typeof require('@microsoft/rayfin-local').startRayfinLocal, 'function');
  assert.equal(require('@microsoft/rayfin-local/server').startRayfinLocal, require('@microsoft/rayfin-local').startRayfinLocal);
  const imports = spawnSync(process.execPath, ['--input-type=module', '-e', `
    import { binaryPath } from '@microsoft/rayfin-local/binary';
    import { startRayfinLocal } from '@microsoft/rayfin-local';
    import { startRayfinLocal as server } from '@microsoft/rayfin-local/server';
    if (typeof startRayfinLocal !== 'function' || startRayfinLocal !== server) process.exit(1);
    console.log(binaryPath);
  `], { cwd: consumer, encoding: 'utf8' });
  assert.equal(imports.status, 0, imports.stderr);
  assert.equal(imports.stdout.trim(), installedBinary);
  for (const file of ['binary.cjs', 'binary.mjs', 'server.cjs', 'server.mjs', 'server.d.cts']) {
    assert.deepEqual(readFileSync(path.join(path.dirname(path.dirname(resolved)), file)), readFileSync(path.join(fixture.basePackage, file)));
  }
  const ws = createRequire(resolved).resolve('ws');
  assert.ok(ws.startsWith(path.join(consumer, 'node_modules') + path.sep));
  assert.ok(installed.dependencies.ws);

  const { install, createConnectorBridge } = await import(pathToFileURL(resolved).href);
  assert.equal(typeof createConnectorBridge, 'function');
  await assert.rejects(install({ env: { NODE_ENV: 'production' } }), /disabled in production/);
  const runtime = path.join(directory, 'runtime.mjs');
  writeFileSync(runtime, `export function createLocalConnectorHost() {
    return Object.freeze({ getAppConnections() {}, sendHttpRequest() {} });
  }`);
  const cert = path.join(directory, 'synthetic.pem');
  writeFileSync(cert, 'synthetic test content, not a certificate or key');
  const server = new EventEmitter();
  server.listen = (port, host, callback) => {
    assert.equal(port, 5186);
    assert.equal(host, '127.0.0.1');
    server.listening = true;
    queueMicrotask(callback);
  };
  server.close = (callback) => { server.listening = false; callback(); };
  server.closeAllConnections = () => {};
  t.mock.method(https, 'createServer', () => server);
  const handle = await install({ env: {
    NODE_ENV: 'development',
    RAYFIN_LOCAL_CONNECTOR_APP_ID: '11111111-1111-1111-1111-111111111111',
    RAYFIN_LOCAL_CONNECTOR_ENVIRONMENT_ID: '22222222-2222-2222-2222-222222222222',
    RAYFIN_LOCAL_CONNECTOR_TENANT_ID: '33333333-3333-3333-3333-333333333333',
    RAYFIN_LOCAL_CONNECTOR_ORIGIN: 'https://play.local.managedapps.cloud.dev.microsoft',
    RAYFIN_LOCAL_CONNECTOR_GATEWAY_ORIGIN: 'https://gateway.example.test',
    RAYFIN_LOCAL_CONNECTOR_PAIRING: randomBytes(32).toString('base64url'),
    RAYFIN_LOCAL_CONNECTOR_RUNTIME_MODULE: runtime,
    RAYFIN_LOCAL_CONNECTOR_CERT: cert,
    RAYFIN_LOCAL_CONNECTOR_KEY: cert,
  } });
  t.after(() => handle.close());
  const host = globalThis[Symbol.for('rayfin.local.connectorHost')];
  assert.ok(Object.isFrozen(host));
  assert.deepEqual(Object.keys(host).sort(), ['getAppConnections', 'sendHttpRequest']);
  await handle.close();
  assert.equal(globalThis[Symbol.for('rayfin.local.connectorHost')], undefined);
  assert.equal(server.listening, false);
});

test('packaging refuses missing, broken or mismatched native output and direct root packing', (t) => {
  const target = path.join(root, 'target');
  mkdirSync(target, { recursive: true });
  const directory = mkdtempSync(path.join(target, 'connector-package-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const fixture = packageFixture(directory);
  const options = { ...fixture, destination: path.join(directory, 'package') };
  assert.throws(() => stagePackage({ ...options, binary: path.join(directory, 'missing') }), /native executable is missing/);
  assert.throws(() => stagePackage(options, { runNative: () => ({ status: 1 }) }), /failed version --json/);
  assert.throws(() => stagePackage(options, { runNative: () => ({ status: 0, stdout: 'invalid' }) }), /valid version --json/);
  assert.throws(() => stagePackage(options, { runNative: () => ({
    status: 0, stdout: JSON.stringify({ version: '0.0.0', contract: 1 }),
  }) }), /versions must match/);
  const direct = spawnSync(process.execPath, [path.join(root, 'scripts', 'pack-npm.mjs'), '--require-native-package'], {
    cwd: root, encoding: 'utf8',
  });
  assert.equal(direct.status, 1);
  assert.match(direct.stderr, /Direct packing.*disabled/);
});
