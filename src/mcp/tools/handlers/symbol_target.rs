//! Symbol-name resolution shared by `tokensave_body` (#651) and the traversal
//! tools that accept a `symbol` in place of a `node_id` (#669):
//! `tokensave_callers`, `tokensave_callees`, `tokensave_impact` and
//! `tokensave_type_hierarchy`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::mem;
use std::slice;

use serde_json::{json, Map, Value};

use super::truncation;
use crate::errors::{Result, TokenSaveError};
use crate::tokensave::TokenSave;
use crate::types::{Node, NodeKind};

/// Default and maximum number of matches a traversal tool answers for a
/// `symbol` that names several definitions (#669).
const MAX_MATCHES_DEFAULT: usize = 3;
const MAX_MATCHES_MAX: usize = 20;

/// Default and maximum number of results reported per match by callers,
/// callees and impact (#669).
pub(super) const RESULT_LIMIT_DEFAULT: usize = 50;
const RESULT_LIMIT_MAX: usize = 500;

/// Part of an oversized answer (one in this many bytes) that the headings of
/// unanswered matches may always use.
const UNANSWERED_SHARE: usize = 4;

/// Field of a caller that lists its call sites.
const REFERENCES: &str = "references";

/// Counts the dropped call sites with `to_read`, on a caller for its own list
/// and on a match for all its callers.
const TO_READ_OMITTED: &str = "to_read_omitted";

/// Search hits consulted to order several matches the way `tokensave_search`
/// ranks them.
const SEARCH_RANK_WINDOW: usize = 100;

/// Search hits listed when a `symbol` matches nothing by name.
const SUGGESTION_COUNT: usize = 5;

// Core's qualified-name fallback and bare-name lookup limits, respectively.
const QUALIFIED_NAME_FALLBACK_LIMIT: usize = 50;
const BARE_NAME_LOOKUP_LIMIT: usize = 200;

/// Resolves `symbol` to nodes: the literal qualified-name / name lookup
/// first, then a member-path match that treats `.` and `::` alike, so
/// `Type.Member`, `Ns.Type.Member` and `Type::Member` all work regardless of
/// whether the language stores a namespace as `App.Tests` or `App::Tests`.
pub(super) async fn resolve_symbol_nodes(cg: &TokenSave, symbol: &str) -> Result<Vec<Node>> {
    let literal = cg.get_nodes_by_qualified_name(symbol).await?;
    if !literal.is_empty() {
        return Ok(literal);
    }
    let wanted = member_path_segments(symbol);
    let Some(last) = wanted.last().filter(|_| wanted.len() >= 2) else {
        return Ok(literal);
    };
    let by_name = cg.get_nodes_by_name(last).await?;
    Ok(by_name
        .into_iter()
        .filter(|n| member_path_segments(&n.qualified_name).ends_with(&wanted))
        .collect())
}

async fn resolve_symbol_nodes_in_paths(
    cg: &TokenSave,
    symbol: &str,
    scope_prefix: Option<&str>,
    path_include: &[String],
) -> Result<Vec<Node>> {
    let filter_nodes = |nodes| {
        let nodes = super::filter_by_scope(nodes, scope_prefix, |n: &Node| &n.file_path);
        super::filter_by_path_lists(nodes, path_include, &[], |n| &n.file_path)
    };
    let literal = cg.get_nodes_by_qualified_name(symbol).await?;
    let exact = literal.first().is_some_and(|n| n.qualified_name == symbol);
    if exact || (!literal.is_empty() && literal.len() < QUALIFIED_NAME_FALLBACK_LIMIT) {
        return Ok(filter_nodes(literal));
    }

    let wanted = member_path_segments(symbol);
    let member_name = wanted.last().filter(|_| wanted.len() >= 2);
    let suffix = symbol.contains("::").then(|| format!("::{symbol}"));
    let matches_symbol = |node: &Node| {
        if literal.is_empty() {
            member_name.is_some_and(|name| node.name == *name)
                && member_path_segments(&node.qualified_name).ends_with(&wanted)
        } else if let Some(suffix) = &suffix {
            let name = node.qualified_name.as_bytes();
            name[name.len().saturating_sub(suffix.len())..].eq_ignore_ascii_case(suffix.as_bytes())
        } else {
            node.name == symbol
        }
    };
    let limit = if literal.is_empty() {
        let Some(name) = member_name else {
            return Ok(literal);
        };
        let nodes = cg.get_nodes_by_name(name).await?;
        if nodes.len() < BARE_NAME_LOOKUP_LIMIT {
            return Ok(filter_nodes(nodes)
                .into_iter()
                .filter(matches_symbol)
                .collect());
        }
        BARE_NAME_LOOKUP_LIMIT
    } else {
        QUALIFIED_NAME_FALLBACK_LIMIT
    };

    // A capped global lookup may omit the requested file. Look in the selected
    // files before taking the first matches, using Core's indexed file lookup.
    let files = super::filter_by_scope(cg.get_all_files().await?, scope_prefix, |f| &f.path);
    let mut files = super::filter_by_path_lists(files, path_include, &[], |f| &f.path);
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let mut nodes = Vec::new();
    for file in files {
        let remaining = limit - nodes.len();
        nodes.extend(
            cg.get_nodes_by_file(&file.path)
                .await?
                .into_iter()
                .filter(matches_symbol)
                .take(remaining),
        );
        if nodes.len() == limit {
            break;
        }
    }
    Ok(nodes)
}

