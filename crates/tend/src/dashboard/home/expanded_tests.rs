//! Operator writes on cards only an expanded Home read shows.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::{board, expanded_board, set_later, shared_board, DEFAULT_LIMIT};
use crate::collaboration::outside::{Change, Plan};
use crate::collaboration::{HumanAction, NewRequest};
use crate::dashboard::outside;
use crate::dashboard::server::AppState;
use crate::decision_queue::MAX_QUEUE_LIMIT;
use crate::home_board::{cards, triage::Batch};

const QUESTIONS: usize = DEFAULT_LIMIT + 5;

/// A dashboard with `count` questions of project `ws` waiting on this host.
async fn asked(count: usize) -> AppState {
    let state = AppState::new(
        crate::Store::shared(),
        Arc::new(crate::dashboard::DashboardConfig::loopback_default()),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(1))),
        crate::session::PtySessionBackend::shared(),
    );
    let console = crate::dashboard::external_work::relay_console;
    for n in 0..count {
        let mut from = console();
        from.console = false;
        from.agent_session_id = format!("sess-{n}");
        from.pane = "%7".into();
        state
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
            .unwrap();
    }
    state
}

/// The operator's board of `limit` cards, projected without writing.
async fn shown(state: &AppState, limit: usize) -> Value {
    let raw = board(state, limit).await;
    state
        .home_sources
        .device_view(raw, "owner", false, None)
        .await
}

fn find<'a>(board: &'a Value, lane: &str, authority: &Value) -> Option<&'a Value> {
    cards(board, lane).find(|card| card["authority"] == *authority)
}

/// The expanded board's Your turn: a card the default page holds, and one
/// it leaves out.
async fn within_and_beyond(state: &AppState) -> (Value, Value) {
    let page = shown(state, DEFAULT_LIMIT).await;
    let wide = shown(state, MAX_QUEUE_LIMIT).await;
    assert_eq!(cards(&page, "needs_you").count(), DEFAULT_LIMIT);
    assert_eq!(cards(&wide, "needs_you").count(), QUESTIONS);
    let pick = |held: bool| {
        cards(&wide, "needs_you")
            .find(|card| find(&page, "needs_you", &card["authority"]).is_some() == held)
            .unwrap()
            .clone()
    };
    (pick(true), pick(false))
}

async fn later(state: &AppState, card: &Value, revision: &str, device: bool) -> Result<(), String> {
    let request = serde_json::from_value(json!({
        "id": card["authority"], "revision": revision, "choice": "until_change",
    }))
    .unwrap();
    set_later(state, "owner", request, false, device).await
}

fn waiting(card: &Value, generation: u64) -> Change {
    Change {
        authority: card["authority"].as_str().unwrap().to_owned(),
        generation,
        waiting: Some(plan()),
    }
}

fn plan() -> Plan {
    Plan {
        note: None,
        recheck_at: time::OffsetDateTime::now_utc() + time::Duration::days(1),
    }
}

fn batch(targets: &[&Value], action: &Value) -> Batch {
    serde_json::from_value(json!({"cards": targets, "action": action})).unwrap()
}

/// Later on a card past the default page is saved; at another revision it
/// is refused, and a paired device's stays on its own page.
#[tokio::test]
async fn later_reaches_a_card_past_the_default_page() {
    let state = asked(QUESTIONS).await;
    let (_, card) = within_and_beyond(&state).await;
    let revision = card["later_revision"].as_str().unwrap();
    let refused = later(&state, &card, "another", false).await.unwrap_err();
    assert!(refused.contains("changed"), "{refused}");
    let device = later(&state, &card, revision, true).await.unwrap_err();
    assert!(device.contains("no longer in the queue"), "{device}");
    later(&state, &card, revision, false).await.unwrap();
    let wide = shown(&state, MAX_QUEUE_LIMIT).await;
    assert!(find(&wide, "deferred", &card["authority"]).is_some());
}

