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
    /// Same target and summary; no copy records evidence to compare.
    TargetSummary,
    /// Same target, summary and recorded evidence pointers.
    TargetSummaryEvidence,
    /// Same task alias, higher pipeline generation, filed later.
    PipelineGeneration,
}

impl Basis {
    fn label(self) -> &'static str {
        match self {
            Self::TargetSummary => "same target and summary; no evidence recorded to compare",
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
    /// Sets with the same target and summary but a different question or
    /// different evidence; the differing ones are not called duplicates.
    evidence_differs: usize,
    /// Old results with no anchor, evidence or tend check on the card.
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
/// vary between copies of one result, so they are left out.
fn pointers(item: &ReviewItem) -> BTreeSet<String> {
    let evidence = item.decision.iter().flat_map(|d| &d.evidence);
    evidence
        .map(|evidence| match evidence {
            Evidence::Commit { sha, .. } => format!("commit:{sha}"),
            Evidence::PullRequest { url } => format!("pr:{url}"),
            Evidence::Diff { range, .. } => format!("diff:{range}"),
            Evidence::Test {
                command, passed, ..
            } => format!("test:{passed:?}:{command}"),
            Evidence::Path { path } => format!("path:{path}"),
        })
        .chain(item.anchor.iter().map(|anchor| format!("anchor:{anchor}")))
        .collect()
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

/// Copies of one result, and how many same-summary sets differ in question
/// or evidence.
fn duplicate_sets(
    open: &[&ReviewItem],
    is_old: impl Fn(&ReviewItem) -> bool,
) -> (Vec<Finding>, usize) {
    type Recorded = (Option<String>, BTreeSet<String>);
    let mut sets: BTreeMap<(String, String), BTreeMap<Recorded, Vec<&ReviewItem>>> =
        BTreeMap::new();
    for item in open {
        // The whole target: another pipeline run or attempt is another result.
        let (Some(summary), Ok(target)) = (
            normalized(&item.summary),
            serde_json::to_string(&item.target),
        ) else {
            continue;
        };
        let question = item.decision.as_ref().and_then(|d| d.needed.clone());
        sets.entry((target, summary))
            .or_default()
            .entry((question, pointers(item)))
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
        .map(|((_, pointers), copies)| Finding {
            relation: Relation::DuplicateCandidate,
            basis: if pointers.is_empty() {
                Basis::TargetSummary
            } else {
                Basis::TargetSummaryEvidence
            },
            next: vec![show(&copies[0].id), show(&copies[copies.len() - 1].id)],
            ids: ids(&copies),
            newer_id: None,
            then: "compare them; if they are one result, keep the newest and withdraw each \
                   other: tend review withdraw ID",
        })
        .collect();
    (findings, differs)
}

/// Old results of a task alias whose later pipeline run filed one too. A
/// plain newer claim on a target is not enough: one session or task may file
/// many separate results.
fn later_runs(open: &[&ReviewItem], is_old: impl Fn(&ReviewItem) -> bool) -> Vec<Finding> {
    let mut runs: BTreeMap<(&str, &str, &str), Vec<(u64, &ReviewItem)>> = BTreeMap::new();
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
            let oldest = followed.first()?;
            Some(Finding {
                relation: Relation::LaterRunFiled,
                basis: Basis::PipelineGeneration,
                next: vec![show(&oldest.id), show(&newer.id)],
                ids: ids(&followed),
                newer_id: Some(newer.id.clone()),
                then: "review the later run first; withdraw an older result only if the later \
                       one covers it: tend review withdraw ID",
            })
        })
        .collect()
}

pub(super) fn listed(ids: &[String]) -> String {
    let mut out: Vec<String> = ids.iter().take(TEXT_IDS).map(|id| clean(id)).collect();
    if ids.len() > TEXT_IDS {
        out.push(format!("(+{} more in --json)", ids.len() - TEXT_IDS));
    }
    out.join(" ")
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
        let ids = listed(&finding.ids);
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
        let _ = writeln!(out, "    next: {}", clean(&finding.next.join("  ·  ")));
        let _ = writeln!(out, "    then: {}", finding.then);
    }
    if lifecycle.findings.len() > TEXT_FINDINGS {
        let more = lifecycle.findings.len() - TEXT_FINDINGS;
        let _ = writeln!(out, "  … {more} more sets in --json");
    }
    if lifecycle.evidence_differs > 0 {
        let _ = writeln!(
            out,
            "  same summary, different question or evidence: {} sets (not called duplicates)",
            lifecycle.evidence_differs,
        );
    }
    for (label, ids) in [
        ("no evidence on the card", &lifecycle.no_evidence_ids),
        ("filed patch incomplete", &lifecycle.patch_incomplete_ids),
    ] {
        if !ids.is_empty() {
            let _ = writeln!(out, "  {label} ({}): {}", ids.len(), listed(ids));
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
            out.contains("no evidence on the card (1): rv_bare"),
            "{out}"
        );
        assert!(out.contains(PARTIAL), "{out}");
        assert!(!out.contains("private reason"), "{out}");
        assert_eq!(render(&judge(Vec::new())), "");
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
        for text in [json.to_string(), out] {
            assert!(!text.contains("secret"), "{text}");
        }
        for command in &found.findings[0].next {
            assert!(command.starts_with("tend review show rv_"), "{command}");
        }
    }
}
