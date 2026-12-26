//! "Needs you": the decision queue and its history on the web dashboard.
//!
//! The same daemon reads the Mac app and `tend review queue` use
//! ([`crate::decision_queue`]): human requests, agents waiting on input and
//! open review items, in one ordered list, and past decisions.
//!
//! # Authorization
//!
//! These routes are operator-only, reads included. A queue entry carries
//! what agents asked the person (question text, options, evidence paths),
//! which the redacted public and viewer views never show, so they sit
//! behind the same gate as pane output:
//!
//! - the dashboard bearer token, or a live OIDC **operator** session;
//! - a viewer session gets 403, an anonymous visitor 401, in every auth mode
//!   (`public_read` and `auth = "none"` included: with no token configured
//!   the gate refuses everyone);
//! - reads are GETs and need no CSRF proof; the two writes below are POSTs
//!   behind the control gate, so a cookie session must also send the CSRF
//!   proof (`Origin` = the public URL and `X-Tend-Operator: 1`), see
//!   [`super::operator`].
//!
//! # Writes
//!
//! Deciding goes through the same daemon stores as the Mac app:
//!
//! - `POST /api/decisions/reviews/{id}` records a review disposition
//!   (`accepted`, `returned` or `withdrawn`, with an optional note and the
//!   chosen option). Dispositions are final: repeating the same one is a
//!   no-op, a different one is refused (409).
//! - `POST /api/decisions/requests/{id}` answers a human request as the
//!   operator console. Only requests addressed to the console can be
//!   answered (the store checks the recipient), once: an identical retry is
//!   a no-op, anything else after the answer is refused (409).
//!
//! A replayed request therefore changes nothing. Both also take a client
//! submission key and the item's generation, with a receipt back
//! (`decision_submission_v1`, [`super::decision_submit`]). Every write is recorded
//! with who made it: the review disposition's actor label and an audit line
//! name `web:<email>` for a signed-in operator or `web:token` for the bearer
//! token.
//!
//! # Fleet
//!
//! The queue is per host. This host contributes everything (questions,
//! waiting agents, review items). A connected Fleet host whose relay
//! answers `fleet_decision_queue_v1` contributes its whole queue, read there
//! as its operator console. An older relay contributes the questions in its
//! operator mailbox (only its newest messages, so a full read is marked
//! possibly incomplete) and its waiting agents from the Fleet snapshot, but
//! no review items. A review item on another host is decided here only when
//! that host is in control mode and its relay applies decisions exactly
//! (`fleet_review_dispose_v1`, the section's `decides_reviews`); otherwise
//! it is shown and decided on its own host. Every host section names what it
//! covers and what could not be read, and a host that is not online is
//! listed as such, so nothing is silently missing.
//!
//! A remote question is answered over Fleet only on a control-mode host,
//! and only after reading the request back from that host and checking it
//! is addressed to the operator console: a Fleet reply to anything else
//! would be sent as the agent in that pane. The history is per host too:
//! a relay that answers `fleet_decision_history_v1` sends its host's past
//! decisions, read there as its operator console; an older or offline host
//! is listed with what kept it out.
//!
//! A remote review decision names its host; the host's relay checks the
//! option against its own copy of the item, records the person (`by`) and
//! the composed note, and reports what its store holds after: the same
//! decision again is a replay, anything else already recorded a conflict,
//! and an answer about any other item id is refused. Only the dashboard
//! sends it: the IPC `fleet_command` path refuses the operation, so an
//! agent on this host cannot decide a result on another one.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use super::decision_submit;
use super::server::AppState;

#[path = "decision_attested.rs"]
mod attested;
#[path = "decision_check.rs"]
mod check;
use crate::collaboration::CollaborationError as E;
use crate::collaboration::ExternalCards;
use crate::decision::Submission;
pub(super) use check::check_handler;

/// Tend for Mac reads other hosts' queues with the same limit
/// (`FleetDecisions.dashboardQueueLimit`), so it never links to an item
/// this page leaves out.
const DEFAULT_LIMIT: usize = 100;

#[derive(Debug, Deserialize)]
pub(super) struct DecisionsQuery {
    #[serde(default)]
    limit: Option<usize>,
    /// History only: also list the items tendd closed itself
    /// (`?closures=true`). A page that cannot draw them leaves it off.
    #[serde(default)]
    closures: bool,
}

const FLEET_READ_TIMEOUT: Duration = Duration::from_secs(6);
use crate::fleet_decisions::{local_alias, remote_alias};

const FLEET_WRITE_TIMEOUT: Duration = crate::fleet_decisions::FLEET_WRITE_TIMEOUT;

/// The routing envelope for operator-console reads and replies on a Fleet
/// host: not a terminal, so it works after the host's last pane closed.
fn console_route() -> crate::PaneKey {
    crate::PaneKey {
        window: crate::WindowKey {
            session: crate::SessionKey {
                endpoint: crate::BackendEndpoint {
                    host: crate::backend::HostKind::Tmux,
                    socket: "default".into(),
                },
                session_id: "console".into(),
            },
            window_id: "console".into(),
        },
        pane_id: "console".into(),
    }
}

async fn fleet_hosts(state: &AppState) -> Vec<crate::fleet::FleetHostSnapshot> {
    match &state.fleet {
        Some(fleet) => fleet.store.snapshot_selected(None).await.hosts,
        None => Vec::new(),
    }
}

fn state_label(state: crate::fleet::FleetHostState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

/// Read only controller-configured Fleet annotations. Relay data cannot
/// choose the origin where the operator is asked to sign in.
fn approval_dashboard_url(value: &str) -> Option<url::Url> {
    let mut url = url::Url::parse(value).ok()?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.set_path(&format!("{}/needs", url.path().trim_end_matches('/')));
    Some(url)
}

/// Whether `host`'s relay leaves external participants' cards out (or reads
/// them alone) at the source when asked
/// ([`crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY`]). A paired
/// device gets nothing of any other host's queue or history: only that it
/// needs an update ([`needs_update_section`]). The filter applies to the
/// relay's own queue read, so a host that does not send that
/// (`fleet_decision_queue_v1`, read from its mailbox instead) does not
/// filter either.
pub(in crate::dashboard) fn filters_external(host: &crate::fleet::FleetHostSnapshot) -> bool {
    let has = |capability: &str| host.capabilities.iter().any(|c| c == capability);
    has(crate::fleet::FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY)
        && has(crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY)
        && has(crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY)
}

/// Whether `host`'s relay reads the operator's page without external cards
/// at the source, in the operator's words
/// ([`crate::fleet::FLEET_DECISION_ORDINARY_CAPABILITY`]): Home's board then
/// holds that host's ordinary cards from that read, never from a page
/// external cards can fill.
fn reads_ordinary(host: &crate::fleet::FleetHostSnapshot) -> bool {
    host.capabilities
        .iter()
        .any(|c| c == crate::fleet::FLEET_DECISION_ORDINARY_CAPABILITY)
}

/// Whether a paired device's decisions may go to `host`
/// ([`crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY`]).
pub(in crate::dashboard) fn device_decisions(host: &crate::fleet::FleetHostSnapshot) -> bool {
    host.capabilities
        .iter()
        .any(|c| c == crate::fleet::FLEET_DEVICE_DECISIONS_CAPABILITY)
}

/// A paired device's whole section for a Fleet host whose relay does not
/// filter external cards at the source ([`filters_external`]): no cards,
/// waiting agents, history or count from it, nothing read from it at all,
/// only `needs_update`. Its tend reads and sends external participants'
/// cards with everything else, and none of them may reach a device, nor
/// anything that would vary with them.
fn needs_update_section(host: &crate::fleet::FleetHostSnapshot, list: &str) -> serde_json::Value {
    let mut section = json!({
        "alias": host.alias, "local": false,
        "control": host.mode == crate::fleet::HostAccessMode::Control,
        "needs_update": true, "covers": [],
        "unavailable": ["this host's tend must be updated before a paired device sees its decisions"],
    });
    section[list] = match list {
        "history" => json!(crate::decision_queue::assemble_history(Vec::new(), &[], 0)),
        _ => json!(crate::decision_queue::assemble_queue(
            &[],
            &[],
            Vec::new(),
            0
        )),
    };
    section
}

/// A paired device's queue section for a Fleet host: read without external
/// cards at the source, or [`needs_update_section`] when its relay cannot.
async fn device_remote_section(
    state: &AppState,
    fleet: &crate::fleet::FleetRuntime,
    host: crate::fleet::FleetHostSnapshot,
    limit: usize,
) -> serde_json::Value {
    if filters_external(&host) {
        remote_queue_section(state, fleet, host, limit, ExternalCards::Hide).await
    } else {
        needs_update_section(&host, "queue")
    }
}

/// The filter to ask of `host`: `external` when its relay applies it, else
/// the plain read (an operator's; a device never reads such a host).
fn asked_of(host: &crate::fleet::FleetHostSnapshot, external: ExternalCards) -> ExternalCards {
    if filters_external(host) {
        external
    } else {
        ExternalCards::Include
    }
}

/// One Fleet host's part of the queue; `external` is asked of a relay only
/// when it can apply it ([`filters_external`]).
async fn remote_section(
    state: &AppState,
    fleet: &crate::fleet::FleetRuntime,
    host: crate::fleet::FleetHostSnapshot,
    limit: usize,
    external: ExternalCards,
) -> serde_json::Value {
    use crate::fleet::{FleetHostState, FleetOperation, HostAccessMode};
    let control = host.mode == HostAccessMode::Control;
    if !matches!(
        host.state,
        FleetHostState::Online | FleetHostState::Degraded
    ) {
        return json!({
            "alias": host.alias, "local": false, "control": control,
            "covers": [], "unavailable": [format!("host is {}", state_label(host.state))],
            "queue": crate::decision_queue::assemble_queue(&[], &[], Vec::new(), limit),
        });
    }
    // A current relay sends its host's whole queue, read there as the
    // operator console: questions, waiting agents and review items.
    let external = asked_of(&host, external);
    if host
        .capabilities
        .iter()
        .any(|c| c == crate::fleet::FLEET_DECISION_QUEUE_CAPABILITY)
    {
        return match fleet
            .execute(
                host.alias.clone(),
                FleetOperation::DecisionQueue { limit, external },
                FLEET_READ_TIMEOUT,
            )
            .await
        {
            Ok(crate::fleet::FleetCommandResult {
                accepted: true,
                decision_queue: Some(queue),
                ..
            }) => {
                let mut queue = *queue;
                super::turn_people::enrich(state, &mut queue, Some(&host)).await;
                queue_section(&host, queue)
            }
            // A reply without the queue is not an empty queue.
            Ok(_) => json!({
                "alias": host.alias, "local": false, "control": control,
                "covers": [], "unavailable": ["decision queue: the host's reply carried none"],
                "queue": crate::decision_queue::assemble_queue(&[], &[], Vec::new(), limit),
            }),
            Err(error) => json!({
                "alias": host.alias, "local": false, "control": control,
                "covers": [], "unavailable": [format!("decision queue: {error}")],
                "queue": crate::decision_queue::assemble_queue(&[], &[], Vec::new(), limit),
            }),
        };
    }
    // An older relay: questions from its mailbox, which carries only the
    // newest messages, and agents from the Fleet snapshot.
    let agents = host
        .remote
        .as_ref()
        .map(|remote| remote.agents.clone())
        .unwrap_or_default();
    let mut covers = vec!["waiting agents"];
    let mut unavailable = vec!["review items: not read over Fleet".to_owned()];
    let human = match fleet
        .execute(
            host.alias.clone(),
            FleetOperation::CollaborationMailbox {
                pane: console_route(),
                operator_only: true,
                if_unchanged: None,
            },
            FLEET_READ_TIMEOUT,
        )
        .await
    {
        Ok(result) => {
            covers.insert(0, "questions");
            // The mailbox read stops at the newest messages, answered ones
            // included: when it is full, an older open question may be
            // past the cut, so the section says it may be incomplete.
            if result.collaboration_incoming.len() >= crate::fleet::FLEET_MAILBOX_REQUEST_LIMIT {
                unavailable.insert(
                    0,
                    "older questions: this host's tend sends only its newest messages; upgrade it for the full queue".to_owned(),
                );
            }
            // Only what is addressed to the operator console counts.
            result
                .collaboration_incoming
                .into_iter()
                .filter(|request| request.to.console)
                .collect()
        }
        Err(error) => {
            unavailable.insert(0, format!("questions: {error}"));
            Vec::new()
        }
    };
    let mut queue = crate::decision_queue::assemble_queue(&human, &agents, Vec::new(), limit);
    super::turn_people::enrich(state, &mut queue, Some(&host)).await;
    queue.truncated |= unavailable
        .iter()
        .any(|note| note.starts_with("older questions"));
    json!({
        "alias": host.alias, "node_id": host.node_id, "local": false, "control": control,
        "covers": covers, "unavailable": unavailable, "queue": queue,
    })
}

/// `GET /api/decisions`: what is waiting on the person, per host, each in
/// queue order.
pub(super) async fn queue_handler(
    State(state): State<AppState>,
    Query(query): Query<DecisionsQuery>,
    headers: axum::http::HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
) -> Response {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    let person = super::turn_people::viewer(&state, &headers, device.as_deref());
    let decide_only = !can_allow_permission(device.as_deref());
    let now = time::OffsetDateTime::now_utc();
    // A device's queue is read without external cards (which it never gets):
    // at the source where the host can, otherwise its page filled past them.
    // Their number per host comes from a read of those cards alone.
    let (mut hosts, counts) = if device.is_some() {
        let page = limit.clamp(1, crate::decision_queue::MAX_QUEUE_LIMIT);
        let (first, audiences) = device_queue_sections(&state, page + 1, true).await;
        let counts = external_counts(&audiences, person.as_deref());
        let hosts = device_page(page, "queue", first, |section, n| {
            reread_queue_section(&state, section, n)
        })
        .await;
        (hosts, counts)
    } else {
        (queue_sections(&state, limit).await, HashMap::new())
    };
    for host in &mut hosts {
        crate::home_board::scope_queue(host, person.as_deref(), decide_only, now);
        // Approvals of outbound sends and external participants' messages
        // form the queue's External group.
        super::external_work::mark_queue(host);
        if device.is_none() && host["local"] == true {
            super::external_work::offer_text_allowance(&state, host);
        }
        // A paired device never receives an external participant's card at all:
        // its payload (objectives, excerpts, private-repo grants, an external
        // question's text) is for the local owner only. The owner over
        // loopback/console still sees the full External group.
        // It gets only how many were removed (`external_waiting`), so the app
        // can say some wait on the web or Mac: no names, text or recipients.
        // A host whose count could not be read in full gets none (absent,
        // never a guessed zero).
        if device.is_some() {
            let alias = host["alias"].as_str().unwrap_or_default();
            let waiting = counts.get(alias).copied();
            super::external_work::strip_external_from_section(host);
            if let Some(waiting) = waiting {
                host["external_waiting"] = json!(waiting);
            }
        }
    }
    let answer = json!({
        "person_targeting": person.is_some(),
        "hosts": hosts,
        "can_allow_provider_permissions": can_allow_permission(device.as_deref()),
        "remote_approvals": remote_approvals(&state, device.as_deref()),
    });
    if device.is_some() {
        // Every host's page combined (each bounded on its own): projected
        // here, never read back by the middleware, so no total bound turns
        // a valid page into an error.
        return super::server::projected_json(answer);
    }
    Json(answer).into_response()
}

/// Whether this caller's explicit approval of a card on another host goes
/// there as the owner's verified decision, where the host's section says
/// `owner_approvals` (`decision_attested.rs`): a paired device with operate
/// access, on a dashboard with a Fleet hub key. An operator session or
/// token decides on the host's own dashboard.
pub(in crate::dashboard) fn remote_approvals(
    state: &AppState,
    device: Option<&super::devices::DeviceAuth>,
) -> bool {
    device.is_some_and(|device| device.scope == super::devices::Scope::Operate)
        && state.owner_trust.is_some()
}

/// The decision queue, one section per host, as `GET /api/decisions`
/// returns it (Home's board interleaves these into Your turn).
pub(super) async fn queue_sections(state: &AppState, limit: usize) -> Vec<serde_json::Value> {
    let fleet_hosts = fleet_hosts(state).await;
    let mut hosts = vec![
        local_queue_section(
            state,
            local_alias(&fleet_hosts),
            limit,
            ExternalCards::Include,
        )
        .await,
    ];
    if let Some(fleet) = &state.fleet {
        let sections =
            futures::future::join_all(fleet_hosts.into_iter().filter(|host| !host.local).map(
                |host| remote_queue_section(state, fleet, host, limit, ExternalCards::Include),
            ))
            .await;
        hosts.extend(sections);
    }
    hosts
}

/// The queue sections Home's board is built from, for the operator
/// ([`super::home::board`]) and for a paired device's copy of it
/// ([`super::home::device_raw_board`]): one read per host decides which
/// ordinary cards the board holds and what that host's queue covers, read
/// without external cards so they never take a page slot; each of its items
/// carries, as `device_view`, the same item as a paired device reads it.
/// External cards are added beside them for the operator only, from a read
/// that never decides which ordinary cards are held ([`owner_sections`]
/// keeps them, [`device_sections`] leaves them out):
///
/// - this host: [`crate::decision_queue::read_pending_both`], and an
///   external-only read;
/// - a Fleet host whose relay filters: its read without external cards (in
///   a device's words, as its relay redacts them), the operator's read of
///   its ordinary cards for the operator's words of the same items (an
///   item it lacks, or has in another generation, keeps the device's
///   words; its keys are the held read's), and an external-only read for
///   the external cards. The operator's read is the one without external
///   cards at the source ([`ExternalCards::Ordinary`]) where the relay
///   reads it ([`reads_ordinary`]), else the plain read ([`refilled`]);
/// - any other Fleet host: the operator's plain read alone, on a page of
///   `limit` cards besides external ones ([`refilled`]), marked
///   `device_unreadable` (a device's copy shows only that it needs an
///   update); for a board built for a paired device (`device`), not read
///   at all: the host needs an update, on both its boards (no cards, not
///   covered).
pub(in crate::dashboard) async fn board_sections(
    state: &AppState,
    limit: usize,
    device: bool,
) -> Vec<serde_json::Value> {
    let fleet_hosts = fleet_hosts(state).await;
    let alias = local_alias(&fleet_hosts);
    let mut hosts = vec![local_board_section(state, alias, limit).await];
    if let Some(fleet) = &state.fleet {
        let sections =
            futures::future::join_all(fleet_hosts.into_iter().filter(|host| !host.local).map(
                |host| async move {
                    if !filters_external(&host) {
                        if device {
                            return needs_update_section(&host, "queue");
                        }
                        let mut section = refilled(limit, |n| {
                            remote_queue_section(
                                state,
                                fleet,
                                host.clone(),
                                n,
                                ExternalCards::Include,
                            )
                        })
                        .await;
                        section["device_unreadable"] = json!(true);
                        return section;
                    }
                    let (held, plain, external) = tokio::join!(
                        remote_queue_section(
                            state,
                            fleet,
                            host.clone(),
                            limit,
                            ExternalCards::Hide
                        ),
                        async {
                            // External cards take no slot of it: one read,
                            // never read again larger.
                            if reads_ordinary(&host) {
                                return remote_queue_section(
                                    state,
                                    fleet,
                                    host.clone(),
                                    limit,
                                    ExternalCards::Ordinary,
                                )
                                .await;
                            }
                            refilled(limit, |n| {
                                remote_queue_section(
                                    state,
                                    fleet,
                                    host.clone(),
                                    n,
                                    ExternalCards::Include,
                                )
                            })
                            .await
                        },
                        remote_queue_section(
                            state,
                            fleet,
                            host.clone(),
                            limit,
                            ExternalCards::Only
                        ),
                    );
                    let started = started_at(&host);
                    let mut section = owner_section(plain, &held, &started);
                    add_external_cards(&mut section, &external, reads_ordinary(&host));
                    section
                },
            ))
            .await;
        hosts.extend(sections);
    }
    hosts
}

/// This host's [`board_sections`] entry.
async fn local_board_section(state: &AppState, alias: String, limit: usize) -> serde_json::Value {
    let agents = state.store.snapshot().await;
    let (views, mut external) = tokio::join!(
        crate::decision_queue::read_pending_both(
            &state.reviews,
            &state.collaboration,
            &agents,
            limit,
        ),
        crate::decision_queue::read_pending_for(
            &state.reviews,
            &state.collaboration,
            &agents,
            limit,
            true,
            ExternalCards::Only,
        ),
    );
    let crate::decision_queue::QueueViews {
        owner: mut held,
        owner_shown,
        device,
        device_stored,
    } = views;
    let mut device = device.unwrap_or_default();
    super::turn_people::enrich(state, &mut held, None).await;
    super::turn_people::enrich(state, &mut device, None).await;
    super::turn_people::enrich(state, &mut external, None).await;
    let json =
        |item: &crate::decision_queue::PendingItem| serde_json::to_value(item).unwrap_or_default();
    let mut section = json!({
        "alias": alias, "local": true, "control": true,
        "decides_reviews": true,
        "outside": true,
        "subject_check": true,
        "close_unanswerable": state.collaboration.close_unanswerable_enabled(),
        "covers": ["questions", "waiting agents", "review items"],
        "unavailable": held.unavailable.clone(), "queue": held,
    });
    if let Some(items) = section
        .pointer_mut("/queue/items")
        .and_then(serde_json::Value::as_array_mut)
    {
        for (item, shown) in items.iter_mut().zip(&owner_shown) {
            item["device_view"] = json(shown);
        }
    }
    // A device's own page (ordered and bounded on what it receives, with
    // its own assignments, coverage and counts), each card as stored with
    // the device's words as `device_view`: the device's copy of the board
    // is drafted from these ([`device_page_sections`]).
    let mut page = section.clone();
    page["unavailable"] = json!(device.unavailable);
    page["queue"] = serde_json::to_value(&device).unwrap_or_default();
    page["queue"]["items"] = device_stored
        .iter()
        .zip(&device.items)
        .map(|(stored, shown)| {
            let mut item = json(stored);
            item["device_view"] = json(shown);
            item
        })
        .collect();
    section[DEVICE_PAGE] = page;
    add_external_cards(&mut section, &json!({"queue": external}), true);
    section
}

/// A section's own page for a paired device: the whole section as the
/// device's read gives it (its cards, `truncated`, assignments
/// (`turn_people`), counts, `covers` and `unavailable`). Taken out of the
/// operator's sections, it replaces the section in
/// [`device_page_sections`]; it is never a source of the operator's.
const DEVICE_PAGE: &str = "device_page";

/// A queue item's identity within its host: kind and id.
fn item_identity(item: &serde_json::Value) -> Option<(String, String)> {
    let kind = item.get("kind")?.as_str()?;
    let id = ["request_id", "id", "session_id"]
        .iter()
        .find_map(|key| item.get(*key).and_then(serde_json::Value::as_str))?;
    Some((kind.to_owned(), id.to_owned()))
}

/// A filtering Fleet host's [`board_sections`] entry: the operator's own
/// read (`plain`: [`ExternalCards::Ordinary`], or [`refilled`] from a relay
/// without it) decides its ordinary cards and coverage,
/// as on main; its external cards are left for [`add_external_cards`] (the
/// external-only read). `held` (the read without external cards, in a
/// device's words) never changes them: it gives each card the device's
/// words (`device_view`) where it holds the same generation of it, and is
/// the device's own page ([`DEVICE_PAGE`], [`fleet_device_page`]). A card
/// `held` lacks, or holds in another generation, has no device words: the
/// operator's board's copy for a device leaves it out, as the device's own
/// board (drafted from `held`) does.
fn owner_section(
    mut plain: serde_json::Value,
    held: &serde_json::Value,
    started: &HashMap<String, time::OffsetDateTime>,
) -> serde_json::Value {
    let shown: HashMap<(String, String), &serde_json::Value> = held
        .pointer("/queue/items")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item_identity(item)?, item)))
        .collect();
    let page = fleet_device_page(held, &plain, started);
    if let Some(items) = plain
        .pointer_mut("/queue/items")
        .and_then(serde_json::Value::as_array_mut)
    {
        items.retain(|item| !super::external_work::is_external_item(item));
        for item in items.iter_mut() {
            if let Some(seen) = item_identity(item)
                .and_then(|id| shown.get(&id))
                .filter(|seen| same_generation(item, seen, started))
            {
                item["device_view"] = (*seen).clone();
            }
        }
    }
    plain[DEVICE_PAGE] = page;
    plain
}

