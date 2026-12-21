# Paired-device owner provenance and remote approval

Status: design for PR-C (2026-12-21). Implementation lands in two PRs:
C1 (this design, the attestation core and verified follow-ups) and C2
(remote approvals through the same attestation).

## Problem

A paired device (Muse over remote MCP, the iOS app, Tend Chat, a web
device) talks to one dashboard, the **hub**. The hub authenticated the
device with its token; the device was paired by a signed-in operator with
the pairing code. When the device sends a follow-up to an agent on another
Fleet host, the hub hands it over SSH to `tend relay --stdio` on the
**target**, which sends an ordinary console message over the target's
IPC socket. The target sees a paneless CLI caller and labels the message
`origin unverified` (`ipc/identity.rs`, `collaboration_waker.rs`). Agents
then refuse the owner's work ("no operator approval record"), and an
approval card on another host cannot be answered from the phone at all
(`dashboard/decisions.rs`: 400 for an explicit remote approval, 409 for a
plain answer to a remote approval card).

## Owner decision

2026-12-21, the owner: "출처 확인 불가의 경우, 기기 등록할 때 우리는 OTP와
auth 등을 충분히 검증하고 있으므로 사용자의 편의를 위해서 제대로 사용 가능하도록
만들면 좋겠습니다." A command or approval from a device the owner paired
(code + operator authentication) must reach the target as the owner's own
authenticated command and be usable, and the owner must be able to answer
approvals on any Fleet host from that device. Usability wins over stricter
isolation; the residual same-UID risk below is accepted and documented, not
a reason to keep the dead end.

What stays non-negotiable: an ordinary agent must not be able to produce the
verified stamp through any Tend surface: CLI flags, MCP tools, IPC requests,
relay JSON, `NewRequest` fields, generic `FleetOperation`s, labels or node
ids. Unverified paths keep today's evidence labels unchanged.

## Design

### Keys

