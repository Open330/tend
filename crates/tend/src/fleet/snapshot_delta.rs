//! Delta snapshots over one relay connection
//! ([`super::FLEET_SNAPSHOT_DELTA_CAPABILITY`]).
//!
//! A controller polls each host's full snapshot every `refresh_secs`, and on
//! a busy host nearly all of it (every agent's last prompt and response, every
//! pane) is the same as the one before. A controller that holds an earlier
//! snapshot of the same connection names it by its token, and the relay
//! answers with only the list items that changed: each list is rebuilt in
//! order from runs of the held one's items and the new items. Items are
//! compared by their JSON, which is what both ends hold: an item kept from
//! the held snapshot is the very one the relay sent before.

use std::collections::{HashMap, VecDeque};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::RemoteSnapshot;

/// How many snapshots each end of one connection keeps to answer from or
/// rebuild on: a reply that arrives after a newer one still finds its basis.
pub const SNAPSHOT_BASES: usize = 4;

/// One item of a list rebuilt from a held snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaItem<T> {
    /// `[start, count]`: that many items of the held list, from `start`.
    Keep([usize; 2]),
    New(T),
}

/// A [`RemoteSnapshot`] as the changes from one the controller holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSnapshotDelta {
    pub revision: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
    pub agents: Vec<DeltaItem<crate::state::Agent>>,
    pub panes: Vec<DeltaItem<crate::tmux::PaneInfo>>,
    pub sessions: Vec<DeltaItem<crate::tmux::SessionInfo>>,
    pub backends: Vec<DeltaItem<super::FleetBackendInfo>>,
    pub pipeline_runs: Vec<DeltaItem<crate::pipeline_run::PipelineRun>>,
    pub owned_tasks: Vec<DeltaItem<crate::work::WorkIdentity>>,
    /// Absent when unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<crate::home_board::ProjectObservation>,
}

impl RemoteSnapshotDelta {
    /// `next` as the changes from `basis`.
    ///
    /// # Errors
    /// When an item cannot be serialized.
    pub fn between(basis: &RemoteSnapshot, next: &RemoteSnapshot) -> serde_json::Result<Self> {
        Ok(Self {
            revision: next.revision,
            observed_at: next.observed_at,
            agents: list_delta(&basis.agents, &next.agents)?,
            panes: list_delta(&basis.panes, &next.panes)?,
            sessions: list_delta(&basis.sessions, &next.sessions)?,
            backends: list_delta(&basis.backends, &next.backends)?,
            pipeline_runs: list_delta(&basis.pipeline_runs, &next.pipeline_runs)?,
            owned_tasks: list_delta(&basis.owned_tasks, &next.owned_tasks)?,
            projects: (serde_json::to_vec(&basis.projects)? != serde_json::to_vec(&next.projects)?)
                .then(|| next.projects.clone()),
        })
    }

    /// The snapshot this delta describes, rebuilt on `basis`.
    ///
    /// # Errors
    /// When a run reaches past the held list: the delta was not made from
    /// `basis`.
    pub fn apply(self, basis: &RemoteSnapshot) -> Result<RemoteSnapshot, String> {
        Ok(RemoteSnapshot {
            revision: self.revision,
            observed_at: self.observed_at,
            agents: apply_list(&basis.agents, self.agents)?,
            panes: apply_list(&basis.panes, self.panes)?,
            sessions: apply_list(&basis.sessions, self.sessions)?,
            backends: apply_list(&basis.backends, self.backends)?,
            pipeline_runs: apply_list(&basis.pipeline_runs, self.pipeline_runs)?,
            owned_tasks: apply_list(&basis.owned_tasks, self.owned_tasks)?,
            projects: self.projects.unwrap_or_else(|| basis.projects.clone()),
        })
    }
}

fn list_delta<T: Serialize + Clone>(
    basis: &[T],
    next: &[T],
) -> serde_json::Result<Vec<DeltaItem<T>>> {
    let mut held: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
    for (index, item) in basis.iter().enumerate() {
        held.entry(serde_json::to_vec(item)?)
            .or_default()
            .push(index);
    }
    let mut out: Vec<DeltaItem<T>> = Vec::new();
    for item in next {
        let Some(indices) = held.get(&serde_json::to_vec(item)?) else {
            out.push(DeltaItem::New(item.clone()));
            continue;
        };
        // Extend the run in progress when the held list continues it.
        if let Some(DeltaItem::Keep([start, count])) = out.last_mut() {
            if indices.contains(&(*start + *count)) {
                *count += 1;
                continue;
            }
        }
        out.push(DeltaItem::Keep([indices[0], 1]));
    }
    Ok(out)
}

fn apply_list<T: Clone>(basis: &[T], delta: Vec<DeltaItem<T>>) -> Result<Vec<T>, String> {
    let mut out = Vec::with_capacity(basis.len());
    for item in delta {
        match item {
            DeltaItem::Keep([start, count]) => {
                let run = start
                    .checked_add(count)
                    .and_then(|end| basis.get(start..end))
                    .ok_or_else(|| "snapshot delta reaches past its basis".to_string())?;
                out.extend_from_slice(run);
            }
            DeltaItem::New(item) => out.push(item),
        }
    }
    Ok(out)
}

/// The latest snapshots of one connection, by token, newest last.
#[derive(Debug, Default)]
pub struct SnapshotBases {
    held: VecDeque<(String, RemoteSnapshot)>,
}

