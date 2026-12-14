//! `tend review decline`: the person declines open questions from the
//! terminal, whether or not their asker is still live, as the dashboard's
//! Decline does. Each asker gets the declined reply (`--note`, or the
//! standard words), recorded as the operator console, and only while the
//! question is still at the generation read. Without `--yes` it only
//! prints what it would decline.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tend::collaboration::fyi::Attention;
use tend::decision_queue::{
    HumanRequestEntry, PendingItem, PendingQueue, DECISION_DECLINE_CAPABILITY, MAX_QUEUE_LIMIT,
};
use tend::ipc::Client;
use time::OffsetDateTime;

use crate::review_cmd::{asker, first_line};

/// What to decline: these ids, or every open question older than an age.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    /// `ID` or `ID@GENERATION`, as given.
    Ids(Vec<String>),
    OlderThan(time::Duration),
}

/// One question chosen, at the generation it is declined at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Target {
    pub(crate) request_id: String,
    pub(crate) generation: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) created_at: OffsetDateTime,
    pub(crate) asker: String,
    pub(crate) question: String,
}

/// One id that was asked for but is not declined, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Skip {
    pub(crate) request_id: String,
    pub(crate) reason: String,
}

#[derive(Debug, Default, Serialize)]
struct Report {
    dry_run: bool,
    selected: Vec<Target>,
    skipped: Vec<Skip>,
    declined: Vec<String>,
    failed: Vec<Skip>,
    /// The queue read was cut at its limit: `--older-than` may have missed
    /// older questions past it.
    truncated: bool,
}

/// Parse `--older-than` (`7d`, `12h`, `30m`).
pub(crate) fn parse_age(text: &str) -> Result<time::Duration, String> {
    let age = tend::automation::parse_duration(text)?;
    if age <= time::Duration::ZERO {
        return Err("--older-than needs an age above zero, like 7d".into());
    }
    Ok(age)
}

fn clean(text: &str) -> String {
    tend::fleet::sanitize_terminal_text(text).replace(['\n', '\r', '\t'], " ")
}

fn target(entry: &HumanRequestEntry, generation: u64) -> Target {
    Target {
        request_id: entry.request_id.clone(),
        generation,
        created_at: entry.created_at,
        asker: asker(entry),
        question: first_line(&entry.body).to_owned(),
    }
}

fn is_fyi(entry: &HumanRequestEntry) -> bool {
    entry.attention == Some(Attention::Fyi)
}

/// Choose the open questions `selection` names in `queue`. An explicit
/// `ID@GENERATION` is declined at that generation, so a preview's line
/// declines only what it showed; a bare id at the one read now. FYIs are
/// not declined (`tend review seen` clears them); `--older-than` leaves
/// out tendd's own items too (`tend review cleanup` closes those).
pub(crate) fn select(
    queue: &PendingQueue,
    selection: &Selection,
    now: OffsetDateTime,
) -> (Vec<Target>, Vec<Skip>) {
    let questions: Vec<&HumanRequestEntry> = queue
        .items
        .iter()
        .filter_map(|item| match item {
            PendingItem::HumanRequest(entry) => Some(entry),
            _ => None,
        })
        .collect();
    let mut chosen = Vec::new();
    let mut skipped = Vec::new();
    match selection {
        Selection::Ids(ids) => {
            for raw in ids {
                let (id, pinned) = match raw.rsplit_once('@') {
                    Some((id, generation)) => {
                        let Ok(generation) = generation.parse::<u64>() else {
                            skipped.push(Skip {
                                request_id: raw.clone(),
                                reason: "the generation after @ is not a number".into(),
                            });
                            continue;
                        };
                        (id, Some(generation))
                    }
                    None => (raw.as_str(), None),
                };
                let skip = |reason: &str| Skip {
                    request_id: id.to_owned(),
                    reason: reason.to_owned(),
                };
                if chosen.iter().any(|t: &Target| t.request_id == id) {
                    continue;
                }
                let Some(entry) = questions.iter().find(|entry| entry.request_id == id) else {
                    skipped.push(skip("not an open question in your turn"));
                    continue;
                };
                if is_fyi(entry) {
                    skipped.push(skip(
                        "an FYI, not a question: mark it seen with `tend review seen`",
                    ));
                    continue;
                }
                match pinned.or(entry.generation) {
                    Some(generation) => chosen.push(target(entry, generation)),
                    None => skipped.push(skip(
                        "this tendd lists no generation for it; restart it with the same tend build",
                    )),
                }
            }
        }
        Selection::OlderThan(age) => {
            let mut old: Vec<&&HumanRequestEntry> = questions
                .iter()
                .filter(|entry| now - entry.created_at >= *age)
                .filter(|entry| !is_fyi(entry) && !entry.system)
                .collect();
            old.sort_by(|a, b| (a.created_at, &a.request_id).cmp(&(b.created_at, &b.request_id)));
            for entry in old {
                match entry.generation {
                    Some(generation) => chosen.push(target(entry, generation)),
                    None => skipped.push(Skip {
                        request_id: entry.request_id.clone(),
                        reason: "this tendd lists no generation for it; restart it with the same tend build".into(),
                    }),
                }
            }
        }
    }
    (chosen, skipped)
}

