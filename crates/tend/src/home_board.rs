//! Home's board, computed once in tendd for every client.
//!
//! This is Tend for Mac's `FleetBoard` (apps/tend-macos/Sources/
//! FleetHome.swift, WorkModels.swift, AgentStatus.swift, FleetReview.swift)
//! ported rule for rule, so the dashboard, the Windows app and the iOS app
//! draw the same lanes the Mac does: agents grouped into Work units with
//! stages, helper sessions folded into the unit they help, the Mac's titles
//! and headlines, rate-limit coverage, the reviewed marks Home's "Looks
//! Good" records, and the decision queue interleaved into Your turn.
//!
//! The board works on the JSON documents the Mac decodes (the Fleet
//! snapshot's agents and panes, the pipeline runs, the automation rules,
//! the swap health, the decision queue sections), not on Rust types, so a
//! remote host's agents and this host's are read the same way and the port
//! can be checked line by line against the Swift.
//!
//! It is pure: everything it reads is in [`BoardInput`], including `now`.
//! Words the client owns (status labels, the fixed headlines) are returned
//! as keys ([`Text::Key`]) so each client says them in its own language.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use time::{format_description::well_known::Rfc3339, Duration, OffsetDateTime};

/// Finished units whose last turn is within this long stay in the lane's
/// main list.
pub const RECENT_FINISH: Duration = Duration::hours(24);
/// Finished units idle longer than this fold into their own row, after the
/// "older" one.
pub const STALE_FINISH: Duration = Duration::days(7);

/// Where a Finished unit sits by the age of its last turn
/// (`apps/shared/Design/COUNTS.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgeGroup {
    /// Within [`RECENT_FINISH`], or no known time: the main list.
    Recent,
    /// Up to [`STALE_FINISH`]: the "N older" row.
    Older,
    /// Idle longer: the "N idle over a week" row.
    Stale,
}

impl AgeGroup {
    /// By [`Unit::finished_time`], as Tend for Mac's `ageGroup` does.
    fn of(finished: Option<OffsetDateTime>, now: OffsetDateTime) -> Self {
        match finished.map(|at| now - at) {
            Some(age) if age > STALE_FINISH => Self::Stale,
            Some(age) if age > RECENT_FINISH => Self::Older,
            _ => Self::Recent,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::Older => "older",
            Self::Stale => "stale",
        }
    }
}

/// Capability a daemon advertises once it answers the board read.
pub const HOME_BOARD_CAPABILITY: &str = "home_board_v1";

// ---------------------------------------------------------------- input --

/// One host's agents and panes, as the Fleet snapshot carries them.
#[derive(Debug, Clone)]
pub struct BoardHost {
    pub alias: String,
    pub node_id: Option<String>,
    pub local: bool,
    pub state: String,
    pub error: Option<String>,
    pub mode: Option<String>,
    pub tend_version: Option<String>,
    pub agents: Vec<Value>,
    pub panes: Vec<Value>,
    pub projects: ProjectObservation,
}

/// What the board is built from.
#[derive(Debug, Clone, Default)]
pub struct BoardInput {
    pub hosts: Vec<BoardHost>,
    /// This daemon's pipeline runs (`pipeline_runs`).
    pub runs: Vec<Value>,
    /// The decision queue, per host, as `GET /api/decisions` returns it.
    pub decisions: Vec<Value>,
    /// This daemon's automation rules (`automation_list`), for limit
    /// coverage; `None` until read (then nothing is covered).
    pub automation: Option<Value>,
    /// `swap_health.readiness == "ready"`; `None` (unknown) counts as ready.
    pub swap_ready: Option<bool>,
    /// Idempotency keys of Home's accepted review records (`home:` keys).
    /// `None` when the review store could not be read.
    pub reviewed: Option<HashSet<String>>,
    /// Saved task records on this host, in planned-task order.
    pub backlog: Vec<Value>,
    /// Pending items from this host’s scheduler, with a title and status only.
    pub scheduled: Vec<Value>,
    pub now: Option<OffsetDateTime>,
}

/// A paired device's board input with every text a line of the board is
/// derived from classified whole, before any first line or cut is taken: an
/// agent field that is one of tend's external wake prompts (`recap`,
/// `last_response`, `last_notification`, `last_prompt`...) is left out, so
/// the line falls back as for an agent without it; any other string that
/// is one (a pane, a run, a queue entry, a saved task) reads
/// [`crate::collaboration::redact::PLACEHOLDER`].
pub fn hide_external_wakes(input: &mut BoardInput) {
    for host in &mut input.hosts {
        for agent in &mut host.agents {
            device_row(agent);
        }
        host.panes
            .iter_mut()
            .for_each(crate::collaboration::hide_external_wake_value);
    }
    for value in input
        .runs
        .iter_mut()
        .chain(&mut input.decisions)
        .chain(&mut input.backlog)
        .chain(&mut input.scheduled)
        .chain(input.automation.as_mut())
    {
        crate::collaboration::hide_external_wake_value(value);
    }
}

/// An agent row as a paired device reads it: no external wake prompt (a
/// wake `last_response` takes the question cut from it along), no string
/// field that is one, no field naming an external row, and no text derived
/// from one. Whatever this removes is the agent's external part
/// ([`BoardDraft::external_parts`]); a device's input is projected by it
/// alone, so the two never disagree.
pub fn device_row(agent: &mut Value) {
    crate::collaboration::omit_external_wake(agent);
    crate::collaboration::omit_external_mentions(agent);
    if let Some(fields) = agent.as_object_mut() {
        fields.retain(|_, value| {
            !value
                .as_str()
                .is_some_and(crate::collaboration::holds_external_wake)
        });
    }
    crate::collaboration::hide_external_wake_value(agent);
}

// ---------------------------------------------------------------- text --

/// Text a client shows: an agent's own words, or a key for words the
/// client owns, with its parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Text {
    Plain(String),
    Key {
        key: &'static str,
        #[serde(flatten)]
        args: BTreeMap<&'static str, Text>,
    },
}

impl Text {
    fn key(key: &'static str) -> Self {
        Self::Key {
            key,
            args: BTreeMap::new(),
        }
    }
    fn with(key: &'static str, args: Vec<(&'static str, Text)>) -> Self {
        Self::Key {
            key,
            args: args.into_iter().collect(),
        }
    }
    fn plain(text: impl Into<String>) -> Self {
        Self::Plain(text.into())
    }
}

// ------------------------------------------------------------- helpers --

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A field's text when it holds something besides whitespace.
fn non_empty<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    str_of(value, key).map(str::trim).filter(|s| !s.is_empty())
}

/// The first non-blank line, trimmed, at most 160 characters
/// (`FleetBoard.firstLine`).
pub fn first_line(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    // Never cut inside an external id.
    match line.chars().nth(160) {
        Some(_) => Some(format!(
            "{}…",
            crate::collaboration::redact::cut_chars(line, 159).unwrap_or(line)
        )),
        None => Some(line.to_owned()),
    }
}

fn line_of(value: &Value, key: &str) -> Option<String> {
    str_of(value, key).and_then(first_line)
}

/// A line derived from a source text (its first line, cut), carrying the
/// classification of the WHOLE source: whether it was one of tend's
/// external wake prompts. A derived line alone cannot be classified (a
/// full-format wake has its marker below the first line), so whatever is
/// derived for a reader other than the operator, or stored where one may
/// read it later, takes the flag with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    pub text: String,
    pub external_wake: bool,
}

impl Derived {
    /// [`first_line`] of `source`, the whole source classified first.
    pub fn first_line(source: &str) -> Option<Self> {
        let external_wake = crate::collaboration::holds_external_wake(source);
        first_line(source).map(|text| Self {
            text,
            external_wake,
        })
    }
}

fn derived_of(value: &Value, key: &str) -> Option<Derived> {
    str_of(value, key).and_then(Derived::first_line)
}

/// Whether an agent's waiting question came from an external wake prompt:
/// the question itself is one, or the response it was taken from is (the
/// question is derived from that response's end).
fn asked_from_wake(agent: &Value, question: &str) -> bool {
    crate::collaboration::holds_external_wake(question)
        || str_of(agent, "last_response").is_some_and(crate::collaboration::holds_external_wake)
}

fn parse_time(text: Option<&str>) -> Option<OffsetDateTime> {
    text.and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
}

fn format_time(at: Option<OffsetDateTime>) -> Option<String> {
    at.and_then(|t| t.format(&Rfc3339).ok())
}

/// `lastPathComponent` of a path, after one trailing slash.
pub fn repo_name(path: &str) -> Option<String> {
    let trimmed = path.trim();
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    let last = trimmed.rsplit(['/', '\\']).next()?.trim();
    (!last.is_empty()).then(|| last.to_owned())
}

/// The program name a card shows for an agent kind.
pub fn kind_name(kind: &str) -> String {
    match kind {
        "claude_code" | "claude" => "claude".into(),
        "codex" => "codex".into(),
        other => other.replace('_', " "),
    }
}

/// Which mark a kind wears; kinds of one program count once.
fn program_of(kind: &str) -> String {
    let lower = kind.to_ascii_lowercase().replace('-', "_");
    if lower.starts_with("claude") {
        "claude".into()
    } else if lower.starts_with("codex") {
        "codex".into()
    } else {
        lower
    }
}

// -------------------------------------------------------------- status --

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Error,
    NeedsInput(String),
    Asked(String),
    Limited {
        covered: bool,
    },
    Working,
    /// Idle, but its turn left work running that wakes it when done.
    Background,
    Idle,
    Done,
    Other(String),
}

impl Status {
    fn needs_attention(&self) -> bool {
        match self {
            Status::Error | Status::NeedsInput(_) | Status::Asked(_) => true,
            Status::Limited { covered } => !covered,
            _ => false,
        }
    }
    fn priority(&self) -> u8 {
        match self {
            Status::Error => 0,
            Status::NeedsInput(_) => 1,
            Status::Asked(_) => 2,
            Status::Limited { .. } => 3,
            Status::Working => 4,
            // One rank: background work must not move a card's focus.
            Status::Background | Status::Idle => 5,
            Status::Done => 6,
            Status::Other(_) => 7,
        }
    }
    /// The status as a label key the client words.
    fn label(&self, agent: &Value) -> Text {
        let state = str_of(agent, "state").unwrap_or("");
        match self {
            Status::Limited { .. } => Text::with(
                "status",
                vec![
                    ("status", Text::plain("limited")),
                    (
                        "until",
                        Text::plain(str_of(agent, "rate_limited_until").unwrap_or("")),
                    ),
                ],
            ),
            Status::Asked(_) => Text::with("status", vec![("status", Text::plain("asked"))]),
            Status::Background => Text::with("status", vec![("status", Text::plain("background"))]),
            Status::Other(other) if other == "unknown" => {
                Text::with("status", vec![("status", Text::plain("unknown"))])
            }
            _ => Text::with("status", vec![("status", Text::plain(state))]),
        }
    }
}

/// Which of the daemon's automation rules cover an agent at a usage cap
/// (`TendLimitCoverage`): only this host's agents, only while not paused,
/// only rules with no narrower target than an agent kind and a cap scope.
#[derive(Debug, Clone, Default)]
pub struct Coverage {
    grants: Vec<Grant>,
    paused_until: Option<OffsetDateTime>,
    swap_ready: bool,
    local_sessions: HashSet<String>,
}

#[derive(Debug, Clone)]
struct Grant {
    switch: bool,
    kinds: Option<Vec<String>>,
    scopes: Option<Vec<String>>,
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    let list: Vec<String> = value?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    (!list.is_empty()).then_some(list)
}

impl Coverage {
    fn new(input: &BoardInput) -> Self {
        let mut coverage = Coverage {
            swap_ready: input.swap_ready.unwrap_or(true),
            ..Default::default()
        };
        for host in input.hosts.iter().filter(|h| h.local) {
            for agent in &host.agents {
                if let Some(id) = str_of(agent, "agent_session_id") {
                    coverage.local_sessions.insert(id.to_owned());
                }
            }
        }
        let Some(rules) = &input.automation else {
            return coverage;
        };
        coverage.paused_until = parse_time(str_of(rules, "paused_until"));
        if rules.get("enabled").and_then(Value::as_bool) == Some(false) {
            return coverage;
        }
        for rule in rules
            .get("rules")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let enabled = rule.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let on = str_of(rule, "on").unwrap_or("");
            let action = str_of(rule, "action").unwrap_or("");
            let narrowed = ["workspace", "work", "pane", "host", "notification"]
                .iter()
                .any(|key| rule.get(*key).is_some_and(|v| !v.is_null()));
            if !enabled
                || on != "rate_limited"
                || narrowed
                || !matches!(action, "swap_account" | "send_prompt")
            {
                continue;
            }
            let switch = action == "swap_account";
            let mut kinds = string_list(rule.get("agent"));
            if switch {
                let swappable = ["claude_code", "codex"];
                let narrowed: Vec<String> = match kinds {
                    Some(list) => list
                        .into_iter()
                        .filter(|k| swappable.contains(&k.as_str()))
                        .collect(),
                    None => swappable.iter().map(|k| (*k).to_owned()).collect(),
                };
                if narrowed.is_empty() {
                    continue;
                }
                kinds = Some(narrowed);
            }
            coverage.grants.push(Grant {
                switch,
                kinds,
                scopes: string_list(rule.get("scope")),
            });
        }
        coverage
    }

    fn covers(&self, agent: &Value, now: OffsetDateTime) -> bool {
        let Some(session) = str_of(agent, "agent_session_id") else {
            return false;
        };
        if !self.local_sessions.contains(session) {
            return false;
        }
        if self.paused_until.is_some_and(|until| until > now) {
            return false;
        }
        let kind = str_of(agent, "kind").unwrap_or("");
        let scope = str_of(agent, "rate_limit_scope").unwrap_or("");
        self.grants.iter().any(|grant| {
            (!grant.switch || self.swap_ready)
                && grant
                    .kinds
                    .as_ref()
                    .is_none_or(|k| k.iter().any(|x| x == kind))
                && grant
                    .scopes
                    .as_ref()
                    .is_none_or(|s| s.iter().any(|x| x == scope))
        })
    }
}

/// A usage cap still in force (`TendRateLimitCap.current`).
fn current_cap(agent: &Value, now: OffsetDateTime) -> bool {
    if str_of(agent, "rate_limit_scope").is_none() {
        return false;
    }
    match parse_time(str_of(agent, "rate_limited_until")) {
        Some(until) => until > now,
        None => true,
    }
}

/// `working_unverified_since` as [`crate::state::Agent::working_unverified`]
/// reads it: set in the row's current Working stretch, after its last event.
fn working_unverified(agent: &Value) -> bool {
    let at = |field: &str| {
        str_of(agent, field).and_then(|value| {
            OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
        })
    };
    at("working_unverified_since").is_some_and(|since| {
        at("state_entered_at").is_none_or(|entered| since >= entered)
            && at("last_event_at").is_none_or(|event| event <= since)
    })
}

