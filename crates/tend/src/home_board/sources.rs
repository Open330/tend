//! Where the board's inputs come from in tendd: the daemon stores the IPC
//! handlers read (`pipeline_runs`, `automation_list`, `swap_health`,
//! `work_backlog`, review records), gathered once per board read.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;

use super::{BoardHost, BoardInput};

const SWAP_HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
/// Swap readiness is asked at most once a minute (the Mac's cadence), which
/// bounds how often a health check starts (one stuck longer than a minute
/// can still overlap the next).
const SWAP_READY_REUSE: Duration = Duration::from_secs(60);
/// How long one built board is served to every reader: several tabs (and
/// the apps) polling at once build it once.
pub const BOARD_REUSE: Duration = Duration::from_secs(2);

type Cached<T> = Arc<Mutex<Option<(Instant, T)>>>;

/// Per host alias, the people each external card waiting there is for (see
/// `dashboard::decisions::ExternalAudiences`).
pub type ExternalAudiences = Vec<(String, Vec<Vec<String>>)>;

/// The daemon's stores the board reads besides agents and decisions.
#[derive(Clone, Default)]
pub struct HomeSources {
    pub pipeline_runs: Option<Arc<crate::pipeline_run::PipelineRunStore>>,
    pub automation: Option<Arc<crate::automation::AutomationStore>>,
    pub swap: Option<Arc<dyn crate::swap_api::SwapJobs>>,
    pub work_store: Option<crate::dashboard::work_store::SharedWorkStore>,
    schedule: Option<Arc<crate::work_queue::WorkQueueStore>>,
    swap_ready: Cached<Option<bool>>,
    /// The last board built and when.
    pub last_board: Cached<Value>,
    /// The last board built for paired devices (without external cards) and
    /// the sections their external counts are taken from, and when: devices
    /// polling at once build it once, as the operator's readers do. The
    /// audiences are per host, one list of people per external card.
    pub(crate) last_device_board: Cached<(Value, ExternalAudiences)>,
    #[cfg(feature = "dashboard")]
    later: super::later::Store,
    #[cfg(feature = "dashboard")]
    pub(crate) people: crate::dashboard::turn_people::Store,
    /// Serializes Dismiss seen from its board read to its write, so an
    /// older read never prunes or overwrites a newer dismissal.
    #[cfg(feature = "dashboard")]
    pub(crate) dismiss_lock: Arc<Mutex<()>>,
}

impl HomeSources {
    #[must_use]
    pub fn new(
        pipeline_runs: Option<Arc<crate::pipeline_run::PipelineRunStore>>,
        automation: Option<Arc<crate::automation::AutomationStore>>,
        swap: Option<Arc<dyn crate::swap_api::SwapJobs>>,
        work_store: Option<crate::dashboard::work_store::SharedWorkStore>,
    ) -> Self {
        Self {
            pipeline_runs,
            automation,
            swap,
            work_store,
            ..Self::default()
        }
    }
}

impl HomeSources {
    /// Forget the boards kept for reuse: after a write the next read builds
    /// them again.
    pub async fn forget_boards(&self) {
        *self.last_board.lock().await = None;
        *self.last_device_board.lock().await = None;
    }

    /// Forget only the board kept for paired devices (after a decision; the
    /// operator's board keeps its reuse window as before).
    pub async fn forget_device_board(&self) {
        *self.last_device_board.lock().await = None;
    }
}

#[cfg(feature = "dashboard")]
impl HomeSources {
    #[must_use]
    pub fn with_schedule(mut self, queue: Arc<crate::work_queue::WorkQueueStore>) -> Self {
        self.schedule = Some(queue);
        self
    }

    #[must_use]
    pub fn with_stale_after_days(mut self, days: std::num::NonZeroU32) -> Self {
        self.later.stale_after = Some(time::Duration::days(i64::from(days.get())));
        self
    }

