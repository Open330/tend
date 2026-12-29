//! What the open results on the queue page say about each other: likely
//! duplicates, and results a later run of the same task has followed.
//!
//! Every finding is a candidate for a person to compare, never a verdict. It
//! is judged only from the page `tend review aging` already read, so what the
//! page cannot show (decided results, the state of a linked task or session)
//! is listed in `not_checked` instead of guessed; [`super::originals`] checks
//! linked requests. Findings carry ids and commands, never summaries,
//! questions or evidence text.

use super::clean;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use tend::decision::Evidence;
use tend::decision_queue::{PendingItem, PendingQueue};
use tend::review::{ReviewItem, ReviewTarget, GENERIC_HOME_SUMMARY, GENERIC_SUMMARY};
use time::OffsetDateTime;

/// Most findings, and ids in one list, the text view prints; JSON has all.
const TEXT_FINDINGS: usize = 10;
const TEXT_IDS: usize = 5;

const DECIDED: &str = "decided results: a completed original is not on this queue \
                       (`tend review history` lists recent ones)";
const LINKED: &str = "whether the task or session behind a result has finished";
const PARTIAL: &str = "results outside the part of the queue that was read";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Relation {
    DuplicateCandidate,
    /// A later run of the same task alias filed its own open result.
    LaterRunFiled,
}

/// What a finding rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Basis {
    /// Same target, summary and [`Recorded`] details; no copy has evidence
    /// pointers to compare.
    TargetSummary,
    /// The same, with equal evidence pointers.
    TargetSummaryEvidence,
    /// Same task alias, higher pipeline generation, filed later.
    PipelineGeneration,
}

impl Basis {
    fn label(self) -> &'static str {
        match self {
            Self::TargetSummary => "same target and summary; no evidence pointers to compare",
            Self::TargetSummaryEvidence => "same target, summary and evidence pointers",
            Self::PipelineGeneration => "same task and alias, later pipeline run",
        }
    }
}

#[derive(Debug, Serialize)]
struct Finding {
    relation: Relation,
    basis: Basis,
    /// Oldest first. Duplicates list every copy on the page, of which at
    /// least one is old; a later run lists only the old results it follows.
    ids: Vec<String>,
    /// The later run's result.
    #[serde(skip_serializing_if = "Option::is_none")]
    newer_id: Option<String>,
    /// Commands that only read.
    next: Vec<String>,
    then: &'static str,
}

#[derive(Debug, Serialize)]
pub(super) struct Lifecycle {
    /// Open results that have waited long enough to be judged.
    old_results: usize,
    findings: Vec<Finding>,
    /// Sets with the same target and summary but different [`Recorded`]
    /// details; the differing ones are not called duplicates.
    evidence_differs: usize,
    /// Old results with no anchor, evidence pointer or tend check on the
    /// card. A complete filed patch is not on the card, so one may exist.
    no_evidence_ids: Vec<String>,
    /// Old results whose filed patch is incomplete.
    patch_incomplete_ids: Vec<String>,
    /// What this page cannot tell.
    not_checked: Vec<&'static str>,
}

/// Whitespace-folded, or `None` when it identifies nothing: empty, only
/// punctuation, or a placeholder tend writes itself.
fn normalized(summary: &str) -> Option<String> {
    let text = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let says_something = text.chars().any(char::is_alphanumeric)
        && ![GENERIC_SUMMARY, GENERIC_HOME_SUMMARY].contains(&text.as_str());
    says_something.then_some(text)
}

/// What the claimer pointed at. A test's output and a commit's checkout path
/// vary between copies of one result, so they are left out. A diff keeps its
/// repo: a range such as `main..HEAD` means something else in each checkout.
fn pointers(item: &ReviewItem) -> BTreeSet<String> {
    let evidence = item.decision.iter().flat_map(|d| &d.evidence);
    evidence
        .map(|evidence| match evidence {
            Evidence::Commit { sha, .. } => format!("commit:{sha}"),
            Evidence::PullRequest { url } => format!("pr:{url}"),
            Evidence::Diff { range, repo } => format!("diff:{repo:?}:{range}"),
            Evidence::Test {
                command,
                passed,
                verified,
                ..
            } => format!("test:{passed:?}:{verified}:{command}"),
            Evidence::Path { path } => format!("path:{path}"),
        })
        .chain(item.anchor.iter().map(|anchor| format!("anchor:{anchor}")))
        .collect()
}

