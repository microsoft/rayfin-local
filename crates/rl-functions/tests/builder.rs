//! Building and watching a functions package with real processes (Node, npm and the shell).

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use rl_functions::builder::{self, BuildConfig, BuildError, FunctionsWatch, WatchEvent, WatchMode};
use rl_node::{LineSink, NodeRuntime, Stream};
use tokio::time::timeout;

type Lines = Arc<Mutex<Vec<(String, String)>>>;

/// Whether Node runs here; the tests skip (with a note) when it does not.
async fn has_node() -> bool {
    match NodeRuntime::discover().await {
        Ok(_) => true,
        Err(error) => {
            rl_test_support::skip(format_args!("{error}"));
            false
        }
    }
}

fn recording_sink() -> (LineSink, Lines) {
    let lines = Lines::default();
    let recorded = lines.clone();
    let sink: LineSink = Arc::new(move |label: &str, _stream: Stream, line: &str| {
        eprintln!("[{label}] {line}");
        recorded
            .lock()
            .unwrap()
            .push((label.to_owned(), line.to_owned()));
    });
    (sink, lines)
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A functions package whose `main` is `dist/index.js`, with these scripts.
fn package(dir: &Path, scripts: serde_json::Value) {
    let package = serde_json::json!({
        "name": "fns",
        "private": true,
        "type": "module",
        "main": "dist/index.js",
        "scripts": scripts,
    });
    write(&dir.join("package.json"), &package.to_string());
    write(&dir.join("src").join("function_app.ts"), "export {};\n");
}

/// A build script that compiles `dist/index.js` (counting its builds) and reports it.
const BUILD_SCRIPT: &str = "import fs from 'node:fs';\n\
    fs.mkdirSync('dist', { recursive: true });\n\
    const count = fs.existsSync('dist/count') ? Number(fs.readFileSync('dist/count', 'utf8')) + 1 : 1;\n\
    fs.writeFileSync('dist/count', String(count));\n\
    fs.writeFileSync('dist/index.js', `export const build = ${count};\\n`);\n\
    console.log(`built ${count}`);\n";

fn config(dir: &Path, command: &str, sink: LineSink) -> BuildConfig {
    BuildConfig {
        functions_dir: dir.to_owned(),
        build_command: Some(command.into()),
        sink,
        contracts: None,
    }
}

/// Waits for `wanted`, skipping other events.
async fn expect_event(watch: &mut FunctionsWatch, wanted: WatchEvent) {
    let found = timeout(Duration::from_secs(20), async {
        while let Some(event) = watch.next().await {
            if event == wanted {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(found, Ok(true), "no {wanted:?}");
}

async fn expect_rebuilt(watch: &mut FunctionsWatch, ok: bool) {
    timeout(Duration::from_secs(20), async {
        while let Some(event) = watch.next().await {
            if let WatchEvent::Rebuilt { ok: found, .. } = event {
                assert_eq!(found, ok);
                return;
            }
        }
        panic!("watch ended before rebuilding");
    })
    .await
    .expect("rebuild completed");
}

/// Lets the file system watcher settle before the test changes files.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn a_build_runs_the_command_in_the_functions_folder() {
    if !has_node().await {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), serde_json::json!({}));
    write(&dir.path().join("build.mjs"), BUILD_SCRIPT);
    let (sink, lines) = recording_sink();

    builder::build(&config(dir.path(), "node build.mjs", sink))
        .await
        .unwrap();
    assert!(
        lines
            .lock()
            .unwrap()
            .contains(&("build".to_owned(), "built 1".to_owned()))
    );
    assert_eq!(
        builder::entry_point(dir.path()).unwrap(),
        dir.path().join("dist").join("index.js")
    );
}

#[tokio::test]
async fn a_failed_build_says_what_to_do() {
    if !has_node().await {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), serde_json::json!({}));
    write(
        &dir.path().join("fail.mjs"),
        "console.error(\"src/function_app.ts(1,1): error TS2304: Cannot find name 'x'.\");\n\
         process.exit(3);\n",
    );
    let (sink, lines) = recording_sink();

    let error = builder::build(&config(dir.path(), "node fail.mjs", sink))
        .await
        .unwrap_err();
    assert!(matches!(error, BuildError::Failed { .. }), "{error}");
    let message = error.to_string();
    assert!(message.starts_with("functions build failed"), "{message}");
    assert!(
        message.contains(&format!("run `node fail.mjs` in {}", dir.path().display())),
        "{message}"
    );
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|(label, line)| label == "build" && line.contains("TS2304"))
    );
}

