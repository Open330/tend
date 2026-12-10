use std::fmt::Write as _;

use axum::extract::{Form, Path, State};
use axum::http::{header, HeaderMap};
use axum::response::{Html, IntoResponse, Redirect};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{auth, AppState, HttpError};
use crate::team::membership::{self, OidcIdentity, Role};
use crate::team::share::{self, SourceCollision, WorkPreview};
use crate::team::{token, TeamError};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(home))
        .route(
            "/board.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("board.css"),
                )
            }),
        )
        .route("/workspaces", post(create_workspace))
        .route("/workspaces/{workspace}", get(board))
        .route("/workspaces/{workspace}/invitations", post(invite))
        .route(
            "/workspaces/{workspace}/invitations/{id}/revoke",
            post(revoke_invite),
        )
        .route("/invitations/accept", post(accept_invite))
        .route(
            "/workspaces/{workspace}/members/{id}/remove",
            post(remove_member),
        )
        .route("/workspaces/{workspace}/tokens", post(issue_token))
        .route("/workspaces/{workspace}/tokens/revoke", post(revoke_token))
        .route("/api/cli/workspaces/{workspace}/work", post(publish))
}

async fn home(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Html<String>, HttpError> {
    let session = match auth::session(&headers, &state) {
        Ok(session) => session,
        Err(HttpError::Unauthorized) => {
            return Ok(page(
                "Tend Team",
                "<p><a class=button href=/auth/login>Sign in</a></p>",
            ))
        }
        Err(error) => return Err(error),
    };
    let user = session.user_id;
    let workspaces = state
        .db(move |conn| membership::workspaces_for(conn, &user))
        .await?;
    let mut body = String::from("<h2>Your workspaces</h2><ul>");
    for workspace in workspaces {
        let _ = write!(
            body,
            "<li><a href='/workspaces/{}'>{}</a> <small>{}</small></li>",
            escape(&workspace.workspace_id),
            escape(&workspace.name),
            workspace.role.as_str()
        );
    }
    body.push_str("</ul>");
    if session.subject == state.owner_subject {
        body.push_str("<form action=/workspaces method=post><label>Workspace name <input name=name required maxlength=128></label><button>Create workspace</button></form>");
    }
    body.push_str("<form action=/invitations/accept method=post><label>Invitation key <input name=key required autocomplete=off></label><button>Accept invitation</button></form><form action=/auth/logout method=post><button>Sign out</button></form>");
    Ok(page("Tend Team", &body))
}

#[derive(Deserialize)]
struct NewWorkspace {
    name: String,
}

async fn create_workspace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<NewWorkspace>,
) -> Result<Redirect, HttpError> {
    let session = auth::session(&headers, &state)?;
    if session.subject != state.owner_subject {
        return Err(HttpError::Forbidden);
    }
    let workspace = state
        .db(move |conn| {
            membership::create_workspace(
                conn,
                &session.user_id,
                &input.name,
                OffsetDateTime::now_utc(),
            )
        })
        .await?;
    Ok(workspace_redirect(&workspace))
}

async fn board(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Result<Html<String>, HttpError> {
    let user = auth::session(&headers, &state)?.user_id;
    let query = workspace.clone();
    let (space, works, members, invites) = state
        .db(move |conn| {
            let space = membership::workspaces_for(conn, &user)?
                .into_iter()
                .find(|space| space.workspace_id == query)
                .ok_or(TeamError::Forbidden)?;
            let works = share::list(conn, &query, &user)?
                .into_iter()
                .map(|work| {
                    let history = crate::team::review::list(conn, &query, &user, work.id)?;
                    Ok((work, super::work::work_status(history.first())))
                })
                .collect::<crate::team::TeamResult<Vec<_>>>()?;
            let (members, invites) = if space.role == Role::Owner {
                (
                    membership::list_members(conn, &query, &user)?,
                    membership::pending_invitations(
                        conn,
                        &query,
                        &user,
                        OffsetDateTime::now_utc(),
                    )?,
                )
            } else {
                (vec![], vec![])
            };
            Ok((space, works, members, invites))
        })
        .await?;
    let mut body = String::from("<h2>Shared Work</h2>");
    if works.is_empty() {
        body.push_str("<p>No Work has been shared.</p>");
    }
    for (work, status) in works {
        let url = super::work::work_url(&workspace, work.id);
        let _ = write!(body, "<article><small>{} · {status} · Local stage {}</small><h3><a href='{url}'>{}</a></h3><p>{}</p><small>Published {}</small></article>",
            escape(&work.display_key), work.local_stage.label(), escape(work.title.as_deref().unwrap_or(&work.display_key)),
            escape(work.goal.as_deref().unwrap_or("")), escape(&work.published_at.to_string()));
    }
    let root = format!("/workspaces/{}", escape(&workspace));
    if space.role >= Role::Member {
        let _ = write!(body, "<p><a href='{root}/inbox'>My pending reviews</a></p>");
        let _ = write!(body, "<h2>CLI access</h2><p>Workspace ID <code>{}</code></p><form action='{root}/tokens' method=post><button>Issue CLI token</button></form><form action='{root}/tokens/revoke' method=post><label>Token ID <input name=id required></label><button>Revoke token</button></form>", escape(&workspace));
    }
    if space.role == Role::Owner {
        let _ = write!(body, "<h2>Members</h2><form action='{root}/invitations' method=post><label>Email <input type=email name=email required></label><label>Role <select name=role><option>member</option><option>viewer</option><option>owner</option></select></label><button>Create invitation</button></form>");
        for member in members {
            let _ = write!(body, "<form action='{root}/members/{}/remove' method=post><span>{} · {}</span><button>Remove</button></form>", escape(&member.user_id), escape(member.email.as_deref().unwrap_or(&member.user_id)), member.role.as_str());
        }
        for invite in invites {
            let _ = write!(body, "<form action='{root}/invitations/{}/revoke' method=post><span>Invited {} · {}</span><button>Revoke invitation</button></form>", escape(&invite.invitation_id), escape(&invite.email), invite.role.as_str());
        }
    }
    Ok(page(&space.name, &body))
}

#[derive(Deserialize)]
struct NewInvite {
    email: String,
    role: String,
}

async fn invite(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Form(input): Form<NewInvite>,
) -> Result<Html<String>, HttpError> {
    let user = auth::session(&headers, &state)?.user_id;
    let role = Role::parse(&input.role)?;
    let invitation = state
        .db(move |conn| {
            let now = OffsetDateTime::now_utc();
            membership::create_invitation(
                conn,
                &workspace,
                &user,
                &input.email,
                role,
                now + Duration::days(1),
                now,
            )
        })
        .await?;
    Ok(page("Invitation created", &format!("<p>Give this one-time key to the invitee. They can sign in and enter it on the Tend Team home page.</p><pre>{}</pre>", escape(&invitation.key))))
}

#[derive(Deserialize)]
struct AcceptInvite {
    key: String,
}

async fn accept_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<AcceptInvite>,
) -> Result<Redirect, HttpError> {
    let session = auth::session(&headers, &state)?;
    let (workspace, _) = state
        .db(move |conn| {
            membership::accept_invitation(
                conn,
                input.key.trim(),
                &OidcIdentity {
                    issuer: &session.issuer,
                    subject: &session.subject,
                    email: session.email,
                },
                OffsetDateTime::now_utc(),
            )
        })
        .await?;
    Ok(workspace_redirect(&workspace))
}

