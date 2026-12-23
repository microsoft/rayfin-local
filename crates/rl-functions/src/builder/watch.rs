//! Watching the functions package: the compiled output and the sources.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use notify::{EventKind, RecursiveMode, Watcher, event::ModifyKind};
use rl_node::{ManagedChild, ProcessSpec};
use tokio::{
    sync::{Mutex, OwnedMutexGuard, mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};

use super::{
    BUILD_WATCH_SCRIPT, BuildConfig, BuildError, LABEL, Package, build, normalize, output_dirs_of,
};
use crate::metadata::{
    contracts::path_forms, is_ignored_source_dir, is_package_config, is_typescript,
};

/// Changes closer together than this make one event.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// The longest a change waits for its event while changes keep coming.
const MAX_DELAY: Duration = Duration::from_secs(2);

/// How long `npm run build:watch` gets to exit before its process tree is killed.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// A change in the functions package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEvent {
    /// The compiled output changed: the function host should restart, after
    /// [`metadata::ensure_fresh`](crate::metadata::ensure_fresh), since the UDF package reads
    /// `runtimemetadata.json` when it starts.
    OutputChanged,
    /// A source or configuration changed: runtime metadata and frontend contracts may be stale.
    SourceChanged,
    /// The build command, run again after source changes ([`WatchMode::Rebuild`]), finished:
    /// `ok` when it succeeded.
    Rebuilt { id: u64, ok: bool },
    /// `npm run build:watch` exited (with this status, when known), so the output is no longer
    /// recompiled.
    BuildWatchExited(Option<ExitStatus>),
}

/// How the output is kept compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchMode {
    /// The package's `build:watch` script runs.
    Script,
    /// No `build:watch` script, or shared contracts need generation before compilation:
    /// the build command runs again when the sources change.
    Rebuild,
}

/// Watches the functions package. Dropping it stops everything, `npm run build:watch` included.
pub struct FunctionsWatch {
    events: mpsc::Receiver<WatchEvent>,
    mode: WatchMode,
    output_dirs: Vec<PathBuf>,
    watcher: notify::RecommendedWatcher,
    contracts: Option<crate::metadata::contracts::ContractsConfig>,
    watched_dirs: Vec<(PathBuf, RecursiveMode)>,
    reference_dirs: Vec<PathBuf>,
    rebuild: Arc<RebuildState>,
    tasks: Vec<JoinHandle<()>>,
    script: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

impl FunctionsWatch {
    /// The next change. Bursts of changes make one event, about 300 ms after the last change
    /// (at most 2 s after the first).
    pub async fn next(&mut self) -> Option<WatchEvent> {
        let event = self.events.recv().await;
        if matches!(event, Some(WatchEvent::Rebuilt { .. })) {
            self.watch_references();
        }
        event
    }

    /// A change that is already waiting, if any.
    pub fn try_next(&mut self) -> Option<WatchEvent> {
        let event = self.events.try_recv().ok();
        if matches!(event, Some(WatchEvent::Rebuilt { .. })) {
            self.watch_references();
        }
        event
    }

    pub(crate) fn is_current_build(&self, id: u64) -> bool {
        self.rebuild.requested.load(Ordering::SeqCst) == id
    }

    pub(crate) fn can_reload(&self) -> bool {
        self.rebuild.can_reload()
    }

    /// Keep a later generator from replacing metadata while the host loads this build's JS.
    pub(crate) fn reload_guard(&self) -> Option<OwnedMutexGuard<()>> {
        let guard = Arc::clone(&self.rebuild.gate).try_lock_owned().ok()?;
        self.can_reload().then_some(guard)
    }

    fn watch_references(&mut self) {
        let inputs = self
            .contracts
            .as_ref()
            .map(|config| config.inputs())
            .unwrap_or_default();
        let mut wanted = self.watched_dirs.clone();
        let mut references = Vec::new();
        for input in &inputs {
            if let Some(parent) = input
                .parent()
                .and_then(|parent| parent.ancestors().find(|ancestor| ancestor.is_dir()))
            {
                let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_owned());
                if is_watched(&wanted, &parent) {
                    continue;
                }
                match self.watcher.watch(&parent, RecursiveMode::NonRecursive) {
                    Ok(()) => {
                        references.push(parent.clone());
                        wanted.push((parent, RecursiveMode::NonRecursive));
                    }
                    Err(error) => {
                        tracing::warn!("could not watch a Functions contract input: {error}")
                    }
                }
            }
        }
        for old in &self.reference_dirs {
            if !references.contains(old) {
                let _ = self.watcher.unwatch(old);
            }
        }
        self.reference_dirs = references;
    }

