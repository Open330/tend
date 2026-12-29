//! Where the request behind each old result stands now.
//!
//! Status only. A finished request does not prove its work ran, and no status
//! settles a result: every result listed here still awaits a decision. Rows
//! carry ids, never a request's or a result's text.

use super::lifecycle::{listed, open_results};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use tend::collaboration::RequestStatus;
use tend::decision_queue::PendingQueue;
use tend::review::ReviewTarget;
use time::OffsetDateTime;

/// Most requests asked about in one run: one metadata batch.
pub(super) const MAX_ASKED: usize = super::super::backlog::MAX_LIMIT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Standing {
    Terminal,
    Open,
    /// Not checked; the status says why.
    Unknown,
}

/// The request's own status, or why it is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Completed,
    Blocked,
    Declined,
    Failed,
    Expired,
    Cancelled,
    Queued,
    Claimed,
    /// tendd answered without this request.
    Missing,
    OverLimit,
    /// The whole check failed; the report's `unavailable` says why.
    Unavailable,
}

impl From<RequestStatus> for Status {
    fn from(status: RequestStatus) -> Self {
        match status {
            RequestStatus::Completed => Self::Completed,
            RequestStatus::Blocked => Self::Blocked,
            RequestStatus::Declined => Self::Declined,
            RequestStatus::Failed => Self::Failed,
            RequestStatus::Expired => Self::Expired,
            RequestStatus::Cancelled => Self::Cancelled,
            RequestStatus::Queued => Self::Queued,
            RequestStatus::Claimed => Self::Claimed,
        }
    }
}

