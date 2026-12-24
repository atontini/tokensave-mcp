//! Cuts a JSON answer that is over the response limit down to size.
//!
//! The cut is structural, so the result is always valid JSON (#673), and it
//! works at any depth, so one oversized element does not empty the list that
//! holds it (#92).

use serde_json::{json, Map, Value};

/// Tells the agent how to get what a cut answer leaves out.
const TRUNCATION_HINT: &str = "Cut to fit the response size. omitted and *_omitted count what \
    this cut dropped, total is the full count. To see more, ask for less at once: one node_id, \
    a path, or a smaller depth, limit or max_matches.";

/// Strings up to this many bytes, such as names, paths and node ids, are kept
/// whole. Only the ones outside every list are cut, and only as a last resort.
const SHORT_STRING_BYTES: usize = 512;

/// Suffix of the field that counts the elements dropped from a nested list.
const OMITTED_SUFFIX: &str = "_omitted";

/// Suffix of the field that counts the elements dropped from the first inner
/// list of a list of lists.
const FIRST_OMITTED_SUFFIX: &str = "_first_omitted";

/// Suffix of the field that counts the bytes dropped from a nested string.
const OMITTED_CHARS_SUFFIX: &str = "_omitted_chars";

/// Serialized size of an empty list, object or string.
const EMPTY_LEN: usize = 2;

/// Cuts an oversized JSON document down to `limit` bytes while keeping it
/// valid JSON. Returns `None` when `s` is not a JSON object or array, so the
/// caller falls back to plain text truncation.
///
/// Whitespace goes first: a document that fits without it is complete. Then
/// the fields of an object share the space. Small ones stay whole and the
/// largest lists and strings are cut. A list keeps its leading elements, and
/// an object that does not fit after them is cut the same way when each of
/// its lists can keep an element. A string is cut at its last line break (or
/// whitespace) that fits. A list keeps at least a part of its first element
/// as long as there is room for one in every list.
///
/// A list inside a list has no place to say that it was cut, so it stays
/// whole or goes (a dependency cycle, for example). Only the first one is cut
/// when it is too large by itself, which `"<field>_first_omitted": N` reports
/// next to the outer list.
///
/// The top level of a cut document has `"truncated": true`, a hint, and
/// `"omitted": N` (list elements dropped) and/or `"omitted_chars": N` (string
/// bytes dropped) for the lists and strings outside every list. An object
/// inside a list counts its own losses, as `"<field>_omitted": N`. A count
/// that is already there, from an earlier cut, is added to.
///
/// A bare top-level array that has to be cut is wrapped as
/// `{"results": [...], "truncated": true, "omitted": N}`, the same `results`
/// key the empty-result sibling note uses, so a consumer checks for an object
/// to detect a cut.
///
/// When the document cannot be cut enough (for example an object with
/// thousands of scalar keys), a small JSON object describing the problem is
/// returned instead.
pub(super) fn truncate_json_to(s: &str, limit: usize) -> Option<String> {
    let trimmed = s.trim_start();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let parsed: Value = serde_json::from_str(s).ok()?;
    let compact = parsed.to_string();
    if compact.len() <= limit {
        return Some(compact);
    }
    let root = match parsed {
        Value::Array(items) => Map::from_iter([("results".to_string(), Value::Array(items))]),
        Value::Object(fields) => fields,
        _ => return None,
    };
    for cut_short_strings in [false, true] {
        let cutter = Cutter { cut_short_strings };
        if let Some(cut) = cutter.cut_root(&root, limit) {
            return Some(cut);
        }
    }
    let note = json!({
        "truncated": true,
        "error": "JSON result exceeds the response limit even with every list and string emptied; narrow the request",
        "limit_chars": limit,
    });
    Some(note.to_string())
}

/// Marks the top level of an answer that lost something.
pub(super) fn mark_truncated(root: &mut Map<String, Value>) {
    // An object there already says what was cut, as `serialize_bounded_json`
    // writes it.
    if !root.get("truncated").is_some_and(Value::is_object) {
        root.insert("truncated".to_string(), json!(true));
    }
    root.insert("truncation_hint".to_string(), json!(TRUNCATION_HINT));
}

/// Counts on `object` the elements dropped from its list `key`.
pub(super) fn mark_omitted(object: &mut Map<String, Value>, key: &str, omitted: usize) {
    add_count(object, &format!("{key}{OMITTED_SUFFIX}"), omitted);
}

