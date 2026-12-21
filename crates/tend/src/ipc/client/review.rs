use super::{Client, RuntimeError, PROTOCOL_VERSION};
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
