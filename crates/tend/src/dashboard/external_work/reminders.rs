//! Expiry warnings on the owner's existing Home cards. Recompute on each
//! refresh, using the same clock that decides whether the send may go out.
//! No second card, device push or copy of the external text is created.
use super::Engagement;
use serde_json::{json, Value};
use std::collections::HashMap;

fn warning(expires_at: i64, now: i64) -> Option<Value> {
    let hours = match expires_at.saturating_sub(now) {
        1..=3600 => 1,
        3601..=86400 => 24,
        _ => return None,
    };
    Some(json!({ "expires_at": expires_at, "within_hours": hours }))
}

pub(super) fn warnings(engagements: Vec<Engagement>, now: i64) -> HashMap<String, Value> {
    engagements
        .into_iter()
        .filter(|e| e.revoked_at.is_none())
        .filter_map(|e| Some((e.id, warning(e.expires_at, now)?)))
        .collect()
}

/// Show the earliest deadlines first, before Home limits the number of
/// summaries. Equal deadlines retain Home's usual newest-first ordering.
pub(super) fn prioritize(pending: &mut [Value]) {
    pending.sort_by_key(|item| {
        item["expiry_warning"]["expires_at"]
            .as_i64()
            .unwrap_or(i64::MAX)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_change_at_the_host_deadlines_and_stop_on_expiry() {
        for (remaining, hours) in [
            (-1, None),
            (0, None),
            (1, Some(1)),
            (3600, Some(1)),
            (3601, Some(24)),
            (86400, Some(24)),
            (86401, None),
        ] {
            assert_eq!(
                warning(100_000 + remaining, 100_000),
                hours.map(|hours| json!({"expires_at":100_000 + remaining,"within_hours":hours}))
            );
        }
    }

    #[test]
    fn imminent_cards_survive_the_home_limit() {
        let mut pending = vec![json!({}); 20];
        for seconds in [86400, 3600] {
            pending.push(json!({"expiry_warning": warning(seconds, 0)}));
        }
        prioritize(&mut pending);
        assert_eq!(pending[0]["expiry_warning"]["within_hours"], 1);
        assert_eq!(pending[1]["expiry_warning"]["within_hours"], 24);
        assert_eq!(pending.len(), 22);
    }
}
