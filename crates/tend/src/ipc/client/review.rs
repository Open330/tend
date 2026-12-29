use super::{
    Client, CollaborationUpdateStream, RuntimeError, CLIENT_CALL_TIMEOUT,
    DECISION_QUEUE_BATCH_CAPABILITY, PROTOCOL_VERSION,
};
use crate::fleet::{DecisionQueueBatchRead, DecisionQueueBatchResult};
use crate::review::{
    DispositionKind, NewReview, ReviewActor, ReviewItem, ReviewPage, ReviewQuery, ReviewSummary,
};
use std::time::Duration;

fn field<T: serde::de::DeserializeOwned>(
    response: &serde_json::Value,
    name: &str,
) -> Result<T, RuntimeError> {
    serde_json::from_value(response[name].clone()).map_err(RuntimeError::Json)
}

/// Read a conditional `decision_queue` reply. "Unchanged" is believed only
/// with the very token that was sent and no queue beside it.
fn conditional_queue(
    response: &serde_json::Value,
    if_unchanged: &str,
) -> Result<Option<crate::decision_queue::PendingQueue>, RuntimeError> {
    if response["decision_queue_unchanged"].as_bool() == Some(true) {
        if response["decision_queue_token"].as_str() != Some(if_unchanged)
            || !response["decision_queue"].is_null()
        {
            return Err(RuntimeError::Daemon(
                "invalid conditional decision queue response".into(),
            ));
        }
        return Ok(None);
    }
    field(response, "decision_queue").map(Some)
}

/// A `decision_queue` request. Optional fields are sent only when set, so an
/// untagged read is the same request it always was; `relay` adds only the
/// audit-only `"relay": true` hint.
fn decision_queue_request(
    origin: &crate::collaboration::CollaborationOrigin,
    limit: usize,
    external: crate::collaboration::ExternalCards,
    if_unchanged: Option<&str>,
    relay: bool,
) -> serde_json::Value {
    let mut req = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "kind": "decision_queue",
        "limit": limit,
        "origin": origin,
    });
    if let Some(if_unchanged) = if_unchanged {
        req["if_unchanged"] = serde_json::json!(if_unchanged);
    }
    if !external.is_include() {
        req["external"] = serde_json::json!(external);
    }
    if relay {
        req["relay"] = serde_json::json!(true);
    }
    req
}

/// Deadline of one `decision_queues` call, connection and `hello` included.
/// The daemon runs the batch's reads one after another, so it gets longer
/// than a single read's [`super::CLIENT_CALL_TIMEOUT`]. A split found at the
/// very end still leaves the relay time for its concurrent single reads
/// within the Fleet's default 10 s command timeout.
const DECISION_QUEUE_BATCH_TIMEOUT: Duration = Duration::from_secs(6);

/// What a daemon must list to serve `reads` filtered, and a paired device's
/// (`Hide`) redacted: one without them would answer with more than was asked.
fn batch_filter_capabilities(reads: &[DecisionQueueBatchRead]) -> Vec<&'static str> {
    use crate::collaboration::ExternalCards;
    use crate::decision_queue::{
        DECISION_EXTERNAL_FILTER_CAPABILITY, DECISION_ORDINARY_CAPABILITY,
    };
    reads
        .iter()
        .flat_map(|read| -> &'static [&'static str] {
            match read.external {
                ExternalCards::Include => &[],
                ExternalCards::Hide => &[
                    DECISION_EXTERNAL_FILTER_CAPABILITY,
                    crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY,
                ],
                ExternalCards::Only => &[DECISION_EXTERNAL_FILTER_CAPABILITY],
                ExternalCards::Ordinary => &[DECISION_ORDINARY_CAPABILITY],
            }
        })
        .copied()
        .collect()
}

/// Read a `decision_queues` reply: one result per read, in the order of
/// `reads`, or `None` when the daemon split the batch because its reply line
/// would be too long. Anything that does not settle each read exactly once
/// is refused whole.
fn batch_results(
    mut response: serde_json::Value,
    reads: &[DecisionQueueBatchRead],
) -> Result<Option<Vec<DecisionQueueBatchResult>>, RuntimeError> {
    let invalid =
        |why: &str| RuntimeError::Daemon(format!("invalid decision queue batch response: {why}"));
    if response["ok"].as_bool() != Some(true) {
        return Err(super::response_error(&response));
    }
    let split = match response.get("decision_queues_split") {
        None => false,
        Some(split) => split
            .as_bool()
            .ok_or_else(|| invalid("the split flag is not a boolean"))?,
    };
    let results = response
        .get_mut("decision_queues")
        .map(serde_json::Value::take)
        .filter(|results| !results.is_null());
    let results = match (split, results) {
        (true, None) => return Ok(None),
        (true, Some(_)) => return Err(invalid("both split and answered")),
        (false, None) => return Err(invalid("neither split nor answered")),
        (false, Some(results)) => results,
    };
    let mut results: Vec<DecisionQueueBatchResult> = serde_json::from_value(results)?;
    // The reads' ids are unique, so equal counts and a match for every read
    // leave no room for a missing, repeated or unknown id.
    if results.len() != reads.len() {
        return Err(invalid("not one result per read"));
    }
    let mut matched = Vec::with_capacity(reads.len());
    for read in reads {
        let index = results
            .iter()
            .position(|result| result.request_id == read.request_id)
            .ok_or_else(|| invalid("a read has no result"))?;
        let result = results.swap_remove(index);
        if result.external != read.external {
            return Err(invalid("a result is for another filter"));
        }
        if let Ok(answer) = &result.result {
            check_batch_answer(answer, read.if_unchanged.as_deref()).map_err(invalid)?;
        }
        matched.push(result);
    }
    Ok(Some(matched))
}