/// Splits a qualified name on both `::` and `.` into non-empty segments.
pub(super) fn member_path_segments(name: &str) -> Vec<&str> {
    name.split("::")
        .flat_map(|part| part.split('.'))
        .filter(|seg| !seg.is_empty())
        .collect()
}

/// A node's qualified name without the leading file-path segment(s) the
/// extractors prepend, e.g. `src/A.cs::src/A.cs::App::A::Run` → `App::A::Run`.
pub(super) fn display_qualified_name(n: &Node) -> &str {
    let prefix = format!("{}::", n.file_path);
    let mut qn = n.qualified_name.as_str();
    while let Some(rest) = qn.strip_prefix(prefix.as_str()) {
        qn = rest;
    }
    qn
}

/// Ordering key used by `handle_body` to choose between same-named symbols.
/// Lower number = higher preference (sorted ascending). Callable kinds rank
/// best because the user almost always asks for "show me the body of X"
/// expecting a function or method; type definitions are next; fields,
/// variants, use statements come last.
pub(super) fn body_kind_preference(kind: &NodeKind) -> u8 {
    match kind {
        NodeKind::Function
        | NodeKind::Method
        | NodeKind::SingletonMethod
        | NodeKind::StructMethod
        | NodeKind::Constructor
        | NodeKind::AbstractMethod
        | NodeKind::ArrowFunction
        | NodeKind::Procedure => 0,
        NodeKind::Struct
        | NodeKind::Enum
        | NodeKind::Trait
        | NodeKind::Class
        | NodeKind::InnerClass
        | NodeKind::Interface
        | NodeKind::InterfaceType
        | NodeKind::Record
        | NodeKind::CaseClass
        | NodeKind::DataClass
        | NodeKind::SealedClass
        | NodeKind::TypeAlias
        | NodeKind::Union
        | NodeKind::Typedef => 1,
        NodeKind::Impl => 2,
        NodeKind::Const | NodeKind::Static | NodeKind::Macro | NodeKind::PreprocessorDef => 3,
        NodeKind::Field
        | NodeKind::ValField
        | NodeKind::VarField
        | NodeKind::Property
        | NodeKind::CSharpProperty
        | NodeKind::EnumVariant => 4,
        NodeKind::Use | NodeKind::Include => 5,
        _ => 6,
    }
}

/// Which kinds win when a `symbol` names definitions of several kinds. Only
/// the best tier present is answered.
#[derive(Clone, Copy)]
pub(super) enum KindRanking {
    /// Callers, callees, impact: a function and a type rank together, ahead
    /// of a same-named field, constant or import, so a class and its
    /// same-named constructor are both answered.
    Definition,
    /// Type hierarchy: a type outranks a same-named function, since only a
    /// type has implementors.
    TypeFirst,
}

impl KindRanking {
    fn rank(self, kind: &NodeKind) -> u8 {
        let pref = body_kind_preference(kind);
        match self {
            Self::Definition => pref.max(1),
            Self::TypeFirst => match pref {
                0 => 1,
                1 => 0,
                other => other,
            },
        }
    }
}

/// Nodes sharing one qualified name. Overloads are answered together.
pub(super) struct MatchGroup {
    /// Never empty; sorted by file and line.
    pub(super) nodes: Vec<Node>,
}

impl MatchGroup {
    fn head(&self) -> &Node {
        &self.nodes[0]
    }

    /// Ids of every node in the group.
    pub(super) fn ids(&self) -> Vec<String> {
        self.nodes.iter().map(|n| n.id.clone()).collect()
    }

    /// The group's heading: qualified name, kind, file, line and node id,
    /// plus every overload's id and location when there are several.
    pub(super) fn header(&self) -> Map<String, Value> {
        let n = self.head();
        let mut m = Map::new();
        m.insert(
            "qualified_name".to_string(),
            json!(display_qualified_name(n)),
        );
        m.insert("kind".to_string(), json!(n.kind.as_str()));
        m.insert("file".to_string(), json!(n.file_path));
        m.insert("line".to_string(), json!(super::display_line(n.start_line)));
        m.insert(
            "end_line".to_string(),
            json!(super::display_line(n.end_line)),
        );
        m.insert("node_id".to_string(), json!(n.id));
        if self.nodes.len() > 1 {
            let overloads: Vec<Value> = self
                .nodes
                .iter()
                .map(|o| {
                    json!({
                        "node_id": o.id,
                        "file": o.file_path,
                        "line": super::display_line(o.start_line),
                        "end_line": super::display_line(o.end_line),
                    })
                })
                .collect();
            m.insert("overloads".to_string(), Value::Array(overloads));
        }
        m
    }

    /// The heading as one text line: `App::A::Run (method) src/A.cs:5-9 id=…`.
    pub(super) fn header_line(&self) -> String {
        let n = self.head();
        let mut line = node_line(n);
        if self.nodes.len() > 1 {
            let others: Vec<String> = self.nodes[1..]
                .iter()
                .map(|o| {
                    format!(
                        "{}:{}-{} id={}",
                        o.file_path,
                        super::display_line(o.start_line),
                        super::display_line(o.end_line),
                        o.id
                    )
                })
                .collect();
            let _ = write!(line, " (overloads: {})", others.join(", "));
        }
        line
    }
}

