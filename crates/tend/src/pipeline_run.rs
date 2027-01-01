//! Durable execution state for declarative Work pipelines.
//!
//! A pane is evidence that an agent process exists; it is not the pipeline
//! state itself. This store keeps the desired graph and one generation-aware
//! state per alias so completion survives pane and daemon restarts without a
//! stale completion opening a new generation's dependency edges.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::fs::OpenOptions;
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Mutex};

use crate::pipeline::DesiredAgent;
use crate::subject_evidence::PaneExit;
use crate::work::WorkIdentity;

pub const PIPELINE_RUN_SCHEMA_VERSION: u8 = 1;
const CLAIM_LEASE_SECONDS: i64 = 15;
/// How old a scan may be and still prove a pane exited. Short, because the
/// pane may have been started again since; room for two 30-second reconcile passes.
const EXIT_SCAN_FRESH: time::Duration = time::Duration::seconds(90);
/// Why an alias whose agent hit a provider error is `failed`.
const AGENT_FAILED: &str = "agent entered a failed state";
/// Nothing said that it failed, and a stop does not prove the task done.
const AGENT_STOPPED: &str = "the agent stopped before it reported done; check its result";
/// As [`AGENT_STOPPED`], for a process that exited with 0.
const AGENT_QUIT: &str = "the agent quit normally without reporting done; check its result";
/// Why an alias recorded before this host last started is `failed`.
const HOST_RESTARTED: &str = "the host restarted after this agent was last seen";
/// How much earlier than the boot a record must be: setting the clock moves
/// the boot time the system reports.
const BOOT_CLOCK_SLACK: time::Duration = time::Duration::minutes(5);

#[cfg(unix)]
const STORE_FILE_MODE: u32 = 0o600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineAliasStatus {
    Pending,
    Running,
    Blocked,
    Done,
    Failed,
}

impl std::fmt::Display for PipelineAliasStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Failed => "failed",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineAliasState {
    pub alias: String,
    pub status: PipelineAliasStatus,
    /// Generation in which this alias most recently changed state.
    pub generation: u64,
    /// Generation accepted by the atomic `done(alias, generation)` event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether this alias still needs the reconciler to launch or re-prompt
    /// it. Kept separate from the five public statuses so a gated pane can
    /// truthfully remain `blocked` without losing the pending restart.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reconcile_pending: bool,
    /// Internal launch reservation. It deliberately does not add another
    /// public status; an abandoned reservation becomes claimable again after
    /// a short lease so daemon/CLI crashes cannot strand the Run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_started_at: Option<OffsetDateTime>,
    /// A completion that files a result record, written before either is
    /// applied so a crash between the two is finished at the next start
    /// (`work_done_record_v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completing: Option<Box<PendingCompletion>>,
    pub updated_at: OffsetDateTime,
}

/// What [`PipelineRunStore::begin_completion`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Began {
    /// Wrote this completion down.
    Created,
    /// The same completion was already written down; left as it was.
    Existing,
}

/// A result record and the completion it belongs to. The record carries its
/// idempotency key, so filing it again returns the item already filed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCompletion {
    pub generation: u64,
    pub record: crate::review::NewReview,
    /// What tendd's own checks found, recorded with the item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<crate::work_verify::Verification>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineRun {
    pub identity: WorkIdentity,
    pub pipeline: String,
    pub desired: Vec<DesiredAgent>,
    pub cwd: PathBuf,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    pub aliases: BTreeMap<String, PipelineAliasState>,
    pub updated_at: OffsetDateTime,
    /// Set on a Work the queue started (a [`is_queue_work_id`] id): until it
    /// is `Released`, only the queue attempt holding it may register or
    /// claim, and nothing else creates or adopts the Work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_lease: Option<QueueLease>,
}

/// Prefix of the Work ids the queue mints (`Q-<SLUG>-<YYYYMMDD>-<12 hex>`).
pub const QUEUE_WORK_PREFIX: &str = "Q-";
/// Hex digits ending a queue Work id.
pub const QUEUE_WORK_SUFFIX_LEN: usize = 12;

/// Whether `work` is in the queue's reserved id namespace. Only the queue
/// brings such a Work into existence, under a [`QueueLease`]; everything
/// else refuses one whose lease is not released.
#[must_use]
pub fn is_queue_work_id(work: &str) -> bool {
    let work = work.trim();
    let Some(rest) = work
        .get(..QUEUE_WORK_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(QUEUE_WORK_PREFIX))
        .map(|_| &work[QUEUE_WORK_PREFIX.len()..])
    else {
        return false;
    };
    let Some((rest, suffix)) = rest.rsplit_once('-') else {
        return false;
    };
    let Some((slug, date)) = rest.rsplit_once('-') else {
        return false;
    };
    !slug.is_empty()
        && date.len() == 8
        && date.bytes().all(|b| b.is_ascii_digit())
        && suffix.len() == QUEUE_WORK_SUFFIX_LEN
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Who owns the launch of a queued Work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueLeaseState {
    /// The holder's launch is under way.
    Launching,
    /// The launch's outcome is unknown; nothing claims or adopts until a
    /// person settles the queue item.
    Suspended,
    /// The queue is done with it: an ordinary Work from here on. Final.
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueLease {
    /// The queue item.
    pub item_id: String,
    /// The attempt that holds it.
    pub holder: String,
    pub state: QueueLeaseState,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

impl PipelineRun {
    /// Report an alias whose pane cannot be running any more by how it ended,
    /// instead of the `running`/`blocked` it was last recorded with. When the
    /// newest scan proves the pane exited, that is `failed` for a non-zero
    /// status or a signal, and `blocked` (a person has to look) for a normal
    /// exit or one the multiplexer does not explain. It is `failed` too when
    /// the record is from before this host started (`booted`), which ended
    /// every multiplexer server, and the scan does not show the pane. For answers
    /// only: the record is not changed, so a pane that runs again, or a scan
    /// that proves nothing, leaves what was recorded.
    pub(crate) fn report_exited_panes(
        &mut self,
        scan: &crate::subject_evidence::PaneScan,
        booted: Option<OffsetDateTime>,
        now: OffsetDateTime,
    ) {
        // A scan from the future was taken before the clock was set back.
        if scan.at > now || now - scan.at > EXIT_SCAN_FRESH {
            return;
        }
        let work = &self.identity.work_id;
        for state in self.aliases.values_mut() {
            if !matches!(
                state.status,
                PipelineAliasStatus::Running | PipelineAliasStatus::Blocked
            ) || state.claim_started_at.is_some()
            {
                continue;
            }
            let Some(pane) = state.pane.as_deref() else {
                continue;
            };
            let exited = self.window_id.as_deref().and_then(|window| {
                scan.pane_exited(pane, window, work, &state.alias, state.updated_at)
            });
            let (status, error) = if let Some(exit) = exited {
                match exit {
                    PaneExit::Unknown => (PipelineAliasStatus::Blocked, AGENT_STOPPED.to_string()),
                    PaneExit::Status(0) => (PipelineAliasStatus::Blocked, AGENT_QUIT.to_string()),
                    PaneExit::Status(code) => (
                        PipelineAliasStatus::Failed,
                        format!("the agent exited with status {code}"),
                    ),
                    PaneExit::Signal(signal) => (
                        PipelineAliasStatus::Failed,
                        format!("the agent was ended by signal {signal}"),
                    ),
                }
            } else if booted.is_some_and(|booted| {
                state.updated_at < booted - BOOT_CLOCK_SLACK
                    && scan.pane_ended_by_boot(pane, work, booted)
            }) {
                (PipelineAliasStatus::Failed, HOST_RESTARTED.to_string())
            } else {
                continue;
            };
            state.status = status;
            state.error = Some(error);
        }
    }

    /// Whether anyone but `holder` is kept out (lease not released).
    #[must_use]
    pub fn leased_against(&self, holder: Option<&str>) -> bool {
        match &self.queue_lease {
            None => is_queue_work_id(&self.identity.work_id),
            Some(lease) => match lease.state {
                QueueLeaseState::Released => false,
                QueueLeaseState::Suspended => true,
                QueueLeaseState::Launching => holder != Some(lease.holder.as_str()),
            },
        }
    }
}

/// Prompt-free projection used by list/watch surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineRunSummary {
    pub pipeline: String,
    pub generation: u64,
    pub aliases: Vec<PipelineAliasSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineAliasSummary {
    pub alias: String,
    pub status: PipelineAliasStatus,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_generation: Option<u64>,
}

impl PipelineRun {
    #[must_use]
    pub fn desired_aliases(&self) -> Vec<String> {
        self.desired
            .iter()
            .map(|agent| agent.alias.clone())
            .collect()
    }

    #[must_use]
    pub fn completion(&self) -> (usize, usize) {
        (
            self.aliases
                .values()
                .filter(|state| state.status == PipelineAliasStatus::Done)
                .count(),
            self.desired.len(),
        )
    }

    #[must_use]
    pub fn has_ready_alias(&self) -> bool {
        let done: BTreeSet<&str> = self
            .aliases
            .values()
            .filter(|state| state.status == PipelineAliasStatus::Done)
            .map(|state| state.alias.as_str())
            .collect();
        let now = OffsetDateTime::now_utc();
        self.desired.iter().any(|agent| {
            self.aliases.get(&agent.alias).is_some_and(|state| {
                claimable(state, now)
                    && agent
                        .after
                        .iter()
                        .all(|dependency| done.contains(dependency.as_str()))
            })
        })
    }

    #[must_use]
    pub fn summary(&self) -> PipelineRunSummary {
        PipelineRunSummary {
            pipeline: self.pipeline.clone(),
            generation: self.generation,
            aliases: self
                .desired
                .iter()
                .filter_map(|agent| self.aliases.get(&agent.alias))
                .map(|state| PipelineAliasSummary {
                    alias: state.alias.clone(),
                    status: state.status,
                    generation: state.generation,
                    completion_generation: state.completion_generation,
                })
                .collect(),
        }
    }
}

/// Live-pane evidence supplied during `work up` reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineAliasObservation {
    pub alias: String,
    pub pane: String,
    pub status: PipelineAliasStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineRunRegistration {
    pub identity: WorkIdentity,
    pub pipeline: String,
    pub desired: Vec<DesiredAgent>,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default)]
    pub observed: Vec<PipelineAliasObservation>,
    /// Explicitly restarted or re-prompted aliases. Their transitive
    /// downstream closure loses completion in the new Run generation.
    #[serde(default)]
    pub invalidate: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineClaim {
    pub identity: WorkIdentity,
    pub pipeline: String,
    pub generation: u64,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    pub agent: DesiredAgent,
    /// Existing pane to re-prompt after an invalidation. `None` means launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
}

/// Daemons that honor `create_new` on `pipeline_register`.
pub const PIPELINE_CREATE_NEW_CAPABILITY: &str = "pipeline_create_new_v1";
/// Prefix of the refusal a new-only `work up` reports when the Work exists.
pub const WORK_EXISTS_PREFIX: &str = "work_exists";
/// Prefix of the refusal for a queue Work the queue still owns.
pub const WORK_RESERVED_PREFIX: &str = "work_reserved";
/// Daemons that keep queue leases on Runs.
pub const PIPELINE_QUEUE_LEASE_CAPABILITY: &str = "pipeline_queue_lease_v1";

#[derive(Debug, thiserror::Error)]
pub enum PipelineRunError {
    #[error("pipeline run {0} was not found")]
    NotFound(String),
    #[error("pipeline alias {alias:?} does not exist in run {run}")]
    UnknownAlias { run: String, alias: String },
    #[error(
        "stale completion for {alias:?}: expected generation is {current}, event generation was {event}"
    )]
    StaleGeneration {
        alias: String,
        current: u64,
        event: u64,
    },
    #[error("invalid pipeline run: {0}")]
    Invalid(String),
    /// A create-new registration found the Work already started.
    #[error(
        "{WORK_EXISTS_PREFIX}: Work {0} already has a Run; a new-only launch does not join it"
    )]
    Exists(String),
    /// A queue Work whose launch the queue still owns.
    #[error("{WORK_RESERVED_PREFIX}: Work {0} is being started by the Work queue (or its start is unsettled); settle it in the queue first")]
    Reserved(String),
    #[error("pipeline Run store I/O: {0}")]
    Io(#[from] std::io::Error),
    /// Clean up holds the Work (`work_hold`); no new Run until it is done.
    #[error("{}", crate::work_hold::HELD)]
    Held(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct PipelineRunFile {
    version: u8,
    runs: Vec<PipelineRun>,
}

#[derive(Debug)]
struct Inner {
    path: Option<PathBuf>,
    runs: BTreeMap<WorkIdentity, PipelineRun>,
    /// Leases taken for queued Works not registered yet. In memory only:
    /// after a restart the queue item is uncertain and must be settled
    /// before its launch can be taken again.
    pending_leases: BTreeMap<WorkIdentity, QueueLease>,
}

/// The Run store held ([`PipelineRunStore::hold`]).
pub struct RunsHeld<'a>(tokio::sync::MutexGuard<'a, Inner>);

impl RunsHeld<'_> {
    /// The current generation of `identity`'s Run, if it has one.
    #[must_use]
    pub fn generation(&self, identity: &WorkIdentity) -> Option<u64> {
        self.0.runs.get(identity).map(|run| run.generation)
    }
}

