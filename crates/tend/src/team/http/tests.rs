use axum::body::Body;
use axum::http::{header, Method, Request};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

use super::*;
use crate::dashboard::oidc::testing::{provider, signed_token};
use crate::team::{membership, share};

const HOST: &str = "team.example.com";
const ORIGIN: &str = "https://team.example.com";

fn request(method: Method, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
}

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.unwrap()
}

async fn body(response: Response) -> String {
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

fn cookie(response: &Response, name: &str) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .into()
}

async fn sign_in(app: &Router, issuer: &MockServer, subject: &str, email: &str) -> String {
    let begin = send(
        app,
        request(Method::GET, "/auth/login")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(begin.status(), StatusCode::SEE_OTHER);
    let redirect = url::Url::parse(begin.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let args: std::collections::HashMap<_, _> = redirect.query_pairs().into_owned().collect();
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let id_token = signed_token(&json!({
        "iss": issuer.uri(), "sub": subject, "aud": "team-client", "nonce": args["nonce"],
        "iat": now, "exp": now + 300, "email": email, "email_verified": true,
    }));
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "fixture-access-token", "token_type": "Bearer", "id_token": id_token,
        })))
        .up_to_n_times(1)
        .mount(issuer)
        .await;
    let callback = send(
        app,
        request(
            Method::GET,
            &format!("/auth/callback?code=fixture&state={}", args["state"]),
        )
        .header(header::COOKIE, cookie(&begin, "__Host-tend-team-login"))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(callback.status(), StatusCode::SEE_OTHER);
    assert_eq!(callback.headers()[header::REFERRER_POLICY], "no-referrer");
    cookie(&callback, "__Host-tend-team")
}

async fn form(app: &Router, path: &str, session: &str, fields: &str) -> Response {
    send(
        app,
        request(Method::POST, path)
            .header(header::COOKIE, session)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(fields.to_owned()))
            .unwrap(),
    )
    .await
}

fn secret(html: &str, prefix: &str) -> String {
    let start = html.find(prefix).unwrap();
    let end = html[start..].find('<').unwrap() + start;
    html[start..end].to_owned()
}

