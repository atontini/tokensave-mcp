//! Server-level tests of the lifecycle tools (tokensave-dev/tokensave-mcp#40).
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "test setup failures should abort the test"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use super::*;

const SYMBOL: &str = "lifecycle_fixture_marker";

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

/// A git repository with one Rust source file, not indexed.
fn repository(parent: &Path, name: &str) -> PathBuf {
    let root = dunce::canonicalize(parent)
        .expect("canonical parent")
        .join(name);
    std::fs::create_dir_all(root.join("src")).expect("src dir");
    std::fs::write(
        root.join("src").join("lib.rs"),
        format!("pub fn {SYMBOL}() -> u32 {{ 42 }}\n"),
    )
    .expect("write source");
    git(&root, &["init", "-q", "-b", "main"]);
    root
}

async fn call(server: &Arc<McpServer>, name: &str, arguments: Value) -> Value {
    let request: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    }))
    .expect("valid request");
    let response = Box::pin(server.handle_request(&request))
        .await
        .expect("a response");
    serde_json::to_value(response).expect("serializable response")
}

/// The `structuredContent` of a successful lifecycle result.
async fn ok(server: &Arc<McpServer>, name: &str, arguments: Value) -> Value {
    let response = call(server, name, arguments).await;
    let result = &response["result"];
    assert_ne!(result["isError"], true, "{response}");
    result["structuredContent"].clone()
}

/// The error code of a failed lifecycle result.
async fn failure_code(server: &Arc<McpServer>, name: &str, arguments: Value) -> String {
    let response = call(server, name, arguments).await;
    let result = &response["result"];
    assert_eq!(result["isError"], true, "{response}");
    result["structuredContent"]["error"]["code"]
        .as_str()
        .expect("an error code")
        .to_owned()
}

