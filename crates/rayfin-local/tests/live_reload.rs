//! Live reload of the built binary (`serve --json`) on a copy of the fixture app: `rayfin.yml`
//! edits applied on the same ports, a data package built before its entities are analyzed again,
//! new secret values restarting only the function host, the Vite dev server started again after
//! it is killed (still signing the app in), and a host's control API and automatic sign-in across
//! changes, with `POST /reload`, and its seed data checked against the entities served now.
//!
//! They need Node.js and the fixture's npm packages (`npm ci` in `tests/fixtures/apps/basic` and
//! in its `rayfin/functions`); without them they print a note and pass.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

/// How long a step may take: a start, or a change that rebuilds the functions.
const STEP: Duration = Duration::from_secs(240);
/// `RAYFIN_LOCAL_CONTROL_TOKEN` for the runs a host controls.
const CONTROL_TOKEN: &str = "0123456789abcdef0123456789abcdef-live-reload-test";

fn rayfin_local() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rayfin-local"))
}

fn fixture_dir() -> PathBuf {
    let dir = ["..", "..", "tests", "fixtures", "apps", "basic"]
        .iter()
        .fold(PathBuf::from(env!("CARGO_MANIFEST_DIR")), |dir, part| {
            dir.join(part)
        });
    std::path::absolute(dir).unwrap()
}

/// Vite caches what it bundles in `node_modules/.vite`, which every copy shares through its
/// link: the tests that run Vite take turns.
static VITE: Mutex<()> = Mutex::new(());

fn vite_turn() -> MutexGuard<'static, ()> {
    VITE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A copy of the fixture app in a temporary folder, its `node_modules` linked to the fixture's.
struct App {
    dir: tempfile::TempDir,
    links: Vec<PathBuf>,
}

impl App {
    /// `None` (with a note) when Node.js or the fixture's packages are missing.
    fn copy() -> Option<Self> {
        let fixture = fixture_dir();
        let installed = [
            "node_modules/@microsoft/rayfin-core",
            "node_modules/vite",
            "rayfin/functions/node_modules/@microsoft/fabric-user-data-functions",
        ]
        .iter()
        .all(|package| fixture.join(package).join("package.json").is_file());
        if !installed {
            rl_test_support::skip(format_args!(
                "the fixture's packages are not installed (run `npm ci` in {0} and in \
                 {0}/rayfin/functions)",
                fixture.display()
            ));
            return None;
        }
        if Command::new("node").arg("--version").output().is_err() {
            rl_test_support::skip("Node.js is not on PATH");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&fixture, dir.path());
        let mut app = Self {
            dir,
            links: Vec::new(),
        };
        for modules in [
            &["node_modules"][..],
            &["rayfin", "functions", "node_modules"],
        ] {
            let at = |root: &Path| {
                modules
                    .iter()
                    .fold(root.to_owned(), |dir, part| dir.join(part))
            };
            let link = at(app.path());
            link_dir(&at(&fixture), &link);
            app.links.push(link);
        }
        Some(app)
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn config_path(&self) -> PathBuf {
        self.path().join("rayfin").join("rayfin.yml")
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.config_path())
            .unwrap()
            .replace("\r\n", "\n")
    }

    /// Replaces each `from` (which must be there) with its `to` in `rayfin.yml`, in one write.
    fn edit_config(&self, edits: &[(&str, &str)]) {
        let mut config = self.config();
        for (from, to) in edits {
            assert!(config.contains(from), "{from:?} is not in:\n{config}");
            config = config.replacen(from, to, 1);
        }
        std::fs::write(self.config_path(), config).unwrap();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // The links go first, so that deleting the copy never reaches the fixture's packages.
        for link in &self.links {
            if std::fs::remove_dir(link).is_err() {
                let _ = std::fs::remove_file(link);
            }
        }
    }
}

/// Copies the fixture without what its runs leave (packages, state, build output).
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(name.as_ref(), "node_modules" | ".rayfin-local" | "dist")
            || name.ends_with(".tsbuildinfo")
        {
            continue;
        }
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    // A junction needs no privilege, unlike a symbolic link.
    let status = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "could not link {}", link.display());
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// A `serve --json` that runs until stdin ends, its events read as they come.
struct Serve {
    child: Child,
    events: Receiver<Value>,
    stderr: Receiver<String>,
    seen: Vec<Value>,
}

impl Serve {
    fn start(project: &Path, args: &[&str]) -> Self {
        Self::start_with(project, args, &[])
    }

    /// [`Serve::start`] for a host: with the control API on ([`CONTROL_TOKEN`]), and a Power BI
    /// token that is no user's, so that the developer identity is the local developer account.
    fn start_hosted(project: &Path, args: &[&str]) -> Self {
        let env = [
            ("RAYFIN_LOCAL_CONTROL_TOKEN", CONTROL_TOKEN),
            ("RAYFIN_LOCAL_TOKEN_POWERBI", "not-a-user-token"),
        ];
        Self::start_with(project, args, &env)
    }

