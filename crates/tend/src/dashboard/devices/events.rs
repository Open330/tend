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
//! those up. On the wire (`text/event-stream`):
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
use serde_json::json;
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
    _slot: Slot,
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
