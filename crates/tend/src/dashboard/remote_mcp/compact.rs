//! What a tool answers with: the route's JSON cut to what a cloud agent
//! reads in one turn.
//!
//! The routes serve the phone app and the dashboard, which want every
//! field; a cloud agent's context does not. Each list tool answers with
//! one short object per item, in pages (`cursor`, `limit`), and every
//! result stays under [`MAX_RESULT_BYTES`]: a page that would not fit is
//! shortened and says so (`truncated: true` with a `next_cursor`), and a
//! single result that would not fit has its longest texts shortened and
//! says so too. Nothing is cut without `truncated: true`.
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// The most one tool result's content may take, serialized.
pub(super) const MAX_RESULT_BYTES: usize = 24 * 1024;
/// The longest one-line title, in characters.
const TITLE_CHARS: usize = 120;
/// The default and largest page.
pub(super) const DEFAULT_LIMIT: usize = 25;
pub(super) const MAX_LIMIT: usize = 100;
/// The prefix that marks a cursor as ours.
const CURSOR_PREFIX: &str = "o";

/// A page request: where to start and how many.
#[derive(Clone, Copy, Debug)]
pub(super) struct Page {
    pub offset: usize,
    pub limit: usize,
}

impl Page {
    /// The `cursor` and `limit` arguments, or what is wrong with them.
    pub(super) fn from_args(args: &Value) -> Result<Self, String> {
        let limit = match args.get("limit") {
            None | Some(Value::Null) => DEFAULT_LIMIT,
            Some(value) => match value.as_u64() {
                Some(n) if n >= 1 => usize::try_from(n).unwrap_or(MAX_LIMIT).min(MAX_LIMIT),
                _ => return Err(format!("limit must be an integer from 1 to {MAX_LIMIT}")),
            },
        };
        let offset = match args.get("cursor") {
            None | Some(Value::Null) => 0,
            Some(Value::String(cursor)) => parse_cursor(cursor)
                .ok_or_else(|| "cursor is not one this server gave".to_owned())?,
            Some(_) => return Err("cursor must be a string".to_owned()),
        };
        Ok(Self { offset, limit })
    }
}

fn cursor(offset: usize) -> String {
    format!("{CURSOR_PREFIX}{offset}")
}

fn parse_cursor(text: &str) -> Option<usize> {
    let digits = text.strip_prefix(CURSOR_PREFIX)?;
    if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// A tool result as MCP sends it: the content as JSON text and again as
/// structured content.
pub(super) fn envelope(content: &Value, error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": content.to_string() }],
        "structuredContent": content,
        "isError": error,
    })
}

/// What `content` takes on the wire, as [`envelope`] sends it (both copies,
/// the text one escaped).
fn size(content: &Value) -> usize {
    serde_json::to_string(&envelope(content, false)).map_or(usize::MAX, |text| text.len())
}

/// One page of `items`, laid out by `build` (which gets the page's items
/// and returns the whole result), shortened until it fits. The result
/// gets `total`, `truncated` and, when more remain, `next_cursor`.
pub(super) fn paged(items: &[Value], page: Page, build: impl Fn(&[Value]) -> Value) -> Value {
    let start = page.offset.min(items.len());
    let mut end = start.saturating_add(page.limit).min(items.len());
    let finish = |end: usize| {
        let mut out = build(&items[start..end]);
        let more = end < items.len();
        out["total"] = json!(items.len());
        out["truncated"] = json!(more);
        if more {
            out["next_cursor"] = json!(cursor(end));
        }
        out
    };
    let mut out = finish(end);
    // Each step drops at least one item; a page of one that still does
    // not fit is fitted below rather than emptied.
    while end > start + 1 && size(&out) > MAX_RESULT_BYTES {
        let over = size(&out) - MAX_RESULT_BYTES;
        let shown = end - start;
        let per_item = (size(&out) / shown).max(1);
        let drop = over.div_ceil(per_item).clamp(1, shown - 1);
        end -= drop;
        out = finish(end);
    }
    fit(out)
}

