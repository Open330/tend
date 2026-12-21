//! `tend review backlog` — a read-only triage list of what has sat too long:
//! open review results, requests a recipient claimed but never answered and,
//! with `--queued`, requests nobody claimed. `--plan` adds disjoint triage
//! batches; without it the output and JSON keep their old shape.
//! `--critical` lists only held P0 recoveries (`worker_launch_closed`,
//! `binding_unavailable`) at any age, which the default 24h age would hide
//! during their first day.
//!
//! Each row carries its stable id, its age and the commands that act on it;
//! nothing here changes the store. Reads are bounded: one oldest-first page
//! of open review items and one metadata-only page per request section whose
//! creation already predates the cutoff, so no body and no full history is
//! ever transferred. `--critical` alone walks up to [`CRITICAL_PAGES`]
//! metadata pages per section, because held rows can sit behind ordinary
//! ones; `--limit` then cuts the held rows found, not the rows read.

use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use tend::collaboration::{
    CollaborationCursor, CollaborationPage, CollaborationQuery, CollaborationReadView,
    CollaborationRequest, MailboxScope, Participant, RequestMailbox, RequestStatus,
};
use tend::ipc::Client;
use tend::review::{ReviewItem, ReviewQuery, ReviewTarget};
use time::OffsetDateTime;

/// Rows per section unless `--limit` says otherwise.
pub(super) const DEFAULT_LIMIT: usize = 20;
/// Most rows per section one call reads.
pub(super) const MAX_LIMIT: usize = 100;
/// Most metadata pages of [`MAX_LIMIT`] requests a `--critical` section
/// walks: deep enough to reach held rows behind a busy queue, bounded so
/// one call never reads the whole store.
pub(super) const CRITICAL_PAGES: usize = 10;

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
/// A queued request whose worker launch closed after delivery began: tend
/// holds it as a P0 recovery. A wake may have reached the worker, so
/// delivery is uncertain; it is neither awaiting registration nor safe to
/// expire or resend.
pub(super) const WORKER_LAUNCH_CLOSED: &str = "worker_launch_closed";
/// A request whose recipient lost its agent binding after delivery began (a
/// wake was recorded, or it was claimed): tend holds it as a P0 recovery.
/// A missing agent row does not prove the process exited and delivery is
/// uncertain, so neither a retire nor a resend is offered.
pub(super) const BINDING_UNAVAILABLE: &str = "binding_unavailable";
/// The held P0 recoveries `--critical` lists, at any age by default.
pub(super) const CRITICAL_SIGNALS: &[&str] = &[WORKER_LAUNCH_CLOSED, BINDING_UNAVAILABLE];
/// Where a held request's recovery item is answered; the default page is
/// too short to be sure it is listed.
const RECOVERY_QUEUE: &str = "tend review queue --filter questions --limit 500";
/// The age when `--older-than` is not given and `--critical` is not set.
const DEFAULT_AGE: time::Duration = time::Duration::hours(24);

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags
pub(crate) struct BacklogArgs {
    /// Only what has waited longer than this (24h, 3d, 90m). Default 24h;
    /// with --critical, any age unless given.
    #[arg(
        long,
        value_name = "DUR",
        value_parser = crate::review_decline::parse_age
    )]
    older_than: Option<time::Duration>,
    /// Rows per section (at most 100). Default 20; with --critical, 100
    /// unless given, and it counts held rows found, not rows read.
    #[arg(long)]
    limit: Option<usize>,
    /// Only held P0 recoveries (`worker_launch_closed`, `binding_unavailable`)
    /// among claimed and queued requests, however fresh: the default 24h
    /// age hides them while they matter most. It looks through up to 1000
    /// of the newest requests per section for them, so --limit 1 still
    /// finds one behind many ordinary rows, and says so when it stopped
    /// before the end. An explicit --older-than or --limit still applies.
    /// Review results are not read.
    #[arg(long)]
    critical: bool,
    /// Also print each review result's first summary line. Request bodies
    /// are never read.
    #[arg(long)]
    summaries: bool,
    /// Also list requests still queued (never claimed) past the age,
    /// including quiet notices and ones for unregistered panes.
    #[arg(long)]
    queued: bool,
    /// Group the rows into disjoint triage batches with exact ids and
    /// read-only inspect / preview commands. Text output then lists section
    /// counts and the batches instead of every row; JSON adds `plan`.
    #[arg(long)]
    plan: bool,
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
    /// Present (true) only with `--critical`, when the scan stopped before
    /// the oldest request (page cap, a stuck cursor or a failed page): held
    /// rows may remain unread however `--limit` is set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub scan_incomplete: bool,
}

// Not derived: a derive would demand `T: Default` of every row type.
impl<T> Default for Section<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            more: false,
            unavailable: None,
            signal_counts: BTreeMap::new(),
            scan_incomplete: false,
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
            scan_incomplete: false,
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
    /// Present (true) only with `--critical`: request sections hold only
    /// held P0 recoveries and review results were not read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub critical: bool,
    pub reviews: Section<ReviewRow>,
    pub claims: Section<ClaimRow>,
    /// Present only with `--queued`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<Section<QueuedRow>>,
    /// Present only with `--plan`: the rows read, grouped into disjoint
    /// triage batches per section.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Vec<Batch>>,
}

/// One triage group: exact ids, a command to inspect them, and a guarded
/// preview only where one exists. Nothing here acts in bulk.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Batch {
    pub section: &'static str,
    pub category: &'static str,
    pub reason: &'static str,
    pub ids: Vec<String>,
    pub inspect: String,
    /// A previewing command; it changes nothing as printed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// What is deliberately not offered in bulk, and the per-item step.
    pub manual: &'static str,
}

/// Review batches, most actionable first.
const REVIEW_BATCHES: &[(&str, &str, &str)] = &[
    (
        DEADLINE_PASSED,
        "the decision deadline passed",
        "decide each one: tend review accept|return|withdraw ID --note TEXT (never in bulk)",
    ),
    (
        SESSION_NOT_TRACKED,
        "this host does not track the reviewed session; that is not proof it ended",
        "confirm with tend status --all, then decide each one; withdrawal is per item",
    ),
    (
        "waiting",
        "open past the age with no other signal",
        "decide each one after reading it",
    ),
];

/// The per-item step for a held `binding_unavailable` request.
const BINDING_MANUAL: &str = "do not retire or resend blindly; inspect the request and \
     tend status --all (a missing agent row does not prove the process exited), then answer \
     its recovery item in tend review queue --filter questions --limit 500 with an explicit \
     decision (wait and recheck, safe handoff, or stop), one id at a time";
const BINDING_REASON: &str = "P0 recovery: the recipient's agent binding is unavailable after \
     delivery began; delivery and execution are uncertain";