/// Whether `answer` is one of the two a queue read has: the token that was
/// sent, alone, or a whole queue under another token. The token is not
/// recomputed from the queue: a newer daemon's covers fields this build drops.
fn check_batch_answer(
    answer: &crate::fleet::FleetCommandResult,
    if_unchanged: Option<&str>,
) -> Result<(), &'static str> {
    if !answer.accepted {
        return Err("a result was not accepted");
    }
    let token = answer
        .decision_queue_token
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or("a result has no token")?;
    let held = if_unchanged == Some(token);
    match (answer.decision_queue_unchanged, &answer.decision_queue) {
        (true, None) if held => Ok(()),
        (true, None) => Err("unchanged for a token that was not sent"),
        (true, Some(_)) => Err("unchanged beside a queue"),
        (false, Some(_)) if held => Err("a whole queue under the token that was sent"),
        (false, Some(_)) => Ok(()),
        (false, None) => Err("a result has no queue"),
    }
}

#[cfg(test)]
mod decision_queue_batch_tests {
    use super::*;
    use crate::collaboration::redact::DEVICE_REDACTION_CAPABILITY;
    use crate::collaboration::ExternalCards;
    use crate::decision_queue::{
        PendingQueue, DECISION_EXTERNAL_FILTER_CAPABILITY, DECISION_ORDINARY_CAPABILITY,
    };
    use crate::fleet::FleetCommandResult;
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    const ALL: [&str; 4] = [
        DECISION_QUEUE_BATCH_CAPABILITY,
        DECISION_EXTERNAL_FILTER_CAPABILITY,
        DECISION_ORDINARY_CAPABILITY,
        DEVICE_REDACTION_CAPABILITY,
    ];

    fn read(id: &str, external: ExternalCards, held: Option<&str>) -> DecisionQueueBatchRead {
        DecisionQueueBatchRead {
            request_id: id.into(),
            limit: 100,
            external,
            if_unchanged: held.map(str::to_owned),
        }
    }

    fn reads() -> Vec<DecisionQueueBatchRead> {
        vec![
            read("r1", ExternalCards::Hide, Some("dq1:held")),
            read("r2", ExternalCards::Only, None),
        ]
    }

    fn unchanged(id: &str, external: &str, token: &str) -> Value {
        let result = FleetCommandResult::decision_queue_unchanged(token.into());
        json!({"request_id": id, "external": external, "result": {"Ok": result}})
    }

    fn whole(id: &str, external: &str) -> Value {
        let result = FleetCommandResult::decision_queue_since(PendingQueue::default(), None);
        json!({"request_id": id, "external": external, "result": {"Ok": result}})
    }

    fn hello(capabilities: &[&str]) -> Value {
        json!({"ok": true, "capabilities": capabilities})
    }

    /// Let `total` pass on the runtime's clock, a third per read, without
    /// waiting for it. The clock is paused only here, where nothing waits on
    /// the socket: a paused runtime idling on I/O would skip to the deadline.
    async fn work_for(total: Duration) {
        tokio::time::pause();
        for _ in 0..3 {
            tokio::time::advance(total / 3).await;
        }
        tokio::time::resume();
    }

    /// Serve one connection, answering its first line with `hello` and the
    /// next, after `work`, with `reply` (`None`: never), and return the lines
    /// it carried. Fails if the client opens a second connection.
    async fn serve(
        listener: crate::transport::Listener,
        hello: Value,
        work: Duration,
        reply: Option<Value>,
    ) -> Vec<Value> {
        let mut stream = BufReader::new(listener.accept().await.unwrap());
        let mut answers = [Some(hello), reply].into_iter().flatten();
        let mut seen = Vec::new();
        let mut line = String::new();
        while stream.read_line(&mut line).await.unwrap() > 0 {
            seen.push(serde_json::from_str(&line).unwrap());
            line.clear();
            if seen.len() == 2 && !work.is_zero() {
                work_for(work).await;
            }
            if let Some(answer) = answers.next() {
                let answer = format!("{answer}\n");
                stream.get_mut().write_all(answer.as_bytes()).await.unwrap();
            }
        }
        let again = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
        assert!(again.is_err(), "the client must not retry");
        seen
    }

    type Outcome = Result<Option<Vec<DecisionQueueBatchResult>>, RuntimeError>;

    async fn ask(
        reads: &[DecisionQueueBatchRead],
        hello: Value,
        reply: Option<Value>,
    ) -> (Outcome, Vec<Value>) {
        ask_slow(reads, hello, Duration::ZERO, reply).await
    }

