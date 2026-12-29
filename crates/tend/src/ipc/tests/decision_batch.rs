//! `decision_queues` (`decision_queue_batch_v1`): several filters' queue
//! reads for a relay in one request, each answered and audited as the
//! console's single read is.

use super::*;
use crate::collaboration::{
    CollaborationError, CollaborationOptions, CollaborationStore, ExternalCards, HumanAction,
    NewRequest, Participant,
};
use crate::collaboration_audit::{CollaborationAuditEntry, CollaborationAuditOperation};
use crate::decision_queue::operator_origin;
use crate::event::NotificationLevel;
use serde_json::{json, Value};

const FILTERS: [(&str, ExternalCards); 3] = [
    ("hide", ExternalCards::Hide),
    ("ordinary", ExternalCards::Ordinary),
    ("only", ExternalCards::Only),
];

struct Daemon {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    audit: Arc<CollaborationAuditLog>,
    mailbox: Arc<CollaborationStore>,
    stop: broadcast::Sender<()>,
    serving: tokio::task::JoinHandle<()>,
}

impl Daemon {
    async fn start(store: SharedStore, options: CollaborationOptions) -> Self {
        let dir = tempdir().unwrap();
        let socket = dir.path().join("tend-batch.sock");
        let audit = CollaborationAuditLog::in_memory();
        let mailbox = CollaborationStore::in_memory(options);
        let server = Server::new(socket.clone(), store)
            .with_collaboration(mailbox.clone())
            .with_collaboration_audit(audit.clone());
        let (stop, rx) = broadcast::channel(1);
        let serving = tokio::spawn(async move { server.run(rx).await.unwrap() });
        wait_for_socket(&socket).await;
        Self {
            _dir: dir,
            socket,
            audit,
            mailbox,
            stop,
            serving,
        }
    }