/// Adds `count` to the marker `name` of `object`.
pub(super) fn add_count(object: &mut Map<String, Value>, name: &str, count: usize) {
    if count > 0 {
        let name = free_marker_name(object, name);
        let before = object.get(&name).and_then(Value::as_u64).unwrap_or(0);
        object.insert(name, json!(before.saturating_add(count as u64)));
    }
}

/// `name`, with underscores in front while a field of the answer itself, which
/// is not a count, has that name.
fn free_marker_name(object: &Map<String, Value>, name: &str) -> String {
    let mut name = name.to_string();
    while object.get(&name).is_some_and(|value| !value.is_u64()) {
        name.insert(0, '_');
    }
    name
}

/// The compact rendering of `candidate(keep)` for the largest `keep` in
/// `1..=most` that takes at most `limit` bytes.
pub(super) fn largest_fitting(
    most: usize,
    limit: usize,
    candidate: impl Fn(usize) -> Value,
) -> Option<String> {
    let (mut low, mut high) = (1, most);
    let mut best = None;
    while low <= high {
        let keep = low + (high - low) / 2;
        let rendered = candidate(keep).to_string();
        if rendered.len() <= limit {
            best = Some(rendered);
            low = keep + 1;
        } else {
            high = keep - 1;
        }
    }
    best
}

/// How many leading elements of `items` fit in `budget` bytes as a list.
pub(super) fn leading_that_fit(items: &[Value], budget: usize) -> usize {
    let mut used = EMPTY_LEN;
    for (index, item) in items.iter().enumerate() {
        used += serialized_len(item) + 1;
        // The last element has no comma.
        if used - 1 > budget {
            return index;
        }
    }
    items.len()
}

/// Size of `value` as compact JSON.
pub(super) fn serialized_len(value: &Value) -> usize {
    value.to_string().len()
}

/// What a cut dropped from one field.
#[derive(Clone, Copy, Default)]
struct Omitted {
    items: usize,
    /// Elements of the first inner list of a list of lists.
    first_items: usize,
    chars: usize,
}

struct Cutter {
    /// Also cut strings of at most [`SHORT_STRING_BYTES`] outside every list.
    cut_short_strings: bool,
}

impl Cutter {
    fn cut_root(&self, root: &Map<String, Value>, limit: usize) -> Option<String> {
        // Longest form of the markers, so the counts cannot push the answer
        // over the limit.
        let mut markers = Map::new();
        mark_truncated(&mut markers);
        markers.insert("omitted".to_string(), json!(usize::MAX));
        markers.insert("omitted_chars".to_string(), json!(usize::MAX));
        let budget = limit.checked_sub(serialized_len(&Value::Object(markers)))?;

        let (mut cut, omitted) = self.cut_object(root, budget, false, true)?;
        mark_truncated(&mut cut);
        add_count(&mut cut, "omitted", omitted.items);
        add_count(&mut cut, "omitted_chars", omitted.chars);
        let rendered = Value::Object(cut).to_string();
        (rendered.len() <= limit).then_some(rendered)
    }

