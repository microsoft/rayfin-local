# JavaScript helpers

Most of these ES modules are compiled into the `rayfin-local` binary with `include_str!`.
Before one runs, `rl_node::Helper` writes it to `<state folder>/cache/js/<name>-<hash>.mjs`.
They run on the developer's own Node.js (20 or later), in a folder of the project (its root, the functions package or the frontend folder), so they can import the project's installed packages (`@microsoft/rayfin-core`, `typescript`, `@microsoft/rayfin-cli`, `vite`, ...).

| Helper | Owner crate | Kind | Purpose |
| --- | --- | --- | --- |
| `analyze.mjs` | `rl-model` | One-shot | Compile `rayfin/data` (and `rayfin/storage`) and run the project's `@microsoft/rayfin-core` analyzer, as `rayfin dev db apply` does; in connectors mode, analyze the SQL connectors' entities in `rayfin/connectors`, as `rayfin up` does. |
| `rayfin-token.mjs` | `rl-tokens` | One-shot | Mint a token with the developer's Rayfin CLI login, using its `/_internal/auth` (2.0) or `/auth` (1.36) export. |
| `udf-metadata.mjs` | `rl-functions` | One-shot | Generate `runtimemetadata.json` from the `udf.func(...)` declarations, byte for byte as the Rayfin CLI matching the installed worker does (1.36.2: schema 2.0; 2.0.0: schema 3.0, context types canonicalized). |
| `functions-contracts.mjs` | `rl-functions` | One-shot | Call the app-installed shared Functions generator before compilation without the CLI; common owns type/metadata generation, dependency discovery and last-good artifacts. |
| `function-host.mjs` | `rl-functions` | Long-running: stdout announcements, then TCP JSON lines | Host the app's functions on the real UDF package, without Azure Functions Core Tools. |
| `vite-dev.mjs` | `rl-frontend` | Long-running: stdout announcements and signals | Run the app's own Vite dev server, with the `rayfin-local:shim` plugin that wires it to the local backend, the `rayfin-local:sign-in` plugin that signs the app in automatically, and the `rayfin-local:session-stamp` plugin that makes pages forget stale sessions (with `session-stamp.mjs`, written next to it). |

## Rules

- Embedded helpers are plain ESM (`.mjs`), with no dependencies of their own: only Node built-ins and the project's packages. The separately packaged connector provider owns its `ws` dependency.
- Resolve project packages from the project, not from the helper's location, for example with `createRequire(path.join(projectRoot, 'package.json'))` or `import.meta.resolve` relative to the project.
- Never print tokens, secrets or passwords.
- Each file's header comment documents its protocol; keep it in sync with the Rust owner.

## One-shot helpers

They follow the `rl_node::run_helper` protocol: `node <helper> --input <in.json> --output <out.json>`.
The helper reads its JSON input from the `--input` file and writes exactly one JSON document to the `--output` file: `{"ok": true, "result": ...}` or `{"ok": false, "error": {"message": "...", "stack": "..."}}`.
Stdout and stderr are free for logs, since user modules may print while being imported.
Both files live in `<state folder>/cache/tmp/` and are deleted after the run.