fn text_of(response: &Value) -> String {
    response["result"]["content"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn listed_tools(server: &McpServer) -> Vec<String> {
    let response = serde_json::to_value(server.handle_tools_list(json!(1))).unwrap();
    response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_server_without_projects_initializes_and_then_queries_a_repository() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repository(parent.path(), "repo");
    let server = McpServer::new_without_project(Vec::new()).await;
    server.set_lifecycle_roots(vec![repo.clone()]);

    // Discoverable before any area is revealed.
    assert!(listed_tools(&server).contains(&"tokensave_init".to_string()));

    let path = repo.to_string_lossy().into_owned();
    let summary = ok(&server, "tokensave_init", json!({ "path": path })).await;
    assert_eq!(summary["status"], "initialized", "{summary}");
    assert_eq!(summary["project_root"], path.as_str());
    assert!(summary["files"].as_u64().unwrap() >= 1, "{summary}");
    assert!(summary["nodes"].as_u64().unwrap() >= 1, "{summary}");
    assert!(crate::tokensave::TokenSave::is_initialized(&repo));

    // The new index answers at once, without a restart.
    let search = call(
        &server,
        "tokensave_search",
        json!({ "query": SYMBOL, "graph_root": path }),
    )
    .await;
    assert!(text_of(&search).contains(SYMBOL), "{search}");

    // Repeating the call is safe and reports the existing index.
    let again = ok(&server, "tokensave_init", json!({ "path": path })).await;
    assert_eq!(again["status"], "already_initialized", "{again}");
    // A directory inside the project gets the project, not a nested index.
    let nested = repo.join("src").to_string_lossy().into_owned();
    let inner = ok(&server, "tokensave_init", json!({ "path": nested })).await;
    assert_eq!(inner["status"], "already_initialized", "{inner}");
    assert_eq!(inner["project_root"], path.as_str());
    assert!(!crate::config::get_tokensave_dir(&repo.join("src")).exists());
    server.shutdown().await;
}

#[tokio::test]
async fn writes_outside_authorized_roots_are_refused() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repository(parent.path(), "repo");
    let allowed = repository(parent.path(), "allowed");
    let server = McpServer::new_without_project(Vec::new()).await;
    let path = repo.to_string_lossy().into_owned();

    assert_eq!(
        failure_code(&server, "tokensave_init", json!({ "path": path })).await,
        "UNAUTHORIZED_TARGET"
    );
    server.set_lifecycle_roots(vec![allowed]);
    assert_eq!(
        failure_code(&server, "tokensave_init", json!({ "path": path })).await,
        "UNAUTHORIZED_TARGET"
    );
    assert!(!crate::config::get_tokensave_dir(&repo).exists());

    // Index it out of band: sync is refused there as well.
    let cg = crate::tokensave::TokenSave::init(&repo).await.unwrap();
    cg.index_all().await.unwrap();
    assert_eq!(
        failure_code(&server, "tokensave_sync", json!({ "path": path })).await,
        "UNAUTHORIZED_TARGET"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_targets_and_arguments_are_rejected() {
    let parent = tempfile::tempdir().unwrap();
    let plain = dunce::canonicalize(parent.path()).unwrap().join("plain");
    std::fs::create_dir_all(plain.join("src")).unwrap();
    std::fs::write(plain.join("src/lib.rs"), "pub fn plain() {}\n").unwrap();
    let server = McpServer::new_without_project(Vec::new()).await;
    server.set_lifecycle_roots(vec![plain.clone()]);

    for path in [
        "relative/dir".to_string(),
        plain.join("missing").to_string_lossy().into_owned(),
    ] {
        assert_eq!(
            failure_code(&server, "tokensave_init", json!({ "path": path })).await,
            "INVALID_PATH"
        );
    }
    // No default project, no client roots, no path.
    assert_eq!(
        failure_code(&server, "tokensave_init", json!({})).await,
        "NO_TARGET"
    );
    assert_eq!(
        failure_code(&server, "tokensave_sync", json!({})).await,
        "NO_TARGET"
    );

    // Outside a git working tree only with explicit consent.
    let path = plain.to_string_lossy().into_owned();
    assert_eq!(
        failure_code(&server, "tokensave_init", json!({ "path": path })).await,
        "NON_GIT_TARGET"
    );
    assert!(!crate::config::get_tokensave_dir(&plain).exists());
    let summary = ok(
        &server,
        "tokensave_init",
        json!({ "path": path, "allow_non_git": true }),
    )
    .await;
    assert_eq!(summary["status"], "initialized", "{summary}");
    assert_eq!(summary["git_exclude"], "not_applicable", "{summary}");

    // Graph selectors keep their read-only meaning: they are not arguments
    // of the lifecycle tools.
    let selected = call(&server, "tokensave_sync", json!({ "graph_root": path })).await;
    assert_eq!(selected["error"]["code"], json!(-32_602), "{selected}");
    let uninitialized = repository(parent.path(), "fresh");
    server.set_lifecycle_roots(vec![plain, uninitialized.clone()]);
    assert_eq!(
        failure_code(
            &server,
            "tokensave_sync",
            json!({ "path": uninitialized.to_string_lossy() })
        )
        .await,
        "NOT_INITIALIZED"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn sync_updates_the_served_project_incrementally_and_in_full() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repository(parent.path(), "repo");
    let cg = crate::tokensave::TokenSave::init(&repo).await.unwrap();
    cg.index_all().await.unwrap();
    let server = McpServer::new(cg, None).await;
    // The startup catch-up sync must not absorb the edits below.
    assert!(
        server
            .wait_for_startup_catch_up(std::time::Duration::from_secs(60))
            .await
    );

    std::fs::write(repo.join("src/added.rs"), "pub fn lifecycle_added() {}\n").unwrap();
    std::fs::remove_file(repo.join("src/lib.rs")).unwrap();
    let summary = ok(&server, "tokensave_sync", json!({})).await;
    assert_eq!(summary["status"], "synced", "{summary}");
    assert_eq!(summary["mode"], "incremental", "{summary}");
    assert_eq!(summary["files_added"], 1, "{summary}");
    assert_eq!(summary["files_removed"], 1, "{summary}");
    assert_eq!(summary["project_root"], repo.to_string_lossy().as_ref());

    let nothing = ok(&server, "tokensave_sync", json!({})).await;
    assert_eq!(nothing["files_added"], 0, "{nothing}");
    assert_eq!(nothing["files_modified"], 0, "{nothing}");
    assert_eq!(nothing["files_removed"], 0, "{nothing}");

    let full = ok(&server, "tokensave_sync", json!({ "force": true })).await;
    assert_eq!(full["mode"], "full", "{full}");
    assert_eq!(full["files"], 1, "{full}");

    // Another process holding the sync lock makes the call retryable.
    let busy = {
        let _lock = crate::tokensave::try_acquire_sync_lock(&repo).unwrap();
        failure_code(&server, "tokensave_sync", json!({})).await
    };
    assert_eq!(busy, "INDEX_BUSY");

    // init on the served project is a no-op.
    let init = ok(&server, "tokensave_init", json!({})).await;
    assert_eq!(init["status"], "already_initialized", "{init}");
    server.shutdown().await;
}

#[tokio::test]
async fn gain_reports_the_savings_ledger() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repository(parent.path(), "repo");
    let cg = crate::tokensave::TokenSave::init(&repo).await.unwrap();
    cg.index_all().await.unwrap();
    let server = McpServer::new(cg, None).await;
    let db = crate::global_db::GlobalDb::open()
        .await
        .expect("sandbox ledger");
    let now = crate::tokensave::current_timestamp();
    let key = repo.to_string_lossy().into_owned();
    db.record_savings(&key, "tokensave_context", 1_000, 100, now)
        .await;
    db.record_savings(&key, "tokensave_search", 500, 100, now)
        .await;

    let total = ok(&server, "tokensave_gain", json!({})).await;
    assert_eq!(total["saved_tokens"], 1_300, "{total}");
    assert_eq!(total["calls"], 2, "{total}");
    assert_eq!(total["range"], "30d");
    assert!(total.get("usd").is_none(), "no host pricing: {total}");

    let tools = ok(&server, "tokensave_gain", json!({ "group_by": "tool" })).await;
    assert_eq!(tools["tools"].as_array().unwrap().len(), 2, "{tools}");
    let days = ok(
        &server,
        "tokensave_gain",
        json!({ "group_by": "day", "range": "all" }),
    )
    .await;
    assert_eq!(days["days"][0]["saved_tokens"], 1_300, "{days}");

    let all = ok(&server, "tokensave_gain", json!({ "all": true })).await;
    assert_eq!(all["project"], "ALL");
    assert!(all["saved_tokens"].as_u64().unwrap() >= 1_300, "{all}");

    assert_eq!(
        failure_code(&server, "tokensave_gain", json!({ "range": "year" })).await,
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        failure_code(
            &server,
            "tokensave_gain",
            json!({ "all": true, "path": key })
        )
        .await,
        "INVALID_ARGUMENT"
    );
    server.shutdown().await;
}

/// Runs `server` over the in-memory transport, answering `roots/list` with
/// `roots`, and returns the response to one `tools/call`.
pub(super) async fn call_with_client_roots(
    server: &Arc<McpServer>,
    roots: &[&Path],
    name: &str,
    arguments: Value,
) -> Value {
    use crate::mcp::transport::{ChannelTransport, McpTransport};
    let (transport, to_server, mut from_server) = ChannelTransport::new();
    let (reader, writer) = transport.split();
    let running = Arc::clone(server);
    let loop_task =
        tokio::spawn(async move { Box::pin(running.run_with_halves(reader, writer, None)).await });
    let send = |message: Value| to_server.send(message.to_string()).expect("send");
    send(
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {"roots": {}},
            "clientInfo": {"name": "lifecycle-test", "version": "0"}
        }}),
    );
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}}));
    let roots: Vec<Value> = roots
        .iter()
        .map(|root| json!({"uri": format!("file://{}", root.to_string_lossy().replace('\\', "/")), "name": "root"}))
        .collect();
    let response = loop {
        let line = tokio::time::timeout(std::time::Duration::from_secs(120), from_server.recv())
            .await
            .expect("server answered in time")
            .expect("server output");
        let message: Value = serde_json::from_str(line.trim()).expect("JSON-RPC line");
        if message["method"] == "roots/list" {
            send(json!({"jsonrpc": "2.0", "id": message["id"], "result": {"roots": roots}}));
        } else if message["id"] == 7 {
            break message;
        }
    };
    drop(to_server);
    let _ = loop_task.await;
    response
}

