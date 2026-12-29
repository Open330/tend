# Recovery lifecycle projection

Status: the projection, its guidance, the agent CLI and MCP outputs, the
health counts and the local operator backlog are **implemented** (sections
1–6). Section 7 (Board UI, Fleet, `tend doctor` text) is a **proposal** only.

An *interrupted original* is a non-terminal request whose own
`interruption` is active (`interruption.active` and
`interruption.request_id == request.id`). Tend may link it to a person's
*recovery item* through `interruption.action_request_id`, and copy that
person's answer onto `interruption.decision`. This document describes how
readers turn those fields into a single read-only answer.

## 1. Shared API

`tend::collaboration` (`crates/tend/src/collaboration/lifecycle.rs`):

- `CollaborationRequest::recovery_state(&self, action: Option<&CollaborationRequest>) -> RecoveryState`
- `CollaborationRequest::recovery_kind(&self) -> Option<RecoveryKind>`
- `CollaborationRequest::recovery_guidance(&self, state: RecoveryState) -> RecoveryGuidance`

All are pure functions of the rows passed in. They do not mutate, persist,
or add fields to a request, and they never read a body. A body-free
(metadata) view of the same rows gives the same result. All serialize as
snake_case.

| `RecoveryState` | Meaning |
|---|---|
| `inactive` | Not an actively interrupted original: healthy, terminal, an ended episode, or a recovery item that mirrors another request's interruption. |
| `unlinked` | Interrupted, but no recovery item is linked yet (id absent or empty). |
| `unverified` | A link exists, but the caller passed no action (`None`), the action has a different id, or the row fails the recovery-item check. Also used when a linked item is non-terminal but is not waiting on a person, and for an expired item the reconciler restores (below). |
| `open` | The linked item waits on a person (`needs_human_response`). **This is the only answerable state.** |
| `answered` | `interruption.decision` is recorded on the original (checked first, so it holds even with `None`), or the linked item has a reply. |
| `closed` | The linked item is terminal, or carries a daemon closure mark, without a reply, unless it is a restorable expired item. |

**Expired is not always an end.** Older bulk expiry could expire an
unanswered recovery question while its original stayed interrupted, and the
daemon reconciler (`recovery::refresh_recovery_action`) restores that exact
item to `queued` on its next pass. Both sides share one pure predicate,
`lifecycle::restorable_expired_recovery_item`: the interruption is active,
the item is sent by `tend:peer-recovery`, is `expired` with no reply, is a
question to the console, and its `parent_request_id` is this original. Such
an item without a managed closure mark (`system_ask.closed`) reads
`unverified`, not `closed`, so no retire preview is offered on an item about
to come back; after the restore it reads `open`. A reply still reads
`answered` first. A cancelled item, a legacy `muxa:peer-recovery` item, and a
shared item that is not this original's own are not restored and still read
`closed`. An item with a managed closure mark reads `closed` regardless of
its status, since that mark is a daemon end even on a row whose status never
caught up.

An action passes the recovery-item check only if it carries the daemon's own
construction (`system_ask_kind`): addressed to the console, sent by a
non-console task participant whose session and pane are exactly one service
pair (`tend:peer-recovery`/`tend-recovery`, or the legacy
`muxa:peer-recovery`/`muxa-recovery` that older daemons wrote), no IPC
provenance, a parent, and a person's choice question. A partial imitation
(say, a tend session with a muxa pane) does not pass. It must not be the
original itself, and it must belong to this original in one of three ways:
its `parent_request_id` is the original; its `system_ask.covers` lists the
original; or it is the shared item whose `system_ask.subject_session` is the
original's recipient, in the sender's room, with the same external
visibility.

`RecoveryGuidance` is the one next step an operator surface may offer. It is
guidance only and confers no authority; every mutation still goes through
the daemon's own checks (`tend msg retire` rechecks under its lock).

| `RecoveryGuidance` | When |
|---|---|
| `answer` | `open` on a still-interrupted original. The only guidance that says answer. |
| `retire_preview` | `answered` or `closed` on a retirable original (non-terminal, expects a reply, not a notice, no human action or console recipient of its own, not a recovery item, no wake delivery in flight): a `tend msg retire` preview may be offered. |
| `inspect_hold` | Same as `retire_preview`, but an execute request: review it read-only with `tend msg hold ID`. A metadata view redacts paths, so the reservation is never guessed. |
| `inspect` | Everything else, including `unlinked` and `unverified`. |

`RecoveryKind` is `None` unless the request is actively interrupted:
`worker_launch_closed` (a *queued* original whose launch closed after
delivery began), `binding_unavailable`, otherwise `other`. This matches the
grouping used by `tend review backlog`.

## 2. Invariants

1. **Never infer open.** `None`, a mismatched id, a foreign sender, a
   different room, or a non-person item all give `unverified`. Even a
   correct-looking id is not evidence that the item exists.
2. **One state per active original.** Health counts (`RecoveryActionCounts`:
   `open`, `answered`, `closed`, `unlinked`, `unverified`) add up to
   `interrupted_requests`. Mirrors are excluded.
3. **Answered is not approval.** A decision applies to this recovery only. It
   does not approve other work, and it does not authorize execution.
4. **Read-only.** No reader of the projection expires, resends, rebinds,
   retires or restarts the held work. Only the existing daemon reconcile
   passes and explicit operator commands change rows.
5. **Body-free.** Outputs carry ids, state, kind and guidance only. The decision text
   stays where it already lives (`interruption.decision`).

## 3. Who sees which states (actual behavior)

