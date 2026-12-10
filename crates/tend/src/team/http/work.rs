use std::fmt::Write as _;

use axum::extract::{Form, Path, State};
use axum::http::{header, HeaderMap};
use axum::response::{Html, Redirect};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use super::board::{escape, page};
use super::{auth, AppState, HttpError};
use crate::team::membership::{self, Member, Role};
use crate::team::review::{self, Decision, NewReview, WorkReview};
use crate::team::share::{self, SharedWork, WorkSource, WorkUpdate};
use crate::team::TeamError;
use crate::work::RunState;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/workspaces/{ws}/inbox", get(inbox))
        .route("/workspaces/{ws}/work/{id}", get(detail).post(update))
        .route(
            "/workspaces/{ws}/work/{id}/reviews",
            axum::routing::post(request),
        )
        .route(
            "/workspaces/{ws}/reviews/{id}/decide",
            axum::routing::post(decide),
        )
        .route(
            "/workspaces/{ws}/reviews/{id}/reassign",
            axum::routing::post(reassign),
        )
        .route(
            "/api/cli/workspaces/{ws}/work/{id}/reviews",
            get(cli_list).post(cli_request),
        )
}

pub(super) fn work_url(ws: &str, id: Uuid) -> String {
    format!("/workspaces/{}/work/{id}", escape(ws))
}

async fn detail(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
) -> Result<Html<String>, HttpError> {
    let actor = auth::session(&headers, &state)?.user_id;
    let query = ws.clone();
    let user = actor.clone();
    let (work, role, members, history) = state
        .db(move |conn| {
            let role = membership::role_of(conn, &query, &user)?.ok_or(TeamError::Forbidden)?;
            let work = share::get(conn, &query, &user, id)?;
            let members = membership::list_members(conn, &query, &user)?;
            let history = review::list(conn, &query, &user, id)?;
            Ok((work, role, members, history))
        })
        .await?;

    let mut body = String::new();
    let root = work_url(&ws, id);
    let assignee = work
        .assignee
        .as_deref()
        .map_or("Unassigned", |id| member_name(&members, id));
    let status = work_status(history.first());
    let _ = write!(body, "<p><a href='/workspaces/{}'>Workspace board</a></p><p><strong>{status}</strong> · Local stage {}</p><p>Assignee {} · Work ID <code>{id}</code></p><p>{}</p>",
        escape(&ws), work.local_stage.label(), escape(assignee), escape(work.goal.as_deref().unwrap_or("")));
    if let Some(run) = work.run_state {
        let _ = write!(
            body,
            "<p>Run {} · posted {} by {}</p>",
            run_label(run),
            escape(&work.run_posted_at.unwrap_or(work.published_at).to_string()),
            escape(member_name(
                &members,
                work.run_posted_by.as_deref().unwrap_or(&work.published_by)
            ))
        );
    }
    if role >= Role::Member {
        render_editor(&mut body, &root, &work, &members);
        if history.first().is_none_or(|item| item.decision.is_some()) {
            let reviewers = member_options(&members, None, Some(&actor));
            let request_id = Uuid::new_v4();
            let _ = write!(body, "<h2>Request review</h2><form method=post action='{root}/reviews'><input type=hidden name=id value='{request_id}'><label>Reviewer <select name=reviewer required>{reviewers}</select></label><label>Result summary <textarea name=summary required maxlength=4000></textarea></label><label>Evidence <textarea name=evidence maxlength=4000></textarea></label><button>Request review</button></form>");
        }
    }
    render_history(&mut body, &ws, &actor, role, &members, &history);
    Ok(page(
        work.title.as_deref().unwrap_or(&work.display_key),
        &body,
    ))
}

fn member_name<'a>(members: &'a [Member], id: &'a str) -> &'a str {
    members
        .iter()
        .find(|m| m.user_id == id)
        .and_then(|m| m.email.as_deref())
        .unwrap_or(id)
}

