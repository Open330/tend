//! The host's checkout roots and pending project work, without queue prompts.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::work::{WorkRecord, WorkStage};
use crate::work_queue::{QueueSnapshot, QueueTarget};

pub type ProjectEvents = BTreeMap<String, BTreeSet<String>>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectObservation {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roots: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog: Option<ProjectEvents>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<ScheduledEvents>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduledEvents {
    pub workspaces: ProjectEvents,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: ProjectEvents,
}

impl ProjectObservation {
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.backlog.is_none() && self.scheduled.is_none()
    }
}

/// Resolve paths on their owning host. A linked worktree also has a .git file.
pub fn checkout_roots(paths: impl IntoIterator<Item = String>) -> BTreeMap<String, String> {
    paths
        .into_iter()
        .filter(|path| !path.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|path| {
            let absolute = Path::new(&path).canonicalize().ok()?;
            let root = absolute
                .ancestors()
                .find(|parent| parent.join(".git").exists())
                .unwrap_or(&absolute)
                .to_str()?
                .to_owned();
            Some((path, root))
        })
        .collect()
}

pub fn backlog_events(records: &[WorkRecord]) -> ProjectEvents {
    let mut events = ProjectEvents::new();
    for record in records
        .iter()
        .filter(|r| r.metadata.stage == WorkStage::Queued)
    {
        events
            .entry(record.identity.workspace_id.clone())
            .or_default()
            .insert(
                serde_json::json!([record.identity.work_id, record.metadata.updated_at])
                    .to_string(),
            );
    }
    events
}

pub fn scheduled_events(snapshot: &QueueSnapshot) -> Option<ScheduledEvents> {
    if snapshot.broken.is_some() {
        return None;
    }
    let mut events = ScheduledEvents::default();
    for view in &snapshot.items {
        let item = &view.item;
        let (by_project, key) = match &item.target {
            QueueTarget::NewWork { request } => {
                (&mut events.workspaces, request.workspace.as_deref())
            }
            QueueTarget::Work { identity, .. } => {
                (&mut events.workspaces, Some(identity.workspace_id.as_str()))
            }
            QueueTarget::Agent { session_id, .. } => {
                (&mut events.agents, Some(session_id.as_str()))
            }
        };
        if let Some(key) = key.filter(|key| !key.is_empty()) {
            by_project
                .entry(key.to_owned())
                .or_default()
                .insert(serde_json::json!([item.id, item.revision]).to_string());
        }
    }
    Some(events)
}
