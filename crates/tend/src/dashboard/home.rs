//! Home's board on the web (`GET /api/home`), its "Looks Good" mark
//! (`POST /api/home/reviewed`) and the record of what the person typed to an
//! agent from Home (`POST /api/home/instruction`): the board tendd computes once for every
//! client ([`crate::home_board`]), from the Fleet snapshot, this daemon's
//! pipeline runs, automation rules and review records, and the decision
//! queue `/api/decisions` serves.
//!
//! # Authorization
//!
//! All three are operator-only, like pane output and the decision queue: the
//! board carries what agents are working on and what they asked. The read
//! is a GET behind the operator gate (a viewer gets 403, an anonymous
//! visitor 401); the mark and the record are control writes, so a cookie session also
//! sends the CSRF proof. A paired device (which may only decide) reaches
//! neither.

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::server::AppState;
use crate::home_board::{self, BoardHost};

/// Tend for Mac reads other hosts' queues with the same limit
/// (`FleetDecisions.dashboardQueueLimit`), so it never links to an item
/// this page leaves out.
pub(in crate::dashboard) const DEFAULT_LIMIT: usize = 100;
const MAX_SUMMARY_BYTES: usize = 1024;

#[derive(Debug, Deserialize)]
pub(super) struct HomeQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// Every host's agents and panes: the Fleet snapshot when Fleet runs (it
/// always lists this host), else this host from its own registry.
#[cfg(test)]
async fn board_hosts(state: &AppState) -> Vec<BoardHost> {
    board_hosts_both(state).await.0
}