    /// Cuts the fields of `object` so that it takes at most `budget` bytes.
    /// `None` when even its smallest form is larger.
    ///
    /// `in_list` is true for an object inside a list, which counts its losses
    /// itself. Otherwise they are returned for the top level. `may_empty`
    /// allows lists that keep nothing when there is no room for an element
    /// in each.
    fn cut_object(
        &self,
        object: &Map<String, Value>,
        budget: usize,
        in_list: bool,
        may_empty: bool,
    ) -> Option<(Map<String, Value>, Omitted)> {
        let keep_first_options = if may_empty {
            &[true, false][..]
        } else {
            &[true]
        };
        let (minimums, mut spare) = keep_first_options.iter().find_map(|&keep_first| {
            let minimums = self.minimum_field_lens(object, in_list, keep_first);
            let needed = object_len(object, &minimums);
            Some((minimums, budget.checked_sub(needed)?))
        })?;

        let full: Vec<usize> = object.values().map(serialized_len).collect();
        let mut order: Vec<usize> = (0..full.len())
            .filter(|&index| minimums[index] < full[index])
            .collect();
        // The fields that need least go first and leave their unused share to
        // the rest. Among equals the later field is cut first.
        order.sort_by_key(|&index| (full[index] - minimums[index], usize::MAX - index));

        let fields: Vec<(&String, &Value)> = object.iter().collect();
        let mut cut_fields: Vec<Option<(Value, Omitted)>> = vec![None; full.len()];
        for (position, &index) in order.iter().enumerate() {
            let share = minimums[index] + spare / (order.len() - position);
            if full[index] <= share {
                spare -= full[index] - minimums[index];
                continue;
            }
            let (key, value) = fields[index];
            let marker = marker_len(object, key, value, in_list);
            let (cut, omitted) = self.cut_value(value, share.saturating_sub(marker), in_list)?;
            spare = (spare + minimums[index]).saturating_sub(serialized_len(&cut) + marker);
            cut_fields[index] = Some((cut, omitted));
        }

        let mut out = object.clone();
        let mut unmarked = Omitted::default();
        let mut any_cut = false;
        for ((key, value), cut) in fields.into_iter().zip(cut_fields) {
            let Some((cut, omitted)) = cut else {
                continue;
            };
            any_cut = true;
            // `{count, total, <list>}`: `count` is what is shown.
            if let (Value::Array(before), Value::Array(after)) = (value, &cut) {
                if object.contains_key("total") && is_counted_list(object, before.len()) {
                    out.insert("count".to_string(), json!(after.len()));
                }
            }
            out.insert(key.clone(), cut);
            add_count(
                &mut out,
                &format!("{key}{FIRST_OMITTED_SUFFIX}"),
                omitted.first_items,
            );
            // A list that already has a count at the top level keeps its own.
            let marker = format!("{key}{OMITTED_SUFFIX}");
            if in_list || object.get(&marker).is_some_and(Value::is_u64) {
                add_count(&mut out, &marker, omitted.items);
            } else {
                unmarked.items += omitted.items;
            }
            if in_list {
                add_count(
                    &mut out,
                    &format!("{key}{OMITTED_CHARS_SUFFIX}"),
                    omitted.chars,
                );
            } else {
                unmarked.chars += omitted.chars;
            }
        }
        if any_cut && object.get("truncated").is_some_and(Value::is_boolean) {
            out.insert("truncated".to_string(), json!(true));
        }
        Some((out, unmarked))
    }

    /// Cuts one value to at most `budget` bytes, which is at least its
    /// smallest form.
    fn cut_value(&self, value: &Value, budget: usize, in_list: bool) -> Option<(Value, Omitted)> {
        match value {
            Value::Array(items) => {
                let (kept, omitted) = self.cut_list(items, budget, in_list);
                Some((Value::Array(kept), omitted))
            }
            Value::Object(fields) => {
                let (kept, omitted) = self.cut_object(fields, budget, in_list, true)?;
                Some((Value::Object(kept), omitted))
            }
            Value::String(text) => {
                let cut = string_cut(text, escaped_prefix(text, budget.saturating_sub(EMPTY_LEN)));
                let omitted = Omitted {
                    chars: text.len() - cut,
                    ..Omitted::default()
                };
                Some((json!(text[..cut]), omitted))
            }
            _ => None,
        }
    }

    /// Keeps the leading elements that fit, the last of them possibly cut
    /// when it can show that or when it is the only one.
    fn cut_list(&self, items: &[Value], budget: usize, in_list: bool) -> (Vec<Value>, Omitted) {
        let mut kept = Vec::new();
        let mut omitted = Omitted::default();
        let mut used = EMPTY_LEN;
        for item in items {
            let comma = usize::from(!kept.is_empty());
            let full = serialized_len(item);
            if used + comma + full <= budget {
                used += comma + full;
                kept.push(item.clone());
                continue;
            }
            let room = budget.saturating_sub(used + comma);
            if let Some((cut, lost)) = self.cut_element(item, room, in_list, kept.is_empty()) {
                omitted = lost;
                kept.push(cut);
            }
            break;
        }
        omitted.items += items.len() - kept.len();
        (kept, omitted)
    }

    /// Cuts a list element, or returns `None` when it has to go: nothing of
    /// it would stay, or it is not the first and would look complete.
    fn cut_element(
        &self,
        item: &Value,
        room: usize,
        in_list: bool,
        is_first: bool,
    ) -> Option<(Value, Omitted)> {
        match item {
            Value::Object(fields) => {
                let (cut, omitted) = self.cut_object(fields, room, true, is_first)?;
                Some((Value::Object(cut), omitted))
            }
            Value::Array(items) if is_first => {
                let keep = leading_that_fit(items, room);
                let omitted = Omitted {
                    first_items: items.len() - keep,
                    ..Omitted::default()
                };
                (keep > 0).then(|| (json!(items[..keep]), omitted))
            }
            // The bytes dropped from a string can only be counted at the top.
            Value::String(text) if is_first && !in_list && text.len() > SHORT_STRING_BYTES => self
                .cut_value(item, room, in_list)
                .filter(|(cut, _)| cut.as_str().is_some_and(|text| !text.is_empty())),
            _ => None,
        }
    }