#[derive(Debug)]
pub struct PipelineRunStore {
    inner: Mutex<Inner>,
    revision: watch::Sender<u64>,
}

/// The durable Runs as they are on disk, for a reader that must not touch
/// the file (no permission fix-up, unlike [`PipelineRunStore::load`]).
/// Missing state reads as no Runs; malformed or unsupported state is an
/// error, so a caller never takes unreadable state for "nothing running".
pub fn read_runs(path: &std::path::Path) -> Result<Vec<PipelineRun>, PipelineRunError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let file: PipelineRunFile = serde_json::from_slice(&bytes).map_err(|error| {
        PipelineRunError::Invalid(format!("cannot parse {}: {error}", path.display()))
    })?;
    if file.version != PIPELINE_RUN_SCHEMA_VERSION {
        return Err(PipelineRunError::Invalid(format!(
            "unsupported schema version {} in {}; expected {}",
            file.version,
            path.display(),
            PIPELINE_RUN_SCHEMA_VERSION
        )));
    }
    Ok(file.runs)
}

impl PipelineRun {
    /// Whether nothing is left to do: every desired alias is Done, and no
    /// alias waits on a restart or holds a launch claim.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.desired.iter().all(|agent| {
            self.aliases.get(&agent.alias).is_some_and(|state| {
                state.status == PipelineAliasStatus::Done
                    && !state.reconcile_pending
                    && state.claim_started_at.is_none()
            })
        }) && self.aliases.values().all(|state| {
            state.status == PipelineAliasStatus::Done
                && !state.reconcile_pending
                && state.claim_started_at.is_none()
        })
    }

    /// The first alias that is not finished, and why, for a message.
    #[must_use]
    pub fn unfinished_alias(&self) -> Option<String> {
        for agent in &self.desired {
            match self.aliases.get(&agent.alias) {
                None => return Some(format!("{}: not started", agent.alias)),
                Some(state) if state.status != PipelineAliasStatus::Done => {
                    return Some(format!("{}: {}", agent.alias, state.status));
                }
                Some(state) if state.reconcile_pending || state.claim_started_at.is_some() => {
                    return Some(format!("{}: restart pending", agent.alias));
                }
                Some(_) => {}
            }
        }
        self.aliases
            .values()
            .find(|state| {
                state.status != PipelineAliasStatus::Done
                    || state.reconcile_pending
                    || state.claim_started_at.is_some()
            })
            .map(|state| format!("{}: {}", state.alias, state.status))
    }
}

impl PipelineRunStore {
    #[must_use]
    pub fn in_memory() -> std::sync::Arc<Self> {
        Self::from_runs(None, BTreeMap::new())
    }