fn member_options(members: &[Member], selected: Option<&str>, excluded: Option<&str>) -> String {
    let mut options = String::new();
    for m in members
        .iter()
        .filter(|m| m.role >= Role::Member && excluded != Some(m.user_id.as_str()))
    {
        let mark = if selected == Some(m.user_id.as_str()) {
            " selected"
        } else {
            ""
        };
        let _ = write!(
            options,
            "<option value='{}'{mark}>{} · {}</option>",
            escape(&m.user_id),
            escape(m.email.as_deref().unwrap_or(&m.user_id)),
            escape(&m.user_id)
        );
    }
    options
}

fn render_editor(body: &mut String, root: &str, work: &SharedWork, members: &[Member]) {
    let options = member_options(members, work.assignee.as_deref(), None);
    let _ = write!(body,
        "<h2>Work details</h2><form method=post action='{root}'><input type=hidden name=revision value='{}'><label>Title <input name=title maxlength=160 value='{}'></label><label>Goal <textarea name=goal maxlength=4000>{}</textarea></label><label>Assignee <select name=assignee><option value=''>Unassigned</option>{options}</select></label><label>Publish Run status <select name=run_state><option value=''>Keep current snapshot</option><option>starting</option><option>running</option><option>waiting</option><option>idle</option><option>failed</option><option>completed</option></select></label><button>Save Work</button></form>",
        work.revision, escape(work.title.as_deref().unwrap_or("")), escape(work.goal.as_deref().unwrap_or("")));
}

fn render_history(
    body: &mut String,
    ws: &str,
    actor: &str,
    role: Role,
    members: &[Member],
    history: &[WorkReview],
) {
    body.push_str("<h2>Review history</h2>");
    if history.is_empty() {
        body.push_str("<p>No reviews requested.</p>");
    }
    for item in history {
        let _ = write!(
            body,
            "<article><h3>{}</h3><p>{}</p><small>Requested by {} on {} · Reviewer {}</small>",
            decision_label(item.decision),
            escape(&item.summary),
            escape(member_name(members, &item.requester)),
            escape(&item.requested_at.to_string()),
            escape(member_name(members, &item.reviewer))
        );
        if let Some(evidence) = &item.evidence {
            let _ = write!(body, "<p>Evidence · {}</p>", escape(evidence));
        }
        if let (Some(by), Some(at)) = (&item.decided_by, item.decided_at) {
            let _ = write!(
                body,
                "<p>{}</p><small>Decision by {} on {} · {}</small>",
                escape(item.reason.as_deref().unwrap_or("")),
                escape(member_name(members, by)),
                escape(&at.to_string()),
                item.id
            );
        } else {
            let root = format!("/workspaces/{}/reviews/{}", escape(ws), item.id);
            if role >= Role::Member && actor == item.reviewer {
                let _ = write!(body, "<form method=post action='{root}/decide'><label>Decision reason <textarea name=reason required maxlength=4000></textarea></label><button name=decision value=approved>Approve</button><button name=decision value=changes_requested>Request changes</button></form>");
            }
            if role == Role::Owner {
                let options = member_options(members, Some(&item.reviewer), Some(&item.requester));
                let _ = write!(body, "<form method=post action='{root}/reassign'><label>Reviewer <select name=reviewer required>{options}</select></label><button>Reassign reviewer</button></form>");
            }
        }
        body.push_str("</article>");
    }
}

fn decision_label(decision: Option<Decision>) -> &'static str {
    match decision {
        None => "Review pending",
        Some(Decision::Approved) => "Approved",
        Some(Decision::ChangesRequested) => "Changes requested",
    }
}

pub(super) fn work_status(item: Option<&WorkReview>) -> &'static str {
    item.map_or("Shared", |item| decision_label(item.decision))
}

fn run_label(run: RunState) -> &'static str {
    match run {
        RunState::Starting => "starting",
        RunState::Running => "running",
        RunState::Waiting => "waiting",
        RunState::Idle => "idle",
        RunState::Failed => "failed",
        RunState::Completed => "completed",
    }
}