| Helper | Input | Result |
| --- | --- | --- |
| `analyze.mjs` | `projectRoot`, `dataDir`, `storageDir?`, `tsconfigPath`, `outDir`, `stateDir?`, `dialect`, `storage`, `verbose?` | `coreVersion`, `typescriptVersion`, `dialect`, `featureFlags`, `entities`, `config`, `policies`, `storage`, `sources`, `diagnostics` |
| `analyze.mjs` with `mode: "connectors"` | `projectRoot`, `tsconfigPath`, `outDir`, `stateDir?`, `connectors` (`name`, `dir`, `dialect`), `verbose?` | `coreVersion`, `typescriptVersion`, `featureFlags`, `connectors` (`name`, `dialect`, `coreVersion?` for SDK 2.0's column-based permissions, then `entities`, `config` and `policies`, or `error`), `sources`, `diagnostics` |
| `rayfin-token.mjs` | `scopes`, `tenantId?`, `silent?` (fail rather than sign in interactively) | `token`, `expiresOnTimestamp` (ms since the epoch), `tenantId?` |
| `udf-metadata.mjs` | `functionsDir`, `resolvePaths?`, `outputPath?` | `json`, `metadata`, `written`, `diagnostics`, `typescript` (`version`, `path`), `typeChecked`, `sourceFiles` |
| `functions-contracts.mjs` | `functionsDir`, `probe?` | `available`, `reason?` (legacy app), `inputs?` (TypeScript-resolved files to watch) |

## Long-running helpers

They announce themselves on stdout with single lines that start with `@@rayfin-local:` and carry a JSON payload.
The Rust owner reads those lines and passes every other line on to `serve`'s output, labeled (`[fn]`, `[vite]`).
Keep announcements short: the reader splits lines beyond 64 KiB.

### `function-host.mjs`

The owner, `crates/rl-functions/src/host.rs`, documents the protocol in full.

- `node function-host.mjs --entry <file>`, in the functions package directory.
- `RAYFIN_LOCAL_FUNCTION_HOST_SECRET` in the environment is the invoke socket's secret; the host removes it from `process.env`.
- Stdout `@@rayfin-local:ready {"port":N}` once the entry point loaded and the invoke socket listens, or `@@rayfin-local:load-error {"name","message","stack"}`, after which the host exits 1.
- Requests go over TCP to `127.0.0.1:<port>`: one request per connection, one JSON line each way, each request carrying the secret.
  - `{type: 'describe', secret}` → `{ok: true, programmingModel, functions}`
  - `{type: 'invoke', secret, invocationId, functionName, method, url, headers, body, bodyEncoding, bindings}` → `{ok: true, response: {status, headers: [[name, value]], body, bodyEncoding}}` or `{ok: false, error: {kind, name, message, stack}}`
  - `{type: 'shutdown', secret, drainMs}` → `{ok: true}`; in-flight invocations get `drainMs`, then the host exits 0.
- Bodies are UTF-8 text (`'utf8'`) or, when they are not valid UTF-8, one char per byte (`'latin1'`).
- The UDF package replaces `console.*` with loggers bound to the running invocation, so the host writes to `process.stdout` and `process.stderr` directly and never uses `console`.

### Local connector bridge PoC (explicit opt-in only)

The combined npm runtime package exports `@microsoft/rayfin-local/_internal/connector-bridge`.
Install `@microsoft/rayfin-local` as a development dependency, then resolve the provider
from the app's package context (not a source checkout or another package's `.bun` tree):

```js
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
process.env.RAYFIN_LOCAL_CONNECTOR_PROVIDER_MODULE =
  require.resolve('@microsoft/rayfin-local/_internal/connector-bridge');
```

In an ESM launcher, `fileURLToPath(import.meta.resolve('@microsoft/rayfin-local/_internal/connector-bridge'))`
is equivalent. The environment value must remain an absolute filesystem path, not a package
specifier or `file:` URL. Set it before launching Rayfin Local to have `function-host.mjs`
import it and await `install()` **before** importing the functions entry. Without that variable,
the host behaves as before. Production (`NODE_ENV=production`) rejects the opt-in. Shutdown
closes the provider alongside app-termination hooks.

The package contains the native executable, the exact-version released Node wrappers
(`.`, `/server`, `/binary`, including their ESM/CJS and type exports), this bridge and its
package-owned `ws` dependency. `/binary` still exports `{ binaryPath }`; new apps do not
need source-checkout or dependency-store paths. The wrapper's server lifecycle is unchanged.

The root manifest is private build tooling, not a JS-only replacement runtime. Direct
`npm pack` is rejected. To produce an installable local artifact, use an unpacked, installed
released `@microsoft/rayfin-local` package as a **read-only build input** for its Node wrappers:

```powershell
npm ci --ignore-scripts
cargo build -p rayfin-local
npm run pack:local -- --base-package "C:\path\to\node_modules\@microsoft\rayfin-local" --binary target\debug\rayfin-local.exe --destination target
```

Use the corresponding `target\release` executable after `cargo build --release`, or the
extensionless executable on Unix. The wrapper and binary versions must match the root
manifest. Packaging checks `version --json` and contract version 1 before copying the
explicit native output; missing, invalid or mismatched native output fails rather than
producing a JS-only runtime. It does not rebuild silently or copy the installed package's
old binary. Only the current platform's executable is included. `native-build.json` marks
the artifact as a local unsigned PoC, not an official signed release.

Install `target\microsoft-rayfin-local-0.3.4.tgz` into the consuming app. No build-input
path is embedded in the installed runtime, and no sample code is required. Native signed
release archives remain unchanged; npm publication remains a separate release step.

The provider requires these `RAYFIN_LOCAL_CONNECTOR_` environment variables:

| Suffix | Value |
| --- | --- |
| `APP_ID`, `ENVIRONMENT_ID`, `TENANT_ID` | Expected app, environment and Entra tenant GUIDs |
| `ORIGIN` | Exactly `https://play.local.managedapps.cloud.dev.microsoft` |
| `GATEWAY_ORIGIN` | Exact HTTPS gateway origin, without a trailing slash |
| `PAIRING` | Random 32-byte-or-longer base64url secret, shared out of band with the local player |
| `CERT`, `KEY` | Absolute paths to trusted mkcert PEM certificate and private key (localhost SAN); no TLS bypass |
| `WS_MODULE` | Optional backward-compatible absolute `ws` CommonJS entry override; normally omit it to use this package's dependency |
| `RUNTIME_MODULE` | Absolute path to an external ESM module exporting `createLocalConnectorHost({ bridge })` |

It binds WSS to `127.0.0.1:5186`; the browser connects to `wss://localhost:5186/` with the
single subprotocol `rayfin-connector.<pairing>`. Host, Origin, protocol, message size and
one-player restrictions apply before pairing. Never put the secret in a URL or logs.

Wire messages:

- Player → host: `{type:'session',context:{appId,environmentId,runtimeSessionId,gatewayOrigin,expiresAt}}`
  with a GUID session and future ISO date or epoch expiry; `{type:'invalidate'}` clears it.
- Host → player: `{type:'request',id,method,params}`. Allowed capabilities are
  `getAppConnections`, `getHttpContext`, `resolveAllowedConnection`, `applyRemap`,
  `getGatewayToken` and `evaluateGeospatialPolicy` (reserved for browser-owned policy).
  Params must be records; trusted browser handlers validate capability-specific contents.
- Player → host: `{type:'response',id,result}` or `{type:'response',id,error:{code}}`.
  Results are opaque JSON, including base64-encoded binary payloads; player errors are sanitized.

The bridge owns only pairing, session lifetime and correlated capability RPC, not connector
routing, HTTP execution, authorization, signing or token caching. `createConnectorBridge()`
returns `getSession()`, `attachClient(socket)`, `authorizeUpgrade(request)` and `close()`.
`getSession()` returns a stable frozen object per session generation, with readonly
`context` (including the configured tenant and epoch-millisecond expiry), `signal`,
`request(method, params)`, `assertActive()` and generation-scoped `invalidate()`.
Requests check the captured session before sending and after awaiting a response.

The external runtime reuses CMR's actual HttpSend handler through its Node adapter.
Its factory must return a frozen host exposing `getAppConnections()` and `sendHttpRequest(params)`,
with optional `close()`. Only after runtime creation and listener readiness does the provider
publish it as `globalThis[Symbol.for('rayfin.local.connectorHost')]`; an existing global is
never overwritten. Runtime/configuration/listener failures clean up owned resources.
Closing the install handle also closes the bridge, runtime, sockets and listener and removes
only its own global.

Session replacement, invalidation, disconnect, expiry and close abort the captured signal and
reject pending RPC. Stale sessions cannot invalidate replacements; late responses are ignored.
RPC defaults to a 30-second timeout, with inbound and outbound frames limited to 256 KiB.
There is no generic HTTP/send or execution capability.