    /// Load durable Runs. Missing state is a first start; malformed or
    /// unsupported state is fatal so tendd never silently replaces known
    /// completion with an empty scheduler.
    pub fn load(path: Option<PathBuf>) -> Result<std::sync::Arc<Self>, PipelineRunError> {
        let Some(path) = path else {
            return Ok(Self::in_memory());
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::from_runs(Some(path), BTreeMap::new()));
            }
            Err(error) => return Err(error.into()),
        };
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(STORE_FILE_MODE))?;
        let file: PipelineRunFile = serde_json::from_slice(&bytes).map_err(|error| {
            PipelineRunError::Invalid(format!("cannot parse {}: {error}", path.display()))
        })?;
        if file.version != PIPELINE_RUN_SCHEMA_VERSION {
            return Err(PipelineRunError::Invalid(format!(
                "unsupported schema version {} in {}; expected {}",
                file.version,
                path.display(),
                PIPELINE_RUN_SCHEMA_VERSION
            )));
        }
        let mut runs = BTreeMap::new();
        for mut run in file.runs {
            // A launch tendd was running when it stopped has an unknown
            // outcome: hold it until the queue item is settled.
            if let Some(lease) = run.queue_lease.as_mut() {
                if lease.state == QueueLeaseState::Launching {
                    lease.state = QueueLeaseState::Suspended;
                }
            } else if is_queue_work_id(&run.identity.work_id) {
                // A Run from before queue leases whose id happens to match
                // the queue's pattern: the queue never owned it, so it
                // stays an ordinary Work.
                run.queue_lease = Some(QueueLease {
                    item_id: String::new(),
                    holder: String::new(),
                    state: QueueLeaseState::Released,
                    at: run.updated_at,
                });
            }
            let identity = run.identity.clone();
            if runs.insert(identity.clone(), run).is_some() {
                return Err(PipelineRunError::Invalid(format!(
                    "duplicate Run identity {} in {}",
                    identity.key(),
                    path.display()
                )));
            }
        }
        Ok(Self::from_runs(Some(path), runs))
    }

    fn from_runs(
        path: Option<PathBuf>,
        runs: BTreeMap<WorkIdentity, PipelineRun>,
    ) -> std::sync::Arc<Self> {
        let (revision, _) = watch::channel(0);
        std::sync::Arc::new(Self {
            inner: Mutex::new(Inner {
                path,
                runs,
                pending_leases: BTreeMap::new(),
            }),
            revision,
        })
    }

    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    pub async fn list(&self) -> Vec<PipelineRun> {
        self.inner.lock().await.runs.values().cloned().collect()
    }

    /// Check scheduling readiness without cloning persisted Run payloads.
    pub async fn has_ready_alias(&self) -> bool {
        self.inner
            .lock()
            .await
            .runs
            .values()
            .any(PipelineRun::has_ready_alias)
    }

    pub async fn get(&self, identity: &WorkIdentity) -> Option<PipelineRun> {
        self.inner.lock().await.runs.get(identity).cloned()
    }

    /// Hold the store while a caller decides on, and records, something a
    /// new registration must not race (an accepted result closing its Work,
    /// `work_accept`): registration waits until the hold is dropped.
    pub async fn hold(&self) -> RunsHeld<'_> {
        RunsHeld(self.inner.lock().await)
    }

    /// Register desired state and reconcile live-pane evidence in one durable
    /// transaction. A graph change starts a fresh generation. Explicit
    /// invalidation resets the named aliases and their downstream closure.
    #[allow(clippy::too_many_lines)] // one lock/commit intentionally covers the full reconciliation transaction
    pub async fn register(
        &self,
        registration: PipelineRunRegistration,
    ) -> Result<PipelineRun, PipelineRunError> {
        self.register_inner(registration, false, None).await
    }

    /// [`Self::register`] for a Work that must be new: refused, with
    /// nothing changed, when the identity already has a Run or the caller
    /// saw panes or a window for it. Checked under the store lock, so of two
    /// launches racing for one identity only one gets past here.
    pub async fn register_new(
        &self,
        registration: PipelineRunRegistration,
        lease: Option<&str>,
    ) -> Result<PipelineRun, PipelineRunError> {
        self.register_inner(registration, true, lease).await
    }

    /// Take the launch of queued Work `identity` for one attempt, before it
    /// starts. Free when nothing has the Work yet; a Run the same item left
    /// suspended is taken over (the person asked to run it again).
    pub async fn acquire_lease(
        &self,
        identity: &WorkIdentity,
        item_id: &str,
        holder: &str,
    ) -> Result<(), PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let now = OffsetDateTime::now_utc();
        let lease = QueueLease {
            item_id: item_id.to_string(),
            holder: holder.to_string(),
            state: QueueLeaseState::Launching,
            at: now,
        };
        if let Some(previous) = inner.runs.get(identity).cloned() {
            let ours = previous.queue_lease.as_ref().is_some_and(|lease| {
                lease.item_id == item_id && lease.state == QueueLeaseState::Suspended
            });
            if !ours {
                return Err(PipelineRunError::Exists(identity.key()));
            }
            let mut run = previous.clone();
            run.queue_lease = Some(lease);
            run.updated_at = now;
            persist_run(&mut inner, run, Some(previous)).await?;
            self.bump_revision();
            return Ok(());
        }
        if inner
            .pending_leases
            .get(identity)
            .is_some_and(|pending| pending.item_id != item_id)
        {
            return Err(PipelineRunError::Exists(identity.key()));
        }
        inner.pending_leases.insert(identity.clone(), lease);
        Ok(())
    }

    /// Settle the lease item `item_id` holds on `identity`: `Released` (an
    /// ordinary Work from now on) or `Suspended` (unknown outcome). A lease
    /// someone else holds is left alone.
    ///
    /// `holder` fences it: given, only that attempt's lease changes, so a
    /// stale settlement never touches a newer attempt's launch.
    pub async fn settle_lease(
        &self,
        identity: &WorkIdentity,
        item_id: &str,
        holder: Option<&str>,
        state: QueueLeaseState,
    ) -> Result<(), PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let held = |lease: &QueueLease| {
            lease.item_id == item_id && holder.is_none_or(|holder| lease.holder == holder)
        };
        if inner.pending_leases.get(identity).is_some_and(held) {
            inner.pending_leases.remove(identity);
        }
        let Some(previous) = inner.runs.get(identity).cloned() else {
            return Ok(());
        };
        let Some(lease) = previous.queue_lease.as_ref() else {
            return Ok(());
        };
        if !held(lease) || lease.state == state || lease.state == QueueLeaseState::Released {
            return Ok(());
        }
        let now = OffsetDateTime::now_utc();
        let mut run = previous.clone();
        if let Some(lease) = run.queue_lease.as_mut() {
            lease.state = state;
            lease.at = now;
        }
        run.updated_at = now;
        persist_run(&mut inner, run, Some(previous)).await?;
        self.bump_revision();
        Ok(())
    }

    /// The lease on queued Work `identity`, registered or still pending.
    pub async fn lease(&self, identity: &WorkIdentity) -> Option<QueueLease> {
        let inner = self.inner.lock().await;
        inner
            .runs
            .get(identity)
            .and_then(|run| run.queue_lease.clone())
            .or_else(|| inner.pending_leases.get(identity).cloned())
    }

    #[allow(clippy::too_many_lines)] // one lock/commit covers lease checks and the full reconciliation
    async fn register_inner(
        &self,
        registration: PipelineRunRegistration,
        create_new: bool,
        holder: Option<&str>,
    ) -> Result<PipelineRun, PipelineRunError> {
        validate_registration(&registration)?;
        let mut inner = self.inner.lock().await;
        if crate::work_hold::is_held(&registration.identity) {
            return Err(PipelineRunError::Held(registration.identity.key()));
        }
        let previous = inner.runs.get(&registration.identity).cloned();
        let queue_work = is_queue_work_id(&registration.identity.work_id);
        // The lease a queue launch registers under: pending (first
        // registration) or already on the Run (taken over).
        let mut new_lease = None;
        if queue_work {
            let pending = inner
                .pending_leases
                .get(&registration.identity)
                .filter(|lease| create_new && Some(lease.holder.as_str()) == holder)
                .cloned();
            match (&previous, pending) {
                (None, Some(lease)) => new_lease = Some(lease),
                (Some(run), _) if !run.leased_against(holder) => {
                    // Released (ordinary from here on), or this holder's own
                    // launch registering again.
                }
                _ => return Err(PipelineRunError::Reserved(registration.identity.key())),
            }
            if create_new
                && previous.is_some()
                && previous
                    .as_ref()
                    .and_then(|run| run.queue_lease.as_ref())
                    .is_none_or(|lease| Some(lease.holder.as_str()) != holder)
            {
                return Err(PipelineRunError::Exists(registration.identity.key()));
            }
        } else if create_new
            && (previous.is_some()
                || registration.window_id.is_some()
                || !registration.observed.is_empty())
        {
            return Err(PipelineRunError::Exists(registration.identity.key()));
        }
        if new_lease.is_some()
            && (registration.window_id.is_some() || !registration.observed.is_empty())
        {
            return Err(PipelineRunError::Exists(registration.identity.key()));
        }
        let now = OffsetDateTime::now_utc();
        let mut run = previous.clone().unwrap_or_else(|| PipelineRun {
            identity: registration.identity.clone(),
            pipeline: registration.pipeline.clone(),
            desired: registration.desired.clone(),
            cwd: registration.cwd.clone(),
            generation: 1,
            window_id: registration.window_id.clone(),
            aliases: registration
                .desired
                .iter()
                .map(|agent| (agent.alias.clone(), pending_state(&agent.alias, 1, now)))
                .collect(),
            updated_at: now,
            queue_lease: None,
        });
        if let Some(lease) = new_lease {
            run.queue_lease = Some(lease);
        }

        let topology_changed = run.pipeline != registration.pipeline
            || run.cwd != registration.cwd
            || !same_topology(&run.desired, &registration.desired);
        let definition_changed = run.desired != registration.desired;
        if topology_changed {
            run.generation = run.generation.saturating_add(1);
            run.aliases = registration
                .desired
                .iter()
                .map(|agent| {
                    (
                        agent.alias.clone(),
                        pending_state(&agent.alias, run.generation, now),
                    )
                })
                .collect();
        }
        run.pipeline = registration.pipeline;
        run.desired = registration.desired;
        run.cwd = registration.cwd;
        if registration.window_id.is_some() {
            run.window_id = registration.window_id;
        }

        let observed_by_alias: BTreeMap<&str, &PipelineAliasObservation> = registration
            .observed
            .iter()
            .map(|observation| (observation.alias.as_str(), observation))
            .collect();
        let vanished: Vec<String> = if topology_changed {
            Vec::new()
        } else {
            run.aliases
                .values()
                .filter(|state| {
                    state.status != PipelineAliasStatus::Done
                        && state.pane.is_some()
                        && !observed_by_alias.contains_key(state.alias.as_str())
                })
                .map(|state| state.alias.clone())
                .collect()
        };
        let vanished_set: BTreeSet<String> = vanished.iter().cloned().collect();
        let definition_roots = if definition_changed || topology_changed {
            run.desired_aliases()
        } else {
            Vec::new()
        };
        let invalidated_roots: Vec<String> = registration
            .invalidate
            .into_iter()
            .chain(definition_roots)
            .chain(vanished)
            .collect();
        let invalidated = downstream_closure(&run.desired, &invalidated_roots);
        if !invalidated.is_empty() && !topology_changed {
            run.generation = run.generation.saturating_add(1);
            for alias in &invalidated {
                if let Some(state) = run.aliases.get_mut(alias) {
                    state.status = PipelineAliasStatus::Pending;
                    state.generation = run.generation;
                    state.completion_generation = None;
                    state.error = None;
                    state.reconcile_pending = true;
                    state.claim_started_at = None;
                    state.completing = None;
                    state.updated_at = now;
                    // Keep the pane as a re-prompt target. The downstream
                    // agent is not considered running in the new generation
                    // until its dependencies are complete and it is claimed.
                    if vanished_set.contains(alias) {
                        state.pane = None;
                    }
                }
            }
        }

        for observation in registration.observed {
            let Some(state) = run.aliases.get_mut(&observation.alias) else {
                continue;
            };
            // An agent found in its pane as it was left keeps its reason, and a
            // failed one found stopped is still failed; had it gone on since,
            // `observe_pane` would have said so.
            let left = previous
                .as_ref()
                .and_then(|run| run.aliases.get(&observation.alias));
            let as_left = left.filter(|left| {
                left.pane.as_deref() == Some(observation.pane.as_str())
                    && matches!(
                        (left.status, observation.status),
                        (
                            PipelineAliasStatus::Failed,
                            PipelineAliasStatus::Failed | PipelineAliasStatus::Blocked
                        ) | (PipelineAliasStatus::Blocked, PipelineAliasStatus::Blocked)
                    )
            });
            let (status, error) = as_left.map_or((observation.status, None), |left| {
                (left.status, left.error.clone())
            });
            state.pane = Some(observation.pane);
            // Done is explicit and generation-bound. Pane observation must
            // never demote it; invalidation above is the only reset path.
            if state.status != PipelineAliasStatus::Done {
                if invalidated.contains(&observation.alias) {
                    // A human block remains visible and must not be prompted
                    // over. Once the daemon observes it running again,
                    // `observe_pane` moves it back to ready/pending.
                    if matches!(
                        observation.status,
                        PipelineAliasStatus::Blocked | PipelineAliasStatus::Failed
                    ) {
                        state.status = status;
                        state.error = error;
                    }
                } else {
                    state.status = status;
                    state.error = error;
                    state.generation = run.generation;
                    state.reconcile_pending = false;
                    state.claim_started_at = None;
                }
                state.updated_at = now;
            }
        }
        run.updated_at = now;
        persist_run(&mut inner, run.clone(), previous).await?;
        inner.pending_leases.remove(&run.identity);
        self.bump_revision();
        Ok(run)
    }

    /// Atomically accept one completion claim. The generation comparison and
    /// state transition happen under the same store lock and disk commit.
    pub async fn done(
        &self,
        identity: &WorkIdentity,
        alias: &str,
        generation: u64,
    ) -> Result<PipelineRun, PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let previous = inner
            .runs
            .get(identity)
            .cloned()
            .ok_or_else(|| PipelineRunError::NotFound(identity.key()))?;
        let mut run = previous.clone();
        let state = completable(&mut run, identity, alias, generation)?;
        let now = OffsetDateTime::now_utc();
        state.status = PipelineAliasStatus::Done;
        state.generation = generation;
        state.completion_generation = Some(generation);
        state.error = None;
        state.reconcile_pending = false;
        state.claim_started_at = None;
        state.completing = None;
        state.updated_at = now;
        run.updated_at = now;
        persist_run(&mut inner, run.clone(), Some(previous)).await?;
        self.bump_revision();
        Ok(run)
    }

    /// Record that `alias` is about to file `pending.record` and complete,
    /// after the same checks [`Self::done`] makes. Persisted first, so a
    /// filed record is never left without its completion: whatever a crash
    /// interrupts, [`Self::pending_completions`] hands back at the next start.
    ///
    /// A completion already written down for this generation is never
    /// replaced: its record may be filed already. The same record (same
    /// key) reuses it ([`Began::Existing`]); another record is refused.
    pub async fn begin_completion(
        &self,
        identity: &WorkIdentity,
        alias: &str,
        pending: PendingCompletion,
    ) -> Result<Began, PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let previous = inner
            .runs
            .get(identity)
            .cloned()
            .ok_or_else(|| PipelineRunError::NotFound(identity.key()))?;
        let mut run = previous.clone();
        let state = completable(&mut run, identity, alias, pending.generation)?;
        if let Some(existing) = state
            .completing
            .as_ref()
            .filter(|existing| existing.generation == pending.generation)
        {
            if existing.record.idempotency_key == pending.record.idempotency_key {
                return Ok(Began::Existing);
            }
            return Err(PipelineRunError::Invalid(format!(
                "another result for {alias:?} in generation {} is still being completed",
                pending.generation
            )));
        }
        state.completing = Some(Box::new(pending));
        persist_run(&mut inner, run, Some(previous)).await?;
        Ok(Began::Created)
    }

    /// Drop the pending completion of `alias` in `generation` whose record
    /// has idempotency key `key`, if it is still the one recorded.
    pub async fn abandon_completion(
        &self,
        identity: &WorkIdentity,
        alias: &str,
        generation: u64,
        key: Option<&str>,
    ) -> Result<(), PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let Some(previous) = inner.runs.get(identity).cloned() else {
            return Ok(());
        };
        let mut run = previous.clone();
        let Some(state) = run.aliases.get_mut(alias) else {
            return Ok(());
        };
        if state.completing.as_ref().is_none_or(|pending| {
            pending.generation != generation || pending.record.idempotency_key.as_deref() != key
        }) {
            return Ok(());
        }
        state.completing = None;
        persist_run(&mut inner, run, Some(previous)).await?;
        Ok(())
    }

    /// Every recorded completion not yet applied, with whether it still
    /// matches its alias's generation (an invalidation since makes it stale).
    pub async fn pending_completions(
        &self,
    ) -> Vec<(WorkIdentity, String, PendingCompletion, bool)> {
        let inner = self.inner.lock().await;
        inner
            .runs
            .values()
            .flat_map(|run| {
                run.aliases.values().filter_map(|state| {
                    state.completing.as_ref().map(|pending| {
                        (
                            run.identity.clone(),
                            state.alias.clone(),
                            (**pending).clone(),
                            pending.generation == state.generation,
                        )
                    })
                })
            })
            .collect()
    }

    /// Undo completion by starting a new generation and invalidating the
    /// alias plus everything transitively downstream.
    pub async fn invalidate(
        &self,
        identity: &WorkIdentity,
        alias: &str,
        generation: u64,
    ) -> Result<PipelineRun, PipelineRunError> {
        let mut inner = self.inner.lock().await;
        if crate::work_hold::is_held(identity) {
            return Err(PipelineRunError::Held(identity.key()));
        }
        let previous = inner
            .runs
            .get(identity)
            .cloned()
            .ok_or_else(|| PipelineRunError::NotFound(identity.key()))?;
        if !previous.aliases.contains_key(alias) {
            return Err(PipelineRunError::UnknownAlias {
                run: identity.key(),
                alias: alias.to_string(),
            });
        }
        let expected = previous.aliases[alias].generation;
        if expected != generation {
            return Err(PipelineRunError::StaleGeneration {
                alias: alias.to_string(),
                current: expected,
                event: generation,
            });
        }
        let mut run = previous.clone();
        run.generation = run.generation.saturating_add(1);
        let now = OffsetDateTime::now_utc();
        for affected in downstream_closure(&run.desired, &[alias.to_string()]) {
            if let Some(state) = run.aliases.get_mut(&affected) {
                state.status = PipelineAliasStatus::Pending;
                state.generation = run.generation;
                state.completion_generation = None;
                state.error = None;
                state.reconcile_pending = true;
                state.claim_started_at = None;
                state.completing = None;
                state.updated_at = now;
            }
        }
        run.updated_at = now;
        persist_run(&mut inner, run.clone(), Some(previous)).await?;
        self.bump_revision();
        Ok(run)
    }

    /// Claim every dependency-ready pending alias for one Run. Claiming and
    /// changing to `running` are atomic, so concurrent CLI/daemon reconcilers
    /// cannot launch the same alias twice.
    ///
    /// A queued Work whose lease is not released gives claims only to the
    /// attempt holding it, and only while its launch runs: the reconciler,
    /// a manual `work up` and an expired claim get nothing.
    pub async fn claim_ready(
        &self,
        identity: &WorkIdentity,
        generation: u64,
        holder: Option<&str>,
    ) -> Result<Vec<PipelineClaim>, PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let previous = inner
            .runs
            .get(identity)
            .cloned()
            .ok_or_else(|| PipelineRunError::NotFound(identity.key()))?;
        if previous.leased_against(holder) {
            return Ok(Vec::new());
        }
        if previous.generation != generation {
            return Err(PipelineRunError::StaleGeneration {
                alias: "reconcile".to_string(),
                current: previous.generation,
                event: generation,
            });
        }
        let done: BTreeSet<&str> = previous
            .aliases
            .values()
            .filter(|state| state.status == PipelineAliasStatus::Done)
            .map(|state| state.alias.as_str())
            .collect();
        let now = OffsetDateTime::now_utc();
        let ready: Vec<DesiredAgent> = previous
            .desired
            .iter()
            .filter(|agent| {
                previous.aliases.get(&agent.alias).is_some_and(|state| {
                    claimable(state, now)
                        && agent
                            .after
                            .iter()
                            .all(|dependency| done.contains(dependency.as_str()))
                })
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            return Ok(Vec::new());
        }
        let mut run = previous.clone();
        let mut claims = Vec::with_capacity(ready.len());
        for agent in ready {
            let state = run.aliases.get_mut(&agent.alias).expect("validated alias");
            state.status = PipelineAliasStatus::Running;
            state.generation = generation;
            state.error = None;
            state.reconcile_pending = true;
            state.claim_started_at = Some(now);
            state.updated_at = now;
            claims.push(PipelineClaim {
                identity: run.identity.clone(),
                pipeline: run.pipeline.clone(),
                generation,
                cwd: run.cwd.clone(),
                window_id: run.window_id.clone(),
                agent,
                pane: state.pane.clone(),
            });
        }
        run.updated_at = now;
        persist_run(&mut inner, run, Some(previous)).await?;
        self.bump_revision();
        Ok(claims)
    }

    #[allow(clippy::too_many_arguments)] // wire transition fields stay explicit at the atomic store boundary
    pub async fn report(
        &self,
        identity: &WorkIdentity,
        alias: &str,
        generation: u64,
        status: PipelineAliasStatus,
        pane: Option<String>,
        error: Option<String>,
        window_id: Option<String>,
    ) -> Result<PipelineRun, PipelineRunError> {
        if status == PipelineAliasStatus::Done || status == PipelineAliasStatus::Pending {
            return Err(PipelineRunError::Invalid(
                "report accepts running, blocked, or failed; use done/invalidate for other transitions"
                    .to_string(),
            ));
        }
        let mut inner = self.inner.lock().await;
        let previous = inner
            .runs
            .get(identity)
            .cloned()
            .ok_or_else(|| PipelineRunError::NotFound(identity.key()))?;
        let mut run = previous.clone();
        let state = run
            .aliases
            .get_mut(alias)
            .ok_or_else(|| PipelineRunError::UnknownAlias {
                run: identity.key(),
                alias: alias.to_string(),
            })?;
        if state.generation != generation {
            return Err(PipelineRunError::StaleGeneration {
                alias: alias.to_string(),
                current: state.generation,
                event: generation,
            });
        }
        let now = OffsetDateTime::now_utc();
        let preserve_human_gate = status == PipelineAliasStatus::Running
            && state.reconcile_pending
            && matches!(
                state.status,
                PipelineAliasStatus::Blocked | PipelineAliasStatus::Failed
            );
        if !preserve_human_gate {
            state.status = status;
            state.error = error;
            state.reconcile_pending = false;
        }
        state.generation = generation;
        if pane.is_some() {
            state.pane = pane;
        }
        state.claim_started_at = None;
        state.updated_at = now;
        if window_id.is_some() {
            run.window_id = window_id;
        }
        run.updated_at = now;
        persist_run(&mut inner, run.clone(), Some(previous)).await?;
        self.bump_revision();
        Ok(run)
    }

    /// Project an authoritative daemon agent transition onto the alias bound
    /// to `pane`. Explicit completion always wins: an idle/stopped pane must
    /// never demote `done`, because only `done(alias, generation)` can make or
    /// revoke that claim.
    pub async fn observe_pane(
        &self,
        pane: &str,
        status: PipelineAliasStatus,
    ) -> Result<Option<PipelineRun>, PipelineRunError> {
        if matches!(
            status,
            PipelineAliasStatus::Pending | PipelineAliasStatus::Done
        ) {
            return Err(PipelineRunError::Invalid(
                "pane observation accepts running, blocked, or failed".to_string(),
            ));
        }
        let error = (status == PipelineAliasStatus::Failed).then_some(AGENT_FAILED);
        self.project_pane(pane, status, error).await
    }

    /// As [`Self::observe_pane`], for an agent that is no longer there: it
    /// ended its session, or its process or pane is gone. That alone proves
    /// neither success nor failure, so the alias is `blocked` and says why. One
    /// already `failed` stays so: stopping does not undo a failure.
    pub async fn observe_stopped(
        &self,
        pane: &str,
    ) -> Result<Option<PipelineRun>, PipelineRunError> {
        self.project_pane(pane, PipelineAliasStatus::Blocked, Some(AGENT_STOPPED))
            .await
    }

    async fn project_pane(
        &self,
        pane: &str,
        status: PipelineAliasStatus,
        error: Option<&str>,
    ) -> Result<Option<PipelineRun>, PipelineRunError> {
        let mut inner = self.inner.lock().await;
        let Some(identity) = inner
            .runs
            .iter()
            .filter(|(_, run)| {
                run.aliases
                    .values()
                    .any(|state| state.pane.as_deref() == Some(pane))
            })
            .max_by_key(|(_, run)| run.updated_at)
            .map(|(identity, _)| identity.clone())
        else {
            return Ok(None);
        };
        let previous = inner.runs.get(&identity).cloned().expect("identity found");
        let mut run = previous.clone();
        let state = run
            .aliases
            .values_mut()
            .find(|state| state.pane.as_deref() == Some(pane))
            .expect("pane found");
        if state.status == PipelineAliasStatus::Done
            || (state.status == PipelineAliasStatus::Failed && error == Some(AGENT_STOPPED))
        {
            return Ok(Some(run));
        }
        if state.reconcile_pending && state.claim_started_at.is_none() {
            let next = match status {
                PipelineAliasStatus::Running => PipelineAliasStatus::Pending,
                PipelineAliasStatus::Blocked => PipelineAliasStatus::Blocked,
                PipelineAliasStatus::Failed => PipelineAliasStatus::Failed,
                PipelineAliasStatus::Pending | PipelineAliasStatus::Done => unreachable!(),
            };
            if state.status == next
                && (next != PipelineAliasStatus::Blocked || state.error.as_deref() == error)
            {
                return Ok(Some(run));
            }
            let now = OffsetDateTime::now_utc();
            state.status = next;
            state.error = error.map(str::to_string);
            state.updated_at = now;
            run.updated_at = now;
            persist_run(&mut inner, run.clone(), Some(previous)).await?;
            self.bump_revision();
            return Ok(Some(run));
        }
        let materialized_claim = state.claim_started_at.is_some();
        // A blocked alias also says why: waiting for an answer, or stopped.
        // What a stored failure says is left alone.
        let same = state.status == status
            && (status != PipelineAliasStatus::Blocked || state.error.as_deref() == error);
        if same && !materialized_claim {
            return Ok(Some(run));
        }
        let now = OffsetDateTime::now_utc();
        state.status = status;
        state.reconcile_pending = state.reconcile_pending
            && matches!(
                status,
                PipelineAliasStatus::Blocked | PipelineAliasStatus::Failed
            );
        state.claim_started_at = None;
        state.error = error.map(str::to_string);
        state.updated_at = now;
        run.updated_at = now;
        persist_run(&mut inner, run.clone(), Some(previous)).await?;
        self.bump_revision();
        Ok(Some(run))
    }

    fn bump_revision(&self) {
        let next = self.revision.borrow().saturating_add(1);
        self.revision.send_replace(next);
    }
}