/// A filtering Fleet host's page for a paired device ([`DEVICE_PAGE`]):
/// `held`, the read without external cards, whole (its cards, coverage,
/// assignments and counts, a failed read's `unavailable` included). Each
/// card is the operator's words of it when `plain` holds the same
/// generation (for the device board's draft), the device's otherwise,
/// with the device's as `device_view`.
fn fleet_device_page(
    held: &serde_json::Value,
    plain: &serde_json::Value,
    started: &HashMap<String, time::OffsetDateTime>,
) -> serde_json::Value {
    let mut page = held.clone();
    let words: HashMap<(String, String), &serde_json::Value> = plain
        .pointer("/queue/items")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| !super::external_work::is_external_item(item))
        .filter_map(|item| Some((item_identity(item)?, item)))
        .collect();
    if let Some(items) = page
        .pointer_mut("/queue/items")
        .and_then(serde_json::Value::as_array_mut)
    {
        for item in items.iter_mut() {
            let shown = item.clone();
            // Only the same generation of the card, shown by both reads: one
            // changed between them, or that neither read can show the
            // generation of, keeps the device's words, never two
            // generations' keys.
            if let Some(own) = item_identity(item)
                .and_then(|id| words.get(&id))
                .filter(|own| same_generation(own, item, started))
            {
                *item = (*own).clone();
            }
            item["device_view"] = shown;
        }
    }
    page
}

/// When each agent of `host`'s Fleet snapshot started, by session: what
/// its relay puts in a device's `since` of a wait it words generic.
fn started_at(host: &crate::fleet::FleetHostSnapshot) -> HashMap<String, time::OffsetDateTime> {
    host.remote
        .iter()
        .flat_map(|remote| &remote.agents)
        .map(|agent| (agent.session_id.clone(), agent.started_at))
        .collect()
}

/// Whether two reads of a queue item are the same generation of it, by
/// positive evidence only: equal keys (`card_keys`, revision and updates)
/// on both, or, for a waiting agent (which carries no keys), the same state
/// since the same moment. A wait whose text the host's device rewrite made
/// generic carries its agent's start as `since` (`started`, from the Fleet
/// snapshot), never the wait's; the text alone never says so (an ordinary
/// provider approval reads the same words and keeps its moment): a wait
/// held since a moment other than the operator's read's is the same
/// generation only by the fields both reads keep as they are, the same
/// state, its agent's start in the held read and a wait since then in the
/// operator's, and every approval the held read has also in the
/// operator's. Anything else, keys missing on both included, is not.
/// Either way a waiting agent's approvals decide too: the held read's
/// approvals are exactly the operator's that a device is shown (those
/// [`crate::provider_approval::names_external`] leaves), the same ids and
/// as many, so an approval that came or went between the two reads never
/// joins one read's approvals with the other's wait.
fn same_generation(
    own: &serde_json::Value,
    held: &serde_json::Value,
    started: &HashMap<String, time::OffsetDateTime>,
) -> bool {
    let keyed = |at: &str| {
        own.pointer(at)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| {
                held.pointer(at).and_then(serde_json::Value::as_str) == Some(value)
            })
    };
    if own.get("card_keys").is_some() || held.get("card_keys").is_some() {
        return keyed("/card_keys/revision")
            && own.pointer("/card_keys/updates") == held.pointer("/card_keys/updates");
    }
    if own["kind"] != "agent_waiting"
        || held["kind"] != "agent_waiting"
        || !keyed("/state")
        || !same_device_approvals(own, held)
    {
        return false;
    }
    if keyed("/since") {
        return true;
    }
    let at = |item: &serde_json::Value| {
        item["since"].as_str().and_then(|text| {
            time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()
        })
    };
    let start = held["session_id"]
        .as_str()
        .filter(|session| own["session_id"].as_str() == Some(*session))
        .and_then(|session| started.get(session));
    start.is_some_and(|start| {
        at(held) == Some(*start) && at(own).is_some_and(|since| since >= *start)
    })
}

/// Whether `held`'s approvals (a device's read: already without what a
/// device is not shown) are exactly the approvals of `own` (the operator's
/// read) that a device is shown: the same ids, as many. A card either read
/// cannot read as one is never a match.
fn same_device_approvals(own: &serde_json::Value, held: &serde_json::Value) -> bool {
    let cards = |item: &serde_json::Value| -> Option<Vec<crate::provider_approval::Card>> {
        match item.get("provider_approvals") {
            None | Some(serde_json::Value::Null) => Some(Vec::new()),
            Some(cards) => serde_json::from_value(cards.clone()).ok(),
        }
    };
    let (Some(own), Some(held)) = (cards(own), cards(held)) else {
        return false;
    };
    let shown: Vec<uuid::Uuid> = own
        .iter()
        .filter(|card| !crate::provider_approval::names_external(card))
        .map(|card| card.id)
        .collect();
    let held: Vec<uuid::Uuid> = held.iter().map(|card| card.id).collect();
    shown.len() == held.len()
        && shown.iter().collect::<HashSet<_>>() == held.iter().collect::<HashSet<_>>()
}

/// `from`'s external cards appended to `section`'s items (the operator's
/// only; [`device_sections`] leaves them out), and whether that read was
/// whole: `external_truncated` when it was cut, `external_unavailable` with
/// what kept it out when it failed. They tell the operator's board its
/// external cards are incomplete, apart from `truncated` and `unavailable`,
/// which say what the ordinary cards' read covered (and what a snooze
/// compares). The external read's assignments (`turn_people`) and, with
/// `apart` (the section's own read left external cards out: this host's,
/// a Fleet host's `ordinary` read), its exact `unanswerable_count` are kept
/// beside the section for [`owner_sections`] to merge, so an assigned
/// external question stays in its person's Mine and every unanswerable one
/// is counted. A plain read that held external cards already counted them.
/// Only the operator's sections get any of this: [`device_sections`]
/// drops them and a device's page is its own ([`DEVICE_PAGE`]).
/// The external read's assignments, beside an operator's section
/// ([`add_external_cards`]); merged by [`owner_sections`].
const EXTERNAL_PEOPLE: &str = "external_turn_people";
/// The external read's exact unanswerable count, beside an operator's
/// section whose own read left external cards out ([`add_external_cards`]);
/// added by [`owner_sections`].
const EXTERNAL_UNANSWERABLE: &str = "external_unanswerable_count";

fn add_external_cards(section: &mut serde_json::Value, from: &serde_json::Value, apart: bool) {
    let external: Vec<serde_json::Value> = from
        .pointer("/queue/items")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| super::external_work::is_external_item(item))
        .cloned()
        .collect();
    if from.pointer("/queue/truncated") == Some(&json!(true)) {
        section["external_truncated"] = json!(true);
    }
    let unavailable: Vec<serde_json::Value> = ["/unavailable", "/queue/unavailable"]
        .iter()
        .filter_map(|at| from.pointer(at).and_then(serde_json::Value::as_array))
        .flatten()
        .cloned()
        .collect();
    let failed =
        unavailable.is_empty() && !from.get("queue").is_some_and(serde_json::Value::is_object);
    if !unavailable.is_empty() || failed {
        section["external_unavailable"] = if failed {
            json!(["external cards could not be read"])
        } else {
            json!(unavailable)
        };
    }
    // Kept beside the section, never in its queue: [`owner_sections`]
    // merges them for the operator, [`device_sections`] and a device's page
    // never carry them.
    if let Some(people) = from
        .pointer("/queue/turn_people")
        .filter(|people| people.as_object().is_some_and(|p| !p.is_empty()))
    {
        section[EXTERNAL_PEOPLE] = people.clone();
    }
    if apart {
        if let Some(count) = from
            .pointer("/queue/unanswerable_count")
            .filter(|count| count.as_u64().is_some_and(|n| n > 0))
        {
            section[EXTERNAL_UNANSWERABLE] = count.clone();
        }
    }
    if let Some(items) = section
        .pointer_mut("/queue/items")
        .and_then(serde_json::Value::as_array_mut)
    {
        items.extend(external);
    }
}

/// The external read's assignments joined to the section's (an assigned
/// external question stays in its person's Mine) and its exact
/// unanswerable count added to the section's ([`add_external_cards`]).
fn merge_external_queue(
    section: &mut serde_json::Value,
    people: Option<serde_json::Value>,
    unanswerable: Option<serde_json::Value>,
) {
    let Some(queue) = section
        .get_mut("queue")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    if let Some(people) = people.as_ref().and_then(serde_json::Value::as_object) {
        let merged = queue.entry("turn_people").or_insert_with(|| json!({}));
        if !merged.is_object() {
            *merged = json!({});
        }
        for (key, who) in people {
            let mut list = merged[key.as_str()].as_array().cloned().unwrap_or_default();
            for person in who.as_array().into_iter().flatten() {
                if !list.contains(person) {
                    list.push(person.clone());
                }
            }
            merged[key.as_str()] = json!(list);
        }
    }
    if let Some(more) = unanswerable.as_ref().and_then(serde_json::Value::as_u64) {
        let own = queue
            .get("unanswerable_count")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default();
        queue.insert("unanswerable_count".into(), json!(own + more));
    }
}

/// [`board_sections`] as the operator's board reads them: every item in
/// the operator's words, external cards included.
pub(in crate::dashboard) fn owner_sections(
    sections: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    sections
        .iter()
        .map(|section| {
            // `device_unreadable` stays: the board leaves such a host's
            // approvals out of what a unit's revision says is visible.
            let mut section = section.clone();
            let (people, unanswerable) = section
                .as_object_mut()
                .map(|fields| {
                    fields.remove(DEVICE_PAGE);
                    (
                        fields.remove(EXTERNAL_PEOPLE),
                        fields.remove(EXTERNAL_UNANSWERABLE),
                    )
                })
                .unwrap_or_default();
            merge_external_queue(&mut section, people, unanswerable);
            if let Some(items) = section
                .pointer_mut("/queue/items")
                .and_then(serde_json::Value::as_array_mut)
            {
                for item in items.iter_mut() {
                    if let Some(fields) = item.as_object_mut() {
                        fields.remove("device_view");
                    }
                }
            }
            section
        })
        .collect()
}