/// One tend check's outcome, without its output.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Check<'a> {
    command: &'a str,
    name: Option<&'a str>,
    passed: bool,
    exit_code: Option<i32>,
    timed_out: bool,
}

/// What must also match before results with one target and summary are called
/// copies. When the checks ran is left out: it differs on every filing.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Recorded<'a> {
    question: Option<&'a str>,
    options: &'a [String],
    recommendation: Option<&'a str>,
    pointers: BTreeSet<String>,
    /// `None` when tend ran no checks, which is not the same as passing.
    checks: Option<(bool, Vec<Check<'a>>)>,
    patch_incomplete: Option<&'a str>,
}

impl<'a> Recorded<'a> {
    fn of(item: &'a ReviewItem) -> Self {
        let decision = item.decision.as_ref();
        Self {
            question: decision.and_then(|d| d.needed.as_deref()),
            options: decision.map(|d| d.options.as_slice()).unwrap_or_default(),
            recommendation: decision.and_then(|d| d.recommendation.as_deref()),
            pointers: pointers(item),
            checks: item.verification.as_ref().map(|verification| {
                let checks = verification.checks.iter().map(|check| Check {
                    command: &check.command,
                    name: check.name.as_deref(),
                    passed: check.passed,
                    exit_code: check.exit_code,
                    timed_out: check.timed_out,
                });
                (verification.passed, checks.collect())
            }),
            patch_incomplete: item.patch_incomplete.as_deref(),
        }
    }
}

fn ids(items: &[&ReviewItem]) -> Vec<String> {
    items.iter().map(|item| item.id.clone()).collect()
}

fn show(id: &str) -> String {
    format!("tend review show {id}")
}

/// The open results on `queue`, each once, oldest first.
pub(super) fn open_results(queue: &PendingQueue) -> Vec<&ReviewItem> {
    let mut seen = HashSet::new();
    let mut open: Vec<&ReviewItem> = queue
        .items
        .iter()
        .filter_map(|item| match item {
            PendingItem::Review(review) => Some(review.as_ref()),
            _ => None,
        })
        .filter(|item| item.is_open() && seen.insert(item.id.as_str()))
        .collect();
    open.sort_by_key(|item| (item.requested_at, item.generation, item.id.as_str()));
    open
}

/// Judge the open results on `queue`. Only sets holding a result that has
/// waited at least `days` are reported.
pub(super) fn classify(queue: &PendingQueue, days: u16, now: OffsetDateTime) -> Lifecycle {
    let is_old =
        |item: &ReviewItem| now - item.requested_at >= time::Duration::days(i64::from(days));
    let open = open_results(queue);
    let old: Vec<&ReviewItem> = open.iter().copied().filter(|item| is_old(item)).collect();

    let (mut findings, evidence_differs) = duplicate_sets(&open, is_old);
    findings.extend(later_runs(&open, is_old));
    let bare = |item: &&ReviewItem| item.verification.is_none() && pointers(item).is_empty();
    let mut not_checked = vec![DECIDED, LINKED];
    if queue.truncated || !queue.unavailable.is_empty() {
        not_checked.push(PARTIAL);
    }
    Lifecycle {
        old_results: old.len(),
        findings,
        evidence_differs,
        no_evidence_ids: ids(&old.iter().copied().filter(bare).collect::<Vec<_>>()),
        patch_incomplete_ids: ids(&old
            .iter()
            .copied()
            .filter(|item| item.patch_incomplete.is_some())
            .collect::<Vec<_>>()),
        not_checked,
    }
}

