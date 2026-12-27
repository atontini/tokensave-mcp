//! MCP tool call handlers.
//!
//! Each `handle_*` function implements one MCP tool: it deserializes
//! the JSON arguments, calls the appropriate `TokenSave` method, and
//! formats the result.

pub mod analysis;
pub mod blame;
pub mod dependencies;
pub mod edit;
pub mod git;
pub mod graph;
pub mod health;
pub mod info;
pub mod knowledge;
pub mod memory;
pub mod receiver_type;
pub mod redundancy;
mod symbol_target;
mod truncation;
pub mod workflow;

pub(crate) use truncation::{add_count, mark_truncated};

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::errors::{Result, TokenSaveError};
use crate::tokensave::TokenSave;

#[cfg(test)]
use super::MAX_RESPONSE_CHARS;
use super::{response_limit, ToolResult};

/// State shared across tool calls in one MCP server session.
pub struct SessionState {
    /// Retained for source compatibility; literal searches now always include
    /// the full unscanned details and do not consult this set.
    pub unscanned_shown: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The tool areas that the user turned off with `disabled_tool_areas`.
    /// The server lists no tool of these areas, and a tool result must not
    /// send the agent to one.
    disabled_tool_areas: std::sync::Mutex<std::collections::BTreeSet<String>>,
}

impl SessionState {
    pub fn new() -> Self {
        Self {
            unscanned_shown: std::sync::Mutex::new(std::collections::HashSet::new()),
            disabled_tool_areas: std::sync::Mutex::new(std::collections::BTreeSet::new()),
        }
    }

    /// Sets the tool areas that the user turned off.
    pub fn set_disabled_tool_areas(&self, areas: std::collections::BTreeSet<String>) {
        if let Ok(mut disabled) = self.disabled_tool_areas.lock() {
            *disabled = areas;
        }
    }

    /// The tool areas that the user turned off.
    pub fn disabled_tool_areas(&self) -> std::collections::BTreeSet<String> {
        self.disabled_tool_areas
            .lock()
            .map(|areas| areas.clone())
            .unwrap_or_default()
    }
}

/// [`reachable_tool_name`](crate::mcp::tools::reachable_tool_name) for this
/// session: `None` when the user turned off the area of the tool. A call
/// without a session, such as `tokensave tool`, has no area turned off.
pub(crate) fn reachable_tool(session: Option<&SessionState>, name: &str) -> Option<String> {
    let disabled = session
        .map(SessionState::disabled_tool_areas)
        .unwrap_or_default();
    crate::mcp::tools::reachable_tool_name(name, &disabled)
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts a stored 0-based line (tree-sitter row, the convention every
/// extractor writes to the DB) into the 1-based editor line used in every
/// user-facing response (#203). Internal span comparisons stay 0-based;
/// apply this only at the presentation edge.
pub(crate) fn display_line(stored: u32) -> u32 {
    stored + 1
}

/// Extracts the `node_id` parameter from tool arguments, accepting `id` as a
/// fallback alias. LLMs occasionally shorten `node_id` to `id`; this avoids a
/// confusing error when that happens.
pub(crate) fn require_node_id(args: &Value) -> Result<&str> {
    args.get("node_id")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| TokenSaveError::Config {
            message: "missing required parameter: node_id".to_string(),
        })
}

/// Extracts the `file` parameter from tool arguments, accepting `path` as an
/// alias. Most tools name their file argument `path`, so LLMs send `path` to
/// the few tools that name it `file`.
pub(crate) fn file_arg(args: &Value) -> Option<&str> {
    args.get("file")
        .or_else(|| args.get("path"))
        .and_then(|v| v.as_str())
}

/// Returns the user-provided `path` argument, falling back to the scope
/// prefix when the argument is absent. This makes listing tools
/// automatically scoped to the subdirectory the server was launched from.
pub(crate) fn effective_path<'a>(
    args: &'a Value,
    scope_prefix: Option<&'a str>,
) -> Option<&'a str> {
    args.get("path").and_then(|v| v.as_str()).or(scope_prefix)
}

/// Filters a Vec of items by file path prefix when a scope is active.
/// Returns the vec unchanged when `scope_prefix` is `None`.
pub(crate) fn filter_by_scope<T, F>(
    items: Vec<T>,
    scope_prefix: Option<&str>,
    get_path: F,
) -> Vec<T>
where
    F: Fn(&T) -> &str,
{
    match scope_prefix {
        Some(prefix) => {
            let with_slash = if prefix.ends_with('/') {
                prefix.to_string()
            } else {
                format!("{prefix}/")
            };
            items
                .into_iter()
                .filter(|item| {
                    let p = get_path(item);
                    p.starts_with(&with_slash) || p == prefix
                })
                .collect()
        }
        None => items,
    }
}

/// Filters a Vec of items by include/exclude path-substring lists.
///
/// Matching is done on the item's path with backslashes normalized to `/`
/// (so callers can pass forward-slash substrings on every platform). The
/// comparison is a case-sensitive substring match.
///
/// Rules:
/// - `exclude` takes precedence: any item whose path contains *any* exclude
///   substring is dropped.
/// - If `include` is non-empty, only items whose path contains *at least one*
///   include substring are kept.
/// - When both lists are empty the vec is returned unchanged.
pub(crate) fn filter_by_path_lists<T, F>(
    items: Vec<T>,
    include: &[String],
    exclude: &[String],
    get_path: F,
) -> Vec<T>
where
    F: Fn(&T) -> &str,
{
    if include.is_empty() && exclude.is_empty() {
        return items;
    }
    // Normalize the filter substrings as well as the item paths: a Windows
    // caller passing `apps\admin` must match the canonical forward-slash
    // stored path (#204). Config-level defaults reach this function without
    // going through the dispatcher's arg normalization.
    let include: Vec<String> = include.iter().map(|s| s.replace('\\', "/")).collect();
    let exclude: Vec<String> = exclude.iter().map(|s| s.replace('\\', "/")).collect();
    items
        .into_iter()
        .filter(|item| {
            let normalized = get_path(item).replace('\\', "/");
            if exclude.iter().any(|sub| normalized.contains(sub.as_str())) {
                return false;
            }
            if !include.is_empty() {
                return include.iter().any(|sub| normalized.contains(sub.as_str()));
            }
            true
        })
        .collect()
}

/// Parses an optional JSON array of strings from tool arguments into a
/// `Vec<String>`, returning an empty vec when the key is absent or not an
/// array. Used for the `path_include` / `path_exclude` filter params.
pub(crate) fn parse_string_array(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Returns `caller` if non-empty, otherwise falls back to `defaults`.
/// Used to merge explicit tool-call args with config-level defaults.
pub(crate) fn with_defaults(caller: Vec<String>, defaults: &[String]) -> Vec<String> {
    if caller.is_empty() {
        defaults.to_vec()
    } else {
        caller
    }
}

/// Deduplicates an iterator of file path strings into a `Vec<String>`.
pub(crate) fn unique_file_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for p in paths {
        if seen.insert(p) {
            result.push(p.to_string());
        }
    }
    result
}

/// Advice attached wherever sibling projects are surfaced.
pub(crate) const SIBLING_HINT: &str =
    "Other initialized projects sit beside this one. If a symbol is missing here, \
     retry the same call with graph_root set to one of them.";

/// Returns the initialized projects sitting directly beside `project_root`.
///
/// Best-effort like every other global-DB read: an unavailable global DB yields
/// no siblings rather than an error, since this only ever adds a hint.
pub(crate) async fn sibling_projects(project_root: &std::path::Path) -> Vec<String> {
    match crate::global_db::GlobalDb::open().await {
        Some(gdb) => gdb.sibling_projects(project_root).await,
        None => Vec::new(),
    }
}

/// Builds the empty-result payload naming reachable sibling graphs, if any.
///
/// Returns `None` when the caller has results to return, or when no sibling
/// project exists — in both cases the ordinary response shape is kept.
pub(crate) async fn sibling_note(
    is_empty: bool,
    project_root: &std::path::Path,
) -> Option<serde_json::Value> {
    if !is_empty {
        return None;
    }
    let siblings = sibling_projects(project_root).await;
    if siblings.is_empty() {
        return None;
    }
    Some(serde_json::json!({
        "results": [],
        "sibling_projects": siblings,
        "hint": SIBLING_HINT,
    }))
}