    /// Configure operator triage persistence in the daemon's own data directory.
    pub fn with_later_store(mut self, path: Option<std::path::PathBuf>) -> Result<Self, String> {
        self.people = crate::dashboard::turn_people::Store::open(
            path.as_ref().map(|p| p.with_extension("people.json")),
        )?;
        let stale_after = self.later.stale_after;
        self.later = super::later::Store::open(path)?;
        self.later.stale_after = stale_after;
        Ok(self)
    }

    pub(crate) async fn operator_board(
        &self,
        board: Value,
        actor: &str,
        decide_only: bool,
        person: Option<&str>,
    ) -> Value {
        self.later.apply(board, actor, decide_only, person).await
    }

    /// Whether [`Self::operator_board`] could change `actor`'s marks on any
    /// board ([`super::later::Store::needs_evaluation`]). False means an
    /// evaluation would write nothing, so a reader may skip building the
    /// board for it.
    pub(crate) async fn snoozes_need_evaluation(&self, actor: &str) -> bool {
        self.later.needs_evaluation(actor).await
    }

    pub(crate) async fn suggested_older(&self, actor: &str) -> bool {
        self.later.suggested_older(actor).await
    }
    pub(crate) async fn claim_older_suggestion(&self, actor: &str) -> Result<bool, String> {
        self.later.claim_older_suggestion(actor).await
    }

    /// A paired device's projection: like [`Self::operator_board`], but it
    /// writes nothing (its board leaves external cards out).
    pub(crate) async fn device_view(
        &self,
        board: Value,
        actor: &str,
        decide_only: bool,
        person: Option<&str>,
    ) -> Value {
        self.later.view(board, actor, decide_only, person).await
    }

    pub(crate) async fn preview_turn(&self, board: Value, actor: &str) -> Value {
        self.later.preview(board, actor).await
    }

    pub(crate) async fn snooze(
        &self,
        board: &Value,
        actor: &str,
        cards: Vec<super::triage::Target>,
        raw: &Value,
        device: bool,
    ) -> Result<Vec<super::triage::Receipt>, String> {
        self.later.snooze(board, actor, cards, raw, device).await
    }

    /// Dismiss seen on this projected board: preview, dismiss or undo.
    pub(crate) async fn dismiss_seen(
        &self,
        board: &Value,
        agents: Option<&[crate::state::Agent]>,
        actor: &str,
        listed_only: bool,
        request: super::dismiss::Request,
    ) -> Result<super::dismiss::Outcome, String> {
        use super::dismiss::Request;
        let rows = super::later::seen_rows(board, agents, listed_only);
        let current = super::later::seen_current(board, agents);
        match request {
            Request::Preview => Ok(super::later::seen_preview(&rows, listed_only)),
            Request::Dismiss { targets } => {
                self.later
                    .dismiss_seen(actor, &rows, current, targets, listed_only)
                    .await
            }
            Request::Undo { batch } => {
                self.later
                    .undo_seen(actor, current, &batch, listed_only)
                    .await
            }
        }
    }

    /// [`super::later::Store::retitle_seen_for_test`].
    #[cfg(test)]
    pub(crate) async fn retitle_seen_for_test(&self, actor: &str, title: &str) {
        self.later.retitle_seen_for_test(actor, title).await;
    }

    /// [`super::later::Store::later_for_test`].
    #[cfg(test)]
    pub(crate) async fn later_for_test(&self, actor: &str, authority: &str, revision: &str) {
        self.later.later_for_test(actor, authority, revision).await;
    }

    pub(crate) async fn record_later(
        &self,
        board: &Value,
        actor: &str,
        request: super::LaterRequest,
        decide_only: bool,
    ) -> Result<(), String> {
        self.later.record(board, actor, request, decide_only).await
    }
}

impl std::fmt::Debug for HomeSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HomeSources")
            .field("pipeline_runs", &self.pipeline_runs.is_some())
            .field("automation", &self.automation.is_some())
            .field("swap", &self.swap.is_some())
            .field("work_store", &self.work_store.is_some())
            .finish_non_exhaustive()
    }
}