fn validate_registration(registration: &PipelineRunRegistration) -> Result<(), PipelineRunError> {
    if registration.identity.workspace_id.trim().is_empty()
        || registration.identity.work_id.trim().is_empty()
        || registration.pipeline.trim().is_empty()
        || registration.desired.is_empty()
    {
        return Err(PipelineRunError::Invalid(
            "workspace, Work, pipeline, and at least one desired alias are required".to_string(),
        ));
    }
    let aliases: BTreeSet<&str> = registration
        .desired
        .iter()
        .map(|agent| agent.alias.as_str())
        .collect();
    if aliases.len() != registration.desired.len() {
        return Err(PipelineRunError::Invalid(
            "desired aliases must be unique".to_string(),
        ));
    }
    if aliases.iter().any(|alias| alias.trim().is_empty()) {
        return Err(PipelineRunError::Invalid(
            "desired aliases cannot be empty".to_string(),
        ));
    }
    for agent in &registration.desired {
        if let Some(dependency) = agent
            .after
            .iter()
            .find(|dependency| !aliases.contains(dependency.as_str()))
        {
            return Err(PipelineRunError::Invalid(format!(
                "alias {:?} depends on unknown alias {dependency:?}",
                agent.alias
            )));
        }
    }
    let mut settled = BTreeSet::new();
    for _ in 0..registration.desired.len() {
        let before = settled.len();
        for agent in &registration.desired {
            if agent
                .after
                .iter()
                .all(|dependency| settled.contains(dependency))
            {
                settled.insert(agent.alias.clone());
            }
        }
        if settled.len() == registration.desired.len() {
            break;
        }
        if settled.len() == before {
            return Err(PipelineRunError::Invalid(
                "pipeline dependencies contain a cycle".to_string(),
            ));
        }
    }
    let mut observed = BTreeSet::new();
    for observation in &registration.observed {
        if !aliases.contains(observation.alias.as_str()) {
            continue;
        }
        if !observed.insert(observation.alias.as_str()) {
            return Err(PipelineRunError::Invalid(format!(
                "alias {:?} has more than one live-pane observation",
                observation.alias
            )));
        }
        if matches!(
            observation.status,
            PipelineAliasStatus::Pending | PipelineAliasStatus::Done
        ) {
            return Err(PipelineRunError::Invalid(format!(
                "alias {:?} has an invalid observed status {}",
                observation.alias, observation.status
            )));
        }
    }
    if let Some(unknown) = registration
        .invalidate
        .iter()
        .find(|alias| !aliases.contains(alias.as_str()))
    {
        return Err(PipelineRunError::Invalid(format!(
            "cannot invalidate unknown alias {unknown:?}"
        )));
    }
    Ok(())
}