/// [`board_hosts`] twice from one snapshot: as they are, and as a paired
/// device's board reads them, another Fleet host's agents as that host
/// classifies them or without free text
/// ([`crate::fleet::public_remote_agents`]).
async fn board_hosts_both(state: &AppState) -> (Vec<BoardHost>, Vec<BoardHost>) {
    let read = |value: &Value| -> Vec<BoardHost> {
        value
            .get("hosts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(home_board::host_from_snapshot)
            .collect()
    };
    if let Some(fleet) = &state.fleet {
        let snapshot = fleet.store.snapshot_selected(None).await;
        if let Ok(value) = serde_json::to_value(&snapshot) {
            let hosts = read(&value);
            if !hosts.is_empty() {
                let mut public = value;
                crate::fleet::public_remote_agents(&mut public);
                return (hosts, read(&public));
            }
        }
    }
    let agents = state.store.snapshot().await;
    let scan = state.refresh_pane_scan().await;
    let hosts = vec![BoardHost {
        alias: "this host".into(),
        node_id: None,
        local: true,
        state: "online".into(),
        error: None,
        mode: None,
        tend_version: None,
        projects: home_board::ProjectObservation::default(),
        agents: agents
            .iter()
            .filter_map(|a| serde_json::to_value(a).ok())
            .collect(),
        panes: scan
            .panes
            .iter()
            .filter_map(|p| serde_json::to_value(p).ok())
            .collect(),
    }];
    (hosts.clone(), hosts)
}

/// The board, built now: everything gathered, then the finished units'
/// reviewed marks looked up by their exact keys.
///
/// It carries its own snooze sample (`snooze_sample`, taken out by the
/// projection; [`home_board::owner_sample`]): this board's ordinary cards,
/// redacted as a device's board reads them so the hashes match the
/// device's. It never comes from the board kept for devices or from
/// another read, so a snooze checked against this board saves as its
/// baseline exactly what the operator saw.
pub(in crate::dashboard) async fn board(state: &AppState, limit: usize) -> Value {
    let (hosts, sections) = tokio::join!(
        board_hosts_both(state),
        super::decisions::board_sections(state, limit, false),
    );
    let (canonical, shown) = hosts;
    let decisions = super::decisions::owner_sections(&sections);
    let input = state
        .home_sources
        .gather(canonical.clone(), decisions)
        .await;
    let draft = home_board::draft(&input);
    let reviewed = home_board::accepted(&state.reviews, draft.finished_keys()).await;
    let parts = draft.external_parts();
    let key = unit_key(state).await;
    // A unit with an external part is keyed from each copy as rendered, so
    // the device's copy is rendered too (only then).
    let mut board = draft.owner_copy(reviewed.as_ref());
    let device = if home_board::needs_device_copy(&board, &parts) {
        let visible = super::decisions::device_sections(&sections);
        let device_input = device_input(state, &canonical, shown, visible).await;
        Some(draft.device_copy(reviewed.as_ref(), &device_input))
    } else {
        None
    };
    let keys = home_board::unit_keys(&board, device.as_ref(), &parts, &key);
    home_board::attach_unit_keys(&mut board, &keys, false);
    board["snooze_sample"] = home_board::owner_sample(&board);
    board
}

/// The key a unit's revisions are digested under: this install's, else
/// this process's ([`crate::decision_queue::process_key`]), so a unit's two
/// revisions and its external part never depend on the key being there.
async fn unit_key(state: &AppState) -> [u8; 32] {
    state
        .reviews
        .card_key()
        .await
        .unwrap_or_else(crate::decision_queue::process_key)
}

/// A queue read cut to Home's page size.
#[cfg(test)]
fn home_page(sections: &[Value]) -> Vec<Value> {
    sections
        .iter()
        .cloned()
        .map(|mut section| {
            if let Some(items) = section
                .pointer_mut("/queue/items")
                .and_then(Value::as_array_mut)
            {
                if items.len() > DEFAULT_LIMIT {
                    items.truncate(DEFAULT_LIMIT);
                    section["queue"]["truncated"] = json!(true);
                }
            }
            section
        })
        .collect()
}

/// The operator's board from a given queue read, at Home's page size.
#[cfg(test)]
pub(in crate::dashboard) async fn board_from_queue(state: &AppState, sections: &[Value]) -> Value {
    let hosts = board_hosts(state).await;
    let input = state.home_sources.gather(hosts, home_page(sections)).await;
    home_board::build(&input)
}

/// The board for a read: the one built in the last
/// [`home_board::BOARD_REUSE`] when there is one, so readers polling
/// together build it once. Only the default page is kept: a read of any
/// other size is built apart and never holds up the default page's readers.
pub(crate) async fn shared_board(state: &AppState, limit: usize) -> Value {
    if limit != DEFAULT_LIMIT {
        return board(state, limit).await;
    }
    let mut last = state.home_sources.last_board.lock().await;
    if let Some((at, board)) = last.as_ref() {
        if at.elapsed() < home_board::BOARD_REUSE {
            return board.clone();
        }
    }
    let board = board(state, limit).await;
    *last = Some((std::time::Instant::now(), board.clone()));
    board
}

/// The largest board an operator can have read, for a write whose target
/// `shown` (the default page) does not hold as the operator saw it. `None`
/// when no host's queue was cut there: a larger read would hold no more.
/// Never for a paired device, whose writes resolve on its own page.
pub(super) async fn expanded_board(state: &AppState, shown: &Value) -> Option<Value> {
    let cut = shown["decision_hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|host| host["truncated"] == true || host["external_truncated"] == true);
    if !cut {
        return None;
    }
    Some(Box::pin(board(state, crate::decision_queue::MAX_QUEUE_LIMIT)).await)
}

/// `GET /api/home`: the board.
/// Home's control writes: Looks Good and the record of an instruction.
pub(super) fn write_routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/api/home/assign-self",
            axum::routing::post(super::turn_people::assign_self),
        )
        .route("/api/home/reviewed", axum::routing::post(reviewed_handler))
        .route(
            "/api/home/instruction",
            axum::routing::post(instruction_handler),
        )
}

pub(super) async fn board_handler(
    State(state): State<AppState>,
    Query(query): Query<HomeQuery>,
    headers: HeaderMap,
) -> Response {
    let Some((actor, _)) = later_scope(&state, &headers, None) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let person = super::turn_people::viewer(&state, &headers, None);
    let mut board = scoped_board(
        &state,
        query.limit.unwrap_or(DEFAULT_LIMIT),
        &actor,
        false,
        person.as_deref(),
    )
    .await;
    // External participants: the owner's own Home only (operator routes).
    let external = super::external_work::home_group(&state).await;
    if let Some(object) = board.as_object_mut() {
        if external.get("count").and_then(Value::as_u64).unwrap_or(0) > 0 {
            object.insert("external".into(), external);
        }
    }
    Json(board).into_response()
}

