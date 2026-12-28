//! Older previews of cards only an expanded Home read shows.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{run, Operator};
use crate::collaboration::older::{Outcome, Request, Selection};
use crate::collaboration::{HumanAction, NewRequest};
use crate::collaboration_audit::DEVICE_SURFACE;
use crate::dashboard::home::{self, DEFAULT_LIMIT};
use crate::dashboard::server::AppState;
use crate::decision_queue::MAX_QUEUE_LIMIT;
use crate::home_board::{cards, triage::Target};

const BEYOND: usize = 5;

const OPERATOR: Operator<'static> = Operator {
    profile: "owner",
    decide_only: false,
    actor: "owner",
    credential: "session",
    surface: "web",
};

const DEVICE: Operator<'static> = Operator {
    credential: "device:test",
    surface: DEVICE_SURFACE,
    ..OPERATOR
};

/// A dashboard with [`BEYOND`] more Older cards than the default page holds:
/// questions (Stale too), or FYIs, which Older can always dismiss.
async fn aged(fyi: bool) -> AppState {
    let state = AppState::new(
        crate::Store::shared(),
        Arc::new(crate::dashboard::DashboardConfig::loopback_default()),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(1))),
        crate::session::PtySessionBackend::shared(),
    );
    let console = crate::dashboard::external_work::relay_console;
    for n in 0..DEFAULT_LIMIT + BEYOND {
        let mut from = console();
        from.console = false;
        from.agent_session_id = format!("sess-{n}");
        from.pane = "%7".into();
        let action = if fyi {
            HumanAction::Information
        } else {
            HumanAction::Choice
        };
        let request = NewRequest {
            human_action: Some(action),
            fyi,
            body: format!("Card {n}"),
            ..NewRequest::default()
        };
        let asked = state
            .collaboration
            .create(from, console(), request)
            .await
            .unwrap();
        state
            .collaboration
            .backdate_for_test(&asked.id, time::Duration::days(8))
            .await;
    }
    state
}

/// `lane`'s cards the default page holds, and those it leaves out.
async fn within_and_beyond(state: &AppState, lane: &str) -> (Vec<Value>, Vec<Value>) {
    let read = |limit| async move {
        let raw = home::board(state, limit).await;
        let board = state
            .home_sources
            .device_view(raw, OPERATOR.profile, false, None)
            .await;
        cards(&board, lane).cloned().collect::<Vec<_>>()
    };
    let page = read(DEFAULT_LIMIT).await;
    let held: BTreeSet<_> = page.iter().map(id).collect();
    let (within, beyond): (Vec<_>, Vec<_>) = read(MAX_QUEUE_LIMIT)
        .await
        .into_iter()
        .partition(|card| held.contains(&id(card)));
    assert_eq!((within.len(), beyond.len()), (DEFAULT_LIMIT, BEYOND));
    (within, beyond)
}

fn id(card: &Value) -> String {
    card["entry"]["request_id"].as_str().unwrap().to_owned()
}

fn ids<'a>(cards: impl IntoIterator<Item = &'a Value>) -> BTreeSet<String> {
    cards.into_iter().map(id).collect()
}

fn select<'a>(cards: impl IntoIterator<Item = &'a Value>) -> Vec<Selection> {
    cards
        .into_iter()
        .map(|card| Selection {
            host: card["host"].as_str().unwrap().to_owned(),
            id: id(card),
        })
        .collect()
}

fn preview(selection: Vec<Selection>) -> Request {
    Request::Preview {
        selection: Some(selection),
    }
}

fn stale(cards: &[&Value]) -> Vec<Target> {
    cards
        .iter()
        .map(|card| serde_json::from_value(card["triage"].clone()).unwrap())
        .collect()
}

/// Every item a preview accounts for, whatever its status.
fn listed(outcome: &Outcome) -> BTreeSet<String> {
    outcome
        .hosts
        .iter()
        .flat_map(|host| &host.items)
        .map(|receipt| receipt.item.id.clone())
        .collect()
}

