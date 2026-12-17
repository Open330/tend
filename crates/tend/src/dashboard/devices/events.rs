//! `GET /api/device/events`: a live "the Fleet changed" signal for an
//! `operate` device, so the app fetches `GET /api/device/fleet` when there
//! is something to fetch instead of every few seconds.
//!
//! The stream carries no Fleet data at all: only that something
//! `/api/device/fleet` reads may have changed, numbered per connection.
//! The source is the same `FleetStore` that route reads, through its own
//! broadcast (`FleetStore::subscribe`): every host insert or visible change
//! publishes there. Mailbox-only notices (no host content changed) are
//! skipped, and timestamp-only changes are never published (a host's
//! `last_seen_at` moving alone, the snapshot's `generated_at`): a poll picks
//! those up. A due signal is sent only when the device's answer itself
//! changed since the last frame (a digest of it, those two moments left
//! out), so an external participant's agent moving only a moment that
//! answer hides signals nothing. On the wire (`text/event-stream`):
//!
//! - `event: ready` / `data: 0`, once, first: the stream is up; fetch once
//!   now, since a change may have landed before it.
//! - `event: changed` / `data: <n>`: fetch again. Bursts are coalesced: the
//!   first change after a quiet [`COALESCE`] is sent at once, later ones in
//!   the same window are folded into one signal at its end. A lagged
//!   receiver is a change too.
//! - `:` comment lines every [`HEARTBEAT`], so proxies (a Cloudflare
//!   tunnel) keep the connection open and the client notices a dead one.
//!
//! The device is authorized again right before every frame is yielded, the
//! first (`ready`) included: a device removed, limited to deciding, or whose
//! token expired is sent no frame after that. Each stream ends after
//! [`LIFETIME`] and the client reconnects. At most [`PER_DEVICE`] streams
//! per device and [`TOTAL`] in all (429 beyond); a slot is freed when the
//! response body is dropped.
//!
//! All of this is evaluated when the HTTP server polls the body for its
//! next frame. While the client reads, that is at least every
//! [`HEARTBEAT`], so a revoked device loses the stream within it. A client
//! that stops reading (transport backpressure) is not polled: its stream,
//! slot and socket stay until the HTTP server or the OS drops the
//! connection, but it is sent nothing past a revocation, since no frame is
//! yielded without the authorization check right before it.
use super::{DeviceAuth, Devices, Scope};
use crate::dashboard::server::AppState;
use crate::fleet::FleetUpdate;
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, Sse},
        IntoResponse, Json, Response,
    },
    Extension,
};
use futures::stream::{self, Stream};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

/// Shortest gap between two `changed` signals.
pub(super) const COALESCE: Duration = Duration::from_millis(200);
/// A comment line this often while nothing changes.
pub(super) const HEARTBEAT: Duration = Duration::from_secs(15);
/// A stream ends after this long; the client opens a new one.
pub(super) const LIFETIME: Duration = Duration::from_secs(30 * 60);
/// Open streams per device.
pub(super) const PER_DEVICE: usize = 4;
/// Open streams for all devices together.
pub(super) const TOTAL: usize = 64;
/// How long a client should wait before reconnecting (the SSE `retry:`).
const RETRY: Duration = Duration::from_secs(3);

/// Open streams per device id.
#[derive(Default)]
pub(in crate::dashboard) struct Slots(Mutex<HashMap<String, usize>>);

impl Slots {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(super) fn open(&self) -> usize {
        self.lock().values().sum()
    }
}

/// One open stream; frees its slot when the stream is dropped (the client
/// went away, the stream ended, or the server stopped).
struct Slot {
    devices: Arc<Devices>,
    id: String,
}

impl Slot {
    fn take(devices: &Arc<Devices>, id: &str) -> Option<Self> {
        let mut slots = devices.streams.lock();
        let total: usize = slots.values().sum();
        let mine = slots.get(id).copied().unwrap_or(0);
        if total >= TOTAL || mine >= PER_DEVICE {
            return None;
        }
        slots.insert(id.to_owned(), mine + 1);
        Some(Self {
            devices: devices.clone(),
            id: id.to_owned(),
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut slots = self.devices.streams.lock();
        if let Some(count) = slots.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                slots.remove(&self.id);
            }
        }
    }
}

