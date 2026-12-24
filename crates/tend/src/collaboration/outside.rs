//! Nonterminal operator status on the question's owning daemon.
use super::{CollaborationError, CollaborationRequest, CollaborationStore};
use serde::{Deserialize, Serialize};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub const CAPABILITY: &str = "decision_outside_v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub recheck_at: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// Scoped card authority from Home, bound to the node and item.
    pub authority: String,
    pub generation: u64,
    /// None brings the question back on demand.
    pub waiting: Option<Plan>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OnHost {
    pub node_id: crate::NodeId,
    pub id: String,
    pub generation: u64,
    pub waiting: Option<Plan>,
}

impl OnHost {
    pub fn verify_node(&self, actual: Option<&str>) -> Result<(), &'static str> {
        if Some(self.node_id.as_str()) == actual {
            Ok(())
        } else {
            Err("waiting status target changed")
        }
    }
}

impl CollaborationRequest {
    pub fn waiting_outside(&self, now: OffsetDateTime) -> bool {
        self.needs_human_response()
            && self
                .waiting_on_you
                .as_ref()
                .is_some_and(|plan| plan.recheck_at > now)
            && self
                .decision
                .as_ref()
                .and_then(|d| d.deadline)
                .is_none_or(|deadline| deadline > now)
    }
}

impl CollaborationStore {
    pub async fn set_waiting_outside(
        &self,
        id: &str,
        generation: u64,
        waiting: Option<Plan>,
    ) -> Result<(), CollaborationError> {
        self.set_waiting_outside_as(id, generation, waiting, false)
            .await
    }

    /// [`Self::set_waiting_outside`]; for a paired `device`, an external
    /// participant's card reads as an unknown id.
    pub async fn set_waiting_outside_as(
        &self,
        id: &str,
        generation: u64,
        mut waiting: Option<Plan>,
        device: bool,
    ) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        let mut row = self
            .requests
            .read()
            .await
            .get(id)
            .filter(|row| !(device && super::involves_external(row)))
            .cloned()
            .ok_or_else(|| CollaborationError::NotFound(id.into()))?;
        if !row.needs_human_response()
            || row.fyi
            || row.interruption.is_some()
            || super::system_asks::system_ask_kind(&row).is_some()
            || self.unanswerable(&row, now).is_some()
        {
            return Err(CollaborationError::InvalidDecision(
                "only an open, answerable question can wait outside Tend".into(),
            ));
        }
        if row.generation() != generation {
            return Err(CollaborationError::Changed {
                request: id.into(),
                generation: row.generation(),
            });
        }
        let message = if let Some(plan) = &mut waiting {
            let limit = now + time::Duration::days(30);
            let deadline = row.decision.as_ref().and_then(|decision| decision.deadline);
            plan.recheck_at = plan.recheck_at.min(limit).min(deadline.unwrap_or(limit));
            if plan.recheck_at <= now {
                return Err(CollaborationError::InvalidDecision(
                    "choose a future re-check date before the question is overdue".into(),
                ));
            }
            if plan.note.as_ref().is_some_and(|s| {
                s.len() > 1024 || s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
            }) {
                return Err(CollaborationError::InvalidDecision(
                    "the optional note must be plain text of at most 1024 bytes".into(),
                ));
            }
            let date = plan
                .recheck_at
                .format(&Rfc3339)
                .map_err(|e| CollaborationError::InvalidDecision(e.to_string()))?;
            format!(
                "Waiting on me (outside Tend). Re-check {date}. {}",
                plan.note.as_deref().unwrap_or("")
            )
            .trim_end()
            .to_owned()
        } else if row.waiting_on_you.is_some() {
            "Back in Your turn.".to_owned()
        } else {
            return Ok(());
        };
        row.append_update(row.to.clone(), message, now);
        row.waiting_on_you = waiting;
        self.commit_request_rows(&[row]).await?;
        self.publish_change();
        Ok(())
    }
}