async fn publish(app: &Router, board: &str, token: &str, work: &Value) -> Response {
    send(
        app,
        request(Method::POST, &format!("/api/cli{board}/work"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(work.to_string()))
            .unwrap(),
    )
    .await
}

async fn assert_browser_boundaries(app: &Router, path: &str, owner: &str, viewer: &str) {
    let wrong_origin = send(
        app,
        request(Method::POST, &format!("{path}/tokens"))
            .header(header::COOKIE, owner)
            .header(header::ORIGIN, "https://dashboard.example.com")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);
    let operator_cookie = send(
        app,
        request(Method::GET, path)
            .header(header::COOKIE, "__Host-tend-op=operator")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(operator_cookie.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        form(app, &format!("{path}/tokens"), viewer, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn invitation_publication_and_revocation_cross_the_team_listener() {
    let issuer = provider().await;
    let state = AppState {
        auth: Arc::new(auth::Auth::new(ORIGIN, &issuer.uri(), "team-client", None).unwrap()),
        db: Arc::new(Mutex::new(
            super::super::open(Path::new(":memory:")).unwrap(),
        )),
        origin: ORIGIN.into(),
        owner_subject: "owner".into(),
    };
    let app = router(state.clone());
    let home = send(&app, request(Method::GET, "/").body(Body::empty()).unwrap()).await;
    assert_eq!(home.headers()[header::REFERRER_POLICY], "same-origin");
    let owner = sign_in(&app, &issuer, "owner", "owner@example.com").await;
    let viewer = sign_in(&app, &issuer, "viewer", "viewer@example.com").await;
    assert_eq!(
        form(&app, "/workspaces", &viewer, "name=Denied")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let created = form(&app, "/workspaces", &owner, "name=Example+team").await;
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    let path = created.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let view = || {
        request(Method::GET, &path)
            .header(header::COOKIE, &viewer)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&app, view()).await.status(), StatusCode::FORBIDDEN);

    let invited = form(
        &app,
        &format!("{path}/invitations"),
        &owner,
        "email=viewer%40example.com&role=viewer",
    )
    .await;
    assert_eq!(invited.status(), StatusCode::OK);
    let key = secret(&body(invited).await, "tinv_");
    assert_eq!(
        form(&app, "/invitations/accept", &viewer, &format!("key={key}"))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );

    assert_browser_boundaries(&app, &path, &owner, &viewer).await;

    let credential_page = form(&app, &format!("{path}/tokens"), &owner, "").await;
    assert_eq!(credential_page.status(), StatusCode::OK);
    let html = body(credential_page).await;
    let token = secret(&html, "tend_team_");
    let (_, token_id) = html.split_once("Token ID <code>").unwrap();
    let token_id = token_id.split('<').next().unwrap();
    let work = json!({"work": {
        "source": {"instance_id": Uuid::new_v4(), "workspace_id": "local", "work_id": "ENG-1", "created_at": "2026-11-23T01:00:00Z"},
        "fields": {"title": "Review <design>", "goal": "Ready for review", "local_stage": "queued"}
    }});
    let first = publish(&app, &path, &token, &work).await;
    assert_eq!(first.status(), StatusCode::OK);
    let retry = publish(&app, &path, &token, &work).await;
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(body(first).await, body(retry).await);
    assert!(body(send(&app, view()).await)
        .await
        .contains("Review &lt;design&gt;"));
    assert_eq!(
        form(
            &app,
            &format!("{path}/tokens/revoke"),
            &owner,
            &format!("id={token_id}")
        )
        .await
        .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        publish(&app, &path, &token, &work).await.status(),
        StatusCode::FORBIDDEN
    );

    let workspace = path.split('/').next_back().unwrap().to_owned();
    state
        .db(move |conn| {
            let owner = membership::sign_in(
                conn,
                &membership::OidcIdentity {
                    issuer: &issuer.uri(),
                    subject: "owner",
                    email: None,
                },
                OffsetDateTime::now_utc(),
            )?;
            assert_eq!(share::list(conn, &workspace, &owner)?.len(), 1);
            Ok(())
        })
        .await
        .unwrap();
}

async fn team_get(app: &Router, route: &str, session: &str) -> Response {
    send(
        app,
        request(Method::GET, route)
            .header(header::COOKIE, session)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // The pilot acceptance test deliberately runs one complete workflow.
async fn team_handoff_and_review_survive_without_local_tend() {
    let issuer = provider().await;
    let state = AppState {
        auth: Arc::new(auth::Auth::new(ORIGIN, &issuer.uri(), "team-client", None).unwrap()),
        db: Arc::new(Mutex::new(
            super::super::open(Path::new(":memory:")).unwrap(),
        )),
        origin: ORIGIN.into(),
        owner_subject: "owner".into(),
    };
    let app = router(state.clone());
    let owner = sign_in(&app, &issuer, "owner", "owner@example.com").await;
    let reviewer = sign_in(&app, &issuer, "reviewer", "reviewer@example.com").await;
    let created = form(&app, "/workspaces", &owner, "name=Pilot").await;
    let path = created.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let invitation = form(
        &app,
        &format!("{path}/invitations"),
        &owner,
        "email=reviewer%40example.com&role=member",
    )
    .await;
    assert_eq!(invitation.status(), StatusCode::OK);
    let key = secret(&body(invitation).await, "tinv_");
    assert_eq!(
        form(
            &app,
            "/invitations/accept",
            &reviewer,
            &format!("key={key}")
        )
        .await
        .status(),
        StatusCode::SEE_OTHER
    );
    let reviewer_id = auth::session(
        &[(header::COOKIE, reviewer.parse().unwrap())]
            .into_iter()
            .collect(),
        &state,
    )
    .unwrap()
    .user_id;
    let backup_reviewer = sign_in(&app, &issuer, "backup", "backup@example.com").await;
    let invitation = form(
        &app,
        &format!("{path}/invitations"),
        &owner,
        "email=backup%40example.com&role=member",
    )
    .await;
    let key = secret(&body(invitation).await, "tinv_");
    assert_eq!(
        form(
            &app,
            "/invitations/accept",
            &backup_reviewer,
            &format!("key={key}")
        )
        .await
        .status(),
        StatusCode::SEE_OTHER
    );
    let backup_id = auth::session(
        &[(header::COOKIE, backup_reviewer.parse().unwrap())]
            .into_iter()
            .collect(),
        &state,
    )
    .unwrap()
    .user_id;

    let token_page = form(&app, &format!("{path}/tokens"), &owner, "").await;
    let bearer = secret(&body(token_page).await, "tend_team_");
    let published_work = json!({"work": {
        "source": {"instance_id": Uuid::new_v4(), "workspace_id": "local", "work_id": "ENG-2", "created_at": "2026-11-23T01:00:00Z"},
        "fields": {"title":"Pilot Work","goal":"Handoff","local_stage":"in_progress"}
    }});
    let published = publish(&app, &path, &bearer, &published_work).await;
    assert_eq!(published.status(), StatusCode::OK);
    let id = serde_json::from_str::<Value>(&body(published).await).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let work = format!("{path}/work/{id}");

    let edit = format!(
        "revision=0&title=Pilot+Work&goal=Handoff&assignee={reviewer_id}&run_state=completed"
    );
    assert_eq!(
        form(&app, &work, &owner, &edit).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        form(&app, &work, &owner, &edit).await.status(),
        StatusCode::CONFLICT
    );
    let work_page = body(team_get(&app, &work, &owner).await).await;
    assert!(work_page.contains("Assignee reviewer@example.com"));
    assert!(work_page.contains("Run completed"));

    let first_id = Uuid::new_v4();
    let review_url = format!("{work}/reviews");
    let first =
        format!("id={first_id}&reviewer={reviewer_id}&summary=Proof+for+review&evidence=Evidence");
    assert_eq!(
        form(&app, &review_url, &owner, &first).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        form(&app, &review_url, &owner, &first).await.status(),
        StatusCode::SEE_OTHER
    );
    let pending_path = format!("{path}/inbox");
    assert!(body(team_get(&app, &pending_path, &reviewer).await)
        .await
        .contains("Proof for review"));
    let decide_path = format!("{path}/reviews/{first_id}/decide");
    assert_eq!(
        form(
            &app,
            &decide_path,
            &owner,
            "decision=approved&reason=Not+assigned"
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let left = form(
        &app,
        &decide_path,
        &reviewer,
        "decision=approved&reason=Good",
    );
    let right = form(
        &app,
        &decide_path,
        &reviewer,
        "decision=changes_requested&reason=Needs+work",
    );
    let (left, right) = tokio::join!(left, right);
    let outcomes = [left.status(), right.status()];
    assert!(outcomes.contains(&StatusCode::SEE_OTHER));
    assert!(outcomes.contains(&StatusCode::CONFLICT));
    assert!(!body(team_get(&app, &pending_path, &reviewer).await)
        .await
        .contains("Proof for review"));

    let replacement = Uuid::new_v4();
    let second =
        format!("id={replacement}&reviewer={reviewer_id}&summary=Updated+result&evidence=");
    assert_eq!(
        form(&app, &review_url, &owner, &second).await.status(),
        StatusCode::SEE_OTHER
    );
    let removal = format!("{path}/members/{reviewer_id}/remove");
    assert_eq!(
        form(&app, &removal, &owner, "").await.status(),
        StatusCode::SEE_OTHER
    );
    let second_decide = format!("{path}/reviews/{replacement}/decide");
    assert_eq!(
        form(
            &app,
            &second_decide,
            &reviewer,
            "decision=approved&reason=Removed"
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let reassign = format!("{path}/reviews/{replacement}/reassign");
    assert_eq!(
        form(&app, &reassign, &owner, &format!("reviewer={backup_id}"))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        form(
            &app,
            &second_decide,
            &backup_reviewer,
            "decision=approved&reason=Ready"
        )
        .await
        .status(),
        StatusCode::SEE_OTHER
    );
    let detail = body(team_get(&app, &work, &owner).await).await;
    assert!(detail.contains("Approved"));
    assert!(detail.contains("Local stage in_progress"));
    assert!(detail.contains("Ready"));
    let receipt = send(
        &app,
        request(Method::GET, &format!("/api/cli{review_url}"))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(receipt.status(), StatusCode::OK);
    let records: Vec<crate::team::review::WorkReview> =
        serde_json::from_str(&body(receipt).await).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].decided_by.as_deref(), Some(backup_id.as_str()));
}
