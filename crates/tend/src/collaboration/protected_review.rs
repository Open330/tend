//! A protected reviewer can receive a mailbox pointer with a pane opt-in
//! or positive launch evidence. Other reviews get a durable operator handoff.
use super::{
    CollaborationError, CollaborationRequest, CollaborationStore, NewRequest, Participant,
    ProcessFence, RequestKind, RequestStatus, WorkMode,
};
use crate::{launch_identity, AgentState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "route", rename_all = "snake_case")]
pub enum Route {
    Notice { launch_id: String },
    OptedIn,
    Held,
}

pub(super) const SERVICE_SESSION: &str = "tend:review-handoff";
pub(super) const SERVICE_PANE: &str = "tend-review-handoff";

impl CollaborationRequest {
    #[must_use]
    pub fn review_held(&self) -> bool {
        self.protected_review == Some(Route::Held)
    }

    #[must_use]
    pub fn review_can_wake(&self) -> bool {
        matches!(
            self.protected_review,
            Some(Route::Notice { .. } | Route::OptedIn)
        )
    }

    #[must_use]
    pub fn protected_review_prompt(&self) -> String {
        format!("1 review queued: tend msg accept {}", self.id)
    }

    #[must_use]
    pub fn review_handoff_instruction(&self) -> String {
        format!(
            "Your turn on the recipient host. In {}, run `tend msg accept {}`.",
            self.to.label(),
            self.id
        )
    }
}

impl CollaborationStore {
    pub(super) async fn protected_review_route(
        &self,
        from: &Participant,
        to: &Participant,
        input: &NewRequest,
    ) -> Option<Route> {
        if input.kind != RequestKind::Review
            || input.user_authorized
            || from.console
            // An external recipient has no pane and no launch: it claims through
            // its event feed, never by a pane-local opt-in or a launch mark, and
            // its operator has no pane to be told to "accept in the recipient's
            // pane". The protected-review pane/handoff machinery does not apply.
            || to.is_external()
            || to.accepts_peer_work()
            || self.has_live_pending_worker_grant(to).await
        {
            return None;
        }
        if input.notify == Some(false)
            || !self
                .turn_continuation
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Some(Route::Held);
        }
        if input.work_mode == WorkMode::ReadOnly && review_opted_in(to).await {
            return Some(Route::OptedIn);
        }
        Some(
            agent_owned_launch(to)
                .await
                .map_or(Route::Held, |launch_id| Route::Notice { launch_id }),
        )
    }

    pub async fn protected_review_still_queued(
        &self,
        id: &str,
        to: &Participant,
        route: &Route,
    ) -> bool {
        self.requests.read().await.get(id).is_some_and(|request| {
            request.status == RequestStatus::Queued
                && request.to.same_endpoint(to)
                && request.to.same_session(to)
                && (*route != Route::OptedIn || request.notified_at.is_none())
                && request.protected_review.as_ref() == Some(route)
        })
    }

    /// If the launch or client evidence changed while queued, park the
    /// review and create its operator card in the same durable mutation.
    pub async fn hold_protected_review(
        &self,
        id: &str,
        recipient: &Participant,
    ) -> Result<(), CollaborationError> {
        let _transaction = self.transaction_lock.lock().await;
        let row = {
            let requests = self.requests.read().await;
            let Some(request) = requests.get(id).filter(|request| {
                request.status == RequestStatus::Queued
                    && request.to.same_endpoint(recipient)
                    && request.to.same_session(recipient)
                    && request.review_can_wake()
            }) else {
                return Ok(());
            };
            let mut row = request.clone();
            row.protected_review = Some(Route::Held);
            row.wake_retry = None;
            row
        };
        let handoff = handoff(&row, OffsetDateTime::now_utc());
        self.commit_request_rows(&[row, handoff]).await?;
        self.publish_change();
        Ok(())
    }
}