/// Whether the agent's last turn left work running (`background`).
fn in_background(agent: &Value) -> bool {
    agent.get("background").is_some_and(|work| {
        crate::state::BACKGROUND_FIELDS
            .iter()
            .any(|kind| work.get(kind).and_then(Value::as_u64).unwrap_or(0) > 0)
    })
}

fn status_of(agent: &Value, coverage: &Coverage, now: OffsetDateTime) -> Status {
    let state = str_of(agent, "state").unwrap_or("");
    if matches!(state, "error" | "failed" | "idle") && current_cap(agent, now) {
        return Status::Limited {
            covered: coverage.covers(agent, now),
        };
    }
    if state == "idle" {
        if let Some(question) = agent
            .get("awaiting_reply")
            .and_then(|a| non_empty(a, "question"))
        {
            return Status::Asked(question.to_owned());
        }
        if in_background(agent) {
            return Status::Background;
        }
    }
    if state == "working" && working_unverified(agent) {
        // tend no longer vouches for this Working (hours silent on a
        // hookless pane): Unknown, never counted as working.
        return Status::Other("unknown".to_owned());
    }
    match state {
        "error" | "failed" => Status::Error,
        "waiting_input" | "waiting_choice" | "blocked" => Status::NeedsInput(state.to_owned()),
        "working" | "running" | "starting" => Status::Working,
        "idle" => Status::Idle,
        "done" => Status::Done,
        other => Status::Other(other.to_owned()),
    }
}

// --------------------------------------------------------------- stages --

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    NeedsYou,
    Running,
    Done,
    Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    NeedsYou,
    Running,
    Finished,
}

fn stage_state(
    alias_status: Option<&str>,
    status: Option<&Status>,
    agent_state: Option<&str>,
) -> StageState {
    if let Some(Status::Limited { covered: true }) = status {
        return if alias_status == Some("done") {
            StageState::Done
        } else {
            StageState::Running
        };
    }
    if matches!(alias_status, Some("blocked" | "failed")) {
        return StageState::NeedsYou;
    }
    if status.is_some_and(Status::needs_attention) {
        return StageState::NeedsYou;
    }
    if alias_status == Some("done") {
        return StageState::Done;
    }
    match status {
        Some(Status::Working | Status::Limited { .. }) => return StageState::Running,
        Some(Status::Done) => return StageState::Done,
        _ => {}
    }
    if matches!(alias_status, Some("running" | "working" | "starting")) {
        return StageState::Running;
    }
    if agent_state == Some("idle") {
        return StageState::Done;
    }
    StageState::Waiting
}

fn lane_for(stages: &[Stage]) -> Lane {
    if stages.iter().any(|s| s.state == StageState::NeedsYou) {
        Lane::NeedsYou
    } else if stages.iter().all(|s| s.state == StageState::Done) {
        Lane::Finished
    } else {
        Lane::Running
    }
}

// --------------------------------------------------------------- agents --

/// An agent on a host, with its pane when the host lists exactly one.
#[derive(Debug, Clone)]
struct Hosted<'a> {
    id: String,
    host: &'a BoardHost,
    agent: &'a Value,
    pane: Option<&'a Value>,
    status: Status,
    /// A paired device's projection of its row removes something
    /// ([`device_row`]): an external participant's part is in it, and a
    /// device's copy shows none of its moments.
    hidden: bool,
}

fn checkout_project<'a>(host: &'a BoardHost, path: &'a str) -> (&'a str, String) {
    let root = host.projects.roots.get(path).map_or(path, String::as_str);
    let node = host.node_id.as_deref().unwrap_or(&host.alias);
    let key = json!([node, root.trim_end_matches('/')]).to_string();
    (root, format!("checkout:{:x}", Sha256::digest(key)))
}

impl Hosted<'_> {
    fn session(&self) -> &str {
        str_of(self.agent, "agent_session_id").unwrap_or("")
    }
    fn kind(&self) -> &str {
        str_of(self.agent, "kind").unwrap_or("agent")
    }
    fn socket(&self) -> Option<&str> {
        self.pane
            .and_then(|p| str_of(p, "socket"))
            .or_else(|| str_of(self.agent, "tmux_socket"))
    }
    fn pane_id(&self) -> Option<&str> {
        self.pane
            .and_then(|p| str_of(p, "pane_id"))
            .or_else(|| str_of(self.agent, "pane"))
    }
    fn owner(&self) -> String {
        format!("{} · {}", kind_name(self.kind()), self.host.alias)
    }
    fn checkout(&self) -> Option<(&str, String)> {
        let path = non_empty(self.agent, "cwd")
            .or_else(|| self.pane.and_then(|pane| non_empty(pane, "current_path")))?;
        Some(checkout_project(self.host, path))
    }

    fn work_identity(&self) -> Option<(String, String)> {
        let pane = self.pane?;
        Some((
            non_empty(pane, "workspace_id")?.to_owned(),
            non_empty(pane, "work_id")?.to_owned(),
        ))
    }
    fn time(&self) -> Option<OffsetDateTime> {
        parse_time(
            str_of(self.agent, "state_entered_at")
                .or_else(|| str_of(self.agent, "last_activity_at")),
        )
    }
    /// The agent's last turn: its last prompt or response, whichever is
    /// later, else when it started. Not `state_entered_at`, which hooks
    /// reset on agents that have done nothing for days.
    fn turn_time(&self) -> Option<OffsetDateTime> {
        let prompt = parse_time(str_of(self.agent, "last_prompt_at"));
        let response = parse_time(str_of(self.agent, "last_response_at"));
        prompt
            .max(response)
            .or_else(|| parse_time(str_of(self.agent, "started_at")))
    }
    fn reference(&self) -> Value {
        json!({
            "id": self.id,
            "host": self.host.alias,
            "local": self.host.local,
            "session_id": self.session(),
            "kind": self.kind(),
            "name": kind_name(self.kind()),
            "owner": self.owner(),
            "state": str_of(self.agent, "state"),
            "state_entered_at": str_of(self.agent, "state_entered_at"),
            "status": self.status.label(self.agent),
            "needs_attention": self.status.needs_attention(),
            "pane": self.pane_id(),
            "socket": self.socket(),
        })
    }
}

fn hosted_agents<'a>(
    input: &'a BoardInput,
    coverage: &Coverage,
    now: OffsetDateTime,
) -> Vec<Hosted<'a>> {
    let mut out = Vec::new();
    let mut hosts: Vec<_> = input.hosts.iter().collect();
    hosts.sort_by_key(|h| {
        (
            !h.local,
            h.state != "online",
            h.mode.as_deref() != Some("control"),
        )
    });
    let mut seen = HashSet::new();
    for host in hosts {
        // Panes by id, once per host, not one scan per agent.
        let mut by_id: HashMap<&str, Vec<&Value>> = HashMap::new();
        for pane in &host.panes {
            if let Some(id) = str_of(pane, "pane_id") {
                by_id.entry(id).or_default().push(pane);
            }
        }
        for agent in &host.agents {
            if str_of(agent, "state") == Some("stopped") {
                continue;
            }
            let Some(session) = str_of(agent, "agent_session_id") else {
                continue;
            };
            if !seen.insert((host.node_id.as_deref().unwrap_or(&host.alias), session)) {
                continue;
            }
            let pane = str_of(agent, "pane").and_then(|pane_id| {
                let socket = str_of(agent, "tmux_socket");
                let same: &[&Value] = by_id.get(pane_id).map_or(&[], Vec::as_slice);
                same.iter()
                    .find(|p| socket.is_some() && str_of(p, "socket") == socket)
                    .copied()
                    .or_else(|| (same.len() == 1).then(|| same[0]))
            });
            out.push(Hosted {
                id: format!("{}:{session}", host.alias),
                host,
                agent,
                pane,
                status: status_of(agent, coverage, now),
                hidden: {
                    let mut row = agent.clone();
                    device_row(&mut row);
                    row != *agent
                },
            });
        }
    }
    // Status first, local host first, then by host and session
    // (AppModel.rebuildWorkspaceProjections): this order picks the
    // participants' and helpers' order and every `.first` below.
    out.sort_by(|a, b| {
        a.status
            .priority()
            .cmp(&b.status.priority())
            .then(b.host.local.cmp(&a.host.local))
            .then(a.host.alias.cmp(&b.host.alias))
            .then(a.session().cmp(b.session()))
    });
    out
}

/// The board's agents as a view words them ([`View`]): each agent's row in
/// `view` (by host alias and session), else a bare row; the same host, pane
/// and status, except that an agent that was asked reads its question from
/// the view's row (none there: a generic one, [`question`]).
fn text_agents<'c>(agents: &[Hosted<'c>], view: &'c BoardInput) -> Vec<Hosted<'c>> {
    static BARE: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| json!({}));
    agents
        .iter()
        .map(|hosted| {
            let row = view
                .hosts
                .iter()
                .filter(|host| host.alias == hosted.host.alias)
                .flat_map(|host| &host.agents)
                .find(|agent| str_of(agent, "agent_session_id") == Some(hosted.session()))
                .unwrap_or(&BARE);
            let status = match &hosted.status {
                Status::Asked(_) => Status::Asked(
                    row.get("awaiting_reply")
                        .and_then(|marker| non_empty(marker, "question"))
                        .unwrap_or("")
                        .to_owned(),
                ),
                other => other.clone(),
            };
            Hosted {
                id: hosted.id.clone(),
                host: hosted.host,
                agent: row,
                pane: hosted.pane,
                status,
                hidden: hosted.hidden,
            }
        })
        .collect()
}

// ---------------------------------------------------------- work groups --

struct Group<'a> {
    workspace: String,
    work: String,
    run: Option<&'a Value>,
    participants: Vec<usize>,
}

fn run_identity(run: &Value) -> Option<(String, String)> {
    let identity = run.get("identity")?;
    Some((
        str_of(identity, "workspace_id")?.to_owned(),
        str_of(identity, "work_id")?.to_owned(),
    ))
}

fn work_groups<'a>(agents: &[Hosted<'a>], runs: &'a [Value]) -> Vec<Group<'a>> {
    let mut assigned = vec![false; agents.len()];
    let mut groups = Vec::new();
    let mut sorted: Vec<&Value> = runs.iter().collect();
    sorted.sort_by_key(|run| run_identity(run).unwrap_or_default());
    for run in sorted {
        let Some(identity) = run_identity(run) else {
            continue;
        };
        let window = non_empty(run, "window_id");
        let alias_panes: HashSet<&str> = run
            .get("aliases")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|aliases| aliases.values())
            .filter_map(|alias| str_of(alias, "pane"))
            .collect();
        let mut participants = Vec::new();
        for (index, hosted) in agents.iter().enumerate() {
            if assigned[index] {
                continue;
            }
            let Some(pane) = hosted.pane else { continue };
            let belongs = match hosted.work_identity() {
                Some(stamped) => stamped == identity,
                None if !hosted.host.local => false,
                None => match window {
                    Some(window) => {
                        str_of(pane, "window_id") == Some(window) && {
                            let sockets: HashSet<Option<&str>> = hosted
                                .host
                                .panes
                                .iter()
                                .filter(|p| str_of(p, "window_id") == Some(window))
                                .map(|p| str_of(p, "socket"))
                                .collect();
                            sockets.len() == 1
                        }
                    }
                    None => str_of(pane, "pane_id").is_some_and(|id| alias_panes.contains(id)),
                },
            };
            if belongs {
                assigned[index] = true;
                participants.push(index);
            }
        }
        participants.sort_by(|a, b| participant_order(&agents[*a], &agents[*b]));
        groups.push(Group {
            workspace: identity.0,
            work: identity.1,
            run: Some(run),
            participants,
        });
    }
    // Agents in a pane stamped with a Work no run lists: one observed
    // group per identity.
    let mut observed: Vec<((String, String), Vec<usize>)> = Vec::new();
    for (index, hosted) in agents.iter().enumerate() {
        if assigned[index] {
            continue;
        }
        if let Some(identity) = hosted.work_identity() {
            match observed.iter_mut().find(|(id, _)| *id == identity) {
                Some((_, list)) => list.push(index),
                None => observed.push((identity, vec![index])),
            }
        }
    }
    for ((workspace, work), mut participants) in observed {
        participants.sort_by(|a, b| participant_order(&agents[*a], &agents[*b]));
        groups.push(Group {
            workspace,
            work,
            run: None,
            participants,
        });
    }
    groups
}

fn participant_order(a: &Hosted, b: &Hosted) -> std::cmp::Ordering {
    a.status
        .priority()
        .cmp(&b.status.priority())
        .then(b.host.local.cmp(&a.host.local))
        .then_with(|| a.host.alias.cmp(&b.host.alias))
        .then(a.id.cmp(&b.id))
}

// ---------------------------------------------------------------- text --

/// A prompt as a card title (`FleetBoard.promptTitle`).
pub fn prompt_title(prompt: &str) -> Option<Text> {
    const MARKER: &str = "reply from ";
    let text = prompt.trim_start();
    if text.starts_with("<task-notification>") {
        if let (Some(start), Some(end)) = (text.find("<summary>"), text.find("</summary>")) {
            if end > start {
                if let Some(line) = first_line(&text[start + "<summary>".len()..end]) {
                    return Some(Text::plain(format!("⟳ {line}")));
                }
                return None;
            }
        }
        return Some(Text::key("background_task"));
    }
    let Some(rest) = text
        .strip_prefix("[tend:")
        .and_then(|r| r.find(']').map(|i| &r[i + 1..]))
    else {
        return first_line(text).map(Text::Plain);
    };
    let rest = rest.trim();
    let line = rest.split('\n').next().unwrap_or(rest);
    // `(?:Completed )?reply from \S+`, case-insensitively, found in the
    // line itself: lowercasing first would move byte offsets.
    let found = line.char_indices().find_map(|(at, _)| {
        line.get(at..at + MARKER.len())
            .filter(|candidate| candidate.eq_ignore_ascii_case(MARKER))
            .map(|_| at + MARKER.len())
    });
    if let Some(start) = found {
        let who = line[start..].split_whitespace().next().unwrap_or("");
        if !who.is_empty() {
            return Some(Text::with("reply_ready", vec![("who", Text::plain(who))]));
        }
    }
    let sentence = line.split('.').next().unwrap_or(line);
    first_line(sentence).map(Text::Plain)
}

const GENERIC_NOTICES: [&str; 5] = [
    "needs your permission",
    "waiting for your input",
    "approval required",
    "needs your attention",
    "waiting on askuserquestion",
];