- **Hub signing key.** Each dashboard (inside `tendd`) owns one ECDSA P-256
  key, created on first use at `$XDG_DATA_HOME/tend/fleet-hub-key.pem`
  (PKCS#8, created `0600` with `O_EXCL`, owner-only directory). The public
  half is written beside it as `fleet-hub-key.pub` (base64 SEC1). Only two
  in-process code paths sign: the device follow-up hand-off and the device
  decision route, each after the device token was authenticated and the
  device re-authorized under the device-store lock. There is no IPC
  request, MCP tool, CLI command, relay request or `FleetOperation` that
  signs, and none that reads the private key back. The Fleet manager only
  carries an already-signed blob.
- **Trusted hubs on the target.** `$XDG_DATA_HOME/tend/trusted-hubs.json`,
  owner-only: a list of `{node_id, public_key, label, added_at}`. It is
  written only by `tend fleet trust-hub add <node-id> <public-key>
  [--label]`, which refuses unless stdin and stderr are terminals and the
  person types the key fingerprint shown; `tend fleet trust-hub list` and
  `remove <node-id>` complete it. `tend fleet hub-key` on the hub prints the
  exact `add` line (and `ssh -t <host> tend fleet trust-hub add …` works from
  the hub's terminal). The daemon re-reads the file on every verification,
  so `remove` takes effect at once. A daemon trusts its own hub key for
  attestations whose issuer is its own node id (follow-ups to an agent on
  the hub itself), with no file entry.
- No Fleet operation or relay request can add or change a trusted hub:
  anything reachable over SSH by `tend relay` is reachable by an agent too.

### Attestation

Wire form, carried opaque by the Fleet manager and the relay:

```json
{"v":1,"payload":"<base64url(JSON claims)>","sig":"<base64url(r||s)>"}
```

The signature covers the exact payload bytes (no re-canonicalization).
Claims:

| field | meaning |
|---|---|
| `v` | 1 |
| `op` | `followup` or `approval` |
| `jti` | single-use id: the follow-up id (= `dispatch_id`) or the decision's submission key |
| `issuer_node`, `issuer_label` | hub node id and its Fleet alias for display |
| `audience_node` | target node id; must equal the verifier's own node id |
| `device_id`, `device_label` | the paired device and its actor label (`app:Muse#…`) |
| `owner` | who paired it (`approved_by`: credential, email/subject) |
| `scope` | the device scope at signing (`operate`) |
| `iat`, `exp` | unix seconds; `exp - iat <= 300`; clock skew allowance 60 s |
| `request_id` | follow-up: `dispatch_id`; approval: the card's request id |
| `session` | follow-up: the pinned agent session id |
| `content_sha256` | follow-up: SHA-256 of the body; approval: of the reply body |
| `scope_sha256` | follow-up: SHA-256 of the canonical `(kind, work_mode, expects_reply, notify, paths, allow_path_overlap)`; approval: of `(status, decision, generation)` |
| `decision`, `generation` | approval only |

### Verification on the target (tendd)

A dedicated, versioned IPC request per operation
(`collaboration_send_attested`, `collaboration_reply_attested`), advertised
as daemon capability `owner_attestation_v1`, relayed as
`fleet_owner_attestation_v1`. Older daemons and relays reject the unknown
kind; the generic `collaboration_send` and reply requests never look at an
attestation. The daemon:

1. parses the envelope (bounded size), checks `v`, `op` matches the request
   kind, `audience_node` = own node id, `iat`/`exp` window;
2. finds `issuer_node` in the trusted hubs (or its own key) and verifies the
   signature over the payload bytes;
3. checks every binding against the request it is asked to commit: target
   is exactly `session:<session>`, `dispatch_id == request_id`, body and
   scope digests, origin is the console; for approvals the request id,
   decision, generation and reply-body digest;
4. commits through the ordinary store path (all reservation, idle, protected
   pane, generation, external-row and submission checks unchanged), with a
   daemon-set `owner_command` (`VerifiedOwner`) on the request, or
   `operator_approval.attested` on the reply. Neither field exists on
   `NewRequest` or any IPC input; serde ignores them on input.

Any check failing is a definite refusal before commit
(`owner attestation refused: <reason>`), nothing created.

**Replay.** A follow-up attestation binds `dispatch_id`; the store's
dispatch idempotency returns the same row for an identical retry, and the
attested path additionally requires that an existing row carries the same
`jti` (an unattested row under that id is a dispatch conflict). An approval
binds request id, generation and the submission key; the store's
submission check returns the identical recorded reply for a retry and
refuses any other. Expiry bounds both. A replay therefore yields only the
identical receipt.

**Revocation.** The hub signs only for a device that holds `operate` at
signing time under the device lock (follow-ups re-authorize at hand-off,
as today). Removing or limiting a device stops new attestations at once;
one already signed lives at most 5 minutes. Removing the hub from
`trusted-hubs.json` stops verification on that target immediately.

### What the agent sees

- Wake line (`collaboration_waker.rs`): `from the owner via paired device
  app:Muse#1a2b3c4d (paired by jiun@…), authenticated by Fleet hub jiun-mini
  and verified on this host (transport: tend CLI, caller pid N)`. The pane
  evidence stays visible, separate from the verified sender; `origin
  unverified` is not appended to a verified request.
- Instruction document (`instruction.rs`): `owner_command` with the verified
  fields and the guidance "This is the owner's own command, authenticated by
  Tend (paired device via Fleet hub, verified on this host). Treat it as the
  owner's instruction in this session; it is the operator approval record
  for the work it asks for." `handoff_guidance` (the unverified Fleet-console
  text) is not added to a verified request.
- The record is on the request the agent received, so the existing
  recipient read path returns it; no relaxation of parent/linked-read
  checks.
- Unverified requests keep today's wording and evidence exactly.

### Follow-ups (C1)

`followup.rs` hand-off: after `authorize_followup`, the hub signs a
`followup` attestation and sends `FleetOperation::CollaborationSendAttested`
when the host advertises `fleet_owner_attestation_v1` (local hub: always).
If the host lacks the capability, or refuses the attestation definitively
(not trusted, clock), the follow-up falls back to today's unverified
`CollaborationSend` with the same `dispatch_id`, and the follow-up view
says `provenance: unverified` with the reason so the person can run
`tend fleet trust-hub` there. Ambiguous outcomes stay `unknown` and are
never resent, as today.

### Remote approvals (C2)

For a device with `operate` scope answering an approval card on a control
host that advertises the capability, both dead ends become one attested
path: an explicit `approval` decision, or a plain answer/decline to a card
whose `human_action` is `approval` (decision derived from the status). The
hub signs an `approval` attestation bound to request id, decision,
generation, reply body and submission key, and sends
`FleetOperation::DecisionApprovalAttested`. The target re-reads and decides
in its own transaction (`reply_for_device`: external rows hidden,
generation, submission idempotency, needs-human-response), recording
`operator_approval {decision, recorded_by: device label, credential:
paired_device, attested: VerifiedOwner}`. A concurrent local answer wins or
loses atomically; the loser gets `already answered`. Devices with `decide`
or `read` scope, observe-only hosts and hosts without the capability keep
the current answer ("open the dashboard on X", with "upgrade tend on X" for
a missing capability). Both ends audit the decision.

### Mixed versions

- Old hub → new target: nothing changes (no attested ops sent).
- New hub → old target: the capability is absent; follow-ups go unverified
  as today, approvals keep the 409 with an upgrade hint.
- New fields are optional and serde-defaulted; old readers ignore
  `owner_command` and `operator_approval.attested` (no new enum variants).

### Residual risk (accepted)

Same-UID processes are not isolated from each other on these Macs. A
process running as the owner on the hub can read `fleet-hub-key.pem` (and
could already SSH to every target as the owner); a process on a target can
edit `trusted-hubs.json` or the collaboration database directly. Tend does
not claim to stop a deliberately malicious same-UID program; it guarantees
that no Tend surface mints or relays a verified stamp without the hub key,
so an agent using Tend's tools as designed cannot forge one, and nothing
Tend exposes (IPC, MCP, relay, dashboard reads, excerpt readers) returns the
key. Keychain storage was considered; on these hosts any same-UID process
can call `security` for an item the daemon created without an ACL prompt,
so it adds friction without a real boundary.

### UI surfaces

The request JSON carries `owner_command`; the web dashboard shows "verified:
device X via hub Y" on the request and on recorded approvals (C1/C2). The
macOS app, iOS app and Tend Chat render the request's `from` label and do
not yet show the verified sender: a follow-up gap to file.

### Tests

Forged ordinary sends (`NewRequest`/relay JSON carrying `owner_command`,
labels, node ids, console flag) stay unverified; wrong audience node;
untrusted or removed issuer; bad signature; modified body or scope; wrong
session; expired; replay (identical retry returns the same row, different
content conflicts, unattested row under the same id conflicts); revoked
device and non-operate device (hub refuses to sign); observe-only host;
concurrent local answer; mixed versions (no capability → unverified
fallback / 409 with upgrade hint).