    /// [`ask`] of a daemon that spends `work` on the batch.
    async fn ask_slow(
        reads: &[DecisionQueueBatchRead],
        hello: Value,
        work: Duration,
        reply: Option<Value>,
    ) -> (Outcome, Vec<Value>) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("batch.sock");
        let listener = crate::transport::Listener::bind(&socket).unwrap();
        let server = tokio::spawn(serve(listener, hello, work, reply));
        let outcome = Client::new(socket).decision_queues_for_relay(reads).await;
        (outcome, server.await.unwrap())
    }

    #[tokio::test]
    async fn results_are_matched_to_their_reads_on_one_connection() {
        let mut reads = reads();
        reads.push(read("r3", ExternalCards::Ordinary, None));
        let reply = json!({"ok": true, "decision_queues": [
            {"request_id": "r3", "external": "ordinary", "result": {"Err": "store busy"}},
            whole("r2", "only"),
            unchanged("r1", "hide", "dq1:held"),
        ]});
        let (outcome, seen) = ask(&reads, hello(&ALL), Some(reply)).await;
        let results = outcome.unwrap().unwrap();
        let ids: Vec<_> = results.iter().map(|r| r.request_id.as_str()).collect();
        assert_eq!(ids, ["r1", "r2", "r3"]);
        assert!(results[0].result.as_ref().unwrap().decision_queue_unchanged);
        assert!(results[1].result.as_ref().unwrap().decision_queue.is_some());
        assert_eq!(results[2].result.as_ref().unwrap_err(), "store busy");

        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["kind"], "hello");
        assert_eq!(
            seen[1],
            json!({
                "protocol": PROTOCOL_VERSION,
                "kind": "decision_queues",
                "origin": crate::decision_queue::operator_origin(),
                "reads": reads,
            })
        );
    }

    #[tokio::test]
    async fn a_daemon_without_the_batch_is_sent_nothing() {
        for hello in [
            hello(&ALL[1..]),
            hello(&[]),
            json!({"ok": true}),
            json!({"ok": false, "error": "unknown variant `hello`"}),
            json!({"ok": false, "capabilities": ALL}),
        ] {
            let (outcome, seen) = ask(&reads(), hello, None).await;
            assert!(outcome.unwrap().is_none());
            assert_eq!(seen.len(), 1, "{seen:?}");
        }
    }

    #[tokio::test]
    async fn a_batch_daemon_must_also_list_each_reads_filter_and_redaction() {
        let mut reads = reads();
        reads.push(read("r3", ExternalCards::Ordinary, None));
        for missing in &ALL[1..] {
            let listed: Vec<_> = ALL.iter().copied().filter(|c| c != missing).collect();
            let (outcome, seen) = ask(&reads, hello(&listed), None).await;
            assert!(matches!(outcome, Err(RuntimeError::Daemon(_))), "{missing}");
            assert_eq!(seen.len(), 1, "{seen:?}");
        }
    }

    #[tokio::test]
    async fn only_the_split_flag_asks_for_single_reads() {
        let split = json!({"ok": true, "decision_queues_split": true});
        let (outcome, seen) = ask(&reads(), hello(&ALL), Some(split)).await;
        assert!(outcome.unwrap().is_none());
        assert_eq!(seen.len(), 2);

        for refused in [
            json!({"ok": false, "error": "ipc message too large"}),
            json!({"ok": false, "error": "unknown variant `decision_queues`"}),
            json!({"ok": false, "decision_queues_split": true}),
        ] {
            let (outcome, seen) = ask(&reads(), hello(&ALL), Some(refused)).await;
            assert!(matches!(outcome, Err(RuntimeError::Daemon(_))));
            assert_eq!(seen.len(), 2);
        }
    }

    #[tokio::test]
    async fn a_batch_slower_than_a_single_read_may_take_is_awaited() {
        let work = Duration::from_millis(4_800);
        assert!(work > crate::ipc::CLIENT_CALL_TIMEOUT);
        let reply = json!({"ok": true, "decision_queues": [
            unchanged("r1", "hide", "dq1:held"),
            whole("r2", "only"),
        ]});
        let (outcome, seen) = ask_slow(&reads(), hello(&ALL), work, Some(reply)).await;
        assert_eq!(outcome.unwrap().unwrap().len(), 2);
        assert_eq!(seen.len(), 2);
    }

    #[tokio::test]
    async fn a_timeout_is_final() {
        let deadline = Duration::from_secs(6);
        let (outcome, seen) = ask_slow(&reads(), hello(&ALL), deadline, None).await;
        assert!(
            matches!(outcome, Err(RuntimeError::Timeout(after)) if after == deadline),
            "{outcome:?}"
        );
        assert_eq!(seen.len(), 2);
    }

    #[tokio::test]
    async fn an_invalid_batch_never_reaches_the_socket() {
        let client = Client::new("/nonexistent/tend-batch.sock".into());
        for reads in [
            Vec::new(),
            reads()[..1].to_vec(),
            vec![reads()[0].clone(), reads()[0].clone()],
            vec![reads()[0].clone(), read("r2", ExternalCards::Include, None)],
        ] {
            let outcome = client.decision_queues_for_relay(&reads).await;
            assert!(matches!(outcome, Err(RuntimeError::Daemon(_))), "{reads:?}");
        }
    }

    #[test]
    fn a_reply_that_does_not_settle_each_read_once_is_refused() {
        let first = || unchanged("r1", "hide", "dq1:held");
        let second = || whole("r2", "only");
        let with = |mut result: Value, key: &str, value: Value| {
            result["result"]["Ok"][key] = value;
            result
        };
        let answered = |results: Value| json!({"ok": true, "decision_queues": results});
        assert!(batch_results(answered(json!([first(), second()])), &reads()).is_ok());

        let queue = json!(PendingQueue::default());
        for reply in [
            json!([]),
            json!({"ok": true}),
            json!({"ok": true, "decision_queues": null}),
            json!({"ok": true, "decision_queues_split": false}),
            json!({"ok": true, "decision_queues_split": "true"}),
            json!({"ok": true, "decision_queues_split": true,
                "decision_queues": [first(), second()]}),
            answered(json!({})),
            // Coverage: missing, repeated, unknown and extra ids.
            answered(json!([first()])),
            answered(json!([first(), first()])),
            answered(json!([first(), whole("r9", "only")])),
            answered(json!([first(), second(), whole("r9", "ordinary")])),
            answered(json!([first(), second(), second()])),
            // Another read's filter.
            answered(json!([first(), whole("r2", "hide")])),
            // Tokens: not the one sent, or none was.
            answered(json!([unchanged("r1", "hide", "dq1:other"), second()])),
            answered(json!([first(), unchanged("r2", "only", "dq1:held")])),
            answered(json!([
                first(),
                with(second(), "decision_queue_token", json!(null))
            ])),
            answered(json!([
                first(),
                with(second(), "decision_queue_token", json!(""))
            ])),
            // Both or neither of unchanged and a queue.
            answered(json!([with(first(), "decision_queue", queue), second()])),
            answered(json!([
                with(first(), "decision_queue_unchanged", json!(false)),
                second()
            ])),
            answered(json!([
                first(),
                with(second(), "decision_queue", json!(null))
            ])),
            answered(json!([
                with(
                    whole("r1", "hide"),
                    "decision_queue_token",
                    json!("dq1:held")
                ),
                second(),
            ])),
            answered(json!([first(), with(second(), "accepted", json!(false))])),
            answered(json!([first(), {"request_id": "r2", "external": "only"}])),
        ] {
            let shown = reply.to_string();
            assert!(batch_results(reply, &reads()).is_err(), "{shown}");
        }
    }
}

#[cfg(test)]
mod decision_queue_request_tests {
    use super::decision_queue_request;
    use crate::collaboration::ExternalCards;

