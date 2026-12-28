//! Dismiss seen and its Undo on cards only an expanded Home read shows.

use std::sync::Arc;

use serde_json::{json, Value};

use super::{run, AppState};
use crate::collaboration::{HumanAction, NewRequest};
use crate::dashboard::{home, outside};
use crate::decision_queue::MAX_QUEUE_LIMIT;
use crate::home_board::cards;
use crate::home_board::dismiss::{Kind, Outcome, Request, Status, Target};

const QUESTIONS: usize = home::DEFAULT_LIMIT + 5;

/// A dashboard with [`QUESTIONS`] Older questions waiting on this host.
async fn asked() -> AppState {
    let state = AppState::new(
        crate::Store::shared(),
        Arc::new(crate::dashboard::DashboardConfig::loopback_default()),
        Arc::new(crate::tmux::scanner::PaneCache::new(
            std::time::Duration::from_secs(1),
        )),
        crate::session::PtySessionBackend::shared(),
    );
    let console = crate::dashboard::external_work::relay_console;
    for n in 0..QUESTIONS {
        let mut from = console();
        from.console = false;
        from.agent_session_id = format!("sess-{n}");
        from.pane = "%7".into();
        let id = state
            .collaboration
            .create(
                from,
                console(),
                NewRequest {
                    human_action: Some(HumanAction::Choice),
                    expects_reply: true,
                    body: format!("Question {n}?"),
                    workspace_id: Some("ws".into()),
                    work_id: Some("w1".into()),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap()
            .id;
        state
            .collaboration
            .backdate_for_test(&id, time::Duration::days(4))
            .await;
    }
    state
}

/// The operator's board of `limit` cards, projected without writing.
async fn shown(state: &AppState, limit: usize) -> Value {
    let raw = home::board(state, limit).await;
    state
        .home_sources
        .device_view(raw, "owner", false, None)
        .await
}

fn holds(board: &Value, lane: &str, id: &str) -> bool {
    cards(board, lane).any(|card| card["authority"] == id)
}

/// Two cards the default page holds, and one only the expanded page does.
async fn within_and_beyond(state: &AppState) -> (Value, Value, Value) {
    let page = shown(state, home::DEFAULT_LIMIT).await;
    let wide = shown(state, MAX_QUEUE_LIMIT).await;
    assert_eq!(cards(&page, "needs_you").count(), home::DEFAULT_LIMIT);
    assert_eq!(cards(&wide, "needs_you").count(), QUESTIONS);
    let mut held = cards(&page, "needs_you").cloned();
    let beyond = cards(&wide, "needs_you")
        .find(|card| !holds(&page, "needs_you", card["authority"].as_str().unwrap()))
        .unwrap()
        .clone();
    assert_eq!(beyond["older"], true, "{beyond}");
    (held.next().unwrap(), held.next().unwrap(), beyond)
}

fn target(card: &Value) -> Target {
    Target {
        kind: Kind::Card,
        id: card["authority"].as_str().unwrap().to_owned(),
        revision: card["later_revision"].as_str().unwrap().to_owned(),
    }
}

async fn dismiss(state: &AppState, device: bool, targets: Vec<Target>) -> Outcome {
    let request = Request::Dismiss { targets };
    run(state, "owner", false, device, request).await.unwrap()
}

/// Exactly the named cards are dismissed, on either side of the default
/// page's cut, and Undo restores both. A preview still offers the default
/// page only.
#[tokio::test]
async fn dismiss_and_undo_reach_a_card_past_the_default_page() {
    let state = asked().await;
    let (within, _, beyond) = within_and_beyond(&state).await;
    let preview = run(&state, "owner", false, false, Request::Preview)
        .await
        .unwrap();
    assert_eq!(preview.eligible().len(), home::DEFAULT_LIMIT);

    let done = dismiss(&state, false, vec![target(&within), target(&beyond)]).await;
    assert_eq!((done.dismissed, done.kept), (2, 0), "{done:?}");
    let wide = shown(&state, MAX_QUEUE_LIMIT).await;
    assert_eq!(cards(&wide, "dismissed").count(), 2);
    assert_eq!(cards(&wide, "needs_you").count(), QUESTIONS - 2);

    let again = dismiss(&state, false, vec![target(&beyond)]).await;
    assert_eq!(again.items[0].reason.as_deref(), Some("already dismissed"));

    let batch = done.batch.unwrap();
    let undone = run(&state, "owner", false, false, Request::Undo { batch })
        .await
        .unwrap();
    assert_eq!((undone.restored, undone.kept), (2, 0), "{undone:?}");
    let wide = shown(&state, MAX_QUEUE_LIMIT).await;
    assert_eq!(cards(&wide, "needs_you").count(), QUESTIONS);
}

/// Past the default page a card is still dismissed only at the revision
/// shown, and a paired device's request stays on its own page.
#[tokio::test]
async fn a_changed_card_or_a_device_dismisses_nothing_past_the_default_page() {
    let state = asked().await;
    let (_, _, beyond) = within_and_beyond(&state).await;
    let mut changed = target(&beyond);
    changed.revision = "another".into();
    for (device, target, reason) in [
        (false, changed, "changed since shown"),
        (true, target(&beyond), "no longer Older"),
    ] {
        let kept = dismiss(&state, device, vec![target]).await;
        assert_eq!(kept.items[0].status, Status::Kept, "{kept:?}");
        assert_eq!(kept.items[0].reason.as_deref(), Some(reason), "{kept:?}");
    }
}

/// A project snooze set on the default page has that page as its baseline:
/// the larger reads made to dismiss and undo never wake it.
#[tokio::test]
async fn dismissing_past_the_default_page_wakes_no_snooze() {
    let state = asked().await;
    let (_, snoozed, beyond) = within_and_beyond(&state).await;
    let request = serde_json::from_value(json!({
        "cards": [snoozed["triage"]], "action": "snooze_project",
    }))
    .unwrap();
    let receipts = outside::batch(&state, "owner", false, false, request)
        .await
        .unwrap();
    assert!(receipts[0].error.is_none(), "{receipts:?}");

    let done = dismiss(&state, false, vec![target(&beyond)]).await;
    assert_eq!(done.dismissed, 1, "{done:?}");
    let batch = done.batch.unwrap();
    let undone = run(&state, "owner", false, false, Request::Undo { batch })
        .await
        .unwrap();
    assert_eq!(undone.restored, 1, "{undone:?}");
    let page = shown(&state, home::DEFAULT_LIMIT).await;
    let id = snoozed["authority"].as_str().unwrap();
    assert!(holds(&page, "deferred", id));
}