impl HomeSources {
    /// Everything the board needs besides the reviewed marks, read now.
    pub async fn gather(&self, hosts: Vec<BoardHost>, decisions: Vec<Value>) -> BoardInput {
        self.gather_for(hosts, decisions, false).await
    }

    /// [`Self::gather`] for a paired device's board (`device`): every text a
    /// line of the board is derived from is classified whole first, so one
    /// of tend's external wake prompts never reaches a device as its first
    /// line ([`super::hide_external_wakes`]).
    pub async fn gather_for(
        &self,
        hosts: Vec<BoardHost>,
        decisions: Vec<Value>,
        device: bool,
    ) -> BoardInput {
        let mut inputs = self.gather_each(vec![(hosts, decisions, device)]).await;
        inputs.pop().expect("one input per host set")
    }

    /// [`Self::gather_for`] once per set (`hosts`, `decisions`, `device`),
    /// every set read from the same reads of this host's stores, so boards
    /// built from them describe one snapshot. The project roots are observed
    /// on the first set's local host and given to every set's.
    pub async fn gather_each(
        &self,
        sets: Vec<(Vec<BoardHost>, Vec<Value>, bool)>,
    ) -> Vec<BoardInput> {
        let now = time::OffsetDateTime::now_utc();
        let runs: Vec<Value> = match &self.pipeline_runs {
            Some(store) => store
                .list()
                .await
                .iter()
                .filter_map(|run| serde_json::to_value(run).ok())
                .collect(),
            None => Vec::new(),
        };
        let automation = match &self.automation {
            Some(store) => serde_json::to_value(store.views(now).await).ok(),
            None => None,
        };
        let records = match &self.work_store {
            Some(store) => {
                let mut records = store.lock().await.records();
                crate::work::sort_backlog(&mut records);
                Some(records)
            }
            None => None,
        };
        let schedule = match &self.schedule {
            Some(store) => Some(store.snapshot(false).await),
            None => None,
        };
        let mut sets = sets;
        let mut observed = None;
        if let Some(local) = sets
            .first_mut()
            .and_then(|(hosts, _, _)| hosts.iter_mut().find(|host| host.local))
        {
            let paths = local
                .agents
                .iter()
                .filter_map(|a| super::non_empty(a, "cwd"))
                .chain(
                    local
                        .panes
                        .iter()
                        .filter_map(|p| super::non_empty(p, "current_path")),
                )
                .chain(
                    runs.iter()
                        .filter(|run| run["identity"]["workspace_id"] == "")
                        .filter_map(|run| super::non_empty(run, "cwd")),
                )
                .map(str::to_owned)
                .collect::<Vec<_>>();
            observed = Some(super::ProjectObservation {
                roots: tokio::task::spawn_blocking(|| super::checkout_roots(paths))
                    .await
                    .unwrap_or_default(),
                backlog: records.as_deref().map(super::backlog_events),
                scheduled: schedule.as_ref().and_then(super::scheduled_events),
            });
        }
        let backlog = records
            .iter()
            .flatten()
            .filter_map(|record| serde_json::to_value(record).ok())
            .collect();
        let backlog: Vec<Value> = backlog;
        let swap_ready = self.swap_ready().await;
        sets.into_iter()
            .map(|(mut hosts, decisions, device)| {
                if let (Some(observed), Some(local)) =
                    (&observed, hosts.iter_mut().find(|host| host.local))
                {
                    local.projects = observed.clone();
                }
                let mut input = BoardInput {
                    hosts,
                    runs: runs.clone(),
                    decisions,
                    automation: automation.clone(),
                    swap_ready,
                    reviewed: None,
                    backlog: backlog.clone(),
                    scheduled: Self::scheduled(schedule.clone(), device),
                    now: Some(now),
                };
                if device {
                    super::hide_external_wakes(&mut input);
                }
                input
            })
            .collect()
    }