/// The alias `done(alias, generation)` may complete, or why not.
fn completable<'a>(
    run: &'a mut PipelineRun,
    identity: &WorkIdentity,
    alias: &str,
    generation: u64,
) -> Result<&'a mut PipelineAliasState, PipelineRunError> {
    let state = run
        .aliases
        .get_mut(alias)
        .ok_or_else(|| PipelineRunError::UnknownAlias {
            run: identity.key(),
            alias: alias.to_string(),
        })?;
    // Run generation is a monotonic revision, but independent branches
    // may still be working in an older generation. Validate the alias's
    // expected generation so restarting one branch does not invalidate an
    // unrelated branch's legitimate completion event.
    if state.generation != generation {
        return Err(PipelineRunError::StaleGeneration {
            alias: alias.to_string(),
            current: state.generation,
            event: generation,
        });
    }
    // A generation number alone is not proof that this alias was
    // materialized. Accept completion only after an observed run or an
    // active atomic claim; otherwise a caller could skip the scheduler
    // and open downstream work directly.
    if state.reconcile_pending && state.claim_started_at.is_none() {
        return Err(PipelineRunError::Invalid(format!(
            "alias {alias:?} has not started in generation {generation}"
        )));
    }
    Ok(state)
}

fn pending_state(alias: &str, generation: u64, now: OffsetDateTime) -> PipelineAliasState {
    PipelineAliasState {
        alias: alias.to_string(),
        status: PipelineAliasStatus::Pending,
        generation,
        completion_generation: None,
        pane: None,
        error: None,
        reconcile_pending: true,
        claim_started_at: None,
        completing: None,
        updated_at: now,
    }
}

fn claimable(state: &PipelineAliasState, now: OffsetDateTime) -> bool {
    state.reconcile_pending
        && (state.status == PipelineAliasStatus::Pending
            || (state.status == PipelineAliasStatus::Running
                && state
                    .claim_started_at
                    .is_some_and(|started| (now - started).whole_seconds() >= CLAIM_LEASE_SECONDS)))
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires fn(&T) -> bool
const fn is_false(value: &bool) -> bool {
    !*value
}

fn same_topology(left: &[DesiredAgent], right: &[DesiredAgent]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.alias == right.alias
                && left.program == right.program
                && left.role == right.role
                && left.task == right.task
                && left.direction == right.direction
                && left.after == right.after
        })
}

fn downstream_closure(desired: &[DesiredAgent], roots: &[String]) -> BTreeSet<String> {
    let mut affected: BTreeSet<String> = roots.iter().cloned().collect();
    let mut queue: VecDeque<String> = roots.iter().cloned().collect();
    while let Some(done) = queue.pop_front() {
        for agent in desired
            .iter()
            .filter(|agent| agent.after.iter().any(|dependency| dependency == &done))
        {
            if affected.insert(agent.alias.clone()) {
                queue.push_back(agent.alias.clone());
            }
        }
    }
    affected
}

async fn persist_run(
    inner: &mut Inner,
    run: PipelineRun,
    previous: Option<PipelineRun>,
) -> Result<(), PipelineRunError> {
    let identity = run.identity.clone();
    inner.runs.insert(identity.clone(), run);
    let Some(path) = inner.path.as_ref() else {
        return Ok(());
    };
    let file = PipelineRunFile {
        version: PIPELINE_RUN_SCHEMA_VERSION,
        runs: inner.runs.values().cloned().collect(),
    };
    let body = serde_json::to_vec_pretty(&file)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    if let Err(error) = atomic_save(path, &body).await {
        if let Some(previous) = previous {
            inner.runs.insert(identity, previous);
        } else {
            inner.runs.remove(&identity);
        }
        return Err(error.into());
    }
    Ok(())
}