/// What the agent asks of the person, in one line, and whether it was
/// derived from an external wake prompt ([`Derived`]).
fn question(hosted: &Hosted) -> (Text, bool) {
    if let Status::Asked(question) = &hosted.status {
        if question.is_empty() {
            return (Text::key("waits_for_answer"), false);
        }
        return (
            Text::plain(question.clone()),
            asked_from_wake(hosted.agent, question),
        );
    }
    if let Some(note) = derived_of(hosted.agent, "last_notification") {
        let lower = note.text.to_lowercase();
        if GENERIC_NOTICES.iter().any(|g| lower.contains(g)) {
            let key = if str_of(hosted.agent, "state") == Some("waiting_choice") {
                "asks_to_choose"
            } else {
                "waits_for_answer"
            };
            return (Text::key(key), false);
        }
        return (Text::plain(note.text), note.external_wake);
    }
    (hosted.status.label(hosted.agent), false)
}

/// What the agent is doing or did last, in one line, and whether it was
/// derived from an external wake prompt ([`Derived`]).
fn status_line(hosted: &Hosted) -> (Text, bool) {
    derived_of(hosted.agent, "recap")
        .or_else(|| derived_of(hosted.agent, "last_response"))
        .map_or_else(
            || (hosted.status.label(hosted.agent), false),
            |line| (Text::Plain(line.text), line.external_wake),
        )
}

// ---------------------------------------------------------------- units --

#[derive(Debug, Clone, Serialize)]
pub struct Stage {
    pub name: String,
    pub owner: Option<String>,
    pub state: StageState,
    pub kind: Option<String>,
}

/// Where a unit's title comes from: decided once, from the agents as they
/// are; worded from whichever agent rows a view reads ([`View`]), so a
/// paired device's text never decides what the unit is.
#[derive(Debug, Clone)]
enum TitleSource {
    Work(String),
    Agent(usize),
}

/// Where a unit's headline comes from (see [`TitleSource`]); an index is
/// into the board's agents.
#[derive(Debug, Clone)]
enum LineSource {
    Question(usize),
    Status(usize),
    Blocked {
        stage: String,
        status: String,
        error: Option<Derived>,
    },
    WaitingForAgents,
    OwnerSays(usize),
    WaitingOn(usize),
}

impl TitleSource {
    /// The title, and whether it was derived from an external wake prompt.
    fn text(&self, agents: &[Hosted]) -> (Text, bool) {
        match self {
            Self::Work(work) => (Text::plain(work.clone()), false),
            Self::Agent(i) => {
                let hosted = &agents[*i];
                // The title's source, classified whole before a title is
                // derived.
                let external = non_empty(hosted.agent, "ai_title")
                    .or_else(|| str_of(hosted.agent, "last_prompt"))
                    .is_some_and(crate::collaboration::holds_external_wake);
                let title = non_empty(hosted.agent, "ai_title")
                    .map(Text::plain)
                    .or_else(|| str_of(hosted.agent, "last_prompt").and_then(prompt_title))
                    .unwrap_or_else(|| {
                        Text::with(
                            "kind_on_host",
                            vec![
                                ("kind", Text::plain(kind_name(hosted.kind()))),
                                ("host", Text::plain(hosted.host.alias.clone())),
                            ],
                        )
                    });
                (title, external)
            }
        }
    }
}

impl LineSource {
    /// The headline, and whether it was derived from an external wake
    /// prompt. `device`: a run's error that is one reads
    /// [`crate::collaboration::redact::PLACEHOLDER`].
    fn text(&self, agents: &[Hosted], device: bool) -> (Text, bool) {
        match self {
            Self::Question(i) => question(&agents[*i]),
            Self::Status(i) => status_line(&agents[*i]),
            Self::Blocked {
                error: Some(line), ..
            } if device && line.external_wake => (
                Text::plain(crate::collaboration::redact::PLACEHOLDER),
                false,
            ),
            Self::Blocked {
                error: Some(line), ..
            } => (Text::Plain(line.text.clone()), line.external_wake),
            Self::Blocked { stage, status, .. } => (
                Text::with(
                    "stage_is",
                    vec![
                        ("stage", Text::plain(stage.clone())),
                        ("status", Text::plain(status.clone())),
                    ],
                ),
                false,
            ),
            Self::WaitingForAgents => (Text::key("waiting_for_agents"), false),
            Self::OwnerSays(i) => {
                let h = &agents[*i];
                let (text, external) = question(h);
                (
                    Text::with(
                        "owner_says",
                        vec![("owner", Text::plain(h.owner())), ("text", text)],
                    ),
                    external,
                )
            }
            Self::WaitingOn(i) => {
                let h = &agents[*i];
                let (text, external) = status_line(h);
                (
                    Text::with(
                        "waiting_on",
                        vec![("owner", Text::plain(h.owner())), ("text", text)],
                    ),
                    external,
                )
            }
        }
    }
}

#[allow(clippy::struct_excessive_bools)] // the Mac's FleetWork flags, one each
#[derive(Debug, Clone)]
struct Unit {
    id: String,
    source: Value,
    runs: Vec<RunContext>,
    title: TitleSource,
    repo: Option<String>,
    checkout_project: Option<String>,
    lane: Lane,
    stages: Vec<Stage>,
    headline: LineSource,
    /// The headline a helper's replaced ([`attach`]): its external flag
    /// still counts.
    replaced: Option<Box<LineSource>>,
    since: Option<OffsetDateTime>,
    agents: Vec<usize>,
    helpers: Vec<usize>,
    focus: Option<usize>,
    /// The focus a view shows ([`device_headed`]): display only, never the
    /// unit's authority.
    shown_focus: ShownFocus,
    /// A blocked or failed stage of its run, with the agent on it (if
    /// any): an ordinary source the person is needed for, whatever its
    /// agents ask ([`ordinary_ask`]).
    blocked: Option<(LineSource, Option<usize>)>,
    handled_limit: bool,
    revision: String,
    last_change: Option<OffsetDateTime>,
    /// The newest last turn of its agents and helpers ([`Hosted::turn_time`]).
    last_turn: Option<OffsetDateTime>,
    orphan_helper: bool,
    probable_helper: bool,
    empty_session: bool,
}

/// Which focus a view shows of a unit ([`Unit::shown_focus`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShownFocus {
    /// Its own focus.
    Own,
    /// Another of its agents.
    Agent(usize),
    /// No session at all.
    Nobody,
}

impl ShownFocus {
    fn of(self, own: Option<usize>) -> Option<usize> {
        match self {
            Self::Own => own,
            Self::Agent(i) => Some(i),
            Self::Nobody => None,
        }
    }
}

impl Unit {
    /// When a Finished unit finished: its last turn, else (no turn known)
    /// its last change, else since. What Finished labels, orders and ages
    /// it by; not `last_change` first, which hooks refresh on agents idle
    /// for days.
    fn finished_time(&self) -> Option<OffsetDateTime> {
        self.last_turn.or(self.last_change).or(self.since)
    }

    /// The moment a card shows and its lane orders it by: when it started
    /// waiting in Your turn, its latest change in progress, when it
    /// finished in Finished.
    fn shown_time(&self) -> Option<OffsetDateTime> {
        match self.lane {
            Lane::NeedsYou => self.since,
            Lane::Running => self.last_change.or(self.since),
            Lane::Finished => self.finished_time(),
        }
    }

    fn project(&self) -> Option<&str> {
        non_empty(&self.source, "workspace").or(self.repo.as_deref())
    }

    fn project_id(&self) -> Option<&str> {
        non_empty(&self.source, "workspace")
            .or(self.checkout_project.as_deref())
            .or_else(|| (self.source["kind"] == "work").then_some(self.id.as_str()))
    }
}

fn revision(agents: &[&Hosted], run: Option<&Value>) -> String {
    let mut parts: Vec<String> = agents
        .iter()
        .map(|h| {
            let at = str_of(h.agent, "state_entered_at")
                .or_else(|| str_of(h.agent, "last_activity_at"))
                .unwrap_or("");
            format!("{}|{}|{}", h.id, str_of(h.agent, "state").unwrap_or(""), at)
        })
        .collect();
    parts.sort();
    if let Some(run) = run {
        parts.push(format!(
            "gen:{}",
            run.get("generation").and_then(Value::as_u64).unwrap_or(0)
        ));
        let mut aliases: Vec<String> = run
            .get("aliases")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(key, alias)| format!("{key}={}", str_of(alias, "status").unwrap_or("")))
            .collect();
        aliases.sort();
        parts.extend(aliases);
    }
    parts.join(";")
}

fn latest_change(agents: &[&Hosted]) -> Option<OffsetDateTime> {
    agents.iter().filter_map(|h| h.time()).max()
}

fn latest_turn(agents: &[&Hosted]) -> Option<OffsetDateTime> {
    agents.iter().filter_map(|h| h.turn_time()).max()
}

/// The moments a view of `unit` shows: since (its focus's), last change
/// and last turn. A paired device's copy (`device`) shows no moment of an
/// agent its projection removed something from ([`Hosted::hidden`]): the
/// unit's times are its other agents'. Everything a device reads that a
/// moment decides (order, age group, recent, Finished counts) uses these.
fn view_moments(
    unit: &Unit,
    agents: &[Hosted],
    device: bool,
) -> (
    Option<OffsetDateTime>,
    Option<OffsetDateTime>,
    Option<OffsetDateTime>,
) {
    let hidden = device
        && unit
            .agents
            .iter()
            .chain(&unit.helpers)
            .any(|&i| agents[i].hidden);
    if !hidden {
        return (unit.since, unit.last_change, unit.last_turn);
    }
    let ordinary: Vec<&Hosted> = unit
        .agents
        .iter()
        .chain(&unit.helpers)
        .map(|&i| &agents[i])
        .filter(|agent| !agent.hidden)
        .collect();
    (
        unit.shown_focus
            .of(unit.focus)
            .map(|i| &agents[i])
            .filter(|agent| !agent.hidden)
            .and_then(Hosted::time),
        latest_change(&ordinary),
        latest_turn(&ordinary),
    )
}

/// [`Unit::finished_time`] as a view shows it ([`view_moments`]).
fn view_finished_time(unit: &Unit, agents: &[Hosted], device: bool) -> Option<OffsetDateTime> {
    let (since, last_change, last_turn) = view_moments(unit, agents, device);
    last_turn.or(last_change).or(since)
}

fn ad_hoc_stage(hosted: &Hosted) -> Stage {
    let name = hosted
        .pane
        .and_then(|p| non_empty(p, "agent_role").or_else(|| non_empty(p, "agent_alias")))
        .map_or_else(|| kind_name(hosted.kind()), str::to_owned);
    Stage {
        name,
        owner: Some(hosted.owner()),
        state: stage_state(None, Some(&hosted.status), str_of(hosted.agent, "state")),
        kind: Some(hosted.kind().to_owned()),
    }
}

fn desired_alias_of(group: &Group, hosted: &Hosted) -> Option<String> {
    let run = group.run?;
    let desired = run.get("desired")?.as_array()?;
    if let Some(alias) = hosted.pane.and_then(|p| str_of(p, "agent_alias")) {
        if desired.iter().any(|d| str_of(d, "alias") == Some(alias)) {
            return Some(alias.to_owned());
        }
    }
    let pane_id = hosted.pane.and_then(|p| str_of(p, "pane_id"))?;
    run.get("aliases")?
        .as_object()?
        .iter()
        .find(|(_, state)| str_of(state, "pane") == Some(pane_id))
        .map(|(key, _)| key.clone())
        // Only an alias the pipeline asks for (WorkModels.desiredAgent).
        .filter(|alias| {
            desired
                .iter()
                .any(|d| str_of(d, "alias") == Some(alias.as_str()))
        })
}

#[derive(Debug, Clone, Serialize)]
struct RunContext {
    host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    terminals: Vec<String>,
}