/// Fields that route the next call (ids, hosts, keys, cursors, groups):
/// never shortened, so what a cut result names can still be called.
const ROUTING_KEYS: &[&str] = &[
    "id",
    "request_id",
    "session_id",
    "agent_session_id",
    "host",
    "alias",
    "review_key",
    "idempotency_key",
    "submission",
    "next_cursor",
    "group",
    "kind",
    "status",
    "state",
    "lane",
    "authority",
    "later_revision",
    "project_id",
];

/// The most steps [`fit`] takes before it falls back.
const FIT_STEPS: usize = 256;

/// `value` as is when it fits; otherwise its longest texts are shortened
/// (each keeps its start, or its end for `capture`, the recent output),
/// then its longest lists, and it says `truncated: true`. Routing fields
/// ([`ROUTING_KEYS`]) are never shortened. A result that still does not
/// fit is replaced by a bounded stub that keeps its top-level routing
/// fields and says so.
pub(super) fn fit(mut value: Value) -> Value {
    let mut texts = false;
    let mut lists = false;
    // Room for the `truncated` marks added below, sent twice.
    let budget = MAX_RESULT_BYTES - 256;
    if size(&value) <= MAX_RESULT_BYTES {
        return value;
    }
    for _ in 0..FIT_STEPS {
        let total = size(&value);
        if total <= budget {
            break;
        }
        let over = total - budget;
        if let Some((len, path)) = longest(&value, &mut Vec::new()).filter(|(len, _)| *len >= 64) {
            // The text is sent twice, so each byte cut saves at least two.
            let keep = len.saturating_sub(over / 2 + 64).min(len - 32);
            if let Some(Value::String(text)) = at(&mut value, &path) {
                let tail = path.last().is_some_and(|key| key == "capture");
                *text = shorten(text, keep, tail);
                texts = true;
                continue;
            }
        }
        if let Some(path) = biggest_list(&value, &mut Vec::new()).map(|(_, path)| path) {
            if let Some(Value::Array(items)) = at(&mut value, &path) {
                items.truncate(items.len() / 2);
                lists = true;
                continue;
            }
        }
        break;
    }
    if texts || lists {
        if let Value::Object(fields) = &mut value {
            fields.insert("truncated".into(), json!(true));
            let note = match (texts, lists) {
                (true, true) => "long texts and lists were shortened to fit",
                (true, false) => "long texts were shortened to fit",
                _ => "long lists were shortened to fit",
            };
            fields.entry("truncated_note").or_insert(json!(note));
        }
    }
    if size(&value) > MAX_RESULT_BYTES {
        return stub(&value);
    }
    value
}

/// A short scalar worth keeping in a stub: a number, a bool, or a string
/// of at most 200 bytes without control characters (which JSON escapes
/// to six bytes each).
fn short_scalar(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) if text.len() <= 200 && !text.chars().any(char::is_control) => {
            Some(value.clone())
        }
        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
        _ => None,
    }
}

/// What is left of a result that cannot be made to fit: its top-level
/// routing fields, a write's receipt and idempotency key (short scalars
/// only) and a note; and if even that does not fit, the note alone with
/// the status.
fn stub(value: &Value) -> Value {
    const NOTE: &str = "the result was too large to show; ask for less (a smaller limit, one id)";
    let mut out = Map::new();
    if let Some(fields) = value.as_object() {
        for key in ROUTING_KEYS.iter().chain(&["generation", "work"]) {
            if let Some(kept) = fields.get(*key).and_then(short_scalar) {
                out.insert((*key).to_owned(), kept);
            }
        }
        // A write that went through says so even when cut.
        if let Some(receipt) = fields.get("receipt").and_then(Value::as_object) {
            let kept: Map<String, Value> = receipt
                .iter()
                .filter_map(|(k, v)| short_scalar(v).map(|v| (k.clone(), v)))
                .take(16)
                .collect();
            out.insert("receipt".into(), Value::Object(kept));
        }
        if let Some(error) = fields.get("error").and_then(Value::as_str) {
            out.insert("error".into(), json!(line(error)));
        }
    }
    out.insert("truncated".into(), json!(true));
    out.insert("truncated_note".into(), json!(NOTE));
    let out = Value::Object(out);
    if size(&out) <= MAX_RESULT_BYTES {
        return out;
    }
    // Constant size: nothing from the result but its numeric status.
    let mut last = json!({ "truncated": true, "truncated_note": NOTE });
    if let Some(status) = value.get("status").filter(|s| s.is_u64()) {
        last["status"] = status.clone();
    }
    last
}