async fn atomic_save(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        options.mode(STORE_FILE_MODE);
    }
    let mut file = options.open(&tmp).await?;
    let result = async {
        file.write_all(body).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(alias: &str, after: &[&str]) -> DesiredAgent {
        DesiredAgent {
            alias: alias.to_string(),
            program: "codex".to_string(),
            role: None,
            task: None,
            prompt: Some(format!("do {alias}")),
            options: Vec::new(),
            direction: None,
            after: after.iter().map(|value| (*value).to_string()).collect(),
            purpose: crate::collaboration::LaunchPurpose::Primary,
        }
    }

    fn registration(invalidate: Vec<String>) -> PipelineRunRegistration {
        PipelineRunRegistration {
            identity: WorkIdentity::new("ws", "WORK-1"),
            pipeline: "chain".to_string(),
            desired: vec![
                agent("plan", &[]),
                agent("impl", &["plan"]),
                agent("review", &["impl"]),
            ],
            cwd: PathBuf::from("/tmp/work"),
            window_id: Some("@1".to_string()),
            observed: Vec::new(),
            invalidate,
        }
    }

    #[tokio::test]
    async fn readiness_query_tracks_claims_and_completion_dependencies() {
        let store = PipelineRunStore::in_memory();
        assert!(!store.has_ready_alias().await);
        let run = store.register(registration(Vec::new())).await.unwrap();
        assert!(store.has_ready_alias().await);
        store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert!(!store.has_ready_alias().await);
        store
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap();
        assert!(store.has_ready_alias().await);
        assert_eq!(
            store.has_ready_alias().await,
            store.list().await.iter().any(PipelineRun::has_ready_alias)
        );
    }

    #[tokio::test]
    async fn concurrent_reconcilers_only_claim_an_alias_once() {
        let store = PipelineRunStore::in_memory();
        let run = store.register(registration(Vec::new())).await.unwrap();
        let (left, right) = tokio::join!(
            store.claim_ready(&run.identity, run.generation, None),
            store.claim_ready(&run.identity, run.generation, None),
        );
        let claims: Vec<_> = left.unwrap().into_iter().chain(right.unwrap()).collect();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].agent.alias, "plan");
    }

    #[tokio::test]
    async fn interrupted_claim_survives_restart_and_can_be_adopted_after_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipeline-runs.json");
        let store = PipelineRunStore::load(Some(path.clone())).unwrap();
        let run = store.register(registration(Vec::new())).await.unwrap();
        store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        drop(store);
        let restored = PipelineRunStore::load(Some(path.clone())).unwrap();
        assert!(restored
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap()
            .is_empty());
        drop(restored);

        // Simulate a restart after the persisted lease expired, without a
        // wall-clock sleep or changing the completion generation.
        let mut file: PipelineRunFile =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file.runs[0]
            .aliases
            .get_mut("plan")
            .unwrap()
            .claim_started_at =
            Some(OffsetDateTime::now_utc() - time::Duration::seconds(CLAIM_LEASE_SECONDS + 1));
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let restored = PipelineRunStore::load(Some(path.clone())).unwrap();
        let claims = restored
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].agent.alias, "plan");
        // The reconciler found the pane created before the interrupted report.
        restored
            .report(
                &run.identity,
                "plan",
                run.generation,
                PipelineAliasStatus::Running,
                Some("%42".into()),
                None,
                Some("@1".into()),
            )
            .await
            .unwrap();
        drop(restored);
        let restored = PipelineRunStore::load(Some(path)).unwrap();
        let adopted = restored.get(&run.identity).await.unwrap();
        assert_eq!(adopted.aliases["plan"].pane.as_deref(), Some("%42"));
        assert!(!adopted.has_ready_alias());
        assert!(restored
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap()
            .is_empty());
        restored
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap();
        let claims = restored
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].agent.alias, "impl");
    }

    #[tokio::test]
    async fn done_opens_only_the_immediate_ready_edge() {
        let store = PipelineRunStore::in_memory();
        let run = store.register(registration(Vec::new())).await.unwrap();
        let claims = store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(
            claims
                .iter()
                .map(|claim| claim.agent.alias.as_str())
                .collect::<Vec<_>>(),
            vec!["plan"]
        );
        store
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap();
        let claims = store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(
            claims
                .iter()
                .map(|claim| claim.agent.alias.as_str())
                .collect::<Vec<_>>(),
            vec!["impl"]
        );
    }

    #[tokio::test]
    async fn stale_done_cannot_open_a_new_generation() {
        let store = PipelineRunStore::in_memory();
        let run = store.register(registration(Vec::new())).await.unwrap();
        store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        store
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap();
        let next = store
            .register(registration(vec!["plan".to_string()]))
            .await
            .unwrap();
        assert_eq!(next.generation, run.generation + 1);
        let error = store
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap_err();
        assert!(matches!(error, PipelineRunError::StaleGeneration { .. }));
        assert_eq!(next.aliases["plan"].status, PipelineAliasStatus::Pending);
        assert_eq!(next.aliases["impl"].status, PipelineAliasStatus::Pending);
        assert_eq!(next.aliases["review"].status, PipelineAliasStatus::Pending);
    }

    #[tokio::test]
    async fn persistence_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipeline-runs.json");
        let store = PipelineRunStore::load(Some(path.clone())).unwrap();
        let run = store.register(registration(Vec::new())).await.unwrap();
        store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        store
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap();
        drop(store);
        let restored = PipelineRunStore::load(Some(path)).unwrap();
        let run = restored
            .get(&WorkIdentity::new("ws", "WORK-1"))
            .await
            .unwrap();
        assert_eq!(run.pipeline, "chain");
        assert_eq!(run.desired_aliases(), vec!["plan", "impl", "review"]);
        assert_eq!(run.aliases["plan"].completion_generation, Some(1));
    }

    #[tokio::test]
    async fn concurrent_done_events_do_not_lose_each_other() {
        let store = PipelineRunStore::in_memory();
        let mut registration = registration(Vec::new());
        registration.desired = vec![agent("left", &[]), agent("right", &[])];
        let run = store.register(registration).await.unwrap();
        store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        let (left, right) = tokio::join!(
            store.done(&run.identity, "left", run.generation),
            store.done(&run.identity, "right", run.generation),
        );
        left.unwrap();
        right.unwrap();
        let final_run = store.get(&run.identity).await.unwrap();
        assert_eq!(final_run.completion(), (2, 2));
        assert_eq!(
            final_run.aliases["left"].completion_generation,
            Some(run.generation)
        );
        assert_eq!(
            final_run.aliases["right"].completion_generation,
            Some(run.generation)
        );
    }

    #[tokio::test]
    async fn invalidation_resets_only_the_alias_and_downstream_closure() {
        let store = PipelineRunStore::in_memory();
        let mut registration = registration(Vec::new());
        registration.desired.push(agent("docs", &[]));
        let run = store.register(registration).await.unwrap();
        let roots = store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(roots.len(), 2);
        for alias in ["plan", "docs"] {
            store
                .done(&run.identity, alias, run.generation)
                .await
                .unwrap();
        }
        let impl_claim = store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(impl_claim[0].agent.alias, "impl");
        store
            .done(&run.identity, "impl", run.generation)
            .await
            .unwrap();
        let review_claim = store
            .claim_ready(&run.identity, run.generation, None)
            .await
            .unwrap();
        assert_eq!(review_claim[0].agent.alias, "review");
        store
            .done(&run.identity, "review", run.generation)
            .await
            .unwrap();
        let next = store
            .invalidate(&run.identity, "impl", run.generation)
            .await
            .unwrap();
        assert_eq!(next.generation, run.generation + 1);
        assert_eq!(next.aliases["plan"].status, PipelineAliasStatus::Done);
        assert_eq!(next.aliases["docs"].status, PipelineAliasStatus::Done);
        assert_eq!(next.aliases["impl"].status, PipelineAliasStatus::Pending);
        assert_eq!(next.aliases["review"].status, PipelineAliasStatus::Pending);
        assert_eq!(next.aliases["impl"].completion_generation, None);
        assert_eq!(next.aliases["review"].completion_generation, None);
    }

    #[tokio::test]
    async fn changed_prompt_reprompts_existing_alias_in_a_new_generation() {
        let store = PipelineRunStore::in_memory();
        let mut initial = registration(Vec::new());
        initial.desired = vec![agent("impl", &[])];
        initial.observed = vec![PipelineAliasObservation {
            alias: "impl".to_string(),
            pane: "%1".to_string(),
            status: PipelineAliasStatus::Running,
        }];
        let first = store.register(initial.clone()).await.unwrap();
        store
            .done(&first.identity, "impl", first.generation)
            .await
            .unwrap();
        initial.desired[0].prompt = Some("do impl again".to_string());
        let next = store.register(initial).await.unwrap();
        assert_eq!(next.generation, first.generation + 1);
        assert_eq!(next.aliases["impl"].status, PipelineAliasStatus::Pending);
        let claims = store
            .claim_ready(&next.identity, next.generation, None)
            .await
            .unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].pane.as_deref(), Some("%1"));
        assert_eq!(claims[0].agent.prompt.as_deref(), Some("do impl again"));
    }

    #[tokio::test]
    async fn unrelated_branch_can_finish_after_another_branch_restarts() {
        let store = PipelineRunStore::in_memory();
        let mut registration = registration(Vec::new());
        registration.desired = vec![agent("left", &[]), agent("right", &[])];
        let first = store.register(registration).await.unwrap();
        let claims = store
            .claim_ready(&first.identity, first.generation, None)
            .await
            .unwrap();
        assert_eq!(claims.len(), 2);
        let next = store
            .invalidate(&first.identity, "left", first.generation)
            .await
            .unwrap();
        assert_eq!(next.aliases["left"].generation, next.generation);
        assert_eq!(next.aliases["right"].generation, first.generation);
        let stale = store
            .invalidate(&first.identity, "left", first.generation)
            .await
            .unwrap_err();
        assert!(matches!(stale, PipelineRunError::StaleGeneration { .. }));

        store
            .report(
                &first.identity,
                "right",
                first.generation,
                PipelineAliasStatus::Running,
                Some("%2".to_string()),
                None,
                Some("@1".to_string()),
            )
            .await
            .unwrap();
        let completed = store
            .done(&first.identity, "right", first.generation)
            .await
            .unwrap();
        assert_eq!(completed.aliases["right"].status, PipelineAliasStatus::Done);
        assert_eq!(
            completed.aliases["right"].completion_generation,
            Some(first.generation)
        );
        let restarted_right = store
            .invalidate(&first.identity, "right", first.generation)
            .await
            .unwrap();
        assert_eq!(
            restarted_right.aliases["right"].generation,
            restarted_right.generation
        );
    }

    #[tokio::test]
    async fn pane_observation_updates_status_but_never_demotes_done() {
        let store = PipelineRunStore::in_memory();
        let mut registration = registration(Vec::new());
        registration.desired = vec![agent("impl", &[])];
        registration.observed = vec![PipelineAliasObservation {
            alias: "impl".to_string(),
            pane: "%1".to_string(),
            status: PipelineAliasStatus::Running,
        }];
        let run = store.register(registration).await.unwrap();
        let blocked = store
            .observe_pane("%1", PipelineAliasStatus::Blocked)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(blocked.aliases["impl"].status, PipelineAliasStatus::Blocked);
        store
            .done(&run.identity, "impl", run.generation)
            .await
            .unwrap();
        let stopped = store
            .observe_pane("%1", PipelineAliasStatus::Failed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.aliases["impl"].status, PipelineAliasStatus::Done);
    }

    /// An agent that stops has not failed for that: it is `blocked` with the
    /// reason, unless it had failed already, and `running` again once it is.
    #[tokio::test]
    async fn a_stop_is_not_a_failure_and_does_not_undo_one() {
        let store = PipelineRunStore::in_memory();
        let observed = |status| {
            let mut registration = registration(Vec::new());
            registration.desired = vec![agent("impl", &[])];
            registration.observed = vec![PipelineAliasObservation {
                alias: "impl".to_string(),
                pane: "%1".to_string(),
                status,
            }];
            registration
        };
        store
            .register(observed(PipelineAliasStatus::Running))
            .await
            .unwrap();
        let of = |run: Option<PipelineRun>| {
            let state = run.unwrap().aliases.remove("impl").unwrap();
            (state.status, state.error)
        };
        let blocked = (PipelineAliasStatus::Blocked, None);
        let stopped = (
            PipelineAliasStatus::Blocked,
            Some(AGENT_STOPPED.to_string()),
        );
        let failed = (PipelineAliasStatus::Failed, Some(AGENT_FAILED.to_string()));

        assert_eq!(of(store.observe_stopped("%1").await.unwrap()), stopped);
        let again = store.register(observed(PipelineAliasStatus::Blocked));
        assert_eq!(of(Some(again.await.unwrap())), stopped);
        let running = store.observe_pane("%1", PipelineAliasStatus::Running);
        assert_eq!(
            of(running.await.unwrap()),
            (PipelineAliasStatus::Running, None)
        );
        // Waiting, then gone, then waiting again: the reason follows.
        let waiting = || store.observe_pane("%1", PipelineAliasStatus::Blocked);
        assert_eq!(of(waiting().await.unwrap()), blocked);
        assert_eq!(of(store.observe_stopped("%1").await.unwrap()), stopped);
        assert_eq!(of(waiting().await.unwrap()), blocked);

        let error = store.observe_pane("%1", PipelineAliasStatus::Failed);
        assert_eq!(of(error.await.unwrap()), failed);
        assert_eq!(of(store.observe_stopped("%1").await.unwrap()), failed);
        // `tend work up` finds the same pane, its agent stopped or failed.
        for status in [PipelineAliasStatus::Blocked, PipelineAliasStatus::Failed] {
            let again = store.register(observed(status));
            assert_eq!(of(Some(again.await.unwrap())), failed);
            // With a new prompt, which a stopped agent does not get.
            let mut steered = observed(status);
            steered.invalidate = vec!["impl".to_string()];
            assert_eq!(of(Some(store.register(steered).await.unwrap())), failed);
        }

        let run = store
            .register(observed(PipelineAliasStatus::Running))
            .await
            .unwrap();
        store
            .done(&run.identity, "impl", run.generation)
            .await
            .unwrap();
        assert_eq!(
            of(store.observe_stopped("%1").await.unwrap()).0,
            PipelineAliasStatus::Done
        );
    }

    /// Only the recorded pane's own proven exit reads as failed: a failed
    /// scan, another host or socket, a reused number, a passing disconnect
    /// or an older scan leaves what was recorded.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one table of what is not proof
    async fn only_a_proven_exit_is_reported_as_failed() {
        use crate::backend::HostKind;
        use crate::subject_evidence::{
            HostScan, PaneScan, ScannedPane, ServerAnswer, ServerIncarnation,
        };
        type Change<'a> = &'a dyn Fn(&mut PaneScan);
        let store = PipelineRunStore::in_memory();
        let mut registration = registration(Vec::new());
        registration.desired = vec![agent("impl", &[])];
        registration.observed = vec![PipelineAliasObservation {
            alias: "impl".to_string(),
            pane: "%1".to_string(),
            status: PipelineAliasStatus::Running,
        }];
        let run = store.register(registration).await.unwrap();
        let recorded = run.aliases["impl"].updated_at;
        let at = recorded + time::Duration::seconds(5);
        let started = |offset: i64| {
            Some(ServerIncarnation {
                pid: 7,
                start_time: u64::try_from(recorded.unix_timestamp() + offset).unwrap(),
            })
        };
        let server = |endpoint: &str| ServerAnswer {
            endpoint: endpoint.into(),
            running: true,
            incarnation: started(-3600),
        };
        let row = |endpoint: &str| ScannedPane {
            pane_id: "%1".into(),
            endpoint: Some(endpoint.into()),
            foreground: "node".into(),
            dead: Some(true),
            exit: PaneExit::Status(3),
            window_id: run.window_id.clone(),
            work_id: Some(run.identity.work_id.clone()),
            agent_alias: Some("impl".into()),
            agent_process: None,
            resumed: Vec::new(),
            unnamed: Vec::new(),
        };
        let exited = PaneScan {
            at,
            hosts: vec![HostScan {
                kind: HostKind::Tmux,
                complete: true,
                servers: vec![server("default")],
                panes: vec![row("default")],
            }],
            processes_read: true,
            outside: Vec::new(),
            outside_resumed: Vec::new(),
        };
        let reported = |run: &PipelineRun, scan: &PaneScan, now: OffsetDateTime| {
            let mut run = run.clone();
            run.report_exited_panes(scan, None, now);
            run.aliases["impl"].status
        };
        assert_eq!(
            reported(&run, &exited, at),
            PipelineAliasStatus::Failed,
            "the proven exit"
        );
        // How it ended decides what is said; nothing of it is `done`.
        for (exit, status, error) in [
            (
                PaneExit::Status(0),
                PipelineAliasStatus::Blocked,
                AGENT_QUIT,
            ),
            (
                PaneExit::Unknown,
                PipelineAliasStatus::Blocked,
                AGENT_STOPPED,
            ),
            (
                PaneExit::Status(3),
                PipelineAliasStatus::Failed,
                "the agent exited with status 3",
            ),
            (
                PaneExit::Signal("kill".into()),
                PipelineAliasStatus::Failed,
                "the agent was ended by signal kill",
            ),
        ] {
            let mut scan = exited.clone();
            scan.hosts[0].panes[0].exit = exit;
            let mut run = run.clone();
            run.report_exited_panes(&scan, None, at);
            let state = &run.aliases["impl"];
            assert_eq!(
                (state.status, state.error.as_deref()),
                (status, Some(error))
            );
        }

        let unproven: [(&str, Change<'_>); 16] = [
            ("incomplete scan", &|s| s.hosts[0].complete = false),
            ("backend not scanned", &|s| s.hosts.clear()),
            ("another backend", &|s| s.hosts[0].kind = HostKind::Rmux),
            ("pane absent", &|s| s.hosts[0].panes.clear()),
            ("pane alive", &|s| s.hosts[0].panes[0].dead = Some(false)),
            ("death not reported", &|s| s.hosts[0].panes[0].dead = None),
            ("another Work's pane", &|s| {
                s.hosts[0].panes[0].work_id = Some("OTHER-9".into());
            }),
            ("another window", &|s| {
                s.hosts[0].panes[0].window_id = Some("@99".into());
            }),
            ("another alias", &|s| {
                s.hosts[0].panes[0].agent_alias = Some("review".into());
            }),
            ("unmarked pane", &|s| {
                s.hosts[0].panes[0].work_id = None;
                s.hosts[0].panes[0].agent_alias = None;
            }),
            ("server restarted since", &|s| {
                s.hosts[0].servers[0].incarnation = started(2);
            }),
            ("server started in the same second", &|s| {
                s.hosts[0].servers[0].incarnation = started(0);
            }),
            ("server unidentified", &|s| {
                s.hosts[0].servers[0].incarnation = None;
            }),
            ("socket down", &|s| s.hosts[0].servers[0].running = false),
            ("same pane on two sockets", &|s| {
                s.hosts[0].servers.push(server("other"));
                s.hosts[0].panes.push(row("other"));
            }),
            ("scan older than the record", &|s| {
                s.at = recorded - time::Duration::seconds(1);
            }),
        ];
        for (case, change) in unproven {
            let mut scan = exited.clone();
            change(&mut scan);
            assert_eq!(
                reported(&run, &scan, at),
                PipelineAliasStatus::Running,
                "{case}"
            );
        }
        assert_eq!(
            reported(&run, &exited, at + time::Duration::seconds(91)),
            PipelineAliasStatus::Running,
            "scans stopped coming"
        );
        // A session group lists one pane once per member session.
        let mut grouped = exited.clone();
        grouped.hosts[0].panes.push(row("default"));
        assert_eq!(reported(&run, &grouped, at), PipelineAliasStatus::Failed);

        for (status, expected) in [
            (PipelineAliasStatus::Blocked, PipelineAliasStatus::Failed),
            (PipelineAliasStatus::Done, PipelineAliasStatus::Done),
            (PipelineAliasStatus::Pending, PipelineAliasStatus::Pending),
        ] {
            let mut run = run.clone();
            run.aliases.get_mut("impl").unwrap().status = status;
            assert_eq!(reported(&run, &exited, at), expected, "{status}");
        }
        let mut claimed = run.clone();
        claimed.aliases.get_mut("impl").unwrap().claim_started_at = Some(recorded);
        assert_eq!(
            reported(&claimed, &exited, at),
            PipelineAliasStatus::Running,
            "being launched"
        );

        // Before the last boot, a pane that is not there proves the end.
        let mut gone = exited.clone();
        gone.hosts[0].panes.clear();
        gone.hosts[0].servers[0].incarnation = started(400);
        let booted = |run: &PipelineRun, scan: &PaneScan, after: Option<i64>| {
            let mut run = run.clone();
            let boot = after.map(|seconds| recorded + time::Duration::seconds(seconds));
            run.report_exited_panes(scan, boot, at);
            run.aliases["impl"].status
        };
        let (ended, kept) = (PipelineAliasStatus::Failed, PipelineAliasStatus::Running);
        assert_eq!(booted(&run, &gone, Some(301)), ended);
        let mut windowless = run.clone();
        windowless.window_id = None;
        assert_eq!(booted(&windowless, &gone, Some(301)), ended);
        let mut renumbered = gone.clone();
        renumbered.hosts[0].panes.push(row("default"));
        renumbered.hosts[0].panes[0].work_id = Some("OTHER-9".into());
        assert_eq!(booted(&run, &renumbered, Some(301)), ended);

        assert_eq!(booted(&run, &gone, Some(300)), kept, "within clock slack");
        assert_eq!(booted(&run, &gone, Some(-60)), kept, "recorded since boot");
        assert_eq!(booted(&run, &gone, None), kept, "boot time unknown");
        let mut alive = gone.clone();
        alive.hosts[0].panes.push(row("default"));
        alive.hosts[0].panes[0].dead = Some(false);
        assert_eq!(booted(&run, &alive, Some(301)), kept, "pane is there");
        alive.hosts[0].panes[0].work_id = None;
        assert_eq!(booted(&run, &alive, Some(301)), kept, "marks not read");
        let mut stepped = gone.clone();
        stepped.hosts[0].servers[0].incarnation = started(-60);
        assert_eq!(booted(&run, &stepped, Some(301)), kept, "clock was set");
        let mut future = gone.clone();
        future.at = at + time::Duration::seconds(1);
        assert_eq!(booted(&run, &future, Some(301)), kept, "scan from later");
        let mut partial = gone.clone();
        partial.hosts[0].complete = false;
        assert_eq!(booted(&run, &partial, Some(301)), kept, "incomplete scan");
        assert_eq!(booted(&claimed, &gone, Some(301)), kept, "being launched");
        let mut done = run.clone();
        done.aliases.get_mut("impl").unwrap().status = PipelineAliasStatus::Done;
        assert_eq!(booted(&done, &gone, Some(301)), PipelineAliasStatus::Done);
    }

    #[tokio::test]
    async fn invalidated_blocked_pane_waits_for_the_human_before_reprompt() {
        let store = PipelineRunStore::in_memory();
        let mut registration = registration(Vec::new());
        registration.desired = vec![agent("impl", &[])];
        registration.observed = vec![PipelineAliasObservation {
            alias: "impl".to_string(),
            pane: "%1".to_string(),
            status: PipelineAliasStatus::Blocked,
        }];
        store.register(registration.clone()).await.unwrap();
        registration.invalidate = vec!["impl".to_string()];
        let blocked = store.register(registration).await.unwrap();
        assert_eq!(blocked.aliases["impl"].status, PipelineAliasStatus::Blocked);
        assert!(!blocked.has_ready_alias());

        let ready = store
            .observe_pane("%1", PipelineAliasStatus::Running)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ready.aliases["impl"].status, PipelineAliasStatus::Pending);
        assert!(ready.has_ready_alias());
    }

    #[tokio::test]
    async fn current_generation_cannot_complete_an_alias_that_never_started() {
        let store = PipelineRunStore::in_memory();
        let run = store.register(registration(Vec::new())).await.unwrap();

        let error = store
            .done(&run.identity, "plan", run.generation)
            .await
            .unwrap_err();

        assert!(matches!(error, PipelineRunError::Invalid(_)));
        let unchanged = store.get(&run.identity).await.unwrap();
        assert_eq!(
            unchanged.aliases["plan"].status,
            PipelineAliasStatus::Pending
        );
        assert_eq!(unchanged.aliases["plan"].completion_generation, None);
    }

    #[test]
    fn malformed_durable_state_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipeline-runs.json");
        std::fs::write(&path, b"not json").unwrap();

        let error = PipelineRunStore::load(Some(path)).unwrap_err();

        assert!(matches!(error, PipelineRunError::Invalid(_)));
    }
}

