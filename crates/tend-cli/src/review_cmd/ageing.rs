//! `tend review aging`: what has sat in this host's queue for a week or
//! more, by age and by the step that moves it.
//!
//! Read-only. It reads the queue once at its maximum limit and asks tendd
//! what `tend review cleanup` would close (a dry run). Age only selects and
//! sorts: an item counts as a cleanup candidate or as unanswerable only
//! because tendd's own rules say so, never because it is old. Old results are
//! also compared with each other ([`lifecycle`]), from the same read, and the
//! requests behind them are looked up in one status-only batch
//! ([`originals`]).

mod lifecycle;
mod originals;

use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::future::Future;
use tend::collaboration::fyi::Attention;
use tend::collaboration::system_asks::{SystemAskCleanup, SYSTEM_ASK_CLEANUP_CAPABILITY};
use tend::collaboration::RequestStatus;
use tend::decision_queue::{operator_origin, PendingItem, PendingQueue, MAX_QUEUE_LIMIT};
use tend::ipc::Client;
use time::OffsetDateTime;

const DEFAULT_DAYS: u16 = 7;
/// Where an age bucket ends and the next begins, in days.
const EDGES: [u16; 3] = [7, 14, 30];

#[derive(Debug, clap::Args)]
pub(crate) struct AgeingArgs {
    /// Only what has waited at least this many days.
    #[arg(long, default_value_t = DEFAULT_DAYS, value_parser = clap::value_parser!(u16).range(1..=3650))]
    days: u16,
    #[arg(long)]
    json: bool,
}

/// What moves an item, most actionable first. Each item has exactly one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Approval,
    Question,
    AgentBlocked,
    Review,
    /// tendd opened it, and cleanup would not close it now.
    TendItem,
    /// The person said it waits on something outside Tend, until a re-check
    /// time that has not come.
    WaitingOutside,
    Fyi,
    Unanswerable,
    /// `tend review cleanup` would close it now.
    CleanupCandidate,
}

impl Step {
    fn of(item: &PendingItem, now: OffsetDateTime) -> Self {
        match item {
            PendingItem::AgentWaiting(_) => Self::AgentBlocked,
            PendingItem::Review(_) => Self::Review,
            PendingItem::HumanRequest(entry) => {
                if entry.unanswerable.is_some() {
                    Self::Unanswerable
                } else if entry.attention.is_some_and(Attention::is_fyi) {
                    Self::Fyi
                } else if super::waits_outside(entry, now) {
                    Self::WaitingOutside
                } else if entry.system {
                    Self::TendItem
                } else if super::TurnFilter::human(entry) == super::TurnFilter::Approvals {
                    Self::Approval
                } else {
                    Self::Question
                }
            }
        }
    }

    fn needs_you(self) -> bool {
        self <= Self::TendItem
    }

