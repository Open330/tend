//! One operator decision for one frozen outbound card, on the local host only.
use super::{call, closed_because, delivery, id_in, send_status, DEADLINE};
use crate::collaboration_output::sanitize_terminal;
use anyhow::{bail, ensure, Context, Result};
use reqwest::Method;
use serde_json::{json, Value};
use std::time::Duration;
use tend::{collaboration, config::Config};
use uuid::Uuid;

fn check_id(id: &str) -> Result<()> {
    ensure!(
        id.strip_prefix("xo_").is_some_and(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }),
        "expected the exact xo_… ID from tend external outbound"
    );
    Ok(())
}

fn quoted(text: &str) -> String {
    format!("| {}", sanitize_terminal(text).replace('\n', "\n| "))
}

pub(super) async fn result(cfg: &Config, id: &str) -> Result<()> {
    check_id(id)?;
    let path = format!("/api/external/outbound/{id}/result");
    let value = call(cfg, Method::GET, &path, None).await?;
    ensure!(
        value["untrusted"] == true,
        "missing external reply classification"
    );
    let body = value["body"].as_str().context("missing external reply")?;
    println!("Untrusted external reply for {id}\n{}", quoted(body));
    Ok(())
}

fn renewal_confirmed(id: &str, confirm: Option<&str>) -> Result<bool> {
    check_id(id)?;
    ensure!(
        confirm.is_none_or(|given| given == id),
        "--confirm must repeat the exact expired outbound ID"
    );
    Ok(confirm.is_some())
}

pub(super) async fn renew(cfg: &Config, id: &str, confirm: Option<&str>) -> Result<()> {
    if !renewal_confirmed(id, confirm)? {
        let row = outbound(cfg, id).await?;
        ensure!(
            row["renewable"] == true,
            "this assignment is not eligible for renewal"
        );
        let scope = json!({
            "recipient":row["participant_name"], "engagement":row["engagement_id"],
            "workspace":row["workspace_id"], "work":row["work_id"], "assignment":row["payload"]
        });
        println!("Renew expired assignment {id}\n{}\nThis reopens the engagement and requests a fresh approval. To confirm from your own local terminal, run:\ntend external renew {id} --confirm {id}", quoted(&serde_json::to_string_pretty(&scope)?));
        return Ok(());
    }
    // A repeated confirmation can retrieve the successor even after renewal
    // removes the original from the list of eligible rows.
    let receipt = call(
        cfg,
        Method::POST,
        &format!("/api/external/outbound/{id}/renew"),
        None,
    )
    .await?;
    let next = receipt["outbound_id"]
        .as_str()
        .context("missing renewed outbound ID")?;
    check_id(next)?;
    ensure!(next != id, "missing successor assignment");
    let state = send_status(&receipt);
    ensure!(state != "?", "missing renewal state");
    println!("Renewed assignment {next} ({})", sanitize_terminal(state));
    if state == "awaiting_approval" {
        println!("Preview the new card with tend external approve-send {next}");
    }
    Ok(())
}

async fn outbound(cfg: &Config, id: &str) -> Result<Value> {
    let value = call(cfg, Method::GET, "/api/external/outbound", None).await?;
    value["outbound"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"] == id)
        .cloned()
        .context("outbound ID missing from the local dashboard's last 30 days")
}

// Match external_work::card_dispatch_id and both mailbox ID formats. Never
// interpolate a free-form request ID into the decision path.
fn approval_id<'a>(row: &'a Value, confirm: Option<&str>) -> Result<&'a str> {
    let id = row["id"].as_str().context("missing outbound ID")?;
    let card = row["approval_request_id"]
        .as_str()
        .context("no linked approval card")?;
    ensure!(
        tend::dashboard::is_external_approval_card(id, card),
        "approval card does not belong to {id}"
    );
    ensure!(
        confirm.is_none_or(|given| given == card),
        "--confirm does not match this send's approval card"
    );
    Ok(card)
}

