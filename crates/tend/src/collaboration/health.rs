//! Operator diagnostics over the existing memory projection; never copies bodies.
use super::{
    CollaborationError, CollaborationRequest, CollaborationStore, LaunchPurpose, Participant,
    RequestKind, RequestStatus,
};
use crate::event::AgentState;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

mod recovery_actions;
pub use recovery_actions::RecoveryActionCounts;
use recovery_actions::{is_active_original, RecoveryTally};

pub const COLLABORATION_HEALTH_CAPABILITY: &str = "collaboration_health_v1";
/// v2 uses a distinct operation name, so a downgrade between connections
/// cannot make an old daemon ignore the filters and perform broad expiry.
pub const FILTERED_EXPIRE_CAPABILITY: &str = "collaboration_expire_filtered_v2";

pub const EXPIRE_SUMMARY_CAPABILITY: &str = "collaboration_expire_summary_v1";

/// Bounded independently of mailbox size and imported request body/ID sizes.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ExpireSummary {
    pub total: usize,
    pub requests: Vec<ExpireSample>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpireSample {
    pub id: String,
    pub kind: RequestKind,
    pub from: String,
    pub to: String,
    /// Calendar date, without the time of day.
    pub created_at: String,
    /// Opaque digest of an undelivered quiet notice's exact recipient
    /// binding, set by the daemon only. Fences quiet-group cleanup to the
    /// binding that was previewed. Absent from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_key: Option<String>,
}

const RECIPIENT_KEY_PREFIX: &str = "rcpt-";
/// Hex digits after the prefix: 128 bits of SHA-256.
const RECIPIENT_KEY_HEX: usize = 32;
const QUIET_GROUP_MAX_IDS: usize = 100;