    fn start_with(project: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut child = rayfin_local()
            .args(["serve", "--json", "-C"])
            .arg(project)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (events_tx, events) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                let event = serde_json::from_str(&line)
                    .unwrap_or_else(|err| panic!("not a JSON line ({err}): {line}"));
                if events_tx.send(event).is_err() {
                    break;
                }
            }
        });
        let (stderr_tx, stderr) = mpsc::channel();
        let mut errors = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = errors.read_to_string(&mut text);
            let _ = stderr_tx.send(text);
        });
        Self {
            child,
            events,
            stderr,
            seen: Vec::new(),
        }
    }

    /// The events until one `wanted` accepts (included), which is returned.
    fn until(&mut self, what: &str, limit: Duration, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(event) = self.events.recv_timeout(left) else {
                panic!("no {what} in {limit:?}:\n{}", self.report());
            };
            self.seen.push(event.clone());
            if wanted(&event) {
                return event;
            }
            if event["type"] == "stopped" || event["fatal"] == true {
                panic!("stopped before {what}:\n{}", self.report());
            }
        }
    }

    /// The events until one of type `kind`, which is returned.
    fn next(&mut self, kind: &str) -> Value {
        self.until(&format!("`{kind}` event"), STEP, |event| {
            event["type"] == kind
        })
    }

    /// The events seen since `from` (an index in `seen`) of type `kind`.
    fn seen_since(&self, from: usize, kind: &str) -> Vec<&Value> {
        self.seen[from..]
            .iter()
            .filter(|event| event["type"] == kind)
            .collect()
    }

    /// Closes stdin, then waits for the exit.
    fn close_stdin(&mut self) -> ExitStatus {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("rayfin-local did not exit:\n{}", self.report());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn report(&self) -> String {
        let events: Vec<String> = self.seen.iter().map(Value::to_string).collect();
        let stderr = self
            .stderr
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or_default();
        format!("events:\n{}\nstderr:\n{stderr}", events.join("\n"))
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An HTTP/1.1 request over plain TCP: the status and the body.
fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String) {
    let rest = url.strip_prefix("http://").unwrap();
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut stream = TcpStream::connect(authority).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut head = format!(
        "{method} /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    write!(stream, "{head}\r\n{body}").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// The app's publishable key, from `/rayfin.config.json`.
fn publishable_key(api_url: &str) -> String {
    let (status, body) = request("GET", &format!("{api_url}/rayfin.config.json"), &[], None);
    assert_eq!(status, 200, "{body}");
    let config: Value = serde_json::from_str(&body).unwrap();
    config["publishableKey"].as_str().unwrap().to_owned()
}

/// Invokes function `name` as a signed-in user, as Fabric requires: the status and the envelope's
/// `output`.
fn invoke(api_url: &str, key: &str, name: &str) -> (u16, Value) {
    let grant = json!({
        "grantType": "password",
        "email": "invoker@example.test",
        "password": "correct horse",
    });
    let url = format!("{api_url}/api/auth/v1/token");
    let (status, body) = request("POST", &url, &[("X-Publishable-Key", key)], Some(&grant));
    assert_eq!(status, 200, "{body}");
    let session: Value = serde_json::from_str(&body).unwrap();
    let bearer = format!("{} {}", "Bearer", session["accessToken"].as_str().unwrap());
    let (status, body) = request(
        "POST",
        &format!("{api_url}/functions/{name}/invoke"),
        &[("X-Publishable-Key", key), ("Authorization", &bearer)],
        Some(&json!({})),
    );
    let envelope: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, envelope["output"].clone())
}

/// A call to the control API, as a host makes it: the status and the JSON answer.
fn control(api_url: &str, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let url = format!("{api_url}/.rayfin-local/control{path}");
    let bearer = format!("Bearer {CONTROL_TOKEN}");
    let (status, body) = request(method, &url, &[("Authorization", &bearer)], body);
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// Automatic sign-in, as the app's page asks the dev server at `app_url` for it: the status and
/// the session.
fn sign_in(app_url: &str) -> (u16, Value) {
    let url = format!(
        "{}/.rayfin/dev/session-token",
        app_url.trim_end_matches('/')
    );
    let (status, body) = request("GET", &url, &[("Accept", "application/json")], None);
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// The claims of an access token.
fn claims(token: &Value) -> Value {
    let payload = token.as_str().unwrap().split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
}

/// A GraphQL query to the data API with `token`: the status and the answer.
fn graphql(api_url: &str, key: &str, token: &str, query: &str) -> (u16, Value) {
    let bearer = format!("Bearer {token}");
    let headers = [
        ("X-Publishable-Key", key),
        ("Authorization", bearer.as_str()),
    ];
    let query = json!({ "query": query });
    let url = format!("{api_url}/graphql");
    let (status, body) = request("POST", &url, &headers, Some(&query));
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// The entities `GET /status` says the data API serves.
fn served_entities(api_url: &str) -> Vec<Value> {
    let (status, now) = control(api_url, "GET", "/status", None);
    assert_eq!(status, 200, "{now}");
    now["features"]["data"]["entities"]
        .as_array()
        .unwrap()
        .clone()
}

/// Every process: its id, its parent's and its command line.
fn processes() -> Vec<(u32, u32, String)> {
    let output = if cfg!(windows) {
        let list = "Get-CimInstance Win32_Process | ForEach-Object { \
                    \"$($_.ProcessId) $($_.ParentProcessId) $($_.CommandLine)\" }";
        Command::new("powershell")
            .args(["-NoProfile", "-Command", list])
            .output()
    } else {
        Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,args="])
            .output()
    }
    .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            // `ps` pads its columns, so fields can be separated by more than one space.
            let line = line.trim_start();
            let (pid, rest) = line.split_once(char::is_whitespace)?;
            let rest = rest.trim_start();
            let (parent, command) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            Some((
                pid.parse().ok()?,
                parent.parse().ok()?,
                command.trim().to_owned(),
            ))
        })
        .collect()
}

/// The processes `pid` started (and those they started) whose command line contains `text`.
fn started_by(pid: u32, text: &str) -> Vec<u32> {
    let all = processes();
    let mut found = Vec::new();
    let mut parents = vec![pid];
    while let Some(parent) = parents.pop() {
        for (child, of, command) in &all {
            if *of == parent && *child != parent {
                parents.push(*child);
                if command.contains(text) {
                    found.push(*child);
                }
            }
        }
    }
    found
}

/// The one process `pid` started whose command line contains `text`, once there is just one
/// other than `previous` (a replaced process may take a moment to exit).
fn replaced(pid: u32, text: &str, previous: u32) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let found = started_by(pid, text);
        match found.as_slice() {
            [one] if *one != previous => return *one,
            _ if Instant::now() > deadline => {
                panic!("expected one `{text}` process other than {previous}: {found:?}")
            }
            _ => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// Kills process `pid` (and the processes it started) at once.
fn kill(pid: u32) {
    let status = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .status()
    } else {
        Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
    }
    .unwrap();
    assert!(status.success(), "could not kill {pid}");
}

#[test]
fn rayfin_yml_changes_apply_on_the_same_ports() {
    let Some(app) = App::copy() else {
        return;
    };
    let mut serve = Serve::start(app.path(), &["--no-frontend", "--port", "0"]);
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let features = &ready["features"];
    assert_eq!(features["storage"]["enabled"], true, "{ready}");
    assert_eq!(features["auth"]["password"], true, "{ready}");
    let key = publishable_key(&api_url);
    let storage_list = format!("{api_url}/api/storage/list");
    let key_header = [("X-Publishable-Key", key.as_str())];
    assert_ne!(request("GET", &storage_list, &key_header, None).0, 404);
    assert_eq!(invoke(&api_url, &key, "ping"), (200, json!("pong")));

    app.edit_config(&[(
        "  storage:\n    enabled: true",
        "  storage:\n    enabled: false",
    )]);
    let changed = serve.next("config-changed");
    assert_eq!(changed["applied"], true, "{changed}");
    assert_eq!(changed["restartRequired"], false, "{changed}");
    assert_eq!(changed["what"], json!(["storage"]), "{changed}");
    let ready = serve.next("ready");
    assert_eq!(ready["apiUrl"], api_url.as_str());
    assert_eq!(ready["features"]["storage"]["enabled"], false, "{ready}");
    assert_eq!(request("GET", &storage_list, &key_header, None).0, 404);

    // The data API goes, then comes back over the same tables.
    let graphql = |api_url: &str| {
        let query = json!({ "query": "{ __typename }" });
        request(
            "POST",
            &format!("{api_url}/graphql"),
            &key_header,
            Some(&query),
        )
        .0
    };
    assert_eq!(graphql(&api_url), 200);
    app.edit_config(&[("  data:\n    enabled: true", "  data:\n    enabled: false")]);
    let changed = serve.next("config-changed");
    assert_eq!(changed["what"], json!(["data"]), "{changed}");
    let ready = serve.next("ready");
    assert_eq!(ready["features"]["data"]["enabled"], false, "{ready}");
    assert_eq!(graphql(&api_url), 404);
    app.edit_config(&[("  data:\n    enabled: false", "  data:\n    enabled: true")]);
    let from = serve.seen.len();
    let changed = serve.next("config-changed");
    assert_eq!(changed["what"], json!(["data"]), "{changed}");
    let schema = serve.seen_since(from, "schema");
    assert_eq!(
        schema.last().map(|event| &event["result"]),
        Some(&json!("unchanged"))
    );
    let ready = serve.next("ready");
    let entities = ready["features"]["data"]["entities"].as_array().unwrap();
    assert!(entities.contains(&json!("Todo")), "{ready}");
    assert_eq!(graphql(&api_url), 200);

    app.edit_config(&[
        (
            "  functions:\n    enabled: true",
            "  functions:\n    enabled: false",
        ),
        (
            "    password:\n      enabled: true",
            "    password:\n      enabled: false",
        ),
    ]);
    let from = serve.seen.len();
    let changed = serve.next("config-changed");
    assert_eq!(changed["what"], json!(["auth", "functions"]), "{changed}");
    let off = serve.seen_since(from, "functions");
    assert_eq!(off.last().map(|event| &event["state"]), Some(&json!("off")));
    let ready = serve.next("ready");
    assert_eq!(ready["apiUrl"], api_url.as_str());
    assert_eq!(ready["features"]["functions"]["enabled"], false, "{ready}");
    assert_eq!(ready["features"]["auth"]["password"], false, "{ready}");
    assert_eq!(invoke(&api_url, &key, "ping").0, 404);
    let (status, settings) = request(
        "GET",
        &format!("{api_url}/api/projectRuntimeSettings"),
        &[],
        None,
    );
    assert_eq!(status, 200, "{settings}");
    let settings: Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(
        settings["serviceSettings"]["auth"]["password"],
        json!({ "enabled": false })
    );

    app.edit_config(&[(
        "  functions:\n    enabled: false",
        "  functions:\n    enabled: true",
    )]);
    let from = serve.seen.len();
    let changed = serve.next("config-changed");
    assert_eq!(changed["what"], json!(["functions"]), "{changed}");
    let built = serve.seen_since(from, "functions");
    assert_eq!(
        built.last().map(|event| &event["state"]),
        Some(&json!("ready"))
    );
    let ready = serve.next("ready");
    assert_eq!(ready["apiUrl"], api_url.as_str());
    let names = &ready["features"]["functions"]["names"];
    assert!(
        names.as_array().unwrap().contains(&json!("ping")),
        "{ready}"
    );
    assert_eq!(invoke(&api_url, &key, "ping"), (200, json!("pong")));

    // Settings that can't change while serving ask for a restart, and apply nothing.
    std::fs::write(
        app.path().join("rayfin-local.toml"),
        "[tokens]\nsource = \"az\"\n",
    )
    .unwrap();
    let changed = serve.next("config-changed");
    assert_eq!(changed["applied"], false, "{changed}");
    assert_eq!(changed["restartRequired"], true, "{changed}");
    assert_eq!(changed["what"], json!(["tokens"]), "{changed}");
    assert!(
        changed["message"].as_str().unwrap().contains("[tokens]"),
        "{changed}"
    );

    // A configuration that can't be read leaves the previous one in use.
    std::fs::write(app.config_path(), "services: [\n").unwrap();
    let error = serve.until("a `config-invalid` error", STEP, |event| {
        event["type"] == "error"
    });
    assert_eq!(error["code"], "config-invalid", "{error}");
    assert_eq!(error["fatal"], false, "{error}");
    assert_eq!(invoke(&api_url, &key, "ping"), (200, json!("pong")));

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn new_secret_values_restart_only_the_function_host() {
    let Some(app) = App::copy() else {
        return;
    };
    let mut serve = Serve::start(app.path(), &["--no-frontend", "--port", "0"]);
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let key = publishable_key(&api_url);
    let fixture_value = json!({ "matchesFixture": true, "length": 18 });
    assert_eq!(invoke(&api_url, &key, "secretInfo"), (200, fixture_value));
    let hosts = started_by(serve.child.id(), "function-host");
    assert_eq!(hosts.len(), 1, "{hosts:?}");

    let mut set = rayfin_local()
        .args(["secret", "set", "GREETING_SECRET", "-C"])
        .arg(app.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    set.stdin.take().unwrap().write_all(b"rotated\n").unwrap();
    let output = set.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("rotated"),
        "the value was printed"
    );

    let from = serve.seen.len();
    let changed = serve.next("config-changed");
    assert_eq!(changed["applied"], true, "{changed}");
    assert_eq!(changed["what"], json!(["secrets"]), "{changed}");
    let restarted = serve.seen_since(from, "functions");
    assert_eq!(
        restarted.last().map(|event| &event["state"]),
        Some(&json!("ready")),
        "{}",
        serve.report()
    );
    let ready = serve.next("ready");
    assert_eq!(ready["apiUrl"], api_url.as_str());
    assert!(
        !serve
            .seen
            .iter()
            .any(|event| event.to_string().contains("rotated"))
    );
    assert_eq!(
        invoke(&api_url, &key, "secretInfo"),
        (200, json!({ "matchesFixture": false, "length": 7 }))
    );
    replaced(serve.child.id(), "function-host", hosts[0]);

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn lazy_functions_start_the_function_host_on_the_first_call() {
    let Some(app) = App::copy() else {
        return;
    };
    let mut serve = Serve::start(
        app.path(),
        &["--no-frontend", "--port", "0", "--lazy-functions"],
    );
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let key = publishable_key(&api_url);
    let names = ready["features"]["functions"]["names"].as_array().unwrap();
    assert!(names.contains(&json!("secretInfo")), "{ready}");
    let idle = serve.seen_since(0, "functions");
    let idle = idle.last().unwrap();
    assert_eq!(idle["state"], "ready", "{idle}");
    assert_eq!(idle["host"], "idle", "{idle}");
    assert!(started_by(serve.child.id(), "function-host").is_empty());

    let fixture_value = json!({ "matchesFixture": true, "length": 18 });
    assert_eq!(invoke(&api_url, &key, "secretInfo"), (200, fixture_value));
    let running = serve.next("functions");
    assert_eq!(running["state"], "ready", "{running}");
    assert_eq!(running["host"], "running", "{running}");
    assert_eq!(started_by(serve.child.id(), "function-host").len(), 1);

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn vite_starts_again_on_its_port_after_it_is_killed() {
    let Some(app) = App::copy() else {
        return;
    };
    let _vite = vite_turn();
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--port", "0", "--frontend-port", "0"],
    );
    let ready = serve.next("ready");
    let app_url = ready["appUrl"].as_str().unwrap().to_owned();
    assert_eq!(request("GET", &app_url, &[], None).0, 200);
    let vite = started_by(serve.child.id(), "vite-dev");
    assert_eq!(vite.len(), 1, "{vite:?}");

    kill(vite[0]);
    let vite_state = |state: &'static str| {
        move |event: &Value| event["type"] == "vite" && event["state"] == state
    };
    let exited = serve.until("Vite's exit", STEP, vite_state("exited"));
    assert_eq!(exited["url"], app_url.as_str());
    serve.until("Vite's restart", STEP, vite_state("restarting"));
    let back = serve.until("Vite back", STEP, vite_state("ready"));
    assert_eq!(back["url"], app_url.as_str(), "{back}");
    assert_eq!(request("GET", &app_url, &[], None).0, 200);
    replaced(serve.child.id(), "vite-dev", vite[0]);
    // It still signs the app in automatically.
    let (status, session) = sign_in(&app_url);
    assert_eq!(status, 200, "{session}");
    assert_eq!(
        claims(&session["accessToken"])["email"],
        "developer@example.com"
    );

    // A change to rayfin.yml keeps the app's URL too.
    app.edit_config(&[(
        "  storage:\n    enabled: true",
        "  storage:\n    enabled: false",
    )]);
    serve.next("config-changed");
    let changed = serve.next("ready");
    assert_eq!(changed["appUrl"], app_url.as_str(), "{changed}");
    assert_eq!(changed["apiUrl"], ready["apiUrl"], "{changed}");

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn the_control_api_and_the_sign_in_identity_outlive_changes() {
    let Some(app) = App::copy() else {
        return;
    };
    let _vite = vite_turn();
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--port", "0", "--frontend-port", "0"],
    );
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let app_url = ready["appUrl"].as_str().unwrap().to_owned();
    let as_ana = json!({ "kind": "user", "user": "ana@example.com", "create": true });
    let (status, identity) = control(&api_url, "PUT", "/identity", Some(&as_ana));
    assert_eq!(status, 200, "{identity}");
    let ana = identity["user"]["id"].clone();
    let (status, session) = sign_in(&app_url);
    assert_eq!(status, 200, "{session}");
    assert_eq!(claims(&session["accessToken"])["sub"], ana);

    // The auth service takes new settings in place, and the backend's router is replaced.
    app.edit_config(&[
        (
            "    password:\n      enabled: true",
            "    password:\n      enabled: false",
        ),
        (
            "  storage:\n    enabled: true",
            "  storage:\n    enabled: false",
        ),
    ]);
    let changed = serve.next("config-changed");
    assert_eq!(changed["what"], json!(["auth", "storage"]), "{changed}");
    let ready = serve.next("ready");
    let as_ana = json!({ "kind": "user", "username": "ana@example.com" });
    assert_eq!(ready["signInAs"], as_ana, "{ready}");
    let (status, now) = control(&api_url, "GET", "/status", None);
    assert_eq!(status, 200, "{now}");
    assert_eq!(now["signInAs"], as_ana, "{now}");
    assert_eq!(now["features"]["auth"]["password"], false, "{now}");
    assert_eq!(now["features"]["storage"]["enabled"], false, "{now}");
    let (status, identity) = control(&api_url, "GET", "/identity", None);
    assert_eq!((status, &identity["user"]["id"]), (200, &ana), "{identity}");
    let (status, session) = sign_in(&app_url);
    assert_eq!(status, 200, "{session}");
    assert_eq!(claims(&session["accessToken"])["sub"], ana);

    let (status, reloaded) = control(&api_url, "POST", "/reload", Some(&json!({})));
    assert_eq!(status, 200, "{reloaded}");
    assert_eq!(reloaded["schema"]["result"], "unchanged", "{reloaded}");
    assert_eq!(reloaded["config"], Value::Null, "{reloaded}");
    let (status, session) = sign_in(&app_url);
    assert_eq!(status, 200, "{session}");
    assert_eq!(claims(&session["accessToken"])["sub"], ana);

    // A rayfin.yml that can't be read: the reload fails, and the previous configuration stays.
    std::fs::write(app.config_path(), "services: [\n").unwrap();
    let (status, invalid) = control(&api_url, "POST", "/reload", None);
    assert_eq!(status, 422, "{invalid}");
    assert_eq!(invalid["error"]["code"], "config-invalid", "{invalid}");
    let (status, session) = sign_in(&app_url);
    assert_eq!(status, 200, "{session}");

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

/// An entity with no data yet.
const LABEL: &str = "\
import { entity, role, uuid, text } from '@microsoft/rayfin-core';

@entity()
@role('authenticated', ['create', 'read', 'update', 'delete'])
export class Label {
  @uuid() id!: string;
  @text({ max: 50 }) name!: string;
}
";

#[test]
fn storage_checks_are_config_invalid_at_startup() {
    let Some(app) = App::copy() else {
        return;
    };
    let source = app
        .path()
        .join("rayfin")
        .join("storage")
        .join("Attachments.ts");
    let valid = std::fs::read_to_string(&source).unwrap();
    assert!(valid.contains("item.team_id.neq('')"));
    std::fs::write(
        &source,
        valid.replace("item.team_id.neq('')", "item.team_id.neq(null)"),
    )
    .unwrap();
    let mut serve = Serve::start(
        app.path(),
        &["--no-functions", "--no-frontend", "--port", "0"],
    );
    let error = serve.next("error");
    assert_eq!(error["code"], "config-invalid", "{error}");
    assert_eq!(error["fatal"], true, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("todo-attachments") && message.contains("rule[0]"),
        "{message}"
    );
    assert!(message.contains("rayfin up"), "{message}");
    assert_eq!(serve.close_stdin().code(), Some(1), "{}", serve.report());
}

#[test]
fn invalid_storage_reload_keeps_the_previous_rules_and_recovers() {
    let Some(app) = App::copy() else {
        return;
    };
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--no-frontend", "--port", "0"],
    );
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let key = publishable_key(&api_url);
    let (status, token) = control(&api_url, "POST", "/token", None);
    assert_eq!(status, 200, "{token}");
    let bearer = format!("Bearer {}", token["accessToken"].as_str().unwrap());
    let headers = [
        ("X-Publishable-Key", key.as_str()),
        ("Authorization", bearer.as_str()),
    ];
    let list_url = format!("{api_url}/api/storage/list?folder=todo-attachments");
    assert_eq!(request("GET", &list_url, &headers, None).0, 200);

    let source = app
        .path()
        .join("rayfin")
        .join("storage")
        .join("Attachments.ts");
    let valid = std::fs::read_to_string(&source).unwrap();
    std::fs::write(
        &source,
        valid.replace("item.team_id.neq('')", "item.team_id.neq(null)"),
    )
    .unwrap();
    let (status, error) = control(&api_url, "POST", "/reload", None);
    assert_eq!(status, 422, "{error}");
    assert_eq!(error["error"]["code"], "config-invalid", "{error}");
    assert_eq!(request("GET", &list_url, &headers, None).0, 200);

    std::fs::write(&source, valid).unwrap();
    let (status, recovered) = control(&api_url, "POST", "/reload", None);
    assert_eq!(status, 200, "{recovered}");
    assert_eq!(request("GET", &list_url, &headers, None).0, 200);
    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn a_reload_on_request_answers_a_refused_schema_change_and_forces_it() {
    let Some(app) = App::copy() else {
        return;
    };
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--no-frontend", "--port", "0"],
    );
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let key = publishable_key(&api_url);
    let (status, token) = control(&api_url, "POST", "/token", None);
    assert_eq!(status, 200, "{token}");
    let token = token["accessToken"].as_str().unwrap().to_owned();
    let create = "mutation { createCategory(item: { name: \"Kept\", sortOrder: 3 }) { id } }";
    let (status, created) = graphql(&api_url, &key, &token, create);
    assert_eq!(status, 200, "{created}");
    assert!(created["errors"].is_null(), "{created}");

    // Entities that don't compile: the reload fails, and `GET /status` has the failed analysis.
    let data = app.path().join("rayfin").join("data");
    std::fs::write(data.join("Label.ts"), "export class Label {\n").unwrap();
    serve.until("the failed analysis", STEP, |event| {
        event["type"] == "analysis" && event["ok"] == false
    });
    let (status, failed) = control(&api_url, "POST", "/reload", None);
    assert_eq!(status, 422, "{failed}");
    assert_eq!(failed["error"]["code"], "analysis-failed", "{failed}");
    let (status, now) = control(&api_url, "GET", "/status", None);
    assert_eq!(status, 200, "{now}");
    assert_eq!(now["analysis"]["ok"], false, "{now}");

    // Dropping a field that holds values loses data, with or without a new entity.
    let category = std::fs::read_to_string(data.join("Category.ts"))
        .unwrap()
        .replace("\r\n", "\n");
    let sort_order = "  @int({ default: 0, min: 0, max: 1000 }) sortOrder!: number;\n";
    assert!(category.contains(sort_order), "{category}");
    let category = category.replace(sort_order, "").replace(" int,", "");
    std::fs::write(data.join("Category.ts"), category).unwrap();
    std::fs::write(data.join("Label.ts"), LABEL).unwrap();
    serve.until("the refused change", STEP, |event| {
        event["type"] == "schema" && event["result"] == "refused"
    });

    let keep = json!({ "forceSchema": false });
    let (status, refused) = control(&api_url, "POST", "/reload", Some(&keep));
    assert_eq!(status, 200, "{refused}");
    assert_eq!(refused["schema"]["type"], "schema", "{refused}");
    assert_eq!(refused["schema"]["result"], "refused", "{refused}");
    assert_eq!(refused["schema"]["live"], true, "{refused}");
    assert!(
        refused["schema"]["losses"]
            .to_string()
            .contains("sortOrder"),
        "{refused}"
    );
    assert_eq!(refused["config"], Value::Null, "{refused}");
    assert!(!served_entities(&api_url).contains(&json!("Label")));

    let force = json!({ "forceSchema": true });
    let (status, applied) = control(&api_url, "POST", "/reload", Some(&force));
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["schema"]["result"], "applied", "{applied}");
    let changes = applied["schema"]["changes"].as_array().unwrap();
    assert!(changes.contains(&json!("added Label")), "{applied}");
    assert!(changes.contains(&json!("changed Category")), "{applied}");
    assert!(
        applied["schema"]["losses"]
            .to_string()
            .contains("sortOrder"),
        "{applied}"
    );
    // Entity changes come without a new `ready`; `GET /status` has the entities served now.
    assert!(served_entities(&api_url).contains(&json!("Label")));
    let (status, labels) = graphql(&api_url, &key, &token, "{ labels { items { name } } }");
    assert_eq!(status, 200, "{labels}");
    assert_eq!(labels["data"]["labels"]["items"], json!([]), "{labels}");

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

/// Empties `rayfin/data` of the fixture copy, as a new app's is: storage stays on.
fn empty_entity_folder(app: &App) -> PathBuf {
    let data = app.path().join("rayfin").join("data");
    for entry in std::fs::read_dir(&data).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    data
}

/// Starts hosted and checks that no entities are served and `/graphql` still answers.
fn serve_without_entities(app: &App) -> (Serve, String, String, String) {
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--no-frontend", "--port", "0"],
    );
    let analyzed = serve.next("analysis");
    assert_eq!(analyzed["ok"], true, "{analyzed}");
    assert_eq!(analyzed["entities"], json!([]), "{analyzed}");
    let ready = serve.next("ready");
    assert_eq!(ready["features"]["data"]["enabled"], true, "{ready}");
    assert_eq!(ready["features"]["data"]["entities"], json!([]), "{ready}");
    assert_eq!(ready["features"]["storage"]["enabled"], true, "{ready}");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let key = publishable_key(&api_url);
    let (status, token) = control(&api_url, "POST", "/token", None);
    assert_eq!(status, 200, "{token}");
    let token = token["accessToken"].as_str().unwrap().to_owned();
    let (status, answer) = graphql(&api_url, &key, &token, "{ __typename }");
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["data"]["__typename"], "Query", "{answer}");
    assert!(served_entities(&api_url).is_empty());
    (serve, api_url, key, token)
}

fn is_schema(result: &'static str) -> impl Fn(&Value) -> bool {
    move |event| event["type"] == "schema" && event["result"] == result
}

fn removed(schema: &Value, entity: &str) -> bool {
    schema["changes"].as_array().unwrap().iter().any(|change| {
        let change = change.as_str().unwrap();
        change.starts_with("removed") && change.contains(entity)
    })
}

#[test]
fn an_empty_entity_folder_serves_no_entities_until_one_is_added() {
    let Some(app) = App::copy() else {
        return;
    };
    let data = empty_entity_folder(&app);
    let (mut serve, api_url, key, token) = serve_without_entities(&app);

    // The first entity is applied live.
    std::fs::write(data.join("Note.ts"), NOTE).unwrap();
    let analyzed = serve.until("the analysis of the first entity", STEP, |event| {
        event["type"] == "analysis" && event["ok"] == true
    });
    assert_eq!(analyzed["entities"], json!(["Note"]), "{analyzed}");
    let applied = serve.until("the first entity's schema", STEP, is_schema("applied"));
    assert!(
        applied["changes"]
            .as_array()
            .unwrap()
            .contains(&json!("added Note")),
        "{applied}"
    );
    assert_eq!(served_entities(&api_url), vec![json!("Note")]);
    let create = "mutation { createNote(item: { title: \"First\" }) { title } }";
    let (status, created) = graphql(&api_url, &key, &token, create);
    assert_eq!(status, 200, "{created}");
    assert!(created["errors"].is_null(), "{created}");
    let (status, notes) = graphql(&api_url, &key, &token, "{ notes { items { title } } }");
    assert_eq!(status, 200, "{notes}");
    assert_eq!(
        notes["data"]["notes"]["items"],
        json!([{ "title": "First" }]),
        "{notes}"
    );

    // Removing the last entity, with a row, loses data: refused until forced.
    std::fs::remove_file(data.join("Note.ts")).unwrap();
    let refused = serve.until("the refused removal", STEP, is_schema("refused"));
    assert_eq!(refused["live"], true, "{refused}");
    assert!(refused["losses"].to_string().contains("Note"), "{refused}");
    assert_eq!(served_entities(&api_url), vec![json!("Note")]);
    let (status, notes) = graphql(&api_url, &key, &token, "{ notes { items { title } } }");
    assert_eq!(status, 200, "{notes}");
    assert_eq!(
        notes["data"]["notes"]["items"],
        json!([{ "title": "First" }]),
        "{notes}"
    );

    let force = json!({ "forceSchema": true });
    let (status, forced) = control(&api_url, "POST", "/reload", Some(&force));
    assert_eq!(status, 200, "{forced}");
    assert_eq!(forced["schema"]["result"], "applied", "{forced}");
    assert!(removed(&forced["schema"], "Note"), "{forced}");
    assert!(served_entities(&api_url).is_empty());
    let (status, answer) = graphql(&api_url, &key, &token, "{ __typename }");
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["data"]["__typename"], "Query", "{answer}");
    let (_, gone) = graphql(&api_url, &key, &token, "{ notes { items { title } } }");
    assert!(!gone["errors"].is_null(), "{gone}");

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn a_missing_entity_folder_is_followed_until_it_holds_an_entity() {
    let Some(app) = App::copy() else {
        return;
    };
    let data = empty_entity_folder(&app);
    std::fs::remove_dir(&data).unwrap();
    let (mut serve, api_url, key, token) = serve_without_entities(&app);

    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("Label.ts"), LABEL).unwrap();
    let applied = serve.until("the first entity's schema", STEP, is_schema("applied"));
    assert!(
        applied["changes"]
            .as_array()
            .unwrap()
            .contains(&json!("added Label")),
        "{applied}"
    );
    assert_eq!(served_entities(&api_url), vec![json!("Label")]);
    let (status, labels) = graphql(&api_url, &key, &token, "{ labels { items { name } } }");
    assert_eq!(status, 200, "{labels}");
    assert_eq!(labels["data"]["labels"]["items"], json!([]), "{labels}");

    // Removing an entity without rows loses nothing: applied without forcing.
    std::fs::remove_file(data.join("Label.ts")).unwrap();
    let applied = serve.until("the removal", STEP, |event| event["type"] == "schema");
    assert_eq!(applied["result"], "applied", "{applied}");
    assert!(removed(&applied, "Label"), "{applied}");
    assert!(served_entities(&api_url).is_empty());

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

#[test]
fn the_seed_data_is_checked_against_the_entities_served_now() {
    let Some(app) = App::copy() else {
        return;
    };
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--no-frontend", "--port", "0"],
    );
    let ready = serve.next("ready");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let seed = app.path().join("rayfin").join("seed").join("data");
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::write(seed.join("Label.json"), r#"[{ "name": "Urgent" }]"#).unwrap();
    let (status, before) = control(&api_url, "GET", "/seed", None);
    assert_eq!(status, 200, "{before}");
    assert!(
        before["problems"]
            .to_string()
            .contains("There is no entity Label"),
        "{before}"
    );

    // A new entity applies without a new `ready`; the reload on request waits for it.
    let data = app.path().join("rayfin").join("data");
    std::fs::write(data.join("Label.ts"), LABEL).unwrap();
    serve.until("the new entity", STEP, |event| {
        event["type"] == "schema" && event["result"] == "applied"
    });
    let (status, reloaded) = control(&api_url, "POST", "/reload", Some(&json!({})));
    assert_eq!(status, 200, "{reloaded}");
    let (status, checked) = control(&api_url, "GET", "/seed", None);
    assert_eq!(status, 200, "{checked}");
    assert_eq!(checked["problems"], json!([]), "{checked}");
    let (status, loaded) = control(&api_url, "POST", "/seed", Some(&json!({})));
    assert_eq!(status, 200, "{loaded}");
    let label = json!([{ "name": "Label", "rows": 1 }]);
    assert_eq!(loaded["entities"], label, "{loaded}");
    let (status, exported) = control(&api_url, "GET", "/seed/export", None);
    assert_eq!(status, 200, "{exported}");
    assert_eq!(exported["data"][0]["entity"], "Label", "{exported}");

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}

/// The data service of the fixture, off, with its entities in a data package that `tsc` builds,
/// as in Rayfin's templates (which turn storage off too: it needs the data service).
const DATA_PACKAGE_SERVICES: [(&str, &str); 2] = [
    (
        "  data:\n    enabled: true\n    dialect: mssql\n",
        "  data:\n    enabled: false\n    dialect: mssql\n    path: packages/data\n    \
         buildCommand: node ../../node_modules/typescript/bin/tsc -p .\n",
    ),
    (
        "  storage:\n    enabled: true",
        "  storage:\n    enabled: false",
    ),
];

const DATA_PACKAGE_JSON: &str = r#"{
  "name": "live-reload-data",
  "private": true,
  "type": "module",
  "exports": { ".": { "import": "./dist/index.js" } }
}"#;

const DATA_PACKAGE_TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "bundler",
    "lib": ["ES2022", "ESNext.Decorators"],
    "types": [],
    "strict": true,
    "skipLibCheck": true,
    "rootDir": "src",
    "outDir": "dist"
  },
  "include": ["src"]
}"#;