/// [`board_sections`] as a paired device's copy of the board reads them:
/// the same ordinary items, each in the device's words (`device_view`),
/// no external card; a host it may not read is only that it needs an update
/// (no cards, not covered).
pub(in crate::dashboard) fn device_sections(
    sections: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    sections
        .iter()
        .map(|section| {
            if section["device_unreadable"] == true {
                return json!({
                    "alias": section["alias"], "local": false, "control": section["control"],
                    "needs_update": true, "covers": [],
                    "unavailable": ["this host's tend must be updated before a paired device sees its decisions"],
                    "queue": crate::decision_queue::assemble_queue(&[], &[], Vec::new(), 0),
                });
            }
            let mut section = section.clone();
            if let Some(fields) = section.as_object_mut() {
                fields.remove("external_truncated");
                fields.remove("external_unavailable");
                fields.remove(EXTERNAL_PEOPLE);
                fields.remove(EXTERNAL_UNANSWERABLE);
                fields.remove(DEVICE_PAGE);
            }
            if let Some(items) = section
                .pointer_mut("/queue/items")
                .and_then(serde_json::Value::as_array_mut)
            {
                *items = items
                    .iter()
                    .filter(|item| !super::external_work::is_external_item(item))
                    .filter_map(|item| item.get("device_view").cloned())
                    .collect();
            }
            section
        })
        .collect()
}

/// The sections a paired device's own board is drafted from: per host its
/// own page where the read gave one ([`DEVICE_PAGE`]: this host's, ordered
/// and bounded on what the device receives), else the operator's items. It
/// gives the cards as stored (for the draft) and as [`device_sections`]
/// words them (for the device's copy): the same cards, so the draft and the
/// copy agree, with that page's `truncated`.
pub(in crate::dashboard) fn device_page_sections(
    sections: &[serde_json::Value],
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let paged: Vec<serde_json::Value> = sections
        .iter()
        .map(|section| {
            let mut section = section.clone();
            let Some(page) = section
                .as_object_mut()
                .and_then(|fields| fields.remove(DEVICE_PAGE))
            else {
                return section;
            };
            // The operator's external cards stay for the draft's owner copy
            // ([`device_sections`] drops them), with what that read says of
            // them; everything else is the device's page.
            let external: Vec<serde_json::Value> = section
                .pointer("/queue/items")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter(|item| super::external_work::is_external_item(item))
                .cloned()
                .collect();
            let mut paged = page;
            for key in ["external_truncated", "external_unavailable"] {
                if let Some(value) = section.get(key) {
                    paged[key] = value.clone();
                }
            }
            if !paged["queue"].is_object() {
                paged["queue"] = json!({"items": []});
            }
            let mut items = paged["queue"]["items"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            items.extend(external);
            paged["queue"]["items"] = json!(items);
            paged
        })
        .collect();
    let visible = device_sections(&paged);
    (owner_sections(&paged), visible)
}

/// Per host whose number is known, the audiences of the external cards
/// waiting there, for a paired device's count ([`external_counts`]): this
/// host's from the store, a filtering Fleet host's from an external-only
/// read when complete, no other host's.
pub(in crate::dashboard) async fn device_external_audiences(state: &AppState) -> ExternalAudiences {
    let fleet_hosts = fleet_hosts(state).await;
    let alias = local_alias(&fleet_hosts);
    let mut audiences: ExternalAudiences = local_external_audiences(state)
        .await
        .map(|a| (alias, a))
        .into_iter()
        .collect();
    if let Some(fleet) = &state.fleet {
        let only = crate::decision_queue::MAX_QUEUE_LIMIT;
        let counted = futures::future::join_all(
            fleet_hosts
                .into_iter()
                .filter(|host| !host.local && filters_external(host))
                .map(|host| async move {
                    let section =
                        remote_queue_section(state, fleet, host, only, ExternalCards::Only).await;
                    audiences_of(&section)
                }),
        )
        .await;
        audiences.extend(counted.into_iter().flatten());
    }
    audiences
}

/// A host's queue section with `limit` cards besides its external ones:
/// read again larger (at most [`crate::decision_queue::MAX_QUEUE_LIMIT`], a
/// few rounds) while external cards took page slots and the page was cut,
/// then cut to `limit` other cards (`truncated` when any was cut).
async fn refilled<F, Fut>(limit: usize, read: F) -> serde_json::Value
where
    F: Fn(usize) -> Fut,
    Fut: std::future::Future<Output = serde_json::Value>,
{
    let max = crate::decision_queue::MAX_QUEUE_LIMIT;
    let mut asked = limit;
    let mut section = read(asked).await;
    for _ in 0..4 {
        let items = section["queue"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let external = items
            .iter()
            .filter(|item| super::external_work::is_external_item(item))
            .count();
        if external == 0
            || section["queue"]["truncated"] != true
            || items.len() - external >= limit
            || asked >= max
        {
            break;
        }
        asked = (limit + external).max(asked + 1).min(max);
        section = read(asked).await;
    }
    if let Some(items) = section
        .pointer_mut("/queue/items")
        .and_then(serde_json::Value::as_array_mut)
    {
        let mut ordinary = 0;
        let before = items.len();
        items.retain(|item| {
            if super::external_work::is_external_item(item) {
                return true;
            }
            ordinary += 1;
            ordinary <= limit
        });
        if items.len() < before {
            section["queue"]["truncated"] = json!(true);
        }
    }
    section
}

/// Per host alias whose number is known, the audience of each external card
/// waiting there ([`super::external_work::external_audiences`]): all a paired
/// device's count needs, and nothing else about them.
pub(in crate::dashboard) use crate::home_board::ExternalAudiences;

/// The queue sections for a paired device, read without external cards: this
/// host's and a Fleet host's at the source; a Fleet host whose relay cannot
/// is not read at all ([`needs_update_section`]). With `count`, also the
/// audiences of the external cards per host whose number is known
/// ([`external_counts`]):
///
/// - this host: every open one, straight from the store (no page or byte
///   limit, no sort, no bodies, no second queue read);
/// - a Fleet host that filters: an `only` read, known when complete;
/// - any other Fleet host: none (no `external_waiting`).
///
/// A host whose count cannot be read in full is left out, so its count is
/// absent rather than a silent zero. Writes pass `count: false` and read
/// nothing for it.
pub(in crate::dashboard) async fn device_queue_sections(
    state: &AppState,
    limit: usize,
    count: bool,
) -> (Vec<serde_json::Value>, ExternalAudiences) {
    let fleet_hosts = fleet_hosts(state).await;
    let alias = local_alias(&fleet_hosts);
    let (visible, counted) = tokio::join!(
        local_queue_section(state, alias.clone(), limit, ExternalCards::Hide),
        async {
            if count {
                local_external_audiences(state).await.map(|a| (alias, a))
            } else {
                None
            }
        },
    );
    let mut hosts = vec![visible];
    let mut audiences: ExternalAudiences = counted.into_iter().collect();
    if let Some(fleet) = &state.fleet {
        let remote = futures::future::join_all(
            fleet_hosts
                .into_iter()
                .filter(|host| !host.local)
                .map(|host| remote_device_sections(state, fleet, host, limit, count)),
        )
        .await;
        for (visible, counted) in remote {
            hosts.push(visible);
            audiences.extend(counted);
        }
    }
    (hosts, audiences)
}

/// Whether a section read every item its host holds, so a count from it is
/// exact.
fn complete(section: &serde_json::Value) -> bool {
    section["queue"]["truncated"] != true
        && section["unavailable"].as_array().is_none_or(Vec::is_empty)
}

/// A section's alias and its external cards' audiences, when it is
/// [`complete`].
fn audiences_of(section: &serde_json::Value) -> Option<(String, Vec<Vec<String>>)> {
    complete(section).then(|| {
        (
            section["alias"].as_str().unwrap_or_default().to_owned(),
            super::external_work::external_audiences(section),
        )
    })
}

/// One Fleet host's device section and, with `count` and when known, its
/// external cards' audiences (see [`device_queue_sections`]).
async fn remote_device_sections(
    state: &AppState,
    fleet: &crate::fleet::FleetRuntime,
    host: crate::fleet::FleetHostSnapshot,
    limit: usize,
    count: bool,
) -> (serde_json::Value, Option<(String, Vec<Vec<String>>)>) {
    if filters_external(&host) {
        let only = crate::decision_queue::MAX_QUEUE_LIMIT;
        let (visible, counted) = tokio::join!(
            device_remote_section(state, fleet, host.clone(), limit),
            async {
                if count {
                    let section =
                        remote_queue_section(state, fleet, host, only, ExternalCards::Only).await;
                    audiences_of(&section)
                } else {
                    None
                }
            },
        );
        (visible, counted)
    } else {
        (needs_update_section(&host, "queue"), None)
    }
}

/// The audience of each open external question on this host, read from the
/// store without bodies ([`crate::collaboration::CollaborationStore::open_external_questions`]);
/// `None` when they cannot be read.
async fn local_external_audiences(state: &AppState) -> Option<Vec<Vec<String>>> {
    let questions = state.collaboration.open_external_questions().await.ok()?;
    let audience = super::turn_people::audience(state, None).await;
    Some(
        questions
            .iter()
            .map(|question| {
                audience.as_ref().map_or_else(Vec::new, |audience| {
                    let explicit = question
                        .workspace_id
                        .as_ref()
                        .zip(question.work_id.as_ref())
                        .map(|(ws, w)| crate::work::WorkIdentity::new(ws, w));
                    let session = (question.workspace_id.is_none() && question.work_id.is_none())
                        .then_some(&question.from_session_id);
                    audience.people("human_request", explicit, session)
                })
            })
            .collect(),
    )
}

/// Per host alias, how many external cards wait for this device
/// ([`super::external_work::count_for_device`]).
pub(in crate::dashboard) fn external_counts(
    audiences: &ExternalAudiences,
    person: Option<&str>,
) -> HashMap<String, usize> {
    audiences
        .iter()
        .map(|(alias, cards)| {
            (
                alias.clone(),
                super::external_work::count_for_device(cards, person),
            )
        })
        .collect()
}

/// This host's queue section, as [`queue_sections`] lists it first; with
/// `ExternalCards::Hide`, a paired device's (without external cards).
async fn local_queue_section(
    state: &AppState,
    alias: String,
    limit: usize,
    external: ExternalCards,
) -> serde_json::Value {
    let agents = state.store.snapshot().await;
    let mut local = crate::decision_queue::read_pending_for(
        &state.reviews,
        &state.collaboration,
        &agents,
        limit,
        true,
        external,
    )
    .await;
    super::turn_people::enrich(state, &mut local, None).await;
    json!({
        "alias": alias, "local": true, "control": true,
        "decides_reviews": true,
        // Unanswerable questions are folded (`subject_check_v1`) and can be
        // kept here; Close all only while `[review] close_unanswerable` is on.
        "outside": true,
        "subject_check": true,
        "close_unanswerable": state.collaboration.close_unanswerable_enabled(),
        "covers": ["questions", "waiting agents", "review items"],
        "unavailable": local.unavailable.clone(), "queue": local,
    })
}

/// One Fleet host's queue section, as [`queue_sections`] lists it.
async fn remote_queue_section(
    state: &AppState,
    fleet: &crate::fleet::FleetRuntime,
    host: crate::fleet::FleetHostSnapshot,
    limit: usize,
    external: ExternalCards,
) -> serde_json::Value {
    let dashboard = host
        .annotations
        .get("tend.dashboard_url")
        .and_then(|value| approval_dashboard_url(value));
    // Takes an explicit approval from a paired device with operate access,
    // as the owner's own verified decision (`remote_approvals`).
    let owner_approvals = host.mode == crate::fleet::HostAccessMode::Control
        && host.node_id.is_some()
        && host
            .capabilities
            .iter()
            .any(|capability| capability == crate::owner_attestation::FLEET_APPROVAL_CAPABILITY);
    let mut section = remote_section(state, fleet, host, limit, external).await;
    if owner_approvals {
        section["owner_approvals"] = json!(true);
    }
    if let Some(dashboard) = dashboard {
        section["approval_dashboard"] = json!(dashboard.as_str());
    }
    section
}

/// The Fleet host a section came from (not this host), to read it again.
async fn section_host(
    state: &AppState,
    section: &serde_json::Value,
) -> Option<crate::fleet::FleetHostSnapshot> {
    let alias = section.get("alias")?.as_str()?;
    fleet_hosts(state)
        .await
        .into_iter()
        .find(|host| !host.local && host.alias == alias)
}

/// One host's queue section read again with a larger page, for
/// [`device_page`]; `None` when that host can no longer be named.
async fn reread_queue_section(
    state: &AppState,
    section: serde_json::Value,
    limit: usize,
) -> Option<serde_json::Value> {
    if section["local"] == true {
        let alias = section["alias"].as_str()?.to_owned();
        return Some(local_queue_section(state, alias, limit, ExternalCards::Hide).await);
    }
    let fleet = state.fleet.as_ref()?;
    let host = section_host(state, &section).await?;
    Some(device_remote_section(state, fleet, host, limit).await)
}

/// `GET /api/decisions/history`: past decisions, newest first, per host
/// like the queue. A Fleet host whose relay answers
/// `fleet_decision_history_v1` sends its own history, read there as its
/// operator console; any other host is listed with what kept it out.
pub(super) async fn history_handler(
    State(state): State<AppState>,
    Query(query): Query<DecisionsQuery>,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
) -> Response {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if device.is_some() {
        // Every host's page combined: projected here, never read back.
        return super::server::projected_json(
            device_history_json(&state, limit, query.closures).await,
        );
    }
    Json(history_json(&state, limit, query.closures).await).into_response()
}

/// [`history_json`] for a paired device, which never receives an external
/// participant's card, decided ones included: an answered external question
/// or a decided outbound approval still carries its body, the reply and the
/// recipient. They are left out at the source (a Fleet host that cannot is
/// not read: [`needs_update_section`]), stripped again here (same predicate
/// as the queue's), and they take no page slot: the page is filled with what
/// the device may see.
pub(in crate::dashboard) async fn device_history_json(
    state: &AppState,
    limit: usize,
    include_closures: bool,
) -> serde_json::Value {
    let page = limit.clamp(1, crate::decision_queue::MAX_QUEUE_LIMIT);
    let first = history_json_for(state, page + 1, include_closures, true).await["hosts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut hosts = device_page(page, "history", first, |section, n| async move {
        if section["local"] == true {
            return Some(
                local_history_section(state, section["alias"].clone(), n, include_closures, true)
                    .await,
            );
        }
        let fleet = state.fleet.as_ref()?;
        let host = section_host(state, &section).await?;
        Some(remote_history(fleet, host, n, include_closures, true).await)
    })
    .await;
    hosts
        .iter_mut()
        .for_each(super::external_work::strip_external_for_device);
    // Shaped as `history_json`: `covers` and `history` stay this host's.
    let local = hosts.first().cloned().unwrap_or_default();
    json!({ "covers": local["alias"], "history": local["history"], "hosts": hosts })
}

/// How long a device's page may spend reading hosts again (all at once) after
/// the first read: well inside the app's 30-second request timeout.
const REFILL_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

/// A paired device's page of host sections (`list` is `queue` or `history`),
/// from a first read of `limit + 1` per host: external cards, which the device
/// never receives, take no page slot and never show as `truncated`. A host
/// whose page holds at most `limit` other items, is truncated and has hidden
/// ones is read again alone (`reread`), larger by the hidden count (at most
/// [`crate::decision_queue::MAX_QUEUE_LIMIT`], a few rounds); a reread that
/// comes back with fewer items (a failed read) is dropped and the earlier
/// section kept. Other hosts' sections are left as they were read. Hosts are
/// read again concurrently, all within [`REFILL_BUDGET`]: a host whose
/// rereads have not finished by then keeps its first read, so a slow Fleet
/// host never holds the answer past the app's timeout. Then each
/// host keeps its external cards (counted, then stripped by the caller) and
/// its first `limit` others, and `truncated` says whether more visible items
/// were read than shown (or, with no hidden card on the page, what the host
/// said).
async fn device_page<F, Fut>(
    limit: usize,
    list: &str,
    sections: Vec<serde_json::Value>,
    reread: F,
) -> Vec<serde_json::Value>
where
    F: Fn(serde_json::Value, usize) -> Fut,
    Fut: std::future::Future<Output = Option<serde_json::Value>>,
{
    const ROUNDS: usize = 3;
    let max = crate::decision_queue::MAX_QUEUE_LIMIT;
    let items_at = format!("/{list}/items");
    let truncated_at = format!("/{list}/truncated");
    let external = super::external_work::is_external_item;
    let tally = |section: &serde_json::Value| {
        let items = section.pointer(&items_at).and_then(|v| v.as_array());
        let len = items.map_or(0, Vec::len);
        let hidden = items.map_or(0, |items| items.iter().filter(|i| external(i)).count());
        (len, hidden)
    };
    let tally = &tally;
    let truncated_at = &truncated_at;
    let reread = &reread;
    // One host's rereads, on its own copy; the first read when none helps.
    let refill = |mut section: serde_json::Value| async move {
        let mut fetch = limit + 1;
        for _ in 0..ROUNDS {
            let (len, hidden) = tally(&section);
            let more = section.pointer(truncated_at) == Some(&json!(true));
            if len - hidden > limit || !more || hidden == 0 || fetch >= max {
                break;
            }
            fetch = (fetch + hidden).min(max);
            match reread(section.clone(), fetch).await {
                Some(again) if tally(&again).0 >= len => section = again,
                _ => break,
            }
        }
        section
    };
    let deadline = tokio::time::Instant::now() + REFILL_BUDGET;
    let mut sections = futures::future::join_all(sections.into_iter().map(|first| async move {
        tokio::time::timeout_at(deadline, refill(first.clone()))
            .await
            .unwrap_or(first)
    }))
    .await;
    for section in &mut sections {
        let (_, hidden) = tally(section);
        let Some(items) = section
            .pointer_mut(&items_at)
            .and_then(|v| v.as_array_mut())
        else {
            continue;
        };
        let mut shown = 0;
        items.retain(|item| {
            if external(item) {
                return true;
            }
            shown += 1;
            shown <= limit
        });
        if let Some(truncated) = section.pointer_mut(truncated_at) {
            let host_said = *truncated == json!(true);
            *truncated = json!(shown > limit || (hidden == 0 && host_said));
        }
    }
    sections
}

/// Past decisions per host, as `GET /api/decisions/history` returns them.
pub(in crate::dashboard) async fn history_json(
    state: &AppState,
    limit: usize,
    include_closures: bool,
) -> serde_json::Value {
    history_json_for(state, limit, include_closures, false).await
}

/// [`history_json`]; with `hide_external`, read without external cards (a
/// paired device's): this host's and a Fleet host's at the source; a Fleet
/// host whose relay cannot is not read ([`needs_update_section`]).
async fn history_json_for(
    state: &AppState,
    limit: usize,
    include_closures: bool,
    hide_external: bool,
) -> serde_json::Value {
    let fleet_hosts = fleet_hosts(state).await;
    let covers = local_alias(&fleet_hosts);
    let mut hosts = vec![
        local_history_section(state, json!(covers), limit, include_closures, hide_external).await,
    ];
    if let Some(fleet) = &state.fleet {
        let sections = futures::future::join_all(
            fleet_hosts
                .into_iter()
                .filter(|host| !host.local)
                .map(|host| remote_history(fleet, host, limit, include_closures, hide_external)),
        )
        .await;
        hosts.extend(sections);
    }
    // `history` stays this host's, for a page from before per-host history.
    json!({ "covers": covers, "history": hosts[0]["history"].clone(), "hosts": hosts })
}

/// This host's past decisions, as [`history_json`] lists them first.
async fn local_history_section(
    state: &AppState,
    alias: serde_json::Value,
    limit: usize,
    include_closures: bool,
    hide_external: bool,
) -> serde_json::Value {
    let history = crate::decision_queue::read_history_for(
        &state.reviews,
        &state.collaboration,
        limit,
        true,
        include_closures,
        hide_external,
    )
    .await;
    json!({
        "alias": alias, "local": true, "unavailable": history.unavailable.clone(),
        "history": history,
    })
}

/// One Fleet host's past decisions; with `hide_external` (a paired device's),
/// a host whose relay cannot apply it is not read
/// ([`needs_update_section`]).
async fn remote_history(
    fleet: &crate::fleet::FleetRuntime,
    host: crate::fleet::FleetHostSnapshot,
    limit: usize,
    include_closures: bool,
    hide_external: bool,
) -> serde_json::Value {
    use crate::fleet::{FleetHostState, FleetOperation};
    let empty = || crate::decision_queue::assemble_history(Vec::new(), &[], limit);
    let can_finish_tasks = host.mode == crate::fleet::HostAccessMode::Control
        && host
            .capabilities
            .iter()
            .any(|capability| capability == crate::task_control::FINISH_CAPABILITY);
    let section = |history: crate::decision_queue::DecisionHistory, unavailable: Vec<String>| json!({ "alias": host.alias, "local": false, "can_finish_tasks": can_finish_tasks, "unavailable": unavailable, "history": history });
    if hide_external && !filters_external(&host) {
        return needs_update_section(&host, "history");
    }
    if !matches!(
        host.state,
        FleetHostState::Online | FleetHostState::Degraded
    ) {
        return section(
            empty(),
            vec![format!("host is {}", state_label(host.state))],
        );
    }
    if !host
        .capabilities
        .iter()
        .any(|c| c == crate::fleet::FLEET_DECISION_HISTORY_CAPABILITY)
    {
        return section(
            empty(),
            vec!["decision history: this host's tend does not send it; upgrade it".into()],
        );
    }
    // Only a relay that says it can is asked for closures (tendd's Fleet
    // manager refuses it to any other); an older one gets the request it
    // knows and answers the plain history.
    let include_closures = include_closures
        && host
            .capabilities
            .iter()
            .any(|c| c == crate::fleet::FLEET_DECISION_HISTORY_CLOSURES_CAPABILITY);
    match fleet
        .execute(
            host.alias.clone(),
            FleetOperation::DecisionHistory {
                limit,
                include_closures,
                hide_external,
            },
            FLEET_READ_TIMEOUT,
        )
        .await
    {
        // A reply without the history is not an empty history.
        Ok(result) => match result.decision_history {
            Some(history) if result.accepted => {
                let unavailable = history.unavailable.clone();
                section(*history, unavailable)
            }
            _ => section(
                empty(),
                vec!["decision history: the host's reply carried none".into()],
            ),
        },
        Err(error) => section(empty(), vec![format!("decision history: {error}")]),
    }
}

/// `GET /home` and `GET /needs`: Home, Tend for Mac's Home in the browser,
/// which renders the two reads above with the Fleet snapshot. Like every
/// dashboard page it is never framed, and it runs under a strict CSP
/// ([`super::assets`]).
pub(super) async fn page_handler(headers: axum::http::HeaderMap) -> Response {
    super::assets::page_for(&headers, "home.html")
}

const MAX_NOTE_BYTES: usize = 1024;
const MAX_ANSWER_BYTES: usize = 16 * 1024;
const MAX_AUDIT_BYTES: u64 = 4 * 1024 * 1024;

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// Who is deciding, as recorded: the signed-in operator's email, else the
/// bearer token.
/// The display label (`web:<email>`, `web:token`) and, for a session, the
/// identity that authorized it (issuer and subject) for the audit line: an
/// email is shown, not trusted, and may be absent.
///
/// A paired device (admitted by the decision gate, which hands it over as
/// a request extension) is `app:<device name>#<id prefix>`; its audit line
/// names the device and who approved it.
pub(super) fn operator_identity(
    state: &AppState,
    headers: &HeaderMap,
    device: Option<&super::devices::DeviceAuth>,
) -> (String, serde_json::Value) {
    if let Some(device) = device {
        return (
            super::devices::Device::label(&device.name, &device.id),
            json!({ "credential": "device", "device": device.id, "approved_by": device.approved_by }),
        );
    }
    match super::operator::authenticate(state.config.token.as_deref(), &state.operator, headers) {
        Some(super::operator::OperatorAuth::Session) => match state.operator.account(headers) {
            Some((issuer, subject, email)) => (
                format!("web:{}", email.as_deref().unwrap_or(&subject)),
                json!({ "issuer": issuer, "subject": subject, "email": email }),
            ),
            None => ("web:operator".into(), serde_json::Value::Null),
        },
        _ => ("web:token".into(), json!({ "credential": "token" })),
    }
}

/// Mask every email address in `value`: a field named `email` entirely,
/// and any `local@domain.tld` inside other strings, keeping the first
/// character of the local part and the domain (`k***@example.com`).
fn mask_emails(value: &mut serde_json::Value) {
    // A known address is masked wherever it is repeated (the `web:<email>`
    // label), whatever its syntax; then the scan below catches the rest.
    let mut known = Vec::new();
    collect_email_fields(value, &mut known);
    known.retain(|email| !email.is_empty());
    known.sort_by_key(|email| std::cmp::Reverse(email.len()));
    known.dedup();
    mask_known_and_free(value, &known);
}

/// A field that holds one address: `email`, or an email-shaped `subject`
/// (a provider without an email claim may use the address as subject).
fn holds_address(key: &str, text: &str) -> bool {
    key.eq_ignore_ascii_case("email") || (key.eq_ignore_ascii_case("subject") && text.contains('@'))
}

fn collect_email_fields(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_email_fields(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, field) in map {
                match field {
                    serde_json::Value::String(text) if holds_address(key, text) => {
                        out.push(text.clone());
                    }
                    _ => collect_email_fields(field, out),
                }
            }
        }
        _ => {}
    }
}