fn render(report: &Report, now: OffsetDateTime) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if report.dry_run {
        let _ = writeln!(
            out,
            "would decline {} question{} (each asker gets the declined reply):",
            report.selected.len(),
            if report.selected.len() == 1 { "" } else { "s" }
        );
    }
    for target in &report.selected {
        let id = clean(&format!("{}@{}", target.request_id, target.generation));
        let status = if report.dry_run {
            ""
        } else if report.declined.contains(&target.request_id) {
            "declined  "
        } else {
            "not declined  "
        };
        let _ = writeln!(
            out,
            "  {status}{id}  {:>4}  {}  {}",
            crate::attend::humanize_since(target.created_at, now),
            clean(&target.asker),
            clean(&target.question),
        );
    }
    for skip in report.skipped.iter().chain(&report.failed) {
        let _ = writeln!(
            out,
            "  skipped {}: {}",
            clean(&skip.request_id),
            clean(&skip.reason)
        );
    }
    if report.truncated {
        let _ = writeln!(
            out,
            "  the queue was cut at {MAX_QUEUE_LIMIT} items: run it again after these to reach the rest"
        );
    }
    if report.dry_run {
        if report.selected.is_empty() {
            out.push_str("nothing to decline\n");
        } else {
            out.push_str("nothing changed: run it again with --yes to decline them\n");
        }
    } else {
        let _ = writeln!(
            out,
            "{} declined · {} not declined",
            report.declined.len(),
            report.failed.len()
        );
    }
    out
}

async fn require_decline(client: &Client) -> Result<()> {
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == DECISION_DECLINE_CAPABILITY)
    {
        bail!("this tendd cannot decline questions ({DECISION_DECLINE_CAPABILITY}); restart it with the same tend build");
    }
    Ok(())
}