#[tokio::test]
async fn output_changes_are_reported() {
    if !has_node().await {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), serde_json::json!({}));
    write(&dir.path().join("dist").join("index.js"), "export {};\n");
    let (sink, _) = recording_sink();

    let mut watch = builder::watch(&config(dir.path(), "node build.mjs", sink)).unwrap();
    assert_eq!(watch.mode(), WatchMode::Rebuild);
    assert_eq!(watch.output_dirs(), [dir.path().join("dist")]);
    settle().await;

    write(
        &dir.path().join("dist").join("index.js"),
        "export const changed = true;\n",
    );
    expect_event(&mut watch, WatchEvent::OutputChanged).await;

    // Source maps, declarations and build info do not change what runs.
    drain_until_quiet(&mut watch).await;
    write(&dir.path().join("dist").join("index.js.map"), "{}");
    write(&dir.path().join("dist").join("index.d.ts"), "export {};\n");
    write(&dir.path().join("dist").join("tsconfig.tsbuildinfo"), "{}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(watch.try_next(), None);
}

/// Takes the events until none came for a second: FSEvents (macOS) can report a change late, or
/// again, after its event was taken.
async fn drain_until_quiet(watch: &mut FunctionsWatch) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut quiet_since = tokio::time::Instant::now();
    while quiet_since.elapsed() < Duration::from_secs(1) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the watch kept reporting changes"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        while watch.try_next().is_some() {
            quiet_since = tokio::time::Instant::now();
        }
    }
}