    fn label(self) -> &'static str {
        match self {
            Self::Approval => "approvals",
            Self::Question => "questions",
            Self::AgentBlocked => "agents blocked in their pane",
            Self::Review => "results to review",
            Self::TendItem => "opened by tend",
            Self::WaitingOutside => "waiting outside Tend",
            Self::Fyi => "FYI",
            Self::Unanswerable => "can't be answered",
            Self::CleanupCandidate => "cleanup candidates",
        }
    }

    /// Commands that only read or preview, as printed.
    fn next(self, days: u16, oldest: &str) -> Vec<String> {
        let queue = |filter: &str| format!("tend review queue{filter} --limit {MAX_QUEUE_LIMIT}");
        match self {
            Self::Approval => vec![queue(" --filter approvals")],
            Self::Question => vec![queue(" --filter questions")],
            Self::AgentBlocked => vec!["tend attend --list".into()],
            Self::Review => vec![
                format!("tend review show {oldest}"),
                format!("tend review backlog --older-than {days}d --limit 100 --plan"),
            ],
            Self::TendItem | Self::WaitingOutside | Self::Fyi => vec![queue("")],
            Self::Unanswerable | Self::CleanupCandidate => vec!["tend review cleanup".into()],
        }
    }

    /// What settles one after it was read.
    fn then(self) -> &'static str {
        match self {
            Self::Approval | Self::Question => {
                "answer each one; `tend review decline ID` previews declining one"
            }
            Self::AgentBlocked => "answer it in its pane: tend attend",
            Self::Review => "decide each one: tend review accept|return|withdraw ID",
            Self::TendItem => "answer each one; tendd closes it itself once its condition ends",
            Self::WaitingOutside => {
                "it returns at its re-check time; `tend review waiting ID --clear` returns it now"
            }
            Self::Fyi => "no answer owed: `tend review seen ID` clears one you have read",
            Self::Unanswerable => {
                "`tend review keep ID` keeps one; \
                 `tend review cleanup --questions --apply` closes those it lists"
            }
            Self::CleanupCandidate => {
                "nothing to do: tendd closes these in its hourly pass \
                 (`tend review cleanup --apply` does it now)"
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Bucket {
    from_days: u16,
    /// Exclusive; absent for the open-ended last bucket.
    #[serde(skip_serializing_if = "Option::is_none")]
    to_days: Option<u16>,
    count: usize,
}

impl Bucket {
    fn label(&self) -> String {
        match self.to_days {
            Some(to) => format!("{}-{to}d", self.from_days),
            None => format!("{}d+", self.from_days),
        }
    }
}

#[derive(Debug, Serialize)]
struct Group {
    action: Step,
    needs_you: bool,
    count: usize,
    /// Counts in the order of the report's `buckets`.
    by_bucket: Vec<usize>,
    #[serde(with = "time::serde::rfc3339")]
    oldest_at: OffsetDateTime,
    /// Oldest first. A pane (or session) for an agent blocked in its pane.
    ids: Vec<String>,
    /// Commands that only read or preview.
    next: Vec<String>,
    then: &'static str,
}

#[derive(Debug, Serialize)]
struct Report {
    #[serde(with = "time::serde::rfc3339")]
    generated_at: OffsetDateTime,
    days: u16,
    read_limit: usize,
    items_read: usize,
    /// The queue had more than was read (item limit or size budget).
    truncated: bool,
    /// Every queue source was read to its end; otherwise counts are minimums.
    complete: bool,
    /// Whether tendd said which of its own items cleanup would close.
    cleanup_checked: bool,
    unavailable: Vec<String>,
    /// Unanswerable questions past what was read, whose age is unknown.
    unanswerable_not_read: usize,
    older: usize,
    buckets: Vec<Bucket>,
    groups: Vec<Group>,
    /// How the old results relate. Absent from the queue hint, which does
    /// not compare them.
    #[serde(skip_serializing_if = "Option::is_none")]
    lifecycle: Option<lifecycle::Lifecycle>,
    /// Where the requests behind old results stand. Absent when no old result
    /// was filed against a request, and from the queue hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    originals: Option<originals::Originals>,
}

fn buckets(days: u16) -> Vec<Bucket> {
    let mut starts = vec![days];
    starts.extend(EDGES.into_iter().filter(|edge| *edge > days));
    starts
        .iter()
        .enumerate()
        .map(|(index, from)| Bucket {
            from_days: *from,
            to_days: starts.get(index + 1).copied(),
            count: 0,
        })
        .collect()
}

/// Sort what has waited at least `days` into buckets and steps. `cleanup` is
/// a dry run's answer; without it tend's own items stay [`Step::TendItem`].
fn classify(
    queue: &PendingQueue,
    cleanup: Option<&SystemAskCleanup>,
    days: u16,
    now: OffsetDateTime,
) -> Report {
    let closing = cleanup.map_or(&[][..], |cleanup| cleanup.closed.as_slice());
    let closing_ids: HashSet<&str> = closing.iter().map(|ask| ask.request_id.as_str()).collect();
    let mut rows: Vec<(OffsetDateTime, Step, &str)> = closing
        .iter()
        .map(|ask| {
            (
                ask.created_at,
                Step::CleanupCandidate,
                ask.request_id.as_str(),
            )
        })
        .collect();
    let mut folded = 0;
    for item in &queue.items {
        let id = match item {
            PendingItem::HumanRequest(entry) => {
                folded += usize::from(entry.unanswerable.is_some());
                if closing_ids.contains(entry.request_id.as_str()) {
                    continue;
                }
                entry.request_id.as_str()
            }
            PendingItem::AgentWaiting(agent) => agent.pane.as_deref().unwrap_or(&agent.session_id),
            PendingItem::Review(review) => review.id.as_str(),
        };
        rows.push((item.since(), Step::of(item, now), id));
    }
    rows.sort_unstable();

    let mut buckets = buckets(days);
    let mut groups: BTreeMap<Step, Group> = BTreeMap::new();
    let mut older = 0;
    for (since, step, id) in rows {
        let Some(index) = buckets
            .iter()
            .rposition(|bucket| now - since >= time::Duration::days(i64::from(bucket.from_days)))
        else {
            continue;
        };
        older += 1;
        buckets[index].count += 1;
        // Rows come oldest first, so a group starts at its oldest.
        let group = groups.entry(step).or_insert_with(|| Group {
            action: step,
            needs_you: step.needs_you(),
            count: 0,
            by_bucket: vec![0; buckets.len()],
            oldest_at: since,
            ids: Vec::new(),
            next: step.next(days, id),
            then: step.then(),
        });
        group.count += 1;
        group.by_bucket[index] += 1;
        group.ids.push(id.to_owned());
    }
    Report {
        generated_at: now,
        days,
        read_limit: MAX_QUEUE_LIMIT,
        items_read: queue.items.len(),
        truncated: queue.truncated,
        complete: !queue.truncated && queue.unavailable.is_empty(),
        cleanup_checked: cleanup.is_some(),
        unavailable: queue.unavailable.clone(),
        unanswerable_not_read: queue.unanswerable_count.saturating_sub(folded),
        older,
        buckets,
        groups: groups.into_values().collect(),
        lifecycle: None,
        originals: None,
    }
}

/// Add where the requests behind old results stand. `fetch` is asked at most
/// once, and not at all when no old result was filed against a request.
async fn add_originals<F>(
    report: &mut Report,
    queue: &PendingQueue,
    fetch: impl FnOnce(Vec<String>) -> F,
) where
    F: Future<Output = Result<BTreeMap<String, RequestStatus>, String>>,
{
    let linked = originals::linked(queue, report.days, report.generated_at);
    if linked.is_empty() {
        return;
    }
    let asked = originals::to_ask(&linked);
    let outcomes = fetch(asked.clone()).await;
    report.originals = Some(originals::classify(linked, &asked, outcomes.as_ref().ok()));
    if let Err(why) = outcomes {
        report
            .unavailable
            .push(format!("original request status: {why}"));
    }
}

/// What cleanup would close, without closing it.
async fn preview_cleanup(client: &Client) -> Result<SystemAskCleanup, String> {
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .map_err(|error| error.to_string())?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == SYSTEM_ASK_CLEANUP_CAPABILITY)
    {
        return Err(format!(
            "this tendd does not serve {SYSTEM_ASK_CLEANUP_CAPABILITY}"
        ));
    }
    client
        .system_ask_cleanup(false)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn run(client: &Client, args: AgeingArgs) -> Result<()> {
    super::require_queue_capability(client).await?;
    let queue = client
        .decision_queue(&operator_origin(), MAX_QUEUE_LIMIT)
        .await?;
    let cleanup = preview_cleanup(client).await;
    let now = OffsetDateTime::now_utc();
    let mut report = classify(&queue, cleanup.as_ref().ok(), args.days, now);
    report.lifecycle = Some(lifecycle::classify(&queue, args.days, now));
    if let Err(why) = cleanup {
        report.unavailable.push(format!("cleanup preview: {why}"));
    }
    add_originals(&mut report, &queue, |ids| async move {
        super::backlog::request_outcomes(client, &ids).await
    })
    .await;
    if args.json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(())
}

/// What the text queue ends with when something in it is old, or when it was
/// cut short and old items may lie past the cut; empty otherwise. Judges only
/// the page already read: `tend review aging` does the wider read.
pub(super) fn hint(page: &PendingQueue) -> String {
    let now = OffsetDateTime::now_utc();
    render_hint(&classify(page, None, DEFAULT_DAYS, now))
}

fn heading(report: &Report) -> String {
    let ages: Vec<String> = report
        .buckets
        .iter()
        .map(|bucket| format!("{} {}", bucket.label(), bucket.count))
        .collect();
    format!(
        "waiting {} days or more: {}{} ({})",
        report.days,
        if report.complete { "" } else { "at least " },
        report.older,
        ages.join(" · "),
    )
}

fn render_hint(report: &Report) -> String {
    let next = if report.truncated {
        "partial, this queue was cut short: `tend review aging` gives the full report (read-only)"
    } else {
        "`tend review aging` lists the next step for each (read-only)"
    };
    if report.older == 0 {
        if !report.truncated {
            return String::new();
        }
        let days = report.days;
        return format!("waiting {days} days or more: none in the part read\n  {next}\n");
    }
    let kinds: Vec<String> = report
        .groups
        .iter()
        .map(|group| format!("{} {}", group.action.label(), group.count))
        .collect();
    let (heading, kinds) = (heading(report), kinds.join(" · "));
    format!("{heading}\n  {kinds}\n  {next}\n")
}

fn clean(text: &str) -> String {
    tend::fleet::sanitize_terminal_text(text).replace(['\n', '\r', '\t'], " ")
}

fn render(report: &Report) -> String {
    let mut out = heading(report);
    out.push('\n');
    for group in &report.groups {
        let ages: Vec<String> = report
            .buckets
            .iter()
            .zip(&group.by_bucket)
            .filter(|(_, count)| **count > 0)
            .map(|(bucket, count)| format!("{} {count}", bucket.label()))
            .collect();
        let _ = writeln!(
            out,
            "{} ({}): {}; oldest {} {}",
            group.action.label(),
            group.count,
            ages.join(" · "),
            group.ids.first().map(|id| clean(id)).unwrap_or_default(),
            crate::attend::humanize_since(group.oldest_at, report.generated_at),
        );
        let _ = writeln!(out, "    next: {}", clean(&group.next.join("  ·  ")));
        let _ = writeln!(out, "    then: {}", group.then);
    }
    if let Some(lifecycle) = &report.lifecycle {
        out.push_str(&lifecycle::render(lifecycle));
    }
    if let Some(originals) = &report.originals {
        out.push_str(&originals::render(originals));
    }
    if report.truncated {
        let _ = writeln!(
            out,
            "queue cut at {} items (limit {} or size budget): counts are minimums",
            report.items_read, report.read_limit,
        );
    }
    if report.unanswerable_not_read > 0 {
        let _ = writeln!(
            out,
            "{} more can't be answered, past what was read (age unknown)",
            report.unanswerable_not_read,
        );
    }
    for source in &report.unavailable {
        let _ = writeln!(out, "unavailable: {}", clean(source));
    }
    out.push_str("read-only: nothing was changed, and age alone closes nothing\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::collaboration::system_asks::{SettledAsk, SystemAskCloseReason, SystemAskKind};
    use tend::decision_queue::{AgentWaitingEntry, HumanRequestEntry};
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-12-29 12:00 UTC);

    /// Whether `tend review …` accepts `command`.
    fn parses(command: &str) -> bool {
        let review = clap::Command::new("review");
        <super::super::Args as clap::Args>::augment_args(review)
            .try_get_matches_from(command.split_whitespace().skip(1))
            .is_ok()
    }

    fn ask(id: &str, days: i64, action: &str) -> HumanRequestEntry {
        let mut entry: HumanRequestEntry = serde_json::from_value(serde_json::json!({
            "request_id": id, "action": action, "body": "private question text",
            "from_session_id": "s", "from_pane": "%1",
            "created_at": "2026-12-29T12:00:00Z",
        }))
        .unwrap();
        entry.created_at = NOW - time::Duration::days(days);
        entry
    }

    fn system(id: &str, days: i64) -> HumanRequestEntry {
        HumanRequestEntry {
            system: true,
            ..ask(id, days, "choice")
        }
    }

    fn queue(entries: Vec<HumanRequestEntry>) -> PendingQueue {
        PendingQueue {
            items: entries.into_iter().map(PendingItem::HumanRequest).collect(),
            ..PendingQueue::default()
        }
    }

    fn mixed() -> PendingQueue {
        let mut fyi = ask("rq_fyi", 20, "information");
        fyi.attention = Some(Attention::Fyi);
        let mut outside = ask("rq_outside", 9, "choice");
        outside.waiting_on_you = Some(Box::new(tend::collaboration::outside::Plan {
            note: None,
            recheck_at: NOW + time::Duration::days(1),
        }));
        let mut gone = ask("rq_gone", 40, "choice");
        gone.unanswerable = serde_json::from_value(serde_json::json!({
            "cause": "pane_gone", "episode": "ep_1", "since": "2026-12-01T00:00:00Z"
        }))
        .unwrap();
        let mut queue = queue(vec![
            ask("rq_approve", 8, "approval"),
            ask("rq_choice", 15, "choice"),
            ask("rq_oldest", 45, "information"),
            ask("rq_fresh", 2, "approval"),
            outside,
            fyi,
            system("rq_live", 10),
            system("rq_stale", 31),
            gone,
        ]);
        queue.unanswerable_count = 1;
        let agent = AgentWaitingEntry {
            session_id: "sess".into(),
            agent_kind: tend::AgentKind::Codex,
            pane: Some("%9".into()),
            tmux_socket: None,
            state: tend::AgentState::WaitingInput,
            provider_approvals: Vec::new(),
            message: None,
            since: NOW - time::Duration::days(7),
        };
        queue.items.push(PendingItem::AgentWaiting(agent));
        let review = serde_json::from_value(serde_json::json!({
            "id": "rv_1", "generation": 1, "summary": "done",
            "target": {"kind": "work", "workspace": "tend", "work": "x"},
            "requested_at": "2026-12-10T12:00:00Z", "requested_by": {"kind": "agent"},
        }))
        .unwrap();
        queue.items.push(PendingItem::Review(Box::new(review)));
        queue
    }

    fn would_close(id: &str, days: i64) -> SystemAskCleanup {
        SystemAskCleanup {
            dry_run: true,
            closed: vec![SettledAsk {
                request_id: id.into(),
                kind: SystemAskKind::Recovery,
                reason: SystemAskCloseReason::Stale,
                into: None,
                subject_gone: None,
                subject_session: "s".into(),
                parents: Vec::new(),
                created_at: NOW - time::Duration::days(days),
            }],
            ..SystemAskCleanup::default()
        }
    }

    fn counts(report: &Report) -> Vec<(Step, Vec<usize>)> {
        report
            .groups
            .iter()
            .map(|group| (group.action, group.by_bucket.clone()))
            .collect()
    }

    #[test]
    fn every_old_item_lands_in_one_step_and_one_bucket() {
        let report = classify(&mixed(), Some(&would_close("rq_stale", 31)), 7, NOW);
        assert_eq!(
            counts(&report),
            vec![
                (Step::Approval, vec![1, 0, 0]),
                (Step::Question, vec![0, 1, 1]),
                (Step::AgentBlocked, vec![1, 0, 0]),
                (Step::Review, vec![0, 1, 0]),
                (Step::TendItem, vec![1, 0, 0]),
                (Step::WaitingOutside, vec![1, 0, 0]),
                (Step::Fyi, vec![0, 1, 0]),
                (Step::Unanswerable, vec![0, 0, 1]),
                (Step::CleanupCandidate, vec![0, 0, 1]),
            ]
        );
        assert_eq!(report.older, 10, "the two-day-old approval is left out");
        assert_eq!(
            report.buckets.iter().map(|b| b.count).sum::<usize>(),
            report.older
        );
        assert_eq!(report.groups[1].ids, ["rq_oldest", "rq_choice"]);
        assert!(report.complete);
        assert_eq!(report.unanswerable_not_read, 0);
    }

    #[test]
    fn age_alone_never_makes_a_cleanup_candidate() {
        let old = queue(vec![system("rq_t", 400), ask("rq_a", 400, "choice")]);
        for cleanup in [None, Some(SystemAskCleanup::default())] {
            let report = classify(&old, cleanup.as_ref(), 7, NOW);
            assert_eq!(
                counts(&report),
                vec![
                    (Step::Question, vec![0, 0, 1]),
                    (Step::TendItem, vec![0, 0, 1]),
                ]
            );
            assert_eq!(report.cleanup_checked, cleanup.is_some());
        }
    }

    #[test]
    fn a_cleanup_candidate_past_the_page_is_counted_and_a_young_one_is_not() {
        let empty = PendingQueue::default();
        let report = classify(&empty, Some(&would_close("rq_cut", 12)), 7, NOW);
        assert_eq!(
            counts(&report),
            vec![(Step::CleanupCandidate, vec![1, 0, 0])]
        );
        let young = classify(&empty, Some(&would_close("rq_new", 6)), 7, NOW);
        assert_eq!(young.older, 0);
    }

    #[test]
    fn bucket_edges_are_inclusive_below_and_follow_days() {
        let edges = queue(vec![
            ask("rq_7", 7, "choice"),
            ask("rq_14", 14, "choice"),
            ask("rq_30", 30, "choice"),
        ]);
        let report = classify(&edges, None, 7, NOW);
        assert_eq!(report.groups[0].by_bucket, [1, 1, 1]);
        let labels = |days| -> Vec<String> { buckets(days).iter().map(Bucket::label).collect() };
        assert_eq!(labels(7), ["7-14d", "14-30d", "30d+"]);
        assert_eq!(labels(3), ["3-7d", "7-14d", "14-30d", "30d+"]);
        assert_eq!(labels(20), ["20-30d", "30d+"]);
        assert_eq!(labels(30), ["30d+"]);
        assert_eq!(labels(60), ["60d+"]);
    }

    #[test]
    fn a_partial_read_says_so() {
        let mut cut = queue(vec![ask("rq_1", 9, "choice")]);
        cut.truncated = true;
        cut.unanswerable_count = 4;
        cut.unavailable = vec!["review items: closed".into()];
        let report = classify(&cut, None, 7, NOW);
        assert!(!report.complete);
        let out = render(&report);
        assert!(
            out.starts_with("waiting 7 days or more: at least 1 "),
            "{out}"
        );
        assert!(out.contains("queue cut at 1 items (limit 500"), "{out}");
        assert!(out.contains("4 more can't be answered"), "{out}");
        assert!(out.contains("unavailable: review items: closed"), "{out}");
        assert!(render_hint(&report).contains("at least 1 "));
    }

    #[test]
    fn next_commands_exist_and_only_read_or_preview() {
        let report = classify(&mixed(), Some(&would_close("rq_stale", 31)), 7, NOW);
        for command in report.groups.iter().flat_map(|group| &group.next) {
            for acts in ["--apply", "--yes", "--confirm", "--execute"] {
                assert!(!command.contains(acts), "{command}");
            }
            if command.starts_with("tend review ") {
                assert!(parses(command), "{command}");
            } else {
                assert_eq!(command, "tend attend --list");
            }
        }
        assert!(parses("tend review aging --days 14 --json"));
        assert!(!parses("tend review aging --days 0"));
    }

    #[test]
    fn json_and_text_carry_counts_and_no_question_text() {
        let report = classify(&mixed(), Some(&would_close("rq_stale", 31)), 7, NOW);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["older"], 10);
        assert_eq!(json["truncated"], false);
        assert_eq!(json["groups"][0]["action"], "approval");
        assert_eq!(json["groups"][0]["needs_you"], true);
        assert_eq!(json["groups"][8]["action"], "cleanup_candidate");
        assert_eq!(json["groups"][8]["needs_you"], false);
        assert!(json["buckets"][2].get("to_days").is_none());
        let out = render(&report);
        assert!(
            out.contains("questions (2): 14-30d 1 · 30d+ 1; oldest rq_oldest 45d"),
            "{out}"
        );
        for text in [json.to_string(), out] {
            assert!(!text.contains("private question text"), "{text}");
        }
    }

    #[test]
    fn lifecycle_only_adds_to_the_report_and_never_to_the_hint() {
        let queue = mixed();
        let mut report = classify(&queue, None, 7, NOW);
        let before = serde_json::to_value(&report).unwrap();
        assert!(before.get("lifecycle").is_none());
        let hint = render_hint(&report);

        report.lifecycle = Some(lifecycle::classify(&queue, 7, NOW));
        assert_eq!(render_hint(&report), hint);
        assert!(render(&report).contains("old results compared (1): "));
        let mut after = serde_json::to_value(&report).unwrap();
        let added = after.as_object_mut().unwrap().remove("lifecycle").unwrap();
        assert_eq!(added["no_evidence_ids"], serde_json::json!(["rv_1"]));
        assert_eq!(after, before, "every existing field is unchanged");
        assert!(parses("tend review history"));
        assert!(parses("tend review withdraw rv_1"));
    }

    #[tokio::test]
    async fn originals_are_asked_only_for_old_request_results_and_change_nothing_else() {
        let mut queue = mixed();
        let mut report = classify(&queue, None, 7, NOW);
        // Being asked at all would show up as an unavailable source.
        let refuse = |_| async { Err("closed".to_owned()) };
        add_originals(&mut report, &queue, refuse).await;
        assert!(report.originals.is_none() && report.unavailable.is_empty());

        let review = serde_json::from_value(serde_json::json!({
            "id": "rv_2", "generation": 1, "summary": "private result text",
            "target": {"kind": "request", "request_id": "rq_origin"},
            "requested_at": "2026-12-10T12:00:00Z", "requested_by": {"kind": "agent"},
        }))
        .unwrap();
        queue.items.push(PendingItem::Review(Box::new(review)));
        let mut report = classify(&queue, None, 7, NOW);
        let before = serde_json::to_value(&report).unwrap();
        assert!(before.get("originals").is_none());
        let hint = render_hint(&report);
        add_originals(&mut report, &queue, |ids| async move {
            assert_eq!(ids, ["rq_origin"]);
            Ok(BTreeMap::from([(
                "rq_origin".to_owned(),
                RequestStatus::Completed,
            )]))
        })
        .await;
        assert_eq!(render_hint(&report), hint);
        let out = render(&report);
        assert!(
            out.contains("terminal, completed (1): rv_2 (request rq_origin)"),
            "{out}"
        );
        let mut after = serde_json::to_value(&report).unwrap();
        let added = after.as_object_mut().unwrap().remove("originals").unwrap();
        assert_eq!(after, before, "a finished request settles no result");
        for text in [added.to_string(), out] {
            assert!(!text.contains("private"), "{text}");
        }

        let mut report = classify(&queue, None, 7, NOW);
        add_originals(&mut report, &queue, refuse).await;
        let out = render(&report);
        assert!(out.contains("not checked: status unavailable (1): rv_2"));
        assert!(out.contains("unavailable: original request status: closed"));
    }

    #[test]
    fn a_cut_queue_hint_is_partial_even_when_nothing_old_was_seen() {
        // Sync and given only the page, so it cannot ask tendd again.
        let hint: fn(&PendingQueue) -> String = hint;
        let mut entry = ask("rq_1", 0, "choice");
        entry.created_at = OffsetDateTime::now_utc();
        let mut page = queue(vec![entry.clone()]);
        assert_eq!(hint(&page), "", "a complete, fresh queue needs no hint");

        page.truncated = true;
        assert_eq!(
            hint(&page),
            "waiting 7 days or more: none in the part read\n  \
             partial, this queue was cut short: \
             `tend review aging` gives the full report (read-only)\n"
        );

        entry.created_at -= time::Duration::days(8);
        let mut page = queue(vec![entry]);
        page.truncated = true;
        assert_eq!(
            hint(&page),
            "waiting 7 days or more: at least 1 (7-14d 1 · 14-30d 0 · 30d+ 0)\n  \
             questions 1\n  \
             partial, this queue was cut short: \
             `tend review aging` gives the full report (read-only)\n"
        );
    }

    #[test]
    fn a_complete_queue_hint_appears_only_when_something_is_old() {
        let fresh = queue(vec![ask("rq_1", 6, "choice")]);
        assert_eq!(render_hint(&classify(&fresh, None, 7, NOW)), "");
        let old = queue(vec![ask("rq_1", 8, "approval"), ask("rq_2", 33, "choice")]);
        assert_eq!(
            render_hint(&classify(&old, None, 7, NOW)),
            "waiting 7 days or more: 2 (7-14d 1 · 14-30d 0 · 30d+ 1)\n  \
             approvals 1 · questions 1\n  \
             `tend review aging` lists the next step for each (read-only)\n"
        );
    }
}