const NOTE: &str = "\
import { entity, role, uuid, text } from '@microsoft/rayfin-core';

@entity()
@role('authenticated', ['create', 'read', 'update', 'delete'])
export class Note {
  @uuid() id!: string;
  @text({ max: 100 }) title!: string;
}
";

#[test]
fn a_data_package_is_built_before_its_entities_are_analyzed_again() {
    let Some(app) = App::copy() else {
        return;
    };
    let package = app.path().join("packages").join("data");
    std::fs::create_dir_all(package.join("src")).unwrap();
    std::fs::write(package.join("package.json"), DATA_PACKAGE_JSON).unwrap();
    std::fs::write(package.join("tsconfig.json"), DATA_PACKAGE_TSCONFIG).unwrap();
    std::fs::write(package.join("src").join("index.ts"), NOTE).unwrap();
    app.edit_config(&DATA_PACKAGE_SERVICES);
    let mut serve = Serve::start_hosted(
        app.path(),
        &["--no-functions", "--no-frontend", "--port", "0"],
    );
    let ready = serve.next("ready");
    assert_eq!(ready["features"]["data"]["enabled"], false, "{ready}");
    let api_url = ready["apiUrl"].as_str().unwrap().to_owned();
    let analysis = |ok: bool| move |event: &Value| event["type"] == "analysis" && event["ok"] == ok;
    let (off, on) = ("  data:\n    enabled: false", "  data:\n    enabled: true");

    // Turning the data service on builds the package before analyzing it, as a start does.
    app.edit_config(&[(off, on)]);
    let analyzed = serve.until("the analysis of the built package", STEP, |event| {
        event["type"] == "analysis"
    });
    assert_eq!(analyzed["ok"], true, "{analyzed}");
    assert_eq!(analyzed["entities"], json!(["Note"]), "{analyzed}");
    let ready = serve.next("ready");
    assert_eq!(
        ready["features"]["data"]["entities"],
        json!(["Note"]),
        "{ready}"
    );

    // A package that doesn't build when the service comes on is followed: fixing it applies it.
    app.edit_config(&[(on, off)]);
    let ready = serve.next("ready");
    assert_eq!(ready["features"]["data"]["enabled"], false, "{ready}");
    let source = package.join("src").join("index.ts");
    std::fs::write(&source, "export class Note {\n").unwrap();
    app.edit_config(&[(off, on)]);
    let failed = serve.until("the failed build", STEP, analysis(false));
    let message = failed["message"].as_str().unwrap();
    assert!(
        message.contains("services.data.buildCommand") && message.contains("failed"),
        "{failed}"
    );
    serve.next("ready");
    // Changes to the package right after a build are taken for what the build wrote.
    std::thread::sleep(Duration::from_secs(2));
    let with_body = NOTE.replace(
        "  @text({ max: 100 }) title!: string;\n",
        "  @text({ max: 100 }) title!: string;\n  @text({ optional: true }) body?: string;\n",
    );
    std::fs::write(&source, with_body).unwrap();
    serve.until("the analysis of the fixed package", STEP, analysis(true));
    let ready = serve.next("ready");
    assert_eq!(
        ready["features"]["data"]["entities"],
        json!(["Note"]),
        "{ready}"
    );

    // A reload on request builds the package too.
    std::fs::remove_file(package.join("dist").join("index.js")).unwrap();
    let unbuilt = serve.until("the analysis without a build", STEP, analysis(false));
    assert!(
        unbuilt["message"]
            .as_str()
            .unwrap()
            .contains("has not been built"),
        "{unbuilt}"
    );
    let (status, reloaded) = control(&api_url, "POST", "/reload", Some(&json!({})));
    assert_eq!(status, 200, "{reloaded}");
    assert_eq!(reloaded["schema"]["result"], "unchanged", "{reloaded}");
    let (status, now) = control(&api_url, "GET", "/status", None);
    assert_eq!(status, 200, "{now}");
    assert_eq!(now["analysis"]["ok"], true, "{now}");
    assert!(package.join("dist").join("index.js").is_file());

    assert_eq!(serve.close_stdin().code(), Some(0), "{}", serve.report());
}
