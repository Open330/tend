//! The Fleet hubs this host accepts owner attestations from
//! (`docs/design/paired-device-provenance.md`): listed, added and removed
//! only by an authenticated operator of this host's own dashboard (the
//! dashboard token or an operator session). No Fleet operation, relay
//! request, IPC request or MCP tool changes them.
use super::server::AppState;
use crate::owner_attestation::{self as oa, TrustedHub, TrustedHubs};
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{delete, get},
    Router,
};
use serde::Deserialize;
use serde_json::json;

/// One writer at a time for the file.
static WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// Mounted inside the operator write layer.
pub(in crate::dashboard) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/fleet/trusted-hubs",
            get(list).post(add).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/fleet/trusted-hubs/{node}", delete(remove))
}

fn paths(state: &AppState) -> Result<&oa::TrustPaths, Box<Response>> {
    state.owner_trust.as_deref().ok_or_else(|| {
        Box::new(refuse(
            StatusCode::NOT_FOUND,
            "this dashboard does not keep Fleet hub trust",
        ))
    })
}

fn view(hubs: &TrustedHubs) -> serde_json::Value {
    json!(hubs
        .hubs
        .iter()
        .map(|hub| json!({
            "node_id": hub.node_id,
            "label": hub.label,
            "fingerprint": oa::fingerprint(&hub.public_key),
            "added_at": hub.added_at,
        }))
        .collect::<Vec<_>>())
}

async fn list(State(state): State<AppState>) -> Response {
    let paths = match paths(&state) {
        Ok(paths) => paths,
        Err(response) => return *response,
    };
    match TrustedHubs::load(&paths.trusted_hubs) {
        Ok(hubs) => {
            let own = std::fs::read_to_string(paths.hub_public_key())
                .ok()
                .map(|key| key.trim().to_owned());
            let node = crate::fleet::load_or_create_node_id(&paths.node_id).ok();
            Json(json!({
                "hubs": view(&hubs),
                "this_hub": own.map(|key| json!({
                    "node_id": node,
                    "public_key": key,
                    "fingerprint": oa::fingerprint(&key),
                })),
            }))
            .into_response()
        }
        Err(error) => refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("the trusted hubs file is unreadable: {error}"),
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddHub {
    node_id: String,
    public_key: String,
    /// The fingerprint the person read on the hub, typed back: a pasted key
    /// that is not the one they meant is refused.
    fingerprint: String,
    #[serde(default)]
    label: Option<String>,
}

async fn add(State(state): State<AppState>, Json(body): Json<AddHub>) -> Response {
    let paths = match paths(&state) {
        Ok(paths) => paths,
        Err(response) => return *response,
    };
    let Ok(node) = crate::fleet::NodeId::parse(body.node_id.trim()) else {
        return refuse(StatusCode::BAD_REQUEST, "node_id is not a Fleet node id");
    };
    let key = body.public_key.trim().to_owned();
    if !oa::valid_public_key(&key) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "public_key is not a P-256 public key",
        );
    }
    if !body
        .fingerprint
        .trim()
        .eq_ignore_ascii_case(&oa::fingerprint(&key))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "the fingerprint does not match that key",
        );
    }
    if crate::fleet::load_or_create_node_id(&paths.node_id).is_ok_and(|own| own == node) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "this host already trusts its own dashboard",
        );
    }
    let label: String = body
        .label
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let _write = WRITE.lock().await;
    let mut hubs = match TrustedHubs::load(&paths.trusted_hubs) {
        Ok(hubs) => hubs,
        Err(error) => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("the trusted hubs file is unreadable: {error}"),
            )
        }
    };
    hubs.hubs.retain(|hub| hub.node_id != node);
    hubs.hubs.push(TrustedHub {
        node_id: node.clone(),
        public_key: key.clone(),
        label: if label.trim().is_empty() {
            node.to_string()
        } else {
            label.trim().to_owned()
        },
        added_at: time::OffsetDateTime::now_utc().unix_timestamp(),
    });
    if let Err(error) = hubs.save(&paths.trusted_hubs) {
        return refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("could not write the trusted hubs file: {error}"),
        );
    }
    super::decisions::audit(
        state.decision_audit.as_ref(),
        json!({
            "action": "fleet_hub_trusted",
            "node_id": node,
            "fingerprint": oa::fingerprint(&key),
        }),
    )
    .await;
    (StatusCode::CREATED, Json(json!({ "hubs": view(&hubs) }))).into_response()
}