/// Claim batches, most actionable first.
const CLAIM_BATCHES: &[(&str, &str, &str)] = &[
    (BINDING_UNAVAILABLE, BINDING_REASON, BINDING_MANUAL),
    (
        INTERRUPTED,
        "tend recorded the attempt as interrupted",
        "retire runs one id at a time and only with --execute, reason and evidence",
    ),
    (
        RECIPIENT_UNREGISTERED,
        "the recipient pane never registered an agent",
        "confirm the pane with tend status --all; no bulk action exists for a claim",
    ),
    (
        RECIPIENT_NOT_TRACKED,
        "this host does not track the recipient; that is not proof it is gone",
        "confirm with tend status --all; an active claim is never closed from here",
    ),
    (
        "waiting",
        "claimed past the age with no other signal; the recipient may still answer",
        "ask the recipient, or wait; nothing here closes it",
    ),
];

/// Queued batches, most actionable first. A closed worker launch comes
/// before everything: it is a P0 recovery whose delivery is uncertain.
const QUEUED_BATCHES: &[(&str, &str, &str)] = &[
    (
        WORKER_LAUNCH_CLOSED,
        "P0 recovery: the worker launch closed after delivery began; delivery is uncertain",
        "do not expire or resend; check tend workers and the pane, then answer the \
         recovery item in tend review queue --filter questions --limit 500, one id at a time",
    ),
    (BINDING_UNAVAILABLE, BINDING_REASON, BINDING_MANUAL),
    (
        INTERRUPTED,
        "tend recorded the attempt as interrupted",
        "retire runs one id at a time and only with --execute, reason and evidence",
    ),
    (
        RECIPIENT_UNREGISTERED,
        "still awaiting its recipient's registration",
        "confirm the pane with tend status --all, then follow each row's own preview",
    ),
    (
        QUIET_NOTICE,
        "a quiet notice that waits for the recipient's next user turn",
        "follow each row's own expiry preview; no bulk expiry is offered",
    ),
    (
        RECIPIENT_NOT_TRACKED,
        "this host does not track the recipient; that is not proof it is gone",
        "confirm with tend status --all, then follow each row's own preview",
    ),
    (
        "waiting",
        "unclaimed past the age; a live recipient drains it at its next turn",
        "wait; nothing here closes it",
    ),
];

