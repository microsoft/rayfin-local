// App-installed Functions contracts, without a CLI dependency.
// run_helper result: { available, reason?, inputs?, error? }. Generation failures retain inputs
// in this domain result; only loading/protocol failures use run_helper's outer error envelope.
// The shared package owns generation and dependency discovery.
import fs from 'node:fs/promises';
import { createRequire } from 'node:module';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const service = '@microsoft/rayfin-tools-common/_internal/services/functions/node';
class ContractError extends Error {}

export async function contracts({ functionsDir, probe = false }) {
  const require = createRequire(path.join(functionsDir, 'package.json'));
  let entry;
  try {
    entry = require.resolve(service);
  } catch (error) {
    if (!['MODULE_NOT_FOUND', 'ERR_PACKAGE_PATH_NOT_EXPORTED'].includes(error.code)) throw error;
    if (error.code === 'MODULE_NOT_FOUND') {
      for (const dir of require.resolve.paths(service) ?? []) {
        const installed = await fs.stat(path.join(dir, '@microsoft/rayfin-tools-common'))
          .then(() => true, (error) => {
            if (error.code === 'ENOENT') return false;
            throw error;
          });
        if (installed) {
          const manifest = JSON.parse(await fs.readFile(
            path.join(dir, '@microsoft/rayfin-tools-common/package.json'), 'utf8',
          ));
          // Pre-exports packages never advertised this subpath. An advertised but missing
          // target is a broken installation, not an older app.
          if (manifest.exports !== undefined) throw error;
          break;
        }
      }
    }
    return { available: false, reason: 'the app-installed shared Functions generator is missing' };
  }
  const { generateFunctionsContracts } = await import(pathToFileURL(entry).href);
  if (typeof generateFunctionsContracts !== 'function') {
    return { available: false, reason: 'the app-installed shared package predates Functions contracts' };
  }
  if (probe) return { available: true };
  let inputs;
  const onInputs = (discovered) => {
    if (!Array.isArray(discovered) || discovered.some((file) => typeof file !== 'string' || !path.isAbsolute(file))) {
      throw new ContractError(
        'The shared Functions generator returned incompatible dependency information. ' +
        'Install a compatible @microsoft/rayfin-tools-common release and restart rayfin-local.',
      );
    }
    inputs = [...new Set(discovered)];
  };
  try {
    const result = await generateFunctionsContracts(functionsDir, { onInputs });
    onInputs(result?.inputs);
    return { available: true, inputs };
  } catch (error) {
    // Generator diagnostics can contain source text or configuration values; do not relay them.
    return {
      available: true,
      ...(inputs === undefined ? {} : { inputs }),
      error: error instanceof ContractError ? error.message :
        'Functions contract generation failed. ' +
        'Fix the Functions source, tsconfig and rayfin/rayfin.yml declarations, and install the app dependencies; save an input file to retry.',
    };
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  const args = process.argv.slice(2);
  const input = args[args.indexOf('--input') + 1];
  const output = args[args.indexOf('--output') + 1];
  try {
    const result = await contracts(JSON.parse(await fs.readFile(input, 'utf8')));
    await fs.writeFile(output, JSON.stringify({ ok: true, result }));
  } catch (error) {
    await fs.writeFile(output, JSON.stringify({
      ok: false,
      error: {
        message: error instanceof ContractError ? error.message :
          'Could not load the app-installed shared Functions generator. Install app dependencies and fix the Functions configuration, then save a source file to retry.',
      },
    }));
  }
}