/// Copies of one result, and how many same-summary sets differ in their
/// [`Recorded`] details.
fn duplicate_sets(
    open: &[&ReviewItem],
    is_old: impl Fn(&ReviewItem) -> bool,
) -> (Vec<Finding>, usize) {
    let mut sets: BTreeMap<(String, String), BTreeMap<Recorded<'_>, Vec<&ReviewItem>>> =
        BTreeMap::new();
    for &item in open {
        // The whole target: another pipeline run or attempt is another result.
        let (Some(summary), Ok(target)) = (
            normalized(&item.summary),
            serde_json::to_string(&item.target),
        ) else {
            continue;
        };
        sets.entry((target, summary))
            .or_default()
            .entry(Recorded::of(item))
            .or_default()
            .push(item);
    }
    let differs = sets
        .values()
        .filter(|set| set.len() > 1 && set.values().flatten().any(|item| is_old(item)))
        .count();
    let findings = sets
        .into_values()
        .flatten()
        .filter(|(_, copies)| copies.len() > 1 && copies.iter().any(|item| is_old(item)))
        .map(|(recorded, copies)| Finding {
            relation: Relation::DuplicateCandidate,
            basis: if recorded.pointers.is_empty() {
                Basis::TargetSummary
            } else {
                Basis::TargetSummaryEvidence
            },
            next: copies.iter().map(|item| show(&item.id)).collect(),
            ids: ids(&copies),
            newer_id: None,
            then: "inspect every id; filing order does not say which to keep. Nothing is closed \
                   for you: withdraw one only after confirming another covers it: \
                   tend review withdraw ID",
        })
        .collect();
    (findings, differs)
}

/// Workspace, work and alias.
type TaskAlias<'a> = (&'a str, &'a str, &'a str);

/// A pipeline generation and a result it filed.
type FiledRun<'a> = (u64, &'a ReviewItem);

/// Old results of a task alias whose later pipeline run filed one too. A
/// plain newer claim on a target is not enough: one session or task may file
/// many separate results.
fn later_runs(open: &[&ReviewItem], is_old: impl Fn(&ReviewItem) -> bool) -> Vec<Finding> {
    let mut runs: BTreeMap<TaskAlias<'_>, Vec<FiledRun<'_>>> = BTreeMap::new();
    for &item in open {
        if let ReviewTarget::Work {
            workspace,
            work,
            alias: Some(alias),
            pipeline_generation: Some(run),
        } = &item.target
        {
            runs.entry((workspace.as_str(), work.as_str(), alias.as_str()))
                .or_default()
                .push((*run, item));
        }
    }
    runs.into_values()
        .filter_map(|filed| {
            let (latest, newer) = *filed
                .iter()
                .max_by_key(|(run, item)| (*run, item.generation))?;
            // Run number, review generation and time must all agree.
            let followed: Vec<&ReviewItem> = filed
                .iter()
                .filter(|(run, item)| {
                    *run < latest
                        && item.generation < newer.generation
                        && item.requested_at < newer.requested_at
                        && is_old(item)
                })
                .map(|(_, item)| *item)
                .collect();
            if followed.is_empty() {
                return None;
            }
            Some(Finding {
                relation: Relation::LaterRunFiled,
                basis: Basis::PipelineGeneration,
                next: std::iter::once(newer)
                    .chain(followed.iter().copied())
                    .map(|item| show(&item.id))
                    .collect(),
                ids: ids(&followed),
                newer_id: Some(newer.id.clone()),
                then: "inspect every id, the later run first. Nothing is closed for you: withdraw \
                       an older result only after confirming the later one covers it: \
                       tend review withdraw ID",
            })
        })
        .collect()
}

pub(super) fn listed(entries: &[String], separator: &str) -> String {
    let mut out: Vec<String> = entries.iter().take(TEXT_IDS).map(|e| clean(e)).collect();
    if entries.len() > TEXT_IDS {
        out.push(format!("(+{} more in --json)", entries.len() - TEXT_IDS));
    }
    out.join(separator)
}