/// One node as a text line: qualified name, kind, file, line range and id.
fn node_line(n: &Node) -> String {
    format!(
        "{} ({}) {}:{}-{} id={}",
        display_qualified_name(n),
        n.kind.as_str(),
        n.file_path,
        super::display_line(n.start_line),
        super::display_line(n.end_line),
        n.id
    )
}

/// One node's heading fields, without results.
fn node_header(n: &Node) -> Value {
    json!({
        "qualified_name": display_qualified_name(n),
        "kind": n.kind.as_str(),
        "file": n.file_path,
        "line": super::display_line(n.start_line),
        "end_line": super::display_line(n.end_line),
        "node_id": n.id,
    })
}

/// What a traversal tool was asked about.
pub(super) enum Target {
    /// An explicit `node_id` (or a `symbol` that is itself a node id): the
    /// tool answers with its single-node output.
    NodeId(String),
    /// A `symbol` name, resolved to zero or more match groups.
    Symbol(SymbolMatches),
}

/// A `symbol` resolved to match groups, in `tokensave_search` rank order.
pub(super) struct SymbolMatches {
    pub(super) symbol: String,
    /// The first `max_matches` groups; the tool answers each.
    pub(super) answered: Vec<MatchGroup>,
    /// Groups past `max_matches`, listed without results.
    pub(super) unanswered: Vec<MatchGroup>,
    max_matches: usize,
    /// Closest search hits when nothing matched by name; listed, never
    /// answered, since a fuzzy hit is not what the caller named.
    suggestions: Vec<Node>,
}

/// Reads `node_id` (alias `id`) or `symbol` from `args`. `node_id` wins when
/// both are given; neither is an error.
pub(super) async fn resolve_target(
    cg: &TokenSave,
    args: &Value,
    scope_prefix: Option<&str>,
    ranking: KindRanking,
) -> Result<Target> {
    resolve_target_with_path_include(cg, args, scope_prefix, ranking, &[]).await
}

/// Applies path includes to symbol matches before grouping and ranking.
pub(super) async fn resolve_target_with_path_include(
    cg: &TokenSave,
    args: &Value,
    scope_prefix: Option<&str>,
    ranking: KindRanking,
    path_include: &[String],
) -> Result<Target> {
    let id = ["node_id", "id"]
        .iter()
        .find_map(|key| args.get(*key).and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty());
    if let Some(id) = id {
        return Ok(Target::NodeId(id.to_string()));
    }
    let symbol = args
        .get("symbol")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TokenSaveError::Config {
            message: "missing required parameter: symbol (or node_id)".to_string(),
        })?;
    let max_matches =
        args.get("max_matches")
            .and_then(Value::as_u64)
            .map_or(MAX_MATCHES_DEFAULT, |v| {
                usize::try_from(v)
                    .unwrap_or(MAX_MATCHES_MAX)
                    .clamp(1, MAX_MATCHES_MAX)
            });

    let mut nodes = if path_include.is_empty() || path_include.iter().any(String::is_empty) {
        super::filter_by_scope(resolve_symbol_nodes(cg, symbol).await?, scope_prefix, |n| {
            &n.file_path
        })
    } else {
        resolve_symbol_nodes_in_paths(cg, symbol, scope_prefix, path_include).await?
    };
    let mut seen: HashSet<String> = HashSet::new();
    nodes.retain(|n| seen.insert(n.id.clone()));

    if nodes.is_empty() {
        // The CLI binds a positional argument to `symbol`, so
        // `tokensave tool callers <node-id>` keeps working.
        if let Some(node) = cg.get_node(symbol).await? {
            return Ok(Target::NodeId(node.id));
        }
        let hits = cg.search(symbol, SUGGESTION_COUNT).await?;
        let hits = super::filter_by_scope(hits, scope_prefix, |r| &r.node.file_path);
        let suggestions =
            super::filter_by_path_lists(hits, path_include, &[], |r| &r.node.file_path)
                .into_iter()
                .map(|r| r.node)
                .take(SUGGESTION_COUNT)
                .collect();
        return Ok(Target::Symbol(SymbolMatches {
            symbol: symbol.to_string(),
            answered: Vec::new(),
            unanswered: Vec::new(),
            max_matches,
            suggestions,
        }));
    }

    if let Some(best) = nodes.iter().map(|n| ranking.rank(&n.kind)).min() {
        nodes.retain(|n| ranking.rank(&n.kind) == best);
    }

    // Overloads share a qualified name and form one group.
    let mut groups: Vec<MatchGroup> = Vec::new();
    let mut by_qname: HashMap<String, usize> = HashMap::new();
    for node in nodes {
        if let Some(&idx) = by_qname.get(&node.qualified_name) {
            groups[idx].nodes.push(node);
        } else {
            by_qname.insert(node.qualified_name.clone(), groups.len());
            groups.push(MatchGroup { nodes: vec![node] });
        }
    }
    for group in &mut groups {
        group
            .nodes
            .sort_by(|a, b| (&a.file_path, a.start_line).cmp(&(&b.file_path, b.start_line)));
    }

    // Order several groups as `tokensave_search` ranks them; nodes it does
    // not return go last, by file and line.
    if groups.len() > 1 {
        let ranks: HashMap<String, usize> = cg
            .search(symbol, SEARCH_RANK_WINDOW)
            .await?
            .into_iter()
            .enumerate()
            .map(|(i, r)| (r.node.id, i))
            .collect();
        groups.sort_by_cached_key(|g| {
            let rank = g
                .nodes
                .iter()
                .filter_map(|n| ranks.get(&n.id).copied())
                .min()
                .unwrap_or(usize::MAX);
            let head = g.head();
            (rank, head.file_path.clone(), head.start_line)
        });
    }
    let unanswered = groups.split_off(groups.len().min(max_matches));
    Ok(Target::Symbol(SymbolMatches {
        symbol: symbol.to_string(),
        answered: groups,
        unanswered,
        max_matches,
        suggestions: Vec::new(),
    }))
}