fn preview<'a>(queue: &'a Value, row: &Value, card: &str) -> Result<&'a str> {
    let item = queue["hosts"].as_array().into_iter().flatten()
        .filter(|host| host["local"] == true && host["control"] == true)
        .filter_map(|host| host["queue"]["items"].as_array()).flatten()
        .find(|item| item["request_id"] == card)
        .context("card is not in the local pending queue. Check tend external outbound and the dashboard before proceeding")?;
    ensure!(
        item["kind"] == "human_request"
            && item["action"] == "approval"
            && item["group"] == "external"
            && item["external"] == true
            && item["from_session_id"] == collaboration::EXTERNAL_OUTBOUND_SESSION
            && item["unanswerable"].is_null()
            && ["workspace_id", "work_id"]
                .iter()
                .all(|&key| row[key].is_string() && item[key] == row[key])
            && item["generation"].as_u64() == Some(0),
        "expected the original, unchanged local outbound approval card"
    );
    item["body"]
        .as_str()
        .filter(|body| !body.trim().is_empty())
        .context("missing approval card text")
}

fn sent(row: &Value) -> Result<Option<&str>> {
    match send_status(row) {
        "awaiting_approval" | "sending" | "queued" => Ok(None),
        "sent" => Ok(id_in(row, "request_id")),
        state @ ("refused" | "declined" | "expired") => {
            bail!("send {state}{}", closed_because(row))
        }
        _ => bail!("expected a local outbound send"),
    }
}

fn show_sent(row: &Value, request: &str) {
    println!(
        "Sent to mailbox as {}{}",
        sanitize_terminal(request),
        delivery(row)
    );
}