/// A paired device shares the account that approved it. A local operator
/// and the dashboard's single operator token share the local owner profile.
pub(super) fn later_scope(
    state: &AppState,
    headers: &HeaderMap,
    device: Option<&super::devices::DeviceAuth>,
) -> Option<(String, bool)> {
    if let Some(device) = device {
        return Some((
            linked_operator(state, &device.approved_by),
            device.scope != super::devices::Scope::Operate,
        ));
    }
    let actor = match super::operator::authenticate(
        state.config.token.as_deref(),
        &state.operator,
        headers,
    )? {
        super::operator::OperatorAuth::Session => {
            let (issuer, subject, _) = state.operator.account(headers)?;
            actor_key(state, Some((&issuer, &subject)))
        }
        super::operator::OperatorAuth::Bearer => actor_key(state, None),
    };
    Some((actor, false))
}

fn actor_key(state: &AppState, account: Option<(&str, &str)>) -> String {
    let Some((issuer, subject)) = account else {
        return "owner".to_owned();
    };
    if state.config.login.as_ref().is_some_and(|login| {
        login.issuer_url == issuer && login.owner_subject.as_deref() == Some(subject)
    }) {
        "owner".to_owned()
    } else {
        json!([issuer, subject]).to_string()
    }
}

pub(super) fn linked_operator(
    state: &AppState,
    approved_by: &super::devices::ApprovedBy,
) -> String {
    actor_key(
        state,
        approved_by
            .issuer
            .as_deref()
            .zip(approved_by.subject.as_deref()),
    )
}

pub(crate) async fn scoped_board(
    state: &AppState,
    limit: usize,
    actor: &str,
    decide_only: bool,
    person: Option<&str>,
) -> Value {
    let board = shared_board(state, limit).await;
    state
        .home_sources
        .operator_board(board, actor, decide_only, person)
        .await
}

/// The board a paired device sees, unprojected: the operator's board,
/// worded for the device ([`device_board_with`]), from the one queue read
/// per host that decides the operator's board too
/// ([`super::decisions::board_sections`]). Its cards, coverage and
/// `truncated` are the device's own page of that read
/// ([`super::decisions::device_page_sections`]: this host's ordered and
/// bounded on what the device receives; a Fleet host's its device read,
/// which the operator's board holds too). With `count`, also the external cards'
/// audiences to count from
/// ([`super::decisions::device_external_audiences`]); writes and the push
/// sender pass `false`.
pub(in crate::dashboard) async fn device_raw_board(
    state: &AppState,
    limit: usize,
    count: bool,
) -> (Value, super::decisions::ExternalAudiences) {
    let (hosts, sections, counted) = tokio::join!(
        board_hosts_both(state),
        super::decisions::board_sections(state, limit, true),
        async {
            if count {
                super::decisions::device_external_audiences(state).await
            } else {
                super::decisions::ExternalAudiences::default()
            }
        }
    );
    // The device's own page per host: a device's cards, coverage and
    // `truncated` are the page it receives, never the operator's.
    let (own, visible) = super::decisions::device_page_sections(&sections);
    (device_board_with(state, hosts, own, visible).await, counted)
}

/// The one construction of a paired device's board: device Home and the
/// push sender's badges both read [`device_raw_board`], so a badge never
/// counts a card device Home leaves out.
///
/// It is the operator's board, built from the same reads as
/// [`board`] (`hosts.0`, the agents as they are; `own`, the queue as the
/// operator reads it): one draft decides every unit, its lane, its focus,
/// its helpers and which cards Your turn holds, and gives each unit its keys
/// ([`home_board::unit_keys`]). Only then is it worded for the device
/// ([`home_board::BoardDraft::finish_for_device`]): its cards are the same
/// read's items in a device's words (`visible`,
/// [`super::decisions::device_sections`]: the same ordinary cards, no
/// external one, a host it may not read only as needing an update) and its
/// units' text from agent rows as a device reads them (`hosts.1`).
async fn device_board_with(
    state: &AppState,
    (canonical, hosts): (Vec<BoardHost>, Vec<BoardHost>),
    own: Vec<Value>,
    visible: Vec<Value>,
) -> Value {
    let (hosts, visible) = device_rows(&canonical, hosts, visible);
    let mut inputs = state
        .home_sources
        .gather_each(vec![(canonical, own, false), (hosts, visible, true)])
        .await;
    let input = inputs.pop().expect("the device's input");
    let canonical = inputs.pop().expect("the board's input");
    let draft = home_board::draft(&canonical);
    let reviewed = home_board::accepted(&state.reviews, draft.finished_keys()).await;
    let parts = draft.external_parts();
    let (owner, mut board) = draft.finish_for_device(reviewed.as_ref(), &input);
    let key = unit_key(state).await;
    let keys = home_board::unit_keys(&owner, Some(&board), &parts, &key);
    home_board::attach_unit_keys(&mut board, &keys, true);
    board
}

