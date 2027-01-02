//! End-to-end tests of [`tokensave_mcp::serve::run`] over real stdio.
//!
//! `serve::run` reads the process's stdin and writes its stdout, so each test
//! starts this test binary again as a child that runs only [`serve_child`].
//! The child serves on its own pipes, with its own working directory and its
//! own temporary home (set through `Command::env`), so the global database it
//! reads is the one the test prepared. libtest also prints a few lines to the
//! child's stdout; [`response`] skips everything that is not JSON-RPC.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;
use tokensave_mcp::serve::{self, DefaultServeHost, ServeHost, ServeOptions};

/// Set in a child to make [`serve_child`] serve instead of returning.
const CHILD_ENV: &str = "TOKENSAVE_MCP_TEST_SERVE_CHILD";
/// Optional explicit project path for the child (`ServeOptions::path`).
const CHILD_PATH_ENV: &str = "TOKENSAVE_MCP_TEST_SERVE_PATH";
/// Makes the child use [`ReportingHost`] instead of the default host.
const CHILD_REPORTING_HOST_ENV: &str = "TOKENSAVE_MCP_TEST_SERVE_REPORTING_HOST";
/// Makes the child use [`LifecycleHost`], allowing lifecycle writes here.
const CHILD_LIFECYCLE_ROOT_ENV: &str = "TOKENSAVE_MCP_TEST_SERVE_LIFECYCLE_ROOT";
/// Written to stderr by [`ReportingHost::on_project_opened`].
const OPENED_MARKER: &str = "test host: project opened at";
const NO_DEFAULT_PROJECT: &str = "serving with no default project";
const REGISTRY_OPEN_ERROR: &str = "could not open the global project registry at startup";
/// Upper bound for one server run; indexing happens before the spawn.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
const FIXTURE_SYMBOL: &str = "serve_fixture_marker";

/// Reports [`ServeHost::on_project_opened`] on stderr, keeping the default
/// `open_implicit`.
struct ReportingHost;

impl ServeHost for ReportingHost {
    fn on_project_opened(&self, project_root: &Path) {
        eprintln!("{OPENED_MARKER} {}", project_root.display());
    }
}

/// A standalone host that allows lifecycle writes in one directory.
struct LifecycleHost(std::path::PathBuf);

impl ServeHost for LifecycleHost {
    fn lifecycle_roots(&self) -> Vec<std::path::PathBuf> {
        vec![self.0.clone()]
    }
}

/// The server process. A no-op unless a test started this binary as a child.
#[test]
fn serve_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let options = ServeOptions {
        path: std::env::var(CHILD_PATH_ENV).ok(),
        ..ServeOptions::default()
    };
    let lifecycle = std::env::var_os(CHILD_LIFECYCLE_ROOT_ENV)
        .map(|root| LifecycleHost(std::path::PathBuf::from(root)));
    let host: &dyn ServeHost = if let Some(lifecycle) = &lifecycle {
        lifecycle
    } else if std::env::var_os(CHILD_REPORTING_HOST_ENV).is_some() {
        &ReportingHost
    } else {
        &DefaultServeHost
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let code = match runtime.block_on(serve::run(options, host)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("serve failed: {error}");
            1
        }
    };
    // As `serve::run` documents: never drop the runtime, exit instead.
    std::mem::forget(runtime);
    std::process::exit(code);
}

/// This test binary, started as a server child.
fn server(cwd: &Path, home: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["serve_child", "--exact", "--nocapture", "--test-threads=1"])
        .current_dir(cwd)
        .env(CHILD_ENV, "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env_remove(serve::DISABLE_ENV)
        .env_remove(serve::LEGACY_DISABLE_ENV)
        .env_remove(CHILD_PATH_ENV)
        .env_remove(CHILD_REPORTING_HOST_ENV)
        .env_remove(CHILD_LIFECYCLE_ROOT_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

struct Output {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Writes `input`, closes stdin and waits, failing the test on a hang.
fn run(mut command: Command, input: &str) -> Output {
    let mut child = command.spawn().expect("spawn server child");
    let stdout = drain(child.stdout.take().expect("stdout"));
    let stderr = drain(child.stderr.take().expect("stderr"));
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    let status = wait_with_timeout(&mut child);
    Output {
        status,
        stdout: stdout.join().expect("stdout reader"),
        stderr: stderr.join().expect("stderr reader"),
    }
}

fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        pipe.read_to_string(&mut text).expect("read child output");
        text
    })
}