    #[test]
    fn only_a_relay_read_carries_the_hint() {
        let origin = crate::decision_queue::operator_origin();
        for held in [None, Some("dq1:ab")] {
            let plain = decision_queue_request(&origin, 10, ExternalCards::Include, held, false);
            assert!(plain.get("relay").is_none(), "{plain}");
            assert_eq!(plain.get("if_unchanged").is_some(), held.is_some());
            let relayed = decision_queue_request(&origin, 10, ExternalCards::Include, held, true);
            assert_eq!(relayed["relay"], serde_json::json!(true));
            let mut without = relayed.clone();
            without.as_object_mut().unwrap().remove("relay");
            assert_eq!(without, plain, "the hint is the only difference");
            assert!(relayed.get("via_fleet").is_none());
        }
        let hidden = decision_queue_request(&origin, 10, ExternalCards::Hide, None, true);
        assert!(hidden.get("external").is_some() && hidden["relay"] == true);
    }
}

impl Client {
    /// A paired device's capture of the exact pane `pane`, taken by the
    /// daemon and redacted there
    /// ([`crate::ipc::RequestBody::DeviceCapture`]); `None` when the pane
    /// shows nothing the backend can capture.
    pub async fn device_capture(
        &self,
        pane: &crate::topology::PaneKey,
    ) -> Result<Option<String>, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "device_capture", "pane": pane,
        });
        let resp = self.call_checked(&req).await?;
        Ok(resp["capture"].as_str().map(str::to_owned))
    }

    /// Fleet-wide Your turn for the local operator.
    pub async fn home_turn(&self) -> Result<serde_json::Value, RuntimeError> {
        self.read_home_turn(false).await
    }

    /// The expanded operator status includes a one-line title for each card.
    pub async fn home_turn_details(&self) -> Result<serde_json::Value, RuntimeError> {
        self.read_home_turn(true).await
    }

    async fn read_home_turn(&self, details: bool) -> Result<serde_json::Value, RuntimeError> {
        let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "home_turn", "details": details});
        let response = self
            .call_with_timeout(&request, Duration::from_secs(9))
            .await?;
        if !response["ok"].as_bool().unwrap_or(false) {
            return Err(super::response_error(&response));
        }
        field(&response, "home_turn")
    }

    pub async fn home_why(
        &self,
        hosts: Option<&[String]>,
    ) -> Result<serde_json::Value, RuntimeError> {
        let request =
            serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "home_why", "hosts": hosts});
        self.older_response(&request, "home_turn", Duration::from_secs(35))
            .await
    }

    pub async fn home_older(
        &self,
        request: &crate::collaboration::older::Request,
    ) -> Result<crate::collaboration::older::Outcome, RuntimeError> {
        let request = serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "home_older", "surface": "cli",
            "request": request,
        });
        self.older_response(&request, "home_older", Duration::from_secs(35))
            .await
    }

    pub async fn home_triage(
        &self,
        batch: &crate::home_board::triage::Batch,
    ) -> Result<Vec<crate::home_board::triage::Receipt>, RuntimeError> {
        let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "home_triage", "request": batch});
        self.older_response(&request, "home_triage", Duration::from_secs(35))
            .await
    }

    /// Dismiss seen: preview, dismiss exactly the rows shown, or undo.
    pub async fn home_dismiss_seen(
        &self,
        request: &crate::home_board::dismiss::Request,
    ) -> Result<crate::home_board::dismiss::Outcome, RuntimeError> {
        let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "home_dismiss_seen", "request": request});
        self.older_response(&request, "home_dismiss_seen", Duration::from_secs(35))
            .await
    }

    pub async fn home_outside(
        &self,
        change: &crate::collaboration::outside::Change,
    ) -> Result<(), RuntimeError> {
        let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "home_outside", "request": change});
        self.waiting_response(&request).await
    }

    pub async fn decision_outside(
        &self,
        action: &crate::collaboration::outside::OnHost,
    ) -> Result<(), RuntimeError> {
        let request = serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "decision_outside", "action": action});
        self.waiting_response(&request).await
    }

    async fn waiting_response(&self, request: &serde_json::Value) -> Result<(), RuntimeError> {
        let response = self
            .call_with_timeout(request, Duration::from_secs(35))
            .await?;
        if response["ok"] == true {
            Ok(())
        } else {
            Err(super::response_error(&response))
        }
    }

    pub async fn decision_older(
        &self,
        action: &crate::collaboration::older::OnHost,
    ) -> Result<Vec<crate::collaboration::older::Receipt>, RuntimeError> {
        let request = serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "decision_older", "action": action,
        });
        self.older_response(&request, "decision_older", Duration::from_secs(9))
            .await
    }

    async fn older_response<T: serde::de::DeserializeOwned>(
        &self,
        request: &serde_json::Value,
        name: &str,
        timeout: Duration,
    ) -> Result<T, RuntimeError> {
        let response = self.call_with_timeout(request, timeout).await?;
        if !response["ok"].as_bool().unwrap_or(false) {
            return Err(super::response_error(&response));
        }
        field(&response, name)
    }

    /// Store a deferral for the card revision the local operator read.
    pub async fn home_later(
        &self,
        id: &str,
        revision: &str,
        choice: Option<&str>,
        tomorrow: Option<&str>,
    ) -> Result<(), RuntimeError> {
        let request = serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "home_later",
            "request": {"id": id, "revision": revision, "choice": choice, "tomorrow": tomorrow},
        });
        let response = self
            .call_with_timeout(&request, Duration::from_secs(9))
            .await?;
        if response["ok"].as_bool().unwrap_or(false) {
            Ok(())
        } else {
            Err(super::response_error(&response))
        }
    }

    /// Record a claim that a result needs review. Requires `review_items_v1`.
    pub async fn review_create(&self, review: &NewReview) -> Result<ReviewItem, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_create",
            "review": review,
        });
        // The daemon may run the Work's declared checks first.
        let response = self
            .call_with_timeout(&req, crate::work_verify::VERIFY_CALL_TIMEOUT)
            .await?;
        if !response["ok"].as_bool().unwrap_or(false) {
            return Err(super::response_error(&response));
        }
        field(&response, "review_item")
    }

    /// Open one result held by this daemon. The Fleet controller handles
    /// host routing before handing off the ID to the source relay.
    pub async fn review_evidence_diff(
        &self,
        review_id: &str,
    ) -> Result<crate::review_evidence::ReviewEvidenceDiff, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_evidence_diff",
            "review_id": review_id,
        });
        let response = self.call_with_timeout(&req, Duration::from_secs(5)).await?;
        if !response["ok"].as_bool().unwrap_or(false) {
            return Err(super::response_error(&response));
        }
        field(&response, "review_evidence_diff")
    }

    /// `device`: a paired device's read relayed over Fleet; the daemon
    /// redacts its external row ids from the receipt.
    pub async fn review_submission_check(
        &self,
        check: &crate::decision::ReviewSubmissionCheck,
        device: bool,
    ) -> Result<serde_json::Value, RuntimeError> {
        let request = serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "review_submission_check", "check": check,
            "device": device,
        });
        field(
            &self.call_checked(&request).await?,
            "review_submission_check",
        )
    }

    pub async fn start_recovery(
        &self,
        recovery: &crate::collaboration::start_failed::StartRecovery,
        target: &crate::NodeId,
    ) -> Result<crate::collaboration::CollaborationRequest, RuntimeError> {
        let request = serde_json::json!({
            "protocol": PROTOCOL_VERSION, "kind": "start_recovery", "recovery": recovery, "target": target,
        });
        field(&self.call_checked(&request).await?, "collaboration_request")
    }

    pub async fn review_get(&self, id: &str) -> Result<ReviewItem, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_get",
            "id": id,
        });
        field(&self.call_checked(&req).await?, "review_item")
    }

    pub async fn review_list(&self, query: &ReviewQuery) -> Result<ReviewPage, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_list",
            "open_only": query.open_only,
            "oldest_first": query.oldest_first,
            "limit": query.limit,
            "offset": query.offset,
        });
        let response = self.call_checked(&req).await?;
        Ok(ReviewPage {
            items: field(&response, "review_items")?,
            has_more: response["review_has_more"].as_bool().unwrap_or(false),
        })
    }

    /// Bounded aggregate under `deadline`, for status surfaces that must
    /// never stall.
    pub async fn review_summary_with_timeout(
        &self,
        deadline: Duration,
    ) -> Result<ReviewSummary, RuntimeError> {
        let req = serde_json::json!({ "protocol": PROTOCOL_VERSION, "kind": "review_summary" });
        let response = self.call_with_timeout(&req, deadline).await?;
        if !response["ok"].as_bool().unwrap_or(false) {
            return Err(super::response_error(&response));
        }
        field(&response, "review_summary")
    }

    /// Record a claim and its disposition together. Requires
    /// `review_record_v1` and an idempotency key on `review`.
    pub async fn review_record(
        &self,
        review: &NewReview,
        disposition: DispositionKind,
        note: Option<&str>,
    ) -> Result<ReviewItem, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_record",
            "review": review,
            "disposition": disposition,
            "note": note,
        });
        // Like review_create, the daemon may run the Work's checks first.
        let response = self
            .call_with_timeout(&req, crate::work_verify::VERIFY_CALL_TIMEOUT)
            .await?;
        if !response["ok"].as_bool().unwrap_or(false) {
            return Err(super::response_error(&response));
        }
        field(&response, "review_item")
    }

    pub async fn review_dispose(
        &self,
        id: &str,
        disposition: impl Into<crate::review::ReviewAction>,
        by: &ReviewActor,
        note: Option<&str>,
    ) -> Result<ReviewItem, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_dispose",
            "id": id,
            "disposition": disposition.into(),
            "by": by,
            "note": note,
        });
        field(&self.call_checked(&req).await?, "review_item")
    }

    /// [`Self::review_dispose`] under a person's client key, checked in the
    /// store's transaction (`decision_submission_v1`).
    pub async fn review_dispose_submitted(
        &self,
        id: &str,
        disposition: impl Into<crate::review::ReviewAction>,
        by: &ReviewActor,
        note: Option<&str>,
        generation: Option<u64>,
        submission: &crate::decision::Submission,
    ) -> Result<ReviewItem, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "review_dispose_submitted",
            "id": id,
            "disposition": disposition.into(),
            "by": by,
            "note": note,
            "generation": generation,
            "submission": submission,
        });
        field(&self.call_checked(&req).await?, "review_item")
    }
}

