//! Caller, callee and impact answers are sent without indentation.

use std::fs;

use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tokensave_mcp::mcp::tools::handle_tool_call;
use tokensave_mcp::tokensave::TokenSave;

/// `second` calls `first` and `target`; `first` calls `target`.
const SOURCE: &str = "pub fn target() {}\n\
    pub fn first() {\n    target();\n}\n\
    pub fn second() {\n    target();\n    first();\n}\n";

async fn fixture() -> (TempDir, TokenSave) {
    let dir = TempDir::new().expect("create temp dir");
    fs::create_dir_all(dir.path().join("src")).expect("create source directory");
    fs::write(dir.path().join("src/lib.rs"), SOURCE).expect("write source");
    let cg = TokenSave::init(dir.path()).await.expect("init tokensave");
    cg.index_all().await.expect("index");
    (dir, cg)
}

/// Calls `tool`, checks that the answer is one line of JSON and decodes it.
async fn compact_answer(cg: &TokenSave, tool: &str, args: Value) -> Value {
    let result = handle_tool_call(cg, tool, args.clone(), None, None)
        .await
        .expect("tool call");
    let text = result.value["content"][0]["text"]
        .as_str()
        .expect("answer text");
    assert!(!text.contains('\n'), "{tool} {args} is indented:\n{text}");
    serde_json::from_str(text).expect("JSON answer")
}

fn names(rows: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = rows
        .as_array()
        .expect("rows")
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn answers_by_symbol_are_compact_and_complete() {
    let (_dir, cg) = fixture().await;

    let callers = compact_answer(&cg, "tokensave_callers", json!({"symbol": "target"})).await;
    let callees = compact_answer(&cg, "tokensave_callees", json!({"symbol": "second"})).await;
    let impact = compact_answer(&cg, "tokensave_impact", json!({"symbol": "target"})).await;

    assert_eq!(
        names(&callers["matches"][0]["callers"]),
        ["first", "second"]
    );
    assert_eq!(
        names(&callees["matches"][0]["callees"]),
        ["first", "target"]
    );
    assert_eq!(
        names(&impact["matches"][0]["nodes"]),
        ["first", "second", "target"]
    );
    let group = &callers["matches"][0];
    assert_eq!(group["count"], 2);
    assert_eq!(group["total"], 2);
    assert_eq!(group["truncated"], false);
    assert!(group["callers"][0]["resolved_by"].is_string());
}

#[tokio::test]
async fn answers_by_node_id_are_compact_and_complete() {
    let (_dir, cg) = fixture().await;
    let id_of = |answer: Value| answer["matches"][0]["node_id"].clone();
    let target = id_of(compact_answer(&cg, "tokensave_callers", json!({"symbol": "target"})).await);
    let second = id_of(compact_answer(&cg, "tokensave_callers", json!({"symbol": "second"})).await);

    let callers = compact_answer(&cg, "tokensave_callers", json!({"node_id": target})).await;
    let callees = compact_answer(&cg, "tokensave_callees", json!({"node_id": second})).await;
    let impact = compact_answer(&cg, "tokensave_impact", json!({"node_id": target})).await;

    assert_eq!(names(&callers), ["first", "second"]);
    assert_eq!(names(&callees), ["first", "target"]);
    assert_eq!(names(&impact["nodes"]), ["first", "second", "target"]);

    let capped = compact_answer(
        &cg,
        "tokensave_callers",
        json!({"node_id": target, "limit": 1}),
    )
    .await;
    assert_eq!(capped["count"], 1);
    assert_eq!(capped["total"], 2);
    assert_eq!(capped["truncated"], true);
}