/// A Stale preview over both parts of an expanded Home lists exactly those
/// cards. A changed revision refuses it, and so does a paired device's page.
#[tokio::test]
async fn a_stale_preview_reaches_exactly_the_selected_cards_past_the_default_page() {
    let state = aged(false).await;
    let (within, beyond) = within_and_beyond(&state, "needs_you").await;
    let picked = [&within[0], &beyond[0]];
    let request = |cards| Request::PreviewStale { cards };
    let outcome = run(&state, &OPERATOR, request(stale(&picked)))
        .await
        .unwrap();
    assert_eq!(listed(&outcome), ids(picked));

    let mut changed = stale(&picked);
    changed[1].revision = "another".into();
    let refused = run(&state, &OPERATOR, request(changed)).await.unwrap_err();
    assert!(refused.contains("Stale selection changed"), "{refused}");

    let refused = run(&state, &DEVICE, request(stale(&[&beyond[0]])))
        .await
        .unwrap_err();
    assert!(refused.contains("Stale selection changed"), "{refused}");
}

/// An explicit Older selection past the default page previews and confirms
/// exactly its cards. One that is gone refuses the whole selection, and a
/// paired device's stays on its own page.
#[tokio::test]
async fn an_explicit_selection_past_the_default_page_previews_and_confirms_only_itself() {
    let state = aged(true).await;
    let (within, beyond) = within_and_beyond(&state, "fyi").await;
    let picked = [&within[0], &beyond[0]];

    let mut gone = select(picked);
    gone.push(Selection {
        id: "gone".into(),
        ..gone[0].clone()
    });
    for (operator, selection) in [(&OPERATOR, gone), (&DEVICE, select([&beyond[0]]))] {
        let refused = run(&state, operator, preview(selection)).await.unwrap_err();
        assert!(refused.contains("Older selection changed"), "{refused}");
    }

    let outcome = run(&state, &OPERATOR, preview(select(picked)))
        .await
        .unwrap();
    assert_eq!(listed(&outcome), ids(picked));
    let items = outcome.eligible();
    assert_eq!(items.len(), picked.len());
    let confirm = Request::Confirm {
        items,
        confirmation: outcome.confirmation.unwrap(),
    };
    let outcome = run(&state, &OPERATOR, confirm).await.unwrap();
    assert_eq!(outcome.removed, picked.len());
    let raw = home::board(&state, MAX_QUEUE_LIMIT).await;
    let left = ids(cards(&raw, "fyi"));
    let every = ids(within.iter().chain(&beyond));
    assert_eq!(left, &every - &ids(picked));
}

/// A preview that names no cards still covers the default page only.
#[tokio::test]
async fn a_preview_without_a_selection_stays_on_the_default_page() {
    let state = aged(true).await;
    let (within, _) = within_and_beyond(&state, "fyi").await;
    let request = Request::Preview { selection: None };
    let outcome = run(&state, &OPERATOR, request).await.unwrap();
    assert_eq!(listed(&outcome), ids(&within));
}

/// The daily suggestion for an expanded Home offers exactly what it named,
/// once. A paired device's refusal does not use it up.
#[tokio::test]
async fn a_suggestion_past_the_default_page_offers_only_its_selection() {
    let state = aged(true).await;
    let (_, beyond) = within_and_beyond(&state, "fyi").await;
    let suggest = || Request::Suggest {
        selection: select(&beyond),
    };
    assert!(run(&state, &DEVICE, suggest()).await.is_err());
    let offered = run(&state, &OPERATOR, suggest()).await.unwrap();
    assert_eq!(listed(&offered), ids(&beyond));
    assert_eq!(offered.eligible().len(), BEYOND);
    let again = run(&state, &OPERATOR, suggest()).await.unwrap();
    assert!(again.hosts.is_empty());
}