    pub fn mode(&self) -> WatchMode {
        self.mode
    }

    /// The folders watched for compiled output.
    pub fn output_dirs(&self) -> &[PathBuf] {
        &self.output_dirs
    }

    /// Stops watching and waits until `npm run build:watch`, if it runs, has exited.
    pub async fn stop(mut self) {
        if let Some((stop, supervisor)) = self.script.take() {
            let _ = stop.send(());
            let _ = supervisor.await;
        }
    }
}

impl Drop for FunctionsWatch {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some((stop, _supervisor)) = self.script.take() {
            let _ = stop.send(());
        }
    }
}

impl fmt::Debug for FunctionsWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FunctionsWatch")
            .field("mode", &self.mode)
            .field("output_dirs", &self.output_dirs)
            .finish_non_exhaustive()
    }
}

/// Starts watching the functions package (after a successful [`build`](super::build)): `npm run
/// build:watch` when the package has that script and no shared generator, else contract
/// generation followed by the build command whenever inputs change. Must run within Tokio.
pub fn watch(config: &BuildConfig) -> Result<FunctionsWatch, BuildError> {
    watch_after_build(config, true)
}

pub(crate) fn watch_after_build(
    config: &BuildConfig,
    built_ok: bool,
) -> Result<FunctionsWatch, BuildError> {
    let root = normalize(
        &std::path::absolute(&config.functions_dir)
            .unwrap_or_else(|_| config.functions_dir.clone()),
    );
    let package = Package::read(&root)?;
    // Contract generation must finish before the compiler sees a source edit.
    let mode = if config.contracts.is_none() && package.script(BUILD_WATCH_SCRIPT).is_some() {
        WatchMode::Script
    } else {
        WatchMode::Rebuild
    };
    let output_dirs = output_dirs_of(&root, &package)?;
    for dir in &output_dirs {
        fs::create_dir_all(dir).map_err(|source| BuildError::Watch {
            path: dir.clone(),
            source: notify::Error::io(source),
        })?;
    }
    let src = root.join("src");

    let (changes, changes_rx) = mpsc::unbounded_channel();
    let mut paths = WatchPaths::new(&root, &src, &output_dirs);
    let project_root = config
        .contracts
        .as_ref()
        .map(|_| crate::metadata::contracts::project_root(&root));
    let config_dirs: Vec<_> = project_root
        .as_ref()
        .map(|project| {
            root.ancestors()
                .take_while(|dir| dir.starts_with(project))
                .map(Path::to_owned)
                .chain(std::iter::once(project.join("rayfin")))
                .filter(|dir| dir.is_dir())
                .collect()
        })
        .unwrap_or_default();
    paths.config_dirs = config_dirs.iter().flat_map(|dir| path_forms(dir)).collect();
    if config.contracts.is_none() {
        paths.generated.clear();
    }
    paths.contracts = config.contracts.clone();
    let rebuild_state = Arc::new(RebuildState::after_build(built_ok));
    let changed_state = Arc::clone(&rebuild_state);
    let mut watcher =
        notify::recommended_watcher(move |result: notify::Result<notify::Event>| match result {
            Ok(event) if is_change(&event.kind) => {
                for path in &event.paths {
                    let (output, source) = paths.classify(path);
                    let source = source
                        || (matches!(
                            event.kind,
                            EventKind::Create(_)
                                | EventKind::Remove(_)
                                | EventKind::Modify(ModifyKind::Name(_))
                        ) && paths.is_dependency_ancestor(path));
                    if output {
                        let _ = changes.send(Change::Output);
                    }
                    if source {
                        let id = changed_state.requested.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = changes.send(Change::Source(id));
                    }
                }
            }
            Ok(_) => {}
            Err(error) => tracing::warn!("watching the functions failed: {error}"),
        })
        .map_err(|source| BuildError::Watch {
            path: root.clone(),
            source,
        })?;
    let mut watched = Vec::new();
    for dir in &output_dirs {
        let mode = if *dir == root {
            RecursiveMode::NonRecursive
        } else {
            RecursiveMode::Recursive
        };
        add_watch(&mut watched, dir, mode);
    }
    if src.is_dir() {
        add_watch(&mut watched, &src, RecursiveMode::Recursive);
    }
    add_watch(&mut watched, &root, RecursiveMode::NonRecursive);
    if project_root.is_some() {
        for dir in &config_dirs {
            add_watch(&mut watched, dir, RecursiveMode::NonRecursive);
        }
    }
    for (dir, mode) in &watched {
        watcher
            .watch(dir, *mode)
            .map_err(|source| BuildError::Watch {
                path: dir.clone(),
                source,
            })?;
    }

    let (events_tx, events) = mpsc::channel(16);
    let child = match mode {
        WatchMode::Script => {
            let spec = ProcessSpec::shell(LABEL, format!("npm run {BUILD_WATCH_SCRIPT}"), &root)
                .sink(config.sink.clone());
            Some(
                ManagedChild::spawn(spec).map_err(|source| BuildError::StartWatch {
                    dir: root.clone(),
                    source,
                })?,
            )
        }
        WatchMode::Rebuild => None,
    };
    let mut tasks = Vec::new();
    let rebuild = (mode == WatchMode::Rebuild).then(|| {
        let (requests, requests_rx) = mpsc::unbounded_channel();
        let config = BuildConfig {
            functions_dir: root.clone(),
            ..config.clone()
        };
        tasks.push(tokio::spawn(rebuild_on_request(
            config,
            requests_rx,
            events_tx.clone(),
            Arc::clone(&rebuild_state),
        )));
        requests
    });
    tasks.push(tokio::spawn(debounce(
        changes_rx,
        events_tx.clone(),
        rebuild,
    )));
    let script = child.map(|child| {
        let (stop, stop_rx) = oneshot::channel();
        let supervisor = tokio::spawn(supervise_script(child, stop_rx, events_tx));
        (stop, supervisor)
    });

    let mut watch = FunctionsWatch {
        events,
        mode,
        output_dirs,
        watcher,
        contracts: config.contracts.clone(),
        watched_dirs: watched,
        reference_dirs: Vec::new(),
        rebuild: rebuild_state,
        tasks,
        script,
    };
    watch.watch_references();
    Ok(watch)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Output,
    Source(u64),
}