impl Client {
    /// Subscribe to content-free decision-queue invalidations: every
    /// [`Self::collaboration_subscribe`] signal plus review changes. The
    /// revision is meaningful on this stream only. Requires
    /// `decision_subscribe_v1`; an older daemon refuses the subscription.
    pub async fn decision_subscribe(&self) -> Result<CollaborationUpdateStream, RuntimeError> {
        tokio::time::timeout(
            CLIENT_CALL_TIMEOUT,
            self.revision_subscribe_inner(
                &serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "decision_subscribe"}),
            ),
        )
        .await
        .map_err(|_| RuntimeError::Timeout(CLIENT_CALL_TIMEOUT))?
    }

    /// Everything pending on the person, in one ordered list. Requires
    /// `decision_queue_v1`.
    /// Human requests come back only for a console `origin`.
    pub async fn decision_queue(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
    ) -> Result<crate::decision_queue::PendingQueue, RuntimeError> {
        self.decision_queue_filtered(origin, limit, crate::collaboration::ExternalCards::Include)
            .await
    }

    /// [`Self::decision_queue`] with external participants' cards left out
    /// or alone. The default is not sent; an older tendd ignores the field
    /// and answers the whole queue.
    pub async fn decision_queue_filtered(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
        external: crate::collaboration::ExternalCards,
    ) -> Result<crate::decision_queue::PendingQueue, RuntimeError> {
        let req = decision_queue_request(origin, limit, external, None, false);
        field(&self.call_checked(&req).await?, "decision_queue")
    }

    /// [`Self::decision_queue_filtered`], as `tend relay` reading for a Fleet
    /// controller: the read is tagged for the audit ledger only
    /// (`decision_relay`). The tag is caller-declared and changes nothing
    /// the daemon answers; an older daemon ignores it.
    pub async fn decision_queue_filtered_for_relay(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
        external: crate::collaboration::ExternalCards,
    ) -> Result<crate::decision_queue::PendingQueue, RuntimeError> {
        let req = decision_queue_request(origin, limit, external, None, true);
        field(&self.call_checked(&req).await?, "decision_queue")
    }

    /// [`Self::decision_queue_if_changed`], tagged as a relay read like
    /// [`Self::decision_queue_filtered_for_relay`].
    pub async fn decision_queue_if_changed_for_relay(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
        external: crate::collaboration::ExternalCards,
        if_unchanged: &str,
    ) -> Result<Option<crate::decision_queue::PendingQueue>, RuntimeError> {
        let req = decision_queue_request(origin, limit, external, Some(if_unchanged), true);
        conditional_queue(&self.call_checked(&req).await?, if_unchanged)
    }

    /// Several filters' [`Self::decision_queue_if_changed_for_relay`] in one
    /// request, as the operator console: one result per read, in their
    /// order, each its own success or error. `None` asks the caller to read
    /// one at a time: the daemon on this connection has no
    /// `decision_queue_batch_v1` (nothing was sent), or it said the reply
    /// would not fit one line. Every other failure is an error, never
    /// retried here.
    pub async fn decision_queues_for_relay(
        &self,
        reads: &[DecisionQueueBatchRead],
    ) -> Result<Option<Vec<DecisionQueueBatchResult>>, RuntimeError> {
        let first = reads.first().map_or("", |read| read.request_id.as_str());
        crate::fleet::validate_decision_batch(first, reads).map_err(RuntimeError::Daemon)?;
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_queues",
            "origin": crate::decision_queue::operator_origin(),
            "reads": reads,
        });
        self.call_if_listed(
            DECISION_QUEUE_BATCH_CAPABILITY,
            &batch_filter_capabilities(reads),
            &req,
            DECISION_QUEUE_BATCH_TIMEOUT,
        )
        .await?
        .map_or(Ok(None), |response| batch_results(response, reads))
    }

    /// A conditional [`Self::decision_queue`]: `None` when the daemon's fresh
    /// read is still the queue `if_unchanged` names, the queue otherwise. A
    /// daemon without the validator ignores it and answers in full. With
    /// external participants' cards left out or alone
    /// ([`Self::decision_queue_filtered`]): the token is of that read.
    pub async fn decision_queue_if_changed(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
        external: crate::collaboration::ExternalCards,
        if_unchanged: &str,
    ) -> Result<Option<crate::decision_queue::PendingQueue>, RuntimeError> {
        let req = decision_queue_request(origin, limit, external, Some(if_unchanged), false);
        conditional_queue(&self.call_checked(&req).await?, if_unchanged)
    }

    /// Decided review items and answered human requests, newest first.
    /// Requires `decision_queue_v1`.
    pub async fn decision_history(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
    ) -> Result<crate::decision_queue::DecisionHistory, RuntimeError> {
        self.decision_history_with(origin, limit, false).await
    }

    /// [`Self::decision_history`], also listing tend's own closures when
    /// `include_closures` (needs `decision_history_closures_v1`; an older
    /// daemon ignores the flag and sends the plain history).
    pub async fn decision_history_with(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
        include_closures: bool,
    ) -> Result<crate::decision_queue::DecisionHistory, RuntimeError> {
        self.decision_history_filtered(origin, limit, include_closures, false)
            .await
    }

    /// [`Self::decision_history_with`], leaving external participants'
    /// cards out when `hide_external` (sent only then).
    pub async fn decision_history_filtered(
        &self,
        origin: &crate::collaboration::CollaborationOrigin,
        limit: usize,
        include_closures: bool,
        hide_external: bool,
    ) -> Result<crate::decision_queue::DecisionHistory, RuntimeError> {
        let mut req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_history",
            "limit": limit,
            "origin": origin,
            "include_closures": include_closures,
        });
        if hide_external {
            req["hide_external"] = serde_json::json!(true);
        }
        field(&self.call_checked(&req).await?, "decision_history")
    }
}

