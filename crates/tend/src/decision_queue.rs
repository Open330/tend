//! Everything pending on the person, in one ordered list, and what they
//! already decided.
//!
//! The queue joins three sources that each already exist: human requests
//! (an agent is blocked on an answer), agents waiting on input in their
//! pane, and open review items (a result waits to be looked at). Order is by
//! how much is blocked, then by age: human requests first, then waiting
//! agents (error, choice, input, asked question), then review items, then
//! the items tendd opened itself (peer recovery, a reply for a gone
//! sender), oldest first within each. Nothing here is inferred: each entry is a claim or a
//! state some other part of tend already records.

pub use crate::collaboration::ExternalCards;
use crate::collaboration::{CollaborationRequest, HumanAction, RequestStatus};
use crate::decision::Decision;
use crate::review::ReviewItem;
use crate::state::Agent;
use crate::AgentState;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Daemons that serve `decision_queue` and `decision_history`.
pub const DECISION_QUEUE_CAPABILITY: &str = "decision_queue_v1";

/// `hello` capability: `decision_history` takes `include_closures` and then
/// also lists the items tendd closed itself ([`DecidedItem::ClosedByTend`]).
/// Without the flag the history is exactly what older readers decode.
pub const DECISION_HISTORY_CLOSURES_CAPABILITY: &str = "decision_history_closures_v1";

/// `hello` capability: `decision_queue` takes `external` and
/// `decision_history` takes `hide_external` ([`ExternalCards`]). A relay
/// advertises the Fleet side of it only over a daemon that says this.
pub const DECISION_EXTERNAL_FILTER_CAPABILITY: &str = "decision_external_filter_v1";
/// `hello` capability: `decision_queue` takes `external: "ordinary"`
/// ([`ExternalCards::Ordinary`]), the operator's page without external
/// participants' cards, left out at the source. A relay advertises the
/// Fleet side of it only over a daemon that says this.
pub const DECISION_ORDINARY_CAPABILITY: &str = "decision_ordinary_v1";
/// `hello` capability: a Seen, Keep or Close all relayed for a paired device
/// (`via_fleet.surface: "ios"`) reads an external participant's card as an
/// unknown id. A relay advertises
/// [`crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY`] only over a daemon
/// that says this.
pub const DEVICE_DECISIONS_CAPABILITY: &str = "device_decisions_v2";
/// A validator for one read of the queue: the SHA-256 of its JSON, so two
/// reads that would send the same bytes share it, whichever process read
/// them. `None` only when the queue cannot be serialized.
#[must_use]
pub fn queue_token(queue: &PendingQueue) -> Option<String> {
    sized_queue_token(queue).map(|(_, token)| token)
}

/// The queue's JSON size alongside its [`queue_token`], from the one
/// serialization. `None` only when the queue cannot be serialized.
pub(crate) fn sized_queue_token(queue: &PendingQueue) -> Option<(usize, String)> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let bytes = serde_json::to_vec(queue).ok()?;
    let digest = Sha256::digest(&bytes);
    let mut token = String::with_capacity(4 + 32);
    token.push_str("dq1:");
    for byte in &digest[..16] {
        let _ = write!(token, "{byte:02x}");
    }
    Some((bytes.len(), token))
}

/// Upper bound on one queue or history read.
pub const MAX_QUEUE_LIMIT: usize = 500;
/// Serialized-size budget for one read, well under the IPC line cap: a
/// legal human request and its answer can each be tens of KiB, so a count
/// alone does not bound the response.
pub const MAX_QUEUE_BYTES: usize = 4 * 1024 * 1024;

/// Keep items in order until `limit` or the byte budget is reached. The
/// first item is always kept so a single large one is still readable.
fn bounded<T: Serialize>(items: impl Iterator<Item = T>, limit: usize) -> (Vec<T>, bool) {
    bounded_by(items, limit, MAX_QUEUE_BYTES, main_len)
}

/// An item's serialized size.
fn encoded_len<T: Serialize>(item: &T) -> usize {
    serde_json::to_vec(item).map_or(0, |encoded| encoded.len())
}

/// Every key this tend adds to a queue or history entry that main's
/// entries never carried: a question's `external` flag and keyed digests
/// (`card_keys`, flattened into an answer in history too), and a review's
/// summary classification (`summary_external`) and keyed digests. The
/// operator's pages are sized without them ([`main_len`]).
const ADDED_ENTRY_KEYS: [&str; 3] = ["external", "card_keys", "summary_external"];

/// Every key this tend adds inside an entry, at any depth: a check
/// outcome's or a test's evidence `external_output` (in a review's
/// verification and its decision's evidence). Left out of the operator's
/// size too ([`main_len`]).
const ADDED_NESTED_KEYS: [&str; 1] = ["external_output"];

fn strip_added_nested(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for key in ADDED_NESTED_KEYS {
                fields.remove(key);
            }
            fields.values_mut().for_each(strip_added_nested);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_added_nested),
        _ => {}
    }
}

/// An entry's size as main measures it for the operator's pages: its
/// serialized size without [`ADDED_ENTRY_KEYS`] and [`ADDED_NESTED_KEYS`],
/// so what this tend adds to an entry never moves the operator's page or
/// `truncated` from main's.
/// (Provider approvals are attached after the bound, as on main.)
fn main_len<T: Serialize>(item: &T) -> usize {
    #[cfg(test)]
    tests::count_work(|work| work.operator_sizes += 1);
    let Ok(mut value) = serde_json::to_value(item) else {
        return 0;
    };
    if let Some(fields) = value.as_object_mut() {
        for key in ADDED_ENTRY_KEYS {
            fields.remove(key);
        }
    }
    strip_added_nested(&mut value);
    encoded_len(&value)
}

/// [`bounded`] with the size of each item as `size` measures it (for a
/// paired device, the item as the device receives it) against `budget`.
fn bounded_by<T>(
    items: impl Iterator<Item = T>,
    limit: usize,
    budget: usize,
    size: impl Fn(&T) -> usize,
) -> (Vec<T>, bool) {
    #[cfg(test)]
    tests::count_work(|work| work.widest_row = work.widest_row.max(std::mem::size_of::<T>()));
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for item in items {
        if kept.len() == limit {
            return (kept, true);
        }
        let size = size(&item);
        if !kept.is_empty() && bytes.saturating_add(size) > budget {
            return (kept, true);
        }
        bytes = bytes.saturating_add(size);
        kept.push(item);
    }
    (kept, false)
}
const MAX_MESSAGE_CHARS: usize = 240;

/// Daemons that decline one open question for the person over the socket
/// (`decision_decline`): `tend review decline`.
pub const DECISION_DECLINE_CAPABILITY: &str = "decision_decline_v1";

/// What `decision_decline` recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclineReceipt {
    pub request_id: String,
    pub status: crate::collaboration::RequestStatus,
}

/// The origin a person's own client (CLI, Tend for Mac) reads the queue
/// as: the operator console, not any pane's agent.
#[must_use]
pub fn operator_origin() -> crate::collaboration::CollaborationOrigin {
    crate::collaboration::CollaborationOrigin {
        pane: String::new(),
        socket: None,
        console: true,
        agent_session_id: None,
        exact_session: false,
    }
}

/// One thing waiting on the person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // a question is the common item; boxing it moves every read
pub enum PendingItem {
    /// An agent asked the person through `tend_request_attention`.
    HumanRequest(HumanRequestEntry),
    /// An agent is blocked in its pane (prompt, choice, error, question).
    AgentWaiting(AgentWaitingEntry),
    /// A result someone asked to have reviewed.
    Review(Box<ReviewItem>),
}