#[derive(Default)]
struct RebuildState {
    requested: AtomicU64,
    successful: AtomicU64,
    gate: Arc<Mutex<()>>,
}

impl RebuildState {
    fn after_build(ok: bool) -> Self {
        Self {
            requested: AtomicU64::new(1),
            successful: AtomicU64::new(u64::from(ok)),
            ..Self::default()
        }
    }

    fn can_reload(&self) -> bool {
        let requested = self.requested.load(Ordering::SeqCst);
        requested != 0 && self.successful.load(Ordering::SeqCst) == requested
    }
}

fn add_watch(watched: &mut Vec<(PathBuf, RecursiveMode)>, dir: &Path, mode: RecursiveMode) {
    if !is_watched(watched, dir) {
        watched.push((dir.to_owned(), mode));
    }
}

fn is_watched(watched: &[(PathBuf, RecursiveMode)], dir: &Path) -> bool {
    path_forms(dir).iter().any(|dir| {
        watched.iter().any(|(existing, mode)| {
            path_forms(existing).iter().any(|existing| {
                existing == dir || (*mode == RecursiveMode::Recursive && dir.starts_with(existing))
            })
        })
    })
}

/// Content changes; reads (`Access`) and attribute updates are not.
fn is_change(kind: &EventKind) -> bool {
    !matches!(
        kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_))
    )
}

/// The watched folders, each as configured and canonicalized (macOS reports real paths).
#[derive(Clone)]
struct WatchPaths {
    config_dirs: Vec<PathBuf>,
    contracts: Option<crate::metadata::contracts::ContractsConfig>,
    generated: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    srcs: Vec<PathBuf>,
    /// Output folders, and whether their subfolders count.
    outputs: Vec<(PathBuf, bool)>,
}