/// Cards are visible only while their original review awaits acceptance.
pub(super) fn handoff_pending(
    requests: &std::collections::HashMap<String, CollaborationRequest>,
    card: &CollaborationRequest,
) -> bool {
    card.from.agent_session_id != SERVICE_SESSION
        || card
            .parent_request_id
            .as_ref()
            .and_then(|id| requests.get(id))
            .is_some_and(|parent| parent.status == RequestStatus::Queued && parent.review_held())
}

pub(super) fn handoff(parent: &CollaborationRequest, now: OffsetDateTime) -> CollaborationRequest {
    let mut card = super::sender_follow::gone_sender_action(
        parent,
        format!("review-handoff-{}", parent.id),
        now,
    );
    card.from.agent_session_id = SERVICE_SESSION.into();
    card.from.pane = SERVICE_PANE.into();
    card.from.alias = Some("Tend review handoff".into());
    card.to_slot = None;
    card.rebound_from.clear();
    card.expects_reply = true;
    card.notify = None;
    card.user_authorized = false;
    card.wake_retry = None;
    card.paths.clear();
    card.artifacts.clear();
    card.links.clear();
    card.body = format!(
        "Review queued for {}\n{}. The review stays in the recipient's mailbox until claimed.",
        parent.to.label(),
        parent.review_handoff_instruction()
    );
    card.decision = Some(crate::decision::Decision {
        needed: Some(format!("Review queued for {}", parent.to.label())),
        options: vec!["Acknowledge".into()],
        ..Default::default()
    });
    if let Some(state) = &mut card.system_ask {
        state
            .subject_session
            .clone_from(&parent.to.agent_session_id);
    }
    card
}

const REVIEW_OPT_IN: &str = "@tend_accept_reviews";

/// Set a pane-local opt-in for this live session. The option survives a
/// daemon restart, but a different session or a new pane process must opt in.
pub fn set_review_opt_in(recipient: &Participant, enabled: bool) -> Result<(), String> {
    let (pane, endpoint) = review_endpoint(recipient)
        .ok_or_else(|| "review wake requires a registered tmux or rmux agent pane".to_owned())?;
    let capture = |args: &[&str]| pane_control(recipient, endpoint, args).ok();
    let (token, _) = review_opt_in_token(recipient, pane, capture, enabled)
        .ok_or_else(|| "the current agent process in this pane could not be verified".to_owned())?;
    let value = if enabled { token.as_str() } else { "off" };
    pane_control(
        recipient,
        endpoint,
        &["set-option", "-p", "-t", pane, REVIEW_OPT_IN, value],
    )?;
    Ok(())
}

pub async fn review_opted_in(recipient: &Participant) -> bool {
    let recipient = recipient.clone();
    tokio::task::spawn_blocking(move || {
        let Some((pane, endpoint)) = review_endpoint(&recipient) else {
            return false;
        };
        review_opt_in_token(
            &recipient,
            pane,
            |args| pane_control(&recipient, endpoint, args).ok(),
            false,
        )
        .is_some_and(|(token, saved)| token == saved)
    })
    .await
    .unwrap_or(false)
}

fn review_endpoint(recipient: &Participant) -> Option<(&str, &str)> {
    if recipient.console
        || recipient.agent_session_id.is_empty()
        || super::is_pending_session(&recipient.agent_session_id)
        || recipient
            .agent_session_id
            .starts_with(crate::state::SYNTHETIC_SESSION_PREFIX)
        || recipient.state == AgentState::Stopped
    {
        return None;
    }
    let pane = recipient
        .pane
        .strip_prefix("rmux:")
        .unwrap_or(&recipient.pane);
    let digits = pane.strip_prefix('%')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((pane, recipient.socket.as_deref()?))
}

fn pane_control(recipient: &Participant, endpoint: &str, args: &[&str]) -> Result<String, String> {
    if recipient.pane.starts_with("rmux:") {
        crate::RmuxBackend::with_endpoint(endpoint).capture_control(args)
    } else {
        crate::tmux::capture_control_on(Some(endpoint), args).map_err(|error| error.to_string())
    }
}