/// The text section; empty when no result is old enough to judge.
pub(super) fn render(lifecycle: &Lifecycle) -> String {
    let mut out = String::new();
    if lifecycle.old_results == 0 {
        return out;
    }
    let _ = writeln!(
        out,
        "old results compared ({}): {} to compare by hand",
        lifecycle.old_results,
        match lifecycle.findings.len() {
            0 => "no duplicate or later-run candidates".to_owned(),
            1 => "1 candidate set".to_owned(),
            count => format!("{count} candidate sets"),
        },
    );
    for finding in lifecycle.findings.iter().take(TEXT_FINDINGS) {
        let ids = listed(&finding.ids, " ");
        let _ = match (&finding.relation, &finding.newer_id) {
            (Relation::LaterRunFiled, Some(newer)) => write!(
                out,
                "  maybe superseded ({}): {ids}; later run filed {}",
                finding.ids.len(),
                clean(newer),
            ),
            _ => write!(out, "  possible duplicates ({}): {ids}", finding.ids.len()),
        };
        let _ = writeln!(out, " [{}]", finding.basis.label());
        let _ = writeln!(out, "    next: {}", listed(&finding.next, "  ·  "));
        let _ = writeln!(out, "    then: {}", finding.then);
    }
    if lifecycle.findings.len() > TEXT_FINDINGS {
        let more = lifecycle.findings.len() - TEXT_FINDINGS;
        let _ = writeln!(out, "  … {more} more sets in --json");
    }
    if lifecycle.evidence_differs > 0 {
        let _ = writeln!(
            out,
            "  same summary, different question, evidence, checks or patch state: {} sets \
             (differing results are not called duplicates)",
            lifecycle.evidence_differs,
        );
    }
    for (label, ids) in [
        (
            "no evidence pointer or tend check on the card, filed patch not looked up",
            &lifecycle.no_evidence_ids,
        ),
        ("filed patch incomplete", &lifecycle.patch_incomplete_ids),
    ] {
        if !ids.is_empty() {
            let _ = writeln!(out, "  {label} ({}): {}", ids.len(), listed(ids, " "));
        }
    }
    for gap in &lifecycle.not_checked {
        let _ = writeln!(out, "  not checked: {gap}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-12-29 12:00 UTC);

    /// Two checkouts, absolute on the host: `/a` has no drive on Windows, so
    /// evidence validation refuses it there.
    const REPOS: [&str; 2] = if cfg!(windows) {
        [r"C:\a", r"C:\b"]
    } else {
        ["/a", "/b"]
    };

    /// One edit to a result.
    type Change = fn(&mut ReviewItem);

    fn work(run: Option<u64>) -> Value {
        let mut target = json!({
            "kind": "work", "workspace": "tend", "work": "x", "alias": "impl",
        });
        if let Some(run) = run {
            target["pipeline_generation"] = run.into();
        }
        target
    }

    fn result(id: &str, days: i64, generation: u64, target: Value, summary: &str) -> ReviewItem {
        let mut item: ReviewItem = serde_json::from_value(json!({
            "id": id, "generation": generation, "summary": summary, "target": target,
            "requested_at": "2026-12-29T12:00:00Z", "requested_by": {"kind": "agent"},
        }))
        .unwrap();
        item.requested_at = NOW - time::Duration::days(days);
        item
    }

    fn pointing(mut item: ReviewItem, evidence: &Value) -> ReviewItem {
        item.decision = serde_json::from_value(json!({ "evidence": evidence })).unwrap();
        item
    }

    fn judge(items: Vec<ReviewItem>) -> Lifecycle {
        let queue = PendingQueue {
            items: items
                .into_iter()
                .map(|item| PendingItem::Review(Box::new(item)))
                .collect(),
            ..PendingQueue::default()
        };
        classify(&queue, 7, NOW)
    }

    #[test]
    fn copies_match_on_target_and_folded_summary_including_a_young_copy() {
        let found = judge(vec![
            result("rv_new", 1, 3, work(None), "Port  the\nreader "),
            result("rv_old", 20, 1, work(None), "Port the reader"),
            result("rv_other", 20, 2, work(None), "Port the writer"),
        ]);
        assert_eq!(found.old_results, 2);
        assert_eq!(found.findings.len(), 1);
        let finding = &found.findings[0];
        assert_eq!(finding.relation, Relation::DuplicateCandidate);
        assert_eq!(finding.basis, Basis::TargetSummary);
        assert_eq!(finding.ids, ["rv_old", "rv_new"]);
        assert_eq!(
            finding.next,
            ["tend review show rv_old", "tend review show rv_new"]
        );
    }

    #[test]
    fn weak_matches_are_not_duplicates() {
        let session = |id: &str| json!({"kind": "session", "session_id": id});
        for items in [
            // Another target, or another run of the same one.
            vec![
                result("rv_1", 20, 1, session("a"), "done"),
                result("rv_2", 20, 1, session("b"), "done"),
            ],
            vec![
                result("rv_1", 20, 1, work(None), "done"),
                result("rv_2", 20, 2, work(Some(1)), "done"),
            ],
            // Summaries that identify nothing.
            vec![
                result("rv_1", 20, 1, work(None), " \n"),
                result("rv_2", 20, 2, work(None), ""),
            ],
            vec![
                result("rv_1", 20, 1, work(None), GENERIC_SUMMARY),
                result("rv_2", 20, 2, work(None), GENERIC_SUMMARY),
            ],
            // One id listed twice, and copies that are all young.
            vec![
                result("rv_1", 20, 1, work(None), "done"),
                result("rv_1", 20, 1, work(None), "done"),
            ],
            vec![
                result("rv_1", 2, 1, work(None), "done"),
                result("rv_2", 1, 2, work(None), "done"),
            ],
        ] {
            let found = judge(items);
            assert!(found.findings.is_empty(), "{found:?}");
            assert_eq!(found.evidence_differs, 0);
        }
    }

    #[test]
    fn evidence_strengthens_a_match_and_a_difference_blocks_it() {
        let copy = |id: &str, generation, evidence: &Value| {
            pointing(result(id, 20, generation, work(None), "done"), evidence)
        };
        let same = judge(vec![
            copy(
                "rv_1",
                1,
                &json!([{"kind": "commit", "sha": "abcd", "repo": "/a"}]),
            ),
            copy(
                "rv_2",
                2,
                &json!([{"kind": "commit", "sha": "abcd", "repo": "/b"}]),
            ),
        ]);
        assert_eq!(same.findings[0].basis, Basis::TargetSummaryEvidence);
        assert!(same.no_evidence_ids.is_empty());

        let first = copy("rv_1", 1, &json!([{"kind": "commit", "sha": "abcd"}]));
        let mut asks = first.clone();
        asks.id = "rv_2".into();
        asks.decision.as_mut().unwrap().needed = Some("Ship it?".into());
        for second in [
            copy("rv_2", 2, &json!([{"kind": "commit", "sha": "ef01"}])),
            result("rv_2", 20, 2, work(None), "done"),
            asks,
        ] {
            let found = judge(vec![first.clone(), second]);
            assert!(found.findings.is_empty(), "{found:?}");
            assert_eq!(found.evidence_differs, 1);
        }
    }

    /// Two old results alike but for what `change` does to the second.
    fn pair(first: ReviewItem, change: impl FnOnce(&mut ReviewItem)) -> Lifecycle {
        let mut second = first.clone();
        second.id = "rv_2".into();
        second.generation += 1;
        change(&mut second);
        judge(vec![first, second])
    }

    #[test]
    fn a_different_decision_check_patch_state_or_diff_repo_blocks_a_match() {
        let mut first = pointing(
            result("rv_1", 20, 1, work(None), "done"),
            &json!([
                {"kind": "diff", "range": "main..HEAD", "repo": REPOS[0]},
                {"kind": "test", "command": "cargo test", "passed": true},
            ]),
        );
        let decision = first.decision.as_mut().unwrap();
        assert_eq!(
            Evidence::parse("diff:main..HEAD", Some(REPOS[0])).as_ref(),
            Ok(&decision.evidence[0]),
            "the fixture is valid evidence on this host"
        );
        decision.options = vec!["merge".into(), "hold".into()];
        decision.recommendation = Some("merge".into());
        first.verification = serde_json::from_value(json!({
            "passed": true, "ran_at": "2026-12-01T00:00:00Z",
            "checks": [{"command": "just test", "passed": true, "exit_code": 0, "tail": "1s"}],
        }))
        .unwrap();
        first.patch_incomplete = Some("too large".into());

        let same = pair(first.clone(), |item| {
            let verification = item.verification.as_mut().unwrap();
            verification.ran_at += time::Duration::days(1);
            verification.checks[0].tail = "2s".into();
        });
        assert_eq!(same.findings.len(), 1, "run time and output vary");
        assert_eq!(same.evidence_differs, 0);

        let changes: [(&str, Change); 10] = [
            ("options", |item| {
                item.decision.as_mut().unwrap().options.pop();
            }),
            ("recommendation", |item| {
                item.decision.as_mut().unwrap().recommendation = Some("hold".into());
            }),
            ("diff repo", |item| {
                item.decision.as_mut().unwrap().evidence[0] =
                    Evidence::parse("diff:main..HEAD", Some(REPOS[1])).unwrap();
            }),
            ("unknown diff repo", |item| {
                item.decision.as_mut().unwrap().evidence[0] =
                    Evidence::parse("diff:main..HEAD", None).unwrap();
            }),
            ("test run by tend", |item| {
                if let Evidence::Test { verified, .. } =
                    &mut item.decision.as_mut().unwrap().evidence[1]
                {
                    *verified = true;
                }
            }),
            ("no verification", |item| item.verification = None),
            ("verdict", |item| {
                item.verification.as_mut().unwrap().passed = false;
            }),
            ("check", |item| {
                item.verification.as_mut().unwrap().checks[0].exit_code = None;
            }),
            ("patch complete", |item| item.patch_incomplete = None),
            ("patch reason", |item| {
                item.patch_incomplete = Some("no checkout".into());
            }),
        ];
        for (what, change) in changes {
            let found = pair(first.clone(), change);
            assert!(found.findings.is_empty(), "{what}: {found:?}");
            assert_eq!(found.evidence_differs, 1, "{what}");
        }
    }

    #[test]
    fn checked_copies_without_pointers_are_not_said_to_lack_evidence() {
        let mut first = result("rv_1", 20, 1, work(None), "done");
        first.verification = serde_json::from_value(json!({
            "passed": true, "ran_at": "2026-12-01T00:00:00Z", "checks": [],
        }))
        .unwrap();
        let found = pair(first, |_| ());
        assert_eq!(found.findings[0].basis, Basis::TargetSummary);
        assert!(found.no_evidence_ids.is_empty());
        let out = render(&found);
        assert!(out.contains("no evidence pointers to compare"), "{out}");
        assert!(!out.contains("no evidence recorded"), "{out}");
    }

    #[test]
    fn every_id_is_inspected_and_none_is_preferred_for_being_newest() {
        let copies = judge(
            (1..=3u64)
                .map(|n| result(&format!("rv_{n}"), 20, n, work(None), "done"))
                .collect(),
        );
        let shows = ["rv_1", "rv_2", "rv_3"].map(show);
        assert_eq!(copies.findings[0].next, shows);
        let out = render(&copies);
        assert!(out.contains("inspect every id"), "{out}");
        assert!(out.contains("Nothing is closed for you"), "{out}");
        assert!(!out.contains("newest"), "{out}");
        for command in shows {
            assert!(out.contains(&command), "{out}");
        }

        let runs = judge(vec![
            result("rv_1", 30, 1, work(Some(1)), "done"),
            result("rv_2", 20, 2, work(Some(2)), "done"),
            result("rv_3", 10, 3, work(Some(3)), "done"),
        ]);
        assert_eq!(runs.findings[0].next, ["rv_3", "rv_1", "rv_2"].map(show));
    }

    #[test]
    fn only_a_later_pipeline_run_marks_older_results() {
        let found = judge(vec![
            result("rv_1", 30, 1, work(Some(1)), "first"),
            result("rv_2", 20, 2, work(Some(2)), "second"),
            result("rv_3", 1, 3, work(Some(3)), "third"),
        ]);
        assert_eq!(found.findings.len(), 1);
        let finding = &found.findings[0];
        assert_eq!(finding.relation, Relation::LaterRunFiled);
        assert_eq!(finding.ids, ["rv_1", "rv_2"]);
        assert_eq!(finding.newer_id.as_deref(), Some("rv_3"));

        for items in [
            // A newer claim with no run, or in the same run, proves nothing.
            vec![
                result("rv_1", 30, 1, work(None), "first"),
                result("rv_2", 20, 2, work(None), "second"),
            ],
            vec![
                result("rv_1", 30, 1, work(Some(1)), "first"),
                result("rv_2", 20, 2, work(Some(1)), "second"),
            ],
            // The run number and the filing order disagree.
            vec![
                result("rv_1", 30, 1, work(Some(2)), "first"),
                result("rv_2", 20, 2, work(Some(1)), "second"),
            ],
        ] {
            assert!(judge(items).findings.is_empty());
        }
    }

    #[test]
    fn a_decided_result_is_never_compared() {
        let mut decided = result("rv_1", 30, 1, work(None), "done");
        decided.disposition = serde_json::from_value(json!({
            "kind": "accepted", "by": {"kind": "user"}, "at": "2026-12-20T00:00:00Z",
        }))
        .unwrap();
        let found = judge(vec![decided, result("rv_2", 20, 2, work(None), "done")]);
        assert_eq!(found.old_results, 1);
        assert!(found.findings.is_empty());
        assert!(found.not_checked.contains(&DECIDED));
    }

    #[test]
    fn missing_evidence_and_a_partial_read_are_said() {
        let mut cut = result("rv_cut", 20, 1, work(None), "one");
        cut.patch_incomplete = Some("private reason".into());
        cut.anchor = Some("commit:abcd".into());
        let mut queue = PendingQueue {
            items: vec![
                PendingItem::Review(Box::new(cut)),
                PendingItem::Review(Box::new(result("rv_bare", 9, 2, work(None), "two"))),
                PendingItem::Review(Box::new(result("rv_young", 1, 3, work(None), "three"))),
            ],
            ..PendingQueue::default()
        };
        let whole = classify(&queue, 7, NOW);
        assert_eq!(whole.no_evidence_ids, ["rv_bare"]);
        assert_eq!(whole.patch_incomplete_ids, ["rv_cut"]);
        assert_eq!(whole.not_checked, [DECIDED, LINKED]);
        queue.truncated = true;
        let partial = classify(&queue, 7, NOW);
        assert!(partial.not_checked.contains(&PARTIAL));
        let out = render(&partial);
        assert!(
            out.contains("tend check on the card, filed patch not looked up (1): rv_bare"),
            "{out}"
        );
        assert!(!out.contains("no evidence on the card"), "{out}");
        assert!(out.contains(PARTIAL), "{out}");
        assert!(!out.contains("private reason"), "{out}");
        assert_eq!(render(&judge(Vec::new())), "");
    }

    #[test]
    fn listed_joins_with_the_given_separator_and_counts_what_it_cuts() {
        let entries: Vec<String> = (1..=TEXT_IDS + 1).map(|n| format!("e{n}")).collect();
        assert_eq!(listed(&[], " "), "");
        assert_eq!(listed(&entries[..1], "  ·  "), "e1");
        assert_eq!(listed(&entries[..TEXT_IDS], " "), "e1 e2 e3 e4 e5");
        assert_eq!(
            listed(&entries, "  ·  "),
            "e1  ·  e2  ·  e3  ·  e4  ·  e5  ·  (+1 more in --json)"
        );
    }

    #[test]
    fn output_lists_ids_and_safe_commands_without_any_text_from_the_result() {
        let copies = (1..=7u64)
            .map(|n| {
                let item = result(&format!("rv_{n}"), 20, n, work(None), "secret summary");
                pointing(item, &json!([{"kind": "path", "path": "/secret/path"}]))
            })
            .collect();
        let found = judge(copies);
        let json = serde_json::to_value(&found).unwrap();
        assert_eq!(json["findings"][0]["relation"], "duplicate_candidate");
        assert_eq!(json["findings"][0]["basis"], "target_summary_evidence");
        assert_eq!(json["findings"][0]["ids"].as_array().unwrap().len(), 7);
        let out = render(&found);
        assert!(
            out.contains("possible duplicates (7): rv_1 rv_2 rv_3 rv_4 rv_5 (+2 more in --json)"),
            "{out}"
        );
        assert!(
            out.contains("tend review show rv_5  ·  (+2 more in --json)"),
            "{out}"
        );
        assert_eq!(json["findings"][0]["next"].as_array().unwrap().len(), 7);
        for text in [json.to_string(), out] {
            assert!(!text.contains("secret"), "{text}");
        }
        for command in &found.findings[0].next {
            assert!(command.starts_with("tend review show rv_"), "{command}");
        }
    }
}