impl WatchPaths {
    fn new(root: &Path, src: &Path, output_dirs: &[PathBuf]) -> Self {
        Self {
            config_dirs: Vec::new(),
            contracts: None,
            generated: path_forms(src)
                .into_iter()
                .flat_map(|src| [src.join("types.ts"), src.join("secrets.generated.ts")])
                .chain(
                    path_forms(root)
                        .into_iter()
                        .map(|root| root.join("runtimemetadata.json")),
                )
                .collect(),
            roots: path_forms(root),
            srcs: path_forms(src),
            outputs: output_dirs
                .iter()
                .flat_map(|dir| {
                    let recursive = dir != root;
                    path_forms(dir)
                        .into_iter()
                        .map(move |form| (form, recursive))
                })
                .collect(),
        }
    }

    /// Whether a changed path is compiled output, and whether it is an input of the metadata.
    fn classify(&self, path: &Path) -> (bool, bool) {
        if self.generated.iter().any(|generated| generated == path) {
            return (false, false);
        }
        // An output folder's own events are not output (see below), even once it is gone: the
        // files in it report their removal themselves.
        let in_output = self.outputs.iter().any(|(dir, recursive)| {
            path.strip_prefix(dir).is_ok_and(|relative| {
                !relative.as_os_str().is_empty()
                    && (*recursive || relative.components().count() <= 1)
                    && !relative
                        .components()
                        .any(|component| component.as_os_str() == "node_modules")
            })
        });
        let in_src = self.srcs.iter().any(|src| {
            path.strip_prefix(src).is_ok_and(|relative| {
                !relative.components().any(|component| {
                    is_ignored_source_dir(&component.as_os_str().to_string_lossy())
                })
            })
        });
        let typescript_source = in_src && is_typescript(path);
        // A folder's own events (its timestamp changes with its entries) are not output; the
        // files in it report their changes themselves.
        let output = in_output && !typescript_source && !is_ignored_output(path) && !path.is_dir();
        // Declarations emitted next to the sources are output, not sources.
        let contract_input = path.parent().is_some_and(|parent| {
            self.config_dirs.iter().any(|dir| dir == parent)
                && (is_package_config(&file_name(path)) || file_name(path) == "rayfin.yml")
        });
        let source = self
            .contracts
            .as_ref()
            .is_some_and(|config| config.inputs().iter().any(|input| input == path))
            || contract_input
            || (typescript_source && !(in_output && is_declaration(path)))
            || (path
                .parent()
                .is_some_and(|parent| self.roots.iter().any(|root| root == parent))
                && path
                    .file_name()
                    .is_some_and(|name| is_package_config(&name.to_string_lossy())));
        (output, source)
    }