fn mask_known_and_free(value: &mut serde_json::Value, known: &[String]) {
    match value {
        serde_json::Value::String(text) => {
            // An operator label is `web:<email or subject>`: mask the rest
            // whole, whatever the address's syntax.
            if let Some(address) = text.strip_prefix("web:").filter(|a| a.contains('@')) {
                *text = format!("web:{}", mask_whole_email(address));
                return;
            }
            if text.contains('@') {
                let mut masked = text.clone();
                for email in known {
                    masked = masked.replace(email.as_str(), &mask_whole_email(email));
                }
                *text = mask_emails_in(&masked);
            }
        }
        serde_json::Value::Array(items) => items
            .iter_mut()
            .for_each(|item| mask_known_and_free(item, known)),
        serde_json::Value::Object(map) => {
            for (key, field) in map.iter_mut() {
                match field {
                    serde_json::Value::String(text) if holds_address(key, text) => {
                        *text = mask_whole_email(text);
                    }
                    _ => mask_known_and_free(field, known),
                }
            }
        }
        _ => {}
    }
}

/// A field that holds one address: nothing of the local part past its
/// first character is kept, whatever its syntax.
fn mask_whole_email(text: &str) -> String {
    match text.rsplit_once('@') {
        Some((local, domain)) => {
            let first: String = local.chars().take(1).collect();
            format!("{first}***@{domain}")
        }
        None if text.is_empty() => String::new(),
        None => "***".into(),
    }
}

/// Mask addresses inside free text (a device name, a label). The local part
/// runs back from `@` to whitespace or a delimiter that cannot sit in an
/// unquoted address, or is a whole quoted string, so non-ASCII and unusual
/// local parts are masked whole. Any domain counts, `localhost` included:
/// over-masking a log line costs nothing.
pub(in crate::dashboard) fn mask_emails_in(text: &str) -> String {
    let delimiter = |c: char| c.is_whitespace() || "\"<>()[]{},;:\\".contains(c);
    let domain_char = |c: char| c.is_alphanumeric() || c == '.' || c == '-';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let (before, after) = rest.split_at(at);
        let after = &after[1..];
        let quoted_start = before.strip_suffix('"').and_then(|inner| inner.rfind('"'));
        let local_start = quoted_start.unwrap_or_else(|| {
            before
                .char_indices()
                .rev()
                .take_while(|(_, c)| !delimiter(*c) && *c != '@')
                .last()
                .map_or(before.len(), |(index, _)| index)
        });
        let domain_len = after
            .char_indices()
            .find(|(_, c)| !domain_char(*c))
            .map_or(after.len(), |(index, _)| index);
        let local = &before[local_start..];
        let domain = after[..domain_len].trim_end_matches('.');
        // Already masked (a known address above) or not an address.
        if local.is_empty()
            || local.ends_with("***")
            || !domain.starts_with(|c: char| c.is_alphanumeric())
        {
            out.push_str(before);
            out.push('@');
            rest = after;
            continue;
        }
        out.push_str(&before[..local_start]);
        out.extend(local.chars().next());
        out.push_str("***@");
        out.push_str(domain);
        rest = &after[domain.len()..];
    }
    out.push_str(rest);
    out
}

/// One audit line per decision written from the web: when, who, what, and
/// how it ended. Appended to `path` (owner-only, rotated once at 4 MiB)
/// and always logged.
pub(in crate::dashboard) async fn audit(path: Option<&PathBuf>, entry: serde_json::Value) {
    if !try_audit(path, entry).await {
        tracing::warn!(target: "tend::dashboard::decisions", "web decision audit line not written");
    }
}

/// [`audit`], saying whether the line was written (or, without an audit
/// file, logged). For actions that must not happen unrecorded.
pub(crate) async fn try_audit(path: Option<&PathBuf>, entry: serde_json::Value) -> bool {
    // The daemon log is not owner-only like the audit file: it carries the
    // entry with every email address masked.
    let mut logged = entry.clone();
    mask_emails(&mut logged);
    tracing::info!(target: "tend::dashboard::decisions", entry = %logged, "web decision");
    let Some(path) = path else {
        return true;
    };
    let mut line = entry.to_string();
    line.push('\n');
    let path = path.clone();
    let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        use std::io::Write as _;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_AUDIT_BYTES) {
            let mut rotated = path.clone().into_os_string();
            rotated.push(".1");
            std::fs::rename(&path, rotated)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(line.as_bytes())?;
        file.sync_data()
    })
    .await;
    matches!(written, Ok(Ok(())))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewDecision {
    disposition: crate::review::ReviewAction,
    #[serde(default)]
    note: Option<String>,
    /// The option chosen from the item's decision, recorded in the note.
    #[serde(default)]
    option: Option<String>,
    /// The Fleet host the item is on; absent (or this host's alias) for
    /// one filed here.
    #[serde(default)]
    host: Option<String>,
    /// `decision_submission_v1`: the client's key for this decision.
    #[serde(default)]
    submission: Option<String>,
    /// `decision_submission_v1`: the item's `generation` the person saw.
    #[serde(default)]
    generation: Option<u64>,
}

/// `X-Tend-Via: notification`, sent by the iOS app when a notification's
/// button decides, is recorded in that decision's audit line as `"via":
/// "notification"`. A header, because the decision bodies refuse unknown
/// fields; any other value is ignored.
trait Via {
    fn via(self, headers: &HeaderMap) -> Self;
}

impl Via for serde_json::Value {
    fn via(mut self, headers: &HeaderMap) -> Self {
        // `mcp`: sent by the remote MCP endpoint's own call to this route.
        match headers
            .get("x-tend-via")
            .map(axum::http::HeaderValue::as_bytes)
        {
            Some(b"notification") => self["via"] = json!("notification"),
            Some(b"mcp") => self["via"] = json!("mcp"),
            _ => {}
        }
        self
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewEvidenceQuery {
    host: Option<String>,
}

/// Open the one reviewed comparison, under the same credentials as the
/// decision queue. Only the source host resolves the item and reads Git.
pub(super) async fn review_evidence_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ReviewEvidenceQuery>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
) -> Response {
    use crate::review_evidence::DiffStatus;

    let (by, account) = operator_identity(&state, &headers, device.as_deref());
    let result = crate::review_evidence::fetch(
        &state.reviews,
        &state.work_store,
        state.fleet.as_ref(),
        id.clone(),
        query.host.as_deref(),
    )
    .await;
    let (status, host, outcome) = match &result {
        Ok(evidence) => (
            StatusCode::OK,
            Some(evidence.host.as_str()),
            match &evidence.evidence {
                DiffStatus::Available { .. } => json!("available"),
                DiffStatus::Unavailable { reason, .. } => json!(reason),
            },
        ),
        Err(_) => (
            StatusCode::FORBIDDEN,
            query.host.as_deref(),
            json!("scope_denied"),
        ),
    };
    audit(state.decision_audit.as_ref(), json!({
        "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
        "by": by, "account": account, "action": "review_evidence_diff",
        "host": host, "id": id, "outcome": outcome, "status": status.as_u16()
    })).await;
    match result {
        Ok(mut evidence) => {
            // A paired device never reads a recorded external wake inside
            // the diff, a binary or cut section, or an id that confirms
            // hidden content, this host's or a Fleet host's.
            // Its ids are a digest of the diff as sent, so the response is
            // projected here, whole, and the middleware sends it as it is.
            if device.is_some() {
                crate::review_evidence::project_for_device(&mut evidence.evidence);
                let Ok(mut value) = serde_json::to_value(&evidence) else {
                    return error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "review evidence could not be encoded",
                    );
                };
                super::server::project_for_reader(&mut value);
                crate::review_evidence::device_ids(&mut value);
                let mut response = Json(value).into_response();
                response
                    .extensions_mut()
                    .insert(super::server::ProjectedAtSource);
                return response;
            }
            Json(evidence).into_response()
        }
        Err(refusal) => error(status, refusal.to_string()),
    }
}

/// `POST /api/decisions/reviews/{id}`: accept, return or withdraw a review
/// item as the operator, here or on the Fleet host that holds it.
pub(super) async fn review_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(decision): Json<ReviewDecision>,
) -> Response {
    let (by, account) = operator_identity(&state, &headers, device.as_deref());
    let actor = decision_submit::actor(device.as_deref(), &by, &account);
    let submission = match decision_submit::submission(decision.submission.as_deref(), actor, &by) {
        Ok(submission) => submission,
        Err(response) => return *response,
    };
    let sources = state.clone();
    decision_submit::detached(
        &sources,
        review_decide(
            state,
            headers,
            id,
            decision,
            submission,
            (by, account),
            device.is_some(),
        ),
    )
    .await
}

/// `device`: a paired device decides, and gets the review back only as it
/// may read it ([`device_review_body`]).
async fn review_decide(
    state: AppState,
    headers: HeaderMap,
    id: String,
    decision: ReviewDecision,
    submission: Option<Submission>,
    (by, account): (String, serde_json::Value),
    device: bool,
) -> (StatusCode, serde_json::Value) {
    let note = crate::review::decision_note(decision.option.as_deref(), decision.note.as_deref());
    if note
        .as_ref()
        .is_some_and(|note| note.len() > MAX_NOTE_BYTES)
    {
        return failure(
            StatusCode::BAD_REQUEST,
            format!("note exceeds {MAX_NOTE_BYTES} bytes"),
        );
    }
    let hosts = fleet_hosts(&state).await;
    let remote = decision
        .host
        .as_deref()
        .filter(|alias| *alias != local_alias(&hosts) && *alias != "this host")
        .map(str::to_owned);
    let mine = submission.as_ref();
    let (status, outcome, mut body) = match &remote {
        Some(alias) => {
            review_remote(&state, &hosts, alias, &id, &decision, &by, mine, device).await
        }
        None => review_local(&state, &id, &decision, note, &by, mine, device).await,
    };
    if device {
        device_review_body(&mut body, remote.is_some());
    }
    audit(
        state.decision_audit.as_ref(),
        json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": by, "account": account, "action": "review", "host": remote, "id": id,
            "disposition": decision.disposition, "option": decision.option,
            "submission": mine.map(|s| &s.key),
            "outcome": outcome, "status": status.as_u16(),
        }).via(&headers),
    )
    .await;
    (status, body)
}

