//! A send's definite refusal, typed, as it crosses the daemon socket and
//! Fleet: the mailbox refused it before it stored anything, so nothing was
//! created and nothing can arrive later.
//!
//! The daemon names it beside its error message (`error_code`), a relay
//! sends it as its error frame's `code`, and the Fleet manager puts that code
//! at the start of the command's error ([`SendRefusal::fleet_error`]), the
//! one place a dashboard reads it back ([`SendRefusal::from_fleet_error`]).
//! The message after it is the host's own words and is never parsed.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendRefusal {
    /// The execute request's paths overlap another agent's open execute
    /// request: it may be accepted once that one ends.
    PathOverlap,
    /// The execute request could not be reserved at all (for example the
    /// recipient has no known working directory).
    ExecuteUnreserved,
}

/// How a Fleet command error starts when it carries a typed refusal.
const FLEET_PREFIX: &str = "refused ";

/// What a relay older than these codes sent for the same refusals: its
/// generic error code and the daemon's message after the relay's context.
/// Only an exact start counts.
const LEGACY_PREFIX: &str = "remote request_failed: sending collaboration request: ";
const LEGACY_OVERLAP: &str = "execute paths overlap open execute request ";
const LEGACY_UNRESERVED: &str = "execute request refused: ";
/// The rest of an overlap refusal as it crosses Fleet.
const OVERLAP_REST: &str = "held by another agent's open work on this host; narrow paths, wait for it, name the task's own worktree in paths, or set allow_path_overlap";

/// A device-visible detail an older dashboard stored with the host's whole
/// overlap message in it: shown without that message.
#[must_use]
pub fn redact_overlap_detail(detail: &str) -> Option<&'static str> {
    detail.contains(LEGACY_OVERLAP).then_some(
        "the host refused it: another agent's open work held files this session would change; nothing was delivered",
    )
}

impl SendRefusal {
    /// The refusal a collaboration error is, when it is one of these.
    #[must_use]
    pub fn of(error: &super::CollaborationError) -> Option<Self> {
        match error {
            super::CollaborationError::PathOverlap { .. } => Some(Self::PathOverlap),
            super::CollaborationError::ExecuteUnreserved(_) => Some(Self::ExecuteUnreserved),
            _ => None,
        }
    }

    /// The daemon's `error_code`.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::PathOverlap => "path_overlap",
            Self::ExecuteUnreserved => "execute_unreserved",
        }
    }

    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "path_overlap" => Some(Self::PathOverlap),
            "execute_unreserved" => Some(Self::ExecuteUnreserved),
            _ => None,
        }
    }

    /// A relay error frame's `code` for it.
    #[must_use]
    pub fn relay_code(self) -> &'static str {
        match self {
            Self::PathOverlap => "collaboration_path_overlap",
            Self::ExecuteUnreserved => "collaboration_execute_unreserved",
        }
    }

    #[must_use]
    pub fn from_relay_code(code: &str) -> Option<Self> {
        [Self::PathOverlap, Self::ExecuteUnreserved]
            .into_iter()
            .find(|refusal| refusal.relay_code() == code)
    }

    /// The refusal's words as they cross Fleet: the host's own message for
    /// a refusal with nothing private in it, and for an overlap a fixed one
    /// without the holder's request id or paths (another agent's work the
    /// reader may not see). It starts as the store's message does, so a
    /// controller that predates the code still reads it as an overlap.
    #[must_use]
    pub fn fleet_message(self, message: &str) -> String {
        match self {
            Self::PathOverlap => format!("{LEGACY_OVERLAP}{OVERLAP_REST}"),
            Self::ExecuteUnreserved => message.to_owned(),
        }
    }

    /// The refusal a daemon that predates `error_code` gave, by the exact
    /// start of its message (the store's own wording).
    #[must_use]
    pub fn from_daemon_message(message: &str) -> Option<Self> {
        if message.starts_with(LEGACY_OVERLAP) {
            Some(Self::PathOverlap)
        } else if message.starts_with(LEGACY_UNRESERVED) {
            Some(Self::ExecuteUnreserved)
        } else {
            None
        }
    }

    /// The Fleet command error that carries it: `refused <relay code>: `
    /// and the host's message.
    #[must_use]
    pub fn fleet_error(self, message: &str) -> String {
        format!("{FLEET_PREFIX}{}: {message}", self.relay_code())
    }

    /// The refusal a Fleet command error carries, read only from its start:
    /// the typed form, or the exact form a relay older than these codes
    /// gave the same two refusals. Anything else (a timeout, a lost
    /// connection, any other failure) is `None`: it says nothing definite.
    #[must_use]
    pub fn from_fleet_error(error: &str) -> Option<Self> {
        if let Some(rest) = error.strip_prefix(FLEET_PREFIX) {
            let (code, _) = rest.split_once(": ")?;
            return Self::from_relay_code(code);
        }
        Self::from_daemon_message(error.strip_prefix(LEGACY_PREFIX)?)
    }
}

