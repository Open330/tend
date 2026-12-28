//! Dismiss seen (`POST /api/home/dismiss-seen`, IPC `home_dismiss_seen`):
//! fold the Older and Unknown rows the person has seen, with receipts and
//! Undo. See [`crate::home_board::dismiss`].
use super::{home, server::AppState};
use crate::home_board::{
    cards,
    dismiss::{Kind, Outcome, Request, Target},
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(super) async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(request): Json<Request>,
) -> Response {
    let Some((actor, decide_only)) = home::later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match run(&state, &actor, decide_only, device.is_some(), request).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(error) => (StatusCode::CONFLICT, Json(json!({ "error": error }))).into_response(),
    }
}

/// `device`: a paired device's request, which reads the board that device is
/// shown (without external cards): it can preview and dismiss only what it
/// sees, and its Undo brings back (and names) only rows on that board, never
/// an external card the operator dismissed.
pub(crate) async fn run(
    state: &AppState,
    actor: &str,
    decide_only: bool,
    device: bool,
    request: Request,
) -> Result<Outcome, String> {
    // One at a time, each from a fresh read: an older read can never
    // prune or overwrite the marks a newer dismissal wrote.
    let _serial = state.home_sources.dismiss_lock.lock().await;
    state.home_sources.forget_boards().await;
    let board = if device {
        home::evaluate_snoozes(state, home::DEFAULT_LIMIT, actor).await;
        let (raw, _) = home::device_raw_board(state, home::DEFAULT_LIMIT, false).await;
        state
            .home_sources
            .device_view(raw, actor, decide_only, None)
            .await
    } else {
        operator_board(state, actor, decide_only, &request).await
    };
    // Unknown rows are this host's agents; a decide-only device reads none
    // (and so never prunes an agent's mark).
    let agents = if decide_only {
        None
    } else {
        Some(state.store.snapshot().await)
    };
    let mut outcome = state
        .home_sources
        .dismiss_seen(&board, agents.as_deref(), actor, device, request)
        .await?;
    // A title stored before an upgrade from an agent's raw last prompt (an
    // external wake prompt) or naming an external row reads, for a device,
    // as the generic one: an agent's session id, else none.
    if device {
        for item in &mut outcome.items {
            if item
                .title
                .as_deref()
                .is_some_and(crate::collaboration::stale_external_text)
            {
                item.title = (item.target.kind == crate::home_board::dismiss::Kind::Agent)
                    .then(|| item.target.id.clone());
            }
        }
    }
    if outcome.dismissed + outcome.restored > 0 {
        state.home_sources.forget_boards().await;
    }
    Ok(outcome)
}

/// The board an operator's request resolves on: the default page, else the
/// expanded one ([`home::expanded_board`]) when the request may reach cards
/// that page leaves out. A preview offers the default page only.
async fn operator_board(
    state: &AppState,
    actor: &str,
    decide_only: bool,
    request: &Request,
) -> Value {
    let raw = home::board(state, home::DEFAULT_LIMIT).await;
    let page = state
        .home_sources
        .operator_board(raw, actor, decide_only, None)
        .await;
    let held = match request {
        Request::Preview => return page,
        Request::Dismiss { targets } => {
            let wanted = targets.iter().filter(|t| t.kind == Kind::Card).count();
            let held = as_shown(&page, targets);
            if held == wanted {
                return page;
            }
            held
        }
        // Which cards a batch hid is only in the marks, so any cut page may
        // lack one.
        Request::Undo { .. } => cards(&page, "dismissed").count(),
    };
    let Some(raw) = home::expanded_board(state, &page).await else {
        return page;
    };
    // Marks were evaluated on the default page: this only finds the cards.
    // A wider evaluation could wake a snooze whose baseline is that page.
    let wide = state
        .home_sources
        .device_view(raw, actor, decide_only, None)
        .await;
    // A host that failed only the larger read must not lose the cards the
    // default page holds.
    let found = match request {
        Request::Dismiss { targets } => as_shown(&wide, targets),
        _ => cards(&wide, "dismissed").count(),
    };
    if found >= held {
        wide
    } else {
        page
    }
}

/// How many of the card targets `board` holds at the revision named, in any
/// lane (one already dismissed is in its own).
fn as_shown(board: &Value, targets: &[Target]) -> usize {
    let shown: HashSet<(&str, &str)> = board["lanes"]
        .as_object()
        .into_iter()
        .flat_map(|lanes| lanes.keys())
        .flat_map(|lane| cards(board, lane))
        .filter_map(|card| {
            Some((
                card["authority"].as_str()?,
                card["later_revision"].as_str()?,
            ))
        })
        .collect();
    targets
        .iter()
        .filter(|t| t.kind == Kind::Card && shown.contains(&(t.id.as_str(), t.revision.as_str())))
        .count()
}

