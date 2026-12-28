//! Filtered decision queue reads of one connection sent as one request.
//!
//! The dashboard reads a host's `hide`, `only` and `ordinary` pages at about
//! the same time. To a relay that takes [`FLEET_DECISION_BATCH_CAPABILITY`]
//! those reads leave together; each keeps its own request id, token, pending
//! entry and cache page.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tend::fleet::{
    validate_decision_batch, DecisionQueueBatchRead, DecisionQueueBatchResult, RelayRequest,
    FLEET_DECISION_BATCH_CAPABILITY,
};

use super::{complete_error, complete_result, send_request, Connected, PendingRequest};

/// How long the first read waits for others, from when it was held. Later
/// reads never extend it.
const DECISION_BATCH_WINDOW: Duration = Duration::from_millis(2);

/// One read for each external-cards filter that can be batched.
const DECISION_BATCH_READS: usize = 3;

/// The reads held for the next batch, already registered as pending.
pub(super) struct DecisionBatcher {
    window: Duration,
    held: Option<HeldReads>,
}

/// Never empty.
struct HeldReads {
    due: Instant,
    reads: Vec<DecisionQueueBatchRead>,
}

impl Default for DecisionBatcher {
    fn default() -> Self {
        Self {
            window: DECISION_BATCH_WINDOW,
            held: None,
        }
    }
}

impl DecisionBatcher {
    /// When the held reads must leave, if any are held.
    pub(super) fn due(&self) -> Option<Instant> {
        self.held.as_ref().map(|held| held.due)
    }

    /// Drops the held reads nobody waits for any more.
    pub(super) fn retain_pending(&mut self, pending: &HashMap<String, PendingRequest>) {
        if let Some(held) = &mut self.held {
            held.reads
                .retain(|read| pending.contains_key(&read.request_id));
            if held.reads.is_empty() {
                self.held = None;
            }
        }
    }
}

impl HeldReads {
    fn takes(&self, read: &DecisionQueueBatchRead) -> bool {
        self.reads
            .iter()
            .all(|held| held.limit == read.limit && held.external != read.external)
    }
}

impl Connected {
    /// Sends `request`, or holds it for the current batch when it is a
    /// filtered decision queue read and the relay takes batches.
    pub(super) async fn dispatch(&mut self, request: RelayRequest) -> Result<(), String> {
        match request {
            RelayRequest::DecisionQueue {
                request_id,
                limit,
                if_unchanged,
                external,
            } if !external.is_include()
                && self
                    .hello
                    .capabilities
                    .iter()
                    .any(|capability| capability == FLEET_DECISION_BATCH_CAPABILITY) =>
            {
                self.hold_decision_read(DecisionQueueBatchRead {
                    request_id,
                    limit,
                    external,
                    if_unchanged,
                })
                .await
            }
            request => self.send(&request).await,
        }
    }

    /// Writes `request` now, after any reads held before it.
    pub(super) async fn send(&mut self, request: &RelayRequest) -> Result<(), String> {
        self.flush_decision_batch().await?;
        send_request(&mut self.stdin, request).await
    }

    async fn hold_decision_read(&mut self, read: DecisionQueueBatchRead) -> Result<(), String> {
        if self
            .decision_batch
            .held
            .as_ref()
            .is_some_and(|held| !held.takes(&read))
        {
            self.flush_decision_batch().await?;
        }
        let window = self.decision_batch.window;
        let held = self.decision_batch.held.get_or_insert_with(|| HeldReads {
            due: Instant::now() + window,
            reads: Vec::with_capacity(DECISION_BATCH_READS),
        });
        held.reads.push(read);
        if held.reads.len() >= DECISION_BATCH_READS {
            self.flush_decision_batch().await?;
        }
        Ok(())
    }

    /// Writes the held reads: one alone as the ordinary request, more as a
    /// batch.
    pub(super) async fn flush_decision_batch(&mut self) -> Result<(), String> {
        let Some(HeldReads { reads, .. }) = self.decision_batch.held.take() else {
            return Ok(());
        };
        if reads.len() > 1 {
            let request_id = reads[0].request_id.clone();
            match validate_decision_batch(&request_id, &reads) {
                Ok(()) => {
                    let request = RelayRequest::DecisionQueues { request_id, reads };
                    return send_request(&mut self.stdin, &request).await;
                }
                Err(error) => {
                    tracing::warn!(%error, "decision queue reads sent one by one");
                }
            }
        }
        for read in reads {
            let request = RelayRequest::DecisionQueue {
                request_id: read.request_id,
                limit: read.limit,
                if_unchanged: read.if_unchanged,
                external: read.external,
            };
            send_request(&mut self.stdin, &request).await?;
        }
        Ok(())
    }
}