fn run_contexts(group: &Group, participants: &[&Hosted], input: &BoardInput) -> Vec<RunContext> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut live: BTreeMap<_, Vec<&Hosted>> = BTreeMap::new();
    for agent in participants {
        let pane = agent.pane;
        live.entry((
            agent.host.alias.as_str(),
            agent.host.local,
            agent.socket(),
            pane.and_then(|p| non_empty(p, "session_id")),
            pane.and_then(|p| non_empty(p, "window_id")),
        ))
        .or_default()
        .push(agent);
    }

    // The durable pipeline Run belongs to this daemon. Stamped panes on
    // other hosts or in other windows can run the same task independently.
    let durable_window = group.run.and_then(|run| non_empty(run, "window_id"));
    let durable_key = live
        .keys()
        .copied()
        .filter(|(_, local, _, _, window)| {
            *local && durable_window.is_some() && *window == durable_window
        })
        .collect::<Vec<_>>();
    let durable_key = match durable_key.as_slice() {
        [key] => Some(*key),
        _ => input.hosts.iter().find(|host| host.local).and_then(|host| {
            group
                .run
                .map(|_| (host.alias.as_str(), true, None, None, durable_window))
        }),
    };
    if let Some(key) = durable_key {
        live.entry(key).or_default();
    }
    let recorded = input.backlog.iter().find_map(|record| {
        let id = record.get("identity")?;
        (str_of(id, "workspace_id") == Some(group.workspace.as_str())
            && str_of(id, "work_id") == Some(group.work.as_str()))
        .then(|| record.pointer("/plan/checkout"))
        .flatten()
    });
    live.into_iter()
        .map(|(key, agents)| {
            let (host, local, _, _, _) = key;
            let run = group.run.filter(|_| Some(key) == durable_key);
            let observed = agents.iter().find_map(|agent| {
                agent
                    .pane
                    .and_then(|p| non_empty(p, "current_path"))
                    .or_else(|| non_empty(agent.agent, "cwd"))
            });
            let checkout = run.and_then(|r| non_empty(r, "cwd")).or(observed);
            let start = recorded.filter(|start| {
                local && non_empty(start, "path").is_some_and(|path| Some(path) == checkout)
            });
            RunContext {
                host: host.to_owned(),
                generation: run
                    .and_then(|r| r.get("generation"))
                    .and_then(Value::as_u64),
                checkout: checkout.map(str::to_owned),
                branch: start
                    .and_then(|s| non_empty(s, "branch"))
                    .map(str::to_owned),
                terminals: agents
                    .iter()
                    .filter_map(|agent| {
                        let pane = agent.pane?;
                        let session = non_empty(pane, "session")?;
                        let window = non_empty(pane, "window_index")?;
                        let index = non_empty(pane, "pane_index")?;
                        Some(format!("{session}:{window}.{index}"))
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            }
        })
        .collect()
}

#[allow(clippy::too_many_lines)] // FleetBoard.work(for: group), rule for rule in its order
fn managed_unit(group: &Group, agents: &[Hosted], input: &BoardInput) -> Unit {
    let participants: Vec<&Hosted> = group.participants.iter().map(|i| &agents[*i]).collect();
    let run_aliases = group
        .run
        .and_then(|r| r.get("aliases"))
        .and_then(Value::as_object);
    let alias_status = |alias: &str| {
        run_aliases
            .and_then(|a| a.get(alias))
            .and_then(|s| str_of(s, "status"))
    };
    let desired_of: Vec<Option<String>> = participants
        .iter()
        .map(|p| desired_alias_of(group, p))
        .collect();
    let mut stages = Vec::new();
    let desired = group
        .run
        .and_then(|r| r.get("desired"))
        .and_then(Value::as_array)
        .filter(|d| !d.is_empty());
    if let Some(desired) = desired {
        for entry in desired {
            let alias = str_of(entry, "alias").unwrap_or("");
            let participant = participants
                .iter()
                .zip(&desired_of)
                .find(|(_, d)| d.as_deref() == Some(alias))
                .map(|(p, _)| *p);
            let name = non_empty(entry, "role").unwrap_or(alias).to_owned();
            stages.push(Stage {
                name,
                owner: participant
                    .map(Hosted::owner)
                    .or_else(|| str_of(entry, "program").map(str::to_owned)),
                state: stage_state(
                    alias_status(alias),
                    participant.map(|p| &p.status),
                    participant.and_then(|p| str_of(p.agent, "state")),
                ),
                kind: participant
                    .map(|p| p.kind().to_owned())
                    .or_else(|| str_of(entry, "program").map(str::to_owned)),
            });
        }
        for (participant, desired) in participants.iter().zip(&desired_of) {
            if desired.is_none() {
                stages.push(ad_hoc_stage(participant));
            }
        }
    } else {
        stages.extend(participants.iter().map(|p| ad_hoc_stage(p)));
    }
    let lane = lane_for(&stages);
    let attention = participants
        .iter()
        .enumerate()
        .filter(|(_, p)| p.status.needs_attention())
        .min_by_key(|(_, p)| p.status.priority())
        .map(|(i, _)| i);
    let active = participants
        .iter()
        .position(|p| p.status == Status::Working);
    let handled: HashSet<&str> = participants
        .iter()
        .zip(&desired_of)
        .filter(|(p, _)| p.status == Status::Limited { covered: true })
        .filter_map(|(_, d)| d.as_deref())
        .collect();
    let blocked = run_aliases.and_then(|aliases| {
        let mut keys: Vec<&String> = aliases.keys().collect();
        keys.sort();
        keys.into_iter()
            .find(|key| {
                matches!(alias_status(key), Some("blocked" | "failed"))
                    && !handled.contains(key.as_str())
            })
            .map(|key| {
                (
                    key.clone(),
                    aliases.get(key).cloned().unwrap_or(Value::Null),
                )
            })
    });
    // attention ?? participant(for: blocked) ?? active ?? first
    let blocked_participant = blocked.as_ref().and_then(|(key, _)| {
        desired_of
            .iter()
            .position(|d| d.as_deref() == Some(key.as_str()))
    });
    // attention ?? (blocked ? its participant : active ?? first): a blocked
    // stage with nobody on it has no focus, never another stage's agent.
    let focus = attention.or(if blocked.is_some() {
        blocked_participant
    } else {
        active.or((!participants.is_empty()).then_some(0))
    });
    let blocked_line = blocked.as_ref().map(|(key, state)| {
        (
            LineSource::Blocked {
                stage: key.clone(),
                status: str_of(state, "status").unwrap_or("").to_owned(),
                error: str_of(state, "error").and_then(Derived::first_line),
            },
            blocked_participant.map(|i| group.participants[i]),
        )
    });
    let headline = if let Some(i) = attention {
        LineSource::Question(group.participants[i])
    } else if let Some((key, state)) = &blocked {
        LineSource::Blocked {
            stage: key.clone(),
            status: str_of(state, "status").unwrap_or("").to_owned(),
            error: str_of(state, "error").and_then(Derived::first_line),
        }
    } else if let Some(i) = focus {
        LineSource::Status(group.participants[i])
    } else {
        LineSource::WaitingForAgents
    };
    let run_cwd = group.run.and_then(|run| non_empty(run, "cwd"));
    let checkout = run_cwd
        .zip(input.hosts.iter().find(|host| host.local))
        .map(|(path, host)| checkout_project(host, path))
        .or_else(|| {
            participants.iter().find_map(|p| {
                let path = p.pane.and_then(|pane| non_empty(pane, "current_path"))?;
                Some(checkout_project(p.host, path))
            })
        })
        .or_else(|| participants.iter().find_map(|p| p.checkout()));
    Unit {
        id: format!("work:{}/{}", group.workspace, group.work),
        source: json!({"kind": "work", "workspace": group.workspace, "work": group.work}),
        runs: run_contexts(group, &participants, input),
        title: TitleSource::Work(group.work.clone()),
        repo: run_cwd
            .or_else(|| checkout.as_ref().map(|(path, _)| *path))
            .and_then(repo_name),
        checkout_project: checkout.map(|(_, key)| key),
        lane,
        stages,
        headline,
        replaced: None,
        // A stage that stopped with nobody on it waits since it stopped.
        since: focus.and_then(|i| participants[i].time()).or_else(|| {
            let (_, state) = blocked.as_ref().filter(|_| focus.is_none())?;
            parse_time(str_of(state, "updated_at"))
        }),
        agents: group.participants.clone(),
        helpers: Vec::new(),
        focus: focus.map(|i| group.participants[i]),
        handled_limit: participants
            .iter()
            .any(|p| p.status == Status::Limited { covered: true }),
        revision: revision(&participants, group.run),
        last_change: latest_change(&participants),
        last_turn: latest_turn(&participants),
        orphan_helper: false,
        probable_helper: false,
        empty_session: false,
        shown_focus: ShownFocus::Own,
        blocked: blocked_line,
    }
}

fn solo_unit(index: usize, agents: &[Hosted]) -> Unit {
    let hosted = &agents[index];
    let stage = Stage {
        name: kind_name(hosted.kind()),
        owner: Some(hosted.owner()),
        state: stage_state(None, Some(&hosted.status), str_of(hosted.agent, "state")),
        kind: Some(hosted.kind().to_owned()),
    };
    let lane = lane_for(std::slice::from_ref(&stage));
    let headline = if hosted.status.needs_attention() {
        LineSource::Question(index)
    } else {
        LineSource::Status(index)
    };
    let title = TitleSource::Agent(index);
    let checkout = hosted.checkout();
    Unit {
        id: format!("agent:{}:{}", hosted.host.alias, hosted.session()),
        source: json!({"kind": "agent", "host": hosted.host.alias, "session_id": hosted.session()}),
        runs: Vec::new(),
        title,
        repo: checkout.as_ref().and_then(|(path, _)| repo_name(path)),
        checkout_project: checkout.map(|(_, key)| key),
        lane,
        stages: vec![stage],
        headline,
        replaced: None,
        since: hosted.time(),
        agents: vec![index],
        helpers: Vec::new(),
        focus: Some(index),
        handled_limit: hosted.status == Status::Limited { covered: true },
        revision: revision(&[hosted], None),
        last_change: hosted.time(),
        last_turn: hosted.turn_time(),
        orphan_helper: false,
        probable_helper: false,
        empty_session: false,
        shown_focus: ShownFocus::Own,
        blocked: None,
    }
}

// -------------------------------------------------------------- helpers --

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperRequest {
    pub session_id: Option<String>,
    pub label: Option<String>,
    pub confirmed: bool,
}

/// Whether a prompt is another agent's request this session took
/// (`FleetBoard.helperRequest`).
pub fn helper_request(prompt: &str) -> Option<HelperRequest> {
    let text = prompt.trim_start();
    if text.starts_with("[tend] Claimed;") {
        let start = text.find("--- peer request ---\n")? + "--- peer request ---\n".len();
        let end = text[start..].find("\n--- end peer request ---")? + start;
        let record: Value = serde_json::from_str(&text[start..end]).ok()?;
        let from = record.get("from")?;
        let session_id = str_of(from, "agent_session_id").map(str::to_owned);
        let label = str_of(from, "label").map(str::to_owned);
        if session_id.is_none() && label.is_none() {
            return None;
        }
        return Some(HelperRequest {
            session_id,
            label,
            confirmed: true,
        });
    }
    let line = text.lines().next().unwrap_or("");
    if line.starts_with("[tend:req_") || line.starts_with("[tend:xreq_") {
        if line.contains("Completed reply") || line.contains("replies are ready") {
            return None;
        }
        for marker in ["representing ", " from "] {
            if let Some(at) = line.find(marker) {
                let token = line[at + marker.len()..]
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                let token = token.trim_matches(|c| ",.;()".contains(c));
                if token.contains("@%") {
                    return Some(HelperRequest {
                        session_id: None,
                        label: Some(token.to_owned()),
                        confirmed: true,
                    });
                }
            }
        }
        return None;
    }
    if line.starts_with('[') {
        return None;
    }
    // A request handed over by typing its id into the agent.
    let handed = regex_lite_handover(line)?;
    Some(HelperRequest {
        session_id: None,
        label: Some(format!("agent@%{handed}")),
        confirmed: false,
    })
}

/// `(tend msg accept|tend_inbox(request_id="?)\s*(x?req_<hex8+>_<hex+>|x?dispatch-<hex8+>)` plus a
/// pane token `%N` not glued to letters or hex: the pane number.
fn regex_lite_handover(line: &str) -> Option<String> {
    let accept = [
        "tend msg accept",
        "tend_inbox(request_id=\"",
        "tend_inbox(request_id=",
    ]
    .iter()
    .find_map(|marker| line.find(marker).map(|at| &line[at + marker.len()..]))?;
    let accept = accept.trim_start();
    if let Some(uuid) = accept
        .strip_prefix("dispatch-")
        .or_else(|| accept.strip_prefix("xdispatch-"))
    {
        // `dispatch-<uuid>` / `xdispatch-<uuid>-x`: at least the uuid's
        // first group.
        let first: String = uuid.chars().take_while(char::is_ascii_hexdigit).collect();
        if first.len() < 8 {
            return None;
        }
    } else {
        let id = accept
            .strip_prefix("req_")
            .or_else(|| accept.strip_prefix("xreq_"))?;
        let (first, rest) = id.split_once('_')?;
        let second: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
        if first.len() < 8 || !first.chars().all(|c| c.is_ascii_hexdigit()) || second.is_empty() {
            return None;
        }
    }
    let bytes: Vec<char> = line.chars().collect();
    for (i, c) in bytes.iter().enumerate() {
        if *c != '%' {
            continue;
        }
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let digits: String = bytes[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        let next = bytes.get(i + 1 + digits.len());
        if next.is_some_and(char::is_ascii_hexdigit) {
            continue;
        }
        return Some(digits);
    }
    None
}

/// `host|socket|pane` from a pane the scan resolved (or `pane` on that
/// pane's server), never from the agent's own unverified pane fields.
fn resolved_pane_key(h: &Hosted, pane: Option<&str>) -> Option<String> {
    let resolved = h.pane?;
    let socket = str_of(resolved, "socket").unwrap_or("");
    let pane = pane.or_else(|| str_of(resolved, "pane_id"))?;
    Some(format!("{}|{socket}|{pane}", h.host.alias))
}

struct HelperIndex {
    parent: HashMap<usize, usize>,
    helpers: HashSet<usize>,
}

impl HelperIndex {
    fn new(agents: &[Hosted]) -> Self {
        let mut by_session: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_pane: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, h) in agents.iter().enumerate() {
            by_session.entry(h.session()).or_default().push(i);
            if let Some(key) = resolved_pane_key(h, None) {
                by_pane.entry(key).or_default().push(i);
            }
        }
        let mut index = HelperIndex {
            parent: HashMap::new(),
            helpers: HashSet::new(),
        };
        for (i, h) in agents.iter().enumerate() {
            let Some(request) = str_of(h.agent, "last_prompt").and_then(helper_request) else {
                continue;
            };
            if !request.confirmed {
                continue;
            }
            index.helpers.insert(i);
            let candidates: Vec<usize> = if let Some(session) = &request.session_id {
                by_session
                    .get(session.as_str())
                    .cloned()
                    .unwrap_or_default()
            } else if let (Some(label), Some(key)) = (
                &request.label,
                // A label names a pane on the helper's own server: only a
                // helper whose pane the scan resolved can be placed.
                request
                    .label
                    .as_deref()
                    .and_then(|label| label.rsplit_once('@'))
                    .and_then(|(_, pane)| resolved_pane_key(h, Some(pane))),
            ) {
                let _ = label;
                by_pane.get(&key).cloned().unwrap_or_default()
            } else {
                Vec::new()
            };
            let others: Vec<usize> = candidates.into_iter().filter(|c| *c != i).collect();
            if others.len() == 1 {
                index.parent.insert(i, others[0]);
            }
        }
        index
    }

    /// The top of a helper chain: the first ancestor with no parent; none
    /// for a loop or an agent that helps no one found.
    /// Every agent's root: the first ancestor with no parent, or none for
    /// an agent that helps no one found or whose chain loops. Each chain is
    /// walked once (`FleetBoard` memoizes the same way).
    fn roots(&self, count: usize) -> Vec<Option<usize>> {
        let mut done = vec![false; count];
        let mut on_path = vec![false; count];
        let mut out = vec![None; count];
        for start in 0..count {
            if done[start] {
                continue;
            }
            let mut path = Vec::new();
            let mut current = start;
            let top = loop {
                if done[current] {
                    break if self.parent.contains_key(&current) {
                        out[current]
                    } else {
                        Some(current)
                    };
                }
                if on_path[current] {
                    break None;
                }
                on_path[current] = true;
                path.push(current);
                match self.parent.get(&current) {
                    None => break Some(current),
                    Some(next) => current = *next,
                }
            };
            for node in path {
                out[node] = if self.parent.contains_key(&node) {
                    top
                } else {
                    None
                };
                done[node] = true;
            }
        }
        out
    }
}

fn attach(unit: &mut Unit, helpers: &[usize], agents: &[Hosted]) {
    if helpers.is_empty() {
        return;
    }
    unit.helpers = helpers.to_vec();
    let refs: Vec<&Hosted> = helpers.iter().map(|i| &agents[*i]).collect();
    unit.revision = format!("{};{}", unit.revision, revision(&refs, None));
    unit.last_change = unit.last_change.max(latest_change(&refs));
    unit.last_turn = unit.last_turn.max(latest_turn(&refs));
    unit.handled_limit |= refs
        .iter()
        .any(|h| h.status == Status::Limited { covered: true });
    if unit.lane != Lane::NeedsYou {
        let asking = helpers
            .iter()
            .filter(|i| agents[**i].status.needs_attention())
            .min_by_key(|i| agents[**i].status.priority());
        if let Some(i) = asking {
            let h = &agents[*i];
            unit.lane = Lane::NeedsYou;
            unit.focus = Some(*i);
            let earlier = std::mem::replace(&mut unit.headline, LineSource::OwnerSays(*i));
            unit.replaced = Some(Box::new(earlier));
            unit.since = h.time();
            return;
        }
    }
    if unit.lane == Lane::Finished {
        let running = helpers.iter().find(|i| {
            let h = &agents[**i];
            stage_state(None, Some(&h.status), str_of(h.agent, "state")) == StageState::Running
        });
        if let Some(i) = running {
            let h = &agents[*i];
            unit.lane = Lane::Running;
            let earlier = std::mem::replace(&mut unit.headline, LineSource::WaitingOn(*i));
            unit.replaced = Some(Box::new(earlier));
            unit.since = h.time();
        }
    }
}

fn is_empty_agent(agent: &Value) -> bool {
    ["last_prompt", "last_response", "recap"]
        .iter()
        .all(|key| non_empty(agent, key).is_none())
}

// --------------------------------------------------------------- review --

/// Home's reviewed mark for a unit: the same key the Mac records
/// (`FleetReview.reviewKey`), so a mark made in either is seen in both.
pub fn review_key(id: &str, revision: &str) -> String {
    let digest = Sha256::digest(format!("{id}\n{revision}").as_bytes());
    let mut key = String::with_capacity(5 + 64);
    key.push_str("home:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(key, "{byte:02x}");
    }
    key
}

/// Whether a person asked for this unit's work (`isRequestedByPerson`):
/// only those count toward Review.
fn requested_by_person(unit: &Unit, agents: &[Hosted]) -> bool {
    if unit.probable_helper || unit.orphan_helper || unit.empty_session {
        return false;
    }
    let focus = unit.focus.map(|i| &agents[i]);
    match focus.and_then(|h| str_of(h.agent, "last_prompt_origin")) {
        Some("person_via_tend") => return true,
        Some("peer" | "automation" | "tend") => return false,
        _ => {}
    }
    if unit.source.get("kind").and_then(Value::as_str) == Some("work") {
        return true;
    }
    let prompt = focus
        .and_then(|h| non_empty(h.agent, "last_prompt"))
        .unwrap_or("");
    !prompt.is_empty()
        && ![
            "[tend",
            "<task-notification>",
            "[Cross-session",
            "[Request interrupted",
        ]
        .iter()
        .any(|p| prompt.starts_with(p))
}

// ------------------------------------------------------------ decisions --

const TEND_SERVICES: [&str; 4] = [
    "tend:peer-recovery",
    "muxa:peer-recovery",
    "tend:reply-wake",
    "muxa:reply-wake",
];

#[allow(clippy::struct_excessive_bools)] // facts read from the queue, each its own
struct Decision {
    id: String,
    authority: String,
    host: String,
    local: bool,
    system: bool,
    since: Option<OffsetDateTime>,
    repo: Option<String>,
    project: Option<String>,
    project_id: Option<String>,
    entry: Value,
    actionable: bool,
    /// Declared FYI (`collaboration/fyi.rs`): information, not a decision.
    /// Never counted as Your turn; listed in its own lane until seen.
    fyi: bool,
    /// The asking agent as the board lists it (its pane and socket), when
    /// it is listed.
    asker: Option<Value>,
}

fn queue_actionable(entry: &Value, section: &Value) -> bool {
    if section["local"] == true {
        return true;
    }
    section["control"] == true
        && match str_of(entry, "kind") {
            Some("review") => section["decides_reviews"] == true,
            Some("human_request") => {
                str_of(entry, "from_session_id")
                    != Some(crate::collaboration::start_failed::START_FAILED_SESSION)
                    || section["recovers_starts"] == true
            }
            _ => false,
        }
}

#[allow(clippy::too_many_lines)] // Two queue entry types share the same relay reconciliation.
fn decisions(input: &BoardInput, agents: &[Hosted]) -> Vec<Decision> {
    let mut positions: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Decision> = Vec::new();
    for section in &input.decisions {
        let host = str_of(section, "alias").unwrap_or("").to_owned();
        let local = section
            .get("local")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let items = section
            .pointer("/queue/items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for mut item in items {
            let actionable = queue_actionable(&item, section);
            let (id, since, system) = match str_of(&item, "kind") {
                Some("human_request") => (
                    format!("human:{host}:{}", str_of(&item, "request_id").unwrap_or("")),
                    parse_time(str_of(&item, "created_at")),
                    item.get("system").and_then(Value::as_bool) == Some(true)
                        || str_of(&item, "from_session_id")
                            .is_some_and(|s| TEND_SERVICES.contains(&s)),
                ),
                // Review ids are per host: another host's item is keyed by
                // that host too, so one id on two hosts is two items.
                Some("review") if local => (
                    format!("review:{}", str_of(&item, "id").unwrap_or("")),
                    parse_time(str_of(&item, "requested_at")),
                    false,
                ),
                Some("review") => (
                    format!("review:{host}:{}", str_of(&item, "id").unwrap_or("")),
                    parse_time(str_of(&item, "requested_at")),
                    false,
                ),
                // Waiting agents are units already.
                _ => continue,
            };
            let node = input
                .hosts
                .iter()
                .find(|h| h.alias == host)
                .and_then(|h| h.node_id.as_deref())
                .unwrap_or(&host);
            let kind = str_of(&item, "kind").unwrap_or_default();
            let item_id = str_of(&item, if kind == "review" { "id" } else { "request_id" })
                .unwrap_or_default();
            let authority = format!("{kind}:{node}:{item_id}");
            if let Some(position) = positions.get(&authority) {
                let prior = &out[*position];
                if (item["generation"].as_u64(), actionable)
                    <= (prior.entry["generation"].as_u64(), prior.actionable)
                {
                    continue;
                }
            }
            // The asker: who filed the question, or the session a result
            // is about (FleetDecision.askerSessionID).
            let asker = match str_of(&item, "kind") {
                Some("review") => item
                    .get("target")
                    .filter(|t| str_of(t, "kind") == Some("session"))
                    .and_then(|t| str_of(t, "session_id")),
                _ => str_of(&item, "from_session_id"),
            };
            let asking = asker.and_then(|session| {
                agents
                    .iter()
                    .find(|h| h.host.alias == host && h.session() == session)
            });
            let checkout = asking.and_then(Hosted::checkout);
            let repo = checkout.as_ref().and_then(|(path, _)| repo_name(path));
            let project = match kind {
                "review" => item
                    .get("target")
                    .filter(|target| str_of(target, "kind") == Some("work"))
                    .and_then(|target| non_empty(target, "workspace")),
                _ => non_empty(&item, "work_id").and_then(|_| non_empty(&item, "workspace_id")),
            };
            let project = project.map(str::to_owned).or_else(|| {
                asking
                    .and_then(Hosted::work_identity)
                    .map(|(workspace, _)| workspace)
            });
            let project_id = project.clone().or_else(|| checkout.map(|(_, key)| key));
            let project = project.or_else(|| repo.clone());
            let asker = asking.map(Hosted::reference);
            // Only what the asker declared; an older tendd sends no
            // `attention`, and has no FYI.
            let fyi = str_of(&item, "kind") == Some("human_request")
                && str_of(&item, "attention") == Some("fyi")
                && item.get("unanswerable").is_none();
            if (local || section["node_id"].as_str() == Some(node))
                && section["outside"] == true
                && actionable
                && !system
                && !fyi
                && item["kind"] == "human_request"
                && !item["unanswerable"].is_object()
                && item["generation"].is_u64()
            {
                item["can_wait_outside"] = json!(true);
            }
            let decision = Decision {
                id,
                authority: authority.clone(),
                host: host.clone(),
                local,
                system,
                since,
                repo,
                project,
                project_id,
                entry: item,
                actionable,
                fyi,
                asker,
            };
            if let Some(position) = positions.get(&authority) {
                out[*position] = decision;
            } else {
                positions.insert(authority, out.len());
                out.push(decision);
            }
        }
    }
    // Agents' questions and results first, tend's own after.
    out.sort_by_key(|d| d.system);
    out
}

// ---------------------------------------------------------------- board --

fn waiting_entries(input: &BoardInput) -> HashMap<(&str, &str), &Value> {
    waiting_entries_where(input, |_| true)
}

/// [`waiting_entries`] of the hosts whose queue a paired device's board
/// reads: a section marked `device_unreadable` (an older Fleet host, whose
/// queue only the operator's board reads) is left out.
fn device_read_waiting(input: &BoardInput) -> HashMap<(&str, &str), &Value> {
    waiting_entries_where(input, |section| section["device_unreadable"] != true)
}

fn waiting_entries_where(
    input: &BoardInput,
    keep: impl Fn(&Value) -> bool,
) -> HashMap<(&str, &str), &Value> {
    input
        .decisions
        .iter()
        .filter(|section| keep(section))
        .filter_map(|section| {
            Some((
                str_of(section, "alias")?,
                section.pointer("/queue/items")?.as_array()?,
            ))
        })
        .flat_map(|(host, items)| {
            items.iter().filter_map(move |item| {
                let session = str_of(item, "session_id")?;
                (str_of(item, "kind") == Some("agent_waiting")).then_some(((host, session), item))
            })
        })
        .collect()
}

/// A Your turn unit as `view` words it; `waiting` is the board's own (it
/// decides `has_provider_approval`), `shown` the view's (it gives the
/// `scoped_waiting` payload).
#[allow(clippy::too_many_arguments)]
fn turn_unit(
    unit: &Unit,
    agents: &[Hosted],
    view: &View,
    reviewed: Option<&HashSet<String>>,
    now: OffsetDateTime,
    approvals: &HashMap<&str, &Vec<Value>>,
    waiting: &HashMap<(&str, &str), &Value>,
    shown: &HashMap<(&str, &str), &Value>,
    approvals_seen: &HashMap<(&str, &str), &Value>,
) -> Option<Value> {
    let live = |agent: &Hosted| {
        agent.host.local || matches!(agent.host.state.as_str(), "online" | "degraded")
    };
    let focus = unit.focus.map(|i| &agents[i]);
    if focus.is_some_and(|agent| !live(agent)) && !unit.agents.iter().any(|&i| live(&agents[i])) {
        return None;
    }
    let mut item = unit_json(unit, agents, view, reviewed, now, approvals);
    // A remote approval still categorizes the unit. Actionable card
    // details stay in the existing local-only provider_approvals field. A
    // device's copy counts only the approvals a device gets: one naming an
    // external row is never visible there, not even as being there.
    let has_approval = unit.agents.iter().chain(&unit.helpers).any(|&i| {
        let agent = &agents[i];
        waiting
            .get(&(agent.host.alias.as_str(), agent.session()))
            .and_then(|entry| entry["provider_approvals"].as_array())
            .is_some_and(|cards| {
                cards
                    .iter()
                    .any(|card| !view.device || !approval_names_external(card))
            })
    });
    if has_approval {
        item["has_provider_approval"] = json!(true);
    }
    // Whether an approval a device gets is there, on a host whose queue a
    // device's board reads (an older Fleet host's it never reads, so both
    // boards leave those out): in the unit's revision, so a first approval
    // wakes a mark.
    let visible = unit.agents.iter().chain(&unit.helpers).any(|&i| {
        let agent = &agents[i];
        approvals_seen
            .get(&(agent.host.alias.as_str(), agent.session()))
            .and_then(|entry| entry["provider_approvals"].as_array())
            .is_some_and(|cards| cards.iter().any(|card| !approval_names_external(card)))
    });
    if let Some(sources) = item[REVISION_SOURCES].as_array_mut() {
        sources.push(json!(["approval", visible]));
    }
    if !view.device {
        let count: usize = unit
            .agents
            .iter()
            .chain(&unit.helpers)
            .filter_map(|&i| {
                let agent = &agents[i];
                approvals_seen.get(&(agent.host.alias.as_str(), agent.session()))
            })
            .filter_map(|entry| entry["provider_approvals"].as_array())
            .map(Vec::len)
            .sum();
        item[OWNER_SOURCES] = json!(["approvals", count]);
    }
    if external_ask(unit, agents, waiting) {
        item["external"] = Value::Bool(true);
    }
    let shown_focus = unit.shown_focus.of(unit.focus).map(|i| &agents[i]);
    if let Some(entry) =
        shown_focus.and_then(|agent| shown.get(&(agent.host.alias.as_str(), agent.session())))
    {
        item["scoped_waiting"] = (*entry).clone();
    }
    Some(item)
}

/// Only a standalone pane whose exact question episode was recorded when
/// the ask was filed. Work, additional stages and permissions have their
/// own actions. Ambiguous or legacy evidence leaves both cards visible.
fn matching_question<'a>(unit: &Value, questions: &'a [Decision]) -> Option<&'a Decision> {
    let wait = unit.get("scoped_waiting")?;
    let pane = non_empty(wait, "pane")?;
    let socket = non_empty(wait, "tmux_socket")?;
    let session = non_empty(wait, "session_id")?;
    let since = parse_time(str_of(wait, "since"))?;
    let focus = &unit["focus"];
    if unit["source"]["kind"] != "agent"
        || unit["has_provider_approval"] == true
        || unit["needs_account"] == true
        || wait["state"] != "idle"
        || focus["state"] != "idle"
        || focus["session_id"] != session
        || focus["pane"] != pane
        || focus["socket"] != socket
        || unit["agents"].as_array()?.len() != 1
        || !unit["helpers"].as_array()?.is_empty()
    {
        return None;
    }
    let mut matches = questions.iter().filter(|q| {
        !q.fyi
            && !q.system
            && focus["host"] == q.host
            && q.entry["kind"] == "human_request"
            && !q.entry["unanswerable"].is_object()
            && q.entry["from_session_id"] == session
            && q.entry["from_pane"] == pane
            && q.entry["from_socket"] == socket
            && parse_time(str_of(&q.entry, "source_wait_since")) == Some(since)
    });
    let question = matches.next()?;
    matches.next().is_none().then_some(question)
}