async fn inbox(
    State(state): State<AppState>,
    Path(ws): Path<String>,
    headers: HeaderMap,
) -> Result<Html<String>, HttpError> {
    let actor = auth::session(&headers, &state)?.user_id;
    let query = ws.clone();
    let items = state
        .db(move |conn| review::inbox(conn, &query, &actor))
        .await?;
    let mut body = String::new();
    if items.is_empty() {
        body.push_str("<p>No reviews assigned to you.</p>");
    }
    for item in items {
        let _ = write!(
            body,
            "<article><a href='{}'>{}</a></article>",
            work_url(&ws, item.work_id),
            escape(&item.summary)
        );
    }
    Ok(page("My pending reviews", &body))
}

#[derive(Deserialize)]
struct Edit {
    revision: u64,
    title: String,
    goal: String,
    assignee: String,
    run_state: String,
}

fn optional(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

async fn update(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
    Form(edit): Form<Edit>,
) -> Result<Redirect, HttpError> {
    let actor = auth::session(&headers, &state)?.user_id;
    let run_state = optional(edit.run_state)
        .map(|value| serde_json::from_value(serde_json::Value::String(value)))
        .transpose()
        .map_err(|_| HttpError::Invalid("invalid Run status"))?;
    let redirect = work_url(&ws, id);
    let info = WorkUpdate {
        revision: edit.revision,
        title: optional(edit.title),
        goal: optional(edit.goal),
        assignee: optional(edit.assignee),
        run_state,
    };
    state
        .db(move |conn| share::update(conn, &ws, &actor, id, info, OffsetDateTime::now_utc()))
        .await?;
    Ok(Redirect::to(&redirect))
}

#[derive(Deserialize)]
struct ReviewForm {
    id: Uuid,
    reviewer: String,
    summary: String,
    evidence: String,
}

async fn request(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
    Form(input): Form<ReviewForm>,
) -> Result<Redirect, HttpError> {
    let actor = auth::session(&headers, &state)?.user_id;
    let redirect = work_url(&ws, id);
    let review = NewReview {
        id: input.id,
        reviewer: input.reviewer,
        summary: input.summary,
        evidence: optional(input.evidence),
        local_review: None,
    };
    state
        .db(move |conn| review::request(conn, &ws, &actor, id, review, OffsetDateTime::now_utc()))
        .await?;
    Ok(Redirect::to(&redirect))
}

#[derive(Deserialize)]
struct DecideForm {
    decision: Decision,
    reason: String,
}

async fn decide(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
    Form(input): Form<DecideForm>,
) -> Result<Redirect, HttpError> {
    let actor = auth::session(&headers, &state)?.user_id;
    let redirect = format!("/workspaces/{ws}");
    state
        .db(move |conn| {
            review::decide(
                conn,
                &ws,
                &actor,
                id,
                input.decision,
                &input.reason,
                OffsetDateTime::now_utc(),
            )
        })
        .await?;
    Ok(Redirect::to(&redirect))
}

#[derive(Deserialize)]
struct ReassignForm {
    reviewer: String,
}

async fn reassign(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
    Form(input): Form<ReassignForm>,
) -> Result<Redirect, HttpError> {
    let actor = auth::session(&headers, &state)?.user_id;
    let redirect = format!("/workspaces/{ws}");
    state
        .db(move |conn| review::reassign(conn, &ws, &actor, id, &input.reviewer))
        .await?;
    Ok(Redirect::to(&redirect))
}

fn bearer(headers: &HeaderMap) -> Result<String, HttpError> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(str::to_owned)
        .ok_or(HttpError::Unauthorized)
}

async fn cli_list(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<Vec<WorkReview>>, HttpError> {
    let token = bearer(&headers)?;
    let items = state
        .db(move |conn| review::list_with_token(conn, &ws, &token, id, OffsetDateTime::now_utc()))
        .await?;
    Ok(Json(items))
}

async fn cli_request(
    State(state): State<AppState>,
    Path((ws, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
    Json(input): Json<CliReviewForm>,
) -> Result<Json<serde_json::Value>, HttpError> {
    let token = bearer(&headers)?;
    let review_id = state
        .db(move |conn| {
            review::request_with_token(
                conn,
                &ws,
                &token,
                id,
                &input.source,
                input.review,
                OffsetDateTime::now_utc(),
            )
        })
        .await?;
    Ok(Json(serde_json::json!({ "id": review_id })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CliReviewForm {
    source: WorkSource,
    review: NewReview,
}
