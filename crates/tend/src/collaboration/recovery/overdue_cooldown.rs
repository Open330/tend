//! Bounded cooldown for `reply_overdue` recovery items.
//!
//! A claimant that keeps working in bursts (reminded at a Stop, idle past
//! the backoff, then resumes or reports progress) ends each `reply_overdue`
//! episode by activity, which cancels its item, and the next idle Stop opens
//! a new episode and, two minutes later, a new item. Measured: 11 items
//! created and cancelled over ~12h for one active claimed task.
//!
//! Semantics:
//! - The episode itself is unchanged: it is still recorded (and still ends
//!   on progress, a new prompt, or work), so the sender's wait result and
//!   all other reasons behave as before. Only *minting a new person-facing
//!   item* for `reply_overdue` is held back.
//! - First alert: with no earlier `reply_overdue` item of this request, the
//!   item is raised after the usual grace.
//! - Re-escalation: after an item, the next one for this request is held
//!   for a cooldown that doubles per item in the chain (1h, 2h, 4h), capped
//!   at [`COOLDOWN_CAP`]. A stall that is still (or again) overdue once the
//!   cooldown has run out is raised again, so nothing is silenced forever.
//! - A chain ends after [`CHAIN_RESET`] without an item; the next stall
//!   starts at the first cooldown.
//! - Other reasons (`rate_limited`, error, stopped, approval/input, binding,
//!   wake, closed launch) never consult this and are raised as before.
//! - Durable without a schema change: the history is the request's own
//!   daemon-minted recovery items, which are persisted requests. Their
//!   `created_at` is only read, never rewritten. An item stamped in the
//!   future (the clock stepped back) does not hold anything back.
use super::super::CollaborationRequest;
use time::{Duration, OffsetDateTime};

/// Hold after the first item of a chain.
pub const COOLDOWN_FIRST: Duration = Duration::hours(1);
/// Longest hold between two items of one chain.
pub const COOLDOWN_CAP: Duration = Duration::hours(8);
/// A gap this long between items starts a new chain.
pub const CHAIN_RESET: Duration = Duration::hours(24);

const REASON: &str = "reply_overdue";
const RECOVERY_SESSION: &str = "tend:peer-recovery";

/// Whether `item` is a daemon-minted `reply_overdue` item for `parent_id`.
fn is_overdue_item(item: &CollaborationRequest, parent_id: &str) -> bool {
    // Cheap identity checks first: this runs over every request in the
    // snapshot, and almost none are recovery items for this parent.
    if item.from.agent_session_id != RECOVERY_SESSION
        || item.parent_request_id.as_deref() != Some(parent_id)
    {
        return false;
    }
    let recorded = item
        .interruption
        .as_ref()
        .is_some_and(|info| info.request_id == parent_id && info.reason == REASON);
    // The item's body names the reason even if its record was never set;
    // only scan it when the record does not already answer.
    recorded || item.body.contains("was reminded to reply")
}

/// Cooldown after the `n`th item (1-based) of a chain.
fn cooldown(n: usize) -> Duration {
    let shift = u32::try_from(n.saturating_sub(1))
        .unwrap_or(u32::MAX)
        .min(8);
    let hours = COOLDOWN_FIRST.whole_hours().saturating_mul(1_i64 << shift);
    Duration::hours(hours).min(COOLDOWN_CAP)
}

/// Whether a new `reply_overdue` item for `parent_id` is held back at `now`.
pub fn held<'a>(
    parent_id: &str,
    requests: impl IntoIterator<Item = &'a CollaborationRequest>,
    now: OffsetDateTime,
) -> bool {
    let mut raised: Vec<OffsetDateTime> = requests
        .into_iter()
        .filter(|item| is_overdue_item(item, parent_id))
        .map(|item| item.created_at)
        .collect();
    raised.sort_unstable();
    let Some(&last) = raised.last() else {
        return false;
    };
    if last > now {
        // Clock skew: fail open rather than hold for an unbounded time.
        return false;
    }
    // Length of the chain ending at the latest item.
    let chain = 1 + raised
        .windows(2)
        .rev()
        .take_while(|pair| pair[1] - pair[0] < CHAIN_RESET)
        .count();
    now - last < cooldown(chain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_doubles_and_is_capped() {
        assert_eq!(cooldown(1), Duration::hours(1));
        assert_eq!(cooldown(2), Duration::hours(2));
        assert_eq!(cooldown(3), Duration::hours(4));
        assert_eq!(cooldown(4), COOLDOWN_CAP);
        assert_eq!(cooldown(usize::MAX), COOLDOWN_CAP);
    }
}