fn review_opt_in_token(
    recipient: &Participant,
    pane: &str,
    capture: impl Fn(&[&str]) -> Option<String>,
    verify_provider: bool,
) -> Option<(String, String)> {
    let format = format!(
        "#{{pane_id}}\t#{{window_id}}\t#{{pane_pid}}\t#{{pane_dead}}\t#{{pane_current_command}}\t#{{{REVIEW_OPT_IN}}}"
    );
    let live = capture(&["display-message", "-p", "-t", pane, &format])?;
    let [actual_pane, window, pid, "0", command, saved] = live
        .trim_end_matches(['\r', '\n'])
        .split('\t')
        .collect::<Vec<_>>()[..]
    else {
        return None;
    };
    if actual_pane != pane || window != recipient.room.window_id {
        return None;
    }
    let pid = pid.parse().ok()?;
    if verify_provider && foreground_provider(command, pid) != Some(recipient.agent_kind) {
        return None;
    }
    let process = ProcessFence::capture(pid)?;
    let token = Sha256::digest(format!(
        "{pane}\n{window}\n{pid}\n{}\n{}",
        process.birth, recipient.agent_session_id
    ));
    Some((format!("{token:x}"), saved.to_owned()))
}

fn foreground_provider(command: &str, pid: u32) -> Option<crate::AgentKind> {
    crate::discovery::classify_command(command).or_else(|| {
        crate::discovery::is_wrapper_command(command)
            .then(|| crate::discovery::classify_descendants(pid))
            .flatten()
    })
}

/// Read from the recipient's exact multiplexer server. A live launch mark
/// alone is insufficient: check the archive, birth of the created pane's
/// process, foreground provider, and the clients viewing this window.
pub async fn agent_owned_launch(recipient: &Participant) -> Option<String> {
    let recipient = recipient.clone();
    tokio::task::spawn_blocking(move || probe_agent_owned_launch(&recipient))
        .await
        .ok()
        .flatten()
}

fn probe_agent_owned_launch(recipient: &Participant) -> Option<String> {
    if super::is_pending_session(&recipient.agent_session_id)
        || recipient
            .agent_session_id
            .starts_with(crate::state::SYNTHETIC_SESSION_PREFIX)
        || recipient.state == AgentState::Stopped
    {
        return None;
    }
    let endpoint = recipient.socket.as_deref()?;
    let pane = recipient
        .pane
        .strip_prefix("rmux:")
        .unwrap_or(&recipient.pane);
    if !pane.starts_with('%') {
        return None;
    }
    let capture = |args: &[&str]| pane_control(recipient, endpoint, args).ok();
    verify_launch(recipient, &launch_identity::archive_directory()?, capture)
}

