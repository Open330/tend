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
//!
//! Each interrupted original carries its shared recovery state
//! ([`recovery`]), projected by the daemon on the same metadata page; a
//! linked original the page carries no state for stays `unverified`.
//!
//! `--plan` also says how far each batch got ([`diagnosis`]) and looks up a
//! bounded number of parent statuses in one read ([`outcomes`]), again
//! without bodies.

mod diagnosis;
mod outcomes;
mod recovery;

pub(super) use outcomes::request_outcomes;

use anyhow::Result;
use diagnosis::{Delivery, ParentOutcome, Step};
use recovery::{Actions, Recovery};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use tend::collaboration::{
    CollaborationCursor, CollaborationPage, CollaborationQuery, CollaborationReadView,
    CollaborationRequest, MailboxScope, Participant, RecoveryGuidance, RecoveryState,
    RequestMailbox, RequestStatus,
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
    /// Present only for an actively interrupted original.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
    pub next: Vec<String>,
    /// The request this one follows; shown only on the plan.
    #[serde(skip)]
    parent: Option<String>,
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
    /// Present only for an actively interrupted original.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
    pub next: Vec<String>,
    /// The request this one follows; shown only on the plan.
    #[serde(skip)]
    parent: Option<String>,
    #[serde(skip)]
    delivery: Delivery,
    /// The step a stuck, uninterrupted row gets; the plan batches by it.
    #[serde(skip)]
    step: Option<Step>,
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
    /// The shared recovery state every row of a recovery batch shares; a
    /// recovery category splits into one batch per state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_state: Option<RecoveryState>,
    /// The shared guidance every row of a recovery batch shares; a state
    /// splits further by it, so a preview never covers an unsuitable row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_guidance: Option<RecoveryGuidance>,
    /// On a recovery batch, the originals' own status: a closed or answered
    /// recovery item never means the original ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_status: Option<RequestStatus>,
    /// How far every request of the batch got; absent for reviews.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// How the requests these follow stand, for rows that follow one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<ParentOutcome>,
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

/// The per-item step for a held `binding_unavailable` request with no
/// recovery item linked yet; a known recovery state replaces it.
const BINDING_MANUAL: &str = "do not retire or resend blindly; inspect the request and \
     tend status --all (a missing agent row does not prove the process exited); no recovery \
     item is linked yet: wait and recheck with tend review backlog --critical, and answer one \
     in tend review queue --filter questions --limit 500 only once it is listed open, one id \
     at a time";
const BINDING_REASON: &str = "P0 recovery: the recipient's agent binding is unavailable after \
     delivery began; delivery and execution are uncertain";

/// The per-item step for an interrupted request with no recovery item
/// linked yet; a known recovery state replaces it.
const INTERRUPTED_MANUAL: &str = "no recovery item is linked yet: inspect each one and its \
     recipient (tend status --all), one id at a time; nothing here answers, retires or resends \
     it";

/// Claim batches, most actionable first.
const CLAIM_BATCHES: &[(&str, &str, &str)] = &[
    (BINDING_UNAVAILABLE, BINDING_REASON, BINDING_MANUAL),
    (
        INTERRUPTED,
        "tend recorded the attempt as interrupted",
        INTERRUPTED_MANUAL,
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
        "do not expire or resend; check tend workers and the pane; no recovery item is \
         linked yet: wait and recheck with tend review backlog --critical, and answer one in \
         tend review queue --filter questions --limit 500 only once it is listed open, one id \
         at a time",
    ),
    (BINDING_UNAVAILABLE, BINDING_REASON, BINDING_MANUAL),
    (
        INTERRUPTED,
        "tend recorded the attempt as interrupted",
        INTERRUPTED_MANUAL,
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

/// One row as the plan sees it; reviews carry only an id and signals.
struct PlanRow<'a> {
    id: &'a str,
    signals: &'a [&'static str],
    recovery: Option<&'a Recovery>,
    status: Option<RequestStatus>,
    delivery: Option<Delivery>,
    step: Option<&'a Step>,
}

/// What the rows of one batch share, in the order batches appear.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey<'a> {
    index: usize,
    state: u8,
    guidance: u8,
    delivery: Option<Delivery>,
    step: Option<&'a Step>,
}

struct Group<'a> {
    recovery: Option<&'a Recovery>,
    status: Option<RequestStatus>,
    ids: Vec<String>,
}