/// Waiting outside, and bringing back, a question past the default page;
/// another generation, or a paired device, changes nothing.
#[tokio::test]
async fn wait_outside_reaches_a_card_past_the_default_page() {
    let state = asked(QUESTIONS).await;
    let (_, card) = within_and_beyond(&state).await;
    let generation = card["entry"]["generation"].as_u64().unwrap();
    for (change, device) in [
        (waiting(&card, generation + 1), false),
        (waiting(&card, generation), true),
    ] {
        let refused = outside::set(&state, "owner", false, device, change, None).await;
        assert!(refused.unwrap_err().contains("question changed"));
    }
    let change = waiting(&card, generation);
    outside::set(&state, "owner", false, false, change, None)
        .await
        .unwrap();
    let wide = shown(&state, MAX_QUEUE_LIMIT).await;
    let held = find(&wide, "waiting_on_you", &card["authority"]).unwrap();
    let back = Change {
        waiting: None,
        ..waiting(held, held["entry"]["generation"].as_u64().unwrap())
    };
    outside::set(&state, "owner", false, false, back, None)
        .await
        .unwrap();
    let wide = shown(&state, MAX_QUEUE_LIMIT).await;
    assert!(find(&wide, "needs_you", &card["authority"]).is_some());
}

/// One batch over both parts of an expanded Home: each card at its revision
/// is set waiting, one that changed or is gone gets its own error.
#[tokio::test]
async fn a_waiting_batch_reaches_cards_past_the_default_page() {
    let state = asked(QUESTIONS).await;
    let (within, beyond) = within_and_beyond(&state).await;
    let action = json!({"waiting": plan()});
    let mut changed = beyond["triage"].clone();
    changed["revision"] = json!("another");
    let request = batch(&[&changed], &action);
    let receipts = outside::batch(&state, "owner", false, false, request)
        .await
        .unwrap();
    assert_eq!(receipts[0].error.as_deref(), Some("changed since shown"));
    let gone = json!({"authority": "gone", "revision": "any"});
    let request = batch(&[&within["triage"], &gone, &beyond["triage"]], &action);
    let receipts = outside::batch(&state, "owner", false, false, request)
        .await
        .unwrap();
    assert_eq!(receipts[0].error, None);
    assert_eq!(receipts[1].error.as_deref(), Some("changed since shown"));
    assert_eq!(receipts[2].error, None);
}

/// A project snooze chosen on an expanded Home, whose project revision
/// covers cards the default page leaves out: it is saved for a card on
/// either part, with that Home as its baseline, so neither page's next read
/// wakes it. A project revision of neither page is refused, and so is a
/// paired device's.
#[tokio::test]
async fn a_project_snooze_from_an_expanded_home_is_saved_and_holds() {
    let state = asked(QUESTIONS).await;
    let (within, beyond) = within_and_beyond(&state).await;
    let action = json!("snooze_project");
    let mut changed = beyond["triage"].clone();
    changed["project_revision"] = json!("another");
    for (target, device) in [(&changed, false), (&beyond["triage"], true)] {
        let request = batch(&[target], &action);
        let receipts = outside::batch(&state, "owner", false, device, request)
            .await
            .unwrap();
        assert!(receipts[0].error.is_some(), "device {device}");
    }
    let request = batch(&[&within["triage"], &beyond["triage"]], &action);
    let receipts = outside::batch(&state, "owner", false, false, request)
        .await
        .unwrap();
    assert!(receipts.iter().all(|r| r.error.is_none()), "{receipts:?}");
    for limit in [DEFAULT_LIMIT, MAX_QUEUE_LIMIT] {
        let read = super::scoped_board(&state, limit, "owner", false, None).await;
        let held = find(&read, "deferred", &within["authority"]).unwrap();
        assert!(held.get("snooze_wake").is_none(), "{held}");
    }
}

/// The larger read is made only when the default page was cut.
#[tokio::test]
async fn a_whole_page_is_never_read_again_larger() {
    let whole = asked(1).await;
    let page = board(&whole, DEFAULT_LIMIT).await;
    assert!(expanded_board(&whole, &page).await.is_none());
}

/// An expanded read neither waits for the default page's build nor
/// replaces the page kept for its readers.
#[tokio::test]
async fn an_expanded_read_leaves_the_default_page_alone() {
    let state = asked(QUESTIONS).await;
    let kept = shared_board(&state, DEFAULT_LIMIT).await;
    let building = state.home_sources.last_board.lock().await;
    let wide = tokio::time::timeout(
        Duration::from_secs(30),
        shared_board(&state, MAX_QUEUE_LIMIT),
    )
    .await
    .expect("waited for the default page's lock");
    assert_eq!(cards(&wide, "needs_you").count(), QUESTIONS);
    assert_eq!(building.as_ref().unwrap().1, kept);
}