fn verify_launch(
    recipient: &Participant,
    archive: &std::path::Path,
    capture: impl Fn(&[&str]) -> Option<String>,
) -> Option<String> {
    let endpoint = recipient.socket.as_deref()?;
    let pane = recipient
        .pane
        .strip_prefix("rmux:")
        .unwrap_or(&recipient.pane);
    let live = capture(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{pane_id}\t#{window_id}\t#{pane_pid}\t#{@tend_launch_id}\t#{pane_dead}\t#{pane_current_command}",
    ])?;
    let [actual_pane, window, pid, launch_id, "0", command] = live
        .trim_end_matches(['\r', '\n'])
        .split('\t')
        .collect::<Vec<_>>()[..]
    else {
        return None;
    };
    if actual_pane != pane || window != recipient.room.window_id {
        return None;
    }
    let pid = pid.parse().ok()?;
    if foreground_provider(command, pid) != Some(recipient.agent_kind) {
        return None;
    }
    let record = launch_identity::read_archive(archive, launch_id)?;
    let receipt = record.receipt.as_ref()?;
    let creator = record.creation.get("creator")?.as_object()?;
    let recorded_endpoint = receipt.endpoint.as_deref()?;
    if record.failed
        || record.no_exec
        || record.wrapper_forks
        || record.provider != Some(recipient.agent_kind)
        || record
            .expected_session
            .as_ref()
            .is_some_and(|expected| expected != &recipient.agent_session_id)
        || creator.get("agent_session_id")?.as_str()?.is_empty()
        || !receipt.marked
        || receipt.launch_id != launch_id
        || receipt.pane != recipient.pane
        || !crate::backend::pane_endpoints_match(Some(&recipient.pane), endpoint, recorded_endpoint)
    {
        return None;
    }
    let clients = capture(&["list-clients", "-F", "#{window_id}"])?;
    if clients.lines().any(|client| {
        client == window
            || client
                .strip_prefix('@')
                .and_then(|id| id.parse::<u64>().ok())
                .is_none()
    }) {
        return None;
    }
    let same_process = receipt
        .pane_process
        .as_ref()
        .is_some_and(|fence| fence.pid == pid && fence.is_current())
        || receipt.process.as_ref().is_some_and(|fence| {
            fence.pid == pid && launch_identity::ProcessKey::read(pid).as_ref() == Some(fence)
        });
    same_process.then(|| launch_id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        collaboration::{ProcessFence, RoomId},
        AgentKind,
    };
    use launch_identity::{LaunchReceipt, LaunchRecord};

    #[test]
    #[cfg(any(unix, windows))]
    fn creation_evidence_and_unattended_window_are_both_required() {
        let archive = tempfile::tempdir().unwrap();
        let launch_id = uuid::Uuid::new_v4().to_string();
        let pid = std::process::id();
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("scratch".into()),
            window_id: "@3".into(),
        };
        let mut recipient = Participant::console(room);
        recipient.console = false;
        recipient.pane = "%8".into();
        recipient.socket = Some("scratch".into());
        recipient.agent_kind = AgentKind::ClaudeCode;
        recipient.agent_session_id = "reviewer".into();
        let capture = |command: &[&str], clients: &str| match command[0] {
            "display-message" => Some(format!("%8\t@3\t{pid}\t{launch_id}\t0\tclaude\n")),
            "list-clients" => Some(clients.into()),
            _ => None,
        };
        let verify = |recipient: &Participant, clients: &str| {
            verify_launch(recipient, archive.path(), |cmd| capture(cmd, clients))
        };
        let mut record = LaunchRecord {
            launch_id: launch_id.clone(),
            provider: Some(recipient.agent_kind),
            expected_session: Some(recipient.agent_session_id.clone()),
            receipt: Some(LaunchReceipt {
                launch_id: launch_id.clone(),
                pane: recipient.pane.clone(),
                endpoint: recipient.socket.clone(),
                marked: true,
                pane_process: ProcessFence::capture(pid),
                process: None,
                server: None,
                server_start_time: None,
            }),
            ..LaunchRecord::default()
        };
        let file = archive.path().join(format!("{launch_id}.json"));
        let save = |record: &LaunchRecord| {
            std::fs::write(&file, serde_json::to_vec(record).unwrap()).unwrap();
        };
        save(&record);
        assert_eq!(
            verify(&recipient, ""),
            None,
            "detached without agent ownership"
        );
        record.creation.insert(
            "creator".into(),
            serde_json::json!({"agent_session_id":"initiating-agent"}),
        );
        save(&record);
        assert_eq!(verify(&recipient, ""), Some(launch_id.clone()));
        assert_eq!(
            verify(&recipient, "@3\n"),
            None,
            "attached client in the same window"
        );
        assert_eq!(verify(&recipient, "unsupported format\n"), None);
        let mut replacement = recipient.clone();
        replacement.agent_session_id = "replacement".into();
        assert_eq!(verify(&replacement, ""), None, "replacement conversation");
        record
            .receipt
            .as_mut()
            .unwrap()
            .pane_process
            .as_mut()
            .unwrap()
            .birth = "stale".into();
        save(&record);
        assert_eq!(verify(&recipient, ""), None, "reused process identity");
    }
}
