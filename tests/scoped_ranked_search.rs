//! Ranked search dispatch searches eligible files before limiting results.

use std::fs;

use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tokensave_mcp::config;
use tokensave_mcp::mcp::tools::handle_tool_call;
use tokensave_mcp::mcp::tools::ToolResult;
use tokensave_mcp::tokensave::TokenSave;

fn payload(result: &ToolResult) -> Value {
    let text = result.value["content"][0]["text"]
        .as_str()
        .expect("search result text");
    serde_json::from_str(text).expect("JSON search payload")
}

#[tokio::test]
async fn scoped_ranked_search_finds_a_path_outside_the_old_window() {
    let dir = TempDir::new().expect("create temp dir");
    let query = "ranked_target";
    for i in 0..80 {
        let parent = dir.path().join(format!("src/area_{i:02}"));
        fs::create_dir_all(&parent).expect("create fixture directory");
        fs::write(parent.join("fixture.rs"), "pub fn ranked_target() {}\n")
            .expect("write function fixture");
    }
    let ts = TokenSave::init(dir.path()).await.expect("init tokensave");
    ts.index_all().await.expect("index");

    let unfiltered = ts.search(query, 100).await.expect("search 100");
    let old_scoped = ts.search(query, 50).await.expect("search 50");
    let old_probe = ts.search(query, 2).await.expect("search two");
    assert_eq!(unfiltered.len(), 80);
    assert_eq!(old_scoped.len(), 50);
    let wanted = &unfiltered
        .iter()
        .find(|hit| {
            old_scoped
                .iter()
                .chain(&old_probe)
                .all(|old| old.node.file_path != hit.node.file_path)
        })
        .expect("find a file beyond the old candidate windows")
        .node
        .file_path;
    let (parent, _) = wanted.rsplit_once('/').expect("fixture parent");

    for (scope, options) in [
        (None, json!({"path_include": [wanted.replace('/', "\\")]})),
        (Some(parent), json!({})),
        (Some(wanted.as_str()), json!({})),
    ] {
        let mut args = options;
        args["query"] = json!(query);
        args["limit"] = json!(1);
        args["format"] = json!("json");
        let found = handle_tool_call(&ts, "tokensave_search", args, None, scope)
            .await
            .expect("ranked search dispatch");
        assert_eq!(found.touched_files, [wanted.as_str()], "scope {scope:?}");
        assert_eq!(payload(&found)[0]["file"], wanted.as_str());
    }

    let ignored = unfiltered
        .iter()
        .filter(|hit| &hit.node.file_path != wanted)
        .map(|hit| hit.node.file_path.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        config::get_tokensave_dir(dir.path()).join(config::QUERYIGNORE_FILENAME),
        ignored,
    )
    .expect("ignore every file except the expected hit");
    let found = handle_tool_call(
        &ts,
        "tokensave_search",
        json!({"query": query, "limit": 1, "format": "json"}),
        None,
        None,
    )
    .await
    .expect("query-ignore search");
    assert_eq!(found.touched_files, [wanted.as_str()]);
    assert_eq!(payload(&found)[0]["file"], wanted.as_str());
}

#[tokio::test]
async fn batch_scoped_search_keeps_only_files_allowed_by_every_filter() {
    let dir = TempDir::new().expect("create temp dir");
    for path in [
        "src/focus/selected.rs",
        "src/focus/excluded.rs",
        "src/focus/ignored.rs",
        "src/focus_other/sibling.rs",
    ] {
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().expect("fixture parent"))
            .expect("create fixture directory");
        fs::write(file, "pub fn ranked_target() {}\n").expect("write Rust fixture");
    }
    fs::write(
        dir.path().join("src/focus/other.py"),
        "def ranked_target():\n    pass\n",
    )
    .expect("write Python fixture");
    let ts = TokenSave::init(dir.path()).await.expect("init tokensave");
    ts.index_all().await.expect("index");
    fs::write(
        config::get_tokensave_dir(dir.path()).join(config::QUERYIGNORE_FILENAME),
        "*/ignored.rs\n",
    )
    .expect("write query-ignore rule");

    let found = handle_tool_call(
        &ts,
        "tokensave_search_batch",
        json!({
            "queries": ["ranked_target"],
            "limit": 1,
            "path_include": ["src\\focus"],
            "path_exclude": ["excluded"],
            "language": "rUsT"
        }),
        None,
        Some("src/focus"),
    )
    .await
    .expect("batch search dispatch");
    assert_eq!(found.touched_files, ["src/focus/selected.rs"]);
    let data = payload(&found);
    assert_eq!(
        data["results"][0]["matches"][0]["file"],
        "src/focus/selected.rs"
    );
    assert_eq!(data["results"][0]["count"], 1);
    assert_eq!(data["results"][0]["truncated"], false);
}

#[tokio::test]
async fn broad_filter_keeps_definitions_ahead_of_many_imports() {
    let dir = TempDir::new().expect("create temp dir");
    fs::create_dir_all(dir.path().join("src")).expect("create fixture directory");
    for i in 0..45 {
        fs::write(
            dir.path().join(format!("src/import_{i:02}.rs")),
            "use widget::widget;\n",
        )
        .expect("write import fixture");
    }
    for i in 0..3 {
        fs::write(
            dir.path().join(format!("src/definition_{i}.rs")),
            format!("/// Prepares one of the parts that a page shows to its readers.\npub fn build_widget_number_{i}(first: usize, second: usize) -> usize {{\n    first + second\n}}\n"),
        )
        .expect("write definition fixture");
    }
    let ts = TokenSave::init(dir.path()).await.expect("init tokensave");
    ts.index_all().await.expect("index");

    let found = handle_tool_call(
        &ts,
        "tokensave_search",
        json!({"query": "widget", "limit": 10, "format": "json", "path_exclude": ["absent"]}),
        None,
        None,
    )
    .await
    .expect("broad filtered search");
    let data = payload(&found);
    let kinds: Vec<_> = data
        .as_array()
        .expect("search matches")
        .iter()
        .map(|hit| hit["kind"].as_str().expect("symbol kind"))
        .collect();
    assert_eq!(kinds.len(), 10, "{data}");
    assert_eq!(kinds[..3], ["function"; 3], "{data}");
}

#[tokio::test]
async fn filtered_search_reports_no_match_and_truncation() {
    let dir = TempDir::new().expect("create temp dir");
    fs::create_dir_all(dir.path().join("src")).expect("create fixture directory");
    for i in 0..3 {
        fs::write(
            dir.path().join(format!("src/part_{i}.rs")),
            "pub fn ranked_target() {}\n",
        )
        .expect("write function fixture");
    }
    let ts = TokenSave::init(dir.path()).await.expect("init tokensave");
    ts.index_all().await.expect("index");

    for (path, limit, count, truncated) in [
        ("absent", 2, 0, false),
        ("src", 2, 2, true),
        ("src", 3, 3, false),
    ] {
        let found = handle_tool_call(
            &ts,
            "tokensave_search_batch",
            json!({"queries": ["ranked_target"], "limit": limit, "path_include": [path]}),
            None,
            None,
        )
        .await
        .expect("filtered batch search");
        let data = payload(&found);
        assert_eq!(data["results"][0]["count"], count, "{data}");
        assert_eq!(data["results"][0]["truncated"], truncated, "{data}");
    }
}
