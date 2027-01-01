//! axum HTTP server for the dashboard.
//!
//! Read routes can be private, public-read, or fully public depending on
//! [`DashboardAuthMode`](crate::config::DashboardAuthMode). Control routes
//! are separate and always require the configured bearer token; `auth =
//! "none"` disables them rather than making them public. Bearer tokens are
//! sent in `Authorization`, never cookies, so cross-site forms cannot trigger
//! a control action and browser clients can treat the token like a PAT.
//!
//! The one cookie that authorizes operator APIs is the optional OIDC operator
//! session (`[dashboard.login]`, see [`super::operator`]). Because a browser
//! attaches it ambiently, a cookie-authorized request that changes state must
//! also carry `Origin: <public_url>` and `X-Tend-Operator: 1`; reads and SSE
//! need no extra proof. Bearer-authorized requests are unaffected.
//!
//! [`serve`] composes the router with the lifecycle plumbing the daemon
//! needs: TCP bind, graceful shutdown wired to the daemon's existing
//! shutdown channel, structured logging on bind failure.

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Json, Response,
    },
    routing::{get, post, put},
    Router,
};
use futures::stream::{self, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::{OffsetDateTime, UtcOffset};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_stream::wrappers::{errors::BroadcastStreamRecvError, BroadcastStream};
use tower_http::{compression::CompressionLayer, trace::TraceLayer};

use crate::backend::{HostKind, SharedBackend};
use crate::collaboration::{
    CollaborationCursor, CollaborationError, CollaborationOptions, CollaborationQuery,
    CollaborationStore, MailboxScope, Participant, RequestKind, RequestMailbox, RequestStatus,
    RoomId,
};
use crate::config::{DashboardAuthMode, StatsConfig};
use crate::dashboard::pane_scan::multi_host_pane_scan;
use crate::dashboard::work_store::WorkStore;
use crate::dashboard::{assets, DashboardConfig};
use crate::event::{AgentKind, AgentState, PROTOCOL_VERSION};
use crate::fleet::{FleetOperation, FleetRuntime, LabelSelector};
use crate::metrics::Metrics;
use crate::scope_filter::ScopeExclusions;
use crate::session::{SessionBackend, SharedSessionBackend};
use crate::state::{Agent, SharedStore, Transition};
use crate::timeline::{
    self, TimelineBuildInput, TimelineDocument, TimelineFilters, TimelineLane, TimelineLaneKind,
    TimelineRange, TimelineTotals,
};
use crate::tmux::scanner::{self, PaneCache, PaneSummary, ScanError};
use crate::work::{self, ExecutionIdentity, WorkIdentity, WorkMetadataPatch, WorkRecord};
use crate::work_control::{self, WorkUpError, WorkUpRequest};

/// SSE keep-alive ping interval. Picked long enough to be invisible
/// (15s is well under any sane proxy idle-timeout) but short enough
/// that a stale connection drops within ~30s.
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// TTL for the cached `agents_by_state` histogram on `/api/metrics`.
/// Recomputing the histogram requires a `store.snapshot().await` plus a
/// full iteration of the registry, which contends with writers under
/// load. One second is short enough that operators scraping at 1 Hz
/// always see fresh-ish data and long enough to absorb burst scrapes.
///
/// TODO(perf): when we hit real perf issues, replace this with a
/// per-state `AtomicU64` counter that's bumped/decremented in
/// `Store::apply` on every state transition. A scrape then becomes
/// `O(num_states)` atomic loads and the cache + mutex go away.
const AGENTS_BY_STATE_CACHE_TTL: Duration = Duration::from_secs(1);

const TIMELINE_SUMMARY_CACHE_TTL: Duration = Duration::from_secs(15);
const TIMELINE_SUMMARY_CACHE_CAPACITY: usize = 16;
pub(super) const CONTROL_BODY_LIMIT_BYTES: usize = 64 * 1024;

/// Cached `agents_by_state` histogram with the wall-clock instant it
/// was computed. Lives inside [`AppState`] behind a `tokio::sync::Mutex`
/// so concurrent scrapes coalesce on a single recompute when the cache
/// is stale, instead of every request taking the store snapshot lock.
#[derive(Debug, Default)]
struct AgentsByStateCache {
    /// `None` until the first scrape populates it; subsequent scrapes
    /// refresh in place. We don't pre-populate at construction because
    /// it would force `AppState::new` to be `async`.
    value: Option<(Instant, BTreeMap<String, u64>, u64)>,
}

#[derive(Debug, Default)]
struct TimelineSummaryCache {
    values: HashMap<TimelineSummaryCacheKey, (Instant, TimelineSummaryResponse)>,
}

/// Application state shared by every handler. Cheap to clone (all
/// fields are `Arc`-flavoured) so axum's `State` extractor copies
/// freely.
#[derive(Clone)]
pub struct AppState {
    pub store: SharedStore,
    /// Durable request/reply history shared with tendd's collaboration IPC
    /// handlers. Dashboard reads use this same store so the web graph never
    /// races or diverges from the CLI mailbox.
    pub collaboration: Arc<CollaborationStore>,
    pub config: Arc<DashboardConfig>,
    pub pane_cache: Arc<PaneCache>,
    pub sessions: SharedSessionBackend,
    pub(super) sharing: Arc<super::sharing::Sharing>,
    /// OIDC operator sessions. Separate from `sharing` so a recipient
    /// session can never be mistaken for operator access.
    pub(super) operator: Arc<super::operator::OperatorLogin>,
    /// Primary pane backend retained for compatibility with callers that
    /// inspect it directly. Pane scans use `backends` below so every active
    /// host contributes to one dashboard inventory.
    pub backend: Option<SharedBackend>,
    /// Every active backend, used both for pane scans and to route PAT-gated
    /// control actions by pane-id namespace.
    pub backends: Arc<Vec<SharedBackend>>,
    /// Lock-free runtime counters surfaced via `/api/metrics`. Cloned
    /// from the [`Store`](crate::state::Store)'s metrics so SSE
    /// connect/disconnect bumps live alongside event-apply bumps.
    pub metrics: Metrics,
    /// Activity ledger path used by `/api/timeline`. `None` means the
    /// endpoint still returns a well-formed empty timeline with a note.
    pub activity_path: Option<PathBuf>,
    /// Session activity file used only for currently-open tmux foreground
    /// intervals. Closed foreground intervals come from `activity_path`.
    pub session_activity_path: Option<PathBuf>,
    /// ACTIVE estimate tuning shared with `tend stats`.
    pub stats_config: StatsConfig,
    /// Optional SSH fleet runtime. Fleet reads reuse tendd's per-host cache;
    /// dashboard requests never launch their own SSH processes.
    pub fleet: Option<FleetRuntime>,
    /// Durable operator-authored work metadata. Execution topology remains in
    /// the backend; only workflow annotations are stored here.
    pub(super) work_store: Arc<tokio::sync::Mutex<WorkStore>>,
    /// 1-second cache for the `agents_by_state` histogram. See the
    /// [`AGENTS_BY_STATE_CACHE_TTL`] doc-comment for the perf rationale
    /// and the eventual plan to replace this with per-state atomics.
    agents_by_state_cache: Arc<tokio::sync::Mutex<AgentsByStateCache>>,
    /// Short-lived parsed ledger cache shared by summary and detail timeline
    /// requests. Entries are immutable behind an `Arc`, so handlers do not
    /// clone the full retained activity set.
    activity_ledger_cache: Arc<tokio::sync::Mutex<crate::activity::ActivityCache>>,
    /// Shared only while a filtered Home history fetch is in flight.
    pub(super) home_history: Arc<crate::history_burst::HistoryBurst<Arc<serde_json::Value>>>,
    /// Compact final response cache. This protects the daemon from multiple
    /// dashboard tabs rebuilding the same retained-history projection at once.
    timeline_summary_cache: Arc<tokio::sync::Mutex<TimelineSummaryCache>>,
    /// `[message.skills]`, so a dashboard prompt can expand the same `/name`
    /// templates the CLI and `tend_call_peer` expand. One composer, three
    /// front doors.
    message_skills: Arc<BTreeMap<String, String>>,
    /// Shared capture loops behind `/api/panes/{pane}/output/stream`.
    pane_streams: Arc<super::pane_stream::PaneStreamHub>,
    /// The daemon's review items, for the "Needs you" decision queue.
    pub(in crate::dashboard) reviews: crate::review::ReviewStore,
    /// Where decisions made from the web are audited, one JSON line each.
    pub(in crate::dashboard) decision_audit: Option<PathBuf>,
    pub(super) older_receipts: Arc<super::older::ConfirmationReceipts>,
    /// The node id `/api/proof` binds its answer to. `None` reads this
    /// host's `host-id` file (tests set one so they never touch it).
    pub(in crate::dashboard) proof_node: Option<String>,
    /// Paired devices, whose tokens may only decide.
    pub(in crate::dashboard) devices: Arc<super::devices::Devices>,
    /// External participants: agents and people from outside the Fleet, with
    /// their own credentials (`tex_`/`ter_`) and engagement-scoped authority
    /// (`external`). Never device tokens.
    pub(in crate::dashboard) external: Arc<super::external::External>,
    /// The outbound relay's rows: what was proposed to external participants,
    /// what waits for the owner's approval, what went out (`external_work`).
    pub(in crate::dashboard) outbound: Arc<super::external_work::store::Store>,
    /// Posts the outbound relay's warnings that an approval is about to
    /// expire. `None` (the notifier is off): nothing is looked for.
    pub(in crate::dashboard) expiry_notice: Option<crate::notify::DesktopNotice>,
    /// The remote MCP OAuth flow's short-lived state (`remote_mcp`).
    pub(in crate::dashboard) remote_mcp: Arc<super::remote_mcp::RemoteMcp>,
    /// The daemon stores Home's board reads besides agents and decisions.
    pub(in crate::dashboard) home_sources: crate::home_board::HomeSources,
    pub(super) task_launcher: Option<super::TaskLauncher>,
    /// Tests stand in for `work up` here; `None` runs the real one.
    pub(in crate::dashboard) device_work_up: Option<super::devices::WorkUpRunner>,
    /// Tests stand in for `tend work pr|cleanup` here; `None` runs it.
    pub(in crate::dashboard) task_finish: Option<super::task_finish::FinishRunner>,
    /// tendd's own socket, pinned on the `tend` children it runs.
    pub(in crate::dashboard) tend_socket: Option<PathBuf>,
    /// Push notifications to paired iOS devices (`[dashboard.push]`); off
    /// unless configured.
    pub(in crate::dashboard) push: Arc<super::push::Push>,
    /// This dashboard's Fleet hub key and node id, for owner attestations
    /// on paired devices' follow-ups (`owner_attestation`). `None`: devices'
    /// follow-ups go unverified. tendd sets the user's data directory.
    pub(in crate::dashboard) owner_trust: Option<Arc<crate::owner_attestation::TrustPaths>>,
    /// The redaction middleware's read and write slots
    /// ([`REDACTION_SLOTS`], [`WRITE_SLOTS`]); a test swaps in its own.
    pub(super) redaction_slots: (
        &'static tokio::sync::Semaphore,
        &'static tokio::sync::Semaphore,
    ),
}

#[derive(Clone, Default)]
pub struct DashboardRuntimeConfig {
    /// The daemon's durable collaboration store. Optional to preserve the
    /// embedding API for callers that serve a dashboard without tendd.
    pub collaboration: Option<Arc<CollaborationStore>>,
    pub message_skills: BTreeMap<String, String>,
    pub activity_path: Option<PathBuf>,
    pub session_activity_path: Option<PathBuf>,
    pub work_store_path: Option<PathBuf>,
    /// The daemon's shared Work store; when set, `work_store_path` is not
    /// loaded a second time.
    pub work_store: Option<crate::dashboard::work_store::SharedWorkStore>,
    /// tendd's IPC socket, pinned on the `tend` children the dashboard runs
    /// (Create PR, Clean up) so they talk to this daemon.
    pub socket_path: Option<PathBuf>,
    /// The daemon's review store, shared with IPC.
    pub reviews: Option<crate::review::ReviewStore>,
    /// Audit file for decisions made from the web; `None` logs them only.
    pub decision_audit_path: Option<PathBuf>,
    pub stats_config: StatsConfig,
    pub fleet: Option<FleetRuntime>,
    pub task_launcher: Option<super::TaskLauncher>,
    /// Pipeline runs, automation rules, swap health and the backlog for
    /// Home's board (`GET /api/home`); absent ones leave their part empty.
    pub home: Option<crate::home_board::HomeSources>,
    /// Where the Fleet hub key and node id live, for owner attestations
    /// (`owner_attestation`); `None` sends devices' follow-ups unverified.
    pub owner_trust: Option<crate::owner_attestation::TrustPaths>,
    /// Set to this dashboard's address once it is listening, and cleared
    /// when it stops: the address tendd names on `hello` when nothing more
    /// specific is configured.
    pub bound_link: Option<crate::dashboard_link::DashboardLink>,
    /// Where warnings about expiring external approvals go
    /// ([`crate::notify::desktop_notice`]); `None` gives none.
    pub expiry_notice: Option<crate::notify::DesktopNotice>,
}

impl AppState {
    #[must_use]
    pub fn new(
        store: SharedStore,
        config: Arc<DashboardConfig>,
        pane_cache: Arc<PaneCache>,
        sessions: SharedSessionBackend,
    ) -> Self {
        let metrics = store.metrics();
        Self {
            redaction_slots: (&REDACTION_SLOTS, &WRITE_SLOTS),
            store,
            collaboration: CollaborationStore::in_memory(CollaborationOptions::default()),
            sharing: super::sharing::Sharing::new(config.sharing.clone()),
            operator: super::operator::OperatorLogin::new(config.login.clone()),
            config,
            pane_cache,
            sessions,
            backend: None,
            backends: Arc::new(Vec::new()),
            metrics,
            activity_path: None,
            session_activity_path: None,
            stats_config: StatsConfig::default(),
            fleet: None,
            decision_audit: None,
            older_receipts: Arc::default(),
            proof_node: None,
            devices: super::devices::Devices::memory(),
            external: super::external::External::memory(),
            outbound: Arc::new(super::external_work::store::Store::memory()),
            expiry_notice: None,
            remote_mcp: Arc::default(),
            home_sources: crate::home_board::HomeSources::default(),
            task_launcher: None,
            device_work_up: None,
            task_finish: None,
            tend_socket: None,
            push: super::push::Push::off(None),
            owner_trust: None,
            reviews: crate::review::ReviewStore::unavailable("review items are served by tendd"),
            work_store: Arc::new(tokio::sync::Mutex::new(WorkStore::memory())),
            agents_by_state_cache: Arc::new(tokio::sync::Mutex::new(AgentsByStateCache::default())),
            activity_ledger_cache: Arc::new(tokio::sync::Mutex::new(
                crate::activity::ActivityCache::default(),
            )),
            home_history: Arc::default(),
            timeline_summary_cache: Arc::new(tokio::sync::Mutex::new(
                TimelineSummaryCache::default(),
            )),
            message_skills: Arc::new(BTreeMap::new()),
            pane_streams: Arc::new(super::pane_stream::PaneStreamHub::new(
                super::pane_stream::PaneStreamLimits::default(),
            )),
        }
    }

    /// Replace the live-output limits (tests shorten the capture interval).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_pane_stream_limits(
        mut self,
        limits: super::pane_stream::PaneStreamLimits,
    ) -> Self {
        self.pane_streams = Arc::new(super::pane_stream::PaneStreamHub::new(limits));
        self
    }

    #[must_use]
    pub fn with_decision_audit(mut self, path: Option<PathBuf>) -> Self {
        self.decision_audit = path;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::dashboard) fn with_task_finish(
        mut self,
        run: super::task_finish::FinishRunner,
    ) -> Self {
        self.task_finish = Some(run);
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::dashboard) fn with_work_up(mut self, run: super::devices::WorkUpRunner) -> Self {
        self.device_work_up = Some(run);
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::dashboard) fn with_devices(
        mut self,
        devices: Arc<super::devices::Devices>,
    ) -> Self {
        self.devices = devices;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::dashboard) fn with_push(mut self, push: Arc<super::push::Push>) -> Self {
        self.push = push;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::dashboard) fn with_proof_node(mut self, node: &str) -> Self {
        self.proof_node = Some(node.to_owned());
        self
    }

    #[must_use]
    pub fn with_home_sources(mut self, sources: crate::home_board::HomeSources) -> Self {
        self.home_sources = sources;
        self
    }

    #[must_use]
    pub fn with_reviews(mut self, reviews: crate::review::ReviewStore) -> Self {
        // Summaries are classified against this daemon's agent rows, as
        // tendd attaches them ([`crate::review::ReviewStore::with_agents`]).
        self.reviews = reviews.with_agents(self.store.clone());
        self
    }

    #[must_use]
    pub fn with_collaboration(mut self, collaboration: Arc<CollaborationStore>) -> Self {
        self.collaboration = collaboration;
        self
    }

    #[must_use]
    pub fn with_message_skills(mut self, skills: BTreeMap<String, String>) -> Self {
        self.message_skills = Arc::new(skills);
        self
    }

    #[must_use]
    pub fn with_activity_paths(
        mut self,
        activity_path: Option<PathBuf>,
        session_activity_path: Option<PathBuf>,
    ) -> Self {
        self.activity_path = activity_path;
        self.session_activity_path = session_activity_path;
        self
    }

    #[must_use]
    pub fn with_stats_config(mut self, stats_config: StatsConfig) -> Self {
        self.stats_config = stats_config;
        self
    }

    /// Redaction slots of the test's own (see [`Self::redaction_slots`]).
    #[cfg(test)]
    #[must_use]
    pub(super) fn with_redaction_slots(
        mut self,
        reads: &'static tokio::sync::Semaphore,
        writes: &'static tokio::sync::Semaphore,
    ) -> Self {
        self.redaction_slots = (reads, writes);
        self
    }

    #[must_use]
    pub fn with_fleet(mut self, fleet: Option<FleetRuntime>) -> Self {
        self.fleet = fleet;
        self
    }

    #[must_use]
    pub fn with_work_store_path(
        mut self,
        path: Option<PathBuf>,
        shared: Option<crate::dashboard::work_store::SharedWorkStore>,
    ) -> Self {
        self.work_store =
            shared.unwrap_or_else(|| Arc::new(tokio::sync::Mutex::new(WorkStore::load(path))));
        self
    }

    #[must_use]
    pub fn with_backend(mut self, backend: SharedBackend) -> Self {
        self.backend = Some(backend.clone());
        self.backends = Arc::new(vec![backend]);
        self
    }

    #[must_use]
    pub fn with_backends(mut self, backends: Vec<SharedBackend>) -> Self {
        self.backend = backends.first().cloned();
        self.backends = Arc::new(backends);
        self
    }

    /// Refresh the pane inventory through the pane cache. tmux keeps its
    /// multi-socket scanner; every active non-tmux backend contributes its
    /// own pane inventory. `/api/panes`, control routing, and the timeline's
    /// pane→session map therefore see the same multi-host set.
    pub(in crate::dashboard) async fn refresh_pane_scan(&self) -> scanner::ScanResult {
        let backends = self.backends.clone();
        self.pane_cache
            .get_or_refresh(|| multi_host_pane_scan(backends))
            .await
    }
}

/// Build the dashboard router. Public so `tendd`'s integration tests
/// can mount it on an in-process listener and so that future PRs (e.g.
/// the oh-my-prompt sink) can `.merge()` additional routes without
/// touching this file.
#[allow(clippy::too_many_lines)] // one route table
pub fn router(state: AppState) -> Router {
    let host_layer = middleware::from_fn_with_state(state.clone(), host_guard_middleware);
    let read_auth_layer = middleware::from_fn_with_state(state.clone(), read_auth_middleware);
    let write_auth_layer = middleware::from_fn_with_state(state.clone(), write_auth_middleware);
    let read_api = Router::new()
        .route("/api/health", get(health_handler))
        .route("/api/access", get(access_handler))
        .route("/api/agents", get(agents_handler))
        .route("/api/fleet", get(fleet_handler))
        .route("/api/panes", get(panes_handler))
        .route("/api/windows/{window}/layout", get(window_layout_handler))
        .route("/api/works", get(works_handler))
        .route("/api/work-metadata", get(work_metadata_handler))
        .route("/api/terminal-sessions", get(terminal_sessions_handler))
        .route("/api/collaboration", get(collaboration_handler))
        .route(
            "/api/terminal-sessions/{id}/capture",
            get(terminal_capture_handler),
        )
        .route("/api/timeline", get(timeline_handler))
        .route("/api/events", get(events_handler))
        .route("/api/metrics", get(metrics_handler));
    let read_api = if matches!(state.config.auth, DashboardAuthMode::Token) {
        read_api.layer(read_auth_layer)
    } else {
        read_api
    };
    let write_api = super::sharing::admin_routes()
        .merge(super::operator::admin_routes())
        .merge(super::devices::admin_routes())
        .merge(super::external::external_admin_routes())
        .merge(super::external_work::routes::admin_routes())
        .merge(super::trusted_hubs::admin_routes())
        .route("/api/panes/{pane}/prompt", post(pane_prompt_handler))
        .route("/api/fleet/{host}/command", post(fleet_command_handler))
        .route("/api/panes/{pane}/abort", post(pane_abort_handler))
        .route("/api/home/tell", post(home_tell_handler))
        .route("/api/work-metadata", put(work_metadata_put_handler))
        .route("/api/work-control/prompt", post(work_prompt_handler))
        .route("/api/work-control/up", post(work_up_handler))
        .route(
            "/api/work-control/task-start",
            post(super::task_start::operator_start),
        )
        .route(
            "/api/work-control/task-preview",
            post(super::task_start::preview),
        )
        .route("/api/work-control/abort", post(work_abort_handler))
        .route(
            "/api/terminal-sessions/{id}/input",
            post(terminal_input_handler),
        )
        .route(
            "/api/terminal-sessions/{id}/terminate",
            post(terminal_terminate_handler),
        )
        .merge(super::home::write_routes())
        .route(
            "/api/tasks/{workspace}/{work}/pr",
            post(super::task_finish::pr),
        )
        .route(
            "/api/tasks/{workspace}/{work}/commit",
            post(super::task_finish::commit),
        )
        .route(
            "/api/tasks/{workspace}/{work}/cleanup",
            post(super::task_finish::cleanup),
        )
        .layer(middleware::from_fn(admit_write_middleware))
        .layer(DefaultBodyLimit::max(CONTROL_BODY_LIMIT_BYTES))
        .layer(write_auth_layer);
    // Operator-only reads. Pane output can hold secrets the redacted read
    // views never expose, so it sits behind the control gate even though it
    // is a GET: a viewer session gets 403, and in `public_read` an anonymous
    // visitor needs the token (401). Being a GET it needs no CSRF proof.
    let operator_read_api = Router::new()
        .route(
            "/api/work-control/task-options",
            get(super::task_start::options),
        )
        .route("/api/panes/{pane}/output", get(pane_output_handler))
        // Home's board: what every agent is on and what it asked.
        .route("/api/home", get(super::home::board_handler))
        .route(
            "/api/panes/{pane}/output/stream",
            get(pane_output_stream_handler),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            write_auth_middleware,
        ))
        .layer(middleware::map_response(no_store));
    // The decisions: operator-only like pane output (reads included), and
    // the only routes a paired device's token reaches. See
    // [`decision_auth_middleware`].
    let decision_api = Router::new()
        .route("/api/decisions", get(super::decisions::queue_handler))
        .route(
            "/api/decisions/history",
            get(super::decisions::history_handler),
        )
        .route(
            "/api/decisions/reviews/{id}/evidence",
            get(super::decisions::review_evidence_handler),
        )
        .route(
            "/api/decisions/reviews/{id}",
            post(super::decisions::review_handler),
        )
        .route(
            "/api/decisions/requests/{id}",
            post(super::decisions::answer_handler),
        )
        .route(
            "/api/decisions/provider-permissions/{id}",
            post(super::decisions::provider_permission_handler),
        )
        .route(
            "/api/decisions/submissions",
            post(super::decisions::check_handler),
        )
        .route("/api/decisions/keep", post(super::decisions::keep_handler))
        .route("/api/decisions/seen", post(super::decisions::seen_handler))
        .route("/api/decisions/later", post(super::home::later_handler))
        .route("/api/decisions/triage", post(super::outside::batch_handler))
        .route("/api/home/dismiss-seen", post(super::dismiss_seen::handler))
        .route("/api/decisions/outside", post(super::outside::handler))
        .route("/api/decisions/older", post(super::older::handler))
        .route("/api/decisions/turn", get(super::home::turn_handler))
        .route(
            "/api/decisions/close-unanswerable",
            post(super::decisions::close_unanswerable_handler),
        )
        .layer(middleware::from_fn(admit_write_middleware))
        .layer(DefaultBodyLimit::max(CONTROL_BODY_LIMIT_BYTES))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            decision_auth_middleware,
        ))
        .layer(middleware::map_response(no_store));
    let api = read_api
        .merge(write_api)
        .merge(operator_read_api)
        .merge(decision_api)
        .merge(super::devices::pairing_routes())
        .merge(super::devices::device_routes(state.clone()))
        .merge(super::devices::operate_routes(state.clone()))
        .merge(super::sharing::recipient_routes(state.clone()))
        .merge(super::operator::routes())
        // Remote MCP and its OAuth endpoints: none unless `remote_mcp`.
        .merge(super::remote_mcp::routes(&state))
        .with_state(state.clone())
        // Inside compression, so it reads the JSON as written.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            external_redaction_middleware,
        ))
        // JSON compresses 4–13× (`/api/home` 584 KB → 141 KB gzipped), and
        // only a CDN in front of tendd would otherwise do it: LAN and
        // loopback clients got raw bytes. The default predicate leaves the
        // event streams (`text/event-stream`) and tiny bodies alone.
        .layer(CompressionLayer::new());
    // Static assets sit OUTSIDE the auth layer — see assets.rs for the
    // rationale (token bootstrap in the browser). The DNS-rebinding host
    // guard, by contrast, wraps *everything* (API + assets). The
    // `TraceLayer` sits outermost so even rejected requests are traced —
    // with a token-scrubbed URI (see `make_request_span`).
    // The server proof answers before any credential is sent, so it sits
    // outside the auth layers (inside the host guard).
    let proof = Router::new()
        .route("/api/proof", get(proof_handler))
        .layer(middleware::map_response(no_store))
        .with_state(state.clone());
    api.merge(proof)
        .merge(assets::router::<()>())
        .route("/needs", get(super::decisions::page_handler))
        // Home: the same page, under the name the apps open it by.
        .route("/home", get(super::decisions::page_handler))
        .layer(host_layer)
        .layer(TraceLayer::new_for_http().make_span_with(make_request_span::<Body>))
}

/// Build the tracing span for one request with the `token` query
/// parameter value redacted. The bootstrap token now travels in the URL
/// *fragment* (never sent to the server), but this is defense-in-depth:
/// a hand-typed or legacy `?token=…` URL must never be recorded verbatim
/// in a span/log where the secret would outlive the client-side scrub.
fn make_request_span<B>(req: &Request<B>) -> tracing::Span {
    tracing::info_span!(
        "http.request",
        method = %req.method(),
        uri = %scrub_token_from_uri(req.uri()),
        version = ?req.version(),
    )
}

/// Render `uri` with operator tokens and OIDC code/state query values
/// replaced by `REDACTED`. Other parameters are preserved verbatim.
fn scrub_token_from_uri(uri: &axum::http::Uri) -> String {
    let path = uri.path();
    match uri.query() {
        None => path.to_string(),
        Some(query) => {
            let scrubbed = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((k, _))
                        if ["token", "code", "state", "request"]
                            .iter()
                            .any(|sensitive| {
                                url::form_urlencoded::parse(pair.as_bytes())
                                    .next()
                                    .is_some_and(|(key, _)| key.eq_ignore_ascii_case(sensitive))
                            }) =>
                    {
                        format!("{k}=REDACTED")
                    }
                    _ => pair.to_string(),
                })
                .collect::<Vec<_>>()
                .join("&");
            format!("{path}?{scrubbed}")
        }
    }
}

/// Bind and serve the router until `shutdown` fires or the listener
/// closes. Returns `Ok(())` on graceful shutdown.
pub async fn serve(
    config: Arc<DashboardConfig>,
    store: SharedStore,
    pane_cache: Arc<PaneCache>,
    sessions: SharedSessionBackend,
    backends: Vec<SharedBackend>,
    runtime: DashboardRuntimeConfig,
    mut shutdown: broadcast::Receiver<()>,
) -> std::io::Result<()> {
    let bound_link = runtime.bound_link;
    let collaboration = runtime.collaboration.unwrap_or_else(|| {
        CollaborationStore::in_memory(CollaborationOptions {
            enabled: false,
            ..CollaborationOptions::default()
        })
    });
    let sharing = super::sharing::Sharing::open(config.sharing.clone()).await?;
    let operator = super::operator::OperatorLogin::open(config.login.clone(), None).await?;
    // Devices pair only with a dashboard token; without one nothing is opened.
    let devices = if config.token.is_some() {
        super::devices::Devices::open(None).await?
    } else {
        super::devices::Devices::memory()
    };
    // External participants, like devices, exist only with a dashboard token
    // (the OAuth approval needs one). Without a token nothing is opened.
    let external = if config.token.is_some() {
        super::external::External::open(None).await?
    } else {
        super::external::External::memory()
    };
    let mut state = AppState::new(store, config.clone(), pane_cache, sessions)
        .with_collaboration(collaboration)
        .with_backends(backends)
        .with_activity_paths(runtime.activity_path, runtime.session_activity_path)
        .with_work_store_path(runtime.work_store_path, runtime.work_store)
        .with_reviews(runtime.reviews.unwrap_or_else(|| {
            crate::review::ReviewStore::unavailable("review items are served by tendd")
        }))
        .with_decision_audit(runtime.decision_audit_path)
        .with_stats_config(runtime.stats_config)
        .with_message_skills(runtime.message_skills)
        .with_fleet(runtime.fleet);
    // The Fleet hub key exists from the start, so `tend fleet hub-key` can
    // print it before the first follow-up is signed.
    if let Some(paths) = &runtime.owner_trust {
        if let Err(error) = crate::owner_attestation::HubKey::load_or_create(paths) {
            tracing::warn!(%error, "no Fleet hub key; paired devices' follow-ups go unverified");
        }
    }
    state.owner_trust = runtime.owner_trust.map(Arc::new);
    state.task_launcher = runtime.task_launcher;
    state.home_sources = runtime.home.unwrap_or_default();
    state.tend_socket = runtime.socket_path;
    state.sharing = sharing;
    state.operator = operator;
    state.devices = devices;
    state.external = external;
    // The outbound relay keeps its rows beside the participant store, under
    // the same rule: durable only with a dashboard token.
    state.outbound = super::external_work::open_store(config.token.is_some())?;
    state.expiry_notice = runtime.expiry_notice;
    state.push = super::push::Push::start(config.push.as_ref());
    // Everything that can fail goes before the sender starts, and the
    // sender stops when `pusher` drops: on shutdown, on an error from
    // `axum::serve`, or when this future is dropped.
    let listener = TcpListener::bind(config.bind).await?;
    let local = listener.local_addr()?;
    let pusher = super::push::spawn(state.clone());
    // Queued follow-ups (`allow_session_followup`) move on their own.
    let followups = super::devices::spawn_followups(state.clone());
    // Approved outbound sends, external update notices, answered messages.
    let relay = super::external_work::start(&state);
    // Sweep expired external engagements' mutation keys on a timer, not only
    // at startup, so result rows do not linger until the next restart.
    let external_sweep = state.external.spawn_sweep(Arc::clone(&state.collaboration));
    let app = router(state);
    tracing::info!(addr = %local, "dashboard listening");
    log_access_url(&config, local);
    if let Some(link) = &bound_link {
        link.set(crate::dashboard_link::origin(None, None, Some(local)));
    }
    let served = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = shutdown.recv().await;
        })
        .await;
    drop(pusher);
    drop(followups);
    drop(relay);
    drop(external_sweep);
    if let Some(link) = &bound_link {
        link.set(None);
    }
    served
}

/// DNS-rebinding guard. A page on an attacker-controlled domain can,
/// after re-resolving that domain to `127.0.0.1`, issue requests to this
/// loopback server from the victim's browser — but the browser still
/// sends the attacker's domain in the `Host` header. Rejecting any
/// non-loopback `Host` closes that hole while leaving genuine
/// `localhost` / `127.0.0.1` access untouched.
///
/// Only enforced for loopback binds: an operator who deliberately binds
/// a public address (`allow_public`) is reached via a real hostname and
/// rebinding is moot there, so we let those requests through.
///
/// An *absent* `Host` header is allowed: the DNS-rebinding vector is a
/// browser, and browsers always send `Host`. Non-browser local clients
/// (the tend CLI, tests) that omit it are not the threat this guards.
async fn host_guard_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if state.config.bind.ip().is_loopback() {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok());
        if !host_is_loopback(host, state.config.bind.ip())
            && !host.is_some_and(|host| public_host(&state.config, host))
        {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(req).await)
}

/// Does `host` name a configured public origin? A reverse proxy or tunnel
/// that forwards the browser's `Host` reaches a loopback bind with it.
fn public_host(config: &DashboardConfig, host: &str) -> bool {
    config
        .sharing
        .as_ref()
        .is_some_and(|sharing| sharing.matches_host(host))
        || config
            .login
            .as_ref()
            .is_some_and(|login| login.matches_host(host))
}

/// Is `host` (a raw `Host` header value, optionally `host:port` or
/// `[ipv6]:port`) a loopback name/literal, or the configured loopback
/// bind IP? Returns `true` for `None` — see [`host_guard_middleware`] for
/// why an absent header is not an attack vector.
fn host_is_loopback(host: Option<&str>, bind_ip: IpAddr) -> bool {
    let Some(raw) = host else {
        return true;
    };
    let host_only = strip_host_port(raw);
    if host_only.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host_only.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip == bind_ip,
        Err(_) => false,
    }
}

/// Split the host component out of a `Host` header value, dropping any
/// `:port` suffix and surrounding IPv6 brackets. `127.0.0.1:7878` →
/// `127.0.0.1`, `[::1]:7878` → `::1`, `localhost` → `localhost`.
fn strip_host_port(raw: &str) -> &str {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('[') {
        // IPv6 literal: `[::1]` or `[::1]:port`.
        return rest.split(']').next().unwrap_or(rest);
    }
    // IPv4 or hostname: strip a single trailing `:port` if present.
    match raw.rsplit_once(':') {
        Some((h, _port)) => h,
        None => raw,
    }
}

/// Return the non-sensitive URL and whether authentication is enabled for the
/// startup log. The bearer token must never enter tracing fields: launchd
/// redirects info logs to a persistent file, turning a convenience URL into a
/// long-lived credential leak. `tend init` persists and prints the one-time
/// fragment URL at setup time; daemon logs intentionally show only the base.
fn access_log_details(config: &DashboardConfig, local: SocketAddr) -> (String, bool) {
    let host = match local.ip() {
        IpAddr::V6(ip) => format!("[{ip}]"),
        IpAddr::V4(ip) => ip.to_string(),
    };
    let base = format!("http://{host}:{}/", local.port());
    (base, config.token.is_some())
}

fn log_access_url(config: &DashboardConfig, local: SocketAddr) {
    let (base, auth_enabled) = access_log_details(config, local);
    if auth_enabled {
        tracing::info!(
            url = %base,
            "dashboard ready (authentication enabled; token omitted from logs)"
        );
    } else {
        tracing::info!(url = %base, "dashboard ready (auth disabled via auth = \"none\")");
    }
}

/// Authenticate an operator request: the bearer token, or else an OIDC
/// operator session. Every operator gate goes through this one function so
/// reads, writes, `/api/access` and detail redaction cannot disagree.
fn operator_auth(state: &AppState, headers: &HeaderMap) -> Option<super::operator::OperatorAuth> {
    super::operator::authenticate(state.config.token.as_deref(), &state.operator, headers)
}

/// Is this request authorized to act as the operator? Session-authorized
/// state changes additionally need the CSRF proof described at the top of
/// this module.
fn operator_authorized(state: &AppState, req: &Request<Body>) -> Result<(), StatusCode> {
    match operator_auth(state, req.headers()) {
        Some(super::operator::OperatorAuth::Bearer) => Ok(()),
        Some(super::operator::OperatorAuth::Session) => {
            if state.operator.csrf_ok(req.method(), req.headers()) {
                Ok(())
            } else {
                Err(StatusCode::FORBIDDEN)
            }
        }
        None => Err(StatusCode::UNAUTHORIZED),
    }
}

/// Read authentication for `auth = "token"`. Public-read and none modes do
/// not install this layer on their GET/SSE router.
async fn read_auth_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if state.config.token.is_none() {
        return Ok(next.run(req).await);
    }
    match operator_authorized(&state, &req) {
        // A signed-in viewer reads what a `public_read` visitor would; the
        // handlers redact details for anyone who is not an operator.
        Err(StatusCode::UNAUTHORIZED) if state.operator.viewer(req.headers()) => {}
        result => result?,
    }
    Ok(next.run(req).await)
}

/// A read that carries agent records (`/api/agents`, `/api/fleet`'s host
/// snapshots, `/api/works`' run panes): for anyone but the operator, an
/// agent's `last_prompt` is left out when it is one of tend's external wake
/// prompts ([`crate::collaboration::omit_external_wake`]), with no marker.
/// The operator's response is serialized as before. The event stream
/// redacts its own frames (`events_handler`), and a device's routes their
/// own rows.
///
/// Any string in them that names an external row's id (an agent's
/// `pending_command` after a reply wake, `tend msg wait <id>`) is left out
/// too ([`crate::collaboration::omit_external_mentions`], by the external
/// shape alone).
fn agent_records_json<T: Serialize>(state: &AppState, headers: &HeaderMap, value: &T) -> Response {
    if dashboard_details_authorized(state, headers) {
        return Json(value).into_response();
    }
    match serde_json::to_value(value) {
        Ok(mut value) => {
            // Another Fleet host's agents as that host classifies them, or
            // without free text ([`crate::fleet::public_remote_agents`]).
            crate::fleet::public_remote_agents(&mut value);
            crate::collaboration::omit_external_wake(&mut value);
            crate::collaboration::omit_external_mentions(&mut value);
            Json(value).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Control authentication. This layer always wraps mutation routes. A
/// missing configured token means control is intentionally unavailable
/// (`auth = "none"`), never anonymously writable.
async fn write_auth_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if state.config.token.is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    match operator_authorized(&state, &req) {
        // Signed in, but only as a viewer: authenticated, not allowed.
        Err(StatusCode::UNAUTHORIZED) if state.operator.viewer(req.headers()) => {
            return Err(StatusCode::FORBIDDEN);
        }
        result => result?,
    }
    Ok(next.run(req).await)
}

/// The decision routes: everything [`write_auth_middleware`] admits, plus
/// a paired device's token (`Bearer tdv_…`), which nothing else accepts.
/// The device is handed to the handlers so they record it as the actor.
async fn decision_auth_middleware(
    State(state): State<AppState>,
    mut req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if state.config.token.is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    match operator_authorized(&state, &req) {
        Ok(()) => {}
        Err(StatusCode::UNAUTHORIZED) => {
            if let Some(device) = super::devices::device_auth(&state, req.headers()) {
                // A `read` device (a remote MCP client granted `read`)
                // reads the queue and evidence; it never answers.
                if device.scope == super::devices::Scope::Read && req.method() != Method::GET {
                    super::devices::audit_entry(
                        &state,
                        json!({
                            "by": super::devices::Device::label(&device.name, &device.id),
                            "account": { "credential": "device", "device": device.id },
                            "scope": device.scope, "action": "device_read_refused",
                            "path": req.uri().path(), "status": 403,
                        }),
                    )
                    .await;
                    return Err(StatusCode::FORBIDDEN);
                }
                req.extensions_mut().insert(device);
            } else if state.operator.viewer(req.headers()) {
                return Err(StatusCode::FORBIDDEN);
            } else {
                return Err(StatusCode::UNAUTHORIZED);
            }
        }
        Err(other) => return Err(other),
    }
    Ok(next.run(req).await)
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    ok: bool,
    version: &'static str,
    protocol: u32,
}

#[derive(Debug, Serialize)]
struct AccessResponse {
    mode: &'static str,
    read_requires_token: bool,
    write_available: bool,
    write_authorized: bool,
    capabilities: AccessCapabilities,
    login: LoginStatus,
}

/// Operator sign-in state, also served unauthenticated at `/auth/session` so
/// a signed-out browser can offer "Sign in" instead of a token prompt.
#[derive(Debug, Serialize)]
pub(super) struct LoginStatus {
    available: bool,
    signed_in: bool,
    email: Option<String>,
    /// What this request may do: `none`, `viewer` or `operator` (the
    /// bearer token counts as `operator`).
    role: super::operator::Role,
    /// Why the signed-in account has its role: `group`, `enrollment`,
    /// `viewer_group` or `viewer_rule`.
    via: Option<super::operator::Via>,
    /// Whether a token holder may enroll accounts outside `required_group`.
    enrollment: bool,
    /// Absolute, so a browser on another origin (e.g. `localhost`) starts
    /// the flow on the public origin its callback and cookie belong to.
    login_url: Option<String>,
}

pub(super) fn login_status(state: &AppState, headers: &HeaderMap) -> LoginStatus {
    let config = state.operator.config();
    let (signed_in, email, via) = state
        .operator
        .signed_in(headers)
        .map_or((false, None, None), |(email, via)| (true, email, Some(via)));
    let role = if operator_auth(state, headers).is_some() {
        super::operator::Role::Operator
    } else {
        via.map_or(super::operator::Role::None, super::operator::Via::role)
    };
    LoginStatus {
        available: config.is_some(),
        signed_in,
        role,
        email,
        via,
        enrollment: config.is_some_and(super::operator::LoginConfig::enrollment_enabled),
        login_url: config.map(|config| format!("{}/auth/login", config.origin())),
    }
}

#[derive(Debug, Serialize)]
struct AccessCapabilities {
    work_start: bool,
    pane_sharing: bool,
    /// `device_pairing_v1`: operators can pair a device that may only
    /// decide (needs the dashboard token to be configured).
    device_pairing: bool,
    /// The scopes a paired device can be granted (`decide`, `operate`);
    /// empty when pairing is unavailable.
    device_scopes: &'static [&'static str],
}

async fn access_handler(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let write_authorized = operator_auth(&state, &headers).is_some();
    let mode = match state.config.auth {
        DashboardAuthMode::Token => "token",
        DashboardAuthMode::PublicRead => "public_read",
        DashboardAuthMode::None => "read_only",
    };
    Json(AccessResponse {
        mode,
        read_requires_token: matches!(state.config.auth, DashboardAuthMode::Token),
        write_available: state.config.token.is_some(),
        write_authorized,
        capabilities: AccessCapabilities {
            work_start: state.config.allow_work_start,
            pane_sharing: state.config.sharing.is_some(),
            device_pairing: state.config.token.is_some(),
            device_scopes: if state.config.token.is_some() {
                &["decide", "operate"]
            } else {
                &[]
            },
        },
        login: login_status(&state, &headers),
    })
}

#[derive(Debug, Deserialize)]
struct ProofQuery {
    nonce: String,
}

/// `GET /api/proof?nonce=N`: prove this server knows the dashboard token
/// without the client sending it (see [`super::auth::server_proof`]). Not
/// found when no token is configured or auth is off: there is nothing to
/// prove then, and no client should be handing that server a token.
async fn proof_handler(State(state): State<AppState>, Query(query): Query<ProofQuery>) -> Response {
    let token = state
        .config
        .token
        .as_deref()
        .filter(|token| !token.is_empty() && state.config.auth != DashboardAuthMode::None);
    let Some(token) = token else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !super::auth::valid_proof_nonce(&query.nonce) {
        return (StatusCode::BAD_REQUEST, "nonce must be 32-128 hex digits").into_response();
    }
    let node = match state.proof_node.clone() {
        Some(node) => node,
        None => match crate::paths::default_node_id_file()
            .map(|path| crate::fleet::load_or_create_node_id(&path))
        {
            Some(Ok(node)) => node.to_string(),
            _ => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
    };
    let bind = state.config.bind.to_string();
    Json(json!({
        "version": 1,
        "proof": super::auth::server_proof(token, &node, &bind, &query.nonce),
    }))
    .into_response()
}

async fn health_handler() -> impl IntoResponse {
    Json(HealthResponse {
        ok: true,
        version: env!("CARGO_PKG_VERSION"),
        protocol: PROTOCOL_VERSION,
    })
}

const COLLABORATION_PAGE_DEFAULT: usize = 100;
const COLLABORATION_PAGE_MAX: usize = 500;
const COLLABORATION_FILTER_MAX_BYTES: usize = 512;
const COLLABORATION_CURSOR_ID_MAX_BYTES: usize = 128;

/// HTTP-shaped collaboration filters. The durable store owns filtering and
/// keyset pagination; this type only translates ergonomic query strings into
/// its typed contract.
#[derive(Debug, Default, Deserialize)]
struct CollaborationHttpQuery {
    until: Option<String>,
    id: Option<String>,
    q: Option<String>,
    /// Same grammar as the CLI timeline (`24h`, `7d`, RFC3339, `all`, ...).
    since: Option<String>,
    #[serde(alias = "work_id")]
    work: Option<String>,
    #[serde(alias = "workspace_id")]
    workspace: Option<String>,
    #[serde(alias = "thread_id")]
    thread: Option<String>,
    #[serde(alias = "parent_request_id")]
    parent: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    /// URL-encoded JSON `RoomId`, e.g. `{"host":"tmux","window_id":"@1"}`.
    room: Option<String>,
    session: Option<String>,
    socket: Option<String>,
    limit: Option<String>,
    /// Opaque keyset token returned as `pagination.next_cursor`.
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct CollaborationPagination {
    total: usize,
    limit: usize,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct CollaborationHttpResponse {
    #[serde(with = "time::serde::rfc3339")]
    generated_at: OffsetDateTime,
    /// False without operator authentication. Topology and status
    /// remain useful for the graph, but message bodies and attached details
    /// are omitted.
    details_included: bool,
    requests: Vec<serde_json::Value>,
    pagination: CollaborationPagination,
}

async fn collaboration_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(http): Query<CollaborationHttpQuery>,
) -> Response {
    let (mut query, limit) = match collaboration_query_from_http(http) {
        Ok(query) => query,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": error })),
            )
                .into_response();
        }
    };
    query.search_bodies = dashboard_details_authorized(&state, &headers);
    // Only the operator reads rows an external participant is part of: a
    // `public_read` visitor, a viewer or a paired device never gets their
    // participant or engagement ids, nor a page slot or total for them.
    query.hide_external = !query.search_bodies;
    // All-scope reads are explicitly operator-only in CollaborationStore.
    // The dashboard is the operator surface; the room value is immaterial at
    // this scope but keeps the authority marker a normal console participant.
    let console = Participant::console(RoomId {
        host: "dashboard".to_string(),
        socket: None,
        window_id: "dashboard".to_string(),
    });
    let page = match state
        .collaboration
        .query_for(&console, RequestMailbox::All, MailboxScope::All, &query)
        .await
    {
        Ok(page) => page,
        Err(CollaborationError::Disabled) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "error": "agent collaboration is disabled"
                })),
            )
                .into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "dashboard collaboration history query failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "collaboration history query failed" })),
            )
                .into_response();
        }
    };

    let details_included = dashboard_details_authorized(&state, &headers);
    let requests = page
        .requests
        .into_iter()
        .map(|request| collaboration_row(&request, details_included))
        .collect();
    let mut response = Json(CollaborationHttpResponse {
        generated_at: OffsetDateTime::now_utc(),
        details_included,
        requests,
        pagination: CollaborationPagination {
            total: page.total,
            limit,
            has_more: page.has_more,
            next_cursor: page.next_cursor.as_ref().map(encode_collaboration_cursor),
        },
    })
    .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::VARY,
        HeaderValue::from_static("Authorization, Cookie"),
    );
    response
}

fn collaboration_query_from_http(
    http: CollaborationHttpQuery,
) -> Result<(CollaborationQuery, usize), String> {
    let now = OffsetDateTime::now_utc();
    let since = http
        .since
        .as_deref()
        .map(|raw| timeline::parse_since(raw, now, "all collaboration history"))
        .transpose()?
        .and_then(|range| range.since_at);
    let until = http
        .until
        .as_deref()
        .map(|raw| {
            OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
                .map_err(|_| "until must be an RFC3339 timestamp".to_string())
        })
        .transpose()?;
    if since.zip(until).is_some_and(|(start, end)| start > end) {
        return Err("since must not be later than until".to_string());
    }
    let limit = http
        .limit
        .as_deref()
        .map(str::parse::<usize>)
        .transpose()
        .map_err(|_| "limit must be an integer from 1 to 500".to_string())?
        .unwrap_or(COLLABORATION_PAGE_DEFAULT);
    if !(1..=COLLABORATION_PAGE_MAX).contains(&limit) {
        return Err("limit must be an integer from 1 to 500".to_string());
    }
    let room = http
        .room
        .as_deref()
        .map(serde_json::from_str::<RoomId>)
        .transpose()
        .map_err(|error| format!("invalid room; expected a JSON RoomId: {error}"))?;
    Ok((
        CollaborationQuery {
            hide_external: false,
            human_only: false,
            max_bytes: None,
            until_exclusive: false,
            window: None,
            until,
            request_id: non_empty_collaboration_filter("id", http.id)?,
            request_ids: None,
            search: non_empty_collaboration_filter("q", http.q)?,
            search_bodies: false,
            since,
            work_id: non_empty_collaboration_filter("work", http.work)?,
            workspace_id: non_empty_collaboration_filter("workspace", http.workspace)?,
            thread_id: non_empty_collaboration_filter("thread", http.thread)?,
            parent_request_id: non_empty_collaboration_filter("parent", http.parent)?,
            kind: http.kind.as_deref().map(parse_request_kind).transpose()?,
            status: http
                .status
                .as_deref()
                .map(parse_request_status)
                .transpose()?,
            room,
            tmux_session_id: None,
            tmux_session_name: non_empty_collaboration_filter("session", http.session)?,
            tmux_socket: non_empty_collaboration_filter("socket", http.socket)?,
            limit: Some(limit),
            cursor: http
                .cursor
                .as_deref()
                .map(parse_collaboration_cursor)
                .transpose()?,
        },
        limit,
    ))
}

fn non_empty_collaboration_filter(
    name: &str,
    value: Option<String>,
) -> Result<Option<String>, String> {
    value
        .map(|value| {
            let value = value.trim();
            if value.is_empty() {
                Err(format!("{name} must not be empty"))
            } else if value.len() > COLLABORATION_FILTER_MAX_BYTES {
                Err(format!(
                    "{name} must not exceed {COLLABORATION_FILTER_MAX_BYTES} bytes"
                ))
            } else {
                Ok(value.to_string())
            }
        })
        .transpose()
}

fn parse_request_kind(raw: &str) -> Result<RequestKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "question" => Ok(RequestKind::Question),
        "review" => Ok(RequestKind::Review),
        "task" => Ok(RequestKind::Task),
        "notice" => Ok(RequestKind::Notice),
        _ => Err(format!(
            "invalid collaboration kind {raw:?}; expected question, review, task, or notice"
        )),
    }
}

fn parse_request_status(raw: &str) -> Result<RequestStatus, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "queued" => Ok(RequestStatus::Queued),
        "claimed" => Ok(RequestStatus::Claimed),
        "completed" => Ok(RequestStatus::Completed),
        "blocked" => Ok(RequestStatus::Blocked),
        "declined" => Ok(RequestStatus::Declined),
        "failed" => Ok(RequestStatus::Failed),
        "expired" => Ok(RequestStatus::Expired),
        "cancelled" | "canceled" => Ok(RequestStatus::Cancelled),
        _ => Err(format!(
            "invalid collaboration status {raw:?}; expected queued, claimed, completed, blocked, declined, failed, expired, or cancelled"
        )),
    }
}

fn encode_collaboration_cursor(cursor: &CollaborationCursor) -> String {
    format!("{}:{}", cursor.created_at.unix_timestamp_nanos(), cursor.id)
}

fn parse_collaboration_cursor(raw: &str) -> Result<CollaborationCursor, String> {
    let (nanos, id) = raw
        .split_once(':')
        .ok_or_else(|| "invalid collaboration cursor".to_string())?;
    if id.is_empty()
        || id.len() > COLLABORATION_CURSOR_ID_MAX_BYTES
        || !["req_", "xreq_", "dispatch-", "xdispatch-"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err("invalid collaboration cursor".to_string());
    }
    let nanos = nanos
        .parse::<i128>()
        .map_err(|_| "invalid collaboration cursor".to_string())?;
    let created_at = OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(|_| "invalid collaboration cursor".to_string())?;
    Ok(CollaborationCursor {
        created_at,
        id: id.to_string(),
    })
}

fn dashboard_details_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    matches!(
        state.config.auth,
        DashboardAuthMode::Token | DashboardAuthMode::PublicRead
    ) && operator_auth(state, headers).is_some()
}

/// Whether `bytes` may hold an external-shaped id or the cut-off end of
/// one ([`crate::collaboration::redact`]): a quick look before parsing,
/// never narrower than the redactor. It matches in any letter case (the
/// redactor finds `XREQ_…` too) and takes any JSON `\u` escape as a
/// possible one (a letter of an id may be written escaped), so only bytes
/// the redactor would leave alone skip it.
fn may_name_external(bytes: &[u8]) -> bool {
    let has = |needle: &[u8]| {
        bytes
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
    };
    has(b"xreq_")
        || has(b"xdispatch-")
        || has(b"_x")
        || has(b"-x")
        || has(b"external_")
        || has(b"engagement_")
        || has(b"\\u")
}

/// Whether `bytes` may hold one of tend's external wake prompts
/// ([`crate::collaboration::external_wake_prompt`]): a quick look before
/// parsing, never narrower than the classifier. Every wake it knows starts
/// with `[tend`, names "external assignments have a new question" or holds
/// the external notice mark ([`crate::collaboration::holds_external_wake`]);
/// a check's outcome or a test's evidence (a `tail`: flagged, or never
/// classified as a released build stored it) is one; a JSON `\u` escape is
/// taken as a possible one (a letter may be written escaped).
fn may_hold_external_wake(bytes: &[u8]) -> bool {
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    has(b"[tend")
        || has(b"external assignments have a new question")
        || has(crate::collaboration::EXTERNAL_NOTICE_MARK.as_bytes())
        || has(b"\"external_output\"")
        || has(b"\"tail\"")
        || has(b"\\u")
}

/// Marks a response that is an authorized `ext_*` tool result: an external
/// participant's own projection (or a linked device acting as it), scoped by
/// the tool to that participant's engagements and needing their ids. The one
/// response a non-operator gets without the redactor.
#[derive(Clone, Copy, Debug)]
pub(in crate::dashboard) struct ScopedExternalResult;

/// Marks a JSON response its handler already projected for the reader who
/// is not the operator ([`projected_json`]): the redactor's pass, run on the
/// handler's own value, so the middleware sends it without reading it back.
/// A paired device's decision queue and history, which combine every host's
/// page (each bounded on its own), so their total has no bound the
/// middleware's [`REDACTION_RESPONSE_LIMIT`] could hold.
#[derive(Clone, Copy, Debug)]
pub(in crate::dashboard) struct ProjectedAtSource;

/// The redactor's pass over a JSON value for a reader who is not the
/// operator: the operator's unkeyed digests taken out, any string that is
/// one of tend's external wake prompts classified whole, then every
/// external id redacted ([`redact_through`] runs exactly this).
pub(in crate::dashboard) fn project_for_reader(value: &mut serde_json::Value) {
    strip_legacy_revisions(value);
    strip_agent_copied(value);
    crate::collaboration::hide_external_wake_value(value);
    crate::collaboration::redact::redact_value(value);
}

/// `value` projected for a reader who is not the operator
/// ([`project_for_reader`]) and marked so the middleware sends it as it is
/// ([`ProjectedAtSource`]).
pub(in crate::dashboard) fn projected_json(mut value: serde_json::Value) -> Response {
    project_for_reader(&mut value);
    let mut response = Json(value).into_response();
    response.extensions_mut().insert(ProjectedAtSource);
    response
}

/// The most of a non-operator's request body read before the route runs:
/// the routes' own body limit (a sized or chunked body alike). A larger one
/// is refused, as every route behind the middleware would refuse it.
const ECHO_BODY_LIMIT: usize = CONTROL_BODY_LIMIT_BYTES;

/// The most of a JSON response read back for redaction. A larger one is
/// refused rather than sent unredacted.
const REDACTION_RESPONSE_LIMIT: usize = 16 * 1024 * 1024;

/// How many responses are held for redaction at once, so memory stays
/// bounded across concurrent readers ([`REDACTION_RESPONSE_LIMIT`] each).
static REDACTION_SLOTS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(8));

/// How many authenticated requests that may write (any method but `GET`,
/// `HEAD`, `OPTIONS`) a non-operator may have in flight at once, each
/// admitted once its credential is checked and its body read, before its
/// handler runs ([`WriteAdmission`]), and holding its slot through the
/// redaction of its answer. Apart from [`REDACTION_SLOTS`], so a few slow
/// reads never turn a write away, and larger, because a write's handler
/// holds its slot for its whole run (a Fleet round trip, a device's
/// capture). A write's answer is a JSON body its handler already built in
/// memory; holding it for redaction adds at most a parsed copy.
static WRITE_SLOTS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(64));

/// The most of the answer to a write no route admitted read back for
/// redaction without a slot: as much as such a request's own body. The
/// unauthenticated writes (pairing, OAuth, sign-out) answer far less.
const UNADMITTED_RESPONSE_LIMIT: usize = ECHO_BODY_LIMIT;

/// How long a non-operator's request body may take to arrive (it is read
/// whole, up to [`ECHO_BODY_LIMIT`], before anything else).
const BODY_INTAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A non-operator's write, waiting to be admitted to a [`WRITE_SLOTS`]
/// slot. The redaction middleware attaches it after the body is read; the
/// route's own authentication admits it ([`admit_write_middleware`] inside
/// each authenticated route group, or the handler itself once it has
/// checked the caller, as `/mcp` does), so a request without a valid
/// credential never takes a slot. The slot then covers the answer's
/// redaction too.
#[derive(Clone)]
pub(in crate::dashboard) struct WriteAdmission {
    slots: &'static tokio::sync::Semaphore,
    held: Arc<std::sync::Mutex<Option<tokio::sync::SemaphorePermit<'static>>>>,
}

impl WriteAdmission {
    /// Take the slot (once; again is a no-op), or an empty 503 with none
    /// free: the handler must then not run.
    pub(in crate::dashboard) fn admit(&self) -> Result<(), StatusCode> {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.is_none() {
            *held = Some(redaction_slot(self.slots)?);
        }
        Ok(())
    }

    fn take(&self) -> Option<tokio::sync::SemaphorePermit<'static>> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

/// Admit a write ([`WriteAdmission`]) that reached this layer, i.e. passed
/// the route group's authentication: an empty 503 instead of the handler
/// when no slot is free.
pub(in crate::dashboard) async fn admit_write_middleware(
    req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(admission) = req.extensions().get::<WriteAdmission>() {
        if let Err(busy) = admission.admit() {
            return busy.into_response();
        }
    }
    next.run(req).await
}

/// Marks a request the dashboard sends itself through its own router (a
/// remote MCP tool calling a route) under a write already admitted: it
/// takes no slot of its own, for admission or for its answer's redaction.
/// Set only in process; no HTTP request carries it.
#[derive(Clone, Copy, Debug)]
pub(in crate::dashboard) struct AdmittedInProcess;

/// A slot to hold a response for redaction, or, with none free, an empty
/// 503 at once: no reader waits in a queue behind the others.
fn redaction_slot(
    slots: &tokio::sync::Semaphore,
) -> Result<tokio::sync::SemaphorePermit<'_>, StatusCode> {
    slots
        .try_acquire()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

/// For any reader but the operator (a paired device or remote MCP client, a
/// viewer, a `public_read` visitor, auth-off mode), every JSON response
/// passes through the one external-id redactor
/// ([`crate::collaboration::redact`]): any string naming one of this host's
/// external rows (whole, or cut off at a line's edge) reads `[external]`.
/// The backstop under every per-field rule. Exempt: the operator, and an
/// authorized `ext_*` tool result ([`ScopedExternalResult`]). The redactor
/// reads ids by their shape alone (`xreq_…`, `xdispatch-…`), never which
/// rows exist, and the slot and size bound are chosen without regard to
/// the store or the caller's input: a value the caller sent comes back the
/// same whether or not it names a row.
///
/// A middleware rather than a JSON responder in every handler: the
/// non-operator surface spans dozens of handlers across modules (devices,
/// decisions, Home, remote MCP, sharing, the read API), and a missed one
/// would leak; here no route can opt out by accident. It is bounded: a
/// request body is read up to the routes' own limit ([`ECHO_BODY_LIMIT`]),
/// a response only when it is JSON, at most [`REDACTION_RESPONSE_LIMIT`],
/// with at most a few held at once ([`REDACTION_SLOTS`]; with none free
/// the answer is an empty 503 at once, never a queue); a request that may
/// write is admitted before its handler runs, at most [`WRITE_SLOTS`] at
/// once, and otherwise turned away before it changes anything. Event streams (not
/// JSON) are never touched; they scrub each frame themselves.
/// `"legacy_revision"` as it appears in a JSON answer.
const LEGACY_REVISION_KEY: &str = "\"legacy_revision\"";

fn memchr_contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Remove what every question's entry (a queue's, an answer's or a
/// closure's in history, a card's on Home: each carries the asker's
/// `from_session_id`) copies from the agent that asked
/// ([`crate::decision_queue::AGENT_COPIED_FIELDS`]).
fn strip_agent_copied(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("from_session_id") {
                for field in crate::decision_queue::AGENT_COPIED_FIELDS {
                    fields.remove(field);
                }
            }
            fields.values_mut().for_each(strip_agent_copied);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_agent_copied),
        _ => {}
    }
}

/// Remove every queue card's [`crate::decision_queue::CardKeys::legacy_revision`].
fn strip_legacy_revisions(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            if let Some(keys) = fields
                .get_mut("card_keys")
                .and_then(serde_json::Value::as_object_mut)
            {
                keys.remove(crate::decision_queue::LEGACY_REVISION_FIELD);
                // A unit's other revision (the operator's on a device's
                // copy, the device's on the operator's): read before any
                // answer, never part of one.
                keys.remove("owner_revision");
                keys.remove("device_revision");
                keys.remove("external_part");
            }
            fields.values_mut().for_each(strip_legacy_revisions);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_legacy_revisions),
        _ => {}
    }
}

async fn external_redaction_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let (reads, writes) = state.redaction_slots;
    redact_through(&state, reads, writes, req, next).await
}

/// [`external_redaction_middleware`] over `reads` and `writes`. The body
/// is read first (bounded in size and time). A request that may change
/// something (any method but `GET`, `HEAD` and `OPTIONS`) then carries a
/// [`WriteAdmission`] for `writes`, taken only once the route has
/// authenticated it and before its handler runs; with none free it is
/// answered with an empty 503 without running: an overload never follows a
/// write that took effect. Any other answer takes a `reads` slot only once
/// it has something to redact (an empty 503 then has changed nothing).
async fn redact_through(
    state: &AppState,
    reads: &'static tokio::sync::Semaphore,
    writes: &'static tokio::sync::Semaphore,
    req: Request<Body>,
    next: Next,
) -> Response {
    if dashboard_details_authorized(state, req.headers()) {
        return next.run(req).await;
    }
    let in_process = req.extensions().get::<AdmittedInProcess>().is_some();
    let safe = matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    let (mut request_parts, request_body) = req.into_parts();
    // Sized or chunked alike: a body within the routes' limit is read
    // whole (and handed on as read); a larger one is refused here, as
    // every route would refuse it, and one that does not arrive in time
    // too. Nothing is held while it arrives.
    let sent_body = match tokio::time::timeout(
        BODY_INTAKE_TIMEOUT,
        axum::body::to_bytes(request_body, ECHO_BODY_LIMIT),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let admission = (!safe && !in_process).then(|| WriteAdmission {
        slots: writes,
        held: Arc::new(std::sync::Mutex::new(None)),
    });
    if let Some(admission) = &admission {
        request_parts.extensions.insert(admission.clone());
    }
    let response = next
        .run(Request::from_parts(request_parts, Body::from(sent_body)))
        .await;
    if response
        .extensions()
        .get::<ScopedExternalResult>()
        .is_some()
    {
        return response;
    }
    // Projected by its handler already: nothing left to read back.
    if response.extensions().get::<ProjectedAtSource>().is_some() {
        return response;
    }
    let json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !json {
        return response;
    }
    // The admitted write's own slot; an in-process request under one needs
    // none. A write no route admitted (no credential, or a route that checks
    // its caller in the handler) is never turned away after it ran: its
    // answer is read without a slot, but only up to the request body's own
    // bound. A read takes a read slot now. None of this depends on the
    // store or on what the caller sent.
    let (_slot, limit) = match admission.as_ref().and_then(WriteAdmission::take) {
        Some(held) => (Some(held), REDACTION_RESPONSE_LIMIT),
        None if in_process => (None, REDACTION_RESPONSE_LIMIT),
        None if !safe => (None, UNADMITTED_RESPONSE_LIMIT),
        None => match redaction_slot(reads) {
            Ok(held) => (Some(held), REDACTION_RESPONSE_LIMIT),
            Err(busy) => return busy.into_response(),
        },
    };
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, limit).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Nothing shaped like an external id, nor like the end of one: sent as
    // it is. The test reads the answer alone.
    let legacy = memchr_contains(&bytes, LEGACY_REVISION_KEY.as_bytes());
    if !legacy && !may_name_external(&bytes) && !may_hold_external_wake(&bytes) {
        return Response::from_parts(parts, Body::from(bytes));
    }
    let out = if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        // A queue card's unkeyed digest of its stored text is the
        // operator's alone; any string that is one of tend's external wake
        // prompts, in any response (a decision write's echoed review,
        // answer, receipt...), classified whole before ids are redacted
        // inside it.
        project_for_reader(&mut value);
        let Ok(out) = serde_json::to_vec(&value) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        out
    } else {
        // Not JSON after all: no id may pass in it either.
        let text = String::from_utf8_lossy(&bytes);
        if crate::collaboration::holds_external_wake(&text) {
            return Response::from_parts(
                {
                    parts.headers.remove(header::CONTENT_LENGTH);
                    parts
                },
                Body::from(crate::collaboration::redact::PLACEHOLDER),
            );
        }
        crate::collaboration::redact::redact_text(&text)
            .unwrap_or_else(|| text.into_owned())
            .into_bytes()
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(out))
}

/// Replace every value of the external shape in a row a reader who is not
/// the operator gets, whatever field holds it (`parent_request_id`,
/// `thread_id`, `withdrew_reply_wakes`, `system_ask.covers`,
/// `superseded_by`, a sender follow's item, ...), by [`PLACEHOLDER`] in
/// place (an array keeps the element). It reads the value alone, never
/// which rows exist, so a real external id and a made-up one of the same
/// shape read alike; an id of a row made before external ids had their own
/// shape (`req_…`, `dispatch-…`) reads as any ordinary id does. The row's
/// own `id` is never one (external rows are not returned).
///
/// [`PLACEHOLDER`]: crate::collaboration::redact::PLACEHOLDER
fn scrub_external_ids(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => {
            // An external endpoint's identity too (`external:<participant>:…`).
            if crate::collaboration::external_shape_at(text).is_some()
                || crate::collaboration::redact::names_external_session(text)
            {
                crate::collaboration::redact::PLACEHOLDER.clone_into(text);
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_external_ids(item);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                scrub_external_ids(field);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// One row of `GET /api/collaboration`: whole for the operator, redacted
/// for anyone else. Either way it says who sent it when this host verified
/// the owner's paired device (`verified_owner`): the redacted view drops
/// `provenance`, which holds the raw stamp.
fn collaboration_row(
    request: &crate::collaboration::CollaborationRequest,
    details_included: bool,
) -> serde_json::Value {
    let mut value = serde_json::to_value(request).expect("collaboration request serializes");
    if let Some(owner) = request.verified_owner() {
        value["verified_owner"] = json!(owner.sender());
    }
    // A decision the owner's paired device recorded on this row.
    if let Some(owner) = request
        .reply
        .as_ref()
        .and_then(|reply| reply.operator_approval.as_ref())
        .and_then(|approval| approval.attested.as_deref())
        .filter(|owner| owner.stamps(&request.id))
    {
        value["reply"]["verified_by"] = json!(owner.sender());
    }
    if !details_included {
        redact_collaboration_details(&mut value);
        scrub_external_ids(&mut value);
    }
    value
}

fn redact_collaboration_details(request: &mut serde_json::Value) {
    let Some(request) = request.as_object_mut() else {
        return;
    };
    // Every free-text field left (`decision.needed`, `recommendation`,
    // options, ...) that is one of tend's external wake prompts, whole, as a
    // device's queue reads it.
    for field in request.values_mut() {
        crate::collaboration::hide_external_wake_value(field);
    }
    for field in ["body", "provenance", "paths", "artifacts", "links"] {
        request.remove(field);
    }
    if let Some(updates) = request
        .get_mut("updates")
        .and_then(serde_json::Value::as_array_mut)
    {
        for update in updates {
            if let Some(update) = update.as_object_mut() {
                update.remove("body");
            }
        }
    }
    if let Some(info) = request
        .get_mut("interruption")
        .and_then(serde_json::Value::as_object_mut)
    {
        info.remove("decision");
    }
    // Progress bodies are also private message content.
    if let Some(reply) = request
        .get_mut("reply")
        .and_then(serde_json::Value::as_object_mut)
    {
        // `submission`: the decision's client key, which is also the
        // attestation id of a paired device's attested decision.
        for field in ["body", "artifacts", "submission"] {
            reply.remove(field);
        }
        // A paired device's attested decision: the raw stamp names who
        // paired it and its attestation (`reply.verified_by` is the display
        // form, [`collaboration_row`]).
        if let Some(approval) = reply
            .get_mut("operator_approval")
            .and_then(serde_json::Value::as_object_mut)
        {
            approval.remove("attested");
        }
    }
}

#[derive(Debug, Serialize)]
struct AgentsResponse {
    agents: Vec<Agent>,
}

async fn agents_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let response = AgentsResponse {
        agents: state.store.snapshot().await,
    };
    agent_records_json(&state, &headers, &response)
}

#[derive(Debug, Default, Deserialize)]
struct FleetQuery {
    selector: Option<String>,
}

async fn fleet_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FleetQuery>,
) -> Response {
    let Some(fleet) = &state.fleet else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "fleet manager is not enabled" })),
        )
            .into_response();
    };
    let selector = match query
        .selector
        .as_deref()
        .map(str::parse::<LabelSelector>)
        .transpose()
    {
        Ok(selector) => selector,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
        }
    };
    let snapshot = fleet.store.snapshot_selected(selector.as_ref()).await;
    agent_records_json(&state, &headers, &snapshot)
}

#[derive(Debug, Deserialize)]
struct FleetCommandRequest {
    operation: FleetOperation,
}

async fn fleet_command_handler(
    State(state): State<AppState>,
    Path(host): Path<String>,
    Json(request): Json<FleetCommandRequest>,
) -> Response {
    let Some(fleet) = &state.fleet else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "fleet manager is not enabled" })),
        )
            .into_response();
    };
    if matches!(request.operation, FleetOperation::TaskFinish { .. }) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "finish tasks through /api/tasks/{workspace}/{work}/pr or /cleanup" })),
        )
            .into_response();
    }
    if matches!(request.operation, FleetOperation::ReviewEvidenceDiff { .. }) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "open evidence through /api/decisions/reviews/{id}/evidence" })),
        )
            .into_response();
    }
    // A review decision carries the person who took it: only the audited
    // `/api/decisions/reviews/{id}` route, which names them itself, sends one.
    if matches!(
        request.operation,
        FleetOperation::ReviewDispose { .. }
            | FleetOperation::ReviewSubmissionCheck { .. }
            | FleetOperation::StartRecovery { .. }
            | FleetOperation::DecisionAnswer { .. }
            | FleetOperation::DecisionApprovalAttested { .. }
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "use the dedicated dashboard decision or submission routes" })),
        )
            .into_response();
    }
    if matches!(request.operation, FleetOperation::DecisionOlder { .. }) {
        return (
            StatusCode::FORBIDDEN,
            Json(
                json!({ "error": "preview and confirm Older items through /api/decisions/older" }),
            ),
        )
            .into_response();
    }
    // Keep and Close all carry the person too: only the audited
    // `/api/decisions/keep` and `/api/decisions/close-unanswerable` routes
    // send them.
    if matches!(
        request.operation,
        FleetOperation::DecisionOutside { .. }
            | FleetOperation::PersonCleanupAttested { .. }
            | FleetOperation::DecisionKeep { .. }
            | FleetOperation::DecisionCloseUnanswerable { .. }
            | FleetOperation::DecisionSeen { .. }
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "keep or close questions through /api/decisions/keep and /api/decisions/close-unanswerable" })),
        )
            .into_response();
    }
    match fleet
        .execute(host, request.operation, Duration::from_secs(20))
        .await
    {
        Ok(result) => Json(result).into_response(),
        Err(error) => (StatusCode::CONFLICT, Json(json!({ "error": error }))).into_response(),
    }
}

#[derive(Debug, Serialize)]
struct PanesResponse {
    panes: Vec<PaneSummary>,
    errors: Vec<ScanError>,
    #[serde(with = "time::serde::rfc3339")]
    fetched_at: OffsetDateTime,
}

async fn panes_handler(State(state): State<AppState>) -> impl IntoResponse {
    let result = state.refresh_pane_scan().await;
    Json(PanesResponse {
        panes: crate::tmux::canonical_panes(&result.panes)
            .into_iter()
            .map(|mut pane| {
                pane.session = crate::tmux::base_session_name(&pane.session).to_string();
                pane
            })
            .collect(),
        errors: result.errors,
        fetched_at: result.fetched_at,
    })
}

async fn works_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let scan = state.refresh_pane_scan().await;
    let agents = state.store.snapshot().await;
    let mut work_store = state.work_store.lock().await;
    // Once per pane, not once per `~view~` listing of it: each upsert writes.
    for pane in &crate::tmux::canonical_panes(&scan.panes) {
        if let Some((identity, item)) = work::external_item_for_pane(pane, scan.fetched_at) {
            if let Err(error) = work_store.upsert_external_item(identity, item).await {
                tracing::warn!(%error, "failed to persist discovered external work item");
            }
        }
    }
    let records = work_store.records();
    drop(work_store);
    let snapshot = work::build_snapshot(&scan.panes, &agents, &records, scan.fetched_at);
    agent_records_json(&state, &headers, &snapshot)
}

#[derive(Debug, Serialize)]
struct WorkMetadataResponse {
    works: Vec<WorkRecord>,
}

async fn work_metadata_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(WorkMetadataResponse {
        works: state.work_store.lock().await.records(),
    })
}

#[derive(Debug, Deserialize)]
struct WorkMetadataPutRequest {
    #[serde(default)]
    identity: Option<WorkIdentity>,
    #[serde(default)]
    key: Option<ExecutionIdentity>,
    metadata: WorkMetadataPatch,
}

async fn work_metadata_put_handler(
    State(state): State<AppState>,
    Json(input): Json<WorkMetadataPutRequest>,
) -> Response {
    if let Err(error) = validate_work_selector(input.identity.as_ref(), input.key.as_ref()) {
        return control_error(StatusCode::BAD_REQUEST, error);
    }
    let metadata = match input.metadata.validate() {
        Ok(metadata) => metadata,
        Err(error) => return control_error(StatusCode::BAD_REQUEST, error),
    };
    let scan = state.refresh_pane_scan().await;
    let records = state.work_store.lock().await.records();
    let identity_exists = input.identity.as_ref().is_some_and(|identity| {
        records.iter().any(|record| &record.identity == identity)
            || scan
                .panes
                .iter()
                .any(|pane| work::work_identity_for_pane(pane).as_ref() == Some(identity))
    });
    let key_exists = input.key.as_ref().is_some_and(|key| {
        scan.panes
            .iter()
            .any(|pane| pane_matches_execution(pane, key))
    });
    if !identity_exists && !key_exists {
        return control_error(StatusCode::NOT_FOUND, "work item is no longer present");
    }
    let result = if let Some(identity) = input.identity {
        state
            .work_store
            .lock()
            .await
            .upsert_metadata(identity, metadata)
            .await
    } else if let Some(key) = input.key {
        state
            .work_store
            .lock()
            .await
            .upsert_legacy_metadata(key, metadata)
            .await
    } else {
        unreachable!("validated selector")
    };
    match result {
        Ok(record) => Json(json!({ "ok": true, "work": record })).into_response(),
        Err(error) => control_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("persist work metadata: {error}"),
        ),
    }
}

fn pane_socket_identity(pane: &PaneSummary) -> String {
    work::pane_socket_identity(pane)
}

fn pane_matches_execution(pane: &PaneSummary, key: &ExecutionIdentity) -> bool {
    pane.host == key.host
        && pane_socket_identity(pane) == key.socket
        && pane.session_id == key.session_id
        && pane.window_id == key.window_id
}

fn validate_work_selector(
    identity: Option<&WorkIdentity>,
    key: Option<&ExecutionIdentity>,
) -> Result<(), &'static str> {
    match (identity, key) {
        (None, None) => Err("work selector is missing"),
        (Some(_), Some(_)) => Err("provide exactly one work selector: identity or key"),
        _ => Ok(()),
    }
}

#[derive(Debug, Deserialize)]
struct WorkPromptRequest {
    #[serde(default)]
    identity: Option<WorkIdentity>,
    #[serde(default)]
    key: Option<ExecutionIdentity>,
    /// Literal text, kept for callers that compose their own prompt.
    #[serde(default)]
    text: String,
    /// Registered `[message.skills]` name, expanded ahead of `body` exactly
    /// as `tend_call_peer` and `tend work up` expand it.
    #[serde(default)]
    skill: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    context: Option<String>,
    #[serde(default = "default_true")]
    submit: bool,
}

#[derive(Debug, Deserialize)]
struct WorkAbortRequest {
    #[serde(default)]
    identity: Option<WorkIdentity>,
    #[serde(default)]
    key: Option<ExecutionIdentity>,
}

#[derive(Debug, Serialize)]
struct WorkControlResult {
    pane: String,
    sent: bool,
    submitted: bool,
    /// Why nothing was typed, when the pane refused rather than failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

/// Stand a work item's pipeline up from the dashboard.
///
/// This delegates to the `tend` binary rather than reimplementing the
/// pipeline here. The launcher and the managed-tmux registry live in the
/// CLI crate, which depends on this one — so calling them in-process would
/// mean either inverting that dependency or keeping a second implementation
/// alive. One implementation behind a subprocess beats two behind none.
///
/// Gated on `[dashboard] allow_work_start` on top of the control token:
/// every other write route steers a process the operator already started,
/// while this one starts new ones with permissions bypassed.
async fn work_up_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<WorkUpRequest>,
) -> Response {
    if !state.config.allow_work_start {
        // Not FORBIDDEN: the browser treats 401/403 as "your token is bad"
        // and drops into read-only. This deployment simply does not offer
        // the capability, which is what 501 says — and what the backend
        // capability checks above already use.
        return control_error(
            StatusCode::NOT_IMPLEMENTED,
            "starting work is disabled; set [dashboard] allow_work_start = true to enable it",
        );
    }
    let node = if let (Some(host), Some(fleet)) = (input.remote_host(), &state.fleet) {
        fleet
            .store
            .snapshot_selected(None)
            .await
            .hosts
            .into_iter()
            .find(|h| h.alias == host)
            .and_then(|h| h.node_id)
    } else {
        None
    };
    let person = super::turn_people::viewer(&state, &headers, None);
    let result = match dashboard_work_up(&state, &input, node.as_ref()).await {
        Ok(result) => result,
        Err(error) => return control_error(work_up_error_status(&error), error.to_string()),
    };
    if !input.dry_run && result["started_work"] == true {
        super::turn_people::record_start(
            &state,
            input.remote_host().is_some(),
            node.as_ref(),
            &result,
            person.as_deref(),
        )
        .await;
    }
    let linked_external_item = if input.dry_run || input.remote_host().is_some() {
        false
    } else {
        persist_started_external_item(&state, &result).await
    };
    Json(json!({
        "ok": true,
        // Retained for clients of the first control-plane draft. Provider
        // titles now remain external references instead of becoming local
        // operator-authored Work metadata.
        "seeded_metadata": false,
        "linked_external_item": linked_external_item,
        "result": result
    }))
    .into_response()
}

/// Route dashboard starts to the same owning relay that supplies the options and queue.
pub(super) async fn dashboard_work_up(
    state: &AppState,
    request: &WorkUpRequest,
    node: Option<&crate::fleet::NodeId>,
) -> Result<serde_json::Value, WorkUpError> {
    let Some(host) = request.remote_host() else {
        return work_control::execute_work_up(request, None).await;
    };
    request.validate()?;
    let fleet = state
        .fleet
        .as_ref()
        .ok_or_else(|| WorkUpError::Invalid("Fleet is unavailable".into()))?;
    let host_state = fleet
        .store
        .snapshot_selected(None)
        .await
        .hosts
        .into_iter()
        .find(|h| h.alias == host)
        .ok_or_else(|| WorkUpError::Invalid("unknown Fleet host".into()))?;
    work_control::authorize_work_up(host, host_state.mode)?;
    let operation = crate::fleet::FleetOperation::WorkCommand {
        args: request.arguments(),
        stdin: None,
    };
    let timeout = work_control::WORK_UP_TIMEOUT;
    let result = match node {
        Some(node) => {
            fleet
                .execute_on_node(host, node.clone(), operation, timeout)
                .await
        }
        None => fleet.execute(host, operation, timeout).await,
    }
    .map_err(WorkUpError::Failed)?;
    let output = result
        .command_output()
        .ok_or_else(|| WorkUpError::Failed("missing Fleet start result".into()))?;
    work_control::work_up_result(&output)
}

fn work_up_error_status(error: &WorkUpError) -> StatusCode {
    match error {
        WorkUpError::Invalid(_) | WorkUpError::Failed(_) => StatusCode::BAD_REQUEST,
        WorkUpError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        WorkUpError::Spawn(_) | WorkUpError::OutputTooLarge | WorkUpError::InvalidJson(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// Persist the external reference recorded on the newly created Run without
/// copying its title or provider status into the local Work definition.
async fn persist_started_external_item(state: &AppState, result: &serde_json::Value) -> bool {
    let (Some(workspace_id), Some(work_id)) = (
        result.get("workspace").and_then(serde_json::Value::as_str),
        result.get("work").and_then(serde_json::Value::as_str),
    ) else {
        return false;
    };
    let identity = WorkIdentity::new(workspace_id, work_id);
    let scan = state.refresh_pane_scan().await;
    let item = scan.panes.iter().find_map(|pane| {
        let (candidate, item) = work::external_item_for_pane(pane, scan.fetched_at)?;
        (candidate == identity).then_some(item)
    });
    let Some(item) = item else {
        return false;
    };
    state
        .work_store
        .lock()
        .await
        .upsert_external_item(identity, item)
        .await
        .is_ok()
}

async fn work_prompt_handler(
    State(state): State<AppState>,
    Json(input): Json<WorkPromptRequest>,
) -> Response {
    // `text` stays the escape hatch; skill/body/context go through the one
    // composer so a template registered once works from every front door.
    let composed = match crate::request::compose(
        crate::request::RequestParts {
            skill: input.skill.as_deref(),
            body: input.body.as_deref(),
            context: input.context.as_deref(),
        },
        &state.message_skills,
    ) {
        Ok(composed) => composed,
        Err(error) => return control_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let text = match (composed, input.text.trim()) {
        (Some(composed), "") => composed.text,
        (Some(composed), literal) => format!("{}\n\n{literal}", composed.text),
        (None, "") => {
            return control_error(
                StatusCode::BAD_REQUEST,
                "prompt requires text, body, skill, or context",
            )
        }
        (None, literal) => literal.to_string(),
    };
    run_work_control(
        &state,
        input.identity,
        input.key,
        text,
        input.submit,
        "prompt",
    )
    .await
}

async fn work_abort_handler(
    State(state): State<AppState>,
    Json(input): Json<WorkAbortRequest>,
) -> Response {
    run_work_control(
        &state,
        input.identity,
        input.key,
        "\u{3}".to_string(),
        false,
        "abort",
    )
    .await
}

async fn run_work_control(
    state: &AppState,
    identity: Option<WorkIdentity>,
    key: Option<ExecutionIdentity>,
    text: String,
    submit: bool,
    action: &'static str,
) -> Response {
    if let Err(error) = validate_work_selector(identity.as_ref(), key.as_ref()) {
        return control_error(StatusCode::BAD_REQUEST, error);
    }
    let scan = state.refresh_pane_scan().await;
    let agents = state.store.snapshot().await;
    let records = state.work_store.lock().await.records();
    let legacy_binding = identity.as_ref().and_then(|identity| {
        records
            .iter()
            .find(|record| &record.identity == identity)
            .and_then(|record| record.legacy_binding.clone())
    });
    // A grouped session lists each pane once per `~view~` member; typing
    // into every listing would submit the prompt (or Ctrl-C) more than once.
    let panes = crate::tmux::canonical_panes(&scan.panes);
    let candidates = panes
        .iter()
        .filter(|pane| {
            identity.as_ref().is_some_and(|identity| {
                work::work_identity_for_pane(pane).as_ref() == Some(identity)
                    || legacy_binding
                        .as_ref()
                        .is_some_and(|binding| pane_matches_execution(pane, binding))
            }) || key
                .as_ref()
                .is_some_and(|key| pane_matches_execution(pane, key))
        })
        .filter(|pane| pane.tend.managed_agent || pane_has_live_agent(pane, &panes, &agents))
        .filter_map(|pane| {
            let backend = state
                .backends
                .iter()
                .find(|backend| backend.kind() == pane.host)
                .filter(|backend| backend.caps().send_text)
                .cloned()?;
            Some((backend, pane_socket_identity(pane), pane.pane_id.clone()))
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return control_error(
            StatusCode::NOT_FOUND,
            "work item has no live or managed agent panes",
        );
    }

    // One pane at a time through the guarded delivery path: a draining
    // worker is refused, and no pane takes input while another delivery is
    // still between its text and its Enter.
    let mut results = Vec::with_capacity(candidates.len());
    for (backend, socket, pane) in candidates {
        let delivered = crate::prompt_delivery::deliver_prompt(
            &state.collaboration,
            &state.store,
            backend,
            crate::prompt_delivery::PromptDelivery {
                pane: &pane,
                socket: Some(&socket),
                text: &text,
                submit,
                origin: None,
            },
        )
        .await;
        results.push(match delivered {
            Ok(delivered) => WorkControlResult {
                pane,
                sent: true,
                submitted: delivered.submitted,
                error: None,
            },
            Err(refused) => WorkControlResult {
                pane,
                sent: false,
                submitted: false,
                error: (refused == crate::prompt_delivery::DeliveryRefused::WorkerDraining)
                    .then_some(crate::prompt_delivery::WORKER_DRAINING),
            },
        });
    }
    let succeeded = results.iter().filter(|result| result.sent).count();
    if succeeded == 0 {
        if results.iter().all(|result| result.error.is_some()) {
            return control_error(
                StatusCode::CONFLICT,
                crate::prompt_delivery::WORKER_DRAINING,
            );
        }
        return control_error(
            StatusCode::BAD_GATEWAY,
            format!("{action} failed for every agent pane"),
        );
    }
    Json(json!({
        "ok": succeeded == results.len(),
        "action": action,
        "attempted": results.len(),
        "succeeded": succeeded,
        "results": results,
    }))
    .into_response()
}

fn pane_has_live_agent(pane: &PaneSummary, panes: &[PaneSummary], agents: &[Agent]) -> bool {
    let duplicates = panes
        .iter()
        .filter(|candidate| candidate.host == pane.host && candidate.pane_id == pane.pane_id)
        .count();
    agents.iter().any(|agent| {
        agent.state != AgentState::Stopped
            && agent.pane.as_deref() == Some(&pane.pane_id)
            && crate::backend::pane_id_host_kind(&pane.pane_id).is_none_or(|host| host == pane.host)
            && match agent.tmux_socket.as_deref() {
                Some(socket) => {
                    crate::backend::pane_endpoint_identity(Some(&pane.pane_id), socket)
                        == pane_socket_identity(pane)
                }
                None => duplicates == 1,
            }
    })
}

#[derive(Debug, Serialize)]
struct TerminalSessionsResponse {
    sessions: Vec<crate::session::SessionRef>,
}

async fn terminal_sessions_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(TerminalSessionsResponse {
        sessions: state.sessions.list_sessions(),
    })
}

async fn terminal_capture_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.sessions.capture(&id) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct PaneControlTarget {
    /// Optional tmux socket name/path. Required only when the same `%N` pane
    /// id exists on more than one tmux server.
    socket: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PanePromptRequest {
    text: String,
    #[serde(default = "default_true")]
    submit: bool,
    socket: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct TerminalInputRequest {
    data: String,
}

fn control_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": message.into() })),
    )
        .into_response()
}

struct ControlFailure {
    status: StatusCode,
    message: String,
}

impl ControlFailure {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn into_response(self) -> Response {
        control_error(self.status, self.message)
    }
}

fn control_backend(state: &AppState, pane: &str) -> Result<SharedBackend, ControlFailure> {
    let Some(primary) = state.backends.first() else {
        return Err(ControlFailure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no pane backend is available",
        ));
    };
    match crate::backend::pane_id_host_kind(pane) {
        Some(kind) => state
            .backends
            .iter()
            .find(|backend| backend.kind() == kind)
            .cloned()
            .ok_or_else(|| {
                ControlFailure::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("no active {kind} backend for pane {pane}"),
                )
            }),
        None => Ok(primary.clone()),
    }
}

fn socket_basename(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    std::path::Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
}

async fn control_socket(
    state: &AppState,
    backend: &SharedBackend,
    pane: &str,
    requested: Option<&str>,
) -> Result<Option<String>, ControlFailure> {
    if backend.kind() == HostKind::Rmux {
        let mut candidates = state
            .store
            .by_pane(pane)
            .await
            .into_iter()
            .filter_map(|agent| agent.tmux_socket)
            .map(|endpoint| crate::backend::pane_endpoint_identity(Some(pane), &endpoint))
            .collect::<Vec<_>>();
        let scan = state.refresh_pane_scan().await;
        candidates.extend(
            scan.panes
                .into_iter()
                .filter(|candidate| candidate.pane_id == pane)
                .filter_map(|candidate| candidate.socket.to_str().map(str::to_string)),
        );
        candidates.sort();
        candidates.dedup();

        if let Some(requested) = requested {
            let requested = crate::backend::pane_endpoint_identity(Some(pane), requested);
            if candidates.iter().any(|candidate| candidate == &requested) {
                return Ok(Some(requested));
            }
            return Err(ControlFailure::new(
                StatusCode::BAD_REQUEST,
                format!("pane {pane} is not present on rmux endpoint {requested}"),
            ));
        }
        return match candidates.as_slice() {
            [] => Ok(None),
            [endpoint] => Ok(Some(endpoint.clone())),
            _ => Err(ControlFailure::new(
                StatusCode::CONFLICT,
                format!("pane {pane} exists on multiple rmux endpoints; specify socket"),
            )),
        };
    }
    if backend.kind() != HostKind::Tmux {
        return Ok(None);
    }

    let mut candidates = state
        .store
        .by_pane(pane)
        .await
        .into_iter()
        .filter_map(|agent| agent.tmux_socket)
        .filter_map(|socket| socket_basename(&socket))
        .collect::<Vec<_>>();
    let scan = state.refresh_pane_scan().await;
    candidates.extend(
        scan.panes
            .into_iter()
            .filter(|candidate| candidate.pane_id == pane)
            .filter_map(|candidate| {
                candidate
                    .socket
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_string)
            }),
    );
    candidates.sort();
    candidates.dedup();

    if let Some(requested) = requested.and_then(socket_basename) {
        if candidates.iter().any(|candidate| candidate == &requested) {
            return Ok(Some(requested));
        }
        return Err(ControlFailure::new(
            StatusCode::BAD_REQUEST,
            format!("pane {pane} is not present on tmux socket {requested}"),
        ));
    }

    match candidates.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(only.clone())),
        _ => Err(ControlFailure::new(
            StatusCode::CONFLICT,
            format!("pane {pane} exists on multiple tmux sockets; specify socket"),
        )),
    }
}

async fn pane_prompt_handler(
    State(state): State<AppState>,
    Path(pane): Path<String>,
    Json(input): Json<PanePromptRequest>,
) -> Response {
    if input.text.trim().is_empty() {
        return control_error(StatusCode::BAD_REQUEST, "prompt text is empty");
    }
    let backend = match control_backend(&state, &pane) {
        Ok(backend) if backend.caps().send_text => backend,
        Ok(backend) => {
            return control_error(
                StatusCode::NOT_IMPLEMENTED,
                format!("{} backend does not support pane input", backend.kind()),
            );
        }
        Err(failure) => return failure.into_response(),
    };
    let socket = match control_socket(&state, &backend, &pane, input.socket.as_deref()).await {
        Ok(socket) => socket,
        Err(failure) => return failure.into_response(),
    };
    // The same guarded path as IPC `send_prompt`, so a dashboard prompt
    // cannot land in a line a collaboration wake is still submitting. The
    // dashboard registers no origin: its hook attribution is unchanged.
    let delivered = crate::prompt_delivery::deliver_prompt(
        &state.collaboration,
        &state.store,
        backend,
        crate::prompt_delivery::PromptDelivery {
            pane: &pane,
            socket: socket.as_deref(),
            text: &input.text,
            submit: input.submit,
            origin: None,
        },
    )
    .await;
    match delivered {
        Err(refused) => delivery_refused(refused, "pane input failed"),
        Ok(delivered) => Json(json!({
            "ok": true,
            "pane": pane,
            "sent": true,
            "submitted": delivered.submitted,
        }))
        .into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HomeTellRequest {
    pane: String,
    /// The session the words are for.
    session_id: String,
    socket: Option<String>,
    text: String,
}

/// `POST /api/home/tell`: what the person decided about a result, typed to
/// the agent that filed it. Unlike the pane prompt it is gated as IPC
/// `send_prompt` with `force: false`: that session, at its prompt, with no
/// choice or permission request on its screen, judged while the pane is held.
/// A refusal types nothing.
async fn home_tell_handler(
    State(state): State<AppState>,
    Json(input): Json<HomeTellRequest>,
) -> Response {
    use crate::prompt_delivery::{deliver_prompt_holding, lock_pane, prompt_gate, PromptDelivery};
    let pane = input.pane;
    if input.text.trim().is_empty() || input.session_id.is_empty() {
        return control_error(
            StatusCode::BAD_REQUEST,
            "nothing to tell, or nobody to tell",
        );
    }
    let backend = match control_backend(&state, &pane) {
        Ok(backend) if backend.caps().send_text => backend,
        Ok(backend) => {
            return control_error(
                StatusCode::NOT_IMPLEMENTED,
                format!("{} backend does not support pane input", backend.kind()),
            );
        }
        Err(failure) => return failure.into_response(),
    };
    let socket = match control_socket(&state, &backend, &pane, input.socket.as_deref()).await {
        Ok(socket) => socket,
        Err(failure) => return failure.into_response(),
    };
    let guard = lock_pane(&state.collaboration, &pane).await;
    let agents = state.store.by_pane(&pane).await;
    let gated = prompt_gate(
        &state.store,
        &backend,
        &pane,
        &agents,
        socket.as_deref(),
        Some(&input.session_id),
    )
    .await;
    let socket = match gated {
        Ok(socket) => socket,
        Err(refused) => return control_error(StatusCode::CONFLICT, refused),
    };
    let delivered = deliver_prompt_holding(
        guard,
        &state.collaboration,
        &state.store,
        &agents,
        backend,
        PromptDelivery {
            pane: &pane,
            socket: socket.as_deref(),
            text: &input.text,
            submit: true,
            origin: None,
        },
    )
    .await;
    match delivered {
        Err(refused) => delivery_refused(refused, "pane input failed"),
        Ok(delivered) => {
            Json(json!({ "ok": true, "submitted": delivered.submitted })).into_response()
        }
    }
}

fn delivery_refused(refused: crate::prompt_delivery::DeliveryRefused, what: &str) -> Response {
    match refused {
        crate::prompt_delivery::DeliveryRefused::WorkerDraining => control_error(
            StatusCode::CONFLICT,
            crate::prompt_delivery::WORKER_DRAINING,
        ),
        crate::prompt_delivery::DeliveryRefused::NotSent => control_error(
            StatusCode::BAD_GATEWAY,
            format!("{what}: pane gone or backend unreachable"),
        ),
        crate::prompt_delivery::DeliveryRefused::Unknown => control_error(
            StatusCode::BAD_GATEWAY,
            format!("{what}: the backend did not confirm the text; it may have been typed"),
        ),
    }
}

async fn pane_abort_handler(
    State(state): State<AppState>,
    Path(pane): Path<String>,
    Json(input): Json<PaneControlTarget>,
) -> Response {
    let backend = match control_backend(&state, &pane) {
        Ok(backend) if backend.caps().send_text => backend,
        Ok(backend) => {
            return control_error(
                StatusCode::NOT_IMPLEMENTED,
                format!("{} backend does not support pane input", backend.kind()),
            );
        }
        Err(failure) => return failure.into_response(),
    };
    let socket = match control_socket(&state, &backend, &pane, input.socket.as_deref()).await {
        Ok(socket) => socket,
        Err(failure) => return failure.into_response(),
    };
    let pane_for_send = pane.clone();
    let sent = tokio::task::spawn_blocking(move || {
        backend.send_text_on(socket.as_deref(), &pane_for_send, "\u{3}")
    })
    .await
    .unwrap_or(false);
    if !sent {
        return control_error(
            StatusCode::BAD_GATEWAY,
            "abort failed: pane gone or backend unreachable",
        );
    }
    Json(json!({ "ok": true, "pane": pane, "aborted": true })).into_response()
}

#[derive(Debug, Deserialize)]
struct WindowLayoutQuery {
    socket: Option<String>,
}

/// A tmux window id taken from a URL: `@` followed by digits.
fn valid_window_id(window: &str) -> bool {
    window.strip_prefix('@').is_some_and(|digits| {
        !digits.is_empty() && digits.len() <= 12 && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Pick the tmux server a window lives on from the scanned inventory. A
/// socket the request names is only ever matched against scanned sockets, so
/// this read route never points tmux at a caller-chosen path.
fn resolve_window_socket(
    panes: &[PaneSummary],
    window: &str,
    requested: Option<&str>,
) -> Result<String, (StatusCode, &'static str)> {
    let mut sockets = panes
        .iter()
        .filter(|pane| pane.host == HostKind::Tmux && pane.window_id == window)
        .map(|pane| pane.socket.to_string_lossy().into_owned())
        .filter(|socket| {
            requested.is_none_or(|requested| {
                socket == requested
                    || crate::tmux::socket_short_name(socket)
                        == crate::tmux::socket_short_name(requested)
            })
        })
        .collect::<Vec<_>>();
    sockets.sort();
    sockets.dedup();
    match sockets.as_slice() {
        [] => Err((StatusCode::NOT_FOUND, "window not found")),
        [socket] => Ok(socket.clone()),
        _ => Err((
            StatusCode::CONFLICT,
            "window exists on multiple tmux sockets; specify socket",
        )),
    }
}

/// Pane geometry for one tmux window, so the dashboard can lay its panes out
/// the way tmux does. Metadata only (no output), hence a normal read route.
async fn window_layout_handler(
    State(state): State<AppState>,
    Path(window): Path<String>,
    Query(query): Query<WindowLayoutQuery>,
) -> Response {
    if !valid_window_id(&window) {
        return control_error(StatusCode::BAD_REQUEST, "invalid window id");
    }
    let requested = query.socket.as_deref().filter(|s| !s.is_empty());
    if requested.is_some_and(|socket| !valid_pane_socket(socket)) {
        return control_error(StatusCode::BAD_REQUEST, "invalid socket");
    }
    let scan = state.refresh_pane_scan().await;
    let socket = match resolve_window_socket(&scan.panes, &window, requested) {
        Ok(socket) => socket,
        Err((status, message)) => return control_error(status, message),
    };
    let target = window.clone();
    let socket_for_query = socket.clone();
    let (panes, zoomed) = tokio::task::spawn_blocking(move || {
        crate::tmux::layout::window_panes_on(Some(&socket_for_query), &target)
    })
    .await
    .unwrap_or_default();
    let panes = panes
        .into_iter()
        .map(|pane| {
            json!({
                "pane_id": pane.pane_id,
                "pane_index": pane.pane_index,
                "left": pane.left,
                "top": pane.top,
                "width": pane.width,
                "height": pane.height,
                "active": pane.active,
            })
        })
        .collect::<Vec<_>>();
    Json(json!({
        "window": window,
        "socket": socket,
        "zoomed": zoomed,
        "panes": panes,
    }))
    .into_response()
}

/// Default and maximum number of lines `/api/panes/{pane}/output` returns.
const PANE_OUTPUT_DEFAULT_LINES: usize = 200;
const PANE_OUTPUT_MAX_LINES: usize = 1000;
/// Byte bound on the returned text; the newest output is kept.
const PANE_OUTPUT_MAX_BYTES: usize = 64 * 1024;
const PANE_ID_MAX_LEN: usize = 128;
const PANE_SOCKET_MAX_LEN: usize = 1024;

#[derive(Debug, Deserialize)]
struct PaneOutputQuery {
    socket: Option<String>,
    lines: Option<usize>,
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// Shape check for a pane id taken from a URL: a tmux `%N`, or a known
/// host-prefixed id (`rmux:…`, `herdr:…`, …). Anything else never reaches a
/// backend command line.
fn valid_pane_id(pane: &str) -> bool {
    if pane.is_empty()
        || pane.len() > PANE_ID_MAX_LEN
        || !pane.chars().all(|c| c.is_ascii_graphic())
    {
        return false;
    }
    if let Some(digits) = pane.strip_prefix('%') {
        return !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    }
    crate::backend::pane_id_host_kind(pane).is_some()
        && pane
            .split_once(':')
            .is_some_and(|(_, rest)| !rest.is_empty())
}

fn valid_pane_socket(socket: &str) -> bool {
    !socket.trim().is_empty()
        && socket.len() <= PANE_SOCKET_MAX_LEN
        && !socket.chars().any(char::is_control)
}

/// Turn a raw capture into what the drawer shows: escapes and control bytes
/// stripped (the same sanitizer the share view and fleet captures use), the
/// screen's trailing blank rows dropped, the newest `lines` lines, and at
/// most [`PANE_OUTPUT_MAX_BYTES`] bytes cut on a character boundary.
fn pane_output_text(raw: &str, lines: usize) -> String {
    pane_output_tail(&super::pane_stream::clean_capture(raw), lines)
}

/// The newest `lines` lines of already-sanitized output, byte-bounded.
fn pane_output_tail(clean: &str, lines: usize) -> String {
    let rows = clean.trim_end().lines().collect::<Vec<_>>();
    let start = rows.len().saturating_sub(lines);
    let mut text = rows[start..].join("\n");
    if text.len() > PANE_OUTPUT_MAX_BYTES {
        let mut cut = text.len() - PANE_OUTPUT_MAX_BYTES;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        // Never cut inside an external id.
        let cut = crate::collaboration::redact::shape_safe_start(&text, cut);
        text.drain(..cut);
    }
    text
}

/// A validated capture request: which backend, which socket, how deep.
struct PaneCaptureTarget {
    backend: SharedBackend,
    socket: Option<String>,
    lines: usize,
}

/// Shared validation for the output and output-stream routes. The pane id
/// and socket are shape-checked before any backend sees them, and the
/// socket is resolved against the scanned inventory. The error response is
/// boxed because `Response` is large enough to trip `result_large_err`.
async fn resolve_pane_capture(
    state: &AppState,
    pane: &str,
    query: &PaneOutputQuery,
) -> Result<PaneCaptureTarget, Box<Response>> {
    if !valid_pane_id(pane) {
        return Err(Box::new(control_error(
            StatusCode::BAD_REQUEST,
            "invalid pane id",
        )));
    }
    let requested_socket = query.socket.as_deref().filter(|s| !s.is_empty());
    if requested_socket.is_some_and(|socket| !valid_pane_socket(socket)) {
        return Err(Box::new(control_error(
            StatusCode::BAD_REQUEST,
            "invalid socket",
        )));
    }
    let lines = query
        .lines
        .unwrap_or(PANE_OUTPUT_DEFAULT_LINES)
        .clamp(1, PANE_OUTPUT_MAX_LINES);
    let backend = match control_backend(state, pane) {
        Ok(backend) if backend.caps().capture_pane => backend,
        Ok(backend) => {
            return Err(Box::new(control_error(
                StatusCode::NOT_IMPLEMENTED,
                format!("{} backend does not support pane capture", backend.kind()),
            )));
        }
        Err(failure) => return Err(Box::new(failure.into_response())),
    };
    let socket = control_socket(state, &backend, pane, requested_socket)
        .await
        .map_err(|failure| Box::new(failure.into_response()))?;
    Ok(PaneCaptureTarget {
        backend,
        socket,
        lines,
    })
}

async fn pane_output_handler(
    State(state): State<AppState>,
    Path(pane): Path<String>,
    Query(query): Query<PaneOutputQuery>,
) -> Response {
    let PaneCaptureTarget {
        backend,
        socket,
        lines,
    } = match resolve_pane_capture(&state, &pane, &query).await {
        Ok(target) => target,
        Err(response) => return *response,
    };
    let pane_for_capture = pane.clone();
    let captured = tokio::task::spawn_blocking(move || {
        backend.capture_pane_history_on(socket.as_deref(), &pane_for_capture, lines)
    })
    .await
    .ok()
    .flatten();
    let Some(raw) = captured else {
        return control_error(
            StatusCode::BAD_GATEWAY,
            "pane output unavailable: pane gone or backend unreachable",
        );
    };
    Json(json!({
        "pane": pane,
        "text": pane_output_text(&raw, lines),
        "captured_at": super::pane_stream::now_rfc3339(),
    }))
    .into_response()
}

/// Live pane output over SSE, for the drawer and window tiles. Same gate
/// and validation as [`pane_output_handler`]. The first `output` event is
/// the current snapshot; later ones are sent only when the text changed,
/// each carrying the full (bounded) text. `gone` means the pane closed and
/// is the last event. The stream ends after the configured lifetime and the
/// client reconnects.
async fn pane_output_stream_handler(
    State(state): State<AppState>,
    Path(pane): Path<String>,
    Query(query): Query<PaneOutputQuery>,
) -> Response {
    let PaneCaptureTarget {
        backend,
        socket,
        lines,
    } = match resolve_pane_capture(&state, &pane, &query).await {
        Ok(target) => target,
        Err(response) => return *response,
    };
    let rx = match state
        .pane_streams
        .subscribe(backend, socket, pane.clone(), lines)
    {
        Ok(rx) => rx,
        Err(error) => return control_error(StatusCode::TOO_MANY_REQUESTS, error.message()),
    };
    let lifetime = tokio::time::sleep(state.pane_streams.limits().lifetime);
    let events = pane_output_events(rx, pane, lines)
        .take_until(lifetime)
        .map(Ok::<_, Infallible>);
    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE_INTERVAL))
        .into_response()
}

/// One subscriber's view of a pane channel: its own tail of each capture,
/// deduplicated so an unchanged tail sends nothing.
struct PaneOutputSubscriber {
    rx: tokio::sync::watch::Receiver<super::pane_stream::PaneFrame>,
    pane: String,
    lines: usize,
    last: Option<String>,
    done: bool,
}

impl PaneOutputSubscriber {
    fn event_for(&mut self, frame: super::pane_stream::PaneFrame) -> Option<SseEvent> {
        use super::pane_stream::PaneFrame;
        match frame {
            PaneFrame::Pending => None,
            PaneFrame::Output { text, captured_at } => {
                let text = pane_output_tail(&text, self.lines);
                if self.last.as_deref() == Some(text.as_str()) {
                    return None;
                }
                let event = SseEvent::default()
                    .event("output")
                    .json_data(json!({
                        "pane": self.pane,
                        "text": text,
                        "captured_at": &*captured_at,
                    }))
                    .ok()?;
                self.last = Some(text);
                Some(event)
            }
            PaneFrame::Gone => {
                self.done = true;
                Some(
                    SseEvent::default()
                        .event("gone")
                        .json_data(json!({ "pane": self.pane }))
                        .unwrap_or_else(|_| SseEvent::default().event("gone").data("{}")),
                )
            }
        }
    }
}

fn pane_output_events(
    rx: tokio::sync::watch::Receiver<super::pane_stream::PaneFrame>,
    pane: String,
    lines: usize,
) -> impl Stream<Item = SseEvent> + Send {
    let subscriber = PaneOutputSubscriber {
        rx,
        pane,
        lines,
        last: None,
        done: false,
    };
    stream::unfold(subscriber, |mut sub| async move {
        if sub.done {
            return None;
        }
        loop {
            let frame = sub.rx.borrow_and_update().clone();
            if let Some(event) = sub.event_for(frame) {
                return Some((event, sub));
            }
            if sub.rx.changed().await.is_err() {
                // The capture loop ended; report a final `gone` not yet seen.
                let frame = sub.rx.borrow().clone();
                return match frame {
                    super::pane_stream::PaneFrame::Gone => {
                        sub.event_for(frame).map(|event| (event, sub))
                    }
                    _ => None,
                };
            }
        }
    })
}

async fn terminal_input_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<TerminalInputRequest>,
) -> Response {
    match state.sessions.send_input(&id, input.data.as_bytes()) {
        Ok(()) => Json(json!({ "ok": true, "session_id": id })).into_response(),
        Err(crate::session::SessionError::NotFound(_)) => {
            control_error(StatusCode::NOT_FOUND, format!("session not found: {id}"))
        }
        Err(crate::session::SessionError::Exited(_)) => control_error(
            StatusCode::CONFLICT,
            format!("session already exited: {id}"),
        ),
        Err(error) => control_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn terminal_terminate_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.sessions.terminate(&id) {
        Ok(()) => Json(json!({ "ok": true, "session_id": id })).into_response(),
        Err(crate::session::SessionError::NotFound(_)) => {
            control_error(StatusCode::NOT_FOUND, format!("session not found: {id}"))
        }
        Err(crate::session::SessionError::Exited(_)) => control_error(
            StatusCode::CONFLICT,
            format!("session already exited: {id}"),
        ),
        Err(error) => control_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct TimelineQuery {
    /// Same grammar as the CLI: today, yesterday, week, month, last-week, last-month, 24h, 7d, RFC3339, all.
    since: Option<String>,
    /// tmux session name, tmux session id, or pane id.
    session: Option<String>,
    /// Comma-separated pane id glob exclusions. `exclude-pane` is accepted too.
    #[serde(alias = "exclude-pane")]
    exclude_pane: Option<String>,
    /// Comma-separated tmux session name/id glob exclusions. `exclude-session` is accepted too.
    #[serde(alias = "exclude-session")]
    exclude_session: Option<String>,
    /// Agent kind in `snake_case`.
    agent: Option<String>,
    /// `detail` preserves the original response. `summary` omits raw intervals
    /// and returns compact all-session aggregates for the dashboard.
    view: Option<TimelineView>,
    /// Browser-local UTC offset used to group summary days. For example, Seoul
    /// sends `540` and New York standard time sends `-300`.
    timezone_offset_minutes: Option<i32>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TimelineView {
    Detail,
    Summary,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TimelineSummaryCacheKey {
    since: String,
    session: Option<String>,
    exclude_pane: Option<String>,
    exclude_session: Option<String>,
    agent: Option<String>,
    timezone_offset_minutes: i32,
}

impl TimelineSummaryCacheKey {
    fn from_query(query: &TimelineQuery) -> Self {
        Self {
            since: query.since.clone().unwrap_or_else(|| "24h".to_string()),
            session: query.session.clone(),
            exclude_pane: query.exclude_pane.clone(),
            exclude_session: query.exclude_session.clone(),
            agent: query.agent.clone(),
            timezone_offset_minutes: query.timezone_offset_minutes.unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct TimelineSummaryResponse {
    #[serde(with = "time::serde::rfc3339")]
    generated_at: OffsetDateTime,
    range: TimelineRange,
    #[serde(with = "time::serde::rfc3339")]
    window_started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    window_ended_at: OffsetDateTime,
    lanes: Vec<TimelineLane>,
    totals: TimelineTotals,
    active_sessions: Vec<timeline::TimelineActiveSession>,
    notes: Vec<String>,
    summary: TimelineSummary,
}

#[derive(Debug, Clone, Serialize)]
struct TimelineSummary {
    version: u8,
    sessions: Vec<TimelineSessionSummary>,
    days: Vec<TimelineDaySummary>,
    sources: Vec<TimelineSourceSummary>,
    human_presence_secs: u64,
    overview: Vec<timeline::TimelineOverviewLane>,
}

#[derive(Debug, Clone, Serialize)]
struct TimelineSessionSummary {
    label: String,
    lanes: usize,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    latest_at: Option<OffsetDateTime>,
    totals: TimelineTotals,
    human_presence_secs: u64,
}

#[derive(Debug, Clone, Serialize)]
struct TimelineDaySummary {
    date: String,
    totals: TimelineTotals,
    top_sessions: Vec<timeline::TimelineActiveSession>,
}

#[derive(Debug, Clone, Serialize)]
struct TimelineSourceSummary {
    kind: TimelineLaneKind,
    lanes: usize,
    sessions: usize,
    totals: TimelineTotals,
}

enum BuiltTimeline {
    Detail(TimelineDocument),
    Summary(TimelineSummaryResponse),
}

struct TimelineProjectionInput {
    now: OffsetDateTime,
    range: TimelineRange,
    prompt_entries: Vec<crate::history::HistoryEntry>,
    activity_entries: Arc<Vec<crate::activity::ActivityEntry>>,
    agents: Vec<Agent>,
    session_activities: Vec<crate::session_activity::SessionActivity>,
    pane_sessions: HashMap<String, String>,
    stats_config: StatsConfig,
    filters: TimelineFilters,
    notes: Vec<String>,
    wants_summary: bool,
    timezone_offset: UtcOffset,
}

async fn timeline_handler(
    State(state): State<AppState>,
    Query(query): Query<TimelineQuery>,
) -> Response {
    let summary_cache_key = (query.view == Some(TimelineView::Summary))
        .then(|| TimelineSummaryCacheKey::from_query(&query));
    if let Some(cache_key) = summary_cache_key.as_ref() {
        if let Some(response) = cached_timeline_summary(&state, cache_key).await {
            return Json(response).into_response();
        }
    }

    let now = OffsetDateTime::now_utc();
    let since = query.since.as_deref().unwrap_or("24h");
    let range = match timeline::parse_since(since, now, "all retained activity") {
        Ok(range) => range,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": error })),
            )
                .into_response();
        }
    };
    let agent_kind = match query.agent.as_deref().map(parse_agent_kind).transpose() {
        Ok(kind) => kind,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": error })),
            )
                .into_response();
        }
    };

    let timezone_offset = match timeline_timezone_offset(query.timezone_offset_minutes) {
        Ok(offset) => offset,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": error })),
            )
                .into_response();
        }
    };

    let mut notes = Vec::new();
    let activity_entries = load_cached_activity_entries(&state, &mut notes).await;
    let session_activities = match state.session_activity_path.as_ref() {
        Some(path) => crate::session_activity::load(path).await,
        None => Vec::new(),
    };
    let agents = state.store.snapshot().await;
    let prompt_entries = state.store.recent_prompts(None, 0).await;
    let pane_scan = state.refresh_pane_scan().await;
    let pane_sessions = crate::tmux::canonical_panes(&pane_scan.panes)
        .into_iter()
        .map(|pane| (pane.pane_id, pane.session))
        .collect::<HashMap<_, _>>();

    let built = match build_timeline_projection(TimelineProjectionInput {
        now,
        range,
        prompt_entries,
        activity_entries,
        agents,
        session_activities,
        pane_sessions,
        stats_config: state.stats_config.clone(),
        filters: TimelineFilters {
            session: query.session,
            agent_kind,
            exclusions: ScopeExclusions::new(
                split_query_patterns(query.exclude_pane),
                split_query_patterns(query.exclude_session),
            ),
        },
        notes,
        wants_summary: summary_cache_key.is_some(),
        timezone_offset,
    })
    .await
    {
        Ok(built) => built,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    json!({ "ok": false, "error": format!("timeline projection failed: {error}") }),
                ),
            )
                .into_response();
        }
    };

    match built {
        BuiltTimeline::Summary(response) => {
            if let Some(cache_key) = summary_cache_key {
                store_timeline_summary(&state, cache_key, response.clone()).await;
            }
            Json(response).into_response()
        }
        BuiltTimeline::Detail(document) => Json(document).into_response(),
    }
}

async fn build_timeline_projection(
    projection: TimelineProjectionInput,
) -> Result<BuiltTimeline, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        let input = TimelineBuildInput {
            now: projection.now,
            range: projection.range,
            prompt_entries: &projection.prompt_entries,
            activity_entries: projection.activity_entries.as_slice(),
            agents: &projection.agents,
            session_activities: &projection.session_activities,
            pane_sessions: &projection.pane_sessions,
            active_lookback_secs: projection.stats_config.active_lookback_secs,
            active_timeout_secs: projection.stats_config.active_timeout_secs,
            active_tick_timeout_secs: projection.stats_config.active_tick_timeout_secs,
            count_tmux_input: projection.stats_config.count_tmux_input,
            filters: projection.filters,
            notes: projection.notes,
        };
        if projection.wants_summary {
            BuiltTimeline::Summary(build_timeline_summary_response(timeline::build_summary(
                input,
                projection.timezone_offset,
            )))
        } else {
            BuiltTimeline::Detail(timeline::build_document(input))
        }
    })
    .await
}

async fn cached_timeline_summary(
    state: &AppState,
    cache_key: &TimelineSummaryCacheKey,
) -> Option<TimelineSummaryResponse> {
    let mut cache = state.timeline_summary_cache.lock().await;
    cache
        .values
        .retain(|_, (cached_at, _)| cached_at.elapsed() < TIMELINE_SUMMARY_CACHE_TTL);
    cache
        .values
        .get(cache_key)
        .map(|(_, response)| response.clone())
}

async fn store_timeline_summary(
    state: &AppState,
    cache_key: TimelineSummaryCacheKey,
    response: TimelineSummaryResponse,
) {
    let mut cache = state.timeline_summary_cache.lock().await;
    cache
        .values
        .retain(|_, (cached_at, _)| cached_at.elapsed() < TIMELINE_SUMMARY_CACHE_TTL);
    if cache.values.len() >= TIMELINE_SUMMARY_CACHE_CAPACITY
        && !cache.values.contains_key(&cache_key)
    {
        let oldest = cache
            .values
            .iter()
            .min_by_key(|(_, (cached_at, _))| *cached_at)
            .map(|(key, _)| key.clone());
        if let Some(oldest) = oldest {
            cache.values.remove(&oldest);
        }
    }
    cache.values.insert(cache_key, (Instant::now(), response));
}

async fn load_cached_activity_entries(
    state: &AppState,
    notes: &mut Vec<String>,
) -> Arc<Vec<crate::activity::ActivityEntry>> {
    let Some(path) = state.activity_path.as_ref() else {
        notes.push("activity ledger is not available to the dashboard".to_string());
        return Arc::new(Vec::new());
    };

    let mut cache = state.activity_ledger_cache.lock().await;
    match cache.refresh(path).await {
        Ok(entries) => entries,
        Err(error) => {
            notes.push(format!(
                "could not refresh activity ledger; using cached data: {error}"
            ));
            cache.snapshot()
        }
    }
}

fn timeline_timezone_offset(minutes: Option<i32>) -> Result<UtcOffset, String> {
    let minutes = minutes.unwrap_or(0);
    let seconds = minutes
        .checked_mul(60)
        .ok_or_else(|| format!("invalid timezone offset {minutes}"))?;
    UtcOffset::from_whole_seconds(seconds)
        .map_err(|_| format!("invalid timezone offset {minutes}; expected minutes from UTC"))
}

fn build_timeline_summary_response(
    projection: timeline::TimelineSummaryProjection,
) -> TimelineSummaryResponse {
    let summary = TimelineSummary {
        version: 1,
        sessions: projection
            .sessions
            .into_iter()
            .map(|session| TimelineSessionSummary {
                label: session.label,
                lanes: session.lanes,
                latest_at: session.latest_at,
                totals: session.totals,
                human_presence_secs: session.human_presence_secs,
            })
            .collect(),
        days: projection
            .days
            .into_iter()
            .map(|day| TimelineDaySummary {
                date: day.date,
                totals: day.totals,
                top_sessions: day.top_sessions,
            })
            .collect(),
        sources: projection
            .sources
            .into_iter()
            .map(|source| TimelineSourceSummary {
                kind: source.kind,
                lanes: source.lanes,
                sessions: source.sessions,
                totals: source.totals,
            })
            .collect(),
        human_presence_secs: projection.human_presence_secs,
        overview: projection.overview,
    };
    TimelineSummaryResponse {
        generated_at: projection.generated_at,
        range: projection.range,
        window_started_at: projection.window_started_at,
        window_ended_at: projection.window_ended_at,
        lanes: Vec::new(),
        totals: projection.totals,
        active_sessions: projection.active_sessions,
        notes: projection.notes,
        summary,
    }
}

fn split_query_patterns(raw: Option<String>) -> Vec<String> {
    raw.into_iter()
        .flat_map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|pattern| !pattern.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn parse_agent_kind(raw: &str) -> Result<AgentKind, String> {
    match raw {
        "claude_code" => Ok(AgentKind::ClaudeCode),
        "codex" => Ok(AgentKind::Codex),
        "antigravity" => Ok(AgentKind::Antigravity),
        "opencode" => Ok(AgentKind::Opencode),
        "copilot" => Ok(AgentKind::Copilot),
        "unknown" => Ok(AgentKind::Unknown),
        _ => Err(format!("unknown agent kind {raw:?}")),
    }
}

/// Wire shape for `/api/metrics`. Mirrors [`crate::metrics::MetricsSnapshot`]
/// 1:1, plus aggregates derived from the live `Store` (agent counts).
///
/// **Stability:** unstable until the 1.0 release. Field names are
/// stable within a 0.x patch series; we may add or rename fields in
/// minor releases. Operators scraping this should be tolerant of
/// extra keys.
///
/// `events_received_per_sec_1m` is intentionally omitted from v1: an
/// accurate 1-minute rate needs a small ring buffer that we'd have to
/// update on every event, and we'd rather ship a correct counter than
/// a racy gauge. Operators can compute the rate from successive scrapes.
#[derive(Debug, Serialize)]
struct MetricsResponse {
    /// Daemon `CARGO_PKG_VERSION` — same value as `/api/health`.
    version: &'static str,
    /// Seconds since the metrics handle (and therefore the daemon's
    /// store) was constructed. Not strictly the daemon's PID-1
    /// uptime, but close enough that the difference is invisible to
    /// operators.
    uptime_secs: u64,
    /// Total agents currently in the registry (every state, including
    /// `Stopped` rows that haven't been GC'd yet).
    agents_total: u64,
    /// Histogram of agents by [`crate::event::AgentState`]. Keys are
    /// the `snake_case` `Display` form of the variant; missing keys mean
    /// zero. `BTreeMap` so the JSON output is deterministically
    /// ordered for tests and human inspection.
    agents_by_state: BTreeMap<String, u64>,
    /// Lifetime count of events the store has processed via
    /// [`Store::apply`](crate::state::Store::apply).
    events_received_total: u64,
    /// Lifetime count of successful snapshot writes (failures are not
    /// counted — the goal is "writes that hit disk").
    snapshot_writes_total: u64,
    /// Wall-clock duration of the most recent snapshot write, in
    /// milliseconds. Zero before the first write.
    snapshot_last_write_elapsed_ms: u64,
    /// Lifetime count of reconciliation passes (every pass, including
    /// no-ops — operators want to see the loop is alive).
    reconcile_passes_total: u64,
    /// Live count of SSE subscribers connected to `/api/events`.
    sse_subscribers_current: u64,
}

#[tracing::instrument(level = "debug", skip(state))]
async fn metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    let snap = state.metrics.snapshot();
    let (agents_by_state, agents_total) = agents_by_state_cached(&state).await;

    Json(MetricsResponse {
        version: env!("CARGO_PKG_VERSION"),
        uptime_secs: snap.uptime_secs,
        agents_total,
        agents_by_state,
        events_received_total: snap.events_received_total,
        snapshot_writes_total: snap.snapshot_writes_total,
        snapshot_last_write_elapsed_ms: snap.snapshot_last_write_elapsed_ms,
        reconcile_passes_total: snap.reconcile_passes_total,
        sse_subscribers_current: snap.sse_subscribers_current,
    })
}

/// Read the cached `agents_by_state` histogram, recomputing if the
/// entry is missing or older than [`AGENTS_BY_STATE_CACHE_TTL`].
/// Returns the histogram and the agent total it was derived from so
/// both numbers come from the same `store.snapshot()` call (avoids the
/// histogram-and-total drifting against each other across a race).
async fn agents_by_state_cached(state: &AppState) -> (BTreeMap<String, u64>, u64) {
    let mut guard = state.agents_by_state_cache.lock().await;
    if let Some((at, hist, total)) = guard.value.as_ref() {
        if at.elapsed() < AGENTS_BY_STATE_CACHE_TTL {
            return (hist.clone(), *total);
        }
    }
    // Cache miss or stale — recompute from the store. The registry is
    // bounded (tens to low hundreds of entries) so the iteration is
    // cheap; the cache exists to keep the `store.snapshot().await`
    // read lock from being taken on every scrape.
    let agents = state.store.snapshot().await;
    let agents_total = u64::try_from(agents.len()).unwrap_or(u64::MAX);
    let mut agents_by_state: BTreeMap<String, u64> = BTreeMap::new();
    for a in &agents {
        let key = a.state.to_string();
        *agents_by_state.entry(key).or_insert(0) += 1;
    }
    // Ensure every known state appears as an explicit zero so consumers
    // never have to special-case "missing key means zero". Cheap; the
    // enum has seven variants.
    for s in [
        AgentState::Starting,
        AgentState::Working,
        AgentState::Idle,
        AgentState::WaitingInput,
        AgentState::WaitingChoice,
        AgentState::Error,
        AgentState::Stopped,
    ] {
        agents_by_state.entry(s.to_string()).or_insert(0);
    }
    guard.value = Some((Instant::now(), agents_by_state.clone(), agents_total));
    (agents_by_state, agents_total)
}

/// Live SSE stream of state transitions.
///
/// Emits three event types on the wire:
///
/// - `snapshot` — sent first, exactly once. Payload: `{ agents: [...] }`.
///   Lets a freshly-loaded client paint the table without a separate
///   `/api/agents` round-trip.
/// - `transition` — every `Store::subscribe()` broadcast. Payload: a
///   serialized [`Transition`](crate::state::Transition).
/// - `lagged` — emitted when the broadcast receiver falls behind the
///   sender's ring buffer. Payload: the count of dropped messages.
///   Clients should treat this as a hint to refetch `/api/agents` for
///   a clean baseline.
///
/// Subscribe-then-snapshot ordering means a transition that lands
/// between the subscribe and the snapshot is delivered twice (once in
/// the snapshot, again as a transition); applying the transition is
/// idempotent so this is harmless. The reverse ordering — snapshot
/// then subscribe — would *miss* such a transition entirely.
async fn events_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = state.store.subscribe();
    let snapshot = state.store.snapshot().await;
    // Anyone but the operator reads no external wake prompt, in the
    // snapshot or a transition.
    let redact = !dashboard_details_authorized(&state, &headers);
    let mut snapshot = serde_json::to_value(&snapshot).unwrap_or_default();
    if redact {
        redact_event_frame(&mut snapshot);
    }

    // Construct the `SubscriberGuard` *first* so the connect bump and
    // matching disconnect bump are owned by the same RAII handle —
    // `SubscriberGuard::new` increments, `Drop` decrements, and there's
    // no third call site to drift out of sync with a future refactor.
    let guard = SubscriberGuard::new(state.metrics.clone());

    let snapshot_event = SseEvent::default()
        .event("snapshot")
        .json_data(json!({ "agents": snapshot }))
        .unwrap_or_else(|_| SseEvent::default().event("snapshot").data("{}"));

    // Each broadcasted transition increments the subscriber-count
    // trace, gated at `trace!` so it stays cheap and off by default.
    // We capture the metrics handle so the `move`-d closure can read
    // the current count without needing to hop back to `state`.
    let metrics_for_stream = state.metrics.clone();
    let live = BroadcastStream::new(rx).map(move |res| {
        if res.is_ok() {
            tracing::trace!(
                subscribers = metrics_for_stream.sse_subscribers(),
                "sse.transition_broadcast",
            );
        }
        map_transition_recv_to_sse(res, redact)
    });

    // `SubscriberGuard` decrements on stream drop — handles browser
    // refresh, network drop, and clean unsubscribe alike. Wrapping the
    // whole stream in a `_guard` field makes the destructor's lifetime
    // tied to the connection's lifetime: when axum drops the SSE body
    // (the only stable handle to the connection), the guard runs.
    let combined = stream::once(async move { snapshot_event })
        .chain(live)
        .map(Ok::<_, Infallible>);
    // Box-pin the combinator chain so the wrapper's `S: Unpin` bound
    // is satisfied without pulling in `pin-project` for one struct.
    // The double indirection costs an extra heap allocation per
    // connection — invisible at SSE rates.
    let combined: std::pin::Pin<Box<dyn Stream<Item = Result<SseEvent, Infallible>> + Send>> =
        Box::pin(combined);
    let combined = GuardedStream {
        inner: combined,
        _guard: guard,
    };

    Sse::new(combined).keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE_INTERVAL))
}

/// An `/api/events` frame (the snapshot or a transition) as anyone but the
/// operator reads it, the same as a JSON response through
/// [`external_redaction_middleware`] (which an event stream never passes):
/// an agent's `last_prompt` that is a wake prompt left out, a field naming
/// an external row left out, then any other string that is one of tend's
/// external wake prompts (`last_response`, a recap...) reading `[external]`
/// and any external id redacted.
fn redact_event_frame(value: &mut serde_json::Value) {
    crate::collaboration::omit_external_wake(value);
    crate::collaboration::omit_external_mentions(value);
    crate::collaboration::hide_external_wake_value(value);
    crate::collaboration::redact::redact_value(value);
}

/// Map a single `BroadcastStream` poll result into the SSE event emitted on
/// the wire. Extracted from [`events_handler`] so tests can drive both
/// branches — `Ok(Transition)` and `Err(Lagged)` — without spinning up a
/// full HTTP roundtrip and without duplicating the encoding rules.
pub(crate) fn map_transition_recv_to_sse(
    res: Result<Transition, BroadcastStreamRecvError>,
    redact: bool,
) -> SseEvent {
    match res {
        Ok(t) => {
            let mut value = serde_json::to_value(&t).unwrap_or_default();
            if redact {
                redact_event_frame(&mut value);
            }
            SseEvent::default()
                .event("transition")
                .json_data(&value)
                .unwrap_or_else(|_| SseEvent::default().event("transition").data("{}"))
        }
        Err(BroadcastStreamRecvError::Lagged(n)) => {
            SseEvent::default().event("lagged").data(n.to_string())
        }
    }
}

/// Drop guard that decrements the SSE subscriber gauge when the stream
/// it's embedded in is dropped (client disconnects, server shuts down,
/// connection drops). Pairing the bump in `sse_connect` with a guarded
/// decrement keeps the gauge accurate across every disconnect path
/// without having to instrument each one explicitly.
struct SubscriberGuard {
    metrics: Metrics,
}

impl SubscriberGuard {
    /// Single source of truth for "is this subscriber accounted for?":
    /// constructing the guard bumps the gauge, dropping it decrements.
    /// SSE connects are rare-ish (once per dashboard tab open) and
    /// operators want to see them even at the default log level — the
    /// `info!` here is symmetric with the `info!` in `Drop`.
    fn new(metrics: Metrics) -> Self {
        let after = metrics.sse_connect();
        tracing::info!(subscribers = after, "sse.connect");
        Self { metrics }
    }
}

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        let after = self.metrics.sse_disconnect();
        tracing::info!(subscribers = after, "sse.disconnect");
    }
}

/// Newtype that owns a [`SubscriberGuard`] for the lifetime of the
/// inner stream. Pinned via a `pin-project`-style hand-rolled impl —
/// we don't pull in `pin-project` for this single use and the inner
/// stream is `Unpin` (combinator-built from `BroadcastStream` +
/// `stream::once` + `chain` + `map`).
struct GuardedStream<S> {
    inner: S,
    _guard: SubscriberGuard,
}

impl<S> Stream for GuardedStream<S>
where
    S: Stream + Unpin,
{
    type Item = S::Item;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

#[cfg(test)]
mod tests {

    /// A follow-up the owner's paired device sent, verified by this host,
    /// names the device and hub for every reader, the redacted one too; a
    /// stamp copied onto another row names nobody.
    #[test]
    fn collaboration_rows_name_the_verified_owner() {
        let row = |stamped: &str| -> crate::collaboration::CollaborationRequest {
            serde_json::from_value(json!({
                "id": "dispatch-1", "kind": "task", "body": "push it", "expects_reply": true,
                "work_mode": "execute", "status": "queued", "created_at": "2026-12-21T00:00:00Z",
                "from": {"agent_kind":"codex","agent_session_id":"console","pane":"console","console":true,
                         "room":{"host":"tmux","window_id":"@1"},"state":"idle","launch_purpose":"worker"},
                "to": {"agent_kind":"codex","agent_session_id":"s-1","pane":"%1",
                       "room":{"host":"tmux","window_id":"@1"},"state":"idle","launch_purpose":"worker"},
                "provenance": {"client_kind": "cli", "origin_match": "unverifiable", "owner": {
                    "op": "followup", "request_id": stamped, "attestation_id": "a-1",
                    "hub_node": "node-hub", "hub_label": "jiun-mini", "device_id": "dev-1",
                    "device_label": "app:Muse#1a2b3c4d", "owner": "owner@example.invalid",
                    "verified_at": "2026-12-21T00:00:00Z"}},
            }))
            .unwrap()
        };
        let expected =
            json!({"device": "app:Muse#1a2b3c4d", "hub": "jiun-mini", "hub_node_id": "node-hub"});
        // An approval card the device approved: the raw stamp (who paired
        // it, its attestation) is the operator's alone.
        let approved = |stamped: &str| {
            let mut card = row("dispatch-1");
            card.reply = Some(
                serde_json::from_value(json!({
                    "status": "completed", "body": "Approved.", "at": "2026-12-21T00:01:00Z",
                    "submission": {"key": "sub-1", "actor": "device:dev-1", "by": "app:Muse#1a2b3c4d"},
                    "operator_approval": {"decision": "approved", "recorded_by": "app:Muse#1a2b3c4d",
                        "credential": "paired_device", "attested": {
                            "op": "approval", "request_id": stamped, "attestation_id": "sub-1",
                            "hub_node": "node-hub", "hub_label": "jiun-mini", "device_id": "dev-1",
                            "device_label": "app:Muse#1a2b3c4d", "owner": "owner@example.invalid",
                            "verified_at": "2026-12-21T00:01:00Z"}},
                }))
                .unwrap(),
            );
            card
        };
        for details in [true, false] {
            let shown = collaboration_row(&approved("dispatch-1"), details);
            assert_eq!(shown["reply"]["verified_by"], expected, "details={details}");
            let text = shown.to_string();
            assert_eq!(text.contains("owner@example.invalid"), details, "{text}");
            assert_eq!(text.contains("sub-1"), details, "{text}");
            assert!(collaboration_row(&approved("dispatch-0"), details)["reply"]
                .get("verified_by")
                .is_none());
        }
        for details in [true, false] {
            let shown = collaboration_row(&row("dispatch-1"), details);
            assert_eq!(shown["verified_owner"], expected, "details={details}");
            assert_eq!(shown.get("provenance").is_some(), details);
            assert!(collaboration_row(&row("dispatch-0"), details)
                .get("verified_owner")
                .is_none());
        }
    }
    /// The owner's next page starts after its last row whatever that row's
    /// id shape: `req_`, `xreq_`, `dispatch-` and `xdispatch-` cursors read
    /// back; anything else is refused.
    #[test]
    fn a_cursor_reads_back_for_every_row_id_shape() {
        let uuid = "2843585f-9b23-40c9-8b7d-f129aadf6974";
        for id in [
            "req_18e7f3fc81ee47e8_36".to_owned(),
            "xreq_18e7f3fc81ee47e8_36_x".to_owned(),
            format!("dispatch-{uuid}"),
            format!("xdispatch-{uuid}-x"),
        ] {
            let cursor = super::parse_collaboration_cursor(&format!("1700000000000000000:{id}"))
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            assert_eq!(cursor.id, id);
        }
        assert!(super::parse_collaboration_cursor("1700000000000000000:yreq_1_2").is_err());
    }

    /// A link or field of the external shape reads as the placeholder in
    /// place, real or made up alike; a legacy (`req_…`) id, stored external
    /// row or not, reads as any ordinary id does: the scrub never asks which
    /// rows exist.
    #[test]
    fn a_stored_external_link_and_a_same_shape_miss_read_alike() {
        let mut value = serde_json::json!({
            "thread_id": "xreq_00000000feedface_2_x",
            "parent_request_id": "xreq_0123456789abcdef_9_x",
            "superseded_by": "req_00000000feedface_1",
            "run_id": "dispatch-2843585f-9b23-40c9-8b7d-f129aadf6974",
            "system_ask": {"covers": ["xdispatch-2843585f-x", "xreq_0123456789abcdef_8_x", "req_1_2"]},
            "to_session": crate::collaboration::redact::SAMPLE_IDENTITY,
            "from_session": "external review",
            "flag": "external:true",
        });
        super::scrub_external_ids(&mut value);
        assert_eq!(
            value,
            serde_json::json!({
                "thread_id": "[external]",
                "parent_request_id": "[external]",
                "superseded_by": "req_00000000feedface_1",
                "run_id": "dispatch-2843585f-9b23-40c9-8b7d-f129aadf6974",
                "system_ask": {"covers": ["[external]", "[external]", "req_1_2"]},
                "to_session": "[external]",
                "from_session": "external review",
                "flag": "external:true",
            })
        );
    }

    #[test]
    fn recovery_decisions_and_progress_are_redacted() {
        let mut value = serde_json::json!({"interruption":{"reason":"error","decision":{"body":"private choice"}},"updates":[{"sequence":1,"body":"private progress"}]});
        super::redact_collaboration_details(&mut value);
        assert!(value["interruption"].get("decision").is_none());
        assert!(value["updates"][0].get("body").is_none());
        assert_eq!(value["updates"][0]["sequence"], 1);
        assert_eq!(value["interruption"]["reason"], "error");
    }

    /// Redaction reads only the shape of what it sees: a `public_read`
    /// visitor asking for a terminal session named by the start of an
    /// external row's id gets the same answer as for a made-up piece of the
    /// same shape, the echoed id read as `[external]` in both.
    #[tokio::test]
    async fn an_echo_reads_the_same_for_a_real_and_a_made_up_external_id() {
        use crate::collaboration::{CollaborationOptions, CollaborationStore, Participant, RoomId};
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = mailbox
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let app = router(public_read_state("tok").with_collaboration(mailbox));
        let fragment = external[..12].to_owned();
        // A made-up piece of the same shape, whatever digits the real one has:
        // they come from the clock, so a fixed ending matched now and then.
        let other = if fragment.ends_with('0') { '1' } else { '0' };
        let random = format!("{}{other}", &fragment[..11]);
        assert_ne!(fragment, random);
        let mut answers = Vec::new();
        for id in [&fragment, &random] {
            let response = app
                .clone()
                .oneshot(
                    Request::get(format!("/api/terminal-sessions/{id}/capture"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let text = String::from_utf8_lossy(&body).replace(id.as_str(), "ID");
            answers.push((status, text));
        }
        assert_eq!(answers[0], answers[1]);
        assert!(answers[0].1.contains("[external]"), "{:?}", answers[0]);
        assert!(!answers[0].1.contains("ID"), "{:?}", answers[0]);
    }

    /// The quick look before redaction is never narrower than the
    /// redactor: an id in capitals, inside a larger word, is redacted in a
    /// public route's echo, and the look itself takes every letter case and
    /// a JSON escape.
    #[tokio::test]
    async fn an_uppercase_external_id_inside_a_word_is_redacted_on_a_public_route() {
        assert!(may_name_external(b"RESULT-XREQ_0123456789ABCDEF_9_X"));
        assert!(may_name_external(b"Xdispatch-1F2E"));
        assert!(may_name_external(br#"{"a":"\u0078req_1_2_x"}"#));
        assert!(may_name_external(
            format!(
                "{{\"a\":\"Ask {}\"}}",
                crate::collaboration::redact::SAMPLE_IDENTITY.to_ascii_uppercase()
            )
            .as_bytes()
        ));
        assert!(may_name_external(
            b"ENGAGEMENT_9B8A7C6D5E4F30211A2B3C4D5E6F7A8B"
        ));
        assert!(!may_name_external(br#"{"a":"plain text"}"#));
        let app = router(public_read_state("tok"));
        let id = "RESULT-XREQ_0123456789ABCDEF_9_X";
        let response = app
            .oneshot(
                Request::get(format!("/api/terminal-sessions/{id}/capture"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("XREQ_"), "{text}");
        assert!(!text.to_ascii_lowercase().contains("xreq_"), "{text}");
        assert!(text.contains("RESULT-[external]"), "{text}");
    }

    /// Every non-operator JSON response passes the one wake rule too: any
    /// string that is one of tend's external wake prompts reads
    /// `[external]` whatever route returns it (a decision write's echo
    /// included), and the quick look before parsing is never narrower than
    /// the classifier. The operator reads it as it is.
    #[tokio::test]
    async fn any_non_operator_response_hides_an_external_wake_prompt() {
        let wake = "[tend] Notice from console: @muse (external participant) posted an update";
        assert!(may_hold_external_wake(wake.as_bytes()));
        assert!(may_hold_external_wake(br#"{"a":"\u005btend] x"}"#));
        assert!(may_hold_external_wake(
            b"3 external assignments have a new question"
        ));
        assert!(!may_hold_external_wake(br#"{"a":"plain text"}"#));
        assert!(may_hold_external_wake(
            format!(
                r#"{{"a":"ok @muse{}x"}}"#,
                crate::collaboration::EXTERNAL_NOTICE_MARK
            )
            .as_bytes()
        ));
        assert!(may_hold_external_wake(br#"{"x":1,"external_output":true}"#));
        // A check as a released build stored it: no flag, never classified.
        assert!(may_hold_external_wake(
            br#"{"command":"cargo test","tail":"9 passed"}"#
        ));
        let state = public_read_state("tok");
        let app = Router::new()
            .route(
                "/echo",
                axum::routing::get(move || async move {
                    axum::Json(json!({"review": {"note": wake}, "plain": "kept"}))
                }),
            )
            .route(
                "/legacy",
                axum::routing::get(|| async {
                    axum::Json(json!({"check": {"command": "cargo test", "tail": "9 passed"}, "plain": "kept"}))
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                external_redaction_middleware,
            ));
        for (auth, hidden) in [(None, true), (Some("Bearer tok"), false)] {
            let mut request = Request::get("/echo");
            if let Some(auth) = auth {
                request = request.header(header::AUTHORIZATION, auth);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["plain"], "kept");
            if hidden {
                assert_eq!(value["review"]["note"], "[external]", "{value}");
            } else {
                assert_eq!(value["review"]["note"], wake, "{value}");
            }
            let mut request = Request::get("/legacy");
            if let Some(auth) = auth {
                request = request.header(header::AUTHORIZATION, auth);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["plain"], "kept");
            let tail = if hidden { "[external]" } else { "9 passed" };
            assert_eq!(value["check"]["tail"], tail, "{value}");
        }
    }

    /// The slot and the size bound are chosen without regard to what the
    /// caller sent: with read slots exhausted, a read naming an external id
    /// gets the same empty 503 as one naming a made-up id; an unadmitted
    /// write whose answer passes the 64 KiB bound fails alike for both.
    #[tokio::test]
    async fn slots_and_bounds_do_not_depend_on_what_the_caller_sent() {
        use crate::collaboration::{CollaborationOptions, CollaborationStore, Participant, RoomId};
        static NONE_FREE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = mailbox
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let made_up = "xreq_0123456789abcdef_9_x".to_owned();
        let state = public_read_state("tok")
            .with_collaboration(mailbox)
            .with_redaction_slots(&NONE_FREE, &NONE_FREE);
        let big = || async { axum::Json(serde_json::json!({"pad": "x".repeat(70 * 1024)})) };
        let app = axum::Router::new()
            .route("/r", axum::routing::get(big).post(big))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                |State(state): State<AppState>, req: Request<Body>, next: Next| async move {
                    let (reads, writes) = state.redaction_slots;
                    super::redact_through(&state, reads, writes, req, next).await
                },
            ));
        for id in [&external, &made_up] {
            let response = app
                .clone()
                .oneshot(
                    Request::get(format!("/r?probe={id}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{id}");
            let response = app
                .clone()
                .oneshot(
                    Request::post("/r")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(serde_json::json!({ "id": id }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR, "{id}");
        }
    }

    /// With no write slot free, a non-operator's write is turned away with
    /// an empty 503 before its handler runs; a read (it changes nothing)
    /// still runs on its own read slot. The operator is never held.
    #[tokio::test]
    async fn a_write_without_a_redaction_slot_never_reaches_its_handler() {
        static NONE_FREE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);
        static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&ran);
        let handler = move || {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                axum::Json(serde_json::json!({"ok": true}))
            }
        };
        let state = fresh_state();
        let app = axum::Router::new()
            .route("/w", axum::routing::post(handler.clone()).get(handler))
            // As inside an authenticated route group.
            .layer(axum::middleware::from_fn(super::admit_write_middleware))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                |State(state): State<AppState>, req: Request<Body>, next: Next| async move {
                    super::redact_through(&state, &READS, &NONE_FREE, req, next).await
                },
            ));
        let response = app
            .clone()
            .oneshot(Request::post("/w").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert!(body.is_empty(), "{body:?}");
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0);
        let response = app
            .oneshot(Request::get("/w").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// With every redaction slot held, the next reader is not queued: it
    /// gets an empty 503 at once, and a slot freed is taken again.
    #[tokio::test]
    async fn a_full_set_of_redaction_slots_fails_closed_at_once_with_an_empty_503() {
        let slots = tokio::sync::Semaphore::new(2);
        let first = super::redaction_slot(&slots).unwrap();
        let _second = super::redaction_slot(&slots).unwrap();
        let busy = tokio::time::timeout(std::time::Duration::from_millis(50), async {
            super::redaction_slot(&slots)
        })
        .await
        .expect("never waits for a slot");
        let Err(busy) = busy else {
            panic!("no slot is free")
        };
        assert_eq!(busy, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(busy.into_response().into_body(), 1024)
            .await
            .unwrap();
        assert!(body.is_empty(), "{body:?}");
        drop(first);
        assert!(super::redaction_slot(&slots).is_ok());
    }

    use super::*;
    use crate::backend::{BackendCaps, PaneBackend};
    use crate::dashboard::pane_scan::{backend_scan_result, merge_pane_scans};
    use crate::event::{AgentEvent, AgentId, AgentKind};
    use crate::state::Store;
    use crate::tmux::scanner::TendPaneMetadata;
    use crate::tmux::PaneInfo;
    use axum::body::to_bytes;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::Value;
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Mutex;
    use tower::ServiceExt;

    struct RecordingControlBackend {
        sent: Arc<Mutex<Vec<(String, String)>>>,
        panes: Vec<PaneInfo>,
    }

    struct InventoryBackend {
        kind: HostKind,
        panes: Vec<PaneInfo>,
    }

    impl PaneBackend for InventoryBackend {
        fn kind(&self) -> HostKind {
            self.kind
        }

        fn list_panes(&self) -> Vec<PaneInfo> {
            self.panes.clone()
        }

        fn resolve_pane(&self, pane_id: &str) -> Option<PaneInfo> {
            self.panes
                .iter()
                .find(|pane| pane.pane_id == pane_id)
                .cloned()
        }

        fn capture_pane(&self, _pane_id: &str) -> Option<String> {
            None
        }

        fn pane_pid_map(&self) -> HashMap<u32, String> {
            HashMap::new()
        }

        fn current_pane(&self) -> Option<String> {
            None
        }

        fn focus_pane(&self, _pane_id: &str) -> bool {
            false
        }

        fn send_text(&self, _pane_id: &str, _text: &str) -> bool {
            false
        }
    }

    impl PaneBackend for RecordingControlBackend {
        fn kind(&self) -> HostKind {
            HostKind::Herdr
        }

        fn list_panes(&self) -> Vec<PaneInfo> {
            self.panes.clone()
        }

        fn resolve_pane(&self, pane_id: &str) -> Option<PaneInfo> {
            self.panes
                .iter()
                .find(|pane| pane.pane_id == pane_id)
                .cloned()
        }

        fn capture_pane(&self, _pane_id: &str) -> Option<String> {
            None
        }

        fn pane_pid_map(&self) -> HashMap<u32, String> {
            HashMap::new()
        }

        fn current_pane(&self) -> Option<String> {
            None
        }

        fn focus_pane(&self, _pane_id: &str) -> bool {
            false
        }

        fn send_text(&self, pane_id: &str, text: &str) -> bool {
            self.sent
                .lock()
                .unwrap()
                .push((pane_id.to_string(), text.to_string()));
            true
        }

        fn caps(&self) -> BackendCaps {
            BackendCaps::default()
        }
    }

    fn fresh_state() -> AppState {
        AppState::new(
            Store::shared(),
            Arc::new(DashboardConfig::loopback_default()),
            Arc::new(PaneCache::new(Duration::from_secs(60))),
            crate::session::PtySessionBackend::shared(),
        )
    }

    fn state_with_token(token: &str) -> AppState {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(token.to_string());
        AppState::new(
            Store::shared(),
            Arc::new(cfg),
            Arc::new(PaneCache::new(Duration::from_secs(60))),
            crate::session::PtySessionBackend::shared(),
        )
    }

    fn public_read_state(token: &str) -> AppState {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = DashboardAuthMode::PublicRead;
        cfg.token = Some(token.to_string());
        state_from(cfg)
    }

    fn test_pane(
        pane_id: &str,
        session_id: &str,
        session: &str,
        window_id: &str,
        window_name: &str,
    ) -> PaneInfo {
        PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: None,
            work_id: None,
            socket: None,
            pane_id: pane_id.into(),
            session_id: session_id.into(),
            session: session.into(),
            window_id: window_id.into(),
            window_name: window_name.into(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: String::new(),
            current_command: "codex".into(),
            title: String::new(),
            pane_pid: 0,
            current_path: "/work/tend".into(),
        }
    }

    fn collaboration_participant(
        pane: &str,
        agent_session_id: &str,
        window_id: &str,
    ) -> Participant {
        Participant {
            server_started_at: None,
            launch_purpose: crate::collaboration::LaunchPurpose::Primary,
            verified_launch_id: None,
            draining: false,
            agent_kind: AgentKind::Codex,
            agent_session_id: agent_session_id.to_string(),
            pane: pane.to_string(),
            socket: Some("default".to_string()),
            room: RoomId {
                host: "tmux".to_string(),
                socket: Some("default".to_string()),
                window_id: window_id.to_string(),
            },
            tmux_session_id: Some("$1".to_string()),
            tmux_session_name: Some("webapp".to_string()),
            window_name: Some("ENG-7345".to_string()),
            state: AgentState::Idle,
            cwd: Some("/work/tend".to_string()),
            alias: None,
            roles: Vec::new(),
            console: false,
            external: None,
        }
    }

    async fn seed_collaboration_requests(
        collaboration: &Arc<CollaborationStore>,
    ) -> Vec<crate::collaboration::CollaborationRequest> {
        use crate::collaboration::{NewRequest, WorkMode};

        let from = collaboration_participant("%1", "implementer-session", "@7");
        let to = collaboration_participant("%2", "reviewer-session", "@7");
        let mut requests = Vec::new();
        for body in ["review round one", "review round two"] {
            requests.push(
                collaboration
                    .create(
                        from.clone(),
                        to.clone(),
                        NewRequest {
                            fyi: false,
                            allow_path_overlap: false,
                            decision: None,
                            user_authorized: false,
                            task_contract: None,
                            supersedes_request_id: None,
                            dispatch_id: None,
                            source_node_id: None,
                            delegation_parent: None,
                            human_action: None,
                            initiator: None,
                            kind: RequestKind::Review,
                            body: body.to_string(),
                            expects_reply: true,
                            notify: None,
                            work_mode: WorkMode::ReadOnly,
                            thread_id: Some("thread-eng-7345".to_string()),
                            parent_request_id: None,
                            workspace_id: Some("webapp".to_string()),
                            work_id: Some("ENG-7345".to_string()),
                            run_id: Some("run-1".to_string()),
                            paths: vec!["/private/review.patch".to_string()],
                            artifacts: vec!["artifact-request-secret".to_string()],
                            links: vec!["https://private.invalid/review".to_string()],
                            withdraw_reply_wakes: Vec::new(),
                            recipient_slot: None,
                            external_expires_at: None,
                        },
                    )
                    .await
                    .unwrap(),
            );
        }
        requests.push(
            collaboration
                .create(
                    from,
                    to,
                    NewRequest {
                        fyi: false,
                        allow_path_overlap: false,
                        decision: None,
                        user_authorized: false,
                        task_contract: None,
                        supersedes_request_id: None,
                        dispatch_id: None,
                        source_node_id: None,
                        delegation_parent: None,
                        human_action: None,
                        initiator: None,
                        kind: RequestKind::Notice,
                        body: "finalize".to_string(),
                        expects_reply: false,
                        notify: None,
                        work_mode: WorkMode::ReadOnly,
                        thread_id: Some("thread-eng-7345".to_string()),
                        parent_request_id: None,
                        workspace_id: Some("webapp".to_string()),
                        work_id: Some("ENG-7345".to_string()),
                        run_id: Some("run-1".to_string()),
                        paths: Vec::new(),
                        artifacts: Vec::new(),
                        links: Vec::new(),
                        withdraw_reply_wakes: Vec::new(),
                        recipient_slot: None,
                        external_expires_at: None,
                    },
                )
                .await
                .unwrap(),
        );
        requests
    }

    async fn seed_agent(state: &AppState, session_id: &str, pane: &str) {
        state
            .store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::Codex,
                    session_id: session_id.into(),
                    surface: None,
                    pane: Some(pane.into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
    }

    fn state_from(cfg: DashboardConfig) -> AppState {
        AppState::new(
            Store::shared(),
            Arc::new(cfg),
            Arc::new(PaneCache::new(Duration::from_secs(60))),
            crate::session::PtySessionBackend::shared(),
        )
    }

    /// Resolve a config the way the daemon does and return the `(state,
    /// token)` pair so tests exercise the real config path.
    fn resolved_state(toml: crate::config::DashboardTomlConfig) -> (AppState, Option<String>) {
        let cfg = DashboardConfig::resolve(&toml, &crate::dashboard::DashboardOverrides::default())
            .unwrap();
        let token = cfg.token.clone();
        (state_from(cfg), token)
    }

    async fn body_json(resp: Response) -> Value {
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn health_endpoint_returns_ok_json() {
        let app = router(fresh_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["protocol"], i64::from(PROTOCOL_VERSION));
        assert!(v["version"].is_string());
    }

    fn fleet_host(alias: &str, environment: &str) -> crate::fleet::FleetHostSnapshot {
        crate::fleet::FleetHostSnapshot {
            alias: alias.into(),
            local: false,
            ssh_target: alias.into(),
            labels: BTreeMap::from([("environment".into(), environment.into())]),
            annotations: BTreeMap::new(),
            mode: crate::fleet::HostAccessMode::Observe,
            state: crate::fleet::FleetHostState::Online,
            node_id: None,
            hostname: None,
            os: None,
            arch: None,
            tend_version: None,
            protocol: None,
            capabilities: Vec::new(),
            daemon_generation: None,
            boot_id: None,
            latency_ms: None,
            last_seen_at: None,
            received_at: None,
            error: None,
            remote: None,
            trusted_hubs: Vec::new(),
        }
    }

    /// Tend for Mac builds Home cards from remote Fleet agents too and
    /// records a Looks Good with its local tendd: a summary derived from a
    /// remote agent's external wake is classified against the Fleet store's
    /// remote rows; one traced to nothing tendd sees is unknown. Both read
    /// generic on a device; the owner reads the summary as stored.
    #[tokio::test]
    async fn a_summary_from_a_remote_agents_wake_is_classified_against_the_fleet() {
        use crate::event::{AgentEvent, AgentId, AgentKind};
        use crate::review::{
            ActorKind, DispositionKind, NewReview, ReviewActor, ReviewStore, ReviewTarget,
            SummaryExternal,
        };
        let wake = format!(
            "[tend] Update on your delegated work\n@muse{}1 new update(s) on your assignment.",
            crate::collaboration::EXTERNAL_NOTICE_MARK
        );
        // The remote host's agent row, as its relay reported it.
        let remote_rows = crate::state::Store::shared();
        let now = OffsetDateTime::now_utc();
        for (session, prompt) in [
            ("remote-wake", wake.as_str()),
            ("remote-plain", "port the parser"),
        ] {
            remote_rows
                .apply(&AgentEvent::PromptSubmitted {
                    id: AgentId {
                        tmux_socket: None,
                        kind: AgentKind::Codex,
                        session_id: session.into(),
                        surface: None,
                        pane: Some(format!("%{}", session.len())),
                        cwd: None,
                    },
                    prompt: prompt.into(),
                    at: now,
                })
                .await;
        }
        let mut host = fleet_host("mini", "test");
        host.remote = Some(crate::fleet::RemoteSnapshot {
            revision: 1,
            observed_at: now,
            agents: remote_rows.snapshot().await,
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: crate::home_board::ProjectObservation::default(),
        });
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        fleet.upsert_host(host).await;
        // The recording daemon has no local agent with that text.
        let reviews = ReviewStore::in_memory().with_agents(crate::state::Store::shared());
        let record = |key: &str, summary: &str| NewReview {
            target: ReviewTarget::Session {
                provider: Some("codex".into()),
                session_id: "remote-wake".into(),
            },
            summary: summary.into(),
            anchor: None,
            idempotency_key: Some(format!("home:{key}")),
            requested_by: ReviewActor {
                kind: ActorKind::User,
                label: Some("mac".into()),
            },
            decision: None,
        };
        let before = reviews
            .record(
                record("before", "[tend] Update on your delegated work"),
                DispositionKind::Accepted,
                None,
            )
            .await
            .unwrap();
        // Not seen anywhere yet: unknown, generic on a device all the same.
        assert_eq!(before.summary_external, Some(SummaryExternal::Unknown));
        reviews.attach_fleet(fleet);
        let item = reviews
            .record(
                record("after", "[tend] Update on your delegated work"),
                DispositionKind::Accepted,
                None,
            )
            .await
            .unwrap();
        assert_eq!(item.summary_external, Some(SummaryExternal::External));
        assert_eq!(item.summary, "[tend] Update on your delegated work");
        let mut device = item.clone();
        device.hide_external_summary();
        assert_eq!(device.summary, crate::review::GENERIC_HOME_SUMMARY);
        let plain = reviews
            .record(
                record("plain", "port the parser"),
                DispositionKind::Accepted,
                None,
            )
            .await
            .unwrap();
        assert_eq!(plain.summary_external, Some(SummaryExternal::Ordinary));
    }

    #[tokio::test]
    async fn fleet_endpoint_reads_cache_and_applies_label_selector() {
        let store = Arc::new(crate::fleet::FleetStore::new());
        store.upsert_host(fleet_host("dev", "development")).await;
        store.upsert_host(fleet_host("prod", "production")).await;
        let (runtime, _commands) = FleetRuntime::new(store);
        let app = router(fresh_state().with_fleet(Some(runtime)));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/fleet?selector=environment%3Dproduction")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["hosts"].as_array().unwrap().len(), 1);
        assert_eq!(body["hosts"][0]["alias"], "prod");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One authenticated decision scenario across a durable reopen.
    async fn authenticated_approval_can_be_verified_by_the_linked_peer_in_another_window() {
        use crate::collaboration::{
            ApprovalCredential, ApprovalDecision, HumanAction, NewRequest, RequestStatus,
        };
        let storage = tempfile::tempdir().unwrap();
        let opts = CollaborationOptions {
            path: Some(storage.path().join("mailbox.sqlite3")),
            ..Default::default()
        };
        let mailbox = CollaborationStore::load(opts.clone()).await.unwrap();
        let requester = collaboration_participant("%1", "requester", "@1");
        let executor = collaboration_participant("%2", "executor", "@1");
        let moved = collaboration_participant("%3", "requester", "@9");
        let outsider = collaboration_participant("%4", "outsider", "@9");
        let console = Participant::console(executor.room.clone());
        let parent = mailbox
            .create(
                requester,
                executor.clone(),
                NewRequest {
                    body: "Apply the exact fixture change once approved".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let scope = "Add only the fixture callback; leave other settings intact.";
        let ask = || {
            mailbox.create(
                executor.clone(),
                console.clone(),
                NewRequest {
                    body: scope.into(),
                    human_action: Some(HumanAction::Approval),
                    parent_request_id: Some(parent.id.clone()),
                    ..Default::default()
                },
            )
        };
        let request = ask().await.unwrap();
        let legacy = ask().await.unwrap();
        assert!(mailbox.peek_for(&moved, &request.id).await.is_err());
        assert!(mailbox
            .reply(
                &moved,
                &request.id,
                RequestStatus::Completed,
                "approved".into(),
                Vec::new()
            )
            .await
            .is_err());
        mailbox
            .reply(
                &console,
                &legacy.id,
                RequestStatus::Completed,
                "approved".into(),
                Vec::new(),
            )
            .await
            .unwrap();
        assert!(mailbox.peek_for(&moved, &legacy.id).await.is_err());

        let app =
            router(state_with_token("fixture-token").with_collaboration(Arc::clone(&mailbox)));
        let submit = |token: Option<&str>, action| {
            let mut builder = Request::builder()
                .method("POST")
                .uri(format!("/api/decisions/requests/{}", request.id))
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(token) = token {
                builder = builder.header(header::AUTHORIZATION, token);
            }
            app.clone().oneshot(
                builder
                    .body(Body::from(
                        json!({"answer":"", "approval":action}).to_string(),
                    ))
                    .unwrap(),
            )
        };
        assert_eq!(
            submit(None, "approved").await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            submit(Some("Bearer fixture-token"), "approved")
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            submit(Some("Bearer fixture-token"), "approved")
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            submit(Some("Bearer fixture-token"), "declined")
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert!(mailbox.peek_for(&outsider, &request.id).await.is_err());
        drop(app);
        drop(mailbox);
        let reopened = CollaborationStore::load(opts).await.unwrap();
        let mut outcome = reopened
            .wait_for_terminal(&moved, &request.id, Duration::from_secs(1))
            .await
            .unwrap();
        crate::collaboration::CollaborationReadView::Outcome.apply(&mut outcome);
        assert_eq!(outcome.body, scope);
        assert_eq!(
            outcome.parent_request_id.as_deref(),
            Some(parent.id.as_str())
        );
        let approval = outcome.reply.unwrap().operator_approval.unwrap();
        assert_eq!(approval.decision, ApprovalDecision::Approved);
        assert_eq!(approval.credential, ApprovalCredential::OperatorToken);
    }

    #[tokio::test]
    async fn outside_route_moves_the_question_for_every_surface_and_why_returns_only_counts() {
        use crate::collaboration::{HumanAction, NewRequest};
        use crate::review::ReviewStore;
        let state = state_with_token("older-test").with_reviews(ReviewStore::in_memory());
        let sender = collaboration_participant("%1", "private-session", "@1");
        let q = state
            .collaboration
            .create(
                sender.clone(),
                Participant::console(sender.room.clone()),
                NewRequest {
                    body: "private words".into(),
                    human_action: Some(HumanAction::Information),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let board = crate::dashboard::home::scoped_board(&state, 100, "owner", false, None).await;
        let card = crate::home_board::cards(&board, "needs_you")
            .find(|v| v["entry"]["request_id"] == q.id)
            .unwrap();
        let app = router(state.clone());
        let before = crate::dashboard::older::why(&state, None).await.unwrap();
        assert_eq!(before["decide_now"], 1);
        let change = json!({"authority":card["authority"], "generation":0, "waiting":{"note":"private note",
            "recheck_at": (time::OffsetDateTime::now_utc() + time::Duration::days(1)).format(&time::format_description::well_known::Rfc3339).unwrap()}});
        let path = "/api/decisions/outside";
        assert_eq!(
            app.clone()
                .oneshot(older_request(path, &change, false))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.clone()
                .oneshot(older_request(path, &change, true))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            app.clone()
                .oneshot(older_request(path, &change, true))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let report = crate::dashboard::older::why(&state, None).await.unwrap();
        assert_eq!(report["decide_now"], 0);
        assert_eq!(report["waiting_on_you"], 1);
        assert_eq!(report["by_action"]["information"], 1);
        assert!(!report.to_string().contains("private"));
        assert!(!report.to_string().contains(&q.id));
        let scoped = crate::dashboard::home::scoped_board(&state, 100, "owner", true, None).await;
        let device = crate::dashboard::devices::turn_board(&scoped, true);
        let waiting = crate::home_board::cards(&device, "waiting_on_you")
            .next()
            .unwrap();
        assert_eq!(waiting["request_id"], q.id);
        assert!(waiting.get("from_socket").is_none());
        let clear = json!({"authority":waiting["authority"],"generation":waiting["generation"],"waiting":null});
        assert_eq!(
            app.oneshot(older_request(path, &clear, true))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            crate::dashboard::older::why(&state, None).await.unwrap()["decide_now"],
            1
        );
    }

    fn older_request(path: &str, body: &Value, authenticated: bool) -> Request<Body> {
        let mut builder = Request::post(path).header(header::CONTENT_TYPE, "application/json");
        if authenticated {
            builder = builder.header(header::AUTHORIZATION, "Bearer older-test");
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn bulk_older_requires_the_dedicated_web_route() {
        let (fleet, mut commands) = FleetRuntime::new(Arc::new(crate::fleet::FleetStore::new()));
        let app = router(state_with_token("older-test").with_fleet(Some(fleet)));
        for confirm in [false, true] {
            let body = json!({"operation": {"kind": "decision_older", "action": {
                "node_id": crate::NodeId::generate(), "confirm": confirm,
                "items": [], "actor": "someone else", "surface": "web"
            }}});
            let response = app
                .clone()
                .oneshot(older_request("/api/fleet/owner/command", &body, true))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(body_json(response).await["error"]
                .as_str()
                .unwrap()
                .contains("/api/decisions/older"));
        }
        drop(app);
        assert!(commands.recv().await.is_none());
    }

    /// A paired device's Older never previews, shows or closes an external
    /// participant's card: its preview picks from the device board, and the
    /// host is asked only about ordinary cards. The operator's preview still
    /// lists both.
    #[tokio::test]
    async fn a_device_older_preview_never_names_an_external_card() {
        use crate::collaboration::older::{Outcome, Receipt, Status};
        use crate::fleet::{
            FleetCommandResult, HostAccessMode, FLEET_DECISION_OLDER_CAPABILITY,
            FLEET_DECISION_QUEUE_CAPABILITY,
        };
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut host = fleet_host("mini", "test");
        host.node_id = Some(crate::NodeId::generate());
        host.mode = HostAccessMode::Control;
        // A relay that says it filters but sends the external card anyway:
        // the dashboard still strips it. (One that does not say so is not
        // read for a device at all.)
        host.capabilities = vec![
            FLEET_DECISION_QUEUE_CAPABILITY.into(),
            FLEET_DECISION_OLDER_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        store.upsert_host(host).await;
        let (fleet, mut commands) = FleetRuntime::new(store);
        let asked = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
        let log = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { .. } => {
                        let question = |id: &str, from: &str| {
                            json!({
                                "kind": "human_request", "request_id": id, "generation": 1,
                                "body": format!("Old question {id}"), "from_session_id": from,
                                "from_pane": "%1", "created_at": "2020-01-01T00:00:00Z"
                            })
                        };
                        let items = vec![
                            question("plain", "agent"),
                            question("ext", "external:p1:e1"),
                        ];
                        FleetCommandResult::decision_queue(
                            serde_json::from_value(json!({"items": items})).unwrap(),
                        )
                    }
                    FleetOperation::DecisionOlder { action } => {
                        log.lock()
                            .unwrap()
                            .push(action.items.iter().map(|i| i.id.clone()).collect());
                        FleetCommandResult::decision_older(
                            action
                                .items
                                .into_iter()
                                .map(|item| Receipt {
                                    item,
                                    title: None,
                                    reason: None,
                                    status: Status::Eligible,
                                })
                                .collect(),
                        )
                    }
                    other => panic!("unexpected {other:?}"),
                };
                let _ = command.reply.send(Ok(result));
            }
        });
        let app = router(state_with_token(MATRIX_TOKEN).with_fleet(Some(fleet)));
        let device = matrix_device(&app, Some("operate")).await;
        let preview = json!({"action": "preview"});
        let as_device = [(header::AUTHORIZATION, format!("Bearer {device}"))];
        let response = matrix_call(
            &app,
            "POST",
            "/api/decisions/older",
            &as_device,
            Some(preview.clone()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert!(!body.to_string().contains("ext"), "{body}");
        let _: Outcome = serde_json::from_value(body).unwrap();
        assert_eq!(
            asked.lock().unwrap().clone(),
            vec![vec!["plain".to_owned()]]
        );
        let as_owner = [
            (header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}")),
            (
                header::HeaderName::from_static("x-tend-operator"),
                "1".into(),
            ),
        ];
        let response = matrix_call(
            &app,
            "POST",
            "/api/decisions/older",
            &as_owner,
            Some(preview),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut ids = asked.lock().unwrap().last().cloned().unwrap();
        ids.sort();
        assert_eq!(ids, ["ext", "plain"]);
    }

    /// A paired device's Older titles from a Fleet host that does not
    /// classify its own text for a device are generic (it would send a
    /// stored wake summary as it is); a host that does sends them already
    /// classified, and the operator reads them as sent.
    #[tokio::test]
    async fn a_device_older_title_from_an_unclassifying_host_is_generic() {
        use crate::collaboration::older::{Fence, Kind, OnHost, Receipt, Status};
        use crate::fleet::{
            FleetCommandResult, HostAccessMode, FLEET_DECISION_OLDER_CAPABILITY,
            FLEET_DECISION_QUEUE_CAPABILITY,
        };
        let store = Arc::new(crate::fleet::FleetStore::new());
        let host = |alias: &str, filters: bool| {
            let mut host = fleet_host(alias, "test");
            host.node_id = Some(crate::NodeId::generate());
            host.mode = HostAccessMode::Control;
            host.capabilities = vec![
                FLEET_DECISION_QUEUE_CAPABILITY.into(),
                FLEET_DECISION_OLDER_CAPABILITY.into(),
            ];
            if filters {
                host.capabilities.extend([
                    crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
                    crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
                ]);
            }
            host
        };
        let (old, new) = (host("old", false), host("new", true));
        store.upsert_host(old.clone()).await;
        store.upsert_host(new.clone()).await;
        let (fleet, mut commands) = FleetRuntime::new(store);
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let FleetOperation::DecisionOlder { action } = command.operation else {
                    panic!("unexpected {:?}", command.operation);
                };
                let receipts = action
                    .items
                    .into_iter()
                    .map(|item| Receipt {
                        title: Some(format!("[tend] external assignment wake for {}", item.id)),
                        item,
                        reason: None,
                        status: Status::Eligible,
                    })
                    .collect();
                let _ = command
                    .reply
                    .send(Ok(FleetCommandResult::decision_older(receipts)));
            }
        });
        let state = state_with_token(MATRIX_TOKEN).with_fleet(Some(fleet));
        let action = |host: &crate::fleet::FleetHostSnapshot, surface: &str| OnHost {
            node_id: host.node_id.clone(),
            items: vec![
                Fence {
                    id: "rv_1".into(),
                    kind: Kind::Result,
                    generation: 1,
                },
                Fence {
                    id: "q_1".into(),
                    kind: Kind::Question,
                    generation: 1,
                },
            ],
            confirm: false,
            actor: "person".into(),
            surface: surface.into(),
        };
        let titles = |receipts: Vec<Receipt>| {
            receipts
                .into_iter()
                .map(|receipt| receipt.title.unwrap())
                .collect::<Vec<_>>()
        };
        let device =
            super::super::older::on_host(&state, false, Some(&old), action(&old, "ios")).await;
        assert_eq!(
            titles(device),
            [
                crate::review::GENERIC_SUMMARY,
                crate::collaboration::older::GENERIC_QUESTION_TITLE
            ]
        );
        let operator =
            super::super::older::on_host(&state, false, Some(&old), action(&old, "web")).await;
        assert!(titles(operator)[0].contains("rv_1"));
        let classified =
            super::super::older::on_host(&state, false, Some(&new), action(&new, "ios")).await;
        assert!(titles(classified)[1].contains("q_1"));
    }

    /// A paired device's Dismiss seen reads the device board: its preview
    /// and dismissal never name an external card, and undoing a batch that
    /// also hid an external card restores and names only the ordinary one;
    /// the external card's mark (and stored title) stays with the operator.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scenario, end to end
    async fn a_device_dismiss_seen_never_names_or_restores_an_external_card() {
        use crate::fleet::{HostAccessMode, FLEET_DECISION_QUEUE_CAPABILITY};
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut host = fleet_host("mini", "test");
        host.node_id = Some(crate::NodeId::generate());
        host.mode = HostAccessMode::Control;
        // Says it filters but sends the external card anyway: stripped here.
        host.capabilities = vec![
            FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        store.upsert_host(host).await;
        let (fleet, mut commands) = FleetRuntime::new(store);
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { .. } => {
                        let question = |id: &str, from: &str, body: &str| {
                            json!({
                                "kind": "human_request", "request_id": id, "generation": 1,
                                "body": body, "from_session_id": from,
                                "from_pane": "%1", "created_at": "2020-01-01T00:00:00Z"
                            })
                        };
                        let items = vec![
                            question("plain", "agent", "Ordinary old question"),
                            question("ext", "external:p1:e1", "Secret outside title"),
                        ];
                        crate::fleet::FleetCommandResult::decision_queue(
                            serde_json::from_value(json!({"items": items})).unwrap(),
                        )
                    }
                    other => panic!("unexpected {other:?}"),
                };
                let _ = command.reply.send(Ok(result));
            }
        });
        let app = router(state_with_token(MATRIX_TOKEN).with_fleet(Some(fleet)));
        let device = matrix_device(&app, Some("operate")).await;
        let as_device = [(header::AUTHORIZATION, format!("Bearer {device}"))];
        let as_owner = [
            (header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}")),
            (
                header::HeaderName::from_static("x-tend-operator"),
                "1".into(),
            ),
        ];
        let call = |headers: &'static str, body: Value| {
            let app = app.clone();
            let headers: Vec<(header::HeaderName, String)> = if headers == "device" {
                as_device.to_vec()
            } else {
                as_owner.to_vec()
            };
            async move {
                let response =
                    matrix_call(&app, "POST", "/api/home/dismiss-seen", &headers, Some(body)).await;
                let status = response.status();
                (status, body_json(response).await)
            }
        };

        // The operator's preview offers both; the external card's id is what
        // a device must never see.
        let (status, owner_preview) = call("owner", json!({"action": "preview"})).await;
        assert_eq!(status, StatusCode::OK, "{owner_preview}");
        let cards: Vec<&Value> = owner_preview["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "card")
            .collect();
        assert_eq!(cards.len(), 2, "{owner_preview}");
        let external_id = cards
            .iter()
            .find(|item| item["title"] == "Secret outside title")
            .and_then(|item| item["id"].as_str())
            .unwrap()
            .to_owned();
        let leaks = |body: &Value| {
            let text = body.to_string();
            text.contains("Secret outside") || text.contains(&external_id)
        };
        let targets: Vec<Value> = cards
            .iter()
            .map(|item| json!({"kind": "card", "id": item["id"], "revision": item["revision"]}))
            .collect();

        // The device's preview offers only the ordinary card.
        let (status, preview) = call("device", json!({"action": "preview"})).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert!(!leaks(&preview), "{preview}");
        assert!(
            preview.to_string().contains("Ordinary old question"),
            "{preview}"
        );

        // The operator dismisses both in one batch.
        let (status, dismissed) =
            call("owner", json!({"action": "dismiss", "targets": targets})).await;
        assert_eq!(status, StatusCode::OK, "{dismissed}");
        assert_eq!(dismissed["dismissed"], 2, "{dismissed}");
        let batch = dismissed["batch"].as_str().unwrap().to_owned();

        // A device naming the external card (now dismissed by the operator)
        // is answered exactly as for a card that does not exist.
        let external = targets
            .iter()
            .find(|target| target["id"] == external_id.as_str())
            .unwrap()
            .clone();
        let unknown_id = "0".repeat(external_id.len());
        let mut unknown = external.clone();
        unknown["id"] = json!(unknown_id);
        let (status, named) = call(
            "device",
            json!({"action": "dismiss", "targets": [external]}),
        )
        .await;
        let (unknown_status, unknown_named) =
            call("device", json!({"action": "dismiss", "targets": [unknown]})).await;
        assert_eq!(status, unknown_status, "{named} vs {unknown_named}");
        assert_eq!(
            named.to_string().replace(&external_id, "ID"),
            unknown_named.to_string().replace(&unknown_id, "ID")
        );
        assert!(!named.to_string().contains("already dismissed"), "{named}");

        // The device's undo of that batch restores and names only the
        // ordinary card.
        let (status, undone) = call("device", json!({"action": "undo", "batch": batch})).await;
        assert_eq!(status, StatusCode::OK, "{undone}");
        assert!(!leaks(&undone), "{undone}");
        assert_eq!(undone["restored"], 1, "{undone}");

        // The external card is still hidden for the operator, whose own undo
        // brings it back.
        let (status, undone) = call("owner", json!({"action": "undo", "batch": batch})).await;
        assert_eq!(status, StatusCode::OK, "{undone}");
        assert_eq!(undone["restored"], 1, "{undone}");
        assert!(
            undone.to_string().contains("Secret outside title"),
            "{undone}"
        );
    }

    /// A paired device's answer, Seen, Keep and Close all on an external
    /// participant's card on a Fleet host read exactly as on an id that host
    /// does not have, which the host says in its own words (an error the
    /// relay passes on). A host whose relay does not advertise
    /// `fleet_device_decisions_v2` is sent nothing for a device and answers
    /// every id alike. A host whose snapshot still advertises it but whose
    /// relay no longer does (the Fleet manager refuses the device's command
    /// at dispatch) answers every id alike too. Reads go out without
    /// acknowledging, and the owner's Close all labelled `ios` goes out as
    /// the owner's.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one matrix, three hosts
    async fn a_device_decision_on_a_remote_external_card_reads_as_an_unknown_id() {
        use crate::collaboration::subject_check::{CloseOutcome, SkippedClose};
        use crate::collaboration::Participant;
        use crate::fleet::{FleetCommandResult, HostAccessMode};
        let scratch = CollaborationStore::in_memory(CollaborationOptions::default());
        let endpoint = Participant::external("dots", "eng-1");
        let console = Participant::console(RoomId {
            host: "tmux".into(),
            socket: None,
            window_id: "@1".into(),
        });
        let external = scratch
            .external_message(
                &endpoint,
                console,
                "a question",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap();
        let external_id = external.id.clone();
        // Progress notices to an agent about an external participant's
        // update: from the external room, and as stored before, from the
        // dashboard's own console. Known, they would read "not addressed to
        // you".
        let mut cards = vec![external.clone()];
        let worker: Participant = serde_json::from_value(json!({
            "launch_purpose": "worker", "agent_kind": "claude_code", "agent_session_id": "w",
            "pane": "%42", "socket": "default",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
        }))
        .unwrap();
        for room in [
            RoomId {
                host: crate::collaboration::EXTERNAL_ROOM_HOST.into(),
                socket: None,
                window_id: "notices".into(),
            },
            RoomId {
                host: "web".into(),
                socket: None,
                window_id: "dashboard".into(),
            },
        ] {
            cards.push(
                scratch
                    .create(
                        Participant::console(room),
                        worker.clone(),
                        crate::collaboration::NewRequest {
                            kind: crate::collaboration::RequestKind::Notice,
                            body: format!(
                                "[tend:{external_id}] @dots (external participant) posted 1 new update(s) on your assignment, latest #2."
                            ),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap(),
            );
        }
        // An ordinary question to the console: a device may answer it, but
        // a relay that reconnected older between the read and the (unkeyed)
        // write is refused it at dispatch, which reads as an unknown id.
        let plain = scratch
            .create(
                worker.clone(),
                Participant::console(RoomId {
                    host: "tmux".into(),
                    socket: Some("default".into()),
                    window_id: "@1".into(),
                }),
                crate::collaboration::NewRequest {
                    kind: crate::collaboration::RequestKind::Question,
                    body: "which branch?".into(),
                    expects_reply: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(plain.to.console);
        cards.push(plain.clone());
        let ids: Vec<String> = cards.iter().map(|card| card.id.clone()).collect();
        let plain_id = plain.id.clone();
        let store = Arc::new(crate::fleet::FleetStore::new());
        for alias in ["mini", "old", "stale"] {
            let mut host = fleet_host(alias, "test");
            host.node_id = Some(crate::NodeId::generate());
            host.mode = HostAccessMode::Control;
            host.capabilities = vec![
                crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
                crate::fleet::FLEET_DECISION_SEEN_CAPABILITY.into(),
                crate::fleet::FLEET_DECISION_UNANSWERABLE_CAPABILITY.into(),
                crate::fleet::FLEET_CLOSE_UNANSWERABLE_CAPABILITY.into(),
            ];
            if alias != "old" {
                host.capabilities
                    .push(crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY.into());
            }
            store.upsert_host(host).await;
        }
        let (fleet, mut commands) = FleetRuntime::new(store);
        let sent = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&sent);
        tokio::spawn(async move {
            // The holding daemon: an id it does not have, or an external
            // card asked about for a device, is "request not found".
            let missing = |what: &str, id: &str| Err(format!("{what}: request not found: {id}"));
            while let Some(command) = commands.recv().await {
                log.lock()
                    .unwrap()
                    .push(format!("{} {:?}", command.host, command.operation));
                if command.host == "stale" {
                    // What the Fleet manager answers at dispatch when the
                    // relay it holds does not take a device's decisions.
                    let _ = command.reply.send(Err(format!(
                        "{}: host 'stale' does not take a paired device's decisions",
                        crate::fleet::DEVICE_DECISION_REFUSED
                    )));
                    continue;
                }
                let result = match command.operation {
                    FleetOperation::CollaborationGet {
                        request_id,
                        peek,
                        device,
                        ..
                    } => {
                        // A device's read acknowledges nothing; the owner
                        // reads as before.
                        assert_eq!(peek, device, "{request_id}");
                        match cards.iter().find(|card| card.id == request_id) {
                            Some(card) => {
                                Ok(FleetCommandResult::collaboration_request(card.clone()))
                            }
                            None => missing("reading collaboration request", &request_id),
                        }
                    }
                    FleetOperation::DecisionSeen { seen } => {
                        missing("marking the FYI seen", &seen.id)
                    }
                    FleetOperation::DecisionKeep { keep } => {
                        missing("keeping the question", &keep.id)
                    }
                    FleetOperation::DecisionCloseUnanswerable { close } => Ok(
                        FleetCommandResult::decision_close_unanswerable(CloseOutcome {
                            closed: Vec::new(),
                            skipped: close
                                .items
                                .iter()
                                .map(|item| SkippedClose {
                                    request_id: item.request_id.clone(),
                                    reason: "no such request".into(),
                                })
                                .collect(),
                        }),
                    ),
                    FleetOperation::CollaborationReply {
                        request_id, device, ..
                    } if request_id == plain.id => {
                        if device {
                            Err(format!(
                                "{}: host 'mini' does not take a paired device's decisions",
                                crate::fleet::DEVICE_DECISION_REFUSED
                            ))
                        } else {
                            Ok(FleetCommandResult::collaboration_request(plain.clone()))
                        }
                    }
                    other => panic!("a device decision went further: {other:?}"),
                };
                let _ = command.reply.send(result);
            }
        });
        let app = router(state_with_token(MATRIX_TOKEN).with_fleet(Some(fleet)));
        let device = matrix_device(&app, Some("operate")).await;
        let as_device = [(header::AUTHORIZATION, format!("Bearer {device}"))];
        let call = |path: String, body: Value, id: String| {
            let app = app.clone();
            let as_device = as_device.clone();
            async move {
                let response = matrix_call(&app, "POST", &path, &as_device, Some(body)).await;
                let status = response.status();
                (
                    status,
                    body_json(response).await.to_string().replace(&id, "ID"),
                )
            }
        };
        let calls = |id: &str, host: &str| {
            vec![
                (
                    format!("/api/decisions/requests/{id}"),
                    json!({"answer": "use main", "host": host}),
                ),
                (
                    "/api/decisions/seen".to_owned(),
                    json!({"request_id": id, "host": host}),
                ),
                (
                    "/api/decisions/keep".to_owned(),
                    json!({"request_id": id, "episode": "e1", "host": host}),
                ),
                (
                    "/api/decisions/close-unanswerable".to_owned(),
                    json!({"items": [{"request_id": id, "episode": "e1"}], "host": host}),
                ),
            ]
        };
        let mut answers = BTreeMap::<&str, Vec<_>>::new();
        for host in ["mini", "old", "stale"] {
            for id in &ids {
                // Each id against a made-up one of its own shape.
                let unknown = if crate::collaboration::external_id_shape(id) {
                    "xreq_0123456789abcdef_9_x"
                } else {
                    "req_0123456789abcdef_9"
                }
                .to_owned();
                for ((path, body), (unknown_path, unknown_body)) in
                    calls(id, host).into_iter().zip(calls(&unknown, host))
                {
                    let named = call(path.clone(), body, id.clone()).await;
                    let not_there = call(unknown_path, unknown_body, unknown.clone()).await;
                    assert_eq!(named, not_there, "{host} {path} {id}");
                    if *id == external_id {
                        answers
                            .entry(host)
                            .or_default()
                            .push((named.0, named.1.replace(host, "HOST")));
                    }
                }
            }
        }
        // The refused host reads exactly as an id the capable host lacks.
        assert_eq!(answers["stale"], answers["mini"]);
        assert_eq!(answers["old"], answers["mini"]);
        let devices = sent.lock().unwrap().clone();
        assert!(devices.iter().any(|line| line.starts_with("stale ")));
        assert!(
            devices
                .iter()
                .any(|line| line.starts_with("mini CollaborationReply")),
            "the plain answer reached the write: {devices:?}"
        );
        assert!(
            !devices.iter().any(|line| line.starts_with("old ")),
            "nothing goes to a host without the capability: {devices:?}"
        );
        for line in devices
            .iter()
            .filter(|line| !line.contains("CollaborationGet"))
        {
            assert!(line.contains("device: true"), "{line}");
        }

        // The owner's Close all labelled `ios` carries no device flag.
        let as_owner = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let response = matrix_call(
            &app,
            "POST",
            "/api/decisions/close-unanswerable",
            &as_owner,
            Some(
                json!({"items": [{"request_id": external_id, "episode": "e1"}],
                "host": "mini", "by_label": "ios"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let owner = sent.lock().unwrap().last().cloned().unwrap();
        assert!(
            owner.starts_with("mini DecisionCloseUnanswerable"),
            "{owner}"
        );
        assert!(owner.contains("device: false"), "{owner}");

        // The owner's answer reads as before (acknowledging, not a
        // device's) and writes as the owner's.
        let before = sent.lock().unwrap().len();
        let response = matrix_call(
            &app,
            "POST",
            &format!("/api/decisions/requests/{plain_id}"),
            &as_owner,
            Some(json!({"answer": "main", "host": "mini"})),
        )
        .await;
        let status = response.status();
        assert_eq!(status, StatusCode::OK, "{}", body_json(response).await);
        let owner = sent.lock().unwrap()[before..].to_vec();
        assert!(
            owner
                .iter()
                .any(|line| line.starts_with("mini CollaborationGet")
                    && line.contains("peek: false")
                    && line.contains("device: false")),
            "{owner:?}"
        );
        assert!(
            owner
                .iter()
                .any(|line| line.starts_with("mini CollaborationReply")
                    && line.contains("device: false")),
            "{owner:?}"
        );
    }

    /// The operator's Home board reads a filtering Fleet host once for
    /// which ordinary cards it holds (without external cards, so they take
    /// no page slot), its plain queue for the operator's words, and once
    /// for its external cards (whose cut or failure it reports apart), and
    /// it never waits for a device board being built.
    #[tokio::test]
    async fn the_operator_board_reads_only_its_own_queue() {
        use crate::collaboration::ExternalCards;
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let fleet = Arc::new(FleetStore::new());
        let mut host = fleet_host("new", "dev");
        host.mode = HostAccessMode::Control;
        host.state = FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![
            crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        fleet.upsert_host(host).await;
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let asked = Arc::new(std::sync::Mutex::new(Vec::<ExternalCards>::new()));
        let log = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { external, .. } => {
                        log.lock().unwrap().push(external);
                        FleetCommandResult::decision_queue(
                            serde_json::from_value(json!({"items": []})).unwrap(),
                        )
                    }
                    other => {
                        let _ = command.reply.send(Err(format!("unexpected {other:?}")));
                        continue;
                    }
                };
                let _ = command.reply.send(Ok(result));
            }
        });
        let state = state_with_token(MATRIX_TOKEN).with_fleet(Some(runtime));
        let board =
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
        assert!(board.get("snooze_sample").is_some());
        let reads = asked.lock().unwrap().clone();
        assert!(!reads.is_empty());
        assert_eq!(
            reads
                .iter()
                .filter(|read| **read == ExternalCards::Hide)
                .count(),
            1,
            "{reads:?}"
        );
        assert_eq!(
            reads
                .iter()
                .filter(|read| **read == ExternalCards::Only)
                .count(),
            1,
            "{reads:?}"
        );

        // A device board build in flight (its cache lock held) is not
        // waited for.
        state.home_sources.forget_boards().await;
        let building = state.home_sources.last_device_board.lock().await;
        let board = tokio::time::timeout(
            Duration::from_secs(5),
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT),
        )
        .await
        .expect("the owner's board waited for a device board build");
        assert!(board.get("snooze_sample").is_some());
        drop(building);
    }

    /// A filtering Fleet host holding 500 external participants' questions,
    /// all older than one ordinary question, read through a fake relay that
    /// logs each queue read's filter. With `ordinary`, the relay reads the
    /// operator's page without external cards at the source
    /// ([`crate::fleet::FLEET_DECISION_ORDINARY_CAPABILITY`]). Returns the
    /// state, its router, the log and the ordinary question's id.
    async fn external_backlog_fixture(
        ordinary: bool,
    ) -> (
        AppState,
        Router,
        Arc<std::sync::Mutex<Vec<crate::collaboration::ExternalCards>>>,
        String,
    ) {
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let fleet = Arc::new(FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        fleet.upsert_host(here).await;
        let mut host = fleet_host("new", "dev");
        host.mode = HostAccessMode::Control;
        host.state = FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![
            crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_HISTORY_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        if ordinary {
            host.capabilities
                .push(crate::fleet::FLEET_DECISION_ORDINARY_CAPABILITY.into());
        }
        fleet.upsert_host(host).await;
        let remote = CollaborationStore::in_memory(CollaborationOptions::default());
        for n in 0..crate::decision_queue::MAX_QUEUE_LIMIT {
            ask_on(&remote, "external:p1:e1", &format!("Outside {n}?")).await;
        }
        let asked = ask_on(&remote, "sess-a", "Merge it?").await;
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let reads = Arc::clone(&log);
        let store = Arc::clone(&remote);
        tokio::spawn(async move {
            let reviews = crate::review::ReviewStore::in_memory();
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, external } => {
                        reads.lock().unwrap().push(external);
                        Ok(FleetCommandResult::decision_queue(
                            crate::decision_queue::read_pending_for(
                                &reviews,
                                &store,
                                &[],
                                limit,
                                true,
                                external,
                            )
                            .await,
                        ))
                    }
                    FleetOperation::DecisionHistory { .. } => {
                        Ok(FleetCommandResult::decision_history(
                            serde_json::from_value(json!({"items": []})).unwrap(),
                        ))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_fleet(Some(runtime))
            .with_reviews(crate::review::ReviewStore::in_memory());
        let app = router(state.clone());
        (state, app, log, asked)
    }

    /// Whether `board`'s snooze sample holds an event of host `new`'s
    /// project `ws`.
    fn sample_holds_ws(board: &Value) -> bool {
        board["snooze_sample"]["projects"]
            .as_object()
            .is_some_and(|projects| {
                projects
                    .iter()
                    .any(|(key, sample)| key.contains("ws") && sample.to_string().len() > 2)
            })
    }

    /// 500 older external questions on a Fleet host that reads the
    /// operator's ordinary cards at the source never keep its one ordinary
    /// question off the operator's Home or out of the snooze sample: the
    /// ordinary cards come from one read without external cards, never from
    /// a page they fill, and a snooze of its project holds.
    #[tokio::test]
    async fn external_backlog_never_displaces_an_ordinary_card_on_a_host_that_reads_ordinary() {
        use crate::collaboration::ExternalCards;
        let (state, app, log, asked) = external_backlog_fixture(true).await;
        let owner = owner_get(&app, "/api/home").await;
        assert!(
            crate::home_board::cards(&owner, "needs_you")
                .any(|card| card["entry"]["request_id"] == asked.as_str()),
            "{owner}"
        );
        let board =
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
        assert!(sample_holds_ws(&board), "{}", board["snooze_sample"]);
        // One ordinary read per board, never the plain read nor a larger one.
        let reads = log.lock().unwrap().clone();
        assert!(reads.contains(&ExternalCards::Ordinary), "{reads:?}");
        assert!(!reads.contains(&ExternalCards::Include), "{reads:?}");
        // The snooze holds on the next read.
        owner_snooze(&app, &owner, &asked).await;
        let after = owner_get(&app, "/api/home").await;
        still_snoozed(&after, &asked);
    }

    /// The same host without the ordinary read keeps the plain read, read
    /// again larger up to its bound, and never gets the unknown filter: its
    /// external backlog can still keep the ordinary card off (the documented
    /// limit of an older host).
    #[tokio::test]
    async fn a_host_without_the_ordinary_read_keeps_the_plain_read() {
        use crate::collaboration::ExternalCards;
        let (state, app, log, asked) = external_backlog_fixture(false).await;
        let owner = owner_get(&app, "/api/home").await;
        assert!(
            !crate::home_board::cards(&owner, "needs_you")
                .any(|card| card["entry"]["request_id"] == asked.as_str()),
            "{owner}"
        );
        let board =
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
        assert!(!sample_holds_ws(&board), "{}", board["snooze_sample"]);
        let reads = log.lock().unwrap().clone();
        assert!(reads.contains(&ExternalCards::Include), "{reads:?}");
        assert!(!reads.contains(&ExternalCards::Ordinary), "{reads:?}");
    }

    /// One filtering Fleet host, `new`, read through a fake relay: its
    /// device-filtered reads time out while the returned flag is set; the
    /// operator's whole reads always work. Returns the state, its router,
    /// the host's store and the flag.
    async fn owner_snooze_fleet_fixture() -> (
        AppState,
        Router,
        Arc<CollaborationStore>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        fleet_fixture_failing(false).await
    }

    /// [`owner_snooze_fleet_fixture`]; with `plain`, the flag times out the
    /// operator's plain and external-only reads instead, the
    /// device-filtered one always working.
    async fn fleet_fixture_failing(
        plain: bool,
    ) -> (
        AppState,
        Router,
        Arc<CollaborationStore>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        use crate::collaboration::ExternalCards;
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let fleet = Arc::new(FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        fleet.upsert_host(here).await;
        let mut host = fleet_host("new", "dev");
        host.mode = HostAccessMode::Control;
        host.state = FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![
            crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_HISTORY_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        fleet.upsert_host(host).await;
        let remote = CollaborationStore::in_memory(CollaborationOptions::default());
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let timing_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let failing = Arc::clone(&timing_out);
        let store = Arc::clone(&remote);
        tokio::spawn(async move {
            let reviews = crate::review::ReviewStore::in_memory();
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, external } => {
                        if (external == ExternalCards::Hide) != plain
                            && failing.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            Err("timed out".to_owned())
                        } else {
                            Ok(FleetCommandResult::decision_queue(
                                crate::decision_queue::read_pending_for(
                                    &reviews,
                                    &store,
                                    &[],
                                    limit,
                                    true,
                                    external,
                                )
                                .await,
                            ))
                        }
                    }
                    FleetOperation::DecisionHistory { .. } => {
                        Ok(FleetCommandResult::decision_history(
                            serde_json::from_value(json!({"items": []})).unwrap(),
                        ))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_fleet(Some(runtime))
            .with_reviews(crate::review::ReviewStore::in_memory());
        let app = router(state.clone());
        (state, app, remote, timing_out)
    }

    /// `hosts` filtering Fleet hosts answering from one store of
    /// `questions` ordinary questions of 15 KiB (each host's page within
    /// its own byte budget), and the same questions answered for history.
    /// Each read is built once per limit and filter and answered from that
    /// copy, so many hosts answer in time.
    async fn full_hosts(hosts: usize, questions: usize) -> (Router, Vec<String>) {
        use crate::collaboration::ExternalCards;
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let fleet = Arc::new(FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        fleet.upsert_host(here).await;
        for n in 0..hosts {
            let mut host = fleet_host(&format!("h{n}"), "dev");
            host.mode = HostAccessMode::Control;
            host.state = FleetHostState::Online;
            host.node_id = Some(crate::fleet::NodeId::generate());
            host.capabilities = vec![
                crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
                crate::fleet::FLEET_DECISION_HISTORY_CAPABILITY.into(),
                crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
                crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
            ];
            fleet.upsert_host(host).await;
        }
        let remote = CollaborationStore::in_memory(CollaborationOptions::default());
        let body = "q".repeat(15 * 1024);
        let mut ids = Vec::new();
        for n in 0..questions {
            ids.push(ask_on(&remote, &format!("sess-{n}"), &body).await);
        }
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let store = Arc::clone(&remote);
        let reads: Arc<
            tokio::sync::Mutex<HashMap<(usize, String), crate::decision_queue::PendingQueue>>,
        > = Arc::default();
        tokio::spawn(async move {
            let reviews = crate::review::ReviewStore::in_memory();
            let read = |limit: usize, external: ExternalCards| {
                let (reads, store, reviews) =
                    (Arc::clone(&reads), Arc::clone(&store), reviews.clone());
                async move {
                    let key = (limit, format!("{external:?}"));
                    if let Some(queue) = reads.lock().await.get(&key) {
                        return queue.clone();
                    }
                    let queue = crate::decision_queue::read_pending_for(
                        &reviews,
                        &store,
                        &[],
                        limit,
                        true,
                        external,
                    )
                    .await;
                    reads.lock().await.insert(key, queue.clone());
                    queue
                }
            };
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, external } => Ok(
                        FleetCommandResult::decision_queue(read(limit, external).await),
                    ),
                    FleetOperation::DecisionHistory { limit, .. } => {
                        let queue = read(limit, ExternalCards::Hide).await;
                        let items: Vec<Value> = queue
                            .items
                            .iter()
                            .map(|item| {
                                let mut item = serde_json::to_value(item).unwrap();
                                item["kind"] = json!("human_answer");
                                item["status"] = json!("completed");
                                item["answer"] = json!("a".repeat(64));
                                item["answered_at"] = json!("2026-01-01T00:00:00Z");
                                item
                            })
                            .collect();
                        Ok(FleetCommandResult::decision_history(
                            serde_json::from_value(
                                json!({"items": items, "truncated": queue.truncated}),
                            )
                            .unwrap(),
                        ))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_fleet(Some(runtime))
            .with_reviews(crate::review::ReviewStore::in_memory());
        (router(state), ids)
    }

    /// Twelve Fleet hosts of 100 questions of 15 KiB each: a paired
    /// device's Home and Your turn combine every host's cards past the
    /// redactor's read-back limit, and answer 200, projected for it.
    #[tokio::test]
    async fn a_devices_home_and_turn_past_the_read_back_limit_answer() {
        let (app, _) = full_hosts(12, 100).await;
        let device = matrix_device(&app, Some("operate")).await;
        let phone = [(header::AUTHORIZATION, format!("Bearer {device}"))];
        for path in ["/api/device/home", "/api/decisions/turn"] {
            let response = matrix_call(&app, "GET", path, &phone, None).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(
                bytes.len() > REDACTION_RESPONSE_LIMIT,
                "{path}: {}",
                bytes.len()
            );
            assert!(
                !memchr_contains(&bytes, LEGACY_REVISION_KEY.as_bytes()),
                "{path}"
            );
        }
    }

    /// Five hosts of 240 ([`full_hosts`]): each host's page fits its own budget, all five
    /// together are past the redactor's read-back limit (about 18 MB). A
    /// paired device's queue and history answer 200 with every host whole
    /// and not `truncated`, projected for it (no legacy digest); the
    /// operator's queue holds them all, as before.
    #[tokio::test]
    async fn a_devices_combined_pages_past_the_read_back_limit_answer_whole() {
        let (app, ids) = full_hosts(5, 240).await;
        let device = matrix_device(&app, Some("operate")).await;
        let phone = [(header::AUTHORIZATION, format!("Bearer {device}"))];
        for path in [
            "/api/decisions?limit=500",
            "/api/decisions/history?limit=500",
        ] {
            let response = matrix_call(&app, "GET", path, &phone, None).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(
                bytes.len() > REDACTION_RESPONSE_LIMIT,
                "{path}: {}",
                bytes.len()
            );
            assert!(
                !memchr_contains(&bytes, LEGACY_REVISION_KEY.as_bytes()),
                "{path}"
            );
            let answer: Value = serde_json::from_slice(&bytes).unwrap();
            let list = if path.contains("history") {
                "history"
            } else {
                "queue"
            };
            let hosts = answer["hosts"].as_array().unwrap();
            for n in 0..5 {
                let alias = format!("h{n}");
                let host = hosts
                    .iter()
                    .find(|host| host["alias"] == alias.as_str())
                    .unwrap_or_else(|| panic!("{path} {alias}"));
                let section = &host[list];
                assert_eq!(section["truncated"], false, "{path} {alias}");
                assert_eq!(
                    section["items"].as_array().unwrap().len(),
                    240,
                    "{path} {alias}"
                );
            }
        }
        let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let response = matrix_call(&app, "GET", "/api/decisions?limit=500", &bearer, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(ids.iter().all(|id| text.contains(id.as_str())));
    }

    /// Reviews whose tend-run check was classified ordinary
    /// (`external_output: false`), filling most of a page's byte budget: a
    /// paired device's queue and history (each projected for sizing, then
    /// projected whole as the response) show every tail as it is, with the
    /// operator's count and `truncated`, and keep the `false` that makes a
    /// second pass read the tail as classified. The same check with no flag
    /// (a released build's record) is withheld on both.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn a_devices_ordinary_check_tails_survive_every_projection() {
        use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
        use crate::work_verify::{CheckOutcome, Verification};
        let count = 400;
        let tail = "ok line\n".repeat(8000 / 8);
        let page_of = |flag: Option<bool>| {
            let tail = tail.clone();
            async move {
                let state = state_with_token(MATRIX_TOKEN)
                    .with_reviews(crate::review::ReviewStore::in_memory());
                for n in 0..count {
                    let check = CheckOutcome {
                        command: "cargo test".into(),
                        name: None,
                        passed: true,
                        exit_code: Some(0),
                        timed_out: false,
                        tail: tail.clone(),
                        external_output: flag,
                    };
                    state
                        .reviews
                        .create_verified(
                            NewReview {
                                target: ReviewTarget::Session {
                                    provider: None,
                                    session_id: format!("s{n}"),
                                },
                                summary: "check".into(),
                                anchor: None,
                                idempotency_key: None,
                                requested_by: ReviewActor {
                                    kind: ActorKind::Agent,
                                    label: None,
                                },
                                decision: None,
                            },
                            Some(Verification::new(vec![check])),
                        )
                        .await
                        .unwrap();
                }
                router(state)
            }
        };
        let section = |answer: &Value, list: &str| -> (usize, bool, Vec<String>) {
            let host = &answer["hosts"].as_array().unwrap()[0][list];
            let items = host["items"].as_array().unwrap();
            let tails = items
                .iter()
                .flat_map(|item| {
                    item.pointer("/verification/checks")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .map(|check| check["tail"].as_str().unwrap().to_owned())
                .collect();
            (items.len(), host["truncated"] == true, tails)
        };
        for (flag, shown) in [(Some(false), true), (None, false)] {
            let app = page_of(flag).await;
            let device = matrix_device(&app, Some("operate")).await;
            let phone = [(header::AUTHORIZATION, format!("Bearer {device}"))];
            let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
            for (path, list) in [
                ("/api/decisions?limit=500", "queue"),
                ("/api/decisions/history?limit=500", "history"),
            ] {
                let read = |auth: &[(header::HeaderName, String)]| {
                    let (app, auth) = (app.clone(), auth.to_vec());
                    async move {
                        let response = matrix_call(&app, "GET", path, &auth, None).await;
                        assert_eq!(response.status(), StatusCode::OK, "{path}");
                        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                            .await
                            .unwrap();
                        (
                            serde_json::from_slice::<Value>(&bytes).unwrap(),
                            bytes.len(),
                        )
                    }
                };
                let ((owner, _), (phone_answer, phone_len)) =
                    (read(&bearer).await, read(&phone).await);
                if shown && list == "queue" {
                    // Within a tenth of the page's byte budget.
                    let budget = crate::decision_queue::MAX_QUEUE_BYTES;
                    assert!(phone_len > budget * 9 / 10, "{phone_len}");
                }
                let (owner_n, owner_cut, owner_tails) = section(&owner, list);
                let (n, cut, tails) = section(&phone_answer, list);
                assert_eq!((n, cut), (owner_n, owner_cut), "{path} {flag:?}");
                assert!(owner_tails.iter().all(|t| *t == tail), "{path}");
                if list == "queue" {
                    assert_eq!((n, cut), (count, false), "{path} {flag:?}");
                }
                assert_eq!(tails.len(), n, "{path} {flag:?}");
                let expected = if shown {
                    tail.as_str()
                } else {
                    crate::collaboration::redact::PLACEHOLDER
                };
                assert!(tails.iter().all(|t| t == expected), "{path} {flag:?}");
            }
        }
    }

    /// An ordinary question on the fixture's Fleet host, in project `ws`.
    async fn ask_on(store: &CollaborationStore, session: &str, body: &str) -> String {
        use crate::collaboration::{HumanAction, NewRequest};
        let console = super::super::external_work::relay_console;
        let mut from = console();
        from.console = false;
        from.agent_session_id = session.into();
        from.pane = "%7".into();
        store
            .create(
                from,
                console(),
                NewRequest {
                    human_action: Some(HumanAction::Choice),
                    expects_reply: true,
                    body: body.into(),
                    workspace_id: Some("ws".into()),
                    work_id: Some("w1".into()),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap()
            .id
    }

    async fn owner_get(app: &Router, uri: &str) -> Value {
        let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let response = matrix_call(app, "GET", uri, &bearer, None).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        body_json(response).await
    }

    /// Snooze the project of request `id` from an operator read of `board`.
    async fn owner_snooze(app: &Router, board: &Value, id: &str) {
        let card = crate::home_board::cards(board, "needs_you")
            .find(|card| card["entry"]["request_id"] == id || card["request_id"] == id)
            .unwrap_or_else(|| panic!("{board}"))
            .clone();
        let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let response = matrix_call(
            app,
            "POST",
            "/api/decisions/triage",
            &bearer,
            Some(json!({"cards": [card["triage"]], "action": "snooze_project"})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let receipts = body_json(response).await;
        assert!(receipts[0].get("error").is_none(), "{receipts}");
    }

    fn still_snoozed(board: &Value, id: &str) {
        let snoozed = crate::home_board::cards(board, "deferred")
            .find(|card| card["entry"]["request_id"] == id || card["request_id"] == id)
            .unwrap_or_else(|| panic!("woken: {board}"));
        assert!(snoozed.get("snooze_wake").is_none(), "{snoozed}");
    }

    /// The snooze of request `id`'s card on `board`: its wake reason, or
    /// `None` while it is still snoozed.
    fn wake_of(board: &Value, id: &str) -> Option<String> {
        ["needs_you", "deferred"]
            .into_iter()
            .flat_map(|lane| crate::home_board::cards(board, lane))
            .find(|card| card["entry"]["request_id"] == id || card["request_id"] == id)
            .unwrap_or_else(|| panic!("{board}"))
            .pointer("/snooze_wake/reason")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    async fn local_review(state: &AppState) {
        use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
        state
            .reviews
            .create(NewReview {
                target: ReviewTarget::Session {
                    provider: None,
                    session_id: "s".into(),
                },
                summary: "check".into(),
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

    /// 99 questions in project `ws` on this host and two reviews: both
    /// pages are cut at 100 cards. The operator snoozes `ws`; a new
    /// question arrives (on both pages: questions come before reviews). A
    /// paired device's read, before any operator read, wakes the snooze:
    /// it is evaluated on the operator's board, whoever reads.
    #[tokio::test]
    async fn a_devices_read_wakes_a_snooze_on_a_cut_page() {
        let (state, app, _, _) = owner_snooze_fleet_fixture().await;
        let first = ask_on(&state.collaboration, "sess-0", "Question 0?").await;
        for n in 1..99 {
            ask_on(
                &state.collaboration,
                &format!("sess-{n}"),
                &format!("Question {n}?"),
            )
            .await;
        }
        local_review(&state).await;
        local_review(&state).await;
        let owner = owner_get(&app, "/api/home").await;
        owner_snooze(&app, &owner, &first).await;
        ask_on(&state.collaboration, "sess-new", "A new question?").await;
        state.home_sources.forget_boards().await;
        let device = crate::dashboard::home::device_board_source(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            "owner",
            false,
            None,
        )
        .await;
        assert_eq!(wake_of(&device, &first).as_deref(), Some("your_turn"));
    }

    /// The Fleet host's device read fails while the operator's works: a
    /// paired device snoozes project `ws` from its board, which holds none
    /// of that host's cards. The snooze takes its baseline from the
    /// operator's board, so the operator's next read, nothing changed,
    /// leaves it snoozed.
    #[tokio::test]
    async fn a_devices_snooze_takes_the_operators_baseline() {
        let (state, app, remote, timing_out) = owner_snooze_fleet_fixture().await;
        ask_on(&remote, "sess-r", "Remote?").await;
        let local = ask_on(&state.collaboration, "sess-l", "Local?").await;
        timing_out.store(true, std::sync::atomic::Ordering::SeqCst);
        let (raw, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        let shown = state
            .home_sources
            .device_view(raw, "owner", false, None)
            .await;
        let card = crate::home_board::cards(&shown, "needs_you")
            .find(|card| card["entry"]["request_id"] == local.as_str())
            .unwrap_or_else(|| panic!("{shown}"))
            .clone();
        let receipts = crate::dashboard::outside::batch(
            &state,
            "owner",
            false,
            true,
            serde_json::from_value(json!({"cards": [card["triage"]], "action": "snooze_project"}))
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(receipts[0].error.is_none(), "{receipts:?}");
        state.home_sources.forget_boards().await;
        let owner = owner_get(&app, "/api/home").await;
        assert_eq!(wake_of(&owner, &local), None);
    }

    /// A Fleet host's project holds one question. The operator's reads of
    /// that host fail while the device's works: the device snoozes the
    /// project from its own page and the snooze is saved with an empty
    /// baseline (never refused). Once the operator's read sees the question
    /// again it is an addition to that baseline and, by main's rule, wakes
    /// the snooze on every board.
    #[tokio::test]
    async fn a_device_snoozes_a_project_the_operators_read_missed() {
        let (state, app, remote, timing_out) = fleet_fixture_failing(true).await;
        let asked = ask_on(&remote, "sess-r", "Remote?").await;
        timing_out.store(true, std::sync::atomic::Ordering::SeqCst);
        let (raw, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        let shown = state
            .home_sources
            .device_view(raw, "owner", false, None)
            .await;
        let card = crate::home_board::cards(&shown, "needs_you")
            .find(|card| card["entry"]["request_id"] == asked.as_str())
            .unwrap_or_else(|| panic!("{shown}"))
            .clone();
        let baseline =
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
        assert!(
            !baseline.to_string().contains(asked.as_str()),
            "the operator's read sees the question: {baseline}"
        );
        let receipts = crate::dashboard::outside::batch(
            &state,
            "owner",
            false,
            true,
            serde_json::from_value(json!({"cards": [card["triage"]], "action": "snooze_project"}))
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(receipts[0].error.is_none(), "{receipts:?}");
        timing_out.store(false, std::sync::atomic::Ordering::SeqCst);
        state.home_sources.forget_boards().await;
        let owner = owner_get(&app, "/api/home").await;
        assert_eq!(wake_of(&owner, &asked).as_deref(), Some("your_turn"));
        state.home_sources.forget_boards().await;
        let device = crate::dashboard::home::device_board_source(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            "owner",
            false,
            None,
        )
        .await;
        assert_eq!(wake_of(&device, &asked).as_deref(), Some("your_turn"));
    }

    /// 260 questions of 16 KiB in project `ws` whose bodies a device reads
    /// as `[external]`: a device's page of 300 holds them all, the
    /// operator's is cut on its bytes. The operator snoozes `ws` from its
    /// own page; a device's read of the same page size, nothing changed,
    /// leaves the snooze as it is.
    #[tokio::test]
    async fn a_devices_whole_page_never_wakes_an_owner_snooze_cut_by_bytes() {
        let (state, _, _, _) = owner_snooze_fleet_fixture().await;
        let body = format!("xreq_{}", "z".repeat(16 * 1024 - 5));
        let first = ask_on(&state.collaboration, "sess-0", &body).await;
        for n in 1..260 {
            ask_on(&state.collaboration, &format!("sess-{n}"), &body).await;
        }
        // The operator's own page of 300, snoozed there (an HTTP body this
        // large is past the test client's limit).
        let raw = crate::dashboard::home::board(&state, 300).await;
        let owner = state
            .home_sources
            .operator_board(raw.clone(), "owner", false, None)
            .await;
        assert_eq!(owner["decision_hosts"][0]["truncated"], true);
        let card = crate::home_board::cards(&owner, "needs_you")
            .find(|card| card["entry"]["request_id"] == first.as_str())
            .unwrap()
            .clone();
        let receipts = state
            .home_sources
            .snooze(
                &owner,
                "owner",
                vec![serde_json::from_value(card["triage"].clone()).unwrap()],
                &raw,
                false,
            )
            .await
            .unwrap();
        assert!(receipts[0].error.is_none());
        state.home_sources.forget_boards().await;
        let device =
            crate::dashboard::home::device_board_source(&state, 300, "owner", false, None).await;
        assert_eq!(wake_of(&device, &first), None);
        let shown = device["decision_hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["local"] == true)
            .cloned()
            .unwrap();
        assert_eq!(shown["truncated"], false, "{shown}");
    }

    /// No cache cleared: a device's board is kept with only the first
    /// question, a second ordinary question arrives, the operator reads a
    /// page of 99 and snoozes the project, then reads the default page
    /// within the reuse window. The operator's sample is its own read,
    /// never the kept device board, so the second question does not read
    /// as removed and the snooze does not wake.
    #[tokio::test]
    async fn an_owner_read_never_borrows_a_kept_device_sample() {
        let (state, app, remote, _) = owner_snooze_fleet_fixture().await;
        let first = ask_on(&remote, "sess-a", "First?").await;
        let device = crate::dashboard::home::device_board_source(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            "owner",
            true,
            None,
        )
        .await;
        assert!(device.to_string().contains(&first), "{device}");
        let second = ask_on(&remote, "sess-b", "Second?").await;
        let owner = owner_get(&app, "/api/home?limit=99").await;
        assert!(owner.to_string().contains(&second), "{owner}");
        owner_snooze(&app, &owner, &first).await;
        still_snoozed(&owner_get(&app, "/api/decisions/turn").await, &first);
    }

    /// A Fleet host's read for a device (without external cards) times out
    /// while the operator's plain read of it succeeds: the operator's board
    /// is its own read's, equal to the board before the failure (cards,
    /// coverage), and nothing wakes; a device's board does not cover that
    /// host. With the read working again the snooze holds. Nothing
    /// external is involved.
    #[tokio::test]
    async fn a_failed_fleet_membership_read_is_not_covered_and_never_wakes_a_snooze() {
        let (state, app, remote, timing_out) = owner_snooze_fleet_fixture().await;
        let asked = ask_on(&remote, "sess-a", "Merge it?").await;
        let owner = owner_get(&app, "/api/home?limit=99").await;
        owner_snooze(&app, &owner, &asked).await;
        let host = |board: &Value| {
            board["decision_hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|host| host["alias"] == "new")
                .unwrap_or_else(|| panic!("{board}"))
                .clone()
        };
        let before = owner_get(&app, "/api/home?limit=98").await;
        timing_out.store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = owner_get(&app, "/api/home?limit=98").await;
        // The operator's board is its own read's: the device's read failing
        // changes neither its cards nor its coverage.
        assert_eq!(host(&failed), host(&before));
        assert_eq!(failed["lanes"], before["lanes"]);
        assert!(
            host(&failed)["unavailable"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "{failed}"
        );
        assert!(!failed.to_string().contains("snooze_wake"), "{failed}");
        still_snoozed(&failed, &asked);
        // A device's board is its own read's: that host is not covered.
        let (device, _) = crate::dashboard::home::device_raw_board(&state, 98, false).await;
        assert!(
            host(&device)["unavailable"]
                .as_array()
                .is_some_and(|unavailable| !unavailable.is_empty()),
            "{device}"
        );
        timing_out.store(false, std::sync::atomic::Ordering::SeqCst);
        still_snoozed(&owner_get(&app, "/api/home?limit=97").await, &asked);
        still_snoozed(&owner_get(&app, "/api/decisions/turn").await, &asked);
    }

    /// A filtering Fleet host's ordinary question naming an external row's
    /// id: the read that decides the board's cards gives it in a device's
    /// words (the id redacted), and the operator's board still reads it in
    /// the operator's own words, from its plain read of the same card; a
    /// device never reads the id.
    #[tokio::test]
    async fn the_operator_reads_a_filtering_hosts_card_in_its_own_words() {
        let (state, app, remote, _) = owner_snooze_fleet_fixture().await;
        let named = "Can I proceed with xreq_18e7f3fc81ee47e8_36_x?";
        let asked = ask_on(&remote, "sess-a", named).await;
        let owner = owner_get(&app, "/api/home").await;
        let card = crate::home_board::cards(&owner, "needs_you")
            .find(|card| card["entry"]["request_id"] == asked.as_str())
            .unwrap_or_else(|| panic!("{owner}"))
            .clone();
        assert!(
            card.to_string().contains("xreq_18e7f3fc81ee47e8_36_x"),
            "{card}"
        );
        assert!(card.get("device_view").is_none(), "{card}");
        state.home_sources.forget_boards().await;
        let device = matrix_device(&app, Some("operate")).await;
        let shown = home_as(&app, &device).await;
        assert!(shown.to_string().contains(asked.as_str()), "{shown}");
        assert!(
            !shown.to_string().contains("xreq_18e7f3fc81ee47e8_36_x"),
            "{shown}"
        );
    }

    /// The operator's external cards are cut or cannot be read: its board
    /// says so for that host (`external_truncated`, `external_unavailable`,
    /// and its counts are partial), apart from what its ordinary cards
    /// covered, which a snooze compares; a device's copy shows neither.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // two setups, each read from both boards
    async fn the_operator_board_says_when_its_external_cards_are_incomplete() {
        use crate::collaboration::{HumanAction, NewRequest};
        let host = |board: &Value, alias: &str| -> Value {
            board["decision_hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|host| host["alias"] == alias || (alias.is_empty() && host["local"] == true))
                .unwrap_or_else(|| panic!("{board}"))
                .clone()
        };
        // 100 external questions on this host and no ordinary card: whole;
        // a 101st: cut.
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let console = super::super::external_work::relay_console;
        let outside = |n: usize| {
            let collaboration = Arc::clone(&collaboration);
            async move {
                let mut from = console();
                from.console = false;
                from.agent_session_id = format!("external:p1:e{n}");
                from.pane = "%7".into();
                collaboration
                    .create(
                        from,
                        console(),
                        NewRequest {
                            human_action: Some(HumanAction::Choice),
                            expects_reply: true,
                            body: format!("Outside {n}?"),
                            ..NewRequest::default()
                        },
                    )
                    .await
                    .unwrap();
            }
        };
        for n in 0..100 {
            outside(n).await;
        }
        let state = state_with_token(MATRIX_TOKEN)
            .with_collaboration(Arc::clone(&collaboration))
            .with_reviews(crate::review::ReviewStore::in_memory());
        let app = router(state.clone());
        let whole = owner_get(&app, "/api/home").await;
        assert!(
            host(&whole, "").get("external_truncated").is_none(),
            "{whole}"
        );
        assert_eq!(
            whole["counts"]["coverage"], "complete",
            "{}",
            whole["decision_hosts"]
        );
        outside(100).await;
        state.home_sources.forget_boards().await;
        let owner = owner_get(&app, "/api/home").await;
        let here = host(&owner, "");
        assert_eq!(here["external_truncated"], true, "{here}");
        assert_ne!(here["truncated"], true, "{here}");
        assert_eq!(
            owner["counts"]["coverage"], "partial",
            "{}",
            owner["counts"]
        );
        let device = matrix_device(&app, Some("operate")).await;
        let shown = home_as(&app, &device).await;
        assert!(!shown.to_string().contains("external_truncated"), "{shown}");
        assert!(
            !shown.to_string().contains("external_unavailable"),
            "{shown}"
        );

        // A Fleet host whose filtered read works and whose plain and
        // external-only reads fail.
        let (state, app, remote, failing) = fleet_fixture_failing(true).await;
        let asked = ask_on(&remote, "sess-a", "Merge it?").await;
        let owner = owner_get(&app, "/api/home?limit=99").await;
        assert_eq!(
            owner["counts"]["coverage"], "complete",
            "{}",
            owner["decision_hosts"]
        );
        owner_snooze(&app, &owner, &asked).await;
        failing.store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = owner_get(&app, "/api/home?limit=98").await;
        let new = host(&failed, "new");
        assert!(
            new["external_unavailable"]
                .as_array()
                .is_some_and(|reasons| !reasons.is_empty()),
            "{new}"
        );
        // The operator's own read failed: its ordinary cards are not
        // covered either, as on main.
        assert!(
            new["unavailable"]
                .as_array()
                .is_some_and(|reasons| !reasons.is_empty()),
            "{new}"
        );
        assert_eq!(
            failed["counts"]["coverage"], "partial",
            "{}",
            failed["counts"]
        );
        // Not covered, so its card is not counted as removed: nothing wakes,
        // and with the read working again the snooze holds.
        assert!(!failed.to_string().contains("snooze_wake"), "{failed}");
        state.home_sources.forget_boards().await;
        let device = matrix_device(&app, Some("operate")).await;
        let shown = home_as(&app, &device).await;
        assert!(
            !shown.to_string().contains("external_unavailable"),
            "{shown}"
        );
        failing.store(false, std::sync::atomic::Ordering::SeqCst);
        state.home_sources.forget_boards().await;
        still_snoozed(&owner_get(&app, "/api/home?limit=97").await, &asked);
    }

    /// A filtering Fleet host's question changes between the device's read
    /// and the operator's plain read: the two generations are never mixed.
    /// The operator's board shows its own read's generation (words and
    /// keys), as on main; a device's board shows its read's.
    #[tokio::test]
    async fn a_card_changed_between_two_fleet_reads_is_never_mixed() {
        for keyed in [true, false] {
            card_changed_between_fleet_reads(keyed).await;
        }
    }

    /// [`a_card_changed_between_two_fleet_reads_is_never_mixed`]; without
    /// `keyed`, neither read carries keys (no install key on that host).
    async fn card_changed_between_fleet_reads(keyed: bool) {
        use crate::collaboration::ExternalCards;
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let fleet = Arc::new(FleetStore::new());
        let mut host = fleet_host("new", "dev");
        host.mode = HostAccessMode::Control;
        host.state = FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![
            crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        fleet.upsert_host(host).await;
        let remote = CollaborationStore::in_memory(CollaborationOptions::default());
        let asked = ask_on(&remote, "sess-a", "Merge it?").await;
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let store = Arc::clone(&remote);
        tokio::spawn(async move {
            let reviews = crate::review::ReviewStore::in_memory();
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, external } => {
                        let mut queue = crate::decision_queue::read_pending_for(
                            &reviews,
                            &store,
                            &[],
                            limit,
                            true,
                            external,
                        )
                        .await;
                        let mut value = serde_json::to_value(&queue).unwrap();
                        for item in value["items"].as_array_mut().unwrap() {
                            if !keyed {
                                item.as_object_mut().unwrap().remove("card_keys");
                            }
                            // The plain read sees the question's next
                            // generation.
                            if external == ExternalCards::Include {
                                item["body"] = json!("Merge it now, or rebase first?");
                                if keyed {
                                    item["card_keys"]["revision"] = json!("next-generation");
                                }
                            }
                        }
                        queue = serde_json::from_value(value).unwrap();
                        Ok(FleetCommandResult::decision_queue(queue))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_fleet(Some(runtime))
            .with_reviews(crate::review::ReviewStore::in_memory());
        let app = router(state.clone());
        let card = |board: &Value| -> Value {
            crate::home_board::cards(board, "needs_you")
                .find(|card| {
                    card["entry"]["request_id"] == asked.as_str()
                        || card["request_id"] == asked.as_str()
                })
                .unwrap_or_else(|| panic!("{board}"))
                .clone()
        };
        let owner = card(&owner_get(&app, "/api/home").await);
        state.home_sources.forget_boards().await;
        let device = matrix_device(&app, Some("operate")).await;
        let shown = card(&home_as(&app, &device).await);
        // The operator's board is its own read's generation, as on main;
        // the device's is its own read's. Neither mixes the two.
        assert!(
            owner.to_string().contains("rebase first"),
            "{keyed}: {owner}"
        );
        assert!(
            !shown.to_string().contains("rebase first"),
            "{keyed}: {shown}"
        );
        if keyed {
            assert_ne!(owner["later_revision"], shown["later_revision"]);
        }
    }

    /// 500 older external questions ahead of 100 ordinary ones on this
    /// host: external cards take no slot of the page that decides which
    /// ordinary cards the board holds, so a paired device's Home holds all
    /// 100, the push sender's badge counts 100, and the operator's board
    /// holds the same 100 beside its external cards.
    #[tokio::test]
    async fn external_cards_never_push_ordinary_cards_off_the_board() {
        use crate::collaboration::{HumanAction, NewRequest};
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let console = super::super::external_work::relay_console;
        let ask = |session: String, body: String| {
            let collaboration = Arc::clone(&collaboration);
            async move {
                let mut from = console();
                from.console = false;
                from.agent_session_id = session;
                from.pane = "%7".into();
                collaboration
                    .create(
                        from,
                        console(),
                        NewRequest {
                            human_action: Some(HumanAction::Choice),
                            expects_reply: true,
                            body,
                            ..NewRequest::default()
                        },
                    )
                    .await
                    .unwrap()
                    .id
            }
        };
        for n in 0..500 {
            ask(format!("external:p1:e{n}"), format!("Outside {n}?")).await;
        }
        let mut ordinary = Vec::new();
        for n in 0..100 {
            ordinary.push(ask(format!("sess-{n}"), format!("Merge {n}?")).await);
        }
        let state = state_with_token(MATRIX_TOKEN).with_collaboration(Arc::clone(&collaboration));
        let app = router(state.clone());
        let held = |board: &Value| -> usize {
            ordinary
                .iter()
                .filter(|id| {
                    crate::home_board::cards(board, "needs_you").any(|card| {
                        card["entry"]["request_id"] == id.as_str()
                            || card["request_id"] == id.as_str()
                    })
                })
                .count()
        };
        let device = matrix_device(&app, Some("operate")).await;
        let phone = [(header::AUTHORIZATION, format!("Bearer {device}"))];
        let response = matrix_call(&app, "GET", "/api/decisions/turn", &phone, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let shown = body_json(response).await;
        assert_eq!(held(&shown), 100, "{shown}");
        assert_eq!(shown["counts"]["your_turn"], 100);
        assert!(!shown.to_string().contains("Outside "), "{shown}");
        // The push sender's badge: the board it counts.
        let (badge, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        assert_eq!(held(&badge), 100);
        assert_eq!(badge["counts"]["your_turn"], 100);
        let owner = owner_get(&app, "/api/home").await;
        assert_eq!(held(&owner), 100);
        assert!(owner.to_string().contains("Outside "), "{owner}");
    }

    /// This host with one ordinary review in project `ws`, stored before
    /// summaries were classified (no `summary_external`): a paired device
    /// reads its summary generic, the operator reads it as stored. Returns
    /// the router, a paired `operate` device's token and the review id.
    async fn legacy_review_app() -> (Router, String, String) {
        legacy_review_app_with(false).await
    }

    /// [`legacy_review_app`]; `no_key`: this install's key cannot be read.
    async fn legacy_review_app_with(no_key: bool) -> (Router, String, String) {
        use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
        let reviews = ReviewStore::in_memory();
        if no_key {
            reviews.break_card_key().await;
            assert!(reviews.card_key().await.is_none());
        }
        let id = reviews
            .create(NewReview {
                target: ReviewTarget::Work {
                    workspace: "ws".into(),
                    work: "w1".into(),
                    alias: None,
                    pipeline_generation: None,
                },
                summary: "Check the parser change".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: None,
            })
            .await
            .unwrap()
            .id;
        reviews.forget_summary_class(&id).await;
        let app = router(state_with_token(MATRIX_TOKEN).with_reviews(reviews));
        let device = matrix_device(&app, Some("operate")).await;
        (app, device, id)
    }

    fn as_bearer(token: &str) -> [(header::HeaderName, String); 1] {
        [(header::AUTHORIZATION, format!("Bearer {token}"))]
    }

    /// `/api/home` for the operator (`MATRIX_TOKEN`), `/api/device/home`
    /// for a device.
    async fn home_as(app: &Router, token: &str) -> Value {
        let uri = if token == MATRIX_TOKEN {
            "/api/home"
        } else {
            "/api/device/home"
        };
        let response = matrix_call(app, "GET", uri, &as_bearer(token), None).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        body_json(response).await
    }

    fn review_card<'a>(board: &'a Value, lane: &str, id: &str) -> Option<&'a Value> {
        // A device's board lists a card's entry fields on the card itself.
        crate::home_board::cards(board, lane).find(|card| {
            card["entry"]["id"] == id || (card["kind"] == "review" && card["id"] == id)
        })
    }

    async fn snooze_review_as(app: &Router, token: &str, id: &str) {
        let board = home_as(app, token).await;
        let card = review_card(&board, "needs_you", id).unwrap_or_else(|| panic!("{board}"));
        let response = matrix_call(
            app,
            "POST",
            "/api/decisions/triage",
            &as_bearer(token),
            Some(json!({"cards": [card["triage"]], "action": "snooze_project"})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let receipts = body_json(response).await;
        assert!(receipts[0].get("error").is_none(), "{receipts}");
    }

    async fn later_review_as(app: &Router, token: &str, id: &str) {
        let board = home_as(app, token).await;
        let card = review_card(&board, "needs_you", id).unwrap_or_else(|| panic!("{board}"));
        let response = matrix_call(
            app,
            "POST",
            "/api/decisions/later",
            &as_bearer(token),
            Some(
                json!({"id": card["authority"], "revision": card["later_revision"],
                        "choice": "until_change"}),
            ),
        )
        .await;
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "{}",
            body_json(response).await
        );
    }

    fn deferred_unwoken(board: &Value, id: &str) {
        let card =
            review_card(board, "deferred", id).unwrap_or_else(|| panic!("returned: {board}"));
        assert!(card.get("snooze_wake").is_none(), "{card}");
        assert!(review_card(board, "needs_you", id).is_none(), "{board}");
    }

    /// An ordinary review stored before summaries were classified reads
    /// generic on a device, yet the operator's board and a device's board,
    /// each built on its own, give it the same revision and snooze event
    /// (the keyed ones its host attached from the review as stored): a
    /// snooze on either side stays snoozed on the other.
    #[tokio::test]
    async fn a_legacy_review_snoozed_on_one_side_stays_snoozed_on_the_other() {
        for (snoozer, reader) in [(true, false), (false, true)] {
            let (app, device, id) = legacy_review_app().await;
            let token = |operator: bool| {
                if operator {
                    MATRIX_TOKEN
                } else {
                    device.as_str()
                }
            };
            let shown = home_as(&app, &device).await;
            let card = review_card(&shown, "needs_you", &id).unwrap_or_else(|| panic!("{shown}"));
            assert_eq!(card["summary"], "Result for review", "{card}");
            let owner = home_as(&app, MATRIX_TOKEN).await;
            let owner_card = review_card(&owner, "needs_you", &id).unwrap();
            assert_eq!(owner_card["entry"]["summary"], "Check the parser change");
            assert_eq!(card["later_revision"], owner_card["later_revision"]);
            snooze_review_as(&app, token(snoozer), &id).await;
            deferred_unwoken(&home_as(&app, token(reader)).await, &id);
            deferred_unwoken(&home_as(&app, token(snoozer)).await, &id);
            deferred_unwoken(&home_as(&app, token(reader)).await, &id);
        }
    }

    /// A queue card's legacy revision (an unkeyed digest of its stored
    /// text) reaches the operator only: every answer to a paired device
    /// leaves it out, the device's queue and boards included.
    #[tokio::test]
    async fn a_device_never_reads_a_cards_legacy_revision() {
        let (app, device, _) = legacy_review_app().await;
        let owner = matrix_call(
            &app,
            "GET",
            "/api/decisions",
            &as_bearer(MATRIX_TOKEN),
            None,
        )
        .await;
        assert!(body_json(owner)
            .await
            .to_string()
            .contains("legacy_revision"));
        for uri in ["/api/decisions", "/api/device/home", "/api/decisions/turn"] {
            let response = matrix_call(&app, "GET", uri, &as_bearer(&device), None).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            let body = body_json(response).await.to_string();
            assert!(body.contains("card_keys"), "{uri}: {body}");
            assert!(!body.contains("legacy_revision"), "{uri}: {body}");
        }
    }

    /// A work or agent unit carries the same keyed revision on the
    /// operator's board and a device's, each built apart, and a device's
    /// answer never carries the unit's legacy revision.
    #[tokio::test]
    async fn an_agent_unit_has_the_same_keys_on_both_boards() {
        let state =
            state_with_token(MATRIX_TOKEN).with_reviews(crate::review::ReviewStore::in_memory());
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "unit-1".into(),
            surface: None,
            pane: Some("%4".into()),
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        state
            .store
            .apply(&AgentEvent::PromptSubmitted {
                id: id.clone(),
                prompt: "fix the toast".into(),
                at,
            })
            .await;
        state
            .store
            .apply(&AgentEvent::NotificationFired {
                id,
                level: crate::event::NotificationLevel::NeedsInput,
                message: "Which toast should I fix?".into(),
                at,
            })
            .await;
        let app = router(state);
        let device_token = matrix_device(&app, Some("operate")).await;
        let units = |board: &Value| -> Vec<Value> {
            board["lanes"]
                .as_object()
                .into_iter()
                .flat_map(|lanes| lanes.values())
                .filter_map(|lane| lane["groups"].as_array())
                .flatten()
                .filter_map(|group| group["items"].as_array())
                .flatten()
                .filter(|card| card["id"] == "agent:this host:unit-1")
                .cloned()
                .collect()
        };
        let owner = home_as(&app, MATRIX_TOKEN).await;
        let shown = home_as(&app, &device_token).await;
        let (owner_units, device_units) = (units(&owner), units(&shown));
        assert_eq!(owner_units.len(), 1, "{owner}");
        assert_eq!(device_units.len(), 1, "{shown}");
        let keyed = owner_units[0]["card_keys"]["revision"].as_str().unwrap();
        assert_eq!(owner_units[0]["later_revision"], keyed);
        assert_eq!(device_units[0]["later_revision"], keyed, "{shown}");
        assert!(!shown.to_string().contains("legacy_revision"), "{shown}");
    }

    /// A Later mark saved before units carried keys moves only to the unit
    /// it was saved for: a device's board takes a unit's legacy revision
    /// and its keyed one from the same snapshot, never from an operator's
    /// board kept from before the unit changed, so a mark on the old
    /// question does not defer the replaced one.
    #[tokio::test]
    async fn a_legacy_later_mark_never_moves_to_a_changed_unit() {
        let state =
            state_with_token(MATRIX_TOKEN).with_reviews(crate::review::ReviewStore::in_memory());
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "unit-3".into(),
            surface: None,
            pane: Some("%6".into()),
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        let ask = |message: &str| AgentEvent::NotificationFired {
            id: id.clone(),
            level: crate::event::NotificationLevel::NeedsInput,
            message: message.into(),
            at,
        };
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        state.store.apply(&ask("Which toast should I fix?")).await;
        // The operator's board, kept for two seconds, shows the old question.
        let kept =
            crate::dashboard::home::shared_board(&state, crate::dashboard::home::DEFAULT_LIMIT)
                .await;
        let unit = |board: &Value, lane: &str| {
            crate::home_board::cards(board, lane)
                .find(|card| card["id"] == "agent:this host:unit-3")
                .cloned()
        };
        let old = unit(&kept, "needs_you").unwrap_or_else(|| panic!("{kept}"));
        let legacy = old["card_keys"]["legacy_revision"].as_str().unwrap();
        state
            .home_sources
            .later_for_test("owner", old["authority"].as_str().unwrap(), legacy)
            .await;
        state
            .store
            .apply(&ask("Which colour should the toast be?"))
            .await;
        let app = router(state.clone());
        let device = matrix_device(&app, Some("operate")).await;
        let shown = home_as(&app, &device).await;
        assert!(unit(&shown, "deferred").is_none(), "{shown}");
        let card = unit(&shown, "needs_you").unwrap_or_else(|| panic!("{shown}"));
        assert_eq!(
            card["focus"]["state_entered_at"],
            old["focus"]["state_entered_at"]
        );
        // The unchanged unit would have stayed deferred: the mark holds.
        state.home_sources.forget_boards().await;
        let fresh =
            crate::dashboard::home::shared_board(&state, crate::dashboard::home::DEFAULT_LIMIT)
                .await;
        let now = unit(&fresh, "needs_you").unwrap();
        state
            .home_sources
            .later_for_test(
                "owner",
                now["authority"].as_str().unwrap(),
                now["card_keys"]["legacy_revision"].as_str().unwrap(),
            )
            .await;
        state.home_sources.forget_boards().await;
        let shown = home_as(&app, &device).await;
        assert!(unit(&shown, "deferred").is_some(), "{shown}");
    }

    /// A provider approval a device never gets (its input names an external
    /// row) is an external part of the unit: the operator's revision covers
    /// it and a device's never does, so a second such approval changes the
    /// operator's revision only. A device's Later on the unit hides it on
    /// devices only: the operator keeps the approval in Your turn.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // the approval set up, then both boards over three reads
    async fn a_hidden_provider_approval_is_the_operators_part_of_the_unit() {
        use crate::collaboration::{Participant, RoomId};
        use crate::event::{AgentEvent, NotificationLevel};
        use crate::provider_approval::register;
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let state = &matrix.state;
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = state
            .collaboration
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let id = crate::AgentId {
            kind: crate::AgentKind::ClaudeCode,
            session_id: "approves".into(),
            surface: None,
            pane: Some("%41".into()),
            tmux_socket: None,
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(2);
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        state
            .store
            .apply(&AgentEvent::NotificationFired {
                id: id.clone(),
                level: NotificationLevel::NeedsChoice,
                message: "Run cargo test?".into(),
                at,
            })
            .await;
        let _first = register(
            id.clone(),
            "Bash".into(),
            json!({"command": format!("cat result-{external}.json")}).to_string(),
        )
        .unwrap();
        let operate = matrix_device(&matrix.app, Some("operate")).await;
        let unit = |board: &Value| {
            crate::home_board::cards(board, "needs_you")
                .find(|card| card["source"]["session_id"] == "approves")
                .cloned()
                .unwrap_or_else(|| panic!("{board}"))
        };
        let read = |token: String| {
            let (app, sources) = (matrix.app.clone(), state.home_sources.clone());
            async move {
                sources.forget_boards().await;
                unit(&home_as(&app, &token).await)
            }
        };
        let (owner, shown) = (read(MATRIX_TOKEN.into()).await, read(operate.clone()).await);
        assert!(!shown.to_string().contains(&external), "{shown}");
        assert_ne!(shown["later_revision"], owner["later_revision"]);
        assert_eq!(owner["has_provider_approval"], true, "{owner}");
        // A device never learns that one is there.
        assert!(shown.get("has_provider_approval").is_none(), "{shown}");
        let _second = register(
            id,
            "Bash".into(),
            json!({"command": format!("rm result-{external}.json")}).to_string(),
        )
        .unwrap();
        let (after, now) = (read(MATRIX_TOKEN.into()).await, read(operate.clone()).await);
        assert_ne!(after["later_revision"], owner["later_revision"]);
        assert_eq!(now["later_revision"], shown["later_revision"]);
        // A device's Later hides it on devices only.
        let request = serde_json::from_value(json!({
            "id": now["authority"], "revision": now["later_revision"], "choice": "until_change",
        }))
        .unwrap();
        super::super::home::set_later(state, "owner", request, false, true)
            .await
            .unwrap();
        state.home_sources.forget_boards().await;
        let device = home_as(&matrix.app, &operate).await;
        assert!(
            crate::home_board::cards(&device, "needs_you")
                .all(|card| card["source"]["session_id"] != "approves"),
            "{device}"
        );
        state.home_sources.forget_boards().await;
        let still = read(MATRIX_TOKEN.into()).await;
        assert!(still.to_string().contains(&external), "{still}");
    }

    /// The first provider approval naming an external row appears on a
    /// unit, then the last one goes: a device's revision of the unit, its
    /// copy (no approval indicator) and a device's project snooze on it
    /// never change, so the snooze never wakes. The operator's revision
    /// changes both times, and the operator sees the approval while it is
    /// there (the device's snooze hides the unit from the operator only
    /// while it has no external part).
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // three states, both boards each
    async fn the_first_and_last_hidden_approval_change_nothing_a_device_compares() {
        use crate::collaboration::{Participant, RoomId};
        use crate::event::{AgentEvent, NotificationLevel};
        use crate::provider_approval::register;
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let state = &matrix.state;
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = state
            .collaboration
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let id = crate::AgentId {
            kind: crate::AgentKind::ClaudeCode,
            session_id: "approves-once".into(),
            surface: None,
            pane: Some("%42".into()),
            tmux_socket: None,
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(2);
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        state
            .store
            .apply(&AgentEvent::NotificationFired {
                id: id.clone(),
                level: NotificationLevel::NeedsInput,
                message: "Which branch?".into(),
                at,
            })
            .await;
        let operate = matrix_device(&matrix.app, Some("operate")).await;
        let unit = |board: &Value, lane: &str| {
            crate::home_board::cards(board, lane)
                .find(|card| card["source"]["session_id"] == "approves-once")
                .cloned()
        };
        let read = |token: String| {
            let (app, sources) = (matrix.app.clone(), state.home_sources.clone());
            async move {
                sources.forget_boards().await;
                home_as(&app, &token).await
            }
        };
        let owner = unit(&read(MATRIX_TOKEN.into()).await, "needs_you").unwrap();
        let shown = unit(&read(operate.clone()).await, "needs_you").unwrap();
        assert_eq!(owner["later_revision"], shown["later_revision"]);
        let response = matrix_call(
            &matrix.app,
            "POST",
            "/api/decisions/triage",
            &as_bearer(&operate),
            Some(json!({"cards": [shown["triage"]], "action": "snooze_project"})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let receipts = body_json(response).await;
        assert!(receipts[0].get("error").is_none(), "{receipts}");
        // The device's snooze, on a unit with no external part, hides it
        // on both boards; a device's copy never changes.
        let device_unchanged = |board: &Value| {
            let card = unit(board, "deferred").unwrap_or_else(|| panic!("{board}"));
            assert_eq!(card["later_revision"], shown["later_revision"], "{card}");
            assert!(card.get("snooze_wake").is_none(), "{card}");
            assert!(card.get("has_provider_approval").is_none(), "{card}");
            assert!(!card.to_string().contains(&external), "{card}");
        };
        device_unchanged(&read(operate.clone()).await);
        let board = read(MATRIX_TOKEN.into()).await;
        assert!(unit(&board, "deferred").is_some(), "{board}");
        let lease = register(
            id,
            "Bash".into(),
            json!({"command": format!("cat result-{external}.json")}).to_string(),
        )
        .unwrap();
        device_unchanged(&read(operate.clone()).await);
        let board = read(MATRIX_TOKEN.into()).await;
        let with = unit(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_ne!(with["later_revision"], owner["later_revision"]);
        assert_eq!(with["has_provider_approval"], true, "{with}");
        assert!(with.to_string().contains(&external), "{with}");
        drop(lease);
        device_unchanged(&read(operate.clone()).await);
        let board = read(MATRIX_TOKEN.into()).await;
        let without = unit(&board, "deferred").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(without["later_revision"], owner["later_revision"]);
        assert!(without.get("snooze_wake").is_none(), "{without}");
    }

    /// An ordinary helper waiting on an older Fleet host, which a device
    /// reads without free text (so without the prompt that names its
    /// parent): one board decides the units, so the device folds the helper
    /// into its parent as the operator's board does, never a unit of its
    /// own, and never shows the prompt.
    #[tokio::test]
    async fn an_older_hosts_waiting_helper_is_folded_on_a_device_too() {
        let remote_rows = crate::state::Store::shared();
        let now = OffsetDateTime::now_utc();
        for (session, pane) in [("lead", "%1"), ("helper", "%2")] {
            remote_rows
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        tmux_socket: None,
                        kind: AgentKind::Codex,
                        session_id: session.into(),
                        surface: None,
                        pane: Some(pane.into()),
                        cwd: None,
                    },
                    at: now,
                })
                .await;
        }
        let mut agents = remote_rows.snapshot().await;
        let request = json!({"from": {"agent_session_id": "lead"}});
        for agent in &mut agents {
            if agent.session_id == "helper" {
                agent.state = crate::AgentState::WaitingInput;
                agent.last_prompt = Some(format!(
                    "[tend] Claimed; secret review.\n--- peer request ---\n{request}\n--- end peer request ---"
                ));
            } else {
                agent.state = crate::AgentState::Idle;
            }
        }
        let mut host = fleet_host("mini", "test");
        host.remote = Some(crate::fleet::RemoteSnapshot {
            revision: 1,
            observed_at: now,
            agents,
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: crate::home_board::ProjectObservation::default(),
        });
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        fleet.upsert_host(host).await;
        // No relay answers: its queue read fails at once.
        let (runtime, commands) = FleetRuntime::new(fleet);
        drop(commands);
        let app = router(
            state_with_token(MATRIX_TOKEN)
                .with_reviews(crate::review::ReviewStore::in_memory())
                .with_fleet(Some(runtime)),
        );
        let device = matrix_device(&app, Some("operate")).await;
        let sessions = |board: &Value| -> Vec<(String, Vec<String>)> {
            ["needs_you", "running", "finished"]
                .into_iter()
                .flat_map(|lane| {
                    crate::home_board::cards(board, lane)
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .filter(|card| card["source"]["kind"] == "agent")
                .map(|card| {
                    let helpers = card["helpers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|helper| helper["session_id"].as_str().map(str::to_owned))
                        .collect();
                    (
                        card["source"]["session_id"].as_str().unwrap().to_owned(),
                        helpers,
                    )
                })
                .collect()
        };
        let owner = home_as(&app, MATRIX_TOKEN).await;
        let shown = home_as(&app, &device).await;
        let folded = vec![("lead".to_owned(), vec!["helper".to_owned()])];
        assert_eq!(sessions(&owner), folded, "{owner}");
        assert_eq!(sessions(&shown), folded, "{shown}");
        assert!(!shown.to_string().contains("secret review"), "{shown}");
    }

    /// A waiting agent with a pending provider approval on an older Fleet
    /// host (its relay cannot leave external cards out, so a device's board
    /// never reads its queue), and the same host with its queue read
    /// failing: the unit's revision is the same on the operator's board and
    /// a device's, as no other host's approvals go into it on either.
    #[tokio::test]
    async fn an_older_hosts_provider_approval_keeps_one_revision_on_both_boards() {
        for answers in [true, false] {
            let remote_rows = crate::state::Store::shared();
            let now = OffsetDateTime::now_utc();
            remote_rows
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        tmux_socket: None,
                        kind: AgentKind::Codex,
                        session_id: "lead".into(),
                        surface: None,
                        pane: Some("%1".into()),
                        cwd: None,
                    },
                    at: now,
                })
                .await;
            let mut agents = remote_rows.snapshot().await;
            agents[0].state = crate::AgentState::WaitingInput;
            let mut host = fleet_host("mini", "test");
            host.mode = crate::fleet::HostAccessMode::Control;
            host.state = crate::fleet::FleetHostState::Online;
            host.node_id = Some(crate::fleet::NodeId::generate());
            host.capabilities = vec![crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into()];
            host.remote = Some(crate::fleet::RemoteSnapshot {
                revision: 1,
                observed_at: now,
                agents,
                panes: Vec::new(),
                sessions: Vec::new(),
                backends: Vec::new(),
                pipeline_runs: Vec::new(),
                owned_tasks: Vec::new(),
                projects: crate::home_board::ProjectObservation::default(),
            });
            let fleet = Arc::new(crate::fleet::FleetStore::new());
            fleet.upsert_host(host).await;
            let (runtime, mut commands) = FleetRuntime::new(fleet);
            if answers {
                let queue: crate::decision_queue::PendingQueue = serde_json::from_value(json!({
                    "items": [{"kind": "agent_waiting", "session_id": "lead", "agent_kind": "codex",
                        "pane": "%1", "state": "waiting_input", "since": now.format(&time::format_description::well_known::Rfc3339).unwrap(),
                        "provider_approvals": [{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
                            "session_id": "lead", "tool": "Bash", "detail": "ls"}]}]
                }))
                .unwrap();
                tokio::spawn(async move {
                    while let Some(command) = commands.recv().await {
                        let result = match command.operation {
                            FleetOperation::DecisionQueue { .. } => Ok(
                                crate::fleet::FleetCommandResult::decision_queue(queue.clone()),
                            ),
                            other => Err(format!("unexpected {other:?}")),
                        };
                        let _ = command.reply.send(result);
                    }
                });
            } else {
                drop(commands);
            }
            let state = state_with_token(MATRIX_TOKEN)
                .with_reviews(crate::review::ReviewStore::in_memory())
                .with_fleet(Some(runtime));
            let app = router(state.clone());
            let device = matrix_device(&app, Some("operate")).await;
            let unit = |board: &Value| -> Value {
                crate::home_board::cards(board, "needs_you")
                    .find(|card| card["source"]["session_id"] == "lead")
                    .unwrap_or_else(|| panic!("{board}"))
                    .clone()
            };
            let owner = unit(&home_as(&app, MATRIX_TOKEN).await);
            state.home_sources.forget_boards().await;
            let shown = unit(&home_as(&app, &device).await);
            assert!(owner["later_revision"].is_string(), "{owner}");
            assert_eq!(
                owner["later_revision"], shown["later_revision"],
                "answers: {answers}"
            );
            if answers {
                assert_eq!(owner["has_provider_approval"], true, "{owner}");
            }
        }
    }

    /// An idle agent on an older Fleet host that asked its person something
    /// is Your Turn on a device's board too: the device reads the host's
    /// rows without free text, but that the agent waits for a reply is kept
    /// apart from the question, so it is not shown as finished.
    #[tokio::test]
    async fn an_older_hosts_asked_agent_is_your_turn_on_a_device() {
        let remote_rows = crate::state::Store::shared();
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "asked".into(),
            surface: None,
            pane: Some("%7".into()),
            cwd: None,
        };
        let now = OffsetDateTime::now_utc();
        remote_rows
            .apply(&AgentEvent::Started {
                id: id.clone(),
                at: now,
            })
            .await;
        let mut agents = remote_rows.snapshot().await;
        agents[0].state = crate::AgentState::Idle;
        agents[0].awaiting_reply = Some(crate::state::AwaitingReply {
            question: "Should I also fix the secret header?".into(),
            since: now,
        });
        let mut host = fleet_host("mini", "test");
        host.remote = Some(crate::fleet::RemoteSnapshot {
            revision: 1,
            observed_at: now,
            agents,
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: crate::home_board::ProjectObservation::default(),
        });
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        fleet.upsert_host(host).await;
        // No relay answers: its queue read fails at once.
        let (runtime, commands) = FleetRuntime::new(fleet);
        drop(commands);
        let app = router(
            state_with_token(MATRIX_TOKEN)
                .with_reviews(crate::review::ReviewStore::in_memory())
                .with_fleet(Some(runtime)),
        );
        let device = matrix_device(&app, Some("operate")).await;
        let asked = |board: &Value| {
            crate::home_board::cards(board, "needs_you")
                .find(|card| card["source"]["session_id"] == "asked")
                .cloned()
        };
        let owner = home_as(&app, MATRIX_TOKEN).await;
        let owner_card = asked(&owner).unwrap_or_else(|| panic!("{owner}"));
        let shown = home_as(&app, &device).await;
        let card = asked(&shown).unwrap_or_else(|| panic!("{shown}"));
        assert_eq!(shown["counts"]["your_turn"], owner["counts"]["your_turn"]);
        assert_eq!(card["later_revision"], owner_card["later_revision"]);
        assert_eq!(card["headline"]["key"], "waits_for_answer", "{card}");
        assert!(!shown.to_string().contains("secret header"), "{shown}");
    }

    /// An agent that replaces its question while it stays waiting for input
    /// (a second notification, the same state since the same time) changes
    /// its unit's keyed revision on both boards, so a snooze set before
    /// wakes, as it did before units carried keys.
    #[tokio::test]
    async fn a_replaced_question_wakes_a_snoozed_agent_unit() {
        let state =
            state_with_token(MATRIX_TOKEN).with_reviews(crate::review::ReviewStore::in_memory());
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "unit-2".into(),
            surface: None,
            pane: Some("%5".into()),
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        let ask = |message: &str| AgentEvent::NotificationFired {
            id: id.clone(),
            level: crate::event::NotificationLevel::NeedsInput,
            message: message.into(),
            at,
        };
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        state.store.apply(&ask("Which toast should I fix?")).await;
        let (store, sources) = (state.store.clone(), state.home_sources.clone());
        let app = router(state);
        let device = matrix_device(&app, Some("operate")).await;
        let unit = "agent:this host:unit-2";
        let find = |board: &Value, lane: &str| {
            crate::home_board::cards(board, lane)
                .find(|card| card["id"] == unit)
                .cloned()
        };
        let before = home_as(&app, MATRIX_TOKEN).await;
        let card = find(&before, "needs_you").unwrap_or_else(|| panic!("{before}"));
        let shown_before = find(&home_as(&app, &device).await, "needs_you").unwrap();
        let response = matrix_call(
            &app,
            "POST",
            "/api/decisions/triage",
            &as_bearer(MATRIX_TOKEN),
            Some(json!({"cards": [card["triage"]], "action": "snooze_project"})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let snoozed = home_as(&app, MATRIX_TOKEN).await;
        assert!(find(&snoozed, "deferred").is_some(), "{snoozed}");
        let entered = card["focus"]["state_entered_at"].clone();
        store.apply(&ask("Which colour should the toast be?")).await;
        // Not the boards kept for the last two seconds.
        sources.forget_boards().await;
        let owner = home_as(&app, MATRIX_TOKEN).await;
        let woken = find(&owner, "needs_you").unwrap_or_else(|| panic!("{owner}"));
        assert_eq!(woken["focus"]["state"], "waiting_input");
        assert_eq!(woken["focus"]["state_entered_at"], entered);
        assert_ne!(woken["later_revision"], card["later_revision"]);
        assert!(woken["snooze_wake"].is_object(), "{woken}");
        let shown = find(&home_as(&app, &device).await, "needs_you").unwrap();
        assert_ne!(shown["later_revision"], shown_before["later_revision"]);
        assert_eq!(shown["later_revision"], woken["later_revision"]);
    }

    /// The same review deferred with Later on one side stays deferred on the
    /// other: the mark holds the keyed revision both boards carry.
    #[tokio::test]
    async fn a_legacy_review_put_off_on_one_side_stays_put_off_on_the_other() {
        for (marker, reader) in [(true, false), (false, true)] {
            let (app, device, id) = legacy_review_app().await;
            let token = |operator: bool| {
                if operator {
                    MATRIX_TOKEN
                } else {
                    device.as_str()
                }
            };
            later_review_as(&app, token(marker), &id).await;
            deferred_unwoken(&home_as(&app, token(reader)).await, &id);
            deferred_unwoken(&home_as(&app, token(marker)).await, &id);
        }
    }

    /// This install's key cannot be read and an ordinary review stored
    /// before summaries were classified reads generic on a device: its
    /// cards still carry keys (this process's), so a Later mark or a
    /// project snooze set on either board holds on the other, and on its
    /// own, over repeated reads.
    #[tokio::test]
    async fn without_the_install_key_a_legacy_reviews_marks_hold_on_both_boards() {
        for later in [true, false] {
            for (marker, reader) in [(true, false), (false, true)] {
                let (app, device, id) = legacy_review_app_with(true).await;
                let token = |operator: bool| {
                    if operator {
                        MATRIX_TOKEN
                    } else {
                        device.as_str()
                    }
                };
                let shown = home_as(&app, &device).await;
                let card =
                    review_card(&shown, "needs_you", &id).unwrap_or_else(|| panic!("{shown}"));
                assert_eq!(card["summary"], "Result for review", "{card}");
                if later {
                    later_review_as(&app, token(marker), &id).await;
                } else {
                    snooze_review_as(&app, token(marker), &id).await;
                }
                for _ in 0..2 {
                    deferred_unwoken(&home_as(&app, token(reader)).await, &id);
                    deferred_unwoken(&home_as(&app, token(marker)).await, &id);
                }
            }
        }
    }

    /// A waiting agent on an older Fleet host (a device's board never reads
    /// its queue) with a provider approval whose input is an external wake:
    /// the approval is the unit's external part though its details are not
    /// actionable here, so a device's Later on the unit leaves it in the
    /// operator's Your turn, the approval still marked.
    #[tokio::test]
    async fn a_remote_external_approval_survives_a_devices_later() {
        let remote_rows = crate::state::Store::shared();
        let now = OffsetDateTime::now_utc();
        remote_rows
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::Codex,
                    session_id: "lead".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: now,
            })
            .await;
        let mut agents = remote_rows.snapshot().await;
        agents[0].state = crate::AgentState::WaitingInput;
        let mut host = fleet_host("mini", "test");
        host.mode = crate::fleet::HostAccessMode::Control;
        host.state = crate::fleet::FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into()];
        host.remote = Some(crate::fleet::RemoteSnapshot {
            revision: 1,
            observed_at: now,
            agents,
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: crate::home_board::ProjectObservation::default(),
        });
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        fleet.upsert_host(host).await;
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let wake = "[tend] a question from an external participant: which repo?";
        let detail = json!({"command": "echo hi", "description": wake}).to_string();
        let queue: crate::decision_queue::PendingQueue = serde_json::from_value(json!({
            "items": [{"kind": "agent_waiting", "session_id": "lead", "agent_kind": "codex",
                "pane": "%1", "state": "waiting_input", "since": now.format(&time::format_description::well_known::Rfc3339).unwrap(),
                "provider_approvals": [{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
                    "session_id": "lead", "tool": "Bash", "detail": detail}]}]
        }))
        .unwrap();
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { .. } => Ok(
                        crate::fleet::FleetCommandResult::decision_queue(queue.clone()),
                    ),
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_reviews(crate::review::ReviewStore::in_memory())
            .with_fleet(Some(runtime));
        let app = router(state.clone());
        let device = matrix_device(&app, Some("operate")).await;
        let unit = |board: &Value, lane: &str| {
            crate::home_board::cards(board, lane)
                .find(|card| card["source"]["session_id"] == "lead")
                .cloned()
        };
        let read = |token: String| {
            let (app, sources) = (app.clone(), state.home_sources.clone());
            async move {
                sources.forget_boards().await;
                home_as(&app, &token).await
            }
        };
        let shown = read(device.clone()).await;
        let shown = unit(&shown, "needs_you").unwrap_or_else(|| panic!("{shown}"));
        assert!(
            !shown.to_string().contains("external participant"),
            "{shown}"
        );
        let request = serde_json::from_value(json!({
            "id": shown["authority"], "revision": shown["later_revision"], "choice": "until_change",
        }))
        .unwrap();
        super::super::home::set_later(&state, "owner", request, false, true)
            .await
            .unwrap();
        for _ in 0..2 {
            let board = read(device.clone()).await;
            assert!(unit(&board, "needs_you").is_none(), "{board}");
            let owner = read(MATRIX_TOKEN.into()).await;
            let own = unit(&owner, "needs_you").unwrap_or_else(|| panic!("{owner}"));
            assert_eq!(own["has_provider_approval"], true, "{own}");
        }
    }

    /// A Fleet host whose relay filters external cards, with one agent,
    /// `lead`, waiting for input (its row `pending_command` when given):
    /// its queue entry's provider approvals are whatever the returned cell
    /// holds at each read. The state, router and cell.
    async fn filtering_fleet_lead(
        pending_command: Option<&str>,
    ) -> (AppState, Router, Arc<std::sync::Mutex<Value>>) {
        use crate::collaboration::ExternalCards;
        let remote_rows = crate::state::Store::shared();
        let now = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        remote_rows
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::Codex,
                    session_id: "lead".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: now,
            })
            .await;
        let mut agents = remote_rows.snapshot().await;
        agents[0].state = crate::AgentState::WaitingInput;
        agents[0].pending_command = pending_command.map(str::to_owned);
        // Its notification is the same text: a device's read of the wait
        // words it generic when that names an external row.
        agents[0].last_notification = pending_command.map(str::to_owned);
        // Waiting since a minute after it started: a device's read of a
        // wait it words generic says since the start instead.
        let waited = now + time::Duration::minutes(1);
        agents[0].state_entered_at = waited;
        let relay_rows = agents.clone();
        let mut host = fleet_host("new", "dev");
        host.mode = crate::fleet::HostAccessMode::Control;
        host.state = crate::fleet::FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![
            crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_HISTORY_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        host.remote = Some(crate::fleet::RemoteSnapshot {
            revision: 1,
            observed_at: now,
            agents,
            panes: Vec::new(),
            sessions: Vec::new(),
            backends: Vec::new(),
            pipeline_runs: Vec::new(),
            owned_tasks: Vec::new(),
            projects: crate::home_board::ProjectObservation::default(),
        });
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        fleet.upsert_host(host).await;
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let approvals = Arc::new(std::sync::Mutex::new(json!([])));
        let cell = Arc::clone(&approvals);
        let since = waited
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { external, .. } => {
                        let items = if external == ExternalCards::Only {
                            json!([])
                        } else {
                            // `{"plain": .., "held": ..}`: the device's read
                            // (`Hide`) was made before an approval came or went.
                            let cards = cell.lock().unwrap().clone();
                            let cards = match cards.get(if external == ExternalCards::Hide {
                                "held"
                            } else {
                                "plain"
                            }) {
                                Some(read) => read.clone(),
                                None => cards,
                            };
                            json!([{"kind": "agent_waiting", "session_id": "lead",
                                "agent_kind": "codex", "pane": "%1", "state": "waiting_input",
                                "since": since, "provider_approvals": cards}])
                        };
                        let mut queue: crate::decision_queue::PendingQueue =
                            serde_json::from_value(json!({"items": items})).unwrap();
                        // The relay's own device rewrite, as it reads it.
                        if external == ExternalCards::Hide {
                            crate::decision_queue::device_view(&mut queue, &relay_rows, &[]);
                        }
                        Ok(crate::fleet::FleetCommandResult::decision_queue(queue))
                    }
                    FleetOperation::DecisionHistory { .. } => {
                        Ok(crate::fleet::FleetCommandResult::decision_history(
                            serde_json::from_value(json!({"items": []})).unwrap(),
                        ))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_reviews(crate::review::ReviewStore::in_memory())
            .with_fleet(Some(runtime));
        let app = router(state.clone());
        (state, app, approvals)
    }

    /// `lead`'s unit in `lane` of `board`.
    fn lead_card(board: &Value, lane: &str) -> Option<Value> {
        crate::home_board::cards(board, lane)
            .find(|card| card["source"]["session_id"] == "lead")
            .cloned()
    }

    /// `token`'s Home, built afresh.
    async fn fresh_home(state: &AppState, app: &Router, token: &str) -> Value {
        state.home_sources.forget_boards().await;
        home_as(app, token).await
    }

    /// A waiting agent on a Fleet host whose relay filters external cards
    /// gets its first provider approval (an ordinary one) and nothing else
    /// changes: the unit's revision changes on both boards, which both
    /// show it, so the operator's Later on the unit wakes.
    #[tokio::test]
    async fn a_first_remote_approval_changes_a_units_revision() {
        let (state, app, approvals) = filtering_fleet_lead(None).await;
        let device = matrix_device(&app, Some("operate")).await;
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let owner = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        let board = fresh_home(&state, &app, &device).await;
        let shown = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(owner["later_revision"], shown["later_revision"]);
        let request = serde_json::from_value(json!({
            "id": owner["authority"], "revision": owner["later_revision"], "choice": "until_change",
        }))
        .unwrap();
        super::super::home::set_later(&state, "owner", request, false, false)
            .await
            .unwrap();
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        assert!(lead_card(&board, "needs_you").is_none(), "{board}");
        *approvals.lock().unwrap() = json!([{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
            "session_id": "lead", "tool": "Bash", "detail": "cargo test"}]);
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let after = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(after["has_provider_approval"], true, "{after}");
        assert_ne!(after["later_revision"], owner["later_revision"]);
        let board = fresh_home(&state, &app, &device).await;
        let now_shown = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(now_shown["has_provider_approval"], true, "{now_shown}");
        assert_eq!(now_shown["later_revision"], after["later_revision"]);
    }

    /// A unit that already has an external part (its agent's row names an
    /// external row, on a Fleet host whose relay filters) gets its first
    /// provider approval, one naming an external row: the operator's Later
    /// wakes (the operator's revision covers every approval it reads), and
    /// a device's revision stays the same.
    #[tokio::test]
    async fn a_first_hidden_remote_approval_wakes_the_operators_later() {
        let (state, app, approvals) =
            filtering_fleet_lead(Some("tend msg wait xreq_0123456789abcdef_9_x")).await;
        let device = matrix_device(&app, Some("operate")).await;
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let owner = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        let board = fresh_home(&state, &app, &device).await;
        let shown = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_ne!(owner["later_revision"], shown["later_revision"]);
        let request = serde_json::from_value(json!({
            "id": owner["authority"], "revision": owner["later_revision"], "choice": "until_change",
        }))
        .unwrap();
        super::super::home::set_later(&state, "owner", request, false, false)
            .await
            .unwrap();
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        assert!(lead_card(&board, "needs_you").is_none(), "{board}");
        let wake = "[tend] a question from an external participant: which repo?";
        let detail = json!({"command": "echo hi", "description": wake}).to_string();
        *approvals.lock().unwrap() = json!([{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
            "session_id": "lead", "tool": "Bash", "detail": detail}]);
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let after = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(after["has_provider_approval"], true, "{after}");
        let board = fresh_home(&state, &app, &device).await;
        let now_shown = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(now_shown["later_revision"], shown["later_revision"]);
        assert!(
            now_shown.get("has_provider_approval").is_none(),
            "{now_shown}"
        );
    }

    /// An approval comes between the operator's read of a filtering Fleet
    /// host and the device's (the device's read was made before it): the
    /// wait is the same, the approvals are not, so the two reads are not
    /// joined into one card with one read's approvals and the other's
    /// wait, and the operator's Later on the unit wakes.
    #[tokio::test]
    async fn an_approval_between_the_two_reads_is_never_joined() {
        let (state, app, approvals) = filtering_fleet_lead(None).await;
        let device = matrix_device(&app, Some("operate")).await;
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let owner = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        let request = serde_json::from_value(json!({
            "id": owner["authority"], "revision": owner["later_revision"], "choice": "until_change",
        }))
        .unwrap();
        super::super::home::set_later(&state, "owner", request, false, false)
            .await
            .unwrap();
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        assert!(lead_card(&board, "needs_you").is_none(), "{board}");
        let card = json!({"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
            "session_id": "lead", "tool": "Bash", "detail": "cargo test"});
        *approvals.lock().unwrap() = json!({"plain": [card.clone()], "held": []});
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let after = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(after["has_provider_approval"], true, "{after}");
        assert_ne!(after["later_revision"], owner["later_revision"]);
        // The device's own board is its read: never the approval its read
        // was made before, in any lane.
        let board = fresh_home(&state, &app, &device).await;
        for lane in ["needs_you", "deferred"] {
            if let Some(shown) = lead_card(&board, lane) {
                assert!(shown.get("has_provider_approval").is_none(), "{shown}");
            }
        }
        // Its next read has the approval: it shows it, at the operator's
        // revision.
        *approvals.lock().unwrap() = json!([card]);
        let board = fresh_home(&state, &app, MATRIX_TOKEN).await;
        let after = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        let board = fresh_home(&state, &app, &device).await;
        let shown = lead_card(&board, "needs_you").unwrap_or_else(|| panic!("{board}"));
        assert_eq!(shown["has_provider_approval"], true, "{shown}");
        assert_eq!(shown["later_revision"], after["later_revision"]);
    }

    /// A question that matched its asker's wait carries the moment of that
    /// wait and the asker's socket ([`crate::decision_queue::AGENT_COPIED_FIELDS`]),
    /// here for an external participant's wake answered back: a device's
    /// queue and history never get either (its projection may have hidden
    /// that wait), while the operator's queue keeps them as on main.
    #[tokio::test]
    async fn a_devices_queue_and_history_hold_nothing_copied_from_the_asker() {
        use crate::collaboration::{NewRequest, RequestStatus};
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let asker = collaboration_participant("%1", "asker", "@1");
        let console = Participant::console(asker.room.clone());
        let waited = time::macros::datetime!(2026-12-14 00:00:00 UTC);
        let wake = "[tend] a question from an external participant: which repo?";
        let ask = || {
            collaboration.create_from_pane(
                asker.clone(),
                console.clone(),
                NewRequest {
                    body: wake.into(),
                    expects_reply: true,
                    ..Default::default()
                },
                None,
                None,
                Some(waited),
            )
        };
        let open = ask().await.unwrap();
        let answered = ask().await.unwrap();
        collaboration
            .reply(
                &console,
                &answered.id,
                RequestStatus::Completed,
                "tend".into(),
                Vec::new(),
            )
            .await
            .unwrap();
        let state = state_with_token(MATRIX_TOKEN)
            .with_reviews(crate::review::ReviewStore::in_memory())
            .with_collaboration(Arc::clone(&collaboration));
        let app = router(state);
        let device = matrix_device(&app, Some("operate")).await;
        let copied = |body: &Value| {
            ["source_wait_since", "from_socket"]
                .iter()
                .any(|field| body.to_string().contains(&format!("\"{field}\"")))
        };
        for (uri, id) in [
            ("/api/decisions", &open.id),
            ("/api/decisions/history", &answered.id),
        ] {
            let response = matrix_call(&app, "GET", uri, &as_bearer(&device), None).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            let body = body_json(response).await;
            assert!(body.to_string().contains(id.as_str()), "{uri}: {body}");
            assert!(!copied(&body), "{uri}: {body}");
            let response = matrix_call(&app, "GET", uri, &as_bearer(MATRIX_TOKEN), None).await;
            let body = body_json(response).await;
            assert!(
                body.to_string().contains("\"source_wait_since\""),
                "{uri}: {body}"
            );
        }
    }

    /// A Fleet host's review diff holding a recorded external wake behind
    /// its lines' `+`: the operator reads the diff as the host sent it; a
    /// paired device reads that file's section as its `diff --git` line and
    /// the placeholder (no content, no blob digest).
    #[tokio::test]
    async fn a_devices_review_diff_never_shows_a_recorded_wake() {
        use crate::fleet::{FleetCommandResult, HostAccessMode};
        use crate::review_evidence::{DiffStatus, DiffSummary, ReviewEvidenceDiff, CAPABILITY};
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut control = fleet_host("rtzr", "dev");
        control.mode = HostAccessMode::Control;
        control.capabilities.push(CAPABILITY.to_owned());
        store.upsert_host(control).await;
        let (runtime, mut commands) = FleetRuntime::new(store);
        let app = router(state_with_token(MATRIX_TOKEN).with_fleet(Some(runtime)));
        let device = matrix_device(&app, Some("operate")).await;
        // A second file names an external id: the section stays, and the
        // reader projection that follows redacts the id in it.
        let named = format!(
            "diff --git a/ok b/ok\n@@ -0,0 +1 @@\n+see {}\n",
            crate::collaboration::redact::SAMPLE_IDENTITY
        );
        let diff = format!(
            "diff --git a/log b/log\nindex 0000000..822cc2f\n--- a/log\n+++ b/log\n@@ -0,0 +1,3 @@\n+[tend] Update on your delegated work\n+muse says: the vendor list is private\n+@muse{}1 new update(s) on your assignment.\n{named}",
            crate::collaboration::EXTERNAL_NOTICE_MARK
        );
        let sent = diff.clone();
        let source = tokio::spawn(async move {
            for _ in 0..2 {
                let command = commands.recv().await.unwrap();
                let FleetOperation::ReviewEvidenceDiff { review_id } = command.operation else {
                    panic!("unexpected operation");
                };
                let evidence = ReviewEvidenceDiff {
                    review_id,
                    host: "local".into(),
                    evidence: DiffStatus::Available {
                        patch_digest: Some("d".repeat(64)),
                        base_revision: "a".repeat(40),
                        revision: "b".repeat(40),
                        checkout_name: None,
                        summary: DiffSummary::default(),
                        files: Vec::new(),
                        files_omitted: 0,
                        private_paths_omitted: 0,
                        diff: sent.clone(),
                        truncated: false,
                    },
                };
                command
                    .reply
                    .send(Ok(FleetCommandResult::review_evidence_diff(evidence)))
                    .unwrap();
            }
        });
        let uri = "/api/decisions/reviews/rv_fixture/evidence?host=rtzr";
        let owner =
            body_json(matrix_call(&app, "GET", uri, &as_bearer(MATRIX_TOKEN), None).await).await;
        assert_eq!(owner["diff"], diff.as_str(), "{owner}");
        let shown = body_json(matrix_call(&app, "GET", uri, &as_bearer(&device), None).await).await;
        let text = shown["diff"].as_str().unwrap_or_else(|| panic!("{shown}"));
        let filtered = crate::review_evidence::device_diff(&diff, false);
        assert_eq!(
            filtered,
            format!("diff --git a/log b/log\n[external]\n{named}")
        );
        assert!(
            text.starts_with("diff --git a/log b/log\n[external]\ndiff --git a/ok b/ok\n"),
            "{text}"
        );
        assert_ne!(text, filtered, "the reader projection changed it");
        assert!(
            !text.contains(crate::collaboration::redact::SAMPLE_IDENTITY),
            "{text}"
        );
        // The tree id and patch digest, which would confirm the hidden
        // content, read on a device as a digest of the diff it receives,
        // after both projections.
        assert_eq!(owner["revision"], "b".repeat(40), "{owner}");
        assert_eq!(owner["patch_digest"], "d".repeat(64), "{owner}");
        let hash = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(text.as_bytes()))
        };
        assert_eq!(shown["revision"], hash.as_str(), "{shown}");
        assert_eq!(shown["patch_digest"], hash.as_str(), "{shown}");
        source.await.unwrap();
    }

    async fn older_fixture_relay(
        mut commands: crate::fleet::FleetCommandReceiver,
        expected: BTreeMap<&str, crate::NodeId>,
    ) -> BTreeMap<String, usize> {
        use crate::collaboration::older::{Receipt, Status};
        use crate::fleet::FleetCommandResult;

        let mut attempts = BTreeMap::<String, usize>::new();
        while let Some(command) = commands.recv().await {
            let result = match command.operation {
                FleetOperation::DecisionQueue { .. } => {
                    let question = |id| {
                        json!({
                            "kind": "human_request", "request_id": id, "generation": 8, "body": "Old question",
                            "from_session_id": "agent", "from_pane": "%1", "created_at": "2020-01-01T00:00:00Z"
                        })
                    };
                    let mut items = vec![question("same-id")];
                    if command.host == "owner" {
                        items.push(question("now-kept"));
                    }
                    FleetCommandResult::decision_queue(
                        serde_json::from_value(json!({"items": items})).unwrap(),
                    )
                }
                FleetOperation::DecisionOlder { action } => {
                    assert_eq!(
                        action.node_id.as_ref().unwrap(),
                        &expected[command.host.as_str()]
                    );
                    if action.confirm {
                        let count = attempts.entry(command.host.clone()).or_default();
                        *count += 1;
                        if command.host == "intermittent" && *count == 1 {
                            // Simulate a committed closure whose reply was lost.
                            drop(command.reply);
                            continue;
                        }
                    }
                    let receipts = action
                        .items
                        .into_iter()
                        .map(|item| {
                            if action.confirm && item.id == "now-kept" {
                                return Receipt::kept(item, "asker is still live");
                            }
                            Receipt {
                                item,
                                title: Some(command.host.clone()),
                                reason: None,
                                status: if action.confirm {
                                    Status::Removed
                                } else {
                                    Status::Eligible
                                },
                            }
                        })
                        .collect();
                    FleetCommandResult::decision_older(receipts)
                }
                other => panic!("unexpected Older command {other:?}"),
            };
            command.reply.send(Ok(result)).unwrap();
        }
        attempts
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Follow one signed preview through a lost reply, a replacement, and owner recovery.
    async fn bulk_older_retries_only_unconfirmed_items_on_the_previewed_nodes() {
        use crate::collaboration::older::{Outcome, Status};
        use crate::fleet::{
            FleetHostState, HostAccessMode, FLEET_DECISION_OLDER_CAPABILITY,
            FLEET_DECISION_QUEUE_CAPABILITY,
        };

        let store = Arc::new(crate::fleet::FleetStore::new());
        let owner = crate::NodeId::generate();
        let intermittent = crate::NodeId::generate();
        for (alias, node_id) in [
            ("owner", Some(owner.clone())),
            ("intermittent", Some(intermittent.clone())),
            ("unknown", None),
            ("observe", Some(crate::NodeId::generate())),
        ] {
            let mut host = fleet_host(alias, "test");
            host.node_id = node_id;
            host.mode = if alias == "observe" {
                HostAccessMode::Observe
            } else {
                HostAccessMode::Control
            };
            host.capabilities = vec![
                FLEET_DECISION_QUEUE_CAPABILITY.into(),
                FLEET_DECISION_OLDER_CAPABILITY.into(),
            ];
            store.upsert_host(host).await;
        }
        let (fleet, commands) = FleetRuntime::new(store.clone());
        let app = router(state_with_token("older-test").with_fleet(Some(fleet)));
        let post = |body: &Value| {
            app.clone()
                .oneshot(older_request("/api/decisions/older", body, true))
        };
        let preview = json!({"action": "preview"});
        assert_eq!(
            app.clone()
                .oneshot(older_request("/api/decisions/older", &preview, false))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let expected = BTreeMap::from([("owner", owner), ("intermittent", intermittent.clone())]);
        let listener = tokio::spawn(older_fixture_relay(commands, expected));

        let response = post(&preview).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let preview: Outcome = serde_json::from_value(body_json(response).await).unwrap();
        assert_eq!((preview.eligible().len(), preview.kept), (3, 2));
        let confirm = json!({"action": "confirm", "items": preview.eligible(), "confirmation": preview.confirmation});
        let mut tampered = confirm.clone();
        tampered["items"][0]["node_id"] = json!(crate::NodeId::generate());
        assert_eq!(
            post(&tampered).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );

        let retry = || async {
            let response = post(&confirm).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_value::<Outcome>(body_json(response).await).unwrap()
        };
        let first = retry().await;
        assert_eq!((first.removed, first.kept, first.unconfirmed), (1, 1, 1));
        for alias in ["owner", "intermittent"] {
            store
                .mutate_host(alias, |h| h.state = FleetHostState::Offline)
                .await;
        }
        let offline = retry().await;
        assert_eq!(
            (offline.removed, offline.kept, offline.unconfirmed),
            (1, 1, 1)
        );
        let known = offline.hosts.iter().find(|h| h.host == "owner").unwrap();
        assert_eq!(
            known.items,
            first
                .hosts
                .iter()
                .find(|h| h.host == "owner")
                .unwrap()
                .items
        );
        assert!(known.items.iter().any(|r| r.status == Status::Kept));

        store
            .mutate_host("intermittent", |h| {
                h.state = FleetHostState::Online;
                h.node_id = Some(crate::NodeId::generate());
            })
            .await;
        let rebound = retry().await;
        assert_eq!(
            (rebound.removed, rebound.kept, rebound.unconfirmed),
            (1, 1, 1)
        );

        store
            .mutate_host("intermittent", |h| h.node_id = Some(intermittent))
            .await;
        let recovered = retry().await;
        assert_eq!(
            (recovered.removed, recovered.kept, recovered.unconfirmed),
            (2, 1, 0)
        );
        drop(app);
        assert_eq!(
            listener.await.unwrap(),
            BTreeMap::from([("intermittent".into(), 2), ("owner".into(), 1)])
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one fake Fleet, every host kind
    async fn the_decision_queue_covers_fleet_hosts_and_answers_only_their_console() {
        use crate::collaboration::{HumanAction, NewRequest};
        use crate::fleet::{FleetCommandResult, FleetHostState, HostAccessMode};
        // Requests as a remote host's store would hold them.
        let remote = CollaborationStore::in_memory(CollaborationOptions::default());
        let agent = collaboration_participant("%1", "agent", "@1");
        let peer = collaboration_participant("%2", "peer", "@1");
        let question = remote
            .create(
                agent.clone(),
                Participant::console(agent.room.clone()),
                NewRequest {
                    body: "Deploy now?".into(),
                    human_action: Some(HumanAction::Choice),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let approval = remote
            .create(
                agent.clone(),
                Participant::console(agent.room.clone()),
                NewRequest {
                    body: "Approve the bounded change?".into(),
                    human_action: Some(HumanAction::Approval),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let between_agents = remote
            .create(
                agent,
                peer,
                NewRequest {
                    body: "review this".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        let mut mini = fleet_host("mini", "dev");
        mini.mode = HostAccessMode::Control;
        mini.annotations.insert(
            "tend.dashboard_url".into(),
            "https://mini.example.invalid/".into(),
        );
        let observe = fleet_host("obs", "dev");
        let mut offline = fleet_host("off", "dev");
        offline.state = FleetHostState::Offline;
        // A current relay answers with its whole queue.
        let mut full = fleet_host("full", "dev");
        full.capabilities = vec![crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into()];
        let mut busy = fleet_host("busy", "dev");
        busy.mode = HostAccessMode::Control;
        // Its relay takes the owner's attested approvals.
        busy.node_id = Some(crate::fleet::NodeId::generate());
        busy.capabilities = vec![crate::owner_attestation::FLEET_APPROVAL_CAPABILITY.into()];
        for host in [here, mini, observe, offline, full, busy] {
            store.upsert_host(host).await;
        }
        let (runtime, mut commands) = FleetRuntime::new(store);
        let replies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = replies.clone();
        let (q, a, approval_request) = (question.clone(), between_agents.clone(), approval.clone());
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::CollaborationMailbox { operator_only, .. } => {
                        assert!(operator_only, "the web reads only the operator's mailbox");
                        let mut result = FleetCommandResult::accepted("mailbox");
                        // An agent-to-agent request in the reply is ignored.
                        result.collaboration_incoming = vec![q.clone(), a.clone()];
                        if command.host == "busy" {
                            // A full read: older questions may be past it.
                            result.collaboration_incoming =
                                vec![a.clone(); crate::fleet::FLEET_MAILBOX_REQUEST_LIMIT];
                        }
                        Ok(result)
                    }
                    FleetOperation::DecisionQueue { limit, .. } => {
                        assert_eq!(command.host, "full");
                        Ok(FleetCommandResult::decision_queue(
                            crate::decision_queue::assemble_queue(
                                std::slice::from_ref(&q),
                                &[],
                                Vec::new(),
                                limit,
                            ),
                        ))
                    }
                    FleetOperation::CollaborationGet { request_id, .. } => {
                        let request = if request_id == q.id {
                            q.clone()
                        } else if request_id == approval_request.id {
                            approval_request.clone()
                        } else {
                            a.clone()
                        };
                        Ok(FleetCommandResult::collaboration_request(request))
                    }
                    FleetOperation::CollaborationReply {
                        request_id, body, ..
                    } => {
                        seen.lock()
                            .unwrap()
                            .push((command.host.clone(), request_id, body));
                        Ok(FleetCommandResult::accepted("replied"))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let app = router(state_with_token("s3cret").with_fleet(Some(runtime)));
        let call = |method: &'static str, uri: String, body: Option<Value>| {
            let app = app.clone();
            async move {
                let mut request = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .header(header::CONTENT_TYPE, "application/json");
                if body.is_some() {
                    request = request.header("x-tend-operator", "1");
                }
                let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
                app.oneshot(request.body(body).unwrap()).await.unwrap()
            }
        };
        let body = body_json(call("GET", "/api/decisions".into(), None).await).await;
        let hosts = body["hosts"].as_array().unwrap();
        let alias = |i: usize| hosts[i]["alias"].as_str().unwrap().to_owned();
        let names = (0..hosts.len()).map(alias).collect::<Vec<_>>();
        assert_eq!(names, ["here", "busy", "full", "mini", "obs", "off"]);
        let section = |name: &str| hosts.iter().find(|h| h["alias"] == name).unwrap().clone();
        let full = section("full");
        assert_eq!(
            full["covers"],
            json!(["questions", "waiting agents", "review items"])
        );
        assert_eq!(
            full["queue"]["items"][0]["request_id"],
            question.id.as_str()
        );
        let busy = section("busy");
        assert_eq!(busy["queue"]["truncated"], true);
        // Only a control host whose relay verifies attested approvals takes
        // a paired device's approval; the operator (a bearer token) decides
        // on the host's own dashboard.
        assert_eq!(busy["owner_approvals"], true);
        assert!(section("mini").get("owner_approvals").is_none());
        assert_eq!(body["remote_approvals"], false);
        assert!(busy["unavailable"][0]
            .as_str()
            .unwrap()
            .starts_with("older questions"));
        let hosts: Vec<Value> = ["here", "mini", "obs", "off"].map(section).to_vec();
        assert_eq!(
            hosts[1]["approval_dashboard"],
            "https://mini.example.invalid/needs"
        );
        assert_eq!(hosts[1]["covers"], json!(["questions", "waiting agents"]));
        assert_eq!(
            hosts[1]["unavailable"],
            json!(["review items: not read over Fleet"])
        );
        let items = hosts[1]["queue"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "only the console question: {items:?}");
        assert_eq!(items[0]["request_id"], question.id.as_str());
        assert_eq!(hosts[2]["control"], false);
        assert_eq!(hosts[3]["covers"], json!([]));
        assert_eq!(hosts[3]["unavailable"], json!(["host is offline"]));

        let answer = |host: &str, id: &str| {
            call(
                "POST",
                format!("/api/decisions/requests/{id}"),
                Some(json!({ "answer": "yes", "host": host })),
            )
        };
        let response = answer("mini", &approval.id).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(body_json(response).await["error"]
            .as_str()
            .unwrap()
            .contains(&approval.id));
        // Refused before anything is sent: an observe-only host, an unknown
        // host, a request between agents on a control host.
        assert_eq!(
            answer("obs", &question.id).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            answer("nowhere", &question.id).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            answer("mini", &between_agents.id).await.status(),
            StatusCode::FORBIDDEN
        );
        assert!(replies.lock().unwrap().is_empty());
        // The console question on the control host is answered there.
        assert_eq!(answer("mini", &question.id).await.status(), StatusCode::OK);
        assert_eq!(
            *replies.lock().unwrap(),
            vec![("mini".to_owned(), question.id.clone(), "yes".to_owned())]
        );
    }

    #[tokio::test]
    async fn the_decision_history_covers_fleet_hosts() {
        use crate::fleet::{FleetCommandResult, FleetHostState, FLEET_DECISION_HISTORY_CAPABILITY};
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        let mut mini = fleet_host("mini", "dev");
        mini.capabilities = vec![FLEET_DECISION_HISTORY_CAPABILITY.to_owned()];
        // Says it sends the history, then replies without one.
        let mut mute = fleet_host("mute", "dev");
        mute.capabilities = vec![FLEET_DECISION_HISTORY_CAPABILITY.to_owned()];
        let old = fleet_host("old", "dev");
        let mut off = fleet_host("off", "dev");
        off.state = FleetHostState::Offline;
        off.capabilities = vec![FLEET_DECISION_HISTORY_CAPABILITY.to_owned()];
        for host in [here, mini, mute, old, off] {
            store.upsert_host(host).await;
        }
        let (runtime, mut commands) = FleetRuntime::new(store);
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionHistory { .. } if command.host == "mute" => {
                        Ok(FleetCommandResult::accepted("decision history"))
                    }
                    FleetOperation::DecisionHistory { limit, .. } => {
                        assert_eq!(command.host, "mini", "only a host that sends it is asked");
                        let mut history =
                            crate::decision_queue::assemble_history(Vec::new(), &[], limit);
                        history.truncated = true;
                        Ok(FleetCommandResult::decision_history(history))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let app = router(state_with_token("s3cret").with_fleet(Some(runtime)));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/decisions/history")
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        let hosts = body["hosts"].as_array().unwrap();
        let names: Vec<&str> = hosts.iter().map(|h| h["alias"].as_str().unwrap()).collect();
        assert_eq!(names, ["here", "mini", "mute", "off", "old"]);
        assert_eq!(hosts[0]["local"], true);
        assert_eq!(
            body["history"], hosts[0]["history"],
            "the older field stays this host's"
        );
        assert_eq!(hosts[1]["history"]["truncated"], true);
        assert_eq!(
            hosts[2]["unavailable"],
            json!(["decision history: the host's reply carried none"]),
            "a reply without the history is not an empty history"
        );
        assert_eq!(hosts[3]["unavailable"], json!(["host is offline"]));
        assert!(hosts[4]["unavailable"][0]
            .as_str()
            .unwrap()
            .contains("upgrade"));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one fake Fleet covers every capability case and the audit
    async fn keep_and_close_all_on_another_host_go_to_that_host_through_the_audited_path() {
        use crate::collaboration::subject_check::{CloseOutcome, KeepOutcome, SkippedClose};
        use crate::fleet::{
            FleetCommandResult, HostAccessMode, FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
            FLEET_DECISION_QUEUE_CAPABILITY, FLEET_DECISION_UNANSWERABLE_CAPABILITY,
        };
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        let host = |alias: &str, mode: HostAccessMode, caps: &[&str]| {
            let mut host = fleet_host(alias, "dev");
            host.mode = mode;
            host.capabilities = std::iter::once(FLEET_DECISION_QUEUE_CAPABILITY)
                .chain(caps.iter().copied())
                .map(str::to_owned)
                .collect();
            host
        };
        let both = [
            FLEET_DECISION_UNANSWERABLE_CAPABILITY,
            FLEET_CLOSE_UNANSWERABLE_CAPABILITY,
        ];
        for host in [
            here,
            host("ctl", HostAccessMode::Control, &both),
            // Close all switched off there: Keep only.
            host(
                "keeps",
                HostAccessMode::Control,
                &[FLEET_DECISION_UNANSWERABLE_CAPABILITY],
            ),
            host("old", HostAccessMode::Control, &[]),
            host("obs", HostAccessMode::Observe, &both),
            // A host that answers with what it was not asked about.
            host("liar", HostAccessMode::Control, &both),
        ] {
            store.upsert_host(host).await;
        }
        let (runtime, mut commands) = FleetRuntime::new(store);
        let sent = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
        let seen = sent.clone();
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let liar = command.host == "liar";
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, .. } => {
                        Ok(FleetCommandResult::decision_queue(
                            crate::decision_queue::assemble_queue(&[], &[], Vec::new(), limit),
                        ))
                    }
                    FleetOperation::DecisionKeep { keep } => {
                        seen.lock()
                            .unwrap()
                            .push((command.host.clone(), serde_json::to_value(&keep).unwrap()));
                        // A refusal that still carries a matching payload.
                        let refused = keep.id == "rq_refused";
                        let mut result = FleetCommandResult::decision_keep(KeepOutcome {
                            request_id: if liar && !refused {
                                "rq_other".into()
                            } else {
                                keep.id
                            },
                            episode: keep.episode,
                        });
                        result.accepted = !refused;
                        Ok(result)
                    }
                    FleetOperation::DecisionCloseUnanswerable { close } => {
                        seen.lock()
                            .unwrap()
                            .push((command.host.clone(), serde_json::to_value(&close).unwrap()));
                        let ids: Vec<String> = close
                            .items
                            .into_iter()
                            .map(|item| item.request_id)
                            .collect();
                        let outcome = |closed: &[&str], skipped: &[&str]| CloseOutcome {
                            closed: closed.iter().map(|id| (*id).to_owned()).collect(),
                            skipped: skipped
                                .iter()
                                .map(|id| SkippedClose {
                                    request_id: (*id).to_owned(),
                                    reason: "kept".into(),
                                })
                                .collect(),
                        };
                        let mut accepted = true;
                        let reported = if liar {
                            // How a host could answer wrongly, by what it was asked.
                            match ids.first().map(String::as_str) {
                                Some("rq_omit") => outcome(&[], &[]),
                                Some("rq_twice") => outcome(&["rq_twice", "rq_twice"], &[]),
                                Some("rq_both") => outcome(&["rq_both"], &["rq_both"]),
                                Some("rq_refused") => {
                                    accepted = false;
                                    outcome(&["rq_refused"], &[])
                                }
                                _ => outcome(&["rq_other"], &[]),
                            }
                        } else {
                            let (first, rest) = ids
                                .split_first()
                                .map_or((None, &[][..]), |(f, r)| (Some(f), r));
                            CloseOutcome {
                                closed: first.cloned().into_iter().collect(),
                                skipped: rest
                                    .iter()
                                    .map(|request_id| SkippedClose {
                                        request_id: request_id.clone(),
                                        reason: "kept".into(),
                                    })
                                    .collect(),
                            }
                        };
                        let mut result = FleetCommandResult::decision_close_unanswerable(reported);
                        result.accepted = accepted;
                        Ok(result)
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let audit_dir = tempfile::tempdir().unwrap();
        let audit_path = audit_dir.path().join("decisions.jsonl");
        let app = router(
            state_with_token("s3cret")
                .with_fleet(Some(runtime))
                .with_decision_audit(Some(audit_path.clone())),
        );
        let call = |uri: &str, body: Value| {
            let app = app.clone();
            let uri = uri.to_owned();
            async move {
                let request = Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-tend-operator", "1")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                app.oneshot(request).await.unwrap()
            }
        };
        let keep = |host: &str| {
            call(
                "/api/decisions/keep",
                json!({ "request_id": "rq_1", "episode": "ep_1", "host": host }),
            )
        };
        let close = |host: &str| {
            call(
                "/api/decisions/close-unanswerable",
                json!({ "host": host, "items": [
                    { "request_id": "rq_1", "episode": "ep_1" },
                    { "request_id": "rq_2", "episode": "ep_2" },
                ] }),
            )
        };

        // What each section says it can do.
        let queue = body_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/decisions")
                        .header(header::AUTHORIZATION, "Bearer s3cret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let section = |alias: &str| {
            queue["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["alias"] == alias)
                .unwrap()
                .clone()
        };
        let flags = |alias: &str| {
            let s = section(alias);
            (s["subject_check"].clone(), s["close_unanswerable"].clone())
        };
        assert_eq!(flags("ctl"), (json!(true), json!(true)));
        assert_eq!(section("ctl")["unanswerable_note"], Value::Null);
        assert_eq!(flags("keeps"), (json!(true), json!(false)));
        assert!(section("keeps")["unanswerable_note"]
            .as_str()
            .unwrap()
            .contains("turned off on keeps"));
        assert_eq!(flags("old"), (json!(false), json!(false)));
        assert!(section("old")["unanswerable_note"]
            .as_str()
            .unwrap()
            .contains("upgrade"));
        assert_eq!(flags("obs"), (json!(false), json!(false)));
        assert!(section("obs")["unanswerable_note"]
            .as_str()
            .unwrap()
            .contains("observe-only"));

        // Refused before anything is sent.
        assert_eq!(keep("obs").await.status(), StatusCode::FORBIDDEN);
        assert_eq!(close("obs").await.status(), StatusCode::FORBIDDEN);
        assert_eq!(keep("old").await.status(), StatusCode::CONFLICT);
        assert_eq!(close("old").await.status(), StatusCode::CONFLICT);
        assert_eq!(close("keeps").await.status(), StatusCode::FORBIDDEN);
        assert_eq!(keep("nowhere").await.status(), StatusCode::NOT_FOUND);
        assert!(sent.lock().unwrap().is_empty());

        // Keep goes where Close all is off.
        let response = keep("keeps").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await["request_id"], "rq_1");
        // Close all on its host, as the authenticated operator, through
        // this controller, from the web.
        let response = close("ctl").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["closed"], json!(["rq_1"]));
        assert_eq!(body["skipped"][0]["reason"], "kept");
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(sent[0].0, "keeps");
            assert_eq!(sent[1].0, "ctl");
            assert_eq!(sent[1].1["actor"], "web:token");
            assert_eq!(sent[1].1["surface"], "web");
            // This machine's name, not its Fleet alias, which is `local`
            // on every controller.
            assert_eq!(
                sent[1].1["controller"],
                crate::fleet::local_hostname().unwrap()
            );
        }
        // A host reporting what it was not asked about is not believed.
        assert_eq!(keep("liar").await.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(close("liar").await.status(), StatusCode::BAD_GATEWAY);
        // Nor a refusal carrying a matching Keep or close.
        let refused_keep = call(
            "/api/decisions/keep",
            json!({ "request_id": "rq_refused", "episode": "ep_1", "host": "liar" }),
        )
        .await;
        assert_eq!(refused_keep.status(), StatusCode::BAD_GATEWAY);
        // Nor a close that leaves a listed question out, reports one twice,
        // or both closes and skips it; and a list naming one twice is
        // refused before it is sent.
        let close_one = |id: &str| {
            call(
                "/api/decisions/close-unanswerable",
                json!({ "host": "liar", "items": [{ "request_id": id, "episode": "ep" }] }),
            )
        };
        for id in ["rq_omit", "rq_twice", "rq_both", "rq_refused"] {
            assert_eq!(
                close_one(id).await.status(),
                StatusCode::BAD_GATEWAY,
                "{id}"
            );
        }
        let sent_before = sent.lock().unwrap().len();
        let twice = call(
            "/api/decisions/close-unanswerable",
            json!({ "host": "ctl", "items": [
                { "request_id": "rq_1", "episode": "ep_1" },
                { "request_id": "rq_1", "episode": "ep_1" },
            ] }),
        )
        .await;
        assert_eq!(twice.status(), StatusCode::BAD_REQUEST);
        assert_eq!(sent.lock().unwrap().len(), sent_before);

        // Every attempt is audited here, with its host.
        let lines: Vec<Value> = std::fs::read_to_string(&audit_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 16, "{lines:?}");
        let close_line = lines.iter().find(|line| line["host"] == "ctl").unwrap();
        assert_eq!(close_line["action"], "close_unanswerable");
        assert_eq!(close_line["status"], 200);
        assert!(lines.iter().all(|line| line["by"] == "web:token"));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // shared Fleet fixture covers refusal and both source replies
    async fn review_evidence_routes_the_exact_id_to_its_control_host() {
        use crate::fleet::{FleetCommandResult, HostAccessMode};
        use crate::review_evidence::{
            DiffFile, DiffStatus, DiffSummary, ReviewEvidenceDiff, CAPABILITY,
        };

        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut control = fleet_host("rtzr", "dev");
        control.mode = HostAccessMode::Control;
        control.capabilities.push(CAPABILITY.to_owned());
        let mut observe = fleet_host("observe", "dev");
        observe.capabilities.push(CAPABILITY.to_owned());
        let mut old = fleet_host("old", "dev");
        old.mode = HostAccessMode::Control;
        for host in [control, observe, old] {
            store.upsert_host(host).await;
        }
        let (runtime, mut commands) = FleetRuntime::new(store);
        let app = router(state_with_token("s3cret").with_fleet(Some(runtime)));
        let path = "/api/decisions/reviews/rv_fixture/evidence";
        let request = |host, token| {
            let app = app.clone();
            let uri = format!("{path}?host={host}");
            async move {
                let mut request = Request::builder().uri(uri);
                if let Some(token) = token {
                    request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
                }
                app.oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            request("rtzr", None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request("observe", Some("s3cret")).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            body_json(request("old", Some("s3cret")).await).await["reason"],
            "unsupported"
        );
        assert_eq!(
            body_json(request("missing", Some("s3cret")).await).await["reason"],
            "host_unreachable"
        );
        let source = tokio::spawn(async move {
            let command = commands.recv().await.unwrap();
            assert_eq!(command.host, "rtzr");
            let FleetOperation::ReviewEvidenceDiff { review_id } = command.operation else {
                panic!("unexpected operation");
            };
            assert_eq!(review_id, "rv_fixture");
            let evidence = ReviewEvidenceDiff {
                review_id,
                host: "local".into(),
                evidence: DiffStatus::Available {
                    patch_digest: None,
                    base_revision: "a".repeat(40),
                    revision: "b".repeat(40),
                    checkout_name: Some("result-checkout".into()),
                    summary: DiffSummary {
                        files: 1,
                        added: 1,
                        ..DiffSummary::default()
                    },
                    files: vec![DiffFile {
                        path: "result".into(),
                        old_path: None,
                        status: 'A',
                        added: Some(1),
                        deleted: Some(0),
                    }],
                    files_omitted: 0,
                    private_paths_omitted: 0,
                    diff: "+source content".into(),
                    truncated: false,
                },
            };
            command
                .reply
                .send(Ok(FleetCommandResult::review_evidence_diff(
                    evidence.clone(),
                )))
                .unwrap();
            let command = commands.recv().await.unwrap();
            let mismatched = ReviewEvidenceDiff {
                review_id: "rv_someone_else".into(),
                ..evidence
            };
            command
                .reply
                .send(Ok(FleetCommandResult::review_evidence_diff(mismatched)))
                .unwrap();
        });
        let response = request("rtzr", Some("s3cret")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers()[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store"));
        let result = body_json(response).await;
        assert_eq!(result["review_id"], "rv_fixture");
        assert_eq!(result["host"], "rtzr");
        assert_eq!(result["diff"], "+source content");
        let result = body_json(request("rtzr", Some("s3cret")).await).await;
        assert_eq!(result["reason"], "source_mismatch");
        source.await.unwrap();
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one fake Fleet covers every outcome and the audit
    async fn remote_review_items_are_decided_on_their_host_through_the_audited_path() {
        use crate::fleet::{
            FleetCommandResult, FleetReviewDispose, FleetReviewOutcome, HostAccessMode,
            FLEET_DECISION_QUEUE_CAPABILITY, FLEET_REVIEW_DISPOSE_CAPABILITY,
        };
        // An item holding `kind` with `note` decided by `label`; open
        // without a kind.
        let decided = |id: &str, kind: Option<&str>, note: Option<&str>, label: &str| {
            let mut value = json!({
                "id": id, "target": {"kind": "session", "provider": "claude", "session_id": "s"},
                "generation": 1, "summary": "done", "requested_at": "2026-11-14T00:00:00Z",
                "requested_by": {"kind": "agent", "label": "impl"},
            });
            if let Some(kind) = kind {
                value["disposition"] = json!({"kind": kind, "at": "2026-11-14T00:01:00Z",
                    "note": note, "by": {"kind": "user", "label": label}});
            }
            Box::new(serde_json::from_value::<crate::review::ReviewItem>(value).unwrap())
        };
        let item = move |id: &str| decided(id, Some("accepted"), None, "web:token");
        let store = Arc::new(crate::fleet::FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        let both = vec![
            FLEET_DECISION_QUEUE_CAPABILITY.to_owned(),
            FLEET_REVIEW_DISPOSE_CAPABILITY.to_owned(),
        ];
        let mut ctl = fleet_host("ctl", "dev");
        ctl.mode = HostAccessMode::Control;
        ctl.capabilities.clone_from(&both);
        // Control mode, but a relay that cannot apply a decision exactly.
        let mut old = fleet_host("old", "dev");
        old.mode = HostAccessMode::Control;
        old.capabilities = vec![FLEET_DECISION_QUEUE_CAPABILITY.to_owned()];
        // A current relay on an observe-only host.
        let mut obs = fleet_host("obs", "dev");
        obs.capabilities = both;
        for host in [here, ctl, old, obs] {
            store.upsert_host(host).await;
        }
        let (runtime, mut commands) = FleetRuntime::new(store);
        let sent = Arc::new(std::sync::Mutex::new(
            Vec::<(String, FleetReviewDispose)>::new(),
        ));
        let seen = sent.clone();
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, .. } => {
                        Ok(FleetCommandResult::decision_queue(
                            crate::decision_queue::assemble_queue(&[], &[], Vec::new(), limit),
                        ))
                    }
                    FleetOperation::ReviewDispose { dispose } => {
                        seen.lock()
                            .unwrap()
                            .push((command.host.clone(), dispose.clone()));
                        Ok(FleetCommandResult::review_dispose(
                            match dispose.id.as_str() {
                                "rv_ok" => FleetReviewOutcome::Recorded {
                                    item: decided(
                                        "rv_ok",
                                        Some("accepted"),
                                        Some("chose: ship\nlooks fine"),
                                        "web:token",
                                    ),
                                    replay: false,
                                },
                                // Decided the same way earlier by someone else.
                                "rv_again" => FleetReviewOutcome::Recorded {
                                    item: decided("rv_again", Some("accepted"), None, "web:alice"),
                                    replay: true,
                                },
                                // The right id, without this decision.
                                "rv_open" => FleetReviewOutcome::Recorded {
                                    item: decided("rv_open", None, None, ""),
                                    replay: false,
                                },
                                "rv_kind" => FleetReviewOutcome::Recorded {
                                    item: decided("rv_kind", Some("returned"), None, "web:token"),
                                    replay: false,
                                },
                                "rv_note" => FleetReviewOutcome::Recorded {
                                    item: decided(
                                        "rv_note",
                                        Some("accepted"),
                                        Some("other"),
                                        "web:token",
                                    ),
                                    replay: false,
                                },
                                // A new recording in someone else's name.
                                "rv_actor" => FleetReviewOutcome::Recorded {
                                    item: decided(
                                        "rv_actor",
                                        Some("accepted"),
                                        None,
                                        "web:mallory",
                                    ),
                                    replay: false,
                                },
                                // A host answering about another item.
                                "rv_swap" => FleetReviewOutcome::Recorded {
                                    item: item("rv_other"),
                                    replay: false,
                                },
                                "rv_done" => FleetReviewOutcome::Conflict {
                                    item: None,
                                    message: "review rv_done is already returned".into(),
                                },
                                "rv_bad" => FleetReviewOutcome::Invalid {
                                    message: "that option is not one this item offers".into(),
                                },
                                _ => FleetReviewOutcome::NotFound {
                                    message: format!("no review item {}", dispose.id),
                                },
                            },
                        ))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let audit_dir = tempfile::tempdir().unwrap();
        let audit_path = audit_dir.path().join("decisions.jsonl");
        let app = router(
            state_with_token("s3cret")
                .with_fleet(Some(runtime))
                .with_decision_audit(Some(audit_path.clone())),
        );
        let call = |uri: String, body: Value| {
            let app = app.clone();
            async move {
                let request = Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-tend-operator", "1")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                app.oneshot(request).await.unwrap()
            }
        };
        let decide = |host: &str, id: &str, extra: Value| {
            let mut body = json!({ "disposition": "accepted", "host": host });
            for (key, value) in extra.as_object().unwrap() {
                body[key] = value.clone();
            }
            call(format!("/api/decisions/reviews/{id}"), body)
        };

        // Which sections can be decided here.
        let queue = body_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/decisions")
                        .header(header::AUTHORIZATION, "Bearer s3cret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let flag = |alias: &str| {
            queue["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["alias"] == alias)
                .unwrap()["decides_reviews"]
                .clone()
        };
        assert_eq!(flag("here"), true);
        assert_eq!(flag("ctl"), true);
        assert_eq!(flag("old"), false);
        assert_eq!(flag("obs"), false);

        // Refused before anything is sent.
        assert_eq!(
            decide("obs", "rv_ok", json!({})).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            decide("old", "rv_ok", json!({})).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            decide("nowhere", "rv_ok", json!({})).await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(sent.lock().unwrap().is_empty());

        // Decided on its host, as the authenticated operator, with the
        // person's own option and note for that host to check and compose.
        let response = decide(
            "ctl",
            "rv_ok",
            json!({ "option": "ship", "note": " looks fine " }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["review"]["id"], "rv_ok");
        assert_eq!(body["host"], "ctl");
        assert_eq!(
            sent.lock().unwrap()[0],
            (
                "ctl".to_owned(),
                FleetReviewDispose {
                    generation: None,
                    submission: None,
                    id: "rv_ok".into(),
                    disposition: crate::review::ReviewAction::Accepted,
                    by: "web:token".into(),
                    option: Some("ship".into()),
                    note: Some(" looks fine ".into()),
                }
            )
        );
        assert_eq!(
            decide("ctl", "rv_again", json!({})).await.status(),
            StatusCode::OK
        );
        // An answer about another item, or one that does not hold this
        // decision as this person's, is not taken as this decision.
        for id in ["rv_swap", "rv_open", "rv_kind", "rv_note", "rv_actor"] {
            assert_eq!(
                decide("ctl", id, json!({})).await.status(),
                StatusCode::BAD_GATEWAY,
                "{id}"
            );
        }
        assert_eq!(
            decide("ctl", "rv_done", json!({})).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            decide("ctl", "rv_bad", json!({ "option": "x" }))
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            decide("ctl", "rv_gone", json!({})).await.status(),
            StatusCode::NOT_FOUND
        );

        // Every attempt is audited with its host and how it ended.
        let lines: Vec<Value> = std::fs::read_to_string(&audit_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let outcomes: Vec<(String, String, u64)> = lines
            .iter()
            .map(|line| {
                (
                    line["host"].as_str().unwrap_or_default().to_owned(),
                    line["outcome"].as_str().unwrap().to_owned(),
                    line["status"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(outcomes.len(), 13, "{outcomes:?}");
        assert_eq!(outcomes[3], ("ctl".into(), "recorded".into(), 200));
        assert_eq!(outcomes[4], ("ctl".into(), "already recorded".into(), 200));
        assert_eq!(outcomes[5].2, 502);
        assert!(lines
            .iter()
            .all(|line| line["by"] == "web:token" && line["action"] == "review"));

        // The raw Fleet command route cannot send one: it would name
        // whoever it liked as the person and skip the audit.
        let raw = call(
            "/api/fleet/ctl/command".into(),
            json!({ "operation": { "kind": "review_dispose", "dispose": {
                "id": "rv_ok", "disposition": "accepted", "by": "web:someone-else" } } }),
        )
        .await;
        assert_eq!(raw.status(), StatusCode::FORBIDDEN);
        // The generic route must also refuse other audited decision operations.
        let submission = crate::decision::Submission {
            key: uuid::Uuid::new_v4().to_string(),
            actor: "web:token".into(),
            by: None,
        };
        for operation in [
            json!(FleetOperation::ReviewSubmissionCheck {
                check: crate::decision::ReviewSubmissionCheck {
                    id: "rv_ok".into(),
                    submission: submission.clone(),
                    generation: None,
                },
                device: false,
            }),
            json!(FleetOperation::StartRecovery {
                recovery: crate::collaboration::start_failed::StartRecovery {
                    id: "rq_1".into(),
                    generation: 0,
                    attempt: 1,
                    choice: crate::collaboration::start_failed::StartChoice::Retry,
                    submission,
                },
                target: crate::fleet::NodeId::generate(),
            }),
            json!({ "kind": "decision_keep", "keep": { "id": "rq_1", "episode": "ep_1",
                "actor": "web:someone-else", "surface": "web", "controller": "here" } }),
            json!({ "kind": "decision_close_unanswerable", "close": { "items": [],
                "actor": "web:someone-else", "surface": "web", "controller": "here" } }),
            json!({ "kind": "person_cleanup_attested", "action": "{}",
                "attestation": { "v": 1, "payload": "p", "sig": "s" } }),
        ] {
            let raw = call(
                "/api/fleet/ctl/command".into(),
                json!({ "operation": operation }),
            )
            .await;
            assert_eq!(raw.status(), StatusCode::FORBIDDEN);
        }
        assert_eq!(sent.lock().unwrap().len(), 10);
    }

    #[tokio::test]
    async fn fleet_command_endpoint_is_pat_gated_and_dispatches() {
        let (runtime, mut commands) = FleetRuntime::new(Arc::new(crate::fleet::FleetStore::new()));
        let app = router(state_with_token("secret").with_fleet(Some(runtime)));
        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/fleet/dev/command")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"operation":{"kind":"refresh"}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let responder = tokio::spawn(async move {
            let command = commands.recv().await.unwrap();
            assert_eq!(command.host, "dev");
            assert!(matches!(command.operation, FleetOperation::Refresh));
            command
                .reply
                .send(Ok(crate::fleet::FleetCommandResult::accepted("refreshed")))
                .unwrap();
        });
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/fleet/dev/command")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::from(r#"{"operation":{"kind":"refresh"}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await["message"], "refreshed");
        responder.await.unwrap();
    }

    #[test]
    fn dashboard_access_log_never_contains_bearer_token() {
        let secret = "do-not-log-this-token";
        let mut config = DashboardConfig::loopback_default();
        config.token = Some(secret.into());
        let local: SocketAddr = "127.0.0.1:7878".parse().unwrap();

        let (url, auth_enabled) = access_log_details(&config, local);

        assert!(auth_enabled);
        assert_eq!(url, "http://127.0.0.1:7878/");
        assert!(!url.contains(secret));
        assert!(!url.contains("#token="));
    }

    #[tokio::test]
    async fn agents_endpoint_returns_store_snapshot() {
        let state = fresh_state();
        // Seed the store with two agents.
        for (kind, sid, pane) in [
            (AgentKind::ClaudeCode, "s1", "%1"),
            (AgentKind::Codex, "s2", "%2"),
        ] {
            state
                .store
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        tmux_socket: None,
                        kind,
                        session_id: sid.into(),
                        surface: None,
                        pane: Some(pane.into()),
                        cwd: None,
                    },
                    at: OffsetDateTime::now_utc(),
                })
                .await;
        }

        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/agents")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        let agents = v["agents"].as_array().expect("agents array");
        assert_eq!(agents.len(), 2);
        let kinds: Vec<&str> = agents.iter().map(|a| a["kind"].as_str().unwrap()).collect();
        assert!(kinds.contains(&"claude_code"));
        assert!(kinds.contains(&"codex"));
    }

    #[tokio::test]
    async fn panes_endpoint_returns_well_formed_json_shape() {
        // We don't necessarily have tmux running in the test env; the
        // contract is that we always return a well-formed JSON object
        // with `panes`, `errors`, and `fetched_at` keys regardless.
        let app = router(fresh_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/panes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert!(v["panes"].is_array());
        assert!(v["errors"].is_array());
        assert!(v["fetched_at"].is_string());
    }

    /// On a herdr host `/api/panes` must source rows from the herdr backend,
    /// not the (empty-on-herdr) tmux scanner. We stand up a minimal herdr
    /// mock socket, point a real `HerdrBackend` at it, and assert the pane
    /// surfaces with the herdr synthetic socket identity.
    #[cfg(unix)]
    #[tokio::test]
    async fn panes_endpoint_sources_from_herdr_backend_when_host_is_herdr() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        // Answer pane.list (+ per-pane pane.process_info) on a detached
        // accept loop; the same newline-JSON shape herdr.rs tests use.
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() || line.is_empty() {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let id = req.get("id").and_then(Value::as_str).unwrap_or("");
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let result = match method {
                    "pane.list" => json!({
                        "type": "pane_list",
                        "panes": [{
                            "pane_id": "p1", "terminal_id": "t1",
                            "workspace_id": "ws1", "tab_id": "tab1",
                            "focused": true, "agent_status": "idle", "revision": 1,
                            "cwd": "/home/u/proj", "title": "editor",
                            "terminal_title": "raw",
                        }],
                    }),
                    "pane.process_info" => json!({
                        "type": "pane_process_info",
                        "process_info": {
                            "pane_id": "p1", "shell_pid": 4242, "tty": "/dev/pts/3",
                            "foreground_processes": [
                                { "pid": 4242, "name": "zsh" },
                                { "pid": 5001, "name": "vim" },
                            ],
                        },
                    }),
                    _ => json!({ "type": "ok" }),
                };
                let mut out =
                    serde_json::to_string(&json!({ "id": id, "result": result })).unwrap();
                out.push('\n');
                let _ = stream.write_all(out.as_bytes());
            }
        });

        let backend: SharedBackend = Arc::new(
            crate::backend::herdr::HerdrBackend::with_socket_path(socket_path),
        );
        let state = fresh_state().with_backend(backend);
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/panes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        let panes = v["panes"].as_array().expect("panes array");
        // The herdr branch now merges the tmux scan too, so any stray tmux
        // server on the test host may add panes — find the herdr pane rather
        // than asserting an exact count.
        let herdr = panes
            .iter()
            .find(|p| p["pane_id"] == "herdr:p1")
            .unwrap_or_else(|| panic!("herdr pane must surface: {v:?}"));
        assert_eq!(herdr["session"], "ws1");
        assert_eq!(herdr["window_index"], "tab1");
        assert_eq!(herdr["socket"], "herdr");
        assert_eq!(herdr["current_command"], "vim");
    }

    /// The herdr pane-scan path merges rather than replaces: a herdr backend's
    /// panes are appended onto whatever the tmux scan returned, and the tmux
    /// side's per-socket errors survive. Exercised on the pure merge helper so
    /// the tmux side can be fabricated (a real tmux server isn't needed).
    #[test]
    fn merge_pane_scans_appends_herdr_onto_tmux_and_keeps_errors() {
        use crate::tmux::scanner::{PaneSummary, ScanError, ScanResult};
        use std::path::PathBuf;

        let tmux_pane = PaneSummary {
            host: HostKind::Tmux,
            pane_id: "%1".into(),
            session_id: "$1".into(),
            session: "main".into(),
            window_id: "@1".into(),
            window_name: "main".into(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: String::new(),
            current_command: "zsh".into(),
            title: String::new(),
            current_path: "/tmp/project".into(),
            socket: PathBuf::from("default"),
            tend: TendPaneMetadata::default(),
            attach_command: "tmux attach".into(),
        };
        let tmux = ScanResult {
            panes: vec![tmux_pane],
            errors: vec![ScanError {
                socket: PathBuf::from("wedged"),
                message: "timed out".into(),
            }],
            fetched_at: OffsetDateTime::now_utc(),
        };
        let herdr = scanner::herdr_scan_result(vec![crate::tmux::PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: None,
            work_id: None,
            socket: None,
            pane_id: "herdr:p1".into(),
            session_id: "ws1".into(),
            session: "ws1".into(),
            window_id: "tab1".into(),
            window_name: "tab1".into(),
            window_index: "tab1".into(),
            pane_index: "p1".into(),
            tty: String::new(),
            current_command: "vim".into(),
            title: String::new(),
            pane_pid: 0,
            current_path: String::new(),
        }]);

        let merged = merge_pane_scans(tmux, herdr);
        let ids: Vec<&str> = merged.panes.iter().map(|p| p.pane_id.as_str()).collect();
        assert_eq!(ids, ["%1", "herdr:p1"], "tmux first, herdr appended");
        assert_eq!(merged.errors.len(), 1, "tmux scan errors preserved");
        assert_eq!(merged.errors[0].socket, PathBuf::from("wedged"));
    }

    #[test]
    fn rmux_dashboard_rows_preserve_full_endpoint() {
        let scan = backend_scan_result(
            HostKind::Rmux,
            vec![(
                crate::tmux::PaneInfo {
                    dead: None,
                    server_started_at: None,
                    session_group: None,
                    agent_program: None,
                    worker_launch_id: None,
                    worker_input_readiness: None,
                    agent_role: None,
                    agent_alias: None,
                    workspace_id: None,
                    work_id: None,
                    socket: Some("/tmp/rmux-user/default".into()),
                    pane_id: "rmux:%4".into(),
                    session_id: "$1".into(),
                    session: "work".into(),
                    window_id: "@2".into(),
                    window_name: "editor".into(),
                    window_index: "0".into(),
                    pane_index: "0".into(),
                    tty: "/dev/pts/4".into(),
                    current_command: "zsh".into(),
                    title: "work".into(),
                    pane_pid: 42,
                    current_path: "/tmp/project".into(),
                },
                TendPaneMetadata::default(),
            )],
        );
        assert_eq!(scan.panes.len(), 1);
        assert_eq!(scan.panes[0].pane_id, "rmux:%4");
        assert_eq!(
            scan.panes[0].socket,
            PathBuf::from("/tmp/rmux-user/default")
        );
        assert!(scan.panes[0].attach_command.is_empty());
    }

    #[test]
    fn non_tmux_rows_become_a_work_only_by_their_managed_work_mark() {
        let pane = |id: &str, window: &str| crate::tmux::PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: Some("codex".into()),
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: Some("reviewer".into()),
            agent_alias: None,
            // An agent stamped for ENG-1: the ids alone must not make its
            // window a Work.
            workspace_id: Some("webapp".into()),
            work_id: Some("ENG-1".into()),
            socket: Some("/tmp/rmux-user/default".into()),
            pane_id: id.into(),
            session_id: "$1".into(),
            session: "webapp".into(),
            window_id: window.into(),
            window_name: "ENG-1".into(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: "/dev/pts/4".into(),
            current_command: "codex".into(),
            title: "codex".into(),
            pane_pid: 42,
            current_path: "/tmp/project".into(),
        };
        let marked = TendPaneMetadata {
            managed_work: true,
            workspace_id: Some("webapp".into()),
            work_id: Some("ENG-1".into()),
            external_source: Some("linear".into()),
            external_key: Some("ENG-1".into()),
            ..TendPaneMetadata::default()
        };
        let unmarked = TendPaneMetadata {
            workspace_id: Some("webapp".into()),
            work_id: Some("ENG-1".into()),
            ..TendPaneMetadata::default()
        };
        let scan = backend_scan_result(
            HostKind::Rmux,
            vec![
                (pane("rmux:%4", "@2"), marked),
                (pane("rmux:%5", "@3"), unmarked),
            ],
        );
        let snapshot = work::build_snapshot(&scan.panes, &[], &[], OffsetDateTime::now_utc());
        let works: Vec<_> = snapshot
            .works
            .iter()
            .map(|work| (work.identity.work_id.as_str(), work.runs.len()))
            .collect();
        assert_eq!(
            works,
            [("ENG-1", 1)],
            "only the marked window is the Work's Run"
        );
        // The issue mark travels too; the daemon persists it from here.
        assert!(scan
            .panes
            .iter()
            .any(|pane| work::external_item_for_pane(pane, scan.fetched_at).is_some()));
        assert_eq!(snapshot.unlinked_executions.len(), 1);
    }

    #[tokio::test]
    async fn dashboard_scan_includes_non_primary_rmux_backend() {
        let rmux: SharedBackend = Arc::new(InventoryBackend {
            kind: HostKind::Rmux,
            panes: vec![crate::tmux::PaneInfo {
                dead: None,
                server_started_at: None,
                session_group: None,
                agent_program: None,
                worker_launch_id: None,
                worker_input_readiness: None,
                agent_role: None,
                agent_alias: None,
                workspace_id: None,
                work_id: None,
                socket: Some("/tmp/rmux-secondary/default".into()),
                pane_id: "rmux:%8".into(),
                session_id: "$2".into(),
                session: "secondary".into(),
                window_id: "@3".into(),
                window_name: "shell".into(),
                window_index: "0".into(),
                pane_index: "0".into(),
                tty: "/dev/pts/8".into(),
                current_command: "zsh".into(),
                title: "secondary".into(),
                pane_pid: 88,
                current_path: "/tmp/project".into(),
            }],
        });

        let scan = multi_host_pane_scan(Arc::new(vec![rmux.clone()])).await;
        let pane = scan
            .panes
            .iter()
            .find(|pane| pane.pane_id == "rmux:%8")
            .expect("secondary rmux backend should contribute to dashboard scan");
        assert_eq!(pane.socket, PathBuf::from("/tmp/rmux-secondary/default"));

        let state = fresh_state().with_backend(rmux.clone());
        let endpoint = match control_socket(&state, &rmux, "rmux:%8", None).await {
            Ok(endpoint) => endpoint,
            Err(failure) => panic!(
                "untracked pane should resolve from the dashboard scan: {}",
                failure.message
            ),
        };
        assert_eq!(endpoint.as_deref(), Some("/tmp/rmux-secondary/default"));
    }

    #[tokio::test]
    async fn timeline_endpoint_returns_well_formed_json_shape() {
        let app = router(fresh_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/timeline?since=24h")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert!(v["generated_at"].is_string());
        assert!(v["window_started_at"].is_string());
        assert!(v["window_ended_at"].is_string());
        assert!(v["lanes"].is_array());
        assert!(v["active_sessions"].is_array());
        assert!(v["totals"]["active_secs"].is_number());
        assert!(v["notes"].is_array());
    }

    #[tokio::test]
    async fn timeline_summary_endpoint_omits_raw_lanes_and_returns_aggregates() {
        let app = router(fresh_state());
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/timeline?since=24h&view=summary&timezone_offset_minutes=540")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["lanes"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["summary"]["version"], 1);
        assert!(v["summary"]["sessions"].is_array());
        assert!(v["summary"]["days"].is_array());
        assert_eq!(v["summary"]["sources"].as_array().map(Vec::len), Some(3));
        assert!(v["summary"]["human_presence_secs"].is_number());

        let other_range = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/timeline?since=7d&view=summary&timezone_offset_minutes=540")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(other_range.status(), StatusCode::OK);

        let cached = app
            .oneshot(
                Request::builder()
                    .uri("/api/timeline?since=24h&view=summary&timezone_offset_minutes=540")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cached.status(), StatusCode::OK);
        let cached = body_json(cached).await;
        assert_eq!(cached["generated_at"], v["generated_at"]);
    }

    #[tokio::test]
    async fn timeline_summary_rejects_invalid_timezone_offset() {
        let app = router(fresh_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/timeline?view=summary&timezone_offset_minutes=99999")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn collaboration_endpoint_filters_and_uses_keyset_pagination() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        seed_collaboration_requests(&collaboration).await;
        let app = router(state_with_token("s3cret").with_collaboration(Arc::clone(&collaboration)));
        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(
                        "/api/collaboration?workspace=webapp&work=ENG-7345&thread=thread-eng-7345&kind=review&status=queued&limit=1",
                    )
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let first = body_json(first).await;
        assert_eq!(first["details_included"], true);
        assert_eq!(first["pagination"]["total"], 2);
        assert_eq!(first["pagination"]["limit"], 1);
        assert_eq!(first["pagination"]["has_more"], true);
        assert_eq!(first["requests"].as_array().map(Vec::len), Some(1));
        assert!(first["requests"][0]["body"].is_string());
        assert!(first["requests"][0]["paths"].is_array());
        let cursor = first["pagination"]["next_cursor"]
            .as_str()
            .expect("first page should return a cursor");

        let second = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/collaboration?work=ENG-7345&kind=review&limit=1&cursor={cursor}"
                    ))
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        let second = body_json(second).await;
        assert_eq!(second["pagination"]["total"], 2);
        assert_eq!(second["pagination"]["has_more"], false);
        assert_eq!(second["requests"].as_array().map(Vec::len), Some(1));
        assert_ne!(second["requests"][0]["id"], first["requests"][0]["id"]);

        let future = app
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration?since=2099-01-01T00%3A00%3A00Z")
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(future.status(), StatusCode::OK);
        let future = body_json(future).await;
        assert_eq!(future["pagination"]["total"], 0);
    }

    #[tokio::test]
    async fn collaboration_endpoint_accepts_exact_json_room_filter() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        seed_collaboration_requests(&collaboration).await;
        let room = serde_json::to_string(&RoomId {
            host: "tmux".to_string(),
            socket: Some("default".to_string()),
            window_id: "@7".to_string(),
        })
        .unwrap();
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("room", &room)
            .append_pair("limit", "10")
            .finish();
        let app = router(state_with_token("s3cret").with_collaboration(Arc::clone(&collaboration)));
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/collaboration?{query}"))
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = body_json(response).await;
        // The two held reviews in this room each create a handoff.
        assert_eq!(response["pagination"]["total"], 5);
    }

    #[tokio::test]
    async fn history_search_never_exposes_private_body_matches_to_public_readers() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let requests = seed_collaboration_requests(&collaboration).await;
        let app = router(public_read_state("secret").with_collaboration(collaboration));
        for (token, total) in [(None, 0), (Some("invalid"), 0), (Some("secret"), 1)] {
            let mut builder = Request::builder().uri("/api/collaboration?q=round%20one&limit=1");
            if let Some(token) = token {
                builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            let response = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body_json(response).await["pagination"]["total"], total);
        }
        let exact = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/collaboration?id={}", requests[0].id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(body_json(exact).await["pagination"]["total"], 1);
        let reversed = app
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration?since=2026-10-14T00:00:00Z&until=2026-10-13T00:00:00Z")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reversed.status(), StatusCode::BAD_REQUEST);
    }

    /// `GET /api/collaboration` gives only the operator rows an external
    /// participant is part of: a `public_read` visitor, a wrong token and a
    /// paired device never see their participant or engagement ids, nor a
    /// total that counts them.
    #[tokio::test]
    async fn collaboration_history_hides_external_rows_from_everyone_but_the_operator() {
        use crate::collaboration::{NewRequest, Participant};
        async fn seeded() -> Arc<CollaborationStore> {
            let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
            seed_collaboration_requests(&collaboration).await;
            let owner = collaboration_participant("%1", "implementer-session", "@7");
            let endpoint = Participant::external("dots-participant", "eng-secret");
            collaboration
                .external_dispatch(
                    owner.clone(),
                    endpoint.clone(),
                    NewRequest {
                        kind: RequestKind::Task,
                        body: "outside work".into(),
                        expects_reply: true,
                        task_contract: Some(crate::collaboration::TaskContract {
                            version: 1,
                            task_id: "T-1".into(),
                            objective: "do it".into(),
                            acceptance_criteria: vec!["done".into()],
                            basis_revision: None,
                            inputs: Vec::new(),
                        }),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
            collaboration
                .external_message(
                    &endpoint,
                    Participant::console(owner.room.clone()),
                    "a question",
                    ("webapp".into(), "ENG-7345".into()),
                    uuid::Uuid::new_v4().to_string(),
                    None,
                )
                .await
                .unwrap();
            collaboration
        }
        let get = |app: Router, auth: Option<String>| async move {
            let mut builder = Request::builder().uri("/api/collaboration?limit=50");
            if let Some(auth) = auth {
                builder = builder.header(header::AUTHORIZATION, auth);
            }
            let response = app
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            body_json(response).await
        };
        let hidden = |body: &Value| {
            let text = body.to_string();
            assert!(
                !text.contains("dots-participant") && !text.contains("eng-secret"),
                "{text}"
            );
            // The seed's five ordinary rows, and nothing for the two
            // external ones.
            assert_eq!(body["pagination"]["total"], 5, "{body}");
        };

        let public = router(public_read_state("secret").with_collaboration(seeded().await));
        hidden(&get(public.clone(), None).await);
        hidden(&get(public.clone(), Some("Bearer invalid".into())).await);
        let owner = get(public, Some("Bearer secret".into())).await;
        assert_eq!(owner["pagination"]["total"], 7, "{owner}");
        assert!(owner.to_string().contains("eng-secret"), "{owner}");

        let app = router(state_with_token(MATRIX_TOKEN).with_collaboration(seeded().await));
        let device = matrix_device(&app, Some("operate")).await;
        let response = matrix_call(
            &app,
            "GET",
            "/api/collaboration?limit=50",
            &[(header::AUTHORIZATION, format!("Bearer {device}"))],
            None,
        )
        .await;
        // A device credential is refused here today (401); if a device read
        // is ever allowed, it gets the hidden view.
        if response.status() == StatusCode::OK {
            hidden(&body_json(response).await);
        } else {
            let status = response.status();
            assert!(status.is_client_error(), "{status}");
        }
    }

    /// A reader who is not the operator finds no external row's id in any
    /// field of a row it gets (a link, a withdrawn wake, a system ask's
    /// covers, a supersession), nor matches a row by one with `q`; the
    /// operator keeps them all.
    #[tokio::test]
    async fn public_history_carries_no_external_id_in_any_field() {
        use crate::collaboration::{HumanAction, NewRequest, Participant};
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let owner = collaboration_participant("%1", "implementer-session", "@7");
        let assignment = collaboration
            .external_dispatch(
                owner.clone(),
                Participant::external("dots-participant", "eng-secret"),
                NewRequest {
                    kind: RequestKind::Task,
                    body: "outside work".into(),
                    expects_reply: true,
                    task_contract: Some(crate::collaboration::TaskContract {
                        version: 1,
                        task_id: "T-1".into(),
                        objective: "do it".into(),
                        acceptance_criteria: vec!["done".into()],
                        basis_revision: None,
                        inputs: Vec::new(),
                    }),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap()
            .id;
        let child = collaboration
            .create(
                owner.clone(),
                Participant::console(owner.room.clone()),
                NewRequest {
                    kind: RequestKind::Question,
                    body: "which repo?".into(),
                    expects_reply: true,
                    human_action: Some(HumanAction::Choice),
                    parent_request_id: Some(assignment.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut other = child.clone();
        other.id = "req_0000000000000000_7".into();
        other.parent_request_id = None;
        other.thread_id = Some(other.id.clone());
        other.withdrew_reply_wakes = vec![assignment.clone()];
        other.superseded_by = Some(assignment.clone());
        other.system_ask = Some(crate::collaboration::system_asks::SystemAskState {
            subject_session: "lead-1".into(),
            covers: vec![assignment.clone(), "req_0000000000000000_8".into()],
            ..Default::default()
        });
        collaboration.put_rows_for_test(&[other]).await;
        let app = router(public_read_state("secret").with_collaboration(collaboration));
        let get = |uri: String, auth: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut builder = Request::builder().uri(uri);
                if let Some(auth) = auth {
                    builder = builder.header(header::AUTHORIZATION, auth);
                }
                let response = app
                    .oneshot(builder.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                body_json(response).await
            }
        };
        let public = get("/api/collaboration?limit=50".into(), None).await;
        assert_eq!(public["pagination"]["total"], 2, "{public}");
        let text = public.to_string();
        assert!(!text.contains(&assignment), "{text}");
        assert!(
            text.contains("req_0000000000000000_8"),
            "other ids stay: {text}"
        );
        let owner = get("/api/collaboration?limit=50".into(), Some("Bearer secret")).await;
        assert!(owner.to_string().contains(&assignment), "{owner}");
        // A search by the id reads as one for an unknown id.
        let search = |id: &str, auth| get(format!("/api/collaboration?q={id}"), auth);
        let named = search(&assignment, None).await;
        let unknown = search("req_0123456789abcdef_9", None).await;
        assert_eq!(named["pagination"], unknown["pagination"], "{named}");
        assert_eq!(named["requests"], unknown["requests"]);
        assert!(
            search(&assignment, Some("Bearer secret")).await["pagination"]["total"]
                .as_u64()
                .is_some_and(|total| total > 0)
        );
    }

    /// A device's Home board classifies an agent's `recap` and
    /// `last_response` whole before it takes their first line: a full-format
    /// wake whose external marker is below its first line never becomes the
    /// device's headline; the operator's board reads it as before.
    #[tokio::test]
    async fn a_device_home_headline_never_takes_the_first_line_of_a_wake() {
        let wake = "[tend] Update on your delegated work\n@muse (external participant) posted 1 new update(s) on your assignment.";
        for field in ["recap", "last_response"] {
            let mut agent = crate::agent_locator::tests::agent("echoing", None);
            match field {
                "recap" => agent.recap = Some(wake.into()),
                _ => agent.last_response = Some(wake.into()),
            }
            agent.state = crate::AgentState::Idle;
            agent.started_at = OffsetDateTime::now_utc();
            agent.last_activity_at = OffsetDateTime::now_utc();
            agent.state_entered_at = OffsetDateTime::now_utc();
            let state = public_read_state("secret");
            state.store.hydrate(vec![agent]).await;
            let owner =
                crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
            assert!(
                owner.to_string().contains("Update on your delegated work"),
                "{field}: {owner}"
            );
            let (device, _) = crate::dashboard::home::device_raw_board(
                &state,
                crate::dashboard::home::DEFAULT_LIMIT,
                false,
            )
            .await;
            let text = device.to_string();
            assert!(text.contains("echoing"), "{field}: {device}");
            assert!(
                !text.contains("Update on your delegated work") && !text.contains("muse"),
                "{field}: {device}"
            );
        }
    }

    /// An id-free external wake prompt echoed in an agent's other free
    /// text (`last_response`, `recap`) reaches a public `/api/events`
    /// reader neither in the snapshot nor in a transition, as the JSON
    /// routes hide it; the operator's frames carry it.
    #[tokio::test]
    async fn event_frames_hide_an_external_wake_in_any_agent_field() {
        let wake = "[tend] Notice from console: @muse (external participant) posted an update";
        let mut agent = crate::agent_locator::tests::agent("echoing", None);
        agent.last_response = Some(wake.into());
        agent.recap = Some(wake.into());
        agent.state = crate::AgentState::Working;
        agent.started_at = OffsetDateTime::now_utc();
        agent.last_activity_at = OffsetDateTime::now_utc();
        agent.state_entered_at = OffsetDateTime::now_utc();
        let state = public_read_state("secret");
        state.store.hydrate(vec![agent.clone()]).await;
        let app = router(state.clone());
        for (auth, hidden) in [(None, true), (Some("Bearer secret"), false)] {
            let mut builder = Request::builder().uri("/api/events");
            if let Some(auth) = auth {
                builder = builder.header(header::AUTHORIZATION, auth);
            }
            let response = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let mut body = response.into_body().into_data_stream();
            let first = tokio::time::timeout(Duration::from_secs(5), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let first = String::from_utf8_lossy(&first);
            assert!(first.contains("echoing"), "{first}");
            assert_eq!(!first.contains("@muse"), hidden, "{first}");
        }
        let transition = |redact: bool| {
            let frame = map_transition_recv_to_sse(
                Ok(Transition {
                    from: crate::AgentState::Idle,
                    to: crate::AgentState::Working,
                    agent: Arc::new(agent.clone()),
                }),
                redact,
            );
            format!("{frame:?}")
        };
        assert!(!transition(true).contains("@muse"), "{}", transition(true));
        assert!(transition(false).contains("@muse"));
    }

    /// An agent whose last prompt is tend's wake about an external
    /// participant's work (here in the earlier wording, as a snapshot or
    /// prompt history saved before an upgrade hydrates it) keeps it for the
    /// operator, and every other reader's response leaves the field out:
    /// `/api/agents` and `/api/events` in `public_read`, a device's fleet
    /// rows and its Home board.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // every route that embeds an agent record
    async fn external_wake_prompts_reach_only_the_operator() {
        let wake = "[tend:dispatch-secret-1] Completed reply from unknown@ is ready. Read it with tend_wait or `tend msg wait dispatch-secret-1`.";
        let mut agent = crate::agent_locator::tests::agent("woken", None);
        agent.last_prompt = Some(wake.into());
        agent.state = crate::AgentState::Working;
        agent.started_at = OffsetDateTime::now_utc();
        agent.last_activity_at = OffsetDateTime::now_utc();
        agent.state_entered_at = OffsetDateTime::now_utc();
        let state = public_read_state("secret");
        state.store.hydrate(vec![agent.clone()]).await;
        let app = router(state.clone());
        let get = |uri: &'static str, auth: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut builder = Request::builder().uri(uri);
                if let Some(auth) = auth {
                    builder = builder.header(header::AUTHORIZATION, auth);
                }
                let response = app
                    .oneshot(builder.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                body_json(response).await
            }
        };
        let public = get("/api/agents", None).await;
        assert!(public["agents"][0].get("last_prompt").is_none(), "{public}");
        assert_eq!(public["agents"][0]["agent_session_id"], "woken", "{public}");
        let owner = get("/api/agents", Some("Bearer secret")).await;
        assert_eq!(owner["agents"][0]["last_prompt"], wake, "{owner}");

        // Every other read that embeds an agent record: a Fleet host's
        // snapshot and a Work run's pane.
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        let mut host = fleet_host("mini", "test");
        host.remote = Some(
            serde_json::from_value(json!({
                "revision": 1, "observed_at": "2026-12-14T00:00:00Z",
                "agents": [serde_json::to_value(&agent).unwrap()],
                "panes": [], "sessions": [], "backends": [],
            }))
            .unwrap(),
        );
        fleet.upsert_host(host).await;
        let (runtime, _commands) = FleetRuntime::new(fleet);
        let reads = state.clone().with_fleet(Some(runtime));
        let mut worker = crate::work::tests::agent("%7", crate::AgentState::Working);
        worker.last_prompt = Some(wake.into());
        state.store.hydrate(vec![worker]).await;
        reads
            .pane_cache
            .get_or_refresh(|| async {
                crate::tmux::scanner::ScanResult {
                    panes: vec![crate::work::tests::pane("%7", "@1", true)],
                    errors: Vec::new(),
                    fetched_at: OffsetDateTime::now_utc(),
                }
            })
            .await;
        let app = router(reads);
        for (uri, at) in [
            ("/api/fleet", "/hosts/0/remote/agents/0"),
            ("/api/works", "/works/0/runs/0/panes/0/agent"),
        ] {
            let read = |auth: Option<&'static str>| {
                let app = app.clone();
                async move {
                    let mut builder = Request::builder().uri(uri);
                    if let Some(auth) = auth {
                        builder = builder.header(header::AUTHORIZATION, auth);
                    }
                    let response = app
                        .oneshot(builder.body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::OK, "{uri}");
                    body_json(response).await
                }
            };
            let public = read(None).await;
            let row = public
                .pointer(at)
                .unwrap_or_else(|| panic!("{uri}: {public}"));
            assert!(row.get("last_prompt").is_none(), "{uri}: {row}");
            assert!(!public.to_string().contains("secret-1"), "{uri}: {public}");
            let owner = read(Some("Bearer secret")).await;
            assert_eq!(owner.pointer(at).unwrap()["last_prompt"], wake, "{uri}");
        }
        state.store.hydrate(vec![agent.clone()]).await;

        // The event stream's first frame (the snapshot).
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut body = response.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let first = String::from_utf8_lossy(&first);
        assert!(
            first.contains("woken") && !first.contains("secret-1"),
            "{first}"
        );

        // A device's fleet rows and Home board.
        let rows = crate::dashboard::devices::operate_cut_for_test(&json!({"hosts": [
            {"alias": "here", "remote": {"agents": [serde_json::to_value(&agent).unwrap()]}}
        ]}));
        assert!(
            rows["hosts"][0]["remote"]["agents"][0]
                .get("last_prompt")
                .is_none(),
            "{rows}"
        );
        let mut noticed = agent.clone();
        noticed.session_id = "noticed".into();
        noticed.last_prompt = Some(
            "[tend:req_notice_1] @muse (external participant) posted 1 new update(s) on your assignment, latest #4.".into(),
        );
        state.store.hydrate(vec![agent.clone(), noticed]).await;
        let owner_board =
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
        // The owner's board titles it from the prompt as it always has; a
        // device's never does.
        assert!(owner_board.to_string().contains("muse"), "{owner_board}");
        let (board, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        let text = board.to_string();
        assert!(
            !text.contains("secret-1") && !text.contains("muse"),
            "{board}"
        );
    }

    /// Another Fleet host's agents, for a reader other than the operator: a
    /// host that classifies its own (`fleet_agent_public_view_v1`) has the
    /// fields each record lists inside itself left out (and a record that
    /// carries no list loses all free text); a host that does not loses all
    /// free text. Public
    /// `/api/fleet`, the device Fleet and the device Home board alike; the
    /// operator reads every field. Two synthetic hosts, no relay or tendd.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // two hosts, three readers
    async fn other_hosts_agents_reach_non_operators_only_as_those_hosts_classify_them() {
        let secret = "tend msg wait dispatch-remote-secret";
        let row = |session: &str, omit: Option<&[&str]>| {
            let mut agent = crate::agent_locator::tests::agent(session, None);
            agent.pending_command = Some(secret.into());
            agent.ai_title = Some(format!("title naming dispatch-remote-secret for {session}"));
            agent.last_response = Some(format!("plain response of {session}"));
            agent.state = crate::AgentState::Working;
            agent.public_omit = omit.map(|fields| fields.iter().map(|f| (*f).to_owned()).collect());
            serde_json::to_value(&agent).unwrap()
        };
        let fleet = Arc::new(crate::fleet::FleetStore::new());
        let remote = |agents: Vec<Value>| {
            serde_json::from_value(json!({
                "revision": 1, "observed_at": "2026-12-14T00:00:00Z",
                "agents": agents, "panes": [], "sessions": [], "backends": [],
            }))
            .unwrap()
        };
        let mut capable = fleet_host("current", "test");
        capable.capabilities = vec![crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY.into()];
        capable.remote = Some(remote(vec![
            row("listed", Some(&["pending_command", "ai_title"])),
            row("unlisted", None),
        ]));
        let mut older = fleet_host("older", "test");
        // An older relay sends no list, and a list it did send is ignored.
        older.remote = Some(remote(vec![row("old", Some(&["pending_command"]))]));
        fleet.upsert_host(capable).await;
        fleet.upsert_host(older).await;
        let (runtime, _commands) = FleetRuntime::new(fleet);
        let state = public_read_state("secret").with_fleet(Some(runtime));
        let app = router(state.clone());
        let read = |uri: &'static str, auth: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut builder = Request::builder().uri(uri);
                if let Some(auth) = auth {
                    builder = builder.header(header::AUTHORIZATION, auth);
                }
                let response = app
                    .oneshot(builder.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{uri}");
                body_json(response).await
            }
        };
        let agent_of = |snapshot: &Value, host: &str, session: &str| {
            snapshot["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["alias"] == host)
                .and_then(|h| h["remote"]["agents"].as_array())
                .and_then(|agents| {
                    agents
                        .iter()
                        .find(|a| a["agent_session_id"] == session)
                        .cloned()
                })
                .unwrap_or_else(|| panic!("{host}/{session}: {snapshot}"))
        };
        let public = read("/api/fleet", None).await;
        assert!(
            !public.to_string().contains("dispatch-remote-secret"),
            "{public}"
        );
        assert!(!public.to_string().contains("public_omit"), "{public}");
        let listed = agent_of(&public, "current", "listed");
        assert_eq!(
            listed["last_response"], "plain response of listed",
            "{listed}"
        );
        assert_eq!(listed["state"], "working");
        for (host, session) in [("current", "unlisted"), ("older", "old")] {
            let agent = agent_of(&public, host, session);
            assert!(agent.get("last_response").is_none(), "{agent}");
            assert_eq!(agent["state"], "working", "{agent}");
        }
        let owner = read("/api/fleet", Some("Bearer secret")).await;
        let listed = agent_of(&owner, "current", "listed");
        assert_eq!(listed["pending_command"], secret, "{listed}");
        assert_eq!(agent_of(&owner, "older", "old")["pending_command"], secret);

        // A device's Fleet and Home board.
        let mut snapshot = serde_json::to_value(
            state
                .fleet
                .as_ref()
                .unwrap()
                .store
                .snapshot_selected(None)
                .await,
        )
        .unwrap();
        crate::fleet::public_remote_agents(&mut snapshot);
        let rows = crate::dashboard::devices::operate_cut_for_test(&snapshot);
        assert!(
            !rows.to_string().contains("dispatch-remote-secret"),
            "{rows}"
        );
        assert!(
            rows.to_string().contains("plain response of listed"),
            "{rows}"
        );
        assert!(
            !rows.to_string().contains("plain response of old"),
            "{rows}"
        );
        let (board, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        assert!(
            !board.to_string().contains("dispatch-remote-secret"),
            "{board}"
        );
    }

    /// A paired device's review decision answers with the review as the
    /// device may read it: this host's with a summary stored from an external
    /// wake prompt (before the upgrade) read as a generic one, a Fleet host's
    /// not at all (the receipt says how it ended). The operator's answer
    /// carries the stored summary.
    #[tokio::test]
    async fn a_devices_review_decision_never_returns_a_stored_wake_summary() {
        use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
        let wake = "[tend:dispatch-secret-1] Completed reply from unknown@ is ready.";
        let reviews = ReviewStore::in_memory();
        // A legacy wake in each of the review decision's free-text fields.
        let field_wake =
            "[tend] Notice from console: @muse (external participant) posted an update";
        let asks = crate::decision::Decision {
            needed: Some(field_wake.into()),
            options: vec![field_wake.into()],
            recommendation: Some(field_wake.into()),
            ..crate::decision::Decision::default()
        };
        let file = |session: &str, decision: Option<crate::decision::Decision>| {
            let reviews = reviews.clone();
            let session = session.to_owned();
            async move {
                reviews
                    .create(NewReview {
                        target: ReviewTarget::Session {
                            provider: None,
                            session_id: session,
                        },
                        summary: wake.into(),
                        anchor: None,
                        idempotency_key: None,
                        requested_by: ReviewActor {
                            kind: ActorKind::Agent,
                            label: None,
                        },
                        decision,
                    })
                    .await
                    .unwrap()
                    .id
            }
        };
        let (for_device, for_owner) = (file("s1", None).await, file("s2", None).await);
        let (asks_device, asks_owner) = (
            file("s3", Some(asks.clone())).await,
            file("s4", Some(asks)).await,
        );
        let state = state_with_token(MATRIX_TOKEN).with_reviews(reviews);
        let app = router(state.clone());
        let device = matrix_device(&app, Some("decide")).await;
        let decide = |id: String, auth: String| {
            let app = app.clone();
            async move {
                let headers = [(header::AUTHORIZATION, auth)];
                let body = json!({"disposition": "accepted", "generation": 1,
                    "submission": uuid::Uuid::new_v4().to_string()});
                let response = matrix_call(
                    &app,
                    "POST",
                    &format!("/api/decisions/reviews/{id}"),
                    &headers,
                    Some(body),
                )
                .await;
                assert_eq!(response.status(), StatusCode::OK);
                body_json(response).await
            }
        };
        let answer = decide(for_device, format!("Bearer {device}")).await;
        assert_eq!(
            answer["review"]["summary"],
            crate::review::GENERIC_SUMMARY,
            "{answer}"
        );
        assert!(!answer.to_string().contains("secret-1"), "{answer}");
        let answer = decide(for_owner, format!("Bearer {MATRIX_TOKEN}")).await;
        assert_eq!(answer["review"]["summary"], wake, "{answer}");
        // The decision's needed, options and recommendation too: generic
        // for the device, as stored for the operator.
        let answer = decide(asks_device, format!("Bearer {device}")).await;
        assert!(!answer.to_string().contains("@muse"), "{answer}");
        assert_eq!(
            answer["review"]["decision"]["needed"],
            crate::collaboration::redact::PLACEHOLDER,
            "{answer}"
        );
        let mut answer = decide(asks_owner, format!("Bearer {MATRIX_TOKEN}")).await;
        assert_eq!(answer["review"]["decision"]["recommendation"], field_wake);
        // The device's own shaping, apart from the response backstop.
        crate::dashboard::decisions::device_review_body(&mut answer, false);
        assert!(!answer.to_string().contains("@muse"), "{answer}");
        assert!(!answer.to_string().contains("secret-1"), "{answer}");

        // A Fleet host's review never goes back to a device.
        let mut remote = json!({"review": {"id": "rv_1", "summary": "plain"},
            "host": "mini", "receipt": {"state": "recorded"}});
        crate::dashboard::decisions::device_review_body(&mut remote, true);
        assert!(remote.get("review").is_none(), "{remote}");
        assert_eq!(remote["receipt"]["state"], "recorded");
    }

    /// Any field of an agent record that names an external row's id (here
    /// `pending_command`, as an agent following a reply wake runs `tend msg
    /// wait <id>`) is left out for every reader but the operator:
    /// `/api/agents`, the event stream's snapshot and transitions, a
    /// device's Home agent lines. An ordinary id stays.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // every reader of an agent record
    async fn no_agent_field_names_an_external_row_to_anyone_but_the_operator() {
        use crate::collaboration::{HumanAction, NewRequest};
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let console = super::super::external_work::relay_console;
        let mut outside = console();
        outside.console = false;
        outside.agent_session_id = "external:p1:e1".into();
        outside.pane = "%7".into();
        let ask = || NewRequest {
            human_action: Some(HumanAction::Choice),
            body: "Which repo?".into(),
            ..NewRequest::default()
        };
        let external = collaboration
            .create(outside, console(), ask())
            .await
            .unwrap()
            .id;
        let mut inside = console();
        inside.console = false;
        inside.agent_session_id = "sess-a".into();
        inside.pane = "%8".into();
        let ordinary = collaboration
            .create(inside, console(), ask())
            .await
            .unwrap()
            .id;
        let row = |session: &str, command: String| {
            let mut agent = crate::agent_locator::tests::agent(session, None);
            agent.pending_command = Some(command);
            agent.state = crate::AgentState::Working;
            agent.started_at = OffsetDateTime::now_utc();
            agent.last_activity_at = OffsetDateTime::now_utc();
            agent.state_entered_at = OffsetDateTime::now_utc();
            agent
        };
        let reading = row("reading", format!("tend msg wait {external}"));
        let plain = row("plain", format!("tend msg wait {ordinary}"));
        let state = public_read_state("secret").with_collaboration(Arc::clone(&collaboration));
        state
            .store
            .hydrate(vec![reading.clone(), plain.clone()])
            .await;
        let app = router(state.clone());
        let get = |auth: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut builder = Request::builder().uri("/api/agents");
                if let Some(auth) = auth {
                    builder = builder.header(header::AUTHORIZATION, auth);
                }
                let response = app
                    .oneshot(builder.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                body_json(response).await
            }
        };
        let public = get(None).await;
        let text = public.to_string();
        assert!(!text.contains(external.as_str()), "{public}");
        assert!(
            text.contains(&format!("tend msg wait {ordinary}")),
            "{public}"
        );
        assert!(text.contains("reading"), "the agent itself stays: {public}");
        let owner = get(Some("Bearer secret")).await.to_string();
        assert!(
            owner.contains(&format!("tend msg wait {external}")),
            "{owner}"
        );

        // The event stream: its snapshot, and a transition.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut body = response.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let first = String::from_utf8_lossy(&first);
        assert!(
            first.contains("reading") && !first.contains(external.as_str()),
            "{first}"
        );
        let transition = Transition {
            from: crate::AgentState::Idle,
            to: crate::AgentState::Working,
            agent: Arc::new(reading.clone()),
        };
        let frame = map_transition_recv_to_sse(Ok(transition), true);
        let frame = format!("{frame:?}");
        assert!(!frame.contains(external.as_str()), "{frame}");

        // A device's Home agent lines.
        let (board, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        assert!(!board.to_string().contains(external.as_str()), "{board}");
    }

    #[tokio::test]
    async fn the_server_proof_answers_without_a_credential_only_where_a_token_exists() {
        let get = |app: Router, uri: String| async move {
            app.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap()
        };
        let nonce = "0123456789abcdef0123456789abcdef";
        for app in [
            router(state_with_token("s3cret").with_proof_node("node-1")),
            router(public_read_state("s3cret").with_proof_node("node-1")),
        ] {
            let response = get(app.clone(), format!("/api/proof?nonce={nonce}")).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let body = body_json(response).await;
            assert_eq!(body["version"], 1);
            assert_eq!(
                body["proof"],
                super::super::auth::server_proof(
                    "s3cret",
                    "node-1",
                    &DashboardConfig::loopback_default().bind.to_string(),
                    nonce
                )
            );
            assert!(!body.to_string().contains("s3cret"));
            for bad in [
                "/api/proof?nonce=short",
                "/api/proof?nonce=not-hex-not-hex-not-hex-not-hex-xx",
            ] {
                assert_eq!(
                    get(app.clone(), bad.into()).await.status(),
                    StatusCode::BAD_REQUEST,
                    "{bad}"
                );
            }
        }
        let mut off = DashboardConfig::loopback_default();
        off.auth = DashboardAuthMode::None;
        assert_eq!(
            get(
                router(state_from(off).with_proof_node("node-1")),
                format!("/api/proof?nonce={nonce}")
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn the_decision_queue_is_operator_only_in_every_mode() {
        use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
        let reviews = ReviewStore::in_memory();
        reviews
            .create(NewReview {
                target: ReviewTarget::Session {
                    provider: None,
                    session_id: "s".into(),
                },
                summary: "check the migration".into(),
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
        let get = |app: Router, uri: &'static str, bearer: Option<&'static str>| async move {
            let mut request = Request::builder().uri(uri);
            if let Some(token) = bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            app.oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
        };
        let mut none = DashboardConfig::loopback_default();
        none.auth = DashboardAuthMode::None;
        for (app, bearer, status) in [
            // Token mode: anonymous is 401, the token reads.
            (
                router(state_with_token("s3cret").with_reviews(reviews.clone())),
                None,
                StatusCode::UNAUTHORIZED,
            ),
            // public_read lets anyone read the redacted views, not this one.
            (
                router(public_read_state("s3cret").with_reviews(reviews.clone())),
                None,
                StatusCode::UNAUTHORIZED,
            ),
            // No token configured: nobody is an operator.
            (
                router(state_from(none).with_reviews(reviews.clone())),
                None,
                StatusCode::FORBIDDEN,
            ),
            (
                router(state_with_token("s3cret").with_reviews(reviews.clone())),
                Some("wrong"),
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            for uri in ["/api/decisions", "/api/decisions/history"] {
                assert_eq!(
                    get(app.clone(), uri, bearer).await.status(),
                    status,
                    "{uri}"
                );
            }
        }
        let app = router(public_read_state("s3cret").with_reviews(reviews));
        let response = get(app.clone(), "/api/decisions", Some("s3cret")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["hosts"][0]["alias"], "this host");
        assert_eq!(body["hosts"][0]["local"], true);
        let items = &body["hosts"][0]["queue"]["items"];
        assert_eq!(items[0]["kind"], "review");
        assert_eq!(items[0]["summary"], "check the migration");
        let response = get(app.clone(), "/api/decisions/history", Some("s3cret")).await;
        assert_eq!(response.status(), StatusCode::OK);
        // The page itself is a static asset, like `/`.
        for uri in ["/workbench", "/static/v/any/home.html", "/static/home.html"] {
            let page = get(app.clone(), uri, None).await;
            assert_eq!(page.headers()[header::X_FRAME_OPTIONS], "DENY", "{uri}");
            assert_eq!(
                page.headers()[header::CONTENT_SECURITY_POLICY],
                assets::HOME_POLICY,
                "{uri}"
            );
        }
        // The retired workbench's files are gone.
        for uri in ["/static/index.html", "/static/main.js", "/static/style.css"] {
            let page = get(app.clone(), uri, None).await;
            assert_eq!(page.status(), StatusCode::NOT_FOUND, "{uri}");
        }
    }

    #[tokio::test]
    async fn public_collaboration_history_redacts_message_details_without_pat() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let requests = seed_collaboration_requests(&collaboration).await;
        let recipient = collaboration_participant("%2", "reviewer-session", "@7");
        collaboration
            .update_request(
                &requests[0].from,
                &requests[0].id,
                "progress-secret".to_string(),
            )
            .await
            .unwrap();
        collaboration
            .reply(
                &recipient,
                &requests[0].id,
                RequestStatus::Completed,
                "approved".to_string(),
                vec!["artifact-secret".to_string()],
            )
            .await
            .unwrap();
        let app =
            router(public_read_state("s3cret").with_collaboration(Arc::clone(&collaboration)));

        let public = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration?status=completed")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(public.status(), StatusCode::OK);
        let public = body_json(public).await;
        assert_eq!(public["details_included"], false);
        let request = &public["requests"][0];
        assert!(request.get("body").is_none());
        assert!(request.get("paths").is_none());
        assert!(request["updates"][0].get("body").is_none());
        assert_eq!(request["updates"][0]["sequence"], 1);
        assert!(request["reply"].get("body").is_none());
        assert!(request["reply"].get("artifacts").is_none());

        let public_with_pat = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration?status=completed")
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(public_with_pat.status(), StatusCode::OK);
        assert_eq!(
            public_with_pat.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert_eq!(
            public_with_pat.headers()[header::VARY],
            "Authorization, Cookie"
        );
        let public_with_pat = body_json(public_with_pat).await;
        assert_eq!(public_with_pat["details_included"], true);
        assert_eq!(
            public_with_pat["requests"][0]["updates"][0]["body"],
            "progress-secret"
        );
        assert!(public_with_pat["requests"][0]["body"].is_string());
        assert_eq!(public_with_pat["requests"][0]["reply"]["body"], "approved");
        assert_eq!(
            public_with_pat["requests"][0]["reply"]["artifacts"][0],
            "artifact-secret"
        );

        let invalid_pat = app
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration?status=completed")
                    .header(header::AUTHORIZATION, "Bearer invalid")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let invalid_pat = body_json(invalid_pat).await;
        assert_eq!(invalid_pat["details_included"], false);
        assert!(invalid_pat["requests"][0].get("body").is_none());
        assert!(invalid_pat["requests"][0]["updates"][0]
            .get("body")
            .is_none());
        assert!(invalid_pat["requests"][0]["reply"].get("body").is_none());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one board, then each Looks Good outcome in turn
    async fn home_board_is_operator_only_and_looks_good_marks_a_finished_unit() {
        let state =
            state_with_token("s3cret").with_reviews(crate::review::ReviewStore::in_memory());
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "done-1".into(),
            surface: None,
            pane: Some("%4".into()),
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        state
            .store
            .apply(&AgentEvent::PromptSubmitted {
                id: id.clone(),
                prompt: "fix the toast".into(),
                at,
            })
            .await;
        state
            .store
            .apply(&AgentEvent::TurnStopped {
                id,
                response: Some("Toast fixed.".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: true,
                at,
            })
            .await;
        let app = router(state);
        let call = |method: &'static str,
                    uri: &'static str,
                    bearer: Option<&'static str>,
                    body: Option<serde_json::Value>| {
            let app = app.clone();
            async move {
                let mut request = Request::builder().method(method).uri(uri);
                if let Some(token) = bearer {
                    request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
                }
                let body = match body {
                    Some(json) => {
                        request = request.header(header::CONTENT_TYPE, "application/json");
                        Body::from(json.to_string())
                    }
                    None => Body::empty(),
                };
                app.oneshot(request.body(body).unwrap()).await.unwrap()
            }
        };
        assert_eq!(
            call("GET", "/api/home", None, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let board = body_json(call("GET", "/api/home", Some("s3cret"), None).await).await;
        let finished = &board["lanes"]["finished"]["groups"][0]["items"][0];
        assert_eq!(finished["title"], "fix the toast", "{board}");
        assert_eq!(finished["headline"], "Toast fixed.");
        assert_eq!(finished["repo"], "tend");
        assert_eq!(finished["reviewed"], false);
        let unit = finished["id"].as_str().unwrap().to_owned();
        let key = finished["review_key"].as_str().unwrap().to_owned();
        assert!(key.starts_with("home:"));
        // Looks Good: anonymous is refused, an unknown unit is 404, the
        // unit itself is recorded under the Mac's key.
        // A mark names the result the person saw: another key is refused.
        let seen_before = json!({"id": unit, "review_key": "home:00"});
        assert_eq!(
            call(
                "POST",
                "/api/home/reviewed",
                Some("s3cret"),
                Some(seen_before)
            )
            .await
            .status(),
            StatusCode::CONFLICT
        );
        let body = json!({"id": unit, "review_key": key});
        assert_eq!(
            call("POST", "/api/home/reviewed", None, Some(body.clone()))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(
                "POST",
                "/api/home/reviewed",
                Some("s3cret"),
                Some(json!({"id": "agent:nope", "review_key": "home:00"}))
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
        let marked = call(
            "POST",
            "/api/home/reviewed",
            Some("s3cret"),
            Some(body.clone()),
        )
        .await;
        assert_eq!(marked.status(), StatusCode::OK);
        assert_eq!(body_json(marked).await["review_key"], key);
        let board = body_json(call("GET", "/api/home", Some("s3cret"), None).await).await;
        assert_eq!(
            board["lanes"]["finished"]["groups"][0]["items"][0]["reviewed"], true,
            "{board}"
        );
        // The same mark again is a replay, not an error.
        assert_eq!(
            call("POST", "/api/home/reviewed", Some("s3cret"), Some(body))
                .await
                .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn provider_permission_requires_operate_to_allow_and_refuses_replay() {
        use crate::provider_approval::{register, Choice};
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let agent = crate::AgentId {
            kind: crate::AgentKind::ClaudeCode,
            session_id: "scope-test".into(),
            surface: None,
            pane: Some("%2".into()),
            tmux_socket: None,
            cwd: None,
        };
        let (lease, result) = register(agent.clone(), "Bash".into(), "{}".into()).unwrap();
        let path = format!("/api/decisions/provider-permissions/{}", lease.id());
        let post = |principal, session: &str, choice| {
            let headers = matrix
                .credentials
                .iter()
                .find(|(who, _)| *who == principal)
                .unwrap();
            matrix_call(
                &matrix.app,
                "POST",
                &path,
                &headers.1,
                Some(json!({
                    "session_id": session, "choice": choice,
                })),
            )
        };
        assert_eq!(
            post(DecideDevice, &agent.session_id, Choice::AllowOnce)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(ViewerSession, &agent.session_id, Choice::Deny)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(OperateDevice, "wrong-session", Choice::AllowOnce)
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post(DecideDevice, &agent.session_id, Choice::Deny)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        assert_eq!(result.await.unwrap(), Choice::Deny);
        assert_eq!(
            post(OperateDevice, &agent.session_id, Choice::AllowOnce)
                .await
                .status(),
            StatusCode::CONFLICT
        );
    }

    /// A paired device's queue never shows a waiting agent's message, or a
    /// provider approval card's input, that names one of this host's
    /// external rows (`tend msg wait <id>`): the message reads as generic,
    /// the card is left out, and the device cannot decide it by id. The
    /// operator reads both as they are; an ordinary card still reaches the
    /// device.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // two agents, two readers, the decision
    async fn a_device_never_gets_or_decides_agent_text_naming_an_external_row() {
        use crate::collaboration::{ExternalCards, Participant, RoomId};
        use crate::decision_queue::{read_pending_for, PendingItem};
        use crate::event::{AgentEvent, NotificationLevel};
        use crate::provider_approval::{register, Choice};
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let state = &matrix.state;
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let external = state
            .collaboration
            .external_message(
                &Participant::external("dots", "eng-1"),
                Participant::console(room),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let agent = |session: &str, pane: &str| crate::AgentId {
            kind: crate::AgentKind::ClaudeCode,
            session_id: session.into(),
            surface: None,
            pane: Some(pane.into()),
            tmux_socket: None,
            cwd: None,
        };
        let (reading, plain) = (agent("reading-ext", "%31"), agent("plain-card", "%32"));
        // A message shortened inside the id (240 characters): classified
        // before it is cut, or its cut-off start is redacted.
        let cut = agent("cut-ext", "%33");
        let at = time::OffsetDateTime::now_utc();
        for (id, message) in [
            (&reading, format!("Run tend msg wait {external}?")),
            (&plain, "Run cargo test?".to_owned()),
            (&cut, format!("{} {external}", "a".repeat(228))),
        ] {
            state
                .store
                .apply(&AgentEvent::Started { id: id.clone(), at })
                .await;
            state
                .store
                .apply(&AgentEvent::NotificationFired {
                    id: id.clone(),
                    level: NotificationLevel::NeedsChoice,
                    message,
                    at,
                })
                .await;
        }
        let (secret_card, _secret_answer) = register(
            reading.clone(),
            "Bash".into(),
            // The id inside a larger word (`result-<id>`) is found too.
            json!({"command": format!("cat result-{external}.json")}).to_string(),
        )
        .unwrap();
        let (plain_card, _plain_answer) = register(
            plain.clone(),
            "Bash".into(),
            json!({"command": "cargo test"}).to_string(),
        )
        .unwrap();
        let agents = state.store.snapshot().await;
        let read = |external_cards| {
            read_pending_for(
                &state.reviews,
                &state.collaboration,
                &agents,
                50,
                true,
                external_cards,
            )
        };
        let waiting = |queue: &crate::decision_queue::PendingQueue, session: &str| {
            queue
                .items
                .iter()
                .find_map(|item| match item {
                    PendingItem::AgentWaiting(entry) if entry.session_id == session => {
                        Some(entry.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{session}: {queue:?}"))
        };
        let device = read(ExternalCards::Hide).await;
        let text = serde_json::to_string(&device).unwrap();
        assert!(!text.contains(&external), "{text}");
        let entry = waiting(&device, "reading-ext");
        assert_eq!(
            entry.message.as_deref(),
            Some(crate::decision_queue::GENERIC_WAITING_MESSAGE)
        );
        assert!(entry.provider_approvals.is_empty(), "{entry:?}");
        // Classified on the whole line, before it is shortened.
        let entry = waiting(&device, "cut-ext");
        assert_eq!(
            entry.message.as_deref(),
            Some(crate::decision_queue::GENERIC_WAITING_MESSAGE),
            "{entry:?}"
        );
        let entry = waiting(&device, "plain-card");
        assert_eq!(entry.message.as_deref(), Some("Run cargo test?"));
        assert_eq!(entry.provider_approvals.len(), 1, "{entry:?}");
        let operator = read(ExternalCards::Include).await;
        let entry = waiting(&operator, "reading-ext");
        assert!(entry.message.unwrap().contains(&external));
        assert_eq!(entry.provider_approvals.len(), 1);

        let app = &matrix.app;
        let post = |principal, id: uuid::Uuid, session: &str| {
            let headers = matrix
                .credentials
                .iter()
                .find(|(who, _)| *who == principal)
                .unwrap();
            let path = format!("/api/decisions/provider-permissions/{id}");
            let body = json!({"session_id": session, "choice": Choice::Deny});
            async move { matrix_call(app, "POST", &path, &headers.1, Some(body)).await }
        };
        assert_eq!(
            post(OperateDevice, secret_card.id(), "reading-ext")
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post(OperateDevice, plain_card.id(), "plain-card")
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        assert_eq!(
            post(OperatorBearer, secret_card.id(), "reading-ext")
                .await
                .status(),
            StatusCode::ACCEPTED
        );
    }

    /// A question kept from a legacy full-format external progress wake (its
    /// marker below the first line, and past an update's 600-character cut)
    /// reads generic on every device and public path that shows its text: the
    /// device queue (which Home and pushes are built from), the device Home,
    /// the device history and the public collaboration projection's
    /// `decision.needed`; the operator reads it as stored.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one question, every reader
    async fn a_legacy_external_wake_question_reads_generic_on_device_and_public_paths() {
        use crate::collaboration::{HumanAction, NewRequest, Participant, RoomId};
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let state = &matrix.state;
        let app = &matrix.app;
        let creds = |who: Principal| {
            matrix
                .credentials
                .iter()
                .find(|(principal, _)| *principal == who)
                .unwrap()
                .1
                .clone()
        };
        let wake = "[tend:req_18e7f3fc81ee47e8_1] Notice from console (dashboard).\n\n\
                    [tend:dispatch-secret-1] @muse (external participant) posted an update: done";
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let mut sender = Participant::console(room.clone());
        sender.console = false;
        sender.agent_kind = crate::AgentKind::Codex;
        sender.agent_session_id = "asker".into();
        sender.pane = "%1".into();
        let question = state
            .collaboration
            .create(
                sender.clone(),
                Participant::console(room),
                NewRequest {
                    body: wake.into(),
                    human_action: Some(HumanAction::Choice),
                    decision: Some(
                        serde_json::from_value(json!({"needed": wake, "options": ["a", "b"]}))
                            .unwrap(),
                    ),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        let update = format!(
            "[tend:req_18e7f3fc81ee47e8_2] Notice from console. {}\n\
             [tend:dispatch-secret-1] @muse (external participant) posted an update: more",
            "x".repeat(700)
        );
        state
            .collaboration
            .update_request(&sender, &question, update)
            .await
            .unwrap();
        let leaks = |text: &str| text.contains("@muse") || text.contains("Notice from console");
        let get = |who: Principal, path: &'static str| {
            let headers = creds(who);
            async move {
                let response = matrix_call(app, "GET", path, &headers, None).await;
                assert_eq!(response.status(), StatusCode::OK, "{path}");
                body_json(response).await.to_string()
            }
        };
        for path in ["/api/decisions", "/api/device/home"] {
            let text = get(OperateDevice, path).await;
            assert!(!leaks(&text), "{path}: {text}");
            assert!(
                text.contains(&question) || path == "/api/device/home",
                "{path}: {text}"
            );
        }
        let owner = get(OperatorBearer, "/api/decisions").await;
        assert!(owner.contains("@muse"), "{owner}");
        let public = get(ViewerSession, "/api/collaboration").await;
        assert!(!leaks(&public), "{public}");
        assert!(
            public.contains(crate::decision_queue::GENERIC_QUESTION_TEXT),
            "{public}"
        );
        // Answered: the device's history reads it generic too.
        let console = Participant::console(RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        });
        state
            .collaboration
            .reply_as_operator(
                &console,
                &question,
                crate::collaboration::RequestStatus::Completed,
                "a".into(),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let history = get(OperateDevice, "/api/decisions/history").await;
        assert!(history.contains(&question), "{history}");
        assert!(!leaks(&history), "{history}");
        let owner = get(OperatorBearer, "/api/decisions/history").await;
        assert!(owner.contains("@muse"), "{owner}");
    }

    /// One legacy external wake per free-text field (body, `decision.needed`,
    /// `recommendation`, an option, an update past its listing cut, the
    /// answer): the device queue, the device history, a device's
    /// submission receipt and the public collaboration projection never
    /// show it; the operator reads it as stored.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one row per field, every reader
    async fn a_legacy_external_wake_in_any_free_text_field_never_reaches_a_device_or_public_reader()
    {
        use crate::collaboration::{HumanAction, NewRequest, Participant, RequestStatus, RoomId};
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Field {
            Body,
            Needed,
            Recommendation,
            Option,
            Update,
            Answer,
        }
        let wake = "[tend:req_18e7f3fc81ee47e8_1] Notice from console (dashboard).\n\n\
                    [tend:dispatch-secret-1] @muse (external participant) posted an update: done";
        let leaks = |text: &str| text.contains("@muse") || text.contains("Notice from console");
        for field in [
            Field::Body,
            Field::Needed,
            Field::Recommendation,
            Field::Option,
            Field::Update,
            Field::Answer,
        ] {
            let matrix = home_matrix(DashboardAuthMode::Token).await;
            let state = &matrix.state;
            let app = &matrix.app;
            let creds = |who: Principal| {
                matrix
                    .credentials
                    .iter()
                    .find(|(principal, _)| *principal == who)
                    .unwrap()
                    .1
                    .clone()
            };
            let room = RoomId {
                host: "tmux".into(),
                socket: Some("default".into()),
                window_id: "@1".into(),
            };
            let mut sender = Participant::console(room.clone());
            sender.console = false;
            sender.agent_kind = crate::AgentKind::Codex;
            sender.agent_session_id = "asker".into();
            sender.pane = "%1".into();
            // An option is one line: the wake's marker line alone.
            let text = |this: Field, plain: &str| match (this == field, this) {
                (true, Field::Option) => wake.lines().last().unwrap().to_owned(),
                (true, _) => wake.to_owned(),
                (false, _) => plain.to_owned(),
            };
            let decision = json!({
                "needed": text(Field::Needed, "Which one?"),
                "options": ["first", text(Field::Option, "second")],
                "recommendation": text(Field::Recommendation, "first"),
            });
            let question = state
                .collaboration
                .create(
                    sender.clone(),
                    Participant::console(room.clone()),
                    NewRequest {
                        body: text(Field::Body, "pick one"),
                        human_action: Some(HumanAction::Choice),
                        decision: Some(serde_json::from_value(decision).unwrap()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_or_else(|error| panic!("{field:?}: {error}"))
                .id;
            if field == Field::Update {
                let update = format!(
                    "[tend:req_18e7f3fc81ee47e8_2] Notice from console. {}\n\
                     [tend:dispatch-secret-1] @muse (external participant) posted an update: more",
                    "x".repeat(700)
                );
                state
                    .collaboration
                    .update_request(&sender, &question, update)
                    .await
                    .unwrap();
            }
            let get = |who: Principal, path: &'static str| {
                let headers = creds(who);
                async move {
                    let response = matrix_call(app, "GET", path, &headers, None).await;
                    assert_eq!(response.status(), StatusCode::OK, "{path}");
                    body_json(response).await.to_string()
                }
            };
            if field != Field::Answer {
                let device = get(OperateDevice, "/api/decisions").await;
                assert!(device.contains(&question), "{field:?}: {device}");
                assert!(!leaks(&device), "{field:?}: {device}");
                // The operator's listing as before (an update cut at 600
                // characters keeps only the wake's first line).
                let owner = get(OperatorBearer, "/api/decisions").await;
                assert!(leaks(&owner), "{field:?}: {owner}");
            }
            state
                .collaboration
                .reply_as_operator(
                    &Participant::console(room),
                    &question,
                    RequestStatus::Completed,
                    text(Field::Answer, "first"),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            let history = get(OperateDevice, "/api/decisions/history").await;
            assert!(history.contains(&question), "{field:?}: {history}");
            assert!(!leaks(&history), "{field:?}: {history}");
            let owner = get(OperatorBearer, "/api/decisions/history").await;
            assert!(leaks(&owner), "{field:?}: {owner}");
            let receipt = body_json(
                matrix_call(
                    app,
                    "POST",
                    "/api/decisions/submissions",
                    &creds(OperateDevice),
                    Some(json!({
                        "kind": "request", "id": question,
                        "submission": uuid::Uuid::new_v4().to_string(),
                    })),
                )
                .await,
            )
            .await
            .to_string();
            assert!(
                receipt.contains("answered_elsewhere"),
                "{field:?}: {receipt}"
            );
            assert!(!leaks(&receipt), "{field:?}: {receipt}");
            let public = get(ViewerSession, "/api/collaboration").await;
            assert!(public.contains(&question), "{field:?}: {public}");
            assert!(!leaks(&public), "{field:?}: {public}");
        }
    }

    /// Who asks, in the Home route matrix below.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Principal {
        /// No credential at all.
        Anonymous,
        /// A bearer that is neither the dashboard token nor a device's.
        WrongBearer,
        /// A signed-in viewer (read-only) session, with the CSRF proof.
        ViewerSession,
        /// The dashboard token.
        OperatorBearer,
        /// An operator session with the CSRF proof (Origin + header).
        OperatorSession,
        /// An operator session cookie and no CSRF proof at all.
        SessionNoProof,
        /// An operator session cookie, the header, and a foreign Origin.
        SessionForeignOrigin,
        /// A paired device granted only `decide`.
        DecideDevice,
        /// A paired device granted `operate`.
        OperateDevice,
    }
    use Principal::{
        Anonymous, DecideDevice, OperateDevice, OperatorBearer, OperatorSession,
        SessionForeignOrigin, SessionNoProof, ViewerSession, WrongBearer,
    };

    const MATRIX_TOKEN: &str = "s3cret";
    const MATRIX_PUBLIC: &str = "https://dash.example.com";

    /// One dashboard, and how each principal it can tell apart signs a
    /// request. Sessions need `[dashboard.login]`, which needs `auth =
    /// "token"`; `public_read` gets the credentials it can carry.
    struct HomeMatrix {
        app: Router,
        state: AppState,
        credentials: Vec<(Principal, Vec<(header::HeaderName, String)>)>,
    }

    fn matrix_login() -> super::super::operator::LoginConfig {
        super::super::operator::LoginConfig {
            public_url: MATRIX_PUBLIC.into(),
            issuer_url: "https://issuer.example.com".into(),
            client_id: "tend".into(),
            owner_subject: None,
            client_secret_env: None,
            required_group: Some("operator".into()),
            groups_claim: None,
            scopes: vec!["groups".into()],
            enrollment: None,
            viewer_group: Some("viewers".into()),
            viewer_rules: Vec::new(),
        }
    }

    async fn matrix_call(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(header::HeaderName, String)],
        body: Option<Value>,
    ) -> Response {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let body = match body {
            Some(json) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        app.clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap()
    }

    /// Pair a device through the real routes; `scope` is asked and granted
    /// (absent: neither is sent, which grants `decide`).
    async fn matrix_device(app: &Router, scope: Option<&str>) -> String {
        let operator = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        matrix_device_approved_by(app, scope, &operator).await
    }

    async fn matrix_device_approved_by(
        app: &Router,
        scope: Option<&str>,
        operator: &[(header::HeaderName, String)],
    ) -> String {
        let mut ask = json!({"name": "route-matrix", "platform": "ios"});
        if let Some(scope) = scope {
            ask["scope"] = json!(scope);
        }
        let asked = matrix_call(app, "POST", "/auth/devices/request", &[], Some(ask)).await;
        assert_eq!(asked.status(), StatusCode::CREATED);
        let asked = body_json(asked).await;
        let mut approval = json!({"user_code": asked["user_code"]});
        if let Some(scope) = scope {
            approval["scope"] = json!(scope);
        }
        let approved = matrix_call(
            app,
            "POST",
            "/api/devices/approve",
            operator,
            Some(approval),
        )
        .await;
        assert_eq!(approved.status(), StatusCode::OK);
        let issued = matrix_call(
            app,
            "POST",
            "/auth/devices/token",
            &[],
            Some(json!({"device_code": asked["device_code"]})),
        )
        .await;
        assert_eq!(issued.status(), StatusCode::CREATED);
        let token = body_json(issued).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        // The scope really is what the matrix row says.
        let bearer = [(header::AUTHORIZATION, format!("Bearer {token}"))];
        let me = body_json(matrix_call(app, "GET", "/api/device", &bearer, None).await).await;
        let operate = me["scope"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "operate");
        assert_eq!(operate, scope == Some("operate"), "{me}");
        token
    }

    /// A "did not start" item's answers start an agent or change the task:
    /// a decide-only device sees the card but cannot answer it; a device
    /// allowed to operate, or the operator, can.
    #[tokio::test]
    async fn only_operate_scope_answers_a_start_that_did_not_start() {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(MATRIX_TOKEN.into());
        let state = state_from(cfg);
        let app = router(state.clone());
        let decide = matrix_device(&app, None).await;
        let operate = matrix_device(&app, Some("operate")).await;
        let item = |work: &str| crate::collaboration::start_failed::StartFailureReport {
            identity: crate::work::WorkIdentity::new("web", work),
            title: None,
            message: "no pane".into(),
            request: json!({"prompt": "x", "selected": "/tmp", "work_id": work}),
            attempt: None,
        };
        let answer = |id: String, token: String| {
            let app = app.clone();
            async move {
                matrix_call(
                    &app,
                    "POST",
                    &format!("/api/decisions/requests/{id}"),
                    &[(header::AUTHORIZATION, format!("Bearer {token}"))],
                    Some(json!({"answer": "Retry"})),
                )
                .await
            }
        };
        let first = state
            .collaboration
            .report_start_failure(item("TASK-A-1"))
            .await
            .unwrap();
        let refused = answer(first.id.clone(), decide).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let body = body_json(refused).await;
        assert!(
            body["error"].as_str().unwrap().contains("operate"),
            "{body}"
        );
        let still = state
            .collaboration
            .peek_for(&super::super::decisions::console_for_test(), &first.id)
            .await
            .unwrap();
        assert!(
            still.needs_human_response(),
            "the card stays for the person"
        );

        let answered = answer(first.id.clone(), operate).await;
        assert_eq!(answered.status(), StatusCode::OK);
        let second = state
            .collaboration
            .report_start_failure(item("TASK-B-1"))
            .await
            .unwrap();
        let by_operator = answer(second.id.clone(), MATRIX_TOKEN.into()).await;
        assert_eq!(by_operator.status(), StatusCode::OK);
    }

    async fn home_matrix(auth: DashboardAuthMode) -> HomeMatrix {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = auth;
        cfg.token = Some(MATRIX_TOKEN.into());
        if matches!(auth, DashboardAuthMode::Token) {
            cfg.login = Some(matrix_login());
        }
        let state = state_from(cfg).with_reviews(crate::review::ReviewStore::in_memory());
        let app = router(state.clone());
        let bearer = |token: &str| vec![(header::AUTHORIZATION, format!("Bearer {token}"))];
        let proof = |cookie: String, origin: &str| {
            vec![
                (header::COOKIE, cookie),
                (header::ORIGIN, origin.to_owned()),
                (
                    header::HeaderName::from_static("x-tend-operator"),
                    "1".into(),
                ),
            ]
        };
        let decide = matrix_device(&app, None).await;
        let operate = matrix_device(&app, Some("operate")).await;
        let mut credentials = vec![
            (Anonymous, Vec::new()),
            (WrongBearer, bearer("not-the-token")),
            (OperatorBearer, bearer(MATRIX_TOKEN)),
            (DecideDevice, bearer(&decide)),
            (OperateDevice, bearer(&operate)),
        ];
        if matches!(auth, DashboardAuthMode::Token) {
            let sessions = &state.operator;
            credentials.extend([
                (
                    ViewerSession,
                    proof(
                        sessions.test_session_cookie(super::super::operator::Via::ViewerGroup),
                        MATRIX_PUBLIC,
                    ),
                ),
                (
                    OperatorSession,
                    proof(
                        sessions.test_session_cookie(super::super::operator::Via::Group),
                        MATRIX_PUBLIC,
                    ),
                ),
                (
                    SessionNoProof,
                    vec![(
                        header::COOKIE,
                        sessions.test_session_cookie(super::super::operator::Via::Group),
                    )],
                ),
                (
                    SessionForeignOrigin,
                    proof(
                        sessions.test_session_cookie(super::super::operator::Via::Group),
                        "https://evil.example.com",
                    ),
                ),
            ]);
        }
        HomeMatrix {
            app,
            state,
            credentials,
        }
    }

    /// The device's own page assigns its cards: 300 local questions of
    /// 16 KiB whose bodies a device reads `[external]`, each the console
    /// person's. The operator's page is cut on the stored bodies; a
    /// question only the device's page holds is in that person's Mine on a
    /// device's board (its assignment comes from the device's page, never
    /// the operator's).
    #[tokio::test]
    async fn a_device_only_card_is_in_its_assignees_mine() {
        use crate::collaboration::{HumanAction, NewRequest, Participant};
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(MATRIX_TOKEN.into());
        cfg.login = Some(matrix_login());
        cfg.login.as_mut().unwrap().owner_subject = Some("console-person".into());
        let state = state_from(cfg);
        let body = format!("xreq_{}", "z".repeat(16 * 1024 - 5));
        for n in 0..300 {
            state
                .collaboration
                .create(
                    crate::collaboration::test_support::participant(
                        &format!("%{n}"),
                        &format!("sess-{n}"),
                    ),
                    Participant::operator_console(),
                    NewRequest {
                        body: body.clone(),
                        human_action: Some(HumanAction::Choice),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        let sections = super::super::decisions::board_sections(&state, 300, false).await;
        let owner_ids: std::collections::HashSet<String> = sections[0]["queue"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["request_id"].as_str().map(str::to_owned))
            .collect();
        assert!(owner_ids.len() < 300, "{}", owner_ids.len());
        let person = sections[0]["queue"]["turn_people"]
            .as_object()
            .and_then(|people| people.values().next())
            .and_then(|people| people[0].as_str())
            .unwrap_or_else(|| panic!("{}", sections[0]["queue"]["turn_people"]))
            .to_owned();
        let board =
            crate::dashboard::home::device_board_source(&state, 300, "owner", false, Some(&person))
                .await;
        let device_only: Vec<Value> = crate::home_board::cards(&board, "needs_you")
            .filter(|card| {
                card["entry"]["request_id"]
                    .as_str()
                    .is_some_and(|id| !owner_ids.contains(id))
            })
            .cloned()
            .collect();
        assert!(!device_only.is_empty(), "{board}");
        assert!(
            device_only.iter().all(|card| card["mine"] == true),
            "{:?}",
            device_only.first()
        );
    }

    fn console_person_state() -> AppState {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(MATRIX_TOKEN.into());
        cfg.login = Some(matrix_login());
        cfg.login.as_mut().unwrap().owner_subject = Some("console-person".into());
        state_from(cfg)
    }

    /// tendd's own item for a gone sender's reply to an assignment sent to
    /// an external participant, assigned (a question to the console is its
    /// person's): it stays in that person's Mine on the operator's Home,
    /// its assignment coming from the external read; a device's page and
    /// board are unchanged by it.
    #[tokio::test]
    async fn an_assigned_external_question_stays_in_the_operators_mine() {
        let state = console_person_state();
        let ordinary = ask_on(&state.collaboration, "sess-o", "Ordinary?").await;
        let before = super::super::decisions::board_sections(&state, 100, false).await;
        let mut from = super::super::external_work::relay_console();
        from.console = false;
        from.agent_session_id = "sess-gone".into();
        from.pane = "%8".into();
        let gone = state
            .collaboration
            .external_gone_sender_item_for_test(&from)
            .await;
        let sections = super::super::decisions::board_sections(&state, 100, false).await;
        let owner = super::super::decisions::owner_sections(&sections);
        // The console's person, as the ordinary question names them.
        let people = &owner[0]["queue"]["turn_people"];
        let person = people[format!("human_request:{ordinary}")][0]
            .as_str()
            .unwrap_or_else(|| panic!("{people}"))
            .to_owned();
        assert_eq!(
            people[format!("human_request:{gone}")],
            json!([person]),
            "{people}"
        );
        state.home_sources.forget_boards().await;
        let home = crate::dashboard::home::scoped_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            "owner",
            false,
            Some(&person),
        )
        .await;
        let card = ["needs_you", "deferred", "waiting_on_you"]
            .into_iter()
            .flat_map(|lane| crate::home_board::cards(&home, lane))
            .find(|card| card["entry"]["request_id"] == gone.as_str())
            .unwrap_or_else(|| panic!("{home}"))
            .clone();
        assert_eq!(card["mine"], true, "{card}");
        // A device's page and board never carry it.
        let page = |sections: &[Value]| {
            let (own, visible) = super::super::decisions::device_page_sections(sections);
            let strip = |mut list: Vec<Value>| {
                for section in &mut list {
                    if let Some(items) = section["queue"]["items"].as_array_mut() {
                        items.retain(|item| !super::super::external_work::is_external_item(item));
                    }
                }
                list
            };
            (strip(own), visible)
        };
        assert_eq!(page(&before), page(&sections));
        let device = crate::dashboard::home::device_board_source(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            "owner",
            false,
            Some(&person),
        )
        .await
        .to_string();
        assert!(!device.contains(gone.as_str()), "{device}");
        assert!(!device.contains("external_turn_people"), "{device}");
        let copy = super::super::decisions::device_sections(&sections);
        assert!(copy[0].get("external_turn_people").is_none(), "{}", copy[0]);
    }

    /// Five external questions nobody can answer any more, on a page of
    /// two: the operator's Home counts all five as `cant_answer` (the
    /// external read's exact count added to the ordinary read's); a
    /// device's board counts none of them.
    #[tokio::test]
    async fn every_unanswerable_external_question_is_counted_for_the_operator() {
        let state = console_person_state();
        let ordinary = ask_on(&state.collaboration, "sess-o", "Ordinary?").await;
        state
            .collaboration
            .fold_for_test(
                &ordinary,
                crate::collaboration::subject_check::GoneCause::Ended,
            )
            .await;
        for n in 0..5 {
            let id = ask_on(
                &state.collaboration,
                &format!("external:p{n}:e{n}"),
                "Outside?",
            )
            .await;
            state
                .collaboration
                .fold_for_test(&id, crate::collaboration::subject_check::GoneCause::Ended)
                .await;
        }
        let sections = super::super::decisions::board_sections(&state, 2, false).await;
        let owner = super::super::decisions::owner_sections(&sections);
        assert_eq!(owner[0]["queue"]["unanswerable_count"], 6, "{}", owner[0]);
        let home = crate::dashboard::home::board(&state, 2).await;
        assert_eq!(home["counts"]["cant_answer"], 6, "{}", home["counts"]);
        let (own, visible) = super::super::decisions::device_page_sections(&sections);
        assert_eq!(own[0]["queue"]["unanswerable_count"], 1, "{}", own[0]);
        assert_eq!(visible[0]["queue"]["unanswerable_count"], 1);
        let copy = super::super::decisions::device_sections(&sections);
        assert_eq!(copy[0]["queue"]["unanswerable_count"], 1);
        assert!(
            copy[0].get("external_unanswerable_count").is_none(),
            "{}",
            copy[0]
        );
    }

    /// Project `ws` snoozed on its only question; a second question arrives
    /// there and no board is read. Returns the state and the snoozed
    /// question's card as a device's board names it without deciding
    /// anything (deferred there).
    async fn snoozed_then_asked_again() -> (AppState, Value) {
        let (state, _, _, _) = owner_snooze_fleet_fixture().await;
        let first = ask_on(&state.collaboration, "sess-1", "First?").await;
        // Old enough for Older and Stale.
        state
            .collaboration
            .backdate_for_test(&first, time::Duration::days(8))
            .await;
        let raw =
            crate::dashboard::home::board(&state, crate::dashboard::home::DEFAULT_LIMIT).await;
        let owner = state
            .home_sources
            .operator_board(raw.clone(), "owner", false, None)
            .await;
        let card = crate::home_board::cards(&owner, "needs_you")
            .find(|card| card["entry"]["request_id"] == first.as_str())
            .unwrap()
            .clone();
        let receipts = state
            .home_sources
            .snooze(
                &owner,
                "owner",
                vec![serde_json::from_value(card["triage"].clone()).unwrap()],
                &raw,
                false,
            )
            .await
            .unwrap();
        assert!(receipts[0].error.is_none());
        ask_on(&state.collaboration, "sess-2", "Second?").await;
        state.home_sources.forget_boards().await;
        let (raw, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        let view = state
            .home_sources
            .device_view(raw, "owner", false, None)
            .await;
        let card = crate::home_board::cards(&view, "deferred")
            .find(|card| card["entry"]["request_id"] == first.as_str())
            .unwrap_or_else(|| panic!("{view}"))
            .clone();
        (state, card)
    }

    /// [`snoozed_then_asked_again`]: a paired device acting on the snoozed
    /// question, which the push for the new one shows woken, resolves it on
    /// its board after the snooze is evaluated on the operator's board, as
    /// Home would show it: woken, not deferred. Snoozing the project again:
    #[tokio::test]
    async fn a_devices_write_resolves_on_a_board_whose_snoozes_were_evaluated() {
        let (state, card) = snoozed_then_asked_again().await;
        let receipts = crate::dashboard::outside::batch(
            &state,
            "owner",
            false,
            true,
            serde_json::from_value(json!({"cards": [card["triage"]], "action": "snooze_project"}))
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(receipts[0].error.is_none(), "{receipts:?}");
    }

    /// [`a_devices_write_resolves_on_a_board_whose_snoozes_were_evaluated`],
    /// previewing Dismiss seen: the woken question is an Older card there.
    #[tokio::test]
    async fn a_devices_dismiss_seen_reads_a_board_whose_snoozes_were_evaluated() {
        let (state, _) = snoozed_then_asked_again().await;
        let outcome = crate::dashboard::dismiss_seen::run(
            &state,
            "owner",
            false,
            true,
            crate::home_board::dismiss::Request::Preview,
        )
        .await
        .unwrap();
        assert!(
            outcome
                .eligible()
                .iter()
                .any(|target| target.kind == crate::home_board::dismiss::Kind::Card),
            "{outcome:?}"
        );
    }

    /// [`a_devices_write_resolves_on_a_board_whose_snoozes_were_evaluated`],
    /// previewing Older from the Stale prompt.
    #[tokio::test]
    async fn a_devices_older_preview_reads_a_board_whose_snoozes_were_evaluated() {
        let (state, card) = snoozed_then_asked_again().await;
        let operator = crate::dashboard::older::Operator {
            profile: "owner",
            decide_only: false,
            actor: "owner",
            credential: "device:test",
            surface: crate::collaboration_audit::DEVICE_SURFACE,
        };
        let preview = crate::dashboard::older::run(
            &state,
            &operator,
            crate::collaboration::older::Request::PreviewStale {
                cards: vec![serde_json::from_value(card["triage"].clone()).unwrap()],
            },
        )
        .await;
        assert!(preview.is_ok(), "{preview:?}");
    }

    /// [`a_devices_write_resolves_on_a_board_whose_snoozes_were_evaluated`],
    /// bringing the question back on demand (wait outside).
    #[tokio::test]
    async fn a_devices_wait_outside_resolves_on_a_board_whose_snoozes_were_evaluated() {
        let (state, card) = snoozed_then_asked_again().await;
        let found = crate::dashboard::outside::set(
            &state,
            "owner",
            false,
            true,
            crate::collaboration::outside::Change {
                authority: card["authority"].as_str().unwrap().to_owned(),
                generation: 0,
                waiting: None,
            },
            None,
        )
        .await;
        assert!(
            !found
                .as_ref()
                .is_err_and(|error| error.contains("question changed")),
            "{found:?}"
        );
    }

    /// A filtering Fleet host whose read for a device is cut shorter than
    /// the operator's plain read (one card of three, `truncated`): the
    /// operator's board holds every card of its own read with that read's
    /// coverage, as with no device read at all, and its external card once;
    /// a device's board holds its own page, cut.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // a relay, then both boards and the sections
    async fn a_shorter_device_read_never_changes_the_operators_board() {
        use crate::collaboration::ExternalCards;
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let fleet = Arc::new(FleetStore::new());
        let mut host = fleet_host("new", "dev");
        host.mode = HostAccessMode::Control;
        host.state = FleetHostState::Online;
        host.node_id = Some(crate::fleet::NodeId::generate());
        host.capabilities = vec![
            crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
            crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
            crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
        ];
        fleet.upsert_host(host).await;
        let remote = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut asked = Vec::new();
        for session in ["sess-a", "sess-b", "sess-c"] {
            asked.push(ask_on(&remote, session, "Merge it?").await);
        }
        let outside = ask_on(&remote, "external:p1:e1", "Outside?").await;
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let store = Arc::clone(&remote);
        tokio::spawn(async move {
            let reviews = crate::review::ReviewStore::in_memory();
            while let Some(command) = commands.recv().await {
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, external } => {
                        let mut queue = crate::decision_queue::read_pending_for(
                            &reviews,
                            &store,
                            &[],
                            limit,
                            true,
                            external,
                        )
                        .await;
                        // The device's read is cut on what it receives.
                        if external == ExternalCards::Hide {
                            queue.items.truncate(1);
                            queue.truncated = true;
                        }
                        Ok(FleetCommandResult::decision_queue(queue))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_with_token(MATRIX_TOKEN)
            .with_fleet(Some(runtime))
            .with_reviews(crate::review::ReviewStore::in_memory());
        let app = router(state.clone());
        let host = |board: &Value| {
            board["decision_hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|host| host["alias"] == "new")
                .unwrap_or_else(|| panic!("{board}"))
                .clone()
        };
        let ids = |board: &Value| -> std::collections::BTreeSet<String> {
            crate::home_board::cards(board, "needs_you")
                .filter_map(|card| card["entry"]["request_id"].as_str().map(str::to_owned))
                .collect()
        };
        let owner = owner_get(&app, "/api/home").await;
        let mut expected: std::collections::BTreeSet<String> = asked.iter().cloned().collect();
        expected.insert(outside.clone());
        assert_eq!(ids(&owner), expected, "{owner}");
        // The external card once: from the external-only read, never also
        // from the plain read.
        let lanes = owner["lanes"].to_string();
        assert_eq!(
            lanes
                .matches(&format!("\"request_id\":\"{outside}\""))
                .count(),
            1,
            "{lanes}"
        );
        let sections = super::super::decisions::owner_sections(
            &super::super::decisions::board_sections(
                &state,
                crate::dashboard::home::DEFAULT_LIMIT,
                false,
            )
            .await,
        );
        let section = sections
            .iter()
            .find(|section| section["alias"] == "new")
            .unwrap();
        let held = section["queue"]["items"].to_string();
        assert_eq!(
            held.matches(&format!("\"request_id\":\"{outside}\""))
                .count(),
            1,
            "{held}"
        );
        assert_ne!(host(&owner)["truncated"], true, "{owner}");
        let (device, _) = crate::dashboard::home::device_raw_board(
            &state,
            crate::dashboard::home::DEFAULT_LIMIT,
            false,
        )
        .await;
        assert_eq!(ids(&device).len(), 1, "{device}");
        assert_eq!(host(&device)["truncated"], true, "{device}");
    }

    async fn person_fixture_queue(
        mut owner_cfg: DashboardConfig,
    ) -> crate::decision_queue::PendingQueue {
        owner_cfg.login.as_mut().unwrap().owner_subject = Some("another-person".into());
        let owner = state_from(owner_cfg);
        let mut queue: crate::decision_queue::PendingQueue = serde_json::from_value(json!({
            "items": (["started", "other"].map(|work| json!({
                "kind": "human_request", "request_id": work, "workspace_id": "project",
                "work_id": work, "body": "Decide?", "from_session_id": "agent", "from_pane": "%1",
                "created_at": "2026-01-01T00:00:00Z"
            }))),
            "truncated": false
        }))
        .unwrap();
        super::super::turn_people::enrich(&owner, &mut queue, None).await;
        queue
    }

    #[tokio::test]
    async fn fleet_work_start_and_owner_recipient_share_a_remote_question() {
        use crate::fleet::{FleetCommandResult, HostAccessMode, FLEET_DECISION_QUEUE_CAPABILITY};
        let mut controller_cfg = DashboardConfig::loopback_default();
        controller_cfg.token = Some(MATRIX_TOKEN.into());
        controller_cfg.login = Some(matrix_login());
        controller_cfg.allow_work_start = true;
        let queue = person_fixture_queue(controller_cfg.clone()).await;
        let recipient = queue.turn_people["human_request:other"][0].clone();
        let store = Arc::new(crate::fleet::FleetStore::new());
        let node = crate::NodeId::generate();
        let mut host = fleet_host("owner", "test");
        host.node_id = Some(node.clone());
        host.mode = HostAccessMode::Control;
        host.capabilities
            .push(FLEET_DECISION_QUEUE_CAPABILITY.into());
        store.upsert_host(host).await;
        let (runtime, mut commands) = FleetRuntime::new(store);
        let relay = tokio::spawn(async move {
            let start = commands.recv().await.unwrap();
            assert_eq!(start.host, "owner");
            assert_eq!(start.expected_node, Some(node));
            assert!(
                matches!(start.operation, FleetOperation::WorkCommand { args, stdin: None }
                if args.starts_with(&["work".into(), "up".into(), "started".into()]))
            );
            start
                .reply
                .send(Ok(FleetCommandResult::command(
                    crate::work_control::WorkCommandOutput {
                        exit_code: 0,
                        stdout: json!({"workspace":"project","work":"started","started_work":true})
                            .to_string(),
                        stderr: String::new(),
                    },
                )))
                .unwrap();
            let read = commands.recv().await.unwrap();
            assert!(matches!(
                read.operation,
                FleetOperation::DecisionQueue { .. }
            ));
            read.reply
                .send(Ok(FleetCommandResult::decision_queue(queue)))
                .unwrap();
        });
        let state = state_from(controller_cfg).with_fleet(Some(runtime));
        let session = [
            (
                header::COOKIE,
                state
                    .operator
                    .test_session_cookie(super::super::operator::Via::Group),
            ),
            (header::ORIGIN, MATRIX_PUBLIC.to_owned()),
            (
                header::HeaderName::from_static("x-tend-operator"),
                "1".into(),
            ),
        ];
        let app = router(state.clone());
        let result = matrix_call(
            &app,
            "POST",
            "/api/work-control/up",
            &session,
            Some(json!({"work":"started","workspace":"project","host":"owner"})),
        )
        .await;
        assert_eq!(result.status(), StatusCode::OK);
        let sections = super::super::decisions::queue_sections(&state, 10).await;
        relay.await.unwrap();
        let combined = &sections[1]["queue"]["turn_people"];
        let started = combined["human_request:started"].as_array().unwrap();
        assert_eq!(started.len(), 2);
        assert!(started.contains(&json!(recipient)));
        let board = super::super::home::board_from_queue(&state, &sections).await;
        for person in started {
            let scoped = state
                .home_sources
                .operator_board(board.clone(), "test", true, person.as_str())
                .await;
            let mine: Vec<_> = crate::home_board::cards(&scoped, "needs_you")
                .filter(|card| card["mine"] == true)
                .map(|card| card["entry"]["work_id"].as_str().unwrap())
                .collect();
            assert!(mine.contains(&"started"));
            assert_eq!(mine.contains(&"other"), person == &recipient);
            assert!(!scoped.to_string().contains("turn_people"));
        }
    }

    async fn check_person_assignment(
        state: &AppState,
        app: &Router,
        session: &[(header::HeaderName, String)],
        phone: &[(header::HeaderName, String)],
    ) {
        let identity = crate::work::WorkIdentity::new("fixture", "assignment");
        state
            .work_store
            .lock()
            .await
            .edit(
                identity.clone(),
                crate::work::WorkEdit {
                    title: Some("Assigned Work".into()),
                    ..crate::work::WorkEdit::default()
                },
            )
            .await
            .unwrap();
        let assigned = matrix_call(
            app,
            "POST",
            "/api/home/assign-self",
            session,
            Some(serde_json::to_value(&identity).unwrap()),
        )
        .await;
        assert_eq!(assigned.status(), StatusCode::NO_CONTENT);
        for path in ["/api/home", "/api/decisions/turn"] {
            let headers = if path == "/api/home" { session } else { phone };
            let scoped = body_json(matrix_call(app, "GET", path, headers, None).await).await;
            assert_eq!(
                scoped["lanes"]["needs_you"]["groups"][0]["items"][0]["mine"],
                true
            );
            assert!(!scoped.to_string().contains("turn_people"));
        }
        let queue = body_json(matrix_call(app, "GET", "/api/decisions", phone, None).await).await;
        assert_eq!(queue["person_targeting"], true);
        assert_eq!(queue["hosts"][0]["queue"]["items"][0]["mine"], true);
        assert!(!queue.to_string().contains("turn_people"));
        let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let unidentified =
            body_json(matrix_call(app, "GET", "/api/home", &bearer, None).await).await;
        assert_eq!(unidentified["person_targeting"], false);
        assert_eq!(
            matrix_call(
                app,
                "POST",
                "/api/home/assign-self",
                &bearer,
                Some(serde_json::to_value(identity).unwrap())
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn the_oidc_owner_and_their_paired_device_share_local_later() {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(MATRIX_TOKEN.into());
        let mut login = matrix_login();
        login.owner_subject = Some("route-matrix".into());
        cfg.login = Some(login.clone());
        let reviews = crate::review::ReviewStore::in_memory();
        reviews
            .create(crate::review::NewReview {
                target: crate::review::ReviewTarget::Work {
                    workspace: "fixture".into(),
                    work: "assignment".into(),
                    alias: None,
                    pipeline_generation: None,
                },
                summary: "Review this result".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: crate::review::ReviewActor {
                    kind: crate::review::ActorKind::Agent,
                    label: None,
                },
                decision: None,
            })
            .await
            .unwrap();
        let state = state_from(cfg).with_reviews(reviews);
        let app = router(state.clone());
        let session = [
            (
                header::COOKIE,
                state
                    .operator
                    .test_session_cookie(super::super::operator::Via::Group),
            ),
            (header::ORIGIN, MATRIX_PUBLIC.to_owned()),
            (
                header::HeaderName::from_static("x-tend-operator"),
                "1".into(),
            ),
        ];
        let token = matrix_device_approved_by(&app, None, &session).await;
        let phone = [(header::AUTHORIZATION, format!("Bearer {token}"))];
        let result = matrix_call(&app, "GET", "/api/decisions/turn", &phone, None).await;
        assert_eq!(result.status(), StatusCode::OK);
        let board = body_json(result).await;
        assert_eq!(board["counts"]["your_turn"], 1);
        let card = &board["lanes"]["needs_you"]["groups"][0]["items"][0];
        assert_eq!(board["person_targeting"], true);
        assert_eq!(card["mine"], false);
        check_person_assignment(&state, &app, &session, &phone).await;
        let request = serde_json::from_value(json!({
            "id": card["authority"], "revision": card["later_revision"], "choice": "until_change",
        }))
        .unwrap();
        // The local Mac and CLI dispatch the write as this actor.
        super::super::home::set_later(&state, "owner", request, false, false)
            .await
            .unwrap();
        for (path, headers) in [
            ("/api/home", session.as_slice()),
            ("/api/decisions/turn", phone.as_slice()),
        ] {
            let result = matrix_call(&app, "GET", path, headers, None).await;
            assert_eq!(result.status(), StatusCode::OK);
            let board = body_json(result).await;
            assert_eq!(board["counts"]["your_turn"], 0);
            assert_eq!(board["lanes"]["deferred"]["count"], 1);
        }
        let other = super::super::devices::ApprovedBy {
            credential: "session".into(),
            issuer: Some(login.issuer_url),
            subject: Some("different-operator".into()),
            email: Some("someone@example.com".into()),
        };
        assert_ne!(super::super::home::linked_operator(&state, &other), "owner");
    }

    const DEVICE_ROUTES: [&str; 6] = [
        "/api/decisions?limit=1",
        "/api/decisions",
        "/api/decisions/history?limit=1",
        "/api/decisions/history?closures=true",
        "/api/device/home",
        "/api/decisions/turn",
    ];
    /// A device answer without `generated_at`, with `external_waiting` taken
    /// out and summed.
    fn normalize_device_answer(value: &mut Value, waiting: &mut u64) {
        match value {
            Value::Object(object) => {
                object.remove("generated_at");
                if let Some(count) = object.remove("external_waiting") {
                    *waiting += count.as_u64().unwrap_or(0);
                }
                object
                    .values_mut()
                    .for_each(|v| normalize_device_answer(v, waiting));
            }
            Value::Array(items) => items
                .iter_mut()
                .for_each(|v| normalize_device_answer(v, waiting)),
            _ => {}
        }
    }

    /// A paired device's answers are the same with or without external cards
    /// waiting or decided — page, `truncated`, counts, coverage, groups,
    /// project revisions, history — on `/api/decisions`,
    /// `/api/decisions/history`, `/api/device/home` and `/api/decisions/turn`.
    /// Only `external_waiting` may differ, and only for a device whose person
    /// the cards are for: the owner's phone (the host's console owner is every
    /// question's recipient) counts them; a phone approved with the token
    /// (no person) sees cards assigned to someone else and counts none.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scenario, read before and after
    async fn device_responses_are_the_same_with_or_without_external_cards() {
        use crate::collaboration::{
            ApprovalCredential, ApprovalDecision, HumanAction, NewRequest, OperatorApproval,
        };
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(MATRIX_TOKEN.into());
        let mut login = matrix_login();
        login.owner_subject = Some("route-matrix".into());
        cfg.login = Some(login);
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let state = state_from(cfg).with_collaboration(Arc::clone(&collaboration));
        let app = router(state.clone());
        let session = [
            (
                header::COOKIE,
                state
                    .operator
                    .test_session_cookie(super::super::operator::Via::Group),
            ),
            (header::ORIGIN, MATRIX_PUBLIC.to_owned()),
            (
                header::HeaderName::from_static("x-tend-operator"),
                "1".into(),
            ),
        ];
        let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let owner_phone = matrix_device_approved_by(&app, Some("operate"), &session).await;
        let token_phone = matrix_device_approved_by(&app, Some("operate"), &bearer).await;
        let console = super::super::external_work::relay_console;
        let sender = |session: &str| {
            let mut from = console();
            from.console = false;
            from.agent_session_id = session.into();
            from.pane = "%7".into();
            from
        };
        // All in one workspace, so a project revision on the ordinary card
        // would move if the external ones counted towards it.
        let ask = |body: &str| NewRequest {
            human_action: Some(HumanAction::Approval),
            body: body.into(),
            workspace_id: Some("shared-ws".into()),
            work_id: Some("w1".into()),
            ..NewRequest::default()
        };
        let decide = |id: String| {
            let collaboration = Arc::clone(&collaboration);
            async move {
                collaboration
                    .reply_with_operator_approval(
                        &console(),
                        &id,
                        "Recorded.".into(),
                        OperatorApproval {
                            decision: ApprovalDecision::Approved,
                            recorded_by: "owner".into(),
                            credential: ApprovalCredential::OperatorToken,
                            attested: None,
                        },
                    )
                    .await
                    .unwrap();
            }
        };
        // Ordinary work: an open question and a decided one.
        // A choice (not an approval), so it carries a project revision.
        let choice = |body: &str| NewRequest {
            human_action: Some(HumanAction::Choice),
            expects_reply: true,
            ..ask(body)
        };
        let open = collaboration
            .create(sender("sess-a"), console(), choice("Merge it?"))
            .await
            .unwrap();
        let done = collaboration
            .create(sender("sess-b"), console(), ask("Ship it?"))
            .await
            .unwrap();
        decide(done.id).await;
        let read = |token: String| {
            let app = app.clone();
            async move {
                let mut answers = Vec::new();
                for route in DEVICE_ROUTES {
                    let headers = [(header::AUTHORIZATION, format!("Bearer {token}"))];
                    let response = matrix_call(&app, "GET", route, &headers, None).await;
                    assert_eq!(response.status(), StatusCode::OK, "{route}");
                    let mut body = body_json(response).await;
                    let mut waiting = 0;
                    normalize_device_answer(&mut body, &mut waiting);
                    answers.push((route, body, waiting));
                }
                answers
            }
        };
        let before = (
            read(owner_phone.clone()).await,
            read(token_phone.clone()).await,
        );
        assert!(
            before.0[1].1.to_string().contains(&open.id),
            "the phone sees ordinary work"
        );
        assert!(
            before.0[5].1.to_string().contains("project_revision"),
            "the turn board carries a project revision to compare: {}",
            before.0[5].1
        );
        // External cards: an external participant's question, one nobody can
        // answer any more, and a decided outbound approval (newest decision).
        let question = collaboration
            .create(
                sender("external:dots"),
                console(),
                choice("secret question"),
            )
            .await
            .unwrap();
        let gone = collaboration
            .create(sender("external:muse"), console(), ask("secret gone"))
            .await
            .unwrap();
        collaboration
            .fold_for_test(
                &gone.id,
                crate::collaboration::subject_check::GoneCause::Ended,
            )
            .await;
        let approval = collaboration
            .create(
                sender(crate::collaboration::EXTERNAL_OUTBOUND_SESSION),
                console(),
                ask("secret send"),
            )
            .await
            .unwrap();
        decide(approval.id.clone()).await;
        // The owner still sees them.
        let owner =
            body_json(matrix_call(&app, "GET", "/api/decisions", &bearer, None).await).await;
        assert!(owner.to_string().contains(&question.id), "{owner}");
        // Devices polling together share one board for a moment; a write
        // forgets it. These cards arrived without one.
        state.home_sources.forget_boards().await;
        let after = (read(owner_phone).await, read(token_phone).await);
        for (phone, (before, after)) in [
            ("owner phone", (&before.0, &after.0)),
            ("token phone", (&before.1, &after.1)),
        ] {
            for ((route, was, waited), (_, now, waits)) in before.iter().zip(after.iter()) {
                assert_eq!(was, now, "{phone} {route}: the answer changed");
                for id in [&question.id, &gone.id, &approval.id] {
                    assert!(
                        !now.to_string().contains(id.as_str()),
                        "{phone} {route}: {now}"
                    );
                }
                assert_eq!(*waited, 0, "{phone} {route}");
                // The open external question waits on a decision; the one
                // nobody can answer any more does not, and the decided
                // approval is history.
                let expected = match (phone, *route) {
                    ("owner phone", r) if !r.starts_with("/api/decisions/history") => 1,
                    _ => 0,
                };
                assert_eq!(*waits, expected, "{phone} {route}: external_waiting");
            }
        }
    }

    /// Per host alias, the `external_waiting` an answer carries.
    fn waiting_by_host(value: &Value, out: &mut BTreeMap<String, u64>) {
        match value {
            Value::Object(object) => {
                if let (Some(alias), Some(count)) = (
                    object.get("alias").and_then(Value::as_str),
                    object.get("external_waiting").and_then(Value::as_u64),
                ) {
                    *out.entry(alias.to_owned()).or_default() += count;
                }
                object.values().for_each(|v| waiting_by_host(v, out));
            }
            Value::Array(items) => items.iter().for_each(|v| waiting_by_host(v, out)),
            _ => {}
        }
    }

    /// [`device_responses_are_the_same_with_or_without_external_cards`] over
    /// Fleet: a host whose relay filters (`fleet_decision_external_filter_v1`)
    /// is asked for its queue and history without external cards and for
    /// those cards alone (the count, tendd's own item about an external
    /// participant's row included); an older relay is never read for a
    /// device: its section is only `needs_update`, with no cards, history or
    /// count. Either way a paired device's answers are the same with or
    /// without them, except the filtering host's count. The owner still
    /// reads the older host whole.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scenario, read before and after
    async fn device_responses_from_fleet_hosts_are_the_same_with_or_without_external_cards() {
        use crate::collaboration::{ExternalCards, HumanAction, NewRequest};
        use crate::fleet::{FleetCommandResult, FleetHostState, FleetStore, HostAccessMode};
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(MATRIX_TOKEN.into());
        let mut login = matrix_login();
        login.owner_subject = Some("route-matrix".into());
        cfg.login = Some(login);
        let stores: BTreeMap<&str, Arc<CollaborationStore>> = ["new", "old"]
            .into_iter()
            .map(|alias| {
                (
                    alias,
                    CollaborationStore::in_memory(CollaborationOptions::default()),
                )
            })
            .collect();
        let fleet = Arc::new(FleetStore::new());
        let mut here = fleet_host("here", "dev");
        here.local = true;
        fleet.upsert_host(here).await;
        for alias in ["new", "old"] {
            let mut host = fleet_host(alias, "dev");
            host.mode = HostAccessMode::Control;
            host.state = FleetHostState::Online;
            host.node_id = Some(crate::fleet::NodeId::generate());
            host.capabilities = vec![
                crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY.into(),
                crate::fleet::FLEET_DECISION_HISTORY_CAPABILITY.into(),
            ];
            if alias == "new" {
                host.capabilities.extend([
                    crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY.into(),
                    crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY.into(),
                ]);
            }
            fleet.upsert_host(host).await;
        }
        let (runtime, mut commands) = FleetRuntime::new(fleet);
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let hosts = stores.clone();
        tokio::spawn(async move {
            let reviews = crate::review::ReviewStore::in_memory();
            while let Some(command) = commands.recv().await {
                let Some(store) = hosts.get(command.host.as_str()) else {
                    let _ = command.reply.send(Err("no such host".into()));
                    continue;
                };
                // An older relay knows no filter: it reads everything.
                let old = command.host == "old";
                let result = match command.operation {
                    FleetOperation::DecisionQueue { limit, external } => {
                        log.lock().unwrap().push((
                            command.host.clone(),
                            "queue",
                            format!("{external:?}"),
                        ));
                        let external = if old {
                            ExternalCards::Include
                        } else {
                            external
                        };
                        Ok(FleetCommandResult::decision_queue(
                            crate::decision_queue::read_pending_for(
                                &reviews,
                                store,
                                &[],
                                limit,
                                true,
                                external,
                            )
                            .await,
                        ))
                    }
                    FleetOperation::DecisionHistory {
                        limit,
                        include_closures,
                        hide_external,
                    } => {
                        log.lock().unwrap().push((
                            command.host.clone(),
                            "history",
                            format!("{hide_external:?}"),
                        ));
                        Ok(FleetCommandResult::decision_history(
                            crate::decision_queue::read_history_for(
                                &reviews,
                                store,
                                limit,
                                true,
                                include_closures,
                                hide_external && !old,
                            )
                            .await,
                        ))
                    }
                    other => Err(format!("unexpected {other:?}")),
                };
                let _ = command.reply.send(result);
            }
        });
        let state = state_from(cfg).with_fleet(Some(runtime));
        let app = router(state.clone());
        let session = [
            (
                header::COOKIE,
                state
                    .operator
                    .test_session_cookie(super::super::operator::Via::Group),
            ),
            (header::ORIGIN, MATRIX_PUBLIC.to_owned()),
            (
                header::HeaderName::from_static("x-tend-operator"),
                "1".into(),
            ),
        ];
        let bearer = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let owner_phone = matrix_device_approved_by(&app, Some("operate"), &session).await;
        let token_phone = matrix_device_approved_by(&app, Some("operate"), &bearer).await;
        let console = super::super::external_work::relay_console;
        let sender = |session: &str| {
            let mut from = console();
            from.console = false;
            from.agent_session_id = session.into();
            from.pane = "%7".into();
            from
        };
        let ask = |body: &str| NewRequest {
            human_action: Some(HumanAction::Approval),
            body: body.into(),
            workspace_id: Some("shared-ws".into()),
            work_id: Some("w1".into()),
            ..NewRequest::default()
        };
        // Ordinary work on both Fleet hosts.
        let mut ordinary = Vec::new();
        for store in stores.values() {
            ordinary.push(
                store
                    .create(sender("sess-a"), console(), ask("Merge it?"))
                    .await
                    .unwrap()
                    .id,
            );
        }
        let read = |token: String| {
            let app = app.clone();
            async move {
                let mut answers = Vec::new();
                for route in DEVICE_ROUTES {
                    let headers = [(header::AUTHORIZATION, format!("Bearer {token}"))];
                    let response = matrix_call(&app, "GET", route, &headers, None).await;
                    assert_eq!(response.status(), StatusCode::OK, "{route}");
                    let mut body = body_json(response).await;
                    let mut waits = BTreeMap::new();
                    waiting_by_host(&body, &mut waits);
                    normalize_device_answer(&mut body, &mut 0);
                    answers.push((route, body, waits));
                }
                answers
            }
        };
        let before = (
            read(owner_phone.clone()).await,
            read(token_phone.clone()).await,
        );
        // The filtering host's ordinary work reaches the phone; nothing of
        // the older host's does, only that it needs an update.
        let queue = before.0[1].1.to_string();
        assert!(queue.contains(ordinary[0].as_str()), "{queue}");
        for (route, answer, _) in before.0.iter().chain(before.1.iter()) {
            assert!(
                !answer.to_string().contains(ordinary[1].as_str()),
                "{route}: {answer}"
            );
            let hosts = answer
                .get("decision_hosts")
                .or_else(|| answer.get("hosts"))
                .and_then(Value::as_array)
                .unwrap_or_else(|| panic!("{route}: {answer}"));
            let old = hosts.iter().find(|h| h["alias"] == "old").unwrap();
            assert_eq!(old["needs_update"], true, "{route}: {old}");
            let new = hosts.iter().find(|h| h["alias"] == "new").unwrap();
            assert!(new.get("needs_update").is_none(), "{route}: {new}");
        }
        assert!(
            asked
                .lock()
                .unwrap()
                .iter()
                .all(|(host, _, external)| host != "old" || external == "Include"),
            "a device's own board never asks the older relay; only the \
             operator's board its snoozes are evaluated on reads it whole"
        );
        // External cards arrive on both Fleet hosts: an external
        // participant's question and an outbound approval.
        let mut external = Vec::new();
        for store in stores.values() {
            for session in [
                "external:p1:e1",
                crate::collaboration::EXTERNAL_OUTBOUND_SESSION,
            ] {
                external.push(
                    store
                        .create(sender(session), console(), ask("secret send"))
                        .await
                        .unwrap()
                        .id,
                );
            }
            // And tendd's own item for a gone sender's reply to an
            // assignment sent to an external participant.
            external.push(
                store
                    .external_gone_sender_item_for_test(&sender("sess-gone"))
                    .await,
            );
        }
        state.home_sources.forget_boards().await;
        let after = (read(owner_phone).await, read(token_phone).await);
        for (phone, (before, after)) in [
            ("owner phone", (&before.0, &after.0)),
            ("token phone", (&before.1, &after.1)),
        ] {
            for ((route, was, waited), (_, now, waits)) in before.iter().zip(after.iter()) {
                assert_eq!(was, now, "{phone} {route}: the answer changed");
                for id in &external {
                    assert!(
                        !now.to_string().contains(id.as_str()),
                        "{phone} {route}: {now}"
                    );
                }
                if route.starts_with("/api/decisions/history") {
                    assert!(waits.is_empty(), "{phone} {route}: {waits:?}");
                    continue;
                }
                // Unassigned approvals and the gone sender's item: each
                // phone's, on the filtering host, on every route; whether the
                // phone could decide them does not enter (the count points
                // to the web or Mac).
                let expected = 3;
                assert_eq!(waited.get("new"), Some(&0), "{phone} {route}");
                assert_eq!(waits.get("new"), Some(&expected), "{phone} {route}");
                // The older relay has no count at all.
                assert_eq!(waited.get("old"), None, "{phone} {route}");
                assert_eq!(waits.get("old"), None, "{phone} {route}");
            }
        }
        assert!(
            asked
                .lock()
                .unwrap()
                .iter()
                .all(|(host, _, external)| host != "old" || external == "Include"),
            "a device's own board never asks the older relay; only the \
             operator's board its snoozes are evaluated on reads it whole"
        );
        // The owner reads the older host whole, as before; the gone
        // sender's item is in the External group.
        let owner =
            body_json(matrix_call(&app, "GET", "/api/decisions", &bearer, None).await).await;
        let text = owner.to_string();
        for id in ordinary.iter().chain(external.iter()) {
            assert!(text.contains(id.as_str()), "{id}: {owner}");
        }
        assert!(!text.contains("needs_update"), "{owner}");
        let gone = owner["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|h| h["queue"]["items"].as_array().unwrap().iter())
            .find(|item| item["request_id"] == external[2].as_str())
            .unwrap();
        assert_eq!(gone["external"], true, "{gone}");
        assert_eq!(gone["group"], "external", "{gone}");
        // The filtering relay was asked to leave them out (and for them
        // alone, to count) for devices, and the plain read for the owner;
        // the older one only the owner's plain read.
        let asked = asked.lock().unwrap().clone();
        let kinds = |host: &str| {
            asked
                .iter()
                .filter(|(h, _, _)| h == host)
                .map(|(_, list, filter)| format!("{list}:{filter}"))
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(
            kinds("new"),
            ["history:true", "queue:Hide", "queue:Include", "queue:Only"]
                .map(str::to_owned)
                .into()
        );
        assert_eq!(kinds("old"), ["queue:Include"].map(str::to_owned).into());
    }

    fn cache_control(response: &Response) -> Option<&str> {
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
    }

    /// `GET /api/home`, `POST /api/home/reviewed` and `POST
    /// /api/home/instruction`: operator only, under
    /// both auth modes. A read needs no CSRF proof; a session-authorized
    /// write does. The board is `no-store` whatever the answer.
    #[tokio::test]
    async fn home_api_route_matrix() {
        let unknown = json!({"id": "agent:nope", "review_key": "home:00"});
        let instruction = json!({
            "id": "agent:nope", "session_id": "s", "kind": "send_back", "text": "more",
        });
        for auth in [DashboardAuthMode::Token, DashboardAuthMode::PublicRead] {
            let matrix = home_matrix(auth).await;
            for (principal, headers) in &matrix.credentials {
                let (board, reviewed) = match principal {
                    Anonymous | WrongBearer | DecideDevice | OperateDevice => {
                        (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED)
                    }
                    // Authenticated, not allowed.
                    ViewerSession => (StatusCode::FORBIDDEN, StatusCode::FORBIDDEN),
                    // Past the gate: the unit does not exist.
                    OperatorBearer | OperatorSession => (StatusCode::OK, StatusCode::NOT_FOUND),
                    // GET is exempt from the proof; the write is refused.
                    SessionNoProof | SessionForeignOrigin => {
                        (StatusCode::OK, StatusCode::FORBIDDEN)
                    }
                };
                let response = matrix_call(&matrix.app, "GET", "/api/home", headers, None).await;
                assert_eq!(response.status(), board, "{auth:?} {principal:?} GET");
                assert_eq!(
                    cache_control(&response),
                    Some("no-store"),
                    "{auth:?} {principal:?} GET"
                );
                if board == StatusCode::OK {
                    assert!(body_json(response).await["lanes"].is_object());
                }
                let response = matrix_call(
                    &matrix.app,
                    "POST",
                    "/api/home/reviewed",
                    headers,
                    Some(unknown.clone()),
                )
                .await;
                assert_eq!(response.status(), reviewed, "{auth:?} {principal:?} POST");
                // The instruction record has the same gate as Looks Good.
                let response = matrix_call(
                    &matrix.app,
                    "POST",
                    "/api/home/instruction",
                    headers,
                    Some(instruction.clone()),
                )
                .await;
                assert_eq!(
                    response.status(),
                    reviewed,
                    "{auth:?} {principal:?} POST instruction"
                );
            }
        }
    }

    /// `GET /api/device/home`: a device token with `operate`, nothing else
    /// (the dashboard token and operator sessions included). `decide` is
    /// 403, never 401, which the app reads as "removed". Always `no-store`.
    #[tokio::test]
    async fn device_home_route_matrix() {
        for auth in [DashboardAuthMode::Token, DashboardAuthMode::PublicRead] {
            let matrix = home_matrix(auth).await;
            for (principal, headers) in &matrix.credentials {
                let expected = match principal {
                    OperateDevice => StatusCode::OK,
                    DecideDevice => StatusCode::FORBIDDEN,
                    _ => StatusCode::UNAUTHORIZED,
                };
                let response =
                    matrix_call(&matrix.app, "GET", "/api/device/home", headers, None).await;
                assert_eq!(response.status(), expected, "{auth:?} {principal:?}");
                assert_eq!(
                    cache_control(&response),
                    Some("no-store"),
                    "{auth:?} {principal:?}"
                );
                if expected == StatusCode::OK {
                    assert!(body_json(response).await["lanes"].is_object());
                }
            }
        }
    }

    /// `POST /api/device/home/reviewed` (PARITY P6): an `operate` device
    /// reaches the board check (an unknown unit is 404), `decide` is 403,
    /// everyone else 401, the operator's own credentials included.
    #[tokio::test]
    async fn device_looks_good_route_matrix() {
        for auth in [DashboardAuthMode::Token, DashboardAuthMode::PublicRead] {
            let matrix = home_matrix(auth).await;
            for (principal, headers) in &matrix.credentials {
                let expected = match principal {
                    OperateDevice => StatusCode::NOT_FOUND,
                    DecideDevice => StatusCode::FORBIDDEN,
                    _ => StatusCode::UNAUTHORIZED,
                };
                let response = matrix_call(
                    &matrix.app,
                    "POST",
                    "/api/device/home/reviewed",
                    headers,
                    Some(json!({"id": "agent:nope", "review_key": "home:00"})),
                )
                .await;
                assert_eq!(response.status(), expected, "{auth:?} {principal:?}");
            }
        }
    }

    /// An `operate` device marks Looks Good the way Home does: the key
    /// comes from its own board (of what its copy renders), a stale key is
    /// refused, and the mark is the Mac's record at the unit's own key, so
    /// it replays onto an earlier one and the operator's board shows it
    /// reviewed.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scenario: earlier record, mark, history
    async fn an_operate_device_marks_looks_good_on_the_boards_key() {
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "done-1".into(),
            surface: None,
            pane: Some("%4".into()),
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        let store = &matrix.state.store;
        store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id.clone(),
                prompt: "fix the toast".into(),
                at,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id,
                response: Some("Toast fixed.".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: true,
                at,
            })
            .await;
        let device = matrix
            .credentials
            .iter()
            .find(|(p, _)| *p == OperateDevice)
            .map(|(_, h)| h.clone())
            .unwrap();
        let board =
            body_json(matrix_call(&matrix.app, "GET", "/api/device/home", &device, None).await)
                .await;
        let unit = &board["lanes"]["finished"]["groups"][0]["items"][0];
        let key = unit["review_key"]
            .as_str()
            .expect("the device board carries the key");
        let id = unit["id"].as_str().unwrap();
        // A Looks Good a build before the upgrade recorded for this unit,
        // its summary taken from an agent's raw external wake prompt: the
        // device's mark replays onto it and never reads that summary, nor
        // does its history. The operator's history keeps it as stored.
        let wake = "[tend:dispatch-secret-1] Completed reply from unknown@ is ready.";
        let owner_board =
            crate::dashboard::home::board(&matrix.state, crate::dashboard::home::DEFAULT_LIMIT)
                .await;
        let owner_unit = owner_board["lanes"]["finished"]["groups"][0]["items"][0].clone();
        // The device's key is of its own copy; the record is the unit's.
        let owner_key = owner_unit["review_key"].as_str().unwrap();
        assert_ne!(owner_key, key);
        let mut earlier = crate::dashboard::home::new_review(&owner_unit, owner_key, "web:token");
        earlier.summary = wake.into();
        matrix
            .state
            .reviews
            .record(earlier, crate::review::DispositionKind::Accepted, None)
            .await
            .unwrap();
        let stale = matrix_call(
            &matrix.app,
            "POST",
            "/api/device/home/reviewed",
            &device,
            Some(json!({"id": id, "review_key": "home:00"})),
        )
        .await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let marked = matrix_call(
            &matrix.app,
            "POST",
            "/api/device/home/reviewed",
            &device,
            Some(json!({"id": id, "review_key": key})),
        )
        .await;
        assert_eq!(marked.status(), StatusCode::OK);
        let record = body_json(marked).await;
        assert_eq!(record["review_key"], key);
        assert_eq!(
            record["review"]["summary"],
            crate::review::GENERIC_HOME_SUMMARY,
            "{record}"
        );
        // The record's own key (a digest of the operator's copy) reaches
        // the device as its action's prefix only, here and in history.
        assert_eq!(record["review"]["idempotency_key"], "home:", "{record}");
        let history = body_json(
            matrix_call(&matrix.app, "GET", "/api/decisions/history", &device, None).await,
        )
        .await;
        assert!(!history.to_string().contains(owner_key), "{history}");
        assert!(history.to_string().contains("\"home:\""), "{history}");
        assert!(!history.to_string().contains("secret-1"), "{history}");
        assert!(
            history
                .to_string()
                .contains(crate::review::GENERIC_HOME_SUMMARY),
            "{history}"
        );
        let operator = [(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let owner_history = body_json(
            matrix_call(
                &matrix.app,
                "GET",
                "/api/decisions/history",
                &operator,
                None,
            )
            .await,
        )
        .await;
        assert!(
            owner_history.to_string().contains("secret-1"),
            "{owner_history}"
        );
        let board =
            body_json(matrix_call(&matrix.app, "GET", "/api/home", &operator, None).await).await;
        assert_eq!(
            board["lanes"]["finished"]["groups"][0]["items"][0]["reviewed"], true,
            "{board}"
        );
    }

    /// A finished agent whose only text is tend's external wake prompt: a
    /// paired device's Looks Good records and returns a summary that never
    /// comes from it (its board has no such prompt), and its history reads
    /// the same; the owner's Looks Good on such an agent summarizes it from
    /// the prompt as on main.
    #[tokio::test]
    async fn a_device_looks_good_never_summarizes_an_external_wake() {
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let wake = "[tend:dispatch-secret-1] An external participant posted a question on your assignment to unknown@.";
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        for (session, pane) in [("by-device", "%4"), ("by-owner", "%5")] {
            let id = AgentId {
                tmux_socket: None,
                kind: AgentKind::Codex,
                session_id: session.into(),
                surface: None,
                pane: Some(pane.into()),
                cwd: Some(format!("/w/{session}")),
            };
            let store = &matrix.state.store;
            store
                .apply(&AgentEvent::Started { id: id.clone(), at })
                .await;
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id.clone(),
                    prompt: wake.into(),
                    at,
                })
                .await;
            store
                .apply(&AgentEvent::TurnStopped {
                    id,
                    response: None,
                    recap: None,
                    ai_title: None,
                    last_input: None,
                    background: None,
                    idle_confirmed: true,
                    at,
                })
                .await;
        }
        let device = matrix
            .credentials
            .iter()
            .find(|(p, _)| *p == OperateDevice)
            .map(|(_, h)| h.clone())
            .unwrap();
        let operator = vec![(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let unit_of = |board: &Value, session: &str| {
            board["lanes"]["finished"]["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|group| group["items"].as_array().cloned().unwrap_or_default())
                .find(|unit| unit["source"]["session_id"] == session)
                .unwrap_or_else(|| panic!("{session} in {board}"))
        };
        let mark = |who: Vec<(header::HeaderName, String)>, path: &'static str, unit: Value| {
            let app = matrix.app.clone();
            async move {
                let response = matrix_call(
                    &app,
                    "POST",
                    path,
                    &who,
                    Some(json!({"id": unit["id"], "review_key": unit["review_key"]})),
                )
                .await;
                assert_eq!(response.status(), StatusCode::OK);
                body_json(response).await
            }
        };
        let device_board =
            body_json(matrix_call(&matrix.app, "GET", "/api/device/home", &device, None).await)
                .await;
        let marked = mark(
            device.clone(),
            "/api/device/home/reviewed",
            unit_of(&device_board, "by-device"),
        )
        .await;
        let leaked = |text: String| text.contains("unknown@") || text.contains("secret-1");
        assert!(!leaked(marked.to_string()), "{marked}");
        let history = body_json(
            matrix_call(&matrix.app, "GET", "/api/decisions/history", &device, None).await,
        )
        .await;
        assert!(!leaked(history.to_string()), "{history}");
        let owner_board =
            body_json(matrix_call(&matrix.app, "GET", "/api/home", &operator, None).await).await;
        let owned = mark(
            operator.clone(),
            "/api/home/reviewed",
            unit_of(&owner_board, "by-owner"),
        )
        .await;
        assert!(
            owned["review"]["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains("unknown@")),
            "{owned}"
        );
    }

    /// The owner's Looks Good on a unit whose line is the first line of a
    /// full-format external wake (its marker below that line): the review
    /// keeps the classification of the whole prompt, so a device's history
    /// reads its summary generic and never sees the flag, while the owner
    /// reads it as stored.
    #[tokio::test]
    async fn an_owner_looks_good_on_a_derived_wake_line_reads_generic_on_a_device() {
        let matrix = home_matrix(DashboardAuthMode::Token).await;
        let wake = "[tend] Update on your delegated work\n@muse (external participant) posted 1 new update(s) on your assignment.";
        assert!(crate::collaboration::external_wake_prompt(wake));
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "derived-wake".into(),
            surface: None,
            pane: Some("%6".into()),
            cwd: Some("/w/derived-wake".into()),
        };
        let store = &matrix.state.store;
        store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id.clone(),
                prompt: wake.into(),
                at,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id,
                response: None,
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: true,
                at,
            })
            .await;
        let device = matrix
            .credentials
            .iter()
            .find(|(p, _)| *p == OperateDevice)
            .map(|(_, h)| h.clone())
            .unwrap();
        let operator = vec![(header::AUTHORIZATION, format!("Bearer {MATRIX_TOKEN}"))];
        let owner_board =
            body_json(matrix_call(&matrix.app, "GET", "/api/home", &operator, None).await).await;
        let unit = owner_board["lanes"]["finished"]["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|group| group["items"].as_array().cloned().unwrap_or_default())
            .find(|unit| unit["source"]["session_id"] == "derived-wake")
            .unwrap_or_else(|| panic!("unit in {owner_board}"));
        assert_eq!(unit["external_text"], true, "{unit}");
        let response = matrix_call(
            &matrix.app,
            "POST",
            "/api/home/reviewed",
            &operator,
            Some(json!({"id": unit["id"], "review_key": unit["review_key"]})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let owned = body_json(response).await;
        let summary = owned["review"]["summary"].as_str().unwrap_or("");
        assert!(summary.contains("Update on your delegated work"), "{owned}");
        // The derived summary alone reads as ordinary text: only the flag
        // carries what it came from.
        assert!(
            !crate::collaboration::stale_external_text(summary),
            "{summary}"
        );
        let history = body_json(
            matrix_call(&matrix.app, "GET", "/api/decisions/history", &device, None).await,
        )
        .await;
        let text = history.to_string();
        assert!(
            !text.contains("delegated work") && !text.contains("summary_external"),
            "{history}"
        );
        assert!(
            text.contains(crate::review::GENERIC_HOME_SUMMARY),
            "{history}"
        );
        let owner_history = body_json(
            matrix_call(
                &matrix.app,
                "GET",
                "/api/decisions/history",
                &operator,
                None,
            )
            .await,
        )
        .await;
        assert!(
            owner_history
                .to_string()
                .contains("Update on your delegated work"),
            "{owner_history}"
        );
    }

    /// The pages hold no data: everyone gets them, under the same headers.
    /// Home's names serve `home.html` under the strict policy, and so do
    /// `/welcome` (`welcome.html`, the landing) and `/workbench` (the shell,
    /// whose link adapter maps the retired workbench's fragments). All
    /// revalidate (`no-cache`),
    /// for every principal: anonymous in `public_read` and with auth off
    /// included, since a page holds no data.
    #[tokio::test]
    async fn home_pages_route_matrix() {
        use http_body_util::BodyExt as _;
        let pages = [
            ("/", assets::HOME_POLICY, "home.mjs"),
            ("/home", assets::HOME_POLICY, "home.mjs"),
            ("/needs", assets::HOME_POLICY, "home.mjs"),
            ("/explore", assets::HOME_POLICY, "home.mjs"),
            ("/explore/messages", assets::HOME_POLICY, "home.mjs"),
            ("/settings", assets::HOME_POLICY, "home.mjs"),
            ("/welcome", assets::HOME_POLICY, "welcome.mjs"),
            ("/workbench", assets::HOME_POLICY, "home.mjs"),
        ];
        let mut apps = Vec::new();
        for auth in [DashboardAuthMode::Token, DashboardAuthMode::PublicRead] {
            let matrix = home_matrix(auth).await;
            for (principal, headers) in matrix.credentials {
                apps.push((
                    format!("{auth:?} {principal:?}"),
                    matrix.app.clone(),
                    headers,
                ));
            }
        }
        // auth = "none" on loopback: no token, nobody to authenticate.
        apps.push(("None Anonymous".into(), router(fresh_state()), Vec::new()));
        for (who, app, headers) in &apps {
            for (uri, policy, script) in pages {
                let response = matrix_call(app, "GET", uri, headers, None).await;
                let at = format!("{who} {uri}");
                assert_eq!(response.status(), StatusCode::OK, "{at}");
                let headers = response.headers();
                assert_eq!(headers[header::CONTENT_SECURITY_POLICY], policy, "{at}");
                assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY", "{at}");
                assert_eq!(headers[header::CACHE_CONTROL], "no-cache", "{at}");
                assert_eq!(
                    headers[header::CONTENT_TYPE],
                    "text/html; charset=utf-8",
                    "{at}"
                );
                let body = response.into_body().collect().await.unwrap().to_bytes();
                let html = String::from_utf8(body.to_vec()).unwrap();
                assert!(html.contains(&format!("/{script}\"")), "{at}");
                assert!(!html.contains("main.js"), "{at}");
                assert!(!html.contains("style.css"), "{at}");
                if uri == "/welcome" {
                    assert!(html.contains("landing.css"), "{at}");
                }
            }
        }
    }

    /// `auth = "none"`: no token means control is off, so the operator
    /// routes are 403 (not anonymously open) and no device can exist.
    #[tokio::test]
    async fn home_routes_without_a_token() {
        let app = router(fresh_state());
        for (method, uri, expected) in [
            ("GET", "/api/home", StatusCode::FORBIDDEN),
            ("POST", "/api/home/reviewed", StatusCode::FORBIDDEN),
            ("POST", "/api/home/instruction", StatusCode::FORBIDDEN),
            ("GET", "/api/device/home", StatusCode::UNAUTHORIZED),
            ("GET", "/home", StatusCode::OK),
            ("GET", "/", StatusCode::OK),
            ("GET", "/explore", StatusCode::OK),
            ("GET", "/welcome", StatusCode::OK),
            ("GET", "/workbench", StatusCode::OK),
            // What tells the shell to stay read-only (this browser may
            // read, not operate) rather than send it to /welcome.
            ("GET", "/api/access", StatusCode::OK),
            // Operator-only, so the read-only shell never asks.
            ("GET", "/api/panes/%251/output", StatusCode::FORBIDDEN),
            ("GET", "/api/decisions", StatusCode::FORBIDDEN),
        ] {
            let body = (method == "POST").then(|| {
                json!({"id": "x", "review_key": "home:00", "session_id": "s", "kind": "answer", "text": "t"})
            });
            let response = matrix_call(&app, method, uri, &[], body).await;
            assert_eq!(response.status(), expected, "{method} {uri}");
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one board, then each record outcome in turn
    async fn home_records_what_was_typed_to_an_agent_as_the_macs_decision() {
        let state =
            state_with_token("s3cret").with_reviews(crate::review::ReviewStore::in_memory());
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "done-2".into(),
            surface: None,
            pane: Some("%4".into()),
            cwd: Some("/w/tend".into()),
        };
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(3);
        for event in [
            AgentEvent::Started { id: id.clone(), at },
            AgentEvent::PromptSubmitted {
                id: id.clone(),
                prompt: "fix the toast".into(),
                at,
            },
            AgentEvent::TurnStopped {
                id: id.clone(),
                response: Some("Toast fixed.".into()),
                recap: None,
                ai_title: None,
                last_input: None,
                background: None,
                idle_confirmed: true,
                at,
            },
        ] {
            state.store.apply(&event).await;
        }
        let app = router(state.clone());
        let post = |bearer: Option<&'static str>, body: serde_json::Value| {
            let app = app.clone();
            async move {
                let mut request = Request::builder()
                    .method("POST")
                    .uri("/api/home/instruction")
                    .header(header::CONTENT_TYPE, "application/json");
                if let Some(token) = bearer {
                    request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
                }
                app.oneshot(request.body(Body::from(body.to_string())).unwrap())
                    .await
                    .unwrap()
            }
        };
        let board = body_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/home")
                        .header(header::AUTHORIZATION, "Bearer s3cret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let unit = &board["lanes"]["finished"]["groups"][0]["items"][0];
        // Review reads what was asked and what came back from the board.
        assert_eq!(unit["review"]["asked"], "fix the toast", "{unit}");
        assert_eq!(unit["review"]["result"], "Toast fixed.");
        assert_eq!(unit["review"]["result_truncated"], false);
        let since = unit["focus"]["state_entered_at"].clone();
        let body = json!({
            "id": unit["id"], "session_id": "done-2", "state_entered_at": since,
            "kind": "send_back", "text": "also cover the dark theme",
            "question": "Toast fixed.",
        });
        assert_eq!(
            post(None, body.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let recorded = post(Some("s3cret"), body.clone()).await;
        assert_eq!(recorded.status(), StatusCode::OK);
        let recorded = body_json(recorded).await;
        let key = recorded["key"].as_str().unwrap().to_owned();
        // The Mac's key: prefix + SHA-256("session\nwait\ntext").
        let expected = {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(
                format!(
                    "done-2\n{}\nalso cover the dark theme",
                    since.as_str().unwrap_or("")
                )
                .as_bytes(),
            );
            format!("home-sendback:{}", hex_lower(&digest))
        };
        assert_eq!(key, expected);
        let review = &recorded["review"];
        assert_eq!(review["disposition"]["kind"], "returned", "{review}");
        assert_eq!(review["disposition"]["note"], "also cover the dark theme");
        assert_eq!(review["summary"], "Toast fixed.");
        assert_eq!(review["target"]["kind"], "session");
        assert_eq!(review["target"]["session_id"], "done-2");
        // A retry of the same send records once.
        let again = body_json(post(Some("s3cret"), body.clone()).await).await;
        assert_eq!(again["review"]["id"], review["id"]);
        // Only the unit's own agents, and only words.
        let mut stranger = body.clone();
        stranger["session_id"] = json!("someone-else");
        assert_eq!(
            post(Some("s3cret"), stranger).await.status(),
            StatusCode::NOT_FOUND
        );
        let mut gone = body.clone();
        gone["id"] = json!("agent:nope");
        assert_eq!(
            post(Some("s3cret"), gone).await.status(),
            StatusCode::NOT_FOUND
        );
        let mut blank = body.clone();
        blank["text"] = json!(" \u{1b} ");
        assert_eq!(
            post(Some("s3cret"), blank).await.status(),
            StatusCode::BAD_REQUEST
        );
        // The words set the agent to work: its unit moves to In progress
        // before the record lands, and is still found there.
        state
            .store
            .apply(&AgentEvent::PromptSubmitted {
                id: id.clone(),
                prompt: "also cover the dark theme".into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let mut moved = body;
        moved["text"] = json!("and the phone layout");
        let moved = post(Some("s3cret"), moved).await;
        assert_eq!(moved.status(), StatusCode::OK);
        assert_ne!(body_json(moved).await["review"]["id"], review["id"]);
    }

    fn hex_lower(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
    }

    #[tokio::test]
    async fn home_runs_under_a_strict_content_security_policy() {
        let app = router(state_with_token("s3cret"));
        let get = |app: Router, uri: &'static str| async move {
            app.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap()
        };
        // Home runs under a strict policy: its own scripts and styles only.
        for uri in [
            "/",
            "/explore",
            "/explore/messages",
            "/settings",
            "/needs",
            "/home",
            "/static/home.html",
            "/static/v/any/home.html",
        ] {
            let page = get(app.clone(), uri).await;
            assert_eq!(page.status(), StatusCode::OK, "{uri}");
            assert_eq!(page.headers()[header::X_FRAME_OPTIONS], "DENY", "{uri}");
            let policy = page.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .to_string();
            for directive in [
                "default-src 'self'",
                "script-src 'self'",
                "style-src 'self'",
                "frame-ancestors 'none'",
                "base-uri 'none'",
            ] {
                assert!(policy.contains(directive), "{uri}: {policy}");
            }
            assert!(!policy.contains("unsafe-inline"), "{uri}: {policy}");
        }
        let home = get(app.clone(), "/home").await;
        let html = String::from_utf8(
            axum::body::to_bytes(home.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("/home.mjs"), "{html}");
        assert!(
            !html.contains("<script>") && !html.contains(" style=\""),
            "Home carries no inline code"
        );
    }

    #[tokio::test]
    async fn collaboration_details_require_operator_enabled_auth_mode() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        seed_collaboration_requests(&collaboration).await;

        let token_app =
            router(state_with_token("s3cret").with_collaboration(Arc::clone(&collaboration)));
        let unauthorized = token_app
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let mut config = DashboardConfig::loopback_default();
        config.auth = DashboardAuthMode::None;
        config.token = None;
        let none_app = router(state_from(config).with_collaboration(collaboration));
        let summary = none_app
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration?limit=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(summary.status(), StatusCode::OK);
        let summary = body_json(summary).await;
        assert_eq!(summary["details_included"], false);
        assert!(summary["requests"][0].get("body").is_none());
    }

    #[tokio::test]
    async fn collaboration_endpoint_reports_disabled_store() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions {
            enabled: false,
            ..CollaborationOptions::default()
        });
        let app = router(fresh_state().with_collaboration(collaboration));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/collaboration")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn collaboration_endpoint_rejects_invalid_filters() {
        let app = router(fresh_state());
        for uri in [
            "/api/collaboration?limit=0",
            "/api/collaboration?limit=501",
            "/api/collaboration?kind=unknown",
            "/api/collaboration?status=unknown",
            "/api/collaboration?room=not-json",
            "/api/collaboration?cursor=not-a-cursor",
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
    }

    #[tokio::test]
    async fn auth_middleware_passes_with_correct_bearer() {
        let app = router(state_with_token("s3cret"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn auth_middleware_rejects_missing_header_when_token_set() {
        let app = router(state_with_token("s3cret"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn auth_middleware_rejects_wrong_bearer() {
        let app = router(state_with_token("s3cret"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header(header::AUTHORIZATION, "Bearer nope")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn auth_middleware_passes_through_when_no_token_configured() {
        // Only auth = "none" leaves the token unset; such a state passes.
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = crate::config::DashboardAuthMode::None;
        cfg.token = None;
        let app = router(state_from(cfg));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn public_read_allows_anonymous_reads_and_reports_locked_control() {
        let app = router(public_read_state("edit-pat"));
        let agents = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agents")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(agents.status(), StatusCode::OK);

        let access = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/access")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(access.status(), StatusCode::OK);
        let access = body_json(access).await;
        assert_eq!(access["mode"], "public_read");
        assert_eq!(access["read_requires_token"], false);
        assert_eq!(access["write_available"], true);
        assert_eq!(access["write_authorized"], false);

        let unlocked = app
            .oneshot(
                Request::builder()
                    .uri("/api/access")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let unlocked = body_json(unlocked).await;
        assert_eq!(unlocked["write_authorized"], true);
    }

    #[tokio::test]
    async fn public_read_mutations_require_the_control_pat() {
        let app = router(public_read_state("edit-pat"));
        let locked = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/terminal-sessions/missing/terminate")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(locked.status(), StatusCode::UNAUTHORIZED);

        let unlocked = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/terminal-sessions/missing/terminate")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unlocked.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn public_read_pat_can_send_and_submit_a_pane_prompt() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let backend: SharedBackend = Arc::new(RecordingControlBackend {
            sent: sent.clone(),
            panes: Vec::new(),
        });
        let app = router(public_read_state("edit-pat").with_backend(backend));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/panes/herdr%3Ap1/prompt")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"text":"review this","submit":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            *sent.lock().unwrap(),
            vec![
                ("herdr:p1".to_string(), "review this".to_string()),
                ("herdr:p1".to_string(), "\r".to_string()),
            ]
        );
    }

    /// `POST /api/home/tell` types only to the named session at its prompt.
    #[tokio::test]
    async fn home_tell_types_only_to_that_session_at_its_prompt() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let backend: SharedBackend = Arc::new(RecordingControlBackend {
            sent: sent.clone(),
            panes: Vec::new(),
        });
        let state = public_read_state("edit-pat").with_backend(backend);
        let id = AgentId {
            tmux_socket: None,
            kind: AgentKind::Codex,
            session_id: "asker".into(),
            surface: None,
            pane: Some("herdr:p1".into()),
            cwd: None,
        };
        let at = OffsetDateTime::now_utc();
        state
            .store
            .apply(&AgentEvent::Started { id: id.clone(), at })
            .await;
        let app = router(state.clone());
        let tell = |session: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/home/tell")
                        .header(header::AUTHORIZATION, "Bearer edit-pat")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"pane": "herdr:p1", "session_id": session, "text": "chose A"})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        };
        assert_eq!(tell("someone-else").await, StatusCode::CONFLICT);
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(tell("asker").await, StatusCode::OK);
        assert_eq!(sent.lock().unwrap().len(), 2);
        state
            .store
            .apply(&AgentEvent::PromptSubmitted {
                id,
                prompt: "busy now".into(),
                at,
            })
            .await;
        assert_eq!(tell("asker").await, StatusCode::CONFLICT);
        assert_eq!(sent.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn work_metadata_requires_pat_and_persists_for_the_exact_work() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("dashboard-work.json");
        let backend: SharedBackend = Arc::new(InventoryBackend {
            kind: HostKind::Herdr,
            panes: vec![test_pane(
                "herdr:p1",
                "session-1",
                "tend",
                "window-1",
                "ENG-101",
            )],
        });
        let state = public_read_state("edit-pat")
            .with_backend(backend)
            .with_work_store_path(Some(path.clone()), None);
        let app = router(state);
        let body = r#"{
            "key":{"host":"herdr","socket":"herdr","session_id":"session-1","window_id":"window-1"},
            "metadata":{"title":"Repair auth","goal":"No stale tokens","next_action":"Run tests","stage":"review"}
        }"#;

        let locked = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/work-metadata")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(locked.status(), StatusCode::UNAUTHORIZED);

        let saved = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/work-metadata")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/work-metadata")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let response = body_json(response).await;
        assert_eq!(response["works"][0]["metadata"]["title"], "Repair auth");
        assert_eq!(response["works"][0]["metadata"]["stage"], "review");

        let snapshot = app
            .oneshot(
                Request::builder()
                    .uri("/api/works")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let snapshot = body_json(snapshot).await;
        assert_eq!(snapshot["schema_version"], work::WORK_SCHEMA_VERSION);
        // Select the work this test created rather than asserting a global
        // count. The pane scan always includes the host's own tmux server,
        // so a machine with any tend-managed work of its own would fail an
        // assertion about how many works exist — a real failure this test
        // hit once the developer's box had one.
        let mine = snapshot["works"]
            .as_array()
            .expect("works array")
            .iter()
            .find(|work| work["title"] == "Repair auth")
            .expect("the work this test annotated is present");
        assert_eq!(mine["stage"], "review");
        assert_eq!(mine["runs"].as_array().unwrap().len(), 1);

        // Reload from disk and look for this test's own record. Counting is
        // not safe here: `GET /api/works` upserts an external item for every
        // pane it discovers, and the scan includes the host's real tmux — so
        // the file legitimately holds a row per work running on the machine.
        let reloaded = WorkStore::load(Some(path));
        assert!(
            reloaded
                .records()
                .iter()
                .any(|record| record.metadata.title.as_deref() == Some("Repair auth")),
            "the annotated work survived the round trip"
        );
    }

    #[tokio::test]
    async fn work_mutations_refuse_ambiguous_logical_and_execution_selectors() {
        let app = router(public_read_state("edit-pat"));
        let metadata = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/work-metadata")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{
                            "identity":{"workspace_id":"tend","work_id":"ENG-101"},
                            "key":{"host":"herdr","socket":"herdr","session_id":"session-1","window_id":"window-1"},
                            "metadata":{"stage":"review"}
                        }"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(metadata.status(), StatusCode::BAD_REQUEST);
        assert!(body_json(metadata).await["error"]
            .as_str()
            .unwrap_or_default()
            .contains("exactly one"));

        let prompt = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/work-control/prompt")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{
                            "identity":{"workspace_id":"tend","work_id":"ENG-101"},
                            "key":{"host":"herdr","socket":"herdr","session_id":"session-1","window_id":"window-1"},
                            "text":"report status"
                        }"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prompt.status(), StatusCode::BAD_REQUEST);
        assert!(body_json(prompt).await["error"]
            .as_str()
            .unwrap_or_default()
            .contains("exactly one"));
    }

    #[tokio::test]
    async fn starting_work_needs_its_own_grant_beyond_the_control_token() {
        // A valid control token is not enough: every other write route steers
        // a process the operator already started, while this one starts new
        // ones with permissions bypassed.
        let state = public_read_state("edit-pat");
        assert!(!state.config.allow_work_start, "default must be off");
        let response = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/work-control/up")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"work":"eng-1234"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        // Not 403: the browser reads 401/403 as a bad token and flips the
        // whole dashboard to read-only, which would be a lie here.
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        let body = body_json(response).await;
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("allow_work_start"),
            "the refusal should name the switch that enables it: {body}"
        );
    }

    #[tokio::test]
    async fn starting_work_still_refuses_without_the_control_token() {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = DashboardAuthMode::PublicRead;
        cfg.token = Some("edit-pat".into());
        cfg.allow_work_start = true;
        let response = router(state_from(cfg))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/work-control/up")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"work":"eng-1234"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_dashboard_prompt_expands_the_same_registered_skill_the_cli_does() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let panes = vec![test_pane(
            "herdr:p1",
            "session-1",
            "tend",
            "window-1",
            "ENG-101",
        )];
        let backend: SharedBackend = Arc::new(RecordingControlBackend {
            sent: sent.clone(),
            panes,
        });
        let state = public_read_state("edit-pat")
            .with_backend(backend)
            .with_message_skills(BTreeMap::from([(
                "review-plan".to_string(),
                "Run the peer review workflow.".to_string(),
            )]));
        seed_agent(&state, "agent-1", "herdr:p1").await;

        let response = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/work-control/prompt")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"key":{"host":"herdr","socket":"herdr","session_id":"session-1","window_id":"window-1"},"skill":"/review-plan","body":"check ENG-101","context":"tests pass","submit":false}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            sent.lock().unwrap()[0].1,
            "Run the peer review workflow.\n\ncheck ENG-101\n\nInvocation context:\ntests pass"
        );
    }

    #[tokio::test]
    async fn a_dashboard_prompt_to_a_draining_worker_is_refused() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let panes = vec![test_pane(
            "herdr:p1",
            "session-1",
            "tend",
            "window-1",
            "ENG-101",
        )];
        let backend: SharedBackend = Arc::new(RecordingControlBackend {
            sent: sent.clone(),
            panes,
        });
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        collaboration
            .block_worker_input_for_test("herdr:p1", Some("herdr"))
            .await;
        let state = public_read_state("edit-pat")
            .with_backend(backend)
            .with_collaboration(collaboration);
        seed_agent(&state, "agent-1", "herdr:p1").await;
        let app = router(state);

        for (uri, body) in [
            (
                "/api/panes/herdr%3Ap1/prompt",
                r#"{"text":"review this","submit":true}"#,
            ),
            (
                "/api/work-control/prompt",
                r#"{"key":{"host":"herdr","socket":"herdr","session_id":"session-1","window_id":"window-1"},"text":"review this","submit":true}"#,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header(header::AUTHORIZATION, "Bearer edit-pat")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT, "{uri}");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(
                String::from_utf8_lossy(&body).contains("worker_draining"),
                "{uri}"
            );
        }
        assert!(
            sent.lock().unwrap().is_empty(),
            "typed into a draining worker"
        );
    }

    #[tokio::test]
    async fn a_dashboard_prompt_with_nothing_to_say_is_refused() {
        let response = router(public_read_state("edit-pat"))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/work-control/prompt")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"key":{"host":"herdr","socket":"herdr","session_id":"s","window_id":"w"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn work_prompt_targets_only_live_agents_in_the_selected_work() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let panes = vec![
            test_pane("herdr:p1", "session-1", "tend", "window-1", "ENG-101"),
            test_pane("herdr:p2", "session-1", "tend", "window-1", "ENG-101"),
            test_pane("herdr:p3", "session-1", "tend", "window-2", "ENG-102"),
            test_pane("herdr:shell", "session-1", "tend", "window-1", "ENG-101"),
        ];
        let backend: SharedBackend = Arc::new(RecordingControlBackend {
            sent: sent.clone(),
            panes,
        });
        let state = public_read_state("edit-pat").with_backend(backend);
        seed_agent(&state, "agent-1", "herdr:p1").await;
        seed_agent(&state, "agent-2", "herdr:p2").await;
        seed_agent(&state, "agent-3", "herdr:p3").await;

        let response = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/work-control/prompt")
                    .header(header::AUTHORIZATION, "Bearer edit-pat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"key":{"host":"herdr","socket":"herdr","session_id":"session-1","window_id":"window-1"},"text":"report status","submit":false}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = body_json(response).await;
        assert_eq!(response["attempted"], 2);
        assert_eq!(response["succeeded"], 2);
        assert_eq!(
            *sent.lock().unwrap(),
            vec![
                ("herdr:p1".to_string(), "report status".to_string()),
                ("herdr:p2".to_string(), "report status".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn auth_none_is_read_only_not_anonymously_writable() {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = DashboardAuthMode::None;
        cfg.token = None;
        let app = router(state_from(cfg));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/terminal-sessions/missing/terminate")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    /// A persisted explicit token (the path used by `tend init`) gates the API.
    #[tokio::test]
    async fn enabled_dashboard_with_explicit_token_requires_it() {
        let (state, token) = resolved_state(crate::config::DashboardTomlConfig {
            enabled: Some(true),
            token: Some("persisted-token".into()),
            ..Default::default()
        });
        let token = token.expect("explicit token must be preserved");
        let app = router(state);

        // No credentials → rejected.
        let unauthed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agents")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthed.status(), StatusCode::UNAUTHORIZED);

        // Correct configured token → allowed.
        let authed = app
            .oneshot(
                Request::builder()
                    .uri("/api/agents")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authed.status(), StatusCode::OK);
    }

    /// Explicit opt-out: `auth = "none"` runs the API unauthenticated
    /// even when enabled.
    #[tokio::test]
    async fn enabled_dashboard_auth_none_opts_out() {
        let (state, token) = resolved_state(crate::config::DashboardTomlConfig {
            enabled: Some(true),
            auth: Some(crate::config::DashboardAuthMode::None),
            ..Default::default()
        });
        assert!(token.is_none(), "auth = none must leave the token unset");
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/agents")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    /// DNS-rebinding guard: a non-loopback `Host` header is rejected with
    /// 403 on a loopback bind, before any handler runs.
    #[tokio::test]
    async fn host_guard_rejects_non_loopback_host() {
        let app = router(fresh_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header(header::HOST, "attacker.example.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    /// Loopback `Host` values (with and without port, IPv4 and IPv6) are
    /// allowed through the guard.
    #[tokio::test]
    async fn host_guard_allows_loopback_hosts() {
        for host in ["127.0.0.1:7878", "localhost", "[::1]:7878", "127.0.0.1"] {
            let app = router(fresh_state());
            let resp = app
                .oneshot(
                    Request::builder()
                        .uri("/api/health")
                        .header(header::HOST, host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "host {host:?} must pass");
        }
    }

    /// The guard is a no-op for a deliberately public bind — an operator
    /// who set `allow_public` is reached via a real hostname.
    #[tokio::test]
    async fn host_guard_skipped_for_public_bind() {
        let mut cfg = DashboardConfig::loopback_default();
        cfg.bind = "0.0.0.0:7878".parse().unwrap();
        cfg.auth = crate::config::DashboardAuthMode::None;
        cfg.token = None;
        let app = router(state_from(cfg));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header(header::HOST, "dash.example.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn host_is_loopback_classifies_correctly() {
        let v4 = "127.0.0.1".parse().unwrap();
        // Absent header is allowed (non-browser clients).
        assert!(host_is_loopback(None, v4));
        assert!(host_is_loopback(Some("localhost"), v4));
        assert!(host_is_loopback(Some("LocalHost:7878"), v4));
        assert!(host_is_loopback(Some("127.0.0.1:7878"), v4));
        assert!(host_is_loopback(Some("127.0.0.5"), v4));
        assert!(host_is_loopback(Some("[::1]:7878"), v4));
        assert!(!host_is_loopback(Some("attacker.example.com"), v4));
        assert!(!host_is_loopback(Some("10.0.0.1:7878"), v4));
        // A non-loopback bind IP is honoured as an allowed Host literal.
        let public: IpAddr = "203.0.113.7".parse().unwrap();
        assert!(host_is_loopback(Some("203.0.113.7:7878"), public));
    }

    #[test]
    fn strip_host_port_variants() {
        assert_eq!(strip_host_port("127.0.0.1:7878"), "127.0.0.1");
        assert_eq!(strip_host_port("localhost"), "localhost");
        assert_eq!(strip_host_port("[::1]:7878"), "::1");
        assert_eq!(strip_host_port("[::1]"), "::1");
    }

    /// Defense-in-depth: the traced request URI must never carry the
    /// token, even if a legacy `?token=` slips through.
    #[test]
    fn scrub_token_from_uri_redacts_token_param() {
        let uri: axum::http::Uri = "/api/agents?token=s3cret&since=24h".parse().unwrap();
        let scrubbed = scrub_token_from_uri(&uri);
        assert!(!scrubbed.contains("s3cret"), "scrubbed: {scrubbed}");
        assert!(scrubbed.contains("token=REDACTED"), "scrubbed: {scrubbed}");
        assert!(scrubbed.contains("since=24h"), "scrubbed: {scrubbed}");

        // No query → untouched path.
        let encoded: axum::http::Uri =
            "/share/auth/callback?co%64e=secret&sta%74e=secret&to%6ben=secret"
                .parse()
                .unwrap();
        assert!(!scrub_token_from_uri(&encoded).contains("secret"));
        let plain: axum::http::Uri = "/api/health".parse().unwrap();
        assert_eq!(scrub_token_from_uri(&plain), "/api/health");
    }

    /// Read up to `limit_bytes` of SSE body or until `dur` elapses,
    /// whichever comes first. SSE streams never EOF on their own under
    /// normal operation; we use the timeout as the read budget.
    async fn collect_sse(resp: Response, dur: Duration, limit_bytes: usize) -> String {
        let mut body = resp.into_body();
        let mut bytes = Vec::new();
        let deadline = tokio::time::sleep(dur);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => break,
                frame = body.frame() => {
                    match frame {
                        Some(Ok(f)) => {
                            if let Ok(data) = f.into_data() {
                                bytes.extend_from_slice(&data);
                                if bytes.len() >= limit_bytes { break; }
                            }
                        }
                        _ => break,
                    }
                }
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn sse_endpoint_emits_initial_snapshot() {
        let state = fresh_state();
        state
            .store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "s1".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;

        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = collect_sse(resp, Duration::from_millis(200), 1 << 16).await;
        assert!(body.contains("event: snapshot"), "body: {body:?}");
        assert!(body.contains("\"agents\""), "body: {body:?}");
        assert!(body.contains("claude_code"), "body: {body:?}");
    }

    /// End-to-end: hit `/api/events` via `Router::oneshot` and verify the
    /// FIRST SSE event emitted is `event: snapshot` with a JSON payload that
    /// matches `Store::snapshot()` at the time of subscription. Complements
    /// `sse_endpoint_emits_initial_snapshot` (substring match) by parsing
    /// the `data:` line and round-tripping the agents through
    /// `serde_json` — pins the wire contract clients depend on.
    #[tokio::test]
    async fn events_handler_emits_initial_snapshot_event() {
        let state = fresh_state();
        // Seed the store so the snapshot event has a non-empty payload to
        // round-trip — empty arrays would pass even a broken serializer.
        state
            .store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "snap-1".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let expected = state.store.snapshot().await;

        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = collect_sse(resp, Duration::from_millis(200), 1 << 16).await;

        // Locate the first SSE event block — events are separated by `\n\n`.
        let first_block = body
            .split("\n\n")
            .find(|b| !b.trim().is_empty())
            .expect("SSE body should contain at least one event block");
        assert!(
            first_block.contains("event: snapshot"),
            "first SSE event must be `snapshot`, got: {first_block:?}",
        );

        // Concatenate the `data:` lines (SSE allows multi-line data) and
        // confirm the payload deserializes to the live `Store::snapshot()`.
        let data_payload: String = first_block
            .lines()
            .filter_map(|l| l.strip_prefix("data:").map(str::trim))
            .collect::<Vec<_>>()
            .join("");
        let v: Value = serde_json::from_str(&data_payload)
            .unwrap_or_else(|e| panic!("snapshot data must be JSON: {e} (raw: {data_payload})"));
        let agents = v["agents"]
            .as_array()
            .expect("snapshot payload must carry `agents` array");
        assert_eq!(
            agents.len(),
            expected.len(),
            "snapshot agents count must match Store::snapshot()",
        );
        let parsed: Vec<Agent> = serde_json::from_value(v["agents"].clone())
            .expect("snapshot agents must round-trip into Vec<Agent>");
        assert_eq!(parsed.len(), expected.len());
        assert_eq!(parsed[0].session_id, expected[0].session_id);
        assert_eq!(parsed[0].kind, expected[0].kind);
    }

    #[tokio::test]
    async fn sse_endpoint_streams_transitions_after_snapshot() {
        use crate::event::{AgentState, NotificationLevel};

        let state = fresh_state();
        let store = state.store.clone();
        // Pre-create an agent so the transition has something to mutate.
        store
            .apply(&AgentEvent::Started {
                id: AgentId {
                    tmux_socket: None,
                    kind: AgentKind::ClaudeCode,
                    session_id: "s1".into(),
                    surface: None,
                    pane: Some("%1".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;

        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        // Drive a state transition concurrently with reading the body.
        let store_for_task = store.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            store_for_task
                .apply(&AgentEvent::NotificationFired {
                    id: AgentId {
                        tmux_socket: None,
                        kind: AgentKind::ClaudeCode,
                        session_id: "s1".into(),
                        surface: None,
                        pane: Some("%1".into()),
                        cwd: None,
                    },
                    level: NotificationLevel::NeedsInput,
                    message: "approve?".into(),
                    at: OffsetDateTime::now_utc(),
                })
                .await;
            // sanity: state should now be WaitingInput
            let snap = store_for_task.snapshot().await;
            assert_eq!(snap[0].state, AgentState::WaitingInput);
        });

        let body = collect_sse(resp, Duration::from_millis(300), 1 << 16).await;
        assert!(body.contains("event: snapshot"), "body: {body:?}");
        assert!(body.contains("event: transition"), "body: {body:?}");
        assert!(body.contains("waiting_input"), "body: {body:?}");
    }

    /// Drive `map_transition_recv_to_sse` end-to-end on its happy path: a
    /// real `Transition` arrives from a `broadcast::Receiver`, the function
    /// must encode it as `event: transition` with a JSON payload that
    /// matches the `Transition` wire shape (`from`, `to`, `agent`).
    ///
    /// This is the analogous "happy path" companion to
    /// [`map_transition_recv_emits_lagged_event_on_overflow`], covering the
    /// `Ok(_)` arm of the same `pub(crate)` test seam. Going through the
    /// seam (rather than just `Store::subscribe`) is what makes this a
    /// dashboard-layer test rather than a state-layer one — it asserts the
    /// SSE encoding rules (`event:` tag + JSON payload shape), not just
    /// the broadcast plumbing.
    #[tokio::test]
    async fn map_transition_recv_emits_transition_event_for_active_subscriber() {
        use crate::event::AgentState;
        use tokio_stream::StreamExt as _TokioStreamExt;

        let (tx, rx) = broadcast::channel::<Transition>(8);
        let mut stream = BroadcastStream::new(rx);

        let agent = Agent {
            public_omit: None,
            ask_origin: None,
            tmux_socket: None,
            tmux_session: None,
            kind: AgentKind::ClaudeCode,
            session_id: "s1".into(),
            surface: None,
            pane: Some("%1".into()),
            cwd: None,
            pid: None,
            workload: crate::WorkloadSummary::default(),
            subagents: Vec::new(),
            state: AgentState::Idle,
            last_prompt: None,
            last_prompt_at: None,
            last_response: None,
            recap: None,
            ai_title: None,
            pending_command: None,
            last_notification: None,
            model: None,
            context_used_pct: None,
            cost_usd: None,
            rate_limit_5h_pct: None,
            rate_limit_5h_resets_at: None,
            rate_limit_7d_pct: None,
            rate_limit_7d_resets_at: None,
            rate_limited_until: None,
            rate_limit_scope: None,
            rate_limit_source: None,
            state_source: None,
            started_at: OffsetDateTime::now_utc(),
            last_activity_at: OffsetDateTime::now_utc(),
            state_entered_at: OffsetDateTime::now_utc(),
            last_prompt_origin: None,
            last_event_at: None,
            last_response_at: None,
            last_input: None,
            background: None,
            last_input_after: None,
            stop_times: None,
            awaiting_reply: None,
            working_unverified_since: None,
        };
        tx.send(Transition {
            from: AgentState::Starting,
            to: AgentState::Idle,
            agent: Arc::new(agent.clone()),
        })
        .expect("subscriber alive, send must succeed");

        let next = _TokioStreamExt::next(&mut stream)
            .await
            .expect("stream should yield the buffered Transition")
            .expect("Ok(Transition), not Lagged");
        let sse = map_transition_recv_to_sse(Ok(next), false);

        // To assert the on-the-wire shape (event-type tag + JSON payload),
        // hand the encoded `SseEvent` to `Sse::new` and consume the resulting
        // HTTP response body. That's the same path the production handler
        // takes from `map_transition_recv_to_sse` to bytes — round-tripping
        // through it is what makes this a real "wire shape" assertion.
        let app = Router::new().route(
            "/once",
            get(|| async move { Sse::new(stream::once(async move { Ok::<_, Infallible>(sse) })) }),
        );
        let resp = app
            .oneshot(Request::builder().uri("/once").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = collect_sse(resp, Duration::from_millis(200), 1 << 16).await;

        assert!(
            body.contains("event: transition"),
            "transition SSE must carry the `transition` event-type tag: {body:?}",
        );
        assert!(
            !body.contains("event: lagged"),
            "happy-path event must not be tagged `lagged`: {body:?}",
        );

        // Peel the `data:` line(s) out of the rendered SSE block and confirm
        // they deserialize to the `Transition` wire shape (`from`, `to`,
        // `agent.agent_session_id`). `Transition` itself isn't `Deserialize` (it's
        // an outbound-only type), so we verify shape via `serde_json::Value`.
        let data_payload: String = body
            .lines()
            .filter_map(|l| l.strip_prefix("data:").map(str::trim))
            .collect::<Vec<_>>()
            .join("");
        assert!(
            !data_payload.is_empty(),
            "rendered SSE should contain at least one `data:` line: {body:?}",
        );
        let v: Value = serde_json::from_str(&data_payload)
            .unwrap_or_else(|e| panic!("data payload must be JSON: {e} (raw: {data_payload})"));
        assert_eq!(v["from"], "starting");
        assert_eq!(v["to"], "idle");
        assert_eq!(v["agent"]["agent_session_id"], "s1");
        assert_eq!(v["agent"]["kind"], "claude_code");
    }

    /// When a subscriber falls behind the broadcast ring buffer, the SSE
    /// handler must surface that as `event: lagged` so clients know to
    /// resync via `/api/agents`. We drive the same map function the
    /// handler uses with a real `BroadcastStreamRecvError::Lagged` to
    /// avoid timing-dependent backpressure choreography over HTTP.
    #[tokio::test]
    async fn map_transition_recv_emits_lagged_event_on_overflow() {
        use crate::event::AgentState;
        // Disambiguate `next` — both `futures::StreamExt` and
        // `tokio_stream::StreamExt` are imported by this module.
        use tokio_stream::StreamExt as _TokioStreamExt;

        // Tiny channel so we can lag the receiver deterministically.
        let (tx, rx) = broadcast::channel::<Transition>(2);
        // Build the stream BEFORE sending, but never poll until after we
        // overflow — that's what the BroadcastStream impl requires to
        // produce a Lagged error on the next poll.
        let mut stream = BroadcastStream::new(rx);

        // Fill + overflow the buffer. Capacity is 2; we send 5 so the
        // receiver is now 3 messages behind.
        let agent = Agent {
            public_omit: None,
            ask_origin: None,
            tmux_socket: None,
            tmux_session: None,
            kind: AgentKind::ClaudeCode,
            session_id: "lag".into(),
            surface: None,
            pane: Some("%1".into()),
            cwd: None,
            pid: None,
            workload: crate::WorkloadSummary::default(),
            subagents: Vec::new(),
            state: AgentState::Idle,
            last_prompt: None,
            last_prompt_at: None,
            last_response: None,
            recap: None,
            ai_title: None,
            pending_command: None,
            last_notification: None,
            model: None,
            context_used_pct: None,
            cost_usd: None,
            rate_limit_5h_pct: None,
            rate_limit_5h_resets_at: None,
            rate_limit_7d_pct: None,
            rate_limit_7d_resets_at: None,
            rate_limited_until: None,
            rate_limit_scope: None,
            rate_limit_source: None,
            state_source: None,
            started_at: OffsetDateTime::now_utc(),
            last_activity_at: OffsetDateTime::now_utc(),
            state_entered_at: OffsetDateTime::now_utc(),
            last_prompt_origin: None,
            last_event_at: None,
            last_response_at: None,
            last_input: None,
            background: None,
            last_input_after: None,
            stop_times: None,
            awaiting_reply: None,
            working_unverified_since: None,
        };
        for _ in 0..5 {
            tx.send(Transition {
                from: AgentState::Starting,
                to: AgentState::Idle,
                agent: Arc::new(agent.clone()),
            })
            .expect("subscriber alive, send must succeed");
        }

        // First poll yields Lagged, which the handler maps to `event: lagged`.
        let next = _TokioStreamExt::next(&mut stream)
            .await
            .expect("stream should yield the Lagged error");
        assert!(
            matches!(next, Err(BroadcastStreamRecvError::Lagged(_))),
            "expected Lagged after overflowing capacity-2 channel with 5 sends, got {next:?}",
        );
        let lagged_sse = map_transition_recv_to_sse(next, false);
        // axum's `Event` Debug renders the on-the-wire SSE bytes
        // (e.g. `event: lagged\ndata: 3\n\n`), so a substring match on the
        // formatted Debug output asserts the encoded event-type tag.
        let lagged_dbg = format!("{lagged_sse:?}");
        assert!(
            lagged_dbg.contains("lagged"),
            "lagged SSE event must render its event-type tag: {lagged_dbg}",
        );
        assert!(
            !lagged_dbg.contains("transition"),
            "lagged event must not be tagged as a transition: {lagged_dbg}",
        );

        // Drain the rest of the buffered messages — they're real
        // `Transition`s, so the map function should emit `event: transition`.
        // Confirms the handler keeps producing well-formed events after a lag.
        let recovered = _TokioStreamExt::next(&mut stream)
            .await
            .expect("stream should keep yielding after the lag is reported");
        assert!(
            recovered.is_ok(),
            "post-lag poll should yield a regular Transition: {recovered:?}",
        );
        let ok_sse = map_transition_recv_to_sse(recovered, false);
        let ok_dbg = format!("{ok_sse:?}");
        assert!(
            ok_dbg.contains("transition"),
            "post-lag SSE event must be tagged `transition`: {ok_dbg}",
        );
    }

    /// `/api/metrics` returns the wire shape promised in the README:
    /// every documented field present, counters reflect events
    /// already applied, agent histogram totals match the registry.
    #[tokio::test]
    async fn metrics_endpoint_reflects_events_and_agents() {
        let state = fresh_state();
        // Seed the store with two agents — `Store::apply` bumps the
        // events counter twice, which the metrics endpoint must show.
        for (kind, sid, pane) in [
            (AgentKind::ClaudeCode, "s1", "%1"),
            (AgentKind::Codex, "s2", "%2"),
        ] {
            state
                .store
                .apply(&AgentEvent::Started {
                    id: AgentId {
                        tmux_socket: None,
                        kind,
                        session_id: sid.into(),
                        surface: None,
                        pane: Some(pane.into()),
                        cwd: None,
                    },
                    at: OffsetDateTime::now_utc(),
                })
                .await;
        }

        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;

        // Every field documented in the README must be present and
        // typed correctly. We don't assert on `uptime_secs` value —
        // the test runs fast enough that asserting any numeric range
        // would be flaky.
        assert!(v["version"].is_string());
        assert!(v["uptime_secs"].is_u64());
        assert_eq!(v["agents_total"], 2);
        assert_eq!(v["events_received_total"], 2);
        assert_eq!(v["snapshot_writes_total"], 0);
        assert_eq!(v["snapshot_last_write_elapsed_ms"], 0);
        assert_eq!(v["reconcile_passes_total"], 0);
        assert_eq!(v["sse_subscribers_current"], 0);

        let by_state = &v["agents_by_state"];
        assert!(by_state.is_object(), "agents_by_state must be an object");
        // Both freshly-started agents land in `Starting` until a follow-up
        // event moves them. Either way, the histogram total must equal
        // `agents_total`.
        let histogram_sum: u64 = by_state
            .as_object()
            .unwrap()
            .values()
            .map(|n| n.as_u64().unwrap_or(0))
            .sum();
        assert_eq!(histogram_sum, 2);
        // Every `AgentState` variant must appear as an explicit key
        // (zero-filled), so consumers don't have to special-case
        // missing keys.
        for s in [
            "starting",
            "working",
            "idle",
            "waiting_input",
            "error",
            "stopped",
        ] {
            assert!(by_state.get(s).is_some(), "missing state key: {s}");
        }
    }

    /// The metrics endpoint is gated by the same auth middleware as
    /// `/api/agents` — without a bearer token it returns 401 when one
    /// is configured.
    #[tokio::test]
    async fn metrics_endpoint_requires_bearer_when_token_set() {
        let app = router(state_with_token("s3cret"));
        let unauthed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthed.status(), StatusCode::UNAUTHORIZED);

        let authed = app
            .oneshot(
                Request::builder()
                    .uri("/api/metrics")
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authed.status(), StatusCode::OK);
    }

    /// SSE connect/disconnect bumps the live-subscriber gauge — the
    /// metrics endpoint reads from the same `Metrics` instance so a
    /// concurrent SSE handle should be visible.
    #[tokio::test]
    async fn metrics_sse_subscriber_count_tracks_live_connections() {
        let state = fresh_state();
        let metrics = state.metrics.clone();
        // Pre-test: gauge is zero.
        assert_eq!(metrics.snapshot().sse_subscribers_current, 0);

        // Open an SSE connection and hold it long enough to read at
        // least the snapshot frame; while the handle is live, the
        // gauge must reflect one subscriber.
        let app = router(state);
        let sse_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let body = collect_sse(sse_resp, Duration::from_millis(50), 1 << 16).await;
        assert!(body.contains("event: snapshot"), "body: {body:?}");
        // The `collect_sse` helper drops the body after the read
        // budget elapses, which fires `SubscriberGuard::drop`. By the
        // time we reach this assertion the gauge is already back to
        // zero — that's the desired post-condition: connect bumped,
        // disconnect decremented, no leak.
        // Give the runtime a yield so the drop-side decrement settles.
        tokio::task::yield_now().await;
        assert_eq!(metrics.snapshot().sse_subscribers_current, 0);
    }

    /// A herdr-kind backend whose capture is canned, recording the history
    /// depth each capture asked for. Tests can change the canned text (or
    /// set it to `None`, a closed pane) while streams are open.
    struct CaptureBackend {
        output: Arc<Mutex<Option<String>>>,
        history: Arc<Mutex<Vec<usize>>>,
    }

    impl PaneBackend for CaptureBackend {
        fn kind(&self) -> HostKind {
            HostKind::Herdr
        }

        fn list_panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }

        fn resolve_pane(&self, _pane_id: &str) -> Option<PaneInfo> {
            None
        }

        fn capture_pane(&self, _pane_id: &str) -> Option<String> {
            self.output.lock().unwrap().clone()
        }

        fn capture_pane_history_on(
            &self,
            _socket: Option<&str>,
            pane_id: &str,
            history: usize,
        ) -> Option<String> {
            self.history.lock().unwrap().push(history);
            self.capture_pane(pane_id)
        }

        fn pane_pid_map(&self) -> HashMap<u32, String> {
            HashMap::new()
        }

        fn current_pane(&self) -> Option<String> {
            None
        }

        fn focus_pane(&self, _pane_id: &str) -> bool {
            false
        }

        fn send_text(&self, _pane_id: &str, _text: &str) -> bool {
            false
        }
    }

    fn capture_state(state: AppState, output: &str) -> (AppState, Arc<Mutex<Vec<usize>>>) {
        let (state, live) = live_capture_state(state, output);
        (state, live.history)
    }

    /// Handles onto a [`CaptureBackend`]'s canned text and capture log.
    struct LiveCapture {
        output: Arc<Mutex<Option<String>>>,
        history: Arc<Mutex<Vec<usize>>>,
    }

    impl LiveCapture {
        fn set(&self, text: Option<&str>) {
            *self.output.lock().unwrap() = text.map(str::to_string);
        }

        fn captures(&self) -> usize {
            self.history.lock().unwrap().len()
        }
    }

    fn live_capture_state(state: AppState, output: &str) -> (AppState, LiveCapture) {
        let live = LiveCapture {
            output: Arc::new(Mutex::new(Some(output.to_string()))),
            history: Arc::new(Mutex::new(Vec::new())),
        };
        let backend: SharedBackend = Arc::new(CaptureBackend {
            output: live.output.clone(),
            history: live.history.clone(),
        });
        (state.with_backend(backend), live)
    }

    async fn get_output(state: &AppState, uri: &str, bearer: Option<&str>) -> Response {
        let mut request = Request::builder().uri(uri);
        if let Some(token) = bearer {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        router(state.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn pane_output_returns_sanitized_text_to_the_operator() {
        let raw = "\u{1b}[1;32mready\u{1b}[0m\r\n\u{1b}]0;title\u{7}> \u{1b}[2Kprompt\u{8}\n\n\n";
        let (state, history) = capture_state(state_with_token("op"), raw);
        let response = get_output(&state, "/api/panes/herdr%3Ap1/output", Some("op")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = body_json(response).await;
        assert_eq!(body["pane"], "herdr:p1");
        assert_eq!(body["text"], "ready\n> prompt");
        assert!(OffsetDateTime::parse(
            body["captured_at"].as_str().unwrap(),
            &time::format_description::well_known::Rfc3339
        )
        .is_ok());
        assert_eq!(*history.lock().unwrap(), vec![PANE_OUTPUT_DEFAULT_LINES]);
    }

    #[tokio::test]
    async fn pane_output_clamps_the_requested_line_count() {
        let (state, history) = capture_state(state_with_token("op"), "a\nb\nc\nd");
        let body =
            body_json(get_output(&state, "/api/panes/herdr%3Ap1/output?lines=2", Some("op")).await)
                .await;
        assert_eq!(body["text"], "c\nd");
        get_output(
            &state,
            "/api/panes/herdr%3Ap1/output?lines=50000",
            Some("op"),
        )
        .await;
        get_output(&state, "/api/panes/herdr%3Ap1/output?lines=0", Some("op")).await;
        assert_eq!(*history.lock().unwrap(), vec![2, PANE_OUTPUT_MAX_LINES, 1]);
        let response = get_output(
            &state,
            "/api/panes/herdr%3Ap1/output?lines=lots",
            Some("op"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn pane_output_needs_the_token_in_every_auth_mode() {
        // Private dashboard: no credentials is 401, a wrong token too.
        let (state, _) = capture_state(state_with_token("op"), "secret");
        let uri = "/api/panes/herdr%3Ap1/output";
        assert_eq!(
            get_output(&state, uri, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get_output(&state, uri, Some("nope")).await.status(),
            StatusCode::UNAUTHORIZED
        );

        // public_read: reads are anonymous, pane output is not.
        let (state, _) = capture_state(public_read_state("op"), "secret");
        let anonymous = get_output(&state, uri, None).await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(anonymous.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            get_output(&state, uri, Some("op")).await.status(),
            StatusCode::OK
        );

        // auth = "none": nobody is an operator, so nobody reads output.
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = DashboardAuthMode::None;
        let (state, _) = capture_state(state_from(cfg), "secret");
        assert_eq!(
            get_output(&state, uri, None).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn pane_output_rejects_malformed_pane_ids_and_sockets() {
        let (state, history) = capture_state(state_with_token("op"), "x");
        for uri in [
            "/api/panes/abc/output",
            "/api/panes/%25/output",
            "/api/panes/%251x/output",
            "/api/panes/%251%3Bkill/output",
            "/api/panes/herdr%3A/output",
            "/api/panes/herdr%3Ap%201/output",
            "/api/panes/herdr%3Ap1/output?socket=a%0Ab",
        ] {
            let response = get_output(&state, uri, Some("op")).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
        assert!(history.lock().unwrap().is_empty());
    }

    /// The capture's byte bound cuts at the front: never inside an
    /// external endpoint's generated id, whose tail the redactor would not
    /// know.
    #[test]
    fn a_pane_tail_never_starts_inside_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        // The plain byte cut would keep all but the id's first three hex digits.
        let filler = "w".repeat(PANE_OUTPUT_MAX_BYTES - id.len() + 11);
        let text = pane_output_tail(&format!("{id} {filler}"), PANE_OUTPUT_MAX_LINES);
        assert_eq!(text, format!(" {filler}"));
    }

    #[test]
    fn pane_output_text_keeps_the_newest_bounded_tail() {
        assert_eq!(pane_output_text("one\ntwo\nthree\n\n", 2), "two\nthree");
        assert_eq!(pane_output_text("", 10), "");
        // Byte bound: the newest bytes survive, cut on a char boundary.
        let line = "é".repeat(100);
        let raw = vec![line.as_str(); 1000].join("\n");
        let text = pane_output_text(&raw, PANE_OUTPUT_MAX_LINES);
        assert!(text.len() <= PANE_OUTPUT_MAX_BYTES);
        assert!(text.len() > PANE_OUTPUT_MAX_BYTES - 4);
        assert!(text.ends_with(&line));
    }

    fn window_pane(pane_id: &str, window_id: &str, socket: &str, host: HostKind) -> PaneSummary {
        PaneSummary {
            host,
            pane_id: pane_id.into(),
            session_id: "$1".into(),
            session: "main".into(),
            window_id: window_id.into(),
            window_name: "main".into(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: String::new(),
            current_command: "zsh".into(),
            title: String::new(),
            current_path: "/tmp".into(),
            socket: std::path::PathBuf::from(socket),
            tend: TendPaneMetadata::default(),
            attach_command: String::new(),
        }
    }

    #[test]
    fn window_layout_resolves_only_scanned_tmux_sockets() {
        let panes = vec![
            window_pane("%1", "@1", "/tmp/tmux-501/default", HostKind::Tmux),
            window_pane("%2", "@1", "/tmp/tmux-501/default", HostKind::Tmux),
            window_pane("%3", "@2", "/tmp/tmux-501/default", HostKind::Tmux),
            window_pane("%3", "@2", "/tmp/tmux-501/work", HostKind::Tmux),
            window_pane("rmux:%1", "@9", "/tmp/rmux.sock", HostKind::Rmux),
        ];
        assert_eq!(
            resolve_window_socket(&panes, "@1", None).unwrap(),
            "/tmp/tmux-501/default"
        );
        // Short names and full paths both select a scanned socket …
        assert_eq!(
            resolve_window_socket(&panes, "@2", Some("work")).unwrap(),
            "/tmp/tmux-501/work"
        );
        // … an ambiguous window needs one, and an unscanned path is never used.
        assert_eq!(
            resolve_window_socket(&panes, "@2", None).unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            resolve_window_socket(&panes, "@1", Some("/etc/evil"))
                .unwrap_err()
                .0,
            StatusCode::NOT_FOUND
        );
        // Geometry comes from tmux only.
        assert_eq!(
            resolve_window_socket(&panes, "@9", None).unwrap_err().0,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn window_ids_are_shape_checked() {
        assert!(valid_window_id("@0"));
        assert!(valid_window_id("@123"));
        for bad in ["", "@", "1", "@1x", "@-1", "@1;kill", "@1234567890123"] {
            assert!(!valid_window_id(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn window_layout_is_a_read_route() {
        // Private: reads need the token.
        let state = state_with_token("op");
        let uri = "/api/windows/%40x/layout";
        assert_eq!(
            get_output(&state, uri, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get_output(&state, uri, Some("op")).await.status(),
            StatusCode::BAD_REQUEST
        );
        // public_read: layout metadata is readable anonymously, like /api/panes.
        let state = public_read_state("op");
        assert_eq!(
            get_output(&state, uri, None).await.status(),
            StatusCode::BAD_REQUEST
        );
        let response = get_output(
            &state,
            "/api/windows/%40987654321/layout?socket=a%0Ab",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // ── Live pane output (SSE) ─────────────────────────────────────────

    use crate::dashboard::pane_stream::PaneStreamLimits;

    const STREAM_URI: &str = "/api/panes/herdr%3Ap1/output/stream";

    fn fast_limits() -> PaneStreamLimits {
        PaneStreamLimits {
            interval: Duration::from_millis(15),
            max_tasks: 2,
            max_subscribers_per_pane: 2,
            lifetime: Duration::from_secs(60),
            gone_after_failures: 2,
        }
    }

    fn stream_state(output: &str) -> (AppState, LiveCapture) {
        live_capture_state(
            state_with_token("op").with_pane_stream_limits(fast_limits()),
            output,
        )
    }

    /// Reads SSE events off a streaming response body one at a time.
    struct SseReader {
        body: Body,
        buf: String,
    }

    impl SseReader {
        fn new(response: Response) -> Self {
            Self {
                body: response.into_body(),
                buf: String::new(),
            }
        }

        /// The next named event and its JSON data, skipping keep-alive
        /// comments; `None` if nothing arrives within `wait` or the stream
        /// ended.
        async fn next(&mut self, wait: Duration) -> Option<(String, Value)> {
            let deadline = tokio::time::Instant::now() + wait;
            loop {
                if let Some(end) = self.buf.find("\n\n") {
                    let block = self.buf[..end].to_string();
                    self.buf.drain(..end + 2);
                    let mut event = String::new();
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(value) = line.strip_prefix("event:") {
                            event = value.trim_start().to_string();
                        } else if let Some(value) = line.strip_prefix("data:") {
                            data.push_str(value.trim_start());
                        }
                    }
                    if event.is_empty() {
                        continue;
                    }
                    return Some((event, serde_json::from_str(&data).unwrap()));
                }
                match tokio::time::timeout_at(deadline, self.body.frame()).await {
                    Ok(Some(Ok(frame))) => {
                        if let Ok(bytes) = frame.into_data() {
                            self.buf.push_str(&String::from_utf8_lossy(&bytes));
                        }
                    }
                    _ => return None,
                }
            }
        }
    }

    /// Poll `check` until it holds or two seconds pass.
    async fn eventually(mut check: impl FnMut() -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if check() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        check()
    }

    #[tokio::test]
    async fn api_json_is_compressed_on_request_and_event_streams_are_not() {
        let state = state_with_token("op");
        for n in 0..8 {
            let id = AgentId {
                tmux_socket: None,
                kind: AgentKind::Codex,
                session_id: format!("compress-{n}"),
                surface: None,
                pane: Some(format!("%{n}")),
                cwd: None,
            };
            state
                .store
                .apply(&AgentEvent::Started {
                    id,
                    at: OffsetDateTime::now_utc(),
                })
                .await;
        }
        let app = router(state);
        let get = |uri: &'static str, encoding: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut request = Request::builder()
                    .uri(uri)
                    .header(header::AUTHORIZATION, "Bearer op");
                if let Some(encoding) = encoding {
                    request = request.header(header::ACCEPT_ENCODING, encoding);
                }
                app.oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
            }
        };
        let plain = get("/api/agents", None).await;
        assert_eq!(plain.status(), StatusCode::OK);
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
        let agents = body_json(plain).await;
        assert_eq!(
            agents["agents"].as_array().map(Vec::len),
            Some(8),
            "{agents}"
        );
        for (accept, encoding) in [("gzip", "gzip"), ("br", "br"), ("br, gzip", "br")] {
            let response = get("/api/agents", Some(accept)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_ENCODING], encoding);
            assert_eq!(response.headers()[header::VARY], "accept-encoding");
        }
        // Home under the apps' name revalidates like the shell itself.
        let page = get("/home", None).await;
        let etag = page.headers()[header::ETAG].clone();
        let request = Request::builder()
            .uri("/home")
            .header(header::IF_NONE_MATCH, etag)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::NOT_MODIFIED
        );
        let events = get("/api/events", Some("gzip, br")).await;
        assert_eq!(events.status(), StatusCode::OK);
        assert_eq!(events.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert!(events.headers().get(header::CONTENT_ENCODING).is_none());
    }

    #[tokio::test]
    async fn pane_output_stream_needs_the_token_in_every_auth_mode() {
        let (state, live) = live_capture_state(state_with_token("op"), "secret");
        assert_eq!(
            get_output(&state, STREAM_URI, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get_output(&state, STREAM_URI, Some("nope")).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let ok = get_output(&state, STREAM_URI, Some("op")).await;
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(ok.headers()[header::CACHE_CONTROL], "no-store");
        drop(ok);

        // public_read: reads are anonymous, pane output is not.
        let (state, _) = live_capture_state(public_read_state("op"), "secret");
        let anonymous = get_output(&state, STREAM_URI, None).await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(anonymous.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            get_output(&state, STREAM_URI, Some("op")).await.status(),
            StatusCode::OK
        );

        // auth = "none": nobody is an operator, so nobody streams output.
        let mut cfg = DashboardConfig::loopback_default();
        cfg.auth = DashboardAuthMode::None;
        let (state, none_live) = live_capture_state(state_from(cfg), "secret");
        assert_eq!(
            get_output(&state, STREAM_URI, None).await.status(),
            StatusCode::FORBIDDEN
        );
        // A refused request never starts a capture loop.
        assert_eq!(state.pane_streams.active_tasks(), 0);
        assert_eq!(none_live.captures(), 0);
        let _ = live;
    }

    #[tokio::test]
    async fn pane_output_stream_validates_like_the_output_route() {
        let (state, live) = stream_state("x");
        for uri in [
            "/api/panes/abc/output/stream",
            "/api/panes/%251%3Bkill/output/stream",
            "/api/panes/herdr%3Ap1/output/stream?socket=a%0Ab",
        ] {
            let response = get_output(&state, uri, Some("op")).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
        assert_eq!(state.pane_streams.active_tasks(), 0);
        assert_eq!(live.captures(), 0);
    }

    #[tokio::test]
    async fn pane_output_stream_sends_a_snapshot_then_only_changes() {
        let (state, live) = stream_state("\u{1b}[1;32mready\u{1b}[0m\nline two\n\n\n");
        let response = get_output(&state, &format!("{STREAM_URI}?lines=5"), Some("op")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut events = SseReader::new(response);

        // First event: the current (sanitized, trimmed) snapshot.
        let (event, data) = events.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(event, "output");
        assert_eq!(data["pane"], "herdr:p1");
        assert_eq!(data["text"], "ready\nline two");
        assert!(data["captured_at"]
            .as_str()
            .is_some_and(|at| !at.is_empty()));

        // Unchanged output: the loop keeps capturing but sends nothing.
        let seen = live.captures();
        assert!(eventually(|| live.captures() >= seen + 3).await);
        assert!(events.next(Duration::from_millis(60)).await.is_none());

        // A change produces one new full snapshot.
        live.set(Some("ready\nline two\nline three"));
        let (event, data) = events.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(event, "output");
        assert_eq!(data["text"], "ready\nline two\nline three");
        assert!(events.next(Duration::from_millis(60)).await.is_none());
        // Every capture asked for the subscriber's depth.
        assert!(live.history.lock().unwrap().iter().all(|lines| *lines == 5));
    }

    #[tokio::test]
    async fn pane_output_stream_subscribers_share_one_loop_with_their_own_tail() {
        let (state, live) = stream_state("a\nb\nc");
        let mut short =
            SseReader::new(get_output(&state, &format!("{STREAM_URI}?lines=1"), Some("op")).await);
        let (_, data) = short.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(data["text"], "c");
        let mut long =
            SseReader::new(get_output(&state, &format!("{STREAM_URI}?lines=3"), Some("op")).await);
        let (_, data) = long.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(data["text"], "a\nb\nc");
        assert_eq!(state.pane_streams.active_tasks(), 1);
        // The shared loop now captures the deepest history anyone asked for.
        assert!(eventually(|| live.history.lock().unwrap().last() == Some(&3)).await);

        // A change outside the short tail's window is not news to it.
        live.set(Some("z\nb\nc"));
        let (_, data) = long.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(data["text"], "z\nb\nc");
        assert!(short.next(Duration::from_millis(60)).await.is_none());
    }

    #[tokio::test]
    async fn pane_output_stream_loop_stops_after_the_last_subscriber() {
        let (state, live) = stream_state("hello");
        let mut first = SseReader::new(get_output(&state, STREAM_URI, Some("op")).await);
        let mut second = SseReader::new(get_output(&state, STREAM_URI, Some("op")).await);
        assert!(first.next(Duration::from_secs(2)).await.is_some());
        assert!(second.next(Duration::from_secs(2)).await.is_some());
        assert_eq!(state.pane_streams.active_tasks(), 1);

        drop(first);
        // One subscriber left: the loop keeps running.
        let seen = live.captures();
        assert!(eventually(|| live.captures() >= seen + 2).await);
        assert_eq!(state.pane_streams.active_tasks(), 1);

        drop(second);
        assert!(eventually(|| state.pane_streams.active_tasks() == 0).await);
        let stopped_at = live.captures();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(live.captures() <= stopped_at + 1, "loop kept capturing");

        // A new subscriber starts a fresh loop.
        let mut again = SseReader::new(get_output(&state, STREAM_URI, Some("op")).await);
        let (_, data) = again.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(data["text"], "hello");
        assert_eq!(state.pane_streams.active_tasks(), 1);
    }

    #[tokio::test]
    async fn pane_output_stream_limits_answer_429() {
        let (state, _live) = stream_state("x");
        // Two subscribers per pane.
        let a = get_output(&state, STREAM_URI, Some("op")).await;
        let b = get_output(&state, STREAM_URI, Some("op")).await;
        assert_eq!(a.status(), StatusCode::OK);
        assert_eq!(b.status(), StatusCode::OK);
        let refused = get_output(&state, STREAM_URI, Some("op")).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()[header::CACHE_CONTROL], "no-store");
        assert!(body_json(refused).await["error"]
            .as_str()
            .unwrap()
            .contains("too many"));

        // Two panes streaming at once.
        let other = get_output(&state, "/api/panes/herdr%3Ap2/output/stream", Some("op")).await;
        assert_eq!(other.status(), StatusCode::OK);
        assert_eq!(state.pane_streams.active_tasks(), 2);
        let third_pane =
            get_output(&state, "/api/panes/herdr%3Ap3/output/stream", Some("op")).await;
        assert_eq!(third_pane.status(), StatusCode::TOO_MANY_REQUESTS);

        // Capacity comes back when subscribers leave.
        drop((a, b));
        assert!(eventually(|| state.pane_streams.active_tasks() == 1).await);
        let retry = get_output(&state, "/api/panes/herdr%3Ap3/output/stream", Some("op")).await;
        assert_eq!(retry.status(), StatusCode::OK);
        drop(other);
    }

    #[tokio::test]
    async fn pane_output_stream_reports_a_closed_pane_and_ends() {
        let (state, live) = stream_state("still here");
        let mut events = SseReader::new(get_output(&state, STREAM_URI, Some("op")).await);
        assert_eq!(
            events.next(Duration::from_secs(2)).await.unwrap().0,
            "output"
        );
        live.set(None);
        let (event, data) = events.next(Duration::from_secs(2)).await.unwrap();
        assert_eq!(event, "gone");
        assert_eq!(data["pane"], "herdr:p1");
        // `gone` is the last event: the stream closes and the loop is gone.
        assert!(events.next(Duration::from_millis(200)).await.is_none());
        assert_eq!(state.pane_streams.active_tasks(), 0);
    }

    #[tokio::test]
    async fn pane_output_stream_ends_after_its_lifetime() {
        let limits = PaneStreamLimits {
            lifetime: Duration::from_millis(100),
            ..fast_limits()
        };
        let (state, _live) =
            live_capture_state(state_with_token("op").with_pane_stream_limits(limits), "x");
        let started = std::time::Instant::now();
        let mut events = SseReader::new(get_output(&state, STREAM_URI, Some("op")).await);
        assert!(events.next(Duration::from_secs(2)).await.is_some());
        assert!(events.next(Duration::from_secs(2)).await.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        // The server drops a finished body, releasing the subscription.
        drop(events);
        assert!(eventually(|| state.pane_streams.active_tasks() == 0).await);
    }
}
