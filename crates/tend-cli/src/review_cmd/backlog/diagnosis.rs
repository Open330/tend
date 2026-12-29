//! What the plan can say about an old request beyond its signals: whether it
//! may already have reached (or been run by) its recipient, which guarded
//! step that leaves open, and how the request it follows up ended.
//!
//! Everything but the parent status is read off the row itself. Parents not
//! among the rows read are looked up by id on one body-free page, at most
//! [`MAX_IDS`] per call and only with `--plan`.

use super::outcomes::MAX_IDS;
use super::{
    clean, recovery, shell_word, Batch, ClaimRow, QueuedRow, Section, HOLD_INSPECT, MSG_INSPECT,
};
use serde::Serialize;
use std::collections::HashMap;
use tend::collaboration::{CollaborationRequest, RequestStatus, WorkMode};
use tend::ipc::Client;

/// How far a request got, from recorded evidence only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::review_cmd) enum Delivery {
    /// It was claimed.
    MayHaveRun,
    /// A wake or offer was recorded, or tend holds it as uncertain.
    Uncertain,
    /// Nothing records that it reached its recipient.
    NotRecorded,
}

impl Delivery {
    pub(super) fn why(self) -> &'static str {
        match self {
            Self::MayHaveRun => "it was claimed, so work may have run; do not dispatch it again",
            Self::Uncertain => {
                "delivery is uncertain, so the recipient may have read it; do not dispatch it again"
            }
            Self::NotRecorded => "no delivery or claim is recorded",
        }
    }
}

pub(super) fn delivery(request: &CollaborationRequest) -> Delivery {
    if request.status == RequestStatus::Claimed || request.claimed_at.is_some() {
        Delivery::MayHaveRun
    } else if recovery::held(request)
        || request.wake_delivery.is_some()
        || request.notified_at.is_some()
        || request.wake_prompt_observed_at.is_some()
        || request.wake_retry.is_some()
        || turn_offer_may_have_shown(request)
        // An external endpoint reads its feed; no wake is recorded for it.
        || request.to.external.is_some()
    {
        Delivery::Uncertain
    } else {
        Delivery::NotRecorded
    }
}

/// Whether the turn-offer record says anything may have reached the
/// recipient. The record alone does not: a `pointer_hold` is why tend typed
/// nothing. A typed-wake or notice reservation is released when nothing was
/// typed, so one still standing stays uncertain.
fn turn_offer_may_have_shown(request: &CollaborationRequest) -> bool {
    request.turn_offer.as_ref().is_some_and(|offer| {
        offer.latest_offer_at().is_some()
            || offer.typed_wake_at.is_some()
            || offer.protected_notice_at.is_some()
    })
}

/// The step for a queued row that is not interrupted but looks stuck.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Step {
    /// Never delivered and read-only: an expiry dry run is safe to offer.
    Expire { older_than_secs: i64, quiet: bool },
    /// Execute work: expiry skips its reservation, so review that instead.
    Hold,
    /// A review held for its protected recipient to accept: expiring it
    /// would also close any handoff card still open for it.
    Handoff,
    /// It may have been read: only confirm with the recipient.
    Confirm,
}

impl Step {
    pub(super) fn choose(
        request: &CollaborationRequest,
        delivery: Delivery,
        older_than_secs: i64,
        quiet: bool,
    ) -> Self {
        if delivery != Delivery::NotRecorded {
            Self::Confirm
        } else if request.work_mode == WorkMode::Execute {
            Self::Hold
        } else if request.review_held() {
            Self::Handoff
        } else {
            Self::Expire {
                older_than_secs,
                quiet,
            }
        }
    }

    /// The previewing command over `"$id"`, where one is safe.
    pub(super) fn preview(&self) -> Option<String> {
        let Self::Expire {
            older_than_secs,
            quiet,
        } = self
        else {
            return None;
        };
        Some(format!(
            "tend msg expire --older-than {older_than_secs}s --request-id \"$id\"{} --dry-run",
            if *quiet { " --quiet-only" } else { "" }
        ))
    }