/// Truncates a string to the maximum response character limit, appending
/// a truncation notice if necessary.
///
/// An empty input is a legitimate answer — a valid filter that matched
/// nothing — and is returned unchanged. It used to trip a `debug_assert`,
/// which killed the whole server in a debug build while a release build
/// returned an empty text block, so the two profiles disagreed on a request
/// that was never invalid (#499).
///
/// A response that is a JSON document is never sliced: it is cut down
/// structurally by [`truncation::truncate_json_to`] so it still parses (#673). Only text
/// that is not JSON gets the `[... truncated at N chars]` notice.
pub(crate) fn truncate_response(s: &str) -> String {
    truncate_response_to(s, response_limit())
}

/// [`truncate_response`] with an explicit limit.
fn truncate_response_to(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        return s.to_string();
    }
    if let Some(json) = truncation::truncate_json_to(s, limit) {
        return json;
    }
    // Find a valid UTF-8 character boundary at or before the limit
    let mut end = limit;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    format!("{}\n\n[... truncated at {} chars]", &s[..end], end)
}

/// Renders `payload`, the JSON answer `original` with other node ids, in the
/// format of `original`, and cuts it again when the new ids made it too large.
pub(crate) fn rerender_json(original: &str, payload: Value) -> String {
    let limit = response_limit();
    // A cut answer is compact and has no line break; others are indented.
    if original.contains('\n') {
        let formatted = serde_json::to_string_pretty(&payload).unwrap_or_default();
        if formatted.len() <= limit {
            return formatted;
        }
    }
    let first_match = payload.pointer("/matches/0").unwrap_or(&payload);
    let rows = ["callers", "callees", "nodes"]
        .into_iter()
        .find(|key| first_match.get(key).is_some_and(Value::is_array));
    if let Some(key) = rows {
        return symbol_target::refit_match_response(payload, key, limit);
    }
    let compact = payload.to_string();
    truncation::truncate_json_to(&compact, limit).unwrap_or(compact)
}

/// Serializes a structured payload for a tool response without ever emitting
/// text that has stopped being JSON.
///
/// `truncate_response` slices an already-serialized string, which leaves the
/// caller holding a half-written object — `jq` fails and the CLI still exits 0
/// (#486). Here the payload is bounded *before* serialization by shedding whole
/// elements off the arrays named in `shedable`, so every byte we emit parses.
///
/// `shedable` names the arrays that may lose elements, in the order they should
/// be sacrificed (least useful first); a name may be a dotted path into nested
/// objects, e.g. `"changes.impacted_symbols"`. What was dropped is recorded
/// under a top-level `truncated` object, one entry per shed array:
/// `{"impacted_symbols": {"shown": 40, "total": 900}}`.
pub(crate) fn serialize_bounded_json(value: &Value, shedable: &[&str]) -> String {
    let fits = |v: &Value| -> Option<String> {
        let s = serde_json::to_string_pretty(v).unwrap_or_default();
        (s.len() <= response_limit()).then_some(s)
    };
    if let Some(s) = fits(value) {
        return s;
    }

    let mut working = value.clone();
    let mut totals: Vec<(&str, usize)> = Vec::new();
    for path in shedable {
        if let Some(len) = array_at(&working, path).map(Vec::len) {
            totals.push((path, len));
        }
    }

    // Halve the longest remaining array each round. Halving (rather than
    // popping) keeps this O(log n) serializations instead of one per dropped
    // element, which matters when a wide impact radius yields tens of
    // thousands of symbols.
    loop {
        let longest = totals
            .iter()
            .filter_map(|(path, _)| {
                let len = array_at(&working, path)?.len();
                (len > 0).then_some((len, *path))
            })
            .max_by_key(|(len, _)| *len);
        let Some((len, path)) = longest else {
            break;
        };
        let keep = len / 2;
        if let Some(arr) = array_at_mut(&mut working, path) {
            arr.truncate(keep);
        }
        set_truncation_note(&mut working, path, keep, &totals);
        if let Some(s) = fits(&working) {
            return s;
        }
    }

    // Nothing left to shed and the remainder still does not fit: the payload's
    // scalar content alone is over budget. Report that as JSON rather than
    // handing back a sliced object.
    let note = json!({
        "truncated": {
            "error": "payload exceeds the response limit even with every list emptied",
            "limit_chars": response_limit(),
            "totals": totals.iter().map(|(p, n)| json!({"field": p, "total": n})).collect::<Vec<_>>(),
        }
    });
    serde_json::to_string_pretty(&note).unwrap_or_default()
}

/// Records, under a top-level `truncated` object, that `path` was cut down to
/// `keep` of its original element count.
fn set_truncation_note(root: &mut Value, path: &str, keep: usize, totals: &[(&str, usize)]) {
    let total = totals
        .iter()
        .find(|(p, _)| *p == path)
        .map_or(keep, |(_, n)| *n);
    let key = path.rsplit('.').next().unwrap_or(path).to_string();
    let entry = json!({"shown": keep, "total": total});
    match root.get_mut("truncated").and_then(Value::as_object_mut) {
        Some(map) => {
            map.insert(key, entry);
        }
        None => {
            if let Some(map) = root.as_object_mut() {
                map.insert("truncated".to_string(), json!({key: entry}));
            }
        }
    }
}

/// Resolves a dotted path to an array inside `root`.
fn array_at<'a>(root: &'a Value, path: &str) -> Option<&'a Vec<Value>> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    cur.as_array()
}

/// Mutable counterpart of `array_at`.
fn array_at_mut<'a>(root: &'a mut Value, path: &str) -> Option<&'a mut Vec<Value>> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get_mut(seg)?;
    }
    cur.as_array_mut()
}

/// Like `truncate_response`, but everything from the last occurrence of
/// `marker` to the end of the string survives truncation as a suffix.
///
/// `tokensave_context` ends with the `### Retrieval` diagnostics footer,
/// followed by `seen_node_ids` and occasional hints — the small, load-bearing
/// tail of the response. Plain prefix truncation removes exactly that tail
/// whenever the Code section is large, which is also when a caller most needs
/// to know whether the retrieval behind it was trustworthy. The truncation
/// notice stays where content was cut, so the seam remains visible.
///
/// Falls back to plain truncation when the marker is absent or the tail is
/// too large to be the footer it is meant for (a marker echoed inside a huge
/// code block must not defeat the response limit).
pub(crate) fn truncate_response_keep_tail(s: &str, marker: &str) -> String {
    const MAX_TAIL_CHARS: usize = 2_000;
    let limit = response_limit();
    if s.len() <= limit {
        return s.to_string();
    }
    let Some(idx) = s.rfind(marker) else {
        return truncate_response(s);
    };
    let tail = &s[idx..];
    if tail.len() > MAX_TAIL_CHARS {
        return truncate_response(s);
    }
    let budget = limit - tail.len();
    let mut end = budget.min(idx);
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    format!(
        "{}\n\n[... truncated at {} chars]\n\n{}",
        &s[..end],
        end,
        tail
    )
}

/// Edit tools resolve an absolute `path` verbatim (see
/// `TokenSave::resolve_edit_target`) rather than only matching it against
/// the DB's canonical forward-slash paths, so they must keep a
/// drive-letter-absolute Windows path (`C:\...`) exactly as the caller
/// wrote it.
const EDIT_TOOLS_HONORING_ABSOLUTE_PATHS_VERBATIM: &[&str] = &[
    "tokensave_str_replace",
    "tokensave_multi_str_replace",
    "tokensave_insert_at",
    "tokensave_replace_symbol",
    "tokensave_insert_at_symbol",
    "tokensave_ast_grep_rewrite",
];

fn is_drive_absolute(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':')
}

/// Normalizes Windows backslash separators to `/` in the path-shaped tool
/// arguments (`file`, `path`, `file_path`, and the `path_include` /
/// `path_exclude` arrays) so they match the DB's canonical forward-slash
/// stored paths (#204). Verbatim/UNC paths (leading `\\`) are left alone —
/// rewriting their prefix would break them on Windows. For the edit tools
/// (`preserve_drive_absolute`), a drive-letter-absolute path is also left
/// alone, since those tools honor an absolute `path` verbatim.
fn normalize_path_args(args: &mut Value, preserve_drive_absolute: bool) {
    fn normalize(s: &str, preserve_drive_absolute: bool) -> Option<String> {
        if s.contains('\\')
            && !s.starts_with("\\\\")
            && !(preserve_drive_absolute && is_drive_absolute(s))
        {
            Some(s.replace('\\', "/"))
        } else {
            None
        }
    }
    let Some(map) = args.as_object_mut() else {
        return;
    };
    for key in ["file", "path", "file_path"] {
        if let Some(v) = map.get_mut(key) {
            if let Some(fixed) = v
                .as_str()
                .and_then(|s| normalize(s, preserve_drive_absolute))
            {
                *v = Value::String(fixed);
            }
        }
    }
    for key in ["path_include", "path_exclude"] {
        if let Some(arr) = map.get_mut(key).and_then(|v| v.as_array_mut()) {
            for v in arr {
                if let Some(fixed) = v
                    .as_str()
                    .and_then(|s| normalize(s, preserve_drive_absolute))
                {
                    *v = Value::String(fixed);
                }
            }
        }
    }
}