/// A review decision's answer as a paired device reads it: a review from a
/// Fleet host, whose external rows this host cannot tell, is left out (the
/// receipt says how it ended); this host's has a summary stored from an
/// external wake prompt or naming an external row replaced by a generic one
/// ([`crate::review::ReviewItem::hide_external_summary`]), and every other
/// string of it that is a wake prompt reading `[external]` (ids redacted).
pub(in crate::dashboard) fn device_review_body(body: &mut serde_json::Value, remote: bool) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    if remote {
        object.remove("review");
        return;
    }
    let Some(review) = object.get_mut("review") else {
        return;
    };
    if let Ok(mut item) = serde_json::from_value::<crate::review::ReviewItem>(review.clone()) {
        item.hide_external_summary();
        if let Ok(mut value) = serde_json::to_value(item) {
            // Every other string of the stored review (its decision's
            // needed, options and recommendation, a disposition note...)
            // as any device read gets it: a wake prompt generic, an
            // external id redacted.
            crate::collaboration::hide_external_wake_value(&mut value);
            crate::collaboration::redact::redact_value(&mut value);
            *review = value;
        }
    } else {
        // Not a review this build reads: nothing of it goes out.
        object.remove("review");
    }
}

fn failure(status: StatusCode, message: impl Into<String>) -> (StatusCode, serde_json::Value) {
    (status, json!({ "error": message.into() }))
}

/// The status, what the audit says, and the body.
type ReviewResult = (StatusCode, String, serde_json::Value);

fn review_failure(status: StatusCode, message: String) -> ReviewResult {
    let body = json!({ "error": message });
    (status, message, body)
}

fn with_audit((status, body): (StatusCode, serde_json::Value)) -> ReviewResult {
    let outcome = body["error"].as_str().unwrap_or_default().to_owned();
    (status, outcome, body)
}

/// An unkeyed decision made against another generation of `item`. An item's
/// generation never changes: checking it before recording is exact.
fn generation_changed(
    item: &crate::review::ReviewItem,
    decision: &ReviewDecision,
    note: Option<&str>,
) -> Option<ReviewResult> {
    let decided = item.decided_as(decision.disposition.kind(), note);
    decision
        .generation
        .is_some_and(|seen| !decided && seen != item.generation)
        .then(|| {
            with_audit((
                StatusCode::CONFLICT,
                json!({
                    "error": format!("review {} is generation {}", item.id, item.generation),
                    "receipt": decision_submit::changed(item.generation),
                }),
            ))
        })
}

/// A review item filed on this host, decided in its store.
async fn review_local(
    state: &AppState,
    id: &str,
    decision: &ReviewDecision,
    note: Option<String>,
    by: &str,
    mine: Option<&Submission>,
    device: bool,
) -> ReviewResult {
    use crate::review::ReviewError;
    let item = match state.reviews.get(id.to_owned()).await {
        Ok(item) => item,
        Err(ReviewError::NotFound(_)) => {
            return review_failure(StatusCode::NOT_FOUND, format!("no review item {id}"));
        }
        Err(other) => return review_failure(StatusCode::SERVICE_UNAVAILABLE, other.to_string()),
    };
    if decision
        .option
        .as_ref()
        .is_some_and(|option| !item.offers(option))
    {
        return review_failure(
            StatusCode::BAD_REQUEST,
            "that option is not one this item offers".into(),
        );
    }
    let actor = crate::review::ReviewActor {
        kind: crate::review::ActorKind::User,
        label: Some(by.to_owned()),
    };
    // Checked and recorded in the store's own transaction.
    if mine.is_none() {
        if let Some(changed) = generation_changed(&item, decision, note.as_deref()) {
            return changed;
        }
    }
    let record = async {
        if let Some(submission) = mine {
            state
                .reviews
                .dispose_submitted(
                    id.to_owned(),
                    decision.disposition,
                    actor,
                    note,
                    decision.generation,
                    submission.clone(),
                    true,
                )
                .await
        } else {
            state
                .reviews
                .dispose_exact(id.to_owned(), decision.disposition, actor, note)
                .await
        }
    };
    // A person's Accept of a turn result its agent moved past is refused, in
    // step with the agent's prompts (`turn_result::accept_fenced`).
    let result = if decision.disposition.kind() == crate::review::DispositionKind::Accepted
        && item.is_open()
    {
        match crate::turn_result::accept_fenced(&state.store, &item, record).await {
            Ok(result) => result,
            Err(refusal) => return review_failure(StatusCode::CONFLICT, refusal.into()),
        }
    } else {
        record.await
    };
    let result = settle_accepted(state, result).await;
    match result {
        Ok((item, replay)) => (
            StatusCode::OK,
            if replay {
                "already recorded"
            } else {
                "recorded"
            }
            .into(),
            json!({ "review": item, "host": null, "receipt": decision_submit::recorded(mine) }),
        ),
        Err(ReviewError::Changed { generation, .. }) => with_audit((
            StatusCode::CONFLICT,
            json!({
                "error": format!("review {id} is generation {generation}"),
                "receipt": decision_submit::changed(generation),
            }),
        )),
        Err(ReviewError::Conflict(message)) => {
            // What is recorded instead, read after the refusal.
            match state
                .reviews
                .get(id.to_owned())
                .await
                .ok()
                .and_then(|item| item.disposition)
            {
                Some(recorded) => {
                    with_audit(decision_submit::disposed(&recorded, mine, message, device))
                }
                None => review_failure(StatusCode::CONFLICT, message),
            }
        }
        Err(ReviewError::Invalid(message)) => review_failure(StatusCode::BAD_REQUEST, message),
        Err(other) => review_failure(StatusCode::SERVICE_UNAVAILABLE, other.to_string()),
    }
}

/// Accepting a task's newest result closes the task
/// (`work_accept_done_v1`): the answer carries what it did.
async fn settle_accepted(
    state: &AppState,
    result: Result<(crate::review::ReviewItem, bool), crate::review::ReviewError>,
) -> Result<(crate::review::ReviewItem, bool), crate::review::ReviewError> {
    let (item, replay) = result?;
    let item = crate::work_accept::settled(
        &state.reviews,
        &state.work_store,
        state.home_sources.pipeline_runs.clone(),
        item,
    )
    .await;
    Ok((item, replay))
}

/// Why a keyed decision is not sent to a host too old to check it.
fn too_old_for_keys(alias: &str) -> String {
    format!(
        "{alias} cannot check this decision's submission; upgrade tend on {alias}, or decide it on {alias}'s own dashboard"
    )
}

/// Whether a Fleet host checks a decision's key and generation in its own
/// store (`fleet_decision_submission_v1`).
fn checks_submissions(host: &crate::fleet::FleetHostSnapshot) -> bool {
    host.capabilities
        .iter()
        .any(|c| c == crate::fleet::FLEET_DECISION_SUBMISSION_CAPABILITY)
}

/// A review item on another Fleet host, decided there over Fleet
/// (`fleet_review_dispose_v1`): only on a control-mode host, the option
/// checked and the note composed by that host's relay against its own copy
/// of the item, with the same final, exact semantics as here. A keyed
/// decision is checked there too when the host can
/// (`fleet_decision_submission_v1`); an older host takes only an unkeyed
/// decision, as before.
#[allow(clippy::too_many_lines)] // each refusal names its own reason
#[allow(clippy::too_many_arguments)]
async fn review_remote(
    state: &AppState,
    hosts: &[crate::fleet::FleetHostSnapshot],
    alias: &str,
    id: &str,
    decision: &ReviewDecision,
    by: &str,
    mine: Option<&Submission>,
    device: bool,
) -> ReviewResult {
    use crate::fleet::{FleetOperation, FleetReviewDispose, FleetReviewOutcome, HostAccessMode};
    let Some(fleet) = &state.fleet else {
        return review_failure(StatusCode::NOT_FOUND, "Fleet is not enabled here".into());
    };
    let Some(host) = hosts.iter().find(|host| host.alias == alias && !host.local) else {
        return review_failure(StatusCode::NOT_FOUND, format!("no Fleet host {alias}"));
    };
    if host.mode != HostAccessMode::Control {
        return review_failure(
            StatusCode::FORBIDDEN,
            format!("{alias} is observe-only; decide it there, or set mode = \"control\""),
        );
    }
    if !decides_reviews(host) {
        return review_failure(
            StatusCode::CONFLICT,
            format!("{alias} cannot decide review items over Fleet; upgrade tend there, or decide it on that host"),
        );
    }
    let checked = checks_submissions(host);
    if mine.is_some() && !checked {
        return review_failure(StatusCode::CONFLICT, too_old_for_keys(alias));
    }
    let operation = FleetOperation::ReviewDispose {
        dispose: FleetReviewDispose {
            id: id.to_owned(),
            disposition: decision.disposition,
            by: by.to_owned(),
            option: decision.option.clone(),
            note: decision.note.clone(),
            generation: decision.generation.filter(|_| checked),
            submission: mine.cloned(),
        },
    };
    let outcome = match fleet
        .execute(alias.to_owned(), operation, FLEET_WRITE_TIMEOUT)
        .await
    {
        Ok(result) => result.review_dispose,
        Err(error) => return review_failure(StatusCode::BAD_GATEWAY, format!("{alias}: {error}")),
    };
    let note = crate::review::decision_note(decision.option.as_deref(), decision.note.as_deref());
    match outcome {
        // The host must report the item it was asked about; anything else
        // is not taken as this decision.
        Some(FleetReviewOutcome::Recorded { item, .. }) if item.id != id => review_failure(
            StatusCode::BAD_GATEWAY,
            format!("{alias} answered for review {} instead of {id}", item.id),
        ),
        // Nor an item that does not hold this decision, or a new
        // recording made in someone else's name.
        Some(FleetReviewOutcome::Recorded { item, replay }) => {
            let ours = item.disposition.as_ref().is_some_and(|d| {
                d.by.kind == crate::review::ActorKind::User && d.by.label.as_deref() == Some(by)
            });
            let proven = match (checked, mine) {
                (true, Some(mine)) => item
                    .disposition
                    .as_ref()
                    .and_then(|d| d.submission.as_ref())
                    .is_some_and(|recorded| {
                        recorded.key == mine.key && recorded.actor == mine.actor
                    }),
                _ => true,
            };
            if !item.decided_as(decision.disposition.kind(), note.as_deref())
                || (!replay && !ours)
                || !proven
            {
                review_failure(
                    StatusCode::BAD_GATEWAY,
                    format!("{alias} reported review {id} without this decision"),
                )
            } else {
                let receipt = decision_submit::recorded(mine);
                (
                    StatusCode::OK,
                    if replay {
                        "already recorded"
                    } else {
                        "recorded"
                    }
                    .into(),
                    json!({ "review": item, "host": alias, "receipt": receipt }),
                )
            }
        }
        Some(FleetReviewOutcome::NotFound { message }) => {
            review_failure(StatusCode::NOT_FOUND, message)
        }
        Some(FleetReviewOutcome::Conflict { message, item }) => {
            match item.and_then(|item| item.disposition) {
                Some(recorded) => {
                    with_audit(decision_submit::disposed(&recorded, mine, message, device))
                }
                // The host names what it holds only in words.
                None => with_audit(decision_submit::elsewhere_said(message)),
            }
        }
        Some(FleetReviewOutcome::Changed {
            message,
            generation,
        }) => with_audit((
            StatusCode::CONFLICT,
            json!({ "error": message, "receipt": decision_submit::changed(generation) }),
        )),
        Some(FleetReviewOutcome::Invalid { message }) => {
            review_failure(StatusCode::BAD_REQUEST, message)
        }
        None => review_failure(
            StatusCode::BAD_GATEWAY,
            format!("{alias} did not say how the decision ended"),
        ),
    }
}

/// A current relay's section: its host's whole queue, what can be decided
/// on it from here, and why not.
fn queue_section(
    host: &crate::fleet::FleetHostSnapshot,
    queue: crate::decision_queue::PendingQueue,
) -> serde_json::Value {
    let unanswerable = crate::fleet_decisions::unanswerable_actions(host);
    json!({
        "alias": host.alias, "node_id": host.node_id, "local": false,
        "control": host.mode == crate::fleet::HostAccessMode::Control,
        "decides_reviews": decides_reviews(host),
        "recovers_starts": recovers_starts(host),
        "outside": host.capabilities.iter().any(|c| c == crate::collaboration::outside::CAPABILITY),
        "subject_check": unanswerable.keep,
        "close_unanswerable": unanswerable.close,
        "unanswerable_note": unanswerable.note,
        "covers": ["questions", "waiting agents", "review items"],
        "unavailable": queue.unavailable.clone(), "queue": queue,
    })
}

fn recovers_starts(host: &crate::fleet::FleetHostSnapshot) -> bool {
    host.mode == crate::fleet::HostAccessMode::Control
        && host.node_id.is_some()
        && host.capabilities.iter().any(|capability| {
            capability == crate::collaboration::start_failed::START_RECOVERY_CAPABILITY
        })
}

/// A Fleet host whose review items can be decided from here: control mode
/// and a relay that applies the decision exactly.
fn decides_reviews(host: &crate::fleet::FleetHostSnapshot) -> bool {
    host.mode == crate::fleet::HostAccessMode::Control
        && host
            .capabilities
            .iter()
            .any(|c| c == crate::fleet::FLEET_REVIEW_DISPOSE_CAPABILITY)
}

#[cfg(test)]
pub(crate) use crate::collaboration::DECLINED_WITHOUT_REASON;

/// The reply's body: a decline's as `tend review decline` sends it.
fn reply_body(answer: String, declined: bool) -> String {
    if declined {
        crate::collaboration::declined_reply(answer)
    } else {
        answer
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HumanAnswer {
    answer: String,
    /// The Fleet host the question is on; absent (or this host's alias)
    /// for one asked here.
    #[serde(default)]
    host: Option<String>,
    /// `completed` (the default) for an answer, `declined` for a refusal.
    #[serde(default)]
    declined: bool,
    /// An explicit approval decision rather than a free-form answer.
    #[serde(default)]
    approval: Option<crate::collaboration::ApprovalDecision>,
    /// With `approval: approved` on the card of an external participant's
    /// first send: how many later text-only sends on that engagement may go
    /// out without asking again. The owner's session or token only.
    #[serde(default)]
    allow_text: Option<u32>,
    /// `decision_submission_v1`: the client's key for this answer.
    #[serde(default)]
    submission: Option<String>,
    /// `decision_submission_v1`: the question's `generation` the person
    /// saw; the answer is refused (409, nothing recorded) if the asker
    /// added to it since.
    #[serde(default)]
    generation: Option<u64>,
}

fn operator_approval(
    state: &AppState,
    headers: &HeaderMap,
    device: Option<&super::devices::DeviceAuth>,
    decision: crate::collaboration::ApprovalDecision,
    recorded_by: String,
) -> Option<crate::collaboration::OperatorApproval> {
    use super::operator::{authenticate, OperatorAuth};
    use crate::collaboration::{ApprovalCredential, OperatorApproval};
    let credential = if device.is_some() {
        ApprovalCredential::PairedDevice
    } else {
        match authenticate(state.config.token.as_deref(), &state.operator, headers)? {
            OperatorAuth::Session => ApprovalCredential::OperatorSession,
            OperatorAuth::Bearer => ApprovalCredential::OperatorToken,
        }
    };
    Some(OperatorApproval {
        decision,
        recorded_by,
        credential,
        attested: None,
        allow_text: None,
    })
}

/// `POST /api/decisions/requests/{id}`: answer a human request as the
/// operator console.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderPermissionAnswer {
    session_id: String,
    choice: crate::provider_approval::Choice,
}

fn can_allow_permission(device: Option<&super::devices::DeviceAuth>) -> bool {
    device.is_none_or(|device| device.scope == super::devices::Scope::Operate)
}

pub(super) async fn provider_permission_handler(
    State(state): State<AppState>,
    Path(id): Path<uuid::Uuid>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(answer): Json<ProviderPermissionAnswer>,
) -> Response {
    use crate::provider_approval::{self, Choice};
    let (by, _) = operator_identity(&state, &headers, device.as_deref());
    // A card a paired device never gets is never its to decide: such a
    // request is answered in the agent.
    let external = device.is_some()
        && provider_approval::card(id).is_some_and(|card| provider_approval::names_external(&card));
    let status = if answer.choice == Choice::AllowOnce && !can_allow_permission(device.as_deref()) {
        StatusCode::FORBIDDEN
    } else if external {
        StatusCode::CONFLICT
    } else if provider_approval::decide(id, &answer.session_id, answer.choice) {
        StatusCode::ACCEPTED
    } else {
        StatusCode::CONFLICT
    };
    audit(
        state.decision_audit.as_ref(),
        json!({
            "action": "provider_permission_decision",
            "outcome": if status == StatusCode::ACCEPTED { "delivered_to_waiter" } else { "refused" }, "by": by, "id": id,
            "session_id": answer.session_id, "choice": answer.choice, "status": status.as_u16(),
        }),
    )
    .await;
    match status {
        StatusCode::ACCEPTED => {
            (status, Json(json!({ "status": "delivered_to_waiter" }))).into_response()
        }
        StatusCode::FORBIDDEN => error(status, "Allow once requires operate scope."),
        _ => error(status, provider_approval::OPEN_AGENT),
    }
}

/// Whether this caller may answer a "did not start" item: the operator
/// (session or token), or a paired device with operate scope.
fn can_operate_start(device: Option<&super::devices::DeviceAuth>) -> bool {
    device.is_none_or(|device| device.scope == super::devices::Scope::Operate)
}

async fn start_item(state: &AppState, id: &str) -> bool {
    state.collaboration.is_start_item(id).await
}

pub(super) async fn answer_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(answer): Json<HumanAnswer>,
) -> Response {
    let (by, account) = operator_identity(&state, &headers, device.as_deref());
    let actor = decision_submit::actor(device.as_deref(), &by, &account);
    let submission = match decision_submit::submission(answer.submission.as_deref(), actor, &by) {
        Ok(submission) => submission,
        Err(response) => return *response,
    };
    let device = device.map(|device| device.0);
    let sources = state.clone();
    decision_submit::detached(
        &sources,
        Box::pin(answer_decide(
            state, headers, device, id, answer, submission, by, account,
        )),
    )
    .await
}

