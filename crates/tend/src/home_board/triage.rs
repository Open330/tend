//! A batch names the exact cards shown, even when the operator selected a whole group.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub authority: String,
    pub revision: String,
    /// Binds a project snooze to the activity the operator saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_revision: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Waiting(crate::collaboration::outside::Plan),
    SnoozeProject,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub cards: Vec<Target>,
    pub action: Action,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Receipt {
    pub authority: String,
    /// Omitted on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
