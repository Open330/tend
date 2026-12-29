//! `decision_subscribe`: one content-free stream over mailbox and reviews.
use super::*;
use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};

async fn file_review(reviews: &ReviewStore, key: &str) {
    reviews
        .create(NewReview {
            target: ReviewTarget::Session {
                provider: Some("claude".into()),
                session_id: key.into(),
            },
            summary: "check the migration".into(),
            anchor: None,
            idempotency_key: Some(key.into()),
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: Some("impl".into()),
            },
            decision: None,
        })
        .await
        .unwrap();
}

/// A mailbox signal that touches no request row, which a requests-only
/// subscriber would not see.
async fn change_mailbox(mailbox: &CollaborationStore) {
    let topology = promote_topology(&[("%1", "sender")]);
    mailbox
        .set_purpose(
            &topology.participants[0],
            collaboration::LaunchPurpose::Worker,
        )
        .await
        .unwrap();
}

async fn next(stream: &mut CollaborationUpdateStream) -> u64 {
    tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("an update was due")
        .unwrap()
        .expect("the stream ended")
}

async fn silent(stream: &mut CollaborationUpdateStream) -> bool {
    tokio::time::timeout(Duration::from_millis(50), stream.recv())
        .await
        .is_err()
}

#[tokio::test]
async fn reviews_and_mailbox_each_wake_a_decision_subscriber() {
    let dir = tempdir().unwrap();
    let socket = dir.path().join("decisions.sock");
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let reviews = ReviewStore::in_memory();
    // History from before a subscription is not an update.
    file_review(&reviews, "before").await;
    change_mailbox(&mailbox).await;
    let server = Server::new(socket.clone(), Store::shared())
        .with_collaboration(mailbox.clone())
        .with_reviews(reviews.clone());
    let (stop, rx) = broadcast::channel(1);
    let serving = tokio::spawn(server.run(rx));
    wait_for_socket(&socket).await;
    let client = Client::new(socket);
    let mut decisions = client.decision_subscribe().await.unwrap();
    let mut collaboration = client.collaboration_subscribe().await.unwrap();
    assert!(silent(&mut decisions).await);

    file_review(&reviews, "review").await;
    let first = next(&mut decisions).await;
    assert!(
        silent(&mut collaboration).await,
        "a review change must not reach existing streams"
    );

    change_mailbox(&mailbox).await;
    let second = next(&mut decisions).await;
    assert!(second > first);
    next(&mut collaboration).await;

    // The revision counts this connection's updates, not the stores' history.
    let mut late = client.decision_subscribe().await.unwrap();
    change_mailbox(&mailbox).await;
    assert_eq!(next(&mut late).await, first);
    assert!(next(&mut decisions).await > second);

    // Clients still connected do not hold up the shutdown.
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), serving)
        .await
        .expect("a decision subscriber must not consume the drain deadline")
        .unwrap()
        .unwrap();
}

/// A change made while the ACK is still unwritten arrives after it, from
/// either store.
// Relies on a socket send buffer that fills; a named pipe has none.
#[cfg(unix)]
#[tokio::test]
async fn a_change_racing_the_ack_is_delivered_from_either_store() {
    use tokio::io::AsyncReadExt;
    for from_review in [true, false] {
        let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
        let reviews = ReviewStore::in_memory();
        let (mut server, mut client) = Stream::pair().await.unwrap();
        // Hold the ACK back: fill the daemon's send buffer, unread.
        let filler = vec![b'\n'; 65536];
        let mut filled = 0;
        while let Ok(written) =
            tokio::time::timeout(Duration::from_millis(30), server.write(&filler)).await
        {
            filled += written.unwrap();
        }
        let request =
            serde_json::json!({"protocol": PROTOCOL_VERSION, "kind": "decision_subscribe"});
        client
            .write_all(&encode_line(&request, PROTOCOL_VERSION).unwrap())
            .await
            .unwrap();
        let ctx = server_lifecycle_and_services::handler_context(mailbox.clone(), reviews.clone());
        let (stop, stopping) = watch::channel(false);
        let mut handling = tokio::spawn(handle(server, ctx, stopping));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut handling)
                .await
                .is_err(),
            "the handler must be waiting to write its ACK"
        );

        if from_review {
            file_review(&reviews, "racing").await;
        } else {
            change_mailbox(&mailbox).await;
        }

        let mut unread = vec![0; filled];
        client.read_exact(&mut unread).await.unwrap();
        let mut client = BufReader::new(client);
        let mut lines = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), client.read_line(&mut line))
                .await
                .expect("the ACK and the racing change were due")
                .unwrap();
            lines.push(serde_json::from_str::<serde_json::Value>(&line).unwrap());
        }
        assert_eq!(lines[0]["ok"], true);
        // The whole frame: no item, participant or source.
        assert_eq!(lines[1], serde_json::json!({"revision": 1}));

        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(1), handling)
            .await
            .expect("shutdown must end the stream")
            .unwrap()
            .unwrap();
    }
}
