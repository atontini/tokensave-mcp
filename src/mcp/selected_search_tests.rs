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

/// Returns the single tool payload block from `response`, skipping server
/// provenance, warning, and metrics blocks.
fn single_root_payload(response: &Value) -> &str {
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    let payloads: Vec<&str> = content
        .iter()
        .filter_map(|block| block["text"].as_str())
        .filter(|text| {
            !text.starts_with("tokensave_graph: ")
                && !text.starts_with("WARNING: ")
                && !text.starts_with("\ntokensave_metrics: ")
        })
        .collect();
    assert_eq!(payloads.len(), 1, "expected one payload block: {content:?}");
    payloads[0]
}

/// Calls `tool` and returns the parsed JSON-RPC response.
async fn call_json(server: &Arc<McpServer>, tool: &str, arguments: Value) -> Value {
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
    serde_json::to_value(&response).expect("serializable response")
}

/// A repository indexed on `main` with a shared relative path (`src/lib.rs`).
async fn indexed_repo_with_shared_path(marker: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("project");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("create src");
    std::fs::write(
        src.join("lib.rs"),
        format!("pub fn shared_symbol() -> &'static str {{ \"{marker}\" }}\n"),
    )
    .expect("write src/lib.rs");
    git(dir.path(), &["add", "src/lib.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "fixture"]);
    let cg = TokenSave::init(dir.path()).await.expect("init project");
    cg.index_all().await.expect("index project");
    cg.db().checkpoint().await.expect("checkpoint");
    dir
}

#[tokio::test]
async fn federated_search_keeps_first_checkout_and_reports_partial_failure() {
    let first = indexed_repo_with_shared_path("first_marker").await;
    let second = indexed_repo_with_shared_path("second_marker").await;
    let extra = tempfile::tempdir().expect("create fixture directory");
    let linked = extra.path().join("linked");
    let missing = extra.path().join("missing");
    git(
        first.path(),
        &[
            "worktree",
            "add",
            "--detach",
            linked.to_str().expect("UTF-8 path"),
        ],
    );

    let server = McpServer::new_without_project(Vec::new()).await;
    let response = call_json(
        &server,
        "tokensave_search",
        json!({
            "query": "shared_symbol",
            "format": "json",
            "graph_root": [first.path(), &missing, &linked, first.path(), second.path()],
        }),
    )
    .await;
    let content = response["result"]["content"].as_array().expect("content");
    assert_eq!(content.len(), 3, "{content:?}");
    let header = content[0]["text"].as_str().expect("roots summary");
    assert!(header.contains("collapsed 2 worktree(s)"), "{header}");
    let results: Vec<Value> =
        serde_json::from_str(content[1]["text"].as_str().expect("matches")).expect("parse matches");
    assert_eq!(results.len(), 2);
    for (result, root) in results.iter().zip([first.path(), second.path()]) {
        let canonical = root.canonicalize().expect("canonical project");
        let project = crate::mcp::graph_scope::normalize_provenance_path(
            canonical.to_str().expect("UTF-8 project path"),
        );
        assert_eq!(result["graph_root"], project);
    }
    let warning = content[2]["text"].as_str().expect("warning");
    assert!(
        warning.contains("1 root(s) could not be queried"),
        "{warning}"
    );
    assert!(warning.contains("missing"), "{warning}");
    server.shutdown().await;
}

#[tokio::test]
async fn federated_search_and_files_identify_graph_root_and_preserve_single_root() {
    let repo_a = indexed_repo_with_shared_path("alpha_marker").await;
    let repo_b = indexed_repo_with_shared_path("beta_marker").await;
    let raw_root_a = repo_a
        .path()
        .canonicalize()
        .expect("canonical root_a")
        .to_string_lossy()
        .into_owned();
    let raw_root_b = repo_b
        .path()
        .canonicalize()
        .expect("canonical root_b")
        .to_string_lossy()
        .into_owned();
    // Match `graph_scope::open_selected_graph`, which strips the Windows
    // verbatim `\\?\` prefix when emitting `graph_root` provenance while
    // keeping canonical symlink resolution (e.g., `/private/var/...` on macOS).
    let root_a = crate::mcp::graph_scope::normalize_provenance_path(&raw_root_a);
    let root_b = crate::mcp::graph_scope::normalize_provenance_path(&raw_root_b);
    let cg = TokenSave::open(repo_a.path()).await.expect("open repo_a");
    let server = McpServer::new(cg, None).await;
    let both = json!([raw_root_a, raw_root_b]);

    // Multi-root symbol search in JSON format (with ids).
    let response = call_json(
        &server,
        "tokensave_search",
        json!({
            "query": "shared_symbol",
            "format": "json",
            "ids": true,
            "graph_root": both
        }),
    )
    .await;
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(content.len(), 2, "{content:?}");
    let items: Vec<Value> =
        serde_json::from_str(content[1]["text"].as_str().expect("json text")).expect("valid json");
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0]["file"], "src/lib.rs");
    assert_eq!(items[0]["graph_root"], root_a);
    assert_eq!(items[1]["file"], "src/lib.rs");
    assert_eq!(items[1]["graph_root"], root_b);
    let id_a = items[0]["id"].as_str().expect("qualified id for a");
    let id_b = items[1]["id"].as_str().expect("qualified id for b");
    assert!(id_a.starts_with("graph:") && id_b.starts_with("graph:"));
    assert_ne!(id_a, id_b);

    // Multi-root symbol search in text format.
    let response = call_json(
        &server,
        "tokensave_search",
        json!({ "query": "shared_symbol", "format": "text", "graph_root": both }),
    )
    .await;
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(content.len(), 3, "no stray [] block: {content:?}");
    assert!(content[1]["text"]
        .as_str()
        .expect("text a")
        .starts_with(&format!("graph_root: {root_a}\ncount: 1\n")));
    assert!(content[2]["text"]
        .as_str()
        .expect("text b")
        .starts_with(&format!("graph_root: {root_b}\ncount: 1\n")));

    // Multi-root literal search in JSON format.
    let response = call_json(
        &server,
        "tokensave_search",
        json!({
            "query": "shared_symbol",
            "literal": true,
            "format": "json",
            "graph_root": both
        }),
    )
    .await;
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(content.len(), 3, "no stray [] block: {content:?}");
    for (block, expected_root, marker) in [
        (&content[1], &root_a, "alpha_marker"),
        (&content[2], &root_b, "beta_marker"),
    ] {
        let parsed: Value =
            serde_json::from_str(block["text"].as_str().expect("json block")).expect("valid json");
        assert_eq!(parsed["graph_root"], expected_root.as_str());
        assert_eq!(parsed["matches"][0]["graph_root"], expected_root.as_str());
        assert!(parsed["matches"][0]["text"]
            .as_str()
            .expect("match text")
            .contains(marker));
    }

    // Multi-root literal search in text format.
    let response = call_json(
        &server,
        "tokensave_search",
        json!({
            "query": "shared_symbol",
            "literal": true,
            "format": "text",
            "graph_root": both
        }),
    )
    .await;
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(content.len(), 3, "no stray [] block: {content:?}");
    assert!(content[1]["text"]
        .as_str()
        .expect("literal text a")
        .starts_with(&format!("graph_root: {root_a}\ncount: 1\n")));
    assert!(content[2]["text"]
        .as_str()
        .expect("literal text b")
        .starts_with(&format!("graph_root: {root_b}\ncount: 1\n")));

    // Multi-root literal search where one project has zero matches still labels both.
    let response = call_json(
        &server,
        "tokensave_search",
        json!({
            "query": "alpha_marker",
            "literal": true,
            "format": "json",
            "graph_root": both
        }),
    )
    .await;
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(content.len(), 3, "no stray [] block: {content:?}");
    let hit_block: Value = serde_json::from_str(content[1]["text"].as_str().expect("json block a"))
        .expect("valid json a");
    let empty_block: Value =
        serde_json::from_str(content[2]["text"].as_str().expect("json block b"))
            .expect("valid json b");
    assert_eq!(hit_block["graph_root"], root_a);
    assert_eq!(hit_block["count"], 1);
    assert_eq!(hit_block["matches"][0]["graph_root"], root_a);
    assert_eq!(empty_block["graph_root"], root_b);
    assert_eq!(empty_block["count"], 0);
    assert_eq!(empty_block["matches"], json!([]));

    let response = call_json(
        &server,
        "tokensave_search",
        json!({
            "query": "alpha_marker",
            "literal": true,
            "format": "text",
            "graph_root": both
        }),
    )
    .await;
    let content = response["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(content.len(), 3, "no stray [] block: {content:?}");
    assert!(content[1]["text"]
        .as_str()
        .expect("literal text a")
        .starts_with(&format!("graph_root: {root_a}\ncount: 1\n")));
    assert!(content[2]["text"]
        .as_str()
        .expect("literal text b")
        .starts_with(&format!("graph_root: {root_b}\ncount: 0\n")));

    // Multi-root tokensave_files in grouped and flat formats.
    for (format, needle) in [("grouped", "1 indexed files"), ("flat", "src/lib.rs")] {
        let response = call_json(
            &server,
            "tokensave_files",
            json!({ "format": format, "graph_root": both }),
        )
        .await;
        let content = response["result"]["content"]
            .as_array()
            .expect("content array");
        assert_eq!(content.len(), 3, "{format}: {content:?}");
        for (block, expected_root) in [(&content[1], &root_a), (&content[2], &root_b)] {
            let text = block["text"].as_str().expect("files text");
            assert!(
                text.starts_with(&format!("graph_root: {expected_root}\n")),
                "{format}: {text}"
            );
            assert!(text.contains(needle), "{format}: {text}");
        }
    }

    // Single-project backwards compatibility: omitted and single-string graph_root.
    // When `graph_root` is omitted, the server may prepend a worktree-mismatch
    // `WARNING:` block because tests run inside the repository worktree; select
    // the payload block rather than assuming index 0.
    for root_arg in [None, Some(root_b.as_str())] {
        let mut sym_json = json!({ "query": "shared_symbol", "format": "json" });
        let mut lit_json = json!({ "query": "shared_symbol", "literal": true, "format": "json" });
        let mut sym_text = json!({ "query": "shared_symbol", "format": "text" });
        let mut files = json!({ "format": "grouped" });
        if let Some(root) = root_arg {
            for args in [&mut sym_json, &mut lit_json, &mut sym_text, &mut files] {
                args["graph_root"] = json!(root);
            }
        }
        let res = call_json(&server, "tokensave_search", sym_json).await;
        let items: Vec<Value> = serde_json::from_str(single_root_payload(&res)).expect("json");
        assert!(items[0].get("graph_root").is_none(), "{items:?}");

        let res = call_json(&server, "tokensave_search", lit_json).await;
        let obj: Value = serde_json::from_str(single_root_payload(&res)).expect("json");
        assert!(obj.get("graph_root").is_none(), "{obj:?}");
        assert!(obj["matches"][0].get("graph_root").is_none(), "{obj:?}");

        let res = call_json(&server, "tokensave_search", sym_text).await;
        let text = single_root_payload(&res);
        assert!(!text.starts_with("graph_root: "), "{text}");

        let res = call_json(&server, "tokensave_files", files).await;
        let text = single_root_payload(&res);
        assert!(!text.starts_with("graph_root: "), "{text}");
    }
}
