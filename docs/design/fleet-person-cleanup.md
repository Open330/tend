# Seen, Waiting outside and Bulk Older on a Mac host over Fleet

Status: proposal (2026-12-24), not implemented. It changes who counts as the
person, so it needs an independent security review first.

## Problem

Three requests from a dashboard reach another Fleet host through
`tend relay --stdio`, and that host's tendd asks whether a person sent them
(`refuse_agent_caller`, `refuse_agent_ssh_ok`, `ipc/dispatch/decisions.rs`):

| Request | Relay capability | Effect |
|---|---|---|
| `decision_seen` | `fleet_decision_seen_v1` | one FYI leaves the queue |
| `decision_outside` | `decision_outside_v1` | one question waits outside Tend |
| `decision_older` | `fleet_decision_older_v2` | up to 200 old questions and results are dismissed |

Fleet connects with `ssh -T`. On macOS a process under `sshd` without a
terminal cannot be told from an agent, so the request is refused with "could
not tell whether an agent runs this". On Linux the same relay passes. This
follows from the code and from a measured `ssh` without a terminal; it has not
been reproduced from a dashboard end to end.

The relay's process ancestry cannot answer the question: an agent on any host
with SSH access can start the same relay. The hub knows the answer, because it
authenticated the person.

## Proposal

The dashboard that authenticated the person signs the action with its hub key,
and the host accepts it only from a hub enrolled in its `trusted-hubs.json`.
Keys, enrolment, envelope and signature check are those of
[paired-device-provenance.md](paired-device-provenance.md). No new trust is
enrolled, and no process ancestry is widened.

### What is signed

One new `op`, `cleanup`, with its own claims type (unknown fields refused), so
a follow-up or approval attestation can never be read as a cleanup or the
reverse:

| Claim | Meaning |
|---|---|
| `v`, `op`, `issuer_node`, `issuer_label`, `audience_node`, `iat`, `exp` | as today; signed for 120 s |
| `jti` | random, new for every attempt |
| `kind` | `seen`, `outside` or `older` |
| `credential` | `operator_session`, `operator_token` or `paired_device` |
| `actor`, `device_id`, `scope` | who the hub authenticated; `device_id` and `scope` only for a paired device |
| `action_sha256` | digest of the exact action bytes sent beside the attestation |

The digest covers every field the host acts on: ids, generations, the waiting
note and date, preview or confirm, surface, and the `device` flag that hides
external participants' cards. The host parses the action from those same bytes
only after the digest matches.

### Who may ask the hub to sign

Only the dashboard's own HTTP routes for these actions, after they authenticate
the caller, and under the same scope rules as for a card on the hub itself. A
paired device's scope is re-checked under the device lock, as for follow-ups.
There is still no IPC request, MCP tool, CLI command or `FleetOperation` that
signs.

The Mac app and `tend` on the hub send the same three actions over IPC. They
are **not** signed in this version: a signature made on request over IPC would
turn the hub's weaker ancestry check into proof on every host. They keep
today's result.

### What the host does

New daemon and relay capabilities (`person_cleanup_attested_v1`,
`fleet_person_cleanup_v1`) and one dedicated request. In order:

1. Verify the envelope, audience, window and signature against the trusted hubs,
   re-read each time.
2. Check `kind` and `action_sha256`.
3. Refuse a spent `jti`. Spent ids stay in memory until the attestation can no
   longer be used, and an attestation issued before this tendd started is
   refused, so a restart does not reopen a replay.
4. Apply the action through today's store path. Generations, the external-card
   filter, the age limit and "asker is still live" are unchanged.
5. Record the hub, actor and credential in the audit.

This replaces the ancestry check for that request only. It allows none of the
other person-only actions: no provider permission, Retry, trusted-hub change or
Decline.

### Fallback

| Host | Result |
|---|---|
| Trusts the hub | works on macOS and Linux |
| Does not trust the hub | the unsigned request, as today: Linux applies it, macOS refuses. The refusal names `tend fleet trust-hub add` |
| Older tend | the unsigned request, as today |
| Any other failed check (signature, digest, window, replay) | refused, with no fallback |

## Abuse cases

- **An agent on another host over SSH, with or without a terminal:** has no hub
  signature, so nothing changes for it.
- **Captured attestation:** single use, one host, one exact action, 120 s plus
  the accepted clock skew.
- **Bulk Older:** preview and confirm are signed separately, so a signed preview
  cannot confirm.
- **An agent running as the hub's own user:** can read the hub key file. This is
  the residual risk already accepted for follow-ups and approvals. It now also
  covers dismissing old questions.
- **A hub no longer trusted:** `trust-hub remove` stops it at once.

## Alternatives

- **Trust every relay:** an agent starts `ssh mac tend relay --stdio` as easily
  as Fleet does. Rejected.
- **Trust the SSH key or client address:** both are shared by every process of
  that user. Rejected.
- **Leave it, and say so:** no new trust, but the dashboard keeps offering an
  action that fails on Mac hosts. This is the fallback until the design is
  agreed.

## Tests to write with the code

- Each `kind` applies from a trusted hub, with a caller whose ancestry is
  unknown.
- Refused: unknown hub on macOS, wrong audience, changed action byte, expired,
  replayed, issued before start, an approval attestation, a removed or
  read-only device, a signed preview sent as a confirm.
- External cards stay hidden from a paired device.
- A dashboard journey over a real `ssh -T` to a test Mac, before and after.

## Open questions for review

1. Should Seen and Waiting outside ship first, and Bulk Older later? It is the
   only one that dismisses many cards. Suggested: yes.
2. Should the Mac app on the hub get a way to sign? Suggested: not in this
   version.