pub(super) async fn run(cfg: &Config, id: &str, confirm: Option<&str>) -> Result<()> {
    check_id(id)?;
    let row = outbound(cfg, id).await?;
    let outcome = sent(&row)?;
    let card = approval_id(&row, confirm)?;
    if let Some(request) = outcome {
        show_sent(&row, request);
        return Ok(());
    }
    ensure!(
        row["state"] == "awaiting_approval",
        "send already in progress. Check tend external outbound"
    );
    let path = format!(
        "/api/decisions?limit={}",
        tend::decision_queue::MAX_QUEUE_LIMIT
    );
    let queue = call(cfg, Method::GET, &path, None).await?;
    let body = preview(&queue, &row, card)?;
    if confirm.is_none() {
        println!("Pending approval for {id}\n{}\nTo confirm from your own local terminal, run:\ntend external approve-send {id} --confirm {card}", quoted(body));
        return Ok(());
    }
    let submission = Uuid::new_v4().to_string();
    let response = call(cfg, Method::POST, &format!("/api/decisions/requests/{card}"),
        Some(json!({"answer":"Approved.", "approval":"approved", "generation":0,"submission":submission}))).await
        .context("could not verify approval. Check tend external outbound before retrying")?;
    ensure!(
        response["request_id"] == card
            && response["receipt"]["state"] == "recorded"
            && response["receipt"]["submission"] == submission,
        "missing matching approval receipt. Check tend external outbound before retrying"
    );
    println!("Approval recorded for {card}. Checking mailbox delivery…");
    tokio::time::timeout(DEADLINE, async {
        loop {
            let current = outbound(cfg, id)
                .await
                .context("delivery unknown. Check tend external outbound")?;
            ensure!(
                current["approval_request_id"] == card,
                "approval link changed while checking delivery"
            );
            if let Some(request) = sent(&current)? {
                show_sent(&current, request);
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .context("delivery still unconfirmed after 15 seconds. Check tend external outbound")?
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "xo_00000000000000000000000000000000";
    const CARD: &str = "xdispatch-17cec66e-d781-492b-a495-7e1bef44b0bf-x";

    #[test]
    fn renewal_requires_explicit_confirmation_of_the_expired_id() {
        assert!(!renewal_confirmed(ID, None).unwrap());
        assert!(renewal_confirmed(ID, Some(CARD)).is_err());
        assert!(renewal_confirmed(ID, Some(ID)).unwrap());
        assert!(renewal_confirmed("../", Some("../")).is_err());
        assert_eq!(
            delivery(&json!({"state":"expired","renewable":true})),
            "  renewable"
        );
        assert_eq!(delivery(&json!({"state":"sent","renewable":true})), "");
    }

    #[test]
    fn require_exact_outbound_and_confirmation() {
        check_id(ID).unwrap();
        for id in [
            "xo_ab",
            "xo_../../../decisions",
            "xo_0000000000000000000000000000000A",
        ] {
            assert!(check_id(id).is_err());
        }
        let mut row = json!({"id":ID,"approval_request_id":CARD});
        assert_eq!(approval_id(&row, None).unwrap(), CARD);
        assert_eq!(approval_id(&row, Some(CARD)).unwrap(), CARD);
        assert!(approval_id(&row, Some("yes")).is_err());
        row["approval_request_id"] = json!("unrelated");
        assert!(approval_id(&row, Some("unrelated")).is_err());
    }

    #[test]
    fn preview_requires_unchanged_local_outbound_approval() {
        let row = json!({"workspace_id":"w","work_id":"task"});
        let mut queue = json!({"hosts":[{"local":true, "control":true, "queue":{"items":[{
            "kind":"human_request", "request_id":CARD,"action":"approval","external":true,
            "group":"external","from_session_id":collaboration::EXTERNAL_OUTBOUND_SESSION,
            "workspace_id":"w","work_id":"task","generation":0,"body":"Send this?"
        }]}}]});
        assert_eq!(preview(&queue, &row, CARD).unwrap(), "Send this?");
        for (key, value) in [
            ("generation", json!(1)),
            ("generation", Value::Null),
            ("from_session_id", json!("agent")),
            ("external", json!(false)),
            ("work_id", json!("other")),
            ("action", json!("choice")),
            ("request_id", json!("other")),
            ("unanswerable", json!(true)),
        ] {
            let mut changed = queue.clone();
            changed["hosts"][0]["queue"]["items"][0][key] = value;
            assert!(preview(&changed, &row, CARD).is_err());
        }
        queue["hosts"][0]["local"] = json!(false);
        assert!(preview(&queue, &row, CARD).is_err());
    }

    #[test]
    fn approval_or_allocated_id_alone_is_not_a_send() {
        for state in ["awaiting_approval", "sending"] {
            assert!(sent(&json!({"state":state,"request_id":"allocated"}))
                .unwrap()
                .is_none());
        }
        for state in ["expired", "refused", "declined", "inbound"] {
            assert!(sent(&json!({"state":state,"request_id":"allocated"})).is_err());
        }
        for request in [json!(null), json!("  ")] {
            let row = json!({"state":"sent","request_id":request,"mailbox_status":"completed"});
            assert_eq!(sent(&row).unwrap(), None);
            assert_eq!(delivery(&row), "");
        }
        assert_eq!(
            sent(&json!({"state":"sent","request_id":"confirmed"})).unwrap(),
            Some("confirmed")
        );
    }

    #[test]
    fn mailbox_progress_and_untrusted_reply_are_distinct() {
        assert_eq!(delivery(&json!({"state":"sent"})), "");
        let mut row = json!({"state":"sent","request_id":"r","mailbox_status":"completed","reply_received":true,"reply_read":false});
        assert_eq!(delivery(&row), "  mailbox: completed  reply unread");
        row["reply_read"] = json!(true);
        assert_eq!(delivery(&row), "  mailbox: completed  reply read");
        assert_eq!(quoted("ok\n\u{1b}[2J"), "| ok\n| \\x1b[2J");
    }
}

#[cfg(all(test, unix))]
mod owner_tests {
    use super::*;
    use crate::external_cli::{run_with_caller, Args, Caller, Client, ExternalCmd};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const ID: &str = "xo_00000000000000000000000000000000";
    const CARD: &str = "xdispatch-17cec66e-d781-492b-a495-7e1bef44b0bf-x";

    // A local dashboard fixture that records exactly one valid approval and
    // then reports delivery. It cannot reach a real daemon or participant.
    async fn dashboard(listener: tokio::net::TcpListener) {
        let mut sent = false;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream.read_line(&mut request).await.unwrap();
            let mut len = 0;
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                    len = n.trim().parse().unwrap();
                }
            }
            let path = request.split_whitespace().nth(1).unwrap();
            let response = if path == "/api/external/outbound" {
                json!({"outbound":[{"id":ID,"workspace_id":"w","work_id":"task","approval_request_id":CARD,
                    "state":if sent {"sent"} else {"awaiting_approval"}, "request_id":sent.then_some("mailbox")}]})
            } else if path.starts_with("/api/decisions?") {
                json!({"hosts":[{"local":true,"control":true,"queue":{"items":[{
                    "kind":"human_request","action":"approval","request_id":CARD,"external":true,
                    "group":"external","from_session_id":collaboration::EXTERNAL_OUTBOUND_SESSION,
                    "workspace_id":"w","work_id":"task","generation":0,"body":"Send this?"
                }]}}]})
            } else {
                assert_eq!(path,format!("/api/decisions/requests/{CARD}"));
                assert!(!sent);
                let mut bytes = vec![0; len];
                stream.read_exact(&mut bytes).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["approval"], "approved");
                sent = true;
                json!({"request_id":CARD,"receipt":{"state":"recorded","submission":body["submission"]}})
            }.to_string();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
    }

    #[tokio::test]
    async fn external_owner_local_guard_applies_even_with_an_untrusted_socket() {
        let dir = tempfile::tempdir().unwrap();
        let client = Client::new(dir.path().join("absent.sock"));
        for caller in [
            Some(Caller::Agent),
            Some(Caller::PersonOverSsh),
            Some(Caller::SshNoTerminal),
            None,
        ] {
            for action in [
                ExternalCmd::ApproveSend {
                    outbound_id: ID.into(),
                    confirm: Some(CARD.into()),
                },
                ExternalCmd::Renew {
                    outbound_id: ID.into(),
                    confirm: Some(ID.into()),
                },
                ExternalCmd::Result {
                    outbound_id: ID.into(),
                },
            ] {
                let err = run_with_caller(Args { action }, &Config::default(), &client, || caller)
                    .await
                    .unwrap_err();
                assert!(err.to_string().contains("only the person"), "{err}");
            }
        }
    }

    #[tokio::test]
    async fn external_owner_missing_verdict_never_reaches_http() {
        for action in [
            ExternalCmd::ApproveSend {
                outbound_id: ID.into(),
                confirm: None,
            },
            ExternalCmd::Renew {
                outbound_id: ID.into(),
                confirm: Some(ID.into()),
            },
            ExternalCmd::Result {
                outbound_id: ID.into(),
            },
        ] {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("test.sock");
            let daemon = crate::collaboration_output::mock_collaboration_responses(
                &socket,
                vec![(
                    json!({"/kind":"external_owner_check","/protocol":tend::PROTOCOL_VERSION}),
                    json!({"ok":true}),
                )],
            );
            let err = run_with_caller(
                Args { action },
                &Config::default(),
                &Client::new(socket),
                || Some(Caller::Person),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("did not verify"), "{err}");
            daemon.await.unwrap();
        }
    }

    async fn approval(person: bool) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("test.sock");
        let verdict = if person {
            json!({"ok":true,"external_owner":true})
        } else {
            json!({"ok":false,"error":"only the person"})
        };
        let daemon = crate::collaboration_output::mock_collaboration_responses(
            &socket,
            vec![(
                json!({"/kind":"external_owner_check","/protocol":tend::PROTOCOL_VERSION}),
                verdict,
            )],
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = Config::default();
        let client = Client::new(socket);
        cfg.dashboard.bind = Some(listener.local_addr().unwrap().to_string());
        cfg.dashboard.token = Some("test-only".into());
        let server = tokio::spawn(dashboard(listener));
        let args = Args {
            action: ExternalCmd::ApproveSend {
                outbound_id: ID.into(),
                confirm: Some(CARD.into()),
            },
        };
        let result = run_with_caller(args, &cfg, &client, || Some(Caller::Person)).await;
        server.abort();
        if person {
            result.unwrap();
        } else {
            assert!(result.unwrap_err().to_string().contains("only the person"));
        }
        tokio::time::timeout(Duration::from_secs(2), daemon)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn external_owner_agent_cannot_approve() {
        approval(false).await;
    }
    #[tokio::test]
    async fn external_owner_person_can_approve() {
        approval(true).await;
    }
}