#[tokio::test]
async fn shared_contracts_precede_builds_and_refresh_without_generated_file_loops() {
    let node = match NodeRuntime::discover().await {
        Ok(node) => node,
        Err(error) => {
            rl_test_support::skip(format_args!("{error}"));
            return;
        }
    };
    let scratch = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let project = scratch.path();
    let dir = project.join("rayfin").join("functions");
    package(
        &dir,
        serde_json::json!({
            "build": "node build.mjs",
            "build:watch": "node must-not-run.mjs",
            "build:compile": "node must-not-run.mjs"
        }),
    );
    write(&project.join("rayfin").join("rayfin.yml"), "FIRST_SECRET");
    let pkg = project
        .join("node_modules")
        .join("@microsoft")
        .join("rayfin-tools-common");
    write(
        &pkg.join("package.json"),
        r#"{"type":"module","exports":{"./_internal/services/functions/node":"./generator.mjs"}}"#,
    );
    write(
        &pkg.join("generator.mjs"),
        r#"
    import fs from 'node:fs/promises';
    import path from 'node:path';
    export async function generateFunctionsContracts(dir) {
        const files = (await fs.readdir(path.join(dir, 'src')))
            .filter(name => name.endsWith('.ts') && !['types.ts', 'secrets.generated.ts'].includes(name))
            .sort();
        const source = (await Promise.all(files.map(name => fs.readFile(path.join(dir, 'src', name), 'utf8')))).join('\n');
        if (source.includes('FAIL')) throw new Error('confidential diagnostic');
        const secret = await fs.readFile(path.join(dir, '../rayfin.yml'), 'utf8');
        const artifacts = { 'src/types.ts': source, 'src/secrets.generated.ts': secret,
            'runtimemetadata.json': '{"schemaVersion":"3.0","functions":[]}' };
        for (const [name, content] of Object.entries(artifacts)) {
            const file = path.join(dir, name);
            const old = await fs.readFile(file, 'utf8').catch(() => null);
            if (old !== content) await fs.writeFile(file, content);
        }
        return { inputs: files.map(name => path.join(dir, 'src', name)), artifacts: Object.keys(artifacts).map(name => path.join(dir, name)) };
    }
    "#,
    );
    write(
        &dir.join("build.mjs"),
        &format!(
            r#"
    import assert from 'node:assert/strict';
    import fs from 'node:fs';
    const names = fs.readdirSync('src').filter(name => name.endsWith('.ts') && !['types.ts', 'secrets.generated.ts'].includes(name)).sort();
    assert.equal(fs.readFileSync('src/types.ts', 'utf8'), names.map(name => fs.readFileSync('src/' + name, 'utf8')).join('\n'));
    assert.equal(fs.readFileSync('src/secrets.generated.ts', 'utf8'), fs.readFileSync('../rayfin.yml', 'utf8'));
    assert.ok(fs.existsSync('runtimemetadata.json'));
    {}
    "#,
            BUILD_SCRIPT.replace("import fs from 'node:fs';", "")
        ),
    );
    let (sink, _) = recording_sink();
    let mut config = config(&dir, "node build.mjs", sink);
    config.contracts = Some(rl_functions::metadata::contracts::ContractsConfig::new(
        node,
        project.join("cache"),
    ));
    builder::build(&config).await.unwrap();
    // Shared mode keeps the default build command, even when build:compile exists.
    config.build_command = None;
    let mut watch = builder::watch(&config).unwrap();
    assert_eq!(
        watch.mode(),
        WatchMode::Rebuild,
        "generation must precede the compiler"
    );
    settle().await;

    write(
        &dir.join("src").join("function_app.ts"),
        "renamed(value: number)",
    );
    expect_rebuilt(&mut watch, true).await;
    drain_until_quiet(&mut watch).await;
    assert_eq!(
        fs::read_to_string(dir.join("src/types.ts")).unwrap(),
        "renamed(value: number)"
    );
    assert_eq!(fs::read_to_string(dir.join("dist/count")).unwrap(), "2");

    write(&project.join("rayfin/rayfin.yml"), "SECOND_SECRET");
    expect_rebuilt(&mut watch, true).await;
    drain_until_quiet(&mut watch).await;
    assert_eq!(
        fs::read_to_string(dir.join("src/secrets.generated.ts")).unwrap(),
        "SECOND_SECRET"
    );
    assert_eq!(fs::read_to_string(dir.join("dist/count")).unwrap(), "3");

    fs::remove_file(dir.join("src/function_app.ts")).unwrap();
    expect_rebuilt(&mut watch, true).await;
    drain_until_quiet(&mut watch).await;
    assert_eq!(fs::read_to_string(dir.join("src/types.ts")).unwrap(), "");
    assert_eq!(fs::read_to_string(dir.join("dist/count")).unwrap(), "4");

    write(&dir.join("src/function_app.ts"), "FAIL");
    expect_rebuilt(&mut watch, false).await;
    drain_until_quiet(&mut watch).await;
    assert_eq!(fs::read_to_string(dir.join("dist/count")).unwrap(), "4");
    let error = builder::build(&config).await.unwrap_err();
    assert!(matches!(error, BuildError::Contracts(_)), "{error}");
    assert!(
        error.to_string().contains("Fix the Functions source"),
        "{error}"
    );
    assert!(
        !error.to_string().contains("confidential diagnostic"),
        "{error}"
    );
    write(&dir.join("src/function_app.ts"), "recovered");
    expect_rebuilt(&mut watch, true).await;
    drain_until_quiet(&mut watch).await;
    write(&dir.join("src/new-function.ts"), "new(value: boolean)");
    expect_rebuilt(&mut watch, true).await;
    assert!(
        fs::read_to_string(dir.join("src/types.ts"))
            .unwrap()
            .contains("new(value: boolean)")
    );
    drain_until_quiet(&mut watch).await;
    fs::remove_file(project.join("rayfin/rayfin.yml")).unwrap();
    expect_rebuilt(&mut watch, false).await;
    write(&project.join("rayfin/rayfin.yml"), "CREATED_SECRET");
    expect_rebuilt(&mut watch, true).await;
    assert_eq!(
        fs::read_to_string(dir.join("src/secrets.generated.ts")).unwrap(),
        "CREATED_SECRET"
    );
    watch.stop().await;
}