/// Whether a unit's headline in Your turn is a question cut from one of
/// tend's external wake prompts (an agent asked by an external
/// participant's update).
fn asks_from_wake(unit: &Unit, agents: &[Hosted]) -> bool {
    unit.lane == Lane::NeedsYou
        && match &unit.headline {
            LineSource::Question(i) | LineSource::OwnerSays(i) => wake_asked(&agents[*i]),
            _ => false,
        }
}

fn wake_asked(agent: &Hosted) -> bool {
    matches!(&agent.status, Status::Asked(question) if asked_from_wake(agent.agent, question))
}

/// The unit's agent (its own or a folded helper) that independently needs
/// the person for something not external, the most urgent first: a status
/// that needs attention other than a question cut from an external wake
/// prompt, or a provider approval whose tool and input name nothing
/// external ([`crate::provider_approval::names_external`]).
///
/// `waiting`: the board's own waiting cards by host and session, whose
/// provider approvals are read as they are (any host's).
fn ordinary_ask(
    unit: &Unit,
    agents: &[Hosted],
    waiting: &HashMap<(&str, &str), &Value>,
) -> Option<usize> {
    unit.agents
        .iter()
        .chain(&unit.helpers)
        .copied()
        .filter(|i| {
            let agent = &agents[*i];
            let asks = agent.status.needs_attention() && !wake_asked(agent);
            let approves = waiting
                .get(&(agent.host.alias.as_str(), agent.session()))
                .and_then(|entry| entry["provider_approvals"].as_array())
                .is_some_and(|cards| cards.iter().any(|card| !approval_names_external(card)));
            asks || approves
        })
        .min_by_key(|i| agents[*i].status.priority())
}

