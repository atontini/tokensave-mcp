//! Marks tool results served while the project's index is being built or
//! synced (tokensave-dev/tokensave-cli#1385).
//!
//! Another tokensave process (`init`, a hook's sync, a forced rebuild) holds
//! the project's sync lock while it writes the graph. A tool answering from
//! the graph in that window can miss symbols that are not indexed yet, and an
//! agent that takes such an answer as complete stops using tokensave. Each
//! affected result gets a short warning and a `_meta` marker instead.

use serde_json::{json, Value};

/// `_meta` key set on a result served while the index is being built.
pub(crate) const RESULT_META_KEY: &str = "index_building";

/// Warning put first in a result served while the index is being built.
pub(crate) const WARNING: &str = "WARNING: index: building. The index of this project is \
     still being built or synced, so this result may be incomplete. Call tokensave again \
     once it finishes; read a file directly if you need it now.";

/// Tools that already report the build in their own output: status sets
/// `index_rebuild_in_progress`, and the search tools add it to their
/// fallback note.
const REPORTS_BUILD_ITSELF: &[&str] = &[
    "tokensave_status",
    "tokensave_search",
    "tokensave_search_batch",
];

/// Whether a result of `tool_name` gets the warning.
pub(crate) fn applies_to(tool_name: &str) -> bool {
    !REPORTS_BUILD_ITSELF.contains(&tool_name)
}

/// Full and line reads use the working tree directly. Map and signatures read
/// the index and still need freshness diagnostics.
pub(crate) fn reads_live_file(tool_name: &str, arguments: &Value) -> bool {
    tool_name == "tokensave_read"
        && matches!(
            arguments.get("mode").and_then(Value::as_str),
            None | Some("full" | "lines")
        )
}

/// Adds the warning and the `_meta` marker to `result`, a tool result object.
pub(crate) fn annotate(result: &mut Value) {
    if let Some(obj) = result.as_object_mut() {
        let meta = obj.entry("_meta").or_insert_with(|| json!({}));
        if let Some(meta_obj) = meta.as_object_mut() {
            meta_obj.insert(RESULT_META_KEY.to_string(), json!(true));
        }
    }
    if let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) {
        content.insert(0, json!({"type": "text", "text": WARNING}));
    }
}

#[cfg(test)]
mod tests {
    use super::{annotate, applies_to, reads_live_file, RESULT_META_KEY, WARNING};
    use serde_json::json;

    #[test]
    fn tools_that_report_the_build_themselves_are_skipped() {
        assert!(!applies_to("tokensave_status"));
        assert!(!applies_to("tokensave_search"));
        assert!(!applies_to("tokensave_search_batch"));
        assert!(applies_to("tokensave_context"));
        assert!(applies_to("tokensave_callers"));
    }

    #[test]
    fn workflow_and_markdown_source_reads_are_live_but_symbol_reads_use_the_index() {
        for args in [
            json!({"file": ".github/workflows/release-smoke.yml"}),
            json!({"file": "RELEASE-SMOKE.md", "mode": "full"}),
            json!({"path": "RELEASE-SMOKE.md", "lines": "1-10"}),
            json!({"file": "RELEASE-SMOKE.md", "mode": "lines", "start_line": 1}),
        ] {
            assert!(reads_live_file("tokensave_read", &args));
        }
        for mode in ["map", "signatures"] {
            assert!(!reads_live_file("tokensave_read", &json!({"mode": mode})));
        }
        assert!(!reads_live_file("tokensave_context", &json!({})));
    }

    #[test]
    fn annotate_puts_the_warning_first_and_sets_the_marker() {
        let mut result = json!({
            "content": [{"type": "text", "text": "answer"}],
            "_meta": {"duration_us": 5}
        });
        annotate(&mut result);
        assert_eq!(result["content"][0]["text"], WARNING);
        assert_eq!(result["content"][1]["text"], "answer");
        assert_eq!(result["_meta"][RESULT_META_KEY], true);
        assert_eq!(result["_meta"]["duration_us"], 5);
    }

    #[test]
    fn annotate_leaves_a_result_without_content_valid() {
        let mut result = json!({});
        annotate(&mut result);
        assert_eq!(result["_meta"][RESULT_META_KEY], true);
        assert!(result.get("content").is_none());
    }
}