fn wait_with_timeout(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + RUN_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the server did not exit within {RUN_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// An MCP session: `initialize` with `roots`, then `requests`, then EOF.
fn session(roots: &[&Path], requests: &[Value]) -> String {
    let roots: Vec<Value> = roots
        .iter()
        .map(|root| json!({"uri": file_uri(root), "name": "root"}))
        .collect();
    let mut lines = vec![
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "tokensave-mcp-serve-test", "version": "0"},
            "roots": roots,
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ];
    lines.extend_from_slice(requests);
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn file_uri(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

fn search_fixture() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "tokensave_search", "arguments": {"query": FIXTURE_SYMBOL}}})
}

fn verify_request(arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "tokensave_verify", "arguments": arguments}})
}

/// The JSON-RPC response with `id`, from the server's stdout. libtest's
/// `test serve_child ... ` has no newline, so the first message shares its
/// line; each line is read from its first `{`.
fn response(stdout: &str, id: u64) -> Value {
    stdout
        .lines()
        .filter_map(|line| line.find('{').map(|start| &line[start..]))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|message| message["id"] == json!(id))
        .unwrap_or_else(|| panic!("no response with id {id} in:\n{stdout}"))
}

/// Asserts that the search reached the fixture project's index.
fn assert_served_the_fixture(output: &Output) {
    assert!(output.status.success(), "serve failed: {}", output.stderr);
    assert!(
        !output.stderr.contains(NO_DEFAULT_PROJECT),
        "stderr: {}",
        output.stderr
    );
    assert!(response(&output.stdout, 0)["result"]["serverInfo"].is_object());
    let result = response(&output.stdout, 1);
    assert!(
        result.to_string().contains(FIXTURE_SYMBOL),
        "search did not find the fixture symbol: {result}"
    );
}

/// A small Rust project in `dir`, indexed.
fn index_project(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).expect("src dir");
    std::fs::write(
        dir.join("src").join("lib.rs"),
        format!("pub fn {FIXTURE_SYMBOL}() -> u32 {{ 42 }}\n"),
    )
    .expect("write fixture");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let cg = tokensave_mcp::tokensave::TokenSave::init(dir)
            .await
            .expect("init fixture index");
        cg.index_all().await.expect("index fixture");
    });
}

fn indexed_project() -> TempDir {
    let project = tempfile::tempdir().expect("project dir");
    index_project(project.path());
    project
}

/// Registers `projects` in the global database of the child home `home`.
fn register(home: &Path, projects: &[&Path]) {
    let db = tokensave_mcp::config::get_global_tokensave_dir(home).join("global.db");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let gdb = tokensave_mcp::global_db::GlobalDb::open_at(&db)
            .await
            .expect("open the child's global database");
        for project in projects {
            gdb.upsert(project, 0).await;
        }
    });
}

fn git(cwd: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn without_any_project_it_serves_with_no_default_project() {
    let cwd = tempfile::tempdir().expect("cwd");
    let home = tempfile::tempdir().expect("home");
    let input = session(
        &[],
        &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})],
    );
    let output = run(server(cwd.path(), home.path()), &input);

    assert!(output.status.success(), "serve failed: {}", output.stderr);
    assert!(
        output.stderr.contains(NO_DEFAULT_PROJECT),
        "stderr: {}",
        output.stderr
    );
    assert!(!output.stderr.contains(REGISTRY_OPEN_ERROR));
    let tools = &response(&output.stdout, 1)["result"]["tools"];
    assert!(
        tools.as_array().is_some_and(|tools| !tools.is_empty()),
        "tools/list: {tools}"
    );
    assert!(
        !tokensave_mcp::config::get_tokensave_dir(cwd.path()).exists(),
        "the default host must never initialize a repository"
    );
}