/// Stable, opaque digest of the exact recipient binding. Every field is
/// length-prefixed (and `None` distinct from `Some("")`), so no two
/// bindings share an encoding; display-only state is left out.
fn quiet_recipient_key(to: &Participant) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut hash = Sha256::new();
    hash.update(b"tend.quiet-recipient.v1\0");
    let external = to.external.as_ref();
    for field in [
        Some(to.room.host.as_str()),
        to.room.socket.as_deref(),
        Some(to.room.window_id.as_str()),
        Some(to.pane.as_str()),
        to.socket.as_deref(),
        Some(to.agent_session_id.as_str()),
        Some(if to.console { "console" } else { "pane" }),
        external.map(|e| e.participant_id.as_str()),
        external.map(|e| e.engagement_id.as_str()),
    ] {
        match field {
            None => hash.update([0u8]),
            Some(value) => {
                hash.update([1u8]);
                hash.update((value.len() as u64).to_be_bytes());
                hash.update(value.as_bytes());
            }
        }
    }
    let digest = hash.finalize();
    let mut key = String::from(RECIPIENT_KEY_PREFIX);
    for byte in &digest[..RECIPIENT_KEY_HEX / 2] {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

fn valid_recipient_key(key: &str) -> bool {
    key.strip_prefix(RECIPIENT_KEY_PREFIX).is_some_and(|hex| {
        hex.len() == RECIPIENT_KEY_HEX
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

impl ExpireSummary {
    pub fn from_requests(requests: &[CollaborationRequest]) -> Self {
        Self::build(requests, false)
    }

    /// Daemon side: also key each undelivered quiet notice's recipient.
    pub fn from_requests_keyed(requests: &[CollaborationRequest]) -> Self {
        Self::build(requests, true)
    }

    fn build(requests: &[CollaborationRequest], keyed: bool) -> Self {
        let samples: Vec<_> = requests
            .iter()
            .filter(|request| request.id.len() <= 128)
            .take(100)
            .map(|request| ExpireSample {
                id: request.id.clone(),
                kind: request.kind,
                from: request.from.label().chars().take(64).collect(),
                to: request.to.label().chars().take(64).collect(),
                created_at: request.created_at.date().to_string(),
                recipient_key: (keyed && request.is_undelivered_quiet_notice())
                    .then(|| quiet_recipient_key(&request.to)),
            })
            .collect();
        Self {
            total: requests.len(),
            truncated: samples.len() < requests.len(),
            requests: samples,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CollaborationHealth {
    #[serde(default)]
    pub synthetic_agents: crate::agent_directory::SyntheticDiagnostics,
    pub interrupted_requests: usize,
    pub binding_unavailable: usize,
    pub pending_recovery_decisions: usize,
    pub example_request_ids: Vec<String>,
    pub stale_queued: usize,
    pub stale_quiet_notices: usize,
    pub example_quiet_notice_ids: Vec<String>,
    /// Ordinary agent requests still claimed without a reply more than 24h
    /// after the claim, excluding ones already counted as interrupted and
    /// human or Tend service questions. Absent from older daemons.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub stale_claimed: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub example_stale_claimed_ids: Vec<String>,
    /// Requests still queued more than 5 minutes after send to a pane whose
    /// agent has not registered a session (`pending-pane:`/`pending-launch:`
    /// placeholder). An early signal, independent of the 24h backlog: these
    /// can also be counted in `stale_queued` once old enough. The mailbox
    /// alone cannot tell a slow start from a pane that is gone, so this is
    /// not evidence that any process exited. Absent from older daemons.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub awaiting_registration: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub example_awaiting_registration_ids: Vec<String>,
    /// How agent requests that expected a reply ended, per 7-day bucket
    /// back from now (newest first), so a delivery default can be judged on
    /// evidence. Absent from older daemons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weekly_outcomes: Vec<WeeklyOutcome>,
    /// Where the recovery of each interrupted original stands, by the
    /// shared classifier; sums to `interrupted_requests`. `None` means
    /// unknown (an older daemon), never "nothing to recover".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_actions: Option<RecoveryActionCounts>,
}

/// Outcomes of the agent-to-agent requests created in one 7-day bucket.
/// Counts exact original requests only: human items, Tend's own service
/// requests and notices are excluded.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyOutcome {
    /// First day of the bucket (UTC calendar date). Buckets are rolling
    /// 7-day spans of creation time ending now, not calendar weeks.
    pub since: String,
    /// Day the bucket ends (exclusive), for display.
    #[serde(default)]
    pub until: String,
    pub requests: usize,
    /// Finished with a reply (any reported status).
    pub replied: usize,
    pub expired: usize,
    /// Not finished yet.
    pub open: usize,
    /// Cancelled, superseded or retired without a reply.
    #[serde(default)]
    pub cancelled: usize,
    /// By the latest recorded interruption reason on the request (a
    /// snapshot, not an incident count: a later episode overwrites it, and a
    /// request interrupted and then answered still counts).
    pub reply_overdue: usize,
    pub wake_unsubmitted: usize,
    pub other_interruptions: usize,
    /// Omitted when the bucket has no Worker requests or on older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_delivery: Option<WorkerDeliveryOutcome>,
    /// User-authorized agent requests to a protected primary, kept apart
    /// from Worker delivery. Omitted when none or on older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_delivery: Option<PrimaryDeliveryOutcome>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryDeliveryOutcome {
    #[serde(default)]
    pub requests: usize,
    #[serde(default)]
    pub still_queued_over_5m: usize,
    /// Claimed more than 5 minutes after send.
    #[serde(default)]
    pub slow_claims: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_to_claim: Option<DeliveryPercentiles>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerDeliveryOutcome {
    pub requests: usize,
    pub still_queued_over_5m: usize,
    pub slow_claim_early_evidence: usize,
    pub slow_claim_late_evidence: usize,
    pub slow_claim_no_evidence: usize,
    /// The same slow claims split by the recipient's state recorded at send
    /// and whether a wake or offer was recorded by 5m. Evidence buckets, not
    /// proven causes. `None` from older daemons, so they never read as
    /// "nothing in any bucket".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_claim_causes: Option<SlowClaimCauses>,
    #[serde(default, skip_serializing_if = "WorkerDeliveryTimings::is_empty")]
    pub timings: WorkerDeliveryTimings,
}

/// Retained evidence around Worker requests claimed more than 5 minutes
/// after send. Every slow claim lands in exactly one bucket, but a bucket is
/// a hint, not a diagnosis: the recipient state is the addressee snapshot
/// taken when the request was created (or when a pending pane's agent
/// registered and adopted it), so it says nothing about the minutes that
/// followed, and markers can be missing on older or retried rows. The
/// field names are kept for wire compatibility; read them as the evidence
/// described here, not as the cause they name.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowClaimCauses {
    /// Recorded Working at send, and no wake or offer recorded by 5m.
    /// Consistent with Tend holding the wake for a turn boundary, but the
    /// worker may have gone idle, stopped or lost a marker in between.
    #[serde(default)]
    pub busy_at_send: usize,
    /// A wake or turn-boundary offer was recorded by 5m, yet the claim came
    /// later. Transport was attempted; whether it reached the model (an
    /// unsubmitted wake, a discarded offer, a long turn) is not recorded.
    #[serde(default)]
    pub transport_unacted: usize,
    /// Recorded Idle at send, and no wake or offer recorded by 5m. Worth
    /// inspecting per request; the state may have changed right after send.
    #[serde(default)]
    pub idle_without_transport: usize,
    /// Any other recorded state (starting, waiting, stopped), or a request
    /// readdressed after send, whose send-time state is not retained.
    #[serde(default)]
    pub unknown: usize,
}

impl SlowClaimCauses {
    fn record(&mut self, request: &CollaborationRequest, early_evidence: bool) {
        let state = request.rebound_from.is_empty().then_some(request.to.state);
        if early_evidence {
            self.transport_unacted += 1;
        } else if state == Some(AgentState::Working) {
            self.busy_at_send += 1;
        } else if state == Some(AgentState::Idle) {
            self.idle_without_transport += 1;
        } else {
            self.unknown += 1;
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerDeliveryTimings {
    /// Counts and percentiles are per stage because recording coverage differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_to_evidence: Option<DeliveryPercentiles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_to_provider_prompt: Option<DeliveryPercentiles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_to_claim: Option<DeliveryPercentiles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_to_reply: Option<DeliveryPercentiles>,
}

impl WorkerDeliveryTimings {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryPercentiles {
    pub samples: usize,
    pub p50_ms: u64,
    pub p95_ms: u64,
}

#[derive(Default)]
struct WorkerTimingSamples {
    evidence: Vec<u64>,
    provider: Vec<u64>,
    claim: Vec<u64>,
    reply: Vec<u64>,
}

impl WorkerTimingSamples {
    fn record(&mut self, request: &CollaborationRequest, now: OffsetDateTime) {
        let start = request.created_at;
        let claim = request.claimed_at;
        collect_duration(
            &mut self.evidence,
            start,
            first_delivery_evidence(request, now),
        );
        collect_duration(
            &mut self.provider,
            start,
            request.wake_prompt_observed_at.filter(|at| *at <= now),
        );
        collect_duration(&mut self.claim, start, claim.filter(|at| *at <= now));
        if let Some(claim) = claim.filter(|at| start <= *at && *at <= now) {
            collect_duration(
                &mut self.reply,
                claim,
                request.reply.as_ref().map(|r| r.at).filter(|at| *at <= now),
            );
        }
    }

    fn summarize(self) -> WorkerDeliveryTimings {
        WorkerDeliveryTimings {
            created_to_evidence: percentiles(self.evidence),
            created_to_provider_prompt: percentiles(self.provider),
            created_to_claim: percentiles(self.claim),
            claim_to_reply: percentiles(self.reply),
        }
    }
}

fn collect_duration(samples: &mut Vec<u64>, start: OffsetDateTime, end: Option<OffsetDateTime>) {
    if let Some(ms) = end
        .filter(|end| start <= *end)
        .and_then(|end| u64::try_from((end - start).whole_milliseconds()).ok())
    {
        samples.push(ms);
    }
}

fn percentiles(mut samples: Vec<u64>) -> Option<DeliveryPercentiles> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable();
    let count = samples.len();
    Some(DeliveryPercentiles {
        samples: count,
        p50_ms: samples[count.div_ceil(2) - 1],
        p95_ms: samples[count - (count / 20) - 1],
    })
}

fn first_delivery_evidence(
    request: &CollaborationRequest,
    cutoff: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let offer = request.turn_offer.as_ref();
    // These indicate Tend attempted transport, including when a provider
    // prompt observation is the only retained evidence.
    [
        request.notified_at,
        request.wake_prompt_observed_at,
        offer.and_then(|offer| offer.first_offer_at),
        offer.and_then(|offer| offer.last_stop_offer_at),
        offer.and_then(|offer| offer.last_prompt_offer_at),
    ]
    .into_iter()
    .flatten()
    .filter(|at| request.created_at <= *at && *at <= cutoff)
    .min()
}

impl WorkerDeliveryOutcome {
    fn record(&mut self, request: &CollaborationRequest, now: OffsetDateTime) {
        self.requests += 1;
        let Some(claimed_at) = request.claimed_at else {
            if request.status == RequestStatus::Queued && now - request.created_at > SLOW_CLAIM {
                self.still_queued_over_5m += 1;
            }
            return;
        };
        if claimed_at - request.created_at <= SLOW_CLAIM {
            return;
        }
        let earliest = first_delivery_evidence(request, claimed_at);
        self.slow_claim_causes
            .get_or_insert_with(SlowClaimCauses::default)
            .record(
                request,
                earliest.is_some_and(|at| at - request.created_at <= SLOW_CLAIM),
            );
        match earliest {
            Some(at) if at - request.created_at <= SLOW_CLAIM => {
                self.slow_claim_early_evidence += 1;
            }
            Some(_) => self.slow_claim_late_evidence += 1,
            None => self.slow_claim_no_evidence += 1,
        }
    }
}

const SLOW_CLAIM: time::Duration = time::Duration::minutes(5);

impl PrimaryDeliveryOutcome {
    fn record(
        &mut self,
        request: &CollaborationRequest,
        now: OffsetDateTime,
        claims: &mut Vec<u64>,
    ) {
        self.requests += 1;
        let Some(claimed_at) = request.claimed_at else {
            if request.status == RequestStatus::Queued && now - request.created_at > SLOW_CLAIM {
                self.still_queued_over_5m += 1;
            }
            return;
        };
        if claimed_at > now {
            return;
        }
        if claimed_at - request.created_at > SLOW_CLAIM {
            self.slow_claims += 1;
        }
        collect_duration(claims, request.created_at, Some(claimed_at));
    }
}

/// Ordinary user-authorized work to a protected primary: not a Worker, the
/// operator console, an external endpoint or a Tend service question.
fn is_primary_delivery(request: &CollaborationRequest) -> bool {
    request.user_authorized
        && request.to.launch_purpose == LaunchPurpose::Primary
        && !request.to.is_external()
        && !request.from.is_external()
        && !request
            .from
            .agent_session_id
            .starts_with(super::EXTERNAL_SESSION_PREFIX)
        && request.system_ask.is_none()
}

/// Buckets reported by [`CollaborationStore::health`].
pub const OUTCOME_WEEKS: i64 = 4;

fn weekly_outcomes<'a>(
    requests: impl Iterator<Item = &'a CollaborationRequest>,
    now: OffsetDateTime,
) -> Vec<WeeklyOutcome> {
    let mut weeks: Vec<WeeklyOutcome> = (0..OUTCOME_WEEKS)
        .map(|week| WeeklyOutcome {
            since: (now - time::Duration::days(7 * (week + 1)))
                .date()
                .to_string(),
            until: (now - time::Duration::days(7 * week)).date().to_string(),
            ..WeeklyOutcome::default()
        })
        .collect();
    let mut timings: Vec<WorkerTimingSamples> = (0..OUTCOME_WEEKS)
        .map(|_| WorkerTimingSamples::default())
        .collect();
    let mut primary_claims: Vec<Vec<u64>> = (0..OUTCOME_WEEKS).map(|_| Vec::new()).collect();
    for request in requests {
        if !request.expects_reply
            || request.kind == RequestKind::Notice
            || request.to.console
            || request.from.console
            || request.human_action.is_some()
            || request.from.agent_session_id.starts_with("tend:")
        {
            continue;
        }
        let age = now - request.created_at;
        if age.is_negative() {
            continue;
        }
        let Ok(week) = usize::try_from(age.whole_days() / 7) else {
            continue;
        };
        let Some(bucket) = weeks.get_mut(week) else {
            continue;
        };
        if request.to.launch_purpose == LaunchPurpose::Worker {
            timings[week].record(request, now);
            bucket
                .worker_delivery
                .get_or_insert_with(WorkerDeliveryOutcome::default)
                .record(request, now);
        } else if is_primary_delivery(request) {
            bucket
                .primary_delivery
                .get_or_insert_with(PrimaryDeliveryOutcome::default)
                .record(request, now, &mut primary_claims[week]);
        }
        bucket.requests += 1;
        if request.reply.is_some() {
            bucket.replied += 1;
        } else if request.status == RequestStatus::Expired {
            bucket.expired += 1;
        } else if request.status.is_terminal() {
            bucket.cancelled += 1;
        } else {
            bucket.open += 1;
        }
        match request
            .interruption
            .as_ref()
            .map(|info| info.reason.as_str())
        {
            Some("reply_overdue") => bucket.reply_overdue += 1,
            Some("wake_unsubmitted") => bucket.wake_unsubmitted += 1,
            Some(_) => bucket.other_interruptions += 1,
            None => {}
        }
    }
    for (week, timings) in weeks.iter_mut().zip(timings) {
        if let Some(worker) = &mut week.worker_delivery {
            worker.timings = timings.summarize();
        }
    }
    for (week, claims) in weeks.iter_mut().zip(primary_claims) {
        if let Some(primary) = &mut week.primary_delivery {
            primary.created_to_claim = percentiles(claims);
        }
    }
    weeks
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if signature
fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl CollaborationRequest {
    /// Include work sent by an operator to an agent. Human decisions and
    /// interrupted originals have their own queues.
    fn is_stale_claimed_agent_request(&self, cutoff: OffsetDateTime) -> bool {
        self.status == RequestStatus::Claimed
            && self.reply.is_none()
            && self.expects_reply
            && self.kind != RequestKind::Notice
            && self.human_action.is_none()
            && !self.to.console
            && self.system_ask.is_none()
            && !self.from.agent_session_id.starts_with("tend:")
            && !is_active_original(self)
            && self.claimed_at.is_some_and(|at| at < cutoff)
    }

    /// Queued for a placeholder recipient (a pane whose agent never
    /// registered) since before `cutoff`. Human items are excluded: they go
    /// to the console, never to a pending pane. An actively interrupted
    /// original (for example `worker_launch_closed`: delivery began, then the
    /// launch closed) is counted with interruptions instead.
    fn is_awaiting_registration(&self, cutoff: OffsetDateTime) -> bool {
        self.status == RequestStatus::Queued
            && !is_active_original(self)
            && !self.to.console
            && !self.to.is_external()
            && super::is_pending_session(&self.to.agent_session_id)
            && self.created_at < cutoff
    }

    pub fn is_undelivered_quiet_notice(&self) -> bool {
        self.kind == RequestKind::Notice
            && !self.expects_reply
            && !self.should_notify()
            && self.human_action.is_none()
            && self.notified_at.is_none()
            && self.wake_delivery.is_none()
    }
}

fn sample(ids: &mut Vec<(OffsetDateTime, String)>, request: &CollaborationRequest) {
    // Imported legacy IDs need not have the generated ID's small size. Keep
    // counts exact but omit oversized identifiers from the bounded sample.
    if request.id.len() > 128 {
        return;
    }
    // Deterministic and bounded even for a large mailbox.
    ids.push((request.created_at, request.id.clone()));
    ids.sort_unstable();
    ids.truncate(3);
}

impl CollaborationStore {
    pub async fn health(&self) -> Result<CollaborationHealth, CollaborationError> {
        self.ensure_enabled()?;
        let requests = self.requests.read().await;
        let now = OffsetDateTime::now_utc();
        let cutoff = now - time::Duration::days(1);
        let registration_cutoff = now - SLOW_CLAIM;
        let mut health = CollaborationHealth::default();
        let mut interrupted_examples = Vec::new();
        let mut quiet_examples = Vec::new();
        let mut stale_claimed_examples = Vec::new();
        let mut registration_examples = Vec::new();
        let mut recovery = RecoveryTally::default();
        for request in requests.values() {
            // Human recovery records mirror the parent's interruption; only
            // the exact original request owns an interruption episode.
            let active_original = recovery.record(request, &requests);
            if active_original {
                sample(&mut interrupted_examples, request);
            }
            if request.is_awaiting_registration(registration_cutoff) {
                health.awaiting_registration += 1;
                sample(&mut registration_examples, request);
            }
            health.pending_recovery_decisions += usize::from(
                request.from.agent_session_id == "tend:peer-recovery"
                    && request.needs_human_response(),
            );
            // Interrupted originals are reported above, not as ordinary
            // queued cleanup.
            if request.status == RequestStatus::Queued
                && request.created_at < cutoff
                && !request.needs_human_response()
                && !active_original
            {
                health.stale_queued += 1;
                if request.is_undelivered_quiet_notice() {
                    health.stale_quiet_notices += 1;
                    sample(&mut quiet_examples, request);
                }
            }
            if request.is_stale_claimed_agent_request(cutoff) {
                health.stale_claimed += 1;
                sample(&mut stale_claimed_examples, request);
            }
        }
        health.interrupted_requests = recovery.active();
        health.binding_unavailable = recovery.binding_unavailable();
        health.recovery_actions = Some(recovery.counts());
        health.example_awaiting_registration_ids = registration_examples
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        health.weekly_outcomes = weekly_outcomes(requests.values(), now);
        health.example_request_ids = interrupted_examples.into_iter().map(|(_, id)| id).collect();
        health.example_quiet_notice_ids = quiet_examples.into_iter().map(|(_, id)| id).collect();
        health.example_stale_claimed_ids = stale_claimed_examples
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        Ok(health)
    }

    /// Operator cleanup of one previewed quiet group: expire exactly
    /// `request_ids`, all or nothing, and only while every one is still a
    /// queued, non-human, undelivered quiet notice older than
    /// `older_than_secs` whose current recipient binding has
    /// `recipient_key`. A rebind after the preview refuses the whole group;
    /// no row outside `request_ids` is touched.
    pub async fn expire_quiet_group(
        &self,
        older_than_secs: u64,
        recipient_key: &str,
        request_ids: &[String],
    ) -> Result<Vec<CollaborationRequest>, CollaborationError> {
        self.ensure_enabled()?;
        let refuse = |why: String| {
            CollaborationError::SubjectCheck(format!("quiet group cleanup refused: {why}"))
        };
        if older_than_secs == 0 {
            return Err(refuse("age must be positive".into()));
        }
        if !valid_recipient_key(recipient_key) {
            return Err(refuse("invalid recipient key".into()));
        }
        if request_ids.is_empty() || request_ids.len() > QUIET_GROUP_MAX_IDS {
            return Err(refuse(format!(
                "name 1-{QUIET_GROUP_MAX_IDS} request ids, got {}",
                request_ids.len()
            )));
        }
        let mut ids: Vec<&str> = Vec::with_capacity(request_ids.len());
        for id in request_ids {
            if id.trim().is_empty() || id.len() > 128 {
                return Err(refuse("invalid request id".into()));
            }
            if ids.contains(&id.as_str()) {
                return Err(refuse(format!("duplicate request id {id}")));
            }
            ids.push(id);
        }
        let _transaction = self.transaction_lock.lock().await;
        let age = time::Duration::seconds(i64::try_from(older_than_secs).unwrap_or(i64::MAX));
        let cutoff = OffsetDateTime::now_utc()
            .checked_sub(age)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let mut staged = self.stage_request_rows(&ids).await;
        let mut expired = Vec::with_capacity(ids.len());
        for id in ids {
            let mut request = staged
                .remove(id)
                .ok_or_else(|| CollaborationError::NotFound(id.to_string()))?;
            match request.status {
                RequestStatus::Queued => {}
                RequestStatus::Claimed => {
                    return Err(CollaborationError::AlreadyClaimed(id.to_string()));
                }
                _ => return Err(CollaborationError::AlreadyTerminal(id.to_string())),
            }
            if request.needs_human_response() || !request.is_undelivered_quiet_notice() {
                return Err(refuse(format!(
                    "request {id} is not an undelivered quiet notice"
                )));
            }
            if request.created_at >= cutoff {
                return Err(refuse(format!("request {id} is not old enough")));
            }
            if quiet_recipient_key(&request.to) != recipient_key {
                return Err(refuse(format!(
                    "request {id} recipient changed since the preview"
                )));
            }
            request.status = RequestStatus::Expired;
            expired.push(request);
        }
        expired.sort_by_key(|request| request.created_at);
        self.commit_request_rows(&expired).await?;
        self.publish_change();
        Ok(expired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{
        CollaborationOptions, HumanAction, NewRequest, Participant, PeerInterruption,
    };

    fn participant(session: &str) -> Participant {
        serde_json::from_value(
            serde_json::json!({"agent_kind":"codex","agent_session_id":session,
            "pane":"%1","room":{"host":"tmux","window_id":"@1"},"state":"idle"}),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn worker_delivery_counts_slow_claims_by_retained_pre_claim_evidence() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut worker = participant("worker");
        worker.launch_purpose = LaunchPurpose::Worker;
        let mut request = store
            .create(
                participant("sender"),
                worker,
                NewRequest {
                    body: "worker delivery test".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        request.to.launch_purpose = LaunchPurpose::Worker;
        let sent = request.created_at;
        let after = |minutes| sent + time::Duration::minutes(minutes);
        let mut rows = vec![request.clone()]; // Still queued.
        request.claimed_at = Some(after(5));
        rows.push(request.clone()); // Exact threshold is not slow.
        request.claimed_at = Some(after(10));
        request.notified_at = Some(after(8));
        request.turn_offer = Some(super::super::turn_offer::TurnOffer {
            last_stop_offer_at: Some(after(4)),
            ..Default::default()
        });
        rows.push(request.clone()); // Earlier retained hook marker wins.
        request.turn_offer = None;
        rows.push(request.clone()); // Only late evidence.
        request.notified_at = Some(after(11));
        request.wake_prompt_observed_at = Some(after(11));
        request.reply = Some(super::super::CollaborationReply {
            submission: None,
            status: RequestStatus::Completed,
            body: String::new(),
            report: None,
            operator_approval: None,
            artifacts: Vec::new(),
            at: after(12),
        });
        rows.push(request.clone()); // Post-claim evidence contributes to timing only.
        request.to.launch_purpose = LaunchPurpose::Primary;
        rows.push(request); // Primary is excluded from worker diagnostics.
        let weeks = weekly_outcomes(rows.iter(), after(12));
        assert_eq!(
            weeks[0].worker_delivery,
            Some(WorkerDeliveryOutcome {
                requests: 5,
                still_queued_over_5m: 1,
                slow_claim_early_evidence: 1,
                slow_claim_late_evidence: 1,
                slow_claim_no_evidence: 1,
                // The recipient was recorded Idle at send in every row.
                slow_claim_causes: Some(SlowClaimCauses {
                    transport_unacted: 1,
                    idle_without_transport: 2,
                    ..SlowClaimCauses::default()
                }),
                timings: WorkerDeliveryTimings {
                    created_to_evidence: Some(DeliveryPercentiles {
                        samples: 3,
                        p50_ms: 480_000,
                        p95_ms: 660_000,
                    }),
                    created_to_provider_prompt: Some(DeliveryPercentiles {
                        samples: 1,
                        p50_ms: 660_000,
                        p95_ms: 660_000,
                    }),
                    created_to_claim: Some(DeliveryPercentiles {
                        samples: 4,
                        p50_ms: 600_000,
                        p95_ms: 600_000,
                    }),
                    claim_to_reply: Some(DeliveryPercentiles {
                        samples: 1,
                        p50_ms: 120_000,
                        p95_ms: 120_000,
                    }),
                },
            })
        );
    }

    /// Busy-at-send delay (Tend held the wake for the worker's turn) is kept
    /// apart from transport that was attempted and not acted on, and from
    /// an idle recipient that got nothing.
    #[tokio::test]
    async fn slow_worker_claims_split_busy_at_send_from_transport_loss() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut worker = participant("worker");
        worker.launch_purpose = LaunchPurpose::Worker;
        let mut request = store
            .create(
                participant("sender"),
                worker,
                NewRequest {
                    body: "busy worker".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        request.to.launch_purpose = LaunchPurpose::Worker;
        let sent = request.created_at;
        let after = |minutes| sent + time::Duration::minutes(minutes);
        request.claimed_at = Some(after(12));
        let mut rows = Vec::new();

        // Working at send, wake typed when its turn ended at 11m.
        let mut busy = request.clone();
        busy.to.state = AgentState::Working;
        busy.notified_at = Some(after(11));
        rows.push(busy.clone());
        // Working at send, but a wake was typed by 5m and sat unacted.
        let mut lost = busy.clone();
        lost.notified_at = Some(after(1));
        rows.push(lost);
        // Idle at send and nothing typed or offered before the claim.
        let mut idle = request.clone();
        idle.to.state = AgentState::Idle;
        rows.push(idle);
        // Readdressed after send: the snapshot is the successor's.
        let mut moved = busy.clone();
        moved.rebound_from = vec!["old-session".into()];
        rows.push(moved);
        // Claimed within 5m: not slow, counted nowhere.
        let mut fast = busy;
        fast.claimed_at = Some(after(3));
        rows.push(fast);

        let weeks = weekly_outcomes(rows.iter(), after(12));
        let worker = weeks[0].worker_delivery.as_ref().unwrap();
        assert_eq!(
            worker.slow_claim_causes,
            Some(SlowClaimCauses {
                busy_at_send: 1,
                transport_unacted: 1,
                idle_without_transport: 1,
                unknown: 1,
            })
        );
        let slow = worker.slow_claim_early_evidence
            + worker.slow_claim_late_evidence
            + worker.slow_claim_no_evidence;
        assert_eq!(slow, 4, "every slow claim lands in exactly one cause");

        // An older daemon's report carries no split, not an all-zero one.
        let legacy: WorkerDeliveryOutcome = serde_json::from_value(serde_json::json!({
            "requests": 1, "still_queued_over_5m": 0, "slow_claim_early_evidence": 1,
            "slow_claim_late_evidence": 0, "slow_claim_no_evidence": 0
        }))
        .unwrap();
        assert!(legacy.slow_claim_causes.is_none());
    }

    #[tokio::test]
    async fn primary_delivery_counts_only_user_authorized_ordinary_requests() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut request = store
            .create(
                participant("sender"),
                participant("primary"),
                NewRequest {
                    body: "primary delivery test".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        request.user_authorized = true;
        let sent = request.created_at;
        let after = |minutes| sent + time::Duration::minutes(minutes);
        let mut rows = vec![request.clone()]; // Still queued over 5m.
        request.claimed_at = Some(after(2));
        rows.push(request.clone());
        request.claimed_at = Some(after(9));
        rows.push(request.clone()); // Slow claim.
        let mut excluded = request.clone();
        excluded.user_authorized = false;
        rows.push(excluded);
        let mut excluded = request.clone();
        excluded.from.agent_session_id = "tend:service".into();
        rows.push(excluded);
        let mut excluded = request.clone();
        excluded.from.agent_session_id = format!("{}p:e", super::super::EXTERNAL_SESSION_PREFIX);
        rows.push(excluded);
        let mut excluded = request.clone();
        excluded.to.console = true;
        rows.push(excluded);
        request.to.launch_purpose = LaunchPurpose::Worker;
        rows.push(request); // Counted as Worker delivery, not primary.
        let weeks = weekly_outcomes(rows.iter(), after(12));
        assert_eq!(
            weeks[0].primary_delivery,
            Some(PrimaryDeliveryOutcome {
                requests: 3,
                still_queued_over_5m: 1,
                slow_claims: 1,
                created_to_claim: Some(DeliveryPercentiles {
                    samples: 2,
                    p50_ms: 120_000,
                    p95_ms: 540_000,
                }),
            })
        );
        assert_eq!(weeks[0].worker_delivery.as_ref().unwrap().requests, 1);
        assert!(weeks[1].primary_delivery.is_none());
        let legacy: WeeklyOutcome = serde_json::from_value(serde_json::json!({
            "since": "2026-12-01", "requests": 0, "replied": 0, "expired": 0, "open": 0,
            "reply_overdue": 0, "wake_unsubmitted": 0, "other_interruptions": 0,
            "primary_delivery": {}
        }))
        .unwrap();
        assert_eq!(
            legacy.primary_delivery,
            Some(PrimaryDeliveryOutcome::default())
        );
    }

    #[tokio::test]
    async fn expiry_summary_omits_oversized_imported_ids_and_bounds_escaped_ids() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut request = store
            .create(
                participant("a"),
                participant("b"),
                NewRequest {
                    body: "hello".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        request.id = "x".repeat(1_000_000);
        let summary = ExpireSummary::from_requests(std::slice::from_ref(&request));
        assert_eq!(summary.total, 1);
        assert!(summary.requests.is_empty());
        assert!(summary.truncated);
        request.id = "\u{0000}".repeat(128);
        request.from.alias = Some("한".repeat(1000));
        request.to.alias = Some("x".repeat(1000));
        let requests = vec![request; 1000];
        let summary = ExpireSummary::from_requests(&requests);
        assert_eq!(summary.total, 1000);
        assert_eq!(summary.requests.len(), 100);
        assert_eq!(summary.requests[0].from.chars().count(), 64);
        assert_eq!(summary.requests[0].to.chars().count(), 64);
        assert_eq!(
            summary.requests[0].created_at,
            requests[0].created_at.date().to_string()
        );
        assert!(serde_json::to_vec(&summary).unwrap().len() < 150_000);
    }

    /// Three two-day-old quiet notices to one recipient binding.
    async fn seed_quiet_rows(store: &CollaborationStore) -> Vec<CollaborationRequest> {
        let mut rows = Vec::new();
        for _ in 0..3 {
            let mut row = store
                .create(
                    participant("sender"),
                    participant("secret-session"),
                    NewRequest {
                        kind: RequestKind::Notice,
                        expects_reply: false,
                        body: "quiet".into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            row.created_at -= time::Duration::days(2);
            rows.push(row);
        }
        store.put_rows_for_test(&rows).await;
        rows
    }

    #[tokio::test]
    async fn quiet_recipient_key_is_opaque_and_follows_the_binding_only() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let rows = seed_quiet_rows(&store).await;

        assert!(ExpireSummary::from_requests(&rows).requests[0]
            .recipient_key
            .is_none());
        let summary = ExpireSummary::from_requests_keyed(&rows);
        let key = summary.requests[0].recipient_key.clone().unwrap();
        assert!(valid_recipient_key(&key));
        assert!(summary
            .requests
            .iter()
            .all(|s| s.recipient_key.as_deref() == Some(key.as_str())));
        assert!(!serde_json::to_string(&summary.requests[0].recipient_key)
            .unwrap()
            .contains("secret-session"));
        // Display-only state does not move the key; the binding does.
        let mut moved = rows[0].to.clone();
        moved.state = AgentState::Working;
        moved.alias = Some("renamed".into());
        assert_eq!(quiet_recipient_key(&moved), key);
        moved.room.window_id = "@2".into();
        assert_ne!(quiet_recipient_key(&moved), key);
        let legacy: ExpireSample = serde_json::from_value(serde_json::json!({
            "id": "x", "kind": "notice", "from": "a", "to": "b", "created_at": "2026-12-01"
        }))
        .unwrap();
        assert!(legacy.recipient_key.is_none());
        assert!(!serde_json::to_string(&legacy)
            .unwrap()
            .contains("recipient_key"));
    }

    #[tokio::test]
    async fn quiet_group_expiry_is_exact_all_or_nothing_and_fenced_by_recipient_key() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let rows = seed_quiet_rows(&store).await;
        let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
        let status = |id: &str| {
            let store = &store;
            let id = id.to_string();
            async move { store.row_for_test(&id).await.unwrap().status }
        };
        let key = ExpireSummary::from_requests_keyed(&rows).requests[0]
            .recipient_key
            .clone()
            .unwrap();

        let day = 86_400;
        let too_many: Vec<String> = (0..101).map(|i| format!("id-{i}")).collect();
        let upper = key.to_uppercase();
        for (age, bad_key, bad_ids) in [
            (0, key.as_str(), &ids[..1]),
            (day, "", &ids[..1]),
            (day, " ", &ids[..1]),
            (day, &key[..20], &ids[..1]),
            (day, upper.as_str(), &ids[..1]),
            (day, key.as_str(), &[][..]),
            (day, key.as_str(), &too_many[..]),
            (day, key.as_str(), &[ids[0].clone(), ids[0].clone()][..]),
            (day, key.as_str(), &[ids[0].clone(), " ".into()][..]),
            (day, key.as_str(), &[ids[0].clone(), "missing".into()][..]),
            // Strict age: rows are two days old.
            (3 * day, key.as_str(), &ids[..1]),
        ] {
            assert!(store
                .expire_quiet_group(age, bad_key, bad_ids)
                .await
                .is_err());
        }
        assert_eq!(status(&ids[0]).await, RequestStatus::Queued);

        // Rebind after the preview refuses the whole group.
        let mut rebound = store.row_for_test(&ids[1]).await.unwrap();
        rebound.to.agent_session_id = "successor".into();
        store.put_rows_for_test(&[rebound]).await;
        assert!(store
            .expire_quiet_group(day, &key, &ids[..2])
            .await
            .is_err());
        assert_eq!(status(&ids[0]).await, RequestStatus::Queued);

        let expired = store
            .expire_quiet_group(day, &key, &[ids[0].clone(), ids[2].clone()])
            .await
            .unwrap();
        assert_eq!(expired.len(), 2);
        assert_eq!(status(&ids[0]).await, RequestStatus::Expired);
        assert_eq!(status(&ids[2]).await, RequestStatus::Expired);
        assert_eq!(status(&ids[1]).await, RequestStatus::Queued, "rebound row");
        assert!(matches!(
            store.expire_quiet_group(day, &key, &ids[..1]).await,
            Err(CollaborationError::AlreadyTerminal(_))
        ));

        // A non-quiet request to the same binding is never eligible.
        let mut question = store
            .create(
                participant("sender"),
                participant("secret-session"),
                NewRequest {
                    body: "loud".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        question.created_at -= time::Duration::days(2);
        store
            .put_rows_for_test(std::slice::from_ref(&question))
            .await;
        assert!(store
            .expire_quiet_group(day, &key, std::slice::from_ref(&question.id))
            .await
            .is_err());
        assert_eq!(status(&question.id).await, RequestStatus::Queued);
    }

    #[tokio::test]
    async fn health_counts_originals_not_recovery_copies_without_reading_or_mutating_bodies() {
        let store = CollaborationStore::in_memory(CollaborationOptions {
            max_message_bytes: 100_000,
            ..Default::default()
        });
        for index in 0..6 {
            let mut parent = store
                .create(
                    participant("a"),
                    participant("b"),
                    NewRequest {
                        body: format!("PRIVATE {}", "x".repeat(50_000)),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            parent.status = if index == 5 {
                RequestStatus::Completed
            } else {
                RequestStatus::Claimed
            };
            parent.interruption = Some(PeerInterruption {
                request_id: parent.id.clone(),
                reason: if index == 4 {
                    "stopped"
                } else {
                    "binding_unavailable"
                }
                .into(),
                active: true,
                observed_at: parent.created_at,
                reset_at: None,
                action_request_id: Some(format!("action-{index}")),
                decision: None,
                healthy_since: None,
                reason_since: None,
            });
            let mut action = parent.clone();
            action.id = format!("action-{index}");
            action.parent_request_id = Some(parent.id.clone());
            // Every daemon service mark `recovery::recovery_action` writes.
            action.from = Participant::console(parent.from.room.clone());
            action.from.console = false;
            action.from.agent_kind = crate::AgentKind::Task;
            action.from.agent_session_id = "tend:peer-recovery".into();
            action.from.pane = "tend-recovery".into();
            action.from.alias = Some("Tend recovery".into());
            action.to = Participant::console(parent.from.room.clone());
            action.initiator = None;
            action.provenance = None;
            action.kind = RequestKind::Question;
            action.work_mode = crate::collaboration::WorkMode::ReadOnly;
            action.human_action = Some(HumanAction::Choice);
            action.system_ask = Some(crate::collaboration::system_asks::SystemAskState {
                subject_session: parent.to.agent_session_id.clone(),
                ..Default::default()
            });
            action.status = if index < 3 {
                RequestStatus::Queued
            } else {
                RequestStatus::Completed
            };
            let mut rows = store.requests.write().await;
            rows.insert(parent.id.clone(), parent);
            rows.insert(action.id.clone(), action);
        }
        let before = store.requests.read().await.clone();
        let changes = store.subscribe();
        let health = store.health().await.unwrap();
        assert_eq!(health.interrupted_requests, 5);
        assert_eq!(health.binding_unavailable, 4);
        assert_eq!(health.pending_recovery_decisions, 3);
        // The three queued actions are open; the completed parent and every
        // mirrored action row are outside the lifecycle counts.
        let recovery = health.recovery_actions.unwrap();
        assert_eq!(recovery.open, 3);
        assert_eq!(recovery.total(), health.interrupted_requests);
        assert_eq!(health.example_request_ids.len(), 3);
        let serialized = serde_json::to_string(&health).unwrap();
        assert!(!serialized.contains("PRIVATE"));
        assert!(serialized.len() < 1500);
        assert_eq!(*store.requests.read().await, before);
        assert!(!changes.has_changed().unwrap());
    }

    #[tokio::test]
    async fn health_reports_long_claimed_agent_requests_apart_from_interruptions() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let old = OffsetDateTime::now_utc() - time::Duration::days(2);
        let mut stale_ids = Vec::new();
        for index in 0..11 {
            let mut request = store
                .create(
                    participant("a"),
                    participant("b"),
                    NewRequest {
                        body: format!("PRIVATE claimed-{index}"),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            request.status = RequestStatus::Claimed;
            request.created_at = old - time::Duration::minutes(index);
            request.claimed_at = Some(old);
            match index {
                0 => {
                    request.from = Participant::console(request.from.room.clone());
                    stale_ids.push((request.created_at, request.id.clone()));
                }
                // Claimed recently even though sent long ago.
                4 => request.claimed_at = Some(OffsetDateTime::now_utc()),
                // Legacy row without a recorded claim time.
                5 => request.claimed_at = None,
                // Already reported as an interruption.
                6 => {
                    request.interruption = Some(PeerInterruption {
                        request_id: request.id.clone(),
                        reason: "reply_overdue".into(),
                        active: true,
                        observed_at: old,
                        reset_at: None,
                        action_request_id: None,
                        decision: None,
                        healthy_since: None,
                        reason_since: None,
                    });
                }
                // A person's question.
                7 => {
                    request.kind = RequestKind::Question;
                    request.human_action = Some(HumanAction::Choice);
                    request.to = Participant::console(request.from.room.clone());
                }
                // Tend's own service request.
                8 => request.from.agent_session_id = "tend:peer-recovery".into(),
                // A notice owes no reply.
                9 => {
                    request.kind = RequestKind::Notice;
                    request.expects_reply = false;
                }
                // Finished requests are not stale claims.
                10 => request.status = RequestStatus::Completed,
                _ => stale_ids.push((request.created_at, request.id.clone())),
            }
            store
                .requests
                .write()
                .await
                .insert(request.id.clone(), request);
        }
        let before = store.requests.read().await.clone();
        let changes = store.subscribe();
        let health = store.health().await.unwrap();
        assert_eq!(health.stale_claimed, 4);
        assert_eq!(health.interrupted_requests, 1);
        stale_ids.sort_unstable();
        let expected: Vec<_> = stale_ids.into_iter().take(3).map(|(_, id)| id).collect();
        assert_eq!(health.example_stale_claimed_ids, expected);
        let serialized = serde_json::to_string(&health).unwrap();
        assert!(!serialized.contains("PRIVATE"));
        assert_eq!(*store.requests.read().await, before);
        assert!(!changes.has_changed().unwrap());
        // Older clients and daemons see the same wire shape when nothing is stale.
        let empty = serde_json::to_value(CollaborationHealth::default()).unwrap();
        assert!(empty.get("stale_claimed").is_none());
        assert!(empty.get("example_stale_claimed_ids").is_none());
        let legacy: CollaborationHealth = serde_json::from_value(serde_json::json!({
            "interrupted_requests": 0, "binding_unavailable": 0,
            "pending_recovery_decisions": 0, "example_request_ids": [],
            "stale_queued": 0, "stale_quiet_notices": 0, "example_quiet_notice_ids": []
        }))
        .unwrap();
        assert_eq!(legacy.stale_claimed, 0);
    }

    #[tokio::test]
    async fn health_flags_requests_waiting_on_an_unregistered_pane_early() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let now = OffsetDateTime::now_utc();
        let mut expected = Vec::new();
        for index in 0..7 {
            let mut request = store
                .create(
                    participant("a"),
                    participant("b"),
                    NewRequest {
                        body: format!("PRIVATE pending-{index}"),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            request.to.agent_session_id =
                format!("{}default:%{index}", super::super::PENDING_SESSION_PREFIX);
            request.created_at = now - time::Duration::minutes(10 + index);
            match index {
                // Too recent for an early warning.
                1 => request.created_at = now - time::Duration::minutes(2),
                // Already claimed by the session that registered there.
                2 => request.status = RequestStatus::Claimed,
                // A registered recipient is not awaiting registration.
                3 => request.to.agent_session_id = "registered".into(),
                // A launch placeholder counts too, and so does one past 24h.
                4 => {
                    request.to.agent_session_id = "pending-launch:l1".into();
                    request.created_at = now - time::Duration::days(2);
                    expected.push((request.created_at, request.id.clone()));
                }
                // Delivery began, then the launch closed: an interruption,
                // neither awaiting registration nor ordinary queued cleanup.
                6 => {
                    request.to.agent_session_id = "pending-launch:l2".into();
                    request.created_at = now - time::Duration::days(2);
                    request.interruption = Some(PeerInterruption {
                        request_id: request.id.clone(),
                        reason: "worker_launch_closed".into(),
                        active: true,
                        observed_at: now,
                        reset_at: None,
                        action_request_id: None,
                        decision: None,
                        healthy_since: None,
                        reason_since: None,
                    });
                }
                _ => expected.push((request.created_at, request.id.clone())),
            }
            store
                .requests
                .write()
                .await
                .insert(request.id.clone(), request);
        }
        let before = store.requests.read().await.clone();
        let health = store.health().await.unwrap();
        assert_eq!(health.awaiting_registration, 3);
        expected.sort_unstable();
        let expected: Vec<_> = expected.into_iter().take(3).map(|(_, id)| id).collect();
        assert_eq!(health.example_awaiting_registration_ids, expected);
        // Separate from the 24h backlog, which sees only the 2-day-old one.
        assert_eq!(health.stale_queued, 1);
        assert_eq!(health.interrupted_requests, 1);
        assert_eq!(health.binding_unavailable, 0);
        let serialized = serde_json::to_string(&health).unwrap();
        assert!(!serialized.contains("PRIVATE"));
        assert_eq!(*store.requests.read().await, before);
        let empty = serde_json::to_value(CollaborationHealth::default()).unwrap();
        assert!(empty.get("awaiting_registration").is_none());
        assert!(empty.get("example_awaiting_registration_ids").is_none());
    }

    #[tokio::test]
    async fn selective_expiry_rechecks_id_age_delivery_claim_and_notice_intent() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut ids = Vec::new();
        for index in 0..9 {
            let mut request = store
                .create(
                    participant("a"),
                    participant("b"),
                    NewRequest {
                        kind: RequestKind::Notice,
                        expects_reply: false,
                        body: format!("notice-{index}"),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            request.created_at -= time::Duration::days(2);
            match index {
                2 => request.notified_at = Some(OffsetDateTime::now_utc()),
                3 => request.notify = Some(true),
                4 => {
                    request.kind = RequestKind::Task;
                    request.expects_reply = true;
                }
                5 => request.status = RequestStatus::Claimed,
                6 => request.created_at = OffsetDateTime::now_utc(),
                7 => request.wake_delivery = Some(super::super::WakeDeliveryState::Prepared),
                8 => {
                    request.kind = RequestKind::Question;
                    request.expects_reply = true;
                    request.human_action = Some(HumanAction::Choice);
                    request.to.console = true;
                }
                _ => (),
            }
            ids.push(request.id.clone());
            store
                .requests
                .write()
                .await
                .insert(request.id.clone(), request);
        }
        assert_eq!(store.health().await.unwrap().stale_quiet_notices, 2);
        let cutoff = OffsetDateTime::now_utc() - time::Duration::days(1);
        let before = store.requests.read().await.clone();
        let preview = store
            .expire_queued_filtered(cutoff, true, true, Some(&ids[0]))
            .await
            .unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].id, ids[0]);
        assert_eq!(*store.requests.read().await, before);
        let expired = store
            .expire_queued_filtered(cutoff, false, true, Some(&ids[0]))
            .await
            .unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].status, RequestStatus::Expired);
        // The preview is not a reservation: a concurrent claim wins.
        store
            .requests
            .write()
            .await
            .get_mut(&ids[1])
            .unwrap()
            .status = RequestStatus::Claimed;
        assert!(store
            .expire_queued_filtered(cutoff, false, true, None)
            .await
            .unwrap()
            .is_empty());
        let rows = store.requests.read().await;
        for id in &ids[2..] {
            assert_eq!(rows[id], before[id]);
        }
        drop(rows);
        let broad = store.expire_queued_before(cutoff, false).await.unwrap();
        assert!(
            !broad.iter().any(|r| r.id == ids[8]),
            "human decisions must survive legacy bulk expiry too"
        );
        assert_eq!(
            store.requests.read().await[&ids[8]].status,
            RequestStatus::Queued
        );
    }

    #[tokio::test]
    async fn weekly_outcomes_count_agent_requests_by_ending_and_interruption_reason() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut ids = Vec::new();
        for body in [
            "replied",
            "expired",
            "overdue",
            "unsubmitted",
            "old",
            "cancelled",
        ] {
            ids.push(
                store
                    .create(
                        participant("a"),
                        participant("b"),
                        NewRequest {
                            body: body.into(),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
                    .id,
            );
        }
        let notice = store
            .create(
                participant("a"),
                participant("b"),
                NewRequest {
                    kind: RequestKind::Notice,
                    expects_reply: false,
                    body: "fyi".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let now = OffsetDateTime::now_utc();
        {
            let mut requests = store.requests.write().await;
            let interruption = |reason: &str| PeerInterruption {
                request_id: String::new(),
                reason: reason.into(),
                active: false,
                observed_at: now,
                reset_at: None,
                action_request_id: None,
                decision: None,
                healthy_since: None,
                reason_since: None,
            };
            requests.get_mut(&ids[0]).unwrap().reply =
                Some(crate::collaboration::CollaborationReply {
                    submission: None,
                    operator_approval: None,
                    status: RequestStatus::Completed,
                    body: "ok".into(),
                    artifacts: vec![],
                    at: now,
                    report: None,
                });
            requests.get_mut(&ids[1]).unwrap().status = RequestStatus::Expired;
            requests.get_mut(&ids[2]).unwrap().interruption = Some(interruption("reply_overdue"));
            requests.get_mut(&ids[3]).unwrap().interruption =
                Some(interruption("wake_unsubmitted"));
            requests.get_mut(&ids[4]).unwrap().created_at = now - time::Duration::days(8);
            requests.get_mut(&ids[5]).unwrap().status = RequestStatus::Cancelled;
        }
        // A person's console request to an agent is not agent traffic.
        store
            .create(
                Participant::console(participant("a").room.clone()),
                participant("b"),
                NewRequest {
                    body: "from the console".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let health = store.health().await.unwrap();
        let this_week = &health.weekly_outcomes[0];
        assert_eq!(
            this_week.requests, 5,
            "the notice, the console request and last week's request are elsewhere"
        );
        assert_eq!(this_week.cancelled, 1);
        assert_eq!(this_week.replied, 1);
        assert_eq!(this_week.expired, 1);
        assert_eq!(this_week.open, 2);
        assert_eq!(this_week.reply_overdue, 1);
        assert_eq!(this_week.wake_unsubmitted, 1);
        assert_eq!(health.weekly_outcomes[1].requests, 1);
        assert_eq!(health.weekly_outcomes.len(), 4);
        let _ = notice;
    }
}
