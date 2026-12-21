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
  (PKCS#8, created `0600` with `O_EXCL`). The public half is written beside
  it as `fleet-hub-key.pub` (base64 SEC1). Only two in-process code paths
  sign: the device follow-up hand-off and the device decision route, each
  after the device token was authenticated, and each signs while holding the
  device-store transition lock after re-checking that the device still holds
  `operate` (the same lock that removes or limits devices). There is no IPC
  request, MCP tool, CLI command, relay request or `FleetOperation` that
  signs, and none that returns the private key. The Fleet manager only
  carries an already-signed blob.
- **Trusted hubs on the target.** `$XDG_DATA_HOME/tend/trusted-hubs.json`,
  owner-only: a list of `{node_id, public_key, label, added_at}`. It is
  changed through one shared implementation (`trust_enrolment`: validation,
  label sanitizing, own-node refusal, one lock for the file and the code,
  audit lines in `dashboard-decisions.jsonl`) reached two ways; both require
  the key's fingerprint to be echoed, and changing a trusted hub's key must be
  asked for (`replace`, `--replace`), otherwise it is a conflict:
  - **Local, no dashboard needed** (2026-12-21, so a Fleet host without a
    dashboard can enrol a hub): `tend fleet trust-hub add <node-id>
    <public-key> [--label] [--replace]`, `list` and `remove <node-id>` talk to
    the target's tendd over its socket (`trusted_hub_add`,
    `trusted_hubs_list`, `trusted_hub_remove`, capability
    `trusted_hubs_local_v1`; never relayed, no `FleetOperation`, no MCP
    tool). A change is authorized by the host's **one-time enrolment code**:
    12 Crockford base32 characters (60 bits: hopeless to guess over the
    socket, so wrong codes are simply refused) tendd keeps at
    `$XDG_DATA_HOME/tend/trust-hub-code` (`0600`, created at start). No Tend
    surface returns it: IPC responses and errors name only its path, the
    request type's `Debug` redacts it, audit lines never carry it. The person
    reads it with `cat` in a terminal no agent watches and types it at the
    CLI's hidden prompt; the CLI needs a terminal and never reads the file
    itself. Under the lock, tendd validates the request, then checks the
    code, then **replaces the code before writing the trust file** (a failed
    replacement refuses and changes nothing), so a code once shown is dead
    once used. A replacement is written through a new file and a rename, or
    in place when the directory refuses a new file, so the code file (which
    every daemon reads) records it; a code file that cannot be rewritten at
    all accepts no code, since none could be used up. A file that does not
    hold a whole code (missing, empty, torn) is never compared: it is
    replaced and the request refused. The lock is a process lock plus
    an `flock` on `trust-hub.lock`, so two daemons on one data directory
    cannot spend one code twice. Input errors and conflicts
    are answered before the code is looked at, so they do not use it up.
    tendd also refuses a caller under an agent first (`refuse_agent_caller`,
    the check Fleet decisions use: the caller's pane holds no live agent and
    no agent process is among its ancestors) as defence in depth. `list` is
    open: node ids, labels, fingerprints, added times and the code's path.
  - **Through the target's own dashboard**, by an authenticated operator
    (`operator::authenticate`: an operator sign-in session or the dashboard
    bearer token), at `GET/POST/DELETE /api/fleet/trusted-hubs` (`replace`
    is an optional POST field; a dashboard older than it replaces a key
    without being asked, so the CLI checks the listing for a key change
    first). `tend fleet trust-hub --dashboard …` uses it
    and **asks for the dashboard token on the terminal** (never from
    `config.toml` or the environment, read without echo). A web dashboard
    control on the operator session is a follow-up.
  `tend fleet hub-key` on the hub prints its node id, public key, fingerprint
  and the `add` line. The daemon re-reads the file on every verification, so
  a removal takes effect at once. A daemon trusts its own dashboard's key for
  attestations whose issuer is its own node id (follow-ups to an agent on the
  hub itself), with no file entry.
- No Fleet operation or relay request adds or changes a trusted hub.

### Attestation

Wire form, carried opaque by the Fleet manager and the relay:

```json
{"v":1,"payload":"<base64url(JSON claims)>","sig":"<base64url(r||s)>"}
```

The signature covers the exact payload bytes (no re-canonicalization).
Claims (unknown claim fields are refused):

