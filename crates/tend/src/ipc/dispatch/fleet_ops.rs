//! Fleet snapshots, commands and remote reply waits.

#![allow(clippy::wildcard_imports)] // the arms name the IPC module's items as `dispatch.rs` does

use super::*;

pub(super) async fn handle(
    ctx: &ServerCtx,
    conn: &mut Conn,
    turn: &mut Turn,
    body: RequestBody,
) -> Result<Flow, RuntimeError> {
    let fleet = &ctx.fleet;
    let reader = &mut conn.reader;
    let stopping = &mut conn.stopping;
    let kind = &mut turn.kind;
    let response = match body {
        RequestBody::FleetSnapshot { selector, hosts } => {
            *kind = "fleet_snapshot";
            fleet_snapshot(fleet.as_ref(), selector.as_deref(), hosts.as_deref()).await
        }
        RequestBody::FleetCommand { host, operation } => {
            *kind = "fleet_command";
            let invalid = match &operation {
                FleetOperation::CollaborationSend { request, .. } => {
                    request.validate_fleet_contract().err()
                }
                // A person's decision on a result, taken only through the
                // dashboard's operator-authenticated, audited path: over
                // this socket an agent could accept its own work elsewhere.
                FleetOperation::ReviewEvidenceDiff { .. } => Some(
                    "open review evidence through the dedicated review evidence request".into(),
                ),
                FleetOperation::TaskFinish { .. } => {
                    Some("finish tasks through the dedicated task_finish request".into())
                }
                FleetOperation::ReviewDispose { .. }
                | FleetOperation::ReviewSubmissionCheck { .. }
                | FleetOperation::StartRecovery { .. }
                | FleetOperation::DecisionAnswer { .. }
                | FleetOperation::DecisionApprovalAttested { .. } => Some(
                    "review decisions over Fleet are taken from the dashboard's Needs you page"
                        .into(),
                ),
                // Likewise a person's Keep or Close all on another host's
                // questions: over this socket an agent could close them.
                FleetOperation::DecisionKeep { .. }
                | FleetOperation::DecisionCloseUnanswerable { .. }
                | FleetOperation::DecisionOutside { .. }
                | FleetOperation::PersonCleanupAttested { .. }
                | FleetOperation::DecisionOlder { .. } => Some(
                    "Keep and Close all over Fleet are taken from the dashboard's Needs you page"
                        .into(),
                ),
                _ => None,
            };
            if let Some(error) = invalid {
                Response::err(error)
            } else {
                match fleet {
                    Some(fleet) => match fleet
                        .execute(host, operation, Duration::from_secs(20))
                        .await
                    {
                        Ok(result) => Response::with_fleet_result(result),
                        Err(error) => Response::err(error),
                    },
                    None => Response::err("fleet is not enabled in tendd"),
                }
            }
        }
        RequestBody::FleetWaitReply {
            host,
            pane,
            request_id,
            timeout_secs,
            after_update,
        } => {
            *kind = "fleet_wait_reply";
            let response = async {
                match fleet {
                    Some(fleet) => match fleet
                        .wait_for_reply(
                            host,
                            pane,
                            request_id,
                            Duration::from_secs(timeout_secs.clamp(1, MAX_COLLABORATION_WAIT_SECS)),
                            after_update,
                        )
                        .await
                    {
                        Ok(Some(request)) => Response::with_collaboration_request(request),
                        Ok(None) => Response::ok(),
                        Err(error) => Response::err(error),
                    },
                    None => Response::err("fleet is not enabled in tendd"),
                }
            };
            // A disconnected waiter must release its shared subscription promptly.
            tokio::select! {
                response = response => response,
                _ = reader.fill_buf() => return Ok(Flow::Close),
                _ = stopping.wait_for(|value| *value) => return Ok(Flow::Close),
            }
        }
        other => unreachable!("dispatch routed {other:?} to fleet_ops"),
    };
    Ok(Flow::Respond(response))
}

/// The selected Fleet, optionally only `hosts`, with each host's content
/// stamp (`fleet_host_revisions_v1`).
async fn fleet_snapshot(
    fleet: Option<&FleetRuntime>,
    selector: Option<&str>,
    hosts: Option<&[String]>,
) -> Response {
    let Some(fleet) = fleet else {
        return Response::err("fleet is not enabled in tendd");
    };
    match selector.map(str::parse::<LabelSelector>).transpose() {
        Ok(selector) => {
            let (snapshot, revisions) = fleet
                .store
                .snapshot_with_revisions(selector.as_ref(), hosts)
                .await;
            let mut response = Response::with_fleet(snapshot);
            response.fleet_revisions = Some(revisions);
            response
        }
        Err(error) => Response::err(format!("invalid label selector: {error}")),
    }
}