impl Client {
    /// Close tendd's own human items that can no longer matter, as the
    /// operator, or with `apply` false only report them. Requires
    /// `system_ask_cleanup_v1`.
    pub async fn system_ask_cleanup(
        &self,
        apply: bool,
    ) -> Result<crate::collaboration::system_asks::SystemAskCleanup, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "system_ask_cleanup",
            "apply": apply,
            "origin": crate::decision_queue::operator_origin(),
        });
        field(&self.call_checked(&req).await?, "system_ask_cleanup")
    }
}

impl Client {
    /// Keep one unanswerable question in the person's turn through its
    /// current episode (`subject_check_v1`).
    pub async fn decision_keep(
        &self,
        request_id: &str,
        episode: &str,
    ) -> Result<crate::collaboration::subject_check::KeepOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_keep",
            "request_id": request_id,
            "episode": episode,
            "origin": crate::decision_queue::operator_origin(),
        });
        field(&self.call_checked(&req).await?, "decision_keep")
    }

    /// Close exactly these `(request id, episode)` pairs as the person, from
    /// `surface` (`close_unanswerable_v1`). Pairs that no longer qualify are
    /// skipped and reported.
    pub async fn decision_close_unanswerable(
        &self,
        items: &[crate::collaboration::subject_check::CloseItem],
        surface: &str,
    ) -> Result<crate::collaboration::subject_check::CloseOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_close_unanswerable",
            "items": items,
            "origin": crate::decision_queue::operator_origin(),
            "by_label": surface,
        });
        field(
            &self.call_checked(&req).await?,
            "decision_close_unanswerable",
        )
    }

    /// Decline one open question as the operator console
    /// (`decision_decline_v1`), only while it is still at `generation`.
    /// Its asker gets `note`, or the standard declined reply.
    pub async fn decision_decline(
        &self,
        request_id: &str,
        generation: u64,
        note: Option<&str>,
    ) -> Result<crate::decision_queue::DeclineReceipt, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_decline",
            "request_id": request_id,
            "generation": generation,
            "note": note,
            "origin": crate::decision_queue::operator_origin(),
        });
        field(&self.call_checked(&req).await?, "decision_decline")
    }
}

/// Long enough for both Fleet round trips the daemon may make (read the
/// episode there, then send the decision), each bounded by
/// `fleet_decisions::FLEET_WRITE_TIMEOUT`, and the local overhead: a client
/// that gave up sooner would report a failure for a decision the daemon
/// then applies.
const ON_HOST_TIMEOUT: Duration =
    Duration::from_secs(2 * crate::fleet_decisions::FLEET_WRITE_TIMEOUT.as_secs() + 10);

