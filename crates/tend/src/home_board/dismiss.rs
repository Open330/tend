//! "Dismiss seen": the Older and Unknown rows the person has looked at fold
//! away in one step, and come back on their own when they change.
//!
//! Nothing is answered, closed or withdrawn. A dismissal is an operator
//! mark bound to the row's revision: an Older card's Later revision (its
//! generation, body and decision), or an Unknown agent's activity
//! ([`agent_revision`]). A new update, state change or event changes the
//! revision and the row is back. Each dismissal names its batch, so Undo
//! restores exactly the rows it hid.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Advertised by a daemon that answers [`Request`].
pub const CAPABILITY: &str = "home_dismiss_seen_v1";

/// Most rows one dismissal names.
pub const MAX_TARGETS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// An Older decision card, by its public authority.
    Card,
    /// An Unknown agent on this host, by its session ID.
    Agent,
}

impl Kind {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Card => "Older",
            Self::Agent => "Unknown",
        }
    }
}

/// One row as it was shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub kind: Kind,
    pub id: String,
    pub revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The rows a dismissal would take now, each with its revision.
    Preview,
    /// Dismiss exactly these rows; one that changed since is kept.
    Dismiss { targets: Vec<Target> },
    /// Bring back every row a dismissal hid that is still hidden.
    Undo { batch: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Eligible,
    Dismissed,
    Kept,
    Restored,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    #[serde(flatten)]
    pub target: Target,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// Names this dismissal for Undo; absent when nothing was dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    pub items: Vec<Receipt>,
    pub dismissed: usize,
    pub kept: usize,
    pub restored: usize,
}

impl Outcome {
    #[must_use]
    pub fn new(batch: Option<String>, items: Vec<Receipt>) -> Self {
        let count = |status| items.iter().filter(|item| item.status == status).count();
        Self {
            dismissed: count(Status::Dismissed),
            kept: count(Status::Kept),
            restored: count(Status::Restored),
            batch,
            items,
        }
    }

    /// The rows a preview offers, as targets to dismiss.
    #[must_use]
    pub fn eligible(&self) -> Vec<Target> {
        self.items
            .iter()
            .filter(|item| item.status == Status::Eligible)
            .map(|item| item.target.clone())
            .collect()
    }
}

/// An agent's activity, as a dismissal binds it: any new event, state
/// change or activity gives a new revision, and the row is back.
#[must_use]
pub fn agent_revision(agent: &crate::state::Agent) -> String {
    let material = serde_json::json!([
        agent.session_id,
        agent.state,
        agent.state_entered_at,
        agent.last_activity_at,
        agent.last_event_at,
        agent.working_unverified_since,
    ]);
    format!("{:x}", Sha256::digest(material.to_string()))[..16].to_owned()
}

/// [`agent_revision`] as a paired device may read and bind it. An agent
/// whose row the device's projection changes (an external participant's
/// wake, a field naming an external row: [`crate::home_board::device_row`])
/// shows that device no moment of its activity, so its revision is of what
/// the device's Fleet answer shows of it (its session, state and start),
/// apart from the operator's: moving only that activity leaves it as it
/// is. Any other agent's is the operator's revision, so a device's
/// dismissal of it folds it for the operator too.
#[must_use]
pub fn device_agent_revision(agent: &crate::state::Agent) -> String {
    if !device_hides(agent) {
        return agent_revision(agent);
    }
    let material = serde_json::json!(["device", agent.session_id, agent.state, agent.started_at]);
    format!("{:x}", Sha256::digest(material.to_string()))[..16].to_owned()
}

/// Whether a paired device's projection changes `agent`'s row.
fn device_hides(agent: &crate::state::Agent) -> bool {
    let Ok(row) = serde_json::to_value(agent) else {
        return true;
    };
    let mut shown = row.clone();
    crate::home_board::device_row(&mut shown);
    shown != row
}

/// Whether `agent` is a row Dismiss seen takes: Working by its row, but no
/// longer vouched for (`tend status`'s Unknown).
#[must_use]
pub fn is_unknown(agent: &crate::state::Agent) -> bool {
    agent.working_unverified().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_receipts_keep_their_wire_shape() {
        let request: Request = serde_json::from_value(serde_json::json!({
            "action": "dismiss",
            "targets": [{"kind": "card", "id": "abc", "revision": "r1"}],
        }))
        .unwrap();
        assert!(matches!(request, Request::Dismiss { ref targets } if targets.len() == 1));
        assert!(serde_json::from_value::<Request>(serde_json::json!({"action": "undo"})).is_err());
        let outcome = Outcome::new(
            Some("b1".into()),
            vec![
                Receipt {
                    target: Target {
                        kind: Kind::Agent,
                        id: "s1".into(),
                        revision: "r".into(),
                    },
                    status: Status::Dismissed,
                    title: Some("fix the build".into()),
                    reason: None,
                },
                Receipt {
                    target: Target {
                        kind: Kind::Card,
                        id: "c1".into(),
                        revision: "r".into(),
                    },
                    status: Status::Kept,
                    title: None,
                    reason: Some("changed since shown".into()),
                },
            ],
        );
        assert_eq!(
            (outcome.dismissed, outcome.kept, outcome.restored),
            (1, 1, 0)
        );
        let wire = serde_json::to_value(&outcome).unwrap();
        assert_eq!(wire["items"][0]["kind"], "agent");
        assert_eq!(wire["items"][0]["status"], "dismissed");
        assert_eq!(wire["batch"], "b1");
    }
}