/// A paired device's input for the operator's draft, read for words only
/// ([`device_rows`]).
async fn device_input(
    state: &AppState,
    canonical: &[BoardHost],
    hosts: Vec<BoardHost>,
    visible: Vec<Value>,
) -> home_board::BoardInput {
    let (hosts, visible) = device_rows(canonical, hosts, visible);
    state.home_sources.gather_for(hosts, visible, true).await
}

/// A paired device's agent rows and queue sections, as its copy of the
/// board is worded from them.
fn device_rows(
    canonical: &[BoardHost],
    mut hosts: Vec<BoardHost>,
    mut visible: Vec<Value>,
) -> (Vec<BoardHost>, Vec<Value>) {
    // A device's agent lines never read an external wake prompt (nor a
    // question cut from one), nor any field naming an external row of this
    // host.
    for host in &mut hosts {
        for agent in &mut host.agents {
            home_board::device_row(agent);
        }
    }
    // An agent the device's rows lack (a field naming an external row took
    // its session) reads as its structural row: never its text.
    for host in canonical {
        let Some(shown) = hosts.iter_mut().find(|shown| shown.alias == host.alias) else {
            continue;
        };
        for agent in &host.agents {
            let session = agent.get("agent_session_id");
            if session.is_some()
                && !shown
                    .agents
                    .iter()
                    .any(|row| row.get("agent_session_id") == session)
            {
                shown.agents.push(crate::fleet::structural_agent(agent));
            }
        }
    }
    visible
        .iter_mut()
        .for_each(super::external_work::strip_external_from_section);
    (hosts, visible)
}

/// [`device_raw_board`] built in the last [`home_board::BOARD_REUSE`] when
/// there is one, like [`shared_board`]. It holds nothing about a device's
/// audience: each read projects it and counts its external cards for that
/// device. Writes read [`device_raw_board`] afresh.
async fn shared_device_board(
    state: &AppState,
    limit: usize,
) -> (Value, super::decisions::ExternalAudiences) {
    let mut last = state.home_sources.last_device_board.lock().await;
    if let Some((at, kept)) = last.as_ref() {
        if limit == DEFAULT_LIMIT && at.elapsed() < home_board::BOARD_REUSE {
            return kept.clone();
        }
    }
    let built = device_raw_board(state, limit, true).await;
    if limit == DEFAULT_LIMIT {
        *last = Some((std::time::Instant::now(), built.clone()));
    }
    built
}

/// The operator's board a device's read evaluates snoozes on: the one the
/// operator's own read built within [`home_board::BOARD_REUSE`] when there
/// is one, else built now. It never stores what it builds, so a device's
/// read never makes the operator's next read older.
async fn owner_board_for_device(state: &AppState, limit: usize) -> Value {
    {
        let last = state.home_sources.last_board.lock().await;
        if let Some((at, board)) = last.as_ref() {
            if limit == DEFAULT_LIMIT && at.elapsed() < home_board::BOARD_REUSE {
                return board.clone();
            }
        }
    }
    board(state, limit).await
}

/// Every snooze evaluated, and its wake saved, on the operator's board of
/// `limit` cards (main's evaluation, as the operator's own read makes it),
/// before a device-facing reader applies marks to the device's board: Home,
/// the push sender's badges, and a device's writes that resolve a card on
/// its board with marks applied (wait outside, snooze, Dismiss seen,
/// Older; Later resolves on the board without marks). The
/// device's page, cut and baseline never decide a wake. This is one
/// operator board per call, of that page size, unless the operator's own
/// read built one within the reuse window ([`owner_board_for_device`]), or
/// none when the actor has no mark an evaluation reads (no waiting snooze,
/// no Later or Dismiss seen card mark): that evaluation would write nothing,
/// so the Fleet reads for it are skipped. A mark saved after this check was
/// set on a board read now, as if evaluated just before it.
pub(in crate::dashboard) async fn evaluate_snoozes(state: &AppState, limit: usize, actor: &str) {
    if !state.home_sources.snoozes_need_evaluation(actor).await {
        return;
    }
    let owner = owner_board_for_device(state, limit).await;
    let _ = state
        .home_sources
        .operator_board(owner, actor, false, None)
        .await;
}