/// Whether the answer's `allow_text` may be recorded with it; nothing is
/// recorded otherwise. A paired device is refused before the id is looked at,
/// so the refusal says nothing about the card.
async fn check_allow_text(
    state: &AppState,
    id: &str,
    answer: &HumanAnswer,
    device: bool,
) -> Result<(), (StatusCode, serde_json::Value)> {
    use super::external_work::store::MAX_TEXT_ALLOWANCE;
    let Some(allowed) = answer.allow_text else {
        return Ok(());
    };
    if device {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "allow_text is set only by the owner on the dashboard",
        ));
    }
    if answer.approval != Some(crate::collaboration::ApprovalDecision::Approved) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "allow_text goes only with approval \"approved\"",
        ));
    }
    if !(1..=MAX_TEXT_ALLOWANCE).contains(&allowed) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            format!("allow_text must be 1 to {MAX_TEXT_ALLOWANCE}"),
        ));
    }
    // Looked up in this host's store, so a card on another host has none.
    match super::external_work::takes_text_allowance(state, id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(failure(
            StatusCode::CONFLICT,
            "a text allowance goes only with an engagement's first send on this host; nothing was recorded",
        )),
        Err(_) => Err(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound store is unavailable; nothing was recorded",
        )),
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn answer_decide(
    state: AppState,
    headers: HeaderMap,
    device: Option<super::devices::DeviceAuth>,
    id: String,
    mut answer: HumanAnswer,
    submission: Option<Submission>,
    by: String,
    account: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    use crate::collaboration::ApprovalDecision;
    if answer.answer.len() > MAX_ANSWER_BYTES {
        return failure(
            StatusCode::BAD_REQUEST,
            format!("answer exceeds {MAX_ANSWER_BYTES} bytes"),
        );
    }
    // A paired device never decides an external participant's card (an outbound
    // approval, or a reply to an external question): only the local owner, over
    // loopback/console, may. The device queue never shows these, and a device
    // that guesses the id gets exactly what an unknown id gets (below), so the
    // answer does not even say the card exists.
    let hidden = device.is_some() && super::external_work::is_external_decision(&state, &id).await;
    // Checked as sent: a decline's standard words replace only an empty
    // reason, never an oversized one.
    if answer.declined && answer.approval == Some(ApprovalDecision::Approved) {
        return failure(StatusCode::BAD_REQUEST, "approval and decline disagree");
    }
    answer.declined |= answer.approval == Some(ApprovalDecision::Declined);
    if let Err(refused) = check_allow_text(&state, &id, &answer, device.is_some()).await {
        return refused;
    }
    let approval = match answer.approval {
        Some(decision) => {
            let Some(mut record) =
                operator_approval(&state, &headers, device.as_ref(), decision, by.clone())
            else {
                return failure(
                    StatusCode::UNAUTHORIZED,
                    "operator authentication is required",
                );
            };
            record.allow_text = answer.allow_text;
            Some(record)
        }
        None => None,
    };
    if answer.approval == Some(ApprovalDecision::Approved) && answer.answer.trim().is_empty() {
        answer.answer = "Approved.".into();
    }
    answer.answer = reply_body(answer.answer, answer.declined);
    let status = if answer.declined {
        crate::collaboration::RequestStatus::Declined
    } else {
        crate::collaboration::RequestStatus::Completed
    };
    let mine = submission.as_ref();
    let hosts = fleet_hosts(&state).await;
    let remote = answer
        .host
        .as_deref()
        .filter(|alias| *alias != local_alias(&hosts) && *alias != "this host")
        .map(str::to_owned);
    let (code, body) = if let Some(remote) = &remote {
        if let Some(decision) = answer.approval {
            // Recorded by the request's host from this dashboard's signed
            // attestation, for a device with operate access.
            attested::approve_remote(
                &state,
                &hosts,
                remote,
                &id,
                decision,
                &answer.answer,
                answer.generation,
                mine,
                device.as_ref(),
            )
            .await
        } else {
            answer_remote(
                &state,
                &hosts,
                remote,
                &id,
                status,
                &answer.answer,
                answer.generation,
                mine,
                can_operate_start(device.as_ref()),
                device.as_ref(),
            )
            .await
        }
    } else if hidden {
        // The body is checked first, as the store checks it before looking
        // the request up: a bad body reads alike for a hidden card and an
        // unknown id.
        let checked = if mine.is_some_and(|submission| !submission.valid()) {
            Err(E::InvalidOperatorApproval(id.clone()))
        } else {
            state.collaboration.check_reply_body(&answer.answer)
        };
        match checked {
            Err(e) => failure(StatusCode::BAD_REQUEST, e.to_string()),
            Ok(()) => failure(StatusCode::NOT_FOUND, E::NotFound(id.clone()).to_string()),
        }
    } else if !can_operate_start(device.as_ref()) && start_item(&state, &id).await {
        // A "did not start" item's answers start an agent or change the
        // task: only an operator, or a device allowed to operate.
        failure(
            StatusCode::FORBIDDEN,
            crate::collaboration::start_failed::NEEDS_OPERATE,
        )
    } else {
        answer_local(
            &state,
            &id,
            status,
            answer.answer,
            approval,
            answer.generation,
            mine,
            device.is_some(),
        )
        .await
    };
    let outcome = body["error"].as_str().unwrap_or("recorded").to_owned();
    let mut entry = json!({
        "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
        "by": by, "account": account, "action": "answer", "host": remote, "id": id,
        "declined": answer.declined, "approval": answer.approval,
        "submission": mine.map(|s| &s.key),
        "outcome": outcome, "status": code.as_u16(),
    });
    if let Some(allowed) = answer.allow_text {
        entry["allow_text"] = json!(allowed);
    }
    audit(state.decision_audit.as_ref(), entry.via(&headers)).await;
    (code, body)
}

/// The console of any room is the operator: the store checks that the
/// request is addressed to the console at all.
fn console() -> crate::collaboration::Participant {
    crate::collaboration::Participant::operator_console()
}

#[cfg(test)]
pub(super) fn console_for_test() -> crate::collaboration::Participant {
    console()
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(in crate::dashboard) async fn answer_local_for_test(
    state: &AppState,
    id: &str,
    approval: Option<crate::collaboration::OperatorApproval>,
    device: bool,
) -> (StatusCode, serde_json::Value) {
    answer_local(
        state,
        id,
        crate::collaboration::RequestStatus::Completed,
        "Recorded.".into(),
        approval,
        None,
        None,
        device,
    )
    .await
}

/// A question asked on this host, answered in its store. A key or a
/// generation is checked in the reply's own transaction, and so is a paired
/// device's: a card that became external since it was read is no such
/// request for the device.
#[allow(clippy::too_many_arguments)]
async fn answer_local(
    state: &AppState,
    id: &str,
    status: crate::collaboration::RequestStatus,
    answer: String,
    approval: Option<crate::collaboration::OperatorApproval>,
    generation: Option<u64>,
    mine: Option<&Submission>,
    device: bool,
) -> (StatusCode, serde_json::Value) {
    let console = console();
    // A paired device's answer, an explicit approval decision included, is
    // guarded at the write: a card that became external since the route's
    // check reads as an unknown id and stays open.
    let result = if device {
        state
            .collaboration
            .reply_for_device(
                &console,
                id,
                status,
                answer,
                None,
                approval,
                generation,
                mine.cloned(),
            )
            .await
    } else if generation.is_some() || mine.is_some() {
        state
            .collaboration
            .reply_as_operator(
                &console,
                id,
                status,
                answer,
                approval,
                generation,
                mine.cloned(),
            )
            .await
    } else if let Some(approval) = approval {
        state
            .collaboration
            .reply_with_operator_approval(&console, id, answer, approval)
            .await
    } else {
        state
            .collaboration
            .reply(&console, id, status, answer, Vec::new())
            .await
    };
    match result {
        Ok(request) => (
            StatusCode::OK,
            json!({
                "request_id": request.id,
                "status": request.status,
                "receipt": decision_submit::recorded(mine),
            }),
        ),
        Err(E::Changed { generation, .. }) => (
            StatusCode::CONFLICT,
            json!({
                "error": format!("request {id} changed since it was read (now generation {generation})"),
                "receipt": decision_submit::changed(generation),
            }),
        ),
        Err(e @ E::AlreadyTerminal(_)) => {
            match state
                .collaboration
                .peek_for(&console, id)
                .await
                .ok()
                .and_then(|request| request.reply)
            {
                Some(reply) => decision_submit::answered(&reply, mine, e.to_string(), device),
                None => failure(StatusCode::CONFLICT, e.to_string()),
            }
        }
        Err(e @ E::NotFound(_)) => failure(StatusCode::NOT_FOUND, e.to_string()),
        Err(e @ E::NotParticipant(_)) => failure(StatusCode::FORBIDDEN, e.to_string()),
        Err(
            e @ (E::EmptyMessage
            | E::MessageTooLarge(_)
            | E::InvalidReplyStatus
            | E::InvalidOperatorApproval(_)),
        ) => failure(StatusCode::BAD_REQUEST, e.to_string()),
        Err(other) => failure(StatusCode::SERVICE_UNAVAILABLE, other.to_string()),
    }
}

/// A receipt proves that the owning daemon recorded this choice for this
/// start attempt. The daemon's start worker carries it out asynchronously.
fn start_recovery_receipt(
    alias: &str,
    row: &crate::collaboration::CollaborationRequest,
    recovery: &crate::collaboration::start_failed::StartRecovery,
    device: bool,
) -> Option<(StatusCode, serde_json::Value)> {
    use crate::collaboration::{start_failed::attempt_generation, RequestStatus};
    if row.id != recovery.id || attempt_generation(row) != Some(recovery.attempt) {
        return None;
    }
    let mine = &recovery.submission;
    if let Some(reply) = &row.reply {
        let matching = reply.status == RequestStatus::Completed
            && Some(reply.body.as_str()) == recovery.answer()
            && reply
                .submission
                .as_ref()
                .is_some_and(|s| s.key == mine.key && s.actor == mine.actor);
        if matching {
            let mut receipt = decision_submit::recorded(Some(mine));
            receipt["host"] = json!(alias);
            return Some((
                StatusCode::OK,
                json!({
                    "request_id": row.id, "host": alias, "status": row.status, "receipt": receipt,
                }),
            ));
        }
        return Some(decision_submit::answered(
            reply,
            Some(mine),
            format!("start recovery on {alias} was already answered"),
            device,
        ));
    }
    let generation = row.generation();
    if generation != recovery.generation {
        return Some((
            StatusCode::CONFLICT,
            json!({
                "error": format!("start recovery on {alias} changed"),
                "receipt": decision_submit::changed(generation),
            }),
        ));
    }
    None
}

/// Answer a question on a Fleet host as its operator console: refused for
/// an unknown or observe-only host, and for any request that is not
/// addressed to the console there (a Fleet reply to an agent's request
/// would be sent as that agent). A keyed answer is checked and recorded by
/// the host's own store when it can (`fleet_decision_submission_v1`); an
/// older host is answered as before, its generation checked against the
/// read-back just before, and only without a key: a keyed answer is
/// refused there.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn answer_remote(
    state: &AppState,
    hosts: &[crate::fleet::FleetHostSnapshot],
    alias: &str,
    id: &str,
    status: crate::collaboration::RequestStatus,
    body: &str,
    generation: Option<u64>,
    mine: Option<&Submission>,
    can_operate: bool,
    auth: Option<&super::devices::DeviceAuth>,
) -> (StatusCode, serde_json::Value) {
    use crate::fleet::{FleetOperation, HostAccessMode};
    let device = auth.is_some();
    let Some(fleet) = &state.fleet else {
        return failure(StatusCode::NOT_FOUND, "Fleet is not enabled here");
    };
    let Some(host) = hosts.iter().find(|host| host.alias == alias && !host.local) else {
        return failure(StatusCode::NOT_FOUND, format!("no Fleet host {alias}"));
    };
    if host.mode != HostAccessMode::Control {
        return failure(
            StatusCode::FORBIDDEN,
            format!("{alias} is observe-only; answer it there, or set mode = \"control\""),
        );
    }
    let unknown = || {
        failure(
            StatusCode::NOT_FOUND,
            format!("{alias} has no request {id}"),
        )
    };
    // A paired device's answer goes only to a host that reads it without
    // acknowledging and treats it as a device's; elsewhere it is answered
    // as for an id that host does not have. The owner reads as before.
    if device && !device_decisions(host) {
        return unknown();
    }
    // A paired device's read and write go to the machine the snapshot
    // named, so a card classified there (an approval card's decline goes
    // the attested way) is answered there and nowhere else.
    let pinned = host.node_id.clone().filter(|_| device);
    let run = |operation: FleetOperation| {
        let pinned = pinned.clone();
        async move {
            match pinned {
                Some(node) => {
                    fleet
                        .execute_on_node(alias.to_owned(), node, operation, FLEET_WRITE_TIMEOUT)
                        .await
                }
                None => {
                    fleet
                        .execute(alias.to_owned(), operation, FLEET_WRITE_TIMEOUT)
                        .await
                }
            }
        }
    };
    let read_back = || async {
        run(FleetOperation::CollaborationGet {
            pane: console_route(),
            request_id: id.to_owned(),
            peek: device,
            device,
        })
        .await
        .map(|result| result.collaboration_request)
    };
    let stored = match read_back().await {
        // A paired device reads an external participant's card on that host
        // exactly as an id it does not have, which the host says in its
        // own words (passed on by the relay as an error).
        Ok(Some(stored)) if device && super::external_work::is_external_request(&stored) => {
            return unknown();
        }
        Ok(Some(stored)) => stored,
        Ok(None) => return unknown(),
        Err(error) if device && device_unknown_message(&error, id) => {
            return unknown();
        }
        Err(error) => return failure(StatusCode::BAD_GATEWAY, format!("{alias}: {error}")),
    };
    if stored.id != id || !stored.to.console {
        return failure(
            StatusCode::FORBIDDEN,
            "that request is not addressed to you",
        );
    }
    // An external participant's `ext_message` is an ordinary console question, so
    // the `to.console` guard above does not catch it. A paired device must never
    // answer one: only the local owner may, through the external owner-answer
    // path. Decide this on the ACTUAL fetched request, not a local-store lookup.
    if super::external_work::is_external_request(&stored) {
        return failure(
            StatusCode::FORBIDDEN,
            "an external participant's message is answered only by the owner on its host",
        );
    }
    if stored.human_action == Some(crate::collaboration::HumanAction::Approval) {
        // `declined: true` is an explicit decline: a paired device's goes
        // the attested way, as `approval: declined` does.
        if let (Some(auth), crate::collaboration::RequestStatus::Declined) = (auth, status) {
            return Box::pin(attested::approve_remote(
                state,
                hosts,
                alias,
                id,
                crate::collaboration::ApprovalDecision::Declined,
                body,
                generation,
                mine,
                Some(auth),
            ))
            .await;
        }
        return failure(
            StatusCode::CONFLICT,
            attested::plain_answer_hint(host, id, device && can_operate),
        );
    }
    if let Some(attempt) = crate::collaboration::start_failed::attempt_generation(&stored) {
        use crate::collaboration::start_failed::{StartChoice, StartRecovery, NEEDS_OPERATE};
        let Some(target) = host
            .node_id
            .clone()
            .filter(|_| can_operate && recovers_starts(host))
        else {
            return failure(StatusCode::FORBIDDEN, format!("{NEEDS_OPERATE} ({alias})"));
        };
        let choice = StartChoice::from_answer(body);
        if status != crate::collaboration::RequestStatus::Completed
            || !matches!(choice, StartChoice::Retry | StartChoice::Discard)
        {
            return failure(
                StatusCode::BAD_REQUEST,
                format!("Choose Retry or Discard, or open the task on {alias}."),
            );
        }
        let (Some(submission), Some(generation)) = (mine, generation) else {
            return failure(
                StatusCode::BAD_REQUEST,
                "start recovery requires a submission key and generation",
            );
        };
        let recovery = StartRecovery {
            id: id.to_owned(),
            generation,
            attempt,
            choice,
            submission: submission.clone(),
        };
        if let Some(receipt) = start_recovery_receipt(alias, &stored, &recovery, device) {
            return receipt;
        }
        let result = fleet
            .execute(
                alias,
                FleetOperation::StartRecovery {
                    recovery: recovery.clone(),
                    target,
                },
                FLEET_WRITE_TIMEOUT,
            )
            .await;
        if let Ok(result) = result {
            if let Some(receipt) = result
                .collaboration_request
                .as_ref()
                .and_then(|row| start_recovery_receipt(alias, row, &recovery, device))
            {
                return receipt;
            }
        }
        // A missing write reply is ambiguous. Read the same attempt before
        // telling the caller whether the choice was recorded.
        if let Ok(Some(row)) = read_back().await {
            if let Some(receipt) = start_recovery_receipt(alias, &row, &recovery, device) {
                return receipt;
            }
        }
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error": format!("Could not confirm start recovery on {alias}."),
                "receipt": {"state": "pending", "host": alias},
            }),
        );
    }
    let recorded = |receipt| {
        (
            StatusCode::OK,
            json!({ "request_id": id, "host": alias, "status": status, "receipt": receipt }),
        )
    };
    if let (Some(submission), true) = (mine, checks_submissions(host)) {
        // The host checks the generation and the key in its own reply
        // transaction; what it then holds is the answer.
        let result = run(FleetOperation::DecisionAnswer {
            request_id: id.to_owned(),
            status,
            body: body.to_owned(),
            generation,
            submission: submission.clone(),
            device,
        })
        .await;
        return match result {
            Ok(result) => {
                let proven = result
                    .collaboration_request
                    .as_ref()
                    .filter(|request| request.id == id)
                    .and_then(|request| request.reply.as_ref())
                    .and_then(|reply| reply.submission.as_ref())
                    .is_some_and(|recorded| {
                        recorded.key == submission.key && recorded.actor == submission.actor
                    });
                if proven {
                    recorded(decision_submit::recorded(mine))
                } else {
                    failure(
                        StatusCode::BAD_GATEWAY,
                        format!("{alias} reported request {id} without this answer"),
                    )
                }
            }
            Err(error) if error.contains("changed since it was read") => match read_back().await {
                Ok(Some(now)) => (
                    StatusCode::CONFLICT,
                    json!({ "error": error, "receipt": decision_submit::changed(now.generation()) }),
                ),
                _ => failure(StatusCode::CONFLICT, error),
            },
            Err(error) if error.contains("already terminal") => match read_back().await {
                Ok(Some(now)) => match now.reply {
                    Some(reply) => decision_submit::answered(&reply, mine, error, device),
                    None => failure(StatusCode::CONFLICT, error),
                },
                _ => decision_submit::elsewhere_said(error),
            },
            // Refused at dispatch, or by the holding daemon under its lock
            // (a card that became external): as for an unknown id.
            Err(error) if device && device_unknown_message(&error, id) => unknown(),
            Err(error) => failure(StatusCode::BAD_GATEWAY, format!("{alias}: {error}")),
        };
    }
    // A keyed answer is never written where it cannot be checked: the
    // person would read Recorded for what may be someone else's answer.
    if mine.is_some() {
        return failure(StatusCode::CONFLICT, too_old_for_keys(alias));
    }
    let receipt = decision_submit::recorded(None);
    if stored.status.is_terminal() {
        let same = stored
            .reply
            .as_ref()
            .is_some_and(|reply| reply.status == status && reply.body == body.trim());
        return match (&stored.reply, same) {
            (_, true) => recorded(receipt),
            (Some(reply), false) => decision_submit::answered(
                reply,
                None,
                format!("request {id} is already answered"),
                device,
            ),
            (None, false) => failure(
                StatusCode::CONFLICT,
                format!("request {id} is already answered"),
            ),
        };
    }
    // An older host: read back just now, not in the reply's transaction
    // there; the window is this round trip.
    if generation.is_some_and(|seen| seen != stored.generation()) {
        return (
            StatusCode::CONFLICT,
            json!({
                "error": format!("request {id} changed since it was read (now generation {})", stored.generation()),
                "receipt": decision_submit::changed(stored.generation()),
            }),
        );
    }
    match run(FleetOperation::CollaborationReply {
        pane: console_route(),
        request_id: id.to_owned(),
        status,
        body: body.to_owned(),
        report: None,
        device,
    })
    .await
    {
        Ok(_) => recorded(receipt),
        Err(error) if device && device_unknown_message(&error, id) => unknown(),
        Err(error) if error.contains("already") => decision_submit::elsewhere_said(error),
        Err(error) => failure(StatusCode::BAD_GATEWAY, format!("{alias}: {error}")),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeepRequest {
    request_id: String,
    episode: String,
    /// The Fleet host the question is on; absent (or this host's alias)
    /// for one here.
    #[serde(default)]
    host: Option<String>,
}

/// `POST /api/decisions/keep`: keep one unanswerable question on this host
/// in the person's turn through its current episode (`decision_keep`).
pub(super) async fn keep_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(keep): Json<KeepRequest>,
) -> Response {
    let (by, account) = operator_identity(&state, &headers, device.as_deref());
    let hosts = fleet_hosts(&state).await;
    let remote = remote_alias(keep.host.as_deref(), &hosts);
    let result: Result<crate::collaboration::subject_check::KeepOutcome, (StatusCode, String)> =
        match remote {
            Some(alias) => {
                let surface = if device.is_some() { "ios" } else { "web" };
                keep_remote(&state, &hosts, alias, &keep, &by, surface, device.is_some()).await
            }
            None => state
                .collaboration
                .keep_unanswerable_as(&keep.request_id, &keep.episode, device.is_some())
                .await
                .map_err(|e| subject_error(&e)),
        };
    let (code, outcome) = match &result {
        Ok(_) => (StatusCode::OK, "kept".to_owned()),
        Err((code, message)) => (*code, message.clone()),
    };
    audit(
        state.decision_audit.as_ref(),
        json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": by, "account": account, "action": "keep", "id": keep.request_id,
            "host": remote, "episode": keep.episode, "outcome": outcome, "status": code.as_u16(),
        }),
    )
    .await;
    match result {
        Ok(kept) => Json(kept).into_response(),
        Err(_) => error(code, outcome),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeenRequest {
    request_id: String,
    /// The Fleet host the FYI is on; absent (or this host's alias) for one
    /// here.
    #[serde(default)]
    host: Option<String>,
}

/// `POST /api/decisions/seen`: record that the person saw one FYI
/// (`collaboration/fyi.rs`), on this host or the Fleet host that holds it.
/// It leaves the queue on every client; a decision is refused (409).
pub(super) async fn seen_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(seen): Json<SeenRequest>,
) -> Response {
    let (by, account) = operator_identity(&state, &headers, device.as_deref());
    let surface = if device.is_some() { "ios" } else { "web" };
    let hosts = fleet_hosts(&state).await;
    let remote = remote_alias(seen.host.as_deref(), &hosts);
    let mut attestation_id = None;
    let result: Result<crate::collaboration::fyi::SeenOutcome, (StatusCode, String)> = match remote
    {
        Some(alias) if device.is_some() && !device_host(&hosts, alias) => {
            Err(device_unknown(alias, &seen.request_id))
        }
        Some(alias) => match &state.fleet {
            Some(_) => {
                let decider = crate::fleet_decisions::Decider {
                    actor: &by,
                    surface,
                    device: device.is_some(),
                };
                let signer = super::person_sign::Signer::of(&state, &headers, device.as_deref());
                seen_on_host(
                    &state,
                    &hosts,
                    alias,
                    &seen.request_id,
                    &decider,
                    signer.as_ref(),
                    &mut attestation_id,
                )
                .await
                .map_err(|refused| {
                    device_refusal(refused, device.is_some(), alias, &seen.request_id)
                })
            }
            None => Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "fleet is not enabled in tendd".into(),
            )),
        },
        None => state
            .collaboration
            .mark_seen_as(
                &seen.request_id,
                surface,
                Some(by.clone()),
                device.is_some(),
            )
            .await
            .map_err(|e| subject_error(&e)),
    };
    let (code, outcome) = match &result {
        Ok(_) => (StatusCode::OK, "seen".to_owned()),
        Err((code, message)) => (*code, message.clone()),
    };
    let mut entry = json!({
        "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
        "by": by, "account": account, "action": "seen", "id": seen.request_id,
        "host": remote, "outcome": outcome, "status": code.as_u16(),
    });
    if let Some(id) = attestation_id {
        entry["attestation_id"] = json!(id);
    }
    audit(state.decision_audit.as_ref(), entry).await;
    match result {
        Ok(seen) => Json(seen).into_response(),
        Err(_) => error(code, outcome),
    }
}