/// Queue leases: who may register, claim, adopt or launch a queued Work.
#[cfg(test)]
mod lease_tests {
    use super::*;

    const QUEUED: &str = "Q-FIX-LOGIN-20261116-0123456789AB";

    fn agent(alias: &str, after: &[&str]) -> DesiredAgent {
        DesiredAgent {
            alias: alias.to_string(),
            program: "codex".to_string(),
            role: None,
            task: None,
            prompt: Some(format!("do {alias}")),
            options: Vec::new(),
            direction: None,
            after: after.iter().map(|value| (*value).to_string()).collect(),
            purpose: crate::collaboration::LaunchPurpose::Primary,
        }
    }

    fn queued(work: &str) -> PipelineRunRegistration {
        PipelineRunRegistration {
            identity: WorkIdentity::new("ws", work),
            pipeline: "chain".to_string(),
            desired: vec![agent("plan", &[]), agent("impl", &["plan"])],
            cwd: PathBuf::from("/tmp/work"),
            window_id: None,
            observed: Vec::new(),
            invalidate: Vec::new(),
        }
    }

    #[test]
    fn queue_ids_are_recognised_only_in_full() {
        assert!(is_queue_work_id(QUEUED));
        assert!(is_queue_work_id(&QUEUED.to_ascii_lowercase()));
        for other in [
            "ENG-1",
            "Q-FIX-0123456789AB",
            "Q--20261116-0123456789AB",
            "Q-FIX-20261116-0123456789A",
            "Q-FIX-2026111X-0123456789AB",
            "X-FIX-20261116-0123456789AB",
        ] {
            assert!(!is_queue_work_id(other), "{other}");
        }
    }

