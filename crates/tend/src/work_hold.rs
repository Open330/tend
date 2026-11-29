//! A short hold on a task while Clean up acts on it (C2-C, `work_hold_v1`).
//!
//! Clean up closes panes and removes a worktree from the `tend` CLI, outside
//! tendd. It is allowed only while the task's newest result is the accepted
//! one that closed it, of the task's current run, and the task is still
//! done. tendd checks that and takes the hold in one step (with the Run and
//! Work stores held), and while the hold stands it refuses what would undo
//! the fence: a change of the task's stage (a reopen) and a new Run
//! registration. The CLI releases the hold when it is done; a hold that is
//! not released lapses after its time, so a crashed Clean up never blocks the
//! task for long.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::work::WorkIdentity;

/// Advertised by a daemon that serves `work_hold` and `work_release`.
pub const CAPABILITY: &str = "work_hold_v1";
/// The longest a hold may be asked for.
pub const MAX_HOLD: Duration = Duration::from_secs(120);
/// What a refused transition says.
pub const HELD: &str = "Clean up is running on this task; try again in a moment";

struct Hold {
    id: String,
    until: Instant,
}

static HOLDS: Mutex<BTreeMap<WorkIdentity, Hold>> = Mutex::new(BTreeMap::new());

fn holds_map() -> std::sync::MutexGuard<'static, BTreeMap<WorkIdentity, Hold>> {
    HOLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether `identity` is held now.
#[must_use]
pub fn is_held(identity: &WorkIdentity) -> bool {
    let mut holds = holds_map();
    match holds.get(identity) {
        Some(hold) if hold.until > Instant::now() => true,
        Some(_) => {
            holds.remove(identity);
            false
        }
        None => false,
    }
}

/// Take a hold for `ttl` (at most [`MAX_HOLD`]). The caller has checked the
/// fence with the stores held. Refused while another hold stands.
///
/// # Errors
/// The task is already held.
pub fn take(identity: &WorkIdentity, ttl: Duration) -> Result<String, String> {
    if is_held(identity) {
        return Err(HELD.into());
    }
    let id = format!("wh_{}", uuid::Uuid::new_v4().simple());
    holds_map().insert(
        identity.clone(),
        Hold {
            id: id.clone(),
            until: Instant::now() + ttl.min(MAX_HOLD),
        },
    );
    Ok(id)
}

/// Whether `id` still holds `identity` (not released, not lapsed).
#[must_use]
pub fn holds(identity: &WorkIdentity, id: &str) -> bool {
    is_held(identity) && holds_map().get(identity).is_some_and(|hold| hold.id == id)
}

/// Renew `id`'s hold on `identity` for another [`MAX_HOLD`], right before a
/// destructive step: true only if it still held (not released, not lapsed).
/// A step that starts after a renewal has the whole window to finish in.
#[must_use]
pub fn renew(identity: &WorkIdentity, id: &str) -> bool {
    let mut holds = holds_map();
    match holds.get_mut(identity) {
        Some(hold) if hold.id == id && hold.until > Instant::now() => {
            hold.until = Instant::now() + MAX_HOLD;
            true
        }
        _ => false,
    }
}

/// Release `id`'s hold on `identity`; any other hold stays.
pub fn release(identity: &WorkIdentity, id: &str) {
    let mut holds = holds_map();
    if holds.get(identity).is_some_and(|hold| hold.id == id) {
        holds.remove(identity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_is_one_at_a_time_released_by_its_own_id_and_lapses() {
        let task = WorkIdentity::new("hold-test", "TASK-HOLD");
        let id = take(&task, Duration::from_secs(30)).unwrap();
        assert!(is_held(&task));
        assert!(take(&task, Duration::from_secs(30)).is_err());
        release(&task, "wh_other");
        assert!(is_held(&task));
        assert!(holds(&task, &id) && !holds(&task, "wh_other"));
        release(&task, &id);
        assert!(!is_held(&task));
        let short = take(&task, Duration::from_millis(1)).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(!renew(&task, &short), "a lapsed hold is not renewed");
        assert!(!is_held(&task), "lapsed");
        let long = take(&task, Duration::from_secs(30)).unwrap();
        assert!(renew(&task, &long));
        release(&task, &long);
    }
}
