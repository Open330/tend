//! Bulk dismissal of the Older questions the operator reviewed.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

pub const CAPABILITY: &str = "decision_older_v2";
pub const MIN_AGE: Duration = Duration::hours(72);
/// Why Older keeps a question: its asker is still live. Only the person
/// declining it (`tend review decline`) closes it then.
pub const ASKER_LIVE: &str = "asker is still live";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    pub id: String,
    pub kind: Kind,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Question,
    Approval,
    Result,
    Fyi,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Question => "Question",
            Self::Approval => "Approval",
            Self::Result => "Result",
            Self::Fyi => "FYI",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    #[serde(flatten)]
    pub item: Fence,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Eligible,
    Removed,
    Kept,
    Unconfirmed,
}

impl Receipt {
    pub(crate) fn unavailable(item: Fence, reason: impl Into<String>, confirm: bool) -> Self {
        let mut receipt = Self::kept(item, reason);
        if confirm {
            receipt.status = Status::Unconfirmed;
        }
        receipt
    }

    pub fn kept(item: Fence, reason: impl Into<String>) -> Self {
        Self {
            item,
            status: Status::Kept,
            title: None,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub host: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<crate::NodeId>,
    pub item: Fence,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Dry preview for a daily Home suggestion. Never confirms.
    Suggest { selection: Vec<Selection> },
    Preview {
        #[serde(default)]
        selection: Option<Vec<Selection>>,
    },
    /// Preview dismissal of exact cards selected from the Stale prompt.
    PreviewStale {
        cards: Vec<crate::home_board::triage::Target>,
    },
    Confirm {
        items: Vec<Target>,
        confirmation: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HostReceipt {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<crate::NodeId>,
    pub items: Vec<Receipt>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Outcome {
    pub hosts: Vec<HostReceipt>,
    pub removed: usize,
    pub kept: usize,
    pub unconfirmed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
}

impl Outcome {
    pub fn new(hosts: Vec<HostReceipt>) -> Self {
        let mut out = Self {
            hosts,
            removed: 0,
            kept: 0,
            unconfirmed: 0,
            confirmation: None,
        };
        for item in out.hosts.iter().flat_map(|host| &host.items) {
            match item.status {
                Status::Removed => out.removed += 1,
                Status::Kept => out.kept += 1,
                Status::Unconfirmed => out.unconfirmed += 1,
                Status::Eligible => {}
            }
        }
        out
    }

    pub fn eligible(&self) -> Vec<Target> {
        self.hosts
            .iter()
            .flat_map(|host| {
                host.items
                    .iter()
                    .filter(|receipt| receipt.status == Status::Eligible)
                    .map(|receipt| Target {
                        host: host.host.clone(),
                        node_id: host.node_id.clone(),
                        item: receipt.item.clone(),
                    })
            })
            .collect()
    }
}

/// Request to the daemon that owns every supplied question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnHost {
    /// Fleet requires an exact owner. A standalone dashboard runs locally.
    pub node_id: Option<crate::NodeId>,
    pub items: Vec<Fence>,
    pub confirm: bool,
    pub actor: String,
    pub surface: String,
}

impl OnHost {
    pub fn verify_fleet_node(&self, actual: Option<&str>) -> Result<(), &'static str> {
        match &self.node_id {
            Some(expected) if Some(expected.as_str()) == actual => Ok(()),
            _ => Err("Bulk Older target is not this Fleet node"),
        }
    }
}

pub(crate) fn is_old(at: OffsetDateTime, now: OffsetDateTime) -> bool {
    now - at >= MIN_AGE
}

pub(super) fn preview_title(value: &str) -> String {
    let text = crate::fleet::sanitize_terminal_text(value);
    super::redact::cut_chars(&text, 240)
        .unwrap_or(&text)
        .to_owned()
}

/// Non-blocking results from standalone sessions. Work and delegated
/// results have their own acceptance/finish workflow, even without options.
pub(crate) fn non_blocking_result(item: &crate::review::ReviewItem) -> bool {
    use crate::review::ReviewTarget;
    matches!(item.target, ReviewTarget::Session { .. })
        && item.bound_by_launch.is_none()
        && item.decision.as_ref().is_none_or(|decision| {
            decision.deadline.is_none()
                && decision
                    .needed
                    .as_deref()
                    .is_none_or(|text| text.trim().is_empty())
                && decision.options.is_empty()
        })
}

const REVIEWED_NOTE: &str = "Marked reviewed in Older.";

/// The title a paired device's Older preview shows for a question whose own
/// text is an external wake prompt or names an external row.
pub(crate) const GENERIC_QUESTION_TITLE: &str = "Question";

pub(crate) async fn on_host(
    collaboration: &super::CollaborationStore,
    registry: &crate::state::Store,
    reviews: &crate::review::ReviewStore,
    action: OnHost,
) -> Result<Vec<Receipt>, String> {
    if !super::fyi::SURFACES.contains(&action.surface.as_str())
        || action.items.len() > crate::decision_queue::MAX_QUEUE_LIMIT
    {
        return Err("invalid Older batch".into());
    }
    let mut seen = std::collections::HashSet::new();
    if !action.items.iter().all(|item| seen.insert(&item.id)) {
        return Err("each question or result may be listed once".into());
    }
    let questions = OnHost {
        items: action
            .items
            .iter()
            .filter(|item| item.kind != Kind::Result)
            .cloned()
            .collect(),
        ..action.clone()
    };
    let mut answers = if questions.items.is_empty() {
        Vec::new()
    } else {
        collaboration
            .decision_older(registry, questions)
            .await
            .map_err(|error| error.to_string())?
    }
    .into_iter();
    // A paired device's preview never shows a stored text that is an external
    // wake prompt or names an external row (a result summary recorded from a
    // wake before an upgrade): classified here, where the rows are.
    let device = action.surface == crate::collaboration_audit::DEVICE_SURFACE;
    let mut receipts = Vec::with_capacity(action.items.len());
    for item in action.items {
        if item.kind == Kind::Result {
            receipts
                .push(review_result(reviews, item, action.confirm, &action.actor, device).await);
        } else if let Some(mut receipt) = answers.next() {
            if let (true, Some(title)) = (device, receipt.title.as_mut()) {
                if super::stale_external_text(title) {
                    title.clear();
                    title.push_str(GENERIC_QUESTION_TITLE);
                }
            }
            receipts.push(receipt);
        }
    }
    // Every title left loses any external row's id, whole or cut short by
    // the title's length limit.
    if device {
        for receipt in &mut receipts {
            for text in receipt.title.iter_mut().chain(receipt.reason.iter_mut()) {
                if let Some(redacted) = super::redact::redact_text(text) {
                    *text = redacted;
                }
            }
        }
    }
    Ok(receipts)
}

async fn review_result(
    reviews: &crate::review::ReviewStore,
    item: Fence,
    confirm: bool,
    actor: &str,
    device: bool,
) -> Receipt {
    use crate::review::{ActorKind, DispositionKind, ReviewActor};
    let mut result = match reviews.get(item.id.clone()).await {
        Ok(result) => result,
        Err(error) => return review_error(item, error, confirm),
    };
    if result.generation != item.generation {
        return Receipt::kept(item, "result changed after it was read");
    }
    // Only the title read: the disposition below is the stored item's.
    if device {
        result.hide_external_summary();
    }
    if !is_old(result.requested_at, OffsetDateTime::now_utc()) || !non_blocking_result(&result) {
        return Receipt::kept(
            item,
            "result still needs its own decision or is no longer Older",
        );
    }
    let note = Some(REVIEWED_NOTE.to_owned());
    let by = ReviewActor {
        kind: ActorKind::User,
        label: Some(actor.into()),
    };
    // Withdraw the request for review with an acknowledgement in history.
    // This uses an existing wire disposition and does not accept the result.
    let status = if confirm {
        match reviews
            .dispose_exact_at_generation(
                result.id,
                DispositionKind::Withdrawn,
                by,
                note,
                item.generation,
            )
            .await
        {
            Ok(_) => Status::Removed,
            Err(error) => return review_error(item, error, confirm),
        }
    } else if result.is_open() {
        Status::Eligible
    } else {
        return Receipt::kept(item, "result is no longer open");
    };
    Receipt {
        item,
        status,
        title: Some(preview_title(&result.summary)),
        reason: None,
    }
}

fn review_error(item: Fence, error: crate::review::ReviewError, confirm: bool) -> Receipt {
    use crate::review::ReviewError;
    match error {
        ReviewError::Unavailable(_) | ReviewError::Storage(_) => {
            Receipt::unavailable(item, error.to_string(), confirm)
        }
        _ => Receipt::kept(item, error.to_string()),
    }
}

#[cfg(test)]
mod cut_tests {
    /// An Older title's 240-character cut never ends inside an external
    /// endpoint's generated id.
    #[test]
    fn an_older_title_never_splits_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
        let title = super::preview_title(&format!("{} {participant} done", "w".repeat(240 - 13)));
        assert!(!title.contains("external_"), "{title}");
        assert!(title.starts_with("www"), "{title}");
    }
}
