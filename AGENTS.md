# AGENTS.md: working in the rayfin-local repo

`rayfin-local` is a Rust CLI that runs an existing [Rayfin](https://rayfin.ai) project (SDK 1.36.x or 2.0.x) entirely on the developer's machine.
`rayfin-local serve`, run in the project, starts every backend service locally and the unmodified app works against it through the Rayfin SDK.
Each service has a local stand-in:

- **Database:** SQLite.
- **Data API:** a DAB-compatible GraphQL API.
- **Auth:** username/password, with an emulated Fabric sign-in popup.
- **Functions:** the app's own UDF code on a Node host.
- **Connectors:** semantic models queried through Power BI, and SQL databases, warehouses and SQL analytics endpoints over TDS, with the developer's token.
- **Storage:** the local file system.

## Layout

| Path | Purpose |
| --- | --- |
| `crates/rayfin-local` | The binary: CLI (`clap`), `serve` orchestration and supervision. |
| `crates/rl-project` | Project discovery; `rayfin.yml`, `rayfin/.env`, `package.json`, `rayfin-local.toml`; the `.rayfin-local/` state folder. |
| `crates/rl-node` | Node discovery, embedded JS helpers (`run_helper`), supervised process trees (`ManagedChild`). |
| `crates/rl-model` | The app model (IR) from `@microsoft/rayfin-core`'s analyzer; `Caller`/`CallerResolver` (request identity). |
| `crates/rl-db` | The SQLite handle (`Db`), component migrations, entity DDL and schema migrations. |
| `crates/rl-graphql` | `POST /graphql`: DAB-compatible queries, mutations, aggregations and policies over SQLite; the same front end over T-SQL (`tsql`) for SQL connectors. |
| `crates/rl-auth` | `/api/auth/v1/*`, JWKS, runtime settings, the sign-in popup portal, the Entra exchange; implements `CallerResolver`. |
| `crates/rl-tokens` | `TokenSource`: Azure tokens for the developer (az CLI, Rayfin CLI login, env overrides); `Audience` scopes. |
| `crates/rl-functions` | Functions build/watch, `runtimemetadata.json`, the Node function host, `/functions/<name>/invoke`. |
| `crates/rl-connectors` | `/connector-invoke/<name>`: `fabric-semanticmodel` through Power BI; `/connectors/<name>/graphql`: SQL connectors over TDS (see `docs/sql-connectors.md`); 501 for other types. |
| `crates/rl-storage` | `/api/storage/*` on the local file system. |
| `crates/rl-frontend` | The project's Vite dev server or static build, with the local Rayfin env. |
| `crates/rl-server` | Router composition: `/rayfin.config.json`, CORS, publishable-key and Host checks, static hosting. |
| `js/` | JS helpers embedded in the binary (see `js/README.md`). |
| `vendor/tiberius` | The TDS driver (tiberius 0.12.3) with Fabric fixes, used through `[patch.crates-io]`; changes are marked `rayfin-local patch` (see `docs/sql-connectors.md`). |
| `tests/` | Fixture projects, SDK conformance (1.36.2 and 2.0.0), e2e. |

## Commands

| Command | What it does |
| --- | --- |
| `cargo build --workspace` | Build everything. |
| `cargo test -p <crate>` | One crate's tests. Prefer this while other work is in progress. |
| `cargo test --workspace` | All Rust tests. |
| `node scripts/check.mjs` | Everything CI checks: lint, Rust and JS tests in strict mode, the browser e2e suites. |
| `node scripts/check.mjs rust js e2e` | Just those steps (`--help` lists them). |
| `npm ci --ignore-scripts` / `npm test` | Install the npm package's `ws` dependency; test the bridge and combined packed-package resolution without starting a sample. |
| `npm run pack:local -- --base-package <installed-package> --binary <source-built-executable> --destination target` | Package the exact-version released Node wrappers, source-built native executable and bridge together; see `js/README.md`. |
| `cargo clippy -p <crate> --all-targets -- -D warnings` | Lint one crate (CI lints the workspace with `-D warnings`). |
| `cargo fmt -p <crate>` / `cargo fmt --all --check` | Format (100 columns). |
| `cargo run -p rayfin-local -- serve -C <project>` | Run against a project. |

## Testing your change

Before you call a change done, run `node scripts/check.mjs` (about 5 minutes; the first run installs the fixtures' packages and Chromium).
It is the command CI runs, so it passing locally means CI's checks pass.
While iterating, run the narrowest step that covers the change, then the full check at the end:

| Changed | Run |
| --- | --- |
| One crate | `cargo test -p <crate>`, then `node scripts/check.mjs rust` |
| `js/` (embedded helpers) | `node scripts/check.mjs js` |
| Serving, sign-in, hosting, functions, data, storage or anything a browser sees | `node scripts/check.mjs e2e` |

- Tests run in **strict mode** (`RAYFIN_LOCAL_TEST_STRICT=1`): a test that needs Node, a fixture's packages or the SDK fails rather than skipping. Never weaken a test to get it past strict mode; fix the setup or the expectation.
- A behavior change needs a test that fails without it. User-visible behavior goes in the e2e suites (`tests/e2e`, driving the fixture app in `tests/fixtures/apps/basic`); add a scenario to the fixture app when the SDK call you need isn't there.
- When a test's expectation changes, say why in the commit; a changed expectation is a behavior change.
- `docs/development.md` has the details: each suite, the environment variables, and how to debug an e2e failure.

## Sources of truth for Rayfin behavior

Do not rely on memory for Rayfin APIs or wire formats; fixtures are version-locked (1.36.2 and 2.0.0).
These are the sources of truth:

Related repositories below are checked out beside this repository.

- The SDK 1.36.2 dist installed in the fixture app: `tests/fixtures/apps/basic/node_modules/@microsoft/rayfin-*` (and `rayfin/functions/node_modules/@microsoft/fabric-user-data-functions`).
- The SDK 2.0 fixture's installed packages: `tests/fixtures/apps/sdk-v2/node_modules/@microsoft/rayfin-*` (including its workspace Functions worker).
- The wire contract written up by micro-fabric: `micro-fabric/docs/compatibility.md`.
  It is a reference only; this project is a clean-room implementation, so never copy micro-fabric code.
- Rayfin's source: `project-rayfin/packages/*`; use the `npm/v1.36.2` and `npm/v2.0.0` tags for supported contracts rather than assuming the default branch matches.
- The docs: `https://rayfin.ai/docs/...`; append `.md` to any page for Markdown.

The reference app for end-to-end checks is `fabric-apps/apps/explorer`.
Never modify files in it, except generated artifacts that `rayfin dev` would also regenerate.

## Conventions

- **Rust:** edition 2024, Rust 1.96.
  Shared dependency versions live in the root `[workspace.dependencies]`, and crates use `dep.workspace = true`.
  Every crate has `[lints] workspace = true`.
  `cargo fmt` and `cargo clippy -D warnings` must pass.
- **TLS is rustls with ring only.** Never aws-lc-rs.
  `reqwest` uses `rustls-no-provider`, and the binary installs ring as rustls' default provider at startup.
  Tests that build a `reqwest` client install it too: `let _ = rustls::crypto::ring::default_provider().install_default();`.
- **Crypto:** `ring` for ES256, RS256 verification, SHA-256, HMAC and random; `argon2` for passwords.
- **Contracts between crates:**
  - Feature crates take `Arc<dyn rl_model::CallerResolver>` and `Arc<dyn rl_tokens::TokenSource>`, never concrete auth or token types.
    Test them with fakes.
  - Each feature crate exposes an `axum::Router` (state already applied); `rl-server` merges them.
- **Errors are actionable:** say what failed and what to do (for example, "run `az login`").
- **Privacy:** never log access tokens, refresh tokens, passwords, secrets or Entra tokens.
  Keep identity claims (email, oid) out of info-level logs.
- **Local state:** everything rayfin-local writes goes under the state folder: `<project>/.rayfin-local/`, or `--state-dir`.
  That folder has its own `.gitignore` containing `*`.
- **Tests:** focused tests for the behavior you add.
  Unit tests sit next to the code (`#[cfg(test)]`); integration tests go in `crates/<crate>/tests/`.
  Never test constants or framework behavior.
- **Functions contracts:** use the app-installed `@microsoft/rayfin-tools-common/_internal/services/functions/node` `generateFunctionsContracts` export before compilation.
  Common owns generation, dependency discovery and artifact rollback; the Local bridge only resolves/calls it and sanitizes errors.
  Use the starter's `build:compile` script when available and no explicit build command is configured.
  The existing watcher owns rebuilds; do not introduce a second dev host or CLI generator fallback.
  Older apps retain legacy runtime metadata with an explicit missing-contract warning.
- **Connector provider package:** the combined `@microsoft/rayfin-local` runtime adds `/_internal/connector-bridge` and owns `ws`, preserving the released Node root/server/binary exports and bundling an explicitly supplied source-built executable. The root manifest is private build tooling; direct packing is rejected to avoid JS-only replacement runtimes. Resolve the bridge subpath from the app and pass its absolute path through the existing explicit provider hook; never point new apps at a source checkout or CMR's dependency store. The provider remains local-only, rejects production, and composes an external runtime without owning connector HTTP execution. See `js/README.md`; native signed release archives are unchanged.
- **Comments:** only for non-obvious reasoning.
- **Git:** do not commit; the coordinator commits at milestones.