    fn is_dependency_ancestor(&self, path: &Path) -> bool {
        self.contracts
            .as_ref()
            .is_some_and(|config| config.inputs().iter().any(|input| input.starts_with(path)))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_declaration(path: &Path) -> bool {
    let name = file_name(path);
    [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// Build artifacts that do not change what runs: build info, source maps and declarations.
fn is_ignored_output(path: &Path) -> bool {
    let name = file_name(path);
    name.ends_with(".tsbuildinfo")
        || name.ends_with(".map")
        || name.ends_with(".tmp")
        || is_declaration(path)
}

/// Changes of one kind not yet reported.
#[derive(Clone, Copy)]
struct Pending {
    first: Instant,
    last: Instant,
}

impl Pending {
    /// When to report: after [`DEBOUNCE`] without changes, or [`MAX_DELAY`] after the first.
    fn due(self) -> Instant {
        (self.last + DEBOUNCE).min(self.first + MAX_DELAY)
    }

    fn record(pending: &mut Option<Pending>) {
        let now = Instant::now();
        match pending {
            Some(pending) => pending.last = now,
            None => {
                *pending = Some(Pending {
                    first: now,
                    last: now,
                })
            }
        }
    }

    fn take_due(pending: &mut Option<Pending>, now: Instant) -> bool {
        let due = pending.is_some_and(|pending| pending.due() <= now);
        if due {
            *pending = None;
        }
        due
    }
}

/// Turns bursts of changes into one event per kind (see [`Pending::due`]); source changes also
/// request a rebuild when `rebuild` is set.
async fn debounce(
    mut changes: mpsc::UnboundedReceiver<Change>,
    events: mpsc::Sender<WatchEvent>,
    rebuild: Option<mpsc::UnboundedSender<u64>>,
) {
    let mut output: Option<Pending> = None;
    let mut source: Option<Pending> = None;
    let mut revision = 0;
    loop {
        let due = output.into_iter().chain(source).map(Pending::due).min();
        tokio::select! {
            change = changes.recv() => match change {
                Some(Change::Output) => Pending::record(&mut output),
                Some(Change::Source(id)) => {
                    revision = revision.max(id);
                    Pending::record(&mut source);
                },
                None => return,
            },
            () = sleep_until(due) => {
                let now = Instant::now();
                if Pending::take_due(&mut source, now) {
                    // A full channel already holds this notification.
                    let _ = events.try_send(WatchEvent::SourceChanged);
                    if let Some(rebuild) = &rebuild {
                        let _ = rebuild.send(revision);
                    }
                }
                if Pending::take_due(&mut output, now) {
                    let _ = events.try_send(WatchEvent::OutputChanged);
                }
            }
        }
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// Runs the build once per batch of requests, never two at a time, and reports each outcome.
async fn rebuild_on_request(
    config: BuildConfig,
    mut requests: mpsc::UnboundedReceiver<u64>,
    events: mpsc::Sender<WatchEvent>,
    state: Arc<RebuildState>,
) {
    while let Some(mut id) = requests.recv().await {
        while let Ok(next) = requests.try_recv() {
            id = id.max(next);
        }
        let _guard = state.gate.lock().await;
        let ok = match build(&config).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("{error}");
                false
            }
        };
        state
            .successful
            .store(if ok { id } else { 0 }, Ordering::SeqCst);
        drop(_guard);
        let _ = events.send(WatchEvent::Rebuilt { id, ok }).await;
    }
}

/// Reports `npm run build:watch` exiting, or stops it when `stop` fires (or is dropped).
async fn supervise_script(
    mut child: ManagedChild,
    stop: oneshot::Receiver<()>,
    events: mpsc::Sender<WatchEvent>,
) {
    tokio::select! {
        status = child.wait() => {
            let status = status.ok();
            let how = status.map(|status| format!(" ({status})")).unwrap_or_default();
            tracing::warn!(
                "`npm run {BUILD_WATCH_SCRIPT}` exited{how}: the functions are no longer \
                 recompiled when they change"
            );
            let _ = events.try_send(WatchEvent::BuildWatchExited(status));
        }
        _ = stop => {
            if let Err(error) = child.kill(STOP_GRACE).await {
                tracing::debug!("stopping `npm run {BUILD_WATCH_SCRIPT}`: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    use super::*;

    #[test]
    fn changes_are_classified() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(root.join("dist").join("src")).unwrap();
        let classify = |paths: &WatchPaths, relative: &str| paths.classify(&root.join(relative));

        let paths = WatchPaths::new(root, &src, &[root.join("dist")]);
        for (relative, expected) in [
            ("dist/src/function_app.js", (true, false)),
            ("dist/src", (false, false)),
            ("dist/gone", (true, false)),
            ("dist/src/function_app.js.map", (false, false)),
            ("dist/src/function_app.d.ts", (false, false)),
            ("dist/tsconfig.tsbuildinfo", (false, false)),
            ("src/function_app.ts", (false, true)),
            ("src/types.ts", (false, false)),
            ("src/secrets.generated.ts", (false, false)),
            ("dist/types.js", (true, false)),
            ("dist/secrets.generated.js", (true, false)),
            ("dist/src/types.js", (true, false)),
            ("dist/src/secrets.generated.js", (true, false)),
            ("dist/src/domain/types.js", (true, false)),
            ("dist/src/domain/secrets.generated.js", (true, false)),
            ("src/nested/extra.mts", (false, true)),
            ("src/notes.md", (false, false)),
            ("src/node_modules/x/index.ts", (false, false)),
            ("package.json", (false, true)),
            ("tsconfig.build.json", (false, true)),
            ("runtimemetadata.json", (false, false)),
            ("local.settings.json", (false, false)),
            ("node_modules/x/package.json", (false, false)),
        ] {
            assert_eq!(classify(&paths, relative), expected, "{relative}");
        }

        // JavaScript emitted next to the sources.
        let in_place = WatchPaths::new(root, &src, std::slice::from_ref(&src));
        assert_eq!(classify(&in_place, "src/app.js"), (true, false));
        assert_eq!(classify(&in_place, "src/app.d.ts"), (false, false));
        assert_eq!(classify(&in_place, "src/app.ts"), (false, true));

        // An output folder's own event, also once the folder is gone.
        let removed = WatchPaths::new(root, &src, &[root.join("out")]);
        assert_eq!(classify(&removed, "out"), (false, false));
        assert_eq!(classify(&removed, "out/index.js"), (true, false));

        // `main` at the package root: only its own folder is output.
        let flat = WatchPaths::new(root, &src, &[root.to_owned()]);
        assert_eq!(classify(&flat, "index.js"), (true, false));
        assert_eq!(classify(&flat, "lib/helper.js"), (false, false));
    }

    #[test]
    fn shared_contracts_watch_app_types_configs_and_secret_declarations() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let root = project.join("rayfin").join("functions");
        let src = root.join("src");
        let mut paths = WatchPaths::new(&root, &src, &[root.join("dist")]);
        paths.config_dirs = [project.to_owned(), project.join("rayfin")]
            .iter()
            .flat_map(|dir| path_forms(dir))
            .collect();
        for relative in [
            "rayfin/functions/src/input.ts",
            "rayfin/functions/src/secrets.d.ts",
            "tsconfig.base.json",
            "rayfin/rayfin.yml",
        ] {
            assert_eq!(
                paths.classify(&project.join(relative)),
                (false, true),
                "{relative}"
            );
        }
        for relative in [
            "node_modules/package/index.ts",
            ".rayfin-local/cache/helper.ts",
            "rayfin/functions/src/types.ts",
            "rayfin/functions/src/secrets.generated.ts",
            "rayfin/functions/runtimemetadata.json",
            "rayfin/.env",
            "frontend/client.ts",
            "frontend/tsconfig.json",
        ] {
            assert_eq!(
                paths.classify(&project.join(relative)),
                (false, false),
                "{relative}"
            );
        }
    }

    #[test]
    fn legacy_output_keeps_ordinary_types_and_secrets_modules() {
        let root = Path::new("functions");
        let mut paths = WatchPaths::new(root, &root.join("src"), &[root.join("dist")]);
        paths.generated.clear();
        for file in [
            "types.js",
            "secrets.generated.js",
            "src/domain/types.js",
            "src/domain/secrets.generated.js",
        ] {
            assert_eq!(paths.classify(&root.join("dist").join(file)), (true, false));
        }
    }

    #[tokio::test]
    async fn output_only_reload_uses_the_actual_startup_build_result() {
        for built_ok in [true, false] {
            let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
            fs::create_dir(dir.path().join("dist")).unwrap();
            fs::write(
                dir.path().join("package.json"),
                r#"{"main":"dist/index.js"}"#,
            )
            .unwrap();
            let output = dir.path().join("dist/index.js");
            fs::write(&output, "export {};").unwrap();
            let mut watch = watch_after_build(&BuildConfig::new(dir.path()), built_ok).unwrap();
            fs::write(output, "export const changed = true;").unwrap();
            assert_eq!(
                timeout(Duration::from_secs(10), watch.next())
                    .await
                    .unwrap(),
                Some(WatchEvent::OutputChanged)
            );
            assert_eq!(watch.reload_guard().is_some(), built_ok);
            watch.stop().await;
        }
    }

    #[tokio::test]
    async fn overlapping_rebuild_batches_cannot_reload_stale_or_failed_output() {
        if let Err(error) = rl_node::NodeRuntime::discover().await {
            rl_test_support::skip(format_args!("{error}"));
            return;
        }
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        fs::write(
            dir.path().join("build.mjs"),
            r#"
import fs from 'node:fs';
const n = fs.existsSync('count') ? Number(fs.readFileSync('count', 'utf8')) + 1 : 1;
fs.writeFileSync('count', String(n));
console.log(`started ${n}`);
const timer = setInterval(() => {
    if (!fs.existsSync(`release-${n}`)) return;
    clearInterval(timer);
    process.exit(fs.existsSync(`fail-${n}`) ? 1 : 0);
}, 10);
"#,
        )
        .unwrap();
        let (started_tx, mut started) = mpsc::unbounded_channel();
        let mut config = BuildConfig::new(dir.path());
        config.build_command = Some("node build.mjs".into());
        config.sink = Arc::new(move |_, _, line| {
            if line.starts_with("started ") {
                let _ = started_tx.send(line.to_owned());
            }
        });
        let state = Arc::new(RebuildState::default());
        let (requests, requests_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events) = mpsc::channel(16);
        let task = tokio::spawn(rebuild_on_request(
            config,
            requests_rx,
            events_tx,
            Arc::clone(&state),
        ));
        let request = |id| {
            state.requested.store(id, Ordering::SeqCst);
            requests.send(id).unwrap();
        };
        let release = |n| fs::write(dir.path().join(format!("release-{n}")), "").unwrap();

        request(1);
        assert_eq!(
            timeout(Duration::from_secs(10), started.recv())
                .await
                .unwrap(),
            Some("started 1".into())
        );
        request(2);
        request(3);
        release(1);
        assert_eq!(
            timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap(),
            Some(WatchEvent::Rebuilt { id: 1, ok: true })
        );
        assert_eq!(
            timeout(Duration::from_secs(10), started.recv())
                .await
                .unwrap(),
            Some("started 2".into())
        );
        assert!(
            !state.can_reload(),
            "A completed while B's batch is building"
        );
        assert!(Arc::clone(&state.gate).try_lock_owned().is_err());
        assert!(started.try_recv().is_err(), "builds must be serialized");
        fs::write(dir.path().join("fail-2"), "").unwrap();
        release(2);
        assert_eq!(
            timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap(),
            Some(WatchEvent::Rebuilt { id: 3, ok: false })
        );
        assert!(
            !state.can_reload(),
            "failed compilation may have emitted JS"
        );

        request(4);
        assert_eq!(
            timeout(Duration::from_secs(10), started.recv())
                .await
                .unwrap(),
            Some("started 3".into())
        );
        release(3);
        assert_eq!(
            timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap(),
            Some(WatchEvent::Rebuilt { id: 4, ok: true })
        );
        assert!(state.can_reload());
        let loading_host = state.gate.lock().await;
        request(5);
        assert!(
            !state.can_reload(),
            "a save invalidates even a settled success"
        );
        assert!(started.try_recv().is_err());
        drop(loading_host);
        assert_eq!(
            timeout(Duration::from_secs(10), started.recv())
                .await
                .unwrap(),
            Some("started 4".into())
        );
        release(4);
        assert_eq!(
            timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap(),
            Some(WatchEvent::Rebuilt { id: 5, ok: true })
        );
        assert!(state.can_reload());
        drop(requests);
        timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn bursts_become_one_event_per_kind() {
        let (changes, changes_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events) = mpsc::channel(16);
        let (rebuild, mut rebuilds) = mpsc::unbounded_channel();
        let task = tokio::spawn(debounce(changes_rx, events_tx, Some(rebuild)));
        for id in 1..=5 {
            changes.send(Change::Output).unwrap();
            changes.send(Change::Source(id)).unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut received = Vec::new();
        for _ in 0..2 {
            let event = timeout(Duration::from_secs(5), events.recv()).await;
            received.push(event.unwrap().unwrap());
        }
        assert!(
            received.contains(&WatchEvent::OutputChanged),
            "{received:?}"
        );
        assert!(
            received.contains(&WatchEvent::SourceChanged),
            "{received:?}"
        );
        assert!(
            timeout(DEBOUNCE * 2, events.recv()).await.is_err(),
            "one event per burst"
        );
        assert_eq!(rebuilds.try_recv(), Ok(5));
        assert!(rebuilds.try_recv().is_err());

        drop(changes);
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn steady_changes_are_still_reported() {
        let (changes, changes_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events) = mpsc::channel(16);
        let _task = tokio::spawn(debounce(changes_rx, events_tx, None));
        let started = Instant::now();
        let writer = tokio::spawn(async move {
            while changes.send(Change::Output).is_ok() {
                tokio::time::sleep(DEBOUNCE / 3).await;
            }
        });
        let event = timeout(MAX_DELAY * 2, events.recv()).await.unwrap();
        assert_eq!(event, Some(WatchEvent::OutputChanged));
        assert!(started.elapsed() >= MAX_DELAY);
        writer.abort();
    }
}