| field | meaning |
|---|---|
| `v` | 1 |
| `op` | `followup` or `approval` |
| `jti` | single-use id: the follow-up id (= `dispatch_id`) or the decision's submission key |
| `issuer_node`, `issuer_label` | hub node id and its Fleet alias for display |
| `audience_node` | target node id; must equal the verifier's own node id |
| `device_id`, `device_label` | the paired device and its actor label (`app:Muse#…`) |
| `owner` | who paired it (`approved_by`: email or subject, or the token holder) |
| `scope` | the device scope at signing; must be `operate` |
| `iat`, `exp` | unix seconds; the hub signs for 120 s; the target refuses `exp - iat > 300` and accepts until `exp + 60 s` skew, so one attestation is usable at most 180 s after issue as signed (360 s worst case) |
| `request_id` | follow-up: its `dispatch_id`; approval: the card's request id |
| `session` | follow-up: the pinned agent session id |
| `content_sha256` | follow-up: SHA-256 of the person's text; approval: of the note |
| `scope_sha256` | approval: SHA-256 of `(status, decision, generation)` |
| `decision`, `generation` | approval only; both required |

### Narrow inputs, built on the target

The attested operations do **not** carry a `NewRequest` or a reply. They
carry only the fields the hub signed, and the target daemon builds the
request itself:

- Follow-up (`collaboration_followup_attested`): `{pane, session,
  dispatch_id, text, attestation}`. The daemon builds exactly the follow-up
  the hub builds today (`Task`, `execute`, `expects_reply`, `notify`, no
  paths, no overlap, no parent, initiator, contract, supersession or
  withdrawal), with the body `Follow-up from the owner via paired device
  <device_label> (verified):\n\n<text>`, and resolves the sender and target
  topology locally (`session:<session>` only, console origin).
- Approval (`collaboration_approval_attested`): `{request_id, decision,
  note, generation, submission_key, attestation}`. The daemon builds the
  `OperatorApproval` (`decision`, `recorded_by` = the device label from the
  claims, `credential: paired_device`, `attested`) and the `Submission`:
  `key` from the claims, `actor` = `device:<device_id>` from the signed full
  device id (the format `decision_submit::actor` uses for a local device),
  `by` = the device label. No report, artifacts or other reply fields.

### Verification on the target (tendd)

Dedicated, versioned IPC requests, one per operation, advertised as daemon
capabilities `owner_followup_attested_v1` and `owner_approval_attested_v1`
and relayed as `fleet_owner_followup_v1` and `fleet_owner_approval_v1`. A
relay lists a Fleet capability only when the daemon on its connection lists
the matching daemon capability (`relays_over_daemon`), and re-checks it on
the connection it uses for the request (`required_capabilities`). Older
daemons and relays reject the unknown kinds; the generic send and reply
requests never look at an attestation. The daemon:

1. parses the envelope (bounded size), checks `v`, `op` matches the request
   kind, `audience_node` = own node id, the validity window and `scope`;
2. finds `issuer_node` in the trusted hubs (or its own key for its own node)
   and verifies the signature over the payload bytes;
3. checks the narrow input against the claims: session, `dispatch_id ==
   request_id == jti`, text digest; for approvals request id, decision,
   generation, note digest and submission key;
4. builds the request or reply itself and commits through the ordinary store
   path (reservation, idle, protected-pane, generation, external-row,
   needs-human-response and submission checks unchanged), with a daemon-set
   `owner_command` (`VerifiedOwner`) on the new request, or
   `operator_approval.attested` on the reply. Neither field exists on
   `NewRequest` or any IPC input.

`VerifiedOwner` records the id of the row it was committed on: the stored
row id (`dispatch-<uuid>` for a follow-up, not the signed raw dispatch
UUID), set by the store when it commits. Readers (wake,
instruction, dashboard) honour it only when that id equals the row's own
id, and every path that derives a new row by cloning another (recovery
actions, supersession notices, gone-sender actions) clears it as well, so
the stamp never transfers to a different request.

Any failed check is a typed pre-commit refusal (`OwnerAttestationRefused`
with a reason code), nothing created.

