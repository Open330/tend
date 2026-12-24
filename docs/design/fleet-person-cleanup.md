# Seen and Waiting outside on a Mac host over Fleet

Status: implemented for Seen and Waiting outside (2026-12-24). It changes who
counts as the person, so it needs an independent security review before it
merges. Bulk Older and the batch form of Waiting outside are left out on purpose:
they clear many cards at once and keep today's result.

## Problem

Three requests from a dashboard reach another Fleet host through
`tend relay --stdio`, and that host's tendd asks whether a person sent them
(`refuse_agent_caller`, `ipc/dispatch/decisions.rs`):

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
enrolled, and no process ancestry is widened. A host's own hub key, which it
accepts for follow-ups and approvals, is refused here: a dashboard changes its
own host's cards directly and never signs for them, and Fleet does not connect
a node to itself under another alias.

### What is signed

One new `op`, `cleanup`, with its own claims type (unknown fields refused), so
a follow-up or approval attestation can never be read as a cleanup or the
reverse:

| Claim | Meaning |
|---|---|
| `v`, `op`, `issuer_node`, `issuer_label`, `audience_node`, `iat`, `exp` | as today; signed for 120 s |
| `jti` | random, new for every attempt |
| `kind` | `seen` or `outside` |
| `credential` | `operator_session`, `operator_token` or `paired_device` |
| `actor`, `device_id`, `scope` | who the hub authenticated; `device_id` and `scope` only for a paired device |
| `action_sha256` | digest of the exact action bytes sent beside the attestation |

The digest covers every field the host acts on. For Seen that is the card's id
and the surface; for Waiting outside, the card's id, its generation and the
waiting note and date. Seen names no generation, signed or not: it applies to
the FYI as the host holds it, including anything added after the person looked.
Waiting outside names no surface; the host records `ios` for a paired device
and `web` otherwise. The host parses the action from those same bytes only after
the digest matches, and refuses an action with fields it does not know. Whether external participants' cards are hidden follows from the
signed `credential`, not from a flag.

### Who may ask the hub to sign

Only the dashboard's own HTTP routes for these actions, after they authenticate
the caller, and under the same scope rules as for a card on the hub itself. For
a paired device, the hub signs under the device lock: a removed device is not
signed for, and the claims carry its scope at that moment. The hub does not
judge that scope again there; the target host does, and refuses any scope but
`decide` or `operate`.

The signature is for the machine the card was found on. If the alias has moved
to another node since, nothing is signed or sent.

There is still no IPC request, MCP tool, CLI command or `FleetOperation` that
signs. A dashboard with no token authenticates nobody, so it signs nothing. A
remote MCP client is paired like a device but is used by an agent, so it is never
signed for.

The Mac app and `tend` on the hub send the same actions over IPC. They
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
   refused, so a restart does not reopen a replay. A hub whose clock runs ahead
   (up to the accepted 60 s) leaves that much of a gap; a replay in it can only
   repeat the same action on the same card and generation.
4. Apply the action through today's store path. The generation check and the
   external-card filter are unchanged.
5. Record the hub, actor, credential and `attestation_id` in the audit
   (`attested`), with the pane of the process that carried the request when one
   is found. This write is best effort, as for the other actions: if it fails,
   the card has changed, the id is spent, the request succeeds and only a
   warning is logged.

A request refused in steps 1 to 3 is not audited. It leaves one warning in the
host's log, in fixed words that quote nothing from the request.

The hub writes the same `attestation_id` in its own decision audit, on the Seen
entry and on an `outside` entry, so the two can be compared. An unsigned Seen
has no id there, and an unsigned Waiting outside has no entry, as before. That
write is best effort too.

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
  signature, so nothing changes for it. Reading the target's own hub key does
  not help: the target refuses it for these actions.
- **Captured attestation:** single use, one host, one exact action, 120 s plus
  the accepted clock skew.
- **An agent running as the hub's own user:** can read the hub key file. This is
  the residual risk already accepted for follow-ups and approvals. It now also
  covers clearing an FYI and setting a question aside, one card at a time.
- **A hub no longer trusted:** `trust-hub remove` stops it at once.

## Alternatives

- **Trust every relay:** an agent starts `ssh mac tend relay --stdio` as easily
  as Fleet does. Rejected.
- **Trust the SSH key or client address:** both are shared by every process of
  that user. Rejected.
- **Leave it, and say so:** no new trust, but the dashboard keeps offering an
  action that fails on Mac hosts. This is the fallback until the design is
  agreed.

## Tests

- `ipc/tests/owner_attestation/person.rs`: a signed Seen and Waiting outside act;
  an unknown hub, wrong host, changed byte, expired, replayed, issued before
  start, wrong kind, bad device fields, and an approval or follow-up attestation
  are refused and change nothing; a device never reaches an external
  participant's card; the audit names the relaying pane and a refusal is logged
  in fixed words.
- `owner_attestation.rs`, `owner_attestation/person.rs`: a host's own key, a
  future `iat`, unknown and repeated fields, the 16 KiB limit, and how long
  spent ids are kept.
- `dashboard/person_sign_tests.rs`: both HTTP routes sign for a trusting host; an
  untrusting or older host gets the plain request; a refused signature is not
  retried unsigned, for either action; no signature without a person, for a
  remote MCP client, for a device removed in between, or for an alias that moved
  to another machine; the hub's audit has the signature's id.
- The generic Fleet command over HTTP and IPC refuses the action, and the Fleet
  manager sends it only to a relay with the capability.
- Not done: a dashboard journey over a real `ssh -T` to a test Mac.

## Left for later

- Bulk Older. Preview and confirm would each need their own signature.
- A way for the Mac app on the hub to sign.