/// `tend review decline`.
pub(crate) async fn run(
    client: &Client,
    selection: Selection,
    note: Option<&str>,
    yes: bool,
    json: bool,
) -> Result<()> {
    require_decline(client).await?;
    let queue = client
        .decision_queue(&tend::decision_queue::operator_origin(), MAX_QUEUE_LIMIT)
        .await?;
    let now = OffsetDateTime::now_utc();
    let (selected, skipped) = select(&queue, &selection, now);
    let mut report = Report {
        dry_run: !yes,
        selected,
        skipped,
        truncated: queue.truncated,
        ..Report::default()
    };
    if yes {
        for target in &report.selected {
            match client
                .decision_decline(&target.request_id, target.generation, note)
                .await
            {
                Ok(receipt) => report.declined.push(receipt.request_id),
                Err(error) => report.failed.push(Skip {
                    request_id: target.request_id.clone(),
                    reason: error.to_string(),
                }),
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        print!("{}", render(&report, now));
    }
    let missed = report.failed.len() + report.skipped.len();
    if missed > 0 {
        bail!(
            "{missed} question{} not declined",
            if missed == 1 { "" } else { "s" }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn entry(id: &str, created_at: &str, extra: serde_json::Value) -> PendingItem {
        let mut value = serde_json::json!({
            "request_id": id, "action": "information", "body": "Which branch?\nmore",
            "from_session_id": "s", "from_pane": "%42", "from_alias": "otpeek",
            "created_at": created_at, "generation": 3,
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        PendingItem::HumanRequest(serde_json::from_value(value).unwrap())
    }

    fn queue() -> PendingQueue {
        PendingQueue {
            items: vec![
                entry("rq_new", "2026-12-13T00:00:00Z", serde_json::json!({})),
                entry("rq_old", "2026-11-12T00:00:00Z", serde_json::json!({})),
                entry("rq_week", "2026-12-06T23:00:00Z", serde_json::json!({})),
                entry(
                    "rq_fyi",
                    "2026-11-01T00:00:00Z",
                    serde_json::json!({"attention": "fyi"}),
                ),
                entry(
                    "rq_tend",
                    "2026-11-01T00:00:00Z",
                    serde_json::json!({"system": true}),
                ),
            ],
            ..PendingQueue::default()
        }
    }

    fn ids(targets: &[Target]) -> Vec<&str> {
        targets.iter().map(|t| t.request_id.as_str()).collect()
    }

    #[test]
    fn older_than_selects_every_open_question_past_the_age_oldest_first() {
        let now = datetime!(2026-12-14 00:00 UTC);
        let (chosen, skipped) = select(
            &queue(),
            &Selection::OlderThan(parse_age("7d").unwrap()),
            now,
        );
        // Not the day-old one, not the FYI, not tendd's own item.
        assert_eq!(ids(&chosen), ["rq_old", "rq_week"]);
        assert!(skipped.is_empty());
        assert_eq!(chosen[0].generation, 3);
        assert_eq!(chosen[0].asker, "@otpeek");
        assert_eq!(chosen[0].question, "Which branch?");
        let (chosen, _) = select(
            &queue(),
            &Selection::OlderThan(parse_age("8d").unwrap()),
            now,
        );
        assert_eq!(ids(&chosen), ["rq_old"]);
        assert!(parse_age("0").is_err());
        assert!(parse_age("7").is_err());
    }

    #[test]
    fn explicit_ids_keep_a_pinned_generation_and_skip_what_is_not_a_question() {
        let now = datetime!(2026-12-14 00:00 UTC);
        let (chosen, skipped) = select(
            &queue(),
            &Selection::Ids(vec![
                "rq_new@2".into(),
                "rq_old".into(),
                "rq_old".into(),
                "rq_fyi".into(),
                "rq_gone".into(),
                "rq_week@x".into(),
            ]),
            now,
        );
        assert_eq!(ids(&chosen), ["rq_new", "rq_old"]);
        // The preview's generation, not the one read now: the daemon refuses
        // it if the asker added to the question since.
        assert_eq!(chosen[0].generation, 2);
        assert_eq!(chosen[1].generation, 3);
        let skipped: Vec<_> = skipped.iter().map(|s| s.request_id.as_str()).collect();
        assert_eq!(skipped, ["rq_fyi", "rq_gone", "rq_week@x"]);
    }

    #[test]
    fn a_preview_changes_nothing_and_says_how_to_apply_it() {
        let now = datetime!(2026-12-14 00:00 UTC);
        let (selected, skipped) = select(
            &queue(),
            &Selection::OlderThan(parse_age("7d").unwrap()),
            now,
        );
        let report = Report {
            dry_run: true,
            selected,
            skipped,
            ..Report::default()
        };
        let text = render(&report, now);
        assert!(text.starts_with("would decline 2 questions"), "{text}");
        assert!(text.contains("rq_old@3"), "{text}");
        assert!(text.contains("--yes"), "{text}");
    }
}
