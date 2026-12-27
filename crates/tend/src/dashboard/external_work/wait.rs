//! Where a local agent's own send to an external participant stands, for
//! `tend_wait` on its `outbound_id`. Reads only: the owner's approval and the
//! send itself are decided elsewhere.
use super::store::{Row, State, Store};
use super::{receipt, receipt_for};
use crate::collaboration::{Participant, UNKNOWN_OUTBOUND};
use serde_json::Value;

/// The receipt of `id` if `caller` proposed it. Another session's send and an
/// id that does not exist are answered alike.
pub(super) fn outcome(store: &Store, id: &str, caller: &Participant) -> Result<Value, String> {
    let row = store
        .get(id)
        .map_err(|_| "the send's record could not be read; try again".to_owned())?
        .filter(|row| proposed_by(row, caller))
        .ok_or_else(|| UNKNOWN_OUTBOUND.to_owned())?;
    match row.state {
        // To a waiter this is how the send ended, not a failed wait.
        State::Refused => {
            let why = row.note.as_deref().unwrap_or("the relay could not send it");
            Ok(receipt(&row, &format!("nothing was sent: {why}")))
        }
        _ => receipt_for(&row),
    }
}

fn proposed_by(row: &Row, caller: &Participant) -> bool {
    row.state != State::Inbound
        && serde_json::from_str::<Participant>(&row.proposer)
            .is_ok_and(|proposer| proposer.same_session(caller))
}
