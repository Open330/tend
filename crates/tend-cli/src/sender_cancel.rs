//! `tend msg cancel` and `tend_update_request(action=cancel)`: the sender
//! takes back its own request, here or on the Fleet host it was sent to.
use tend::collaboration::sender_cancel::{SenderCancel, SENDER_CANCEL_CAPABILITY};
use tend::collaboration::{CollaborationReadView, CollaborationRequest};
use tend::ipc::{Client, CollaborationOrigin};

/// Cancel `request_id` for `origin`. `host` names the Fleet host that holds
/// it, `duplicate_of` the sender's other request it repeats.
pub(crate) async fn cancel(
    client: &Client,
    origin: &CollaborationOrigin,
    host: Option<&str>,
    request_id: &str,
    duplicate_of: Option<&str>,
    view: CollaborationReadView,
) -> Result<CollaborationRequest, String> {
    let mut sender = SenderCancel {
        duplicate_of: duplicate_of.map(str::to_owned),
        ..SenderCancel::default()
    };
    let Some(host) = host else {
        return if sender.duplicate_of.is_some() {
            client
                .collaboration_cancel_by_sender(origin, request_id, &sender)
                .await
        } else {
            client
                .collaboration_cancel_view(origin, request_id, view)
                .await
        }
        .map_err(|error| error.to_string());
    };
    let hello = client
        .hello(std::time::Duration::from_secs(5))
        .await
        .map_err(|error| error.to_string())?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == SENDER_CANCEL_CAPABILITY)
    {
        return Err(
            "this host's tendd cannot cancel a request on another host; upgrade and restart it. Nothing was cancelled"
                .into(),
        );
    }
    let snapshot = client
        .fleet_snapshot(None)
        .await
        .map_err(|error| format!("could not read Fleet status: {error}"))?;
    sender.source_node_id = source_node(&snapshot.hosts, host)?;
    // The same identity `tend_call_peer(host=…)` recorded as the initiator.
    // Unknown is not "a person": the host would refuse it, with a wrong reason.
    if !origin.console {
        sender.initiator_session = Some(
            client
                .collaboration_context(origin)
                .await
                .map_err(|error| {
                    format!(
                        "could not tell which session is asking: {error}. Nothing was cancelled"
                    )
                })?
                .current
                .agent_session_id,
        );
    }
    client
        .fleet_execute(
            host,
            &tend::FleetOperation::CollaborationCancel {
                request_id: request_id.to_owned(),
                sender,
            },
        )
        .await
        .map_err(|error| error.to_string())?
        .collaboration_request
        .map(|request| *request)
        .ok_or_else(|| "the host returned no request; read it before trying again".to_owned())
}

/// This host's node, which the request on `host` was sent from.
fn source_node(
    hosts: &[tend::FleetHostSnapshot],
    host: &str,
) -> Result<Option<tend::fleet::NodeId>, String> {
    let Some(target) = hosts.iter().find(|h| h.alias == host) else {
        return Err(format!("Fleet host '{host}' is not known"));
    };
    if target.local {
        return Err("that is this host; cancel without naming a host".into());
    }
    hosts
        .iter()
        .find(|h| h.local)
        .and_then(|h| h.node_id.clone())
        .map(Some)
        .ok_or_else(|| "this host's Fleet node id is unknown. Nothing was cancelled".into())
}