    fn scheduled(snapshot: Option<crate::work_queue::QueueSnapshot>, device: bool) -> Vec<Value> {
        use crate::work_queue::{QueueState, QueueTarget};
        use serde_json::json;

        snapshot.into_iter().flat_map(|queue| queue.items).map(|view| {
            let item = view.item;
            let title = item.title.as_deref().map(str::trim).filter(|title| !title.is_empty())
                .or_else(|| item.prompt.lines().map(str::trim).find(|line| !line.is_empty()))
                .unwrap_or(&item.id);
            // A device's title from an external wake prompt (classified on
            // the whole prompt, before its first line is taken) is generic.
            let title = if device
                && (crate::collaboration::holds_external_wake(&item.prompt)
                    || item.title.as_deref().is_some_and(crate::collaboration::holds_external_wake))
            {
                crate::collaboration::redact::PLACEHOLDER
            } else {
                title
            };
            let title = crate::collaboration::redact::cut_chars(title, 160).unwrap_or(title);
            let (state, project) = match &item.target {
                QueueTarget::NewWork { request } => ("starting", request.workspace.as_deref()),
                QueueTarget::Work { identity, .. } => ("sending", Some(identity.workspace_id.as_str())),
                QueueTarget::Agent { .. } => ("sending", None),
            };
            let state = match item.state {
                QueueState::Waiting => "waiting",
                QueueState::Uncertain { .. } => "uncertain",
                _ => state,
            };
            json!({"id": item.id, "title": title, "state": state, "wait": view.wait, "project": project})
        }).collect()
    }

    async fn swap_ready(&self) -> Option<bool> {
        let swap = self.swap.clone()?;
        let mut cached = self.swap_ready.lock().await;
        if let Some((at, ready)) = *cached {
            if at.elapsed() < SWAP_READY_REUSE {
                return ready;
            }
        }
        let check = tokio::task::spawn_blocking(move || swap.health());
        let ready = match tokio::time::timeout(SWAP_HEALTH_TIMEOUT, check).await {
            Ok(Ok(health)) => serde_json::to_value(&health).ok().and_then(|v| {
                v.get("readiness")
                    .and_then(Value::as_str)
                    .map(|r| r == "ready")
            }),
            _ => None,
        };
        *cached = Some((Instant::now(), ready));
        ready
    }
}

/// Home's reviewed marks for exactly these keys (the board's finished
/// units), however many other review records exist; `None` when the store
/// cannot be read.
pub async fn accepted(
    reviews: &crate::review::ReviewStore,
    keys: Vec<String>,
) -> Option<HashSet<String>> {
    reviews.accepted_keys(keys).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A queued item's 160-character title never ends inside an external
    /// endpoint's generated id.
    #[test]
    fn a_scheduled_title_never_splits_an_external_id() {
        use crate::work_queue::{
            QueueActor, QueueItem, QueueItemView, QueueSnapshot, QueueState, QueueTarget,
        };
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
        let now = time::OffsetDateTime::now_utc();
        let item = QueueItem {
            id: "q-1".into(),
            revision: 1,
            title: Some(format!("{} {participant} done", "w".repeat(160 - 13))),
            prompt: "go".into(),
            target: QueueTarget::Agent {
                session_id: "s1".into(),
                label: None,
            },
            created_by: QueueActor::Operator,
            created_at: now,
            updated_at: now,
            state: QueueState::Waiting,
            missing_since: None,
            retry: crate::work_queue::RetryState::default(),
        };
        let snapshot = QueueSnapshot {
            items: vec![QueueItemView {
                item,
                position: Some(0),
                wait: None,
            }],
            revision: 1,
            evaluated_at: None,
            broken: None,
            unsaved: false,
            fences: Vec::new(),
        };
        for device in [false, true] {
            let rows = HomeSources::scheduled(Some(snapshot.clone()), device);
            let title = rows[0]["title"].as_str().unwrap();
            assert!(!title.contains("external_"), "{title}");
            assert!(title.starts_with("www"), "{title}");
        }
    }
}
