# External participants: durability & revocation contract

The external-participant store (`external.sqlite3`, owner-only) is the durable
authority for who may act as an external participant. This note records the
contract the dashboard relies on when the store cannot be written — the case a
security review raised and the owner decided.

## Durable-first, fail hard

Every authority *removal* — revoking a participant, revoking an engagement,
voiding a replayed refresh family — rests on one minimal durable write:

- **Participant / engagement revoke:** a revoked marker, `UPDATE … SET
  revoked_at = …`, committed in its own transaction. Deleting the now-dead
  credentials and mutation keys is *cleanup* that runs afterward.
- **Replay void:** a tombstone row in `voided_families`, committed in its own
  transaction **before** the credential delete, so a failed delete cannot roll
  it back. `load_credentials` skips any family the tombstone names.

Startup reloads these markers, so a committed revoke or tombstone keeps refusing
the credential across a restart even if the follow-up cleanup never ran.

## When the marker / tombstone write itself fails

If the store cannot write the marker or the tombstone **at all**, nothing can be
made durable this attempt. The contract is:

1. **In-memory denial stays.** The participant / engagement / family is refused
   in memory at once (fail closed): the leaked access and refresh tokens stop
   working immediately, before the owner retries.
2. **The caller is told.** `revoke` returns the store error; the admin route
   answers **503** (`revoke was not saved; retry …`) and the owner CLI exits
   non-zero. A replay refresh returns a store error (`temporarily_unavailable`)
   rather than rotating.
3. **The owner (or the next refresh) retries.**
   - Revoke: the owner retries. The in-memory revoke does **not** short-circuit
     the retry — it re-attempts the durable marker until it lands. The owner
     must name the participant by **id** (or an unambiguous name); the CLI
     refuses a name that matches more than one participant and lists their ids,
     so a retry can never silently hit a *different* participant that was
     approved under the same name in the meantime.
   - Replay void: the family is held **denied in memory** (not dropped), so
     every subsequent refresh for it is refused *and* re-attempts the tombstone
     write until it succeeds. The current refresh token can never rotate again
     while the void is pending.

### The accepted residual

A **restart after a failed marker/tombstone write, before a successful retry**,
reloads the unchanged on-disk grant. This is the accepted contract, not a bug:
the store was unwritable, so nothing *could* be made durable; the owner was told
(503) and asked to retry, and in-memory denial held for the daemon's whole
uptime. Recovering across a restart would require a second durable store, which
the design deliberately does not add.

## Cleanup retries (no results left behind)

Credential and mutation-key deletion after a committed marker is best-effort,
but it must not leave result data on disk for the rest of the daemon's uptime:

- The in-memory mutation rows are kept until their durable delete **succeeds**.
  Because the engagement is now marked revoked (no longer live), the periodic
  expiry sweep finds it and retries the delete.
- A repeat revoke on an already-marked grant re-runs the cleanup rather than
  skipping it as a no-op.

### Cleanup eligibility: durable revoke, never in-memory deny

The sweep and cleanup may delete an engagement's mutation (idempotency) records
**only** when that engagement is cleanup-eligible:

- it has **expired by time** (`expires_at`, which lives on disk), or
- its revoke marker is **durably committed** (tracked separately from the
  in-memory deny; an engagement loaded with `revoked_at` from disk, or one whose
  marker write just committed, qualifies).

An engagement revoked **only in memory** (its marker write failed) is denied in
memory but is *not* cleanup-eligible. This matters because the mutation records
are the durable replay protection: if the sweep deleted them off the in-memory
deny flag alone, a restart before a successful revoke retry would reload the
still-active-on-disk grant **without** its idempotency records, and a retry of
an already-completed mutation would get `Fresh` and run a second time. Gating
cleanup on durable revoke (or time expiry) keeps the records until the revoke is
actually persisted.