/// Dispatches a tool call to the appropriate handler, without session state.
///
/// Kept as a thin wrapper so existing callers (tests, CLI paths) keep working;
/// the server passes session state through [`handle_tool_call_with_session`].
pub async fn handle_tool_call(
    cg: &TokenSave,
    tool_name: &str,
    args: Value,
    server_stats: Option<Value>,
    scope_prefix: Option<&str>,
) -> Result<ToolResult> {
    handle_tool_call_with_session(cg, tool_name, args, server_stats, scope_prefix, false, None)
        .await
}

/// Dispatches a tool call to the appropriate handler.
///
/// Returns the tool result and touched file paths, or an error if the tool
/// name is unknown or the handler fails. The optional `server_stats` value
/// is included in `tokensave_status` responses when provided. `session`
/// carries per-session state (e.g. which roots already showed the full
/// `unscanned` detail block).
pub async fn handle_tool_call_with_session(
    cg: &TokenSave,
    tool_name: &str,
    args: Value,
    server_stats: Option<Value>,
    scope_prefix: Option<&str>,
    selected_graph: bool,
    session: Option<&SessionState>,
) -> Result<ToolResult> {
    dispatch_tool_call(
        cg,
        tool_name,
        args,
        StatusContext {
            server_stats,
            registry: None,
        },
        scope_prefix,
        selected_graph,
        !selected_graph,
        session,
    )
    .await
}

#[derive(Default)]
pub(crate) struct StatusContext<'a> {
    pub(crate) server_stats: Option<Value>,
    pub(crate) registry: Option<&'a crate::global_db::GlobalDb>,
}

/// Dispatches a tool call. `record_grants` is whether a search may record a
/// native-search grant in the state of the project it searched, which is the
/// caller's own project unless the call named another one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_tool_call(
    cg: &TokenSave,
    tool_name: &str,
    mut args: Value,
    status_context: StatusContext<'_>,
    scope_prefix: Option<&str>,
    selected_graph: bool,
    record_grants: bool,
    session: Option<&SessionState>,
) -> Result<ToolResult> {
    normalize_path_args(
        &mut args,
        EDIT_TOOLS_HONORING_ABSOLUTE_PATHS_VERBATIM.contains(&tool_name),
    );
    debug_assert!(
        !tool_name.is_empty(),
        "handle_tool_call called with empty tool_name"
    );
    debug_assert!(
        tool_name.starts_with("tokensave_"),
        "tool_name must start with 'tokensave_' prefix"
    );
    match tool_name {
        "tokensave_search" => {
            graph::handle_search(cg, args, scope_prefix, session, record_grants).await
        }
        "tokensave_search_batch" => {
            graph::handle_search_batch(cg, args, scope_prefix, session, record_grants).await
        }
        "tokensave_context" => graph::handle_context(cg, args, scope_prefix).await,
        "tokensave_callers" => graph::handle_callers(cg, args, scope_prefix, session).await,
        "tokensave_callees" => graph::handle_callees(cg, args, scope_prefix, session).await,
        "tokensave_impact" => graph::handle_impact(cg, args, scope_prefix).await,
        "tokensave_node" => graph::handle_node(cg, args).await,
        "tokensave_status" => {
            info::handle_status(cg, status_context, scope_prefix, selected_graph).await
        }
        crate::dotnet::constants::TOOL => {
            crate::dotnet::validate_language(args["language"].as_str())?;
            let kind = serde_json::from_value(args["kind"].clone()).map_err(|error| {
                crate::errors::TokenSaveError::Config {
                    message: format!("invalid .NET query kind: {error}"),
                }
            })?;
            let offset = args["offset"].as_u64().unwrap_or(0);
            let limit = args["limit"]
                .as_u64()
                .unwrap_or(crate::dotnet::DEFAULT_LIMIT as u64);
            let result = crate::dotnet::query(
                cg,
                kind,
                effective_path(&args, scope_prefix),
                args["category"].as_str().or_else(|| args["name"].as_str()),
                usize::try_from(offset).unwrap_or(usize::MAX),
                usize::try_from(limit).unwrap_or(usize::MAX),
            )
            .await?;
            Ok(ToolResult {
                value: serde_json::json!({"content": [{"type": "text", "text": result.to_string()}]}),
                touched_files: vec![],
            })
        }
        "tokensave_files" => info::handle_files(cg, args, scope_prefix).await,
        "tokensave_affected" => git::handle_affected(cg, args).await,
        "tokensave_dead_code" => analysis::handle_dead_code(cg, args, scope_prefix).await,
        "tokensave_ambiguous_calls" => {
            analysis::handle_ambiguous_calls(cg, args, scope_prefix).await
        }
        "tokensave_diff" => git::handle_diff(cg, args).await,
        "tokensave_diff_context" => git::handle_diff_context(cg, args).await,
        "tokensave_module_api" => analysis::handle_module_api(cg, args, scope_prefix).await,
        "tokensave_circular" => analysis::handle_circular(cg, args).await,
        "tokensave_imports" => analysis::handle_imports(cg, args).await,
        "tokensave_hotspots" => analysis::handle_hotspots(cg, args, scope_prefix).await,
        "tokensave_similar" => graph::handle_similar(cg, args).await,
        "tokensave_rename_preview" => edit::handle_rename_preview(cg, args).await,
        "tokensave_rename" => edit::handle_rename(cg, args).await,
        "tokensave_unused_imports" => analysis::handle_unused_imports(cg, args, scope_prefix).await,
        "tokensave_rank" => analysis::handle_rank(cg, args, scope_prefix).await,
        "tokensave_largest" => analysis::handle_largest(cg, args, scope_prefix).await,
        "tokensave_log" => blame::handle_log(cg, args).await,
        "tokensave_coupling" => analysis::handle_coupling(cg, args, scope_prefix).await,
        "tokensave_inheritance_depth" => {
            analysis::handle_inheritance_depth(cg, args, scope_prefix).await
        }
        "tokensave_distribution" => analysis::handle_distribution(cg, args, scope_prefix).await,
        "tokensave_recursion" => analysis::handle_recursion(cg, args, scope_prefix).await,
        "tokensave_complexity" => analysis::handle_complexity(cg, args, scope_prefix).await,
        "tokensave_doc_coverage" => analysis::handle_doc_coverage(cg, args, scope_prefix).await,
        "tokensave_god_class" => analysis::handle_god_class(cg, args, scope_prefix).await,
        "tokensave_changelog" => git::handle_changelog(cg, args).await,
        "tokensave_port_status" => info::handle_port_status(cg, args).await,
        "tokensave_port_order" => info::handle_port_order(cg, args).await,
        "tokensave_commit_context" => git::handle_commit_context(cg, args).await,
        "tokensave_pr_context" => git::handle_pr_context(cg, args).await,
        "tokensave_simplify_scan" => info::handle_simplify_scan(cg, args, scope_prefix).await,
        "tokensave_test_map" => health::handle_test_map(cg, args, scope_prefix).await,
        "tokensave_type_hierarchy" => info::handle_type_hierarchy(cg, args, scope_prefix).await,
        "tokensave_branch_search" => git::handle_branch_search(cg, args).await,
        "tokensave_branch_diff" => git::handle_branch_diff(cg, args).await,
        "tokensave_branch_list" => Ok(git::handle_branch_list(cg)),
        "tokensave_str_replace" => edit::handle_str_replace(cg, args).await,
        "tokensave_multi_str_replace" => edit::handle_multi_str_replace(cg, args).await,
        "tokensave_insert_at" => edit::handle_insert_at(cg, args).await,
        "tokensave_delete_symbol" => edit::handle_delete_symbol(cg, args).await,
        "tokensave_replace_lines" => edit::handle_replace_lines(cg, args).await,
        "tokensave_create_file" => edit::handle_create_file(cg, args).await,
        "tokensave_ast_grep_rewrite" => edit::handle_ast_grep_rewrite(cg, args).await,
        "tokensave_gini" => health::handle_gini(cg, args, scope_prefix).await,
        "tokensave_dependency_depth" => {
            health::handle_dependency_depth(cg, args, scope_prefix).await
        }
        "tokensave_health" => health::handle_health(cg, args, scope_prefix).await,
        "tokensave_redundancy" => redundancy::handle_redundancy(cg, args, scope_prefix).await,
        "tokensave_runtime" => health::handle_runtime(cg, args).await,
        "tokensave_dsm" => health::handle_dsm(cg, args, scope_prefix).await,
        "tokensave_test_risk" => health::handle_test_risk(cg, args, scope_prefix).await,
        "tokensave_test_coverage" => health::handle_test_coverage(cg, args).await,
        "tokensave_dependencies" => dependencies::handle_dependencies(cg, args).await,
        "tokensave_vuln_reachability" => {
            let online = crate::config::env_bool_override("TOKENSAVE_OSV_ONLINE", false);
            let mut report = crate::vulnerability::check(cg, online).await?;
            report.limit_for_mcp();
            Ok(ToolResult {
                value: json!({"content": [{"type": "text", "text": serde_json::to_string(&report)?}]}),
                touched_files: vec![],
            })
        }
        "tokensave_session_start" => health::handle_session_start(cg, args, scope_prefix).await,
        "tokensave_session_end" => health::handle_session_end(cg, args, scope_prefix).await,
        "tokensave_blame" => blame::handle_blame(cg, args).await,
        "tokensave_body" => info::handle_body(cg, args, scope_prefix).await,
        "tokensave_doc" => info::handle_doc(cg, args, scope_prefix).await,
        "tokensave_todos" => info::handle_todos(cg, args, scope_prefix).await,
        "tokensave_read" => info::handle_read(cg, args).await,
        "tokensave_entities" => info::handle_outline(cg, args, session).await,
        "tokensave_config" => info::handle_config(cg, &args),
        "tokensave_signature_search" => info::handle_signature_search(cg, args, scope_prefix).await,
        "tokensave_implementations" => graph::handle_implementations(cg, args, scope_prefix).await,
        "tokensave_unsafe_patterns" => {
            analysis::handle_unsafe_patterns(cg, args, scope_prefix).await
        }
        "tokensave_diagnostics" => analysis::handle_diagnostics(cg, args).await,
        "tokensave_constructors" => analysis::handle_constructors(cg, args, scope_prefix).await,
        "tokensave_field_sites" => analysis::handle_field_sites(cg, args, scope_prefix).await,
        "tokensave_callers_for" => graph::handle_callers_for(cg, args).await,
        "tokensave_call_chain" => graph::handle_call_chain(cg, args, scope_prefix).await,
        "tokensave_file_dependents" => graph::handle_file_dependents(cg, args).await,
        "tokensave_replace_symbol" => edit::handle_replace_symbol(cg, args).await,
        "tokensave_insert_at_symbol" => edit::handle_insert_at_symbol(cg, args).await,
        "tokensave_find_exact_symbol" => {
            graph::handle_find_exact_symbol(cg, args, scope_prefix).await
        }
        "tokensave_by_qualified_name" => graph::handle_by_qualified_name(cg, args).await,
        "tokensave_signature" => graph::handle_signature(cg, args).await,
        "tokensave_impls" => graph::handle_impls(cg, args).await,
        "tokensave_diagnose" => workflow::handle_diagnose(cg, args).await,
        "tokensave_run_affected_tests" => workflow::handle_run_affected_tests(cg, args).await,
        "tokensave_derives" => graph::handle_derives(cg, args).await,
        "tokensave_annotations" => graph::handle_annotations(cg, args).await,
        "tokensave_record_decision" => memory::handle_record_decision(cg, args).await,
        "tokensave_record_code_area" => memory::handle_record_code_area(cg, args).await,
        "tokensave_session_recall" => memory::handle_session_recall(cg, args).await,
        "tokensave_knowledge" => knowledge::handle_knowledge(cg, args).await,
        _ => Err(TokenSaveError::Config {
            message: format!("unknown tool: {tool_name}"),
        }),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::redundant_closure_for_method_calls,
    clippy::uninlined_format_args
)]
mod tests {
    use serde_json::json;