impl Status {
    fn standing(self) -> Standing {
        match self {
            Self::Completed
            | Self::Blocked
            | Self::Declined
            | Self::Failed
            | Self::Expired
            | Self::Cancelled => Standing::Terminal,
            Self::Queued | Self::Claimed => Standing::Open,
            Self::Missing | Self::OverLimit | Self::Unavailable => Standing::Unknown,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Completed => "terminal, completed",
            Self::Blocked => "terminal, blocked",
            Self::Declined => "terminal, declined",
            Self::Failed => "terminal, failed",
            Self::Expired => "terminal, expired",
            Self::Cancelled => "terminal, cancelled",
            Self::Queued => "still open, queued",
            Self::Claimed => "still open, claimed",
            Self::Missing => "unknown, tendd returned no status",
            Self::OverLimit => "unknown, not checked: over the limit for one run",
            Self::Unavailable => "unknown, not checked: status unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Linked {
    review_id: String,
    request_id: String,
}

#[derive(Debug, Serialize)]
struct Group {
    standing: Standing,
    status: Status,
    count: usize,
    /// Oldest result first.
    results: Vec<Linked>,
    /// Only reads.
    next: String,
}

#[derive(Debug, Serialize)]
pub(super) struct Originals {
    /// Old open results filed against a request.
    results: usize,
    /// Distinct requests behind them.
    requests: usize,
    /// Most requests asked about in one run, oldest result first.
    limit: usize,
    groups: Vec<Group>,
}

/// Open results that have waited at least `days` and were filed against a
/// request, oldest first.
pub(super) fn linked(queue: &PendingQueue, days: u16, now: OffsetDateTime) -> Vec<Linked> {
    open_results(queue)
        .into_iter()
        .filter(|item| now - item.requested_at >= time::Duration::days(i64::from(days)))
        .filter_map(|item| match &item.target {
            ReviewTarget::Request { request_id, .. } => Some(Linked {
                review_id: item.id.clone(),
                request_id: request_id.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// The distinct requests to ask about, at most [`MAX_ASKED`].
pub(super) fn to_ask(linked: &[Linked]) -> Vec<String> {
    let mut seen = HashSet::new();
    linked
        .iter()
        .map(|link| link.request_id.as_str())
        .filter(|id| seen.insert(*id))
        .take(MAX_ASKED)
        .map(str::to_owned)
        .collect()
}

/// Group `linked` by status. `outcomes` is what tendd said about `asked`, or
/// `None` when it could not be asked.
pub(super) fn classify(
    linked: Vec<Linked>,
    asked: &[String],
    outcomes: Option<&BTreeMap<String, RequestStatus>>,
) -> Originals {
    let asked: HashSet<&str> = asked.iter().map(String::as_str).collect();
    let results = linked.len();
    let requests = linked
        .iter()
        .map(|link| link.request_id.as_str())
        .collect::<HashSet<_>>()
        .len();
    let mut groups: BTreeMap<Status, Vec<Linked>> = BTreeMap::new();
    for link in linked {
        let status = if !asked.contains(link.request_id.as_str()) {
            Status::OverLimit
        } else if let Some(outcomes) = outcomes {
            outcomes
                .get(&link.request_id)
                .map_or(Status::Missing, |status| Status::from(*status))
        } else {
            Status::Unavailable
        };
        groups.entry(status).or_default().push(link);
    }
    Originals {
        results,
        requests,
        limit: MAX_ASKED,
        groups: groups
            .into_iter()
            .map(|(status, results)| Group {
                standing: status.standing(),
                status,
                count: results.len(),
                next: format!("tend review show {}", results[0].review_id),
                results,
            })
            .collect(),
    }
}

pub(super) fn render(originals: &Originals) -> String {
    let mut out = format!(
        "original requests behind old results ({} results, {} requests):\n",
        originals.results, originals.requests,
    );
    for group in &originals.groups {
        let rows: Vec<String> = group
            .results
            .iter()
            .map(|link| format!("{} (request {})", link.review_id, link.request_id))
            .collect();
        let _ = writeln!(
            out,
            "  {} ({}): {}",
            group.status.label(),
            group.count,
            listed(&rows, " "),
        );
        let _ = writeln!(out, "    next: {}", super::clean(&group.next));
    }
    out.push_str("  status only, not proof of work: each result still awaits your decision\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tend::decision_queue::PendingItem;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-12-29 12:00 UTC);

    fn link(n: usize, request: &str) -> Linked {
        Linked {
            review_id: format!("rv_{n}"),
            request_id: request.into(),
        }
    }

    #[test]
    fn only_old_open_request_results_are_linked_oldest_first() {
        let review = |id: &str, days: i64, target: serde_json::Value| {
            let mut item: tend::review::ReviewItem = serde_json::from_value(json!({
                "id": id, "generation": 1, "summary": "secret", "target": target,
                "requested_at": "2026-12-29T12:00:00Z", "requested_by": {"kind": "agent"},
            }))
            .unwrap();
            item.requested_at = NOW - time::Duration::days(days);
            item
        };
        let request = |id: &str| json!({"kind": "request", "request_id": id});
        let mut decided = review("rv_decided", 30, request("rq_d"));
        decided.disposition = serde_json::from_value(json!({
            "kind": "accepted", "by": {"kind": "user"}, "at": "2026-12-20T00:00:00Z",
        }))
        .unwrap();
        let queue = PendingQueue {
            items: vec![
                review("rv_2", 7, request("rq_b")),
                review("rv_1", 20, request("rq_a")),
                review("rv_young", 6, request("rq_c")),
                review(
                    "rv_session",
                    20,
                    json!({"kind": "session", "session_id": "s"}),
                ),
                decided,
            ]
            .into_iter()
            .map(|item| PendingItem::Review(Box::new(item)))
            .collect(),
            ..PendingQueue::default()
        };
        assert_eq!(linked(&queue, 7, NOW), [link(1, "rq_a"), link(2, "rq_b")]);
    }

    #[test]
    fn every_status_keeps_its_name_and_standing() {
        for status in [
            RequestStatus::Queued,
            RequestStatus::Claimed,
            RequestStatus::Completed,
            RequestStatus::Blocked,
            RequestStatus::Declined,
            RequestStatus::Failed,
            RequestStatus::Expired,
            RequestStatus::Cancelled,
        ] {
            let shown = Status::from(status);
            let expected = if status.is_terminal() {
                Standing::Terminal
            } else {
                Standing::Open
            };
            assert_eq!(shown.standing(), expected);
            assert_eq!(
                serde_json::to_value(shown).unwrap(),
                serde_json::to_value(status).unwrap()
            );
        }
    }

    #[test]
    fn a_request_is_asked_once_and_the_rest_past_the_limit_are_not_checked() {
        let mut links = vec![link(0, "rq_0")];
        links.extend((0..=MAX_ASKED).map(|n| link(n + 1, &format!("rq_{n}"))));
        let asked = to_ask(&links);
        assert_eq!(asked.len(), MAX_ASKED);
        assert_eq!(asked[..2], ["rq_0", "rq_1"]);

        let outcomes = asked
            .iter()
            .map(|id| (id.clone(), RequestStatus::Completed))
            .collect();
        let found = classify(links, &asked, Some(&outcomes));
        assert_eq!((found.results, found.requests), (102, 101));
        assert_eq!(found.groups.len(), 2);
        assert_eq!(found.groups[0].count, 101, "both results of rq_0 count");
        assert_eq!(found.groups[1].status, Status::OverLimit);
        assert_eq!(found.groups[1].standing, Standing::Unknown);
        assert_eq!(found.groups[1].results, [link(101, "rq_100")]);
    }

    #[test]
    fn terminal_open_and_unknown_stay_apart_and_nothing_is_settled() {
        let links = vec![
            link(1, "rq_done"),
            link(2, "rq_held"),
            link(3, "rq_gone"),
            link(4, "rq_wait"),
        ];
        let asked = to_ask(&links);
        let outcomes = BTreeMap::from([
            ("rq_done".to_owned(), RequestStatus::Completed),
            ("rq_held".to_owned(), RequestStatus::Claimed),
            ("rq_wait".to_owned(), RequestStatus::Queued),
        ]);
        let found = classify(links.clone(), &asked, Some(&outcomes));
        let out = render(&found);
        for line in [
            "terminal, completed (1): rv_1 (request rq_done)",
            "still open, queued (1): rv_4 (request rq_wait)",
            "still open, claimed (1): rv_2 (request rq_held)",
            "unknown, tendd returned no status (1): rv_3 (request rq_gone)",
            "next: tend review show rv_1",
            "not proof of work: each result still awaits your decision",
        ] {
            assert!(out.contains(line), "{line}\n{out}");
        }
        let json = serde_json::to_value(&found).unwrap();
        assert_eq!(json["groups"][0]["standing"], "terminal");
        assert_eq!(json["groups"][3]["status"], "missing");
        for text in [json.to_string(), out] {
            for acts in ["accept", "withdraw", "retire", "--apply"] {
                assert!(!text.contains(acts), "{text}");
            }
        }

        let failed = classify(links, &asked, None);
        assert_eq!(failed.groups.len(), 1);
        assert_eq!(failed.groups[0].status, Status::Unavailable);
        assert_eq!(failed.groups[0].count, 4);
    }

    #[test]
    fn rows_are_separated_by_a_space_and_cut_with_a_count() {
        let links: Vec<Linked> = (1..=6).map(|n| link(n, &format!("rq_{n}"))).collect();
        let asked = to_ask(&links);
        let out = render(&classify(links, &asked, None));
        assert!(
            out.contains(
                "(6): rv_1 (request rq_1) rv_2 (request rq_2) rv_3 (request rq_3) \
                 rv_4 (request rq_4) rv_5 (request rq_5) (+1 more in --json)\n"
            ),
            "{out}"
        );
    }
}