/// The longest string in `value` outside the routing fields, and the
/// path to it.
fn longest(value: &Value, path: &mut Vec<String>) -> Option<(usize, Vec<String>)> {
    match value {
        Value::String(text) => Some((text.len(), path.clone())),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                path.push(i.to_string());
                let found = longest(item, path);
                path.pop();
                found
            })
            .max_by_key(|(len, _)| *len),
        Value::Object(fields) => fields
            .iter()
            .filter(|(key, _)| !ROUTING_KEYS.contains(&key.as_str()))
            .filter_map(|(key, item)| {
                path.push(key.clone());
                let found = longest(item, path);
                path.pop();
                found
            })
            .max_by_key(|(len, _)| *len),
        _ => None,
    }
}

/// The list in `value` with the most items (at least two), and the path
/// to it.
fn biggest_list(value: &Value, path: &mut Vec<String>) -> Option<(usize, Vec<String>)> {
    let children: Vec<(String, &Value)> = match value {
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| (i.to_string(), item))
            .collect(),
        Value::Object(fields) => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
        _ => return None,
    };
    let mut best = match value {
        Value::Array(items) if items.len() >= 2 => Some((items.len(), path.clone())),
        _ => None,
    };
    for (key, child) in children {
        path.push(key);
        if let Some(found) = biggest_list(child, path) {
            if best.as_ref().is_none_or(|(len, _)| found.0 > *len) {
                best = Some(found);
            }
        }
        path.pop();
    }
    best
}

fn at<'a>(value: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |value, key| match value {
        Value::Array(items) => items.get_mut(key.parse::<usize>().ok()?),
        Value::Object(fields) => fields.get_mut(key),
        _ => None,
    })
}

/// `text` cut to about `keep` bytes at a character boundary, marked.
fn shorten(text: &str, keep: usize, tail: bool) -> String {
    if tail {
        let mut start = text.len().saturating_sub(keep);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let rest = &text[start..];
        // Start at a line when there is one.
        let rest = rest.find('\n').map_or(rest, |newline| &rest[newline + 1..]);
        format!("…{rest}")
    } else {
        let mut end = keep.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &text[..end])
    }
}

/// The first line of `text`, whitespace collapsed, at most
/// [`TITLE_CHARS`] characters.
pub(super) fn line(text: &str) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let collapsed = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > TITLE_CHARS {
        let cut: String = collapsed.chars().take(TITLE_CHARS - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        collapsed
    }
}

/// How long ago an RFC 3339 time was, as `45s`, `12m`, `3h` or `5d`.
pub(super) fn age(value: Option<&Value>, now: time::OffsetDateTime) -> Option<String> {
    let at = time::OffsetDateTime::parse(
        value?.as_str()?,
        &time::format_description::well_known::Rfc3339,
    )
    .ok()?;
    let seconds = (now - at).whole_seconds().max(0);
    Some(match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    })
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn put(out: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value.filter(|value| !value.is_null()) {
        out.insert(key.to_owned(), value);
    }
}

/// The last path segment of a folder, as a project name.
fn folder_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

// ---------------------------------------------------------------------------
// Decisions (`/api/decisions`).

/// One queue item (as `/api/decisions` lists it) in one line: the id to
/// pass to `get_decision`/`answer_decision`, its kind, host, title, age
/// and generation.
pub(super) fn decision_line(item: &Value, host: &str, now: time::OffsetDateTime) -> Value {
    let kind = text(item, "kind").unwrap_or("");
    let (id, title, at) = match kind {
        "human_request" => (
            text(item, "request_id"),
            text(item, "body"),
            item.get("created_at"),
        ),
        "review" => (
            text(item, "id"),
            text(item, "summary"),
            item.get("requested_at"),
        ),
        "agent_waiting" => (
            text(item, "session_id"),
            text(item, "message"),
            item.get("since"),
        ),
        _ => (
            text(item, "id").or_else(|| text(item, "session_id")),
            text(item, "title"),
            None,
        ),
    };
    let mut out = Map::new();
    put(&mut out, "id", id.map(|id| json!(id)));
    out.insert("kind".into(), json!(kind));
    out.insert("host".into(), json!(host));
    out.insert("title".into(), json!(line(title.unwrap_or(""))));
    put(&mut out, "age", age(at, now).map(Value::from));
    put(&mut out, "generation", item.get("generation").cloned());
    if kind == "human_request" {
        put(&mut out, "action", item.get("action").cloned());
    }
    Value::Object(out)
}

