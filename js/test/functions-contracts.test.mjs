import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { contracts } from '../functions-contracts.mjs';

async function fixture(t, generator, nested = false) {
  const root = await fs.mkdtemp(path.join(process.cwd(), '.contracts-test-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const functionsDir = path.join(root, 'app', 'rayfin', 'functions');
  await fs.mkdir(path.join(functionsDir, 'src'), { recursive: true });
  await fs.writeFile(path.join(functionsDir, 'package.json'), '{}');
  if (generator) {
    const pkg = path.join(nested ? functionsDir : path.join(root, 'app'), 'node_modules', '@microsoft', 'rayfin-tools-common');
    await fs.mkdir(pkg, { recursive: true });
    await fs.writeFile(path.join(pkg, 'package.json'), JSON.stringify({
      type: 'module',
      exports: { './_internal/services/functions/node': './generator.mjs' },
    }));
    await fs.writeFile(path.join(pkg, 'generator.mjs'), generator);
  }
  return functionsDir;
}

const generator = `
import fs from 'node:fs/promises';
import path from 'node:path';
export async function generateFunctionsContracts(dir, { onInputs }) {
  onInputs([path.join(dir, 'src/function_app.ts')]);
  const source = await fs.readFile(path.join(dir, 'src/function_app.ts'), 'utf8');
  const secrets = await fs.readFile(path.join(dir, '../rayfin.yml'), 'utf8');
  if (source.includes('FAIL')) throw new Error('confidential-source-value');
  await fs.writeFile(path.join(dir, 'src/types.ts'), source);
  await fs.writeFile(path.join(dir, 'src/secrets.generated.ts'), secrets);
  await fs.writeFile(path.join(dir, 'runtimemetadata.json'), '{}');
  return { inputs: [path.join(dir, 'src/function_app.ts')], artifacts: [] };
}
`;

test('missing generator is explicit and never resolves or invokes a CLI', async (t) => {
  const dir = await fixture(t);
  assert.deepEqual(await contracts({ functionsDir: dir }), {
    available: false, reason: 'the app-installed shared Functions generator is missing',
  });
  await assert.rejects(fs.access(path.join(dir, 'src/types.ts')));
});

test('older shared packages remain explicit legacy apps, but broken installed generators fail', async (t) => {
  const legacy = await fixture(t, 'export const olderPackage = true;');
  assert.deepEqual(await contracts({ functionsDir: legacy }), {
    available: false, reason: 'the app-installed shared package predates Functions contracts',
  });
  const broken = await fixture(t, 'throw new Error("broken installed dependency");');
  await assert.rejects(contracts({ functionsDir: broken }), /broken installed dependency/);
});

for (const nested of [false, true]) {
test(`shared export resolves from the ${nested ? 'Functions package' : 'app root'} and generates contracts`, async (t) => {
  const dir = await fixture(t, generator, nested);
  const source = path.join(dir, 'src/function_app.ts');
  const secrets = path.join(dir, '../rayfin.yml');
  await fs.writeFile(source, 'first(value: string)');
  await fs.writeFile(secrets, 'FIRST_SECRET');
  assert.deepEqual(await contracts({ functionsDir: dir, probe: true }), { available: true });
  await assert.rejects(fs.access(path.join(dir, 'src/types.ts')));
  await contracts({ functionsDir: dir });
  assert.equal(await fs.readFile(path.join(dir, 'src/types.ts'), 'utf8'), 'first(value: string)');
  await fs.writeFile(source, 'renamed(value: number)');
  await fs.writeFile(secrets, 'SECOND_SECRET');
  await contracts({ functionsDir: dir });
  assert.equal(await fs.readFile(path.join(dir, 'src/types.ts'), 'utf8'), 'renamed(value: number)');
  assert.equal(await fs.readFile(path.join(dir, 'src/secrets.generated.ts'), 'utf8'), 'SECOND_SECRET');
});
}

test('shared generation failures provide safe recovery guidance without leaking diagnostics', async (t) => {
  const dir = await fixture(t, generator);
  await fs.writeFile(path.join(dir, 'src/function_app.ts'), 'good');
  await fs.writeFile(path.join(dir, '../rayfin.yml'), 'SECRET_NAME');
  await contracts({ functionsDir: dir });
  await fs.writeFile(path.join(dir, 'src/function_app.ts'), 'FAIL');
  const result = await contracts({ functionsDir: dir });
  assert.equal(result.available, true);
  assert.match(result.error, /Fix the Functions source/);
  assert.doesNotMatch(result.error, /confidential-source-value/);
  assert.deepEqual(result.inputs, [path.join(dir, 'src/function_app.ts')]);
});

test('helper process reports failures through the run_helper protocol', async (t) => {
  const dir = await fixture(t, generator);
  await fs.writeFile(path.join(dir, 'src/function_app.ts'), 'FAIL');
  await fs.writeFile(path.join(dir, '../rayfin.yml'), 'SECRET_NAME');
  const input = path.join(dir, 'input.json');
  const output = path.join(dir, 'output.json');
  await fs.writeFile(input, JSON.stringify({ functionsDir: dir }));
  const helper = path.resolve('js/functions-contracts.mjs');
  for (const script of new Set([helper, path.toNamespacedPath(helper)])) {
    const run = spawnSync(process.execPath, [script, '--input', input, '--output', output]);
    assert.equal(run.status, 0, String(run.stderr));
    const result = JSON.parse(await fs.readFile(output, 'utf8'));
    assert.equal(result.ok, true);
    assert.equal(result.result.available, true);
    assert.match(result.result.error, /Fix the Functions source/);
    assert.deepEqual(result.result.inputs, [path.join(dir, 'src/function_app.ts')]);
    assert.doesNotMatch(JSON.stringify(result), /confidential-source-value/);
  }
  await assert.rejects(fs.access(path.join(dir, 'src/types.ts')));
});

test('passes shared dependency discovery through without loading TypeScript or reinterpreting inputs', async (t) => {
  const dir = await fixture(t, `
    import path from 'node:path';
    export async function generateFunctionsContracts(dir) {
      return { inputs: [path.resolve(dir, '../../../external.ts'), path.resolve(dir, '../../../config.json')], artifacts: [] };
    }
  `);
  const result = await contracts({ functionsDir: dir });
  assert.deepEqual(result, {
    available: true,
    inputs: [path.resolve(dir, '../../../external.ts'), path.resolve(dir, '../../../config.json')],
  });
});

test('fails incompatible shared results rather than silently dropping dependency watching', async (t) => {
  const dir = await fixture(t, 'export async function generateFunctionsContracts() { return {}; }');
  const result = await contracts({ functionsDir: dir });
  assert.match(result.error, /incompatible dependency information/);
  assert.equal(result.available, true);
  assert.equal(result.inputs, undefined);
});

test('a failed generation retains reported missing dependencies without raw diagnostics', async (t) => {
  const dir = await fixture(t, `
    import path from 'node:path';
    export async function generateFunctionsContracts(dir, { onInputs }) {
      const file = path.resolve(dir, '../../../missing/input.ts');
      onInputs([file, file]);
      throw new Error('confidential diagnostic');
    }
  `);
  const result = await contracts({ functionsDir: dir });
  assert.equal(result.available, true);
  assert.deepEqual(result.inputs, [path.resolve(dir, '../../../missing/input.ts')]);
  assert.match(result.error, /Fix the Functions source/);
  assert.doesNotMatch(JSON.stringify(result), /confidential diagnostic/);
});

test('an installed package with a missing export target fails instead of selecting legacy mode', async (t) => {
  const dir = await fixture(t, generator, true);
  await fs.unlink(path.join(dir, 'node_modules/@microsoft/rayfin-tools-common/generator.mjs'));
  await assert.rejects(contracts({ functionsDir: dir, probe: true }), { code: 'MODULE_NOT_FOUND' });
});

test('a package without the shared subpath export selects legacy mode', async (t) => {
  const dir = await fixture(t, generator, true);
  await fs.writeFile(path.join(dir, 'node_modules/@microsoft/rayfin-tools-common/package.json'),
    JSON.stringify({ type: 'module', exports: { '.': './generator.mjs' } }));
  assert.equal((await contracts({ functionsDir: dir, probe: true })).available, false);
});

test('pre-exports packages without the shared subpath select legacy mode', async (t) => {
  const dir = await fixture(t, generator, true);
  await fs.writeFile(path.join(dir, 'node_modules/@microsoft/rayfin-tools-common/package.json'), '{}');
  assert.equal((await contracts({ functionsDir: dir, probe: true })).available, false);
});
