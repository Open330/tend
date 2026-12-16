//! `tend review backlog` — a read-only triage list of what has sat too long:
//! open review results and requests a recipient claimed but never answered.
//!
//! Each row carries its stable id, its age and the commands that act on it;
//! nothing here changes the store. Reads are bounded: one oldest-first page
//! of open review items and one metadata-only page of claimed requests whose
//! creation already predates the cutoff, so no body and no full history is
//! ever transferred.

use anyhow::Result;
use serde::Serialize;
use std::collections::HashSet;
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
}

// Not derived: a derive would demand `T: Default` of every row type.
impl<T> Default for Section<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            more: false,
            unavailable: None,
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
pub(super) struct Backlog {
    pub older_than_secs: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub cutoff: OffsetDateTime,
    /// Whether recipient signals were judged against this host's agents.
    pub liveness_checked: bool,
    pub reviews: Section<ReviewRow>,
    pub claims: Section<ClaimRow>,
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
        Err(error) => Section {
            unavailable: Some(error.to_string()),
            ..Section::default()
        },
    };
    let claims = read_claims(client, now, cutoff, limit, live.as_ref()).await;
    let backlog = Backlog {
        older_than_secs: args.older_than.whole_seconds(),
        cutoff,
        liveness_checked: live.is_some(),
        reviews,
        claims,
    };
    if args.json {
        println!("{}", serde_json::to_string(&backlog)?);
    } else {
        print!("{}", render(&backlog, now));
    }
    Ok(())
}

/// One bounded metadata page of claimed requests created before the cutoff.
async fn read_claims(
    client: &Client,
    now: OffsetDateTime,
    cutoff: OffsetDateTime,
    limit: usize,
    live: Option<&HashSet<String>>,
) -> Section<ClaimRow> {
    // A claim is never older than its request, so filtering creation time
    // in the store keeps every candidate; the claim time is judged here.
    let query = CollaborationQuery {
        status: Some(RequestStatus::Claimed),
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
        Ok(result) if result.legacy_requests.is_some() => Section {
            unavailable: Some(
                "this tendd cannot page requests; restart it with the same tend build".into(),
            ),
            ..Section::default()
        },
        Ok(result) => claim_rows(
            &result.page.requests,
            result.page.has_more,
            now,
            cutoff,
            live,
        ),
        Err(error) => Section {
            unavailable: Some(error.to_string()),
            ..Section::default()
        },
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
            ReviewRow {
                id: item.id.clone(),
                generation: item.generation,
                requested_at: item.requested_at,
                age_secs: (now - item.requested_at).whole_seconds().max(0),
                target: super::describe_target(&item.target),
                summary: summaries.then(|| clip(super::first_line(&item.summary), 100)),
                signals,
                next: vec![
                    format!("tend review show {}", item.id),
                    format!("tend review accept|return|withdraw {} --note TEXT", item.id),
                ],
            }
        })
        .collect();
    // Oldest first: more can be waiting only while the page has not yet
    // reached an item newer than the cutoff. A decided item dropped from
    // the page says nothing about what follows it.
    let more = has_more && items.iter().all(|item| item.requested_at <= cutoff);
    Section {
        items: rows,
        more,
        unavailable: None,
    }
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
    Section {
        items: rows,
        more: has_more,
        unavailable: None,
    }
}

fn claim_row(
    request: &CollaborationRequest,
    claimed_at: OffsetDateTime,
    now: OffsetDateTime,
    live: Option<&HashSet<String>>,
) -> ClaimRow {
    let mut signals = Vec::new();
    if request.interruption.is_some() {
        signals.push(INTERRUPTED);
    }
    if let Some(signal) = recipient_signal(request, live) {
        signals.push(signal);
    }
    let id = &request.id;
    let mut next = vec![format!("tend msg list --scope all --request-id {id}")];
    if request.interruption.is_some() {
        next.push(format!(
            "tend msg retire {id} --reason TEXT --evidence TEXT   (preview; --execute retires)"
        ));
    } else if !signals.is_empty() {
        next.push("tend status --all   (confirm the recipient is gone before acting)".into());
    }
    ClaimRow {
        id: id.clone(),
        kind: serde_json::to_value(request.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        created_at: request.created_at,
        claimed_at,
        age_secs: (now - claimed_at).whole_seconds().max(0),
        from: who(&request.from),
        to: who(&request.to),
        work: match (&request.workspace_id, &request.work_id) {
            (Some(workspace), Some(work)) => Some(format!("{workspace}/{work}")),
            (None, Some(work)) => Some(work.clone()),
            _ => None,
        },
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
    if session.starts_with("pending-pane:") || session.starts_with("pending-launch:") {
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

pub(super) fn render(backlog: &Backlog, now: OffsetDateTime) -> String {
    let mut out = String::new();
    let age = crate::attend::humanize_since(backlog.cutoff, now);
    let reviews = &backlog.reviews;
    let _ = writeln!(
        out,
        "Open review results older than {age} ({}{})",
        reviews.items.len(),
        if reviews.more { "+" } else { "" }
    );
    if let Some(why) = &reviews.unavailable {
        let _ = writeln!(out, "  unavailable: {}", clean(why));
    }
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
    let _ = writeln!(
        out,
        "Claimed requests unanswered for over {age} ({}{})",
        claims.items.len(),
        if claims.more { "+" } else { "" }
    );
    if let Some(why) = &claims.unavailable {
        let _ = writeln!(out, "  unavailable: {}", clean(why));
    }
    for row in &claims.items {
        let _ = write!(
            out,
            "  {}  {:>4}  {}  {} → {}",
            clean(&row.id),
            crate::attend::humanize_since(row.claimed_at, now),
            row.kind,
            clean(&row.from),
            clean(&row.to),
        );
        if let Some(work) = &row.work {
            let _ = write!(out, "  {}", clean(work));
        }
        if !row.signals.is_empty() {
            let _ = write!(out, "  [{}]", row.signals.join(", "));
        }
        out.push('\n');
        let _ = writeln!(out, "      next: {}", clean(&row.next.join("  ·  ")));
    }
    if claims.more {
        out.push_str("  … more: --limit N\n");
    }
    if !backlog.liveness_checked {
        out.push_str("recipient liveness not checked: tendd listed no agents\n");
    }
    out.push_str("read-only: nothing was changed\n");
    out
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
            claims: Section {
                unavailable: Some("this tendd cannot page requests".into()),
                ..Section::default()
            },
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
    }
}