impl Client {
    async fn call_on_host(
        &self,
        req: &serde_json::Value,
    ) -> Result<serde_json::Value, RuntimeError> {
        let response = self.call_with_timeout(req, ON_HOST_TIMEOUT).await?;
        if response["ok"].as_bool().unwrap_or(false) {
            Ok(response)
        } else {
            Err(super::response_error(&response))
        }
    }

    /// Keep `request_id` on Fleet host `host`, as the person
    /// (`decision_on_host_v1`). Without `episode`, the one it is folded in
    /// there now.
    pub async fn decision_keep_on_host(
        &self,
        host: &str,
        request_id: &str,
        episode: Option<&str>,
    ) -> Result<crate::collaboration::subject_check::KeepOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_keep_on_host",
            "host": host,
            "request_id": request_id,
            "episode": episode,
            "origin": crate::decision_queue::operator_origin(),
        });
        field(&self.call_on_host(&req).await?, "decision_keep")
    }

    /// Close `request_id` on Fleet host `host`, as the person, exactly as
    /// Close all would there (`decision_on_host_v1`).
    pub async fn decision_close_on_host(
        &self,
        host: &str,
        request_id: &str,
        episode: Option<&str>,
    ) -> Result<crate::collaboration::subject_check::CloseOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_close_on_host",
            "host": host,
            "request_id": request_id,
            "episode": episode,
            "origin": crate::decision_queue::operator_origin(),
        });
        field(
            &self.call_on_host(&req).await?,
            "decision_close_unanswerable",
        )
    }
}

impl Client {
    /// Apply a Fleet Keep on this host, as the operator, recording where it
    /// came from in the collaboration audit.
    pub async fn decision_keep_from_fleet(
        &self,
        keep: &crate::fleet::FleetDecisionKeep,
    ) -> Result<crate::collaboration::subject_check::KeepOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "fleet_decision_keep",
            "request_id": keep.id,
            "episode": keep.episode,
            "origin": crate::decision_queue::operator_origin(),
            "via_fleet": crate::collaboration_audit::FleetVia {
                controller: keep.controller.clone(),
                actor: keep.actor.clone(),
                surface: keep.surface.clone(),
                device: keep.device,
            },
        });
        field(&self.call_checked(&req).await?, "decision_keep")
    }

    /// Apply a Fleet Close all on this host, as the operator: each closure
    /// records the person's own surface and `actor`, and the audit where it
    /// came from.
    pub async fn decision_close_unanswerable_from_fleet(
        &self,
        close: &crate::fleet::FleetCloseUnanswerable,
    ) -> Result<crate::collaboration::subject_check::CloseOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "fleet_decision_close_unanswerable",
            "items": close.items,
            "origin": crate::decision_queue::operator_origin(),
            "by_label": close.surface,
            "actor": close.actor,
            "via_fleet": crate::collaboration_audit::FleetVia {
                controller: close.controller.clone(),
                actor: close.actor.clone(),
                surface: close.surface.clone(),
                device: close.device,
            },
        });
        field(
            &self.call_checked(&req).await?,
            "decision_close_unanswerable",
        )
    }
}

impl Client {
    /// Apply a Fleet review decision on this host, as the operator, and
    /// say exactly how it ended: the option must be one the item offers,
    /// and the item must end up holding this disposition and note (a
    /// repeat of it is a replay; anything else already recorded is a
    /// conflict). The relay's side of `fleet_review_dispose_v1`.
    ///
    /// Works against an older daemon too: its `review_dispose` keeps an
    /// existing same-kind decision whatever the note, so the outcome is
    /// judged from the item it returns, not from the call succeeding.
    pub async fn review_dispose_exactly(
        &self,
        request: &crate::fleet::FleetReviewDispose,
    ) -> Result<crate::fleet::FleetReviewOutcome, RuntimeError> {
        use crate::fleet::FleetReviewOutcome as Outcome;
        let not_found = |error: &RuntimeError| matches!(error, RuntimeError::Daemon(message) if message.contains("no review item"));
        let before = match self.review_get(&request.id).await {
            Ok(item) => item,
            Err(error) if not_found(&error) => {
                return Ok(Outcome::NotFound {
                    message: format!("no review item {}", request.id),
                });
            }
            Err(error) => return Err(error),
        };
        if let Some(option) = &request.option {
            if !before.offers(option) {
                return Ok(Outcome::Invalid {
                    message: "that option is not one this item offers".into(),
                });
            }
        }
        let note = crate::review::decision_note(request.option.as_deref(), request.note.as_deref());
        if let Some(submission) = &request.submission {
            return self
                .review_dispose_under(request, &before, note.as_deref(), submission)
                .await;
        }
        if before.decided_as(request.disposition.kind(), note.as_deref()) {
            return Ok(Outcome::Recorded {
                item: Box::new(before),
                replay: true,
            });
        }
        if let Some(existing) = &before.disposition {
            return Ok(Outcome::Conflict {
                item: None,
                message: format!(
                    "review {} is already {}",
                    request.id,
                    existing.kind.as_str()
                ),
            });
        }
        let by = ReviewActor {
            kind: crate::review::ActorKind::User,
            label: Some(request.by.clone()),
        };
        let result = self
            .review_dispose(&request.id, request.disposition, &by, note.as_deref())
            .await;
        // Read back what the store holds: another decision may have landed
        // first, and an older daemon returns that one as if it were ours.
        let after = match result {
            Ok(item) => item,
            Err(RuntimeError::Daemon(message)) if message.contains("invalid review request") => {
                return Ok(Outcome::Invalid { message });
            }
            Err(error) => match self.review_get(&request.id).await {
                Ok(item) if item.disposition.is_some() => item,
                _ => return Err(error),
            },
        };
        if after.id != request.id {
            return Err(RuntimeError::Daemon(format!(
                "asked to decide review {} and got {}",
                request.id, after.id
            )));
        }
        Ok(
            if after.decided_as(request.disposition.kind(), note.as_deref()) {
                // The same decision by someone else won the race: a replay of
                // theirs, not a new one in this person's name.
                let replay = after
                    .disposition
                    .as_ref()
                    .is_some_and(|existing| existing.by != by);
                Outcome::Recorded {
                    item: Box::new(after),
                    replay,
                }
            } else {
                Outcome::Conflict {
                    item: None,
                    message: match &after.disposition {
                        Some(existing) => {
                            format!(
                                "review {} is already {}",
                                request.id,
                                existing.kind.as_str()
                            )
                        }
                        None => format!("review {} was not decided", request.id),
                    },
                }
            },
        )
    }
}