/// Whether a provider approval card names an external row
/// ([`crate::provider_approval::names_external`]): a paired device never
/// gets it. A card that does not parse names nothing.
fn approval_names_external(card: &Value) -> bool {
    serde_json::from_value::<crate::provider_approval::Card>(card.clone())
        .is_ok_and(|card| crate::provider_approval::names_external(&card))
}

/// Whether a unit is in Your turn only for external participants: its
/// headline is a question cut from an external wake prompt
/// ([`asks_from_wake`]) and nothing else in it needs the person
/// ([`ordinary_ask`]). Such a unit is an external item
/// ([`is_external_item`], `external` on the unit), which a paired device's
/// board leaves out and a snooze never counts. A unit with an ordinary
/// source too stays on a device, headed by that source
/// ([`device_headed`]).
fn external_ask(unit: &Unit, agents: &[Hosted], waiting: &HashMap<(&str, &str), &Value>) -> bool {
    asks_from_wake(unit, agents)
        && unit.blocked.is_none()
        && ordinary_ask(unit, agents, waiting).is_none()
}

/// A unit as a paired device's Your turn shows it: when its headline is a
/// question cut from an external wake prompt but something ordinary in it
/// needs the person too, headed and shown focused on that ordinary source
/// (its id, authority, lane, place and keys unchanged); `None` when only external
/// participants need it; as it is otherwise.
fn device_headed<'u>(
    unit: &'u Unit,
    agents: &[Hosted],
    waiting: &HashMap<(&str, &str), &Value>,
) -> Option<std::borrow::Cow<'u, Unit>> {
    if !asks_from_wake(unit, agents) {
        return Some(std::borrow::Cow::Borrowed(unit));
    }
    let mut shown = unit.clone();
    if let Some(i) = ordinary_ask(unit, agents, waiting) {
        shown.shown_focus = ShownFocus::Agent(i);
        shown.headline = LineSource::OwnerSays(i);
    } else {
        // A blocked or failed stage, which needs the person whatever the
        // agents ask.
        let (line, on) = unit.blocked.clone()?;
        // The stage's own agent, else no session at all: never the
        // agent external participants asked.
        shown.shown_focus = on.map_or(ShownFocus::Nobody, ShownFocus::Agent);
        shown.headline = line;
    }
    shown.replaced = None;
    Some(std::borrow::Cow::Owned(shown))
}

/// An agent reference's fields a client renders (and a paired device
/// receives, `devices::operate`): a unit's revisions cover these of its
/// focus, agents and helpers, never a pane or socket.
#[cfg(feature = "dashboard")]
pub(crate) const AGENT_REF_FIELDS: &[&str] = &[
    "host",
    "local",
    "session_id",
    "kind",
    "name",
    "owner",
    "state",
    "status",
    "needs_attention",
    "state_entered_at",
];

/// A rendered unit's field (server-side only, taken out with its keys:
/// [`attach_unit_keys`]): each agent's and folded helper's ask as the
/// view words it, which the unit's revision covers with the card.
pub(crate) const REVISION_SOURCES: &str = "revision_sources";

/// A rendered unit's field on the operator's copy only (server-side, taken
/// out with [`REVISION_SOURCES`]): what the operator's revision covers
/// beyond the card, the number of provider approvals on every host whose
/// queue both boards read, external ones included.
pub(crate) const OWNER_SOURCES: &str = "owner_sources";

/// Who reads a rendering of the board: its queue sections and agent rows,
/// for text only. Every unit, its lane, its focus and which cards it holds
/// come from the board's own input and agents ([`BoardDraft`]), whatever
/// the view; the view only words them. `device`: a paired device's, whose
/// input is read without external cards and with agent rows as a device
/// reads them ([`BoardDraft::finish_for_device`]).
struct View<'v, 'a> {
    input: &'v BoardInput,
    agents: &'v [Hosted<'a>],
    device: bool,
}

/// What each agent and folded helper of `unit` needs the person for, as
/// `view` words it from its own rows, and a blocked or failed stage's
/// line ([`REVISION_SOURCES`]).
fn revision_sources(unit: &Unit, view: &View) -> Vec<Value> {
    let words = view.agents;
    // What each agent and folded helper needs the person for, as this view
    // words it from its own rows (server-side, for the unit's revision:
    // [`unit_keys`]): a device's rows never hold an external wake prompt.
    unit.agents
        .iter()
        .chain(&unit.helpers)
        .map(|&i| {
            let shown = &words[i];
            let ask = if shown.status.needs_attention() {
                json!([format!("{:?}", shown.status), question(shown).0])
            } else {
                Value::Null
            };
            json!([shown.host.alias, shown.session(), ask])
        })
        .chain(unit.blocked.as_ref().map(|(line, _)| {
            // A blocked or failed stage's line (its error) as this view
            // reads it, whether or not it heads the card.
            let text = line.text(words, view.device).0;
            let place = match line {
                LineSource::Blocked { stage, status, .. } => json!([stage, status]),
                _ => Value::Null,
            };
            json!(["blocked", place, text])
        }))
        .collect()
}

#[allow(clippy::too_many_lines)] // one card, field by field (FleetWork)
fn unit_json(
    unit: &Unit,
    agents: &[Hosted],
    view: &View,
    reviewed: Option<&HashSet<String>>,
    now: OffsetDateTime,
    approvals: &HashMap<&str, &Vec<Value>>,
) -> Value {
    let words = view.agents;
    let provider_approvals: Vec<&Value> = unit
        .agents
        .iter()
        .chain(&unit.helpers)
        .map(|i| &agents[*i])
        .filter(|agent| agent.host.local)
        .filter_map(|agent| approvals.get(agent.session()))
        .flat_map(|cards| cards.iter())
        .collect();
    let (title, title_external) = unit.title.text(words);
    let (headline, headline_external) = unit.headline.text(words, view.device);
    let external_text = title_external
        || headline_external
        || unit
            .replaced
            .as_ref()
            .is_some_and(|earlier| earlier.text(words, view.device).1);
    let key = review_key(&unit.id, &unit.revision);
    let mut host_aliases: Vec<String> = Vec::new();
    let mut kinds: Vec<String> = Vec::new();
    let mut programs = HashSet::new();
    for i in unit.agents.iter().chain(&unit.helpers) {
        let h = &agents[*i];
        if !host_aliases.contains(&h.host.alias) {
            host_aliases.push(h.host.alias.clone());
        }
    }
    host_aliases.sort();
    // The marks of the stages, planned ones included, in stage order
    // (FleetWork.agentKinds): a helper does not add a mark.
    for kind in unit.stages.iter().filter_map(|stage| stage.kind.as_deref()) {
        if programs.insert(program_of(kind)) {
            kinds.push(kind.to_owned());
        }
    }
    let is_reviewed = unit.lane == Lane::Finished && reviewed.is_some_and(|set| set.contains(&key));
    let requested = requested_by_person(unit, agents);
    let review = if unit.lane == Lane::Finished && requested && !is_reviewed {
        review_detail(unit, words)
    } else {
        Value::Null
    };
    // The focus a view shows; the unit's authority is always its own.
    let shown_focus = unit.shown_focus.of(unit.focus);
    let needs_account = unit.lane == Lane::NeedsYou
        && shown_focus
            .is_some_and(|i| matches!(agents[i].status, Status::Limited { covered: false }));
    let authority = unit.focus.map(|i| {
        let agent = &agents[i];
        let node = agent.host.node_id.as_deref().unwrap_or(&agent.host.alias);
        if unit.id.starts_with("work:") {
            unit.id.clone()
        } else {
            format!("agent:{node}:{}", agent.session())
        }
    });
    let reference = |i: usize| {
        let mut row = words[i].reference();
        if view.device && agents[i].hidden {
            row["state_entered_at"] = Value::Null;
        }
        row
    };
    let (since, last_change, last_turn) = view_moments(unit, agents, view.device);
    let finished = last_turn.or(last_change).or(since);
    let shown = match unit.lane {
        Lane::NeedsYou => since,
        Lane::Running => last_change.or(since),
        Lane::Finished => finished,
    };
    let sources = revision_sources(unit, view);
    let mut out = json!({
        "type": "unit",
        REVISION_SOURCES: sources,
        "needs_account": needs_account,
        "authority": authority,
        "provider_approvals": provider_approvals,
        "id": unit.id,
        "source": unit.source,
        "runs": unit.runs,
        "title": title,
        "repo": unit.repo,
        "project": unit.project(),
        "project_id": unit.project_id(),
        "lane": unit.lane,
        "stages": unit.stages,
        "headline": headline,
        "since": format_time(since),
        "last_change": format_time(last_change),
        "shown_time": format_time(shown),
        "agents": unit.agents.iter().map(|i| reference(*i)).collect::<Vec<_>>(),
        "helpers": unit.helpers.iter().map(|i| reference(*i)).collect::<Vec<_>>(),
        "focus": shown_focus.map(reference),
        // The unit's own host (its focus's, else its first), whatever focus
        // a view shows: what a snooze groups its events by.
        "host": unit
            .focus
            .map(|i| agents[i].host.alias.clone())
            .or_else(|| host_aliases.first().cloned()),
        "host_aliases": host_aliases,
        "agent_kinds": kinds,
        "handled_limit": unit.handled_limit,
        "orphan_helper": unit.orphan_helper,
        "probable_helper": unit.probable_helper,
        "empty_session": unit.empty_session,
        // By the last turn, not the last state change.
        "last_turn": format_time(last_turn),
        "age_group": (unit.lane == Lane::Finished).then(|| AgeGroup::of(finished, now).as_str()),
        "recent": unit.lane != Lane::Finished || AgeGroup::of(finished, now) == AgeGroup::Recent,
        "revision": unit.revision,
        "review_key": key,
        "reviewed": is_reviewed,
        "requested_by_person": requested,
        "review": review,
    });
    // Present only when set: the title or headline was derived from an
    // external wake prompt, a flag that travels with the derived text (a
    // Looks Good record keeps it on its summary).
    if external_text {
        out["external_text"] = Value::Bool(true);
    }
    out
}

/// The "asked" digest's length (`FleetBoard.reviewAsked`).
const REVIEW_ASKED_CHARS: usize = 600;
/// Longest result the board carries per result to review; the pane has the
/// rest.
const REVIEW_RESULT_CHARS: usize = 4000;

/// What Review shows for a result still to review (`FleetReviewDetail`):
/// what the person asked and what came back, the agent's last response,
/// else its recap. Only on finished units the person asked for and has not
/// reviewed, so the board stays small.
fn review_detail(unit: &Unit, agents: &[Hosted]) -> Value {
    let Some(agent) = unit.focus.map(|i| agents[i].agent) else {
        return Value::Null;
    };
    let asked = non_empty(agent, "last_prompt").and_then(|text| digest(text, REVIEW_ASKED_CHARS));
    let (result, result_cut) = non_empty(agent, "last_response")
        .or_else(|| non_empty(agent, "recap"))
        .map_or((None, false), |text| {
            let (text, cut) = cap_chars(text, REVIEW_RESULT_CHARS);
            (Some(text), cut)
        });
    json!({
        "asked": asked,
        "result": result,
        "result_truncated": result_cut,
    })
}

/// A few plain lines of Markdown (`FleetQuickLookText.digest`): each line
/// trimmed of heading, quote, list and code marks, rules dropped, joined by
/// spaces, and cut to `limit` characters at a sentence end past the middle,
/// else at a space, with an ellipsis.
pub fn digest(text: &str, limit: usize) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| {
            let mut line = line.trim();
            while let Some(rest) = line.strip_prefix(|c| "#>*-`".contains(c)) {
                line = rest.trim();
            }
            line
        })
        .filter(|line| !line.is_empty() && !line.chars().all(|c| "-=*_`|".contains(c)))
        .collect();
    let joined = lines.join(" ");
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= limit {
        return Some(joined);
    }
    // Never cut inside an external id.
    let head = crate::collaboration::redact::cut_chars(&joined, limit).unwrap_or(&joined);
    let chars: Vec<char> = head.chars().collect();
    if let Some(stop) = chars.iter().rposition(|c| ".!?\u{3002}".contains(*c)) {
        if stop > limit / 2 {
            return Some(chars[..=stop].iter().collect());
        }
    }
    if let Some(space) = chars.iter().rposition(|c| *c == ' ') {
        return Some(format!(
            "{}\u{2026}",
            chars[..space].iter().collect::<String>()
        ));
    }
    Some(format!("{head}\u{2026}"))
}

/// `text` cut to `max` characters, with an ellipsis when it was cut.
fn cap_chars(text: &str, max: usize) -> (String, bool) {
    match crate::collaboration::redact::cut_chars(text, max) {
        None => (text.to_owned(), false),
        Some(kept) => (format!("{}\u{2026}", kept.trim_end()), true),
    }
}

fn decision_json(decision: &Decision) -> Value {
    json!({
        "type": "decision",
        "id": decision.id,
        "authority": decision.authority,
        "host": decision.host,
        "local": decision.local,
        "system": decision.system,
        "repo": decision.repo,
        "project": decision.project,
        "project_id": decision.project_id,
        "since": format_time(decision.since),
        "actionable": decision.actionable,
        "attention": if decision.fyi { "fyi" } else { "decide" },
        "asker": decision.asker,
        "entry": decision.entry,
    })
}