#[test]
fn unavailable_registry_is_reported_and_startup_still_answers() {
    let cwd = tempfile::tempdir().expect("cwd");
    let home = tempfile::tempdir().expect("home");
    let registry_dir = tokensave_mcp::config::get_global_tokensave_dir(home.path());
    std::fs::create_dir_all(registry_dir.join("global.db")).expect("block opening global.db");
    let output = run(server(cwd.path(), home.path()), &session(&[], &[]));

    assert!(output.status.success(), "serve failed: {}", output.stderr);
    assert!(
        output.stderr.contains(REGISTRY_OPEN_ERROR),
        "{}",
        output.stderr
    );
    assert!(response(&output.stdout, 0)["result"]["serverInfo"].is_object());
}

#[test]
fn it_serves_the_project_that_owns_the_working_directory() {
    let project = indexed_project();
    let home = tempfile::tempdir().expect("home");
    let mut command = server(&project.path().join("src"), home.path());
    command.env(CHILD_REPORTING_HOST_ENV, "1");
    let output = run(command, &session(&[], &[search_fixture()]));

    assert_served_the_fixture(&output);
    assert!(
        output.stderr.contains(OPENED_MARKER),
        "the host was not told about the opened project: {}",
        output.stderr
    );
}

#[test]
fn it_falls_back_to_the_registered_project() {
    let project = indexed_project();
    let cwd = tempfile::tempdir().expect("cwd");
    let home = tempfile::tempdir().expect("home");
    register(home.path(), &[project.path()]);
    let output = run(
        server(cwd.path(), home.path()),
        &session(&[], &[search_fixture()]),
    );

    assert_served_the_fixture(&output);
}

#[test]
fn it_falls_back_to_the_mcp_roots_and_still_answers_initialize() {
    let project = indexed_project();
    let cwd = tempfile::tempdir().expect("cwd");
    let home = tempfile::tempdir().expect("home");
    // Unix exercises a symlink. Windows exercises the direct subdirectory path.
    let src = project.path().join("src");
    #[cfg(unix)]
    let src = {
        let linked = cwd.path().join("linked-src");
        std::os::unix::fs::symlink(src, &linked).expect("symlink the project subdirectory");
        linked
    };
    let output = run(
        server(cwd.path(), home.path()),
        &session(&[&src], &[search_fixture()]),
    );

    // `assert_served_the_fixture` also checks the reply to the peeked
    // `initialize` line.
    assert_served_the_fixture(&output);
}

#[test]
fn linked_worktrees_require_opt_in_to_share_the_main_index() {
    let parent = tempfile::tempdir().expect("parent dir");
    let main = parent.path().join("main");
    std::fs::create_dir_all(&main).expect("main dir");
    git(&main, &["init", "-q", "-b", "main"]);
    index_project(&main);
    git(&main, &["add", "src"]);
    git(&main, &["commit", "-q", "-m", "fixture"]);
    let external = parent.path().join("external space");
    let nested = main.join("nested");
    for linked in [&external, &nested] {
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &linked.to_string_lossy(),
                "HEAD",
            ],
        );
    }
    let home = tempfile::tempdir().expect("home");
    register(home.path(), &[&main]);
    for linked in [&external, &nested] {
        let mut explicit = search_fixture();
        explicit["id"] = json!(2);
        explicit["params"]["arguments"]["graph_root"] = json!(main);
        let output = run(
            server(&linked.join("src"), home.path()),
            &session(&[], &[search_fixture(), explicit]),
        );

        assert!(output.status.success(), "serve failed: {}", output.stderr);
        assert!(
            output.stderr.contains(NO_DEFAULT_PROJECT),
            "{}",
            output.stderr
        );
        assert!(
            output.stderr.contains("tokensave init"),
            "{}",
            output.stderr
        );
        assert!(response(&output.stdout, 1)["error"].is_object());
        let explicit = response(&output.stdout, 2);
        assert!(
            explicit["result"].to_string().contains(FIXTURE_SYMBOL),
            "{explicit}"
        );
        assert!(!tokensave_mcp::config::holds_project_index(linked));
    }

    let mut config = tokensave_mcp::config::load_config(&main).expect("load config");
    config.share_with_worktrees = true;
    tokensave_mcp::config::save_config(&main, &config).expect("save config");
    for linked in [&external, &nested] {
        let output = run(
            server(&linked.join("src"), home.path()),
            &session(&[], &[search_fixture()]),
        );
        assert_served_the_fixture(&output);
        let shared = response(&output.stdout, 1);
        assert!(
            shared.to_string().contains("different git worktree"),
            "{shared}"
        );
        assert!(!tokensave_mcp::config::holds_project_index(linked));
    }
}