#[tokio::test]
async fn failed_compilation_refreshes_new_external_dependency_watches() {
    let node = match NodeRuntime::discover().await {
        Ok(node) => node,
        Err(error) => {
            rl_test_support::skip(format_args!("{error}"));
            return;
        }
    };
    let scratch = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let project = scratch.path().join("app");
    let dir = project.join("rayfin/functions");
    let external = scratch.path().join("outside-app/dto.ts");
    write(&external, "FAIL");
    package(&dir, serde_json::json!({ "build": "node build.mjs" }));
    write(
        &project.join("node_modules/@microsoft/rayfin-tools-common/package.json"),
        r#"{"type":"module","exports":{"./_internal/services/functions/node":"./generator.mjs"}}"#,
    );
    write(
        &project.join("node_modules/@microsoft/rayfin-tools-common/generator.mjs"),
        r#"
import fs from 'node:fs/promises';
import path from 'node:path';
export async function generateFunctionsContracts(dir) {
    const source = path.join(dir, 'src/function_app.ts');
    const external = path.resolve(dir, '../../../outside-app/dto.ts');
    const inputs = [source];
    if ((await fs.readFile(source, 'utf8')).includes('EXTERNAL')) inputs.push(external);
    return { inputs, artifacts: [] };
}
"#,
    );
    write(
        &dir.join("build.mjs"),
        r#"
import fs from 'node:fs';
if (fs.readFileSync('src/function_app.ts', 'utf8').includes('EXTERNAL') &&
    fs.readFileSync('../../../outside-app/dto.ts', 'utf8').includes('FAIL')) process.exit(1);
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync('dist/index.js', 'export {};');
"#,
    );
    let mut config = BuildConfig::new(&dir);
    config.contracts = Some(rl_functions::metadata::contracts::ContractsConfig::new(
        node,
        project.join("cache"),
    ));
    builder::build(&config).await.unwrap();
    let mut watch = builder::watch(&config).unwrap();
    write(&dir.join("src/function_app.ts"), "EXTERNAL");
    expect_rebuilt(&mut watch, false).await;
    // No app source edit: only fixing the newly discovered, outside-app DTO must recover.
    write(&external, "export interface Input { value: string }");
    expect_rebuilt(&mut watch, true).await;
    watch.stop().await;
}

#[tokio::test]
async fn failed_generation_recovers_from_external_edits_and_missing_dependency_creation() {
    let node = match NodeRuntime::discover().await {
        Ok(node) => node,
        Err(error) => {
            rl_test_support::skip(format_args!("{error}"));
            return;
        }
    };
    let scratch = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let project = scratch.path().join("app");
    let dir = project.join("rayfin/functions");
    let external = scratch.path().join("outside/dto.ts");
    let missing = scratch.path().join("missing/nested/dto.ts");
    write(&external, "FAIL");
    package(&dir, serde_json::json!({ "build": "node build.mjs" }));
    let generator = project.join("node_modules/@microsoft/rayfin-tools-common");
    write(
        &generator.join("package.json"),
        r#"{"type":"module","exports":{"./_internal/services/functions/node":"./generator.mjs"}}"#,
    );
    write(
        &generator.join("generator.mjs"),
        r#"
import fs from 'node:fs/promises';
import path from 'node:path';
export async function generateFunctionsContracts(dir, { onInputs }) {
    const sourceFile = path.join(dir, 'src/function_app.ts');
    const source = await fs.readFile(sourceFile, 'utf8');
    const inputs = [sourceFile];
    if (source.includes('EXTERNAL')) {
        const external = path.resolve(dir, source.includes('NEW')
            ? '../../../missing/nested/dto.ts' : '../../../outside/dto.ts');
        inputs.push(external, path.dirname(external));
        onInputs(inputs);
        const dto = await fs.readFile(external, 'utf8');
        if (dto.includes('FAIL')) throw new Error('confidential contract diagnostic');
    }
    onInputs(inputs);
    return { inputs, artifacts: [] };
}
"#,
    );
    write(&dir.join("build.mjs"), BUILD_SCRIPT);
    let mut config = BuildConfig::new(&dir);
    config.contracts = Some(rl_functions::metadata::contracts::ContractsConfig::new(
        node,
        project.join("cache"),
    ));
    builder::build(&config).await.unwrap();
    let mut watch = builder::watch(&config).unwrap();
    write(&dir.join("src/function_app.ts"), "EXTERNAL");
    expect_rebuilt(&mut watch, false).await;
    assert_eq!(
        fs::read_to_string(dir.join("dist/count")).unwrap(),
        "1",
        "generation failure must not compile"
    );
    write(&external, "export type Input = string;");
    expect_rebuilt(&mut watch, true).await;

    fs::remove_file(&external).unwrap();
    expect_rebuilt(&mut watch, false).await;
    write(&external, "export type Input = number;");
    expect_rebuilt(&mut watch, true).await;

    write(&dir.join("src/function_app.ts"), "EXTERNAL NEW");
    expect_rebuilt(&mut watch, false).await;
    drain_until_quiet(&mut watch).await;
    write(&scratch.path().join("unrelated.ts"), "export {};");
    assert!(
        timeout(Duration::from_secs(1), watch.next()).await.is_err(),
        "a sibling of the missing dependency is not an input"
    );
    fs::create_dir(scratch.path().join("missing")).unwrap();
    expect_rebuilt(&mut watch, false).await;
    write(&missing, "export type Input = boolean;");
    expect_rebuilt(&mut watch, true).await;

    fs::remove_dir_all(scratch.path().join("missing")).unwrap();
    expect_rebuilt(&mut watch, false).await;
    write(&missing, "export type Input = Date;");
    expect_rebuilt(&mut watch, true).await;

    // A successful build drops old recovery dependencies and their watches.
    write(&dir.join("src/function_app.ts"), "export {};");
    expect_rebuilt(&mut watch, true).await;
    drain_until_quiet(&mut watch).await;
    write(&external, "FAIL");
    write(&missing, "FAIL");
    assert!(
        timeout(Duration::from_secs(1), watch.next()).await.is_err(),
        "removed imports must not accumulate as watched inputs"
    );
    watch.stop().await;
}