    /// Nobody but the lease holder registers or claims a queued Work until
    /// the queue releases it.
    #[tokio::test]
    async fn a_queue_lease_keeps_every_other_caller_out_until_released() {
        let store = PipelineRunStore::in_memory();
        let identity = WorkIdentity::new("ws", QUEUED);
        // Never leased: an ordinary or create-new registration is refused.
        assert!(matches!(
            store.register(queued(QUEUED)).await,
            Err(PipelineRunError::Reserved(_))
        ));
        assert!(store
            .register_new(queued(QUEUED), Some("a1"))
            .await
            .is_err());

        store.acquire_lease(&identity, "q-1", "a1").await.unwrap();
        // Another item cannot take the same identity.
        assert!(store.acquire_lease(&identity, "q-2", "a9").await.is_err());
        // A manual start between the claim and the queue's registration.
        assert!(matches!(
            store.register(queued(QUEUED)).await,
            Err(PipelineRunError::Reserved(_))
        ));
        assert!(store
            .register_new(queued(QUEUED), Some("other"))
            .await
            .is_err());
        let run = store
            .register_new(queued(QUEUED), Some("a1"))
            .await
            .unwrap();
        assert_eq!(
            run.queue_lease.as_ref().unwrap().state,
            QueueLeaseState::Launching
        );

        // A manual start after it registered: refused, the generation and
        // aliases untouched.
        let mut changed = queued(QUEUED);
        changed.desired.push(agent("review", &["impl"]));
        assert!(matches!(
            store.register(changed.clone()).await,
            Err(PipelineRunError::Reserved(_))
        ));
        assert_eq!(
            store.get(&identity).await.unwrap().generation,
            run.generation
        );
        // The reconciler (no holder) and anyone else get nothing; the
        // holder gets its claim.
        for holder in [None, Some("other")] {
            assert!(store
                .claim_ready(&identity, run.generation, holder)
                .await
                .unwrap()
                .is_empty());
        }
        let claims = store
            .claim_ready(&identity, run.generation, Some("a1"))
            .await
            .unwrap();
        assert_eq!(claims.len(), 1);

        store
            .settle_lease(&identity, "q-1", None, QueueLeaseState::Released)
            .await
            .unwrap();
        // An ordinary Work now: a manual `work up` may change it.
        let rerun = store.register(changed).await.unwrap();
        assert!(rerun.generation > run.generation);
        // A settlement for another attempt (stale) changes nothing.
        let other = WorkIdentity::new("ws", "Q-OTHER-20261116-0123456789AB");
        store.acquire_lease(&other, "q-9", "new").await.unwrap();
        store
            .register_new(queued("Q-OTHER-20261116-0123456789AB"), Some("new"))
            .await
            .unwrap();
        store
            .settle_lease(&other, "q-9", Some("old"), QueueLeaseState::Released)
            .await
            .unwrap();
        assert_eq!(
            store.lease(&other).await.unwrap().state,
            QueueLeaseState::Launching
        );
        // Released is final.
        store
            .settle_lease(&identity, "q-1", None, QueueLeaseState::Suspended)
            .await
            .unwrap();
        assert_eq!(
            store.lease(&identity).await.unwrap().state,
            QueueLeaseState::Released
        );
    }

    #[tokio::test]
    async fn two_create_new_registrations_race_and_one_wins() {
        let store = PipelineRunStore::in_memory();
        let identity = WorkIdentity::new("ws", QUEUED);
        store.acquire_lease(&identity, "q-1", "a1").await.unwrap();
        // The holder, a manual start and another would-be holder at once:
        // only the holder registers, whatever the order.
        let (holder, manual, other) = tokio::join!(
            store.register_new(queued(QUEUED), Some("a1")),
            store.register(queued(QUEUED)),
            store.register_new(queued(QUEUED), Some("a2")),
        );
        assert!(holder.is_ok());
        assert!(manual.is_err() && other.is_err());
        // Non-queue ids keep the plain create-new rule.
        let (left, right) = tokio::join!(
            store.register_new(queued("ENG-7"), None),
            store.register_new(queued("ENG-7"), None),
        );
        assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
    }

    /// tendd stops while the queue's launch runs: after the restart the
    /// lease is suspended, so no reconciler pass (and no expired claim)
    /// adopts, launches or prompts until the item is settled.
    #[tokio::test]
    async fn a_launch_interrupted_by_a_restart_stays_suspended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.json");
        let identity = WorkIdentity::new("ws", QUEUED);
        let store = PipelineRunStore::load(Some(path.clone())).unwrap();
        store.acquire_lease(&identity, "q-1", "a1").await.unwrap();
        let run = store
            .register_new(queued(QUEUED), Some("a1"))
            .await
            .unwrap();
        assert_eq!(
            store
                .claim_ready(&identity, run.generation, Some("a1"))
                .await
                .unwrap()
                .len(),
            1
        );
        drop(store);

        let restored = PipelineRunStore::load(Some(path.clone())).unwrap();
        assert_eq!(
            restored.lease(&identity).await.unwrap().state,
            QueueLeaseState::Suspended
        );
        for holder in [None, Some("a1")] {
            assert!(restored
                .claim_ready(&identity, run.generation, holder)
                .await
                .unwrap()
                .is_empty());
        }
        assert!(restored.register(queued(QUEUED)).await.is_err());
        // Pending leases do not survive a restart.
        let other = "Q-OTHER-20261116-0123456789AB";
        let fresh = WorkIdentity::new("ws", other);
        restored.acquire_lease(&fresh, "q-3", "a3").await.unwrap();
        drop(restored);
        let again = PipelineRunStore::load(Some(path)).unwrap();
        assert!(again.lease(&fresh).await.is_none());
        assert!(again.register_new(queued(other), Some("a3")).await.is_err());

        // The person runs it again: only the same item takes it over.
        assert!(again.acquire_lease(&identity, "q-2", "b1").await.is_err());
        again.acquire_lease(&identity, "q-1", "b1").await.unwrap();
        assert!(again.register_new(queued(QUEUED), Some("b1")).await.is_ok());
    }

    #[tokio::test]
    async fn an_older_run_whose_id_matches_the_queue_pattern_stays_ordinary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.json");
        let now = OffsetDateTime::now_utc();
        let run = PipelineRun {
            identity: WorkIdentity::new("ws", QUEUED),
            pipeline: "chain".into(),
            desired: vec![agent("plan", &[])],
            cwd: PathBuf::from("/tmp/work"),
            generation: 1,
            window_id: None,
            aliases: BTreeMap::from([("plan".to_string(), pending_state("plan", 1, now))]),
            updated_at: now,
            queue_lease: None,
        };
        let file = serde_json::json!({"version": PIPELINE_RUN_SCHEMA_VERSION, "runs": [run]});
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let store = PipelineRunStore::load(Some(path)).unwrap();
        let identity = WorkIdentity::new("ws", QUEUED);
        assert!(!store.get(&identity).await.unwrap().leased_against(None));
        assert_eq!(
            store.claim_ready(&identity, 1, None).await.unwrap().len(),
            1
        );
    }
}
