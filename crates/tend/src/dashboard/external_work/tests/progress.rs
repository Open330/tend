use super::*;

#[tokio::test]
async fn outbound_progress_and_full_result_are_private_and_never_acknowledge() {
    let env = env().await;
    let (token, id, attempt) = claimed(&env).await;
    let list = "/api/external/outbound";
    let (_, before) = env.get(list, TOKEN).await;
    let row = &before["outbound"][0];
    assert_eq!(row["mailbox_status"], "claimed", "{before}");
    assert_eq!(row["reply_received"], false);
    let path = format!("{list}/{}/result", row["id"].as_str().unwrap());
    assert_eq!(env.get(&path, TOKEN).await.0, StatusCode::CONFLICT);
    let mut body = text_example(&id, &attempt);
    let secret = "private-result-<script>";
    body["summary"] = json!(secret);
    let (out, failed) = env.tool(&token, "ext_submit", body).await;
    assert!(!failed, "{out}");
    for bearer in [&token, &device_token(&env).await] {
        let (status, value) = env.get(&path, bearer).await;
        assert!(status.is_client_error(), "{status}");
        assert!(!value.to_string().contains(secret));
    }
    let (status, value) = env.get(&path, TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["request_id"], id);
    assert_eq!(value["untrusted"], true);
    assert!(value["body"].as_str().unwrap().contains(secret));
    let (_, after) = env.get(list, TOKEN).await;
    assert!(!after.to_string().contains(secret));
    let row = &after["outbound"][0];
    assert_eq!(row["reply_received"], true);
    assert_eq!(row["reply_read"], false);
    assert_eq!(row["mailbox_status"], "completed");
}

#[tokio::test]
async fn external_cli_approval_contract_records_the_exact_card_and_sends_once() {
    let env = env().await;
    let (pid, _) = env.participant("dots");
    let engagement = env.engage(&pid, "local", WORK, InputLevel::Excerpts);
    let (_, receipt) = env.assign(&engagement.id, json!([])).await;
    let id = receipt["outbound_id"].as_str().unwrap();
    let card = receipt["approval_request_id"].as_str().unwrap();
    assert!(crate::dashboard::is_external_approval_card(id, card));
    let (_, queue) = env.get("/api/decisions?limit=500", TOKEN).await;
    let host = &queue["hosts"][0];
    assert_eq!(host["local"], true, "{queue}");
    assert_eq!(host["control"], true, "{queue}");
    let item = &host["queue"]["items"][0];
    assert_eq!(item["request_id"], card, "{item}");
    assert_eq!(item["kind"], "human_request");
    assert_eq!(item["action"], "approval");
    assert_eq!(item["group"], "external");
    assert_eq!(item["external"], true);
    assert_eq!(item["from_session_id"], OUTBOUND_SESSION);
    assert!(item["unanswerable"].is_null());
    assert_eq!(item["work_id"], WORK);
    assert_eq!(item["workspace_id"], WS);
    assert_eq!(item["generation"], 0);
    assert!(!item["body"].as_str().unwrap().is_empty());
    let submission = uuid::Uuid::new_v4().to_string();
    let input = json!({"answer":"Approved.", "approval":"approved", "generation":0,"submission":submission});
    let path = format!("/api/decisions/requests/{card}");
    for _ in 0..2 {
        let (status, response) = env.post(&path, TOKEN, &input).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["request_id"], card);
        assert_eq!(response["receipt"]["state"], "recorded");
        assert_eq!(response["receipt"]["submission"], submission);
        env.relay().process_approvals().await;
    }
    let (_, rows) = env.get("/api/external/outbound", TOKEN).await;
    assert_eq!(rows["outbound"].as_array().unwrap().len(), 1);
    assert_eq!(rows["outbound"][0]["state"], "sent");
    assert_eq!(env.relay().open_assignments(&engagement.id).await, Ok(1));
}