impl SymbolMatches {
    fn unanswered_hint(&self) -> String {
        format!(
            "{} more match(es) past max_matches={} are listed without results; \
             re-call with node_id set to one of them, or raise max_matches.",
            self.unanswered.len(),
            self.max_matches
        )
    }

    fn not_found_hint(&self) -> String {
        let mut hint = format!("No symbol named '{}' found.", self.symbol);
        if !self.suggestions.is_empty() {
            hint.push_str(
                " Closest search matches are listed without results; \
                 re-call with node_id set to one of them.",
            );
        }
        hint
    }

    /// The JSON envelope: one entry per answered match, its heading followed
    /// by the tool's own fields (`bodies`, in `answered` order), then the
    /// matches past `max_matches` without results.
    pub(super) fn to_json(&self, bodies: Vec<Map<String, Value>>) -> Value {
        let matches: Vec<Value> = self
            .answered
            .iter()
            .zip(bodies)
            .map(|(group, body)| {
                let mut m = group.header();
                m.extend(body);
                Value::Object(m)
            })
            .collect();
        let mut out = Map::new();
        out.insert("symbol".to_string(), json!(self.symbol));
        out.insert(
            "match_count".to_string(),
            json!(self.answered.len() + self.unanswered.len()),
        );
        out.insert("matches".to_string(), Value::Array(matches));
        if !self.unanswered.is_empty() {
            let unanswered: Vec<Value> = self
                .unanswered
                .iter()
                .map(|g| Value::Object(g.header()))
                .collect();
            out.insert("unanswered".to_string(), Value::Array(unanswered));
            out.insert("hint".to_string(), json!(self.unanswered_hint()));
        }
        if self.answered.is_empty() {
            if !self.suggestions.is_empty() {
                let suggestions: Vec<Value> = self.suggestions.iter().map(node_header).collect();
                out.insert("suggestions".to_string(), Value::Array(suggestions));
            }
            out.insert("hint".to_string(), json!(self.not_found_hint()));
        }
        Value::Object(out)
    }

    /// Text form for tools whose output is text: `## <heading>` and the
    /// tool's own output (`bodies`, in `answered` order) per match, then the
    /// matches past `max_matches` without results.
    pub(super) fn to_text(&self, bodies: Vec<String>) -> String {
        let mut out = String::new();
        if self.answered.is_empty() {
            let _ = writeln!(out, "{}", self.not_found_hint());
            for n in &self.suggestions {
                let _ = writeln!(out, "{}", node_line(n));
            }
            return out;
        }
        for (group, body) in self.answered.iter().zip(bodies) {
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = writeln!(out, "## {}", group.header_line());
            out.push_str(&body);
        }
        if !self.unanswered.is_empty() {
            let _ = writeln!(out, "\n{}", self.unanswered_hint());
            for group in &self.unanswered {
                let _ = writeln!(out, "{}", group.header_line());
            }
        }
        out
    }
}

/// Reads the per-match `limit`: `default` when absent, at least 1 and at
/// most `RESULT_LIMIT_MAX` otherwise.
pub(super) fn result_limit(args: &Value, default: Option<usize>) -> Option<usize> {
    args.get("limit")
        .and_then(Value::as_u64)
        .map_or(default, |v| {
            Some(
                usize::try_from(v)
                    .unwrap_or(RESULT_LIMIT_MAX)
                    .clamp(1, RESULT_LIMIT_MAX),
            )
        })
}

/// Caps `items` at `limit` and reports it the way literal search does
/// (#645): `count` shown, `total` found, `truncated` when they differ.
pub(super) fn capped_list(key: &str, mut items: Vec<Value>, limit: usize) -> Map<String, Value> {
    let total = items.len();
    items.truncate(limit);
    let mut m = Map::new();
    m.insert("count".to_string(), json!(items.len()));
    m.insert("total".to_string(), json!(total));
    m.insert("truncated".to_string(), json!(total > items.len()));
    m.insert(key.to_string(), Value::Array(items));
    m
}

