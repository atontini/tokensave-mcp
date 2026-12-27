//! Regression coverage for batched node hydration in analysis tools.

use std::fs;

use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tokensave_mcp::mcp::tools::handle_tool_call;
use tokensave_mcp::mcp::tools::ToolResult;
use tokensave_mcp::tokensave::TokenSave;
use tokensave_mcp::types::Node;

async fn indexed_project() -> (TempDir, TokenSave) {
    let dir = TempDir::new().expect("create project");
    let src = dir.path().join("src");
    fs::create_dir(&src).expect("create src");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"cycles\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo manifest");
    fs::write(
        src.join("lib.rs"),
        "mod other;\n\
         pub fn self_call() {\n    self_call();\n}\n\
         pub fn first() {\n    crate::other::second();\n}\n\
         pub fn entry() {\n    first();\n}\n",
    )
    .expect("write root module");
    fs::write(
        src.join("other.rs"),
        "pub fn second() {\n    crate::first();\n}\n",
    )
    .expect("write sibling module");
    let graph = TokenSave::init(dir.path()).await.expect("initialize graph");
    graph.index_all().await.expect("index project");
    (dir, graph)
}

fn payload(result: &ToolResult) -> Value {
    let text = result.value["content"][0]["text"]
        .as_str()
        .expect("tool result text");
    serde_json::from_str(text).expect("tool result JSON")
}

fn node_identity(node: &Node) -> Value {
    json!({
        "id": node.id,
        "name": node.name,
        "kind": node.kind.as_str(),
        "file": node.file_path,
        "line": node.start_line + 1,
    })
}

#[tokio::test]
async fn recursion_preserves_cycle_order_closing_node_and_touched_files() {
    let (_dir, graph) = indexed_project().await;
    let mut identities = Vec::new();
    for name in ["self_call", "first", "second"] {
        let nodes = graph.get_nodes_by_name(name).await.expect("read node");
        assert_eq!(nodes.len(), 1, "fixture should define {name} once");
        identities.push(node_identity(&nodes[0]));
    }

    let mut mutual_cycle = [&identities[1], &identities[2]];
    mutual_cycle.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    let self_cycle = json!({"length": 1, "chain": [&identities[0], &identities[0]]});
    let result = handle_tool_call(&graph, "tokensave_recursion", json!({}), None, None)
        .await
        .expect("analyze recursion");
    assert_eq!(
        payload(&result),
        json!({
            "cycle_count": 2,
            "cycles": [
                self_cycle,
                {"length": 2, "chain": [mutual_cycle[0], mutual_cycle[1], mutual_cycle[0]]},
            ],
        })
    );
    assert_eq!(result.touched_files, ["src/lib.rs", "src/other.rs"]);

    let limited = handle_tool_call(
        &graph,
        "tokensave_recursion",
        json!({"limit": 1}),
        None,
        None,
    )
    .await
    .expect("analyze with limit");
    assert_eq!(
        payload(&limited),
        json!({"cycle_count": 1, "cycles": [self_cycle]})
    );
    assert_eq!(limited.touched_files, ["src/lib.rs"]);
}

#[tokio::test]
async fn hotspots_keep_degree_ranking_and_filter_touched_files() {
    let (_dir, graph) = indexed_project().await;
    let ranked = graph
        .db()
        .get_top_degree_nodes(10)
        .await
        .expect("get rankings");
    assert!(
        ranked.len() >= 3,
        "fixture has three nodes with non-self edges"
    );

    let mut expected = Vec::new();
    for (id, incoming, outgoing) in &ranked {
        let node = graph
            .get_node(id)
            .await
            .expect("read node")
            .expect("node exists");
        let mut row = node_identity(&node);
        row["incoming"] = json!(incoming);
        row["outgoing"] = json!(outgoing);
        row["total"] = json!(incoming + outgoing);
        expected.push(row);
    }
    let result = handle_tool_call(&graph, "tokensave_hotspots", json!({}), None, None)
        .await
        .expect("analyze hotspots");
    assert_eq!(
        payload(&result),
        json!({"hotspot_count": expected.len(), "hotspots": expected})
    );

    expected.retain(|row| row["file"] == "src/other.rs");
    assert!(
        !expected.is_empty(),
        "fixture has a hotspot outside the root module"
    );
    let scoped = handle_tool_call(
        &graph,
        "tokensave_hotspots",
        json!({"path_include": ["other.rs"]}),
        None,
        None,
    )
    .await
    .expect("analyze scoped hotspots");
    assert_eq!(
        payload(&scoped),
        json!({"hotspot_count": expected.len(), "hotspots": expected})
    );
    assert_eq!(scoped.touched_files, ["src/other.rs"]);
}