/// Answers each read of a batch reply on its own: one that expired, or whose
/// result is not what it asked for, leaves the others alone.
pub(super) fn complete_batch(
    alias: &str,
    results: Vec<DecisionQueueBatchResult>,
    connected: &mut Connected,
    pending: &mut HashMap<String, PendingRequest>,
) {
    for DecisionQueueBatchResult {
        request_id,
        external,
        result,
    } in results
    {
        let Some(request) = pending.get(&request_id) else {
            tracing::debug!(host = %alias, "decision queue result for a read no longer pending");
            continue;
        };
        let Some(read) = &request.decision_queue else {
            tracing::warn!(host = %alias, "decision queue result for another kind of request");
            continue;
        };
        if read.limit.external != external {
            tracing::warn!(host = %alias, "decision queue result under another filter");
            if let Some(request) = pending.remove(&request_id) {
                request.fail(
                    "decision queue: the host answered for other cards than were asked for; read again"
                        .into(),
                );
            }
            continue;
        }
        match result {
            Ok(result) => complete_result(&request_id, *result, connected, pending),
            // The code a relay gives a failed read sent on its own.
            Err(message) => complete_error(
                alias,
                &request_id,
                "request_failed",
                &message,
                connected,
                pending,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use tend::collaboration::ExternalCards::{self, Hide, Include, Only, Ordinary};
    use tend::fleet::{
        FleetCommandResult, FleetOperation, HostAccessMode, RelayFrame,
        FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY, FLEET_DECISION_ORDINARY_CAPABILITY,
        FLEET_DECISION_QUEUE_CAPABILITY, FLEET_DEVICE_REDACTION_CAPABILITY,
    };
    use tokio::sync::{broadcast, mpsc, oneshot};

    use super::super::tests::{host_task, recorded_connection};
    use super::super::{
        DecisionPage, DecisionQueueRead, DecisionQueueServe, HostCommand, PendingReply,
    };
    use super::*;

    /// Long enough that a test only passes when nothing waits for it.
    const NEVER: Duration = Duration::from_secs(3600);

    type Reply = oneshot::Receiver<Result<FleetCommandResult, String>>;

    /// A connection to a relay that takes every filter, and batches when
    /// `batches`; its requests are recorded in `requests`.
    fn connection(requests: &Path, batches: bool, window: Duration) -> Connected {
        let mut connected = recorded_connection(requests);
        connected.hello.capabilities = [
            FLEET_DECISION_QUEUE_CAPABILITY,
            FLEET_DECISION_EXTERNAL_FILTER_CAPABILITY,
            FLEET_DECISION_ORDINARY_CAPABILITY,
            FLEET_DEVICE_REDACTION_CAPABILITY,
        ]
        .into_iter()
        .chain(batches.then_some(FLEET_DECISION_BATCH_CAPABILITY))
        .map(str::to_owned)
        .collect();
        connected.decision_batch.window = window;
        connected
    }

    /// A served connection.
    struct Relay {
        commands: mpsc::Sender<HostCommand>,
        served: tokio::task::JoinHandle<Result<(), String>>,
        requests: PathBuf,
        _stop: broadcast::Sender<()>,
        _dir: tempfile::TempDir,
    }

    impl Relay {
        fn serve(batches: bool, window: Duration) -> Self {
            Self::serve_with_timeout(batches, window, 10)
        }

        fn serve_with_timeout(batches: bool, window: Duration, command_timeout_secs: u64) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let requests = dir.path().join("requests");
            let connected = connection(&requests, batches, window);
            let (commands, receiver) = mpsc::channel(8);
            let (stop, shutdown) = broadcast::channel(1);
            let mut task = host_task(HostAccessMode::Control);
            task.commands = receiver;
            task.shutdown = shutdown;
            task.fleet.refresh_secs = 3600;
            task.fleet.keepalive_secs = 3600;
            task.fleet.command_timeout_secs = command_timeout_secs;
            let served = tokio::spawn(async move {
                let mut desired = true;
                task.serve_connection(connected, &mut desired).await
            });
            Self {
                commands,
                served,
                requests,
                _stop: stop,
                _dir: dir,
            }
        }

        async fn command(&self, operation: FleetOperation) -> Reply {
            let (reply, response) = oneshot::channel();
            let command = HostCommand {
                expected_node: None,
                operation,
                answer_by: Instant::now() + Duration::from_secs(60),
                reply,
            };
            assert!(self.commands.send(command).await.is_ok());
            response
        }

        async fn read(&self, limit: usize, external: ExternalCards) -> Reply {
            self.command(FleetOperation::DecisionQueue { limit, external })
                .await
        }

        /// The first `count` requests after the initial snapshot.
        async fn sent(&self, count: usize) -> Vec<RelayRequest> {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let sent = recorded(&self.requests);
                    if sent.len() > count {
                        assert!(matches!(sent[0], RelayRequest::Snapshot { .. }));
                        break sent.into_iter().skip(1).collect();
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the requests are sent")
        }

        /// Disconnects; every request the connection ever sent after the
        /// initial snapshot.
        async fn disconnect(self) -> Vec<RelayRequest> {
            let _answer = self.command(FleetOperation::Disconnect).await;
            self.served.await.unwrap().unwrap();
            recorded(&self.requests).into_iter().skip(1).collect()
        }
    }

    /// The complete requests recorded so far.
    fn recorded(requests: &Path) -> Vec<RelayRequest> {
        std::fs::read_to_string(requests)
            .unwrap_or_default()
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn filters(request: &RelayRequest) -> Vec<ExternalCards> {
        match request {
            RelayRequest::DecisionQueues { request_id, reads } => {
                assert_eq!(request_id, &reads[0].request_id);
                reads.iter().map(|read| read.external).collect()
            }
            other => panic!("not a batch: {other:?}"),
        }
    }

    fn single(request: &RelayRequest) -> (usize, ExternalCards) {
        match request {
            RelayRequest::DecisionQueue {
                limit, external, ..
            } => (*limit, *external),
            other => panic!("not a single read: {other:?}"),
        }
    }

    fn pending_read(external: ExternalCards) -> (PendingRequest, Reply) {
        let (reply, response) = oneshot::channel();
        let mut request = PendingRequest::new(PendingReply::Command(reply), NEVER);
        let page = DecisionPage {
            limit: 100,
            external,
        };
        request.decision_queue = Some(DecisionQueueRead::of(&HashMap::new(), page));
        (request, response)
    }

    fn request(id: &str, external: ExternalCards) -> RelayRequest {
        RelayRequest::DecisionQueue {
            request_id: id.into(),
            limit: 100,
            if_unchanged: None,
            external,
        }
    }

    #[tokio::test]
    async fn three_filtered_reads_leave_as_one_request_without_waiting() {
        let relay = Relay::serve(true, NEVER);
        let mut replies = Vec::new();
        for external in [Hide, Only, Ordinary] {
            replies.push(relay.read(100, external).await);
        }
        let sent = relay.sent(1).await;
        assert_eq!(filters(&sent[0]), [Hide, Only, Ordinary]);
        let RelayRequest::DecisionQueues { reads, .. } = &sent[0] else {
            unreachable!()
        };
        assert!(reads.iter().all(|read| read.limit == 100));
        let mut ids = reads
            .iter()
            .map(|read| &read.request_id)
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3, "each read keeps its own id");

        assert_eq!(relay.disconnect().await.len(), 1);
        for reply in replies {
            assert!(reply.await.unwrap().is_err(), "each waits for its answer");
        }
    }

    #[tokio::test]
    async fn a_lone_read_leaves_as_the_ordinary_request_after_the_window() {
        let relay = Relay::serve(true, DECISION_BATCH_WINDOW);
        let _reply = relay.read(100, Hide).await;
        let sent = relay.sent(1).await;
        assert_eq!(single(&sent[0]), (100, Hide));
    }

    #[tokio::test]
    async fn reads_that_cannot_be_batched_never_wait() {
        let relay = Relay::serve(false, NEVER);
        let mut replies = Vec::new();
        for external in [Hide, Only, Ordinary] {
            replies.push(relay.read(100, external).await);
        }
        let sent = relay.sent(3).await;
        assert_eq!(
            sent.iter().map(single).collect::<Vec<_>>(),
            [(100, Hide), (100, Only), (100, Ordinary)]
        );

        let relay = Relay::serve(true, NEVER);
        let _reply = relay.read(100, Include).await;
        assert_eq!(single(&relay.sent(1).await[0]), (100, Include));
    }

    #[tokio::test]
    async fn another_request_sends_the_held_reads_first_and_does_not_wait() {
        let relay = Relay::serve(true, NEVER);
        let _hide = relay.read(100, Hide).await;
        let _only = relay.read(100, Only).await;
        let _refresh = relay.command(FleetOperation::Refresh).await;
        let sent = relay.sent(2).await;
        assert_eq!(filters(&sent[0]), [Hide, Only]);
        assert!(matches!(sent[1], RelayRequest::Snapshot { .. }));
    }

    #[tokio::test]
    async fn another_limit_starts_a_new_batch_and_a_disconnect_drops_it() {
        let relay = Relay::serve(true, NEVER);
        let sent = relay.read(100, Hide).await;
        let held = relay.read(50, Only).await;
        assert_eq!(single(&relay.sent(1).await[0]), (100, Hide));
        assert_eq!(
            relay.disconnect().await.len(),
            1,
            "a held read never leaves"
        );
        for reply in [sent, held] {
            assert!(reply.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn a_held_read_that_times_out_is_answered_and_never_sent() {
        let relay = Relay::serve_with_timeout(true, NEVER, 1);
        let expired = relay.read(100, Hide).await;
        let error = tokio::time::timeout(Duration::from_secs(5), expired)
            .await
            .expect("a held read still times out")
            .unwrap()
            .unwrap_err();
        assert!(error.contains("timed out"), "{error}");

        // The connection goes on, without the expired read.
        let _only = relay.read(100, Only).await;
        let _refresh = relay.command(FleetOperation::Refresh).await;
        let sent = relay.sent(2).await;
        assert_eq!(single(&sent[0]), (100, Only));
        assert!(matches!(sent[1], RelayRequest::Snapshot { .. }));
    }

    #[tokio::test]
    async fn a_caller_that_leaves_takes_no_other_callers_read_with_it() {
        let relay = Relay::serve(true, NEVER);
        drop(relay.read(100, Hide).await);
        // Joins the held read: one of its own would send that one alone.
        let joined = relay.read(100, Hide).await;
        let only = relay.read(100, Only).await;
        let ordinary = relay.read(100, Ordinary).await;
        assert_eq!(filters(&relay.sent(1).await[0]), [Hide, Only, Ordinary]);

        assert_eq!(relay.disconnect().await.len(), 1);
        for reply in [joined, only, ordinary] {
            assert!(reply.await.unwrap().is_err(), "each is still answered");
        }
    }

    #[tokio::test]
    async fn an_expired_read_leaves_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let requests = dir.path().join("requests");
        let mut connected = connection(&requests, true, NEVER);
        connected.dispatch(request("gone", Hide)).await.unwrap();
        let due = connected.decision_batch.due();
        connected.dispatch(request("kept", Only)).await.unwrap();
        assert!(due.is_some());
        assert_eq!(connected.decision_batch.due(), due, "the window is fixed");

        let (read, _reply) = pending_read(Only);
        let pending = HashMap::from([("kept".to_owned(), read)]);
        connected.decision_batch.retain_pending(&pending);
        connected.flush_decision_batch().await.unwrap();
        connected.dispatch(request("later", Hide)).await.unwrap();
        connected.decision_batch.retain_pending(&HashMap::new());
        assert_eq!(connected.decision_batch.due(), None);

        let Connected {
            mut child, stdin, ..
        } = connected;
        drop(stdin);
        child.wait().await.unwrap();
        let sent = recorded(&requests);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].request_id(), "kept");
        assert_eq!(single(&sent[0]), (100, Only));
    }

    #[tokio::test]
    async fn each_result_answers_only_the_read_it_matches() {
        let task = host_task(HostAccessMode::Observe);
        let dir = tempfile::tempdir().unwrap();
        let mut connected = connection(&dir.path().join("requests"), true, NEVER);
        let (hide, hidden) = pending_read(Hide);
        let (only, mismatched) = pending_read(Only);
        let (ordinary, failed) = pending_read(Ordinary);
        let (reply, mut other) = oneshot::channel();
        let mut pending = HashMap::from([
            ("hide".to_owned(), hide),
            ("only".to_owned(), only),
            ("ordinary".to_owned(), ordinary),
            (
                "other".to_owned(),
                PendingRequest::new(PendingReply::Command(reply), NEVER),
            ),
        ]);
        let answer = |id: &str, external| DecisionQueueBatchResult {
            request_id: id.into(),
            external,
            result: Ok(Box::new(FleetCommandResult::decision_queue_since(
                tend::decision_queue::assemble_queue(&[], &[], Vec::new(), 100),
                None,
            ))),
        };
        let results = vec![
            answer("expired", Hide),
            answer("other", Hide),
            answer("only", Hide),
            DecisionQueueBatchResult {
                request_id: "ordinary".into(),
                external: Ordinary,
                result: Err("store is busy".into()),
            },
            answer("hide", Hide),
        ];
        task.handle_frame(
            RelayFrame::DecisionQueues { results },
            &mut connected,
            &mut pending,
        )
        .await
        .unwrap();

        assert!(hidden.await.unwrap().unwrap().decision_queue.is_some());
        assert!(mismatched
            .await
            .unwrap()
            .unwrap_err()
            .contains("other cards"));
        assert_eq!(
            failed.await.unwrap().unwrap_err(),
            "remote request_failed: store is busy"
        );
        assert!(other.try_recv().is_err(), "not a read: still waiting");
        assert_eq!(pending.keys().collect::<Vec<_>>(), ["other"]);

        // Only the matched read is kept, under its own filter.
        assert_eq!(connected.decision_queues.len(), 1);
        for (external, kept) in [(Hide, true), (Only, false), (Ordinary, false)] {
            let page = DecisionPage {
                limit: 100,
                external,
            };
            let serve = connected
                .decision_reuse
                .serve(page, &pending, Instant::now());
            assert_eq!(matches!(serve, DecisionQueueServe::Fresh(_)), kept);
        }
    }
}
