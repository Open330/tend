//! `tend review backlog` — a read-only triage list of what has sat too long:
//! open review results, requests a recipient claimed but never answered and,
//! with `--queued`, requests nobody claimed.
//!
//! Each row carries its stable id, its age and the commands that act on it;
//! nothing here changes the store. Reads are bounded: one oldest-first page
//! of open review items and one metadata-only page per request section whose
//! creation already predates the cutoff, so no body and no full history is
//! ever transferred.

use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use tend::collaboration::{
    CollaborationQuery, CollaborationReadView, CollaborationRequest, MailboxScope, Participant,
    RequestMailbox, RequestStatus,
};
use tend::ipc::Client;
use tend::review::{ReviewItem, ReviewQuery, ReviewTarget};
use time::OffsetDateTime;

/// Rows per section unless `--limit` says otherwise.
pub(super) const DEFAULT_LIMIT: usize = 20;
/// Most rows per section one call reads.
pub(super) const MAX_LIMIT: usize = 100;

/// The recipient session is not among this host's tracked agents.
pub(super) const RECIPIENT_NOT_TRACKED: &str = "recipient_not_tracked";
/// The request still names a placeholder: its recipient never registered.
pub(super) const RECIPIENT_UNREGISTERED: &str = "recipient_unregistered";
/// tend recorded the attempt as interrupted.
pub(super) const INTERRUPTED: &str = "interrupted";
/// The reviewed session is not among this host's tracked agents.
pub(super) const SESSION_NOT_TRACKED: &str = "session_not_tracked";
/// The review's decision deadline has passed.
pub(super) const DEADLINE_PASSED: &str = "deadline_passed";
/// A one-way notice that waits for the recipient's next user turn and was
/// never delivered.
pub(super) const QUIET_NOTICE: &str = "quiet_notice";

#[derive(Debug, clap::Args)]
pub(crate) struct BacklogArgs {
    /// Only what has waited longer than this (24h, 3d, 90m).
    #[arg(
        long,
        value_name = "DUR",
        default_value = "24h",
        value_parser = crate::review_decline::parse_age
    )]
    older_than: time::Duration,
    /// Rows per section (at most 100).
    #[arg(long, default_value_t = DEFAULT_LIMIT)]
    limit: usize,
    /// Also print each review result's first summary line. Request bodies
    /// are never read.
    #[arg(long)]
    summaries: bool,
    /// Also list requests still queued (never claimed) past the age,
    /// including quiet notices and ones for unregistered panes.
    #[arg(long)]
    queued: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Section<T> {
    pub items: Vec<T>,
    /// More qualify than were read; raise `--limit`.
    pub more: bool,
    /// Why this section could not be read, when it could not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// Rows read per signal; a row may carry several. Only the rows read
    /// are counted, so `more` means the true counts may be higher.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub signal_counts: BTreeMap<&'static str, usize>,
}

// Not derived: a derive would demand `T: Default` of every row type.
impl<T> Default for Section<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            more: false,
            unavailable: None,
            signal_counts: BTreeMap::new(),
        }
    }
}