async fn remove(State(state): State<AppState>, Path(node): Path<String>) -> Response {
    let paths = match paths(&state) {
        Ok(paths) => paths,
        Err(response) => return *response,
    };
    let _write = WRITE.lock().await;
    let mut hubs = match TrustedHubs::load(&paths.trusted_hubs) {
        Ok(hubs) => hubs,
        Err(error) => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("the trusted hubs file is unreadable: {error}"),
            )
        }
    };
    let before = hubs.hubs.len();
    hubs.hubs.retain(|hub| hub.node_id.as_str() != node.trim());
    if hubs.hubs.len() == before {
        return refuse(StatusCode::NOT_FOUND, "no such trusted hub");
    }
    if let Err(error) = hubs.save(&paths.trusted_hubs) {
        return refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("could not write the trusted hubs file: {error}"),
        );
    }
    super::decisions::audit(
        state.decision_audit.as_ref(),
        json!({ "action": "fleet_hub_untrusted", "node_id": node.trim() }),
    )
    .await;
    Json(json!({ "hubs": view(&hubs) })).into_response()
}

#[cfg(test)]
mod tests {
    use crate::dashboard::server::{router, AppState};
    use crate::dashboard::DashboardConfig;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use serde_json::{json, Value};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt as _;

    const TOKEN: &str = "operator-token-for-trusted-hubs";

    async fn call(
        app: &axum::Router,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(bearer) = bearer {
            request = request.header("authorization", format!("Bearer {bearer}"));
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn only_an_operator_changes_trust_and_the_fingerprint_must_match() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            crate::owner_attestation::TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
        let mut cfg = DashboardConfig::loopback_default();
        cfg.token = Some(TOKEN.to_owned());
        let mut state = AppState::new(
            crate::state::Store::shared(),
            Arc::new(cfg),
            Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
                60,
            ))),
            crate::session::PtySessionBackend::shared(),
        );
        state.owner_trust = Some(Arc::new(paths.clone()));
        let app = router(state);
        let hub = crate::owner_attestation::HubKey::from_seed(5);
        let node = crate::fleet::NodeId::generate();
        let add = |fingerprint: String| json!({"node_id": node, "public_key": hub.public_key(), "fingerprint": fingerprint, "label": "mini"});
        let good = crate::owner_attestation::fingerprint(&hub.public_key());
        // No credential, or a wrong one: nothing changes.
        for bearer in [None, Some("tdv_not_an_operator")] {
            let (status, _) = call(
                &app,
                "POST",
                "/api/fleet/trusted-hubs",
                bearer,
                Some(add(good.clone())),
            )
            .await;
            assert!(
                status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
                "{status}"
            );
        }
        let (status, out) = call(
            &app,
            "POST",
            "/api/fleet/trusted-hubs",
            Some(TOKEN),
            Some(add("0000-0000-0000-0000".into())),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
        assert!(
            crate::owner_attestation::TrustedHubs::load(&paths.trusted_hubs)
                .unwrap()
                .hubs
                .is_empty()
        );

        let (status, out) = call(
            &app,
            "POST",
            "/api/fleet/trusted-hubs",
            Some(TOKEN),
            Some(add(good.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{out}");
        assert_eq!(out["hubs"][0]["fingerprint"], good.as_str());
        let trusted = crate::owner_attestation::TrustedHubs::load(&paths.trusted_hubs).unwrap();
        assert_eq!(trusted.find(&node).unwrap().public_key, hub.public_key());

        let (status, _) = call(
            &app,
            "DELETE",
            &format!("/api/fleet/trusted-hubs/{node}"),
            Some(TOKEN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            crate::owner_attestation::TrustedHubs::load(&paths.trusted_hubs)
                .unwrap()
                .hubs
                .is_empty()
        );
    }
}