    async fn ask(&self, session: &str, body: &str) {
        let from: Participant = serde_json::from_value(json!({
            "agent_kind": "codex", "agent_session_id": session, "pane": "%1",
            "room": {"host": "tmux", "window_id": "@1"}, "state": "idle",
        }))
        .unwrap();
        self.mailbox
            .create(
                from,
                Participant::operator_console(),
                NewRequest {
                    body: body.into(),
                    human_action: Some(HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    /// The reply with the request's and the reply's line lengths.
    async fn call(&self, request: &Value) -> (Value, usize, usize) {
        let mut stream = Stream::connect(&self.socket).await.unwrap();
        let mut bytes = serde_json::to_vec(request).unwrap();
        bytes.push(b'\n');
        stream.write_all(&bytes).await.unwrap();
        stream.flush().await.unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        let reply = serde_json::from_str(line.trim()).unwrap();
        (reply, bytes.len(), line.len())
    }

    async fn single(&self, external: &str) -> Value {
        let request = json!({
            "protocol": PROTOCOL_VERSION, "kind": "decision_queue", "limit": 10,
            "origin": operator_origin(), "external": external, "relay": true,
        });
        let (reply, ..) = self.call(&request).await;
        assert_eq!(reply["ok"], true, "{reply}");
        reply
    }

    /// Every ledger line written since the last call.
    async fn ledger(&self, seen: &mut usize) -> Vec<CollaborationAuditEntry> {
        self.audit.flush().await;
        let entries = self.audit.entries().await.split_off(*seen);
        *seen += entries.len();
        entries
    }

    async fn finish(self) {
        self.stop.send(()).unwrap();
        self.serving.await.unwrap();
    }
}

/// A console batch of `FILTERS`, each with its own validator.
fn batch(held: [Option<&str>; 3]) -> Value {
    let reads: Vec<Value> = FILTERS
        .iter()
        .zip(held)
        .map(|((name, _), held)| {
            let mut read = json!({
                "request_id": format!("r-{name}"), "limit": 10, "external": name,
            });
            if let Some(held) = held {
                read["if_unchanged"] = held.into();
            }
            read
        })
        .collect();
    json!({
        "protocol": PROTOCOL_VERSION, "kind": "decision_queues",
        "origin": operator_origin(), "reads": reads,
    })
}

/// A registry with one agent that waits for the person.
async fn waiting_store() -> SharedStore {
    let store = Store::shared();
    let id = AgentId {
        tmux_socket: None,
        kind: AgentKind::ClaudeCode,
        session_id: "waiting".into(),
        surface: None,
        pane: Some("%9".into()),
        cwd: None,
    };
    let at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
    store
        .apply(&AgentEvent::Started { id: id.clone(), at })
        .await;
    store
        .apply(&AgentEvent::NotificationFired {
            id,
            level: NotificationLevel::NeedsInput,
            message: "Proceed?".into(),
            at: at + time::Duration::seconds(1),
        })
        .await;
    store
}

#[tokio::test]
async fn each_batch_read_serves_what_its_single_read_does() {
    assert!(crate::ipc::protocol::CAPABILITIES.contains(&"decision_queue_batch_v1"));
    let daemon = Daemon::start(waiting_store().await, CollaborationOptions::default()).await;
    daemon.ask("sess-a", "Merge?").await;
    daemon.ask("external:p1:e1", "Ship it?").await;

    let (reply, ..) = daemon.call(&batch([None; 3])).await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply.get("decision_queues_split").is_none(), "{reply}");
    let results = reply["decision_queues"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    for (result, ((name, _), cards)) in results.iter().zip(FILTERS.iter().zip([2, 2, 1])) {
        assert_eq!(result["request_id"], format!("r-{name}"));
        assert_eq!(result["external"], *name);
        let queue = &result["result"]["Ok"]["decision_queue"];
        assert_eq!(queue["items"].as_array().unwrap().len(), cards, "{queue}");
        assert_eq!(*queue, daemon.single(name).await["decision_queue"]);
        assert!(result["result"]["Ok"]["decision_queue_token"].is_string());
    }
    daemon.finish().await;
}

#[tokio::test]
async fn every_filter_pair_matches_single_reads_in_either_order() {
    let daemon = Daemon::start(waiting_store().await, CollaborationOptions::default()).await;
    daemon.ask("sess-a", "Merge xreq_0123456789abcdef?").await;
    daemon.ask("external:p1:e1", "External only?").await;
    for omitted in 0..3 {
        let mut request = batch([None; 3]);
        request["reads"].as_array_mut().unwrap().remove(omitted);
        for _ in 0..2 {
            request["reads"].as_array_mut().unwrap().reverse();
            let (reply, ..) = daemon.call(&request).await;
            let results = reply["decision_queues"].as_array().unwrap();
            assert_eq!(results.len(), 2);
            for (i, result) in results.iter().enumerate() {
                let name = request["reads"][i]["external"].as_str().unwrap();
                assert_eq!(result["external"], name);
                assert_eq!(
                    result["result"]["Ok"]["decision_queue"],
                    daemon.single(name).await["decision_queue"]
                );
            }
        }
    }
    daemon.finish().await;
}

#[tokio::test]
async fn mixed_tokens_keep_their_own_outcomes_and_ledger_lines() {
    let daemon = Daemon::start(Store::shared(), CollaborationOptions::default()).await;
    // No external card: the `only` queue is empty, smaller than its token.
    daemon.ask("sess-a", "Merge?").await;
    let mut seen = 0;

    let (first, sent, received) = daemon.call(&batch([None; 3])).await;
    let token = |index: usize| {
        first["decision_queues"][index]["result"]["Ok"]["decision_queue_token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let entries = daemon.ledger(&mut seen).await;
    assert_eq!(entries.len(), 3, "{entries:?}");
    for (entry, (_, filter)) in entries.iter().zip(FILTERS) {
        assert_eq!(entry.operation, CollaborationAuditOperation::DecisionQueue);
        assert_eq!(entry.decision_filter, Some(filter));
        assert!(entry.ok && entry.decision_relay && entry.via_fleet.is_none());
        assert_eq!(entry.query_limit, Some(10));
        assert_eq!(entry.conditional_unchanged, None);
        assert_eq!(entry.response_extra_bytes, entry.response_bytes);
        assert!(entry.elapsed_us.is_some());
    }
    assert_totals(&entries, sent, received);

    // Held, stale, and held for the tiny queue; twice, so the ledger's own
    // coalescing sees each filter's reads apart.
    let (hide, only) = (token(0), token(2));
    let request = batch([Some(&hide), Some("dq1:stale"), Some(&only)]);
    let (mut sent, mut received) = (0, 0);
    for _ in 0..2 {
        let (reply, request_bytes, reply_bytes) = daemon.call(&request).await;
        sent += request_bytes;
        received += reply_bytes;
        for (index, unchanged) in [true, false, true].into_iter().enumerate() {
            let result = &reply["decision_queues"][index]["result"]["Ok"];
            assert_eq!(
                result["decision_queue_unchanged"] == true,
                unchanged,
                "{result}"
            );
            assert_eq!(result["decision_queue"].is_object(), !unchanged, "{result}");
            assert_eq!(result["decision_queue_token"], token(index));
        }
    }
    let entries = daemon.ledger(&mut seen).await;
    assert_eq!(entries.len(), 3, "{entries:?}");
    for (entry, ((_, filter), hits)) in entries.iter().zip(FILTERS.into_iter().zip([2, 0, 2])) {
        assert_eq!(entry.decision_filter, Some(filter));
        assert_eq!(entry.coalesced_reads, Some(2), "{filter:?}");
        assert_eq!(entry.conditional_samples, Some(2), "{filter:?}");
        assert_eq!(entry.conditional_hits, Some(hits), "{filter:?}");
    }
    assert_totals(&entries, sent, received);
    daemon.finish().await;
}

/// The entries' bytes add up to the lines that crossed the socket.
fn assert_totals(entries: &[CollaborationAuditEntry], sent: usize, received: usize) {
    let total = |bytes: fn(&CollaborationAuditEntry) -> Option<usize>| {
        entries
            .iter()
            .map(|entry| bytes(entry).unwrap())
            .sum::<usize>()
    };
    assert_eq!(total(|entry| entry.request_bytes), sent);
    assert_eq!(total(|entry| entry.response_bytes), received);
    assert_eq!(total(|entry| entry.response_structure_bytes), received);
}

/// A refusal is final: an error, never the split signal, which alone asks
/// the caller to read again. Nothing is served or audited.
#[tokio::test]
async fn a_refused_batch_serves_nothing_and_asks_for_no_retry() {
    let daemon = Daemon::start(Store::shared(), CollaborationOptions::default()).await;
    daemon.ask("sess-a", "Merge?").await;
    let denied = CollaborationError::ScopeDenied.to_string();
    let mut refused = Vec::new();
    for origin in [Value::Null, json!({"pane": "%1", "console": false})] {
        let mut request = batch([None; 3]);
        request["origin"] = origin;
        refused.push((request, denied.as_str()));
    }
    let mut absent = batch([None; 3]);
    absent.as_object_mut().unwrap().remove("origin");
    refused.push((absent, denied.as_str()));
    let mut include = batch([None; 3]);
    include["reads"][1]["external"] = "include".into();
    refused.push((include, "include filter"));
    let mut repeated = batch([None; 3]);
    repeated["reads"][1]["request_id"] = "r-hide".into();
    refused.push((repeated, "unique request ids"));
    let mut empty = batch([None; 3]);
    empty["reads"] = json!([]);
    refused.push((empty, "2 or 3 reads"));

    for (request, why) in refused {
        let (reply, ..) = daemon.call(&request).await;
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(reply["error"].as_str().unwrap().contains(why), "{reply}");
        assert!(reply.get("decision_queues").is_none(), "{reply}");
        assert!(reply.get("decision_queues_split").is_none(), "{reply}");
    }
    assert!(daemon.ledger(&mut 0).await.is_empty());
    daemon.finish().await;
}

/// Three queues that each fit one line but not together: only the compact
/// split signal is sent, and only the single reads that follow are audited.
#[tokio::test]
async fn a_batch_over_the_line_cap_is_split_without_an_audit() {
    let options = CollaborationOptions {
        max_message_bytes: 4 * 1024 * 1024,
        ..CollaborationOptions::default()
    };
    let daemon = Daemon::start(Store::shared(), options).await;
    let body = "merge? ".repeat(450_000);
    daemon.ask("sess-a", &body).await;
    daemon.ask("external:p1:e1", &body).await;
    let mut seen = 0;

    let (reply, _, received) = daemon.call(&batch([None; 3])).await;
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["decision_queues_split"], true);
    assert!(reply.get("decision_queues").is_none());
    assert!(received < 200, "{received}");
    assert!(daemon.ledger(&mut seen).await.is_empty());

    for (name, _) in FILTERS {
        let single = daemon.single(name).await;
        assert_eq!(
            single["decision_queue"]["items"].as_array().unwrap().len(),
            1,
            "{name}"
        );
    }
    let entries = daemon.ledger(&mut seen).await;
    let filters: Vec<_> = entries.iter().map(|entry| entry.decision_filter).collect();
    assert_eq!(filters, FILTERS.map(|(_, filter)| Some(filter)));
    assert!(entries.iter().all(|entry| entry.coalesced_reads.is_none()));
    daemon.finish().await;
}