/// Fits the JSON answer of a traversal tool into `limit` bytes.
///
/// `key` names the list of rows in each entry of `matches`, or at the top
/// level for an explicit `node_id`. Without indentation the answer may fit
/// and is complete. Otherwise every match keeps the same number of leading
/// rows, as many as fit. When not even one row per match fits, the
/// `unanswered` headings yield space to the matches and the other lists of a
/// match and its rows are capped too. Only then are whole matches left out:
/// a match without its rows would look like a symbol without results (#92).
pub(super) fn bounded_match_response(output: Value, key: &str, limit: usize) -> String {
    let formatted = serde_json::to_string_pretty(&output).unwrap_or_default();
    if formatted.len() <= limit {
        return formatted;
    }
    refit_match_response(output, key, limit)
}

/// [`bounded_match_response`] for an answer that is too large with indentation.
pub(super) fn refit_match_response(mut output: Value, key: &str, limit: usize) -> String {
    let compact = output.to_string();
    if compact.len() <= limit {
        return compact;
    }
    let (most_rows, longest_inner) = longest_lists(&output, key);
    let fitted = truncation::largest_fitting(most_rows, limit, |keep| {
        with_capped_rows(&output, key, keep, usize::MAX)
    });
    if let Some(fitted) = fitted {
        return fitted;
    }
    shorten_unanswered(&mut output, limit);
    let fitted = truncation::largest_fitting(most_rows.max(longest_inner), limit, |keep| {
        with_capped_rows(&output, key, keep, keep)
    });
    if let Some(fitted) = fitted {
        return fitted;
    }
    let smallest = with_capped_rows(&output, key, 1, 1);
    let match_count = output["matches"].as_array().map_or(0, Vec::len);
    let fitted = truncation::largest_fitting(match_count, limit, |keep| {
        with_leading_matches(&smallest, keep)
    });
    fitted.unwrap_or_else(|| {
        // Not even one row: a heading that says how many there are.
        let heading = with_leading_matches(&with_capped_rows(&output, key, 0, 1), 1);
        super::truncate_response_to(&heading.to_string(), limit)
    })
}

/// A copy of `output` with its first `keep` matches, the others counted.
fn with_leading_matches(output: &Value, keep: usize) -> Value {
    let mut shortened = output.clone();
    let Some(root) = shortened.as_object_mut() else {
        return shortened;
    };
    let Some(matches) = root.get_mut("matches").and_then(Value::as_array_mut) else {
        return shortened;
    };
    let omitted = matches.len().saturating_sub(keep);
    matches.truncate(keep);
    if omitted > 0 {
        truncation::add_count(root, "omitted", omitted);
        truncation::mark_truncated(root);
    }
    shortened
}

/// Length of the longest list of rows and of the longest other list of a match
/// or row.
fn longest_lists(output: &Value, key: &str) -> (usize, usize) {
    let groups = match output.get("matches").and_then(Value::as_array) {
        Some(groups) => groups.as_slice(),
        None => slice::from_ref(output),
    };
    let (mut most_rows, mut longest_inner) = (0, 0);
    for group in groups.iter().filter_map(Value::as_object) {
        for (name, list) in group {
            let Some(list) = list.as_array() else {
                continue;
            };
            if name != key {
                longest_inner = longest_inner.max(list.len());
                continue;
            }
            most_rows = most_rows.max(list.len());
            for row in list.iter().filter_map(Value::as_object) {
                let inner = row.values().filter_map(Value::as_array).map(Vec::len);
                longest_inner = longest_inner.max(inner.max().unwrap_or_default());
            }
        }
    }
    (most_rows, longest_inner)
}

/// A copy of `output` with at most `keep` rows per match and `keep_inner`
/// elements in each other list of a match or row, with the counts brought up
/// to date.
fn with_capped_rows(output: &Value, key: &str, keep: usize, keep_inner: usize) -> Value {
    let Some(root) = output.as_object() else {
        return output.clone();
    };
    let Some(groups) = root.get("matches").and_then(Value::as_array) else {
        // An explicit `node_id`: the answer itself holds the rows.
        let (mut capped, cut) = capped_group(root, key, keep, keep_inner);
        if cut {
            truncation::mark_truncated(&mut capped);
        }
        return Value::Object(capped);
    };
    let mut any_cut = false;
    let mut capped_groups = Vec::with_capacity(groups.len());
    for group in groups {
        let Some(group) = group.as_object() else {
            capped_groups.push(group.clone());
            continue;
        };
        let (capped, cut) = capped_group(group, key, keep, keep_inner);
        any_cut |= cut;
        capped_groups.push(Value::Object(capped));
    }
    let mut capped = Map::new();
    for (name, value) in root {
        let value = if name == "matches" {
            Value::Array(mem::take(&mut capped_groups))
        } else {
            value.clone()
        };
        capped.insert(name.clone(), value);
    }
    if any_cut {
        truncation::mark_truncated(&mut capped);
    }
    Value::Object(capped)
}