#[cfg(unix)]
#[tokio::test]
async fn client_roots_authorize_and_select_the_target() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repository(parent.path(), "repo");
    let server = McpServer::new_without_project(Vec::new()).await;

    // The client opened `repo/src`; init indexes the working tree around it.
    let response =
        call_with_client_roots(&server, &[&repo.join("src")], "tokensave_init", json!({})).await;
    let summary = &response["result"]["structuredContent"];
    assert_eq!(summary["status"], "initialized", "{response}");
    assert_eq!(summary["project_root"], repo.to_string_lossy().as_ref());

    let other = repository(parent.path(), "other");
    let server = McpServer::new_without_project(Vec::new()).await;
    let response =
        call_with_client_roots(&server, &[&repo, &other], "tokensave_init", json!({})).await;
    assert_eq!(
        response["result"]["structuredContent"]["error"]["code"], "AMBIGUOUS_TARGET",
        "{response}"
    );
    assert!(!crate::config::get_tokensave_dir(&other).exists());
}

#[tokio::test]
async fn workspace_root_notifications_route_one_live_session_across_checkouts() {
    use crate::mcp::transport::{ChannelTransport, McpTransport};

    async fn index(root: &Path) -> TokenSave {
        let graph = TokenSave::init(root).await.expect("initialize fixture");
        graph.index_all().await.expect("index fixture");
        graph.db().checkpoint().await.expect("checkpoint fixture");
        graph
    }

    fn set_marker(root: &Path, marker: &str) {
        std::fs::write(
            root.join("src/lib.rs"),
            format!("pub fn workspace_route_{marker}() {{}}\n"),
        )
        .expect("write fixture marker");
    }

    let parent = tempfile::tempdir().expect("create fixture directory");
    let startup = repository(parent.path(), "startup");
    set_marker(&startup, "startup");
    let server = McpServer::new(index(&startup).await, None).await;
    let sibling = repository(parent.path(), "sibling");
    set_marker(&sibling, "sibling");
    drop(index(&sibling).await);
    let nested = repository(&startup, "nested");
    set_marker(&nested, "nested");

    let (transport, to_server, mut from_server) = ChannelTransport::new();
    let (reader, writer) = transport.split();
    let running = Arc::clone(&server);
    let loop_task =
        tokio::spawn(async move { Box::pin(running.run_with_halves(reader, writer, None)).await });
    let send = |message: Value| to_server.send(message.to_string()).expect("send");
    send(json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18", "capabilities": {"roots": {"listChanged": true}},
            "clientInfo": {"name": "workspace-test", "version": "0"}
        }
    }));
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let within_startup = startup.join("src");
    let within_nested = nested.join("src");
    let cases = [
        (None, None, "workspace_route_startup"),
        (
            Some(within_startup.as_path()),
            None,
            "workspace_route_startup",
        ),
        (Some(sibling.as_path()), None, "workspace_route_sibling"),
        (Some(within_nested.as_path()), None, "Run tokensave init"),
        (None, Some(startup.as_path()), "workspace_route_startup"),
        (
            Some(within_nested.as_path()),
            None,
            "workspace_route_nested",
        ),
        (Some(parent.path()), None, "index"),
    ];
    for (step, (root, explicit, expected)) in cases.into_iter().enumerate() {
        if step == 1 {
            send(json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
        }
        if step == 5 {
            assert!(!crate::config::get_tokensave_dir(&nested).exists());
            drop(index(&nested).await);
        }
        let id = step + 1;
        send(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "tokensave_search", "arguments": {
                "graph_root": explicit, "query": "workspace_route", "format": "json"
            }}
        }));
        let response = loop {
            let line = tokio::time::timeout(std::time::Duration::from_secs(30), from_server.recv())
                .await
                .expect("server replied in time")
                .expect("server output");
            let message: Value = serde_json::from_str(line.trim()).expect("JSON-RPC response");
            if message["method"] == "roots/list" {
                let root = root.expect("explicit or startup selection should not ask for roots");
                send(json!({
                    "jsonrpc": "2.0", "id": message["id"], "result": {"roots": [{"uri": root}]}
                }));
            } else if message["id"] == id {
                break message;
            }
        };
        let success = expected.starts_with("workspace_route_");
        assert_eq!(
            response["error"].is_null(),
            success,
            "step {step}: {response}"
        );
        let rendered = response.to_string();
        assert!(rendered.contains(expected), "step {step}: {response}");
        if expected != "workspace_route_startup" {
            assert!(!rendered.contains("workspace_route_startup"), "{response}");
        }
    }
    drop(to_server);
    loop_task.await.expect("serve task").expect("serve loop");
}