async fn revoke_invite(
    State(state): State<AppState>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Redirect, HttpError> {
    let user = auth::session(&headers, &state)?.user_id;
    let query = workspace.clone();
    state
        .db(move |conn| {
            membership::revoke_invitation(conn, &query, &user, &id, OffsetDateTime::now_utc())
        })
        .await?;
    Ok(workspace_redirect(&workspace))
}

async fn remove_member(
    State(state): State<AppState>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Redirect, HttpError> {
    let user = auth::session(&headers, &state)?.user_id;
    let left = user == id;
    let query = workspace.clone();
    state
        .db(move |conn| membership::remove_member(conn, &query, &user, &id))
        .await?;
    Ok(if left {
        Redirect::to("/")
    } else {
        workspace_redirect(&workspace)
    })
}

async fn issue_token(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Result<Html<String>, HttpError> {
    let user = auth::session(&headers, &state)?.user_id;
    let issued = state
        .db(move |conn| token::issue(conn, &workspace, &user, OffsetDateTime::now_utc()))
        .await?;
    Ok(page("CLI token issued", &format!("<p>This token is shown once and expires in 24 hours.</p><pre>{}</pre><p>Token ID <code>{}</code></p>", escape(&issued.bearer), issued.id)))
}

#[derive(Deserialize)]
struct RevokeToken {
    id: Uuid,
}

async fn revoke_token(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Form(input): Form<RevokeToken>,
) -> Result<Redirect, HttpError> {
    let user = auth::session(&headers, &state)?.user_id;
    let query = workspace.clone();
    state
        .db(move |conn| token::revoke(conn, &query, &user, input.id))
        .await?;
    Ok(workspace_redirect(&workspace))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishInput {
    work: WorkPreview,
    #[serde(default)]
    create_new: bool,
    attach_to: Option<Uuid>,
}

#[derive(Serialize)]
struct Published {
    id: Uuid,
}

async fn publish(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(input): Json<PublishInput>,
) -> Result<impl IntoResponse, HttpError> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(HttpError::Unauthorized)?
        .to_owned();
    let collision = match (input.create_new, input.attach_to) {
        (true, Some(_)) => return Err(HttpError::Invalid("choose new Work or an existing Work")),
        (true, None) => SourceCollision::CreateNew,
        (false, Some(id)) => SourceCollision::AttachTo(id),
        (false, None) => SourceCollision::Reject,
    };
    let id = state
        .db(move |conn| {
            share::publish_with_token(
                conn,
                &workspace,
                &bearer,
                input.work,
                collision,
                OffsetDateTime::now_utc(),
            )
        })
        .await?;
    Ok(Json(Published { id }))
}

fn workspace_redirect(workspace: &str) -> Redirect {
    Redirect::to(&format!("/workspaces/{workspace}"))
}

pub(super) fn page(title: &str, body: &str) -> Html<String> {
    let title = escape(title);
    Html(format!("<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content='width=device-width, initial-scale=1'><title>{title}</title><link rel=stylesheet href=/board.css><header><a href=/>Tend Team</a></header><main><h1>{title}</h1>{body}</main></html>"))
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