impl PendingItem {
    /// When the wait began.
    #[must_use]
    pub fn since(&self) -> OffsetDateTime {
        match self {
            Self::HumanRequest(entry) => entry.created_at,
            Self::AgentWaiting(entry) => entry.since,
            Self::Review(item) => item.requested_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HumanRequestEntry {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<HumanAction>,
    /// The question, as the agent wrote it.
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    /// The asking agent's session, pane and alias.
    pub from_session_id: String,
    pub from_pane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// [`CollaborationRequest::generation`] when read: a client sends it
    /// back with its answer, which is refused if the asker added to the
    /// question since (`decision_submission_v1`). Absent from older hosts,
    /// whose answers are then not checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// What the asker added to the question since asking, newest last
    /// (the last [`MAX_LISTED_UPDATES`], each cut to
    /// [`MAX_UPDATE_CHARS`]): what an answer at `generation` has read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<QuestionUpdate>,
    /// tendd opened this item itself (peer recovery, a reply for a gone
    /// sender), not an agent. Listed after agents' questions and results.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system: bool,
    /// What a paired device never receives
    /// ([`crate::collaboration::hidden_from_devices`]): an external
    /// participant's message, an outbound approval card, or tendd's own item
    /// about an external participant's row. The one classification every
    /// reader of the serialized queue uses (the dashboard's strip, External
    /// group and device count). Absent (false) from an older host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
    /// Nobody can answer it: its subject has been established gone for a
    /// day (`subject_check_v1`). Listed after every live item, in its own
    /// group; only a person closes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unanswerable: Option<Box<crate::collaboration::subject_check::Unanswerable>>,
    /// Decide or FYI, from the declared flag (`collaboration/fyi.rs`).
    /// Absent from an older tendd, which has no FYI: Decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<crate::collaboration::fyi::Attention>,
    /// When the person saw this FYI. Only in history: Seen answers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<Box<crate::collaboration::fyi::SeenMark>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on_you: Option<Box<crate::collaboration::outside::Plan>>,
    /// The source socket for exact wait-episode matching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_socket: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub source_wait_since: Option<OffsetDateTime>,
    /// This card's keyed digests ([`CardKeys`]), taken from the question as
    /// stored, before a paired device's or a public reader's view changes
    /// any of its text. Absent from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_keys: Option<CardKeys>,
}

/// A queue card's revision and update digests, each an HMAC-SHA256 under
/// this install's own key ([`crate::review::ReviewStore::card_key`]) of the
/// card as stored, taken before any view (a paired device's, a public
/// reader's) rewrites its text. Home's Later, Dismiss seen and snooze marks
/// compare only these when a card carries them, so the operator's board and
/// a device's board, built separately, agree on every card exactly; the key
/// keeps a device from confirming a guess about text it is not shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardKeys {
    pub revision: String,
    /// Over the question's listed updates (absent for a review).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<String>,
    /// The revision Home gave this card before cards carried keys: SHA-256
    /// of [`revision_material`] over the card as stored, so a Later,
    /// Dismiss seen or snooze mark saved then moves to the keyed revision on
    /// any read, a device's included, whatever text that view shows. An
    /// unkeyed digest of the stored text: only the operator may read it.
    /// The dashboard takes it out of every answer to anyone else
    /// ([`LEGACY_REVISION_FIELD`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_revision: Option<String>,
}

impl PendingQueue {
    /// Take out what only the operator may read
    /// ([`CardKeys::legacy_revision`]), for any other reader of the queue.
    pub fn strip_operator_fields(&mut self) {
        for item in &mut self.items {
            let keys = match item {
                PendingItem::HumanRequest(question) => question.card_keys.as_mut(),
                PendingItem::Review(review) => review.card_keys.as_mut(),
                PendingItem::AgentWaiting(_) => None,
            };
            if let Some(keys) = keys {
                keys.legacy_revision = None;
            }
        }
    }
}

/// [`CardKeys::legacy_revision`]'s field name, which the dashboard removes
/// from every answer to a reader other than the operator.
pub const LEGACY_REVISION_FIELD: &str = "legacy_revision";

/// What a card's revision covers, by kind, from its serialized entry: the
/// one definition Home's revisions ([`crate::home_board`]) and
/// [`CardKeys::revision`] both read. `None` for any other kind.
#[must_use]
pub fn revision_material(entry: &serde_json::Value) -> Option<serde_json::Value> {
    match entry["kind"].as_str() {
        Some("human_request") => Some(serde_json::json!([
            entry["generation"],
            entry["body"],
            entry["decision"],
            entry["unanswerable"].is_object(),
            entry["attention"],
        ])),
        Some("review") => Some(serde_json::json!([
            entry["generation"],
            entry["status"],
            entry["decision"],
            entry["summary"]
        ])),
        _ => None,
    }
}

/// The key for card and unit digests while this install's key cannot be
/// read ([`crate::review::ReviewStore::card_key`]): one per process, made
/// the first time it is asked for. Digests under it change on a restart (a
/// mark set under them stops holding, so the card comes back), but every
/// view of a card in this process keys it alike, so a mark set on one
/// board holds on the other exactly as under the install key.
#[must_use]
pub fn process_key() -> [u8; 32] {
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    *KEY.get_or_init(|| {
        let mut key = [0; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key
    })
}

/// HMAC-SHA256 (RFC 2104) of `message` under `key`, lower-case hex.
#[must_use]
pub fn keyed_digest(key: &[u8], message: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 64;
    let mut inner = Sha256::new();
    let mut outer = Sha256::new();
    let mut pad = [0u8; BLOCK];
    if key.len() > BLOCK {
        pad[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        pad[..key.len()].copy_from_slice(key);
    }
    inner.update(pad.map(|byte| byte ^ 0x36));
    outer.update(pad.map(|byte| byte ^ 0x5c));
    inner.update(message);
    outer.update(inner.finalize());
    format!("{:x}", outer.finalize())
}

/// Attach [`CardKeys`] to every question and review on `items` that has
/// none, from each one's serialized form as it stands now.
fn attach_card_keys(items: &mut [PendingItem], key: &[u8; 32]) {
    use sha2::{Digest, Sha256};
    #[cfg(test)]
    tests::count_work(|work| work.keyed += items.len());
    for item in items {
        let Ok(entry) = serde_json::to_value(&*item) else {
            continue;
        };
        let Some(material) = revision_material(&entry) else {
            continue;
        };
        // Bound to the card's kind and id: two cards with the same text
        // never share a revision, so one a device can read never confirms
        // what another it cannot read says. Another host keys its cards
        // under its own key.
        let id = match item {
            PendingItem::HumanRequest(question) => question.request_id.clone(),
            PendingItem::Review(review) => review.id.clone(),
            PendingItem::AgentWaiting(_) => continue,
        };
        let bound = |part: &str, value: &serde_json::Value| {
            serde_json::json!([part, entry["kind"], id, value]).to_string()
        };
        let revision = keyed_digest(key, bound("revision", &material).as_bytes());
        let legacy_revision = Some(format!("{:x}", Sha256::digest(material.to_string())));
        match item {
            PendingItem::HumanRequest(question) if question.card_keys.is_none() => {
                question.card_keys = Some(CardKeys {
                    revision,
                    updates: Some(keyed_digest(
                        key,
                        bound("updates", &entry["updates"]).as_bytes(),
                    )),
                    legacy_revision,
                });
            }
            PendingItem::Review(review) if review.card_keys.is_none() => {
                review.card_keys = Some(CardKeys {
                    revision,
                    updates: None,
                    legacy_revision,
                });
            }
            _ => {}
        }
    }
}

/// The most updates a queue entry lists.
pub const MAX_LISTED_UPDATES: usize = 5;
/// Each listed update is cut to this many characters.
pub const MAX_UPDATE_CHARS: usize = 600;

/// One addition to an open question (`decision_submission_v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionUpdate {
    pub sequence: u64,
    pub body: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// What a paired device or a public reader reads in place of a free-text
/// field that is one of tend's external wake prompts
/// ([`crate::collaboration::hide_external_wake_value`]).
pub const GENERIC_QUESTION_TEXT: &str = crate::collaboration::redact::PLACEHOLDER;

impl HumanRequestEntry {
    /// For a paired device: each update whose whole stored text in `source`
    /// is one of tend's external wake prompts or names an external shape
    /// ([`crate::collaboration::stale_external_text`]: the listed text is
    /// shortened, so a marker or an id past the cut, or cut by it, is only
    /// whole in the source) reads [`GENERIC_QUESTION_TEXT`]. Every other
    /// free-text field is classified whole where it is listed, by
    /// [`crate::collaboration::hide_external_wake_value`] over the response.
    pub fn hide_external_wake_updates(
        &mut self,
        source: Option<&crate::collaboration::CollaborationRequest>,
    ) {
        for update in &mut self.updates {
            let stored = source
                .and_then(|r| r.updates.iter().find(|u| u.sequence == update.sequence))
                .is_some_and(|u| crate::collaboration::stale_external_text(&u.body));
            if stored {
                update.body.clear();
                update.body.push_str(GENERIC_QUESTION_TEXT);
            }
        }
    }
}

impl QuestionUpdate {
    fn listed(update: &crate::collaboration::CollaborationUpdate) -> Self {
        // Never cut inside an external id ([`shape_safe_end`]).
        //
        // [`shape_safe_end`]: crate::collaboration::redact::shape_safe_end
        let body = match crate::collaboration::redact::cut_chars(&update.body, MAX_UPDATE_CHARS) {
            None => update.body.clone(),
            Some(kept) => format!("{}\u{2026}", kept.trim_end()),
        };
        Self {
            sequence: update.sequence,
            body,
            at: update.at,
        }
    }
}

impl HumanRequestEntry {
    #[must_use]
    pub fn from_request(request: &CollaborationRequest) -> Self {
        Self {
            request_id: request.id.clone(),
            action: request.human_action,
            body: request.body.clone(),
            decision: request.decision.clone(),
            from_session_id: request.from.agent_session_id.clone(),
            from_pane: request.from.pane.clone(),
            from_alias: request.from.alias.clone(),
            workspace_id: request.workspace_id.clone(),
            work_id: request.work_id.clone(),
            created_at: request.created_at,
            generation: Some(request.generation()),
            updates: request
                .updates
                .iter()
                .rev()
                .take(MAX_LISTED_UPDATES)
                .rev()
                .map(QuestionUpdate::listed)
                .collect(),
            system: crate::collaboration::system_asks::system_ask_kind(request).is_some(),
            external: crate::collaboration::hidden_from_devices(request),
            unanswerable: None,
            attention: Some(crate::collaboration::fyi::attention_of(request)),
            seen: request.seen.clone().map(Box::new),
            waiting_on_you: request.waiting_on_you.clone().map(Box::new),
            from_socket: request.from.socket.clone(),
            source_wait_since: request.source_wait_since,
            card_keys: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentWaitingEntry {
    pub session_id: String,
    pub agent_kind: crate::AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_socket: Option<String>,
    pub state: AgentState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_approvals: Vec<crate::provider_approval::Card>,
    /// The question the turn ended on, the notification, or the last prompt,
    /// first line, shortened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
}

/// The queue, bounded; `truncated` says a source had more than was read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingQueue {
    /// Authenticated recipients and Work owners, keyed by queue kind and source ID or live Work session.
    /// Consumed by the controller before the queue reaches a dashboard or device.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub turn_people: std::collections::BTreeMap<String, Vec<String>>,
    pub items: Vec<PendingItem>,
    #[serde(default)]
    pub truncated: bool,
    /// Sources that could not be read (for example a review store that
    /// failed to open), so an empty section is never mistaken for none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable: Vec<String>,
    /// How many open questions are unanswerable, exact even when their
    /// entries were cut by the limit (`subject_check_v1`). Not counted in
    /// the person's turn.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unanswerable_count: usize,
}

impl PendingQueue {
    /// A smaller page of this complete queue, when both source reads would
    /// still take exactly the same rows. Only the final item bound then
    /// changes. Never slice assignments or assume the source's tie-breaking
    /// order matches the display order when a source itself would be cut.
    #[must_use]
    pub fn smaller_page(&self, limit: usize) -> Option<Self> {
        let limit = limit.clamp(1, MAX_QUEUE_LIMIT);
        if self.truncated
            || !self.unavailable.is_empty()
            || !self.turn_people.is_empty()
            || self.items.len() <= limit
        {
            return None;
        }
        let mut questions = 0;
        let mut reviews = 0;
        for item in &self.items {
            match item {
                PendingItem::HumanRequest(_) => questions += 1,
                PendingItem::Review(_) => reviews += 1,
                PendingItem::AgentWaiting(_) => (),
            }
        }
        if questions > limit || reviews > limit {
            return None;
        }
        Some(Self {
            items: self.items[..limit].to_vec(),
            truncated: true,
            unanswerable_count: self.unanswerable_count,
            ..Self::default()
        })
    }

    /// Whether this page, read at any limit, is exactly what a read of the
    /// same state at `limit` returns: it holds the whole queue (nothing cut
    /// by a limit or the byte budget, every source read) and no more items
    /// than `limit`. Each source ([`read_pending`]) then had at most `limit`
    /// entries, so a read at `limit` takes all of them in the same order and
    /// cuts nothing; `turn_people` depends only on the items. A page cut
    /// short, or with an unreadable source, answers only its own limit.
    #[must_use]
    pub fn answers_limit(&self, limit: usize) -> bool {
        !self.truncated
            && self.unavailable.is_empty()
            && self.items.len() <= limit.clamp(1, MAX_QUEUE_LIMIT)
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if signature
fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// One past decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecidedItem {
    /// A review item with its disposition and note.
    Review(Box<ReviewItem>),
    /// A human request and the answer it got.
    HumanAnswer(Box<HumanAnswerEntry>),
    /// An item tendd opened itself and closed without an answer, with why.
    /// Only in a history read with `include_closures`: older readers have
    /// no such variant.
    ClosedByTend(Box<ClosedByTendEntry>),
}

impl DecidedItem {
    /// When it was decided.
    #[must_use]
    pub fn decided_at(&self) -> OffsetDateTime {
        match self {
            Self::Review(item) => item
                .disposition
                .as_ref()
                .map_or(item.requested_at, |d| d.at),
            Self::HumanAnswer(entry) => entry.answered_at,
            Self::ClosedByTend(entry) => entry.closed_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosedByTendEntry {
    #[serde(flatten)]
    pub request: HumanRequestEntry,
    pub reason: crate::collaboration::system_asks::SystemAskCloseReason,
    /// The reason in words, as `tend review cleanup` prints it.
    pub reason_text: String,
    pub closed_by: crate::collaboration::system_asks::SystemAskCloser,
    /// For a merged duplicate: the item that covers it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
    /// Closed because the session it is about is gone: how.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_gone: Option<crate::collaboration::subject_check::GoneCause>,
    #[serde(with = "time::serde::rfc3339")]
    pub closed_at: OffsetDateTime,
}

impl ClosedByTendEntry {
    /// The entry for a system ask tendd closed, if `request` is one.
    #[must_use]
    pub fn from_request(request: &CollaborationRequest) -> Option<Self> {
        let closure = request.system_ask.as_ref()?.closed.as_ref()?;
        Some(Self {
            request: HumanRequestEntry::from_request(request),
            reason: closure.reason,
            reason_text: closure.reason_text(),
            closed_by: closure.by,
            into: closure.into.clone(),
            subject_gone: closure.subject_gone,
            closed_at: closure.at,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HumanAnswerEntry {
    #[serde(flatten)]
    pub request: HumanRequestEntry,
    /// `completed` for an answer; `declined`/`failed`/`blocked` when the
    /// operator said so.
    pub status: RequestStatus,
    pub answer: String,
    #[serde(with = "time::serde::rfc3339")]
    pub answered_at: OffsetDateTime,
    /// A person closed it because its subject was gone: why, and from
    /// where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure: Option<crate::collaboration::subject_check::QuestionClosure>,
    /// The owner's paired device recorded this decision, verified by this
    /// host from its Fleet hub's attestation
    /// (`docs/design/paired-device-provenance.md`). Absent for every other
    /// answer, and from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_by: Option<crate::owner_attestation::VerifiedSender>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionHistory {
    /// Newest decision first.
    pub items: Vec<DecidedItem>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable: Vec<String>,
}

/// Does this agent row need the person: a blocking state, or an idle row
/// whose turn ended by asking them something. Same rule as `tend attend`.
#[must_use]
pub fn agent_needs_person(agent: &Agent) -> bool {
    blocking_rank(agent.state).is_some() || agent.awaiting_reply().is_some()
}

fn blocking_rank(state: AgentState) -> Option<u8> {
    match state {
        AgentState::Error => Some(0),
        AgentState::WaitingChoice => Some(1),
        AgentState::WaitingInput => Some(2),
        _ => None,
    }
}

/// Whether an agent needs the person only for external participants: it
/// is idle, waiting for a reply to a question cut from one of tend's
/// external wake prompts (the question or the response it was cut from is
/// one), in no blocking state, with no provider approval that names
/// nothing external. Home's own rule for a unit only external participants
/// need, for one agent (a folded helper that needs ordinary input is its
/// own entry).
pub fn waits_only_for_external(agent: &Agent) -> bool {
    use crate::collaboration::holds_external_wake;
    blocking_rank(agent.state).is_none()
        && agent.awaiting_reply().is_some_and(|asked| {
            holds_external_wake(&asked.question)
                || agent
                    .last_response
                    .as_deref()
                    .is_some_and(holds_external_wake)
        })
        && crate::provider_approval::for_agent(agent)
            .iter()
            .all(crate::provider_approval::names_external)
}

/// The whole line a waiting agent's message is shortened from: for the
/// owner as it always was, the last prompt included; a paired device reads
/// it through [`device_message`].
fn message_line(agent: &Agent) -> Option<&str> {
    message_source(agent)
        .and_then(|text| text.lines().find(|line| !line.trim().is_empty()))
        .map(str::trim)
}

/// The whole text [`message_line`] takes its first line from.
fn message_source(agent: &Agent) -> Option<&str> {
    agent
        .awaiting_reply()
        .map(|reply| reply.question.as_str())
        .or(agent.last_notification.as_deref())
        .or(agent.last_prompt.as_deref())
}

fn shorten_message(line: &str) -> String {
    match line.char_indices().nth(MAX_MESSAGE_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_owned(),
    }
}

/// A waiting agent's message as a paired device reads it, classified on the
/// whole text before its first line is taken or shortened (a stored
/// full-format progress wake carries its marker below the first line):
/// generic when the text is an external wake prompt or names an id of the
/// external shape, otherwise the first line shortened.
#[cfg(test)]
fn device_message(agent: &Agent) -> Option<String> {
    device_message_parts(agent).map(|(message, _)| message)
}

/// [`device_message`], and whether it made the message generic (the
/// redaction itself, never read back from the text: an ordinary provider
/// approval's notification is the same words).
fn device_message_parts(agent: &Agent) -> Option<(String, bool)> {
    let line = message_line(agent)?;
    let whole = message_source(agent).unwrap_or(line);
    // A waiting question is cut from the agent's last response (its context
    // cut at the front): it is classified on that whole response, so a wake,
    // or an external id or identity the cut left only part of, makes it
    // generic.
    let asked_from_wake = agent.awaiting_reply().is_some()
        && agent
            .last_response
            .as_deref()
            .is_some_and(crate::collaboration::stale_external_text);
    Some(
        if asked_from_wake || crate::collaboration::stale_external_text(whole) {
            (GENERIC_WAITING_MESSAGE.to_owned(), true)
        } else {
            (shorten_message(line), false)
        },
    )
}

/// [`agent_entry`] as a paired device reads it ([`device_message`]).
#[cfg(test)]
pub(crate) fn device_agent_entry(agent: &Agent) -> AgentWaitingEntry {
    let mut entry = agent_entry(agent);
    entry.message = device_message(agent);
    entry
}

pub(crate) fn agent_entry(agent: &Agent) -> AgentWaitingEntry {
    let asked = agent.awaiting_reply();
    let message = message_line(agent).map(shorten_message);
    let since = if blocking_rank(agent.state).is_some() {
        agent.state_entered_at
    } else {
        asked.map_or(agent.state_entered_at, |reply| reply.since)
    };
    AgentWaitingEntry {
        session_id: agent.session_id.clone(),
        agent_kind: agent.kind,
        pane: agent.pane.clone(),
        tmux_socket: agent.tmux_socket.clone(),
        state: agent.state,
        provider_approvals: Vec::new(),
        message,
        since,
    }
}

fn human_source<T>(
    result: Result<(Vec<T>, bool), crate::collaboration::CollaborationError>,
    truncated: &mut bool,
    unavailable: &mut Vec<String>,
) -> Vec<T> {
    match result {
        Ok((requests, more)) => {
            *truncated |= more;
            requests
        }
        Err(crate::collaboration::CollaborationError::Disabled) => Vec::new(),
        Err(error) => {
            unavailable.push(format!("human requests: {error}"));
            Vec::new()
        }
    }
}

/// Read the queue from the daemon's stores. Human requests from every room
/// are an operator read: without `operator` they are left out and named
/// as unavailable. A source that cannot be read is named in `unavailable`
/// instead of failing the read.
pub async fn read_pending(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    agents: &[Agent],
    limit: usize,
    operator: bool,
) -> PendingQueue {
    read_pending_for(
        reviews,
        collaboration,
        agents,
        limit,
        operator,
        ExternalCards::Include,
    )
    .await
}

/// [`read_pending`]; with `hide_external`, the queue a paired device gets:
/// external participants' messages and outbound approval cards are left out
/// at the source, so the page, `truncated` and the unanswerable count are
/// what they would be without them.
pub async fn read_pending_for(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    agents: &[Agent],
    limit: usize,
    operator: bool,
    external: ExternalCards,
) -> PendingQueue {
    let read = PendingRead {
        view: PendingView::One(external),
        operator,
        limit,
        budget: MAX_QUEUE_BYTES,
    };
    let views = read_pending_views(reviews, collaboration, agents, read).await;
    views.device.unwrap_or(views.owner)
}

/// One read of the queue without external participants' cards (left out
/// at the source, so they take no page slot and never set `truncated`), as
/// the operator's page and a paired device's ([`QueueViews`]): each ordered
/// and bounded on what its reader receives, so the operator's page is
/// main's and a device's is [`read_pending_for`] with
/// [`ExternalCards::Hide`].
pub async fn read_pending_both(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    agents: &[Agent],
    limit: usize,
) -> QueueViews {
    let read = PendingRead {
        view: PendingView::OwnerAndDevice,
        operator: true,
        limit,
        budget: MAX_QUEUE_BYTES,
    };
    read_pending_views(reviews, collaboration, agents, read).await
}

/// A validated relay batch can ask for both non-external pages. Share
/// source reads, without building the dashboard's counterpart lists.
pub(crate) async fn relay_pages(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    agents: &[Agent],
    limit: usize,
) -> QueueViews {
    read_pending_views(
        reviews,
        collaboration,
        agents,
        PendingRead {
            view: PendingView::RelayPair,
            operator: true,
            limit,
            budget: MAX_QUEUE_BYTES,
        },
    )
    .await
}

/// Which pages one read builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingView {
    /// One page: a paired device's for [`ExternalCards::Hide`] (only
    /// `device` is filled), the operator's otherwise (only `owner`).
    One(ExternalCards),
    /// Without external cards, both pages and each one's counterpart items.
    OwnerAndDevice,
    RelayPair,
}

/// What one read of the queue asks for.
#[derive(Debug, Clone, Copy)]
struct PendingRead {
    view: PendingView,
    /// Whether the reader may read human requests from every room.
    operator: bool,
    /// The most items on a page.
    limit: usize,
    /// The most serialized bytes on a page.
    budget: usize,
}

/// Read the sources once and build the pages `read.view` names
/// ([`QueueViews`]).
#[allow(clippy::too_many_lines)] // three sources, then the device's view
async fn read_pending_views(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    agents: &[Agent],
    read: PendingRead,
) -> QueueViews {
    let PendingRead {
        view,
        operator,
        limit,
        budget,
    } = read;
    let external = match view {
        PendingView::One(external) => external,
        PendingView::OwnerAndDevice | PendingView::RelayPair => ExternalCards::Hide,
    };
    let limit = limit.clamp(1, MAX_QUEUE_LIMIT);
    let mut unavailable = Vec::new();
    let mut truncated = false;
    let human = if operator {
        collaboration
            .open_human_requests_folded_for(limit, external)
            .await
            .map(|page| (vec![page], false))
    } else {
        Err(crate::collaboration::CollaborationError::ScopeDenied)
    };
    let human = human_source(human, &mut truncated, &mut unavailable)
        .pop()
        .unwrap_or_default();
    truncated |= human.more;
    // External cards are only ever questions: `Only` reads no review items
    // and no waiting agents.
    let only = external == ExternalCards::Only;
    let agents = if only { &[] } else { agents };
    // Without this install's key, this process's: a card always carries
    // keys, so its revision never depends on which view's text it reads.
    let card_key = reviews.card_key().await.unwrap_or_else(process_key);
    // A paired device's queue: stored and live text classified by the
    // external shape alone.
    let device = external == ExternalCards::Hide;
    // Without external cards: an agent waiting only for external
    // participants is one too (it takes no page slot and makes no alert),
    // as Home leaves out a unit only they need. The operator's `Ordinary`
    // read leaves out the same, and has no device view.
    let ordinary: Vec<Agent>;
    let agents = if device || external == ExternalCards::Ordinary {
        ordinary = agents
            .iter()
            .filter(|agent| !waits_only_for_external(agent))
            .cloned()
            .collect();
        &ordinary[..]
    } else {
        agents
    };
    let page = if only {
        Ok(crate::review::ReviewPage::default())
    } else {
        reviews
            .list(crate::review::ReviewQuery {
                open_only: true,
                oldest_first: true,
                limit,
                offset: 0,
            })
            .await
    };
    let reviews = match page {
        Ok(page) => {
            truncated |= page.has_more;
            page.items
        }
        Err(error) => {
            unavailable.push(format!("review items: {error}"));
            Vec::new()
        }
    };
    // Each reader's order and bound. The operator's page is main's: its
    // candidates bounded on their own size, then provider approvals and
    // card keys attached to what was kept (neither enters its size). A
    // device's items are finished as it gets them (approvals, keys), then
    // bounded on what the device reads.
    let candidates = |reviews: Vec<ReviewItem>, waits: Vec<(usize, AgentWaitingEntry)>| {
        queue_candidates(&human.requests, waits, reviews, &human.folded)
    };
    let finish = |items: &mut Vec<PendingItem>| {
        if operator {
            attach_provider_approvals(items, agents);
        }
        // Before any view below rewrites a card's text.
        attach_card_keys(items, &card_key);
    };
    let page = |items: Vec<PendingItem>, cut: bool| PendingQueue {
        turn_people: std::collections::BTreeMap::new(),
        truncated: cut || truncated,
        items,
        unavailable: unavailable.clone(),
        unanswerable_count: human.unanswerable_count,
    };
    let owner_page = |reviews: Vec<ReviewItem>| {
        let (mut items, cut) = bounded_by(
            candidates(reviews, ordered_waits(agents, false)).into_iter(),
            limit,
            budget,
            main_len,
        );
        finish(&mut items);
        page(items, cut)
    };
    if !device {
        return QueueViews {
            owner: owner_page(reviews),
            ..QueueViews::default()
        };
    }
    let shown = |item: &PendingItem| device_item(item, agents, &human.requests);
    if view != PendingView::OwnerAndDevice {
        // The relay needs the ordinary page separately, never as a
        // fallback for a missing device page.
        let owner = if view == PendingView::RelayPair {
            owner_page(reviews.clone())
        } else {
            PendingQueue::default()
        };
        let mut items = candidates(reviews, ordered_waits(agents, true));
        finish(&mut items);
        // Only what the device reads is kept: no stored counterpart.
        let (items, cut) = bounded_by(
            items.into_iter().map(|item| shown(&item)),
            limit,
            budget,
            device_len,
        );
        return QueueViews {
            owner,
            device: Some(page(items, cut)),
            ..QueueViews::default()
        };
    }
    // Both pages come from one list in the operator's order, so an item on
    // both is keyed and rewritten once. A device's order differs only among
    // the waits, which are one run of the list.
    let waits = ordered_waits(agents, false);
    let mut wait_places = vec![0; agents.len()];
    for (place, (agent, _)) in waits.iter().enumerate() {
        wait_places[*agent] = place;
    }
    let mut items = candidates(reviews, waits);
    let first_wait = items
        .iter()
        .position(|item| matches!(item, PendingItem::AgentWaiting(_)))
        .unwrap_or(items.len());
    let mut device_order: Vec<usize> = (0..items.len()).collect();
    for (offset, (agent, _)) in ordered_waits(agents, true).iter().enumerate() {
        device_order[first_wait + offset] = first_wait + wait_places[*agent];
    }
    // The operator's page, the list's first items, is sized before approvals
    // and keys are attached.
    let (kept, owner_cut) = bounded_by(items.iter(), limit, budget, |item| main_len(*item));
    let owner_len = kept.len();
    finish(&mut items);
    let (device_page, device_cut) = bounded_by(
        device_order.into_iter().map(|at| (at, shown(&items[at]))),
        limit,
        budget,
        |(_, seen)| device_len(seen),
    );
    let mut reused: Vec<Option<PendingItem>> = vec![None; owner_len];
    for (at, seen) in &device_page {
        if let Some(slot) = reused.get_mut(*at) {
            *slot = Some(seen.clone());
        }
    }
    let owner_shown = reused
        .into_iter()
        .zip(&items)
        .map(|(seen, item)| seen.unwrap_or_else(|| shown(item)))
        .collect();
    let (device_stored, device_items) = device_page
        .into_iter()
        .map(|(at, seen)| (items[at].clone(), seen))
        .unzip();
    items.truncate(owner_len);
    QueueViews {
        owner: page(items, owner_cut),
        owner_shown,
        device: Some(page(device_items, device_cut)),
        device_stored,
    }
}

/// One queue read without external participants' cards, as each reader
/// gets it: `owner`, the operator's page (as stored, ordered and bounded as
/// on main: card keys and provider approvals attached after the bound);
/// for a device's read also `device`,
/// a paired device's page (ordered by the moments it reads, bounded on the
/// entries as it receives them). The two pages can hold different cards at
/// their cut: `owner_shown` is each `owner` item in a device's words, and
/// `device_stored` each `device` item as stored.
#[derive(Debug, Clone, Default)]
pub struct QueueViews {
    pub owner: PendingQueue,
    pub owner_shown: Vec<PendingItem>,
    pub device: Option<PendingQueue>,
    pub device_stored: Vec<PendingItem>,
}

/// Each waiting agent's provider approval cards, as the operator's queue
/// carries them.
fn attach_provider_approvals(items: &mut [PendingItem], agents: &[Agent]) {
    for item in items {
        if let PendingItem::AgentWaiting(entry) = item {
            if let Some(agent) = agents
                .iter()
                .find(|agent| agent.session_id == entry.session_id)
            {
                entry.provider_approvals = crate::provider_approval::for_agent(agent);
            }
        }
    }
}

/// `queue` as a paired device reads it: each source's text a device may not
/// read hidden or made generic, a wait a device reads generic since its
/// agent started (`agents`, the rows the queue was read from), a question's
/// updates by its stored request (`requests`), then every external wake
/// prompt and external row id left anywhere. The one rewrite a device's
/// queue gets, here and on a Fleet host's relay.
pub(crate) fn device_view(
    queue: &mut PendingQueue,
    agents: &[Agent],
    requests: &[crate::collaboration::CollaborationRequest],
) {
    for item in &mut queue.items {
        if let PendingItem::Review(review) = item {
            review.hide_external_summary();
        }
    }
    // Messages classified on their whole lines, before shortening. A wait
    // whose message this rewrite made generic (an external participant's)
    // shows no moment of it: since the agent started. Only a redaction done
    // here moves it; an ordinary provider approval's notification reads the
    // same words and keeps its own moment.
    for item in &mut queue.items {
        if let PendingItem::AgentWaiting(entry) = item {
            let agent = agents.iter().find(|a| a.session_id == entry.session_id);
            let mut redacted = false;
            if let Some(agent) = agent {
                let parts = device_message_parts(agent);
                redacted = parts.as_ref().is_some_and(|(_, generic)| *generic);
                entry.message = parts.map(|(message, _)| message);
            }
            hide_external_entry_text(entry);
            if let Some(agent) = agent.filter(|_| redacted) {
                entry.since = agent.started_at;
            }
        }
    }
    for item in &mut queue.items {
        if let PendingItem::HumanRequest(entry) = item {
            let source = requests.iter().find(|r| r.id == entry.request_id);
            entry.hide_external_wake_updates(source);
        }
    }
    // Every free-text field that is an external wake prompt, whole.
    crate::collaboration::hide_external_wake_typed(queue);
    // Then every text left (a question's body, `decision.needed`, its
    // updates) loses any external row's id, cut short or whole.
    crate::collaboration::redact::redact_typed(queue);
}

/// The size of `item` (a device's copy, [`device_item`]) as a paired
/// device receives it: without what only the server keeps
/// ([`PendingQueue::strip_operator_fields`]: the legacy revision), so
/// what a device never gets never counts.
fn device_len(item: &PendingItem) -> usize {
    let mut queue = PendingQueue {
        items: vec![item.clone()],
        ..PendingQueue::default()
    };
    queue.strip_operator_fields();
    if let Some(PendingItem::HumanRequest(question)) = queue.items.first_mut() {
        question.without_agent_copied();
    }
    queue.items.first().map_or(0, encoded_len)
}

/// What a question's entry copies from the agent that asked, beyond what
/// it asked: the moment of the wait it matched (`source_wait_since`, which
/// a device's projection may have hidden on the wait itself) and its tmux
/// socket (`from_socket`). The server keeps both to fold a wait into its
/// question; a paired device never gets either, in its queue, its history
/// or its Home (the dashboard takes them out of every answer to a reader
/// other than the operator).
pub const AGENT_COPIED_FIELDS: [&str; 2] = ["source_wait_since", "from_socket"];

impl HumanRequestEntry {
    /// This entry without [`AGENT_COPIED_FIELDS`].
    pub fn without_agent_copied(&mut self) {
        self.source_wait_since = None;
        self.from_socket = None;
    }
}

/// One queue item as a paired device receives it ([`device_view`] on it
/// alone: every step of that rewrite reads one item).
fn device_item(
    item: &PendingItem,
    agents: &[Agent],
    requests: &[CollaborationRequest],
) -> PendingItem {
    #[cfg(test)]
    tests::count_work(|work| work.projections += 1);
    let mut queue = PendingQueue {
        items: vec![item.clone()],
        ..PendingQueue::default()
    };
    device_view(&mut queue, agents, requests);
    queue.items.pop().unwrap_or_else(|| item.clone())
}

/// A waiting agent's message, as a paired device reads it, when it is one
/// of tend's external wake prompts or names an external row.
pub const GENERIC_WAITING_MESSAGE: &str = crate::provider_approval::OPEN_AGENT;

/// For a paired device: a waiting agent's message that is an external wake
/// prompt or names an id of the external shape
/// ([`crate::collaboration::stale_external_text`], the text alone, never
/// which rows exist) reads as a generic one, and
/// a provider approval card whose tool or input does is left out (the device
/// never decides it, and an Allow on a hidden input would be blind: such a
/// request is answered in the agent, [`crate::provider_approval::OPEN_AGENT`]).
pub fn hide_external_agent_text(queue: &mut PendingQueue) {
    for item in &mut queue.items {
        if let PendingItem::AgentWaiting(entry) = item {
            hide_external_entry_text(entry);
        }
    }
}

/// [`hide_external_agent_text`] for one waiting agent's entry.
fn hide_external_entry_text(entry: &mut AgentWaitingEntry) {
    if let Some(message) = entry.message.as_mut() {
        if crate::collaboration::stale_external_text(message) {
            message.clear();
            message.push_str(GENERIC_WAITING_MESSAGE);
        }
    }
    entry
        .provider_approvals
        .retain(|card| !crate::provider_approval::names_external(card));
}

/// Whether a paired device's projection of a waiting agent's entry, as
/// stored (any host's), removes or rewrites something
/// ([`hide_external_agent_text`]): its external part.
#[must_use]
pub fn device_hides_waiting(entry: &serde_json::Value) -> bool {
    let Ok(stored) = serde_json::from_value::<AgentWaitingEntry>(entry.clone()) else {
        return false;
    };
    let mut shown = stored.clone();
    hide_external_entry_text(&mut shown);
    shown != stored
}

/// Read the decision history; the same operator rule as [`read_pending`].
pub async fn read_history(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    limit: usize,
    operator: bool,
    include_closures: bool,
) -> DecisionHistory {
    read_history_for(
        reviews,
        collaboration,
        limit,
        operator,
        include_closures,
        false,
    )
    .await
}

/// [`read_history`]; with `hide_external`, without external participants'
/// messages and outbound approval cards, left out at the source.
pub async fn read_history_for(
    reviews: &crate::review::ReviewStore,
    collaboration: &crate::collaboration::CollaborationStore,
    limit: usize,
    operator: bool,
    include_closures: bool,
    hide_external: bool,
) -> DecisionHistory {
    let limit = limit.clamp(1, MAX_QUEUE_LIMIT);
    let mut unavailable = Vec::new();
    let mut truncated = false;
    let answered = if operator {
        collaboration
            .answered_human_requests_for(limit, hide_external)
            .await
    } else {
        Err(crate::collaboration::CollaborationError::ScopeDenied)
    };
    let answered = human_source(answered, &mut truncated, &mut unavailable);
    let closed = if operator && include_closures {
        human_source(
            collaboration
                .closed_system_asks_for(limit, hide_external)
                .await,
            &mut truncated,
            &mut unavailable,
        )
    } else {
        Vec::new()
    };
    let decided = match reviews.decided(limit).await {
        Ok(mut page) => {
            truncated |= page.has_more;
            // A summary stored from an external wake prompt (before an
            // upgrade) or naming an external row never reaches a device.
            if hide_external {
                page.items
                    .iter_mut()
                    .for_each(crate::review::ReviewItem::hide_external_summary);
            }
            page.items
        }
        Err(error) => {
            unavailable.push(format!("review items: {error}"));
            Vec::new()
        }
    };
    let mut history = assemble_history_for(
        decided,
        &answered,
        &closed,
        limit,
        hide_external,
        MAX_QUEUE_BYTES,
    );
    history.truncated |= truncated;
    history.unavailable = unavailable;
    if hide_external {
        device_history_view(&mut history, &answered, &closed);
    }
    history
}

/// `history` as a paired device reads it: each question's updates by its
/// stored request (`answered`, `closed`), then every external wake prompt
/// (the answer, the question and every other free-text field, whole) and
/// every other text naming an external row.
fn device_history_view(
    history: &mut DecisionHistory,
    answered: &[CollaborationRequest],
    closed: &[CollaborationRequest],
) {
    for item in &mut history.items {
        let entry = match item {
            DecidedItem::HumanAnswer(answer) => &mut answer.request,
            DecidedItem::ClosedByTend(by_tend) => &mut by_tend.request,
            DecidedItem::Review(_) => continue,
        };
        let source = answered
            .iter()
            .chain(closed)
            .find(|r| r.id == entry.request_id);
        entry.hide_external_wake_updates(source);
    }
    crate::collaboration::hide_external_wake_typed(history);
    crate::collaboration::redact::redact_typed(history);
}

/// The size of a history `item` as a paired device receives it: its
/// device's projection ([`device_history_view`] on it alone), without
/// what it copied from the asker ([`AGENT_COPIED_FIELDS`]).
fn device_history_len(
    item: &DecidedItem,
    answered: &[CollaborationRequest],
    closed: &[CollaborationRequest],
) -> usize {
    let mut alone = DecisionHistory {
        items: vec![item.clone()],
        ..DecisionHistory::default()
    };
    device_history_view(&mut alone, answered, closed);
    match alone.items.first_mut() {
        Some(DecidedItem::HumanAnswer(answer)) => answer.request.without_agent_copied(),
        Some(DecidedItem::ClosedByTend(closed)) => closed.request.without_agent_copied(),
        _ => {}
    }
    alone.items.first().map_or(0, encoded_len)
}

/// [`assemble_history_with_closures`]; for a paired device (`device`), the
/// page bounded by `budget` on each item as the device receives it
/// ([`device_history_view`] on it alone), so hidden text never decides a
/// device's page or `truncated`.
fn assemble_history_for(
    reviews: Vec<ReviewItem>,
    answered: &[CollaborationRequest],
    closed: &[CollaborationRequest],
    limit: usize,
    device: bool,
    budget: usize,
) -> DecisionHistory {
    let size = |item: &DecidedItem| {
        if !device {
            return main_len(item);
        }
        device_history_len(item, answered, closed)
    };
    let (items, truncated) = bounded_by(
        history_items(reviews, answered, closed).into_iter(),
        limit,
        budget,
        size,
    );
    DecisionHistory {
        items,
        truncated,
        unavailable: Vec::new(),
    }
}

/// An FYI the person has seen: no longer waiting on them, even if the
/// reply Seen sends has not landed yet.
#[must_use]
pub fn is_seen_fyi(request: &CollaborationRequest) -> bool {
    request.seen.is_some() && crate::collaboration::fyi::attention_of(request).is_fyi()
}

/// Join the three sources into one ordered, bounded queue. Inputs need not
/// be sorted; `human` and `reviews` should already be open-only.
#[must_use]
pub fn assemble_queue(
    human: &[CollaborationRequest],
    agents: &[Agent],
    reviews: Vec<ReviewItem>,
    limit: usize,
) -> PendingQueue {
    assemble_queue_folded(
        human,
        agents,
        reviews,
        limit,
        &std::collections::HashMap::new(),
        0,
    )
}

/// [`assemble_queue`] with the unanswerable questions (`folded`, by request
/// id) taken out of their places and listed last, after every live item,
/// and their exact count.
#[must_use]
#[allow(clippy::implicit_hasher)] // built by the store with the default hasher
pub fn assemble_queue_folded(
    human: &[CollaborationRequest],
    agents: &[Agent],
    reviews: Vec<ReviewItem>,
    limit: usize,
    folded: &std::collections::HashMap<String, crate::collaboration::subject_check::Unanswerable>,
    unanswerable_count: usize,
) -> PendingQueue {
    assemble_queue_for(
        human,
        agents,
        reviews,
        limit,
        folded,
        unanswerable_count,
        false,
        MAX_QUEUE_BYTES,
    )
}

/// The moment a paired device reads for a waiting agent: its agent's start
/// when [`device_view`] makes its message generic (an external
/// participant's wait), its own otherwise.
fn device_since(agent: &Agent, entry: &AgentWaitingEntry) -> OffsetDateTime {
    if device_message_parts(agent).is_some_and(|(_, generic)| generic) {
        agent.started_at
    } else {
        entry.since
    }
}

/// [`assemble_queue_folded`]; for a paired device (`device`), the waits
/// ordered by the moment the device reads ([`device_since`]) and the page
/// bounded by `budget` on each item as the device receives it
/// ([`device_item`]), so a hidden moment or hidden text never decides a
/// device's order, page or `truncated`. Each entry keeps its stored form
/// ([`device_view`] rewrites it).
#[allow(clippy::too_many_arguments)]
fn assemble_queue_for(
    human: &[CollaborationRequest],
    agents: &[Agent],
    reviews: Vec<ReviewItem>,
    limit: usize,
    folded: &std::collections::HashMap<String, crate::collaboration::subject_check::Unanswerable>,
    unanswerable_count: usize,
    device: bool,
    budget: usize,
) -> PendingQueue {
    let size = |item: &PendingItem| {
        if device {
            device_len(&device_item(item, agents, human))
        } else {
            main_len(item)
        }
    };
    let (items, truncated) = bounded_by(
        queue_candidates(human, ordered_waits(agents, device), reviews, folded).into_iter(),
        limit,
        budget,
        size,
    );
    PendingQueue {
        turn_people: std::collections::BTreeMap::new(),
        truncated,
        items,
        unavailable: Vec::new(),
        unanswerable_count,
    }
}

/// The agents waiting on the person in their reader's order, each as its
/// place in `agents` and its entry in stored form: for a paired device
/// (`device`) ordered by the moment the device reads ([`device_since`]).
fn ordered_waits(agents: &[Agent], device: bool) -> Vec<(usize, AgentWaitingEntry)> {
    let mut waiting: Vec<(u8, OffsetDateTime, usize, AgentWaitingEntry)> = agents
        .iter()
        .enumerate()
        .filter(|(_, agent)| agent_needs_person(agent))
        .map(|(at, agent)| {
            let entry = agent_entry(agent);
            let since = if device {
                device_since(agent, &entry)
            } else {
                entry.since
            };
            (blocking_rank(agent.state).unwrap_or(3), since, at, entry)
        })
        .collect();
    waiting.sort_by(|(rank_a, since_a, _, a), (rank_b, since_b, _, b)| {
        rank_a
            .cmp(rank_b)
            .then(since_a.cmp(since_b))
            .then(a.session_id.cmp(&b.session_id))
    });
    waiting
        .into_iter()
        .map(|(_, _, at, entry)| (at, entry))
        .collect()
}

/// Every item of the queue in its reader's order, before any bound, with
/// `waits` as [`ordered_waits`] ordered them. Each entry keeps its stored
/// form.
fn queue_candidates(
    human: &[CollaborationRequest],
    waits: Vec<(usize, AgentWaitingEntry)>,
    reviews: Vec<ReviewItem>,
    folded: &std::collections::HashMap<String, crate::collaboration::subject_check::Unanswerable>,
) -> Vec<PendingItem> {
    #[cfg(test)]
    tests::count_work(|work| work.candidate_lists += 1);
    // A seen FYI is done with: it is listed in history, not here.
    let human: Vec<&CollaborationRequest> = human
        .iter()
        .filter(|request| request.needs_human_response() && !is_seen_fyi(request))
        .collect();
    let (gone, mut human): (Vec<_>, Vec<_>) = human
        .into_iter()
        .partition(|request| folded.contains_key(&request.id));
    let mut gone: Vec<HumanRequestEntry> = gone
        .into_iter()
        .map(|request| {
            let mut entry = HumanRequestEntry::from_request(request);
            entry.unanswerable = folded.get(&request.id).cloned().map(Box::new);
            entry
        })
        .collect();
    gone.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then(a.request_id.cmp(&b.request_id))
    });
    human.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    // FYIs after every decision, before the unanswerable: a page cut by
    // `limit` drops FYIs first, never a decision.
    let (fyi, human): (Vec<_>, Vec<_>) = human.into_iter().partition(|request| request.fyi);
    // tendd's own items (recovery, gone-sender replies) go last: an agent's
    // question or a result to review is never buried under them.
    let (system, human): (Vec<_>, Vec<_>) = human
        .into_iter()
        .partition(|request| crate::collaboration::system_asks::system_ask_kind(request).is_some());
    let mut reviews: Vec<ReviewItem> = reviews.into_iter().filter(ReviewItem::is_open).collect();
    reviews.sort_by(|a, b| a.requested_at.cmp(&b.requested_at).then(a.id.cmp(&b.id)));

    human
        .into_iter()
        .map(|request| PendingItem::HumanRequest(HumanRequestEntry::from_request(request)))
        .chain(
            waits
                .into_iter()
                .map(|(_, entry)| PendingItem::AgentWaiting(entry)),
        )
        .chain(
            reviews
                .into_iter()
                .map(|item| PendingItem::Review(Box::new(item))),
        )
        .chain(
            system
                .into_iter()
                .map(|request| PendingItem::HumanRequest(HumanRequestEntry::from_request(request))),
        )
        .chain(
            fyi.into_iter()
                .map(|request| PendingItem::HumanRequest(HumanRequestEntry::from_request(request))),
        )
        .chain(gone.into_iter().map(PendingItem::HumanRequest))
        .collect()
}

/// Join decided review items and answered human requests, newest first.
#[must_use]
pub fn assemble_history(
    reviews: Vec<ReviewItem>,
    answered: &[CollaborationRequest],
    limit: usize,
) -> DecisionHistory {
    assemble_history_with_closures(reviews, answered, &[], limit)
}

/// [`assemble_history`] plus the system asks tendd closed, interleaved by
/// when each was decided or closed.
#[must_use]
pub fn assemble_history_with_closures(
    reviews: Vec<ReviewItem>,
    answered: &[CollaborationRequest],
    closed: &[CollaborationRequest],
    limit: usize,
) -> DecisionHistory {
    let (items, truncated) = bounded(history_items(reviews, answered, closed).into_iter(), limit);
    DecisionHistory {
        items,
        truncated,
        unavailable: Vec::new(),
    }
}

/// Every decided item, newest first, before any bound.
fn history_items(
    reviews: Vec<ReviewItem>,
    answered: &[CollaborationRequest],
    closed: &[CollaborationRequest],
) -> Vec<DecidedItem> {
    let mut items: Vec<DecidedItem> = reviews
        .into_iter()
        .filter(|item| !item.is_open())
        .map(|item| DecidedItem::Review(Box::new(item)))
        .chain(answered.iter().filter_map(|request| {
            let reply = request.reply.as_ref()?;
            Some(DecidedItem::HumanAnswer(Box::new(HumanAnswerEntry {
                request: HumanRequestEntry::from_request(request),
                status: reply.status,
                answer: reply.body.clone(),
                answered_at: reply.at,
                closure: request.closure.clone(),
                verified_by: reply
                    .operator_approval
                    .as_ref()
                    .and_then(|approval| approval.attested.as_deref())
                    .filter(|owner| owner.stamps(&request.id))
                    .map(crate::owner_attestation::VerifiedOwner::sender),
            })))
        }))
        .chain(closed.iter().filter_map(|request| {
            ClosedByTendEntry::from_request(request)
                .map(|entry| DecidedItem::ClosedByTend(Box::new(entry)))
        }))
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.decided_at()));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two cards with the same text never share a keyed revision: each is
    /// bound to its kind and id, so a card a device reads never confirms
    /// what another it cannot read says. Their legacy revisions (the
    /// unkeyed digest of the text) are equal, which is why only the
    /// operator may read those.
    #[test]
    fn cards_with_the_same_text_get_different_keyed_revisions() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let mut items = vec![
            PendingItem::Review(Box::new(review("rv_1", at, None))),
            PendingItem::Review(Box::new(review("rv_2", at, None))),
        ];
        attach_card_keys(&mut items, &[7; 32]);
        let keys = |item: &PendingItem| match item {
            PendingItem::Review(review) => review.card_keys.clone().unwrap(),
            _ => unreachable!(),
        };
        let (first, second) = (keys(&items[0]), keys(&items[1]));
        assert_ne!(first.revision, second.revision);
        assert_eq!(first.legacy_revision, second.legacy_revision);
    }

    /// RFC 4231 test cases 1 and 2 (HMAC-SHA256).
    #[test]
    fn keyed_digest_is_hmac_sha256() {
        assert_eq!(
            keyed_digest(&[0x0b; 20], b"Hi There"),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            keyed_digest(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
    use crate::review::{ActorKind, DispositionKind, ReviewActor, ReviewDisposition, ReviewTarget};
    use time::macros::datetime;

    fn agent(session: &str, state: &str, at: &str) -> Agent {
        serde_json::from_value(serde_json::json!({
            "kind": "codex", "session_id": session, "pane": format!("%{session}"),
            "state": state, "state_entered_at": at, "started_at": at, "updated_at": at, "last_activity_at": at, "last_notification": "Proceed?\nmore",
        }))
        .unwrap()
    }

    /// An ordinary provider approval's notification is the generic words a
    /// device reads for an external wait: on a device it keeps its own
    /// moment (the wait began now, the agent hours ago). A wait whose text
    /// the device rewrite made generic shows its agent's start instead, and
    /// a relay-held entry already reading generic is not rewritten again.
    #[test]
    fn only_a_redacted_wait_shows_its_agents_start_on_a_device() {
        let started = "2026-12-14T00:00:00Z";
        let waited = "2026-12-14T03:00:00Z";
        let waiting = |notification: &str| {
            let mut row = agent("a", "waiting_input", started);
            row.state_entered_at =
                OffsetDateTime::parse(waited, &time::format_description::well_known::Rfc3339)
                    .unwrap();
            row.last_notification = Some(notification.to_owned());
            row
        };
        let shown = |row: &Agent| {
            let mut queue = PendingQueue {
                items: vec![PendingItem::AgentWaiting(agent_entry(row))],
                ..PendingQueue::default()
            };
            device_view(&mut queue, std::slice::from_ref(row), &[]);
            let PendingItem::AgentWaiting(entry) = &queue.items[0] else {
                panic!("{queue:?}");
            };
            (entry.message.clone(), entry.since)
        };
        let parse = |at: &str| {
            OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).unwrap()
        };
        let (waited, started) = (parse(waited), parse(started));
        let approval = shown(&waiting(crate::provider_approval::OPEN_AGENT));
        assert_eq!(approval.0.as_deref(), Some(GENERIC_WAITING_MESSAGE));
        assert_eq!(approval.1, waited);
        let external = shown(&waiting("Can I proceed with xreq_0123456789abcdef?"));
        assert_eq!(external.0.as_deref(), Some(GENERIC_WAITING_MESSAGE));
        assert_eq!(external.1, started);
        let ordinary = shown(&waiting("Proceed?"));
        assert_eq!(ordinary.1, waited);
    }

    /// Two waits of the same rank: one an external participant's wake (a
    /// device reads it since its agent started), one ordinary. Only the
    /// hidden wait's own moment moves, before and after the other's: the
    /// operator's order follows it, a device's order and its one-item page
    /// stay the same.
    #[test]
    fn a_hidden_moment_never_orders_or_pages_a_devices_queue() {
        let parse = |at: &str| {
            OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).unwrap()
        };
        let waiting = |session: &str, waited: &str, notification: &str| {
            let mut row = agent(session, "waiting_input", "2026-12-14T00:00:00Z");
            row.state_entered_at = parse(waited);
            row.last_notification = Some(notification.to_owned());
            row
        };
        let read = |hidden_at: &str, device: bool, limit: usize| {
            let agents = vec![
                waiting(
                    "woken",
                    hidden_at,
                    "Can I proceed with xreq_0123456789abcdef?",
                ),
                waiting("plain", "2026-12-14T01:00:00Z", "Proceed?"),
            ];
            let mut queue = assemble_queue_for(
                &[],
                &agents,
                Vec::new(),
                limit,
                &std::collections::HashMap::new(),
                0,
                device,
                MAX_QUEUE_BYTES,
            );
            if device {
                device_view(&mut queue, &agents, &[]);
            }
            queue
                .items
                .iter()
                .map(|item| match item {
                    PendingItem::AgentWaiting(entry) => entry.session_id.clone(),
                    other => panic!("{other:?}"),
                })
                .collect::<Vec<_>>()
        };
        for limit in [1, 10] {
            assert_eq!(
                read("2026-12-14T00:30:00Z", true, limit),
                read("2026-12-14T02:00:00Z", true, limit),
                "{limit}"
            );
        }
        assert_eq!(read("2026-12-14T02:00:00Z", true, 1), ["woken"]);
        assert_eq!(read("2026-12-14T00:30:00Z", false, 10), ["woken", "plain"]);
        assert_eq!(read("2026-12-14T02:00:00Z", false, 10), ["plain", "woken"]);
    }

    /// [`a_hidden_moment_never_orders_or_pages_a_devices_queue`] through the
    /// read a device's queue takes ([`read_pending_both`]): its one-item
    /// page is the hidden wait (by its agent's start) whatever that wait's
    /// own moment, and the stored copy of that page is the same item.
    #[tokio::test]
    async fn a_devices_read_pages_by_the_moment_it_shows() {
        let parse = |at: &str| {
            OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).unwrap()
        };
        let reviews = crate::review::ReviewStore::in_memory();
        let collaboration = crate::collaboration::CollaborationStore::in_memory(
            crate::collaboration::CollaborationOptions::default(),
        );
        let ids = |queue: &PendingQueue| {
            queue
                .items
                .iter()
                .map(|item| match item {
                    PendingItem::AgentWaiting(entry) => entry.session_id.clone(),
                    other => panic!("{other:?}"),
                })
                .collect::<Vec<_>>()
        };
        for hidden_at in ["2026-12-14T00:30:00Z", "2026-12-14T02:00:00Z"] {
            let mut woken = agent("woken", "waiting_input", "2026-12-14T00:00:00Z");
            woken.state_entered_at = parse(hidden_at);
            woken.last_notification = Some("Can I proceed with xreq_0123456789abcdef?".into());
            let mut plain = agent("plain", "waiting_input", "2026-12-14T00:00:00Z");
            plain.state_entered_at = parse("2026-12-14T01:00:00Z");
            plain.last_notification = Some("Proceed?".into());
            let views = read_pending_both(&reviews, &collaboration, &[woken, plain], 1).await;
            let device = views.device.unwrap();
            assert_eq!(ids(&device), ["woken"], "{hidden_at}");
            let stored = PendingQueue {
                items: views.device_stored,
                ..PendingQueue::default()
            };
            assert_eq!(ids(&stored), ["woken"], "{hidden_at}");
            // The operator's page is main's: the earlier wait by its own
            // moment.
            let first = if hidden_at < "2026-12-14T01:00:00Z" {
                "woken"
            } else {
                "plain"
            };
            assert_eq!(ids(&views.owner), [first], "{hidden_at}");
        }
    }

    /// A device's queue and history pages are bounded on what the device
    /// receives: three questions whose bodies name an external row (a device
    /// reads that word as `[external]`), the row's id short or very long. With
    /// a budget that fits two of them as a device reads them, both reads
    /// give the same two cards and the same `truncated`; the operator's
    /// page, bounded on the stored text, keeps fewer of the long ones.
    #[test]
    fn hidden_text_never_bounds_a_devices_page() {
        let asked = |id: &str, tail: usize| {
            let mut request = human(id, "2026-12-14T00:00:00Z", Some("2026-12-14T01:00:00Z"));
            request.body = format!(
                "Merge after xreq_0123456789abcdef{} lands?",
                "a".repeat(tail)
            );
            if let Some(reply) = request.reply.as_mut() {
                reply.body = format!("after xreq_0123456789abcdef{}", "b".repeat(tail));
            }
            request
        };
        let open = |tail: usize| {
            let requests: Vec<CollaborationRequest> = ["q1", "q2", "q3"]
                .iter()
                .map(|id| {
                    let mut request = asked(id, tail);
                    request.reply = None;
                    request.status = crate::collaboration::RequestStatus::Queued;
                    request
                })
                .collect();
            requests
        };
        let answered = |tail: usize| -> Vec<CollaborationRequest> {
            ["q1", "q2", "q3"]
                .iter()
                .map(|id| asked(id, tail))
                .collect()
        };
        let queue = |tail: usize, device: bool, budget: usize| {
            let requests = open(tail);
            let queue = assemble_queue_for(
                &requests,
                &[],
                Vec::new(),
                10,
                &std::collections::HashMap::new(),
                0,
                device,
                budget,
            );
            (queue.items.len(), queue.truncated)
        };
        let history = |tail: usize, device: bool, budget: usize| {
            let requests = answered(tail);
            let history = assemble_history_for(Vec::new(), &requests, &[], 10, device, budget);
            (history.items.len(), history.truncated)
        };
        // Two items as a device receives them.
        let requests = open(0);
        let shown = encoded_len(&device_item(
            &PendingItem::HumanRequest(HumanRequestEntry::from_request(&requests[0])),
            &[],
            &requests,
        ));
        let queue_budget = shown * 2 + shown / 2;
        assert_eq!(queue(0, true, queue_budget), (2, true));
        assert_eq!(queue(4000, true, queue_budget), (2, true));
        assert_eq!(queue(4000, false, queue_budget), (1, true));
        let decided = answered(0);
        let mut alone = DecisionHistory {
            items: history_items(Vec::new(), &decided[..1], &[]),
            ..DecisionHistory::default()
        };
        device_history_view(&mut alone, &decided, &[]);
        let shown = encoded_len(&alone.items[0]);
        let history_budget = shown * 2 + shown / 2;
        assert_eq!(history(0, true, history_budget), (2, true));
        assert_eq!(history(4000, true, history_budget), (2, true));
        assert_eq!(history(4000, false, history_budget), (1, true));
    }

    /// `count` questions, each from its own agent, with `body`.
    #[cfg(feature = "dashboard")]
    async fn asked(
        count: usize,
        body: &str,
    ) -> std::sync::Arc<crate::collaboration::CollaborationStore> {
        let collaboration = crate::collaboration::CollaborationStore::in_memory(
            crate::collaboration::CollaborationOptions::default(),
        );
        for n in 0..count {
            collaboration
                .create(
                    crate::collaboration::test_support::participant(
                        &format!("%{n}"),
                        &format!("sess-{n}"),
                    ),
                    crate::collaboration::Participant::operator_console(),
                    crate::collaboration::NewRequest {
                        body: body.to_owned(),
                        human_action: Some(crate::collaboration::HumanAction::Choice),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        collaboration
    }

    /// Three questions, each with an update naming an external row whose
    /// id is short or long (a device reads `[external]`): read through the
    /// production path with a budget that fits exactly two as a device
    /// receives them (without the legacy revision only the server keeps),
    /// both reads give a device the same two cards and the same
    /// `truncated`.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn stored_updates_never_bound_a_devices_page() {
        let reviews = crate::review::ReviewStore::in_memory();
        let read = |tail: usize, budget: usize| {
            let reviews = reviews.clone();
            async move {
                let collaboration = asked(3, "Merge?").await;
                let open = collaboration
                    .open_human_requests_folded_for(10, ExternalCards::Hide)
                    .await
                    .unwrap();
                for (n, request) in open.requests.iter().enumerate() {
                    collaboration
                        .update_request(
                            &crate::collaboration::test_support::participant(
                                &format!("%{n}"),
                                &format!("sess-{n}"),
                            ),
                            &request.id,
                            format!("Waiting on xreq_0123456789abcdef{}", "e".repeat(tail)),
                        )
                        .await
                        .unwrap();
                }
                let read = PendingRead {
                    view: PendingView::OwnerAndDevice,
                    operator: true,
                    limit: 10,
                    budget,
                };
                read_pending_views(&reviews, &collaboration, &[], read)
                    .await
                    .device
                    .unwrap()
            }
        };
        let whole = read(0, MAX_QUEUE_BYTES).await;
        assert_eq!(whole.items.len(), 3);
        let shown = device_len(&whole.items[0]);
        // Two as a device receives them, with less room than the legacy
        // revisions only the server keeps would take.
        let budget = shown * 2 + 16;
        let page = |queue: &PendingQueue| (queue.items.len(), queue.truncated);
        assert_eq!(page(&read(0, budget).await), (2, true));
        assert_eq!(page(&read(500, budget).await), (2, true));
    }

    /// The operator's ordinary read (`Ordinary`, what a Fleet relay with
    /// `fleet_decision_ordinary_v1` answers) is the operator's page of
    /// [`read_pending_both`]: external participants' cards left out at the
    /// source (a page of one holds the ordinary question, not the older
    /// external one), in the stored words a device would not read, and no
    /// device view.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn the_ordinary_read_is_the_operators_page_without_external_cards() {
        let collaboration = crate::collaboration::CollaborationStore::in_memory(
            crate::collaboration::CollaborationOptions::default(),
        );
        let ask = |session: &'static str, body: &'static str| {
            let collaboration = std::sync::Arc::clone(&collaboration);
            async move {
                collaboration
                    .create(
                        crate::collaboration::test_support::participant("%1", session),
                        crate::collaboration::Participant::operator_console(),
                        crate::collaboration::NewRequest {
                            body: body.to_owned(),
                            human_action: Some(crate::collaboration::HumanAction::Choice),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
                    .id
            }
        };
        ask("external:p1:e1", "Outside?").await;
        let ordinary = ask("sess-a", "Merge xreq_0123456789abcdef?").await;
        // An agent waiting only for an external participant: the plain read
        // holds it, the ordinary read leaves it out as Home does.
        let mut waiting = agent("w", "idle", "2026-01-01T00:00:00Z");
        waiting.last_notification = None;
        waiting.last_prompt = None;
        waiting.last_response = Some(
            "[tend:dispatch-secret-1] @muse (external participant) posted an update.\nShould I go on?"
                .into(),
        );
        waiting.awaiting_reply = Some(crate::state::AwaitingReply {
            question: "Should I go on?".into(),
            since: waiting.state_entered_at,
        });
        let agents = [waiting];
        let reviews = crate::review::ReviewStore::in_memory();
        let plain = read_pending_for(
            &reviews,
            &collaboration,
            &agents,
            10,
            true,
            ExternalCards::Include,
        )
        .await;
        assert!(
            serde_json::to_string(&plain)
                .unwrap()
                .contains("\"session_id\":\"w\""),
            "{plain:?}"
        );
        let read = read_pending_for(
            &reviews,
            &collaboration,
            &agents,
            1,
            true,
            ExternalCards::Ordinary,
        )
        .await;
        let both = read_pending_both(&reviews, &collaboration, &agents, 1).await;
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            serde_json::to_value(&both.owner).unwrap()
        );
        let text = serde_json::to_string(&read).unwrap();
        assert!(text.contains(&ordinary), "{text}");
        assert!(text.contains("xreq_0123456789abcdef"), "{text}");
        assert!(!text.contains("Outside?"), "{text}");
        assert!(!text.contains("\"session_id\":\"w\""), "{text}");
        assert!(!read.truncated, "{text}");
    }

    /// An update whose 600-character cut falls inside an external
    /// endpoint's generated id (three hex digits in, too few for the
    /// redactor to know): the listing never cuts inside the id, so the
    /// operator's reads up to the word before it, and a device, classifying
    /// the whole stored update, reads it generic. Neither keeps a fragment.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn an_update_cut_inside_an_identity_leaves_no_fragment() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
        let filler = "w".repeat(MAX_UPDATE_CHARS - 13);
        let update = format!("{filler} {participant} done");
        assert_eq!(
            update.chars().take(MAX_UPDATE_CHARS).collect::<String>(),
            format!("{filler} external_3f2")
        );
        let collaboration = asked(1, "Merge?").await;
        let open = collaboration
            .open_human_requests_folded_for(10, ExternalCards::Hide)
            .await
            .unwrap();
        collaboration
            .update_request(
                &crate::collaboration::test_support::participant("%0", "sess-0"),
                &open.requests[0].id,
                update,
            )
            .await
            .unwrap();
        let reviews = crate::review::ReviewStore::in_memory();
        let views = read_pending_both(&reviews, &collaboration, &[], 10).await;
        let updates = |queue: &PendingQueue| match &queue.items[0] {
            PendingItem::HumanRequest(entry) => entry.updates.clone(),
            other => panic!("{other:?}"),
        };
        let owner = updates(&views.owner);
        assert_eq!(owner.len(), 1);
        assert_eq!(owner[0].body, format!("{filler}\u{2026}"));
        let device = views.device.unwrap();
        let shown = updates(&device);
        assert_eq!(shown[0].body, GENERIC_QUESTION_TEXT);
        let text = serde_json::to_string(&device).unwrap();
        assert!(
            !text.contains("external_") && !text.contains("wwww"),
            "{text}"
        );
    }

    /// A provider approval whose tool input names a file called after a
    /// whole generated id with a suffix (`external_<32 hex>-report.txt`) is
    /// left out of a device's wait; `external:true` beside it stays.
    #[test]
    fn an_approval_naming_an_id_with_a_suffix_is_hidden_on_a_device() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
        let engagement = &identity[identity.rfind(':').unwrap() + 1..];
        let waiting = agent("w1", "waiting_input", "2026-12-14T00:00:00Z");
        let approval = |detail: String| crate::provider_approval::Card {
            id: uuid::Uuid::new_v4(),
            session_id: "w1".into(),
            tool: "Bash".into(),
            detail,
        };
        let mut entry = agent_entry(&waiting);
        entry.provider_approvals = vec![
            approval(
                serde_json::json!({"command": format!("cat out/{participant}-report.txt")})
                    .to_string(),
            ),
            approval(
                serde_json::json!({"file_path": format!("/tmp/{engagement}_v2.log")}).to_string(),
            ),
            // Glued to letters before it, and on both sides.
            approval(
                serde_json::json!({"command": format!("cat out/my{participant}.txt")}).to_string(),
            ),
            approval(
                serde_json::json!({"file_path": format!("/tmp/x{engagement}y.log")}).to_string(),
            ),
            approval(serde_json::json!({"command": "deploy --flag external:true"}).to_string()),
        ];
        let mut device = PendingQueue {
            items: vec![PendingItem::AgentWaiting(entry)],
            ..PendingQueue::default()
        };
        device_view(&mut device, std::slice::from_ref(&waiting), &[]);
        let PendingItem::AgentWaiting(wait) = &device.items[0] else {
            panic!("{device:?}");
        };
        assert_eq!(wait.provider_approvals.len(), 1, "{wait:?}");
        let shown = serde_json::to_string(wait).unwrap();
        assert!(shown.contains("external:true"), "{shown}");
        assert!(
            !shown.contains("3f2a9c1e") && !shown.contains("9b8a7c6d"),
            "{shown}"
        );
    }

    #[cfg(feature = "dashboard")]
    fn page_bytes(items: &[PendingItem]) -> usize {
        items.iter().map(encoded_len).sum()
    }

    /// An entry as main serialized it, measured independently of
    /// [`super::main_len`]: without every key this tend added to entries
    /// and without provider approvals (attached after main's bound).
    fn main_shape_len<T: Serialize>(item: &T) -> usize {
        let mut value = serde_json::to_value(item).unwrap();
        if let Some(fields) = value.as_object_mut() {
            for key in [
                "external",
                "card_keys",
                "summary_external",
                "provider_approvals",
            ] {
                fields.remove(key);
            }
        }
        // A check's flag, wherever it sits, as its text: main never had it.
        let text = serde_json::to_string(&value)
            .unwrap()
            .replace(r#","external_output":true"#, "")
            .replace(r#""external_output":true,"#, "")
            .replace(r#","external_output":false"#, "")
            .replace(r#""external_output":false,"#, "");
        assert!(!text.contains("external_output"), "{text}");
        text.len()
    }

    #[cfg(feature = "dashboard")]
    fn main_bytes(items: &[PendingItem]) -> usize {
        items.iter().map(main_shape_len).sum()
    }

    /// Each key this tend adds to an entry is left out of the operator's
    /// size, one at a time: a question's `external` and `card_keys`, a
    /// review's `summary_external` and `card_keys`, in the queue and in
    /// history (an answer carries its question's keys flattened).
    #[test]
    fn the_operators_size_leaves_out_every_added_key() {
        let keys = CardKeys {
            revision: "r".repeat(64),
            updates: None,
            legacy_revision: Some("l".repeat(64)),
        };
        let mut reviewed = review("r1", OffsetDateTime::now_utc(), None);
        reviewed.summary_external = Some(crate::review::SummaryExternal::Ordinary);
        reviewed.card_keys = Some(keys.clone());
        let asked = serde_json::json!({"kind": "human_request", "request_id": "req_1",
            "generation": 0, "from_session_id": "s", "from_pane": "%1", "body": "b",
            "created_at": "2026-12-14T00:00:00Z", "external": true,
            "card_keys": serde_json::to_value(&keys).unwrap()});
        let question: PendingItem = serde_json::from_value(asked).unwrap();
        let PendingItem::HumanRequest(entry) = &question else {
            panic!("{question:?}");
        };
        assert!(entry.external && entry.card_keys.is_some());
        let answer = DecidedItem::HumanAnswer(Box::new(HumanAnswerEntry {
            request: entry.clone(),
            status: crate::collaboration::RequestStatus::Completed,
            answer: "a".into(),
            answered_at: OffsetDateTime::now_utc(),
            closure: None,
            verified_by: None,
        }));
        let review = PendingItem::Review(Box::new(reviewed.clone()));
        let decided = DecidedItem::Review(Box::new(reviewed));
        for (size, shape, delivered) in [
            (
                main_len(&question),
                main_shape_len(&question),
                encoded_len(&question),
            ),
            (
                main_len(&review),
                main_shape_len(&review),
                encoded_len(&review),
            ),
            (
                main_len(&answer),
                main_shape_len(&answer),
                encoded_len(&answer),
            ),
            (
                main_len(&decided),
                main_shape_len(&decided),
                encoded_len(&decided),
            ),
        ] {
            assert_eq!(size, shape);
            assert!(size < delivered);
        }
    }

    /// A question that matched its asker's wait, in a device's queue and in
    /// its history (answered, closed by tend): a device's page is sized
    /// without what it copied from the asker, which it never receives.
    #[test]
    fn a_devices_size_leaves_out_what_was_copied_from_the_asker() {
        let asked = serde_json::json!({"kind": "human_request", "request_id": "req_1",
            "generation": 0, "from_session_id": "s", "from_pane": "%1", "body": "b",
            "created_at": "2026-12-14T00:00:00Z", "from_socket": "/tmp/tmux-501/default",
            "source_wait_since": "2026-12-13T23:59:00Z"});
        let question: PendingItem = serde_json::from_value(asked).unwrap();
        let PendingItem::HumanRequest(entry) = &question else {
            panic!("{question:?}");
        };
        assert!(entry.from_socket.is_some() && entry.source_wait_since.is_some());
        // Built apart from the code under test: the same entry, neither
        // field set.
        let bare = HumanRequestEntry {
            from_socket: None,
            source_wait_since: None,
            ..entry.clone()
        };
        let mut stripped = entry.clone();
        stripped.without_agent_copied();
        assert_eq!(stripped, bare);
        assert_eq!(
            device_len(&question),
            encoded_len(&PendingItem::HumanRequest(bare.clone()))
        );
        assert!(device_len(&question) < encoded_len(&question));
        let answer = |request: HumanRequestEntry| {
            DecidedItem::HumanAnswer(Box::new(HumanAnswerEntry {
                request,
                status: crate::collaboration::RequestStatus::Completed,
                answer: "a".into(),
                answered_at: time::macros::datetime!(2026-12-14 00:01:00 UTC),
                closure: None,
                verified_by: None,
            }))
        };
        let closed = |request: HumanRequestEntry| {
            DecidedItem::ClosedByTend(Box::new(ClosedByTendEntry {
                request,
                reason: crate::collaboration::system_asks::SystemAskCloseReason::Stale,
                reason_text: "r".into(),
                closed_by: crate::collaboration::system_asks::SystemAskCloser::Daemon,
                into: None,
                subject_gone: None,
                closed_at: time::macros::datetime!(2026-12-14 00:01:00 UTC),
            }))
        };
        for (item, without) in [
            (answer(entry.clone()), answer(bare.clone())),
            (closed(entry.clone()), closed(bare.clone())),
        ] {
            assert_eq!(device_history_len(&item, &[], &[]), encoded_len(&without));
            assert!(device_history_len(&item, &[], &[]) < encoded_len(&item));
        }
    }

    /// How many of `sizes` main keeps under `budget` and `limit` (the first
    /// always), and whether it says the page was cut.
    fn main_page(sizes: &[usize], budget: usize, limit: usize) -> (usize, bool) {
        let mut bytes = 0usize;
        for (kept, &size) in sizes.iter().enumerate() {
            if kept == limit || (kept > 0 && bytes + size > budget) {
                return (kept, true);
            }
            bytes += size;
        }
        (sizes.len(), false)
    }

    /// `count` ordinary reviews filed as an agent files them.
    #[cfg(feature = "dashboard")]
    async fn filed_reviews(reviews: &crate::review::ReviewStore, count: usize) {
        use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
        for n in 0..count {
            reviews
                .create(NewReview {
                    target: ReviewTarget::Session {
                        provider: None,
                        session_id: format!("s{n:04}"),
                    },
                    summary: "a result to look at".into(),
                    anchor: None,
                    idempotency_key: None,
                    requested_by: ReviewActor {
                        kind: ActorKind::Agent,
                        label: None,
                    },
                    decision: None,
                })
                .await
                .unwrap();
        }
    }

    /// The operator's whole queue, unbounded.
    #[cfg(feature = "dashboard")]
    async fn whole(
        reviews: &crate::review::ReviewStore,
        collaboration: &crate::collaboration::CollaborationStore,
    ) -> Vec<PendingItem> {
        let read = PendingRead {
            view: PendingView::OwnerAndDevice,
            operator: true,
            limit: 500,
            budget: usize::MAX,
        };
        read_pending_views(reviews, collaboration, &[], read)
            .await
            .owner
            .items
    }

    /// Reviews whose verification and decision evidence carry a check's
    /// `external_output` flag (a check whose output held a wake or passed
    /// its read budget), sized so the page fits the budget as main measures
    /// it but not with the flags: the operator's page holds them all, not
    /// truncated; one more byte per review and it would be.
    #[test]
    fn a_page_of_flagged_checks_is_sized_as_on_main() {
        use crate::work_verify::{CheckOutcome, Verification};
        // One fixed moment for every item: RFC 3339 trims trailing zeros
        // from the fraction, so `now_utc()` (here and in
        // `Verification::new`) would make the probe and the page differ by
        // a few bytes per item, and the exact sizing below would flake.
        let at = time::macros::datetime!(2026-12-14 00:00:00.123456789 UTC);
        let flagged = |filler: usize| {
            let check = CheckOutcome {
                command: "cargo test".into(),
                name: None,
                passed: true,
                exit_code: Some(0),
                timed_out: false,
                tail: "x".repeat(filler),
                external_output: Some(true),
            };
            let mut item = review("r", at, None);
            item.decision = Some(crate::decision::Decision {
                evidence: vec![check.evidence()],
                ..crate::decision::Decision::default()
            });
            let mut verification = Verification::new(vec![check]);
            verification.ran_at = at;
            item.verification = Some(verification);
            PendingItem::Review(Box::new(item))
        };
        let probe = flagged(1);
        let (main_probe, delivered_probe) = (main_shape_len(&probe), encoded_len(&probe));
        // Each flag twice (the check and its evidence).
        assert_eq!(
            delivered_probe - main_probe,
            2 * r#","external_output":true"#.len()
        );
        assert_eq!(main_len(&probe), main_probe);
        // The tail is in both: an item's main size is `base + 2 * filler`.
        let base = main_probe - 2;
        let count = 400;
        let filler = (MAX_QUEUE_BYTES / count - base) / 2;
        let page: Vec<PendingItem> = (0..count).map(|_| flagged(filler)).collect();
        let main_total: usize = page.iter().map(main_shape_len).sum();
        let delivered_total: usize = page.iter().map(encoded_len).sum();
        assert!(main_total <= MAX_QUEUE_BYTES && delivered_total > MAX_QUEUE_BYTES);
        let (kept, cut) = bounded(page.into_iter(), MAX_QUEUE_LIMIT);
        assert_eq!((kept.len(), cut), (count, false));
    }

    /// A check's outcome and a test's evidence as a released build (main)
    /// stored them, with no `external_output`: read back as never
    /// classified, written back byte for byte as main wrote them (the
    /// operator's page gains no bytes and is sized as main sizes it), and
    /// on a paired device their tails withheld.
    #[test]
    fn a_released_builds_checks_read_as_unclassified() {
        use crate::work_verify::{CheckOutcome, Verification};
        let check_json =
            r#"{"command":"cargo test","passed":true,"exit_code":0,"tail":"9 passed"}"#;
        let evidence_json = r#"{"kind":"test","command":"cargo test","passed":true,"tail":"9 passed","verified":true}"#;
        let check: CheckOutcome = serde_json::from_str(check_json).unwrap();
        let evidence: crate::decision::Evidence = serde_json::from_str(evidence_json).unwrap();
        assert_eq!(check.external_output, None);
        assert!(
            matches!(
                evidence,
                crate::decision::Evidence::Test {
                    external_output: None,
                    ..
                }
            ),
            "{evidence:?}"
        );
        assert_eq!(serde_json::to_string(&check).unwrap(), check_json);
        assert_eq!(serde_json::to_string(&evidence).unwrap(), evidence_json);
        let mut item = review("r", OffsetDateTime::now_utc(), None);
        item.decision = Some(crate::decision::Decision {
            evidence: vec![evidence],
            ..crate::decision::Decision::default()
        });
        item.verification = Some(Verification::new(vec![check]));
        let item = PendingItem::Review(Box::new(item));
        assert_eq!(encoded_len(&item), main_shape_len(&item));
        assert_eq!(main_len(&item), main_shape_len(&item));
        let mut device = serde_json::to_value(&item).unwrap();
        crate::collaboration::hide_external_wake_value(&mut device);
        let text = device.to_string();
        assert!(!text.contains("9 passed"), "{text}");
        assert_eq!(
            text.matches(crate::collaboration::redact::PLACEHOLDER)
                .count(),
            2,
            "{text}"
        );
    }

    /// Questions and reviews (each review stored with its summary's
    /// classification and card keys), sized so the whole page fits the
    /// budget as main measures it but not with the keys this tend adds:
    /// the operator's page holds exactly main's cards and `truncated`.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn a_mixed_operators_page_is_sized_as_on_main() {
        use crate::review::ReviewStore;
        let (questions, reviews_n) = (260usize, 200usize);
        // Measured once with a short body, then the bodies grown to fill
        // the budget as main measures the page, to within `questions`
        // bytes.
        let probe_reviews = ReviewStore::in_memory();
        filed_reviews(&probe_reviews, reviews_n).await;
        let probe = asked(questions, "q").await;
        let measured: usize = whole(&probe_reviews, &probe)
            .await
            .iter()
            .map(main_shape_len)
            .sum();
        // A few bytes per question spare: each stored moment's and id's
        // length varies a little between the two stores. Far less than
        // the reviews' classification adds (about 30 bytes each).
        let grow = (MAX_QUEUE_BYTES - measured - questions * 8) / questions;
        let reviews = ReviewStore::in_memory();
        filed_reviews(&reviews, reviews_n).await;
        let collaboration = asked(questions, &"q".repeat(1 + grow)).await;
        let page_items = whole(&reviews, &collaboration).await;
        assert_eq!(page_items.len(), questions + reviews_n);
        let main_sizes: Vec<usize> = page_items.iter().map(main_shape_len).collect();
        let delivered: Vec<usize> = page_items.iter().map(encoded_len).collect();
        let (kept, cut) = main_page(&main_sizes, MAX_QUEUE_BYTES, 500);
        assert_eq!((kept, cut), (page_items.len(), false));
        // So close that the reviews' classification alone would cut it.
        let classification: usize = page_items
            .iter()
            .map(|item| match item {
                PendingItem::Review(review) => {
                    encoded_len(&PendingItem::Review(review.clone()))
                        - encoded_len(&PendingItem::Review(Box::new(ReviewItem {
                            summary_external: None,
                            ..(**review).clone()
                        })))
                }
                _ => 0,
            })
            .sum();
        assert!(
            main_sizes.iter().sum::<usize>() + classification > MAX_QUEUE_BYTES,
            "{classification}"
        );
        // With the added keys counted it would be cut.
        assert!(main_page(&delivered, MAX_QUEUE_BYTES, 500).1);
        let owner = read_pending_both(&reviews, &collaboration, &[], 500)
            .await
            .owner;
        let ids = |items: &[PendingItem]| -> Vec<String> {
            items
                .iter()
                .map(|item| serde_json::to_value(item).unwrap())
                .map(|v| format!("{}{}", v["request_id"], v["id"]))
                .collect()
        };
        assert_eq!(ids(&owner.items), ids(&page_items));
        assert!(!owner.truncated);
        // The public assembly sizes its page the same way.
        let page = collaboration.open_human_requests_folded(500).await.unwrap();
        let listed = reviews
            .list(crate::review::ReviewQuery {
                open_only: true,
                oldest_first: true,
                limit: 500,
                offset: 0,
            })
            .await
            .unwrap()
            .items;
        let assembled = assemble_queue_folded(
            &page.requests,
            &[],
            listed,
            500,
            &page.folded,
            page.unanswerable_count,
        );
        assert_eq!(assembled.items.len(), page_items.len());
        assert!(!assembled.truncated);
        assert!(owner.items.iter().any(|item| matches!(
            item,
            PendingItem::Review(review) if review.summary_external.is_some()
        )));
    }

    /// Decided reviews, each with its summary's classification, sized so
    /// the whole history fits the budget as main measures it but not with
    /// that key counted: the operator's history holds every one, not
    /// `truncated`, as main's would; one more review is cut, as on main.
    #[test]
    fn the_operators_history_is_sized_as_on_main() {
        let now = OffsetDateTime::now_utc();
        let count = 400usize;
        let make = |summary: &str, n: usize| -> Vec<ReviewItem> {
            (0..n)
                .map(|i| {
                    let mut item = review(
                        &format!("r{i:04}"),
                        now - time::Duration::minutes(i64::try_from(i).unwrap()),
                        Some(now - time::Duration::minutes(i64::try_from(i).unwrap())),
                    );
                    item.summary = summary.to_owned();
                    item.summary_external = Some(crate::review::SummaryExternal::Ordinary);
                    item
                })
                .collect()
        };
        // Sized as history carries them: each a decided item.
        let decided = |items: &[ReviewItem]| -> Vec<DecidedItem> {
            items
                .iter()
                .map(|item| DecidedItem::Review(Box::new(item.clone())))
                .collect()
        };
        let measured: usize = decided(&make("s", count)).iter().map(main_shape_len).sum();
        let grow = (MAX_QUEUE_BYTES - measured) / count;
        let summary = "s".repeat(1 + grow);
        let items = make(&summary, count);
        let main_sizes: Vec<usize> = decided(&items).iter().map(main_shape_len).collect();
        let delivered: Vec<usize> = decided(&items).iter().map(encoded_len).collect();
        assert_eq!(main_page(&main_sizes, MAX_QUEUE_BYTES, 500), (count, false));
        assert!(main_page(&delivered, MAX_QUEUE_BYTES, 500).1);
        for history in [
            assemble_history_with_closures(items.clone(), &[], &[], 500),
            assemble_history_for(items.clone(), &[], &[], 500, false, MAX_QUEUE_BYTES),
        ] {
            assert_eq!(history.items.len(), count);
            assert!(!history.truncated);
        }
        let more = make(&summary, count + 1);
        let history = assemble_history_with_closures(more, &[], &[], 500);
        assert_eq!(history.items.len(), count);
        assert!(history.truncated);
    }

    /// Questions whose page fits the budget exactly as main sizes it, and
    /// does not once card keys are counted: the operator's page holds them
    /// all, not `truncated`, as on main; one more question is cut there and
    /// the page `truncated`, as on main.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn the_operators_page_is_sized_as_on_main() {
        let reviews = crate::review::ReviewStore::in_memory();
        let body = "q".repeat(16 * 1024);
        let one = asked(1, &body).await;
        let read = read_pending_both(&reviews, &one, &[], 10).await.owner.items;
        let question = main_bytes(&read);
        assert!(page_bytes(&read) > question, "card keys are delivered");
        let count = MAX_QUEUE_BYTES / question;
        assert!(count * page_bytes(&read) > MAX_QUEUE_BYTES);
        let collaboration = asked(count, &body).await;
        let owner = read_pending_both(&reviews, &collaboration, &[], 500)
            .await
            .owner;
        assert_eq!(owner.items.len(), count);
        assert!(!owner.truncated);
        assert!(main_bytes(&owner.items) <= MAX_QUEUE_BYTES);
        let collaboration = asked(count + 1, &body).await;
        let owner = read_pending_both(&reviews, &collaboration, &[], 500)
            .await
            .owner;
        assert_eq!(owner.items.len(), count);
        assert!(owner.truncated);
    }

    /// 300 questions of 16 KiB whose body is one external row's id (a
    /// device reads it as `[external]`): the device's page holds all 300,
    /// whole; the operator's is bounded on the stored bodies as on main
    /// (the operator's own read, [`read_pending_for`] with
    /// [`ExternalCards::Include`]), cut within the budget and `truncated`.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn each_reader_is_bounded_by_what_it_receives() {
        let body = format!("xreq_{}", "z".repeat(16 * 1024 - 5));
        let collaboration = asked(300, &body).await;
        let reviews = crate::review::ReviewStore::in_memory();
        let views = read_pending_both(&reviews, &collaboration, &[], 300).await;
        let device = views.device.clone().unwrap();
        assert_eq!(device.items.len(), 300);
        assert!(!device.truncated);
        assert!(device.items.iter().map(device_len).sum::<usize>() <= MAX_QUEUE_BYTES);
        assert!(!serde_json::to_string(&device).unwrap().contains("zzzz"));
        assert!(views.owner.truncated);
        assert!(views.owner.items.len() < 300, "{}", views.owner.items.len());
        assert!(views.owner.items.len() > 200, "{}", views.owner.items.len());
        assert!(main_bytes(&views.owner.items) <= MAX_QUEUE_BYTES);
        let plain = read_pending_for(
            &reviews,
            &collaboration,
            &[],
            300,
            true,
            ExternalCards::Include,
        )
        .await;
        assert_eq!(views.owner.truncated, plain.truncated);
        assert_eq!(
            serde_json::to_value(&views.owner.items).unwrap(),
            serde_json::to_value(&plain.items).unwrap()
        );
        assert_eq!(views.owner_shown.len(), views.owner.items.len());
        assert_eq!(views.device_stored.len(), 300);
    }

    /// A page filled by questions to just under the budget, then three
    /// waits, each with a 12 KiB provider approval: a device's page is
    /// bounded on its entries as delivered (approvals and card keys
    /// attached), so it never goes over the budget without saying it was
    /// cut; the operator's is bounded as main bounds it (approvals attached
    /// after), so it keeps every wait.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn a_devices_page_is_bounded_on_its_entries_as_delivered() {
        let reviews = crate::review::ReviewStore::in_memory();
        let body = "q".repeat(16 * 1024);
        let one = asked(1, &body).await;
        // Measured as the operator's page is sized (without card keys).
        let question = main_bytes(&read_pending_both(&reviews, &one, &[], 10).await.owner.items);
        let count = (MAX_QUEUE_BYTES - 2000) / (question + 16);
        let collaboration = asked(count, &body).await;
        let filled = read_pending_both(&reviews, &collaboration, &[], 500).await;
        assert_eq!(filled.owner.items.len(), count);
        assert!(!filled.owner.truncated);
        let room = MAX_QUEUE_BYTES - main_bytes(&filled.owner.items);
        let at = "2026-12-14T00:00:00Z";
        let sessions = ["wait-a", "wait-b", "wait-c"];
        let agents: Vec<Agent> = sessions
            .iter()
            .map(|session| agent(session, "waiting_input", at))
            .collect();
        let _leases: Vec<_> = sessions
            .iter()
            .map(|session| {
                crate::provider_approval::register(
                    crate::event::AgentId {
                        kind: crate::AgentKind::Codex,
                        session_id: (*session).to_owned(),
                        surface: None,
                        pane: Some(format!("%{session}")),
                        tmux_socket: None,
                        cwd: None,
                    },
                    "Bash".into(),
                    "d".repeat(12 * 1024),
                )
                .unwrap()
            })
            .collect();
        // The waits as first measured (without their approvals) fit the
        // room left; as delivered they do not.
        let bare: usize = agents
            .iter()
            .map(|row| encoded_len(&PendingItem::AgentWaiting(agent_entry(row))))
            .sum();
        assert!(bare < room, "{bare} {room}");
        // Their three approvals together do not.
        assert!(room < 3 * 12 * 1024, "{room}");
        let views = read_pending_both(&reviews, &collaboration, &agents, 500).await;
        // A device's page is bounded on what it receives: cut.
        let device = views.device.unwrap();
        let delivered: usize = device.items.iter().map(device_len).sum();
        assert!(delivered <= MAX_QUEUE_BYTES, "{delivered}");
        assert!(device.truncated);
        assert!(device.items.len() < count + 3);
        // The operator's is bounded as main bounds it (approvals attached
        // after): every wait kept, not cut.
        assert_eq!(views.owner.items.len(), count + 3);
        assert!(!views.owner.truncated);
        assert!(main_bytes(&views.owner.items) <= MAX_QUEUE_BYTES);
    }

    /// What building a read's pages did on this thread.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub(super) struct ReadWork {
        /// Orderings of every candidate.
        pub(super) candidate_lists: usize,
        /// Items sized as the operator's page is.
        pub(super) operator_sizes: usize,
        /// Items rewritten for a device.
        pub(super) projections: usize,
        /// Items given card keys.
        pub(super) keyed: usize,
        /// Bytes of the widest row a page was collected in: an item beside
        /// its place is wider than an item.
        pub(super) widest_row: usize,
    }

    thread_local! {
        static READ_WORK: std::cell::Cell<ReadWork> = std::cell::Cell::default();
    }

    pub(super) fn count_work(add: impl FnOnce(&mut ReadWork)) {
        READ_WORK.with(|cell| {
            let mut work = cell.get();
            add(&mut work);
            cell.set(work);
        });
    }

    /// Two ordinary questions (one naming an external row) and an external
    /// participant's, two waits (one naming an external row, its hidden
    /// moment the later), two reviews (one naming an external row).
    #[cfg(feature = "dashboard")]
    async fn mixed_sources() -> (
        crate::review::ReviewStore,
        std::sync::Arc<crate::collaboration::CollaborationStore>,
        Vec<Agent>,
    ) {
        use crate::review::NewReview;
        let collaboration = crate::collaboration::CollaborationStore::in_memory(
            crate::collaboration::CollaborationOptions::default(),
        );
        for (session, body) in [
            ("external:p1:e1", "Outside?"),
            ("sess-a", "Merge xreq_0123456789abcdef?"),
            ("sess-b", "Merge?"),
        ] {
            collaboration
                .create(
                    crate::collaboration::test_support::participant("%1", session),
                    crate::collaboration::Participant::operator_console(),
                    crate::collaboration::NewRequest {
                        body: body.to_owned(),
                        human_action: Some(crate::collaboration::HumanAction::Choice),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        let reviews = crate::review::ReviewStore::in_memory();
        filed_reviews(&reviews, 1).await;
        reviews
            .create(NewReview {
                target: ReviewTarget::Session {
                    provider: None,
                    session_id: "named".into(),
                },
                summary: "after xreq_0123456789abcdef".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: None,
            })
            .await
            .unwrap();
        let mut woken = agent("single-woken", "waiting_input", "2026-12-14T00:00:00Z");
        woken.state_entered_at = datetime!(2026-12-14 02:00 UTC);
        woken.last_notification = Some("Can I proceed with xreq_0123456789abcdef?".into());
        let mut plain = agent("single-plain", "waiting_input", "2026-12-14T00:00:00Z");
        plain.state_entered_at = datetime!(2026-12-14 01:00 UTC);
        (reviews, collaboration, vec![woken, plain])
    }

    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn smaller_pages_match_independent_reads_for_each_view() {
        let (reviews, collaboration, mut agents) = mixed_sources().await;
        // Another test registers provider approvals for the fixture sessions
        // in a process-wide registry while these independent reads run.
        for agent in &mut agents {
            agent.session_id.insert_str(0, "smaller-page-");
            agent.pane = Some(format!("%{}", agent.session_id));
        }
        for view in [
            ExternalCards::Include,
            ExternalCards::Hide,
            ExternalCards::Ordinary,
        ] {
            let read =
                |limit| read_pending_for(&reviews, &collaboration, &agents, limit, true, view);
            let full = read(500).await;
            for limit in 3..full.items.len() {
                let projected = full.smaller_page(limit).unwrap();
                assert_eq!(projected, read(limit).await, "{view:?} {limit}");
            }
        }
    }

    /// A device's page read alone is, byte for byte and by its token, the
    /// one read beside the operator's: at every limit and budget cut, with
    /// provider approvals, and without the operator's scope (questions named
    /// unavailable).
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn a_device_page_read_alone_equals_the_one_read_with_the_operators() {
        let (reviews, collaboration, agents) = mixed_sources().await;
        let _leases: Vec<_> = ["cat xreq_0123456789abcdef", "cargo test"]
            .into_iter()
            .map(|detail| {
                crate::provider_approval::register(
                    crate::event::AgentId {
                        kind: crate::AgentKind::Codex,
                        session_id: "single-plain".into(),
                        surface: None,
                        pane: Some("%single-plain".into()),
                        tmux_socket: None,
                        cwd: None,
                    },
                    "Bash".into(),
                    detail.into(),
                )
                .unwrap()
            })
            .collect();
        let open = collaboration
            .open_human_requests_folded_for(10, ExternalCards::Hide)
            .await
            .unwrap();
        for operator in [true, false] {
            for limit in [1, 3, 10] {
                for budget in [1, 1500, MAX_QUEUE_BYTES] {
                    let read = |view: PendingView| {
                        let read = PendingRead {
                            view,
                            operator,
                            limit,
                            budget,
                        };
                        read_pending_views(&reviews, &collaboration, &agents, read)
                    };
                    let case = format!("{operator} {limit} {budget}");
                    let alone = read(PendingView::One(ExternalCards::Hide)).await;
                    assert!(alone.owner.items.is_empty(), "{case}");
                    assert!(alone.owner_shown.is_empty(), "{case}");
                    assert!(alone.device_stored.is_empty(), "{case}");
                    let single = alone.device.unwrap();
                    let views = read(PendingView::OwnerAndDevice).await;
                    let both = views.device.unwrap();
                    // Each stored item stays beside the one the device reads.
                    let stored_as_shown: Vec<PendingItem> = views
                        .device_stored
                        .iter()
                        .map(|item| device_item(item, &agents, &open.requests))
                        .collect();
                    assert_eq!(
                        serde_json::to_string(&stored_as_shown).unwrap(),
                        serde_json::to_string(&both.items).unwrap(),
                        "{case}"
                    );
                    assert_eq!(
                        serde_json::to_string(&single).unwrap(),
                        serde_json::to_string(&both).unwrap(),
                        "{case}"
                    );
                    assert_eq!(queue_token(&single), queue_token(&both), "{case}");
                    assert_eq!(single.unavailable.is_empty(), operator, "{case}");
                    if budget == 1 {
                        assert_eq!((single.items.len(), single.truncated), (1, true), "{case}");
                    }
                }
            }
        }
        // The public reads, whole.
        let single = read_pending_for(
            &reviews,
            &collaboration,
            &agents,
            10,
            true,
            ExternalCards::Hide,
        )
        .await;
        let both = read_pending_both(&reviews, &collaboration, &agents, 10).await;
        let text = serde_json::to_string(&single).unwrap();
        assert_eq!(text, serde_json::to_string(&both.device.unwrap()).unwrap());
        assert_eq!((single.items.len(), single.truncated), (6, false), "{text}");
        assert!(text.contains("cargo test"), "{text}");
        assert!(!text.contains("xreq_"), "{text}");
        assert!(!text.contains("Outside?"), "{text}");
        assert!(serde_json::to_string(&both.owner)
            .unwrap()
            .contains("xreq_0123456789abcdef"));
    }

    /// Reading both pages at once changes neither: the operator's is the one
    /// read alone ([`ExternalCards::Ordinary`]), a device's the one read
    /// alone, and each counterpart is its own item's. At every limit and at
    /// budgets that cut the pages at different cards, with a hidden wait the
    /// two order differently, two waits of one session at one moment, and an
    /// approval the operator's page is not sized with.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn both_pages_read_together_equal_each_read_alone() {
        let (reviews, collaboration, mut agents) = mixed_sources().await;
        // Sessions no other test registers an approval for.
        for agent in &mut agents {
            agent.session_id = agent.session_id.replace("single", "together");
        }
        let mut twin = agents[1].clone();
        twin.pane = Some("%twin".into());
        twin.last_notification = Some("Can I use xreq_0123456789abcdef?".into());
        agents.push(twin);
        let _lease = crate::provider_approval::register(
            crate::event::AgentId {
                kind: crate::AgentKind::Codex,
                session_id: "together-plain".into(),
                surface: None,
                pane: Some("%single-plain".into()),
                tmux_socket: None,
                cwd: None,
            },
            "Bash".into(),
            "d".repeat(1024),
        )
        .unwrap();
        let open = collaboration
            .open_human_requests_folded_for(10, ExternalCards::Hide)
            .await
            .unwrap();
        let text = |queue: &PendingQueue| serde_json::to_string(queue).unwrap();
        let shown = |items: &[PendingItem]| -> Vec<PendingItem> {
            items
                .iter()
                .map(|item| device_item(item, &agents, &open.requests))
                .collect()
        };
        let (mut pages_differed, mut approval_shown) = (false, false);
        for limit in 1..=8 {
            for budget in (1..8000).step_by(400).chain([MAX_QUEUE_BYTES]) {
                let read = |view: PendingView| {
                    let read = PendingRead {
                        view,
                        operator: true,
                        limit,
                        budget,
                    };
                    read_pending_views(&reviews, &collaboration, &agents, read)
                };
                let case = format!("{limit} {budget}");
                let both = read(PendingView::OwnerAndDevice).await;
                let owner = read(PendingView::One(ExternalCards::Ordinary)).await.owner;
                let device = read(PendingView::One(ExternalCards::Hide)).await.device;
                let (device, both_device) = (device.unwrap(), both.device.unwrap());
                assert_eq!(text(&both.owner), text(&owner), "{case}");
                assert_eq!(text(&both_device), text(&device), "{case}");
                assert_eq!(both.owner_shown, shown(&both.owner.items), "{case}");
                assert_eq!(both_device.items, shown(&both.device_stored), "{case}");
                pages_differed |= both.owner_shown != both_device.items;
                approval_shown |= text(&both.owner).contains(&"d".repeat(1024));
            }
        }
        assert!(pages_differed && approval_shown);
    }

    /// A page of three holds a different wait for each reader: only that one
    /// item (and the first past a device's page) is rewritten beyond the
    /// device's own, and nothing is keyed twice.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn pages_cut_at_different_cards_share_the_rest() {
        let (reviews, collaboration, agents) = mixed_sources().await;
        READ_WORK.take();
        let views = read_pending_both(&reviews, &collaboration, &agents, 3).await;
        let work = READ_WORK.take();
        let wait = |items: &[PendingItem]| match &items[2] {
            PendingItem::AgentWaiting(entry) => entry.session_id.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(wait(&views.owner.items), "single-plain");
        assert_eq!(wait(&views.owner_shown), "single-plain");
        assert_eq!(wait(&views.device.unwrap().items), "single-woken");
        assert_eq!(wait(&views.device_stored), "single-woken");
        assert_eq!((work.candidate_lists, work.keyed), (1, 6));
        // Three for the device, the one past its page, the operator's wait.
        assert_eq!(work.projections, 5);
    }

    /// Each read does its own pages' work once. Both pages together order
    /// the candidates, key and redact each item once (it was twice, once per
    /// page), and collect a device's items beside their places, never beside
    /// a stored copy. A device's page alone never sizes for the operator and
    /// collects bare items. An operator's read redacts nothing.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    async fn a_single_view_read_builds_only_that_view() {
        let (reviews, collaboration, agents) = mixed_sources().await;
        let item = std::mem::size_of::<PendingItem>();
        READ_WORK.take();
        let both = read_pending_both(&reviews, &collaboration, &agents, 10).await;
        let both_work = READ_WORK.take();
        assert_eq!(both.owner.items.len(), 6);
        assert_eq!(both.owner_shown.len(), 6);
        assert_eq!(both.device_stored.len(), 6);
        assert_eq!(
            both_work,
            ReadWork {
                candidate_lists: 1,
                operator_sizes: 6,
                projections: 6,
                keyed: 6,
                widest_row: std::mem::size_of::<(usize, PendingItem)>(),
            }
        );
        for (external, expected) in [
            (
                ExternalCards::Hide,
                ReadWork {
                    candidate_lists: 1,
                    operator_sizes: 0,
                    projections: 6,
                    keyed: 6,
                    widest_row: item,
                },
            ),
            (
                ExternalCards::Ordinary,
                ReadWork {
                    candidate_lists: 1,
                    operator_sizes: 6,
                    projections: 0,
                    keyed: 6,
                    widest_row: item,
                },
            ),
        ] {
            let read =
                read_pending_for(&reviews, &collaboration, &agents, 10, true, external).await;
            assert_eq!(read.items.len(), 6, "{external:?}");
            assert_eq!(READ_WORK.take(), expected, "{external:?}");
        }
    }

    fn review(id: &str, at: OffsetDateTime, decided: Option<OffsetDateTime>) -> ReviewItem {
        ReviewItem {
            id: id.into(),
            target: ReviewTarget::Session {
                provider: None,
                session_id: "s".into(),
            },
            generation: 1,
            verification: None,
            patch_incomplete: None,
            summary: "check".into(),
            summary_external: None,
            card_keys: None,
            anchor: None,
            idempotency_key: None,
            requested_at: at,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
            disposition: decided.map(|at| ReviewDisposition {
                accepted_patch: None,
                kind: DispositionKind::Accepted,
                by: ReviewActor {
                    kind: ActorKind::User,
                    label: None,
                },
                at,
                note: Some("fine".into()),
                submission: None,
            }),
            work_close: None,
            bound_by_launch: None,
        }
    }

    fn human(id: &str, at: &str, answered: Option<&str>) -> CollaborationRequest {
        let mut value = serde_json::json!({
            "id": id, "kind": "question", "body": "Merge?", "expects_reply": true,
            "work_mode": "read_only", "status": if answered.is_some() { "completed" } else { "queued" },
            "created_at": at, "human_action": "choice",
            "from": {"agent_kind":"codex","agent_session_id":"a","pane":"%1",
                     "room":{"host":"tmux","window_id":"@1"},"state":"idle","launch_purpose":"worker"},
            "to": {"agent_kind":"codex","agent_session_id":"console","pane":"console","console":true,
                   "room":{"host":"tmux","window_id":"@1"},"state":"idle","launch_purpose":"worker"},
        });
        if let Some(answered) = answered {
            value["reply"] =
                serde_json::json!({"status":"completed","body":"merge it","at":answered});
        }
        serde_json::from_value(value).unwrap()
    }

    /// A recovery item as tendd opens it.
    fn recovery(id: &str, at: &str) -> CollaborationRequest {
        let mut request = human(id, at, None);
        request.from.agent_kind = crate::AgentKind::Task;
        request.from.agent_session_id = "tend:peer-recovery".into();
        request.from.pane = "tend-recovery".into();
        request.parent_request_id = Some("rq_parent".into());
        request
    }

    #[test]
    fn tends_own_items_come_after_agents_questions_and_results() {
        let agents = [agent("1", "error", "2026-11-12T11:00:00Z")];
        let humans = [
            recovery("rq_recovery", "2026-10-01T00:00:00Z"),
            human("rq_agent", "2026-11-12T11:30:00Z", None),
        ];
        let reviews = vec![review("rv_a", datetime!(2026-11-12 12:00 UTC), None)];
        let queue = assemble_queue(&humans, &agents, reviews, 50);
        let order: Vec<(String, bool)> = queue
            .items
            .iter()
            .map(|item| match item {
                PendingItem::HumanRequest(h) => (h.request_id.clone(), h.system),
                PendingItem::AgentWaiting(a) => (a.session_id.clone(), false),
                PendingItem::Review(r) => (r.id.clone(), false),
            })
            .collect();
        assert_eq!(
            order,
            [
                ("rq_agent".into(), false),
                ("1".into(), false),
                ("rv_a".into(), false),
                ("rq_recovery".into(), true),
            ]
        );
        // A page cut short drops tend's items first.
        let short = assemble_queue(&humans, &agents, Vec::new(), 2);
        assert!(short.truncated);
        assert!(short
            .items
            .iter()
            .all(|item| !matches!(item, PendingItem::HumanRequest(h) if h.system)));
    }

    #[test]
    fn queue_orders_blocked_humans_then_agents_then_reviews() {
        let agents = [
            agent("2", "waiting_input", "2026-11-12T10:00:00Z"),
            agent("1", "error", "2026-11-12T11:00:00Z"),
            agent("3", "working", "2026-11-12T09:00:00Z"),
        ];
        let humans = [
            human("rq_new", "2026-11-12T11:30:00Z", None),
            human("rq_old", "2026-11-12T08:00:00Z", None),
            human(
                "rq_done",
                "2026-11-12T07:00:00Z",
                Some("2026-11-12T07:05:00Z"),
            ),
        ];
        let reviews = vec![
            review("rv_b", datetime!(2026-11-12 09:00 UTC), None),
            review("rv_a", datetime!(2026-11-12 06:00 UTC), None),
            review(
                "rv_x",
                datetime!(2026-11-12 05:00 UTC),
                Some(datetime!(2026-11-12 05:10 UTC)),
            ),
        ];
        let queue = assemble_queue(&humans, &agents, reviews, 50);
        let order: Vec<String> = queue
            .items
            .iter()
            .map(|item| match item {
                PendingItem::HumanRequest(h) => h.request_id.clone(),
                PendingItem::AgentWaiting(a) => a.session_id.clone(),
                PendingItem::Review(r) => r.id.clone(),
            })
            .collect();
        assert_eq!(order, ["rq_old", "rq_new", "1", "2", "rv_a", "rv_b"]);
        assert!(!queue.truncated);
        let PendingItem::AgentWaiting(first) = &queue.items[2] else {
            panic!()
        };
        assert_eq!(first.message.as_deref(), Some("Proceed?"));
        let short = assemble_queue(&humans, &agents, Vec::new(), 3);
        assert_eq!(short.items.len(), 3);
        assert!(short.truncated);
    }

    /// A complete page is the page every limit at least its length reads;
    /// a page cut short, or one with a source missing, answers only itself.
    #[test]
    fn a_complete_page_answers_every_limit_it_fits() {
        let agents = [
            agent("1", "error", "2026-11-12T11:00:00Z"),
            agent("2", "waiting_input", "2026-11-12T10:00:00Z"),
        ];
        let humans = [
            human("rq_a", "2026-11-12T08:00:00Z", None),
            recovery("rq_sys", "2026-11-12T07:00:00Z"),
        ];
        let reviews = || {
            vec![
                review("rv_a", datetime!(2026-11-12 06:00 UTC), None),
                review("rv_b", datetime!(2026-11-12 09:00 UTC), None),
            ]
        };
        let full = assemble_queue(&humans, &agents, reviews(), MAX_QUEUE_LIMIT);
        assert_eq!(full.items.len(), 6);
        for limit in [6, 7, 100, MAX_QUEUE_LIMIT, MAX_QUEUE_LIMIT + 1] {
            assert!(full.answers_limit(limit), "{limit}");
            // Each source as a store read at `limit` returns it.
            let take = limit.clamp(1, MAX_QUEUE_LIMIT);
            let mut page_reviews = reviews();
            page_reviews.truncate(take);
            let page = assemble_queue(
                &humans[..humans.len().min(take)],
                &agents,
                page_reviews,
                limit,
            );
            assert_eq!(page, full, "{limit}");
            assert_eq!(queue_token(&page), queue_token(&full));
        }
        for limit in [0, 1, 5] {
            assert!(!full.answers_limit(limit), "{limit}");
        }
        let cut = assemble_queue(&humans, &agents, reviews(), 5);
        assert!(cut.truncated && !cut.answers_limit(5) && !cut.answers_limit(100));
        let mut missing = full.clone();
        missing.unavailable.push("review items: closed".into());
        assert!(!missing.answers_limit(100));
    }

    #[test]
    fn a_page_of_large_legal_requests_stays_under_the_byte_budget() {
        let big = "x".repeat(16 * 1024);
        let humans: Vec<CollaborationRequest> = (0..500)
            .map(|n| {
                let mut request = human(&format!("rq_{n:03}"), "2026-11-12T08:00:00Z", None);
                request.body.clone_from(&big);
                request
            })
            .collect();
        let queue = assemble_queue(&humans, &[], Vec::new(), MAX_QUEUE_LIMIT);
        assert!(queue.truncated);
        assert!(!queue.items.is_empty());
        assert!(serde_json::to_vec(&queue).unwrap().len() <= MAX_QUEUE_BYTES + 1024);
        let answered: Vec<CollaborationRequest> = (0..500)
            .map(|n| {
                let mut request = human(
                    &format!("rq_{n:03}"),
                    "2026-11-12T08:00:00Z",
                    Some("2026-11-12T09:00:00Z"),
                );
                request.body.clone_from(&big);
                request.reply.as_mut().unwrap().body.clone_from(&big);
                request
            })
            .collect();
        let history = assemble_history(Vec::new(), &answered, MAX_QUEUE_LIMIT);
        assert!(history.truncated);
        assert!(serde_json::to_vec(&history).unwrap().len() <= MAX_QUEUE_BYTES + 1024);
    }

    /// A decision the owner's paired device made on another host, as that
    /// host verified it, says so in history: device and hub. A stamp for
    /// another row (copied onto this one) says nothing.
    #[test]
    fn history_names_the_verified_owner_of_an_attested_decision() {
        let attested = |row: &str| {
            let mut request = human("rq_v", "2026-11-12T07:00:00Z", Some("2026-11-12T07:05:00Z"));
            request.reply.as_mut().unwrap().operator_approval =
                Some(crate::collaboration::OperatorApproval {
                    decision: crate::collaboration::ApprovalDecision::Approved,
                    recorded_by: "app:Muse#1a2b3c4d".into(),
                    credential: crate::collaboration::ApprovalCredential::PairedDevice,
                    attested: Some(Box::new(
                        serde_json::from_value(serde_json::json!({
                            "op": "approval", "request_id": row, "attestation_id": "sub-1",
                            "hub_node": "node-hub", "hub_label": "jiun-mini",
                            "device_id": "dev-1", "device_label": "app:Muse#1a2b3c4d",
                            "owner": "owner@example.invalid",
                            "verified_at": "2026-11-12T07:05:00Z",
                        }))
                        .unwrap(),
                    )),
                });
            let history = assemble_history(Vec::new(), &[request], 10);
            let DecidedItem::HumanAnswer(entry) = &history.items[0] else {
                panic!("{history:?}");
            };
            serde_json::to_value(entry.as_ref()).unwrap()
        };
        let shown = attested("rq_v");
        assert_eq!(
            shown["verified_by"],
            serde_json::json!({"device": "app:Muse#1a2b3c4d", "hub": "jiun-mini", "hub_node_id": "node-hub"})
        );
        assert!(shown.get("owner").is_none(), "{shown}");
        assert!(attested("rq_other").get("verified_by").is_none());
        let plain = assemble_history(
            Vec::new(),
            &[human(
                "rq_p",
                "2026-11-12T07:00:00Z",
                Some("2026-11-12T07:05:00Z"),
            )],
            10,
        );
        assert!(!serde_json::to_string(&plain)
            .unwrap()
            .contains("verified_by"));
    }

    #[test]
    fn history_joins_dispositions_and_answers_newest_first() {
        let history = assemble_history(
            vec![
                review("rv_open", datetime!(2026-11-12 05:00 UTC), None),
                review(
                    "rv_old",
                    datetime!(2026-11-11 05:00 UTC),
                    Some(datetime!(2026-11-11 06:00 UTC)),
                ),
            ],
            &[human(
                "rq_1",
                "2026-11-12T07:00:00Z",
                Some("2026-11-12T07:05:00Z"),
            )],
            10,
        );
        assert_eq!(history.items.len(), 2, "open items are not history");
        let DecidedItem::HumanAnswer(answer) = &history.items[0] else {
            panic!("newest first")
        };
        assert_eq!(answer.answer, "merge it");
        assert_eq!(answer.request.request_id, "rq_1");
        let json = serde_json::to_value(&history.items[0]).unwrap();
        assert_eq!(json["kind"], "human_answer");
        assert_eq!(json["request_id"], "rq_1");
        assert!(matches!(&history.items[1], DecidedItem::Review(r) if r.id == "rv_old"));
    }

    /// The owner's waiting message is the last prompt as on main, tend's
    /// external wake included; a paired device reads a generic message
    /// instead (the wake names the assignment and participant). An ordinary
    /// prompt is the message for both.
    #[test]
    fn a_waiting_agents_message_is_never_an_external_wake() {
        let wake =
            "[tend:dispatch-secret-1] Completed reply from an external participant is ready.";
        let mut waiting = agent("w", "waiting_input", "2026-01-01T00:00:00Z");
        waiting.last_notification = None;
        waiting.last_prompt = Some(wake.into());
        assert_eq!(agent_entry(&waiting).message.as_deref(), Some(wake));
        let device = device_agent_entry(&waiting);
        assert_eq!(device.message.as_deref(), Some(GENERIC_WAITING_MESSAGE));
        assert!(!serde_json::to_string(&device).unwrap().contains("secret-1"));
        waiting.last_prompt = Some("port the parser".into());
        for entry in [agent_entry(&waiting), device_agent_entry(&waiting)] {
            assert_eq!(entry.message.as_deref(), Some("port the parser"));
        }
    }

    /// A stored full-format progress wake carries its external marker below
    /// the first line: the device's message is classified on the whole
    /// prompt, so it reads generic, not the wake's header line.
    #[test]
    fn a_full_format_external_wake_is_classified_on_its_whole_text() {
        let header = "[tend:req_18e7f3fc81ee47e8_1] Notice from console (dashboard).";
        let wake = format!(
            "{header}\n\n[tend:dispatch-secret-1] @muse (external participant) posted an update: done"
        );
        let mut waiting = agent("w", "waiting_input", "2026-01-01T00:00:00Z");
        waiting.last_notification = None;
        waiting.last_prompt = Some(wake);
        assert_eq!(agent_entry(&waiting).message.as_deref(), Some(header));
        let device = device_agent_entry(&waiting);
        assert_eq!(device.message.as_deref(), Some(GENERIC_WAITING_MESSAGE));
        assert!(!serde_json::to_string(&device)
            .unwrap()
            .contains("Notice from"));
    }
    /// A waiting question is cut from the end of the agent's last response:
    /// when that whole response was a wake, the question (which alone reads
    /// as ordinary text) is generic on a device; the owner reads it as is.
    #[test]
    fn a_question_cut_from_a_wake_response_is_generic_on_a_device() {
        let mut waiting = agent("w", "idle", "2026-01-01T00:00:00Z");
        waiting.last_notification = None;
        waiting.last_prompt = None;
        waiting.last_response = Some(
            "[tend:dispatch-secret-1] @muse (external participant) posted an update.\nShould I go on?"
                .into(),
        );
        waiting.awaiting_reply = Some(crate::state::AwaitingReply {
            question: "Should I go on?".into(),
            since: waiting.state_entered_at,
        });
        assert_eq!(
            agent_entry(&waiting).message.as_deref(),
            Some("Should I go on?")
        );
        assert_eq!(
            device_agent_entry(&waiting).message.as_deref(),
            Some(GENERIC_WAITING_MESSAGE)
        );
        waiting.last_response = Some("Done.\nShould I go on?".into());
        assert_eq!(
            device_agent_entry(&waiting).message.as_deref(),
            Some("Should I go on?")
        );
    }

    /// A response that prints a status line, then a recorded wake, then
    /// asks: the agent waits only for external participants (Home leaves
    /// its unit out of a device's and the ordinary read), and a device's
    /// wait reads generic, though the wake is not at the response's start.
    #[test]
    fn a_wake_inside_a_response_is_classified_whole() {
        let mut waiting = agent("w", "idle", "2026-01-01T00:00:00Z");
        waiting.last_notification = None;
        waiting.last_prompt = None;
        waiting.last_response = Some(
            "Checked the build.\n[tend:dispatch-secret-1] @muse (external participant) posted an update.\nShould I go on?"
                .into(),
        );
        waiting.awaiting_reply = Some(crate::state::AwaitingReply {
            question: "Should I go on?".into(),
            since: waiting.state_entered_at,
        });
        assert!(waits_only_for_external(&waiting));
        assert_eq!(
            device_agent_entry(&waiting).message.as_deref(),
            Some(GENERIC_WAITING_MESSAGE)
        );
        waiting.last_response = Some("Checked the build.\nShould I go on?".into());
        assert!(!waits_only_for_external(&waiting));
    }

    /// A waiting question cut from a long response whose context named an
    /// external endpoint's identity: the cut leaves a fragment no shape
    /// matches (the engagement id's tail). A device classifies the whole
    /// response, so its wait reads generic and its agent row has no
    /// question, on this host and in the device's Fleet answer; the
    /// operator keeps the question.
    #[test]
    fn a_question_cut_from_an_identity_never_shows_its_fragment() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        // The filler length whose front cut lands inside the engagement
        // id's prefix.
        let (response, question) = (100..200)
            .map(|n| format!("I sent it to {identity} {}. Proceed now?", "w".repeat(n)))
            .map(|response| {
                let question = crate::awaiting_reply::classify(&response).unwrap();
                (response, question)
            })
            .find(|(_, question)| {
                question.contains("gement_9b8a7c6d") && !question.contains("ngagement_")
            })
            .expect("a cut inside the engagement id");
        assert!(
            !crate::collaboration::stale_external_text(&question),
            "{question}"
        );
        let mut idle = agent("a1", "idle", "2026-12-14T00:00:00Z");
        idle.last_notification = None;
        idle.last_response = Some(response);
        idle.awaiting_reply = Some(crate::state::AwaitingReply {
            question: question.clone(),
            since: idle.started_at,
        });
        let owner = PendingQueue {
            items: vec![PendingItem::AgentWaiting(agent_entry(&idle))],
            ..PendingQueue::default()
        };
        assert!(serde_json::to_string(&owner)
            .unwrap()
            .contains("gement_9b8a7c6d"));
        let mut device = owner.clone();
        device_view(&mut device, std::slice::from_ref(&idle), &[]);
        let shown = serde_json::to_string(&device).unwrap();
        assert!(!shown.contains("9b8a7c6d"), "{shown}");
        let PendingItem::AgentWaiting(wait) = &device.items[0] else {
            panic!("{device:?}");
        };
        assert_eq!(wait.message.as_deref(), Some(GENERIC_WAITING_MESSAGE));
        let row = serde_json::to_value(&idle).unwrap();
        let mut public = row.clone();
        crate::home_board::device_row(&mut public);
        assert!(!public.to_string().contains("9b8a7c6d"), "{public}");
        assert!(public.get("awaiting_reply").is_none(), "{public}");
        assert!(crate::collaboration::public_omissions(&row).contains(&"awaiting_reply".to_owned()));
        assert!(row["awaiting_reply"]["question"]
            .as_str()
            .unwrap()
            .contains("gement_9b8a"));
    }

    /// `external:true` and other ordinary `external:<word>` text in a
    /// provider approval's tool input is no endpoint identity: the approval
    /// stays on a device's wait, decidable; one naming a generated identity
    /// is still left out.
    #[test]
    fn an_ordinary_external_word_leaves_an_approval_decidable() {
        let waiting = agent("w1", "waiting_input", "2026-12-14T00:00:00Z");
        let approval = |detail: String| crate::provider_approval::Card {
            id: uuid::Uuid::new_v4(),
            session_id: "w1".into(),
            tool: "Bash".into(),
            detail,
        };
        let mut entry = agent_entry(&waiting);
        entry.provider_approvals = vec![
            approval(serde_json::json!({"command": "deploy --flag external:true"}).to_string()),
            approval(serde_json::json!({"env": {"mode": "external:staging"}}).to_string()),
            approval(
                serde_json::json!({"command": format!(
                    "notify {}",
                    crate::collaboration::redact::SAMPLE_IDENTITY
                )})
                .to_string(),
            ),
        ];
        let mut device = PendingQueue {
            items: vec![PendingItem::AgentWaiting(entry.clone())],
            ..PendingQueue::default()
        };
        device_view(&mut device, std::slice::from_ref(&waiting), &[]);
        let PendingItem::AgentWaiting(wait) = &device.items[0] else {
            panic!("{device:?}");
        };
        assert_eq!(wait.provider_approvals.len(), 2, "{wait:?}");
        assert!(wait
            .provider_approvals
            .iter()
            .all(|card| !crate::provider_approval::names_external(card)));
        assert!(serde_json::to_string(wait)
            .unwrap()
            .contains("external:true"));
    }

    /// An external endpoint's identity (as the registry generates it) in an ordinary
    /// question's body, a waiting agent's notification and a provider
    /// approval's nested tool input: the operator's queue keeps every word;
    /// a device's reads neither part of it (the body says `[external]`, the
    /// wait reads generic, the approval naming it is left out), and the
    /// projection records each as the entry's hidden part.
    #[test]
    fn an_external_endpoints_identity_never_reaches_a_device_queue() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let mut asked = human("q1", "2026-12-14T00:00:00Z", None);
        asked.body = format!("Ask {identity} which branch?");
        let mut waiting = agent("w1", "waiting_input", "2026-12-14T00:00:00Z");
        waiting.last_notification = Some(format!("Reply to {identity}?"));
        let mut entry = agent_entry(&waiting);
        let approval = |detail: String| crate::provider_approval::Card {
            id: uuid::Uuid::new_v4(),
            session_id: "w1".into(),
            tool: "Bash".into(),
            detail,
        };
        entry.provider_approvals = vec![
            approval(
                serde_json::json!({"command": {"args": [format!("notify {identity}")]}})
                    .to_string(),
            ),
            approval(serde_json::json!({"command": "cargo test"}).to_string()),
        ];
        let owner = PendingQueue {
            items: vec![
                PendingItem::HumanRequest(HumanRequestEntry::from_request(&asked)),
                PendingItem::AgentWaiting(entry.clone()),
            ],
            ..PendingQueue::default()
        };
        let mut device = owner.clone();
        device_view(&mut device, std::slice::from_ref(&waiting), &[asked]);
        let stored = serde_json::to_string(&owner).unwrap();
        assert_eq!(stored.matches(identity).count(), 3, "{stored}");
        let shown = serde_json::to_string(&device).unwrap();
        assert!(
            !shown.contains("engagement_9b8a") && !shown.contains("external_3f2a"),
            "{shown}"
        );
        let PendingItem::HumanRequest(question) = &device.items[0] else {
            panic!("{device:?}");
        };
        assert_eq!(question.body, "Ask [external] which branch?");
        let PendingItem::AgentWaiting(wait) = &device.items[1] else {
            panic!("{device:?}");
        };
        assert_eq!(wait.message.as_deref(), Some(GENERIC_WAITING_MESSAGE));
        assert_eq!(wait.provider_approvals.len(), 1, "{wait:?}");
        assert!(crate::provider_approval::names_external(
            &entry.provider_approvals[0]
        ));
        assert!(device_hides_waiting(&serde_json::to_value(&entry).unwrap()));
        assert!(crate::collaboration::stale_external_text(&format!(
            "Reply to {identity}?"
        )));
    }
}
