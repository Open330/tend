//! What an audit line may keep of a name a paired device sent.
//!
//! A client can put anything in an id field, a token by mistake included, and
//! the audit file keeps it. So a value is written as sent only when it names
//! something real; anything else is a short fingerprint, which can be matched
//! to a name one already has but holds nothing.
use super::external_work::tools::{fingerprint, is_issued_id, is_review_id};
use super::server::AppState;
use axum::http::StatusCode;

/// The names this server knows, and how the call that sent some ended.
pub(super) struct AuditNames {
    status: StatusCode,
    hosts: Vec<String>,
    sessions: Vec<String>,
}

impl AuditNames {
    pub(super) async fn read(state: &AppState, status: StatusCode) -> Self {
        let mut names = Self {
            status,
            hosts: Vec::new(),
            sessions: Vec::new(),
        };
        // A call that succeeded found what it names; no need to look.
        if let (false, Some(fleet)) = (status.is_success(), &state.fleet) {
            for host in fleet.store.snapshot_selected(None).await.hosts {
                names.hosts.push(host.alias);
                let agents = host.remote.into_iter().flat_map(|remote| remote.agents);
                names.sessions.extend(agents.map(|agent| agent.session_id));
            }
        }
        names
    }

    fn names_something(&self, field: &str, text: &str) -> bool {
        match field {
            _ if self.status.is_success() => true,
            "id" | "session_id" => {
                is_issued_id("id", text)
                    // A bare UUID: most agents' session ids, and follow-ups.
                    || is_issued_id("attempt", text)
                    || is_review_id(text)
                    || self.sessions.iter().any(|id| id == text)
                    // The item was found, but it changed or refused.
                    || (field == "id" && self.status == StatusCode::CONFLICT)
            }
            "host" => self.hosts.iter().any(|alias| alias == text),
            "project" => crate::paths::absolute_where_used(std::path::Path::new(text), true),
            // A pipeline has no shape of its own, and only the host it was
            // for knows its names.
            _ => false,
        }
    }

    /// `text`, sent as `field`, as an audit line keeps it.
    pub(super) fn shown(&self, field: &str, text: &str) -> String {
        let plain = text.chars().count() <= 200 && !text.chars().any(char::is_control);
        if plain && !text.is_empty() && self.names_something(field, text) {
            return text.to_owned();
        }
        format!(
            "<unrecognized:{}>",
            fingerprint(&format!("tend:device-{field}:{text}"))
        )
    }
}

/// An idempotency key: enough to tell a retry from a new call, never the key,
/// which may be any text.
pub(super) fn key(device: &str, key: &str) -> String {
    fingerprint(&format!("tend:device-key:{device}:{key}"))
}