impl<T> Section<T> {
    fn new(items: Vec<T>, more: bool, signals: impl Fn(&T) -> &[&'static str]) -> Self {
        let mut signal_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        for row in &items {
            for signal in signals(row) {
                *signal_counts.entry(*signal).or_default() += 1;
            }
        }
        Self {
            items,
            more,
            unavailable: None,
            signal_counts,
        }
    }

    fn unavailable(why: String) -> Self {
        Self {
            unavailable: Some(why),
            ..Self::default()
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct ReviewRow {
    pub id: String,
    pub generation: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    pub age_secs: i64,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub signals: Vec<&'static str>,
    pub next: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct ClaimRow {
    pub id: String,
    pub kind: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub claimed_at: OffsetDateTime,
    /// Seconds since the claim.
    pub age_secs: i64,
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<String>,
    pub signals: Vec<&'static str>,
    pub next: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct QueuedRow {
    pub id: String,
    pub kind: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Seconds since the request was created.
    pub age_secs: i64,
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<String>,
    pub signals: Vec<&'static str>,
    pub next: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Backlog {
    pub older_than_secs: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub cutoff: OffsetDateTime,
    /// Whether recipient signals were judged against this host's agents.
    pub liveness_checked: bool,
    pub reviews: Section<ReviewRow>,
    pub claims: Section<ClaimRow>,
    /// Present only with `--queued`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<Section<QueuedRow>>,
}

pub(super) async fn run(client: &Client, args: BacklogArgs) -> Result<()> {
    let now = OffsetDateTime::now_utc();
    let cutoff = now - args.older_than;
    let limit = args.limit.clamp(1, MAX_LIMIT);
    // Liveness is only a signal when the daemon answered with agents: an
    // empty table (fresh daemon, failed read) would flag every recipient.
    let live: Option<HashSet<String>> = client
        .snapshot()
        .await
        .ok()
        .filter(|agents| !agents.is_empty())
        .map(|agents| agents.into_iter().map(|agent| agent.session_id).collect());
    let reviews = match client
        .review_list(&ReviewQuery {
            open_only: true,
            oldest_first: true,
            limit,
            offset: 0,
        })
        .await
    {
        Ok(page) => review_rows(
            &page.items,
            page.has_more,
            now,
            cutoff,
            live.as_ref(),
            args.summaries,
        ),
        Err(error) => Section::unavailable(error.to_string()),
    };
    let claims = match read_requests(client, RequestStatus::Claimed, cutoff, limit).await {
        Ok((requests, has_more)) => claim_rows(&requests, has_more, now, cutoff, live.as_ref()),
        Err(why) => Section::unavailable(why),
    };
    let older_than_secs = args.older_than.whole_seconds();
    let queued = if args.queued {
        let read = read_requests(client, RequestStatus::Queued, cutoff, limit).await;
        Some(match read {
            Ok((requests, has_more)) => {
                queued_rows(&requests, has_more, now, older_than_secs, live.as_ref())
            }
            Err(why) => Section::unavailable(why),
        })
    } else {
        None
    };
    let backlog = Backlog {
        older_than_secs,
        cutoff,
        liveness_checked: live.is_some(),
        reviews,
        claims,
        queued,
    };
    if args.json {
        println!("{}", serde_json::to_string(&backlog)?);
    } else {
        print!("{}", render(&backlog, now));
    }
    Ok(())
}

/// One bounded metadata page of requests in `status` created before the
/// cutoff, with whether more follow.
async fn read_requests(
    client: &Client,
    status: RequestStatus,
    cutoff: OffsetDateTime,
    limit: usize,
) -> Result<(Vec<CollaborationRequest>, bool), String> {
    // A claim is never older than its request, so filtering creation time
    // in the store keeps every candidate; the claim time is judged later.
    let query = CollaborationQuery {
        status: Some(status),
        until: Some(cutoff),
        limit: Some(limit),
        ..CollaborationQuery::default()
    };
    let result = client
        .collaboration_query_result(
            &tend::decision_queue::operator_origin(),
            RequestMailbox::All,
            MailboxScope::All,
            &query,
            0,
            CollaborationReadView::Metadata,
            false,
        )
        .await;
    match result {
        // An old daemon answers with its whole history; refuse to read it.
        Ok(result) if result.legacy_requests.is_some() => {
            Err("this tendd cannot page requests; restart it with the same tend build".into())
        }
        Ok(result) => Ok((result.page.requests, result.page.has_more)),
        Err(error) => Err(error.to_string()),
    }
}

/// Open items requested before `cutoff`, from an oldest-first page.
pub(super) fn review_rows(
    items: &[ReviewItem],
    has_more: bool,
    now: OffsetDateTime,
    cutoff: OffsetDateTime,
    live: Option<&HashSet<String>>,
    summaries: bool,
) -> Section<ReviewRow> {
    let rows: Vec<ReviewRow> = items
        .iter()
        .filter(|item| item.disposition.is_none() && item.requested_at <= cutoff)
        .map(|item| {
            let mut signals = Vec::new();
            if item
                .decision
                .as_ref()
                .and_then(|d| d.deadline)
                .is_some_and(|due| due <= now)
            {
                signals.push(DEADLINE_PASSED);
            }
            if let (ReviewTarget::Session { session_id, .. }, Some(live)) = (&item.target, live) {
                if !live.contains(session_id) {
                    signals.push(SESSION_NOT_TRACKED);
                }
            }
            let mut next = vec![
                format!("tend review show {}", item.id),
                format!("tend review accept|return|withdraw {} --note TEXT", item.id),
            ];
            if signals.contains(&SESSION_NOT_TRACKED) {
                next.push("tend status --all   (confirm the session is gone first)".into());
            }
            ReviewRow {
                id: item.id.clone(),
                generation: item.generation,
                requested_at: item.requested_at,
                age_secs: (now - item.requested_at).whole_seconds().max(0),
                target: super::describe_target(&item.target),
                summary: summaries.then(|| clip(super::first_line(&item.summary), 100)),
                signals,
                next,
            }
        })
        .collect();
    // Oldest first: more can be waiting only while the page has not yet
    // reached an item newer than the cutoff. A decided item dropped from
    // the page says nothing about what follows it.
    let more = has_more && items.iter().all(|item| item.requested_at <= cutoff);
    Section::new(rows, more, |row| row.signals.as_slice())
}

/// Claims older than `cutoff` that still owe a reply, oldest claim first.
/// The operator's own questions are left to `tend review queue`.
pub(super) fn claim_rows(
    requests: &[CollaborationRequest],
    has_more: bool,
    now: OffsetDateTime,
    cutoff: OffsetDateTime,
    live: Option<&HashSet<String>>,
) -> Section<ClaimRow> {
    let mut rows: Vec<ClaimRow> = requests
        .iter()
        .filter(|request| request.status == RequestStatus::Claimed && !request.to.console)
        .filter_map(|request| {
            let claimed_at = request.claimed_at.unwrap_or(request.created_at);
            (claimed_at <= cutoff).then(|| claim_row(request, claimed_at, now, live))
        })
        .collect();
    rows.sort_by_key(|row| (row.claimed_at, row.id.clone()));
    Section::new(rows, has_more, |row| row.signals.as_slice())
}

/// Signals shared by claimed and queued requests. Only the original request
/// owns an interruption: recovery records merely mirror it.
fn request_signals(
    request: &CollaborationRequest,
    live: Option<&HashSet<String>>,
) -> Vec<&'static str> {
    let mut signals = Vec::new();
    if request.peer_interrupted() {
        signals.push(INTERRUPTED);
    }
    if let Some(signal) = recipient_signal(request, live) {
        signals.push(signal);
    }
    signals
}

/// The read-only next step for a recipient signal, if any.
fn recipient_hint(signals: &[&'static str], pane: &str) -> Option<String> {
    if signals.contains(&RECIPIENT_UNREGISTERED) {
        Some(format!(
            "tend status --all   (pane {} never registered an agent; is it still open?)",
            clean(pane)
        ))
    } else if signals.contains(&RECIPIENT_NOT_TRACKED) {
        Some("tend status --all   (confirm the recipient is gone before acting)".into())
    } else {
        None
    }
}

fn retire_preview(id: &str) -> String {
    format!("tend msg retire {id} --reason TEXT --evidence TEXT   (preview; --execute retires)")
}

fn kind_name(request: &CollaborationRequest) -> String {
    serde_json::to_value(request.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn work_of(request: &CollaborationRequest) -> Option<String> {
    match (&request.workspace_id, &request.work_id) {
        (Some(workspace), Some(work)) => Some(format!("{workspace}/{work}")),
        (None, Some(work)) => Some(work.clone()),
        _ => None,
    }
}

fn claim_row(
    request: &CollaborationRequest,
    claimed_at: OffsetDateTime,
    now: OffsetDateTime,
    live: Option<&HashSet<String>>,
) -> ClaimRow {
    let signals = request_signals(request, live);
    let id = &request.id;
    let mut next = vec![format!("tend msg list --scope all --request-id {id}")];
    // An interrupted attempt has a dedicated, previewed exit; a claim whose
    // recipient merely looks gone has none, so only confirm first.
    if signals.contains(&INTERRUPTED) {
        next.push(retire_preview(id));
    } else if let Some(hint) = recipient_hint(&signals, &request.to.pane) {
        next.push(hint);
    }
    ClaimRow {
        id: id.clone(),
        kind: kind_name(request),
        created_at: request.created_at,
        claimed_at,
        age_secs: (now - claimed_at).whole_seconds().max(0),
        from: who(&request.from),
        to: who(&request.to),
        work: work_of(request),
        signals,
        next,
    }
}

/// Requests nobody claimed, created at least `older_than_secs` ago, oldest
/// first. Questions for the operator are left to `tend review queue`.
pub(super) fn queued_rows(
    requests: &[CollaborationRequest],
    has_more: bool,
    now: OffsetDateTime,
    older_than_secs: i64,
    live: Option<&HashSet<String>>,
) -> Section<QueuedRow> {
    let cutoff = now - time::Duration::seconds(older_than_secs);
    let mut rows: Vec<QueuedRow> = requests
        .iter()
        .filter(|request| {
            request.status == RequestStatus::Queued
                && !request.to.console
                && request.created_at <= cutoff
        })
        .map(|request| queued_row(request, now, older_than_secs, live))
        .collect();
    rows.sort_by_key(|row| (row.created_at, row.id.clone()));
    Section::new(rows, has_more, |row| row.signals.as_slice())
}

fn queued_row(
    request: &CollaborationRequest,
    now: OffsetDateTime,
    older_than_secs: i64,
    live: Option<&HashSet<String>>,
) -> QueuedRow {
    let mut signals = request_signals(request, live);
    let quiet = request.is_undelivered_quiet_notice();
    if quiet {
        signals.push(QUIET_NOTICE);
    }
    let id = &request.id;
    let mut next = vec![format!("tend msg list --scope all --request-id {id}")];
    if signals.contains(&INTERRUPTED) {
        next.push(retire_preview(id));
    } else {
        let hint = recipient_hint(&signals, &request.to.pane);
        // Expiry is only suggested where delivery looks unlikely; a live
        // recipient's ordinary queue drains at its next turn boundary.
        if hint.is_some() || quiet {
            next.extend(hint);
            next.push(format!(
                "tend msg expire --older-than {older_than_secs}s --request-id {id}{} --dry-run   \
                 (preview; without --dry-run expires)",
                if quiet { " --quiet-only" } else { "" }
            ));
        }
    }
    QueuedRow {
        id: id.clone(),
        kind: kind_name(request),
        created_at: request.created_at,
        age_secs: (now - request.created_at).whole_seconds().max(0),
        from: who(&request.from),
        to: who(&request.to),
        work: work_of(request),
        signals,
        next,
    }
}

/// Only where it can be trusted: a pane agent on this host, judged against
/// a non-empty agent table. Fleet-relayed and external recipients, and the
/// console, are never judged.
fn recipient_signal(
    request: &CollaborationRequest,
    live: Option<&HashSet<String>>,
) -> Option<&'static str> {
    let to = &request.to;
    if to.console || to.external.is_some() || request.source_node_id.is_some() {
        return None;
    }
    let session = to.agent_session_id.as_str();
    if tend::collaboration::is_pending_session(session) {
        return Some(RECIPIENT_UNREGISTERED);
    }
    let live = live?;
    (!session.is_empty() && !live.contains(session)).then_some(RECIPIENT_NOT_TRACKED)
}

fn who(participant: &Participant) -> String {
    if participant.console {
        return "you".into();
    }
    match &participant.alias {
        Some(alias) => format!("@{alias} {}", participant.pane),
        None => participant.pane.clone(),
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn clean(text: &str) -> String {
    tend::fleet::sanitize_terminal_text(text).replace(['\n', '\r', '\t'], " ")
}

/// A section's heading, unavailability and per-signal counts.
fn header<T>(out: &mut String, title: &str, section: &Section<T>) {
    let more = if section.more { "+" } else { "" };
    let _ = writeln!(out, "{title} ({}{more})", section.items.len());
    if let Some(why) = &section.unavailable {
        let _ = writeln!(out, "  unavailable: {}", clean(why));
    }
    if !section.signal_counts.is_empty() {
        let counts: Vec<String> = section
            .signal_counts
            .iter()
            .map(|(signal, n)| format!("{signal} {n}{more}"))
            .collect();
        let _ = writeln!(out, "  by signal: {}", counts.join(" · "));
    }
}

pub(super) fn render(backlog: &Backlog, now: OffsetDateTime) -> String {
    let mut out = String::new();
    let age = crate::attend::humanize_since(backlog.cutoff, now);
    let reviews = &backlog.reviews;
    header(
        &mut out,
        &format!("Open review results older than {age}"),
        reviews,
    );
    for row in &reviews.items {
        let _ = write!(
            out,
            "  {}  {:>4}  {}",
            clean(&row.id),
            crate::attend::humanize_since(row.requested_at, now),
            clean(&row.target),
        );
        if !row.signals.is_empty() {
            let _ = write!(out, "  [{}]", row.signals.join(", "));
        }
        if let Some(summary) = &row.summary {
            let _ = write!(out, "  {}", clean(summary));
        }
        out.push('\n');
        let _ = writeln!(out, "      next: {}", clean(&row.next.join("  ·  ")));
    }
    if reviews.more {
        out.push_str("  … more: --limit N\n");
    }
    let claims = &backlog.claims;
    header(
        &mut out,
        &format!("Claimed requests unanswered for over {age}"),
        claims,
    );
    for row in &claims.items {
        request_line(
            &mut out,
            row.claimed_at,
            now,
            &row.id,
            &row.kind,
            &row.from,
            &row.to,
        );
        request_tail(&mut out, row.work.as_deref(), &row.signals, &row.next);
    }
    if claims.more {
        out.push_str("  … more: --limit N\n");
    }
    if let Some(queued) = &backlog.queued {
        header(
            &mut out,
            &format!("Queued requests unclaimed for over {age}"),
            queued,
        );
        for row in &queued.items {
            request_line(
                &mut out,
                row.created_at,
                now,
                &row.id,
                &row.kind,
                &row.from,
                &row.to,
            );
            request_tail(&mut out, row.work.as_deref(), &row.signals, &row.next);
        }
        if queued.more {
            out.push_str("  … more: --limit N\n");
        }
    }
    if !backlog.liveness_checked {
        out.push_str("recipient liveness not checked: tendd listed no agents\n");
    }
    out.push_str("read-only: nothing was changed\n");
    out
}

fn request_line(
    out: &mut String,
    since: OffsetDateTime,
    now: OffsetDateTime,
    id: &str,
    kind: &str,
    from: &str,
    to: &str,
) {
    let _ = write!(
        out,
        "  {}  {:>4}  {}  {} → {}",
        clean(id),
        crate::attend::humanize_since(since, now),
        kind,
        clean(from),
        clean(to),
    );
}

fn request_tail(out: &mut String, work: Option<&str>, signals: &[&str], next: &[String]) {
    if let Some(work) = work {
        let _ = write!(out, "  {}", clean(work));
    }
    if !signals.is_empty() {
        let _ = write!(out, "  [{}]", signals.join(", "));
    }
    out.push('\n');
    let _ = writeln!(out, "      next: {}", clean(&next.join("  ·  ")));
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn review(id: &str, at: &str, session: Option<&str>) -> ReviewItem {
        let target = match session {
            Some(session) => serde_json::json!({"kind": "session", "session_id": session}),
            None => serde_json::json!({"kind": "work", "workspace": "tend", "work": "triage"}),
        };
        serde_json::from_value(serde_json::json!({
            "id": id, "generation": 2, "summary": "Ported the reader\nsecret detail",
            "target": target, "requested_at": at, "requested_by": {"kind": "agent"},
            "decision": {"deadline": "2026-12-10T00:00:00Z", "needed": "merge?"}
        }))
        .unwrap()
    }

    fn participant(session: &str, alias: Option<&str>, console: bool) -> serde_json::Value {
        serde_json::json!({
            "agent_kind": "claude_code", "agent_session_id": session, "pane": "%7",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
            "state": "idle", "alias": alias, "console": console,
        })
    }

    fn claim(
        id: &str,
        created: &str,
        claimed: Option<&str>,
        to: serde_json::Value,
    ) -> CollaborationRequest {
        let mut value = serde_json::json!({
            "id": id, "from": participant("s-from", Some("lead"), false), "to": to,
            "kind": "review", "body": "", "expects_reply": true, "work_mode": "read_only",
            "status": "claimed", "created_at": created,
            "workspace_id": "tend", "work_id": "triage",
        });
        if let Some(claimed) = claimed {
            value["claimed_at"] = claimed.into();
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn reviews_keep_only_old_open_items_without_bodies_by_default() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let live: HashSet<String> = ["alive".to_owned()].into();
        let items = vec![
            review("rv_old", "2026-12-12T12:00:00Z", Some("gone")),
            review("rv_alive", "2026-12-13T12:00:00Z", Some("alive")),
            review("rv_new", "2026-12-16T11:00:00Z", None),
        ];
        let section = review_rows(&items, true, now, cutoff, Some(&live), false);
        let ids: Vec<_> = section.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["rv_old", "rv_alive"]);
        // The page reached a fresh item, so nothing older can be unread.
        assert!(!section.more);
        assert_eq!(
            section.items[0].signals,
            [DEADLINE_PASSED, SESSION_NOT_TRACKED]
        );
        assert_eq!(section.items[1].signals, [DEADLINE_PASSED]);
        assert!(section.items[0].summary.is_none());
        assert_eq!(section.items[0].next[0], "tend review show rv_old");
        let json = serde_json::to_string(&section).unwrap();
        assert!(!json.contains("Ported"), "{json}");

        // Every row qualified and the page was full: more may be waiting.
        let full = review_rows(&items[..2], true, now, cutoff, None, true);
        assert!(full.more);
        assert_eq!(full.items[0].summary.as_deref(), Some("Ported the reader"));
        // Without a live table, no session is called missing.
        assert_eq!(full.items[0].signals, [DEADLINE_PASSED]);
    }

    #[test]
    fn a_decided_item_in_a_full_old_page_still_reports_more() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let mut decided = review("rv_decided", "2026-12-11T12:00:00Z", None);
        decided.disposition = Some(tend::review::ReviewDisposition {
            kind: tend::review::DispositionKind::Withdrawn,
            by: decided.requested_by.clone(),
            at: now,
            note: None,
            submission: None,
            accepted_patch: None,
        });
        let items = vec![decided, review("rv_old", "2026-12-12T12:00:00Z", None)];
        let section = review_rows(&items, true, now, cutoff, None, false);
        let ids: Vec<_> = section.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["rv_old"]);
        // Nothing read was newer than the cutoff, so older items may follow.
        assert!(section.more);
        assert!(!review_rows(&items, false, now, cutoff, None, false).more);
    }

    #[test]
    fn sections_default_without_row_types_implementing_default() {
        let reviews: Section<ReviewRow> = Section::default();
        let claims: Section<ClaimRow> = Section::default();
        assert!(reviews.items.is_empty() && !reviews.more && reviews.unavailable.is_none());
        assert!(claims.items.is_empty() && !claims.more && claims.unavailable.is_none());
        let json = serde_json::to_string(&claims).unwrap();
        assert_eq!(json, r#"{"items":[],"more":false}"#);
    }

    #[test]
    fn claims_are_aged_by_claim_and_flag_only_reliable_missing_recipients() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let live: HashSet<String> = ["s-live".to_owned()].into();
        let mut relayed = claim(
            "req_relayed",
            "2026-12-10T00:00:00Z",
            Some("2026-12-10T00:00:00Z"),
            participant("s-elsewhere", None, false),
        );
        relayed.source_node_id = Some(tend::fleet::NodeId::generate());
        let requests = vec![
            claim(
                "req_gone",
                "2026-12-12T00:00:00Z",
                Some("2026-12-12T01:00:00Z"),
                participant("s-dead", Some("impl"), false),
            ),
            claim(
                "req_live",
                "2026-12-11T00:00:00Z",
                Some("2026-12-11T00:05:00Z"),
                participant("s-live", None, false),
            ),
            // Created long ago but claimed recently: not yet stale.
            claim(
                "req_fresh_claim",
                "2026-12-01T00:00:00Z",
                Some("2026-12-16T10:00:00Z"),
                participant("s-live", None, false),
            ),
            claim(
                "req_human",
                "2026-12-01T00:00:00Z",
                Some("2026-12-01T00:00:00Z"),
                participant("", None, true),
            ),
            claim(
                "req_pending",
                "2026-12-13T00:00:00Z",
                None,
                participant("pending-pane:%9", None, false),
            ),
            relayed,
        ];
        let section = claim_rows(&requests, false, now, cutoff, Some(&live));
        let ids: Vec<_> = section.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["req_relayed", "req_live", "req_gone", "req_pending"]);
        let by_id = |id: &str| section.items.iter().find(|r| r.id == id).unwrap();
        assert_eq!(by_id("req_gone").signals, [RECIPIENT_NOT_TRACKED]);
        assert_eq!(by_id("req_gone").to, "@impl %7");
        assert_eq!(by_id("req_gone").work.as_deref(), Some("tend/triage"));
        assert_eq!(by_id("req_gone").age_secs, 4 * 86_400 + 11 * 3_600);
        assert!(by_id("req_gone").next[1].starts_with("tend status --all"));
        assert!(by_id("req_live").signals.is_empty());
        assert_eq!(by_id("req_live").next.len(), 1);
        assert!(by_id("req_relayed").signals.is_empty());
        assert_eq!(by_id("req_pending").signals, [RECIPIENT_UNREGISTERED]);

        // No live table: only the placeholder recipient is judged.
        let unchecked = claim_rows(&requests, true, now, cutoff, None);
        assert!(unchecked.more);
        assert!(unchecked
            .items
            .iter()
            .all(|r| r.id == "req_pending" || r.signals.is_empty()));
    }

    #[test]
    fn render_lists_ids_ages_next_steps_and_unavailable_sections() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let backlog = Backlog {
            older_than_secs: 86_400,
            cutoff,
            liveness_checked: false,
            reviews: review_rows(
                &[review("rv_old", "2026-12-12T12:00:00Z", None)],
                false,
                now,
                cutoff,
                None,
                false,
            ),
            claims: Section::unavailable("this tendd cannot page requests".into()),
            queued: None,
        };
        let out = render(&backlog, now);
        assert!(
            out.starts_with("Open review results older than 1d (1)\n"),
            "{out}"
        );
        assert!(
            out.contains("  rv_old    4d  work tend/triage  [deadline_passed]\n"),
            "{out}"
        );
        assert!(out.contains("next: tend review show rv_old"), "{out}");
        assert!(
            out.contains("Claimed requests unanswered for over 1d (0)\n"),
            "{out}"
        );
        assert!(
            out.contains("unavailable: this tendd cannot page requests"),
            "{out}"
        );
        assert!(out.contains("recipient liveness not checked"), "{out}");
        assert!(out.ends_with("read-only: nothing was changed\n"), "{out}");
        assert!(!out.contains("Ported"), "{out}");
        assert!(out.contains("  by signal: deadline_passed 1\n"), "{out}");
        // Without --queued there is no queued section, in text or JSON.
        assert!(!out.contains("Queued requests"), "{out}");
        let json = serde_json::to_value(&backlog).unwrap();
        assert!(json.get("queued").is_none(), "{json}");
        assert!(json["claims"].get("signal_counts").is_none(), "{json}");
        assert_eq!(json["reviews"]["signal_counts"]["deadline_passed"], 1);
    }

    fn interrupted(mut request: CollaborationRequest) -> CollaborationRequest {
        request.interruption = Some(
            serde_json::from_value(serde_json::json!({
                "request_id": request.id, "reason": "agent_exited", "active": true,
                "observed_at": "2026-12-12T00:00:00Z", "reset_at": null,
                "action_request_id": null, "decision": null,
            }))
            .unwrap(),
        );
        request
    }

    #[test]
    fn claims_count_signals_and_only_the_original_interruption_suggests_retire() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let live: HashSet<String> = ["s-live".to_owned()].into();
        let old = Some("2026-12-12T00:00:00Z");
        let mut mirror = interrupted(claim(
            "req_mirror",
            "2026-12-12T00:00:00Z",
            old,
            participant("s-live", None, false),
        ));
        // A recovery record mirrors its parent's interruption.
        mirror.interruption.as_mut().unwrap().request_id = "req_parent".into();
        let requests = vec![
            interrupted(claim(
                "req_int",
                "2026-12-12T00:00:00Z",
                old,
                participant("s-dead", None, false),
            )),
            claim(
                "req_unreg",
                "2026-12-12T00:00:00Z",
                old,
                participant("pending-pane:%9", None, false),
            ),
            mirror,
        ];
        let section = claim_rows(&requests, true, now, cutoff, Some(&live));
        let by_id = |id: &str| section.items.iter().find(|r| r.id == id).unwrap();
        assert_eq!(
            by_id("req_int").signals,
            [INTERRUPTED, RECIPIENT_NOT_TRACKED]
        );
        assert!(by_id("req_int").next[1].starts_with("tend msg retire req_int"));
        assert_eq!(by_id("req_unreg").signals, [RECIPIENT_UNREGISTERED]);
        assert!(
            by_id("req_unreg").next[1].contains("pane %7 never registered"),
            "{:?}",
            by_id("req_unreg").next
        );
        assert!(by_id("req_mirror").signals.is_empty());
        assert_eq!(by_id("req_mirror").next.len(), 1);
        let counts: Vec<_> = section
            .signal_counts
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect();
        assert_eq!(
            counts,
            [
                (INTERRUPTED, 1),
                (RECIPIENT_NOT_TRACKED, 1),
                (RECIPIENT_UNREGISTERED, 1)
            ]
        );
    }

    fn queued(
        id: &str,
        created: &str,
        to: serde_json::Value,
        notice: bool,
    ) -> CollaborationRequest {
        let mut value = serde_json::json!({
            "id": id, "from": participant("s-from", Some("lead"), false), "to": to,
            "kind": if notice { "notice" } else { "review" }, "body": "secret task body",
            "expects_reply": !notice, "work_mode": "read_only",
            "status": "queued", "created_at": created,
        });
        if notice {
            value["notify"] = false.into();
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn queued_rows_flag_quiet_and_unregistered_with_safe_previews() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let live: HashSet<String> = ["s-live".to_owned()].into();
        let to = |session: &str| participant(session, None, false);
        let requests = vec![
            queued("req_quiet", "2026-12-13T00:00:00Z", to("s-live"), true),
            queued(
                "req_pending",
                "2026-12-10T00:00:00Z",
                to("pending-pane:%9"),
                false,
            ),
            queued("req_waiting", "2026-12-14T00:00:00Z", to("s-live"), false),
            // Too young, even though its recipient is gone.
            queued("req_fresh", "2026-12-16T11:00:00Z", to("s-gone"), false),
            // Operator questions belong to `tend review queue`.
            queued(
                "req_human",
                "2026-12-01T00:00:00Z",
                participant("", None, true),
                false,
            ),
        ];
        let section = queued_rows(&requests, false, now, 86_400, Some(&live));
        let ids: Vec<_> = section.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["req_pending", "req_quiet", "req_waiting"]);
        let by_id = |id: &str| section.items.iter().find(|r| r.id == id).unwrap();

        let pending = by_id("req_pending");
        assert_eq!(pending.signals, [RECIPIENT_UNREGISTERED]);
        assert_eq!(pending.age_secs, 6 * 86_400 + 12 * 3_600);
        assert!(pending.next[1].starts_with("tend status --all"));
        assert!(pending.next[2]
            .starts_with("tend msg expire --older-than 86400s --request-id req_pending --dry-run"));

        let quiet = by_id("req_quiet");
        assert_eq!(quiet.signals, [QUIET_NOTICE]);
        assert!(quiet.next[1].contains("--request-id req_quiet --quiet-only --dry-run"));

        // A live recipient's queue drains on its own: inspect only.
        assert!(by_id("req_waiting").signals.is_empty());
        assert_eq!(by_id("req_waiting").next.len(), 1);

        assert_eq!(section.signal_counts[QUIET_NOTICE], 1);
        assert_eq!(section.signal_counts[RECIPIENT_UNREGISTERED], 1);
        let json = serde_json::to_string(&section).unwrap();
        assert!(!json.contains("secret task body"), "{json}");

        let backlog = Backlog {
            older_than_secs: 86_400,
            cutoff: now - time::Duration::days(1),
            liveness_checked: true,
            reviews: Section::default(),
            claims: Section::default(),
            queued: Some(section),
        };
        let out = render(&backlog, now);
        assert!(
            out.contains("Queued requests unclaimed for over 1d (3)\n"),
            "{out}"
        );
        assert!(
            out.contains("  by signal: quiet_notice 1 · recipient_unregistered 1\n"),
            "{out}"
        );
        assert!(!out.contains("secret task body"), "{out}");
    }
}