fn batches(
    section: &'static str,
    table: &[(&'static str, &'static str, &'static str)],
    rows: &[PlanRow<'_>],
    inspect: &str,
) -> Vec<Batch> {
    // A recovery category splits by state, most actionable state first,
    // then by guidance, so one batch never mixes rows a retire preview
    // suits with rows it does not (an execute request, a wake in flight).
    // Every category splits by delivery and step for the same reason.
    let mut grouped: BTreeMap<GroupKey<'_>, Group<'_>> = BTreeMap::new();
    for row in rows {
        let index = batch_of(table, row.signals);
        let is_recovery =
            [WORKER_LAUNCH_CLOSED, BINDING_UNAVAILABLE, INTERRUPTED].contains(&table[index].0);
        let recovery = row.recovery.filter(|_| is_recovery);
        let key = GroupKey {
            index,
            state: recovery.map_or(u8::MAX, |r| recovery::rank(r.state)),
            guidance: recovery.map_or(u8::MAX, |r| recovery::guidance_rank(r.guidance)),
            delivery: row.delivery,
            step: row.step,
        };
        grouped
            .entry(key)
            .or_insert_with(|| Group {
                recovery,
                status: row.status.filter(|_| recovery.is_some()),
                ids: Vec::new(),
            })
            .ids
            .push(row.id.to_owned());
    }
    grouped
        .into_iter()
        .map(|(key, group)| {
            let (category, reason, manual) = table[key.index];
            let ids = group.ids;
            let state = group.recovery.map(|r| r.state);
            let guidance = group.recovery.map(|r| r.guidance);
            let (inspect, preview) = match (guidance, key.step) {
                (Some(RecoveryGuidance::RetirePreview), _) => {
                    (inspect, Some(RETIRE_PREVIEW.to_owned()))
                }
                (Some(RecoveryGuidance::InspectHold), _) => (HOLD_INSPECT, None),
                (None, Some(step)) => (step.inspect(), step.preview()),
                _ => (inspect, None),
            };
            let manual = key.step.map_or(manual, Step::manual);
            Batch {
                section,
                category,
                recovery_state: state,
                recovery_guidance: guidance,
                original_status: group.status,
                delivery: key.delivery,
                parents: Vec::new(),
                reason,
                inspect: each(&ids, inspect),
                preview: preview.map(|command| each(&ids, &command)),
                manual: recovery::manual(state, guidance, manual),
                ids,
            }
        })
        .collect()
}

const MSG_INSPECT: &str = "tend msg list --scope all --request-id \"$id\"";
/// An execute request's read-only inspect: the request, then its hold.
const HOLD_INSPECT: &str = "tend msg list --scope all --request-id \"$id\"; tend msg hold \"$id\"";
const RETIRE_PREVIEW: &str = "tend msg retire \"$id\" --reason TEXT --evidence TEXT";

/// Disjoint batches over the review, claim and (with `--queued`) queued
/// rows read. A retire preview (`tend msg retire` previews unless given
/// `--execute`) is offered only for a batch whose every row the shared
/// policy guides to [`RecoveryGuidance::RetirePreview`]: never an open,
/// unverified or unlinked recovery, an execute request or a wake in flight.
/// An expiry dry run is offered only for read-only rows that no record says
/// were delivered ([`Step::Expire`]).
pub(super) fn plan(
    reviews: &Section<ReviewRow>,
    claims: &Section<ClaimRow>,
    queued: Option<&Section<QueuedRow>>,
) -> Vec<Batch> {
    let review_rows: Vec<PlanRow<'_>> = reviews
        .items
        .iter()
        .map(|row| PlanRow {
            id: &row.id,
            signals: &row.signals,
            recovery: None,
            status: None,
            delivery: None,
            step: None,
        })
        .collect();
    let claim_rows: Vec<PlanRow<'_>> = claims
        .items
        .iter()
        .map(|row| PlanRow {
            id: &row.id,
            signals: &row.signals,
            recovery: row.recovery.as_ref(),
            status: Some(RequestStatus::Claimed),
            delivery: Some(Delivery::MayHaveRun),
            step: None,
        })
        .collect();
    let mut plan = batches(
        "reviews",
        REVIEW_BATCHES,
        &review_rows,
        "tend review show \"$id\"",
    );
    plan.extend(batches("claims", CLAIM_BATCHES, &claim_rows, MSG_INSPECT));
    if let Some(queued) = queued {
        let rows: Vec<PlanRow<'_>> = queued
            .items
            .iter()
            .map(|row| PlanRow {
                id: &row.id,
                signals: &row.signals,
                recovery: row.recovery.as_ref(),
                status: Some(RequestStatus::Queued),
                delivery: Some(row.delivery),
                step: row.step.as_ref(),
            })
            .collect();
        plan.extend(batches("queued", QUEUED_BATCHES, &rows, MSG_INSPECT));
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
    /// Projected recovery states, first page occurrence kept.
    states: Actions,
}

impl HeldScan {
    /// Keeps the page's held requests not seen before, and its projected
    /// states for originals no earlier page projected, and returns the
    /// cursor of the next page to read, or `None` once the scan is over.
    /// It stops early, marked incomplete, at the page cap, on a page that
    /// brought no new request, or when the cursor is missing or does not
    /// move: a misbehaving store can never keep it looping.
    pub(super) fn take(
        &mut self,
        page: CollaborationPage,
        states: Actions,
    ) -> Option<CollaborationCursor> {
        self.pages += 1;
        recovery::absorb(&mut self.states, states);
        let mut progressed = false;
        for request in page.requests {
            if !self.seen.insert(request.id.clone()) {
                continue;
            }
            progressed = true;
            if recovery::held(&request) {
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
/// created before the cutoff, keeping only held recoveries and adding the
/// pages' projected states to `projections`. Only a failed first page fails
/// the section.
async fn read_held(
    client: &Client,
    status: RequestStatus,
    cutoff: OffsetDateTime,
    projections: &mut Actions,
) -> Result<HeldRead, String> {
    let mut scan = HeldScan::default();
    let mut cursor = None;
    let mut stopped = None;
    loop {
        match read_page(client, status, cutoff, MAX_LIMIT, cursor.take()).await {
            Ok((page, page_states)) => match scan.take(page, page_states) {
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
    recovery::absorb(projections, scan.states);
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
    let (claims, queued) = request_sections(client, &scope, now, cutoff, live.as_ref()).await;
    let mut planned = args.plan.then(|| plan(&reviews, &claims, queued.as_ref()));
    if let Some(batches) = &mut planned {
        let read = diagnosis::attach_parents(client, batches, &claims, queued.as_ref()).await;
        if let Err(why) = read {
            eprintln!("parent outcomes not read: {}", clean(&why));
        }
    }
    let backlog = Backlog {
        older_than_secs,
        cutoff,
        liveness_checked: live.is_some(),
        critical: scope.critical,
        plan: planned,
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

/// The claimed and (with `--queued`) queued sections. Every row's recovery
/// state comes from the states projected on its own section's pages, merged
/// across those pages with the first occurrence kept; a section never takes
/// a state another section's read projected.
async fn request_sections(
    client: &Client,
    scope: &Scope,
    now: OffsetDateTime,
    cutoff: OffsetDateTime,
    live: Option<&HashSet<String>>,
) -> (Section<ClaimRow>, Option<Section<QueuedRow>>) {
    let (limit, older_than_secs) = (scope.limit, scope.older_than.whole_seconds());
    let mut claim_actions = Actions::new();
    let mut queued_actions = Actions::new();
    if scope.critical {
        // Held rows can sit behind any number of ordinary ones, so scan
        // pages for them and apply the limit to what was found.
        let claims_read =
            read_held(client, RequestStatus::Claimed, cutoff, &mut claim_actions).await;
        let queued_read =
            read_held(client, RequestStatus::Queued, cutoff, &mut queued_actions).await;
        let claims = held_section(
            claims_read,
            limit,
            |requests, more| claim_rows(requests, more, now, cutoff, live, &claim_actions),
            |row: &ClaimRow| row.signals.as_slice(),
        );
        let queued = held_section(
            queued_read,
            limit,
            |requests, more| {
                queued_rows(requests, more, now, older_than_secs, live, &queued_actions)
            },
            |row: &QueuedRow| row.signals.as_slice(),
        );
        return (claims, Some(queued));
    }
    let claims_read = read_requests(
        client,
        RequestStatus::Claimed,
        cutoff,
        limit,
        &mut claim_actions,
    )
    .await;
    let queued_read = if scope.queued {
        Some(
            read_requests(
                client,
                RequestStatus::Queued,
                cutoff,
                limit,
                &mut queued_actions,
            )
            .await,
        )
    } else {
        None
    };
    let claims = match claims_read {
        Ok((requests, has_more)) => {
            claim_rows(&requests, has_more, now, cutoff, live, &claim_actions)
        }
        Err(why) => Section::unavailable(why),
    };
    let queued = queued_read.map(|read| match read {
        Ok((requests, has_more)) => queued_rows(
            &requests,
            has_more,
            now,
            older_than_secs,
            live,
            &queued_actions,
        ),
        Err(why) => Section::unavailable(why),
    });
    (claims, queued)
}

/// One bounded metadata page of requests in `status` created before the
/// cutoff, with whether more follow; its projected states join `projections`.
async fn read_requests(
    client: &Client,
    status: RequestStatus,
    cutoff: OffsetDateTime,
    limit: usize,
    projections: &mut Actions,
) -> Result<(Vec<CollaborationRequest>, bool), String> {
    let (page, page_states) = read_page(client, status, cutoff, limit, None).await?;
    recovery::absorb(projections, page_states);
    Ok((page.requests, page.has_more))
}

/// One metadata page of requests in `status` created before the cutoff,
/// starting after `cursor` when one is given, with the recovery states the
/// daemon projected for its originals (none from an older daemon).
async fn read_page(
    client: &Client,
    status: RequestStatus,
    cutoff: OffsetDateTime,
    limit: usize,
    cursor: Option<CollaborationCursor>,
) -> Result<(CollaborationPage, Actions), String> {
    // A claim is never older than its request, so filtering creation time
    // in the store keeps every candidate; the claim time is judged later.
    let query = CollaborationQuery {
        status: Some(status),
        until: Some(cutoff),
        limit: Some(limit),
        cursor,
        ..CollaborationQuery::default()
    };
    read_query(client, &query).await
}

/// One body-free page of `query` over every mailbox.
async fn read_query(
    client: &Client,
    query: &CollaborationQuery,
) -> Result<(CollaborationPage, Actions), String> {
    let result = client
        .collaboration_query_result(
            &tend::decision_queue::operator_origin(),
            RequestMailbox::All,
            MailboxScope::All,
            query,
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
        Ok(result) => Ok((result.page, result.recovery_states)),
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
    actions: &Actions,
) -> Section<ClaimRow> {
    let mut rows: Vec<ClaimRow> = requests
        .iter()
        .filter(|request| request.status == RequestStatus::Claimed && !request.to.console)
        .filter_map(|request| {
            let claimed_at = request.claimed_at.unwrap_or(request.created_at);
            (claimed_at <= cutoff).then(|| claim_row(request, claimed_at, now, live, actions))
        })
        .collect();
    rows.sort_by_key(|row| (row.claimed_at, row.id.clone()));
    Section::new(rows, has_more, |row| row.signals.as_slice())
}

/// Signals shared by claimed and queued requests, from the shared
/// classifier: only the original owns an interruption, recovery records
/// merely mirror it.
fn request_signals(
    request: &CollaborationRequest,
    live: Option<&HashSet<String>>,
) -> Vec<&'static str> {
    match request.recovery_kind() {
        // A held P0 replaces `interrupted`, whose retire preview would treat
        // a missing row as proof the recipient is gone, and the recipient
        // signals (a closed launch is not one still registering).
        Some(kind) if recovery::held(request) => vec![recovery::signal(kind)],
        kind => kind
            .map(recovery::signal)
            .into_iter()
            .chain(recipient_signal(request, live))
            .collect(),
    }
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
    actions: &Actions,
) -> ClaimRow {
    let signals = request_signals(request, live);
    let recovery = recovery::of(request, actions);
    let id = &request.id;
    let mut next = vec![format!("tend msg list --scope all --request-id {id}")];
    // An interrupted attempt follows its recovery state; a claim whose
    // recipient merely looks gone has no exit, so only confirm first.
    if let Some(recovery) = &recovery {
        next.extend(recovery::steps(request, recovery));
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
        recovery,
        next,
        parent: diagnosis::parent_of(request),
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
    actions: &Actions,
) -> Section<QueuedRow> {
    let cutoff = now - time::Duration::seconds(older_than_secs);
    let mut rows: Vec<QueuedRow> = requests
        .iter()
        .filter(|request| {
            request.status == RequestStatus::Queued
                && !request.to.console
                && request.created_at <= cutoff
        })
        .map(|request| queued_row(request, now, older_than_secs, live, actions))
        .collect();
    rows.sort_by_key(|row| (row.created_at, row.id.clone()));
    Section::new(rows, has_more, |row| row.signals.as_slice())
}

fn queued_row(
    request: &CollaborationRequest,
    now: OffsetDateTime,
    older_than_secs: i64,
    live: Option<&HashSet<String>>,
    actions: &Actions,
) -> QueuedRow {
    let mut signals = request_signals(request, live);
    let quiet = request.is_undelivered_quiet_notice();
    if quiet {
        signals.push(QUIET_NOTICE);
    }
    let recovery = recovery::of(request, actions);
    let id = &request.id;
    let delivery = diagnosis::delivery(request);
    let mut step = None;
    let mut next = vec![format!("tend msg list --scope all --request-id {id}")];
    if let Some(recovery) = &recovery {
        // A held P0's wake may have been read: expiry would call it
        // undelivered and a resend could run the work twice, so its steps
        // never expire and retire only after a decision or a closed item.
        next.extend(recovery::steps(request, recovery));
    } else {
        let hint = recipient_hint(&signals, &request.to.pane);
        // Expiry is only suggested where no delivery is recorded; a live
        // recipient's ordinary queue drains at its next turn boundary.
        if hint.is_some() || quiet {
            let chosen = Step::choose(request, delivery, older_than_secs, quiet);
            next.extend(hint);
            next.push(chosen.line(id));
            step = Some(chosen);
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
        recovery,
        next,
        parent: diagnosis::parent_of(request),
        delivery,
        step,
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
        request_tail(
            &mut out,
            row.work.as_deref(),
            &row.signals,
            row.recovery.as_ref(),
            &row.next,
        );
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
            request_tail(
                &mut out,
                row.work.as_deref(),
                &row.signals,
                row.recovery.as_ref(),
                &row.next,
            );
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
        let state = batch
            .recovery_state
            .map(|state| format!(" [recovery {}]", recovery::state_name(state)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  {} · {}{state} ({}): {}",
            batch.section,
            batch.category,
            batch.ids.len(),
            batch.reason
        );
        let ids: Vec<String> = batch.ids.iter().map(|id| clean(id)).collect();
        let _ = writeln!(out, "    ids:     {}", ids.join(" "));
        let _ = writeln!(out, "    inspect: {}", clean(&batch.inspect));
        if let Some(preview) = &batch.preview {
            let acts = if preview.contains(" --dry-run") {
                "without --dry-run it would act"
            } else {
                "--execute would act"
            };
            let _ = writeln!(
                out,
                "    preview: {}   (previews only; {acts})",
                clean(preview)
            );
        }
        render_diagnosis(out, batch);
        let _ = writeln!(out, "    then:    {}", batch.manual);
    }
}

/// How far a request batch got, and what its originals and parents say.
fn render_diagnosis(out: &mut String, batch: &Batch) {
    if let Some(delivery) = batch.delivery {
        let _ = writeln!(out, "    reached: {}", delivery.why());
    }
    if let Some(status) = batch.original_status {
        let _ = writeln!(
            out,
            "    original: still {}; its recovery item's state does not end it",
            diagnosis::status_name(status)
        );
    }
    if batch.parents.is_empty() {
        return;
    }
    let parents: Vec<String> = batch
        .parents
        .iter()
        .map(|parent| {
            format!(
                "{} follows {} ({})",
                clean(&parent.request_id),
                clean(&parent.parent_request_id),
                parent.status.map_or_else(
                    || parent.unavailable.unwrap_or("unknown").to_owned(),
                    diagnosis::status_name
                )
            )
        })
        .collect();
    let _ = writeln!(
        out,
        "    parents: {}   (a parent's outcome neither ends a request nor proves it ran)",
        parents.join("; ")
    );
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

fn request_tail(
    out: &mut String,
    work: Option<&str>,
    signals: &[&str],
    recovery: Option<&Recovery>,
    next: &[String],
) {
    if let Some(work) = work {
        let _ = write!(out, "  {}", clean(work));
    }
    if !signals.is_empty() {
        let _ = write!(out, "  [{}]", signals.join(", "));
    }
    if let Some(recovery) = recovery {
        let _ = write!(out, "  recovery {}", recovery::state_name(recovery.state));
        if let Some(action) = &recovery.action_request_id {
            let _ = write!(out, " ({})", clean(action));
        }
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
        let section = claim_rows(&requests, false, now, cutoff, Some(&live), &Actions::new());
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
        let unchecked = claim_rows(&requests, true, now, cutoff, None, &Actions::new());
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
        let section = claim_rows(&requests, true, now, cutoff, Some(&live), &Actions::new());
        let by_id = |id: &str| section.items.iter().find(|r| r.id == id).unwrap();
        assert_eq!(
            by_id("req_int").signals,
            [INTERRUPTED, RECIPIENT_NOT_TRACKED]
        );
        // No recovery item linked: the shared policy says inspect, so no
        // retire is suggested until its recovery is answered or closed.
        assert_eq!(
            by_id("req_int").recovery.as_ref().map(|r| r.guidance),
            Some(RecoveryGuidance::Inspect)
        );
        assert!(
            by_id("req_int").next[1]
                .starts_with("tend status --all   (no recovery item is linked yet"),
            "{:?}",
            by_id("req_int").next
        );
        assert!(!by_id("req_int").next.join(" ").contains("tend msg retire"));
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
            &Actions::new(),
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
        // Unlinked interruptions are inspected, not previewed for retire.
        assert_eq!(
            batches[2].recovery_guidance,
            Some(RecoveryGuidance::Inspect)
        );
        assert!(batches[2].manual.contains("no recovery item is linked yet"));
        // Nothing previews, executes, accepts, declines or deletes.
        for batch in &batches {
            assert!(batch.preview.is_none(), "{batch:?}");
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
        assert_eq!(out.matches("req_int1").count(), 2, "ids, inspect: {out}");
        assert!(
            out.contains("  claims · interrupted [recovery unlinked] (2): tend recorded the attempt as interrupted\n    ids:     req_int1 req_int2\n"),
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
        let section = queued_rows(&requests, false, now, 86_400, Some(&live), &Actions::new());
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
        let section = queued_rows(&requests, false, now, 86_400, Some(&live), &Actions::new());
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
        // No recovery item yet: wait and recheck, never "answer it".
        let wait = "tend review backlog --critical   (no recovery item is linked yet";
        assert!(closed.next[2].starts_with(wait), "{:?}", closed.next);
        assert_eq!(
            closed.recovery.as_ref().map(|r| r.state),
            Some(RecoveryState::Unlinked)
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
        // Only the row nothing was ever delivered for gets an expiry dry run.
        assert_eq!(
            plan[1].preview.as_deref(),
            Some("tend msg expire --older-than 86400s --request-id req_waiting_reg --dry-run")
        );
        assert!(plan[2].preview.is_none());
        for batch in &plan {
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
                "  queued · worker_launch_closed [recovery unlinked] (1): P0 recovery: the \
                 worker launch closed after delivery began; delivery is uncertain\n    ids:     \
                 req_closed\n    \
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
            queued_row(&request, now, 86_400, None, &Actions::new())
        };

        // Named but never read: unverified, so inspected, never "answer it".
        let named = row(Some("req_recovery-1"));
        assert!(
            named.next[2].starts_with(
                "tend msg list --scope all --request-id req_recovery-1   (recovery \
                 req_recovery-1 could not be verified"
            ),
            "{:?}",
            named.next
        );
        assert_eq!(
            named.recovery.as_ref().unwrap().state,
            RecoveryState::Unverified
        );
        assert!(
            !named.next.join(" ").contains(RECOVERY_QUEUE),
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
                unnamed.next[2].contains("(no recovery item is linked yet"),
                "{:?}",
                unnamed.next
            );
        }
    }

    /// A Tend recovery item for `parent`, body-free, in the daemon's own
    /// service shape: a person's choice question from the `tend-recovery`
    /// task pane, with no IPC provenance.
    fn action_row(id: &str, parent: &str, status: &str) -> CollaborationRequest {
        let mut action = queued(
            id,
            "2026-12-12T00:05:00Z",
            participant("", None, true),
            false,
        );
        action.parent_request_id = Some(parent.to_owned());
        action.from.agent_kind = tend::AgentKind::Task;
        action.from.agent_session_id = "tend:peer-recovery".into();
        action.from.pane = "tend-recovery".into();
        action.kind = tend::collaboration::RequestKind::Question;
        action.human_action = Some(tend::collaboration::HumanAction::Choice);
        action.status = serde_json::from_value(serde_json::json!(status)).unwrap();
        action.body.clear();
        action
    }

    fn reply(body: &str) -> tend::collaboration::CollaborationReply {
        tend::collaboration::CollaborationReply {
            status: RequestStatus::Completed,
            body: body.into(),
            report: None,
            operator_approval: None,
            artifacts: Vec::new(),
            at: datetime!(2026-12-12 01:00 UTC),
            submission: None,
        }
    }

    /// What a current daemon projects on the page listing `originals`: each
    /// linked original's state against its item in `items`, by the shared
    /// classifier, keyed by the original.
    fn project<'a>(
        originals: impl IntoIterator<Item = &'a CollaborationRequest>,
        items: &[CollaborationRequest],
    ) -> Actions {
        originals
            .into_iter()
            .filter_map(|original| {
                let link = original
                    .interruption
                    .as_ref()?
                    .action_request_id
                    .as_deref()?;
                let item = items.iter().find(|item| item.id == link)?;
                Some((original.id.clone(), original.recovery_state(Some(item))))
            })
            .collect()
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

    /// The queued lost-binding row whose recovery item is open: held under
    /// its own signal, its steps name the item and say to answer it, and no
    /// step retires, expires or resends.
    fn assert_open_binding_lost_next(row: &QueuedRow) {
        assert_eq!(row.recovery.as_ref().unwrap().state, RecoveryState::Open);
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
                "tend review queue --filter questions --limit 500   (recovery req_rec1 is open; \
                 answer it with an explicit decision: wait and recheck, safe handoff"
            ),
            "{:?}",
            row.next
        );
        let steps = row.next.join(" ");
        assert!(steps.contains("a wake was recorded"), "{steps}");
        assert!(steps.contains("do not retire or resend blindly"), "{steps}");
        forbidden_in(&steps);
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
        // The daemon projected its recovery item open: the one answerable state.
        let read = project([&held], &[action_row("req_rec1", "req_lost", "queued")]);
        assert_eq!(
            read["req_lost"],
            RecoveryState::Open,
            "the real classifier agrees"
        );
        let row = queued_row(&held, now, 0, Some(&live), &read);
        assert_open_binding_lost_next(&row);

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
            &Actions::new(),
        );
        assert_eq!(unnamed.next.len(), 3, "{:?}", unnamed.next);
        assert!(unnamed.next[2].contains("(no recovery item is linked yet"));
        assert!(!unnamed.next[2].contains("answer it"), "{:?}", unnamed.next);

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
            &Actions::new(),
        );
        assert_eq!(claims.items[0].signals, [BINDING_UNAVAILABLE]);
        let steps = claims.items[0].next.join(" ");
        assert!(steps.contains("work may have run"), "{steps}");
        // Its item was not read: unverified, never offered as answerable.
        assert!(
            steps.contains("recovery req_rec2 could not be verified"),
            "{steps}"
        );
        assert!(!steps.contains(RECOVERY_QUEUE), "{steps}");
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
        let mirror = queued_row(&mirror, now, 0, Some(&live), &Actions::new());
        assert!(mirror.signals.is_empty() && mirror.recovery.is_none());
        assert_binding_lost_batches(row, &claims);
    }

    /// Both lost bindings, claimed (unverified) and queued (open), batch as
    /// P0 recoveries with no preview and no retire, expire or resend step;
    /// only the open one says to answer.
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
        assert_eq!(batches[0].recovery_state, Some(RecoveryState::Unverified));
        assert_eq!(batches[1].recovery_state, Some(RecoveryState::Open));
        assert!(batches[0].manual.contains("could not be verified"));
        assert!(!batches[0].manual.contains(RECOVERY_QUEUE));
        assert!(batches[1].manual.contains(RECOVERY_QUEUE));
        assert!(batches[1].manual.contains("not an approval"));
        for batch in &batches {
            assert!(batch.preview.is_none(), "{batch:?}");
            assert!(batch.reason.starts_with("P0 recovery"), "{batch:?}");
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
            &Actions::new(),
        );
        assert!(hidden.items.is_empty(), "the 24h default hides it");

        let read = queued_rows(
            &requests,
            true,
            now,
            critical.older_than.whole_seconds(),
            None,
            &Actions::new(),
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
        let next = scan.take(
            page(ordinary("req_a", MAX_LIMIT), Some("c1")),
            Actions::new(),
        );
        assert_eq!(next.map(|c| c.id).as_deref(), Some("c1"));
        // The second repeats a row (a shifted page) and holds two recoveries.
        let mut second = ordinary("req_a", 1);
        second.push(held("req_held_new", "2026-12-16T10:00:00Z"));
        second.extend(ordinary("req_b", 5));
        second.push(held("req_held_old", "2026-12-15T10:00:00Z"));
        second.push(held("req_held_new", "2026-12-16T10:00:00Z"));
        assert!(scan.take(page(second, None), Actions::new()).is_none());
        assert!(!scan.incomplete);
        let read = HeldRead {
            requests: scan.held,
            incomplete: scan.incomplete,
            stopped: None,
        };
        let section = held_section(
            Ok(read),
            1,
            |requests, more| queued_rows(requests, more, now, 0, None, &Actions::new()),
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
            if capped.take(page(rows, Some(&id)), Actions::new()).is_none() {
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
        let none = Actions::new;
        assert!(stuck
            .take(page(ordinary("req_x", 2), Some("c1")), none())
            .is_some());
        assert!(stuck
            .take(page(ordinary("req_y", 2), Some("c1")), none())
            .is_none());
        assert!(stuck.incomplete);

        // A page that brings nothing new, though its cursor moved.
        let mut repeat = HeldScan::default();
        assert!(repeat
            .take(page(ordinary("req_x", 2), Some("c1")), none())
            .is_some());
        assert!(repeat
            .take(page(ordinary("req_x", 2), Some("c2")), none())
            .is_none());
        assert!(repeat.incomplete);

        // More claimed without a cursor.
        let mut lost = HeldScan::default();
        let mut no_cursor = page(vec![held("req_h", "2026-12-16T10:00:00Z")], None);
        no_cursor.has_more = true;
        assert!(lost.take(no_cursor, none()).is_none());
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
            |requests, more| queued_rows(requests, more, now, 0, None, &Actions::new()),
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
            |requests, more| queued_rows(requests, more, now, 0, None, &Actions::new()),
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

    /// The observed held backlog: nine claimed `binding_unavailable`
    /// originals whose recovery items are 6 closed, 1 answered, 1 open, and
    /// one with no item linked yet.
    fn observed_backlog() -> (Vec<CollaborationRequest>, Actions) {
        let claimed = |id: &str, action: Option<&str>| {
            binding_lost_row(
                claim(
                    id,
                    "2026-12-12T00:00:00Z",
                    Some("2026-12-12T00:01:00Z"),
                    participant("s-gone", None, false),
                ),
                action,
            )
        };
        let mut requests = Vec::new();
        let mut read = Vec::new();
        for n in 0..6 {
            requests.push(claimed(&format!("req_c{n}"), Some(&format!("rec_c{n}"))));
            read.push(action_row(
                &format!("rec_c{n}"),
                &format!("req_c{n}"),
                "cancelled",
            ));
        }
        let mut answered = claimed("req_a", Some("rec_a"));
        answered.interruption.as_mut().unwrap().decision = Some(reply("secret decision text"));
        requests.push(answered);
        let mut decided = action_row("rec_a", "req_a", "completed");
        decided.reply = Some(reply(""));
        read.push(decided);
        requests.push(claimed("req_o", Some("rec_o")));
        read.push(action_row("rec_o", "req_o", "queued"));
        requests.push(claimed("req_u", None));
        let projected = project(&requests, &read);
        (requests, projected)
    }

    #[test]
    fn observed_recovery_states_get_safe_specific_steps_and_only_open_says_answer() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let (requests, read) = observed_backlog();
        let claims = claim_rows(&requests, false, now, now, None, &read);
        let state = |id: &str| {
            claims
                .items
                .iter()
                .find(|r| r.id == id)
                .and_then(|r| r.recovery.as_ref())
                .map(|r| r.state)
        };
        for n in 0..6 {
            assert_eq!(state(&format!("req_c{n}")), Some(RecoveryState::Closed));
        }
        assert_eq!(state("req_a"), Some(RecoveryState::Answered));
        assert_eq!(state("req_o"), Some(RecoveryState::Open));
        assert_eq!(state("req_u"), Some(RecoveryState::Unlinked));
        for row in &claims.items {
            let steps = row.next.join(" ");
            let open = row.id == "req_o";
            // No false assurance: only the verified open item is "answer it".
            assert_eq!(steps.contains(RECOVERY_QUEUE), open, "{}: {steps}", row.id);
            assert_eq!(steps.contains("answer it"), open, "{}: {steps}", row.id);
            assert_eq!(steps.contains("is open"), open, "{}: {steps}", row.id);
            assert!(!steps.contains("tend msg send"), "{steps}");
            assert!(!steps.contains("tend msg expire"), "{steps}");
            assert!(!steps.contains("secret decision text"), "{steps}");
            assert!(
                steps.contains("does not prove the process exited"),
                "{steps}"
            );
            // Retire is a preview, offered only once decided or closed.
            let retire = steps.contains("tend msg retire");
            assert_eq!(retire, row.id != "req_o" && row.id != "req_u", "{steps}");
            if retire {
                assert!(
                    steps.contains("--evidence TEXT   (preview, only"),
                    "{steps}"
                );
            }
        }
        let by_id = |id: &str| claims.items.iter().find(|r| r.id == id).unwrap();
        let closed = by_id("req_c0").next.join(" ");
        assert!(closed.contains("--request-id rec_c0   (recovery rec_c0 closed without a decision"));
        assert!(closed.contains("no approval is implied"), "{closed}");
        let answered = by_id("req_a").next.join(" ");
        assert!(
            answered.contains("read the recorded decision"),
            "{answered}"
        );
        assert!(answered.contains("only if the recorded decision was to stop"));
        let unlinked = by_id("req_u").next.join(" ");
        assert!(unlinked.contains("tend review backlog --critical   (no recovery item"));
        assert_observed_plan(claims, now);
    }

    /// The plan splits the observed rows by state, most actionable first,
    /// previews retire only for decided or closed items, and shows the
    /// state in JSON and text without any decision text.
    fn assert_observed_plan(claims: Section<ClaimRow>, now: OffsetDateTime) {
        let batches = plan(&Section::default(), &claims, None);
        let groups: Vec<_> = batches
            .iter()
            .map(|b| {
                (
                    b.category,
                    b.recovery_state,
                    b.ids.len(),
                    b.preview.is_some(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                (BINDING_UNAVAILABLE, Some(RecoveryState::Open), 1, false),
                (BINDING_UNAVAILABLE, Some(RecoveryState::Answered), 1, true),
                (BINDING_UNAVAILABLE, Some(RecoveryState::Closed), 6, true),
                (BINDING_UNAVAILABLE, Some(RecoveryState::Unlinked), 1, false),
            ]
        );
        assert!(batches[0].manual.contains(RECOVERY_QUEUE));
        // Decided and closed items are never sent to the queue to answer;
        // the unlinked one only once an item is listed open.
        for batch in &batches[1..3] {
            assert!(!batch.manual.contains(RECOVERY_QUEUE), "{batch:?}");
        }
        assert!(batches[3].manual.contains("only once it is listed open"));
        assert!(batches[1].manual.contains("do not answer again"));
        assert!(batches[2].manual.contains("closed without a decision"));
        for batch in &batches {
            let commands = format!("{} {:?}", batch.inspect, batch.preview);
            assert!(!commands.contains("--execute"), "{commands}");
        }
        let backlog = Backlog {
            older_than_secs: 0,
            cutoff: now,
            liveness_checked: true,
            critical: true,
            reviews: Section::default(),
            claims,
            queued: None,
            plan: Some(batches),
        };
        let json = serde_json::to_value(&backlog).unwrap();
        assert_eq!(json["plan"][2]["recovery_state"], "closed");
        assert_eq!(json["plan"][2]["ids"].as_array().unwrap().len(), 6);
        let rows = json["claims"]["items"].as_array().unwrap();
        let row = rows.iter().find(|r| r["id"] == "req_o").unwrap();
        assert_eq!(row["recovery"]["state"], "open");
        assert_eq!(row["recovery"]["kind"], "binding_unavailable");
        assert_eq!(row["recovery"]["action_request_id"], "rec_o");
        let text = serde_json::to_string(&json).unwrap();
        assert!(!text.contains("secret decision text"), "{text}");
        let out = render(&backlog, now);
        assert!(
            out.contains("  claims · binding_unavailable [recovery closed] (6): P0 recovery"),
            "{out}"
        );
        assert!(out.contains("[recovery open] (1)"), "{out}");
        assert!(!out.contains("secret decision text"), "{out}");
        // The rows view names each state too.
        let rows_view = Backlog {
            plan: None,
            ..backlog
        };
        let out = render(&rows_view, now);
        assert!(
            out.contains("[binding_unavailable]  recovery closed (rec_c0)\n"),
            "{out}"
        );
    }

    /// Closed binding-lost claims a person may stop: two read-only, one
    /// execute request and one whose wake delivery is still in flight.
    fn mixed_closed_claims(now: OffsetDateTime) -> Section<ClaimRow> {
        let closed = |id: &str| {
            binding_lost_row(
                claim(
                    id,
                    "2026-12-12T00:00:00Z",
                    Some("2026-12-12T00:01:00Z"),
                    participant("s-gone", None, false),
                ),
                Some(&format!("rec_{id}")),
            )
        };
        let mut execute = closed("req_exec");
        execute.work_mode = tend::collaboration::WorkMode::Execute;
        let mut in_flight = closed("req_wake");
        in_flight.wake_delivery = Some(tend::collaboration::WakeDeliveryState::PromptWritten);
        let requests = [closed("req_ro1"), execute, in_flight, closed("req_ro2")];
        let items: Vec<_> = requests
            .iter()
            .map(|r| action_row(&format!("rec_{}", r.id), &r.id, "cancelled"))
            .collect();
        let read = project(&requests, &items);
        claim_rows(&requests, false, now, now, None, &read)
    }

    #[test]
    fn execute_and_in_flight_rows_never_get_a_retire_step() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let claims = mixed_closed_claims(now);
        let row = |id: &str| claims.items.iter().find(|r| r.id == id).unwrap();
        let guidance = |id: &str| row(id).recovery.as_ref().map(|r| (r.state, r.guidance));
        let closed = RecoveryState::Closed;
        assert_eq!(
            guidance("req_ro1"),
            Some((closed, RecoveryGuidance::RetirePreview))
        );
        assert_eq!(
            guidance("req_exec"),
            Some((closed, RecoveryGuidance::InspectHold))
        );
        assert_eq!(
            guidance("req_wake"),
            Some((closed, RecoveryGuidance::Inspect))
        );

        assert!(row("req_ro1")
            .next
            .join(" ")
            .contains("tend msg retire req_ro1"));
        let exec = row("req_exec").next.join(" ");
        forbidden_in(&exec);
        assert!(
            exec.contains("tend msg hold req_exec   (read-only"),
            "{exec}"
        );
        assert!(
            exec.contains("nothing is released, replayed or resent"),
            "{exec}"
        );
        // It may hold no paths: the review then names the way out.
        assert!(exec.contains("holds no paths"), "{exec}");
        let wake = row("req_wake").next.join(" ");
        forbidden_in(&wake);
        assert!(wake.contains("not retirable now"), "{wake}");
        // What ends it, not only that it cannot be retired.
        assert!(wake.contains("ask it to reply to req_wake"), "{wake}");
        assert!(!wake.contains("tend msg hold"), "{wake}");
        for id in ["req_exec", "req_wake"] {
            let steps = row(id).next.join(" ");
            assert!(!steps.contains(RECOVERY_QUEUE), "{steps}");
            assert!(!steps.contains("new recovery item"), "{steps}");
        }
        // The JSON row names the guidance.
        let json = serde_json::to_value(row("req_exec")).unwrap();
        assert_eq!(json["recovery"]["guidance"], "inspect_hold");
    }

    #[test]
    fn a_mixed_plan_batch_splits_so_retire_never_covers_execute_or_in_flight_rows() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let claims = mixed_closed_claims(now);
        let batches = plan(&Section::default(), &claims, None);
        let groups: Vec<_> = batches
            .iter()
            .map(|b| (b.recovery_guidance, b.ids.join(" "), b.preview.is_some()))
            .collect();
        assert_eq!(
            groups,
            [
                (
                    Some(RecoveryGuidance::RetirePreview),
                    "req_ro1 req_ro2".into(),
                    true
                ),
                (
                    Some(RecoveryGuidance::InspectHold),
                    "req_exec".into(),
                    false
                ),
                (Some(RecoveryGuidance::Inspect), "req_wake".into(), false),
            ]
        );
        for batch in &batches {
            assert_eq!(batch.category, BINDING_UNAVAILABLE);
            assert_eq!(batch.recovery_state, Some(RecoveryState::Closed));
            let commands = format!("{} {:?}", batch.inspect, batch.preview);
            assert!(!commands.contains("--execute"), "{commands}");
            if let Some(preview) = &batch.preview {
                assert!(!preview.contains("req_exec") && !preview.contains("req_wake"));
            }
        }
        assert!(batches[0].manual.contains("retire (preview)"));
        // The hold batch inspects its hold read-only and never mentions a
        // retire preview as a step; neither does the in-flight batch.
        assert_eq!(
            batches[1].inspect,
            "tend msg list --scope all --request-id req_exec; tend msg hold req_exec"
        );
        for batch in &batches[1..] {
            assert!(!batch.manual.contains("retire (preview)"), "{batch:?}");
            assert!(
                batch.manual.contains("do not retire")
                    || batch.manual.contains("retire is not offered"),
                "{batch:?}"
            );
        }
        assert!(batches[1].manual.contains("tend msg hold ID"));
        assert!(batches[2].manual.contains("wake delivery may be in flight"));
        let json = serde_json::to_value(&batches).unwrap();
        assert_eq!(json[1]["recovery_guidance"], "inspect_hold");
    }

    #[test]
    fn missing_or_misfiled_projections_stay_unverified_and_never_open_an_unlinked_row() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let (requests, read) = observed_backlog();
        // The projection covers exactly the linked originals, keyed by them.
        let mut keys: Vec<&str> = read.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["req_a", "req_c0", "req_c1", "req_c2", "req_c3", "req_c4", "req_c5", "req_o"]
        );
        // An older tendd sends no `recovery_states`: every link is unverified.
        let blind = claim_rows(&requests, false, now, now, None, &Actions::new());
        for row in &blind.items {
            let state = row.recovery.as_ref().unwrap().state;
            if row.id == "req_u" {
                assert_eq!(state, RecoveryState::Unlinked);
            } else if row.id == "req_a" {
                // The decision recorded on the original itself is evidence.
                assert_eq!(state, RecoveryState::Answered);
            } else {
                assert_eq!(state, RecoveryState::Unverified, "{}", row.id);
                assert!(!row.next.join(" ").contains(RECOVERY_QUEUE));
                assert!(!row.next.join(" ").contains("tend msg retire"));
            }
        }
        // A state filed under the recovery item's id, not the original's,
        // never proves the link.
        let mut misfiled = read.clone();
        misfiled.remove("req_o");
        misfiled.insert("rec_o".into(), RecoveryState::Open);
        let rows = claim_rows(&requests, false, now, now, None, &misfiled);
        let state_of_row = |rows: &Section<ClaimRow>, id: &str| {
            rows.items
                .iter()
                .find(|r| r.id == id)
                .unwrap()
                .recovery
                .as_ref()
                .unwrap()
                .state
        };
        assert_eq!(state_of_row(&rows, "req_o"), RecoveryState::Unverified);

        // A projection only fills in a link's item: it never opens an
        // unlinked row, never overrides a recorded decision, never makes a
        // mirror an original, and one contradicting the link is ignored.
        let mut mirror = requests[7].clone();
        mirror.id = "req_mirror".into();
        let rows_with_mirror: Vec<CollaborationRequest> =
            requests.iter().cloned().chain([mirror]).collect();
        let mut forged = read.clone();
        for id in ["req_u", "req_a", "req_mirror"] {
            forged.insert(id.into(), RecoveryState::Open);
        }
        forged.insert("req_c0".into(), RecoveryState::Inactive);
        forged.insert("req_c1".into(), RecoveryState::Unlinked);
        let rows = claim_rows(&rows_with_mirror, false, now, now, None, &forged);
        assert_eq!(state_of_row(&rows, "req_u"), RecoveryState::Unlinked);
        assert_eq!(state_of_row(&rows, "req_a"), RecoveryState::Answered);
        assert_eq!(state_of_row(&rows, "req_c0"), RecoveryState::Unverified);
        assert_eq!(state_of_row(&rows, "req_c1"), RecoveryState::Unverified);
        assert_eq!(state_of_row(&rows, "req_o"), RecoveryState::Open);
        let mirror = rows.items.iter().find(|r| r.id == "req_mirror").unwrap();
        assert!(
            mirror.recovery.is_none() && mirror.signals.is_empty(),
            "{mirror:?}"
        );
    }

    #[test]
    fn projected_states_accumulate_across_pages_and_the_first_occurrence_wins() {
        let now = datetime!(2026-12-16 12:00 UTC);
        let linked = |id: &str, created: &str| {
            let request = queued(id, created, participant("s-gone", None, false), false);
            binding_lost_row(request, Some(&format!("rec_{id}")))
        };
        let a = linked("req_a", "2026-12-15T10:00:00Z");
        let b = linked("req_b", "2026-12-14T10:00:00Z");
        let mut scan = HeldScan::default();
        let first = project([&a], &[action_row("rec_req_a", "req_a", "queued")]);
        assert_eq!(first["req_a"], RecoveryState::Open);
        assert!(scan
            .take(page(vec![a.clone()], Some("c1")), first)
            .is_some());
        // A shifted second page repeats req_a, now projected closed, and
        // brings req_b, which only it projects.
        let mut second = project([&a], &[action_row("rec_req_a", "req_a", "cancelled")]);
        second.extend(project(
            [&b],
            &[action_row("rec_req_b", "req_b", "cancelled")],
        ));
        assert_eq!(second["req_a"], RecoveryState::Closed);
        assert!(scan.take(page(vec![a, b], None), second).is_none());
        assert!(!scan.incomplete);
        assert_eq!(scan.states.len(), 2);
        let read = HeldRead {
            requests: scan.held,
            incomplete: false,
            stopped: None,
        };
        let section = held_section(
            Ok(read),
            MAX_LIMIT,
            |requests, more| queued_rows(requests, more, now, 0, None, &scan.states),
            |row: &QueuedRow| row.signals.as_slice(),
        );
        let states: Vec<_> = section
            .items
            .iter()
            .map(|r| (r.id.as_str(), r.recovery.as_ref().map(|r| r.state)))
            .collect();
        assert_eq!(
            states,
            [
                ("req_b", Some(RecoveryState::Closed)),
                ("req_a", Some(RecoveryState::Open)),
            ]
        );
    }
}