impl Client {
    /// The relay's side of a keyed review decision: the store checks the
    /// generation and the key itself; what it holds after is the answer.
    async fn review_dispose_under(
        &self,
        request: &crate::fleet::FleetReviewDispose,
        before: &ReviewItem,
        note: Option<&str>,
        submission: &crate::decision::Submission,
    ) -> Result<crate::fleet::FleetReviewOutcome, RuntimeError> {
        use crate::fleet::FleetReviewOutcome as Outcome;
        let by = ReviewActor {
            kind: crate::review::ActorKind::User,
            label: Some(request.by.clone()),
        };
        match self
            .review_dispose_submitted(
                &request.id,
                request.disposition,
                &by,
                note,
                request.generation,
                submission,
            )
            .await
        {
            Ok(item) if item.id == request.id => Ok(Outcome::Recorded {
                replay: before.disposition.is_some(),
                item: Box::new(item),
            }),
            Ok(item) => Err(RuntimeError::Daemon(format!(
                "asked to decide review {} and got {}",
                request.id, item.id
            ))),
            Err(RuntimeError::Daemon(message)) if message.contains("invalid review request") => {
                Ok(Outcome::Invalid { message })
            }
            Err(RuntimeError::Daemon(message)) if message.contains(" is generation ") => {
                Ok(Outcome::Changed {
                    message,
                    generation: before.generation,
                })
            }
            Err(RuntimeError::Daemon(message)) if message.contains("is already") => {
                let item = self.review_get(&request.id).await.ok().map(Box::new);
                Ok(Outcome::Conflict { message, item })
            }
            Err(error) => Err(error),
        }
    }

    /// Record that the person saw the FYI `request_id`, from `surface`
    /// (`collaboration_fyi_v1`). Refused on a decision.
    pub async fn decision_seen(
        &self,
        request_id: &str,
        surface: &str,
    ) -> Result<crate::collaboration::fyi::SeenOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_seen",
            "request_id": request_id,
            "origin": crate::decision_queue::operator_origin(),
            "by_label": surface,
        });
        field(&self.call_checked(&req).await?, "decision_seen")
    }

    /// Seen for `request_id` on Fleet host `host`, as the person.
    pub async fn decision_seen_on_host(
        &self,
        host: &str,
        request_id: &str,
    ) -> Result<crate::collaboration::fyi::SeenOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "decision_seen_on_host",
            "host": host,
            "request_id": request_id,
            "origin": crate::decision_queue::operator_origin(),
        });
        field(&self.call_on_host(&req).await?, "decision_seen")
    }

    /// Apply a Fleet Seen on this host, as the operator, recording where it
    /// came from in the collaboration audit.
    pub async fn decision_seen_from_fleet(
        &self,
        seen: &crate::fleet::FleetDecisionSeen,
    ) -> Result<crate::collaboration::fyi::SeenOutcome, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "fleet_decision_seen",
            "request_id": seen.id,
            "origin": crate::decision_queue::operator_origin(),
            "by_label": seen.surface,
            "actor": seen.actor,
            "via_fleet": crate::collaboration_audit::FleetVia {
                controller: seen.controller.clone(),
                actor: seen.actor.clone(),
                surface: seen.surface.clone(),
                device: seen.device,
            },
        });
        field(&self.call_checked(&req).await?, "decision_seen")
    }
}

impl Client {
    /// Open the Your turn item for a task that did not start
    /// (`start_failed_card_v1`).
    pub async fn start_failed(
        &self,
        report: &crate::collaboration::start_failed::StartFailureReport,
    ) -> Result<(), RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "start_failed",
            "report": report,
        });
        self.call_checked(&req).await.map(|_| ())
    }

    /// The task's agent started: close its "did not start" item.
    pub async fn start_settled(
        &self,
        identity: &crate::work::WorkIdentity,
        attempt: Option<u64>,
    ) -> Result<(), RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "start_settled",
            "identity": identity,
            "attempt": attempt,
        });
        self.call_checked(&req).await.map(|_| ())
    }
}

#[cfg(test)]
mod conditional_queue_tests {
    use super::conditional_queue;
    use crate::decision_queue::{assemble_queue, queue_token};
    use serde_json::json;

    #[test]
    fn unchanged_full_and_older_daemon_replies() {
        let queue = assemble_queue(&[], &[], Vec::new(), 100);
        let token = queue_token(&queue).unwrap();
        let unchanged =
            json!({"ok": true, "decision_queue_token": token, "decision_queue_unchanged": true});
        assert_eq!(conditional_queue(&unchanged, &token).unwrap(), None);
        // A new daemon's changed reply and an older daemon's plain one.
        let changed =
            json!({"ok": true, "decision_queue": queue, "decision_queue_token": "dq1:new"});
        assert_eq!(
            conditional_queue(&changed, &token).unwrap().as_ref(),
            Some(&queue)
        );
        let older = json!({"ok": true, "decision_queue": queue});
        assert_eq!(
            conditional_queue(&older, &token).unwrap().as_ref(),
            Some(&queue)
        );
    }

    #[test]
    fn an_unchanged_claim_must_name_the_sent_token() {
        let queue = assemble_queue(&[], &[], Vec::new(), 100);
        for reply in [
            json!({"ok": true, "decision_queue_token": "dq1:other", "decision_queue_unchanged": true}),
            json!({"ok": true, "decision_queue_unchanged": true}),
            json!({"ok": true, "decision_queue": queue, "decision_queue_token": "dq1:a", "decision_queue_unchanged": true}),
        ] {
            assert!(conditional_queue(&reply, "dq1:a").is_err(), "{reply}");
        }
    }
}