/// Seen for a card `alias` holds: signed where that host takes this
/// dashboard's word for who is asking, else the plain request. A signature's
/// id is left in `attestation`, however the request ended.
async fn seen_on_host(
    state: &AppState,
    hosts: &[crate::fleet::FleetHostSnapshot],
    alias: &str,
    id: &str,
    decider: &crate::fleet_decisions::Decider<'_>,
    signer: Option<&super::person_sign::Signer>,
    attestation: &mut Option<String>,
) -> Result<crate::collaboration::fyi::SeenOutcome, crate::fleet_decisions::Refusal> {
    use super::person_sign::{send, with_trust_hint, Attempt};
    use crate::fleet_decisions::{seen_host, seen_remote, seen_result, Refusal};
    let Some(fleet) = &state.fleet else {
        return Err(Refusal::NotFound("fleet is not enabled in tendd".into()));
    };
    seen_host(hosts, alias)?;
    let action = crate::owner_attestation::person::PersonAction::Seen {
        request_id: id.to_owned(),
        surface: decider.surface.to_owned(),
    };
    let node = hosts
        .iter()
        .find(|host| host.alias == alias && !host.local)
        .and_then(|host| host.node_id.as_ref());
    let untrusted = match send(state, alias, node, &action, signer).await {
        Attempt::Signed {
            attestation_id,
            sent,
        } => {
            *attestation = attestation_id;
            return sent
                .map_err(|error| Refusal::BadGateway(format!("{alias}: {error}")))
                .and_then(|result| seen_result(*result, alias, id));
        }
        Attempt::Plain { untrusted } => untrusted,
    };
    seen_remote(fleet, hosts, alias, id, decider)
        .await
        .map_err(|refused| match refused {
            Refusal::BadGateway(error) => {
                Refusal::BadGateway(with_trust_hint(error, alias, untrusted))
            }
            other => other,
        })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CloseUnanswerableRequest {
    items: Vec<crate::collaboration::subject_check::CloseItem>,
    /// The surface: `web` or `ios` (`mac` from Tend for Mac); defaults to
    /// `ios` for a paired device and `web` otherwise.
    #[serde(default)]
    by_label: Option<String>,
    /// The Fleet host the questions are on; absent (or this host's alias)
    /// for this one. One host per Close all.
    #[serde(default)]
    host: Option<String>,
}

/// `POST /api/decisions/close-unanswerable`: close exactly the listed
/// `(request id, episode)` pairs on this host as the person
/// (`decision_close_unanswerable`). Refused (403) while `[review]
/// close_unanswerable` is off.
pub(super) async fn close_unanswerable_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(close): Json<CloseUnanswerableRequest>,
) -> Response {
    let (by, account) = operator_identity(&state, &headers, device.as_deref());
    // A paired device's Close all is always `ios` and carries the device
    // flag: its host, and a Fleet host it closes on, leave external cards
    // out exactly as unknown ids. The label alone never makes a device: the
    // owner's own Close all may say `ios` and keeps real outcomes.
    let surface = if device.is_some() {
        crate::collaboration_audit::DEVICE_SURFACE.to_owned()
    } else {
        close.by_label.clone().unwrap_or_else(|| "web".to_owned())
    };
    let hosts = fleet_hosts(&state).await;
    let remote = remote_alias(close.host.as_deref(), &hosts);
    let result = match remote {
        Some(alias) => {
            close_remote(
                &state,
                &hosts,
                alias,
                &close,
                &by,
                &surface,
                device.is_some(),
            )
            .await
        }
        None => state
            .collaboration
            .close_unanswerable_as(
                &close.items,
                &state.store,
                &surface,
                Some(by.clone()),
                device.is_some(),
            )
            .await
            .map_err(|e| subject_error(&e)),
    };
    let (code, outcome) = match &result {
        Ok(outcome) => (
            StatusCode::OK,
            format!(
                "closed {}, skipped {}",
                outcome.closed.len(),
                outcome.skipped.len()
            ),
        ),
        Err((code, message)) => (*code, message.clone()),
    };
    audit(
        state.decision_audit.as_ref(),
        json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": by, "account": account, "action": "close_unanswerable", "surface": surface,
            "host": remote,
            "items": close.items, "closed": result.as_ref().ok().map(|o| o.closed.clone()),
            "outcome": outcome, "status": code.as_u16(),
        }),
    )
    .await;
    match result {
        Ok(closed) => Json(closed).into_response(),
        Err(_) => error(code, outcome),
    }
}