- **Agent-facing CLI and MCP outputs** (`tend msg list`, wait outcomes,
  `delivery_diagnostics`, mutation receipts) call `recovery_state(None)`.
  The recovery item belongs to a person, so an agent caller is not a
  participant and does not read it. These outputs therefore show only
  `unlinked`, `unverified` or `answered`, plus `kind`, the recorded
  `action_request_id`, and a fixed `next_step` text. They never report
  `open` or `closed`. The compatibility fields
  (`interruption.action_request_id`, `delivery_diagnostics.recovery_request_id`)
  are unchanged; `delivery_diagnostics.recovery_state` was added.
- **Daemon collaboration health** classifies each active original against
  the linked row from a single read-locked snapshot of the whole mailbox.
  Its `recovery_actions` counts can therefore include `open` and `closed`. A
  daemon that cannot take the snapshot reports no health, and older daemons
  omit the field. Both mean *unknown*, not zero. `tend doctor` text does not
  print this split yet. These are counts, not a per-row reading: they say
  nothing about which row to act on.
- **Operator backlog** (`tend review backlog`) asks for metadata pages as the
  operator console with `--scope all`. On exactly that read (console caller,
  all mailboxes, all scope, metadata view, not `hide_external`), the daemon
  returns `collaboration_recovery_states` for the page's active originals,
  computed by `operator_recovery_page` under the same transaction lock as
  the page itself. States are never fetched per id. A linked original absent
  from the map (an older daemon, an ineligible read, a later page repeating
  it) stays `unverified`; a projected `inactive` or `unlinked` that
  contradicts the row's own link is ignored. Each row then gets
  `recovery_guidance`, and `--plan` splits recovery batches by state and
  guidance, offering a retire preview only for a `retire_preview` batch. It
  is a read-only handoff: nothing is answered, retired or resent by it.

## 4. Overlapping and shared recovery items

Several originals with the same recipient session in one room can share one
recovery item. That item answers for an original if it lists it in `covers`,
or, before `covers` has caught up, if its subject session and room match.
An item from another room, or a legacy item without `system_ask`, links only
through `parent_request_id`. When a new item replaces an old one, the
original's link moves to the new item. Judged against the replaced item, the
original then reads `unverified`, not `closed`.

## 5. Transitions (actual behavior)

```
inactive ──interrupt──▶ unlinked ──item minted──▶ open ──person answers──▶ answered
                                                   │
                       recipient confirmed gone    ▼
                       (item closed as stale) ──▶ closed ──recipient back, still failing──▶ open (one new item)
any state ──recipient resumes (interruption cleared, unanswered item retired)──▶ inactive
any state ──original reaches a terminal status──▶ inactive
```

- **Stale → resumed.** If the recipient is confirmed gone, the open item is
  closed as `Stale` while the original stays interrupted and unchanged. The
  original then reads `closed` (or `unverified` without the row). Restarts
  and repeated reconcile passes reopen nothing, mint nothing and replay
  nothing. If the recipient comes back still failing, exactly one new item
  is minted and linked (`open`). If it comes back healthy (after ten minutes
  of stability for `rate_limited` and error reasons), the interruption clears
  and the state becomes `inactive`. Covered by
  `recovery/lifecycle_replay.rs`.
- **Exact session back.** A `stopped` or `binding_unavailable` interruption
  clears on the next reconcile pass that finds the recipient's own session
  live in any state (including starting or waiting at a dialog) with no
  interruption reason of its own. The match is agent kind and session id,
  wherever the session now runs; a synthetic id must also match pane and
  socket. Another session in the same pane does not count. If the session
  returns with another reason, such as `rate_limited`, the episode continues
  under that reason. Clearing cancels the unanswered item once no other
  request needs it. It does not change the request's status or recipient, and
  sends nothing. A later stop starts a new episode.
- **Terminal.** A decision survives a restart and leaves the held work
  unchanged. No further item is minted after an answer. When the original
  itself becomes terminal, its state is `inactive`.

## 6. Uncertainty and the manual choice

`unlinked`, `unverified` and `closed` are uncertain, not failures with a
known fix. `unlinked` does not promise an item will open. The guidance text
says to keep the request id (and the recovery id if there is one), inspect
the actual state (a bounded wait on the id, `tend status`, and
`tend workers` for launches), and not resend, open a separate question, or
infer approval. In `open`, point to the existing item and do not ask again.
After `answered` or `closed`, follow the guidance: a retire preview only
where it says `retire_preview` (and, when answered, only if the decision was
to stop), `tend msg hold` for `inspect_hold`, otherwise inspect. Every way
out stays a person's explicit choice: wait, retire and send one new request
with a new `dispatch_id`, hand off to a checked worker, or stop.
`tend review backlog` only reads and previews, and `tend msg expire` refuses
these rows. Tend does not execute or repair anything automatically from a
recovery state, and it should not.

## 7. Scope and future work (proposal, not implemented)

- **Dashboard / Board:** show the counts from `recovery_actions` and a
  per-original state chip computed by the same function. Treat a missing
  field as unknown, and add no action buttons beyond the existing
  console reply on the item.
- **Fleet:** remote readers would need the linked row from the same host's
  snapshot. Without it, they must show `unverified`, never `open`. Any
  aggregation should keep the per-host counts separate and treat unreachable
  hosts as unknown.
- **`tend doctor` text:** print the split next to `interrupted_requests`.
- Out of scope: new request fields, automatic retire/resend/rebind, and
  treating an answered decision as approval of execution.