/// Whether an update can change what `/api/device/fleet` answers. A
/// mailbox notice moves no host content; anything else may.
fn visible(update: &FleetUpdate) -> bool {
    update.resync || update.mailbox_revision.is_none()
}

/// When to send a `changed` signal for a change seen at `now`: at once
/// after a quiet window, else at the end of the current one.
pub(super) fn due(last_signal: Option<Instant>, now: Instant) -> Instant {
    match last_signal {
        Some(last) if now < last + COALESCE => last + COALESCE,
        _ => now,
    }
}

struct Watch {
    state: AppState,
    /// Only the `Authorization` header, to authorize each frame again.
    credential: HeaderMap,
    device: String,
    updates: broadcast::Receiver<FleetUpdate>,
    /// A change not yet signalled, and when its signal is due.
    pending: Option<Instant>,
    last_signal: Option<Instant>,
    next_heartbeat: Instant,
    ends_at: Instant,
    sent: u64,
    started: bool,
    /// What the device's Fleet answer was at the last frame
    /// ([`answer_digest`]): a change that leaves it the same (a moment the
    /// answer hides moving alone) sends nothing.
    shown: Option<u64>,
    _slot: Slot,
}

/// A digest of `/api/device/fleet`'s answer for a serialized snapshot
/// ([`super::operate::device_fleet`]), without the moments a poll picks up
/// anyway (`generated_at`, a host's `last_seen_at`).
pub(super) fn answer_digest(snapshot: Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut answer = super::operate::device_fleet(snapshot);
    if let Some(fields) = answer.as_object_mut() {
        fields.remove("generated_at");
    }
    for host in answer
        .get_mut("hosts")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        host.remove("last_seen_at");
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    answer.to_string().hash(&mut hasher);
    hasher.finish()
}

/// [`answer_digest`] of the Fleet store now, when it can be read.
async fn current_digest(state: &AppState) -> Option<u64> {
    let fleet = state.fleet.as_ref()?;
    let snapshot = fleet.store.snapshot_selected(None).await;
    serde_json::to_value(&snapshot).ok().map(answer_digest)
}

impl Watch {
    /// The device still holds this token, with `operate`.
    fn authorized(&self) -> bool {
        super::device_auth(&self.state, &self.credential)
            .is_some_and(|auth| auth.id == self.device && auth.scope == Scope::Operate)
    }

    /// The next frame, or `None` when the stream ends.
    async fn next(&mut self) -> Option<Event> {
        if !self.started {
            self.started = true;
            if Instant::now() >= self.ends_at || !self.authorized() {
                return None;
            }
            self.shown = current_digest(&self.state).await;
            return Some(Event::default().event("ready").data("0").retry(RETRY));
        }
        loop {
            let pending = self.pending;
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(self.ends_at) => return None,
                () = tokio::time::sleep_until(pending.unwrap_or(self.ends_at)), if pending.is_some() => {
                    if !self.authorized() {
                        return None;
                    }
                    self.pending = None;
                    // Only a change the device's answer shows: an external
                    // participant's agent moving a moment the answer hides
                    // never signals the device.
                    let digest = current_digest(&self.state).await;
                    if digest.is_some() && digest == self.shown {
                        continue;
                    }
                    self.shown = digest;
                    self.last_signal = Some(Instant::now());
                    self.next_heartbeat = Instant::now() + HEARTBEAT;
                    self.sent += 1;
                    return Some(Event::default().event("changed").data(self.sent.to_string()));
                }
                () = tokio::time::sleep_until(self.next_heartbeat) => {
                    if !self.authorized() {
                        return None;
                    }
                    self.next_heartbeat = Instant::now() + HEARTBEAT;
                    return Some(Event::default().comment(""));
                }
                received = self.updates.recv() => match received {
                    Ok(update) if !visible(&update) => {}
                    Ok(_) | Err(RecvError::Lagged(_)) => {
                        if self.pending.is_none() {
                            self.pending = Some(due(self.last_signal, Instant::now()));
                        }
                    }
                    Err(RecvError::Closed) => return None,
                },
            }
        }
    }
}