/// The board for a paired device's `/api/device/home` and
/// `/api/decisions/turn`: first every snooze evaluated on the operator's
/// board (the one write, as the operator's own read makes it), then
/// [`device_raw_board`] projected for the device's person, which decides
/// nothing, plus how many external cards wait
/// per host for this device (`external_counts`, read only by the device
/// projection, which never copies it out).
pub(in crate::dashboard) async fn device_board_source(
    state: &AppState,
    limit: usize,
    actor: &str,
    decide_only: bool,
    person: Option<&str>,
) -> Value {
    evaluate_snoozes(state, limit, actor).await;
    let (board, counted) = shared_device_board(state, limit).await;
    let counts = super::decisions::external_counts(&counted, person);
    let mut scoped = state
        .home_sources
        .device_view(board, actor, decide_only, person)
        .await;
    scoped["external_counts"] = json!(counts);
    scoped
}

/// `device`: a paired device's request, resolved on the board that device
/// is shown ([`device_raw_board`], without external cards), so a card it
/// saw is found even when hidden cards push it past the operator's page.
/// The operator's resolves on the default page, else on the expanded one
/// ([`expanded_board`]).
pub(crate) async fn set_later(
    state: &AppState,
    actor: &str,
    request: home_board::LaterRequest,
    decide_only: bool,
    device: bool,
) -> Result<(), String> {
    let board = if device {
        device_raw_board(state, DEFAULT_LIMIT, false).await.0
    } else {
        let page = board(state, DEFAULT_LIMIT).await;
        // Projected without writing, for the ids and revisions it shows.
        let shown = state
            .home_sources
            .device_view(page.clone(), actor, decide_only, None)
            .await;
        if shows_revision(&shown, &request) {
            page
        } else {
            expanded_board(state, &page).await.unwrap_or(page)
        }
    };
    state
        .home_sources
        .record_later(&board, actor, request, decide_only)
        .await
}

/// Whether a projected board holds the card at the revision `request` names,
/// in any lane (a card already put off is in Later).
fn shows_revision(shown: &Value, request: &home_board::LaterRequest) -> bool {
    shown["lanes"]
        .as_object()
        .into_iter()
        .flat_map(|lanes| lanes.keys())
        .flat_map(|lane| home_board::cards(shown, lane))
        .any(|card| {
            (card["id"] == request.id.as_str() || card["authority"] == request.id.as_str())
                && card["later_revision"] == request.revision.as_str()
        })
}

pub(super) async fn later_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(request): Json<home_board::LaterRequest>,
) -> Response {
    let Some((actor, decide_only)) = later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match set_later(&state, &actor, request, decide_only, device.is_some()).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refusal(StatusCode::CONFLICT, &error),
    }
}