/// Home's numbers, each with one meaning on every client
/// (apps/shared/Design/COUNTS.md).
///
/// - `your_turn`: Your turn's cards, decisions and units, without the
///   questions nobody can answer. Your turn never folds, so this is also
///   every card the lane shows. The badge.
/// - `actionable`: of those, the ones the viewer can decide from here (a
///   decision on another host that does not take them is not).
/// - `cant_answer`: the questions nobody can answer, at least as many as
///   are listed (a host's exact count when it has one).
/// - `in_progress`: In progress's units, folded ones included.
/// - `finished`: Finished's units not set aside with Looks Good, folded
///   ones included; `reviewed` counts the ones set aside. Decided history
///   is never counted.
/// - `finished_shown`: of `finished`, the ones in the lane's main list
///   (recent, not an empty session or a possible helper): Finished's
///   header. `finished_older` and `finished_stale` are its "N older" and
///   "N idle over a week" rows, by [`AgeGroup`].
/// - `coverage`: of the decision queues only: `complete` when every host has
///   a queue read whole for every kind, else `partial`, so a client never
///   shows a partial Your turn as all. Whether Looks Good marks were read is
///   `reviewed_marks`, beside it.
///
/// All are totals before a client's own host or project filter.
fn counts_json(
    turn: &[TurnEntry],
    (units, agents, device): (&[Unit], &[Hosted], bool),
    reviewed: Option<&HashSet<String>>,
    input: &BoardInput,
    now: OffsetDateTime,
) -> Value {
    const KINDS: [&str; 3] = ["questions", "waiting agents", "review items"];
    let unanswerable = |item: &Value| item.pointer("/entry/unanswerable").is_some();
    let your_turn = turn.iter().filter(|entry| !unanswerable(&entry.4)).count();
    // Only a decision the board marks decidable from here: a unit is
    // answered in its pane, which may be on another host or offer a choice
    // only there, so it is never counted here.
    let actionable = turn
        .iter()
        .filter(|entry| !unanswerable(&entry.4))
        .filter(|entry| entry.4.get("actionable").and_then(Value::as_bool) == Some(true))
        .count();
    let listed: HashMap<&str, usize> = turn.iter().filter(|entry| unanswerable(&entry.4)).fold(
        HashMap::new(),
        |mut by_host, entry| {
            let host = entry.4.get("host").and_then(Value::as_str).unwrap_or("");
            *by_host.entry(host).or_default() += 1;
            by_host
        },
    );
    let mut cant_answer: usize = listed.values().sum();
    for section in &input.decisions {
        let host = str_of(section, "alias").unwrap_or("");
        let exact = section
            .pointer("/queue/unanswerable_count")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok());
        if let Some(exact) = exact {
            let shown = listed.get(host).copied().unwrap_or(0);
            cant_answer += exact.saturating_sub(shown);
        }
    }
    let in_progress = units.iter().filter(|u| u.lane == Lane::Running).count();
    let finished_total = units.iter().filter(|u| u.lane == Lane::Finished).count();
    // Finished's rows, each unit in exactly one, in the order the clients
    // fold: a possible helper, an empty session, then by age.
    let (mut shown, mut older, mut stale) = (0, 0, 0);
    for unit in units.iter().filter(|u| u.lane == Lane::Finished) {
        if reviewed.is_some_and(|set| set.contains(&review_key(&unit.id, &unit.revision)))
            || unit.probable_helper
            || unit.empty_session
        {
            continue;
        }
        match AgeGroup::of(view_finished_time(unit, agents, device), now) {
            AgeGroup::Recent => shown += 1,
            AgeGroup::Older => older += 1,
            AgeGroup::Stale => stale += 1,
        }
    }
    let set_aside = reviewed.map_or(0, |set| {
        units
            .iter()
            .filter(|u| u.lane == Lane::Finished)
            .filter(|u| set.contains(&review_key(&u.id, &u.revision)))
            .count()
    });
    // Complete only when every host has a decision section that was read
    // whole, for every kind: a missing section, a missing queue, a kind not
    // covered, a cut list or any reason it could not be read is partial.
    let read_whole = |section: &Value| {
        section.get("external_truncated") != Some(&Value::Bool(true))
            && section
                .get("external_unavailable")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            && section.get("queue").is_some_and(Value::is_object)
            && section.pointer("/queue/truncated").and_then(Value::as_bool) != Some(true)
            && section
                .get("unavailable")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            && section
                .get("covers")
                .and_then(Value::as_array)
                .is_some_and(|covers| {
                    KINDS
                        .iter()
                        .all(|kind| covers.iter().any(|c| c.as_str() == Some(kind)))
                })
    };
    let sections: HashSet<&str> = input
        .decisions
        .iter()
        .filter_map(|section| str_of(section, "alias"))
        .collect();
    let partial = input.decisions.iter().any(|section| !read_whole(section))
        || input
            .hosts
            .iter()
            .any(|host| !sections.contains(host.alias.as_str()));
    json!({
        "your_turn": your_turn,
        "actionable": actionable,
        "cant_answer": cant_answer,
        "in_progress": in_progress,
        "finished": finished_total - set_aside,
        "finished_shown": shown,
        "finished_older": older,
        "finished_stale": stale,
        // One "Earlier" row: every unit whose last turn was over a day ago.
        "finished_earlier": older + stale,
        "reviewed": set_aside,
        "coverage": if partial { "partial" } else { "complete" },
    })
}

/// Items of one lane grouped by project, a project where its first item
/// is, tend's own asks last in their own group.
fn grouped(items: Vec<(Option<String>, bool, Value)>) -> Vec<Value> {
    let mut order: Vec<Option<String>> = Vec::new();
    let mut groups: HashMap<Option<String>, (Option<String>, Vec<Value>)> = HashMap::new();
    let mut system = Vec::new();
    for (repo, is_system, item) in items {
        if is_system {
            system.push(item);
            continue;
        }
        let key = str_of(&item, "project_id")
            .map(str::to_owned)
            .or_else(|| repo.clone());
        let (_, items) = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            (repo, Vec::new())
        });
        items.push(item);
    }
    let mut out: Vec<Value> = order
        .into_iter()
        .filter_map(|key| {
            let (label, items) = groups.remove(&key)?;
            Some(json!({"project": label, "project_id": key, "system": false, "items": items}))
        })
        .collect();
    if !system.is_empty() {
        out.push(json!({"project": null, "system": true, "items": system}));
    }
    out
}

fn backlog_json(input: &BoardInput, units: &[Unit]) -> Vec<Value> {
    let running: HashSet<(String, String)> = units
        .iter()
        .filter(|&u| u.source.get("kind").and_then(Value::as_str) == Some("work"))
        .map(|u| {
            (
                str_of(&u.source, "workspace").unwrap_or("").to_owned(),
                str_of(&u.source, "work").unwrap_or("").to_owned(),
            )
        })
        .collect();
    input
        .backlog
        .iter()
        .filter(|record| {
            record.pointer("/metadata/stage").and_then(Value::as_str) == Some("queued")
        })
        .filter(|record| {
            let identity = record.get("identity").cloned().unwrap_or(Value::Null);
            let id = (
                str_of(&identity, "workspace_id").unwrap_or("").to_owned(),
                str_of(&identity, "work_id").unwrap_or("").to_owned(),
            );
            !running.contains(&id)
        })
        .map(|record| {
            let identity = record.get("identity").cloned().unwrap_or(Value::Null);
            let metadata = record.get("metadata").cloned().unwrap_or(Value::Null);
            let plan = record.get("plan").cloned().unwrap_or(Value::Null);
            let work = str_of(&identity, "work_id").unwrap_or("");
            let line = ["goal", "next_action"]
                .iter()
                .find_map(|k| line_of(&metadata, k))
                .or_else(|| line_of(&plan, "prompt"));
            json!({
                "workspace": str_of(&identity, "workspace_id"),
                "work": work,
                "title": non_empty(&metadata, "title").unwrap_or(work),
                "line": line,
                "priority": plan.get("priority"),
                "pipeline": str_of(&plan, "pipeline"),
                "external": str_of(&plan, "external"),
                "project": str_of(&identity, "workspace_id"),
            })
        })
        .collect()
}

fn project_activity(host: &BoardHost, agents: &[Hosted]) -> Value {
    if !host.local && host.state != "online" {
        return json!({"host": host.alias});
    }
    let scheduled = host.projects.scheduled.as_ref().map(|scheduled| {
        let mut projects = scheduled.workspaces.clone();
        for agent in agents.iter().filter(|agent| agent.host.alias == host.alias) {
            let Some(events) = scheduled.agents.get(agent.session()) else {
                continue;
            };
            let project = agent
                .work_identity()
                .map(|(workspace, _)| workspace)
                .or_else(|| agent.checkout().map(|(_, project)| project));
            if let Some(project) = project {
                projects
                    .entry(project)
                    .or_default()
                    .extend(events.iter().cloned());
            }
        }
        projects
    });
    json!({"host": host.alias, "backlog": host.projects.backlog, "scheduled": scheduled})
}

/// One Your turn entry: system ask, wait start, original position,
/// project, the item.
type TurnEntry = (bool, Option<OffsetDateTime>, usize, Option<String>, Value);

/// The whole board: lanes of units and decisions in the Mac's order,
/// grouped by project, with each unit's fold flags and reviewed mark.
pub fn build(input: &BoardInput) -> Value {
    let mut board = draft(input).finish(input.reviewed.as_ref());
    strip_revision_sources(&mut board);
    board
}

/// Takes [`REVISION_SOURCES`] off every unit of a rendered board.
pub(crate) fn strip_revision_sources(board: &mut Value) {
    for lane in board["lanes"]
        .as_object_mut()
        .into_iter()
        .flat_map(|l| l.values_mut())
    {
        for group in lane["groups"].as_array_mut().into_iter().flatten() {
            for item in group["items"].as_array_mut().into_iter().flatten() {
                if let Some(fields) = item.as_object_mut() {
                    fields.remove(REVISION_SOURCES);
                    fields.remove(OWNER_SOURCES);
                }
            }
        }
    }
}

/// The board's units, sorted into lanes, before the reviewed marks are
/// known: a caller that looks the marks up by the finished units' keys
/// ([`BoardDraft::finished_keys`]) finishes the same draft with them
/// instead of building the board twice.
pub struct BoardDraft<'a> {
    input: &'a BoardInput,
    now: OffsetDateTime,
    agents: Vec<Hosted<'a>>,
    units: Vec<Unit>,
}

/// Group and sort `input`'s agents into units: everything [`build`] does
/// that does not depend on the reviewed marks.
#[must_use]
pub fn draft(input: &BoardInput) -> BoardDraft<'_> {
    let now = input.now.unwrap_or_else(OffsetDateTime::now_utc);
    let coverage = Coverage::new(input);
    let agents = hosted_agents(input, &coverage, now);
    let groups = work_groups(&agents, &input.runs);
    let managed: HashSet<usize> = groups
        .iter()
        .flat_map(|g| g.participants.iter().copied())
        .collect();
    let index = HelperIndex::new(&agents);
    let roots = index.roots(agents.len());
    let mut by_root: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut folded = HashSet::new();
    for (i, root) in roots.iter().enumerate() {
        if managed.contains(&i) {
            continue;
        }
        if let Some(root) = *root {
            by_root.entry(root).or_default().push(i);
            folded.insert(i);
        }
    }
    let mut units = Vec::new();
    for group in &groups {
        let mut unit = managed_unit(group, &agents, input);
        let helpers: Vec<usize> = group
            .participants
            .iter()
            .flat_map(|p| by_root.get(p).cloned().unwrap_or_default())
            .collect();
        attach(&mut unit, &helpers, &agents);
        units.push(unit);
    }
    for i in 0..agents.len() {
        if managed.contains(&i) || folded.contains(&i) {
            continue;
        }
        let mut unit = solo_unit(i, &agents);
        let helpers = by_root.get(&i).cloned().unwrap_or_default();
        attach(&mut unit, &helpers, &agents);
        unit.orphan_helper = index.helpers.contains(&i);
        unit.probable_helper = str_of(agents[i].agent, "last_prompt")
            .and_then(helper_request)
            .is_some_and(|r| !r.confirmed);
        unit.empty_session = unit.helpers.is_empty() && is_empty_agent(agents[i].agent);
        units.push(unit);
    }
    let sort_time = Unit::shown_time;
    units.sort_by(|a, b| {
        a.lane.cmp(&b.lane).then_with(|| {
            let (ta, tb) = (sort_time(a), sort_time(b));
            let by_time = if a.lane == Lane::NeedsYou {
                ta.cmp(&tb)
            } else {
                tb.cmp(&ta)
            };
            by_time.then(a.id.cmp(&b.id))
        })
    });
    BoardDraft {
        input,
        now,
        agents,
        units,
    }
}