/// `GET /api/device/events` (operate devices only; see the module docs).
pub(super) async fn events(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    headers: HeaderMap,
) -> Response {
    let Some(fleet) = &state.fleet else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "fleet manager is not enabled" })),
        )
            .into_response();
    };
    let Some(slot) = Slot::take(&state.devices, &device.id) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too many open event streams" })),
        )
            .into_response();
    };
    let mut credential = HeaderMap::new();
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        credential.insert(header::AUTHORIZATION, value.clone());
    }
    let now = Instant::now();
    let watch = Watch {
        updates: fleet.store.subscribe(),
        state: state.clone(),
        credential,
        device: device.id,
        pending: None,
        last_signal: None,
        next_heartbeat: now + HEARTBEAT,
        ends_at: now + LIFETIME,
        sent: 0,
        started: false,
        shown: None,
        _slot: slot,
    };
    let frames = stream::unfold(watch, |mut watch| async move {
        let frame = watch.next().await?;
        Some((Ok::<_, Infallible>(frame), watch))
    });
    let mut response =
        Sse::new(Box::pin(frames) as std::pin::Pin<Box<dyn Stream<Item = _> + Send>>)
            .into_response();
    // Some reverse proxies buffer a response unless told not to.
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent an external participant woke and an ordinary one: the
    /// woken agent's moments moving alone leave the device's answer digest
    /// the same (no `changed` signal), as do a new `generated_at` and a
    /// host's `last_seen_at`; the ordinary agent's moment moving changes it.
    #[test]
    fn only_a_change_the_devices_answer_shows_moves_its_digest() {
        let wake = format!(
            "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nMerged?",
            crate::collaboration::EXTERNAL_NOTICE_MARK
        );
        let snapshot = |woken: &str, ordinary: &str, seen: &str| {
            json!({
                "generated_at": seen,
                "hosts": [{"alias": "this", "local": true, "state": "online", "last_seen_at": seen,
                    "remote": {"agents": [
                        {"agent_session_id": "woken", "state": "idle", "last_prompt": wake.clone(),
                         "started_at": "2026-11-16T00:00:00Z", "state_entered_at": woken,
                         "last_activity_at": woken},
                        {"agent_session_id": "ordinary", "state": "idle", "last_prompt": "fix toast",
                         "started_at": "2026-11-16T00:00:00Z", "state_entered_at": ordinary,
                         "last_activity_at": ordinary},
                    ]}}],
            })
        };
        let base = answer_digest(snapshot(
            "2026-11-16T00:10:00Z",
            "2026-11-16T00:05:00Z",
            "2026-11-16T01:00:00Z",
        ));
        assert_eq!(
            base,
            answer_digest(snapshot(
                "2026-11-16T00:50:00Z",
                "2026-11-16T00:05:00Z",
                "2026-11-16T01:05:00Z"
            ))
        );
        assert_ne!(
            base,
            answer_digest(snapshot(
                "2026-11-16T00:10:00Z",
                "2026-11-16T00:06:00Z",
                "2026-11-16T01:00:00Z"
            ))
        );
    }

    #[test]
    fn the_first_change_after_a_quiet_window_is_sent_at_once() {
        let now = Instant::now();
        assert_eq!(due(None, now), now);
        assert_eq!(due(Some(now - COALESCE), now), now);
        assert_eq!(due(Some(now - COALESCE * 3), now), now);
    }

    #[test]
    fn a_change_inside_the_window_waits_for_its_end() {
        let now = Instant::now();
        let last = now - Duration::from_millis(50);
        assert_eq!(due(Some(last), now), last + COALESCE);
    }

    #[test]
    fn mailbox_notices_are_not_fleet_changes() {
        let update = |mailbox: Option<u64>, resync: bool| FleetUpdate {
            host: "h".into(),
            state: crate::fleet::FleetHostState::Online,
            revision: None,
            resync,
            mailbox_revision: mailbox,
            content_revision: Some(1),
        };
        assert!(visible(&update(None, false)));
        assert!(!visible(&update(Some(3), false)));
        assert!(visible(&update(Some(3), true)));
    }
}
