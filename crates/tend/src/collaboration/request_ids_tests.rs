//! [`CollaborationQuery::request_ids`] in the stored and in-memory mailbox.
use super::*;

fn agent(pane: &str, session: &str) -> Participant {
    serde_json::from_value(serde_json::json!({
        "agent_kind": "codex", "agent_session_id": session, "pane": pane,
        "room": {"host": "tmux", "window_id": "@1"}, "state": "idle"
    }))
    .unwrap()
}

fn console() -> Participant {
    Participant::console(agent("%1", "a").room)
}

async fn send(store: &CollaborationStore, from: &str, to: &str, work: &str) -> String {
    store
        .create(
            agent(&format!("%{from}"), from),
            agent(&format!("%{to}"), to),
            NewRequest {
                body: "x".into(),
                work_id: Some(work.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
}

fn naming(ids: &[&String]) -> CollaborationQuery {
    CollaborationQuery {
        request_ids: Some(ids.iter().map(|id| (*id).clone()).collect()),
        ..Default::default()
    }
}

async fn page(
    store: &CollaborationStore,
    caller: &Participant,
    scope: MailboxScope,
    query: &CollaborationQuery,
) -> CollaborationPage {
    store
        .query_for(caller, RequestMailbox::All, scope, query)
        .await
        .unwrap()
}

fn ids(page: &CollaborationPage) -> Vec<&String> {
    page.requests.iter().map(|request| &request.id).collect()
}

/// A `SQLite` mailbox under `dir` and an in-memory one.
async fn stores(dir: &tempfile::TempDir) -> [std::sync::Arc<CollaborationStore>; 2] {
    let stored = CollaborationStore::load(CollaborationOptions {
        path: Some(dir.path().join("mailbox.sqlite3")),
        ..Default::default()
    })
    .await
    .unwrap();
    [
        stored,
        CollaborationStore::in_memory(CollaborationOptions::default()),
    ]
}

#[tokio::test]
async fn ids_narrow_with_other_filters_before_totals_and_paging() {
    let dir = tempfile::tempdir().unwrap();
    for store in stores(&dir).await {
        let all = MailboxScope::All;
        let first = send(&store, "a", "b", "w1").await;
        let second = send(&store, "a", "b", "w2").await;
        let third = send(&store, "a", "b", "w1").await;
        let fourth = send(&store, "a", "b", "w1").await;
        let unknown = "req_none".to_string();

        // Newest first; an unknown or repeated id adds nothing.
        let mut query = naming(&[&first, &third, &second, &first, &unknown]);
        let found = page(&store, &console(), all, &query).await;
        assert_eq!(ids(&found), [&third, &second, &first]);
        assert_eq!((found.total, found.has_more), (3, false));

        query.limit = Some(2);
        let head = page(&store, &console(), all, &query).await;
        assert_eq!(ids(&head), [&third, &second]);
        assert_eq!((head.total, head.has_more), (3, true));
        query.cursor = head.next_cursor;
        let tail = page(&store, &console(), all, &query).await;
        assert_eq!(ids(&tail), [&first]);
        assert_eq!((tail.total, tail.has_more), (3, false));

        let both = CollaborationQuery {
            work_id: Some("w1".into()),
            ..naming(&[&first, &second])
        };
        assert_eq!(ids(&page(&store, &console(), all, &both).await), [&first]);
        let disjoint = CollaborationQuery {
            request_id: Some(fourth.clone()),
            ..naming(&[&first])
        };
        assert_eq!(page(&store, &console(), all, &disjoint).await.total, 0);

        // Without the filter nothing changes.
        let ordinary = page(&store, &console(), all, &CollaborationQuery::default()).await;
        assert_eq!(ids(&ordinary), [&fourth, &third, &second, &first]);
    }
}

#[tokio::test]
async fn an_empty_or_oversized_id_list_matches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for store in stores(&dir).await {
        let id = send(&store, "a", "b", "w1").await;
        for (count, total) in [
            (0, 0),
            (1, 1),
            (MAX_QUERY_REQUEST_IDS, 1),
            (MAX_QUERY_REQUEST_IDS + 1, 0),
        ] {
            let found = page(
                &store,
                &console(),
                MailboxScope::All,
                &naming(&vec![&id; count]),
            )
            .await;
            assert_eq!(found.total, total, "{count} ids");
            assert_eq!(found.requests.len(), total, "{count} ids");
            assert!(!found.has_more && found.next_cursor.is_none());
        }
    }
}

#[tokio::test]
async fn naming_an_id_never_widens_what_the_caller_may_read() {
    let dir = tempfile::tempdir().unwrap();
    for store in stores(&dir).await {
        let own = send(&store, "a", "b", "w1").await;
        let other = send(&store, "c", "d", "w1").await;
        let external = store
            .external_message(
                &Participant::external("dots", "eng-1"),
                console(),
                "which repo?",
                ("ws".into(), "w1".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap()
            .id;
        let caller = agent("%a", "a");

        let found = page(
            &store,
            &caller,
            MailboxScope::Caller,
            &naming(&[&own, &other]),
        )
        .await;
        assert_eq!(ids(&found), [&own]);
        assert_eq!(found.total, 1, "a total must not reveal another's row");
        let query = naming(&[&own]);
        let widened = store
            .query_for(&caller, RequestMailbox::All, MailboxScope::All, &query)
            .await;
        assert!(matches!(widened, Err(CollaborationError::ScopeDenied)));

        // The operator finds the external row. A reader it is hidden from
        // gets the same empty page for a real external id and a made-up one.
        let operator = naming(&[&own, &external]);
        let found = page(&store, &console(), MailboxScope::All, &operator).await;
        assert_eq!(found.total, 2);
        let made_up = "xreq_0123456789abcdef_9_x".to_string();
        for id in [&external, &made_up] {
            let public = CollaborationQuery {
                hide_external: true,
                ..naming(&[&own, id])
            };
            let found = page(&store, &console(), MailboxScope::All, &public).await;
            assert_eq!((found.total, found.requests.len()), (0, 0), "{id}");
        }
        let public = CollaborationQuery {
            hide_external: true,
            ..naming(&[&own, &other])
        };
        let found = page(&store, &console(), MailboxScope::All, &public).await;
        assert_eq!(ids(&found), [&other, &own]);
    }
}

#[test]
fn the_field_is_absent_from_the_wire_unless_set() {
    let plain = serde_json::to_value(CollaborationQuery::default()).unwrap();
    assert!(plain.get("request_ids").is_none());
    let read: CollaborationQuery = serde_json::from_value(plain).unwrap();
    assert_eq!(read.request_ids, None);
    // An empty list is a filter that matches nothing, not an absent one.
    let empty = serde_json::to_value(naming(&[])).unwrap();
    assert_eq!(empty["request_ids"], serde_json::json!([]));
    let read: CollaborationQuery = serde_json::from_value(empty).unwrap();
    assert_eq!(read.request_ids, Some(Vec::new()));
}
