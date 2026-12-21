//! `GET /api/device/events`: a live "the Fleet changed" signal for an
//! `operate` device, so the app fetches `GET /api/device/fleet` when there
//! is something to fetch instead of every few seconds.
//!
//! The stream carries no Fleet data at all: only that something
//! `/api/device/fleet` reads may have changed, numbered per connection.
//! The source is the same `FleetStore` that route reads, through its own
//! broadcast (`FleetStore::subscribe`): every host insert or visible change
//! publishes there. Once a device has opened a stream, every published
//! change carries a fingerprint of what a device reads of that host (the
//! route's own answer, [`super::operate::device_fleet`], without the fields
//! that move on their own: the host's `last_seen_at` and each agent's
//! `last_activity_at`), computed once by the store for all streams
//! ([`device_digest`]). Since that answer hides an external participant's
//! agent's moments and another host's free text, an external participant's
//! agent moving only a moment it hides signals nothing. Each stream remembers the
//! fingerprint per host and signals an update whose fingerprint differs,
//! so a busy Fleet whose agents only tick their activity clocks (and hosts
//! their relay pings, latency, panes the device never sees) is quiet; a
//! question, an answer, a state, an agent coming or going is signalled. An
//! update carries the host as it was then, so a state that came and went
//! again (one a fetch may have caught) is signalled too. Mailbox-only
//! notices are skipped without a look; the app's slow poll picks up the
//! timestamps, and timestamp-only changes are never published (a host's
//! `last_seen_at` moving alone, the snapshot's `generated_at`). On the wire
//! (`text/event-stream`):
//!
//! - `event: ready` / `data: 0`, once, first: the stream is up; fetch once
//!   now, since a change may have landed before it.
//! - `event: changed` / `data: <n>`: fetch again. Bursts are coalesced: the
//!   first change after a quiet [`COALESCE`] is sent at once, later ones in
//!   the same window are folded into one signal at its end. A lagged
//!   receiver (or a resync) is a change, and every host is looked at again.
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
use crate::fleet::{FleetHostSnapshot, FleetStore, FleetUpdate};
use crate::state::Agent;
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

/// What a device reads of one host (absent counts too), less the fields
/// that move on their own: two equal fingerprints answer the same to
/// `/api/device/fleet` but for timestamps. The host's own fields come from
/// its whole serialization (its remote observation, if any, is replaced by
/// `agents`), so the route's own projection decides what counts.
pub(super) fn fingerprint(host: Option<(&FleetHostSnapshot, &[Agent])>) -> u64 {
    let seen = host.and_then(|(host, agents)| {
        let mut host = serde_json::to_value(host).ok()?;
        let agents = serde_json::to_value(agents).ok()?;
        host.as_object_mut()?
            .insert("remote".into(), json!({ "agents": agents }));
        Some(json!({ "hosts": [host] }))
    });
    if let Some(seen) = seen {
        answer_digest(seen)
    } else {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        "absent".hash(&mut hasher);
        hasher.finish()
    }
}

/// A digest of `/api/device/fleet`'s hosts for a serialized snapshot
/// ([`super::operate::device_fleet`], which hides an external
/// participant's agent's moments and another host's free text), without
/// the moments that move on their own (`generated_at`, a host's
/// `last_seen_at`, an agent's `last_activity_at`).
pub(super) fn answer_digest(snapshot: Value) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut answer = super::operate::device_fleet(snapshot);
    for host in answer
        .get_mut("hosts")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        host.remove("last_seen_at");
        for agent in host
            .get_mut("remote")
            .and_then(|remote| remote.get_mut("agents"))
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            agent.remove("last_activity_at");
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    answer["hosts"].to_string().hash(&mut hasher);
    hasher.finish()
}

/// [`fingerprint`] of a host as the store keeps it.
pub(super) fn host_digest(host: Option<&FleetHostSnapshot>) -> u64 {
    fingerprint(host.map(|host| {
        let agents = host
            .remote
            .as_ref()
            .map_or(&[][..], |remote| remote.agents.as_slice());
        (host, agents)
    }))
}

/// What the store works out for each published change while a device
/// stream is open.
pub(super) fn device_digest(host: &FleetHostSnapshot, agents: &[Agent]) -> u64 {
    fingerprint(Some((host, agents)))
}

/// When to send a `changed` signal for a change seen at `now`: at once
/// after a quiet window, else at the end of the current one.
pub(super) fn due(last_signal: Option<Instant>, now: Instant) -> Instant {
    match last_signal {
        Some(last) if now < last + COALESCE => last + COALESCE,
        _ => now,
    }
}

/// Per host, what was last seen (newest stamp, its fingerprint, the one
/// before it) against an update's stamp and fingerprint: what is seen
/// after it, and whether it shows the device something new.
fn compare(
    seen: Option<(u64, u64, u64)>,
    stamp: Option<u64>,
    digest: u64,
) -> ((u64, u64, u64), bool) {
    let Some((newest, last, before)) = seen else {
        return ((stamp.unwrap_or_default(), digest, digest), true);
    };
    if stamp.is_none_or(|stamp| stamp > newest) {
        return ((stamp.unwrap_or(newest), digest, last), last != digest);
    }
    ((newest, last, before), last != digest && before != digest)
}