fn subject_error(error: &E) -> (StatusCode, String) {
    let code = match error {
        E::NotFound(_) => StatusCode::NOT_FOUND,
        E::SubjectCheck(message)
            if message == crate::collaboration::subject_check::CLOSE_UNANSWERABLE_OFF =>
        {
            StatusCode::FORBIDDEN
        }
        E::AlreadyTerminal(_) | E::SubjectCheck(_) | E::NotFyi(_) => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    (code, error.to_string())
}

/// A shared Fleet refusal as this API's status and message.
fn refusal(refusal: crate::fleet_decisions::Refusal) -> (StatusCode, String) {
    use crate::fleet_decisions::Refusal;
    let code = match &refusal {
        Refusal::NotFound(_) => StatusCode::NOT_FOUND,
        Refusal::Forbidden(_) => StatusCode::FORBIDDEN,
        Refusal::Conflict(_) => StatusCode::CONFLICT,
        Refusal::BadRequest(_) => StatusCode::BAD_REQUEST,
        Refusal::BadGateway(_) => StatusCode::BAD_GATEWAY,
    };
    (code, refusal.message().to_owned())
}

/// The Fleet runtime, or this API's refusal when Fleet is off here.
fn fleet_of(state: &AppState) -> Result<&crate::fleet::FleetRuntime, (StatusCode, String)> {
    state
        .fleet
        .as_ref()
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Fleet is not enabled here".into()))
}

async fn keep_remote(
    state: &AppState,
    hosts: &[crate::fleet::FleetHostSnapshot],
    alias: &str,
    keep: &KeepRequest,
    by: &str,
    surface: &str,
    device: bool,
) -> Result<crate::collaboration::subject_check::KeepOutcome, (StatusCode, String)> {
    if device && !device_host(hosts, alias) {
        return Err(device_unknown(alias, &keep.request_id));
    }
    crate::fleet_decisions::keep_remote(
        fleet_of(state)?,
        hosts,
        alias,
        &keep.request_id,
        &keep.episode,
        &crate::fleet_decisions::Decider {
            actor: by,
            surface,
            device,
        },
    )
    .await
    .map_err(|refused| device_refusal(refused, device, alias, &keep.request_id))
}

/// Whether `alias` is a Fleet host a paired device's decisions may not go
/// to ([`device_decisions`]). An unknown host is left to the usual refusal.
fn device_host(hosts: &[crate::fleet::FleetHostSnapshot], alias: &str) -> bool {
    hosts
        .iter()
        .find(|host| host.alias == alias && !host.local)
        .is_none_or(device_decisions)
}

/// What a paired device is told about an id a Fleet host does not have (or
/// will not show it): the same whatever the reason.
fn device_unknown(alias: &str, id: &str) -> (StatusCode, String) {
    (
        StatusCode::NOT_FOUND,
        format!("{alias} has no request {id}"),
    )
}

/// A Fleet refusal as this API says it, with the host's own "no such
/// request" read as [`device_unknown`] for a paired device.
fn device_refusal(
    refused: crate::fleet_decisions::Refusal,
    device: bool,
    alias: &str,
    id: &str,
) -> (StatusCode, String) {
    if device && device_unknown_message(refused.message(), id) {
        return device_unknown(alias, id);
    }
    refusal(refused)
}

/// Whether a Fleet error tells a device no more than "unknown id": the
/// host's own "request not found", or the Fleet manager refusing a device
/// decision to a relay that does not take one
/// ([`crate::fleet::DEVICE_DECISION_REFUSED`]).
fn device_unknown_message(message: &str, id: &str) -> bool {
    message.contains(&format!("request not found: {id}"))
        || message.contains(crate::fleet::DEVICE_DECISION_REFUSED)
}

async fn close_remote(
    state: &AppState,
    hosts: &[crate::fleet::FleetHostSnapshot],
    alias: &str,
    close: &CloseUnanswerableRequest,
    by: &str,
    surface: &str,
    device: bool,
) -> Result<crate::collaboration::subject_check::CloseOutcome, (StatusCode, String)> {
    use crate::collaboration::subject_check::{CloseOutcome, SkippedClose};
    // A host a device's Close all may not go to reads every listed id as
    // one it does not have, as a host that does would skip it.
    let unknown = || CloseOutcome {
        closed: Vec::new(),
        skipped: close
            .items
            .iter()
            .map(|item| SkippedClose {
                request_id: item.request_id.clone(),
                reason: "no such request".into(),
            })
            .collect(),
    };
    if device && !device_host(hosts, alias) {
        return Ok(unknown());
    }
    match crate::fleet_decisions::close_remote(
        fleet_of(state)?,
        hosts,
        alias,
        &close.items,
        &crate::fleet_decisions::Decider {
            actor: by,
            surface,
            device,
        },
    )
    .await
    {
        // Refused at dispatch: the relay no longer takes a device's.
        Err(refused)
            if device
                && refused
                    .message()
                    .contains(crate::fleet::DEVICE_DECISION_REFUSED) =>
        {
            Ok(unknown())
        }
        other => other.map_err(refusal),
    }
}

#[cfg(test)]
mod reply_body_tests {
    use super::{reply_body, DECLINED_WITHOUT_REASON};

    #[test]
    fn a_decline_without_a_reason_tells_the_asker_why_nothing_came() {
        assert_eq!(reply_body(String::new(), true), DECLINED_WITHOUT_REASON);
        assert_eq!(reply_body("  \n".into(), true), DECLINED_WITHOUT_REASON);
        assert_eq!(reply_body("not now".into(), true), "not now");
        // An answer is never replaced, even an empty one (refused elsewhere).
        assert_eq!(reply_body(String::new(), false), "");
    }
}

#[cfg(test)]
mod device_page_tests {
    use serde_json::{json, Value};
    use std::sync::Mutex;

    fn external() -> String {
        format!("{}x", crate::collaboration::EXTERNAL_SESSION_PREFIX)
    }

    fn item(id: &str, hidden: bool) -> Value {
        let from = if hidden {
            external()
        } else {
            "sess-pane".to_owned()
        };
        json!({"kind": "human_request", "request_id": id, "from_session_id": from})
    }

    fn section(alias: &str, items: Vec<Value>, truncated: bool) -> Value {
        json!({"alias": alias, "queue": {"items": items, "truncated": truncated}})
    }

    fn ids(section: &Value) -> Vec<String> {
        section["queue"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["request_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Home's board sections ([`super::board_sections`]): external cards take
    /// no slot of the page, the section is read again larger while they
    /// pushed others off, and then cut to `limit` other cards.
    #[tokio::test]
    async fn a_board_section_holds_limit_ordinary_cards_beside_external_ones() {
        // Queue order: two external cards, then three ordinary ones.
        let all = [
            item("h1", true),
            item("h2", true),
            item("v1", false),
            item("v2", false),
            item("v3", false),
        ];
        let asked = Mutex::new(Vec::new());
        let page = super::refilled(2, |n| {
            asked.lock().unwrap().push(n);
            let items: Vec<Value> = all.iter().take(n).cloned().collect();
            let truncated = n < all.len();
            async move { section("h", items, truncated) }
        })
        .await;
        assert_eq!(*asked.lock().unwrap(), vec![2, 4]);
        assert_eq!(ids(&page), vec!["h1", "h2", "v1", "v2"]);
        assert_eq!(page["queue"]["truncated"], true);
        // Read larger than needed: cut back to the page, marked cut.
        let page = super::refilled(1, |n| {
            let items: Vec<Value> = all.iter().take(n.max(4)).cloned().collect();
            async move { section("h", items, true) }
        })
        .await;
        assert_eq!(ids(&page), vec!["h1", "h2", "v1"]);
        assert_eq!(page["queue"]["truncated"], true);
        // Nothing cut and nothing more: as read.
        let whole = super::refilled(5, |n| {
            let items: Vec<Value> = all.iter().take(n).cloned().collect();
            async move { section("h", items, false) }
        })
        .await;
        assert_eq!(ids(&whole).len(), 5);
        assert_eq!(whole["queue"]["truncated"], false);
    }

    /// Only the host that needs it is read again; the other host's first
    /// read stays exactly as it was (a reread there could have failed).
    #[tokio::test]
    async fn only_the_short_host_is_read_again() {
        let calls = Mutex::new(Vec::new());
        let first = vec![
            // limit 1, read 2: a hidden card and one visible, more beyond.
            section("short", vec![item("h1", true), item("v1", false)], true),
            section("fine", vec![item("f1", false), item("f2", false)], true),
        ];
        let kept = first[1].clone();
        let page = super::device_page(1, "queue", first, |section, n| {
            calls.lock().unwrap().push((section["alias"].clone(), n));
            async move { (section["alias"] == "short").then(section_again) }
        })
        .await;
        assert_eq!(*calls.lock().unwrap(), vec![(json!("short"), 3)]);
        assert_eq!(ids(&page[0]), vec!["h1", "v1", "h2"]);
        // One visible item read, one shown: nothing more visible exists.
        assert_eq!(page[0]["queue"]["truncated"], false);
        // The other host: its first read, cut to the page; more visible
        // items were read than shown, so it is truncated.
        assert_eq!(ids(&page[1]), vec!["f1"]);
        assert_eq!(page[1]["queue"]["truncated"], true);
        assert_eq!(page[1]["alias"], kept["alias"]);
    }

    fn section_again() -> Value {
        section(
            "short",
            vec![item("h1", true), item("v1", false), item("h2", true)],
            false,
        )
    }

    /// Hosts are read again at the same time, and one whose rereads outlast the
    /// budget keeps its first read while the other's reread is used.
    #[tokio::test(start_paused = true)]
    async fn hosts_are_read_again_concurrently_within_a_budget() {
        let in_flight = std::sync::atomic::AtomicUsize::new(0);
        let peak = std::sync::atomic::AtomicUsize::new(0);
        let short = |alias: &str| section(alias, vec![item("h1", true), item("v1", false)], true);
        let first = vec![short("slow"), short("quick")];
        let page = super::device_page(1, "queue", first, |section, _| {
            let (in_flight, peak) = (&in_flight, &peak);
            async move {
                use std::sync::atomic::Ordering::SeqCst;
                let now = in_flight.fetch_add(1, SeqCst) + 1;
                peak.fetch_max(now, SeqCst);
                let wait = if section["alias"] == "slow" { 60 } else { 1 };
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                in_flight.fetch_sub(1, SeqCst);
                let alias = section["alias"].as_str().unwrap().to_owned();
                Some(section_with(
                    &alias,
                    vec![item("h1", true), item("v1", false), item("v2", false)],
                ))
            }
        })
        .await;
        assert_eq!(
            peak.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "both at once"
        );
        // The slow host: its first read (one visible, nothing more shown).
        assert_eq!(ids(&page[0]), vec!["h1", "v1"]);
        assert_eq!(page[0]["queue"]["truncated"], false);
        // The quick host: its reread, cut to the page.
        assert_eq!(ids(&page[1]), vec!["h1", "v1"]);
        assert_eq!(page[1]["queue"]["truncated"], true);
    }

    fn section_with(alias: &str, items: Vec<Value>) -> Value {
        section(alias, items, false)
    }

    /// A hidden row after a full visible page never shows as `truncated`, and a
    /// reread that comes back smaller (a failed read) keeps the first one.
    #[tokio::test]
    async fn truncated_counts_visible_items_only() {
        let first = vec![section(
            "a",
            vec![item("v1", false), item("h1", true)],
            true,
        )];
        let page = super::device_page(1, "queue", first, |_, _| async {
            Some(section("a", Vec::new(), false))
        })
        .await;
        assert_eq!(ids(&page[0]), vec!["v1", "h1"]);
        assert_eq!(page[0]["queue"]["truncated"], false);
    }
}

#[cfg(test)]
mod generation_tests {
    use serde_json::json;
    use std::collections::HashMap;

    /// A wait the host's device rewrite made generic carries its agent's
    /// start as `since`: the operator's read of it, waiting since then in
    /// the same state with exactly the approvals a device is shown, is the
    /// same generation; a held read whose `since` is neither the operator's
    /// nor that start, another state, or other approvals (one more, one
    /// fewer, another, the same twice) is not. The words never decide: an
    /// ordinary approval reading the generic words joins on its own moment.
    #[test]
    fn a_generic_wait_joins_by_the_fields_both_reads_keep() {
        let started = time::macros::datetime!(2026-12-14 00:00:00 UTC);
        let starts = HashMap::from([("lead".to_owned(), started)]);
        let approval = |n: u8, detail: &str| {
            json!({"id": format!("00000000-0000-4000-8000-0000000000{n:02}"),
                "session_id": "lead", "tool": "Bash", "detail": detail})
        };
        let (a, b, c) = (approval(1, "ls"), approval(2, "pwd"), approval(3, "date"));
        // A device is never shown this one: its input names an external row.
        let hidden = approval(9, "Can I proceed with xreq_0123456789abcdef?");
        let held = |since: &str, state: &str, approvals: Vec<serde_json::Value>| {
            json!({"kind": "agent_waiting", "session_id": "lead", "state": state, "since": since,
                "message": crate::decision_queue::GENERIC_WAITING_MESSAGE,
                "provider_approvals": approvals})
        };
        let own = json!({"kind": "agent_waiting", "session_id": "lead", "state": "waiting_input",
            "since": "2026-12-14T00:01:00Z", "message": "tend msg wait xreq_0123456789abcdef_9_x",
            "provider_approvals": [a.clone(), hidden.clone()]});
        let same = |held: &serde_json::Value| super::same_generation(&own, held, &starts);
        let at_start = "2026-12-14T00:00:00Z";
        assert!(same(&held(at_start, "waiting_input", vec![a.clone()])));
        assert!(!same(&held(at_start, "waiting_input", vec![])));
        assert!(!same(&held(
            at_start,
            "waiting_input",
            vec![a.clone(), a.clone()]
        )));
        assert!(!same(&held(at_start, "waiting_input", vec![c.clone()])));
        assert!(!same(&held(
            at_start,
            "waiting_input",
            vec![a.clone(), c.clone()]
        )));
        assert!(!same(&held(
            "2026-12-14T00:00:30Z",
            "waiting_input",
            vec![a.clone()]
        )));
        assert!(!same(&held(at_start, "idle", vec![a.clone()])));
        assert!(!super::same_generation(
            &own,
            &held(at_start, "waiting_input", vec![a.clone()]),
            &HashMap::new()
        ));
        // An approval that came between the two reads: the operator's read
        // has it, the held one does not. Not the same generation.
        let mut newer = own.clone();
        newer["provider_approvals"] = json!([a.clone(), b.clone(), hidden.clone()]);
        assert!(!super::same_generation(
            &newer,
            &held(at_start, "waiting_input", vec![a.clone()]),
            &starts
        ));
        // As many approvals as a device is shown, one of them twice and the
        // other missing: not the same.
        assert!(!super::same_generation(
            &newer,
            &held(at_start, "waiting_input", vec![a.clone(), a.clone()]),
            &starts
        ));
        assert!(super::same_generation(
            &newer,
            &held(at_start, "waiting_input", vec![b.clone(), a.clone()]),
            &starts
        ));
        // An operator's wait since before that start is another agent's.
        let mut earlier = own.clone();
        earlier["since"] = json!("2026-12-13T23:59:00Z");
        assert!(!super::same_generation(
            &earlier,
            &held(at_start, "waiting_input", vec![a.clone()]),
            &starts
        ));
        // A wait the held read words as it is still joins on its own since,
        // and only with the same approvals: one that came or went between
        // the reads keeps them apart.
        let mut plain = held("2026-12-14T00:01:00Z", "waiting_input", vec![a.clone()]);
        plain["message"] = json!("Should I merge?");
        assert!(same(&plain));
        let mut fewer = plain.clone();
        fewer["provider_approvals"] = json!([]);
        assert!(!same(&fewer));
        assert!(!super::same_generation(&newer, &plain, &starts));
        // An ordinary provider approval reads the generic words and keeps
        // its own moment: it joins on that moment, the words never decide.
        let approval_wait = held("2026-12-14T00:01:00Z", "waiting_input", vec![a.clone()]);
        assert!(same(&approval_wait));
        let mut moved = plain.clone();
        moved["since"] = json!("2026-12-14T00:00:45Z");
        assert!(!same(&moved));
    }
}

#[cfg(test)]
mod per_view_page_tests {
    use crate::collaboration::{HumanAction, NewRequest, Participant};
    use serde_json::Value;

    /// This host's 300 questions of 16 KiB, each body one external row's id
    /// (a device reads `[external]`): the operator's Home reads its page cut
    /// within the budget, as main does; a device's board is drafted from its
    /// own page, all 300 cards and not cut. The operator's sections never
    /// carry the device's page.
    #[tokio::test]
    async fn each_board_reads_its_own_page() {
        let state = crate::dashboard::AppState::new(
            crate::Store::shared(),
            std::sync::Arc::new(crate::dashboard::DashboardConfig::loopback_default()),
            std::sync::Arc::new(crate::tmux::scanner::PaneCache::new(
                std::time::Duration::from_secs(1),
            )),
            crate::session::PtySessionBackend::shared(),
        );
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
        let sections = super::board_sections(&state, 300, false).await;
        let own = super::owner_sections(&sections);
        assert!(own[0].get(super::DEVICE_PAGE).is_none());
        let owner_items = own[0]["queue"]["items"].as_array().unwrap();
        assert!(owner_items.len() < 300, "{}", owner_items.len());
        // Sized as main sizes the operator's page: without card keys.
        let bytes: usize = owner_items
            .iter()
            .map(|item| {
                let mut item = item.clone();
                item.as_object_mut().unwrap().remove("card_keys");
                item.to_string().len()
            })
            .sum();
        assert!(bytes <= crate::decision_queue::MAX_QUEUE_BYTES, "{bytes}");
        assert_eq!(own[0]["queue"]["truncated"], true);
        let (drafted, visible) = super::device_page_sections(&sections);
        assert_eq!(drafted[0]["queue"]["items"].as_array().unwrap().len(), 300);
        assert_eq!(visible[0]["queue"]["items"].as_array().unwrap().len(), 300);
        assert_eq!(visible[0]["queue"]["truncated"], false);
        assert!(!visible[0].to_string().contains("zzzz"));

        let host = |board: &Value| board["decision_hosts"][0]["truncated"].clone();
        let owner = crate::dashboard::home::board(&state, 300).await;
        assert_eq!(host(&owner), true, "{}", owner["decision_hosts"]);
        let (device, _) = crate::dashboard::home::device_raw_board(&state, 300, false).await;
        assert_eq!(host(&device), false, "{}", device["decision_hosts"]);
    }
}

#[cfg(test)]
mod mask_email_tests {
    use super::{mask_emails, mask_emails_in};

    #[test]
    fn masks_emails_in_logged_audit_entries() {
        assert_eq!(
            mask_emails_in("web:jane.doe@example.com"),
            "web:j***@example.com"
        );
        assert_eq!(
            mask_emails_in("a@b.co and x+y@mail.example.org."),
            "a***@b.co and x***@mail.example.org."
        );
        assert_eq!(mask_emails_in("no address @ here"), "no address @ here");
        assert_eq!(mask_emails_in("user@localhost"), "u***@localhost");
        assert_eq!(mask_emails_in("claude@%22"), "claude@%22");
        assert_eq!(
            mask_emails_in("phone \"alice smith\"@example.com"),
            "phone \"***@example.com"
        );
        assert_eq!(
            mask_emails_in("by 홍길동@example.com"),
            "by 홍***@example.com"
        );
        assert_eq!(mask_emails_in("alice!@example.com"), "a***@example.com");
        assert_eq!(mask_emails_in("o'brien@example.com"), "o***@example.com");
        assert_eq!(mask_emails_in("<x.y@메일.한국>"), "<x***@메일.한국>");
        let mut entry = serde_json::json!({
            "operator": "web:owner@example.com",
            "account": {"approved_by": {"email": "owner@example.com", "subject": "abc"}},
            "items": ["x@y.io", 3],
        });
        mask_emails(&mut entry);
        assert_eq!(entry["operator"], "web:o***@example.com");
        assert_eq!(entry["account"]["approved_by"]["email"], "o***@example.com");
        assert_eq!(entry["account"]["approved_by"]["subject"], "abc");
        assert_eq!(entry["items"][0], "x***@y.io");
        let mut odd = serde_json::json!({"email": "\"weird local\"@host"});
        mask_emails(&mut odd);
        assert_eq!(odd["email"], "\"***@host");
        // No email claim: the provider's subject is the address.
        for subject in ["alice@localhost", "\"alice smith\"@example.com"] {
            let mut entry = serde_json::json!({
                "operator": format!("web:{subject}"),
                "account": {"issuer": "https://id.example", "subject": subject, "email": null},
            });
            mask_emails(&mut entry);
            assert_eq!(
                entry["account"]["subject"],
                super::mask_whole_email(subject)
            );
            assert!(!entry.to_string().contains("lice"), "{subject}: {entry}");
        }
        let mut opaque = serde_json::json!({"account": {"subject": "1234567890"}});
        mask_emails(&mut opaque);
        assert_eq!(opaque["account"]["subject"], "1234567890");
        // A device pairing audit: the person-chosen device name is free text.
        for name in ["alice@localhost", "\"alice smith\"@example.com"] {
            let mut entry = serde_json::json!({
                "action": "device_paired",
                "name": name,
                "by": format!("app:{name}#abcd"),
            });
            mask_emails(&mut entry);
            assert!(!entry.to_string().contains("lice"), "{name}: {entry}");
        }
        // The provider-permission audit carries only the label (`by`).
        for email in ["alice@localhost", "\"alice smith\"@example.com"] {
            let mut entry = serde_json::json!({
                "at": "2026-12-21T00:00:00Z",
                "by": format!("web:{email}"),
                "pane": "%1",
                "outcome": "allowed",
            });
            mask_emails(&mut entry);
            assert_eq!(
                entry["by"],
                format!("web:{}", super::mask_whole_email(email))
            );
            assert!(!entry.to_string().contains("lice"), "{email}: {entry}");
        }
        // The whole entry as `operator_identity` and the audit build it: the
        // account email is repeated in the operator label.
        for email in [
            "alice@localhost",
            "\"alice smith\"@example.com",
            "bob@example.com",
        ] {
            let mut entry = serde_json::json!({
                "operator": format!("web:{email}"),
                "account": {"issuer": "https://id.example", "subject": "s1", "email": email},
                "request_id": "req_1",
            });
            mask_emails(&mut entry);
            let logged = entry.to_string();
            let local = email.rsplit_once('@').unwrap().0;
            assert!(!logged.contains(&local[1..]), "{email} leaked: {logged}");
            assert_eq!(
                entry["operator"],
                format!("web:{}", super::mask_whole_email(email))
            );
        }
        assert!(!entry.to_string().contains("owner@"));
    }
}