    pub(super) fn inspect(&self) -> &'static str {
        match self {
            Self::Hold => HOLD_INSPECT,
            Self::Expire { .. } | Self::Handoff | Self::Confirm => MSG_INSPECT,
        }
    }

    pub(super) fn manual(&self) -> &'static str {
        match self {
            Self::Expire { quiet: true, .. } => {
                "review the expiry preview (a dry run) one id at a time; an unread notice may \
                 also simply wait for the recipient's next user turn"
            }
            Self::Expire { quiet: false, .. } => {
                "confirm the recipient is gone with tend status --all, then review the expiry \
                 preview (a dry run) one id at a time; send the work anew only after the old \
                 request is expired"
            }
            Self::Hold => {
                "an execute request: confirm the recipient with tend status --all and review its \
                 reservation read-only with tend msg hold ID; do not expire or resend"
            }
            Self::Handoff => {
                "a review held for its recipient to accept: confirm the recipient with tend status \
                 --all and look for an open handoff card in tend review queue --filter questions \
                 --limit 500; do not expire or resend"
            }
            Self::Confirm => {
                "confirm with the recipient (tend status --all), one id at a time; do not expire \
                 or resend: it may have been read"
            }
        }
    }

    /// The step as one row's `next` line.
    pub(super) fn line(&self, id: &str) -> String {
        let id = shell_word(&clean(id));
        match (self, self.preview()) {
            (_, Some(preview)) => format!(
                "{}   (preview; without --dry-run expires)",
                preview.replace("\"$id\"", &id)
            ),
            (Self::Hold, None) => format!(
                "tend msg hold {id}   (read-only: an execute request; do not expire or resend)"
            ),
            (Self::Handoff, None) => format!(
                "{}   (read-only: {id} is held for its recipient to accept; do not expire or \
                 resend)",
                super::RECOVERY_QUEUE
            ),
            (_, None) => format!(
                "tend msg list --scope all --request-id {id}   ({}; recheck, and do not expire \
                 it)",
                Delivery::Uncertain.why()
            ),
        }
    }
}

/// The request `request` follows: the original whose interruption it
/// mirrors, else its causal parent.
pub(super) fn parent_of(request: &CollaborationRequest) -> Option<String> {
    let mirrored = request
        .interruption
        .as_ref()
        .filter(|info| info.active)
        .map(|info| info.request_id.as_str());
    [mirrored, request.parent_request_id.as_deref()]
        .into_iter()
        .flatten()
        .find(|id| !id.is_empty() && *id != request.id)
        .map(str::to_owned)
}

/// How the request a planned row follows stands. It neither ends that row
/// nor proves whether the row itself ran.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(in crate::review_cmd) struct ParentOutcome {
    pub request_id: String,
    pub parent_request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<RequestStatus>,
    /// Why there is no status: `not_found`, or `not_read` past the lookup
    /// bound or after a failed read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<&'static str>,
}

/// Statuses at hand; `None` for a parent the store no longer has.
type Known = HashMap<String, Option<RequestStatus>>;

/// The distinct parents still to look up, in row order, bounded.
fn wanted(links: &[(&str, &str)], known: &Known) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for (_, parent) in links {
        if ids.len() == MAX_IDS {
            break;
        }
        if !known.contains_key(*parent) && !ids.iter().any(|id| id == parent) {
            ids.push((*parent).to_owned());
        }
    }
    ids
}

fn file(plan: &mut [Batch], links: &[(&str, &str)], known: &Known) {
    let links: HashMap<&str, &str> = links.iter().copied().collect();
    for batch in plan.iter_mut().filter(|batch| batch.section != "reviews") {
        batch.parents = batch
            .ids
            .iter()
            .filter_map(|id| {
                let parent = *links.get(id.as_str())?;
                let (status, unavailable) = match known.get(parent) {
                    Some(Some(status)) => (Some(*status), None),
                    Some(None) => (None, Some("not_found")),
                    None => (None, Some("not_read")),
                };
                Some(ParentOutcome {
                    request_id: id.clone(),
                    parent_request_id: parent.to_owned(),
                    status,
                    unavailable,
                })
            })
            .collect();
    }
}