/// Exercise the selector over stdio with a server launched outside the project.
#[test]
fn graph_root_aliases_select_the_checkout_after_initialization() {
    let workspace = tempfile::tempdir().expect("workspace");
    let checkout = workspace.path().join("work").join("checkout with spaces");
    std::fs::create_dir_all(&checkout).expect("checkout");
    git(&checkout, &["init", "-q", "-b", "main"]);
    let launcher = workspace.path().join("launcher");
    std::fs::create_dir(&launcher).expect("launcher");
    git(&launcher, &["init", "-q", "-b", "main"]);
    let home = tempfile::tempdir().expect("home");

    let canonical = checkout.canonicalize().expect("canonical checkout path");
    let ordinary = dunce::simplified(&canonical);
    #[cfg(windows)]
    {
        assert!(canonical.to_string_lossy().starts_with(r"\\?\"));
        assert!(!ordinary.to_string_lossy().starts_with(r"\\?\"));
    }
    let status = |id, root: &Path| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "tokensave_status", "arguments": {"graph_root": root}}})
    };
    let before = run(
        server(&launcher, home.path()),
        &session(
            &[],
            &[
                status(1, ordinary),
                status(2, &canonical),
                status(3, &canonical.join("missing directory")),
            ],
        ),
    );
    assert!(before.status.success(), "serve failed: {}", before.stderr);
    for id in [1, 2] {
        let reply = response(&before.stdout, id);
        let message = reply["error"]["message"].as_str().expect("selector error");
        assert!(
            message.contains("not an initialized TokenSave project root")
                && message.contains("tokensave init"),
            "{reply}"
        );
    }
    let missing = response(&before.stdout, 3);
    let message = missing["error"]["message"]
        .as_str()
        .expect("missing-path error");
    assert!(message.contains("could not be canonicalized"), "{missing}");
    assert!(!message.contains("tokensave init"), "{missing}");
    assert!(!tokensave_mcp::config::holds_project_index(&checkout));

    index_project(&checkout);
    let search = |id, root: &Path| {
        let mut call = search_fixture();
        call["id"] = json!(id);
        call["params"]["arguments"]["graph_root"] = json!(root);
        call
    };
    let after = run(
        server(&launcher, home.path()),
        &session(
            &[],
            &[
                status(1, ordinary),
                status(2, &canonical),
                search(3, ordinary),
                search(4, &canonical),
            ],
        ),
    );
    assert!(after.status.success(), "serve failed: {}", after.stderr);
    for id in [1, 2] {
        let reply = response(&after.stdout, id);
        assert!(reply["result"].is_object(), "{reply}");
    }
    for id in [3, 4] {
        let reply = response(&after.stdout, id);
        let items = reply["result"]["content"]
            .as_array()
            .expect("search content");
        assert!(
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .any(|text| {
                    text.contains("count: 1")
                        && text.replace('\\', "/").contains("src/lib.rs")
                        && text.contains(FIXTURE_SYMBOL)
                }),
            "{reply}"
        );
    }
}

