//! `person_cleanup_attested_v1`: a person's Seen or "waiting outside Tend" on
//! a card this host holds, signed by the Fleet hub that authenticated them
//! (`docs/design/fleet-person-cleanup.md`).
//!
//! A relay over `ssh -T` cannot show that a person is behind it, so the plain
//! requests refuse it on macOS. Here the hub's signature is the proof, and it
//! covers one card, one action and one use. Nothing else a person may do is
//! reachable this way.
use super::{Conn, ServerCtx, Turn};
use crate::collaboration::CollaborationOrigin;
use crate::collaboration_audit::{
    CollaborationAuditContext, CollaborationAuditOperation, FleetAttested, FleetVia,
};
use crate::ipc::config::collaboration_audit_entry;
use crate::ipc::protocol::Response;
use crate::owner_attestation::person::{logged, PersonAction, PersonClaims};
use crate::owner_attestation::{Attestation, REFUSED};

pub(super) async fn apply(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    origin: CollaborationOrigin,
    action: &str,
    attestation: &Attestation,
) -> Response {
    turn.kind = "person_cleanup_attested";
    let (claims, action) = match verified(ctx, &origin, action, attestation) {
        Ok(verified) => verified,
        Err(refused) => {
            // One line per request, as for a refused follow-up or approval,
            // in fixed words: the message may quote the attestation.
            tracing::warn!(
                request = "person_cleanup",
                caller_pid = ?conn.collaboration_actor.caller_pid,
                reason = logged(&refused),
                "owner attestation refused"
            );
            return Response::err(refused);
        }
    };
    // The audit names the pane that carried it, as for an approval.
    conn.collaboration_actor.observe_pane(&ctx.backends).await;
    let device = claims.from_device();
    let (operation, surface, response) = match &action {
        PersonAction::Seen {
            request_id,
            surface,
        } => {
            let marked = ctx
                .collaboration
                .mark_seen_as(request_id, surface, Some(claims.actor.clone()), device)
                .await;
            let response = match marked {
                Ok(seen) => Response {
                    decision_seen: Some(Box::new(seen)),
                    ..Response::ok()
                },
                Err(error) => Response::err(error.to_string()),
            };
            (
                CollaborationAuditOperation::DecisionSeen,
                surface.as_str(),
                response,
            )
        }
        PersonAction::Outside {
            request_id,
            generation,
            waiting,
        } => {
            let set = ctx
                .collaboration
                .set_waiting_outside_as(request_id, *generation, waiting.clone(), device)
                .await;
            let response = match set {
                Ok(()) => Response::ok(),
                Err(error) => Response::err(error.to_string()),
            };
            let surface = if device { "ios" } else { "web" };
            (
                CollaborationAuditOperation::DecisionOutside,
                surface,
                response,
            )
        }
    };
    let mut context = CollaborationAuditContext::new(operation, origin);
    context.request_id = Some(action.request_id().to_owned());
    context.via_fleet = Some(FleetVia {
        controller: claims.issuer_label.clone(),
        actor: claims.actor.clone(),
        surface: surface.to_owned(),
        device,
    });
    context.attested = Some(FleetAttested {
        hub_node: claims.issuer_node,
        attestation_id: claims.jti,
        credential: claims.credential,
        device_id: claims.device_id,
    });
    turn.pending_audit = Some(collaboration_audit_entry(
        &conn.collaboration_actor,
        context,
        &response,
    ));
    response
}

/// The claims and the action, once the hub, signature, window, action and
/// single use all hold.
#[cfg(feature = "dashboard")]
fn verified(
    ctx: &ServerCtx,
    origin: &CollaborationOrigin,
    action: &str,
    attestation: &Attestation,
) -> Result<(PersonClaims, PersonAction), String> {
    if !origin.console {
        return Err(format!(
            "{REFUSED}only the operator console sends an attested command"
        ));
    }
    let Some(paths) = ctx.owner_trust.as_deref() else {
        return Err(format!(
            "{REFUSED}this daemon does not verify owner attestations"
        ));
    };
    let now = time::OffsetDateTime::now_utc();
    let claims = crate::owner_attestation::verify_person(attestation, paths, now)?;
    let action = crate::owner_attestation::person::check(&claims, action)?;
    ctx.spent_attestations.spend(&claims, now)?;
    Ok((claims, action))
}

#[cfg(not(feature = "dashboard"))]
fn verified(
    _: &ServerCtx,
    _: &CollaborationOrigin,
    _: &str,
    _: &Attestation,
) -> Result<(PersonClaims, PersonAction), String> {
    Err(format!(
        "{REFUSED}this daemon was built without verification"
    ))
}