#[cfg(test)]
mod tests {
    use super::SendRefusal;
    use crate::collaboration::CollaborationError;

    #[test]
    fn each_refusal_round_trips_through_its_codes() {
        for refusal in [SendRefusal::PathOverlap, SendRefusal::ExecuteUnreserved] {
            assert_eq!(SendRefusal::from_code(refusal.code()), Some(refusal));
            assert_eq!(
                SendRefusal::from_relay_code(refusal.relay_code()),
                Some(refusal)
            );
            assert_eq!(
                SendRefusal::from_fleet_error(&refusal.fleet_error("whatever the host said")),
                Some(refusal)
            );
        }
        let overlap = CollaborationError::PathOverlap {
            request_id: "req_1".into(),
            path: "/repo".into(),
        };
        assert_eq!(SendRefusal::of(&overlap), Some(SendRefusal::PathOverlap));
        let redacted = SendRefusal::PathOverlap.fleet_message(&overlap.to_string());
        assert!(
            !redacted.contains("req_1") && !redacted.contains("/repo"),
            "{redacted}"
        );
        assert_eq!(
            SendRefusal::from_fleet_error(&format!(
                "remote request_failed: sending collaboration request: {redacted}"
            )),
            Some(SendRefusal::PathOverlap),
            "an older controller still reads it as an overlap"
        );
        assert!(
            super::redact_overlap_detail(&format!("the host refused it ({overlap})")).is_some()
        );
        assert!(super::redact_overlap_detail("the session ended").is_none());
        let unreserved = CollaborationError::ExecuteUnreserved("no directory".into());
        assert_eq!(
            SendRefusal::of(&unreserved),
            Some(SendRefusal::ExecuteUnreserved)
        );
        assert_eq!(SendRefusal::of(&CollaborationError::Disabled), None);
        // A daemon without `error_code`: its own message, from the start.
        assert_eq!(
            SendRefusal::from_daemon_message(&overlap.to_string()),
            Some(SendRefusal::PathOverlap)
        );
        assert_eq!(
            SendRefusal::from_daemon_message(&unreserved.to_string()),
            Some(SendRefusal::ExecuteUnreserved)
        );
        assert_eq!(
            SendRefusal::from_daemon_message(&format!("wrapped: {overlap}")),
            None
        );
    }

    /// Only the start of an error counts: the words of a refusal inside any
    /// other error (a timeout, a relay's own failure) are not a refusal.
    #[test]
    fn only_a_refusal_at_the_start_counts() {
        let overlap = CollaborationError::PathOverlap {
            request_id: "req_1".into(),
            path: "/repo".into(),
        };
        let unreserved = CollaborationError::ExecuteUnreserved("no directory".into());
        // What a relay before these codes sent, through the Fleet manager.
        assert_eq!(
            SendRefusal::from_fleet_error(&format!(
                "remote request_failed: sending collaboration request: {overlap}"
            )),
            Some(SendRefusal::PathOverlap)
        );
        assert_eq!(
            SendRefusal::from_fleet_error(&format!(
                "remote request_failed: sending collaboration request: {unreserved}"
            )),
            Some(SendRefusal::ExecuteUnreserved)
        );
        for other in [
            "fleet command timed out after 20s".to_owned(),
            format!("timed out; last error: {overlap}"),
            format!("remote request_failed: reading collaboration request: {overlap}"),
            format!("remote bad_request: {overlap}"),
            "refused collaboration_something_else: no".to_owned(),
            "refused collaboration_path_overlap".to_owned(),
        ] {
            assert_eq!(SendRefusal::from_fleet_error(&other), None, "{other}");
        }
    }
}
