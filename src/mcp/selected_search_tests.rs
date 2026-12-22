//! Searches of a project selected with `graph_root`: they must not write to it
//! (tokensave-cli#1441) nor attribute its working tree to another branch
//! (tokensave-cli#1440).
#![allow(
    clippy::expect_used,
    reason = "test setup failures should abort the test"
)]

use std::path::Path;
use std::process::Command;

use super::*;

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "core.hooksPath=", "-c", "commit.gpgsign=false"])
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn commit(dir: &Path, source: &str) {
    std::fs::write(dir.join("lib.rs"), source).expect("write source");
    git(dir, &["add", "lib.rs"]);
    git(dir, &["commit", "-q", "-m", "fixture"]);
}

/// A repository indexed on `main`, which declares `main_marker`.
async fn indexed_repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("project");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    commit(dir.path(), "pub fn main_marker() {}\n");
    let cg = TokenSave::init(dir.path()).await.expect("init project");
    cg.index_all().await.expect("index project");
    cg.db().checkpoint().await.expect("checkpoint");
    dir
}

/// Calls `tool` and returns the whole response as text, errors included.
async fn call(server: &Arc<McpServer>, tool: &str, arguments: Value) -> String {
    let request: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    }))
    .expect("valid request");
    let response = Box::pin(server.handle_request(&request))
        .await
        .expect("a response");
    serde_json::to_string(&response).expect("serializable response")
}