/// The first batch whose signal a row carries, or the catch-all last one.
fn batch_of(table: &[(&'static str, &str, &str)], signals: &[&str]) -> usize {
    table
        .iter()
        .position(|(signal, _, _)| signals.contains(signal))
        .unwrap_or(table.len() - 1)
}

/// A word the shell passes through unchanged.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.:@%+/".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// `command` with `$id` for every id, as one line.
fn each(ids: &[String], command: &str) -> String {
    if let [id] = ids {
        return command.replace("\"$id\"", &shell_word(id));
    }
    let words: Vec<String> = ids.iter().map(|id| shell_word(id)).collect();
    format!("for id in {}; do {command}; done", words.join(" "))
}

fn batches(
    section: &'static str,
    table: &[(&'static str, &'static str, &'static str)],
    rows: &[(&str, &[&'static str])],
    inspect: &str,
    preview: impl Fn(&str) -> Option<&'static str>,
) -> Vec<Batch> {
    let mut grouped: Vec<Vec<String>> = vec![Vec::new(); table.len()];
    for (id, signals) in rows {
        grouped[batch_of(table, signals)].push((*id).to_owned());
    }
    table
        .iter()
        .zip(grouped)
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(&(category, reason, manual), ids)| Batch {
            section,
            category,
            reason,
            inspect: each(&ids, inspect),
            preview: preview(category).map(|command| each(&ids, command)),
            manual,
            ids,
        })
        .collect()
}

const MSG_INSPECT: &str = "tend msg list --scope all --request-id \"$id\"";
const RETIRE_PREVIEW: &str = "tend msg retire \"$id\" --reason TEXT --evidence TEXT";

/// Disjoint batches over the review, claim and (with `--queued`) queued
/// rows read. Only a request tend itself recorded as interrupted gets a
/// preview: `tend msg retire` previews unless given `--execute`. A closed
/// worker launch gets none: its delivery is uncertain.
pub(super) fn plan(
    reviews: &Section<ReviewRow>,
    claims: &Section<ClaimRow>,
    queued: Option<&Section<QueuedRow>>,
) -> Vec<Batch> {
    let review_rows: Vec<(&str, &[&'static str])> = reviews
        .items
        .iter()
        .map(|row| (row.id.as_str(), row.signals.as_slice()))
        .collect();
    let claim_rows: Vec<(&str, &[&'static str])> = claims
        .items
        .iter()
        .map(|row| (row.id.as_str(), row.signals.as_slice()))
        .collect();
    let mut plan = batches(
        "reviews",
        REVIEW_BATCHES,
        &review_rows,
        "tend review show \"$id\"",
        |_| None,
    );
    plan.extend(batches(
        "claims",
        CLAIM_BATCHES,
        &claim_rows,
        MSG_INSPECT,
        |category| (category == INTERRUPTED).then_some(RETIRE_PREVIEW),
    ));
    if let Some(queued) = queued {
        let rows: Vec<(&str, &[&'static str])> = queued
            .items
            .iter()
            .map(|row| (row.id.as_str(), row.signals.as_slice()))
            .collect();
        plan.extend(batches(
            "queued",
            QUEUED_BATCHES,
            &rows,
            MSG_INSPECT,
            |category| (category == INTERRUPTED).then_some(RETIRE_PREVIEW),
        ));
    }
    plan
}

/// What one call reads, after defaults: an explicit `--older-than` or
/// `--limit` always wins, and `--critical` only changes the defaults.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub older_than: time::Duration,
    pub limit: usize,
    pub queued: bool,
    pub critical: bool,
}

pub(super) fn scope(
    older_than: Option<time::Duration>,
    limit: Option<usize>,
    queued: bool,
    critical: bool,
) -> Scope {
    let (age, rows) = if critical {
        // A held recovery matters from its first minute, and a busy host's
        // newest-first page must reach it among ordinary queued rows.
        (time::Duration::ZERO, MAX_LIMIT)
    } else {
        (DEFAULT_AGE, DEFAULT_LIMIT)
    };
    Scope {
        older_than: older_than.unwrap_or(age),
        limit: limit.unwrap_or(rows).clamp(1, MAX_LIMIT),
        queued: queued || critical,
        critical,
    }
}

/// Only the rows carrying a held P0 recovery signal; counts follow them.
fn critical_only<T, S>(section: Section<T>, signals: S) -> Section<T>
where
    S: Fn(&T) -> &[&'static str],
{
    if section.unavailable.is_some() {
        return section;
    }
    let more = section.more;
    let items: Vec<T> = section
        .items
        .into_iter()
        .filter(|row| signals(row).iter().any(|s| CRITICAL_SIGNALS.contains(s)))
        .collect();
    Section::new(items, more, signals)
}

/// Collects held P0 recoveries across newest-first metadata pages, each
/// request once, for `--critical`. Pure, so the paging rules are testable
/// without a daemon.
#[derive(Debug, Default)]
pub(super) struct HeldScan {
    seen: HashSet<String>,
    held: Vec<CollaborationRequest>,
    pages: usize,
    cursor: Option<CollaborationCursor>,
    /// The scan stopped before the oldest request.
    incomplete: bool,
}

impl HeldScan {
    /// Keeps the page's held requests not seen before and returns the
    /// cursor of the next page to read, or `None` once the scan is over.
    /// It stops early, marked incomplete, at the page cap, on a page that
    /// brought no new request, or when the cursor is missing or does not
    /// move: a misbehaving store can never keep it looping.
    pub(super) fn take(&mut self, page: CollaborationPage) -> Option<CollaborationCursor> {
        self.pages += 1;
        let mut progressed = false;
        for request in page.requests {
            if !self.seen.insert(request.id.clone()) {
                continue;
            }
            progressed = true;
            if launch_closed(&request) || binding_lost(&request) {
                self.held.push(request);
            }
        }
        if !page.has_more {
            return None;
        }
        let next = page
            .next_cursor
            .filter(|next| progressed && self.cursor.as_ref() != Some(next));
        if next.is_none() || self.pages >= CRITICAL_PAGES {
            self.incomplete = true;
            return None;
        }
        self.cursor.clone_from(&next);
        next
    }
}

/// What a `--critical` scan of one section found.
pub(super) struct HeldRead {
    pub requests: Vec<CollaborationRequest>,
    pub incomplete: bool,
    /// Why a later page failed; the held rows already found are kept.
    pub stopped: Option<String>,
}

/// Walks at most [`CRITICAL_PAGES`] metadata pages of requests in `status`
/// created before the cutoff, keeping only held recoveries. Only a failed
/// first page fails the section.
async fn read_held(
    client: &Client,
    status: RequestStatus,
    cutoff: OffsetDateTime,
) -> Result<HeldRead, String> {
    let mut scan = HeldScan::default();
    let mut cursor = None;
    let mut stopped = None;
    loop {
        match read_page(client, status, cutoff, MAX_LIMIT, cursor.take()).await {
            Ok(page) => match scan.take(page) {
                Some(next) => cursor = Some(next),
                None => break,
            },
            Err(why) if scan.pages == 0 => return Err(why),
            Err(why) => {
                scan.incomplete = true;
                stopped = Some(format!("scan stopped after page {}: {why}", scan.pages));
                break;
            }
        }
    }
    Ok(HeldRead {
        requests: scan.held,
        incomplete: scan.incomplete,
        stopped,
    })
}

/// One `--critical` section: its held rows, already sorted oldest first by
/// `rows`, cut to `limit` only after filtering. Counts cover every held row
/// found; `more` says the cut or the scan left some out.
pub(super) fn held_section<T, S>(
    read: Result<HeldRead, String>,
    limit: usize,
    rows: impl FnOnce(&[CollaborationRequest], bool) -> Section<T>,
    signals: S,
) -> Section<T>
where
    S: Fn(&T) -> &[&'static str],
{
    let read = match read {
        Ok(read) => read,
        Err(why) => return Section::unavailable(why),
    };
    let all = critical_only(rows(&read.requests, read.incomplete), signals);
    let mut section = Section {
        more: all.more || all.items.len() > limit,
        unavailable: read.stopped,
        scan_incomplete: read.incomplete,
        ..all
    };
    section.items.truncate(limit);
    section
}

pub(super) async fn run(client: &Client, args: BacklogArgs) -> Result<()> {
    let now = OffsetDateTime::now_utc();
    let scope = scope(args.older_than, args.limit, args.queued, args.critical);
    let cutoff = now - scope.older_than;
    let limit = scope.limit;
    // Liveness is only a signal when the daemon answered with agents: an
    // empty table (fresh daemon, failed read) would flag every recipient.
    let live: Option<HashSet<String>> = client
        .snapshot()
        .await
        .ok()
        .filter(|agents| !agents.is_empty())
        .map(|agents| agents.into_iter().map(|agent| agent.session_id).collect());
    let reviews = if scope.critical {
        // Review results are never held recoveries; `render` says so.
        Section::default()
    } else {
        match client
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
        }
    };
    let older_than_secs = scope.older_than.whole_seconds();
    let (claims, queued) = if scope.critical {
        // Held rows can sit behind any number of ordinary ones, so scan
        // pages for them and apply the limit to what was found.
        let claims = held_section(
            read_held(client, RequestStatus::Claimed, cutoff).await,
            limit,
            |requests, more| claim_rows(requests, more, now, cutoff, live.as_ref()),
            |row: &ClaimRow| row.signals.as_slice(),
        );
        let queued = held_section(
            read_held(client, RequestStatus::Queued, cutoff).await,
            limit,
            |requests, more| queued_rows(requests, more, now, older_than_secs, live.as_ref()),
            |row: &QueuedRow| row.signals.as_slice(),
        );
        (claims, Some(queued))
    } else {
        let claims = match read_requests(client, RequestStatus::Claimed, cutoff, limit).await {
            Ok((requests, has_more)) => claim_rows(&requests, has_more, now, cutoff, live.as_ref()),
            Err(why) => Section::unavailable(why),
        };
        let queued = if scope.queued {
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
        (claims, queued)
    };
    let backlog = Backlog {
        older_than_secs,
        cutoff,
        liveness_checked: live.is_some(),
        critical: scope.critical,
        plan: args.plan.then(|| plan(&reviews, &claims, queued.as_ref())),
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
    read_page(client, status, cutoff, limit, None)
        .await
        .map(|page| (page.requests, page.has_more))
}

/// One metadata page of requests in `status` created before the cutoff,
/// starting after `cursor` when one is given.
async fn read_page(
    client: &Client,
    status: RequestStatus,
    cutoff: OffsetDateTime,
    limit: usize,
    cursor: Option<CollaborationCursor>,
) -> Result<CollaborationPage, String> {
    // A claim is never older than its request, so filtering creation time
    // in the store keeps every candidate; the claim time is judged later.
    let query = CollaborationQuery {
        status: Some(status),
        until: Some(cutoff),
        limit: Some(limit),
        cursor,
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
        Ok(result) => Ok(result.page),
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
    if launch_closed(request) {
        // Its placeholder recipient is a closed launch, not one still
        // registering, so no recipient signal joins it.
        signals.push(WORKER_LAUNCH_CLOSED);
        return signals;
    }
    if binding_lost(request) {
        // It replaces `interrupted`, whose retire preview would treat a
        // missing row as proof the recipient is gone, and the recipient
        // signals, which say the same thing less precisely.
        signals.push(BINDING_UNAVAILABLE);
        return signals;
    }
    if request.peer_interrupted() {
        signals.push(INTERRUPTED);
    }
    if let Some(signal) = recipient_signal(request, live) {
        signals.push(signal);
    }
    signals
}

/// A queued original that tend holds because its worker launch closed after
/// delivery began. Recovery records mirroring it do not qualify.
fn launch_closed(request: &CollaborationRequest) -> bool {
    request.status == RequestStatus::Queued
        && request.peer_interrupted()
        && request
            .interruption
            .as_ref()
            .is_some_and(|info| info.reason == WORKER_LAUNCH_CLOSED)
}

/// An original tend holds because its recipient's agent binding vanished
/// after delivery began. Recovery records mirroring it do not qualify.
fn binding_lost(request: &CollaborationRequest) -> bool {
    request.peer_interrupted()
        && request
            .interruption
            .as_ref()
            .is_some_and(|info| info.reason == BINDING_UNAVAILABLE)
}

/// `recovery ID; ` for an open recovery item tend has already opened.
fn recovery_id(request: &CollaborationRequest) -> Option<String> {
    request
        .interruption
        .as_ref()
        .filter(|info| info.active)
        .and_then(|info| info.action_request_id.as_deref())
        .filter(|action| !action.is_empty())
        .map(|action| shell_word(&clean(action)))
}

/// Read-only steps for a held `binding_unavailable` request: inspect, look
/// for the recipient, read the existing recovery item, and answer it with
/// an explicit decision. Nothing retires, expires or resends.
fn binding_steps(request: &CollaborationRequest) -> Vec<String> {
    let session = clean(&request.to.agent_session_id);
    let mut steps = vec![format!(
        "tend status --all   (look for recipient {} in pane {}; a missing agent row does not \
         prove the process exited)",
        if session.is_empty() {
            "?"
        } else {
            session.as_str()
        },
        clean(&request.to.pane)
    )];
    let recovery = recovery_id(request);
    if let Some(action) = &recovery {
        steps.push(format!(
            "tend msg list --scope all --request-id {action}   (read recovery item {action} \
             before deciding)"
        ));
    }
    let why = if request.status == RequestStatus::Claimed {
        "it was claimed, so work may have run"
    } else if request.wake_delivery.is_some() || request.notified_at.is_some() {
        "a wake was recorded, so the recipient may have read it"
    } else {
        "delivery is uncertain"
    };
    let item = recovery.map_or_else(
        || "answer its recovery item once it appears".to_owned(),
        |action| format!("recovery {action}; answer it"),
    );
    steps.push(format!(
        "{RECOVERY_QUEUE}   ({item} with an explicit decision: wait and recheck, safe handoff \
         to a worker you checked, or stop; {why}: do not retire or resend blindly)"
    ));
    steps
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
    if signals.contains(&BINDING_UNAVAILABLE) {
        next.extend(binding_steps(request));
    } else if signals.contains(&INTERRUPTED) {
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
    if signals.contains(&WORKER_LAUNCH_CLOSED) {
        // A wake may have reached the worker: expiring would call it
        // undelivered and resending could run the work twice.
        next.push("tend workers   (inspect the closed launch and its pane)".into());
        // The default queue page can omit the recovery item on a busy host.
        let recovery = recovery_id(request)
            .map(|action| format!("recovery {action}; "))
            .unwrap_or_default();
        next.push(format!(
            "{RECOVERY_QUEUE}   ({recovery}answer its recovery item once it appears; delivery \
             is uncertain: do not expire or resend)"
        ));
    } else if signals.contains(&BINDING_UNAVAILABLE) {
        // Expiry would call a possibly-read wake undelivered.
        next.extend(binding_steps(request));
    } else if signals.contains(&INTERRUPTED) {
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

/// The text view. With a plan, each section shows only its heading and
/// counts and the batches carry the ids, so no row is printed twice.
pub(super) fn render(backlog: &Backlog, now: OffsetDateTime) -> String {
    let mut out = String::new();
    let age = crate::attend::humanize_since(backlog.cutoff, now);
    let rows = backlog.plan.is_none();
    render_reviews(&mut out, backlog, &age, rows, now);
    let claims = &backlog.claims;
    // `--critical` reads every age unless told otherwise.
    let over = if backlog.older_than_secs > 0 {
        format!(" for over {age}")
    } else {
        String::new()
    };
    header(
        &mut out,
        &format!("Claimed requests unanswered{over}"),
        claims,
    );
    for row in claims.items.iter().filter(|_| rows) {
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
    more_hint(&mut out, claims);
    if let Some(queued) = &backlog.queued {
        header(
            &mut out,
            &format!("Queued requests unclaimed{over}"),
            queued,
        );
        for row in queued.items.iter().filter(|_| rows) {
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
        more_hint(&mut out, queued);
    }
    render_plan(&mut out, backlog);
    if !backlog.critical {
        // The age hides a held recovery during its first day, when it
        // matters most; say where it is listed.
        out.push_str(
            "held P0 recoveries younger than the age (worker_launch_closed, \
             binding_unavailable): tend review backlog --critical\n",
        );
    }
    if !backlog.liveness_checked {
        out.push_str("recipient liveness not checked: tendd listed no agents\n");
    }
    out.push_str("read-only: nothing was changed\n");
    out
}

/// The review-results section, or the `--critical` heading that replaces
/// it (a critical scan does not read review results).
fn render_reviews(out: &mut String, backlog: &Backlog, age: &str, rows: bool, now: OffsetDateTime) {
    let reviews = &backlog.reviews;
    if backlog.critical {
        let _ = writeln!(
            out,
            "Held P0 recoveries ({}) at {}: review results not read",
            CRITICAL_SIGNALS.join(", "),
            if backlog.older_than_secs > 0 {
                format!("over {age}")
            } else {
                "any age".to_owned()
            }
        );
    } else {
        header(
            out,
            &format!("Open review results older than {age}"),
            reviews,
        );
    }
    for row in reviews.items.iter().filter(|_| rows) {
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
}

/// How to see more of a request section. A `--critical` scan that stopped
/// early cannot be widened by `--limit`; only a narrower age reaches past it.
fn more_hint<T>(out: &mut String, section: &Section<T>) {
    if section.scan_incomplete {
        let _ = writeln!(
            out,
            "  … more may be held: the scan stopped before the oldest request (it reads at \
             most the newest {}); --older-than DUR reaches older ones",
            CRITICAL_PAGES * MAX_LIMIT
        );
    } else if section.more {
        out.push_str("  … more: --limit N\n");
    }
}

/// The batches, each with its exact ids and the commands that only read or
/// preview. A partial read says so: the batches cover only rows shown.
fn render_plan(out: &mut String, backlog: &Backlog) {
    let Some(plan) = &backlog.plan else {
        return;
    };
    if plan.is_empty() {
        out.push_str("Batch preview: nothing to triage\n");
        return;
    }
    out.push_str("Batch preview (groups are disjoint; commands only read or preview)\n");
    let more = backlog.reviews.more
        || backlog.claims.more
        || backlog.queued.as_ref().is_some_and(|queued| queued.more);
    if more {
        out.push_str("  covers only the rows read; more qualify: --limit N\n");
    }
    for batch in plan {
        let _ = writeln!(
            out,
            "  {} · {} ({}): {}",
            batch.section,
            batch.category,
            batch.ids.len(),
            batch.reason
        );
        let ids: Vec<String> = batch.ids.iter().map(|id| clean(id)).collect();
        let _ = writeln!(out, "    ids:     {}", ids.join(" "));
        let _ = writeln!(out, "    inspect: {}", clean(&batch.inspect));
        if let Some(preview) = &batch.preview {
            let _ = writeln!(
                out,
                "    preview: {}   (previews only; --execute would act)",
                clean(preview)
            );
        }
        let _ = writeln!(out, "    then:    {}", batch.manual);
    }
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
            critical: false,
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
            plan: None,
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
        // Without --plan the old shape stands: no plan key, no batch text.
        assert!(json.get("plan").is_none(), "{json}");
        assert!(!out.contains("Batch preview"), "{out}");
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

    /// Three reviews (two past deadline, one waiting) and four claims (two
    /// interrupted, one for an untracked recipient, one live), all older
    /// than a one-day cutoff at `now`.
    fn plan_fixture(
        now: OffsetDateTime,
        cutoff: OffsetDateTime,
    ) -> (Section<ReviewRow>, Section<ClaimRow>) {
        let live: HashSet<String> = ["s-live".to_owned()].into();
        let mut waiting = review("rv_plain", "2026-12-13T12:00:00Z", Some("s-live"));
        waiting.decision = None;
        let reviews = review_rows(
            &[
                review("rv_due_gone", "2026-12-12T12:00:00Z", Some("s-dead")),
                review("rv_due", "2026-12-12T13:00:00Z", None),
                waiting,
            ],
            true,
            now,
            cutoff,
            Some(&live),
            false,
        );
        let old = Some("2026-12-12T00:00:00Z");
        let claims = claim_rows(
            &[
                interrupted(claim(
                    "req_int1",
                    "2026-12-12T00:00:00Z",
                    old,
                    participant("s-dead", None, false),
                )),
                interrupted(claim(
                    "req_int2",
                    "2026-12-12T00:00:00Z",
                    old,
                    participant("s-live", None, false),
                )),
                claim(
                    "req_gone",
                    "2026-12-12T00:00:00Z",
                    old,
                    participant("s-dead", None, false),
                ),
                claim(
                    "req_live",
                    "2026-12-12T00:00:00Z",
                    old,
                    participant("s-live", None, false),
                ),
            ],
            false,
            now,
            cutoff,
            Some(&live),
        );
        (reviews, claims)
    }

    #[test]
    fn plan_groups_rows_disjointly_and_never_offers_a_bulk_disposition() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let (reviews, claims) = plan_fixture(now, cutoff);
        let batches = plan(&reviews, &claims, None);
        let groups: Vec<_> = batches
            .iter()
            .map(|b| (b.section, b.category, b.ids.join(" ")))
            .collect();
        assert_eq!(
            groups,
            [
                // A row with two signals sits only in its first batch.
                ("reviews", DEADLINE_PASSED, "rv_due_gone rv_due".into()),
                ("reviews", "waiting", "rv_plain".into()),
                ("claims", INTERRUPTED, "req_int1 req_int2".into()),
                ("claims", RECIPIENT_NOT_TRACKED, "req_gone".into()),
                ("claims", "waiting", "req_live".into()),
            ]
        );
        assert_eq!(
            batches[0].inspect,
            "for id in rv_due_gone rv_due; do tend review show \"$id\"; done"
        );
        assert_eq!(batches[1].inspect, "tend review show rv_plain");
        assert_eq!(
            batches[2].preview.as_deref(),
            Some(
                "for id in req_int1 req_int2; do tend msg retire \"$id\" \
                 --reason TEXT --evidence TEXT; done"
            )
        );
        // Only the interrupted batch previews anything; none executes,
        // accepts, declines or deletes.
        for batch in &batches {
            assert_eq!(batch.preview.is_some(), batch.category == INTERRUPTED);
            let commands = format!("{} {:?}", batch.inspect, batch.preview);
            for verb in [
                "--execute",
                "accept",
                "decline",
                "withdraw",
                "expire",
                "--yes",
            ] {
                assert!(!commands.contains(verb), "{verb} in {commands}");
            }
        }
        assert!(batches[3].reason.contains("not proof"));
    }

    #[test]
    fn plan_output_lists_batches_instead_of_rows() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let cutoff = now - time::Duration::days(1);
        let (reviews, claims) = plan_fixture(now, cutoff);
        let batches = plan(&reviews, &claims, None);
        let backlog = Backlog {
            older_than_secs: 86_400,
            cutoff,
            liveness_checked: true,
            critical: false,
            plan: Some(batches),
            reviews,
            claims,
            queued: None,
        };
        let out = render(&backlog, now);
        assert!(
            out.contains("Batch preview (groups are disjoint; commands only read or preview)\n"),
            "{out}"
        );
        assert!(out.contains("covers only the rows read"), "{out}");
        // Compact: sections keep their counts, rows are not listed twice.
        assert!(
            out.contains("Open review results older than 1d (3+)\n"),
            "{out}"
        );
        assert!(!out.contains("next:"), "{out}");
        assert_eq!(
            out.matches("req_int1").count(),
            3,
            "ids, inspect, preview: {out}"
        );
        assert!(
            out.contains("  claims · interrupted (2): tend recorded the attempt as interrupted\n    ids:     req_int1 req_int2\n"),
            "{out}"
        );
        assert!(out.ends_with("read-only: nothing was changed\n"), "{out}");
        let json = serde_json::to_value(&backlog).unwrap();
        assert_eq!(json["plan"][2]["ids"][1], "req_int2");
        assert!(json["plan"][0].get("preview").is_none(), "{json}");
    }

    #[test]
    fn batch_commands_quote_ids_the_shell_would_split() {
        assert_eq!(shell_word("req_a-1"), "req_a-1");
        assert_eq!(shell_word("a b;rm"), "'a b;rm'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(
            each(&["x y".into()], "tend review show \"$id\""),
            "tend review show 'x y'"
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
            critical: false,
            reviews: Section::default(),
            claims: Section::default(),
            queued: Some(section),
            plan: None,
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

    fn launch_closed_row(mut request: CollaborationRequest) -> CollaborationRequest {
        request = interrupted(request);
        request.interruption.as_mut().unwrap().reason = WORKER_LAUNCH_CLOSED.into();
        request
    }

    #[test]
    fn a_closed_worker_launch_is_p0_and_never_offered_expiry_or_resend() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let live: HashSet<String> = ["s-live".to_owned()].into();
        let launch = participant("pending-launch:L1", None, false);
        let mut mirror = launch_closed_row(queued(
            "req_mirror",
            "2026-12-12T00:00:00Z",
            participant("s-live", None, false),
            false,
        ));
        mirror.interruption.as_mut().unwrap().request_id = "req_closed".into();
        let requests = vec![
            launch_closed_row(queued(
                "req_closed",
                "2026-12-11T00:00:00Z",
                launch.clone(),
                false,
            )),
            // Same placeholder recipient, but merely awaiting registration.
            queued("req_waiting_reg", "2026-12-10T00:00:00Z", launch, false),
            mirror,
        ];
        let section = queued_rows(&requests, false, now, 86_400, Some(&live));
        let by_id = |id: &str| section.items.iter().find(|r| r.id == id).unwrap();

        let closed = by_id("req_closed");
        assert_eq!(closed.signals, [WORKER_LAUNCH_CLOSED]);
        assert_eq!(
            closed.next[0],
            "tend msg list --scope all --request-id req_closed"
        );
        assert!(
            closed.next[1].starts_with("tend workers"),
            "{:?}",
            closed.next
        );
        assert!(
            closed.next[2].starts_with("tend review queue --filter questions --limit 500   ("),
            "{:?}",
            closed.next
        );
        let steps = closed.next.join(" ");
        for verb in [
            "tend msg expire",
            "tend msg retire",
            "tend msg send",
            "--execute",
        ] {
            assert!(!steps.contains(verb), "{verb} in {steps}");
        }
        assert!(steps.contains("do not expire or resend"), "{steps}");

        let waiting = by_id("req_waiting_reg");
        assert_eq!(waiting.signals, [RECIPIENT_UNREGISTERED]);
        assert!(waiting.next[2].contains("--dry-run"), "{:?}", waiting.next);
        // A recovery record mirroring the parent is not itself held.
        assert!(by_id("req_mirror").signals.is_empty());
        assert_eq!(section.signal_counts[WORKER_LAUNCH_CLOSED], 1);
        assert!(!section.signal_counts.contains_key(INTERRUPTED));

        let plan = plan(&Section::default(), &Section::default(), Some(&section));
        let groups: Vec<_> = plan
            .iter()
            .map(|b| (b.section, b.category, b.ids.join(" ")))
            .collect();
        assert_eq!(
            groups,
            [
                ("queued", WORKER_LAUNCH_CLOSED, "req_closed".into()),
                ("queued", RECIPIENT_UNREGISTERED, "req_waiting_reg".into()),
                ("queued", "waiting", "req_mirror".into()),
            ]
        );
        assert!(plan[0].reason.starts_with("P0 recovery"));
        assert!(plan[0].preview.is_none());
        assert!(plan[0].manual.starts_with("do not expire or resend"));
        assert!(plan[0].manual.contains(RECOVERY_QUEUE));
        for batch in &plan {
            assert!(batch.preview.is_none(), "{batch:?}");
            assert!(!batch.inspect.contains("expire"), "{batch:?}");
        }
        assert_closed_launch_rendered(section, plan, now);
    }

    /// The text and JSON views of a planned backlog holding one closed
    /// worker launch: the batch names the P0 and no per-row `next:` repeats.
    fn assert_closed_launch_rendered(
        section: Section<QueuedRow>,
        plan: Vec<Batch>,
        now: OffsetDateTime,
    ) {
        let backlog = Backlog {
            older_than_secs: 86_400,
            cutoff: now - time::Duration::days(1),
            liveness_checked: true,
            critical: false,
            reviews: Section::default(),
            claims: Section::default(),
            queued: Some(section),
            plan: Some(plan),
        };
        let out = render(&backlog, now);
        assert!(
            out.contains(
                "  queued · worker_launch_closed (1): P0 recovery: the worker launch closed \
                 after delivery began; delivery is uncertain\n    ids:     req_closed\n    \
                 inspect: tend msg list --scope all --request-id req_closed\n"
            ),
            "{out}"
        );
        assert!(!out.contains("next:"), "{out}");
        let json = serde_json::to_value(&backlog).unwrap();
        assert_eq!(json["plan"][0]["category"], WORKER_LAUNCH_CLOSED);
        assert_eq!(json["queued"]["signal_counts"][WORKER_LAUNCH_CLOSED], 1);
    }

    #[test]
    fn a_closed_launch_names_its_recovery_id_once_it_exists() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let row = |action: Option<&str>| {
            let mut request = launch_closed_row(queued(
                "req_closed",
                "2026-12-11T00:00:00Z",
                participant("pending-launch:L1", None, false),
                false,
            ));
            let info = request.interruption.as_mut().unwrap();
            info.action_request_id = action.map(str::to_owned);
            queued_row(&request, now, 86_400, None)
        };

        let named = row(Some("req_recovery-1"));
        assert!(
            named.next[2].starts_with(
                "tend review queue --filter questions --limit 500   (recovery req_recovery-1; "
            ),
            "{:?}",
            named.next
        );
        let hostile = row(Some("x\u{1b}]0;t\u{7}; rm\n-rf"));
        assert!(!hostile.next[2].contains('\u{1b}'), "{:?}", hostile.next);
        assert!(!hostile.next[2].contains('\n'), "{:?}", hostile.next);
        assert!(
            hostile.next[2].contains("(recovery '"),
            "{:?}",
            hostile.next
        );
        for unnamed in [row(None), row(Some(""))] {
            assert!(
                unnamed.next[2].contains("(answer its recovery item"),
                "{:?}",
                unnamed.next
            );
        }
    }

    /// A request held because its recipient's binding vanished after a
    /// wake: the P0 shape from a fresh, unclaimed task.
    fn binding_lost_row(
        mut request: CollaborationRequest,
        action: Option<&str>,
    ) -> CollaborationRequest {
        request = interrupted(request);
        let info = request.interruption.as_mut().unwrap();
        info.reason = BINDING_UNAVAILABLE.into();
        info.action_request_id = action.map(str::to_owned);
        request
    }

    fn forbidden_in(steps: &str) {
        for verb in [
            "tend msg retire",
            "tend msg expire",
            "tend msg send",
            "--execute",
            "--yes",
        ] {
            assert!(!steps.contains(verb), "{verb} in {steps}");
        }
    }

    #[test]
    fn a_lost_binding_after_a_wake_is_held_never_retired_and_names_its_recovery() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let live: HashSet<String> = ["s-live".to_owned()].into();
        let mut fresh = queued(
            "req_lost",
            "2026-12-16T11:55:00Z",
            participant("s-gone", None, false),
            false,
        );
        fresh.notified_at = Some(datetime!(2026-12-16 11:55:05 UTC));
        let held = binding_lost_row(fresh, Some("req_rec1"));
        let row = queued_row(&held, now, 0, Some(&live));
        // Not `interrupted` (retire) nor `recipient_not_tracked` (expiry).
        assert_eq!(row.signals, [BINDING_UNAVAILABLE]);
        assert_eq!(
            row.next[0],
            "tend msg list --scope all --request-id req_lost"
        );
        assert!(
            row.next[1].starts_with("tend status --all   (look for recipient s-gone in pane %7;"),
            "{:?}",
            row.next
        );
        assert!(row.next[1].contains("does not prove the process exited"));
        assert!(
            row.next[2].starts_with("tend msg list --scope all --request-id req_rec1   ("),
            "{:?}",
            row.next
        );
        assert!(
            row.next[3].starts_with(
                "tend review queue --filter questions --limit 500   (recovery req_rec1; answer \
                 it with an explicit decision: wait and recheck, safe handoff"
            ),
            "{:?}",
            row.next
        );
        let steps = row.next.join(" ");
        assert!(steps.contains("a wake was recorded"), "{steps}");
        assert!(steps.contains("do not retire or resend blindly"), "{steps}");
        forbidden_in(&steps);

        // Before tend opens the recovery item: no invented id.
        let unnamed = queued_row(
            &binding_lost_row(
                queued(
                    "req_lost2",
                    "2026-12-16T11:55:00Z",
                    participant("s-gone", None, false),
                    false,
                ),
                None,
            ),
            now,
            0,
            None,
        );
        assert_eq!(unnamed.next.len(), 3, "{:?}", unnamed.next);
        assert!(unnamed.next[2].contains("(answer its recovery item once it appears with"));

        // A claimed one: work may have run, so retire is not offered either.
        let claimed = binding_lost_row(
            claim(
                "req_claimed_lost",
                "2026-12-12T00:00:00Z",
                Some("2026-12-12T00:01:00Z"),
                participant("s-gone", None, false),
            ),
            Some("req_rec2"),
        );
        let claims = claim_rows(
            std::slice::from_ref(&claimed),
            false,
            now,
            now - time::Duration::days(1),
            Some(&live),
        );
        assert_eq!(claims.items[0].signals, [BINDING_UNAVAILABLE]);
        let steps = claims.items[0].next.join(" ");
        assert!(steps.contains("work may have run"), "{steps}");
        assert!(steps.contains("recovery req_rec2;"), "{steps}");
        forbidden_in(&steps);

        // A recovery record mirroring the parent is not itself held.
        let mut mirror = binding_lost_row(
            queued(
                "req_mirror",
                "2026-12-16T11:55:00Z",
                participant("s-live", None, false),
                false,
            ),
            None,
        );
        mirror.interruption.as_mut().unwrap().request_id = "req_lost".into();
        assert!(queued_row(&mirror, now, 0, Some(&live)).signals.is_empty());
        assert_binding_lost_batches(row, &claims);
    }

    /// Both lost bindings, claimed and queued, batch as P0 recoveries with
    /// no preview and no retire, expire or resend step.
    fn assert_binding_lost_batches(row: QueuedRow, claims: &Section<ClaimRow>) {
        let queued_section = Section::new(vec![row], false, |r: &QueuedRow| r.signals.as_slice());
        let batches = plan(&Section::default(), claims, Some(&queued_section));
        let groups: Vec<_> = batches
            .iter()
            .map(|b| (b.section, b.category, b.ids.join(" ")))
            .collect();
        assert_eq!(
            groups,
            [
                ("claims", BINDING_UNAVAILABLE, "req_claimed_lost".into()),
                ("queued", BINDING_UNAVAILABLE, "req_lost".into()),
            ]
        );
        for batch in &batches {
            assert!(batch.preview.is_none(), "{batch:?}");
            assert!(batch.reason.starts_with("P0 recovery"), "{batch:?}");
            assert!(batch.manual.starts_with("do not retire or resend blindly"));
            assert!(batch.manual.contains(RECOVERY_QUEUE));
            forbidden_in(&batch.inspect);
        }
    }

    #[test]
    fn the_default_age_hides_a_fresh_hold_and_critical_lists_it_without_overriding_filters() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let (default, critical) = default_and_critical_scopes();

        let held = binding_lost_row(
            queued(
                "req_lost",
                "2026-12-16T11:55:00Z",
                participant("s-gone", None, false),
                false,
            ),
            Some("req_rec1"),
        );
        let ordinary = queued(
            "req_plain",
            "2026-12-16T11:50:00Z",
            participant("s-live", None, false),
            false,
        );
        let requests = vec![held, ordinary];
        let hidden = queued_rows(
            &requests,
            false,
            now,
            default.older_than.whole_seconds(),
            None,
        );
        assert!(hidden.items.is_empty(), "the 24h default hides it");

        let read = queued_rows(
            &requests,
            true,
            now,
            critical.older_than.whole_seconds(),
            None,
        );
        assert_eq!(read.items.len(), 2);
        let only = critical_only(read, |r: &QueuedRow| r.signals.as_slice());
        let ids: Vec<_> = only.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["req_lost"]);
        assert!(only.more, "the page flag survives the filter");
        assert_eq!(only.signal_counts[BINDING_UNAVAILABLE], 1);
        let unavailable: Section<QueuedRow> = Section::unavailable("old tendd".into());
        let kept = critical_only(unavailable, |r: &QueuedRow| r.signals.as_slice());
        assert_eq!(kept.unavailable.as_deref(), Some("old tendd"));
        assert_critical_and_plain_rendered(only, now);
    }

    /// `--critical` reads every age at the maximum limit, yet explicit
    /// filters win and the limit stays bounded. Returns the default and
    /// critical scopes.
    fn default_and_critical_scopes() -> (Scope, Scope) {
        let default = scope(None, None, false, false);
        assert_eq!(
            default,
            Scope {
                older_than: DEFAULT_AGE,
                limit: DEFAULT_LIMIT,
                queued: false,
                critical: false
            }
        );
        let critical = scope(None, None, false, true);
        assert_eq!(
            critical,
            Scope {
                older_than: time::Duration::ZERO,
                limit: MAX_LIMIT,
                queued: true,
                critical: true
            }
        );
        // Explicit filters always win, and the limit stays bounded.
        let explicit = scope(Some(time::Duration::days(3)), Some(5), false, true);
        assert_eq!(explicit.older_than, time::Duration::days(3));
        assert_eq!(explicit.limit, 5);
        assert_eq!(scope(None, Some(9_999), true, false).limit, MAX_LIMIT);
        (default, critical)
    }

    /// The `--critical` text and JSON for one held row, then the plain view
    /// that points at `--critical` and keeps the old JSON shape.
    fn assert_critical_and_plain_rendered(only: Section<QueuedRow>, now: OffsetDateTime) {
        let backlog = Backlog {
            older_than_secs: 0,
            cutoff: now,
            liveness_checked: true,
            critical: true,
            reviews: Section::default(),
            claims: Section::default(),
            queued: Some(only),
            plan: None,
        };
        let out = render(&backlog, now);
        assert!(
            out.starts_with(
                "Held P0 recoveries (worker_launch_closed, binding_unavailable) at any age: \
                 review results not read\n"
            ),
            "{out}"
        );
        assert!(out.contains("Claimed requests unanswered (0)\n"), "{out}");
        assert!(out.contains("Queued requests unclaimed (1+)\n"), "{out}");
        assert!(out.contains("  req_lost "), "{out}");
        assert!(!out.contains("req_plain"), "{out}");
        assert!(!out.contains("tend review backlog --critical"), "{out}");
        assert!(out.ends_with("read-only: nothing was changed\n"), "{out}");
        let json = serde_json::to_value(&backlog).unwrap();
        assert_eq!(json["critical"], true);

        // Without --critical the text says where held recoveries are listed,
        // and the JSON keeps its old shape.
        let plain = Backlog {
            older_than_secs: 86_400,
            cutoff: now - time::Duration::days(1),
            liveness_checked: true,
            critical: false,
            reviews: Section::default(),
            claims: Section::default(),
            queued: None,
            plan: None,
        };
        let out = render(&plain, now);
        assert!(out.contains(": tend review backlog --critical\n"), "{out}");
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("critical").is_none(), "{json}");
    }

    fn page(requests: Vec<CollaborationRequest>, next: Option<&str>) -> CollaborationPage {
        CollaborationPage {
            total: requests.len(),
            requests,
            has_more: next.is_some(),
            next_cursor: next.map(|id| CollaborationCursor {
                created_at: datetime!(2026-12-16 00:00 UTC),
                id: id.to_owned(),
            }),
        }
    }

    fn ordinary(prefix: &str, n: usize) -> Vec<CollaborationRequest> {
        (0..n)
            .map(|i| {
                queued(
                    &format!("{prefix}{i}"),
                    "2026-12-16T11:00:00Z",
                    participant("s-live", None, false),
                    false,
                )
            })
            .collect()
    }

    fn held(id: &str, created: &str) -> CollaborationRequest {
        binding_lost_row(
            queued(id, created, participant("s-gone", None, false), false),
            None,
        )
    }

    #[test]
    fn critical_finds_a_held_row_behind_a_full_page_and_limits_after_filtering() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let mut scan = HeldScan::default();
        // The first page is all ordinary rows: the old single read showed
        // nothing for --critical --limit 1 here.
        let next = scan.take(page(ordinary("req_a", MAX_LIMIT), Some("c1")));
        assert_eq!(next.map(|c| c.id).as_deref(), Some("c1"));
        // The second repeats a row (a shifted page) and holds two recoveries.
        let mut second = ordinary("req_a", 1);
        second.push(held("req_held_new", "2026-12-16T10:00:00Z"));
        second.extend(ordinary("req_b", 5));
        second.push(held("req_held_old", "2026-12-15T10:00:00Z"));
        second.push(held("req_held_new", "2026-12-16T10:00:00Z"));
        assert!(scan.take(page(second, None)).is_none());
        assert!(!scan.incomplete);
        let read = HeldRead {
            requests: scan.held,
            incomplete: scan.incomplete,
            stopped: None,
        };
        let section = held_section(
            Ok(read),
            1,
            |requests, more| queued_rows(requests, more, now, 0, None),
            |row: &QueuedRow| row.signals.as_slice(),
        );
        let ids: Vec<_> = section.items.iter().map(|r| r.id.as_str()).collect();
        // Sorted oldest first, then cut to the limit; the duplicate is gone.
        assert_eq!(ids, ["req_held_old"]);
        assert!(section.more, "a second held row was cut by --limit");
        assert!(!section.scan_incomplete);
        assert_eq!(section.signal_counts[BINDING_UNAVAILABLE], 2);
        let mut out = String::new();
        more_hint(&mut out, &section);
        assert_eq!(out, "  … more: --limit N\n");
        let json = serde_json::to_value(&section).unwrap();
        assert!(json.get("scan_incomplete").is_none(), "{json}");
    }

    #[test]
    fn critical_scan_stops_at_the_page_cap_or_a_stuck_cursor_and_says_so() {
        // The cap: every page is full and claims more.
        let mut capped = HeldScan::default();
        let mut pages = 0;
        loop {
            pages += 1;
            let id = format!("c{pages}");
            let rows = ordinary(&format!("req_p{pages}_"), 2);
            if capped.take(page(rows, Some(&id))).is_none() {
                break;
            }
            assert!(pages < CRITICAL_PAGES, "the scan must stop");
        }
        assert_eq!(pages, CRITICAL_PAGES);
        assert!(capped.incomplete);
        // The help text promises this bound.
        assert_eq!(CRITICAL_PAGES * MAX_LIMIT, 1000);

        // A cursor that does not move.
        let mut stuck = HeldScan::default();
        assert!(stuck.take(page(ordinary("req_x", 2), Some("c1"))).is_some());
        assert!(stuck.take(page(ordinary("req_y", 2), Some("c1"))).is_none());
        assert!(stuck.incomplete);

        // A page that brings nothing new, though its cursor moved.
        let mut repeat = HeldScan::default();
        assert!(repeat
            .take(page(ordinary("req_x", 2), Some("c1")))
            .is_some());
        assert!(repeat
            .take(page(ordinary("req_x", 2), Some("c2")))
            .is_none());
        assert!(repeat.incomplete);

        // More claimed without a cursor.
        let mut lost = HeldScan::default();
        let mut no_cursor = page(vec![held("req_h", "2026-12-16T10:00:00Z")], None);
        no_cursor.has_more = true;
        assert!(lost.take(no_cursor).is_none());
        assert!(lost.incomplete);
        assert_eq!(lost.held.len(), 1);

        // An incomplete scan keeps what it found and says --limit won't help.
        let now = datetime!(2026-12-16 12:00 UTC);
        let section = held_section(
            Ok(HeldRead {
                requests: lost.held,
                incomplete: true,
                stopped: Some("scan stopped after page 1: gone".into()),
            }),
            MAX_LIMIT,
            |requests, more| queued_rows(requests, more, now, 0, None),
            |row: &QueuedRow| row.signals.as_slice(),
        );
        assert_eq!(section.items.len(), 1);
        assert!(section.more && section.scan_incomplete);
        assert_eq!(
            section.unavailable.as_deref(),
            Some("scan stopped after page 1: gone")
        );
        let mut out = String::new();
        more_hint(&mut out, &section);
        assert!(
            out.contains("scan stopped before the oldest request"),
            "{out}"
        );
        assert!(out.contains("--older-than DUR"), "{out}");
        assert!(!out.contains("--limit N"), "{out}");
        let json = serde_json::to_value(&section).unwrap();
        assert_eq!(json["scan_incomplete"], true);

        // A failed first page fails the section, as before.
        let failed: Section<QueuedRow> = held_section(
            Err("old tendd".into()),
            1,
            |requests, more| queued_rows(requests, more, now, 0, None),
            |row: &QueuedRow| row.signals.as_slice(),
        );
        assert_eq!(failed.unavailable.as_deref(), Some("old tendd"));
    }

    #[test]
    fn critical_parses_and_leaves_unset_filters_to_the_scope() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: BacklogArgs,
        }
        let cli = Cli::try_parse_from(["backlog", "--critical"]).unwrap();
        assert!(cli.args.critical);
        assert!(cli.args.older_than.is_none() && cli.args.limit.is_none());
        let cli = Cli::try_parse_from([
            "backlog",
            "--critical",
            "--older-than",
            "2h",
            "--limit",
            "7",
        ])
        .unwrap();
        assert_eq!(cli.args.older_than, Some(time::Duration::hours(2)));
        assert_eq!(cli.args.limit, Some(7));
        assert!(Cli::try_parse_from(["backlog", "--older-than", "0s"]).is_err());
    }
}
