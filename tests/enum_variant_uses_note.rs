//! Caller and impact answers for Rust enum variant uses (tokensave-dev/tokensave-cli#1551).

use std::fs;

use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tokensave_mcp::mcp::tools::handle_tool_call;
use tokensave_mcp::tokensave::TokenSave;

const SHAPE_RS: &str = "pub enum Shape { Unit, Tuple(u32), Named { side: u32 } }

pub fn make_unit() -> Shape { Shape::Unit }
pub fn make_tuple() -> Shape { Shape::Tuple(1) }
pub fn make_named() -> Shape { Shape::Named { side: 1 } }

pub fn unrelated() { other::Tuple(0); }
pub fn read(shape: &Shape) -> u32 {
    match shape {
        Shape::Unit => 0,
        Shape::Tuple(value) => *value,
        Shape::Named { side } => *side,
    }
}
";
const COLOR_JAVA: &str = "enum Color { RED, GREEN }\n";

async fn fixture() -> (TempDir, TokenSave) {
    let dir = TempDir::new().expect("create temp dir");
    fs::create_dir_all(dir.path().join("src")).expect("create source directory");
    fs::write(dir.path().join("src").join("lib.rs"), SHAPE_RS).expect("write Rust source");
    fs::write(dir.path().join("src").join("Color.java"), COLOR_JAVA).expect("write Java source");
    let cg = TokenSave::init(dir.path()).await.expect("init tokensave");
    cg.index_all().await.expect("index");
    (dir, cg)
}

async fn answer(cg: &TokenSave, tool: &str, args: Value) -> Value {
    let result = handle_tool_call(cg, tool, args, None, None)
        .await
        .expect("tool call");
    let text = result.value["content"][0]["text"]
        .as_str()
        .expect("answer text");
    serde_json::from_str(text).expect("JSON answer")
}

async fn node_id(cg: &TokenSave, name: &str) -> String {
    let nodes = cg.get_nodes_by_name(name).await.expect("look up node");
    assert_eq!(nodes.len(), 1, "one node is named {name}");
    nodes[0].id.clone()
}

fn check_variant(body: &Value, tool: &str, maker: &str, pattern_line: u32) {
    assert!(
        body["note"]
            .as_str()
            .is_some_and(|note| note.contains("older indexes")),
        "{body:#}"
    );
    let key = if tool == "tokensave_callers" {
        "callers"
    } else {
        "nodes"
    };
    let items = body[key].as_array().expect("graph items");
    for name in [maker, "read"] {
        let item = items
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("missing {name} in {body:#}"));
        if key == "callers" {
            assert_eq!(item["edge_kind"], "uses");
            assert_eq!(item["depth"], 1);
            assert!(item.get("reference_only").is_none());
            if name == "read" {
                assert_eq!(item["lines"], json!([pattern_line]));
            }
        }
    }
    assert_eq!(
        items.len(),
        if key == "callers" { 2 } else { 3 },
        "{body:#}"
    );
}

#[tokio::test]
async fn variant_answers_include_constructors_and_patterns() {
    let (_dir, cg) = fixture().await;

    for (name, maker, line) in [
        ("Unit", "make_unit", 10),
        ("Tuple", "make_tuple", 11),
        ("Named", "make_named", 12),
    ] {
        let id = node_id(&cg, name).await;
        for tool in ["tokensave_callers", "tokensave_impact"] {
            let by_id = answer(&cg, tool, json!({"node_id": id})).await;
            check_variant(&by_id, tool, maker, line);
            let symbol = format!("Shape::{name}");
            let by_symbol = answer(&cg, tool, json!({"symbol": symbol})).await;
            check_variant(&by_symbol["matches"][0], tool, maker, line);
        }
    }
}

#[tokio::test]
async fn answers_for_other_symbols_are_unchanged() {
    let (_dir, cg) = fixture().await;

    for name in ["make_unit", "Shape", "RED"] {
        let id = node_id(&cg, name).await;
        let callers = answer(&cg, "tokensave_callers", json!({"node_id": id})).await;
        assert!(callers.is_array(), "{name}: {callers:#}");
        let impact = answer(&cg, "tokensave_impact", json!({"node_id": id})).await;
        assert!(impact.get("note").is_none(), "{name}: {impact:#}");
    }
}