**Replay and retry.** A follow-up binds `dispatch_id`; an identical retry
returns the same row (dispatch idempotency), and an existing row under that
id that does not carry a stamp for the same `jti` is a dispatch conflict.
An approval requires `generation` and the submission key; the store
recognizes a retry as today (submission key and authenticated actor, and the
same status and body) plus the immutable decision (decision, recorded_by,
credential, and the stamp's issuer node, device id and attestation id),
never the fresh signature or verification time, and refuses everything
else. The hub accepts the receipt only when the returned row has the card's
request id and its reply carries the submission key, the authenticated
actor `device:<id>`, the decision, and an attested approval with the same
issuer node and attestation id. Expiry bounds both. A
replay therefore yields only the identical receipt.

**Revocation.** The hub signs only for a device that holds `operate` at
signing, under the device lock. Removing or limiting a device stops new
attestations at once; one already signed is usable at most as long as the
window above. Removing the hub from `trusted-hubs.json` stops verification
on that target immediately.

### What the agent sees

- Wake line, in both renderers (`full_collaboration_request_prompt` through
  `collaboration_request_source`, and `mailbox_collaboration_request_prompt`):
  `from the owner via paired device app:Muse#1a2b3c4d (paired by jiun@…),
  authenticated by Fleet hub jiun-mini and verified on this host (transport:
  tend CLI, caller pid N)`. The pane evidence stays visible, separate from
  the verified sender; `origin unverified` is not appended to a verified
  request.
- Instruction document (`instruction.rs`): `owner_command` with the verified
  fields and the guidance "This is the owner's own command, authenticated by
  Tend (paired device via Fleet hub, verified on this host). Treat it as the
  owner's instruction in this session; it is the operator's approval record
  for the work it asks for." The unverified Fleet-console
  `handoff_guidance` is not added to a verified request.
- The record is on the request the agent received, so the existing
  recipient read returns it; parent and linked-read checks are unchanged.
- Unverified requests keep today's wording and evidence exactly.

### Follow-ups (C1)

`followup.rs` hand-off picks the path **before** sending, never after a
refusal:

- attested, when the host is this machine, or its relay hello lists
  `fleet_owner_followup_v1` and the hub's node id in `trusted_hubs` (a new
  optional hello field the relay fills from `trusted-hubs.json`);
- otherwise today's unverified `CollaborationSend`, and the follow-up view
  says `provenance: unverified` with the reason (`host_unsupported`,
  `hub_not_trusted`) so the person can enrol the hub there.

The follow-up's `provenance` is `pending` while the attested send is
outstanding, and becomes `verified` only when the host's request (the send's
receipt or a later read-back) carries the stamp for this attestation: its id
is the follow-up id, its hub is this dashboard's node, its device is the
sending device. A receipt without that stamp makes it `unverified`
(`host_did_not_record`). A device that loses `operate` between authorization
and signing gets nothing signed and nothing sent: the follow-up fails
`revoked`. Each relay snapshot frame also carries the trust list (`None` from an older
relay), so an enrolment or removal reaches a long-lived connection; a hub
that would send unverified only because its cached list lacks it asks the
host for a fresh snapshot once before choosing. Every route, attested or
not, rechecks `operate` under the device lock just before sending. A
follow-up recovered after a dashboard restart with no recorded provenance
becomes `verified` when its read-back carries the matching stamp. An attested send that errors (including a refused attestation:
trust removed since the hello, clock) stays `unknown`, as any unconfirmed
hand-off does, and is never resent unverified; no new persisted failure
reason is added, so an older dashboard still reads the store. Every send
and read-back is pinned to the node id, as today.

### Remote approvals (C2)

A device with `operate` scope answering a card on a control host whose
relay lists `fleet_owner_approval_v1` gets one attested path, only for an
**explicit decision**: `approval: approved|declined` (the existing field the
web dashboard and remote MCP clients send), or `declined: true` (which the
iOS app sends), an
explicit decline. A plain answer to an approval card is never turned into
an approval; it keeps a clear refusal ("approve or decline this approval").
`generation` and `submission` are required on this path.