/// Only decision cards and queue coverage leave this route, including for
/// decide-only devices; host inventory and the other Home lanes stay private.
pub(super) async fn turn_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
) -> Response {
    let Some((actor, _)) = later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let person = super::turn_people::viewer(&state, &headers, device.as_deref());
    // Only a paired device gets the device-only external handling (counts,
    // recounted lanes); the operator's answer is unchanged.
    let board = if device.is_some() {
        device_board_source(&state, DEFAULT_LIMIT, &actor, true, person.as_deref()).await
    } else {
        scoped_board(&state, DEFAULT_LIMIT, &actor, true, person.as_deref()).await
    };
    let mut response = super::devices::turn_board(&board, device.is_some());
    for key in [
        "hosts",
        "backlog",
        "scheduled",
        "agent_count",
        "reviewed_marks",
    ] {
        response.as_object_mut().expect("board object").remove(key);
    }
    for key in ["running", "finished"] {
        response["lanes"]
            .as_object_mut()
            .expect("lanes object")
            .remove(key);
    }
    for key in [
        "in_progress",
        "finished",
        "finished_shown",
        "finished_earlier",
        "finished_older",
        "finished_stale",
        "reviewed",
    ] {
        response["counts"]
            .as_object_mut()
            .expect("counts object")
            .remove(key);
    }
    if device.is_some() {
        response["remote_approvals"] = json!(super::decisions::remote_approvals(
            &state,
            device.as_deref()
        ));
        // Every host's cards combined: projected here, never read back by
        // the redactor (whose read-back limit would refuse a large one).
        return super::server::projected_json(response);
    }
    Json(response).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reviewed {
    /// The unit's id as the board names it (`work:…` or `agent:…`).
    id: String,
    /// The `review_key` of the result the person looked at. A unit that
    /// changed since (another turn finished) has another key and is
    /// refused (409), so a mark never accepts a result nobody saw.
    review_key: String,
}

fn finished_unit(board: &Value, id: &str) -> Option<Value> {
    board
        .pointer("/lanes/finished/groups")?
        .as_array()?
        .iter()
        .flat_map(|group| {
            group
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
}

fn refusal(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `POST /api/home/reviewed`: "Looks Good" on a finished unit. The mark is
/// the review record Tend for Mac writes (`home:` + SHA-256 of the unit's
/// id and revision), so a unit marked here is marked on the Mac too, and a
/// unit that changes after the mark shows again. The unit, its target and
/// its key come from the board tendd builds now; the person's `review_key`
/// only has to match it.
///
/// An `operate` device marks the same way (`POST /api/device/home/reviewed`,
/// PARITY P6): the same board check, the same record, its own name in the
/// record and the audit.
pub(super) async fn reviewed_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(body): Json<Reviewed>,
) -> Response {
    let (by, account) = super::decisions::operator_identity(&state, &headers, device.as_deref());
    // A paired device marks what its own board shows: built from agent rows
    // without tend's external wake prompts, so the review it records (and
    // reads back, here and in history) never takes its summary from one.
    // The owner's board is as before.
    let board = if device.is_some() {
        device_raw_board(&state, DEFAULT_LIMIT, false).await.0
    } else {
        board(&state, DEFAULT_LIMIT).await
    };
    let unit = finished_unit(&board, &body.id);
    // What an audit line may keep of a device's words: what is on the board.
    let known = unit
        .as_ref()
        .map(|unit| unit["review_key"] == body.review_key.as_str());
    let (status, outcome, result) = match unit {
        None => (
            StatusCode::NOT_FOUND,
            "no finished unit with that id".to_owned(),
            None,
        ),
        Some(unit) => {
            let shown = unit
                .get("review_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            // A device's copy shows its own key (of what that copy
            // renders, `device_review_key` in `home_board::later`); the record is
            // the unit's key either way, which both boards read as marked.
            let key = if device.is_some() {
                unit.get("revision")
                    .and_then(Value::as_str)
                    .and_then(|revision| {
                        Some(home_board::review_key(unit["id"].as_str()?, revision))
                    })
                    .unwrap_or_default()
            } else {
                shown.clone()
            };
            if !shown.is_empty() && !key.is_empty() && shown == body.review_key {
                match state
                    .reviews
                    .record_classified(
                        new_review(&unit, &key, &by),
                        crate::review::DispositionKind::Accepted,
                        None,
                        unit_text_external(&unit),
                    )
                    .await
                {
                    Ok(item) => (StatusCode::OK, "recorded".to_owned(), Some((item, key))),
                    Err(error) => (StatusCode::CONFLICT, error.to_string(), None),
                }
            } else {
                (
                    StatusCode::CONFLICT,
                    "this result changed since it was shown; look again".to_owned(),
                    None,
                )
            }
        }
    };
    let (id, key) = if device.is_some() {
        use super::audit_names::kept_if;
        let key = kept_if(known == Some(true), "review_key", &body.review_key);
        (kept_if(known.is_some(), "id", &body.id), key)
    } else {
        (body.id.clone(), body.review_key.clone())
    };
    super::decisions::audit(
        state.decision_audit.as_ref(),
        json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": by, "account": account, "action": "home_reviewed", "id": id,
            "key": key, "outcome": outcome, "status": status.as_u16(),
        }),
    )
    .await;
    state.home_sources.forget_boards().await;
    match result {
        Some((mut item, key)) => {
            // A Looks Good replayed onto a review stored before an upgrade
            // returns that review: a device never reads its summary when it
            // came from an external wake prompt or names an external row.
            if device.is_some() {
                item.hide_external_summary();
            }
            let key = if device.is_some() {
                body.review_key.clone()
            } else {
                key
            };
            Json(json!({"review": item, "review_key": key})).into_response()
        }
        None => refusal(status, &outcome),
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum InstructionKind {
    /// An answer to an agent waiting on the person (Your turn).
    Answer,
    /// A finished result sent back with more to do (Review's Send Back).
    SendBack,
}

impl InstructionKind {
    /// The Mac's idempotency-key prefixes (`FleetDecisionRecord`), which the
    /// history tells the kinds apart by.
    fn prefix(self) -> &'static str {
        match self {
            Self::Answer => "home-answer:",
            Self::SendBack => "home-sendback:",
        }
    }

    fn fallback_summary(self) -> &'static str {
        match self {
            Self::Answer => "Answered in Home",
            Self::SendBack => "Sent back from Home",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Instruction {
    /// The unit's id as the board names it.
    id: String,
    /// The session the words were typed to: one of the unit's agents.
    session_id: String,
    /// When that agent entered the state the words answered, as the board
    /// showed it; part of the key, so the same words to a later wait are
    /// another decision.
    #[serde(default)]
    state_entered_at: Option<String>,
    kind: InstructionKind,
    /// What was typed.
    text: String,
    /// The question the words answered, as the person saw it: the record's
    /// summary.
    #[serde(default)]
    question: Option<String>,
}

/// Every unit on the board, whatever its lane.
fn any_unit(board: &Value, id: &str) -> Option<Value> {
    let lanes = board.get("lanes")?.as_object()?;
    lanes
        .values()
        .filter_map(|lane| lane.get("groups").and_then(Value::as_array))
        .flatten()
        .filter_map(|group| group.get("items").and_then(Value::as_array))
        .flatten()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        .cloned()
}

/// The unit's agent (or helper) running `session`, if it has one.
fn unit_agent<'a>(unit: &'a Value, session: &str) -> Option<&'a Value> {
    ["agents", "helpers"]
        .iter()
        .filter_map(|field| unit.get(*field).and_then(Value::as_array))
        .flatten()
        .chain(unit.get("focus").filter(|focus| focus.is_object()))
        .find(|agent| agent.get("session_id").and_then(Value::as_str) == Some(session))
}

/// Text the review store accepts (`TendRecordText.bounded` on the Mac): no
/// control characters but newline and tab, trimmed, at most `max` bytes,
/// cut on a character boundary with an ellipsis.
fn record_text(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.len() <= max {
        return cleaned.to_owned();
    }
    let ellipsis = "\u{2026}";
    let mut out = truncate(cleaned, max - ellipsis.len());
    out.push_str(ellipsis);
    out
}

/// The Mac's key for one instruction (`FleetDecisionRecord.instructionKey`):
/// the kind's prefix and SHA-256 of the session, the wait it answered and
/// the words, so a retry of the same send records once.
fn instruction_key(kind: InstructionKind, session: &str, since: &str, text: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(format!("{session}\n{since}\n{text}").as_bytes());
    digest
        .iter()
        .fold(String::from(kind.prefix()), |mut key, byte| {
            let _ = write!(key, "{byte:02x}");
            key
        })
}

/// `POST /api/home/instruction`: records what the person typed to a unit's
/// agent from Home (an answer, or Send Back on a finished result) as the
/// decision Tend for Mac records: a review claimed and `returned` in one
/// step, the words as its note. The words themselves go to the pane first
/// (`POST /api/panes/{pane}/prompt`); this only records them, so a failed
/// record never unsends anything. The unit and the agent must be on the
/// board tendd builds now; the record's target is the unit's Work, else
/// that agent's session.
pub(super) async fn instruction_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Instruction>,
) -> Response {
    let (by, account) = super::decisions::operator_identity(&state, &headers, None);
    let note = record_text(&body.text, MAX_SUMMARY_BYTES);
    let board = board(&state, DEFAULT_LIMIT).await;
    let unit = any_unit(&board, &body.id);
    let agent = unit
        .as_ref()
        .and_then(|unit| unit_agent(unit, &body.session_id).cloned());
    let (status, outcome, result) = match (&unit, &agent) {
        _ if note.is_empty() => (
            StatusCode::BAD_REQUEST,
            "nothing was typed".to_owned(),
            None,
        ),
        (None, _) => (
            StatusCode::NOT_FOUND,
            "no unit with that id".to_owned(),
            None,
        ),
        (Some(_), None) => (
            StatusCode::NOT_FOUND,
            "that session is not one of this unit's agents".to_owned(),
            None,
        ),
        (Some(unit), Some(agent)) => {
            let since = body.state_entered_at.as_deref().unwrap_or("");
            let key = instruction_key(body.kind, &body.session_id, since, &body.text);
            let question = body
                .question
                .as_deref()
                .map(|q| record_text(q, MAX_SUMMARY_BYTES))
                .filter(|q| !q.is_empty())
                .unwrap_or_else(|| body.kind.fallback_summary().to_owned());
            let mut review = new_review(unit, &key, &by);
            review.summary = question;
            if !matches!(review.target, crate::review::ReviewTarget::Work { .. }) {
                review.target = crate::review::ReviewTarget::Session {
                    provider: agent.get("kind").and_then(Value::as_str).map(str::to_owned),
                    session_id: body.session_id.clone(),
                };
            }
            match state
                .reviews
                .record_classified(
                    review,
                    crate::review::DispositionKind::Returned,
                    Some(note.clone()),
                    unit_text_external(unit),
                )
                .await
            {
                Ok(item) => (StatusCode::OK, "recorded".to_owned(), Some((item, key))),
                Err(error) => (StatusCode::CONFLICT, error.to_string(), None),
            }
        }
    };
    super::decisions::audit(
        state.decision_audit.as_ref(),
        json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": by, "account": account, "action": "home_instruction", "id": body.id,
            "session_id": body.session_id, "kind": body.kind.prefix(),
            "outcome": outcome, "status": status.as_u16(),
        }),
    )
    .await;
    match result {
        Some((item, key)) => Json(json!({"review": item, "key": key})).into_response(),
        None => refusal(status, &outcome),
    }
}