    /// Smallest size of every field of `object`, in field order, including
    /// the marker for what the field loses.
    fn minimum_field_lens(
        &self,
        object: &Map<String, Value>,
        in_list: bool,
        keep_first: bool,
    ) -> Vec<usize> {
        let mut lens = Vec::with_capacity(object.len());
        for (key, value) in object {
            let marker = marker_len(object, key, value, in_list);
            let full = serialized_len(value);
            lens.push(full.min(self.minimum_len(value, full, in_list, keep_first) + marker));
        }
        lens
    }

    /// Smallest size that `value`, which takes `full` bytes, can be cut to.
    fn minimum_len(&self, value: &Value, full: usize, in_list: bool, keep_first: bool) -> usize {
        match value {
            Value::Array(items) => {
                let first = items.first().filter(|_| keep_first);
                first.map_or(EMPTY_LEN, |item| {
                    let item_len = match item {
                        // An inner list keeps whole elements only.
                        Value::Array(inner) => inner
                            .first()
                            .map_or(EMPTY_LEN, |first| EMPTY_LEN + serialized_len(first)),
                        _ => {
                            let in_list = in_list || item.is_object();
                            self.minimum_len(item, serialized_len(item), in_list, keep_first)
                        }
                    };
                    EMPTY_LEN + item_len
                })
            }
            Value::Object(fields) => object_len(
                fields,
                &self.minimum_field_lens(fields, in_list, keep_first),
            ),
            Value::String(text)
                if text.len() > SHORT_STRING_BYTES || (self.cut_short_strings && !in_list) =>
            {
                EMPTY_LEN.min(full)
            }
            _ => full,
        }
    }
}

/// Size of an object whose field values take `value_lens` bytes.
fn object_len(object: &Map<String, Value>, value_lens: &[usize]) -> usize {
    let mut len = EMPTY_LEN + object.len().saturating_sub(1);
    for (key, value_len) in object.keys().zip(value_lens) {
        len += escaped_len(key) + EMPTY_LEN + 1 + value_len;
    }
    len
}

/// Whether `count` of `object` describes its only list of `len` elements.
fn is_counted_list(object: &Map<String, Value>, len: usize) -> bool {
    let same_len = object
        .values()
        .filter_map(Value::as_array)
        .filter(|list| list.len() == len);
    object.get("count") == Some(&json!(len)) && same_len.count() == 1
}

/// Most bytes that the markers of a cut field can take, with their commas.
fn marker_len(object: &Map<String, Value>, key: &str, value: &Value, in_list: bool) -> usize {
    // No count is larger than the size of the field.
    let digits = serialized_len(value).to_string().len();
    let len = |suffix: &str| {
        let name = free_marker_name(object, &format!("{key}{suffix}"));
        let quotes_colon_comma = 4;
        // An existing count can grow by one digit more than the new one.
        escaped_len(&name) + quotes_colon_comma + digits + 1
    };
    match value {
        Value::Array(items) => {
            let own = if in_list { len(OMITTED_SUFFIX) } else { 0 };
            let first_is_list = items.first().is_some_and(Value::is_array);
            own + if first_is_list {
                len(FIRST_OMITTED_SUFFIX)
            } else {
                0
            }
        }
        Value::String(_) if in_list => len(OMITTED_CHARS_SUFFIX),
        _ => 0,
    }
}

/// Bytes that `c` takes in a JSON string.
fn escaped_char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        // `\u00XX`
        '\0'..='\u{1f}' => 6,
        _ => c.len_utf8(),
    }
}

fn escaped_len(text: &str) -> usize {
    text.chars().map(escaped_char_len).sum()
}

/// Byte length of the longest prefix of `text` that takes at most `budget`
/// bytes in a JSON string.
fn escaped_prefix(text: &str, budget: usize) -> usize {
    let mut used = 0;
    for (index, c) in text.char_indices() {
        used += escaped_char_len(c);
        if used > budget {
            return index;
        }
    }
    text.len()
}

/// Byte offset at which to cut `text` so at most `max` bytes remain, preferring
/// the end of a line, then whitespace, then `max` itself, a character boundary.
fn string_cut(text: &str, max: usize) -> usize {
    if max >= text.len() {
        return text.len();
    }
    let head = &text[..max];
    if let Some(i) = head.rfind('\n') {
        return i + 1;
    }
    head.rfind(char::is_whitespace).unwrap_or(max)
}
