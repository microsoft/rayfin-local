// App-installed Functions contracts, without a CLI dependency.
// run_helper input: { functionsDir, probe?: boolean }; result: { available, reason?, inputs? }.
// The shared package owns generation, dependency discovery and last-good artifacts.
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
    return { available: false, reason: 'the app-installed shared Functions generator is missing' };
  }
  const { generateFunctionsContracts, FunctionsGenerationRestoreError } = await import(pathToFileURL(entry).href);
  if (typeof generateFunctionsContracts !== 'function') {
    return { available: false, reason: 'the app-installed shared package predates Functions contracts' };
  }
  if (probe) return { available: true };
  try {
    const result = await generateFunctionsContracts(functionsDir);
    if (!Array.isArray(result?.inputs) || result.inputs.some((file) => typeof file !== 'string' || !path.isAbsolute(file))) {
      throw new ContractError(
        'The shared Functions generator returned incompatible dependency information. ' +
        'Install a compatible @microsoft/rayfin-tools-common release and restart rayfin-local.',
      );
    }
    return { available: true, inputs: result.inputs };
  } catch (error) {
    if (error instanceof ContractError) throw error;
    if (typeof FunctionsGenerationRestoreError === 'function' && error instanceof FunctionsGenerationRestoreError) {
      throw new ContractError(
        'Functions contract generation failed and the last good artifacts could not be restored. ' +
        'Fix file permissions in the Functions package and restore its generated files before retrying.',
      );
    }
    // Generator diagnostics can contain source text or configuration values; do not relay them.
    throw new ContractError(
      'Functions contract generation failed. Last good contracts were preserved. ' +
      'Fix the Functions source, tsconfig and rayfin/rayfin.yml declarations, and install the app dependencies; save a source file to retry.',
    );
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