#[cfg(test)]
mod expanded_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home_board::dismiss::Status;
    use time::{Duration, OffsetDateTime};

    fn unknown(at: OffsetDateTime) -> crate::state::Agent {
        let mut agent = crate::agent_locator::tests::agent("silent", None);
        agent.state_entered_at = at - Duration::hours(50);
        agent.last_activity_at = at - Duration::hours(50);
        agent.working_unverified_since = Some(at - Duration::hours(1));
        agent
    }

    fn dashboard() -> AppState {
        AppState::new(
            crate::Store::shared(),
            std::sync::Arc::new(crate::dashboard::DashboardConfig::loopback_default()),
            std::sync::Arc::new(crate::tmux::scanner::PaneCache::new(
                std::time::Duration::from_secs(1),
            )),
            crate::session::PtySessionBackend::shared(),
        )
    }

    fn agent_targets(outcome: &Outcome) -> Vec<crate::home_board::dismiss::Target> {
        outcome
            .eligible()
            .into_iter()
            .filter(|t| t.kind == Kind::Agent)
            .collect()
    }

    /// Two clients dismiss the same row at once: one wins, the other is
    /// kept. A request read before the row changed, arriving after a newer
    /// dismissal, neither claims it nor disturbs the newer mark.
    #[tokio::test]
    async fn concurrent_and_stale_dismissals_never_take_over_a_newer_one() {
        let dash = dashboard();
        let now = OffsetDateTime::now_utc();
        dash.store.hydrate(vec![unknown(now)]).await;
        let first = run(&dash, "owner", false, false, Request::Preview)
            .await
            .unwrap();
        let stale = agent_targets(&first);
        assert_eq!(stale.len(), 1, "{first:?}");

        let dismiss = || {
            run(
                &dash,
                "owner",
                false,
                false,
                Request::Dismiss {
                    targets: stale.clone(),
                },
            )
        };
        let (a, b) = tokio::join!(dismiss(), dismiss());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.dismissed + b.dismissed, 1, "{a:?} {b:?}");
        let loser = if a.dismissed == 1 { &b } else { &a };
        assert_eq!(loser.items[0].reason.as_deref(), Some("already dismissed"));

        // The row changes, and is dismissed again at its new revision.
        let mut moved = unknown(now);
        moved.last_activity_at = now - Duration::hours(2);
        dash.store.hydrate(vec![moved]).await;
        let newer = run(&dash, "owner", false, false, Request::Preview)
            .await
            .unwrap();
        let newer = run(
            &dash,
            "owner",
            false,
            false,
            Request::Dismiss {
                targets: agent_targets(&newer),
            },
        )
        .await
        .unwrap();
        assert_eq!(newer.dismissed, 1);

        // The request read before the change arrives late: kept, and the
        // newer dismissal (and its Undo) stays.
        let late = dismiss().await.unwrap();
        assert_eq!(late.dismissed, 0);
        assert_eq!(late.items[0].status, Status::Kept);
        assert_eq!(late.items[0].reason.as_deref(), Some("changed since shown"));
        let undone = run(
            &dash,
            "owner",
            false,
            false,
            Request::Undo {
                batch: newer.batch.unwrap(),
            },
        )
        .await
        .unwrap();
        assert_eq!(undone.restored, 1);
    }

    /// An Unknown agent an external participant woke: a paired device
    /// previews it at a revision of what its Fleet answer shows, so its
    /// activity moving alone (state and activity moments, last event)
    /// leaves that revision as it is and the device's dismissal at it still
    /// lands. The operator's revision moves, as on main, and the row the
    /// device dismissed is still the operator's to dismiss. An ordinary
    /// agent's device revision is the operator's.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn a_hidden_agents_activity_never_moves_a_devices_dismiss_revision() {
        let dash = dashboard();
        let now = OffsetDateTime::now_utc();
        let woken = |minutes: i64| {
            let mut agent = unknown(now);
            agent.last_prompt =
                Some("[tend] 2 external assignments have a new question from @muse.".into());
            agent.state_entered_at = now - Duration::minutes(minutes);
            agent.last_activity_at = now - Duration::minutes(minutes);
            agent.last_event_at = Some(now - Duration::minutes(minutes));
            agent
        };
        let preview = |device: bool| {
            let dash = dash.clone();
            async move {
                agent_targets(
                    &run(&dash, "owner", false, device, Request::Preview)
                        .await
                        .unwrap(),
                )
            }
        };
        dash.store.hydrate(vec![woken(3000)]).await;
        let (device_before, owner_before) = (preview(true).await, preview(false).await);
        assert_eq!(device_before.len(), 1);
        assert_ne!(device_before[0].revision, owner_before[0].revision);
        dash.store.hydrate(vec![woken(2000)]).await;
        let (device_after, owner_after) = (preview(true).await, preview(false).await);
        assert_eq!(device_before, device_after);
        assert_ne!(owner_before, owner_after);
        let dismissed = run(
            &dash,
            "owner",
            false,
            true,
            Request::Dismiss {
                targets: device_before,
            },
        )
        .await
        .unwrap();
        assert_eq!(dismissed.dismissed, 1, "{dismissed:?}");
        // The operator's dismissal of another row prunes marks against the
        // operator's board: the device's mark holds the device's revision,
        // so it is kept, and the device's Undo restores it at that revision.
        let mut other = unknown(now);
        other.session_id = "other".into();
        dash.store.hydrate(vec![woken(2000), other]).await;
        let others: Vec<_> = agent_targets(
            &run(&dash, "owner", false, false, Request::Preview)
                .await
                .unwrap(),
        )
        .into_iter()
        .filter(|target| target.id == "other")
        .collect();
        assert_eq!(others.len(), 1);
        let pruning = run(
            &dash,
            "owner",
            false,
            false,
            Request::Dismiss { targets: others },
        )
        .await
        .unwrap();
        assert_eq!(pruning.dismissed, 1, "{pruning:?}");
        let undone = run(
            &dash,
            "owner",
            false,
            true,
            Request::Undo {
                batch: dismissed.batch.clone().unwrap(),
            },
        )
        .await
        .unwrap();
        assert_eq!(undone.restored, 1, "{undone:?}");
        assert_eq!(undone.items[0].target.revision, device_after[0].revision);
        let owner = run(
            &dash,
            "owner",
            false,
            false,
            Request::Dismiss {
                targets: owner_after,
            },
        )
        .await
        .unwrap();
        assert_eq!(owner.dismissed, 1, "{owner:?}");

        let plain = dashboard();
        plain.store.hydrate(vec![unknown(now)]).await;
        let plain_preview = |device: bool| {
            let plain = plain.clone();
            async move {
                agent_targets(
                    &run(&plain, "owner", false, device, Request::Preview)
                        .await
                        .unwrap(),
                )
            }
        };
        let ordinary = plain_preview(false).await;
        assert_eq!(ordinary.len(), 1);
        assert_eq!(ordinary, plain_preview(true).await);
    }

    /// The owner's Dismiss-seen preview titles an Unknown agent from its
    /// last prompt as on main, tend's external wake prompt included (owner
    /// parity); a paired device's reads the generic title (the session id).
    #[tokio::test]
    async fn the_owners_dismiss_seen_title_is_the_last_prompt_as_on_main() {
        let dash = dashboard();
        let now = OffsetDateTime::now_utc();
        let wake = "[tend] 2 external assignments have a new question from @muse.";
        let mut agent = unknown(now);
        agent.last_prompt = Some(wake.into());
        dash.store.hydrate(vec![agent]).await;
        for (device, expected) in [(false, wake), (true, "silent")] {
            let preview = run(&dash, "owner", false, device, Request::Preview)
                .await
                .unwrap();
            let title = preview
                .items
                .iter()
                .find(|item| item.target.kind == Kind::Agent)
                .and_then(|item| item.title.as_deref());
            assert_eq!(title, Some(expected), "device {device}: {preview:?}");
        }
    }

    /// A Dismiss-seen title stored before the upgrade from an agent's raw
    /// last prompt (an external wake prompt), or naming an external row,
    /// reads on a device's Undo as the generic one (the session id); the
    /// operator's Undo still names it as stored.
    #[tokio::test]
    async fn a_devices_undo_never_returns_a_title_stored_from_an_external_wake() {
        let dash = dashboard();
        let mut outside = crate::dashboard::external_work::relay_console();
        outside.console = false;
        outside.agent_session_id = "external:p1:e1".into();
        outside.pane = "%7".into();
        let external = dash
            .collaboration
            .create(
                outside,
                crate::dashboard::external_work::relay_console(),
                crate::collaboration::NewRequest {
                    body: "Which repo?".into(),
                    human_action: Some(crate::collaboration::HumanAction::Choice),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        let now = OffsetDateTime::now_utc();
        for (title, device) in [
            (
                "[tend:dispatch-secret-1] Completed reply from unknown@ is ready.".to_owned(),
                true,
            ),
            (format!("read {external} next"), true),
            (format!("read {external} next"), false),
        ] {
            dash.store.hydrate(vec![unknown(now)]).await;
            let preview = run(&dash, "owner", false, false, Request::Preview)
                .await
                .unwrap();
            let dismissed = run(
                &dash,
                "owner",
                false,
                false,
                Request::Dismiss {
                    targets: agent_targets(&preview),
                },
            )
            .await
            .unwrap();
            assert_eq!(dismissed.dismissed, 1, "{dismissed:?}");
            dash.home_sources
                .retitle_seen_for_test("owner", &title)
                .await;
            let undone = run(
                &dash,
                "owner",
                false,
                device,
                Request::Undo {
                    batch: dismissed.batch.unwrap(),
                },
            )
            .await
            .unwrap();
            let shown = undone.items[0].title.as_deref();
            if device {
                assert_eq!(shown, Some("silent"), "{title}");
            } else {
                assert_eq!(shown, Some(title.as_str()), "the operator's, as stored");
            }
        }
    }
}
