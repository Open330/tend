//! Activity that can put a decision back in the operator's hands. Running output is deliberately absent.
use super::{cards, identity, incomplete_decision_host, public_id, revision, str_of};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use time::OffsetDateTime;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Sample {
    hosts: BTreeMap<String, HostSample>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct HostSample {
    turn: BTreeSet<String>,
    fyi: BTreeSet<String>,
    results: BTreeSet<String>,
    backlog: BTreeSet<String>,
    scheduled: BTreeSet<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Snooze {
    project: String,
    baseline: Sample,
    #[serde(with = "time::serde::rfc3339")]
    observed: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) wake: Option<Wake>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Wake {
    pub(super) reason: String,
    #[serde(with = "time::serde::rfc3339")]
    pub(super) at: OffsetDateTime,
}

pub(super) struct Activity {
    projects: HashMap<String, Sample>,
    partial: HashSet<String>,
    observed: OffsetDateTime,
}

impl Snooze {
    pub(super) fn returned(&mut self, wake: Wake) {
        self.wake = Some(wake);
        self.baseline = Sample::default();
    }
}

impl Activity {
    pub(super) fn read(board: &Value) -> Self {
        let mut projects: HashMap<String, Sample> = HashMap::new();
        for lane in ["needs_you", "fyi", "finished"] {
            for card in cards(board, lane) {
                let Some(project) = str_of(card, "project") else {
                    continue;
                };
                let host = str_of(card, "host")
                    .or_else(|| str_of(&card["focus"], "host"))
                    .or_else(|| card["host_aliases"].get(0)?.as_str())
                    .unwrap_or("");
                let sample = projects
                    .entry(project.to_owned())
                    .or_default()
                    .hosts
                    .entry(host.to_owned())
                    .or_default();
                if lane == "finished" {
                    // A new completed turn, not an idle agent's last heartbeat or a disappearing result.
                    if let Some(at) = str_of(card, "last_turn") {
                        sample
                            .results
                            .insert(public_id(&json!([identity(card), at]).to_string()));
                    }
                } else {
                    let event = public_id(
                        &json!([identity(card), revision(card), card["entry"]["updates"]])
                            .to_string(),
                    );
                    if lane == "fyi" {
                        sample.fyi.insert(event);
                    } else {
                        sample.turn.insert(event);
                    }
                }
            }
        }
        for lane in ["backlog", "scheduled"] {
            for item in board[lane].as_array().into_iter().flatten() {
                let Some(project) = str_of(item, "project") else {
                    continue;
                };
                let sample = projects
                    .entry(project.to_owned())
                    .or_default()
                    .hosts
                    .entry(String::new())
                    .or_default();
                if lane == "backlog" {
                    sample.backlog.insert(public_id(
                        &json!([item["workspace"], item["work"]]).to_string(),
                    ));
                } else {
                    sample
                        .scheduled
                        .insert(public_id(&json!([item["id"], item["state"]]).to_string()));
                }
            }
        }
        let partial = board["decision_hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|h| incomplete_decision_host(h))
            .filter_map(|h| str_of(h, "alias").map(str::to_owned))
            .collect();
        Self {
            projects,
            partial,
            observed: super::parse_time(str_of(board, "generated_at"))
                .unwrap_or_else(OffsetDateTime::now_utc),
        }
    }

    pub(super) fn stamps(&self) -> HashMap<&str, String> {
        self.projects
            .iter()
            .map(|(project, sample)| {
                (
                    project.as_str(),
                    public_id(&json!([project, sample]).to_string()),
                )
            })
            .collect()
    }

    pub(super) fn snooze(&self, project: &str) -> Option<Snooze> {
        Some(Snooze {
            project: project.to_owned(),
            baseline: self.projects.get(project)?.clone(),
            observed: self.observed,
            wake: None,
        })
    }

    pub(super) fn wake_reason(&self, mark: &Snooze) -> Option<&'static str> {
        if self.observed < mark.observed {
            return None;
        }
        let empty = Sample::default();
        let current = self.projects.get(&mark.project).unwrap_or(&empty);
        let blank = HostSample::default();
        for host in current.hosts.keys().chain(mark.baseline.hosts.keys()) {
            let before = mark.baseline.hosts.get(host).unwrap_or(&blank);
            let after = current.hosts.get(host).unwrap_or(&blank);
            // Missing rows aren't evidence of activity when coverage is partial.
            let whole = !self.partial.contains(host);
            let changed = |old: &BTreeSet<String>, new: &BTreeSet<String>| {
                !new.is_subset(old) || (whole && new != old)
            };
            if changed(&before.turn, &after.turn) {
                return Some("your_turn");
            }
            if changed(&before.fyi, &after.fyi) {
                return Some("fyi");
            }
            if !after.results.is_subset(&before.results) {
                return Some("result");
            }
            if before.backlog != after.backlog {
                return Some("backlog");
            }
            if before.scheduled != after.scheduled {
                return Some("scheduled");
            }
        }
        None
    }
}