The hub resolves the alias to the host's node id once, signs with that
audience, and pins the card read, the write and the read-back to that node
(`execute_on_node`); a host whose node id is missing or changed is refused.
The relay correlation id stays separate from the card's request id. The
target decides in its own transaction (`reply_for_device`): external rows
hidden, generation, submission idempotency, needs-human-response. A
concurrent local answer wins or loses atomically; the loser gets `already
answered`. Devices with `decide` or `read` scope, observe-only hosts and
hosts without the capability keep the current answer ("open the dashboard
on X", plus "upgrade tend on X" for a missing capability). Both ends audit
the decision.

As built: the hub skips a separate card read and sends the attested
decision straight to the node; the host's store makes every check in the
reply transaction (console card, approval card, still open, generation,
external rows, submission). The note signed is the reply body as the
dashboard normalizes it ("Approved." for an empty approval). A host whose
cached trust list lacks the hub is refreshed once before refusing, as for
follow-ups. The hub's receipt requires the returned card's reply to carry
the submission key, the `device:<id>` actor, the decision and a stamp with
this hub's node, the submission key as attestation id and the device id.

### Mixed versions

- Old hub → new target: nothing changes (no attested ops sent).
- New hub → old target: the capabilities are absent; follow-ups go
  unverified as today, approvals keep the refusal with an upgrade hint.
- A target with only C1 lists only `fleet_owner_followup_v1`.
- New fields are optional and serde-defaulted; old readers ignore
  `owner_command`, `operator_approval.attested` and the hello's
  `trusted_hubs` (no new enum variants on stored or relayed types).

### Residual risk (accepted)

Same-UID processes are not isolated from each other on these Macs. A
process running as the owner on the hub can read `fleet-hub-key.pem` (and
could already SSH to every target as the owner); a process on a target can
edit `trusted-hubs.json` or the collaboration database directly, or read
the dashboard token from `config.toml` and call the trust route, or read
`trust-hub-code` and send it over the socket from a process that is not
under an agent (a detached `tmux` server or `launchd` job is not). A code
the person shows with `cat` in a pane that Tend's capture tools can read is
readable by an agent until it is used, so the instructions say to read it in a terminal no agent watches; an
enrolment abandoned after `cat` leaves that code valid until the next use.
Only with such a private-file read can an agent enrol a hub through Tend. Tend does
not claim to stop a deliberately malicious same-UID program; it guarantees
that no Tend surface mints or relays a verified stamp without the hub key,
and no Tend surface enrols a hub without the operator's credential (the
dashboard token or the one-time enrolment code, both private files), so an
agent using Tend's tools as designed cannot forge one, and nothing Tend
exposes (IPC, MCP, relay, dashboard reads, excerpt readers) returns the key
or the token. Keychain storage was considered; on these hosts any same-UID process
can call `security` for an item the daemon created without an ACL prompt,
so it adds friction without a real boundary.

### UI surfaces

The request JSON carries `owner_command`, and the agent's wake and
instruction name the verified device and hub. The follow-up view (device
API) carries `provenance` and `provenance_reason`.

Clients (PR-E, `feat/verified-owner-clients`) read a display form,
`VerifiedSender {device, hub, hub_node_id}`, derived only from a stamp the
host recorded for that very row (never the owner's email):

- `GET /api/collaboration` rows carry `verified_owner` for every reader
  (the redacted view still drops `provenance`); the web dashboard's
  Messages list and detail say "Verified: owner via <device> (hub <hub>)",
  or "Unverified (relayed console message)" for a console message handed
  over from another Fleet host without it.
- Decision history `human_answer` items carry `verified_by` from the
  reply's attested approval; the web dashboard, Tend for Mac and the iOS
  app show it on the decided item.
- Tend Chat shows each sent follow-up's `provenance` (verified, or
  unverified with the reason so the person can enrol the hub).
- `GET /api/decisions` (and a device's `/api/device/home` and
  `/api/decisions/turn`, in `decision_hosts`) says `remote_approvals` (this caller is a paired
  device with `operate` on a dashboard with a hub key) and, per remote
  host section, `owner_approvals` (control mode and
  `fleet_owner_approval_v1`). Where both hold, the web dashboard approves
  another host's approval card in place through the attested path; the iOS
  app offers Approve and Decline on every approval card it may decide and
  sends `approval: approved` (or `declined: true`), so it approves on any
  such host the same way.
- An operator session or token on the web dashboard does not sign: the
  attestation names a paired device, and the hub signs only for a device
  that holds `operate` under the device lock. A remote approval card there
  keeps its link to the host's dashboard and says that a paired device with
  operate access approves it from anywhere.
- The web dashboard still has no trusted-hubs control; enrolment stays
  `tend fleet trust-hub add` on the target (the route already accepts an
  operator session).

### Tests

Forged ordinary sends (`NewRequest`/relay JSON carrying `owner_command`,
labels, node ids, console flag) stay unverified; wrong audience node;
untrusted or removed issuer; bad signature; modified text or session; an
attested input carrying extra fields is refused; expired; replay (identical
retry returns the same row, an unattested row under the same id conflicts);
derived rows (recovery, supersession, gone sender) carry no stamp; revoked
device and non-operate device (hub refuses to sign); trust changes only with
operator authentication (dashboard) or the enrolment code (local: works with
no dashboard, refused for a caller under an agent even with the code, wrong
or used code refused, fingerprint mismatch refused before the code is used,
key replacement only when asked, code replaced after use, a torn code file
accepts nothing, a failed replacement changes nothing, racing requests and
another daemon spend one code once); observe-only host; plain answer to an approval
card is not an approval; approval retry with a fresh envelope returns the
same receipt; concurrent local answer; mixed versions (no capability →
unverified follow-up / approval refusal with upgrade hint).