/// Files each planned row's parent status on its batch. The rows read answer
/// for themselves; the rest take one read. When it fails, those parents are
/// filed as `not_read` and the reason is returned.
pub(super) async fn attach_parents(
    client: &Client,
    plan: &mut [Batch],
    claims: &Section<ClaimRow>,
    queued: Option<&Section<QueuedRow>>,
) -> Result<(), String> {
    let mut known = Known::new();
    let mut links: Vec<(&str, &str)> = Vec::new();
    for row in &claims.items {
        known.insert(row.id.clone(), Some(RequestStatus::Claimed));
        links.extend(
            row.parent
                .as_deref()
                .map(|parent| (row.id.as_str(), parent)),
        );
    }
    for row in queued.into_iter().flat_map(|section| &section.items) {
        known.insert(row.id.clone(), Some(RequestStatus::Queued));
        links.extend(
            row.parent
                .as_deref()
                .map(|parent| (row.id.as_str(), parent)),
        );
    }
    let ids = wanted(&links, &known);
    let read = super::request_outcomes(client, &ids).await;
    let result = read.map(|statuses| {
        known.extend(ids.into_iter().map(|id| {
            let status = statuses.get(&id).copied();
            (id, status)
        }));
    });
    file(plan, &links, &known);
    result
}

/// A status as its wire name.
pub(super) fn status_name(status: RequestStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::super::outcomes::tests::{daemon, kinds, page, Log};
    use super::super::{plan, queued_rows, recovery::Actions, render, Backlog};
    use super::*;
    use time::macros::datetime;
    use time::OffsetDateTime;

    const NOW: OffsetDateTime = datetime!(2026-12-16 12:00 UTC);

    /// A four-day-old queued read-only review for a session nobody tracks,
    /// with `extra` fields laid over it.
    fn row(id: &str, extra: serde_json::Value) -> CollaborationRequest {
        let participant = |session: &str| {
            serde_json::json!({
                "agent_kind": "claude_code", "agent_session_id": session, "pane": "%7",
                "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
                "state": "idle",
            })
        };
        let mut value = serde_json::json!({
            "id": id, "from": participant("s-from"), "to": participant("s-gone"),
            "kind": "review", "body": "", "expects_reply": true, "work_mode": "read_only",
            "status": "queued", "created_at": "2026-12-12T12:00:00Z",
        });
        let serde_json::Value::Object(extra) = extra else {
            panic!("extra fields must be an object");
        };
        for (key, field) in extra {
            value[key] = field;
        }
        serde_json::from_value(value).unwrap()
    }

    fn section(rows: &[CollaborationRequest]) -> Section<QueuedRow> {
        let live = ["s-live".to_owned()].into();
        queued_rows(rows, false, NOW, 86_400, Some(&live), &Actions::new())
    }

    fn interruption(of: &str, reason: &str) -> serde_json::Value {
        serde_json::json!({
            "request_id": of, "reason": reason, "active": true,
            "observed_at": "2026-12-12T13:00:00Z", "reset_at": null,
            "action_request_id": null, "decision": null,
        })
    }

    #[test]
    fn delivery_is_judged_from_recorded_evidence() {
        let at = "2026-12-12T12:01:00Z";
        let cases = [
            (serde_json::json!({}), Delivery::NotRecorded),
            (serde_json::json!({"notified_at": at}), Delivery::Uncertain),
            (
                serde_json::json!({"wake_delivery": "prepared"}),
                Delivery::Uncertain,
            ),
            (
                serde_json::json!({"wake_prompt_observed_at": at}),
                Delivery::Uncertain,
            ),
            // The hold itself says delivery began.
            (
                serde_json::json!({"interruption": interruption("req", "binding_unavailable")}),
                Delivery::Uncertain,
            ),
            // This one was interrupted because nothing reached it.
            (
                serde_json::json!({"interruption": interruption("req", "wake_undelivered")}),
                Delivery::NotRecorded,
            ),
            (serde_json::json!({"claimed_at": at}), Delivery::MayHaveRun),
            (
                serde_json::json!({"status": "claimed"}),
                Delivery::MayHaveRun,
            ),
        ];
        for (extra, expected) in cases {
            assert_eq!(delivery(&row("req", extra.clone())), expected, "{extra}");
        }
    }

    #[test]
    fn a_turn_offer_record_counts_only_when_something_may_have_been_shown() {
        let at = "2026-12-12T12:01:00Z";
        let hold = serde_json::json!({"reason": "recipient_not_idle", "since": at});
        let cases = [
            (serde_json::json!({}), Delivery::NotRecorded),
            (
                serde_json::json!({"pointer_hold": hold.clone()}),
                Delivery::NotRecorded,
            ),
            (
                serde_json::json!({"pointer_hold": hold, "last_stop_offer_at": at}),
                Delivery::Uncertain,
            ),
            (
                serde_json::json!({"first_offer_at": at}),
                Delivery::Uncertain,
            ),
            (
                serde_json::json!({"last_prompt_offer_at": at}),
                Delivery::Uncertain,
            ),
            // Reservations nobody released: something may have been typed.
            (
                serde_json::json!({"typed_wake_at": at}),
                Delivery::Uncertain,
            ),
            (
                serde_json::json!({"protected_notice_at": at}),
                Delivery::Uncertain,
            ),
        ];
        for (offer, expected) in cases {
            let mut request = row("req", serde_json::json!({"turn_offer": offer.clone()}));
            assert_eq!(delivery(&request), expected, "{offer}");
            // The backlog reads metadata pages: they keep this evidence.
            tend::collaboration::CollaborationReadView::Metadata.apply(&mut request);
            assert_eq!(delivery(&request), expected, "metadata: {offer}");
        }
    }

    #[test]
    fn a_held_review_is_routed_to_its_handoff_and_never_to_expiry() {
        let held = serde_json::json!({"route": "held"});
        let mut request = row(
            "req_held",
            serde_json::json!({"protected_review": held.clone()}),
        );
        tend::collaboration::CollaborationReadView::Metadata.apply(&mut request);
        let queued = section(&[
            request,
            row("req_lost", serde_json::json!({})),
            row(
                "req_seen",
                serde_json::json!({
                    "protected_review": held.clone(), "notified_at": "2026-12-12T12:01:00Z",
                }),
            ),
            row(
                "req_exec",
                serde_json::json!({"protected_review": held, "work_mode": "execute"}),
            ),
        ]);
        let step = |id: &str| {
            let row = queued.items.iter().find(|r| r.id == id).unwrap();
            row.step.clone().unwrap()
        };
        assert_eq!(step("req_held"), Step::Handoff);
        assert_eq!(step("req_seen"), Step::Confirm);
        assert_eq!(step("req_exec"), Step::Hold);
        let row = queued.items.iter().find(|r| r.id == "req_held").unwrap();
        let next = row.next.join("\n");
        assert!(!next.contains("tend msg expire"), "{next}");
        assert!(
            next.contains(super::super::RECOVERY_QUEUE)
                && next.contains("req_held is held for its recipient to accept"),
            "{next}"
        );

        // It shares its signal with an expirable row, but never its batch.
        let batches = plan(&Section::default(), &Section::default(), Some(&queued));
        let previewed: Vec<_> = batches.iter().filter(|b| b.preview.is_some()).collect();
        assert_eq!(previewed.len(), 1);
        assert_eq!(previewed[0].ids, ["req_lost"]);
        let batch = batches.iter().find(|b| b.ids == ["req_held"]).unwrap();
        assert_eq!(batch.delivery, Some(Delivery::NotRecorded));
        assert!(batch.manual.contains("handoff card"), "{}", batch.manual);
    }

    #[test]
    fn only_a_never_delivered_read_only_row_gets_an_expiry_preview() {
        let queued = section(&[
            row("req_lost", serde_json::json!({})),
            row(
                "req_woken",
                serde_json::json!({"notified_at": "2026-12-12T12:01:00Z"}),
            ),
            row("req_exec", serde_json::json!({"work_mode": "execute"})),
        ]);
        let next = |id: &str| {
            let row = queued.items.iter().find(|r| r.id == id).unwrap();
            row.next.join("\n")
        };
        assert!(next("req_lost").contains(
            "tend msg expire --older-than 86400s --request-id req_lost --dry-run   (preview"
        ));
        for id in ["req_woken", "req_exec"] {
            assert!(!next(id).contains("tend msg expire"), "{}", next(id));
        }
        assert!(next("req_woken").contains("may have read it"));
        assert!(next("req_exec").contains("tend msg hold req_exec   (read-only"));

        // Same signal, three batches: a preview never covers an unsafe row.
        let batches = plan(&Section::default(), &Section::default(), Some(&queued));
        let groups: Vec<_> = batches
            .iter()
            .map(|b| (b.ids.join(" "), b.delivery, b.preview.as_deref()))
            .collect();
        assert_eq!(
            groups,
            [
                ("req_woken".into(), Some(Delivery::Uncertain), None),
                (
                    "req_lost".into(),
                    Some(Delivery::NotRecorded),
                    Some("tend msg expire --older-than 86400s --request-id req_lost --dry-run")
                ),
                ("req_exec".into(), Some(Delivery::NotRecorded), None),
            ]
        );
        assert!(batches[0].manual.contains("do not expire or resend"));
        assert!(batches[2].inspect.ends_with("tend msg hold req_exec"));
    }

    #[test]
    fn a_quiet_notice_keeps_its_guard_apart_from_other_rows_of_one_signal() {
        let pending = serde_json::json!({
            "agent_kind": "claude_code", "agent_session_id": "pending-pane:%9", "pane": "%9",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle",
        });
        let queued = section(&[
            row("req_review", serde_json::json!({"to": pending.clone()})),
            row(
                "req_quiet",
                serde_json::json!({
                    "to": pending, "kind": "notice", "expects_reply": false, "notify": false,
                }),
            ),
        ]);
        let batches = plan(&Section::default(), &Section::default(), Some(&queued));
        assert_eq!(batches.len(), 2);
        for batch in &batches {
            assert_eq!(batch.category, super::super::RECIPIENT_UNREGISTERED);
            let preview = batch.preview.as_deref().unwrap();
            assert!(preview.ends_with(" --dry-run"), "{preview}");
            let quiet = batch.ids == ["req_quiet"];
            assert_eq!(preview.contains("--quiet-only"), quiet, "{preview}");
        }
    }

    #[test]
    fn a_parent_is_the_mirrored_original_first_and_never_the_row_itself() {
        let mirror = row(
            "req_m",
            serde_json::json!({
                "parent_request_id": "req_p",
                "interruption": interruption("req_orig", "binding_unavailable"),
            }),
        );
        assert_eq!(parent_of(&mirror).as_deref(), Some("req_orig"));
        let own = row(
            "req_o",
            serde_json::json!({
                "parent_request_id": "req_p",
                "interruption": interruption("req_o", "binding_unavailable"),
            }),
        );
        assert_eq!(parent_of(&own).as_deref(), Some("req_p"));
        assert_eq!(parent_of(&row("req", serde_json::json!({}))), None);
    }

    #[test]
    fn parent_lookups_are_distinct_bounded_and_skip_rows_at_hand() {
        let parents: Vec<String> = (0..MAX_IDS + 5).map(|n| format!("p{n}")).collect();
        let mut links: Vec<(&str, &str)> = vec![("a", "p0"), ("b", "p0"), ("c", "held")];
        links.extend(parents.iter().map(|parent| ("d", parent.as_str())));
        let known = Known::from([("held".to_owned(), Some(RequestStatus::Claimed))]);
        let ids = wanted(&links, &known);
        assert_eq!(ids, parents[..MAX_IDS]);
    }

    /// Files the parents of `req_a` (`p_done`), `req_b` (`p_gone`) and
    /// `req_c` (`req_a`, a row at hand) against a tendd answering `page`.
    #[cfg(unix)]
    async fn attached(page: serde_json::Value) -> (Result<(), String>, Vec<ParentOutcome>, Log) {
        let child =
            |id: &str, parent: &str| row(id, serde_json::json!({"parent_request_id": parent}));
        let queued = section(&[
            child("req_a", "p_done"),
            child("req_b", "p_gone"),
            child("req_c", "req_a"),
        ]);
        let mut batches = plan(&Section::default(), &Section::default(), Some(&queued));
        assert_eq!(batches.len(), 1);
        let dir = tempfile::tempdir().unwrap();
        let (client, log) = daemon(dir.path(), &["collaboration_request_ids_v1"], page);
        let claims = Section::default();
        let result = attach_parents(&client, &mut batches, &claims, Some(&queued)).await;
        (result, batches.remove(0).parents, log)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn all_parents_take_one_read_and_only_a_complete_one_says_not_found() {
        let outcomes = |parents: &[ParentOutcome]| -> Vec<_> {
            parents.iter().map(|p| (p.status, p.unavailable)).collect()
        };
        let at_hand = (Some(RequestStatus::Queued), None);

        let (result, parents, log) = attached(page(&[("p_done", "completed")], false)).await;
        assert_eq!(result, Ok(()));
        assert_eq!(
            outcomes(&parents),
            [
                (Some(RequestStatus::Completed), None),
                (None, Some("not_found")),
                at_hand,
            ]
        );
        assert_eq!(kinds(&log), ["hello", "collaboration_list"]);
        assert_eq!(
            log.lock().unwrap()[1]["query"]["request_ids"],
            serde_json::json!(["p_done", "p_gone"])
        );

        let (result, parents, _) = attached(page(&[("p_done", "completed")], true)).await;
        assert!(result.unwrap_err().contains("incomplete"));
        let not_read = (None, Some("not_read"));
        assert_eq!(outcomes(&parents), [not_read, not_read, at_hand]);
    }

    #[test]
    fn the_plan_names_each_parent_outcome_without_ending_or_unlocking_the_row() {
        let child = |id: &str, parent: &str| {
            row(
                id,
                serde_json::json!({
                    "parent_request_id": parent, "notified_at": "2026-12-12T12:01:00Z",
                }),
            )
        };
        let queued = section(&[
            child("req_a", "p_done"),
            child("req_b", "p_missing"),
            child("req_c", "p_unread"),
        ]);
        let mut batches = plan(&Section::default(), &Section::default(), Some(&queued));
        let links = [
            ("req_a", "p_done"),
            ("req_b", "p_missing"),
            ("req_c", "p_unread"),
        ];
        let known = Known::from([
            ("p_done".to_owned(), Some(RequestStatus::Completed)),
            ("p_missing".to_owned(), None),
        ]);
        file(&mut batches, &links, &known);
        assert_eq!(batches.len(), 1);
        // A completed parent does not make a possibly-read child expirable.
        assert!(batches[0].preview.is_none());
        let json = serde_json::to_value(&batches[0]).unwrap();
        assert_eq!(json["delivery"], "uncertain");
        assert_eq!(json["parents"][0]["status"], "completed");
        assert_eq!(json["parents"][1]["unavailable"], "not_found");
        assert_eq!(json["parents"][2]["unavailable"], "not_read");
        let backlog = Backlog {
            older_than_secs: 86_400,
            cutoff: NOW - time::Duration::days(1),
            liveness_checked: true,
            critical: false,
            reviews: Section::default(),
            claims: Section::default(),
            queued: Some(queued),
            plan: Some(batches),
        };
        let out = render(&backlog, NOW);
        assert!(out.contains("    reached: delivery is uncertain"), "{out}");
        assert!(
            out.contains(
                "    parents: req_a follows p_done (completed); req_b follows p_missing \
                 (not_found); req_c follows p_unread (not_read)   (a parent's outcome neither \
                 ends a request nor proves it ran)\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_recovery_batch_states_its_original_is_still_unanswered() {
        let lost = row(
            "req_lost",
            serde_json::json!({
                "status": "claimed", "claimed_at": "2026-12-12T12:01:00Z",
                "interruption": {
                    "request_id": "req_lost", "reason": "binding_unavailable", "active": true,
                    "observed_at": "2026-12-12T13:00:00Z", "reset_at": null,
                    "action_request_id": "rec_1", "decision": null,
                },
            }),
        );
        let states = Actions::from([(
            "req_lost".to_owned(),
            tend::collaboration::RecoveryState::Closed,
        )]);
        let claims = super::super::claim_rows(&[lost], false, NOW, NOW, None, &states);
        let batches = plan(&Section::default(), &claims, None);
        assert_eq!(batches[0].original_status, Some(RequestStatus::Claimed));
        assert_eq!(batches[0].delivery, Some(Delivery::MayHaveRun));
        let backlog = Backlog {
            older_than_secs: 0,
            cutoff: NOW,
            liveness_checked: true,
            critical: true,
            reviews: Section::default(),
            claims,
            queued: None,
            plan: Some(batches),
        };
        let out = render(&backlog, NOW);
        assert!(
            out.contains("[recovery closed] (1)")
                && out.contains("    original: still claimed; its recovery item's state does not"),
            "{out}"
        );
        // Rows keep their JSON shape: the diagnosis lives on the plan.
        let json = serde_json::to_value(&backlog).unwrap();
        assert!(json["claims"]["items"][0].get("parent").is_none(), "{json}");
        assert_eq!(json["plan"][0]["original_status"], "claimed");
    }
}
