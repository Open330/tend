use super::*;
use crate::dashboard::external_work::renew::eligible;

fn uri(receipt: &Value) -> String {
    format!(
        "/api/external/outbound/{}/renew",
        receipt["outbound_id"].as_str().unwrap()
    )
}

#[tokio::test]
async fn renewal_shares_one_successor_but_always_requires_a_fresh_decision() {
    let env = env().await;
    let (pid, token) = env.participant("dots");
    let old = env.engage(&pid, "node-local", WORK, InputLevel::Excerpts);
    let (_, first) = env.assign(&old.id, json!([])).await;
    let (_, second) = env.assign(&old.id, json!([])).await;
    let path = uri(&first);
    let body = json!({});
    assert_eq!(env.post(&path, TOKEN, &body).await.0, StatusCode::CONFLICT);
    env.external.expire_engagement(&old.id, 7200);
    env.relay().process_approvals().await;
    let row = |receipt: &Value| {
        env.state
            .outbound
            .get(receipt["outbound_id"].as_str().unwrap())
            .unwrap()
            .unwrap()
    };
    assert!(eligible(&env.relay(), &row(&first)));
    assert!(!env.post(&path, &token, &body).await.0.is_success());
    assert!(!env.post(&path, "", &body).await.0.is_success());
    assert_eq!(env.external.engagements().len(), 1);
    super::standing::turn_on(&env, &pid, 5);
    let ((status, renewed), (other, retry)) =
        tokio::join!(env.post(&path, TOKEN, &body), env.post(&path, TOKEN, &body));
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(other, StatusCode::OK, "{retry}");
    assert_eq!(renewed["outbound_id"], retry["outbound_id"]);
    assert_ne!(renewed["outbound_id"], first["outbound_id"]);
    assert_ne!(renewed["engagement"], first["engagement"]);
    assert!(!eligible(&env.relay(), &row(&first)));
    env.relay().process_approvals().await;
    let proposal = row(&renewed);
    assert_eq!(proposal.state, State::AwaitingApproval);
    assert!(proposal.request_id.is_none());
    assert_ne!(
        proposal.approval_request_id,
        row(&first).approval_request_id
    );
    env.decide(
        proposal.approval_request_id.as_deref().unwrap(),
        ApprovalDecision::Approved,
    )
    .await;
    assert_eq!(row(&renewed).state, State::Sent);
    assert_eq!(row(&first).state, State::Expired);
    // The original stays expired, but names the one to follow.
    let status = |receipt: &Value| {
        format!(
            "/api/external/outbound/{}/status",
            receipt["outbound_id"].as_str().unwrap()
        )
    };
    let (_, original) = env.get(&status(&first), TOKEN).await;
    assert_eq!(original["state"], "expired", "{original}");
    assert_eq!(original["renewed_as"], renewed["outbound_id"], "{original}");
    for other in [&renewed, &second] {
        let (code, other) = env.get(&status(other), TOKEN).await;
        assert_eq!(code, StatusCode::OK, "{other}");
        assert!(other.get("renewed_as").is_none(), "{other}");
    }
    let (status, another) = env.post(&uri(&second), TOKEN, &body).await;
    assert_eq!(status, StatusCode::OK, "{another}");
    assert_eq!(another["engagement"], renewed["engagement"]);
    assert_eq!(another["state"], "awaiting_approval");
    assert_ne!(
        another["approval_request_id"],
        renewed["approval_request_id"]
    );
    assert_eq!(env.external.engagements().len(), 2);
    env.external
        .revoke_engagement(&proposal.engagement_id)
        .unwrap();
    assert_eq!(env.post(&path, TOKEN, &body).await.0, StatusCode::CONFLICT);
    assert_eq!(env.external.engagements().len(), 2);
}

#[tokio::test]
async fn renewal_excludes_declines_attachments_and_revocations() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let old = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let (_, declined) = env.assign(&old.id, json!([])).await;
    env.decide(
        declined["approval_request_id"].as_str().unwrap(),
        ApprovalDecision::Declined,
    )
    .await;
    let (_, file) = env
        .assign(
            &old.id,
            json!([{"kind":"repo","url":"https://example.com/repo"}]),
        )
        .await;
    let (_, text) = env.assign(&old.id, json!([])).await;
    env.external.expire_engagement(&old.id, 7200);
    env.relay().process_approvals().await;
    for receipt in [declined, file] {
        assert_eq!(
            env.post(&uri(&receipt), TOKEN, &json!({})).await.0,
            StatusCode::CONFLICT
        );
    }
    env.external.revoke_engagement(&old.id).unwrap();
    assert_eq!(
        env.post(&uri(&text), TOKEN, &json!({})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(env.external.engagements().len(), 1);
}

#[tokio::test]
async fn renewal_recovers_a_grant_without_a_card_and_honors_pending_revocation() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let old = env.engage(&pid, "node-local", WORK, InputLevel::Excerpts);
    let (_, text) = env.assign(&old.id, json!([])).await;
    let (_, other) = env.assign(&old.id, json!([])).await;
    env.external.expire_engagement(&old.id, 7200);
    env.relay().process_approvals().await;
    // A stop after the durable grant but before recording the new proposal.
    let (next, fresh) = env
        .external
        .renew_engagement(&old.id, "owner-cli")
        .unwrap()
        .unwrap();
    assert!(fresh);
    assert_eq!(next.actions, old.actions);
    assert_eq!(next.input_level, old.input_level);
    assert_eq!(next.storage_bytes, old.storage_bytes);
    assert_eq!(next.max_concurrent, old.max_concurrent);
    let (status, proposal) = env.post(&uri(&text), TOKEN, &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{proposal}");
    assert_eq!(proposal["engagement"], next.id);
    let _ = env.external.begin_revoke_participant(&pid);
    assert_eq!(
        env.post(&uri(&other), TOKEN, &json!({})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(env.external.engagements().len(), 2);
}
