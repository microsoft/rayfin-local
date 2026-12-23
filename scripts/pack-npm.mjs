import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const sourceManifest = JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8'));
const wrapperFiles = [
  'binary.cjs', 'binary.mjs', 'binary.d.cts', 'binary.d.mts',
  'server.cjs', 'server.mjs', 'server.d.cts', 'server.d.mts', 'events.d.cts',
  'LICENSE', 'README.md',
];
const usage = 'Use npm run pack:local -- --base-package <installed-@microsoft/rayfin-local> '
  + '--binary <source-built-executable> --destination <output-directory>. '
  + 'Build the native executable first with cargo build -p rayfin-local (or --release).';

export function stagePackage({ basePackage, binary, destination }, { runNative = spawnSync } = {}) {
  assert.ok(basePackage && binary && destination, usage);
  assert.ok(statSync(binary, { throwIfNoEntry: false })?.isFile(),
    `Required native executable is missing: ${binary}. ${usage}`);
  const native = runNative(binary, ['version', '--json'], { encoding: 'utf8', windowsHide: true });
  assert.equal(native.status, 0, 'Required native executable failed version --json; rebuild it before packaging.');
  let version;
  try { version = JSON.parse(native.stdout); }
  catch { throw new Error('Required native executable did not return valid version --json output.'); }
  assert.equal(version.version, sourceManifest.version, 'Native executable and npm package versions must match.');
  assert.equal(version.contract, 1, 'Required native executable must support the versioned server contract.');
  const base = JSON.parse(readFileSync(path.join(basePackage, 'package.json'), 'utf8'));
  assert.equal(base.name, '@microsoft/rayfin-local', 'Base package must be @microsoft/rayfin-local.');
  assert.equal(base.version, sourceManifest.version, 'Use an exact-version released Node wrapper package.');
  for (const name of ['.', './server', './binary']) {
    assert.ok(base.exports?.[name], `Base package is missing its ${name} export.`);
  }
  const target = `${process.platform}-${process.arch}`;
  assert.ok(['win32-x64', 'darwin-arm64', 'linux-x64'].includes(target), 'Unsupported native package platform.');
  assert.ok(process.platform !== 'linux' || process.report.getReport().header.glibcVersionRuntime,
    'The released Linux wrapper requires glibc.');
  const nativeRelative = `bin/${target}/${process.platform === 'win32' ? 'rayfin-local.exe' : 'rayfin-local'}`;
  mkdirSync(destination, { recursive: true });
  for (const file of wrapperFiles) copyFileSync(path.join(basePackage, file), path.join(destination, file));
  const nativeDestination = path.join(destination, ...nativeRelative.split('/'));
  mkdirSync(path.dirname(nativeDestination), { recursive: true });
  copyFileSync(binary, nativeDestination);
  const js = path.join(destination, 'js');
  mkdirSync(js);
  for (const file of ['poc-connector-bridge.mjs', 'README.md']) {
    copyFileSync(path.join(root, 'js', file), path.join(js, file));
  }
  const { scripts: _scripts, private: _private, ...manifest } = base;
  writeFileSync(path.join(destination, 'package.json'), JSON.stringify({
    ...manifest,
    exports: { ...base.exports, ...sourceManifest.exports },
    dependencies: { ...base.dependencies, ...sourceManifest.dependencies },
    files: [...new Set([...(base.files ?? []), ...sourceManifest.files])],
  }, null, 2) + '\n');
  const commit = spawnSync('git', ['rev-parse', 'HEAD'], { cwd: root, encoding: 'utf8' });
  const status = spawnSync('git', ['status', '--porcelain', '--untracked-files=normal'], { cwd: root, encoding: 'utf8' });
  writeFileSync(path.join(destination, 'native-build.json'), JSON.stringify({
    version: version.version,
    contract: version.contract,
    commit: commit.status === 0 ? commit.stdout.trim() : null,
    dirty: status.status === 0 ? Boolean(status.stdout.trim()) : null,
    buildId: 'local-worktree-package',
    packaging: 'Local unsigned PoC: exact-version released Node wrappers with an explicitly supplied source-built native executable and worktree connector bridge.',
    binaries: { [nativeRelative]: {
      platform: target,
      sha256: createHash('sha256').update(readFileSync(nativeDestination)).digest('hex'),
    } },
  }, null, 2) + '\n');
  return { binary: nativeDestination, version };
}

export function packDirectory(directory, destination) {
  const args = ['pack', '--json', '--ignore-scripts', '--logs-max=0', '--pack-destination', destination];
  const command = process.platform === 'win32' ? process.env.ComSpec || 'cmd.exe' : 'npm';
  const argv = process.platform === 'win32'
    ? ['/d', '/s', '/c', `npm ${args.map((arg) => `"${arg}"`).join(' ')}`] : args;
  const packed = spawnSync(command, argv, {
    cwd: directory, encoding: 'utf8', windowsVerbatimArguments: process.platform === 'win32',
  });
  assert.equal(packed.status, 0, `npm pack failed: ${packed.error ?? packed.stderr}\n${packed.stdout}`);
  return JSON.parse(packed.stdout);
}

function main(args) {
  if (args.includes('--require-native-package')) throw new Error(`Direct packing of the build-tools root is disabled. ${usage}`);
  const options = {};
  const names = { '--base-package': 'basePackage', '--binary': 'binary', '--destination': 'destination' };
  for (let i = 0; i < args.length; i += 2) {
    assert.ok(names[args[i]] && args[i + 1] && !args[i + 1].startsWith('--'), usage);
    options[names[args[i]]] = path.resolve(args[i + 1]);
  }
  assert.ok(options.basePackage && options.binary && options.destination, usage);
  mkdirSync(options.destination, { recursive: true });
  const stage = mkdtempSync(path.join(options.destination, 'rayfin-npm-stage-'));
  try {
    stagePackage({ ...options, destination: stage });
    console.log(JSON.stringify(packDirectory(stage, options.destination), null, 2));
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { main(process.argv.slice(2)); }
  catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