impl BoardDraft<'_> {
    /// The review keys of the finished units, to look their marks up: the
    /// keys [`finished_keys`] reads from the built board.
    #[must_use]
    pub fn finished_keys(&self) -> Vec<String> {
        self.units
            .iter()
            .filter(|unit| unit.lane == Lane::Finished)
            .map(|unit| review_key(&unit.id, &unit.revision))
            .collect()
    }

    /// Per unit id, whether a paired device's projection hides something
    /// of it (its external part): an agent's or folded helper's row that
    /// [`device_row`] changes, a waiting entry (any host's) that
    /// [`crate::decision_queue::device_hides_waiting`] changes, or a
    /// blocked stage's line a device reads redacted. Decided from what the
    /// projection does, never from keys or from how either copy hashes. A
    /// unit with an external part has two revisions, each from its own copy
    /// as rendered ([`unit_keys`]), and a device's mark never hides it from
    /// the operator.
    #[must_use]
    pub fn external_parts(&self) -> HashMap<String, bool> {
        let waiting = waiting_entries(self.input);
        let agents = &self.agents;
        self.units
            .iter()
            .map(|unit| {
                let hid = unit.agents.iter().chain(&unit.helpers).any(|&i| {
                    let agent = &agents[i];
                    agent.hidden
                        || waiting
                            .get(&(agent.host.alias.as_str(), agent.session()))
                            .is_some_and(|entry| crate::decision_queue::device_hides_waiting(entry))
                }) || unit.blocked.as_ref().is_some_and(|(line, _)| {
                    line.text(agents, true).0 != line.text(agents, false).0
                });
                (unit.id.clone(), hid)
            })
            .collect()
    }

    /// The whole board, with `reviewed` as the accepted review marks
    /// (`None` when the review store could not be read).
    #[must_use]
    pub fn finish(self, reviewed: Option<&HashSet<String>>) -> Value {
        let view = View {
            input: self.input,
            agents: &self.agents,
            device: false,
        };
        self.render(reviewed, &view)
    }

    /// The operator's board and a paired device's, both from this one
    /// draft: the same units, lanes, focus and cards, in the same order.
    /// `device` is the device's input, read for words only: its queue
    /// sections (without external cards; a card it lacks, an external one
    /// or one on a host it may not read, is left out) and its agent rows
    /// (as a device reads them; an agent it lacks reads as a bare row).
    #[must_use]
    pub fn finish_for_device(
        self,
        reviewed: Option<&HashSet<String>>,
        device: &BoardInput,
    ) -> (Value, Value) {
        (
            self.owner_copy(reviewed),
            self.device_copy(reviewed, device),
        )
    }

    /// The operator's rendering, the draft kept (for a device's copy
    /// after: [`Self::device_copy`]).
    #[must_use]
    pub fn owner_copy(&self, reviewed: Option<&HashSet<String>>) -> Value {
        self.render(
            reviewed,
            &View {
                input: self.input,
                agents: &self.agents,
                device: false,
            },
        )
    }

    /// A paired device's rendering ([`Self::finish_for_device`]).
    #[must_use]
    pub fn device_copy(&self, reviewed: Option<&HashSet<String>>, device: &BoardInput) -> Value {
        let words = text_agents(&self.agents, device);
        self.render(
            reviewed,
            &View {
                input: device,
                agents: &words,
                device: true,
            },
        )
    }

    #[allow(clippy::too_many_lines)] // FleetBoard.works + yourTurn + lanes, in that order
    fn render(&self, reviewed: Option<&HashSet<String>>, view: &View) -> Value {
        let BoardDraft {
            input,
            now,
            agents,
            units,
        } = self;
        let (input, now) = (*input, *now);
        let own = View {
            input,
            agents,
            device: false,
        };
        let local_approvals = |input: &'_ BoardInput| -> HashMap<String, Vec<Value>> {
            input
                .decisions
                .iter()
                .filter(|section| section.get("local").and_then(Value::as_bool) == Some(true))
                .filter_map(|section| section.pointer("/queue/items").and_then(Value::as_array))
                .flatten()
                .filter(|item| str_of(item, "kind") == Some("agent_waiting"))
                .filter_map(|item| {
                    Some((
                        str_of(item, "session_id")?.to_owned(),
                        item.get("provider_approvals")?.as_array()?.clone(),
                    ))
                })
                .collect()
        };
        let (own_approvals, shown_approvals) =
            (local_approvals(input), local_approvals(view.input));
        let own_approvals: HashMap<&str, &Vec<Value>> =
            own_approvals.iter().map(|(k, v)| (k.as_str(), v)).collect();
        let approvals: HashMap<&str, &Vec<Value>> = shown_approvals
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        let scoped_waiting = waiting_entries(input);
        let readable_waiting = device_read_waiting(input);
        let shown_waiting = waiting_entries(view.input);
        let decisions = decisions(input, agents);
        let shown_decisions = if view.device {
            self::decisions(view.input, agents)
        } else {
            Vec::new()
        };
        let shown_by_id: HashMap<&str, &Decision> = if view.device {
            shown_decisions.iter().map(|d| (d.id.as_str(), d)).collect()
        } else {
            decisions.iter().map(|d| (d.id.as_str(), d)).collect()
        };
        let shown_of = |d: &Decision| shown_by_id.get(d.id.as_str()).copied();
        let mut shown_projects: Vec<&str> = Vec::new();
        // FYIs are not the person's turn: their own lane, oldest first, until
        // the person marks each seen (C1-A, apps/shared/Design/COUNTS.md).
        let fyi_items: Vec<(Option<String>, bool, Value)> = decisions
            .iter()
            .filter(|d| d.fyi)
            .filter_map(|d| {
                let shown = shown_of(d)?;
                shown_projects.extend(shown.project.as_deref());
                Some((d.project.clone(), d.system, decision_json(shown)))
            })
            .collect();
        // Your turn: decisions and units, the longest wait first; tend's own
        // asks after everything an agent asked; a decision first on a tie.
        let mut turn: Vec<TurnEntry> = Vec::new();
        for (position, decision) in decisions.iter().enumerate().filter(|(_, d)| !d.fyi) {
            let Some(shown) = shown_of(decision) else {
                continue;
            };
            shown_projects.extend(shown.project.as_deref());
            turn.push((
                decision.system,
                decision.since,
                position,
                decision.project.clone(),
                decision_json(shown),
            ));
        }
        let offset = decisions.len();
        for (position, unit) in units
            .iter()
            .filter(|u| u.lane == Lane::NeedsYou)
            .enumerate()
        {
            let shown_unit = if view.device {
                let Some(shown) = device_headed(unit, agents, &scoped_waiting) else {
                    continue;
                };
                shown
            } else {
                std::borrow::Cow::Borrowed(unit)
            };
            let Some(own_item) = turn_unit(
                unit,
                agents,
                &own,
                reviewed,
                now,
                &own_approvals,
                &scoped_waiting,
                &scoped_waiting,
                &readable_waiting,
            ) else {
                continue;
            };
            let item = if view.device {
                let Some(item) = turn_unit(
                    &shown_unit,
                    agents,
                    view,
                    reviewed,
                    now,
                    &approvals,
                    &scoped_waiting,
                    &shown_waiting,
                    &readable_waiting,
                ) else {
                    continue;
                };
                item
            } else {
                own_item.clone()
            };
            // Folded into its own question, by the board's own reading: a
            // view without the question shows neither.
            if let Some(question) = matching_question(&own_item, &decisions) {
                if let Some(row) = turn.iter_mut().find(|row| row.4["id"] == question.id) {
                    row.4["folded_wait"] = item["scoped_waiting"].clone();
                }
                continue;
            }
            turn.push((
                false,
                unit.since,
                offset + position,
                unit.project().map(str::to_owned),
                item,
            ));
        }
        if view.device {
            // A device's order reads only what its copy shows: a unit's
            // rendered moment (an external participant's hidden one never
            // counts; a question's or a review's moment is never hidden),
            // then a decision before a unit, decisions in queue order and
            // units by id; the project groups follow.
            for entry in &mut turn {
                if entry.4["type"] == "unit" {
                    entry.1 = parse_time(str_of(&entry.4, "since"));
                }
            }
            turn.sort_by(|a, b| {
                let unit = |entry: &TurnEntry| entry.4["type"] == "unit";
                a.0.cmp(&b.0)
                    .then(a.1.cmp(&b.1))
                    .then(unit(a).cmp(&unit(b)))
                    .then_with(|| {
                        if unit(a) {
                            str_of(&a.4, "id").cmp(&str_of(&b.4, "id"))
                        } else {
                            a.2.cmp(&b.2)
                        }
                    })
            });
        } else {
            turn.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        }
        // Questions nobody can answer (`subject_check_v1`) stay in the lane for
        // older clients, which list them as before, but are not the person's
        // turn: a client that knows them folds them into their own group.
        let needs_count = turn
            .iter()
            .filter(|entry| entry.4.pointer("/entry/unanswerable").is_none())
            .count();
        let mut counts = counts_json(
            &turn,
            (units, agents, view.device),
            reviewed,
            view.input,
            now,
        );
        counts["fyi"] = json!(fyi_items.len());
        let fyi_lane = json!({"count": fyi_items.len(), "groups": grouped(fyi_items)});
        let needs_you = grouped(
            turn.into_iter()
                .map(|(system, _, _, repo, item)| (repo, system, item))
                .collect(),
        );
        let lane_of = |lane: Lane| {
            let mut items: Vec<(Option<String>, bool, Value)> = units
                .iter()
                .filter(|u| u.lane == lane)
                .map(|u| {
                    (
                        u.project().map(str::to_owned),
                        false,
                        unit_json(u, agents, view, reviewed, now, &approvals),
                    )
                })
                .collect();
            if view.device {
                // By the moment the device's copy shows, latest first, then
                // id: a hidden moment never orders a device's cards.
                items.sort_by(|a, b| {
                    let at = |item: &Value| parse_time(str_of(item, "shown_time"));
                    at(&b.2)
                        .cmp(&at(&a.2))
                        .then_with(|| str_of(&a.2, "id").cmp(&str_of(&b.2, "id")))
                });
            }
            let count = items.len();
            json!({"count": count, "groups": grouped(items)})
        };
        let backlog = backlog_json(view.input, units);
        let mut projects: Vec<String> = units
            .iter()
            .filter_map(Unit::project)
            .chain(shown_projects)
            .chain(
                backlog
                    .iter()
                    .chain(&view.input.scheduled)
                    .filter_map(|item| non_empty(item, "project")),
            )
            .map(str::to_owned)
            .collect();
        projects.sort();
        projects.dedup();
        json!({
            "generated_at": format_time(Some(now)),
            "hosts": view.input.hosts.iter().map(|h| json!({
                "alias": h.alias, "local": h.local, "state": h.state, "error": h.error,
                "mode": h.mode, "tend_version": h.tend_version,
            })).collect::<Vec<_>>(),
            "lanes": {
                "needs_you": {"count": needs_count, "groups": needs_you},
                // Declared FYIs, outside Your turn and its number.
                "fyi": fyi_lane,
                "running": lane_of(Lane::Running),
                "finished": lane_of(Lane::Finished),
            },
            "backlog": backlog,
            "scheduled": view.input.scheduled,
            "project_activity": input.hosts.iter().map(|host| project_activity(host, agents)).collect::<Vec<_>>(),
            "projects": projects,
            "reviewed_marks": reviewed.is_some(),
            // The numbers every client shows, one meaning each (PARITY P3,
            // apps/shared/Design/COUNTS.md): a lane header says its count and
            // the badge says `your_turn`.
            "counts": counts,
            // What each host's queue covers and could not read, so a client can
            // tell an empty Your turn from one it could not see.
            "decision_hosts": view.input.decisions.iter().map(|section| decision_host(section, json!({
                "alias": section.get("alias"),
                "node_id": section.get("node_id"),
                "local": section.get("local"),
                "control": section.get("control"),
                "decides_reviews": section.get("decides_reviews"),
                "approval_dashboard": section.get("approval_dashboard"),
                "covers": section.get("covers"),
                "turn_people": section.pointer("/queue/turn_people"),
                "truncated": section.pointer("/queue/truncated"),
                "unavailable": section.get("unavailable"),
                // `subject_check_v1`: folded questions can be kept here, and
                // closed while `[review] close_unanswerable` is on; their exact
                // count even when the list was cut.
                "subject_check": section.get("subject_check"),
                "close_unanswerable": section.get("close_unanswerable"),
                // Another host's: why Keep or Close all cannot be sent there.
                "unanswerable_note": section.get("unanswerable_note"),
                "unanswerable_count": section.pointer("/queue/unanswerable_count"),
            }))).collect::<Vec<_>>(),
            "agent_count": agents.len(),
        })
    }
}

/// The review keys of the board's finished units, to look their marks up.
#[must_use]
pub fn finished_keys(board: &Value) -> Vec<String> {
    board
        .pointer("/lanes/finished/groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|group| {
            group
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|item| {
            item.get("review_key")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// The `home:` keys of Home's accepted review records, read from review
/// items as `review_list` returns them.
pub fn reviewed_keys(items: &[Value]) -> HashSet<String> {
    items
        .iter()
        .filter(|item| {
            item.pointer("/disposition/kind").and_then(Value::as_str) == Some("accepted")
        })
        .filter_map(|item| str_of(item, "idempotency_key"))
        .filter(|key| key.starts_with("home:"))
        .map(str::to_owned)
        .collect()
}

/// A JSON object helper for callers that assemble hosts from Fleet.
pub fn host_from_snapshot(snapshot: &Value) -> BoardHost {
    let remote = snapshot.get("remote").cloned().unwrap_or(Value::Null);
    let list = |key: &str| {
        remote
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    BoardHost {
        alias: str_of(snapshot, "alias").unwrap_or("").to_owned(),
        node_id: str_of(snapshot, "node_id").map(str::to_owned),
        local: snapshot
            .get("local")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        state: str_of(snapshot, "state").unwrap_or("unknown").to_owned(),
        error: str_of(snapshot, "error").map(str::to_owned),
        mode: str_of(snapshot, "mode").map(str::to_owned),
        tend_version: str_of(snapshot, "tend_version").map(str::to_owned),
        agents: list("agents"),
        panes: list("panes"),
        projects: serde_json::from_value(remote["projects"].clone()).unwrap_or_default(),
    }
}

pub mod dismiss;
#[cfg(feature = "dashboard")]
mod later;
pub mod triage;
#[cfg(feature = "dashboard")]
pub(crate) use later::{
    attach_unit_keys, cards, needs_device_copy, owner_sample, queue_counts, scope_queue, unit_keys,
};

/// True when a queue item is one a paired device never receives: the items
/// the dashboard strips from a device-readable queue, its External group and
/// what a device's count counts, and the cards snooze samples leave out. The
/// classification is the store's ([`crate::collaboration::hidden_from_devices`]),
/// carried on the entry as `external` (so tendd's own item about an external
/// participant's row is one too); the sender check stays for an entry
/// written without the flag. The fields sit at the item's top level in the
/// `/api/decisions` queue shape and under `entry` in a Home lane-group item,
/// so both are checked.
#[must_use]
pub fn is_external_item(item: &Value) -> bool {
    let is_external_session = |from: &str| {
        from == crate::collaboration::EXTERNAL_OUTBOUND_SESSION
            || from.starts_with(crate::collaboration::EXTERNAL_SESSION_PREFIX)
    };
    let flagged = |at: &str| item.pointer(at) == Some(&Value::Bool(true));
    let top = item.get("from_session_id").and_then(Value::as_str);
    let nested = item
        .pointer("/entry/from_session_id")
        .and_then(Value::as_str);
    flagged("/external")
        || flagged("/entry/external")
        || top.is_some_and(is_external_session)
        || nested.is_some_and(is_external_session)
}
#[cfg(feature = "dashboard")]
pub use later::{turn_summary, LaterChoice, LaterRequest};
mod observation;
pub use observation::{backlog_events, checkout_roots, scheduled_events, ProjectObservation};
mod sources;
pub use sources::{accepted, ExternalAudiences, HomeSources, BOARD_REUSE};

#[cfg(test)]
mod parity;
/// A board's `decision_hosts` entry, with `needs_update` carried over only
/// where a paired device's section has it (a Fleet host whose tend cannot
/// leave external cards out; nothing of its queue is shown).
fn decision_host(section: &Value, mut host: Value) -> Value {
    if section.get("needs_update") == Some(&Value::Bool(true)) {
        host["needs_update"] = Value::Bool(true);
    }
    // A paired device with operate access approves its approval cards
    // here, as the owner's verified decision (`owner_approvals`).
    if section.get("owner_approvals") == Some(&Value::Bool(true)) {
        host["owner_approvals"] = Value::Bool(true);
    }
    // The operator's only, when set: its external cards were cut or could
    // not be read, apart from what its ordinary cards' read covered.
    for field in ["external_truncated", "external_unavailable"] {
        if let Some(value) = section.get(field) {
            host[field] = value.clone();
        }
    }
    host
}

#[cfg(test)]
mod tests;
