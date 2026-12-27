//! What an audit line may keep of a name a paired device sent.
//!
//! A client can put anything in an id field, a token by mistake included, and
//! the audit file keeps it. So a refused call's value is written as sent only
//! when it equals a name this server already holds for that field, never
//! because it has the right form: a secret can be a path or a UUID too.
//! Anything else is a short fingerprint, which can be matched to a name one
//! already has but holds nothing.
use super::external_work::tools::fingerprint;
use super::server::AppState;
use axum::http::StatusCode;

/// The names this server knows, and how the call that sent some ended.
pub(super) struct AuditNames<'a> {
    state: &'a AppState,
    status: StatusCode,
    hosts: Vec<String>,
    sessions: Vec<String>,
    /// Folders this server's settings name and agents work in.
    projects: Vec<String>,
}

impl<'a> AuditNames<'a> {
    pub(super) async fn read(state: &'a AppState, status: StatusCode) -> Self {
        let mut names = Self {
            state,
            status,
            hosts: Vec::new(),
            sessions: Vec::new(),
            projects: Vec::new(),
        };
        // A call that succeeded found what it names; no need to look.
        if status.is_success() {
            return names;
        }
        names.projects =
            crate::config::DashboardTomlConfig::approved_work_projects(&state.config.work_projects)
                .collect();
        if let Some(fleet) = &state.fleet {
            for host in fleet.store.snapshot_selected(None).await.hosts {
                names.hosts.push(host.alias);
                for agent in host.remote.into_iter().flat_map(|remote| remote.agents) {
                    names.sessions.push(agent.session_id);
                    names.projects.extend(agent.cwd);
                }
            }
        }
        names
    }

    async fn knows(&self, field: &str, text: &str) -> bool {
        let one_of = |known: &[String]| known.iter().any(|name| name == text);
        match field {
            _ if self.status.is_success() => true,
            "host" => one_of(&self.hosts),
            "session_id" => one_of(&self.sessions),
            "project" => one_of(&self.projects),
            // A waiting agent, a follow-up, a request to the person or a
            // review. A finished unit is named in its `home_reviewed` line.
            "id" => {
                let console = crate::collaboration::Participant::operator_console();
                one_of(&self.sessions)
                    || self.state.devices.followup(text).is_some()
                    || self.state.reviews.get(text.to_owned()).await.is_ok()
                    || (self.state.collaboration.peek_for(&console, text).await).is_ok()
            }
            // Only the host a pipeline was for knows its names.
            _ => false,
        }
    }

    /// `text`, sent as `field`, as an audit line keeps it.
    pub(super) async fn shown(&self, field: &str, text: &str) -> String {
        kept_if(self.knows(field, text).await, field, text)
    }
}

/// `text`, sent as `field`, when it is `known`; otherwise its fingerprint.
/// A known name that has the form of a credential is not kept either.
pub(super) fn kept_if(known: bool, field: &str, text: &str) -> String {
    let plain = text.chars().count() <= 200 && !text.chars().any(char::is_control);
    if known && plain && !text.is_empty() && crate::agent_records::redact(text) == text {
        return text.to_owned();
    }
    format!(
        "<unrecognized:{}>",
        fingerprint(&format!("tend:device-{field}:{text}"))
    )
}

/// An idempotency key: enough to tell a retry from a new call, never the key,
/// which may be any text.
pub(super) fn key(device: &str, key: &str) -> String {
    fingerprint(&format!("tend:device-key:{device}:{key}"))
}
