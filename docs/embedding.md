# Embedding rayfin-local

This page is the contract between `rayfin-local` and programs that run it for the developer, such as [Fabricator](https://github.com/spatney/rayfin-fabricator).
A host starts `rayfin-local serve --json` as a child process, reads events from its stdout, controls it through a loopback HTTP API, and stops it by closing its stdin.
Contract version: **1**.
Additive changes (new event types, new fields, new endpoints) keep the version; hosts ignore what they don't know.
Anything else bumps it.

## Versions

`rayfin-local version --json` prints one JSON object and exits 0:

```json
{
  "version": "0.2.0",
  "contract": 1,
  "sdk": {
    "supported": ">=1.36.0-0 <1.37.0 || >=2.0.0-0 <2.1.0",
    "tested": "2.0.0",
    "testedVersions": ["1.36.2", "2.0.0"]
  }
}
```

- `contract` is the version of this contract.
- `sdk.supported` is the semver range of `@microsoft/rayfin-*` packages rayfin-local implements, including prereleases of the supported lines.
- `sdk.tested` is the newest SDK fixture version; `sdk.testedVersions` lists every SDK fixture version.

`rayfin-local version` without `--json` prints `rayfin-local 0.2.0`, as `--version` does.

## Starting

```sh
rayfin-local serve --json -C <project> [--state-dir <dir>] [--sign-in-as developer|none|user:<username>] [--open-sign-in] [--token-source host] [--force-schema] [--reset] [--no-functions] [--lazy-functions] [--static [--reuse-build]] [--port N] [--frontend-port N]
```

`--token-source host` gets the user's tokens from the host itself instead of the Azure CLI or the Rayfin CLI ([host token source](#host-token-source)). Builds that don't know it refuse it (exit 2, usage error).

`--lazy-functions` starts the function host (a Node.js process) on the first function call instead of before `ready`, so an app that calls no function runs no Node.js; the first call waits for the package to load (about as long as a start). Hosts that run many apps at once can save a Node.js process per app this way. Builds that don't know the flag refuse it (exit 2, usage error); `serve --help` lists it when it is supported. `--inspect` turns it off: the inspector needs the host from the start.

With `--json`:

- **stdout** carries only events, one JSON object per line (NDJSON, UTF-8, `\n`).
- **stderr** is not part of the contract; hosts may log it.
  Human status lines, the banner and colors are not printed.
- **stdin**: when it reaches end of file (the host closed it, or the host died), `serve` stops gracefully, as on Ctrl+C, and exits 0.
  This holds from the start: closing stdin before `ready` stops the start too.
  Hosts should keep stdin open (a pipe they never write to) while they want the app to run.
- Child output (Vite, the function host, builds) becomes `log` events instead of `[vite]`-style lines.
- The browser is never opened (`--open` is ignored).

The environment configures the rest:

| Variable | Effect |
| --- | --- |
| `RAYFIN_LOCAL_CONTROL_TOKEN` | Turns on the [control API](#control-api); requests must send it as a bearer token. At least 32 characters; shorter values are refused with a fatal `config-invalid` error. An empty value counts as unset. rayfin-local removes it from its environment, so the processes it starts (Vite, the function host, the app's code) don't see it. |
| `RAYFIN_LOCAL_TOKEN_URL` | With `--token-source host`: where the [host token source](#host-token-source) asks the host for tokens, an `http://` URL on loopback (`http://127.0.0.1:<port>/…`, `http://[::1]:<port>/…` or `http://localhost:<port>/…`). Anything else, or a missing value, is a fatal `config-invalid` error. Ignored with other token sources. |
| `RAYFIN_LOCAL_TOKEN_SECRET` | With `--token-source host`: the secret sent to `RAYFIN_LOCAL_TOKEN_URL` as a bearer token. At least 32 characters; shorter or missing values are a fatal `config-invalid` error. rayfin-local removes it from its environment, as `RAYFIN_LOCAL_CONTROL_TOKEN`. |
| `RAYFIN_LOCAL_OPEN_SIGN_IN` | `1` or `true` acts as `--open-sign-in` ([open sign-in](#open-sign-in)); `0`, `false` or empty leave it off. |
| `RAYFIN_LOCAL_LAZY_FUNCTIONS` | `1` or `true` acts as `--lazy-functions`; `0`, `false` or empty leave it off. Builds that don't know it ignore it. |
| `RAYFIN_LOCAL_NODE` | The `node` executable. |
| `RAYFIN_LOCAL_STATE_DIR` | The state folder (the database, stored files, keys, `state.json`, secrets and `serve.lock`) instead of `<project>/.rayfin-local`, for every command; `--state-dir` wins over it. Hosts that keep the project in a synced folder can keep the live state elsewhere on local disk. Paths in this page under `.rayfin-local/` are then under this folder. |
| `RAYFIN_CONFIG_DIR` | The Rayfin CLI's config folder, for the `rayfin` token source (the account a host has signed in). |
| `NO_COLOR` | Ignored with `--json` (there are no colors). |

## Events

Every event has `v` (the contract version), `type` and `time` (RFC 3339, UTC, with milliseconds):

```json
{"v":1,"type":"ready","time":"2026-10-30T03:12:09.512Z", ...}
```

Events in the order a successful start emits them: `starting`, `analysis`, `schema`, `functions` (when the functions service is on), `vite` (unless `--no-frontend` or `--static`), `ready`.
`log`, `warning` and `error` can come at any time.
After `ready`, live changes emit `analysis`, `schema`, `functions`, `vite` and `config-changed` again, and a change that applies is followed by a new `ready`.
The last event is always `stopped`.
A failure before the project is found and read (`project-not-found`, an invalid `rayfin.yml`) emits only `error` and `stopped`.

### `starting`

```json
{"v":1,"type":"starting","time":"…","pid":4242,"version":"0.2.0","project":{"root":"C:\\apps\\notes","name":"notes"}}
```

### `analysis`

The app model was analyzed (at start, and after each live change of the entity sources).
With a data package (`services.data.buildCommand`), its build command runs first, as at start, after changes of its sources or of `services.data`, and for `POST /reload`; a failed build is an `analysis` with `ok: false`.

```json
{"v":1,"type":"analysis","time":"…","ok":true,"sdk":{"version":"2.0.0","supported":true},"entities":["Note","Tag"],"storageFolders":[],"message":null}
```

- `ok: false` with `message` when the analysis failed (a compile error in `rayfin/data`, a failed data build).
  At start this is followed by a fatal `analysis-failed` error; while running, the previous model stays in use.
- `sdk.version` is `null` when the packages aren't installed.
- `entities` is `[]` while `rayfin/data` is empty or missing (a new app): `ok` is `true`, the data API serves no entities, and the first entity added is applied live.

### `schema`

The database was brought up to date with the model, or wasn't.

```json
{"v":1,"type":"schema","time":"…","result":"applied","changes":["added Tag","changed Note"],"losses":[],"message":null,"live":false}
```

| `result` | Meaning |
| --- | --- |
| `unchanged` | Nothing to do (also when `services.data` is off). |
| `applied` | `changes` lists what changed: `added Tag`, `removed Tag` or `changed Note` for each entity (`dialect mssql` when only the dialect changed), then the number of database steps, such as `3 database changes`. With `--force-schema`, `losses` lists the data that was dropped. |
| `refused` | The change would lose data; `losses` lists exactly what (dropped entities or fields that hold values, values that can't be converted, required fields without a default). At start this is followed by a fatal `schema-refused` error; while running (`live: true`), the previous schema stays in use. Apply it with `POST /reload` and `"forceSchema": true`, or restart with `--force-schema` or `--reset`. |
| `failed` | Applying failed; `message` says why. The previous schema stays in use. |

`live` is `true` for changes made while serving.

### `functions`

```json
{"v":1,"type":"functions","time":"…","state":"ready","names":["getBacklog","askAnalyst"],"errors":[],"message":null,"host":"running"}
```

`state` is `building`, `ready`, `failed` (with the build's `errors`, one string per compiler message, and the previous build keeps serving if there was one) or `off` (with the reason in `message`).
With `ready`, `host` is `running` when the function host runs the package, or `idle` with `--lazy-functions` until the first call starts it (`names` are then the `udf.func` functions `runtimemetadata.json` describes). It is `null` with the other states. The call that starts the host is followed by `ready` with `host: "running"`, or by `failed` when the package doesn't load (the call answers 503, as it does without the flag, and the event's `message` has the error); rebuilds and new secret values while it is `idle` emit `ready` with `host: "idle"` again, without starting it.
With `failed`, `names` lists the functions that still run: those of the previous build, or of output the compiler emitted despite the errors (`tsc` does), which is loaded but stays `failed` until a build succeeds.
`serve` starts without a `functions` event when the service is off (`--no-functions`, or `services.functions` disabled in `rayfin.yml`).
Turning `services.functions` off while serving emits `off`; turning it on emits `building`, then `ready` or `failed`.
New secret values restart the function host, which then emits `ready` again.

### `vite`

```json
{"v":1,"type":"vite","time":"…","state":"ready","url":"http://localhost:5173/","version":"8.0.16","message":null}
```

`state` is `ready`, `exited` (it stopped on its own; `message` says how), `restarting` (rayfin-local is starting it again, with backoff) or `failed` (it could not start, or kept exiting; `message` says why).
The URL never changes while `serve` runs: a restarted Vite takes the same port.
After Vite exits, it is started again after 1, 2 and then 5 seconds: `restarting`, then `ready`, or the next `restarting` when that start fails (its `message` says why).
When it stops a fourth time within two minutes (three restarts failed), rayfin-local stops trying and emits `failed`; the backend keeps running, and a restart of `serve` starts Vite again.

### `ready`

Everything started.
Hosts show the app once they see this event.
It comes again after each `config-changed` that applied, with the new features; the URLs stay the same.

```json
{
  "v": 1, "type": "ready", "time": "…",
  "appUrl": "http://localhost:5173/",
  "apiUrl": "http://localhost:7171",
  "embedUrl": "http://localhost:7171/.rayfin-local/portal/embed",
  "portalUrl": "http://localhost:7171/.rayfin-local/portal",
  "dataDir": "C:\\apps\\notes\\.rayfin-local",
  "signInAs": {"kind": "developer"},
  "openSignIn": false,
  "sdk": {"version": "2.0.0", "supported": true},
  "features": {
    "data": {"enabled": true, "entities": ["Note", "Tag"]},
    "functions": {"enabled": true, "names": ["getBacklog"]},
    "storage": {"enabled": false, "folders": []},
    "auth": {"enabled": true, "fabric": true, "password": false},
    "connectors": [
      {"name": "sales", "type": "fabric-semanticmodel", "supported": true},
      {"name": "logs", "type": "kusto", "supported": false}
    ]
  }
}
```

- `appUrl` is `null` with `--no-frontend`; with `--static` it is the backend's origin.
- `embedUrl` is `null` when the app has no Fabric sign-in, or no `appUrl`.
- `signInAs` is the [automatic sign-in](#automatic-sign-in) identity: `{"kind":"developer"}`, `{"kind":"user","username":"ana@example.com"}` or `{"kind":"none"}`.
- `openSignIn` is `true` with [open sign-in](#open-sign-in) (`--open-sign-in`).
- `features.data.enabled` is `false` while the data service is off, or when it was turned on while serving with a schema change that was refused.
- `features.functions.names` are the functions the routes invoke; with `--lazy-functions`, before the first call, those `runtimemetadata.json` describes (the function host isn't running yet).
- `connectors[].supported` is `false` for connector types rayfin-local answers with 501.

### `config-changed`

`rayfin.yml`, `rayfin-local.toml`, the storage folders, the SQL connectors' entities (`rayfin/connectors/`) or the secret values (`.rayfin-local/secrets.json`, the functions' `local.settings.json`) changed while serving.

```json
{"v":1,"type":"config-changed","time":"…","applied":true,"restartRequired":false,"what":["storage","functions"],"message":null}
```

- `what` lists what changed: `auth` (`services.auth`, `[auth]`), `name`, `data`, `functions` (`services.functions`, `[functions]`), `storage` (`services.storage`, the storage folders), `connectors` (the connectors, their entities, `[connectors]`), `secrets` (the declared secrets, their values), `fabric` (`[fabric]`), `telemetry` (`services.telemetry`, `[telemetry]`), and `staticHosting` (`assetAccess`) apply while serving; `frontend` (`services.staticHosting` moving the app, `[frontend]`), `server` (`[server]`) and `tokens` (`[tokens]`) need a restart.
  Settings set by a command-line flag don't count.
- `applied: true`: the services were rebuilt on the same ports, and a new `ready` event follows with the new features.
  The listeners, the database, the users and their sessions, the signing keys and the [sign-in identity](#automatic-sign-in) (unless `[auth] sign_in_as` changed) stay, and so does the [control API](#control-api).
  New secret values restart only the function host.
- `restartRequired: true`: some of the change can't be applied while running (for example the frontend's folder moved); `message` says what.
  Nothing of `rayfin.yml` or `rayfin-local.toml` applied then; `applied` tells whether something else did.
  Hosts restart `serve`.
- A `rayfin.yml` or `rayfin-local.toml` that can't be read emits a `config-invalid` error that isn't fatal, and the previous configuration stays in use.

### `log`

```json
{"v":1,"type":"log","time":"…","source":"vite","level":"info","line":"page reload src/App.tsx"}
```

- `source`: `vite`, `functions` (the function host and its build), `build` (the data package build, and the app's build with `--static`, which doesn't run when `--reuse-build` finds an existing build), or `rayfin-local` (its own logs, including failed requests).
- `level`: `debug`, `info`, `warn` or `error` (child output on stderr is `warn`).
  `debug` lines are emitted only with `--verbose`.

### `warning` and `error`

```json
{"v":1,"type":"error","time":"…","code":"schema-refused","message":"The change would delete data: …","hint":"Restart with --force-schema to apply it, or --reset to start over.","fatal":true,"details":{"losses":["…"]}}
```

`code` is stable; hosts act on it.
`message` and `hint` are for people and may change.
`details` carries the code's structured data, listed below (`{}` for codes without any).
A `fatal` error is followed by `stopped`; other errors leave `serve` running.

| Code | Kind | Meaning, and `details` |
| --- | --- | --- |
| `node-missing` | error | Node.js was not found. |
| `node-too-old` | error | Node.js is older than 20. `details`: `{"version"}`. |
| `project-not-found` | error | No `rayfin/rayfin.yml` in the folder or its parents. |
| `config-invalid` | error | `rayfin.yml`, `rayfin-local.toml`, `.rayfin-local/state.json`, the functions' folder, `package.json` or `local.settings.json`, or the control token is invalid, or `--open-sign-in` was given with a host that isn't loopback (`details`: `{"host"}`). Not fatal when `rayfin.yml` or `rayfin-local.toml` changes while serving: the previous configuration stays in use. |
| `packages-missing` | error | The project's npm packages (or the functions') aren't installed. `details`: `{"dir"}`, the folder to run `npm install` in. For the functions' packages it is not fatal: it comes before their build, which then fails, once they have stayed missing for five seconds (an `npm install` that is still running when the functions start doesn't raise it). |
| `sdk-unsupported` | warning | The app's Rayfin packages are outside `sdk.supported`. `details`: `{"version","supported"}`. |
| `analysis-failed` | error | The model could not be analyzed, or `rayfin-local.toml` refuses it (`[fabric] anonymous_data_access = false` and entities that grant `anonymous`). |
| `schema-refused` | error | See [`schema`](#schema). `details`: `{"losses"}`. |
| `schema-failed` | error | The database could not be updated. |
| `port-in-use` | error | A port set with a flag is busy. `details`: `{"port"}`. |
| `already-serving` | error | Another `serve` runs this project. `details`: `{"pid","appUrl","apiUrl"}` from `.rayfin-local/serve.json`. |
| `vite-failed` | error | Vite could not start (fatal at start; while running, see `vite` events). |
| `functions-build-failed` | warning | The functions' build failed (once per failure; the `functions` event has the compiler's messages). Until a build succeeds, invocations answer 503, or run what the compiler emitted despite the errors. |
| `secret-missing` | warning | A declared secret has no local value. `details`: `{"name"}`. |
| `anonymous-role` | warning | Entities grant the `anonymous` role, which most Fabric tenants refuse. `details`: `{"entities"}`. |
| `connector-unsupported` | warning | A connector's type runs only on Fabric. `details`: `{"name","type"}`. |
| `azure-sign-in` | warning | No Azure token could be had for what needs one: functions' `ctx.Tokens` and connectors; once per audience. `details`: `{"audience","scope"}` (`audience` is `null` for other scopes). The developer identity needs none: without one it signs in as the local developer account, which a `log` line says. |
| `serve-lock-unavailable` | warning | The state folder's file system doesn't support file locks (some network shares), so `serve` runs without the check that keeps a second `serve`, `reset` or `restore` off the folder. `details`: `{"stateDir"}`. |
| `open-sign-in` | warning | [Open sign-in](#open-sign-in) is on, at start. |
| `internal` | error | Anything else. |

### `stopped`

```json
{"v":1,"type":"stopped","time":"…","reason":"stdin-closed","exitCode":0}
```

`reason` is `stdin-closed`, `signal`, `error` (after a fatal error) or `backend-exited`.

### Exit codes

`0` after a graceful stop with `--json`, `1` after an error, `130` after Ctrl+C without `--json`.
A second Ctrl+C while `serve` stops ends it at once, with `130` (and, with `--json`, a `stopped` event with reason `signal` and `exitCode` 130).

## Automatic sign-in

Apps built from Rayfin's templates sign in during development with `rayfinLocalDev({ autoLogin: true })` from `@microsoft/rayfin-local-dev`.
Its page asks the dev server for `GET /.rayfin/dev/session-token`, which on Fabric needs a `rayfin login` session.
Under rayfin-local, the dev server answers that route itself, ahead of `rayfinLocalDev()`, for the **sign-in identity**, without any Entra sign-in in the browser:

| Identity | `--sign-in-as` | Signs the app in as |
| --- | --- | --- |
| `developer` (default) | `developer` | You: your Entra identity from the Azure CLI, the Rayfin CLI's cached sign-in or the [host](#host-token-source) when a token for it comes without a prompt and the backend listens on loopback, else a local account, `developer@example.com`. |
| `user` | `user:<username>` | That local user (created without a password when missing). |
| `none` | `none` | Nobody: the route answers 401 `{"error":"Automatic sign-in is off.","hint":"Use the app's sign-in to sign in."}`. |

`[auth] sign_in_as` in `rayfin-local.toml` sets the identity too (`"developer"`, `"none"` or `"user:<username>"`); `--sign-in-as` wins.
Changing it while `serve` runs switches the identity (a `config-changed` event with `auth` in `what`), unless `--sign-in-as` was given; other live changes keep the identity.
When `developer` finds no Entra identity, it asks again after five minutes, or at once when the identity is set again (`PUT /identity`), for example once the developer signed in to Azure or the host's token endpoint can answer.
It then signs in as the local account without a warning: an info `log` line says "Signing in as the local developer account; sign in with `az login` to preview as yourself", once until the Entra identity is found.
The answer is a session like any other, in the shape `fetchRayfinLocalSessionToken()` expects: `{"accessToken","tokenType","expiresIn","refreshToken","scope"}`.
Failures are `{"error","hint"}`, which the page shows: 403 for requests from other machines or other origins, 404 when the app's auth is off (`services.auth.enabled: false`), 500 when signing in failed.
Changing the identity (through the control API, or `[auth] sign_in_as` while `serve` runs) revokes every local session, so an app that reloads signs in again as the new identity.
The dev server gets the session from the backend's `GET /.rayfin-local/dev/session-token`, which answers only rayfin-local's own dev server: loopback requests that carry a secret of the run, which no page and none of the app's code sees.

### Open sign-in

With `--no-frontend`, a page that another dev server, a test runner or a preview proxy serves has no rayfin-local Vite to sign it in: the backend's route answers it 403.
`--open-sign-in` (or `RAYFIN_LOCAL_OPEN_SIGN_IN=1`) lets it ask the backend itself:

```sh
rayfin-local serve --no-frontend --json                        # session-token: 403
rayfin-local serve --no-frontend --open-sign-in --json         # warning open-sign-in, ready.openSignIn: true
curl http://localhost:7171/.rayfin-local/dev/session-token     # 200 {"accessToken",…,"refreshToken",…}
curl -H "Origin: https://evil.example" http://localhost:7171/.rayfin-local/dev/session-token  # 403
rayfin-local serve --no-frontend --open-sign-in --host 0.0.0.0 # fatal config-invalid: needs a loopback host
```

- `GET /.rayfin-local/dev/session-token` and `GET /.rayfin-local/dev/session-stamp` answer without the run's secret.
  The other checks stay: loopback peers only, no `Origin` other than the backend's own (call it same-origin, or through a proxy that keeps the `Host`), and the backend's `Host` check.
  The answer is the session described above, access and refresh tokens; the page installs it with `signInWithBrokeredToken()`.
- `developer` signs in as `developer@example.com`, never as the developer's Entra user (also for the sign-in page, `POST /token` and `POST /session`); `user` and `none` are unchanged.
- `serve` refuses to start unless it listens on a loopback address (a fatal `config-invalid` error with `details.host`), then emits an `open-sign-in` warning, and `ready` has `openSignIn: true`.
- It works with and without `--no-frontend`; rayfin-local's Vite keeps working as before.
- Without rayfin-local's Vite, nothing removes a stale stored session ([stale sessions](#stale-sessions)): pages should ask again after a 401.
- "Loopback" is every process on this machine, and anything port forwarding makes look local, as for rayfin-local's own dev server route. Functions' `ctx.Tokens` and connectors still use the developer's Azure sign-in.
- `rayfin-local.toml` can't turn it on, so a cloned project can't.

### Sessions for hosts

A host that serves the app's build (`--static`) in its own window has no rayfin-local dev server to sign the page in, and needs no open sign-in: it asks the [control API](#control-api) for the session, `POST /session`, and installs it in the page itself (`signInWithBrokeredToken()`), with the stamp under `rayfin-local:session-stamp`.

```sh
RAYFIN_LOCAL_CONTROL_TOKEN=… RAYFIN_LOCAL_TOKEN_URL=http://127.0.0.1:47123/token RAYFIN_LOCAL_TOKEN_SECRET=… \
  rayfin-local serve --json --static --token-source host
curl -X POST -H "Authorization: Bearer $RAYFIN_LOCAL_CONTROL_TOKEN" -d "{}" \
  http://localhost:7171/.rayfin-local/control/session   # {"accessToken",…,"refreshToken",…,"stamp","user"}
```

- The session is the one the dev server's route gives, for the same sign-in identity; `developer` is the developer's Entra user as described above (with `--token-source host`, the host's user), not `developer@example.com`, unless `--open-sign-in` is on.
- Only the holder of the control token gets it: loopback peers without `Origin`, as for every control route.
- After `PUT /identity` or `POST /data/reset` the session is signed out and the stamp changes: ask again and replace both.
- Builds without the route answer 404 without an `error.code` of `auth-disabled`; `serve --help` lists `host` under `--token-source` when both are supported.

### Stale sessions

The SDK keeps the app's session in the page's `localStorage` (`authStorage: true`), per origin, and trusts it until it expires.
But the dev server's port can serve another app later, and a data reset (`POST /data/reset`, `--reset`) or a new identity signs every local session out, so a stored session can be one the backend no longer accepts.
Before the app's code runs, every page the dev server serves compares the stamp of the backend's sessions, `<appId>:<sessionEpoch>`, with the one stored for its origin (`rayfin-local:session-stamp` in `localStorage`); when they differ, it removes the SDK's stored session (`authSession` and `rayfin_pkce_*`) and keeps the rest of `localStorage`.
The epoch changes whenever every session is signed out, and with a new database.
After `POST /data/reset` or `PUT /identity`, reloading the page is enough: hosts need not clear its storage, and the app signs in again rather than get 401s.
The dev server gets the stamp from the backend's `GET /.rayfin-local/dev/session-stamp`, which answers only it, as the session route does.
`--static` serves the app's build without this.

## Control API

With `RAYFIN_LOCAL_CONTROL_TOKEN` set, the backend serves `{apiUrl}/.rayfin-local/control/*`.

- Only loopback peers are answered; others get 403.
- Every request needs `Authorization: Bearer <RAYFIN_LOCAL_CONTROL_TOKEN>`; otherwise 401.
- Requests with an `Origin` header (from a browser) get 403, and CORS never allows these routes.
  They need no publishable key.
- Bodies are JSON; a route that takes one also takes an empty body, as `{}`.
  Errors are `{"error":{"code","message","hint"}}` with a 4xx or 5xx status; `code` is stable, and is one of `unauthorized` (401), `forbidden` (403), `invalid-request` (400), `invalid-order-by` (400), `user-not-found` (404), `auth-disabled` (404), `entity-not-found` (404), `folder-not-found` (404), `file-not-found` (404), `seed-not-found` (404), `user-exists` (409), `identity-none` (409), `rows-referenced` (409), `config-invalid` (422), `analysis-failed` (422), `seed-invalid` (422), `internal` (500), `starting` (503) and `stopping` (503).
- Without the variable, these routes answer 404.
- Live reload keeps them: they answer, with the same token, after every change it applies.

| Method and path | Body | Answer |
| --- | --- | --- |
| `GET /status` | | The `ready` payload (without `v`, `type`, `time`) plus `"state":"running"`, `"analysis"` (the last `analysis` event), `"schema"` (the last `schema` event), `"functions"` (the last `functions` event) and `"vite"` (the last `vite` event). `signInAs`, `features.data.entities` and `features.functions.names` are as they are now: the identity may have changed since the last `ready`, and changed entities and rebuilt functions apply without a new `ready`. 503 `starting` before `ready`. |
| `GET /identity` | | `{"kind":"developer","user":{…}}`, `{"kind":"user","user":{…}}` or `{"kind":"none","user":null}`. `user` is the [user](#users) the identity signs in as: for `developer`, the account it signed in as last in this run (`null` until first used); for `user`, `null` while that user doesn't exist. |
| `PUT /identity` | `{"kind":"developer"}`, `{"kind":"user","user":"<username or id>","create":true}` or `{"kind":"none"}` | The new identity, as `GET /identity`. Revokes every local session, which the app's page forgets when it loads again ([stale sessions](#stale-sessions)). A missing user is 404 `user-not-found` unless `create` is `true` (default `false`), which creates it without a password. |
| `GET /users` | | `{"users":[user, …]}`, oldest first. |
| `POST /users` | `{"username":"ana@example.com","password":"…"}` (`password` optional: without one the user can only be signed in by rayfin-local: automatic sign-in and `POST /token`) | `user`, 201. 409 `user-exists` when the username exists (usernames are unique without regard to case). |
| `DELETE /users/{username or id}` | | 204. Signs out the user's sessions. 404 `user-not-found`. |
| `POST /token` | `{"user":"<username or id>","create":false}`, or `{"user":null}` (or no body) for the developer identity | `{"accessToken","tokenType":"Bearer","expiresIn","user":user}`: an access token for calls a host makes as that user (`create: true` creates a missing user, without a password). It has no refresh token; changing the identity or deleting the user ends it. |
| `POST /session` | `{}` (or no body) | `{"accessToken","tokenType":"Bearer","expiresIn","refreshToken","scope","stamp","user":user}`: a new session (access and refresh tokens) for the sign-in identity, as `GET /.rayfin-local/dev/session-token` gives the dev server, with the stamp of the backend's sessions (`<appId>:<sessionEpoch>`, as [stale sessions](#stale-sessions)) and the [user](#users) it signs in. For [hosts that sign the app's page in themselves](#sessions-for-hosts). `developer` is the developer's Entra user when a token for it comes without a prompt (also without `--open-sign-in`, which makes it `developer@example.com`). 404 `auth-disabled` when the app's auth is off (`services.auth.enabled: false`), 409 `identity-none` when the identity is `none`, 503 `starting` before `ready`. |
| `GET /entities` | | `{"entities":[{"name":"Note","rows":12}, …]}`, in the model's order; empty when `services.data` is off. |
| `GET /entities/{name}/rows?offset=0&limit=50&orderBy=<field>&desc=false` | | `{"columns":[{"name","type","key":bool}],"rows":[{…}],"total":12}`. Every row, regardless of permissions; values formatted as the data API formats them. `columns` are the entity's fields with their GraphQL type (`UUID`, `String`, `Int`, `Decimal`, `Boolean` or `DateTime`); `key` marks the primary key. Rows are ordered by `orderBy`, then by the primary key. `limit` is 1 to 500 (default 50). 400 for other values or an unknown `orderBy`; 404 `entity-not-found`. |
| `DELETE /entities/{name}/rows` | | `{"deleted":12}`. 409 `rows-referenced` when other entities' rows still refer to them; the message says which, and how many. |
| `POST /data/reset` | | `{"ok":true}`. Deletes every entity's rows, the local users and their sessions, and the stored files, without a restart; the app's page forgets its stored session when it loads again ([stale sessions](#stale-sessions)). The identity stays: a `user` identity's user is created again at its next automatic sign-in. |
| `GET /storage` | | `{"folders":[{"name":"todo-attachments","displayName":"Attachments","files":2,"bytes":5120}, …]}`: the storage folders the app declares (`displayName` is the `@blob` class's name), in the model's order, then any folder the app no longer declares that still holds files (`displayName` `null`), by name. Before the storage service first starts, every folder is empty. |
| `GET /storage/{folder}/files?offset=0&limit=50` | | `{"files":[file, …],"total":2}`: the folder's files in path order, regardless of its rules. A file is what `GET /api/storage/list` lists (`id`, `folder`, `path`, `name`, `size`, `contentType`, `etag`, `createdAt`, `updatedAt`, `lastAccessedAt`, `fields`, and `contentDisposition` and `cacheControl` when set) plus `ownerId`, the `sub` of the user who first uploaded it (`null` for anonymous uploads). `limit` is 1 to 500 (default 50); 400 for other values. 404 `folder-not-found` for a folder neither declared nor holding files. |
| `GET /storage/{folder}/files/{path}` | | The file's bytes, with its `Content-Type`. `path` may be sent in segments (`a/b.png`) or as one escaped segment (`a%2Fb.png`). 404 `file-not-found`. |
| `DELETE /storage/{folder}/files/{path}` | | `{"deleted":1}`. 404 `file-not-found`. |
| `DELETE /storage/{folder}/files` | | `{"deleted":2}`: deletes every file in the folder. Uploads in progress finish as they would. 404 `folder-not-found`. |
| `GET /seed` | | The project's [seed data](seed-data.md), checked against the served model without loading it: `{"exists":true,"entities":[{"name":"Todo","file":"rayfin/seed/data/Todo.json","rows":12}],"storage":[{"folder":"todo-attachments","files":2,"bytes":5120}],"users":["$developer","$user:ana@example.com"],"problems":[problem, …]}`. `exists` is `false` when `rayfin/seed` holds no seed data. [`problems`](#seed-problems) are what the files themselves get wrong; the database's checks (unique values, references between rows) run only when the seed data loads. |
| `POST /seed` | `{"dryRun":false}` | Replaces the local data with the seed data, in one transaction: every entity's rows and every stored file. Users stay, and those the placeholders name are created when missing. Answers `{"dryRun":false,"entities":[{"name":"Todo","rows":12}],"storage":[{"folder":"todo-attachments","files":2}],"users":[{"placeholder":"$developer","user":user}]}`; the app's page shows the new data when it loads again. 404 `seed-not-found` when there is no seed data. 422 `seed-invalid` when the files or the database refuse it, with the error's `problems` (at most 100), and nothing changes. With `"dryRun":true` it changes nothing and creates no user: the rows go in a transaction that rolls back, so it answers what loading would (`users` empty), or the same 422 with the database's problems too. |
| `GET /seed/export` | | The local data as seed data, for hosts to write to `rayfin/seed` (paths are relative to it): `{"data":[{"entity":"Todo","file":"data/Todo.json","rows":[{…}]}],"storage":[{"folder":"todo-attachments","dir":"storage/todo-attachments","manifestFile":"storage/todo-attachments.json","manifest":{…},"files":[{"path":"a/b.pdf","size":5120}]}],"skipped":[{"folder","path","message"}]}`. Only entities with rows and declared folders with files are listed. Rows leave out the `null` values that leaving a field out gives too; user ids become `$developer` (the developer's accounts) or `$user:<username>`, and text that would read as a placeholder gets one more `$`. Write `rows` to `file`, `manifest` to `manifestFile` unless it is `null`, and each file's bytes (`GET /storage/{folder}/files/{path}`) to `{dir}/{path}`. `skipped` lists the stored files left out, with why: a path that isn't a valid file path on every system (Windows' reserved names and characters), one that differs only in case from another file's (on Windows and macOS they'd be one), or one loading would skip (hidden files). Hosts should still check each path before writing it. |
| `POST /reload` | `{"forceSchema":false}` | Reads `rayfin.yml`, `rayfin-local.toml`, the entities, the SQL connectors' entities and the secret values again and applies them now, as after an edit, running the data build command (`services.data.buildCommand`) first, as a start does (`forceSchema`: also a schema change that loses data). Answers `{"schema":<schema event>,"config":<config-changed event or null>}`, the events it also emits; a change that would lose data answers 200 with a `refused` `schema` event. A reload in progress finishes first, and one asked for before `ready` waits for the start. A `rayfin.yml` or `rayfin-local.toml` that can't be read answers 422 `config-invalid`, and entities that can't be built or analyzed 422 `analysis-failed`; what could be read is applied all the same. 503 `stopping` once `serve` stops. |

A <a id="users"></a>**user** is `{"id","username","email","createdAt","signIn":["password","entra"],"developer":bool}`:

- `email` is `null` when the username isn't an email address.
- `createdAt` is RFC 3339, UTC, with milliseconds.
- `signIn` lists how the user signs in: `password`, `entra` (Microsoft Entra ID), or neither for users only rayfin-local signs in.
- `developer` is `true` for your own accounts: `developer@example.com` and Entra users (locally, only you sign in with Entra).

A <a id="seed-problems"></a>**problem** with seed data is `{"file","row","field","message"}`:

- `file` is the file, from the project root (`rayfin/seed/data/Todo.csv`).
- `row` is a JSON array's item (from 1) or a CSV file's line; `null` for a problem with a whole file.
- `field` is the field at fault, or `null`.
- `message` says what is wrong, as a sentence.

## Host token source

A host that signs the user in itself (a desktop app with the operating system's account broker, for example) can hand rayfin-local the user's tokens, so it needs neither the Azure CLI nor the Rayfin CLI:
`serve --token-source host` (or `[tokens] source = "host"` in `rayfin-local.toml`) with `RAYFIN_LOCAL_TOKEN_URL` and `RAYFIN_LOCAL_TOKEN_SECRET` set.
Every token then comes from the host: functions' `ctx.Tokens`, connectors, "Continue as", and the `developer` identity of [automatic sign-in](#automatic-sign-in).
`RAYFIN_LOCAL_TOKEN_<AUDIENCE>` still wins for its audience.

For each scope it needs a token for, rayfin-local asks:

```http
POST <RAYFIN_LOCAL_TOKEN_URL>
Authorization: Bearer <RAYFIN_LOCAL_TOKEN_SECRET>
Content-Type: application/json

{"scope":"https://analysis.windows.net/powerbi/api/.default","tenant":null,"silent":true}
```

- `scope` is one OAuth scope (an audience's, or its `[tokens.scopes]` override); `tenant` is `--tenant` or `[tokens] tenant`, else `null`.
- `silent` is `true` when the token must come without any prompt (the `developer` identity); the host should then answer only from its cache or a silent refresh. With `false` it may prompt, or refuse to.
- The host answers 200 `{"accessToken":"<jwt>","expiresOn":<seconds since the epoch>}`, or a 4xx or 5xx `{"error":"<code>","message":"<text>"}`; `interaction_required` (the user must sign in) and `unavailable` are the codes to use.
  Without `expiresOn`, the token's `exp` claim counts, else five minutes.
- A refusal, a timeout (10 seconds) or an unreachable endpoint is a token that can't be had, as when the Azure CLI isn't signed in: `developer` signs in as `developer@example.com` and asks again after five minutes or a `PUT /identity`, and functions and connectors fail with an `azure-sign-in` warning.
- Tokens are cached in memory per scope and asked for again when they have less than five minutes left.
  Neither the tokens nor the secret are logged.
- The endpoint must be an `http://` URL on loopback, so that the secret and the tokens never leave the machine; the host should check the bearer secret and answer only it.

## Calling the app's backend as a user

Hosts (and the agents they run) call the app's own routes with a token from `POST /token` and the publishable key from `GET {apiUrl}/rayfin.config.json`:

```http
POST {apiUrl}/graphql
Authorization: Bearer <accessToken>
X-Publishable-Key: <publishableKey>
Content-Type: application/json

{"query":"{ notes(first: 5) { items { id title } } }"}
```

The same works for `POST /functions/<name>/invoke`, `POST /connector-invoke/<name>` and `POST /connectors/<name>/graphql`.
Leave out `Authorization` to call as an anonymous user; functions refuse anonymous callers (403 `FUNCTION_ACCESS_DENIED`), as in Fabric.

## Local secret values

`rayfin-local secret set <NAME>` reads the value from stdin when it isn't given as an argument; `secret delete <NAME>` removes it.
`rayfin-local secret list --json` prints `{"secrets":[{"name","declared":true,"description":null,"source":"env"}]}` with `source` one of `env`, `local` (`.rayfin-local/secrets.json`), `settings` (`local.settings.json`) or `none`; values are never printed.
A running `serve` picks up a change made with `secret set` or `secret delete` by itself and restarts only its function host (a `config-changed` event with `"what": ["secrets"]` follows), so hosts don't restart it.

## Backup and restore

```sh
rayfin-local backup <out> --json -C <project> [--state-dir <dir>]
rayfin-local restore <from> --yes --json -C <project> [--state-dir <dir>]
```

A backup is a folder: `manifest.json` (`format` `"rayfin-local-backup"`, `formatVersion` 1, `createdAt`, `rayfinLocalVersion`, `database`, and `files`, each `{"path","size","sha256"}`), `db.sqlite` and `storage/objects/*`.
It holds the app's rows, the local users (password hashes), the schema and the stored files: exactly what `serve --reset` deletes, without sessions, refresh tokens or sign-in codes.
It never holds the signing keys, `state.json`, `secrets.json` or the caches, so hosts can sync or upload it.

- `backup` doesn't take `serve.lock`, so hosts can run it while `serve` runs, as often as every few seconds: it reads one consistent snapshot of the database (SQLite's online backup) without blocking the backend's writes, then copies the stored files the snapshot refers to.
  `<out>` must be missing or empty and outside the state folder; the backup appears there only once complete.
  Without a database yet, it succeeds with `"database": false` and an empty backup.
- `restore` takes `serve.lock`, so it is refused while `serve` runs (stop it first), and needs `--yes` with `--json`.
  It checks every file against the manifest and the database's integrity before it changes anything, then replaces the database and stored files at once and signs every session out.
  The state folder may be new (another machine): keys and `state.json` are created as `serve` would, so the app id differs.
  The next `serve` applies the app's schema to the restored data with the usual rules (a `schema` event, possibly `refused`).

On success they print one object and exit 0:

```json
{"ok":true,"command":"backup","stateDir":"…","path":"…","database":true,"files":3,"bytes":40960,"createdAt":"2026-10-30T03:12:09Z","formatVersion":1}
```

`restore` prints the same fields with `"command":"restore"`, plus `signedOutSessions` (the number of sessions it revoked).
On failure they print `{"ok":false,"error":{"code","message"}}` and exit 1; `code` is stable:

| Code | Meaning |
| --- | --- |
| `project-not-found` | No `rayfin/rayfin.yml` in the folder or its parents. |
| `config-invalid` | The project or the state folder is invalid (such as a `--state-dir` inside `rayfin/`, or with files that aren't rayfin-local's). |
| `already-serving` | `restore` only: `serve` runs on this state folder. |
| `output-not-empty` | `backup` only: `<out>` has files. |
| `output-invalid` | `backup` only: `<out>` is inside the state folder, or not a folder. |
| `storage-changed` | `backup` only: stored files kept disappearing while they were copied; try again. |
| `backup-invalid` | `restore` only: no or unreadable manifest, a file that is missing or doesn't match its hash, or a database that isn't a sound rayfin-local database. |
| `backup-unsupported` | `restore` only: the backup comes from a newer rayfin-local. |
| `internal` | Anything else, such as a disk error. |

Exit code 2 means bad arguments (such as `restore --json` without `--yes`), with clap's message on stderr.

## Doctor

`rayfin-local doctor --json -C <project>` prints `{"ok":true,"checks":[{"id":"node","status":"ok","message":"Node.js 24.13.0 (…)","hint":null}, …]}` and exits 0 when no check failed.
`status` is `ok`, `warn` or `fail`; `id` is one of `node`, `project`, `packages`, `sdk`, `state`, `azure`, `port-backend`, `port-frontend`, each at most once.
A check with several findings (the project's warnings) has the worst status, and the further findings in `hint`, one per line.
`packages`, `sdk` and `state` are left out when the project isn't found.
The `state` check's message names the state folder (`--state-dir`, `RAYFIN_LOCAL_STATE_DIR` or `.rayfin-local/`).