#[test]
fn an_explicit_path_without_an_index_gets_no_fallback() {
    let project = indexed_project();
    let empty = tempfile::tempdir().expect("explicit path");
    let home = tempfile::tempdir().expect("home");
    register(home.path(), &[project.path()]);
    let mut command = server(project.path(), home.path());
    command.env(CHILD_PATH_ENV, empty.path());
    let output = run(command, &session(&[], &[]));

    assert!(output.status.success(), "serve failed: {}", output.stderr);
    assert!(
        output.stderr.contains(NO_DEFAULT_PROJECT),
        "stderr: {}",
        output.stderr
    );
}

#[test]
fn the_disable_variable_stops_serve_before_it_answers() {
    let project = indexed_project();
    let home = tempfile::tempdir().expect("home");
    let mut command = server(project.path(), home.path());
    command.env(serve::DISABLE_ENV, "true");
    let output = run(command, &session(&[], &[search_fixture()]));

    assert!(output.status.success(), "serve failed: {}", output.stderr);
    assert!(
        !output.stdout.contains("\"jsonrpc\""),
        "stdout: {}",
        output.stdout
    );
}

#[test]
fn verify_reports_source_drift_without_syncing() {
    let project = indexed_project();
    let home = tempfile::tempdir().expect("home");
    let run_verify = || {
        let output = run(
            server(project.path(), home.path()),
            &session(&[], &[verify_request(json!({}))]),
        );
        assert!(output.status.success(), "serve failed: {}", output.stderr);
        let reply = response(&output.stdout, 1);
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().expect("text result");
        assert_eq!(
            serde_json::from_str::<Value>(text).expect("JSON text result"),
            result["structuredContent"]
        );
        result["structuredContent"].clone()
    };

    let clean = run_verify();
    assert_eq!(clean["exit_code"], 0, "{clean}");
    assert_eq!(clean["report"]["checked_files"], 1, "{clean}");

    // Start outside the now-stale project so startup catch-up cannot refresh it.
    let launcher = tempfile::tempdir().expect("launcher");
    git(launcher.path(), &["init", "-q", "-b", "main"]);
    register(home.path(), &[project.path()]);
    let source = project.path().join("src/lib.rs");
    std::fs::write(
        &source,
        "pub fn modified() {}
",
    )
    .expect("edit source");
    std::fs::File::options()
        .write(true)
        .open(&source)
        .expect("open source")
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .expect("set distinct mtime");
    for _ in 0..2 {
        let output = run(
            server(launcher.path(), home.path()),
            &session(
                &[],
                &[verify_request(json!({"project_root": project.path()}))],
            ),
        );
        assert!(output.status.success(), "serve failed: {}", output.stderr);
        let reply = response(&output.stdout, 1);
        let drift = &reply["result"]["structuredContent"];
        assert_eq!(drift["exit_code"], 1, "{reply}");
        assert_eq!(
            drift["report"]["diagnostics"][0]["code"], "SOURCE_STALE",
            "{reply}"
        );
    }
}

