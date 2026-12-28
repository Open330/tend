//! HTTP dashboard for the tend daemon.
//!
//! The dashboard exposes daemon state over a small `axum`-based HTTP API
//! alongside the existing Unix-socket IPC. Optional control routes are
//! isolated from reads and always require a bearer token.
//!
//! ## Security model
//!
//! Default-secure: opt-in via `[dashboard] enabled = true`, bound to
//! `127.0.0.1` only. Non-loopback binds require both `allow_public =
//! true` (an explicit acknowledgement) and either a non-empty bearer
//! token or the explicit `auth = "none"` public-read-only opt-in.
//! `auth = "public_read"` keeps reads public while treating that token as
//! a browser PAT for control actions. Token comparison is constant-time.
//!
//! ## Layout
//!
//! - [`config`] — resolved [`DashboardConfig`] + the precedence rules
//!   that turn TOML + env + CLI into one set of values.
//! - [`auth`] — header-level bearer-token check (framework-agnostic).
//! - [`server`] — the `axum::Router`, handlers, and [`serve`] entrypoint.

// The HTTP server (`assets`, `auth`, `server`, `pane_stream`) is compiled
// only with the `dashboard` cargo feature, which `tendd` enables. The `tend`
// CLI builds without it: it needs the config schema, the Work records and
// the pane inventory, not axum and the embedded web assets.

#[cfg(feature = "dashboard")]
pub mod assets;
#[cfg(feature = "dashboard")]
mod audit_names;
#[cfg(feature = "dashboard")]
pub mod auth;
pub mod config;
#[cfg(feature = "dashboard")]
mod decision_submit;
#[cfg(feature = "dashboard")]
mod decisions;
#[cfg(feature = "dashboard")]
mod devices;
#[cfg(feature = "dashboard")]
pub(crate) mod dismiss_seen;
#[cfg(feature = "dashboard")]
mod external;
#[cfg(feature = "dashboard")]
mod external_work;
#[cfg(feature = "dashboard")]
pub(crate) mod home;
#[cfg(feature = "dashboard")]
mod oidc;
#[cfg(feature = "dashboard")]
pub(crate) mod older;
#[cfg(feature = "dashboard")]
pub mod operator;
#[cfg(feature = "dashboard")]
pub(crate) mod outside;
pub mod pane_scan;
#[cfg(feature = "dashboard")]
mod pane_stream;
#[cfg(feature = "dashboard")]
pub(crate) mod person_sign;
#[cfg(all(test, feature = "dashboard"))]
mod person_sign_tests;
#[cfg(feature = "dashboard")]
mod push;
#[cfg(feature = "dashboard")]
mod remote_mcp;
#[cfg(feature = "dashboard")]
pub mod server;
#[cfg(feature = "dashboard")]
pub mod sharing;
#[cfg(feature = "dashboard")]
mod task_finish;
#[cfg(feature = "dashboard")]
mod task_start;
#[cfg(feature = "dashboard")]
mod trusted_hubs;
#[cfg(feature = "dashboard")]
pub(crate) mod turn_people;
/// Durable operator annotations for work items. Public so read-only
/// consumers (the CLI's `work list`/`work show`) can show the stage the
/// dashboard records without a second copy of the schema.
pub mod work_store;

pub use config::{DashboardConfig, DashboardConfigError, DashboardOverrides};
/// The dashboard's audit file writer, for the local trust-hub requests.
#[cfg(feature = "dashboard")]
pub(crate) use decisions::try_audit;
pub use pane_scan::multi_host_pane_scan;
#[cfg(feature = "dashboard")]
pub use server::{router, serve, AppState, DashboardRuntimeConfig};
#[cfg(feature = "dashboard")]
pub use task_start::{TaskAgent, TaskAgents, TaskInput, TaskLauncher, TaskReceipt, TaskRunError};

/// Read the durable Work records without constructing the HTTP dashboard.
/// CLI surfaces use this together with [`crate::work::build_snapshot`] so the
/// web and terminal dashboards share one projection instead of re-inferring
/// Work from tmux names.
#[must_use]
pub fn load_work_records(path: Option<std::path::PathBuf>) -> Vec<crate::work::WorkRecord> {
    work_store::WorkStore::load(path).records()
}

/// A deterministic dispatch id for an approval card, derived from the proposal
/// row id, so `CollaborationStore::create` dedupes a second create (foreground,
/// sweep, or the unbound flow) to the SAME card instead of making a new one.
/// Linking that one card is then idempotent by construction. The row id itself
/// carries the proposal identity (participant + the caller's dispatch id for a
/// retried proposal reuse the same row id via `insert_deduped`).
fn card_dispatch_id(row_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("tend:external-approval-card:{row_id}").as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .hyphenated()
        .to_string()
}

/// Match a relay approval to its outbound row, including legacy dispatch IDs.
/// This is an identity check only. The operator route still authorizes decisions.
pub fn is_external_approval_card(row_id: &str, card_id: &str) -> bool {
    let id = card_dispatch_id(row_id);
    [true, false]
        .into_iter()
        .any(|external| crate::collaboration::dispatch_row_id(&id, external) == card_id)
}