Focused transport tests: `node --test js/test/poc-connector-bridge.test.mjs`.
Packaging and installed dependency-resolution tests: `npm test` after `npm ci --ignore-scripts`.
The packaging test uses fixture Node wrappers and native-version inspection, then packs and
installs into an isolated folder under `target`, using npm's offline cache populated by
`npm ci`. It checks root/server/binary/bridge exports and wrapper preservation, mocks HTTPS,
and never starts a sample service. For a real artifact, additionally import `/binary` from
the installed package and execute `binaryPath` with `version --json`.

### `vite-dev.mjs`

The owner is `crates/rl-frontend/src/dev.rs`.

- `node vite-dev.mjs --root <frontend dir> --host <host> --port <port> --backend <origin>`, in the frontend directory.
- The Rayfin environment (`RAYFIN_PUBLIC_*`, `VITE_*`) comes in the process environment, which wins over the app's `.env` files in Vite's `loadEnv` and in `rayfinLocalDev()`.
- `RAYFIN_LOCAL_SIGN_IN_SECRET` in the environment is the backend's automatic sign-in secret; the helper removes it from `process.env` before Vite loads the app's config.
- Stdout `@@rayfin-local:vite-ready {"urls","local","network","version","rayfinPlugin"}` once the server listens (Vite's own URL banner follows), or `@@rayfin-local:vite-error {"code","message","stack"}` when it can't start, after which the helper exits 1.
- SIGINT, SIGTERM and SIGBREAK (Ctrl+Break on Windows) close the server, and the helper exits 0.
- The `rayfin-local:shim` plugin always proxies `/.well-known/*` and `/.rayfin-local/*` to the backend.
  When the app doesn't use `rayfinLocalDev()` from `@microsoft/rayfin-local-dev`, the shim also proxies `/api`, `/graphql`, `/connector-invoke`, `/connectors` and `/functions` to the backend.
- The `rayfin-local:runtime-config` pre-plugin always forwards `/rayfin.config.json` from the backend, including telemetry, changing only `apiUrl` to this dev server's origin before the app's own plugins run.
- With the secret, the `rayfin-local:sign-in` plugin (`enforce: 'pre'`) answers `GET /.rayfin/dev/session-token` before `rayfinLocalDev()`'s middleware can: for loopback peers and same-origin requests only, with the backend's `GET /.rayfin-local/dev/session-token`, which it asks with the secret in the `x-rayfin-local-sign-in` header.
- With the secret too, the `rayfin-local:session-stamp` plugin puts a script first in each page's `<head>` (`transformIndexHtml`, `order: 'post'`, `head-prepend`), with the stamp of the sessions the backend accepts, which it asks the backend's `GET /.rayfin-local/dev/session-stamp` for, with the secret, for each page.
  The script (`sessionStampScript` in `session-stamp.mjs`) removes the SDK's stored session (`authSession`, `rayfin_pkce_*`) when the stamp in `localStorage['rayfin-local:session-stamp']` differs, then stores the new one.
  `rl-frontend` writes `vite-dev.mjs` and `session-stamp.mjs` into one folder (`rl_node::materialize_bundle`).

## Tests

`js/test/` holds tests run with Node's test runner.
The function host's tests need the fixture functions package installed and built (`npm ci` and `npm run build` in `tests/fixtures/functions/basic`), then: `node --test js/test/function-host.test.mjs`.
The session stamp's tests need nothing: `node --test js/test/session-stamp.test.mjs`.
The owner crates' integration tests run the helpers too, for example `rl-model`'s `tests/analyze_js.rs`, `rl-functions`' `tests/host.rs` and `rl-frontend`'s `tests/vite.rs`.
Install `tests/fixtures/apps/sdk-v2` with `npm ci` to run SDK 2.0 analysis and the composed-client end-to-end test in `rayfin-local`'s `tests/host_contract.rs`.