/// A copy of one match for [`with_capped_rows`], and whether it was cut.
/// Only the rows that stay are copied, since a match can have hundreds.
fn capped_group(
    group: &Map<String, Value>,
    key: &str,
    keep: usize,
    keep_inner: usize,
) -> (Map<String, Value>, bool) {
    let Some(all_rows) = group.get(key).and_then(Value::as_array) else {
        return (group.clone(), false);
    };
    let mut rows: Vec<Value> = all_rows.iter().take(keep).cloned().collect();
    let rows_cut = rows.len() < all_rows.len();
    let mut any_cut = rows_cut;
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        any_cut |= cap_lists(row, None, keep_inner);
    }
    let shown = rows.len();
    let references = references_of(&rows).count();
    let to_read_omitted =
        count_to_read(references_of(all_rows)) - count_to_read(references_of(&rows));

    let mut capped = Map::new();
    for (name, value) in group {
        let value = if name == key {
            Value::Array(mem::take(&mut rows))
        } else {
            value.clone()
        };
        capped.insert(name.clone(), value);
    }
    any_cut |= cap_lists(&mut capped, Some(key), keep_inner);
    if !any_cut {
        return (capped, false);
    }
    if rows_cut {
        capped.insert("count".to_string(), json!(shown));
    }
    capped.insert("truncated".to_string(), json!(true));
    if let Some(total) = group.get("reference_total").and_then(Value::as_u64) {
        let truncated = (references as u64) < total;
        capped.insert("reference_count".to_string(), json!(references));
        capped.insert("references_truncated".to_string(), json!(truncated));
    }
    truncation::add_count(&mut capped, TO_READ_OMITTED, to_read_omitted);
    (capped, true)
}

/// Every call site listed under `rows`.
fn references_of(rows: &[Value]) -> impl Iterator<Item = &Value> {
    rows.iter()
        .filter_map(|row| row.get(REFERENCES)?.as_array())
        .flatten()
}

fn must_be_read(reference: &Value) -> bool {
    reference.get("to_read").and_then(Value::as_bool) == Some(true)
}

fn count_to_read<'a>(references: impl Iterator<Item = &'a Value>) -> usize {
    references
        .filter(|reference| must_be_read(reference))
        .count()
}

/// Order in which capped call sites are kept: confirmed calls, then sites that
/// the agent has to read, then calls of other targets.
fn reference_rank(reference: &Value) -> u8 {
    if reference.get("status").and_then(Value::as_str) == Some("confirmed") {
        0
    } else if must_be_read(reference) {
        1
    } else {
        2
    }
}

/// Splits off the least important elements past `keep`. Both parts keep their
/// order.
fn split_by_rank(items: &mut Vec<Value>, keep: usize) -> Vec<Value> {
    let mut by_rank: Vec<usize> = (0..items.len()).collect();
    by_rank.sort_by_key(|&index| reference_rank(&items[index]));
    let dropped: HashSet<usize> = by_rank
        .split_off(keep.min(by_rank.len()))
        .into_iter()
        .collect();
    let (mut kept, mut rest) = (Vec::new(), Vec::new());
    for (index, item) in items.drain(..).enumerate() {
        if dropped.contains(&index) {
            rest.push(item);
        } else {
            kept.push(item);
        }
    }
    *items = kept;
    rest
}

/// Caps every list of `object` but `except` at `keep` elements. A list whose
/// tail takes less space than the markers for it stays whole. Returns whether
/// one was cut.
fn cap_lists(object: &mut Map<String, Value>, except: Option<&str>, keep: usize) -> bool {
    /// Bytes of one marker besides the name of the list.
    const MARKER_LEN: usize = 40;

    let mut omitted = Vec::new();
    for (key, value) in object.iter_mut() {
        if except == Some(key.as_str()) {
            continue;
        }
        let Some(items) = value.as_array_mut().filter(|items| items.len() > keep) else {
            continue;
        };
        let mut kept = items.clone();
        let dropped = if key == REFERENCES {
            split_by_rank(&mut kept, keep)
        } else {
            kept.split_off(keep)
        };
        let to_read = count_to_read(dropped.iter());
        let markers = if to_read > 0 { 2 } else { 1 };
        let saved: usize = dropped.iter().map(truncation::serialized_len).sum();
        if saved > markers * (key.len() + MARKER_LEN) {
            omitted.push((key.clone(), dropped.len(), to_read));
            *items = kept;
        }
    }
    for (key, count, to_read) in &omitted {
        truncation::mark_omitted(object, key, *count);
        truncation::add_count(object, TO_READ_OMITTED, *to_read);
    }
    !omitted.is_empty()
}

/// Limits the headings of unanswered matches to the space that the answered
/// ones leave, but at least to their share of `limit`.
fn shorten_unanswered(output: &mut Value, limit: usize) {
    let total_len = truncation::serialized_len(output);
    let Some(root) = output.as_object_mut() else {
        return;
    };
    let Some(Value::Array(mut headings)) = root.get("unanswered").cloned() else {
        return;
    };
    let headings_len = truncation::serialized_len(&json!(headings));
    let count = headings.len();
    let budget_beside =
        |others_len| (limit / UNANSWERED_SHARE).max(limit.saturating_sub(others_len));
    if headings_len <= budget_beside(total_len - headings_len) {
        return;
    }
    // Measure the rest with its markers, so they do not displace rows later.
    truncation::mark_truncated(root);
    root.insert("unanswered".to_string(), json!([]));
    let mut marked = root.clone();
    truncation::mark_omitted(&mut marked, "unanswered", count);
    let others_len = truncation::serialized_len(&Value::Object(marked));
    headings.truncate(truncation::leading_that_fit(
        &headings,
        budget_beside(others_len),
    ));
    truncation::mark_omitted(root, "unanswered", count - headings.len());
    root.insert("unanswered".to_string(), Value::Array(headings));
}