struct Watch {
    state: AppState,
    /// Only the `Authorization` header, to authorize each frame again.
    credential: HeaderMap,
    device: String,
    updates: broadcast::Receiver<FleetUpdate>,
    store: Arc<FleetStore>,
    /// Per host: the content stamp and fingerprint looked at before
    /// `ready` (updates up to that stamp are in what the app fetches after
    /// it), and the newest stamp and fingerprint since.
    baseline: HashMap<String, u64>,
    seen: HashMap<String, (u64, u64, u64)>,
    /// A change not yet signalled, and when its signal is due.
    pending: Option<Instant>,
    last_signal: Option<Instant>,
    next_heartbeat: Instant,
    ends_at: Instant,
    sent: u64,
    started: bool,
    _slot: Slot,
    _listening: Listening,
}

/// The store computes device digests while one of these lives.
struct Listening(Arc<FleetStore>);

impl Listening {
    fn start(store: Arc<FleetStore>) -> Self {
        store.listen_for_devices(device_digest);
        Self(store)
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.stop_listening_for_devices();
    }
}

impl Watch {
    /// The device still holds this token, with `operate`.
    fn authorized(&self) -> bool {
        super::device_auth(&self.state, &self.credential)
            .is_some_and(|auth| auth.id == self.device && auth.scope == Scope::Operate)
    }

    /// Whether this update shows the device something other than what it
    /// last showed for its host. An update from before `ready` is in the
    /// first fetch already. One older than the newest seen (published out
    /// of order) counts only when it differs from both the newest and the
    /// one before it: a fetch may have caught a state that came and went,
    /// but a late clock tick is not a reversal. Past that it errs toward a
    /// signal (one more coalesced fetch), never toward a missed state.
    async fn host_changed(&mut self, update: &FleetUpdate) -> bool {
        let stamp = update.content_revision;
        if let (Some(stamp), Some(baseline)) = (stamp, self.baseline.get(&update.host)) {
            if stamp <= *baseline {
                return false;
            }
        }
        let digest = match update.device_digest {
            Some(digest) => digest,
            // Published before the store computed digests: as it is now.
            None => host_digest(self.store.host_snapshot(&update.host).await.as_ref()),
        };
        let (seen, changed) = compare(self.seen.get(&update.host).copied(), stamp, digest);
        self.seen.insert(update.host.clone(), seen);
        changed
    }

    /// Every host looked at (first, and after a lag or a resync), with
    /// each one's stamp read under the same lock.
    async fn look_at_all(&mut self) {
        let (snapshot, stamps) = self.store.snapshot_with_revisions(None, None).await;
        self.seen.clear();
        for host in &snapshot.hosts {
            let stamp = stamps.get(&host.alias).copied().unwrap_or_default();
            let digest = host_digest(Some(host));
            self.seen
                .insert(host.alias.clone(), (stamp, digest, digest));
        }
        self.baseline = self
            .seen
            .iter()
            .map(|(host, (stamp, _, _))| (host.clone(), *stamp))
            .collect();
    }

    /// The next frame, or `None` when the stream ends.
    async fn next(&mut self) -> Option<Event> {
        if !self.started {
            self.started = true;
            if Instant::now() >= self.ends_at || !self.authorized() {
                return None;
            }
            // Before `ready`: the app fetches after it, so it holds at
            // least this, and a change after it differs from it.
            self.look_at_all().await;
            // That took a moment: authorized right before the frame.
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
                received = self.updates.recv() => {
                    // Any update: a device that lost access ends here, as
                    // soon as it would have with a signal.
                    if !self.authorized() {
                        return None;
                    }
                    let changed = match received {
                        Ok(update) if !visible(&update) => false,
                        Ok(update) if !update.resync => self.host_changed(&update).await,
                        // What was missed is unknown: a fetch, and a new look.
                        Ok(_) | Err(RecvError::Lagged(_)) => {
                            self.look_at_all().await;
                            true
                        }
                        Err(RecvError::Closed) => return None,
                    };
                    if changed && self.pending.is_none() {
                        self.pending = Some(due(self.last_signal, Instant::now()));
                    }
                }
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
    // While this stream is open, every change published carries a
    // device's view of it.
    let listening = Listening::start(fleet.store.clone());
    let watch = Watch {
        updates: fleet.store.subscribe(),
        store: fleet.store.clone(),
        baseline: HashMap::new(),
        seen: HashMap::new(),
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
        _listening: listening,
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
    fn a_late_update_counts_only_as_a_state_that_came_and_went() {
        // 10: A; 12: an answer (B); then 11, a clock tick (A), late.
        let (seen, changed) = compare(Some((10, 1, 1)), Some(12), 2);
        assert!(changed);
        let (seen, changed) = compare(Some(seen), Some(11), 1);
        assert!(!changed, "a late tick is not a reversal");
        assert_eq!(seen, (12, 2, 1));
        // 10: A; 12: back to A; then 11 (B), late: a fetch may have caught it.
        let (seen, changed) = compare(Some((10, 1, 1)), Some(12), 1);
        assert!(!changed);
        assert!(compare(Some(seen), Some(11), 2).1);
        // In order, the same fingerprint again is quiet.
        assert!(!compare(Some((10, 1, 1)), Some(11), 1).1);
        assert!(compare(None, Some(3), 1).1);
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
            device_digest: None,
        };
        assert!(visible(&update(None, false)));
        assert!(!visible(&update(Some(3), false)));
        assert!(visible(&update(Some(3), true)));
    }
}
