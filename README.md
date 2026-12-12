# rayfin-local

**Run a Rayfin app and its entire backend on your own machine, with nothing deployed to Fabric.**

[Rayfin](https://rayfin.ai) apps are TypeScript apps whose backend runs on Microsoft Fabric: database, data API, sign-in, functions, connectors and storage.
Even `rayfin dev` keeps that backend in Fabric, so before you can run anything you need a workspace, a capacity and a deployed app backend.

`rayfin-local` runs that backend locally instead.
It answers the same requests as the Fabric backend, so your Rayfin SDK 1.36 or 2.0 app runs unchanged:

```sh
cd my-rayfin-app
npm install
rayfin-local serve
```

```text
  my-rayfin-app is running locally

  App         http://localhost:5173/
  Embedded    http://localhost:7171/.rayfin-local/portal/embed (the app inside a local Fabric frame)
  API         http://localhost:7171
  Entities    2 entities
  Functions   3 functions (askAnalyst, getBacklog, getModelRefreshStatus)
  Connectors  missioncontroltelemetry (fabric-semanticmodel, as you)
  Storage     off (services.storage is disabled in rayfin.yml)
  Data        C:\code\my-rayfin-app\.rayfin-local
  Sign in     Fabric sign-in opens a local page: create any account there, or continue as your Azure identity

  Press Ctrl+C to stop.
```

## Contents

- [Why use it](#why-use-it)
- [How it works](#how-it-works)
- [What works locally](#what-works-locally)
- [Install](#install)
- [Quick start](#quick-start)
- [Signing in](#signing-in)
- [Identity and Azure tokens](#identity-and-azure-tokens)
- [Secrets](#secrets)
- [Local state and reset](#local-state-and-reset)
- [Backup and restore](#backup-and-restore)
- [Seed data](#seed-data)
- [Schema changes](#schema-changes)
- [Live reload](#live-reload)
- [Configuration file](#configuration-file)
- [Commands and flags](#commands-and-flags)
- [Troubleshooting](#troubleshooting)
- [More documentation](#more-documentation)
- [License](#license)
- [Contributing](#contributing)
- [Security](#security)
- [Support](#support)
- [Trademarks](#trademarks)

## Why use it

- **Start without Fabric.** Run a Rayfin app before you have a workspace, a capacity or a deployment.
- **Disposable data.** Each project gets its own SQLite database; start over with `--reset`, or from the project's [seed data](#seed-data) with `--reset --seed`.
- **A fast loop.** Entity changes migrate the database while the app runs, `rayfin.yml` changes apply without a restart, functions rebuild and reload, and Vite hot-reloads the UI.
- **Production code, unmodified.** Your app, the Rayfin SDK, your entity decorators and your functions run as they are; rayfin-local implements the backend side of the SDK's contract.
- **Real cloud data where you want it.** Functions and connectors call real Azure DevOps, Azure AI, Fabric and Power BI APIs and query real Fabric SQL databases, warehouses and Lakehouse SQL endpoints with your own Azure sign-in.
- **Easy end-to-end tests.** One command starts the whole app, and tokens can be fixed with environment variables.

rayfin-local is for local development and testing; deploy with `npx rayfin up` as usual.

## How it works

```mermaid
flowchart LR
  subgraph machine["Your machine"]
    browser["Browser: your app + Rayfin SDK"]
    vite["Your Vite dev server"]
    subgraph backend["rayfin-local backend, http://localhost:7171"]
      auth["Auth and sign-in popup"]
      data["GraphQL data API"]
      fns["Functions"]
      conn["Connectors"]
      store["Storage"]
    end
    sqlite[("SQLite")]
    files[("Local files")]
    host["Node.js function host: your functions"]
  end
  cloud["Azure DevOps, Azure AI, Fabric APIs"]
  pbi["Power BI semantic models"]
  fsql[("Fabric SQL databases, warehouses, SQL endpoints")]

  browser --> vite
  browser --> backend
  vite --> backend
  auth --> sqlite
  data --> sqlite
  store --> files
  fns --> host
  host -- "your az login" --> cloud
  conn -- "your az login" --> pbi
  conn -- "your az login" --> fsql
```

`rayfin-local serve`:

1. Reads `rayfin/rayfin.yml` and analyzes the entities in `rayfin/data` (and SQL connectors' entities in `rayfin/connectors`) with your project's own `@microsoft/rayfin-core`, as the Rayfin CLI does.
   A data package with `services.data.buildCommand` (a workspace layout with `services.data.path`) is built first, as the CLI does.
2. Creates or migrates a SQLite database in `.rayfin-local/`.
3. Starts one backend that answers every route the SDK calls: auth, `/graphql`, functions, connectors and storage, with your `@role` policies enforced.
4. Builds your functions and runs them on a Node.js host with the real `@microsoft/fabric-user-data-functions` package, without Azure Functions Core Tools.
5. Starts your app's own Vite dev server with environment variables that point the SDK at the local backend; your `.env` files are not changed.

[docs/architecture.md](docs/architecture.md) explains the design in depth.

## What works locally

| Rayfin feature | Locally | Notes |
| --- | --- | --- |
| Entities: queries, filters, sorting, pagination, relationships | Yes | DAB-compatible GraphQL over SQLite. |
| Entities: create, update, delete, aggregations | Yes | Each mutation runs in its own transaction. |
| `@role` permissions and row-level policies | Yes | Enforced in SQL, for every query and mutation. |
| Sign-up and sign-in with email and password | Yes | Local users. |
| "Sign in with Fabric" (`ensureSignedInWithFabric`) | Emulated | A local sign-in page: create an account, or continue as your Azure identity. |
| Embedded sign-in (`initEmbeddedAuth`) | Emulated | A local page plays the Fabric host: it frames the app and signs it in. |
| Automatic sign-in in development (`rayfinLocalDev({ autoLogin: true })`) | Emulated | Signs the app in as you, without an Entra prompt, or as a local user you choose. |
| Functions, `ctx.getDataClient()`, secrets | Yes | Rebuilt and reloaded when the sources change. |
| Function connections (`ctx.Tokens.ADO`, `.AzureAI`, `.Fabric`, `.Sql`, `.Storage`) | As you | Tokens for your own Azure account, not the app's identity. |
| `fabric-semanticmodel` connectors | As you | Real Power BI queries with your token. |
| SQL connectors (`fabric-sqldatabase`, `fabric-warehouse`, `fabric-sqlanalytics`) | As you | The real Fabric database, queried and written as you, with your entities' `@role` grants and policies; aggregations don't run yet. See [docs/sql-connectors.md](docs/sql-connectors.md). |
| Storage (`@blob` folders) | Yes | Files on disk, with the folders' rules. |
| Static hosting | Yes | `serve --static` builds the app once and serves it from the backend. |
| `kusto` connectors | No | They answer 501. |
| Passwordless sign-in, email verification, password-reset email | No | |
| GraphQL introspection | No | |

rayfin-local implements the contracts of `@microsoft/rayfin-*` 1.36.x and 2.0.x, including 2.0's `RayfinClient.create()` with explicit auth adapters and service factories.
Compatibility fixtures use the real 1.36.2 and 2.0.0 SDKs, including the Functions worker.
[docs/differences.md](docs/differences.md) lists every difference from Fabric.

## Install

The official release pipeline publishes Windows x64, macOS Apple Silicon and Linux x64 binaries, signed through ESRP (and, for macOS, notarized by Apple) and independently verified before publication.
The signing guarantee applies to new official releases, not the existing unsigned multi-platform `0.2.8` release.
Existing release assets are not retroactively signed.
The [signing runbook](docs/release-signing.md#linux-and-apple-silicon) describes the Linux and macOS signing and the native execution-testing TODOs.

**macOS on Apple Silicon and Linux x64:**

```sh
curl -fsSL https://raw.githubusercontent.com/microsoft/rayfin-local/main/install.sh | sh
```

**Intel macOS and Linux ARM64 (existing unsigned `0.2.8` release):**

```sh
curl -fsSL https://raw.githubusercontent.com/microsoft/rayfin-local/main/install.sh | RAYFIN_LOCAL_VERSION=0.2.8 sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/microsoft/rayfin-local/main/install.ps1 | iex
```

The script downloads the requested [release](https://github.com/microsoft/rayfin-local/releases) (latest when no version is set), checks it against the release's `SHA256SUMS.txt`, and installs the `rayfin-local` binary:

- **macOS and Linux:** into `~/.local/bin`. If that folder isn't on your `PATH`, the script prints the line to add to your shell's profile.
- **Windows:** into `%LOCALAPPDATA%\Programs\rayfin-local`, which it adds to your user `PATH`. Open a new terminal to pick it up there.

Then check it with `rayfin-local --version`.
Run the script again to update.
`RAYFIN_LOCAL_VERSION` installs a given version and `RAYFIN_LOCAL_INSTALL_DIR` picks another folder:

```sh
curl -fsSL https://raw.githubusercontent.com/microsoft/rayfin-local/main/install.sh | RAYFIN_LOCAL_VERSION=0.1.0 sh
```

```powershell
$env:RAYFIN_LOCAL_VERSION = '0.1.0'; irm https://raw.githubusercontent.com/microsoft/rayfin-local/main/install.ps1 | iex
```

| Platform | Release build |
| --- | --- |
| Windows x64 (and Windows on ARM, through emulation) | `x86_64-pc-windows-msvc` |
| macOS on Apple Silicon | `aarch64-apple-darwin` |
| Linux x64 with glibc | `x86_64-unknown-linux-gnu` |
| Intel macOS and Linux ARM64 (existing unsigned `0.2.8` release only) | `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu` |

Intel macOS and Linux ARM64 must pin `RAYFIN_LOCAL_VERSION=0.2.8` as above, or build from source.
The installers check archive checksums; that is not signature verification.
To check a Linux archive's signature, import the release's `microsoft.asc`, confirm its fingerprint is `BC528686B50D79E339D3721CEB3E94ADBE1229CF`, and run `gpg --verify <archive>.sig <archive>`.

Other ways to install:

- **Download** the archive for your platform from the [releases page](https://github.com/microsoft/rayfin-local/releases), check it against `SHA256SUMS.txt` (`sha256sum -c --ignore-missing SHA256SUMS.txt`, or `Get-FileHash` in PowerShell), and put `rayfin-local` on your `PATH`.
  The existing `0.2.8` macOS binaries are not notarized; newer Apple Silicon releases are.
- **From source**, with [Rust](https://rustup.rs) 1.96 or later, for other platforms such as Alpine Linux:
  `cargo install --locked --git https://github.com/microsoft/rayfin-local rayfin-local`.

To uninstall, delete the binary. On Windows, also remove `%LOCALAPPDATA%\Programs\rayfin-local` from your user `PATH`.

### Requirements

- **Node.js 20 or later** on `PATH` (or `RAYFIN_LOCAL_NODE` set to the `node` executable).
  rayfin-local runs your project's own packages with it: `@microsoft/rayfin-core`, `vite`, `typescript` and your functions.
- **Your project's npm packages:** run `npm install` in the project, and in `rayfin/functions` when it has its own `package.json`.
- **Optional: a signed-in Azure CLI (`az login`) or Rayfin CLI (`npx rayfin login`)**, for functions that use `ctx.Tokens`, for connectors, and for "Continue as" on the sign-in page.
  SQL connectors also need your account to have access to their Fabric items, and TCP port 1433 open to Fabric.

## Quick start

```sh
cd my-rayfin-app
npm install
rayfin-local doctor   # optional: checks Node.js, packages, Azure sign-in and ports
rayfin-local serve
```

Open the **App** URL from the banner and sign in (see [Signing in](#signing-in)).
Output from Vite, your functions and builds is prefixed with `[vite]`, `[fn]` and `[build]`.
Press Ctrl+C to stop everything.

Other ways to run it:

```sh
rayfin-local serve --static                # build the app once and serve it from the backend
rayfin-local serve --static --reuse-build  # serve the app's existing build; build it only if there is none
rayfin-local serve --no-frontend           # only the backend, for your own dev server or tests
rayfin-local serve --no-frontend --open-sign-in  # ...and let your dev server's pages sign in automatically
rayfin-local serve -C path/to/app          # a project other than the current directory
rayfin-local serve --reset                 # start from an empty database
rayfin-local serve --reset --seed          # start from the project's seed data (rayfin/seed)
rayfin-local serve --json                  # for programs: JSON events on stdout, stops when stdin closes
```

Programs that run rayfin-local for the developer, such as [Fabricator](https://github.com/spatney/rayfin-fabricator), use `serve --json`; [docs/embedding.md](docs/embedding.md) is their contract.

`--static` enforces `services.staticHosting.assetAccess: protected` on all app assets and
runtime config. Vite remains an unprotected development surface and warns when protection is
requested. Telemetry uses `[telemetry] application_insights_connection_string` in
`rayfin-local.toml`, delivered only when `services.telemetry.enabled` is true.
[Hosting and runtime config](docs/hosting.md) describes sign-in, defaults, and local differences.

### The backend's routes

The backend has one origin, `http://localhost:7171` by default.
Its port is remembered per project; when it is busy, rayfin-local takes the next free one.

| Path | What it serves |
| --- | --- |
| `/rayfin.config.json` | The app's config: `serviceMode: "fabric"`, `apiUrl`, `publishableKey`, workspace, item and tenant ids, `portalUrl`, and optional `applicationInsightsConnectionString`. |
| `/api/auth/v1/*` | Auth: sign-up, sign-in, refresh tokens, sign-out. |
| `/.well-known/jwks.json` | The public keys that verify access tokens. |
| `/api/projectRuntimeSettings` | The auth settings from `rayfin.yml`. |
| `/graphql` | The data API. |
| `/functions/<name>/invoke` | Your functions. |
| `/connector-invoke/<name>` | Your semantic-model connectors. |
| `/connectors/<name>/graphql` | Your SQL connectors' entities. |
| `/api/storage/*` | Storage. |
| `/.rayfin-local/portal` | The local "Sign in with Fabric" page. |
| `/.rayfin-local/portal/embed` | The local Fabric host, for apps that sign in embedded. |
| `/.rayfin-local/health` | `{"ok":true}` once the backend is up. |
| `/.rayfin-local/dev/session-token`, `/.rayfin-local/dev/session-stamp` | Automatic sign-in, and the stamp of the sessions the backend accepts, for rayfin-local's own dev server only; with `--open-sign-in`, for any page or program on this machine (see [Pages your own dev server serves](#pages-your-own-dev-server-serves)). |
| `/.rayfin-local/control/*` | The control API, for programs that run rayfin-local, with `RAYFIN_LOCAL_CONTROL_TOKEN` (see [docs/embedding.md](docs/embedding.md#control-api)). |

As on Fabric, `/api/*`, `/graphql`, `/functions/*`, `/connector-invoke/*` and `/connectors/*` need an `X-Publishable-Key` header; the local key is in `/rayfin.config.json`.

The app runs on its own Vite dev server, with your `vite.config` and plugins, on `RAYFIN_PUBLIC_FRONTEND_PORT` from `rayfin/.env` (default 5173).
rayfin-local starts Vite itself, never `npm run dev`, which may call `rayfin up` or `rayfin dev`.

## Signing in

Users are local: they live in `.rayfin-local/db.sqlite`, not in Entra ID.

The data API exposes the built-in, read-only `User` entity: `users { items { Id Email } }` and `user_by_pk(Id: "...")`.
Every authenticated user can read every row; anonymous access and mutations are not granted.
Relationships to `User` navigate normally and enforce real foreign keys to `Users.Id`.
Locally, account creation and email changes update this system table atomically, and startup backfills existing accounts before app schema migrations.
This population is a local convenience, not a promise about Fabric sign-in populating its mirrored table.
`Email` uses the account email, or the username when absent, bounded to 255 characters.
Deleting an auth account retains its mirrored row so existing app references remain valid.

- **Automatic sign-in.** Apps from Rayfin's templates sign themselves in during development (`rayfinLocalDev({ autoLogin: true })` in their Vite config).
  rayfin-local's dev server answers them itself, without opening any Entra sign-in, as the **sign-in identity** that `--sign-in-as` (or `[auth] sign_in_as` in `rayfin-local.toml`) sets:
  - `developer` (the default): you, as your own Entra user when `az login`, the Rayfin CLI's login or the [host token source](docs/embedding.md#host-token-source) has a token without a prompt and the backend listens on loopback, else a local account, `developer@example.com`.
  - `user:<username>`: that local user, created without a password when missing.
  - `none`: nobody, so the app offers its own sign-in, which opens the local sign-in page.

  Each page forgets the session the SDK stored for its origin when the backend no longer accepts it: another app's that ran on the same port, or one that `--reset` or a new sign-in identity signed out.
- **"Sign in with Fabric".** `ensureSignedInWithFabric` opens rayfin-local's sign-in page in the popup instead of the Fabric portal.
  As Fabric signs in whoever is signed in to it, the page signs in as the sign-in identity without asking, and closes, when it's opened on localhost, so an app without automatic sign-in still needs no password: you, or the local user `user:<username>` names.
  With `none`, you can sign in there with a local user, create one, or choose your own account, shown at the top with your name and email ("Continue as &lt;you&gt;"), to sign in as your own Entra user (the account of your `az` or Rayfin CLI login).
  "Continue as" is offered only when the backend listens on a loopback address.
- **Email and password.** The app's own sign-up and sign-in work as on Fabric.
  One local convenience: a password sign-in for an email that has no account creates the account (a wrong password for an existing account is still refused).
  Many app templates sign in to a local backend with a fixed development account (`MockAuthService`) and fall back to sign-up when it doesn't exist yet.
  Turn this off with `[auth] auto_create_users = false` in `rayfin-local.toml`.
- **Apps that sign in only inside Fabric** (`initEmbeddedAuth`, which does nothing outside a Fabric frame) need the **Embedded** URL from the banner, `http://localhost:7171/.rayfin-local/portal/embed`.
  That page plays Fabric's role: sign in there once, and it shows the app in a frame and signs it in, as Fabric does.
  Its bar has **Reload app** and **Switch user**.
- **The `email` claim** is set only when the username is an email address; "Continue as" sets it to your user principal name.
  Policies that compare `claims.email` need such a user.

`rayfin-local users` lists, adds and deletes local users and resets their passwords.

### Pages your own dev server serves

With `--no-frontend`, no rayfin-local Vite runs, so a page your own dev server, test runner or preview proxy serves can't sign in automatically: the backend's `GET /.rayfin-local/dev/session-token` answers only rayfin-local's Vite, which holds a secret of the run, and refuses everything else with 403.
`--open-sign-in` (or `RAYFIN_LOCAL_OPEN_SIGN_IN=1`) opens it:

```sh
rayfin-local serve --no-frontend --open-sign-in
curl http://localhost:7171/.rayfin-local/dev/session-token   # {"accessToken", "refreshToken", ...}
```

- It answers any request from this machine without a foreign `Origin` (the page must call it on the backend's own origin, for example through a proxy that keeps the `Host`), with a session (access and refresh tokens) for the sign-in identity, which the page installs with `signInWithBrokeredToken()`.
  `/.rayfin-local/dev/session-stamp` opens likewise.
  Without rayfin-local's Vite nothing removes a stale stored session, so pages should sign in again after a 401.
- The `developer` identity then always signs in as `developer@example.com`, never as your Entra user; `user:<username>` and `none` are unchanged.
- `serve` refuses to start unless it listens on a loopback `--host`, and warns that it is on.
- "This machine" is any process on it, and anything that reaches it through port forwarding; the same holds for rayfin-local's own Vite route today.
  Functions' `ctx.Tokens` and connectors still use your Azure sign-in.
- It is a command-line flag and environment variable only: `rayfin-local.toml` can't turn it on, so a cloned project can't open it.

## Identity and Azure tokens

Deployed, functions get tokens for the app's identity, and connectors run as the app (`auth: application`) or as the signed-in user (`auth: delegated`).
Locally, all of them run as **you, the developer**:

- `ctx.Tokens.<Audience>` in functions (`Sql`, `Storage`, `Fabric`, `AzureAI`, `ADO`) holds a token for your account.
- `fabric-semanticmodel` connectors query Power BI with your token (the app user must still be signed in).
- SQL connectors find their Fabric item with your `Fabric` token and sign in to its database with your `Sql` token, even for `auth: application` connectors; your entities' `@role` grants and policies still apply to the app's signed-in user.

A function or query can therefore reach exactly what your account can reach.

`--token-source` (or `[tokens] source` in `rayfin-local.toml`) chooses where tokens come from:

| Source | Tokens from |
| --- | --- |
| `auto` (default) | The Azure CLI, then the Rayfin CLI's login. When Power BI turns down the Azure CLI's token for a semantic-model query, the Rayfin CLI's sign-in gets one instead (the first time, it may open a browser window to sign in or consent), and Power BI tokens come from it from then on. |
| `az` | `az account get-access-token --scope <scope>`: run `az login` first. |
| `rayfin` | The Rayfin CLI's login, through the project's `@microsoft/rayfin-cli/_internal/auth`: run `npx rayfin login` first. It may open a browser window to sign in. |
| `host` | The program that runs rayfin-local (a desktop host): `POST` to its loopback endpoint `RAYFIN_LOCAL_TOKEN_URL` with the secret `RAYFIN_LOCAL_TOKEN_SECRET`. Needs neither CLI. See [docs/embedding.md](docs/embedding.md#host-token-source). |

`RAYFIN_LOCAL_TOKEN_<AUDIENCE>` overrides every source for one audience: `SQL`, `STORAGE`, `FABRIC`, `AZUREAI`, `ADO` or `POWERBI`.
It is meant for tests and CI; the token is used as given.

Each audience has a default scope, which `[tokens.scopes]` in `rayfin-local.toml` can override:

| Audience | Default scope |
| --- | --- |
| `Sql` (functions, SQL connectors) | `https://database.windows.net/.default` |
| `Storage` | `https://storage.azure.com/.default` |
| `Fabric` (functions, finding SQL connectors' databases) | `https://api.fabric.microsoft.com/.default` |
| `AzureAI` | `https://ai.azure.com/.default` |
| `ADO` | `499b84ac-1321-427f-aa17-267ca6975798/.default` |
| `PowerBI` (connectors, "Continue as") | `https://analysis.windows.net/powerbi/api/.default` |

`--tenant` (or `[tokens] tenant`) picks the Entra tenant; the default is your login's.
rayfin-local caches tokens in memory and never logs them.

## Secrets

Functions read the secrets declared in `rayfin.yml` as `ctx.Secrets.<NAME>`.
Locally, a secret's value comes from the environment, from `.rayfin-local/secrets.json`, or from the `Values` of `rayfin/functions/local.settings.json`, in that order.
`rayfin-local secret set`, `secret list` and `secret delete` manage `.rayfin-local/secrets.json`, which is never committed.
A running `serve` picks up a changed value there or in `local.settings.json` by itself, and restarts only its function host with it.

## Local state and reset

rayfin-local keeps its state in `.rayfin-local/` at the project root.
The folder has its own `.gitignore` (`*`), so none of it is committed.
Outside it, rayfin-local writes only build output: what your build commands produce (such as `dist/`) and the functions' `runtimemetadata.json`, which `rayfin dev` also generates.

| Path | Holds |
| --- | --- |
| `db.sqlite` | The app's data, users and sessions. |
| `keys/` | Token and storage signing keys. |
| `storage/` | Uploaded files. |
| `cache/` | Analysis output (the entities' and the SQL connectors'), where SQL connectors' databases are (`cache/connectors/`), and the helper scripts rayfin-local runs with Node.js. |
| `state.json` | The local app id, publishable key, workspace, item and tenant ids, and the last ports. |
| `secrets.json` | Local secret values. |
| `serve.lock`, `serve.json` | Keep a second `serve` (or a `reset` or `restore`) off the project while one runs. |

- `rayfin-local serve --reset` starts from an empty database: it deletes `db.sqlite` (data, users and sessions) and `storage/`, and keeps the rest.
- `rayfin-local reset` deletes the whole folder after asking (`--yes` skips the question).
  With `--state-dir`, it deletes only rayfin-local's own files in the folder, and the folder when nothing else is left.

### Another state folder

`--state-dir <DIR>` (or `RAYFIN_LOCAL_STATE_DIR`) keeps the state in `DIR` instead, for every command; it is created when missing.
Use it to keep live data out of a synced or shared project folder.
A relative path is relative to the project for `--state-dir`, and to the current directory for the environment variable; the flag wins over the variable.

- The folder can't be the project folder, one of its parents, or inside `rayfin/`.
  It must be empty, missing, or already hold rayfin-local state, so a typo can't mix the state with your files.
- It gets a `.gitignore` (`*`) only when it is inside the project or a git working tree, where its keys and secrets could otherwise be committed; anywhere else rayfin-local writes nothing but the state.
- The compiled entities (`cache/`) go there too; they still load the project's packages from its `node_modules`.
- `serve` takes `serve.lock` before it creates or reads `state.json`, so two first runs agree on one app id and publishable key.
  On a file system without file locks (some network shares), `serve` still runs but warns (`serve-lock-unavailable`): nothing then stops a second `serve` on the same folder.

## Backup and restore

```sh
rayfin-local backup <OUT> [--json]               # copy the data into the new folder OUT
rayfin-local restore <FROM> [--yes] [--json]     # replace the data with a backup's
```

A backup holds exactly what `serve --reset` deletes: the database (the app's rows, the local users, the schema and the stored files' records) and the stored files, with a `manifest.json` of their sizes and SHA-256 hashes.
Sessions, refresh tokens and sign-in codes are left out, as are the signing keys, `state.json`, `secrets.json` and `cache/`: a backup holds no secrets beyond the users' password hashes.

- `backup` runs whether or not `serve` does, without stopping or slowing it: it copies a consistent snapshot of the database (SQLite's online backup), then the files the snapshot refers to.
  `OUT` must be new or empty and outside the state folder; the backup is written next to it and renamed into place, so a failed backup leaves nothing behind.
  Without a database yet, it writes an empty backup (`"database": false`) and creates none.
- `restore` refuses while `serve` runs the project, and when the backup's files don't match its manifest or it comes from a newer rayfin-local; your data stays as it was.
  Otherwise it asks before replacing existing data (`--yes` skips the question), checks the backup's database, and swaps the database and `storage/` in at once.
  Everyone is signed out: the sessions and access tokens issued before stop working, and pages forget their stored sessions.
  Keys, `state.json` and secrets stay; into a new state folder, `restore` creates them as `serve` would.
  Restoring an empty backup is the same as `serve --reset`, which leaves access tokens already issued valid until they expire.
- A backup from an older app schema is brought up to date by the next `serve`, with the usual [schema change](#schema-changes) rules.

With `--json`, both print one JSON object: `{"ok":true,"command":"backup","stateDir","path","database","files","bytes","createdAt","formatVersion"}` (`restore` adds `"signedOutSessions"`), or `{"ok":false,"error":{"code","message"}}`.
They exit with 0 when done, 1 when they fail or refuse, and 2 for bad arguments; [docs/embedding.md](docs/embedding.md#backup-and-restore) lists the codes.

## Seed data

A project can declare rows and files for local development in `rayfin/seed`, so that everyone who opens it starts from the same data:

```text
rayfin/seed/data/Todo.json                   [{"title": "Buy milk", "user_id": "$developer"}]
rayfin/seed/data/Category.csv                a header row of field names, then a row per line
rayfin/seed/storage/todo-attachments/a.pdf   a storage folder's files
```

- `$developer` and `$user:<username>` stand for a user's id, so rows can belong to whoever previews the app, or to test users, which are created as needed.
- `rayfin-local serve --seed` replaces the local data with the seed data once the backend is up: every entity's rows and every stored file, in one go, and only when all of it is valid.
- Programs that run rayfin-local load it, check it and export the local data as seed data through the control API.

[docs/seed-data.md](docs/seed-data.md) describes the format.

## Schema changes

Each time `serve` starts, and whenever an entity source changes while it runs (the files in `rayfin/data` and `rayfin/storage`, the files they import, and the tsconfig files), rayfin-local analyzes your entities and brings the SQLite tables up to date.

A new app can start with an empty (or missing) `rayfin/data` folder: `serve` warns that there are no entities yet, serves a data API without entities, and applies the first entity as soon as you add it.
In a workspace layout, where `services.data.path` names a data package whose `package.json` `exports` (or `main`) the entities, the analysis imports the package's build output.
`serve` runs `services.data.buildCommand` in that package before it analyzes, at every start and whenever the sources of the package (or of the workspace packages its output imports) change, with the output prefixed with `[build]`; a failed build stops `serve`, or keeps the previous schema while it runs.
Rebuilding the package yourself also counts as a change.

- Changes that lose no data apply automatically: new entities, new optional fields, fields with a default, longer text, new indexes.
- Changes that would lose data are refused with a list of exactly what would be lost: dropped entities or fields that hold values, values that can't be converted to a new type, required fields without a default.
  Restart with `serve --force-schema` to apply them anyway (a `serve` started with it also applies them as you edit), or `serve --reset` to start over.

`rayfin-local schema` prints the app model and the SQLite schema derived from `rayfin/data`.

The system `Users` table is separate from app schema migrations; app entities cannot redefine it.
With `services.data.allowIntrospection: true`, standard GraphQL `__schema` and `__type(name:)` introspection reflects the served schema, including `User`.
Introspection remains disabled by default (`HC0046`); `__typename` always works.

## Live reload

While `serve` runs, it applies these changes in place, on the same ports, so the app's URLs don't change:

| You change | What happens |
| --- | --- |
| The entities (`rayfin/data`, the files they import, the tsconfig files) | The database and the data API move to the new model (see [Schema changes](#schema-changes)). |
| `rayfin.yml`: `services` (`auth`, `data`, `functions`, `storage`), `connectors`, `secrets`, `name` | The services whose settings changed are rebuilt: turned on or off, or started again with the new settings. Users, sessions, data, signing keys and the sign-in identity stay. |
| The storage folders (`rayfin/storage`) | The storage service is rebuilt with the new folders. |
| The SQL connectors' entities (`rayfin/connectors/<name>/`, `metadata.json`) | They are analyzed again, and the connectors' routes rebuilt. |
| A secret's value (`secret set`, `secret delete`, `local.settings.json`) | Only the function host restarts, with the new values. |
| `rayfin-local.toml`: `[auth]`, `[fabric]`, `[connectors]`, `[functions]` | As for `rayfin.yml`. A new `[auth] sign_in_as` (unless you passed `--sign-in-as`) signs every session out, so the app signs in again as the new identity. |

`serve` prints what it applied, with the banner's rows that changed.
A `rayfin.yml` or `rayfin-local.toml` that can't be read is reported, and the previous configuration stays in use until it is fixed.
Programs that run rayfin-local can also apply all of these on request, with the control API's `POST /reload` (see [docs/embedding.md](docs/embedding.md#control-api)).

Some changes need a restart, and `serve` says so: moving the app's frontend (`services.staticHosting.path` or `root`, and with `--static` how it is built), and `[server]`, `[frontend]` and `[tokens]` in `rayfin-local.toml`.

When the Vite dev server stops by itself, `serve` starts it again on the same port, after 1, 2 and then 5 seconds.
After a fourth stop within two minutes it gives up and says so; the backend keeps running.

## Configuration file

An optional `rayfin-local.toml` at the project root holds rayfin-local's own settings.
Every key is optional, unknown keys are errors, and command-line flags win over the file.

```toml
[server]
port = 7171             # --port
host = "127.0.0.1"      # --host

[frontend]
port = 5175             # --frontend-port

[tokens]
source = "auto"         # --token-source: "auto" | "az" | "rayfin" | "host"
tenant = "contoso.onmicrosoft.com"   # --tenant

[tokens.scopes]         # audience = OAuth scope
AzureAI = "https://cognitiveservices.azure.com/.default"

[connectors]
powerbi_base_url = "https://api.powerbi.com"   # for mocks and sovereign clouds

[functions]
inspect_port = 9229     # --inspect
lazy = true             # --lazy-functions

[auth]
auto_create_users = true   # a password sign-in to an unknown email creates the account
sign_in_as = "developer"   # --sign-in-as: "developer" | "none" | "user:<username>"

[fabric]
anonymous_data_access = true   # false: act like a tenant without anonymous data access
```

A port set by a flag or in this file must be free, or `serve` stops with an error; remembered and default ports move to the next free one.

Fabric accepts the `anonymous` role (`@anonymous()`, `@role('anonymous', ...)`) only when a tenant administrator turns on **Enable anonymous data access for Fabric Apps (Preview)**, which is off by default.
rayfin-local allows it and warns when your entities use it.
With `anonymous_data_access = false`, `serve` refuses such entities, as `rayfin up` does on a tenant without the setting, and answers requests without a token with Fabric's 401.

## Commands and flags

| Command | What it does |
| --- | --- |
| `rayfin-local serve` | Start the local backend and the app. |
| `rayfin-local doctor [--json]` | Check Node.js, installed packages, Azure and Rayfin sign-in, and ports. |
| `rayfin-local schema` | Print the app model and the SQLite schema derived from `rayfin/data`. |
| `rayfin-local reset [--yes]` | Delete `.rayfin-local/`: database, users, keys, stored files and secrets. |
| `rayfin-local backup <OUT> [--json]` | Copy the data (database and stored files, without sessions) into a new folder. See [Backup and restore](#backup-and-restore). |
| `rayfin-local restore <FROM> [--yes] [--json]` | Replace the data with a backup's, and sign everyone out. |
| `rayfin-local users list\|add\|delete\|reset-password` | Manage local users. |
| `rayfin-local secret set\|list\|delete` | Manage local secret values (`.rayfin-local/secrets.json`); `secret list --json` prints them as JSON (never the values). |
| `rayfin-local version [--json]` | Print the version; with `--json`, also the version of the host contract and the Rayfin SDK versions it supports. |

`rayfin-local <command> --help` shows each command's arguments.
Every command takes these options:

| Option | Meaning |
| --- | --- |
| `-C, --project <DIR>` | The project to use. Default: the current directory, or the nearest parent with `rayfin/rayfin.yml`. |
| `--state-dir <DIR>` | Where to keep the local state. Default: `RAYFIN_LOCAL_STATE_DIR`, else `.rayfin-local/` in the project. See [Another state folder](#another-state-folder). |
| `-v, --verbose` | Show rayfin-local's debug logs. `RUST_LOG` replaces the default log filters. |

`serve` flags:

| Flag | Meaning |
| --- | --- |
| `--port <PORT>` | Backend port. Default: `[server] port`, else this project's last port, else 7171. |
| `--frontend-port <PORT>` | Vite port. Default: `[frontend] port`, else `RAYFIN_PUBLIC_FRONTEND_PORT` from `rayfin/.env`, else 5173. |
| `--static` | Build the app once and serve it from the backend instead of running Vite. |
| `--reuse-build` | With `--static`, serve the app's existing build instead of building it again; builds when there is none. |
| `--no-frontend` | Run only the backend. |
| `--no-functions` | Don't build or run the functions. |
| `--host <HOST>` | Interface to listen on. Default: `[server] host`, else `127.0.0.1`. **Anything but loopback exposes your Azure identity** to the network, through functions and connectors. With `0.0.0.0` or `::` the app's URLs still point at `localhost`, so to use the app from another device pass this machine's LAN address instead. |
| `--token-source <auto\|az\|rayfin\|host>` | Where Azure tokens come from. Default: `[tokens] source`, else `auto`. `host` asks the program that runs rayfin-local (`RAYFIN_LOCAL_TOKEN_URL`). |
| `--tenant <TENANT>` | Entra tenant for tokens. Default: your login's tenant. |
| `--sign-in-as <WHO>` | Who apps that sign in automatically sign in as: `developer` (you), `user:<username>` (a local user) or `none`. Default: `[auth] sign_in_as`, else `developer`. See [Signing in](#signing-in). |
| `--open-sign-in` | Let pages another dev server or proxy serves sign in automatically: the backend's automatic sign-in answers any request from this machine on its own origin, and `developer` signs in as `developer@example.com`. Needs a loopback `--host`. Also `RAYFIN_LOCAL_OPEN_SIGN_IN=1`. See [Pages your own dev server serves](#pages-your-own-dev-server-serves). |
| `--force-schema` | Apply schema changes that lose data. |
| `--reset` | Start from an empty database: delete the database and stored files (keeps ports, keys and secrets). |
| `--seed` | Replace the local data with the project's [seed data](#seed-data) once the backend is up. Users stay; with `--reset`, only the seed's are there. |
| `--inspect[=PORT]` | Start the function host with the Node.js inspector, on port 9229 by default. |
| `--lazy-functions` | Start the function host (Node.js) on the first function call instead of at start, so an app that calls no function runs no Node.js; the first call waits for it to load. The functions are still built, watched and listed from `runtimemetadata.json`. Default: `[functions] lazy`. Also `RAYFIN_LOCAL_LAZY_FUNCTIONS=1`. Off with `--inspect`, whose inspector needs the host from the start. |
| `--open` | Open the app in the browser once it is ready. |
| `--json` | For programs that run rayfin-local: events as JSON lines on stdout instead of the human output, and a graceful stop when stdin closes. [docs/embedding.md](docs/embedding.md) is the contract. |

### Environment variables

| Variable | Effect |
| --- | --- |
| `RAYFIN_LOCAL_NODE` | The `node` executable to use instead of the one on `PATH`. |
| `RAYFIN_LOCAL_STATE_DIR` | The state folder, as `--state-dir` (relative to the current directory). |
| `RAYFIN_LOCAL_TOKEN_<AUDIENCE>` | A fixed token for one audience (see [Identity and Azure tokens](#identity-and-azure-tokens)). |
| `RAYFIN_LOCAL_TOKEN_URL`, `RAYFIN_LOCAL_TOKEN_SECRET` | The endpoint (`http://` on loopback) and secret (at least 32 characters) of `--token-source host` (see [docs/embedding.md](docs/embedding.md#host-token-source)). |
| `RAYFIN_LOCAL_CONTROL_TOKEN` | Turns on the control API for programs that run rayfin-local; at least 32 characters (see [docs/embedding.md](docs/embedding.md#control-api)). |
| `RAYFIN_LOCAL_OPEN_SIGN_IN` | `1` or `true` acts as `serve --open-sign-in`; `0`, `false` or empty leave it off. |
| `RAYFIN_LOCAL_LAZY_FUNCTIONS` | `1` or `true` acts as `serve --lazy-functions`; `0`, `false` or empty leave it off. |
| `RAYFIN_ENV_FILE` | The env file to read instead of `rayfin/.env`, as for the Rayfin CLI. |
| `RUST_LOG` | Log filters, such as `rl_graphql=debug`. |
| `NO_COLOR` | Turn off colored output. |

## Troubleshooting

Run `rayfin-local doctor` first: it checks what `serve` needs and says what to fix.

- **Windows: "Access is denied" when you run `rayfin-local`, or the installer warns that Windows refused to start it.**
  On managed devices, Microsoft Defender's attack surface reduction rules can block new, unsigned programs downloaded from the internet, depending on the program that starts them (in our tests: blocked from `cmd` and sometimes Windows PowerShell 5.1, allowed from PowerShell 7).
  Run it from PowerShell 7 (`pwsh`), or build it on your machine instead: `cargo install --locked --git https://github.com/microsoft/rayfin-local rayfin-local`.

- **"Node.js was not found" or "Node.js … is too old".**
  Install Node.js 20 or later from <https://nodejs.org>, or set `RAYFIN_LOCAL_NODE` to a `node` executable.
- **"@microsoft/rayfin-core is not installed".**
  Run `npm install` in the project; rayfin-local uses the project's own packages.
- **"Port … is already in use".**
  A port you set with a flag or in `rayfin-local.toml` is taken: stop the program using it, or pick another port.
  Ports you didn't set move to the next free one by themselves.
- **Sign-in does nothing, or fails without a message.**
  Look at `serve`'s output for the failed request, and check that the app was opened from the **App** URL in the banner, not from an old dev server or a deployed URL.
- **"Couldn't sign you in automatically".**
  The sign-in identity is `none`, or signing in failed and the message says why.
  Sign in with the app's button, or restart with `--sign-in-as developer`.
- **Azure sign-in errors, or "No token available for audience …" from a function.**
  Run `az login` (with `--tenant <tenant>` for another tenant), or sign in with the Rayfin CLI (`npx rayfin login`) and use `--token-source rayfin`.
  A function still runs without a token; reading `ctx.Tokens.<Audience>` throws, and `serve` logs why the token is missing.
- **Consent errors (`AADSTS65001`).**
  The Azure CLI's app is not consented for that resource in your tenant.
  Use the Rayfin CLI's login (`--token-source rayfin`, or `source = "rayfin"` under `[tokens]`), or override the audience's scope under `[tokens.scopes]`.
- **A semantic-model query fails with 401: "Power BI turned down your sign-in".**
  Power BI refused the token, often because the Rayfin CLI can't query Power BI for you until you consent once; `npx rayfin login` doesn't ask for that.
  With the `auto` token source, rayfin-local asks the Rayfin CLI for a token itself, and the first time it may open a browser window to sign in or consent: finish it there.
  Otherwise, run `npx rayfin connector invoke <connector> executeQuery --file query.json` once in a terminal in the project folder, with `{"query": "EVALUATE {1}"}` in `query.json`, and finish signing in in the browser it opens; or ask a tenant administrator to consent to the Rayfin CLI app (`2f844663-8e82-4a34-8b65-09d9d14b0fb6`) for Power BI Service.
  If it still fails, check that your account can query the model (Build permission) in the model's tenant.
- **"… is not a supported SDK".**
  rayfin-local implements the wire contracts of `@microsoft/rayfin-*` 1.36.x and 2.0.x, including their prereleases; with another version, behavior may differ from Fabric.
  Before 1.36, `@microsoft/rayfin-core` can't describe database policies to rayfin-local, so apps with `@role` policies fail to analyze: upgrade the app's packages to a supported SDK line.
- **"Cannot find type definition file for …" (TS2688) when the entities are analyzed.**
  TypeScript also loads the `@types` packages in the `node_modules` of every parent folder; set `"types"` (or `"typeRoots"`) in `rayfin/tsconfig.json`, or remove the stray folder the message names.
- **"rayfin-local serve is already running this project".**
  Only one `serve` runs a project at a time; the message gives the other one's process id and URLs.
  Use it, or stop it (Ctrl+C in its terminal) and start again.
- **A schema change is refused.**
  The message lists the data the change would lose; restart with `--force-schema` to accept that, or `--reset` to start over.
- **The app says it must be opened in Fabric** (for example "Can't open this app outside Fabric").
  It signs in only inside a Fabric frame: open the banner's **Embedded** URL (`/.rayfin-local/portal/embed` on the backend) instead of the App URL.
- **"Continue as" (your own account) is missing from the sign-in page.**
  It needs a loopback `--host` and a token from `az login` or the Rayfin CLI's login.
- **A SQL connector's queries fail.**
  The error's message (also in `serve`'s output) says what to do: run `az login`, check `config.workspaceId` and `config.itemId` in `rayfin.yml`, ask the item's owner for access for your account (rayfin-local connects as you, even for `auth: application` connectors), or open TCP port 1433 to Fabric.
  `DatabaseOperationFailed` with an `extensions.detail` such as `Invalid column name …` means an entity file no longer matches its table: regenerate it from a fresh `metadata.json` (`rayfin connector remove`, then `connector add`).
  [docs/sql-connectors.md](docs/sql-connectors.md#when-it-fails) lists the failures.

## More documentation

- [Architecture](docs/architecture.md): how rayfin-local works, its design principles, crates and request flows.
- [SQL connectors](docs/sql-connectors.md): Category A connectors locally, their contract, schema, database and identity.
- [Seed data](docs/seed-data.md): the rows and files a project declares in `rayfin/seed` for local development.
- [Differences from Fabric](docs/differences.md): what is supported, what differs and what is missing, per SDK surface.
- [Embedding](docs/embedding.md): the contract for programs that run rayfin-local, such as Fabricator: `serve --json` events, error codes, exit codes and the control API.
- [Development](docs/development.md): building, testing and releasing rayfin-local.

## License

[MIT](LICENSE).

## Contributing

This project welcomes contributions and suggestions.  Most contributions require you to agree to a
Contributor License Agreement (CLA) declaring that you have the right to, and actually do, grant us
the rights to use your contribution. For details, visit [Contributor License Agreements](https://cla.opensource.microsoft.com).

When you submit a pull request, a CLA bot will automatically determine whether you need to provide
a CLA and decorate the PR appropriately (e.g., status check, comment). Simply follow the instructions
provided by the bot. You will only need to do this once across all repos using our CLA.

This project has adopted the [Microsoft Open Source Code of Conduct](https://opensource.microsoft.com/codeofconduct/).
For more information see the [Code of Conduct FAQ](https://opensource.microsoft.com/codeofconduct/faq/) or
contact [opencode@microsoft.com](mailto:opencode@microsoft.com) with any additional questions or comments.
See [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) for additional resources.

## Security

**Please do not report security vulnerabilities through public GitHub issues.**
See [SECURITY.md](SECURITY.md) for Microsoft's security reporting guidance.

## Support

See [SUPPORT.md](SUPPORT.md) for information about filing issues and getting help.

## Trademarks

This project may contain trademarks or logos for projects, products, or services. Authorized use of Microsoft
trademarks or logos is subject to and must follow
[Microsoft's Trademark & Brand Guidelines](https://www.microsoft.com/legal/intellectualproperty/trademarks/usage/general).
Use of Microsoft trademarks or logos in modified versions of this project must not cause confusion or imply Microsoft sponsorship.
Any use of third-party trademarks or logos are subject to those third-party's policies.