#[tokio::test]
async fn without_build_watch_source_changes_rebuild() {
    if !has_node().await {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), serde_json::json!({ "build": "node build.mjs" }));
    write(&dir.path().join("build.mjs"), BUILD_SCRIPT);
    let (sink, lines) = recording_sink();
    let config = config(dir.path(), "node build.mjs", sink);
    builder::build(&config).await.unwrap();

    let mut watch = builder::watch(&config).unwrap();
    assert_eq!(watch.mode(), WatchMode::Rebuild);
    settle().await;

    write(
        &dir.path().join("src").join("function_app.ts"),
        "export const changed = true;\n",
    );
    expect_event(&mut watch, WatchEvent::SourceChanged).await;
    expect_event(&mut watch, WatchEvent::OutputChanged).await;
    assert_eq!(
        fs::read_to_string(dir.path().join("dist").join("index.js")).unwrap(),
        "export const build = 2;\n"
    );
    assert!(
        lines
            .lock()
            .unwrap()
            .contains(&("build".to_owned(), "built 2".to_owned()))
    );
}

#[tokio::test]
async fn build_watch_runs_until_stopped() {
    if !has_node().await {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    package(
        dir.path(),
        serde_json::json!({ "build:watch": "node watch.mjs" }),
    );
    write(
        &dir.path().join("watch.mjs"),
        "import fs from 'node:fs';\n\
         fs.mkdirSync('dist', { recursive: true });\n\
         let beats = 0;\n\
         setInterval(() => fs.writeFileSync('dist/heartbeat', String(beats++)), 100);\n\
         console.log('watching');\n",
    );
    let (sink, lines) = recording_sink();

    let mut watch = builder::watch(&config(dir.path(), "node build.mjs", sink)).unwrap();
    assert_eq!(watch.mode(), WatchMode::Script);
    expect_event(&mut watch, WatchEvent::OutputChanged).await;
    assert!(
        lines
            .lock()
            .unwrap()
            .contains(&("build".to_owned(), "watching".to_owned()))
    );

    watch.stop().await;
    let heartbeat = dir.path().join("dist").join("heartbeat");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let last = fs::read_to_string(&heartbeat).unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        fs::read_to_string(&heartbeat).unwrap(),
        last,
        "build:watch still runs"
    );
}

#[tokio::test]
async fn build_watch_exiting_is_reported() {
    if !has_node().await {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    package(
        dir.path(),
        serde_json::json!({ "build:watch": "node exit.mjs" }),
    );
    write(&dir.path().join("exit.mjs"), "process.exit(2);\n");
    let (sink, _) = recording_sink();

    let mut watch = builder::watch(&config(dir.path(), "node build.mjs", sink)).unwrap();
    let event = timeout(Duration::from_secs(20), watch.next())
        .await
        .unwrap();
    match event {
        Some(WatchEvent::BuildWatchExited(Some(status))) => assert!(!status.success()),
        other => panic!("unexpected {other:?}"),
    }
}