    use super::super::get_tool_definitions;
    use super::*;

    /// #486: a payload over the limit must still serialize to parseable JSON.
    #[test]
    fn bounded_json_stays_parseable_when_oversized() {
        let items: Vec<Value> = (0..5_000)
            .map(|i| json!({"id": format!("node-{i}"), "name": "some_function_name"}))
            .collect();
        let payload = json!({
            "changed_files": ["src/foo.rs"],
            "impacted_symbols_count": items.len(),
            "impacted_symbols": items,
        });
        let out = serialize_bounded_json(&payload, &["impacted_symbols"]);
        assert!(out.len() <= MAX_RESPONSE_CHARS, "len {}", out.len());
        let parsed: Value = serde_json::from_str(&out).expect("output must be valid JSON");
        assert_eq!(parsed["impacted_symbols_count"], 5_000);
        let shown = parsed["impacted_symbols"].as_array().unwrap().len();
        assert!(shown > 0 && shown < 5_000, "shown {shown}");
        assert_eq!(parsed["truncated"]["impacted_symbols"]["shown"], shown);
        assert_eq!(parsed["truncated"]["impacted_symbols"]["total"], 5_000);
        assert!(!out.contains("[... truncated at"));
    }

    #[test]
    fn bounded_json_leaves_small_payload_untouched() {
        let payload = json!({"impacted_symbols": [{"id": "a"}]});
        let out = serialize_bounded_json(&payload, &["impacted_symbols"]);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed, payload);
        assert!(parsed.get("truncated").is_none());
    }

    /// Sheds in the order given: the first list is sacrificed before the ones
    /// after it, so a caller's ranking of what matters is respected.
    #[test]
    fn bounded_json_sheds_in_declared_order() {
        let big: Vec<Value> = (0..4_000)
            .map(|i| json!({"i": i, "pad": "xxxxxxxxxx"}))
            .collect();
        let payload = json!({"first": big.clone(), "second": ["keep-me"]});
        let out = serialize_bounded_json(&payload, &["first", "second"]);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["second"], json!(["keep-me"]));
        assert!(parsed["first"].as_array().unwrap().len() < 4_000);
    }

    /// Nested (dotted) paths are what `tokensave_diff` uses for its envelope.
    #[test]
    fn bounded_json_sheds_through_dotted_path() {
        let items: Vec<Value> = (0..5_000)
            .map(|i| json!({"id": i, "pad": "yyyyyyyyyy"}))
            .collect();
        let payload =
            json!({"delegated_to": "diff_context", "changes": {"impacted_symbols": items}});
        let out = serialize_bounded_json(&payload, &["changes.impacted_symbols"]);
        assert!(out.len() <= MAX_RESPONSE_CHARS);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["delegated_to"], "diff_context");
        assert_eq!(parsed["truncated"]["impacted_symbols"]["total"], 5_000);
    }

    /// Unshedable bulk (one giant scalar) still yields JSON, not a sliced object.
    #[test]
    fn bounded_json_reports_when_nothing_can_be_shed() {
        let payload = json!({"blob": "z".repeat(MAX_RESPONSE_CHARS + 100)});
        let out = serialize_bounded_json(&payload, &["items"]);
        let parsed: Value = serde_json::from_str(&out).expect("output must be valid JSON");
        assert!(parsed["truncated"]["error"].is_string());
    }

    #[test]
    fn test_truncate_keep_tail_preserves_footer_and_ids() {
        let body = "x".repeat(MAX_RESPONSE_CHARS + 5_000);
        let tail =
            "### Retrieval\n- match: strong (best score 12.00)\n\nseen_node_ids: [\"a\",\"b\"]\n";
        let s = format!("{body}\n{tail}");
        let out = truncate_response_keep_tail(&s, "### Retrieval");
        assert!(out.contains("[... truncated at"), "{}", &out[..200]);
        assert!(out.ends_with(tail), "tail must survive truncation");
        assert!(out.len() <= MAX_RESPONSE_CHARS + 100, "len {}", out.len());
    }

    #[test]
    fn test_truncate_keep_tail_short_input_unchanged() {
        let s = "short\n### Retrieval\n- match: exact\n";
        assert_eq!(truncate_response_keep_tail(s, "### Retrieval"), s);
    }

    #[test]
    fn test_truncate_keep_tail_falls_back_without_marker() {
        let s = "y".repeat(MAX_RESPONSE_CHARS + 100);
        let out = truncate_response_keep_tail(&s, "### Retrieval");
        assert_eq!(out, truncate_response(&s));
    }

    #[test]
    fn test_truncate_keep_tail_rejects_oversized_tail() {
        // A marker echoed inside a huge code block must not defeat the limit.
        let s = format!(
            "{}### Retrieval\n{}",
            "b".repeat(100),
            "z".repeat(MAX_RESPONSE_CHARS)
        );
        let out = truncate_response_keep_tail(&s, "### Retrieval");
        assert_eq!(out, truncate_response(&s));
    }

    #[test]
    fn test_tool_definitions_complete() {
        let tools = get_tool_definitions();
        // ast_grep_rewrite is conditionally registered based on whether the
        // external `ast-grep` binary is on PATH — agents should never see a
        // tool that will instantly fail. The count and the per-tool checks
        // below adapt to the host's capability set.
        let expected_total = if super::super::definitions::ast_grep_available() {
            97
        } else {
            96
        };
        assert_eq!(tools.len(), expected_total);

        let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert!(tool_names.contains(&"tokensave_doc"));
        assert!(tool_names.contains(&"tokensave_create_file"));
        assert!(tool_names.contains(&"tokensave_search"));
        assert!(tool_names.contains(&"tokensave_search_batch"));
        assert!(tool_names.contains(&crate::dotnet::constants::TOOL));
        assert!(tool_names.contains(&"tokensave_context"));
        assert!(tool_names.contains(&"tokensave_callers"));
        assert!(tool_names.contains(&"tokensave_callees"));
        assert!(tool_names.contains(&"tokensave_callers_for"));
        assert!(tool_names.contains(&"tokensave_by_qualified_name"));
        assert!(tool_names.contains(&"tokensave_signature"));
        assert!(tool_names.contains(&"tokensave_impls"));
        assert!(tool_names.contains(&"tokensave_diagnose"));
        assert!(tool_names.contains(&"tokensave_run_affected_tests"));
        assert!(tool_names.contains(&"tokensave_derives"));
        assert!(tool_names.contains(&"tokensave_annotations"));
        assert!(tool_names.contains(&"tokensave_impact"));
        assert!(tool_names.contains(&"tokensave_node"));
        assert!(tool_names.contains(&"tokensave_status"));
        assert!(tool_names.contains(&"tokensave_verify"));
        assert!(tool_names.contains(&"tokensave_init"));
        assert!(tool_names.contains(&"tokensave_sync"));
        assert!(tool_names.contains(&"tokensave_gain"));
        assert!(tool_names.contains(&"tokensave_imports"));
        assert!(tool_names.contains(&"tokensave_files"));
        assert!(tool_names.contains(&"tokensave_affected"));
        assert!(tool_names.contains(&"tokensave_dead_code"));
        assert!(tool_names.contains(&"tokensave_diff_context"));
        assert!(tool_names.contains(&"tokensave_module_api"));
        assert!(tool_names.contains(&"tokensave_circular"));
        assert!(tool_names.contains(&"tokensave_hotspots"));
        assert!(tool_names.contains(&"tokensave_similar"));
        assert!(tool_names.contains(&"tokensave_rename_preview"));
        assert!(tool_names.contains(&"tokensave_rename"));
        assert!(tool_names.contains(&"tokensave_unused_imports"));
        assert!(tool_names.contains(&"tokensave_changelog"));
        assert!(tool_names.contains(&"tokensave_rank"));
        assert!(tool_names.contains(&"tokensave_largest"));
        assert!(tool_names.contains(&"tokensave_coupling"));
        assert!(tool_names.contains(&"tokensave_inheritance_depth"));
        assert!(tool_names.contains(&"tokensave_distribution"));
        assert!(tool_names.contains(&"tokensave_recursion"));
        assert!(tool_names.contains(&"tokensave_complexity"));
        assert!(tool_names.contains(&"tokensave_doc_coverage"));
        assert!(tool_names.contains(&"tokensave_god_class"));
        assert!(tool_names.contains(&"tokensave_port_status"));
        assert!(tool_names.contains(&"tokensave_port_order"));
        assert!(tool_names.contains(&"tokensave_commit_context"));
        assert!(tool_names.contains(&"tokensave_pr_context"));
        assert!(tool_names.contains(&"tokensave_simplify_scan"));
        assert!(tool_names.contains(&"tokensave_test_map"));
        assert!(tool_names.contains(&"tokensave_type_hierarchy"));
        assert!(tool_names.contains(&"tokensave_branch_search"));
        assert!(tool_names.contains(&"tokensave_branch_diff"));
        assert!(tool_names.contains(&"tokensave_branch_list"));
        assert!(tool_names.contains(&"tokensave_str_replace"));
        assert!(tool_names.contains(&"tokensave_multi_str_replace"));
        assert!(tool_names.contains(&"tokensave_insert_at"));
        if super::super::definitions::ast_grep_available() {
            assert!(tool_names.contains(&"tokensave_ast_grep_rewrite"));
        } else {
            assert!(!tool_names.contains(&"tokensave_ast_grep_rewrite"));
        }
        assert!(tool_names.contains(&"tokensave_gini"));
        assert!(tool_names.contains(&"tokensave_dependency_depth"));
        assert!(tool_names.contains(&"tokensave_health"));
        assert!(tool_names.contains(&"tokensave_redundancy"));
        assert!(tool_names.contains(&"tokensave_runtime"));
        assert!(tool_names.contains(&"tokensave_dsm"));
        assert!(tool_names.contains(&"tokensave_test_risk"));
        assert!(tool_names.contains(&"tokensave_test_coverage"));
        assert!(tool_names.contains(&"tokensave_dependencies"));
        assert!(tool_names.contains(&"tokensave_session_start"));
        assert!(tool_names.contains(&"tokensave_session_end"));
        assert!(tool_names.contains(&"tokensave_body"));
        assert!(tool_names.contains(&"tokensave_todos"));
        assert!(tool_names.contains(&"tokensave_record_decision"));
        assert!(tool_names.contains(&"tokensave_record_code_area"));
        assert!(tool_names.contains(&"tokensave_session_recall"));
        assert!(tool_names.contains(&"tokensave_knowledge"));
        assert!(tool_names.contains(&"tokensave_read"));
        assert!(tool_names.contains(&"tokensave_entities"));
        assert!(!tool_names.contains(&"tokensave_outline"));
        assert!(tool_names.contains(&"tokensave_implementations"));
        assert!(tool_names.contains(&"tokensave_unsafe_patterns"));
        assert!(tool_names.contains(&"tokensave_diagnostics"));
        assert!(tool_names.contains(&"tokensave_config"));
        assert!(tool_names.contains(&"tokensave_signature_search"));
        assert!(tool_names.contains(&"tokensave_constructors"));
        assert!(tool_names.contains(&"tokensave_field_sites"));
        assert!(tool_names.contains(&"tokensave_call_chain"));
        assert!(tool_names.contains(&"tokensave_file_dependents"));
        assert!(tool_names.contains(&"tokensave_replace_symbol"));
        assert!(tool_names.contains(&"tokensave_insert_at_symbol"));
        assert!(tool_names.contains(&"tokensave_find_exact_symbol"));
        assert!(tool_names.contains(&"tokensave_blame"));
        assert!(tool_names.contains(&"tokensave_log"));
        assert!(tool_names.contains(&"tokensave_diff"));
    }

    #[test]
    fn test_tool_definitions_have_schemas() {
        let tools = get_tool_definitions();
        for tool in &tools {
            assert!(!tool.name.is_empty());
            assert!(!tool.description.is_empty());
            assert!(tool.input_schema.is_object());
            assert_eq!(tool.input_schema["type"], "object");
        }
    }

    #[test]
    fn test_tool_definitions_have_annotations() {
        let tools = get_tool_definitions();
        let write_tools = [
            "tokensave_str_replace",
            "tokensave_multi_str_replace",
            "tokensave_insert_at",
            "tokensave_ast_grep_rewrite",
            "tokensave_session_start",
            "tokensave_session_end",
            "tokensave_record_decision",
            "tokensave_record_code_area",
            // Side-effecting tools with readOnlyHint=false.
            "tokensave_replace_symbol",
            "tokensave_insert_at_symbol",
            "tokensave_run_affected_tests",
            "tokensave_delete_symbol",
            "tokensave_replace_lines",
            "tokensave_rename",
            "tokensave_create_file",
            "tokensave_vuln_reachability",
            "tokensave_diagnostics",
            "tokensave_init",
            "tokensave_sync",
        ];
        for tool in &tools {
            assert!(
                crate::mcp::tools::tool_capability(&tool.name).is_some(),
                "unclassified tool {}",
                tool.name
            );
            let ann = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("{} missing annotations", tool.name));
            if write_tools.contains(&tool.name.as_str()) {
                assert_eq!(
                    ann["readOnlyHint"], false,
                    "{} should have readOnlyHint=false",
                    tool.name
                );
            } else {
                assert_eq!(
                    ann["readOnlyHint"], true,
                    "{} missing readOnlyHint",
                    tool.name
                );
            }
            assert!(
                ann["title"].is_string(),
                "{} missing title annotation",
                tool.name
            );
        }
    }

    #[test]
    fn test_always_load_tools() {
        let tools = get_tool_definitions();
        let always_load: Vec<&str> = tools
            .iter()
            .filter(|t| {
                t.meta
                    .as_ref()
                    .and_then(|m| m.get("anthropic/alwaysLoad"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            })
            .map(|t| t.name.as_str())
            .collect();
        assert!(
            always_load.contains(&"tokensave_context"),
            "tokensave_context must be alwaysLoad"
        );
        assert!(
            always_load.contains(&"tokensave_search"),
            "tokensave_search must be alwaysLoad"
        );
        assert!(
            !always_load.contains(&"tokensave_status"),
            "tokensave_status should load on demand"
        );
        // The call-graph tool agents use (tokensave-dev/tokensave-cli#1367);
        // `callees` and `impact` stay deferred.
        assert!(
            always_load.contains(&"tokensave_callers"),
            "tokensave_callers must be alwaysLoad"
        );
        assert_eq!(
            always_load.len(),
            3,
            "exactly 3 tools should be alwaysLoad, got {:?}",
            always_load
        );
    }

    #[test]
    fn test_truncate_short_response() {
        let short = "hello world";
        assert_eq!(truncate_response(short), short);
    }

    #[test]
    fn test_truncate_long_response() {
        let long = "x".repeat(20_000);
        let result = truncate_response(&long);
        assert!(result.len() < 20_000);
        assert!(result.contains("[... truncated at 15000 chars]"));
    }

    fn search_item(i: usize) -> Value {
        json!({
            "id": format!("function:{i:032x}"),
            "name": format!("handler_{i}"),
            "file": format!("src/module_{i}.rs"),
            "line": i,
            "signature": "x".repeat(300),
        })
    }

    #[test]
    fn oversized_top_level_array_stays_valid_json() {
        let items: Vec<Value> = (0..200).map(search_item).collect();
        let s = serde_json::to_string_pretty(&Value::Array(items)).unwrap();
        assert!(s.len() > MAX_RESPONSE_CHARS);

        let out = truncate_response(&s);
        assert!(out.len() <= MAX_RESPONSE_CHARS, "{}", out.len());
        let v: Value = serde_json::from_str(&out).expect("truncated output must parse");
        let kept = v["results"].as_array().expect("wrapped under results");
        assert!(!kept.is_empty(), "some items must survive");
        assert_eq!(v["truncated"], json!(true));
        assert_eq!(v["omitted"].as_u64().unwrap() as usize + kept.len(), 200);
        // Whole leading items survive, in order.
        assert_eq!(kept[0], search_item(0));
        assert_eq!(kept[kept.len() - 1], search_item(kept.len() - 1));
    }

    #[test]
    fn small_top_level_array_is_not_wrapped() {
        let items: Vec<Value> = (0..3).map(search_item).collect();
        let s = serde_json::to_string_pretty(&Value::Array(items)).unwrap();
        assert_eq!(truncate_response(&s), s);
    }

    #[test]
    fn oversized_object_sheds_its_primary_array() {
        let items: Vec<Value> = (0..200).map(search_item).collect();
        let payload = json!({"query": "handler", "count": 200, "matches": items});
        let s = serde_json::to_string_pretty(&payload).unwrap();

        let out = truncate_response(&s);
        assert!(out.len() <= MAX_RESPONSE_CHARS);
        let v: Value = serde_json::from_str(&out).expect("truncated output must parse");
        assert_eq!(v["query"], json!("handler"));
        assert_eq!(v["count"], json!(200));
        let kept = v["matches"].as_array().unwrap().len();
        assert!(kept > 0);
        assert_eq!(v["truncated"], json!(true));
        assert_eq!(v["omitted"].as_u64().unwrap() as usize + kept, 200);
    }

    #[test]
    fn oversized_string_field_is_shortened_at_a_line_boundary() {
        // `tokensave_read` in JSON format carries its content as one string.
        use std::fmt::Write as _;
        let body: String = (0..2_000).fold(String::new(), |mut acc, i| {
            let _ = writeln!(acc, "{i:>5}\tfn symbol_{i}()");
            acc
        });
        let payload = json!({"file": "src/lib.rs", "mode": "map", "body": body});
        let s = serde_json::to_string_pretty(&payload).unwrap();
        assert!(s.len() > MAX_RESPONSE_CHARS);

        let out = truncate_response(&s);
        assert!(out.len() <= MAX_RESPONSE_CHARS);
        let v: Value = serde_json::from_str(&out).expect("truncated output must parse");
        assert_eq!(v["file"], json!("src/lib.rs"));
        let kept = v["body"].as_str().unwrap();
        assert!(!kept.is_empty(), "some text must survive");
        assert!(body.starts_with(kept));
        assert!(kept.ends_with('\n'), "cut must land on a line boundary");
        assert_eq!(v["truncated"], json!(true));
        assert_eq!(
            v["omitted_chars"].as_u64().unwrap() as usize,
            body.len() - kept.len()
        );
        assert!(v.get("omitted").is_none());
    }

    /// Cuts `payload` to `limit` and checks what every cut answer promises.
    fn cut_to(payload: &Value, limit: usize) -> Value {
        let out = truncate_response_to(&serde_json::to_string_pretty(payload).unwrap(), limit);
        assert!(out.len() <= limit, "{} > {limit}", out.len());
        let v: Value = serde_json::from_str(&out).expect("cut output must parse");
        assert_eq!(v["truncated"], json!(true));
        assert!(v["truncation_hint"].is_string());
        v
    }

    /// Checks that `cut` is `original` with every loss counted next to it, or
    /// returned as elements and bytes for the top level.
    fn check_cut(original: &Value, cut: &Value, in_list: bool) -> (usize, usize) {
        let (mut items, mut chars) = (0, 0);
        match (original, cut) {
            (Value::Object(original), Value::Object(cut)) => {
                for (key, before) in original {
                    if ["count", "truncated"].contains(&key.as_str()) {
                        continue;
                    }
                    let after = &cut[key];
                    let count = |suffix: &str| {
                        cut.get(&format!("{key}{suffix}"))
                            .map_or(0, |v| v.as_u64().unwrap()) as usize
                    };
                    let (lost_items, lost_chars) = match (before, after) {
                        (Value::Array(all), Value::Array(kept)) => {
                            for (index, (all, kept)) in all.iter().zip(kept).enumerate() {
                                if let (Value::Array(all), Value::Array(kept)) = (all, kept) {
                                    assert_eq!(all[..kept.len()], kept[..]);
                                    let lost = all.len() - kept.len();
                                    let marked = if index == 0 {
                                        count("_first_omitted")
                                    } else {
                                        0
                                    };
                                    assert_eq!(lost, marked, "{key}");
                                } else {
                                    check_cut(all, kept, true);
                                }
                            }
                            (all.len() - kept.len(), 0)
                        }
                        _ => check_cut(before, after, in_list),
                    };
                    if in_list {
                        assert_eq!(count("_omitted"), lost_items, "{key}");
                        assert_eq!(count("_omitted_chars"), lost_chars, "{key}");
                    }
                    items += lost_items;
                    chars += lost_chars;
                    if lost_items > 0 && original.contains_key("total") {
                        assert_eq!(cut["count"], json!(after.as_array().unwrap().len()));
                        assert_eq!(cut["truncated"], json!(true));
                    }
                }
                if in_list {
                    (0, 0)
                } else {
                    (items, chars)
                }
            }
            (Value::String(all), Value::String(kept)) => {
                assert!(all.starts_with(kept.as_str()));
                (0, all.len() - kept.len())
            }
            _ => {
                assert_eq!(original, cut);
                (0, 0)
            }
        }
    }

    /// About 150 limits between `lowest` and `highest`, closest together at the
    /// end, where little has to go.
    fn many_limits(lowest: usize, highest: usize) -> impl Iterator<Item = usize> {
        let near_end = highest.saturating_sub(40).max(lowest);
        let step = 1 + (near_end - lowest) / 110;
        (lowest..near_end).step_by(step).chain(near_end..highest)
    }

    /// Cuts `payload` to many limits from `lowest` and checks every count.
    fn check_many_limits(payload: &Value, lowest: usize) {
        let compact = payload.to_string();
        for limit in many_limits(lowest, compact.len()) {
            let v = cut_to(payload, limit);
            assert!(v.get("error").is_none(), "limit {limit}: {v}");
            let (items, chars) = check_cut(payload, &v, false);
            let count = |key: &str| v.get(key).map_or(0, |v| v.as_u64().unwrap()) as usize;
            assert_eq!(
                (count("omitted"), count("omitted_chars")),
                (items, chars),
                "{limit}"
            );
        }
        let s = serde_json::to_string_pretty(payload).unwrap();
        assert_eq!(truncate_response_to(&s, compact.len()), compact);
    }

    #[test]
    fn every_count_agrees_with_the_answer_at_many_limits() {
        let group = |name: &str, rows: usize| {
            let rows: Vec<Value> = (0..rows)
                .map(|i| json!({"id": format!("function:{i}"), "via": ["a", "b", "c"]}))
                .collect();
            json!({
                "name": name, "count": rows.len(), "total": 99, "truncated": false,
                "callees": rows,
            })
        };
        let payload = json!({
            "matches": [group("a", 3), group("b", 30), group("c", 2)],
            "body": "some words in a string\n".repeat(40),
            "changes": {"files": ["x.rs", "y.rs", "z.rs"], "nodes": [group("d", 9)]},
        });
        check_many_limits(&payload, 1_100);
    }

    /// Cut element by element, a dependency cycle would look like a shorter
    /// one. `omitted` counts whole cycles.
    #[test]
    fn inner_lists_stay_whole_or_go() {
        let cycle = |id: usize, len: usize| -> Vec<String> {
            (0..len)
                .map(|i| format!("src/cycle_{id}/file_{i}.rs"))
                .collect()
        };
        let cycles: Vec<_> = (0..20).map(|id| cycle(id, 10)).collect();
        let payload = json!({"cycle_count": 20, "cycles": cycles});
        check_many_limits(&payload, 700);

        let v = cut_to(&payload, 2_000);
        let kept = v["cycles"].as_array().unwrap();
        assert!(kept.len() > 1);
        assert!(kept
            .iter()
            .all(|cycle| cycle.as_array().unwrap().len() == 10));
        assert_eq!(v["omitted"], json!(20 - kept.len()));

        // The first one alone is too large: a part of it, clearly marked.
        let payload = json!({"cycles": [cycle(0, 200), cycle(1, 2)]});
        let v = cut_to(&payload, 2_000);
        let kept = v["cycles"][0].as_array().unwrap().len();
        assert!(kept > 10);
        assert_eq!(v["cycles_first_omitted"], json!(200 - kept));
        assert_eq!(v["omitted"], json!(1));
        check_many_limits(&payload, 500);
    }

    /// Another element is only cut when each of its lists keeps something.
    #[test]
    fn later_elements_never_show_an_emptied_list() {
        let groups: Vec<Value> = (0..6)
            .map(|i| match_with_rows(&format!("M{i}"), 4))
            .collect();
        let payload = json!({ "matches": groups });
        for limit in many_limits(1_200, payload.to_string().len()) {
            let v = cut_to(&payload, limit);
            for group in v["matches"].as_array().unwrap() {
                assert_ne!(group["nodes"], json!([]), "limit {limit}");
            }
        }
    }

    #[test]
    fn counts_do_not_replace_fields_of_the_answer() {
        let rows: Vec<Value> = (0..50).map(search_item).collect();
        let payload = json!({"matches": [{
            "nodes": rows, "nodes_omitted": "a field of the answer",
            "calls": rows, "calls_omitted": 7,
        }]});
        let v = cut_to(&payload, 5_000);
        let group = &v["matches"][0];
        let kept = |key: &str| group[key].as_array().unwrap().len();
        assert_eq!(group["nodes_omitted"], json!("a field of the answer"));
        assert_eq!(group["_nodes_omitted"], json!(50 - kept("nodes")));
        assert_eq!(group["calls_omitted"], json!(7 + 50 - kept("calls")));
    }

    #[test]
    fn count_is_left_alone_when_it_could_describe_two_lists() {
        let rows: Vec<Value> = (0..50).map(search_item).collect();
        let payload = json!({"matches": [{
            "count": 50, "total": 50, "truncated": false, "nodes": rows, "calls": rows,
        }]});
        let v = cut_to(&payload, 5_000);
        let group = &v["matches"][0];
        assert_eq!(group["count"], json!(50));
        assert_eq!(group["truncated"], json!(true));
        for key in ["nodes", "calls"] {
            let kept = group[key].as_array().unwrap().len();
            assert_eq!(group[format!("{key}_omitted")], json!(50 - kept));
        }
    }

    fn match_with_rows(name: &str, rows: usize) -> Value {
        let rows: Vec<Value> = (0..rows).map(search_item).collect();
        json!({"qualified_name": name, "node_id": format!("method:{name}"), "nodes": rows})
    }

    /// #92: the first element alone is over the limit.
    #[test]
    fn oversized_first_element_is_shortened_instead_of_dropped() {
        let payload = json!({"symbol": "new", "matches": [match_with_rows("A::new", 100)]});
        let v = cut_to(&payload, 5_000);
        let group = &v["matches"][0];
        let kept = group["nodes"].as_array().unwrap();
        assert!(kept.len() > 5, "kept {}", kept.len());
        assert_eq!(group["node_id"], json!("method:A::new"));
        assert_eq!(kept.last(), Some(&search_item(kept.len() - 1)));
        assert_eq!(group["nodes_omitted"], json!(100 - kept.len()));
        assert!(v.get("omitted").is_none(), "no whole match was dropped");
    }

    #[test]
    fn element_that_does_not_fit_is_shortened_after_whole_ones() {
        let first = match_with_rows("A::new", 2);
        let payload = json!({"matches": [
            first, match_with_rows("B::new", 100), match_with_rows("C::new", 1),
        ]});
        let v = cut_to(&payload, 5_000);
        assert_eq!(v["matches"][0], first);
        let kept = v["matches"][1]["nodes"].as_array().unwrap().len();
        assert!(kept > 1);
        assert_eq!(v["matches"][1]["nodes_omitted"], json!(100 - kept));
        assert_eq!(v["matches"].as_array().unwrap().len(), 2);
        assert_eq!(v["omitted"], json!(1));
    }

    #[test]
    fn counts_of_a_shortened_nested_list_match_it() {
        let rows: Vec<Value> = (0..100).map(search_item).collect();
        let group = json!({"count": 100, "total": 250, "truncated": false, "callees": rows});
        let v = cut_to(&json!({"matches": [group]}), 5_000);
        let group = &v["matches"][0];
        let kept = group["callees"].as_array().unwrap().len();
        assert!(kept > 0 && kept < 100);
        assert_eq!(group["count"], json!(kept));
        assert_eq!(group["total"], json!(250));
        assert_eq!(group["truncated"], json!(true));
    }

    /// Two lists of nearly the same size: neither may use up the space.
    #[test]
    fn no_list_is_emptied_while_each_has_room_for_an_element() {
        let rows: Vec<Value> = (0..40).map(search_item).collect();
        let payload = json!({
            "matches": [match_with_rows("A::new", 40)],
            "unanswered": rows,
        });
        for limit in [1_500, 3_000, 10_000] {
            let v = cut_to(&payload, limit);
            assert_ne!(v["matches"][0]["nodes"], json!([]));
            assert_ne!(v["unanswered"], json!([]));
        }
    }

    #[test]
    fn document_at_the_exact_limit_is_unchanged() {
        let payload = json!({"matches": [match_with_rows("A::new", 5)]});
        let s = serde_json::to_string_pretty(&payload).unwrap();
        assert_eq!(truncate_response_to(&s, s.len()), s);

        // One byte less and only the whitespace goes: nothing is lost.
        let compact = payload.to_string();
        assert_eq!(truncate_response_to(&s, s.len() - 1), compact);
        assert_eq!(truncate_response_to(&s, compact.len()), compact);

        let v = cut_to(&payload, compact.len() - 1);
        assert_eq!(v["matches"][0]["nodes_omitted"], json!(1));
    }

    /// Every limit gives valid JSON within it, whatever the cut falls on.
    #[test]
    fn unicode_and_escapes_survive_every_cut() {
        let text = "è\u{1F980}\"\\\u{1}\t日本".repeat(60);
        let payload = json!({
            "sym\"bol": "日本",
            "matches": [{"näme": "Größe", "callers": [
                {"file": "src/日本.rs", "note": text}, {"file": "src/🦀.rs", "note": "ü"},
            ]}],
            "body": text,
        });
        let full = payload.to_string().len();
        for limit in 600..full {
            let v = cut_to(&payload, limit);
            assert!(text.starts_with(v["body"].as_str().unwrap()));
            assert_eq!(v["sym\"bol"], json!("日本"));
        }
    }

    #[test]
    fn deeply_nested_lists_are_shortened_at_the_bottom() {
        let mut payload = json!((0..2_000).collect::<Vec<_>>());
        for _ in 0..40 {
            payload = json!([{"child": payload}]);
        }
        let v = cut_to(&json!({ "tree": payload }), 3_000);
        let mut cursor = &v["tree"];
        for _ in 0..40 {
            cursor = &cursor[0]["child"];
        }
        assert!(cursor.as_array().unwrap().len() > 100);
    }

    #[test]
    fn huge_string_inside_a_list_is_shortened() {
        let payload = json!({"results": [{"id": "a", "body": "line of code\n".repeat(2_000)}]});
        let v = cut_to(&payload, 2_000);
        let body = v["results"][0]["body"].as_str().unwrap();
        assert!(body.len() > 1_000 && body.ends_with('\n'));
        assert_eq!(v["results"][0]["id"], json!("a"));
        assert_eq!(
            v["results"][0]["body_omitted_chars"],
            json!(2_000 * "line of code\n".len() - body.len())
        );
    }

    #[test]
    fn many_small_lists_share_the_space() {
        let files: serde_json::Map<String, Value> = (0..300)
            .map(|i| {
                (
                    format!("src/file_{i}.rs"),
                    json!([format!("test_{i}_{}", "x".repeat(60))]),
                )
            })
            .collect();
        let v = cut_to(&json!({ "files": files }), 15_000);
        let files = v["files"].as_object().unwrap();
        assert_eq!(files.len(), 300);
        let kept = files.values().filter(|tests| tests[0].is_string()).count();
        assert!(kept > 50, "kept {kept}");
        assert_eq!(v["omitted"], json!(300 - kept));
    }

    #[test]
    fn unshrinkable_json_still_parses() {
        // Many scalar keys: no array or long string to cut.
        let map: serde_json::Map<String, Value> =
            (0..2_000).map(|i| (format!("key_{i}"), json!(i))).collect();
        let s = serde_json::to_string_pretty(&Value::Object(map)).unwrap();
        assert!(s.len() > MAX_RESPONSE_CHARS);

        let out = truncate_response(&s);
        assert!(out.len() <= MAX_RESPONSE_CHARS);
        let v: Value = serde_json::from_str(&out).expect("fallback must parse");
        assert_eq!(v["truncated"], json!(true));
    }

    #[test]
    fn non_json_text_keeps_the_text_notice() {
        let text = format!("[not json {}", "y".repeat(20_000));
        let out = truncate_response(&text);
        assert!(out.ends_with("[... truncated at 15000 chars]"));
    }

    #[test]
    fn unlimited_response_limit_returns_input_unchanged() {
        let items: Vec<Value> = (0..200).map(search_item).collect();
        let s = serde_json::to_string_pretty(&Value::Array(items)).unwrap();
        assert_eq!(truncate_response_to(&s, usize::MAX), s);
    }

    #[test]
    fn test_tool_definitions_serializable() {
        let tools = get_tool_definitions();
        let json = serde_json::to_string(&tools).unwrap();
        assert!(json.contains("tokensave_search"));
        assert!(json.contains("tokensave_status"));
    }

    #[test]
    fn test_require_node_id_canonical() {
        let args = json!({"node_id": "fn:abc123"});
        assert_eq!(require_node_id(&args).unwrap(), "fn:abc123");
    }

    #[test]
    fn test_require_node_id_alias() {
        let args = json!({"id": "trait:def456"});
        assert_eq!(require_node_id(&args).unwrap(), "trait:def456");
    }

    #[test]
    fn test_require_node_id_prefers_canonical() {
        let args = json!({"node_id": "fn:canonical", "id": "fn:alias"});
        assert_eq!(require_node_id(&args).unwrap(), "fn:canonical");
    }

    #[test]
    fn test_require_node_id_missing() {
        let args = json!({"query": "something"});
        assert!(require_node_id(&args).is_err());
    }

    #[test]
    fn diff_tool_is_registered() {
        let tools = get_tool_definitions();
        assert!(tools.iter().any(|t| t.name == "tokensave_diff"));
    }

    #[test]
    fn filter_by_path_lists_empty_lists_unchanged() {
        let items = vec!["src/a.rs", "vendor/b.rs"];
        let out = filter_by_path_lists(items.clone(), &[], &[], |s| s);
        assert_eq!(out, items);
    }

    #[test]
    fn filter_by_path_lists_exclude_drops_match() {
        let items = vec!["src/a.rs", "vendor/b.rs"];
        let out = filter_by_path_lists(items, &[], &["vendor".to_string()], |s| s);
        assert_eq!(out, vec!["src/a.rs"]);
    }

    #[test]
    fn filter_by_path_lists_include_keeps_only_match() {
        let items = vec!["src/a.rs", "vendor/b.rs"];
        let out = filter_by_path_lists(items, &["vendor".to_string()], &[], |s| s);
        assert_eq!(out, vec!["vendor/b.rs"]);
    }

    #[test]
    fn filter_by_path_lists_exclude_takes_precedence() {
        let items = vec!["src/a.rs", "vendor/b.rs"];
        // "b" matches include for vendor, but vendor is also excluded → dropped.
        let out = filter_by_path_lists(
            items,
            &["b.rs".to_string(), "a.rs".to_string()],
            &["vendor".to_string()],
            |s| s,
        );
        assert_eq!(out, vec!["src/a.rs"]);
    }

    #[test]
    fn filter_by_path_lists_normalizes_backslashes() {
        let items = vec!["src\\a.rs", "vendor\\b.rs"];
        let out = filter_by_path_lists(items, &["src/".to_string()], &[], |s| s);
        assert_eq!(out, vec!["src\\a.rs"]);
    }

    #[test]
    fn filter_by_path_lists_normalizes_backslash_substrings() {
        // Windows caller passes backslash filters against canonical
        // forward-slash stored paths (#204).
        let items = vec!["apps/admin/src/x.tsx", "apps/web/src/y.tsx"];
        let out = filter_by_path_lists(items, &["apps\\admin\\src".to_string()], &[], |s| s);
        assert_eq!(out, vec!["apps/admin/src/x.tsx"]);
        let items = vec!["apps/admin/src/x.tsx", "apps/web/src/y.tsx"];
        let out = filter_by_path_lists(items, &[], &["apps\\web".to_string()], |s| s);
        assert_eq!(out, vec!["apps/admin/src/x.tsx"]);
    }

    #[test]
    fn normalize_path_args_rewrites_path_shaped_keys() {
        let mut args = serde_json::json!({
            "file": "apps\\admin\\src\\StatCard.tsx",
            "path": "apps\\admin",
            "path_include": ["apps\\admin\\src", "already/fine"],
            "path_exclude": ["node_modules\\x"],
            "query": "leave\\alone",
        });
        normalize_path_args(&mut args, false);
        assert_eq!(args["file"], "apps/admin/src/StatCard.tsx");
        assert_eq!(args["path"], "apps/admin");
        assert_eq!(args["path_include"][0], "apps/admin/src");
        assert_eq!(args["path_include"][1], "already/fine");
        assert_eq!(args["path_exclude"][0], "node_modules/x");
        // Non-path keys are untouched.
        assert_eq!(args["query"], "leave\\alone");
    }

    #[test]
    fn normalize_path_args_leaves_verbatim_unc_paths_alone() {
        let mut args = serde_json::json!({
            "path": "\\\\?\\C:\\repo\\src",
            "file": "C:\\repo\\src\\a.rs",
        });
        normalize_path_args(&mut args, false);
        // Verbatim prefix must not be rewritten; drive-letter paths are,
        // since preserve_drive_absolute is false here.
        assert_eq!(args["path"], "\\\\?\\C:\\repo\\src");
        assert_eq!(args["file"], "C:/repo/src/a.rs");
    }

    #[test]
    fn normalize_path_args_preserves_drive_absolute_for_edit_tools() {
        let mut args = serde_json::json!({
            "path": "C:\\Users\\dev\\notes.txt",
        });
        normalize_path_args(&mut args, true);
        assert_eq!(args["path"], "C:\\Users\\dev\\notes.txt");
    }
}