#[cfg(test)]
mod tests {
    use super::{bounded_match_response, capped_list, RESULT_LIMIT_DEFAULT};
    use serde_json::{json, Value};

    #[test]
    fn response_budget_keeps_the_symbol_group_and_some_rows() {
        for key in ["callers", "nodes"] {
            let items: Vec<_> = (0..70)
                .map(|index| json!({"node_id": index, "file": "directory/long source name.rs"}))
                .collect();
            let group = capped_list(key, items.clone(), RESULT_LIMIT_DEFAULT);
            let output = json!({"symbol": "target", "match_count": 1, "matches": [group]});
            let limit = 1024;
            let rendered = bounded_match_response(output, key, limit);
            assert!(rendered.len() <= limit);
            let parsed: Value = serde_json::from_str(&rendered)
                .unwrap_or_else(|error| panic!("invalid response: {error}"));
            let group = &parsed["matches"][0];
            let rows = group[key].as_array().map_or(&[][..], Vec::as_slice);
            assert!(!rows.is_empty());
            assert!(rows.len() < RESULT_LIMIT_DEFAULT);
            assert_eq!(rows, &items[..rows.len()]);
            assert_eq!(group["count"], json!(rows.len()));
            assert_eq!(group["total"], json!(items.len()));
            assert_eq!(group["truncated"], true);
        }
    }

    /// Matches shaped like those of `tokensave_callers`, with every caller
    /// listing `references` call sites.
    fn callers_output(matches: usize, callers: usize, references: usize) -> Value {
        let group = |index: usize| {
            let items = (0..callers)
                .map(|row| {
                    let sites: Vec<_> = (0..references)
                        .map(|line| json!({"line": line, "status": "unresolved", "to_read": true}))
                        .collect();
                    json!({"node_id": format!("function:{row}"), "references": sites})
                })
                .collect();
            let mut group = capped_list("callers", items, callers);
            group.insert("node_id".to_string(), json!(format!("method:{index}")));
            group.insert("reference_count".to_string(), json!(callers * references));
            group.insert("reference_total".to_string(), json!(callers * references));
            group.insert("references_truncated".to_string(), json!(false));
            Value::Object(group)
        };
        let groups: Vec<_> = (0..matches).map(group).collect();
        json!({"symbol": "new", "match_count": matches, "matches": groups})
    }

    fn bounded(output: &Value, limit: usize) -> Value {
        let rendered = bounded_match_response(output.clone(), "callers", limit);
        assert!(rendered.len() <= limit, "{} > {limit}", rendered.len());
        let parsed: Value = serde_json::from_str(&rendered)
            .unwrap_or_else(|error| panic!("invalid response: {error}"));
        assert_eq!(parsed["truncated"], true);
        assert!(parsed["truncation_hint"].is_string());
        parsed
    }

