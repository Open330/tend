//! `trusted_hubs_local_v1`: list, add and remove the Fleet hubs this host
//! trusts, without a dashboard (`tend fleet trust-hub`). Local only: no
//! Fleet operation, relay request or MCP tool reaches these.
//!
//! A change is refused for a caller under an agent (the same check Fleet
//! decisions use) and needs the one-time enrolment code the person read
//! from this host's private file (`trust_enrolment`); the code is never in
//! a response or a log.

#![allow(clippy::wildcard_imports)] // the arms name the IPC module's items as `dispatch.rs` does

use super::*;

pub(super) async fn handle(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    turn.kind = match &body {
        RequestBody::TrustedHubsList => "trusted_hubs_list",
        RequestBody::TrustedHubAdd { .. } => "trusted_hub_add",
        _ => "trusted_hub_remove",
    };
    Ok(Flow::Respond(Box::pin(respond(ctx, conn, body)).await))
}

#[cfg(not(feature = "dashboard"))]
#[allow(clippy::unused_async)] // the same shape as the dashboard build's
async fn respond(_ctx: &ServerCtx, _conn: &mut Conn, _body: RequestBody) -> Response {
    Response::err("this tendd was built without Fleet hub trust")
}

#[cfg(feature = "dashboard")]
async fn respond(ctx: &ServerCtx, conn: &mut Conn, body: RequestBody) -> Response {
    use crate::trust_enrolment as enrol;
    let Some(paths) = ctx.owner_trust.clone() else {
        return Response::err("this tendd does not keep Fleet hub trust");
    };
    let code_path = enrol::code_path(&paths);
    let listing = |hubs: &crate::owner_attestation::TrustedHubs| Response {
        trusted_hubs: Some(serde_json::json!({
            "hubs": enrol::view(hubs),
            "code_path": code_path.display().to_string(),
        })),
        ..Response::ok()
    };
    if matches!(body, RequestBody::TrustedHubsList) {
        return match crate::owner_attestation::TrustedHubs::load(&paths.trusted_hubs) {
            Ok(hubs) => listing(&hubs),
            Err(error) => Response::err(format!("the trusted hubs file is unreadable: {error}")),
        };
    }
    if let Some(refused) = Box::pin(super::decisions::refuse_agent_caller(
        ctx,
        conn,
        "only the person trusts or removes a Fleet hub",
    ))
    .await
    {
        return Response::err(refused);
    }
    let result = match body {
        RequestBody::TrustedHubAdd {
            node_id,
            public_key,
            fingerprint,
            label,
            replace,
            code,
        } => {
            enrol::add(
                &paths,
                enrol::AddHub {
                    node_id,
                    public_key,
                    fingerprint,
                    label,
                    replace,
                },
                enrol::Authority::Code(&code.0),
            )
            .await
        }
        RequestBody::TrustedHubRemove { node_id, code } => {
            enrol::remove(&paths, &node_id, enrol::Authority::Code(&code.0)).await
        }
        _ => return Response::err("not a trusted hub request"),
    };
    match result {
        Ok(change) => {
            let mut audit = change.audit;
            audit["caller_pid"] = serde_json::json!(conn.collaboration_actor.caller_pid);
            if !crate::dashboard::try_audit(Some(&enrol::audit_path(&paths)), audit).await {
                tracing::warn!("trusted hub change committed but its audit line was not written");
            }
            listing(&change.hubs)
        }
        Err(error) => Response::err(error.message),
    }
}