#[test]
fn verify_diagnoses_unopenable_registered_indexes_and_rejects_other_roots() {
    let project = tempfile::tempdir().expect("project");
    let launcher = tempfile::tempdir().expect("launcher");
    let home = tempfile::tempdir().expect("home");
    let verify = |arguments, path| {
        let mut command = server(launcher.path(), home.path());
        command.env(CHILD_PATH_ENV, launcher.path());
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = run(command, &session(&[], &[verify_request(arguments)]));
        assert!(output.status.success(), "serve failed: {}", output.stderr);
        response(&output.stdout, 1)
    };

    let args = json!({"project_root": project.path()});
    let refused = verify(args.clone(), Some(""));
    assert_eq!(refused["error"]["code"], -32602, "{refused}");

    register(home.path(), &[project.path()]);
    let uninitialized = verify(args.clone(), Some(""));
    let report = &uninitialized["result"]["structuredContent"];
    assert_eq!(report["exit_code"], 2, "{uninitialized}");
    assert_eq!(
        report["report"]["diagnostics"][0]["code"],
        "PROJECT_NOT_INITIALIZED"
    );
    let state = tokensave_mcp::config::get_tokensave_dir(project.path());
    assert!(!state.exists(), "{uninitialized}");
    std::fs::create_dir_all(&state).expect("create project state");
    std::fs::write(state.join("config.json"), "{}").expect("write project config");

    let lock = tokensave_mcp::tokensave::try_acquire_sync_lock(project.path()).expect("sync lock");
    // The core lock probe uses the platform's process-listing utility.
    let syncing = verify(args.clone(), None);
    let report = &syncing["result"]["structuredContent"];
    assert_eq!(report["exit_code"], 2, "{syncing}");
    assert_eq!(
        report["report"]["diagnostics"][0]["code"],
        "SYNC_IN_PROGRESS"
    );
    drop(lock);

    let missing = verify(args.clone(), Some(""));
    let report = &missing["result"]["structuredContent"];
    assert_eq!(report["exit_code"], 2, "{missing}");
    assert_eq!(
        report["report"]["diagnostics"][0]["code"],
        "DATABASE_MISSING"
    );

    let db = state.join("tokensave.db");
    let invalid = vec![b'x'; 4096];
    std::fs::write(&db, &invalid).expect("write corrupt index");
    let corrupt = verify(args, Some(""));
    let report = &corrupt["result"]["structuredContent"];
    assert_eq!(report["exit_code"], 2, "{corrupt}");
    assert_eq!(report["report"]["diagnostics"][0]["code"], "VERIFY_FAILED");
    assert_eq!(std::fs::read(db).expect("read corrupt index"), invalid);
}

/// tokensave-dev/tokensave-mcp#40: a standalone host with an empty registry
/// and no `tokensave` binary initializes a repository through MCP, then
/// queries it in the same session.
#[test]
fn a_standalone_host_initializes_and_queries_without_the_cli() {
    let workspace = tempfile::tempdir().expect("workspace");
    let repo = dunce::canonicalize(workspace.path())
        .expect("canonical workspace")
        .join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::write(
        repo.join("src").join("lib.rs"),
        format!("pub fn {FIXTURE_SYMBOL}() -> u32 {{ 42 }}\n"),
    )
    .expect("write fixture");
    git(&repo, &["init", "-q", "-b", "main"]);
    let cwd = tempfile::tempdir().expect("cwd");
    let home = tempfile::tempdir().expect("home");
    let empty_path = tempfile::tempdir().expect("empty PATH");

    let root = repo.to_string_lossy().into_owned();
    let mut command = server(cwd.path(), home.path());
    command
        .env(CHILD_LIFECYCLE_ROOT_ENV, workspace.path())
        // No `tokensave` (or any other) binary to fall back on.
        .env("PATH", empty_path.path());
    let input = session(
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "tokensave_init", "arguments": {"path": root}}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "tokensave_search",
                "arguments": {"query": FIXTURE_SYMBOL, "graph_root": root}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "tokensave_init", "arguments": {"path": root}}}),
        ],
    );
    let output = run(command, &input);

    assert!(output.status.success(), "serve failed: {}", output.stderr);
    assert!(
        output.stderr.contains(NO_DEFAULT_PROJECT),
        "{}",
        output.stderr
    );
    let tools = response(&output.stdout, 1)["result"]["tools"].clone();
    assert!(
        tools
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "tokensave_init")),
        "tools/list: {tools}"
    );
    let init = response(&output.stdout, 2);
    assert_eq!(
        init["result"]["structuredContent"]["status"], "initialized",
        "{init}"
    );
    let search = response(&output.stdout, 3);
    assert!(
        search.to_string().contains(FIXTURE_SYMBOL),
        "search did not find the fixture symbol: {search}"
    );
    let again = response(&output.stdout, 4);
    assert_eq!(
        again["result"]["structuredContent"]["status"], "already_initialized",
        "{again}"
    );
    let db = tokensave_mcp::config::get_global_tokensave_dir(home.path()).join("global.db");
    let registered = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(tokensave_mcp::global_db::GlobalDb::read_project_paths(&db))
        .unwrap_or_default();
    assert_eq!(
        registered,
        vec![tokensave_mcp::global_db::normalize_project_key(&repo)],
        "the new project is registered"
    );
}