fn fallback_files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![crate::config::get_tokensave_dir(root)];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).expect("read state dir") {
            let path = entry.expect("state entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.to_string_lossy().contains("search-fallback") {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

#[tokio::test]
async fn selected_searches_leave_no_fallback_state() {
    let served = indexed_repository().await;
    let other = indexed_repository().await;
    let cg = TokenSave::open(served.path()).await.expect("open served");
    let server = McpServer::new(cg, None).await;

    let one = json!(other.path());
    let both = json!([served.path(), other.path()]);
    for query in ["main_marker", "missing_symbol"] {
        for root in [&one, &both] {
            for literal in [false, true] {
                let args = json!({ "graph_root": root, "query": query, "literal": literal });
                let text = call(&server, "tokensave_search", args).await;
                assert_eq!(
                    text.contains("main_marker"),
                    query == "main_marker",
                    "{text}"
                );
                assert!(root == &both || !text.contains("One native grep"), "{text}");
            }
        }
        let args = json!({ "graph_root": one, "queries": [query] });
        let text = call(&server, "tokensave_search_batch", args).await;
        assert!(text.contains("results"), "{text}");
        assert_eq!(
            text.contains("main_marker"),
            query == "main_marker",
            "{text}"
        );
    }
    assert_eq!(fallback_files(other.path()), Vec::<String>::new());
    // Its own miss counts, also as one member of a federated search.
    assert_ne!(fallback_files(served.path()), Vec::<String>::new());

    // The served graph keeps its grants, also when the call names it.
    for args in [
        json!({ "query": "missing_symbol" }),
        json!({ "graph_root": served.path(), "query": "missing_symbol" }),
    ] {
        let text = call(&server, "tokensave_search", args).await;
        assert!(text.contains("One native grep"), "{text}");
    }
    assert_ne!(fallback_files(served.path()), Vec::<String>::new());
}

#[tokio::test]
async fn branch_selected_literal_search_refuses_another_checkout() {
    let other = indexed_repository().await;
    let root = other.path();
    let served = indexed_repository().await;
    let cg = TokenSave::open(served.path()).await.expect("open served");
    let server = McpServer::new(cg, None).await;
    let literal = |branch: Option<&str>| json!({ "graph_root": root, "graph_branch": branch, "query": "pub fn ", "literal": true });

    let text = call(&server, "tokensave_search", literal(Some("main"))).await;
    assert!(text.contains("main_marker"), "{text}");
    assert!(!text.contains("NOTE:"), "{text}");
    let batch = json!({
        "graph_root": root, "graph_branch": "main", "queries": ["pub fn "], "literal": true
    });
    let text = call(&server, "tokensave_search_batch", batch.clone()).await;
    assert!(text.contains("main_marker"), "{text}");

    git(root, &["checkout", "-q", "--detach"]);
    commit(root, "pub fn detached_only() {}\n");
    let text = call(&server, "tokensave_search", literal(Some("main"))).await;
    assert!(!text.contains("detached_only"), "{text}");
    assert!(text.contains("a detached HEAD"), "{text}");
    let text = call(&server, "tokensave_search_batch", batch).await;
    assert!(!text.contains("detached_only"), "{text}");
    assert!(
        text.contains("results") && text.contains("a detached HEAD"),
        "{text}"
    );

    // Symbol search reads the index, so it still answers for the branch.
    let symbols = json!({ "graph_root": root, "graph_branch": "main", "query": "main_marker" });
    let text = call(&server, "tokensave_search", symbols).await;
    assert!(text.contains("main_marker"), "{text}");

    // Without a named branch the working tree is searched, and labelled.
    let text = call(&server, "tokensave_search", literal(None)).await;
    assert!(text.contains("detached_only"), "{text}");
    assert!(
        text.contains("NOTE: The matching text comes from"),
        "{text}"
    );

    // The borrowed index holds another commit's symbols, so none is named.
    let mut with_ids = literal(None);
    with_ids["ids"] = json!(true);
    with_ids["format"] = json!("json");
    let text = call(&server, "tokensave_search", with_ids).await;
    assert!(text.contains("detached_only"), "{text}");
    assert!(!text.contains("main_marker"), "{text}");

    git(root, &["checkout", "-q", "-b", "feature"]);
    let text = call(&server, "tokensave_search", literal(Some("main"))).await;
    assert!(!text.contains("detached_only"), "{text}");
    assert!(text.contains("feature"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn project_found_through_client_roots_keeps_its_grants() {
    let project = indexed_repository().await;
    let root = project.path().canonicalize().expect("canonical root");
    let other = indexed_repository().await;
    let elsewhere = other.path().canonicalize().expect("canonical root");
    // The client works in `root`, whether or not a call names it.
    for (named, granted) in [(None, true), (Some(&root), true), (Some(&elsewhere), false)] {
        let server = McpServer::new_without_project(Vec::new()).await;
        let mut arguments = json!({ "query": format!("missing_{}", named.is_some()) });
        if let Some(named) = named {
            arguments["graph_root"] = json!(named);
        }
        let response = super::lifecycle_tests::call_with_client_roots(
            &server,
            &[&root],
            "tokensave_search",
            arguments,
        )
        .await;
        let text = response.to_string();
        assert_eq!(text.contains("One native grep"), granted, "{text}");
    }
    assert_ne!(fallback_files(&root), Vec::<String>::new());
    assert_eq!(fallback_files(&elsewhere), Vec::<String>::new());

    // A federated search records the miss of the client's project only.
    for file in fallback_files(&root) {
        std::fs::remove_file(file).expect("reset fallback state");
    }
    let server = McpServer::new_without_project(Vec::new()).await;
    super::lifecycle_tests::call_with_client_roots(
        &server,
        &[&root],
        "tokensave_search",
        json!({ "graph_root": [root, elsewhere], "query": "missing_federated" }),
    )
    .await;
    assert_ne!(fallback_files(&root), Vec::<String>::new());
    assert_eq!(fallback_files(&elsewhere), Vec::<String>::new());
}

#[tokio::test]
async fn selected_searches_report_an_index_being_built() {
    let served = indexed_repository().await;
    let other = indexed_repository().await;
    let cg = TokenSave::open(served.path()).await.expect("open served");
    let server = McpServer::new(cg, None).await;
    let calls = [
        (
            "tokensave_search",
            json!({ "graph_root": other.path(), "query": "missing_symbol" }),
        ),
        (
            "tokensave_search_batch",
            json!({ "graph_root": other.path(), "queries": ["missing_symbol"] }),
        ),
    ];
    for building in [true, false] {
        let lock = building
            .then(|| crate::tokensave::try_acquire_sync_lock(other.path()).expect("sync lock"));
        for (tool, args) in &calls {
            let text = call(&server, tool, args.clone()).await;
            assert_eq!(text.contains("index: building"), building, "{tool} {text}");
            assert!(!text.contains("One native grep"), "{text}");
        }
        drop(lock);
    }
}