impl SnapshotBases {
    /// Keep `snapshot` under `token`, dropping the oldest past
    /// [`SNAPSHOT_BASES`].
    pub fn insert(&mut self, token: String, snapshot: RemoteSnapshot) {
        self.held.retain(|(held, _)| *held != token);
        if self.held.len() >= SNAPSHOT_BASES {
            self.held.pop_front();
        }
        self.held.push_back((token, snapshot));
    }

    #[must_use]
    pub fn get(&self, token: &str) -> Option<&RemoteSnapshot> {
        self.held
            .iter()
            .find(|(held, _)| held == token)
            .map(|(_, snapshot)| snapshot)
    }

    /// The newest token, which a controller names in its next request.
    #[must_use]
    pub fn latest(&self) -> Option<&str> {
        self.held.back().map(|(token, _)| token.as_str())
    }

    pub fn clear(&mut self) {
        self.held.clear();
    }
}

/// Round-trips `value` through JSON: what the other end of a connection
/// holds after it decoded what was sent.
///
/// # Errors
/// When `value` does not survive the trip.
pub fn as_received<T: Serialize + DeserializeOwned>(value: &T) -> serde_json::Result<T> {
    serde_json::from_slice(&serde_json::to_vec(value)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(agents: &[&str], panes: usize) -> RemoteSnapshot {
        let agents = agents
            .iter()
            .enumerate()
            .map(|(index, response)| {
                let mut agent: crate::state::Agent = serde_json::from_value(serde_json::json!({
                    "kind": "codex",
                    "agent_session_id": format!("s{index}"),
                    "pane": format!("%{index}"),
                    "state": "working",
                    "started_at": "2026-12-14T00:00:00Z",
                    "last_activity_at": "2026-12-14T00:00:00Z",
                    "state_entered_at": "2026-12-14T00:00:00Z",
                }))
                .unwrap();
                agent.last_response = Some((*response).to_string());
                agent
            })
            .collect();
        let panes = (0..panes)
            .map(|index| {
                serde_json::from_value(serde_json::json!({
                    "pane_id": format!("%{index}"),
                    "session": "main",
                    "window_index": "0",
                    "pane_index": index.to_string(),
                    "current_command": "zsh",
                    "current_path": "/tmp",
                    "title": format!("pane {index}"),
                    "tty": "/dev/pts/1",
                    "pane_pid": 1,
                }))
                .unwrap()
            })
            .collect();
        RemoteSnapshot {
            revision: 1,
            observed_at: OffsetDateTime::UNIX_EPOCH,
            agents,
            panes,
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: crate::home_board::ProjectObservation::default(),
        }
    }

    fn json(snapshot: &RemoteSnapshot) -> serde_json::Value {
        serde_json::to_value(snapshot).unwrap()
    }

    #[test]
    fn rebuilds_the_next_snapshot_exactly() {
        let basis = snapshot(&["a", "b", "c", "d"], 3);
        let mut next = snapshot(&["a", "B", "c", "d", "e"], 2);
        next.agents.swap(2, 3);
        next.revision = 9;
        let delta = RemoteSnapshotDelta::between(&basis, &next).unwrap();
        let sent = as_received(&delta).unwrap();
        assert_eq!(json(&sent.apply(&basis).unwrap()), json(&next));
    }

    #[test]
    fn an_unchanged_snapshot_is_one_run_per_list() {
        let big = "x".repeat(10_000);
        let basis = snapshot(&[&big, &big, "c"], 20);
        let mut next = basis.clone();
        next.revision = 2;
        let delta = RemoteSnapshotDelta::between(&basis, &next).unwrap();
        assert!(matches!(delta.agents[..], [DeltaItem::Keep([0, 3])]));
        assert!(matches!(delta.panes[..], [DeltaItem::Keep([0, 20])]));
        assert!(delta.projects.is_none());
        let bytes = serde_json::to_vec(&delta).unwrap().len();
        assert!(bytes < 300, "an unchanged snapshot took {bytes} bytes");
        assert_eq!(json(&delta.apply(&basis).unwrap()), json(&next));
    }

    #[test]
    fn only_changed_items_travel() {
        let big = "x".repeat(10_000);
        let basis = snapshot(&[&big, &big, "c"], 2);
        let next = snapshot(&[&big, &big, "changed"], 2);
        let delta = RemoteSnapshotDelta::between(&basis, &next).unwrap();
        let bytes = serde_json::to_vec(&delta).unwrap().len();
        assert!(bytes < 1_000, "one small change took {bytes} bytes");
        assert_eq!(json(&delta.apply(&basis).unwrap()), json(&next));
    }

    #[test]
    fn a_delta_on_another_basis_is_refused() {
        let basis = snapshot(&["a", "b", "c"], 0);
        let delta = RemoteSnapshotDelta::between(&basis, &basis).unwrap();
        assert!(delta.apply(&snapshot(&["a"], 0)).is_err());
    }

    #[test]
    fn bases_keep_the_newest() {
        let mut bases = SnapshotBases::default();
        for token in 0..=SNAPSHOT_BASES {
            bases.insert(token.to_string(), snapshot(&[], 0));
        }
        assert!(bases.get("0").is_none());
        assert!(bases.get("1").is_some());
        assert_eq!(bases.latest(), Some(SNAPSHOT_BASES.to_string().as_str()));
        bases.clear();
        assert_eq!(bases.latest(), None);
    }
}