/// Whether a board unit's title or headline was derived from an external
/// wake prompt ([`home_board::Derived`]): a record summarized from it keeps
/// the flag ([`crate::review::ReviewStore::record_classified`]).
fn unit_text_external(unit: &Value) -> bool {
    unit.get("external_text").and_then(Value::as_bool) == Some(true)
}

/// The review record for a unit: on its Work or its agent's session,
/// summarized by its line (or title), under the Mac's key.
pub(in crate::dashboard) fn new_review(
    unit: &Value,
    key: &str,
    by: &str,
) -> crate::review::NewReview {
    let source = unit.get("source").cloned().unwrap_or(Value::Null);
    let field = |name: &str| {
        source
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let target = if source.get("kind").and_then(Value::as_str) == Some("work") {
        crate::review::ReviewTarget::Work {
            workspace: field("workspace"),
            work: field("work"),
            alias: None,
            pipeline_generation: None,
        }
    } else {
        crate::review::ReviewTarget::Session {
            provider: unit
                .pointer("/focus/kind")
                .and_then(Value::as_str)
                .map(str::to_owned),
            session_id: field("session_id"),
        }
    };
    let summary = unit
        .get("headline")
        .and_then(Value::as_str)
        .or_else(|| unit.get("title").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Reviewed in Home");
    crate::review::NewReview {
        target,
        summary: truncate(summary, MAX_SUMMARY_BYTES),
        anchor: None,
        idempotency_key: Some(key.to_owned()),
        requested_by: crate::review::ReviewActor {
            kind: crate::review::ActorKind::User,
            label: Some(by.to_owned()),
        },
        decision: None,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..crate::collaboration::redact::shape_safe_end(text, end)].to_owned()
}

#[cfg(test)]
mod expanded_tests;

#[cfg(test)]
mod cut_tests {
    /// A review summary or record cut to its byte bound never ends inside
    /// an external endpoint's generated id.
    #[test]
    fn a_recorded_summary_never_splits_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
        let text = format!("{} {participant} done", "w".repeat(100 - 13));
        let cut = super::truncate(&text, 100);
        assert_eq!(cut, format!("{} ", "w".repeat(100 - 13)));
        let recorded = super::record_text(&text, 103);
        assert!(!recorded.contains("external_"), "{recorded}");
    }
}