    fn rows<'a>(value: &'a Value, key: &str) -> &'a [Value] {
        value[key].as_array().map_or(&[][..], Vec::as_slice)
    }

    fn count(value: &Value, key: &str) -> usize {
        value.get(key).map_or(0, |count| {
            let count = count
                .as_u64()
                .unwrap_or_else(|| panic!("{key} is not a count: {value}"));
            count as usize
        })
    }

    /// The number of callers and of their references that `group` shows, after
    /// a check of every count in it against the uncut `original`.
    fn shown(group: &Value, original: &Value) -> (usize, usize) {
        let to_read = |row: &Value| {
            let references = rows(row, "references").iter();
            references.filter(|site| site["to_read"] == true).count()
        };
        let callers = rows(group, "callers");
        let all = rows(original, "callers");
        let mut references = 0;
        let mut to_read_shown = 0;
        for (row, before) in callers.iter().zip(all) {
            assert_eq!(row["node_id"], before["node_id"]);
            let kept = rows(row, "references").len();
            let lost = rows(before, "references").len() - kept;
            assert_eq!(count(row, "references_omitted"), lost);
            assert_eq!(
                count(row, "to_read_omitted"),
                to_read(before) - to_read(row)
            );
            references += kept;
            to_read_shown += to_read(row);
        }
        let to_read_total: usize = all.iter().map(to_read).sum();
        assert_eq!(
            count(group, "to_read_omitted"),
            to_read_total - to_read_shown
        );
        assert_eq!(count(group, "count"), callers.len());
        assert_eq!(group["total"], original["total"]);
        let reference_total = count(original, "reference_total");
        assert_eq!(count(group, "reference_count"), references);
        assert_eq!(group["references_truncated"], references < reference_total);
        let overloads_lost = rows(original, "overloads").len() - rows(group, "overloads").len();
        assert_eq!(count(group, "overloads_omitted"), overloads_lost);
        let cut = callers.len() < all.len() || references < reference_total || overloads_lost > 0;
        assert_eq!(group["truncated"], cut);
        (callers.len(), references)
    }

    /// Checks every level of `cut` against the uncut `output`.
    fn check_answer(cut: &Value, output: &Value) {
        let groups = rows(cut, "matches");
        for (group, original) in groups.iter().zip(rows(output, "matches")) {
            assert_ne!(
                shown(group, original).0,
                0,
                "a match without its callers: {group}"
            );
        }
        assert_ne!(groups.len(), 0);
        assert_eq!(
            count(cut, "omitted"),
            rows(output, "matches").len() - groups.len()
        );
        assert_eq!(
            count(cut, "unanswered_omitted"),
            rows(output, "unanswered").len() - rows(cut, "unanswered").len()
        );
        assert_eq!(cut["match_count"], output["match_count"]);
    }

    #[test]
    fn every_count_agrees_with_the_answer_at_many_limits() {
        for (matches, callers, references) in [(10, 3, 30), (6, 5, 3), (3, 12, 1), (4, 1, 40)] {
            let mut output = callers_output(matches, callers, references);
            output["matches"][0]["overloads"] = json!((0..30).collect::<Vec<_>>());
            let headings: Vec<_> = (0..12)
                .map(|index| json!({"node_id": format!("method:unanswered-{index}")}))
                .collect();
            output["unanswered"] = json!(headings);
            let compact = output.to_string();
            let step = 1 + compact.len() / 100;
            for limit in (1_300..compact.len()).step_by(step) {
                check_answer(&bounded(&output, limit), &output);
            }
        }
    }

    /// Leaving out one row would make room for the hint and nothing else.
    #[test]
    fn answer_that_fits_without_indentation_is_complete() {
        let output = callers_output(1, 40, 1);
        let compact = output.to_string();
        for limit in [compact.len(), compact.len() + 1, compact.len() + 100] {
            let rendered = bounded_match_response(output.clone(), "callers", limit);
            assert_eq!(rendered, compact);
        }
        check_answer(&bounded(&output, compact.len() - 1), &output);
    }

    #[test]
    fn capped_references_keep_the_important_ones() {
        let site = |line: usize| match line {
            90 => json!({"line": line, "status": "confirmed"}),
            60..80 => json!({"line": line, "status": "unresolved", "to_read": true}),
            _ => json!({"line": line, "status": "other"}),
        };
        let mut output = callers_output(1, 1, 100);
        let sites: Vec<_> = (0..100).map(site).collect();
        output["matches"][0]["callers"][0]["references"] = json!(sites);
        for limit in (1_000..3_500).step_by(50) {
            let parsed = bounded(&output, limit);
            check_answer(&parsed, &output);
            let row = &parsed["matches"][0]["callers"][0];
            let kept = rows(row, "references");
            assert!(kept.iter().any(|site| site["status"] == "confirmed"));
            let others = kept.iter().filter(|site| site["status"] == "other").count();
            assert!(others == 0 || row.get("to_read_omitted").is_none());
            assert!(kept.is_sorted_by_key(|site| site["line"].as_u64()));
        }
    }

    /// #92: one caller per match is still too much.
    #[test]
    fn oversized_rows_leave_every_match_with_a_caller() {
        let output = callers_output(20, 5, 100);
        let parsed = bounded(&output, 15_000);
        let groups = parsed["matches"].as_array().map_or(&[][..], Vec::as_slice);
        assert_eq!(groups.len(), 20);
        for (group, original) in groups.iter().zip(rows(&output, "matches")) {
            let (callers, references) = shown(group, original);
            assert!(callers > 0 && references > 0);
            assert_eq!(group["references_truncated"], true);
            let row = &group["callers"][0];
            let kept = row["references"].as_array().map_or(0, Vec::len);
            assert_eq!(row["references_omitted"], json!(100 - kept));
        }
        assert!(parsed.get("omitted").is_none());
    }

    #[test]
    fn matches_that_cannot_keep_one_caller_are_counted() {
        let output = callers_output(20, 5, 100);
        let parsed = bounded(&output, 3_000);
        let groups = parsed["matches"].as_array().map_or(&[][..], Vec::as_slice);
        assert!(groups.len() > 3 && groups.len() < 20);
        check_answer(&parsed, &output);
    }

    /// Headings of unanswered matches yield space to the answered match.
    #[test]
    fn unanswered_headings_do_not_displace_the_callers() {
        let mut output = callers_output(1, 40, 1);
        let headings: Vec<_> = (0..500)
            .map(|index| json!({"node_id": format!("method:unanswered-{index}")}))
            .collect();
        output["unanswered"] = json!(headings);
        let parsed = bounded(&output, 8_000);
        assert_eq!(shown(&parsed["matches"][0], &output["matches"][0]).0, 40);
        let kept = parsed["unanswered"].as_array().map_or(0, Vec::len);
        assert!(kept > 0);
        assert_eq!(parsed["unanswered_omitted"], json!(500 - kept));
    }

    #[test]
    fn answer_for_one_node_keeps_its_counts_correct() {
        let output = callers_output(1, 50, 10)["matches"][0].clone();
        let parsed = bounded(&output, 5_000);
        let (callers, references) = shown(&parsed, &output);
        assert!(callers > 0 && callers < 50);
        assert_eq!(references, callers * 10);
    }

    #[test]
    fn answer_at_the_exact_limit_is_unchanged() {
        let output = callers_output(3, 5, 5);
        let formatted = serde_json::to_string_pretty(&output).unwrap_or_default();
        let limit = formatted.len();
        assert_eq!(bounded_match_response(output, "callers", limit), formatted);
    }
}