/// `/api/decisions` as one list of [`decision_line`]s, queue order per
/// host, and what each host section said about itself.
pub(super) fn decisions(queue: &Value, now: time::OffsetDateTime) -> (Vec<Value>, Vec<Value>) {
    let mut items = Vec::new();
    let mut hosts = Vec::new();
    for section in queue
        .get("hosts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let alias = text(section, "alias").unwrap_or("");
        let listed = section
            .pointer("/queue/items")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        items.extend(listed.iter().map(|item| decision_line(item, alias, now)));
        let mut host = Map::new();
        host.insert("host".into(), json!(alias));
        host.insert("count".into(), json!(listed.len()));
        if section.pointer("/queue/truncated") == Some(&json!(true)) {
            host.insert("more_than_listed".into(), json!(true));
        }
        // What this host could not read, in its own words (a source that
        // timed out, one not read over Fleet).
        let unavailable: Vec<Value> = section
            .get("unavailable")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(8)
            .map(|reason| json!(line(reason)))
            .collect();
        if !unavailable.is_empty() {
            host.insert("unavailable".into(), Value::Array(unavailable));
        }
        hosts.push(Value::Object(host));
    }
    (items, hosts)
}

fn is_set(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Home (`/api/decisions/turn`, `/api/device/home`).

/// The lanes `get_home` names, and the board's name for each.
pub(super) const LANES: &[(&str, &str)] = &[
    ("your_turn", "needs_you"),
    ("waiting_on_you", "waiting_on_you"),
    ("fyi", "fyi"),
    ("deferred", "deferred"),
    ("needs_account", "needs_account"),
    ("running", "running"),
    ("finished", "finished"),
];

/// Where a unit's agent is: the host and session of its focus agent,
/// else of its source; never a host from one and a session from another.
fn unit_place(item: &Value) -> (String, Option<Value>) {
    for base in ["/focus", "/source"] {
        if let Some(host) = item
            .pointer(&format!("{base}/host"))
            .and_then(Value::as_str)
            .filter(|host| !host.is_empty())
        {
            let session = item.pointer(&format!("{base}/session_id")).cloned();
            return (host.to_owned(), session.filter(|s| !s.is_null()));
        }
    }
    let host = item
        .get("host_aliases")
        .and_then(Value::as_array)
        .and_then(|hosts| hosts.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    (host, None)
}

/// One board item (a decision or a unit) in one line, with its group's
/// label.
fn home_line(item: &Value, project: &str, finished: bool, now: time::OffsetDateTime) -> Value {
    let kind = text(item, "kind").unwrap_or("");
    let project = if project.is_empty() {
        text(item, "repo").unwrap_or("").to_owned()
    } else {
        project.to_owned()
    };
    let (host, mut out) = if kind == "unit" {
        let (host, session) = unit_place(item);
        let mut out = Map::new();
        put(&mut out, "id", item.get("id").cloned());
        out.insert("kind".into(), json!("unit"));
        out.insert("host".into(), json!(host));
        let title = text(item, "title")
            .or_else(|| text(item, "repo"))
            .or_else(|| text(item, "id"))
            .unwrap_or("");
        out.insert("title".into(), json!(line(title)));
        put(
            &mut out,
            "state",
            item.pointer("/headline/status")
                .or_else(|| item.pointer("/focus/state"))
                .cloned(),
        );
        put(
            &mut out,
            "age",
            age(item.get("since").or_else(|| item.get("last_change")), now).map(Value::from),
        );
        put(&mut out, "session_id", session);
        // Looks Good (mark_reviewed) is for finished units only.
        if finished {
            put(&mut out, "review_key", item.get("review_key").cloned());
        }
        (host, out)
    } else {
        let host = text(item, "host").unwrap_or("").to_owned();
        let out = match decision_line(item, &host, now) {
            Value::Object(out) => out,
            _ => Map::new(),
        };
        (host, out)
    };
    let group = format!(
        "{} · {}",
        if project.is_empty() { "—" } else { &project },
        if host.is_empty() { "—" } else { &host }
    );
    out.insert("group".into(), json!(group));
    Value::Object(out)
}

/// A board lane as one list of lines, each naming its group
/// (`project · host`), in the board's order. Two checkouts with the same
/// name on one host stay two groups: each label is followed by its
/// `project_id`.
pub(super) fn home_lines(board: &Value, lane: &str, now: time::OffsetDateTime) -> Vec<Value> {
    let mut lines: Vec<(Value, Option<String>)> = Vec::new();
    for group in board
        .pointer(&format!("/lanes/{lane}/groups"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let project = text(group, "project").unwrap_or("");
        let project_id = text(group, "project_id").map(str::to_owned);
        for item in group
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            lines.push((
                home_line(item, project, lane == "finished", now),
                project_id.clone(),
            ));
        }
    }
    let mut ids: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
    for (line, project_id) in &lines {
        let label = text(line, "group").unwrap_or("").to_owned();
        let seen = ids.entry(label).or_default();
        if !seen.contains(project_id) {
            seen.push(project_id.clone());
        }
    }
    lines
        .into_iter()
        .map(|(mut line, project_id)| {
            let label = text(&line, "group").unwrap_or("").to_owned();
            if ids.get(&label).is_some_and(|seen| seen.len() > 1) {
                // The whole id: a prefix could join two checkouts again.
                if let Some(id) = project_id {
                    line["group"] = json!(format!("{label} #{id}"));
                }
            }
            line
        })
        .collect()
}

/// The board's counts, numbers only.
pub(super) fn counts(board: &Value) -> Value {
    let mut out = Map::new();
    if let Some(fields) = board.get("counts").and_then(Value::as_object) {
        for (key, value) in fields {
            if value.is_number() || value.is_string() {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(out)
}

/// Lines grouped by their `group`, in first-seen order; the `group` key
/// moves from each line to its group.
pub(super) fn grouped(lines: &[Value]) -> Value {
    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for line in lines {
        let name = text(line, "group").unwrap_or("—").to_owned();
        let mut line = line.clone();
        if let Some(fields) = line.as_object_mut() {
            fields.remove("group");
        }
        if !groups.contains_key(&name) {
            order.push(name.clone());
        }
        groups.entry(name).or_default().push(line);
    }
    Value::Array(
        order
            .into_iter()
            .map(|name| {
                let items = groups.remove(&name).unwrap_or_default();
                json!({ "group": name, "items": items })
            })
            .collect(),
    )
}

/// The most groups `group_counts` names; the rest are counted.
const MAX_GROUPS: usize = 40;

/// Every group in `lines` and how many items it has, first-seen order,
/// at most [`MAX_GROUPS`] (then one `{more_groups: n}`).
pub(super) fn group_counts(lines: &[Value]) -> Value {
    let mut out: Vec<(String, usize)> = Vec::new();
    for line in lines {
        let name = text(line, "group").unwrap_or("—");
        match out.iter_mut().find(|(group, _)| group == name) {
            Some((_, count)) => *count += 1,
            None => out.push((name.to_owned(), 1)),
        }
    }
    let more = out.len().saturating_sub(MAX_GROUPS);
    let mut listed: Vec<Value> = out
        .into_iter()
        .take(MAX_GROUPS)
        .map(|(group, count)| json!({ "group": group, "count": count }))
        .collect();
    if more > 0 {
        listed.push(json!({ "more_groups": more }));
    }
    Value::Array(listed)
}

/// Whether a line is in `filter`: its whole group, or its project or host.
pub(super) fn in_group(line: &Value, filter: &str) -> bool {
    let group = text(line, "group").unwrap_or("");
    group == filter
        || group.split(" · ").any(|part| part == filter)
        || text(line, "host") == Some(filter)
}

// ---------------------------------------------------------------------------
/// Longest pipeline name or project folder passed on. A longer one is
/// never shortened (`start_work` needs it byte for byte): it is counted in
/// `not_listable` instead.
const MAX_CHOICE_BYTES: usize = 1024;

/// `/api/device/work-options`, what `start_work` accepts on one host: the
/// project folders (at most 12 there) and one page of pipelines (exact
/// name, one-line description), from `page.offset`. Names and folders are
/// never shortened; the page ends early rather than pass the cap, with
/// `next_cursor` for the rest.
pub(super) fn work_options(options: &Value, page: Page) -> Value {
    let choice = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.is_empty() && text.len() <= MAX_CHOICE_BYTES)
            .map(str::to_owned)
    };
    let all_projects: Vec<Value> = options
        .get("projects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let pipelines: Vec<Value> = options
        .get("pipelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pipeline| {
            let name = choice(pipeline.get("name")?)?;
            let mut entry = json!({ "name": name });
            if let Some(about) = pipeline
                .get("description")
                .and_then(Value::as_str)
                .map(line)
                .filter(|about| !about.is_empty())
            {
                entry["description"] = json!(about);
            }
            Some(entry)
        })
        .collect();
    let all_pipelines = options
        .get("pipelines")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let mut out = json!({
        "allow_work_start": options.get("allow_work_start").cloned().unwrap_or(Value::Null),
        "projects": [],
        "pipelines": [],
        "total": pipelines.len(),
        "truncated": false,
    });
    // Room for the counts and `next_cursor`, and for `start_work`'s own
    // refusal fields when these lists are passed on there. Folders take at
    // most half, so a pipeline always has room.
    let budget = MAX_RESULT_BYTES - 1024;
    let mut not_listable = all_pipelines - pipelines.len();
    for path in &all_projects {
        let Some(path) = choice(path) else {
            not_listable += 1;
            continue;
        };
        push(&mut out, "projects", json!(path));
        if size(&out) > budget / 2 {
            out["projects"].as_array_mut().and_then(Vec::pop);
            not_listable += 1;
        }
    }
    let start = page.offset.min(pipelines.len());
    let mut end = start;
    for entry in pipelines.iter().skip(start).take(page.limit) {
        push(&mut out, "pipelines", entry.clone());
        if size(&out) > budget {
            out["pipelines"].as_array_mut().and_then(Vec::pop);
            if end > start {
                break;
            }
            // One that fits no page is passed over, and counted.
            not_listable += 1;
        }
        end += 1;
    }
    if not_listable > 0 {
        out["not_listable"] = json!(not_listable);
    }
    // How the folders were cut: the host's count, whether it has more than
    // listed (or a folder did not fit here), and a search's own counts.
    let shown = out["projects"].as_array().map_or(0, Vec::len);
    if let Some(total) = options.get("projects_total").and_then(Value::as_u64) {
        out["projects_total"] = json!(total);
    }
    let cut = options.get("projects_truncated").and_then(Value::as_bool) == Some(true)
        || shown < all_projects.len();
    if options.get("projects_truncated").is_some() || cut {
        out["projects_truncated"] = json!(cut);
    }
    if let Some(query) = options.get("projects_query").and_then(Value::as_str) {
        out["projects_query"] = json!(query);
        out["projects_matched"] = options
            .get("projects_matched")
            .cloned()
            .unwrap_or(Value::Null);
    }
    if end < pipelines.len() {
        out["truncated"] = json!(true);
        out["next_cursor"] = json!(cursor(end));
    }
    out
}

fn push(out: &mut Value, key: &str, item: Value) {
    if let Some(list) = out[key].as_array_mut() {
        list.push(item);
    }
}

// Hosts (`/api/device/hosts`, `/api/device/fleet`).

/// `/api/device/hosts` (the read-safe summary), each host in one object.
pub(super) fn hosts(summary: &Value) -> Vec<Value> {
    summary
        .get("hosts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|host| {
            let mut out = Map::new();
            for key in [
                "alias",
                "local",
                "state",
                "tend_version",
                "version_status",
                "hub_version",
                "agent_count",
                "agents_by_state",
            ] {
                put(&mut out, key, host.get(key).cloned());
            }
            if let Some(name) = out.remove("alias") {
                out.insert("host".into(), name);
            }
            Value::Object(out)
        })
        .collect()
}

/// One host's agents from `/api/device/fleet`, each in one line, or `None`
/// when the snapshot has no such host.
pub(super) fn agents(fleet: &Value, host: &str, now: time::OffsetDateTime) -> Option<Vec<Value>> {
    let section = fleet
        .get("hosts")
        .and_then(Value::as_array)?
        .iter()
        .find(|section| text(section, "alias") == Some(host))?;
    Some(
        section
            .pointer("/remote/agents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|agent| {
                let mut out = Map::new();
                put(
                    &mut out,
                    "session_id",
                    agent.get("agent_session_id").cloned(),
                );
                put(
                    &mut out,
                    "project",
                    text(agent, "cwd").map(|cwd| json!(folder_name(cwd))),
                );
                put(&mut out, "kind", agent.get("kind").cloned());
                put(&mut out, "state", agent.get("state").cloned());
                put(
                    &mut out,
                    "age",
                    age(
                        agent
                            .get("state_entered_at")
                            .or_else(|| agent.get("last_activity_at")),
                        now,
                    )
                    .map(Value::from),
                );
                if agent.get("awaiting_reply").is_some_and(is_set) {
                    out.insert("awaiting_reply".into(), json!(true));
                }
                if let Some(title) = text(agent, "ai_title") {
                    out.insert("title".into(), json!(line(title)));
                }
                Value::Object(out)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_one_short_line() {
        assert_eq!(line("\n  first   line \nsecond"), "first line");
        let long = "word ".repeat(100);
        let cut = line(&long);
        assert!(cut.chars().count() <= TITLE_CHARS && cut.ends_with('…'));
    }

    #[test]
    fn cursors_round_trip_and_foreign_ones_are_refused() {
        let page = Page::from_args(&json!({"cursor": cursor(40), "limit": 5})).unwrap();
        assert_eq!((page.offset, page.limit), (40, 5));
        for bad in [
            json!({"cursor": "40"}),
            json!({"cursor": "o"}),
            json!({"cursor": 3}),
            json!({"limit": 0}),
        ] {
            assert!(Page::from_args(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            Page::from_args(&json!({"limit": 9999})).unwrap().limit,
            MAX_LIMIT
        );
    }

    #[test]
    fn a_page_that_would_not_fit_is_shortened_and_says_where_to_go_on() {
        let items: Vec<Value> = (0..100)
            .map(|i| json!({"id": i, "pad": "x".repeat(1000)}))
            .collect();
        let out = paged(
            &items,
            Page {
                offset: 0,
                limit: 100,
            },
            |page| json!({"items": page}),
        );
        assert!(size(&out) <= MAX_RESULT_BYTES);
        assert_eq!(out["truncated"], true);
        let shown = out["items"].as_array().unwrap().len();
        assert!(shown > 10 && shown < 100, "{shown}");
        assert_eq!(out["next_cursor"], cursor(shown));
        assert_eq!(out["total"], 100);
    }

    #[test]
    fn an_oversized_result_keeps_the_recent_end_of_a_capture() {
        let capture = (0..5000)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let out = fit(json!({"capture": capture}));
        assert!(size(&out) <= MAX_RESULT_BYTES);
        assert_eq!(out["truncated"], true);
        let text = out["capture"].as_str().unwrap();
        assert!(text.starts_with('…') && text.ends_with("line 4999\n"));
    }

    #[test]
    fn a_result_of_many_short_items_is_cut_by_its_lists() {
        let many: Vec<Value> = (0..20_000).map(|i| json!(format!("v{i}"))).collect();
        let out = fit(json!({"id": "keep-me", "values": many}));
        assert!(size(&out) <= MAX_RESULT_BYTES);
        assert_eq!(out["truncated"], true);
        assert_eq!(out["id"], "keep-me");
        assert!(!out["values"].as_array().unwrap().is_empty());
    }

    #[test]
    fn routing_fields_are_never_shortened() {
        let id = "r".repeat(4000);
        let out = fit(json!({"id": id, "session_id": id, "note": "n".repeat(60_000)}));
        assert!(size(&out) <= MAX_RESULT_BYTES);
        assert_eq!(out["id"], id.as_str());
        assert_eq!(out["session_id"], id.as_str());
        assert_eq!(out["truncated"], true);
    }

    #[test]
    fn what_cannot_be_cut_becomes_a_bounded_stub() {
        // Thousands of short fields: no long text, no list.
        let fields: Map<String, Value> =
            (0..5000).map(|i| (format!("field{i}"), json!(i))).collect();
        let mut value = Value::Object(fields);
        value["status"] = json!(409);
        let out = fit(value);
        assert!(size(&out) <= MAX_RESULT_BYTES);
        assert_eq!(out["truncated"], true);
        assert_eq!(out["status"], 409);
    }

    #[test]
    fn even_a_stub_of_escaped_routing_fields_fits() {
        let nul = "\u{0}".repeat(200);
        let mut value = Map::new();
        for key in ROUTING_KEYS {
            value.insert((*key).to_owned(), json!(nul));
        }
        value.insert("pad".into(), json!("\u{0}".repeat(20_000)));
        let out = fit(Value::Object(value));
        assert!(size(&out) <= MAX_RESULT_BYTES);
        assert_eq!(out["truncated"], true);
        // Routing fields of 200 bytes that escape to 1,200 each.
        let mut value = Map::new();
        for key in ROUTING_KEYS {
            value.insert((*key).to_owned(), json!("\u{1}".repeat(200)));
        }
        let out = stub(&Value::Object(value));
        assert!(size(&out) <= MAX_RESULT_BYTES);
        // A write's receipt survives the stub.
        let out = stub(&json!({
            "idempotency_key": "6f1c2c1e-0000-4000-8000-000000000000",
            "receipt": {"state": "answered", "request_id": "req_1", "body": "x".repeat(5000)},
        }));
        assert_eq!(
            out["idempotency_key"],
            "6f1c2c1e-0000-4000-8000-000000000000"
        );
        assert_eq!(out["receipt"]["state"], "answered");
        assert!(out["receipt"].get("body").is_none());
    }

    #[test]
    fn a_units_host_and_session_come_from_one_agent() {
        let unit = json!({
            "kind": "unit", "id": "work:w",
            "host_aliases": ["a-host", "mini"],
            "focus": {"host": "mini", "session_id": "s-mini"},
            "source": {"kind": "work", "host": "a-host"},
        });
        let line = home_line(&unit, "tend", false, time::OffsetDateTime::now_utc());
        assert_eq!(line["host"], "mini");
        assert_eq!(line["session_id"], "s-mini");
        assert_eq!(line["group"], "tend · mini");
        let unfocused = json!({"kind": "unit", "id": "work:w", "host_aliases": ["a-host"]});
        let line = home_line(&unfocused, "tend", false, time::OffsetDateTime::now_utc());
        assert_eq!(line["host"], "a-host");
        assert!(line.get("session_id").is_none());
    }

    #[test]
    fn two_checkouts_with_one_name_stay_two_groups() {
        let item = |id: &str| json!({"kind": "unit", "id": id, "focus": {"host": "mini", "session_id": id}});
        let board = json!({"lanes": {"needs_you": {"groups": [
            {"project": "tend", "project_id": "checkout:aaaaaaaaaaaa", "items": [item("one")]},
            {"project": "tend", "project_id": "checkout:aaaaaaaabbbb", "items": [item("two")]},
            {"project": "other", "project_id": "checkout:cccccccccccc", "items": [item("three")]},
        ]}}});
        let lines = home_lines(&board, "needs_you", time::OffsetDateTime::now_utc());
        let groups: Vec<&str> = lines.iter().map(|l| l["group"].as_str().unwrap()).collect();
        assert_eq!(
            groups,
            [
                "tend · mini #checkout:aaaaaaaaaaaa",
                "tend · mini #checkout:aaaaaaaabbbb",
                "other · mini"
            ]
        );
        assert!(in_group(&lines[0], "tend") && in_group(&lines[0], "mini"));
    }

    #[test]
    fn ages_are_short() {
        let now = time::OffsetDateTime::parse(
            "2026-12-06T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        for (at, want) in [
            ("2026-12-06T11:59:30Z", "30s"),
            ("2026-12-06T11:00:00Z", "1h"),
            ("2026-12-01T12:00:00Z", "5d"),
        ] {
            assert_eq!(age(Some(&json!(at)), now).as_deref(), Some(want));
        }
    }
}