/// #78: keep stdin open and idle during each Git query. Sending the next
/// request or EOF early can unblock an inherited Windows pipe and mask a hang.
#[test]
fn live_init_keeps_default_git_exclusion() {
    live_init(false);
    live_init(true);
}

fn live_init(already_ignored: bool) {
    use std::io::{BufRead, BufReader};
    let workspace = tempfile::tempdir().expect("workspace");
    let repo = dunce::canonicalize(workspace.path())
        .expect("workspace path")
        .join("new repo");
    std::fs::create_dir(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(
        repo.join("lib.rs"),
        format!("pub fn {FIXTURE_SYMBOL}() {{}}\n"),
    )
    .expect("source");
    if already_ignored {
        std::fs::write(repo.join(".gitignore"), ".tokensave/\n").expect("ignore file");
    }
    let outside = tempfile::tempdir().expect("outside");
    git(outside.path(), &["init", "-q", "-b", "main"]);
    let home = tempfile::tempdir().expect("home");
    let mut child = server(workspace.path(), home.path())
        .env(CHILD_LIFECYCLE_ROOT_ENV, workspace.path())
        .env("GIT_CONFIG_GLOBAL", home.path().join("no-global-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .spawn()
        .expect("spawn server");
    let stderr = drain(child.stderr.take().expect("stderr"));
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            if let Some(message) = line
                .find('{')
                .and_then(|i| serde_json::from_str::<Value>(&line[i..]).ok())
            {
                if message["id"].is_number() && tx.send(message).is_err() {
                    break;
                }
            }
        }
    });
    let mut stdin = child.stdin.take().expect("stdin");
    let mut request = |id: u64, input: String| {
        let start = Instant::now();
        stdin.write_all(input.as_bytes()).expect("write request");
        let reply = rx
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|error| {
                let _ = child.kill();
                let _ = child.wait();
                panic!("live request {id} failed with stdin open: {error}");
            });
        eprintln!("live request {id} completed in {:?}", start.elapsed());
        assert_eq!(reply["id"], id, "{reply}");
        reply["result"].clone()
    };
    request(0, session(&[], &[]));
    let mut call = |id: u64, name: &str, arguments: Value| {
        let input = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        request(id, format!("{input}\n"))
    };
    let denied = call(1, "tokensave_init", json!({"path":outside.path()}));
    let init = call(2, "tokensave_init", json!({"path":repo}));
    let search = call(
        3,
        "tokensave_search",
        json!({"query":FIXTURE_SYMBOL,"graph_root":repo}),
    );
    drop(stdin);
    let status = wait_with_timeout(&mut child);
    reader.join().expect("stdout reader");
    assert!(status.success(), "{:?}", stderr.join());
    assert_eq!(
        denied["structuredContent"]["error"]["code"], "UNAUTHORIZED_TARGET",
        "{denied}"
    );
    let expected = if already_ignored {
        "already_excluded"
    } else {
        "added"
    };
    assert_eq!(init["structuredContent"]["git_exclude"], expected, "{init}");
    assert_eq!(init["structuredContent"]["status"], "initialized", "{init}");
    git(&repo, &["check-ignore", "-q", ".tokensave/tokensave.db"]);
    assert_ne!(search["isError"], true, "{search}");
    assert!(
        search.to_string().contains("lib.rs") && search.to_string().contains(FIXTURE_SYMBOL),
        "{search}"
    );
}
