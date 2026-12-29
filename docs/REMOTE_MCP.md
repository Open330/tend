# Remote MCP: let a cloud agent read and answer Tend

[한국어 가이드](REMOTE_MCP.ko.md)

`tend mcp` ([MCP.md](MCP.md)) is a local stdio server for agents on your own
machine. A cloud agent host (a ChatGPT custom connector, a Claude.ai custom
connector, any MCP client that speaks **Streamable HTTP** and **OAuth 2.1**)
cannot start a local process. For those, the dashboard can serve a remote MCP
endpoint at `https://<your dashboard>/mcp`.

It is **off by default** and narrow by design: a remote client is a **paired
device**, approved by you in the dashboard exactly like a phone, and its tools
are the device routes the phone app already uses. There is no raw pane input,
no Fleet command, no operator route, and nothing returns a secret. The only
way text reaches an agent is a [follow-up](#follow-ups), and only when you
turn it on: it goes through the follow-up queue, only to the one live
session it names, and is delivered by that host's own mailbox when the
session is idle.

## What a client can do

You choose the access **per client** when you approve it. A client that
asks for nothing in particular (ChatGPT and Claude.ai don't) is offered
`operate` as an opt-in checkbox; left unticked it gets `decide`. A client
that explicitly asks for `read` or `decide` is never granted more.

| Access | Tools |
| --- | --- |
| `read` | `get_home` (Your turn), `list_decisions`, `get_decision`, `list_hosts` (counts) |
| `decide` (default) | the above, plus `answer_decision` |
| `operate` (opt-in) | the above, plus `mark_reviewed`, `capture_agent`, `list_work_options`, `start_work`, `list_hosts` with a host's agents, and `get_home`'s running and finished lanes; with `allow_session_followup`, also `send_followup` and `get_followup` |

| Tool | What it calls | Notes |
| --- | --- | --- |
| `get_home` | `GET /api/decisions/turn` (`GET /api/device/home` with `operate`) | the board's `counts`, every `groups` entry (`project · host`, item count) and one `page` of the lane, grouped, one line per item: `id`, `kind`, `host`, `title`, `age`, `generation` (a question's `action`; a unit's `state` and `session_id`). `lane`: `your_turn` (default), `waiting_on_you`, `fyi`, `deferred`, `needs_account`; with `operate` also `running` and `finished` (finished units carry the `review_key` for `mark_reviewed`). `group`: one group, project or host |
| `list_decisions` | `GET /api/decisions` | one line per item (`id`, `kind`, `host`, `title`, `age`, `generation`) in queue order per host, and each host's `count` and what it could not read (`unavailable`) |
| `get_decision` | `GET /api/decisions` | the full item, by a question's `request_id`, a review's `id` or a waiting agent's `session_id`; returns its `generation` |
| `answer_decision` | `POST /api/decisions/requests/{id}` or `POST /api/decisions/reviews/{id}` | not for a waiting agent (`kind: agent_waiting`): refused (409) with the `send_followup` call to make instead. **Requires `generation`**: refused (409, nothing recorded) if the item changed since it was read. Returns `before`, `after` (null once it leaves the queue), the route's `receipt` and the `idempotency_key` (pass your own UUID to retry safely) |
| `mark_reviewed` | `POST /api/device/home/reviewed` | Looks Good at the `review_key` `get_home` (`lane: finished`) showed |
| `list_hosts` | `GET /api/device/hosts`; with `host`, `GET /api/device/fleet` | every scope: each host's name, reachability, version and agent counts by state, nothing about any agent. With `host` (`operate` only): that host's agents, one line each (`session_id`, `project` — the folder's name —, `kind`, `state`, `age`, `awaiting_reply`, and `followup`: whether `send_followup` can reach it, or why not), for `capture_agent` and `send_followup` |
| `capture_agent` | `POST /api/device/capture` | sanitized, bounded recent output; the most recent end is kept; `followup` as in `list_hosts` |
| `list_work_options` | `GET /api/device/work-options` | `operate` only: the host's project folders (registered ones, then folders its agents already use; at most 12 per answer, with `projects_total` and `projects_truncated` when the host has more) and its pipelines (`name`, one-line `description`) in pages, exactly what `start_work` accepts; `query` finds folders by name among all of them; names and folders are never shortened. See [Choosing the folder](#choosing-the-folder) |
| `start_work` | `POST /api/device/work` | create-only, `idempotency_key` UUID; needs `allow_work_start`. `pipeline` and `project` must be values from `list_work_options`; a refused one returns `valid_pipelines`, `valid_projects` and `similar_projects`. The home folder needs `confirm_home`; a folder where a session already runs, or where work was just started, answers 409 with `existing_sessions` or `recent_start` unless `new_session`. See [Choosing the folder](#choosing-the-folder) |
| `send_followup` | `POST /api/device/followup` | more work for one existing session (`host`, `session_id` from `list_hosts`, `text`, `idempotency_key` UUID); answers `delivered`, `accepted` (queued) or `failed`. Listed only with `allow_session_followup`; see [Follow-ups](#follow-ups) |
| `get_followup` | `GET /api/device/followup/{id}` | a follow-up's state now, by the `id` `send_followup` returned |

### Sized for a cloud agent

The routes serve the phone app, which wants every field; a cloud agent's
context does not. So each tool answers with what an agent acts on, and
reads the rest on demand:

- **One line per item.** Lists carry ids, kinds, a one-line `title` (at most
  120 characters), a short `age` (`45s`, `12m`, `3h`, `5d`) and the
  `generation`; never transcripts, prompts or answers. `get_decision` has the
  full item, `capture_agent` the output.
- **Pages.** `get_home`, `list_decisions` and `list_hosts` take `limit`
  (default 25, at most 100) and `cursor`. A result says `total`,
  `truncated` and, when more remain, `next_cursor`: pass it back, with the
  same other arguments, for the next page. A cursor is a position in the
  list as it is now; items that come or go between calls can shift it.
- **A hard cap.** No tool result is larger than **24 KB** as sent: the
  whole MCP result, with its content as escaped text *and* as
  `structuredContent`. A page that would not fit ends early with
  `truncated: true` and a `next_cursor`; a single result that would not fit
  (a long decision, a capture) has its longest texts shortened (`…`; a
  capture keeps its recent end), then its longest lists, and says
  `truncated: true` and `truncated_note`. Routing fields (`id`,
  `request_id`, `session_id`, `host`, `review_key`, `next_cursor`, `group`,
  …) are never shortened. A result that still would not fit becomes a short
  stub with its top-level routing fields, a write's `receipt` and
  `idempotency_key` (short values only) and a note — or, if even that would
  not fit, the note and status alone. Nothing is cut silently.
- **Pages vs. sources.** `truncated` says more pages remain. Whether the
  pages hold everything is separate: `list_decisions` reads at most 200
  items per host and says `source_complete: false` (with `source_note`, and
  the host's `more_than_listed` or `unavailable`) when a host had more or
  could not read a source.
- **Groups and agents.** A `get_home` group is `project · host`; two
  checkouts with the same name on one host get their `project_id` appended
  (`tend · mini #checkout:1a2b…`) so they stay apart; pass the whole group
  string as `group`. A unit's `host` and
  `session_id` come from the same agent (its focus, else its source), so
  they can be passed to `capture_agent` together.

On a 160-agent fleet with 40 waiting decisions (the test fixture), every
tool result is under 24 KB on the wire; before, `operate`'s `get_home` was
about 770 KB, `list_hosts` about 1.9 MB and `list_decisions` with `limit: 3`
about 20 KB.

Each tool call runs the existing route in-process with the client's own
token, so every check, scope gate, idempotency rule, redaction and audit line
of that route applies unchanged. Every authenticated call — refused ones
(unknown tool, wrong scope) included — also writes an `mcp_tool`
line to the decision audit: the device, its OAuth client reference (kept with
the device, the same one `mcp_token_issued` names), who approved it, the tool,
the target identifiers (`id`, `host`, `session_id`, `project`, `pipeline`)
and the status, never a body (`answer`, `request`, `note`). An identifier is
written as sent when the call succeeded. On a refused call it is written as
sent only when it equals a host, session, project folder, request, review or
follow-up this Tend already knows; the right form is not enough. Otherwise it
is `<unrecognized:…>` with a short fingerprint, and so is a known name in the
form of a credential. A pipeline, and a folder only another host's settings
name, are not known here. The `idempotency_key` is always only a fingerprint
(`key_fingerprint`).
Tool calls are not rate limited: a client is one the owner approved, and
removing it in Access stops it at the next call.

## Choosing the folder

A model that could not name the project's folder used to start the work
somewhere it could: a phone client asked for a project folder that was the
13th or later one that host's agents used, so not among the 12 listed;
`start_work` refused it, and seconds later the client started the work in
the home folder, which was listed. The work then piled up in the home
folder's session. Now:

- **Every folder of the host is accepted, not only the listed ones.** The
  set `start_work` checks is the same as before in kind (folders registered
  for work on that host, then folders its agents use now, newest first, up
  to 512); `list_work_options` shows 12 of them. A path no agent uses and no
  one registered is still refused: widening the page never lets a remote
  caller name an arbitrary folder. A remote host reports its own registered
  folders, and an older tend there reports only the first 12 of them: until
  that host is upgraded, a later one is neither found nor accepted (unless
  an agent uses it now), and `projects_total` does not count it.
- **Search instead of guessing.** `projects_truncated: true` says the host
  has more folders than listed (`projects_total`). `list_work_options` with
  `query` (case ignored) returns the folders whose path is it, whose last
  part is, starts with or contains it, then any path containing it, best
  first, with `projects_matched`.
- **A refusal names the folders like the one asked for.** A refused
  `project` also returns `similar_projects` (the host's folders named like
  the asked folder's last part, or its first word) and the hint never to
  fall back to the home folder or another unrelated one.
- **The home folder is chosen, not fallen back to.** A `project` that is the
  home folder itself (`/Users/<name>`, `/home/<name>`, `/root`,
  `C:\Users\<name>`) is refused (400) unless `confirm_home: true`, which a
  client passes only when the person asked for work there.
- **A running session comes first.** When follow-ups are on and a session
  that `send_followup` can reach already runs in that folder on that host, or
  in one of its worktrees (`.claude/worktrees/`, `.worktrees/`; named as
  `folder`),
  `start_work` answers 409 with `existing_sessions` (`session_id`, `kind`,
  `state`, `title`, `followup`, at most 5) and starts nothing: continue one
  with `send_followup`, or retry with `new_session: true` when the person
  wants a separate session. With follow-ups off, a start is never refused
  for a session the client could not continue.
- **Work just started counts too.** For 10 minutes after any paired app or
  phone starts work in a folder, `start_work` answers 409 with `recent_start`
  (`work`, `seconds_ago`) instead of starting more there: the new session may
  not show in `list_hosts` yet. This keeps a lost answer retried under a new
  key, or two apps passing on the same request, from making two sessions.
  `new_session: true` starts a separate one. A restart of `tendd` forgets
  these starts. While another request's start is still being checked, the 409
  has no `recent_start`: call again with the same key in a few seconds.

These checks are the remote MCP endpoint's; the person picks from the phone
app's own start form, which lists the first 12 folders and finds the others
by name (**Find another folder**). A retry with an `idempotency_key` already
used returns the first start's outcome without any of them.

## Follow-ups

`send_followup` gives an agent that is already working on something more to
do, as if the person had told it: "also add tests", "then open the PR". It
is **off** until you set it, on top of `operate`:

```toml
[dashboard]
allow_session_followup = true   # default false
```

Without it the two tools are not listed, `send_followup` answers `501`
saying what to set, and `GET /api/device` does not list the `followup`
feature. A `read` or `decide` client is refused (`403`).

**A waiting agent is answered with a follow-up.** An agent that stopped and
asked something in prose ("should I commit?") raised no formal question, so
`answer_decision` cannot answer it. The tools say so where a model looks:
its line in `list_decisions` and `get_home` (`kind: agent_waiting`, `id` =
its `session_id`) and `get_decision` carry `answer_with: {tool:
"send_followup", host, session_id}` (or, without access, why it can be
answered only in its terminal); `answer_decision` on it is refused with the
exact `send_followup` arguments; and `list_hosts` rows and `capture_agent`
carry `followup` (`available: …` or `unavailable: …`). `start_work` only
creates new sessions.

**One session, by id, never another.** The client names a host and a
`session_id` (from `list_hosts` with `host`). Tend checks that this session
is live on that host now. Nothing is typed into a pane by the dashboard:
the follow-up is handed to that host's collaboration mailbox as an operator
message addressed to that exact session (`session:<id>`, so a pane whose
session was replaced refuses it), and the host's own waker delivers it with
the checks every operator message gets: only into an idle composer, never
into a working agent, a permission prompt or a choice menu, and respecting
protected sessions and paused worker input. Tend hands it to the mailbox
only once it sees the session idle. A host whose tend predates this
(`fleet_collaboration_session_v1`) is refused rather than reached by pane.

| `state` | Meaning | Also |
| --- | --- | --- |
| `delivered` | the session got it | `delivered_at` |
| `accepted` | kept, not delivered yet | `phase`: `reserving` (stored, its audit line not yet written; never sent from here), `queued_until_idle` (the session is working or waiting on a prompt, or an earlier follow-up to it goes first), `waiting_on_conflict` (see below), `host_unreachable` (offline; delivered after it reconnects), `dispatching` (being handed to the host; the host's answer is not in yet), `handed_off` (in that session's mailbox, delivered at its next idle turn); `expires_at` until it is dispatched |
| `failed` | delivered to nobody, by the host's word or before anything was sent | `reason`, `detail`, and for an ended or replaced session `handoff` |
| `unknown` | it may have reached the host, and the host cannot say what became of it | `detail`; Tend keeps asking the host for a day and moves it to `delivered` or `failed` if the host answers |

`reason` is one of `session_ended` (no live session with that id),
`session_replaced` (its pane now runs another session), `expired` (not
handed off within 6 hours), `host_unsupported`, `host_refused`, `revoked`
(the client lost `operate`, or follow-ups were turned off, before it was
dispatched), `undeliverable` (the host's mailbox closed it unread) or
`audit_unavailable`. **A follow-up becomes at most one request on its host.**
Tend sends it again by itself only after the host's definite conflict
refusal (below) or the host's own word that it never got it. Only the host's own answer settles that send:
its request (then `handed_off` or `delivered`) or its refusal (`failed`,
`host_refused`). A send with any other outcome (an error, a timeout, a lost
answer, tendd stopping mid-send) may still commit on the host, so it is
`unknown`: Tend reads the request back by its dispatch id (at once, then
after a growing wait: up to a minute for a handed-off one, half an hour for
an `unknown` one), on the machine
(Fleet node) the hand-off was authorized for (a remote host that reports no
node identity is never sent to: `failed`, `host_unsupported`), and moves it
to `delivered`
(or `failed`, unread after its session ended) only when that host's request
carries the follow-up's dispatch id and names the same session; the send's
own answer is checked the same way.

If that machine answers that it has no such request, Tend offers the same
follow-up again: same id, dispatch id, key, text and session, checked again
like any hand-off, with the same growing wait while sends stay unconfirmed.
The host stores a dispatch id at most once, so a first send that commits late
and the second are one request. This happens only within ten minutes of the
last unconfirmed send (after that a later follow-up may have passed it, and
the text is dropped), never after tendd stopped mid-send, and never when the
host cannot be asked. A follow-up that may not be offered again (access
removed, the switch off, the session gone), or whose second offer is refused,
stays `unknown`, not `failed`: the first send may still land.

Treat `unknown` as "maybe delivered": read the
session with `capture_agent`, and if the person still wants it, send a new
follow-up with a new key. An idle session gets it at once, also one that asked
no question: `send_followup` then answers `delivered`. Otherwise it answers
`accepted`; read the state later with `get_followup` (Tend moves queued
follow-ups every few seconds).

**Another agent's hold: it waits.** A follow-up is an execute request, so
the host's mailbox refuses it, before storing anything, while another
agent's open execute request holds files the session's folder covers. That
refusal is definite and typed (not read from its wording), so the follow-up
does not fail: it stays `accepted` with phase `waiting_on_conflict` and
`conflict` (`waiting_since`, `attempts`, `next_retry_at`), and Tend offers
it again by itself after a wait that doubles from 30 seconds to 1 hour,
with jitter, until its original `expires_at` (then `failed`, `expired`).
Each offer is the same follow-up: same id, dispatch id, key, text, session
and machine (if the host name now reaches another machine: `failed`,
`host_refused`), checked again like any hand-off (access, the switch, the
session still there, still idle). It never overrides the other agent's hold,
and the device never sees the holder's request or paths. An earlier follow-up
of yours that named no files does not hold the next one back once its session
is at rest, when that host verified both as yours ([COLLABORATION.md](COLLABORATION.md)). Follow-ups to one
session go in the order they were accepted, so a later one waits for an
earlier one waiting on a conflict (or, for ten minutes, for an earlier one
whose send is `unknown`, which may still commit). Do not send it again; to retry, reuse
the same `idempotency_key`. A refusal that the host could not reserve the
session's files at all is `failed`, `host_refused`.

**Ended or replaced: hand it off yourself.** A follow-up is never re-routed.
The answer's `handoff` says so and lists the ways on: start new work with
`start_work` on that host and project (`handoff.project` is the session's
folder) and one of its pipelines, ask the person, or, if the person wants
it in the session that took the pane, call `send_followup` again naming
`handoff.replacement_session_id`, with a new key.

**Once per key.** The `idempotency_key` (a UUID) is per client: the same
key from the same client returns that follow-up as it is now (a retry after
delivery sends nothing); the same key with other text is `409`. Another
client's key never collides. The mailbox request is created with the
follow-up's id as its dispatch id, so a duplicate send of the same
follow-up would still be one request on the host.

**Bounded and private.** Text is at most 8 KB after cleaning: terminal
escape sequences, other control characters (except newline and tab) and
bidirectional overrides are removed; empty or longer text is `400`.
There is no per-hour or waiting cap on follow-ups. The text is kept in the
owner-only device store only until its host has it, or for ten minutes while a
send is unconfirmed. Removing the client
in Access deletes its follow-ups, and one not yet dispatched is never sent:
the client's access is checked again after the hand-off's audit line,
under the same lock that removes or limits clients, and the follow-up is
stored as `dispatching` before anything is sent.
Every change of state is an audit line (`device_followup_*`: device,
approver, follow-up id, the key's fingerprint, host, session, state, phase,
reason, the mailbox request id and the text's size, never the text; a session
that was not found when it was sent is only a fingerprint), and the
`device_followup_accepted` and `_handoff` lines are written before anything
is sent; if they cannot be, nothing is (a follow-up still `reserving` when
tendd restarts fails as `audit_unavailable`).

### Continue one task across devices

Devices paired to one hub can share a UUID in the optional `work` object
of `send_followup` or `POST /api/device/followup`. For example, add
`"work": {"id":"7418cc47-c6c2-4830-9ea2-23089e33248e","revision":1,"owner_epoch":1}`
to the first instruction.

- For a retry from the original device keep every field unchanged. For a
  new instruction use a new key and increment the revision by one.
- Increment the epoch by one only when handing off to another host or
  session. All previous requests must have ended. Unknown delivery and
  unanswered messages block handoff. A stale revision or unsafe transfer
  returns 409 without sending anything and says the current revision, the
  epoch and whether the work is still open. A session that is only missing
  does not end the work: its host may still deliver the request to it. The
  follow-up is then `unknown` with reason `session_ended` or
  `session_replaced`. Close the request on that host to free the work.
- `get_home.followup_work` shows up to 20 groups from this device's own
  receipts. Pending counts exclude other devices. After automatic tracking
  ends, `get_followup` can still verify a terminal record on the original
  host. Finish before unpairing, as removing a device with an outstanding
  delivery may leave no way to verify the end of that work. Continue it
  under a new work UUID then.
- Without `work`, a duplicate within 60 seconds from this device to a
  different session in the same folder on the same host returns 409 while
  the first instruction is outstanding. Matching instructions have identical
  text (16+ characters) or both start with the same single issue key (such as `ABC-123`).
  For independent tasks use separate
  work UUIDs. Independent hubs and direct terminal input are outside this check.
- Supported terminal prompt hooks give the later agent an advisory when another
  session in the same local directory is working on the same prompt (16+
  characters) or mentions the same single issue key within ten minutes.
  Mailbox offers take priority. The hint carries no session ID or prompt
  content and leaves the terminal input intact.
- `list_hosts.version_status` compares connected hosts with the hub.
  Run `python3 scripts/check-fleet-versions.py` on the hub for a read-only
  check against the published release using gh and SSH. Add other SSH aliases
  as arguments. A mismatch or unavailable host gives a nonzero exit code.
  Add `--audit` to preview holds inactive for at least a minute, sessions
  with multiple holds, orphaned read-only requests, idle workers and IPC
  traffic. REVIEW indicates candidates for inspection. CHECK means a version
  mismatch or incomplete data and exits nonzero. On that host inspect
  `tend msg hold --older-than 1m`, `tend msg close-orphans` and
  `tend workers prune`. These commands do not release holds or stop workers.
  Use `--save PATH` to atomically replace a private, timestamped report in an existing directory. If release or inventory lookup fails, the scan reports CHECK and still checks reachable hosts. Pass required SSH aliases explicitly to cover inventory outages.
  On Unix with Python 3, `--hub ALIAS` counts uncertain deliveries under
  observation, past their last lookup, eligible for retry or overdue for a
  check. A final lookup does not establish delivery. `--hashes FILE` compares
  PATH binaries against SHA-256 values keyed by SSH alias or `local`, e.g.
  `{"local":{"tend":"SHA256","tendd":"SHA256"}}`.

## Turning it on

Requirements: `auth = "token"` with a token, and a public **https** origin —
the `public_url` of `[dashboard.login]` (operator sign-in) or
`[dashboard.sharing]`. Cloud hosts must be able to reach that origin.

```toml
[dashboard]
enabled = true
remote_mcp = true          # default false
# auth = "token" and a token are required
[dashboard.login]
public_url = "https://tend.example.com"
# ...
```

Restart `tendd`.

### Turning it off, and rolling back

- **Disable** (the supported way): set `remote_mcp = false` (or remove the
  line) on the **same, new** binary and restart `tendd`. Every route below
  disappears (`/mcp` and the OAuth endpoints answer like any unknown path).
  Connected clients' devices stay listed in **Access** until you remove them;
  they can no longer reach `/mcp`, but a device token still works on the
  device routes for its scope, as a phone's would. Remove them in Access to
  revoke them fully.
- **Rolling back the binary** to a tendd older than this feature: works as
  long as the device store has **never** held a `read` client. The first
  `read` client raises the store to schema version 3, and it **stays** at 3
  even after that client is removed; an older tendd then refuses the device
  store, and every paired device (phones included) stops working until you
  return to the new binary (or move the store aside and pair again).
  `decide` and `operate` clients do not raise the version, and the new
  `client` column is additive, so an older tendd still opens a store that
  only ever held those.
- Likewise, the first client issued a **refresh token** raises the store to
  schema version **4**, and it stays there: a tendd without refresh tokens
  (which would ignore the one-hour access token expiry) refuses the store
  rather than accept an expired access token again. Rolling back past this
  release then needs the store moved aside (every device pairs again).

## Where the credential lives

There is **no token to copy or paste**. OAuth issues the credential straight
to the client after you approve it, and tendd keeps only its hash.

| You want to | Where |
| --- | --- |
| **Approve** a client | the dashboard (`https://<your dashboard>/`, signed in as an operator) ▸ **Access** ▸ **Pair a device**: enter the 8-character code the client's Tend page shows, check the name (`<client> · <redirect host>`) and platform `mcp`, tick **Allow this device to see hosts, agents, and recent output** for `operate`, **Approve** |
| **See** connected clients | **Access** ▸ **Paired devices**: each client is a row with platform `mcp`, its access (Read only / Decide only / Decide and see hosts), who approved it, when, and when it was last used |
| **Narrow** one | **Limit** on its row (`operate` → `decide`) |
| **Revoke** one | **Remove** on its row: its next call gets `401` |
| **Revoke all** | **Remove all** (phones too) |
| **Audit** | the decision audit log: `mcp_*` actions plus every route's own lines |

A static token for clients without OAuth is deliberately **not** offered:
ChatGPT and Claude.ai custom connectors both do OAuth (client ID metadata
documents or dynamic client registration), and a pasted long-lived secret would be the one credential
that bypasses the per-client approval. (If one is ever needed, it should be
minted in Access, operate-scoped, revocable, and shown once.)

## Behind a tunnel or proxy

The OAuth issuer, resource and every URL in the metadata come from the
configured `public_url`, never from the request's `Host`,
`X-Forwarded-Host` or `X-Forwarded-Proto`: a Cloudflare tunnel (or any
reverse proxy) that forwards `Host: <your dashboard>` to a loopback bind
works as is, and no loopback address appears in what clients see. The
dashboard's host guard already admits that `Host`.

## Connecting a client

The server URL to enter is **`https://<your dashboard>/mcp`**.

### ChatGPT (Plugins)

1. In ChatGPT on the web, open **Plugins** and add a custom MCP server. On
   some plans this sits under **Settings ▸ Apps & Connectors** and needs
   developer mode.
2. Fill in the form:
   - **Name:** `Tend`. **Description** is optional.
   - **Connection:** the server URL, exactly `https://<your dashboard>/mcp`,
     with no trailing slash or space.
   - **Authentication:** **OAuth**. Leave the client ID and secret empty:
     ChatGPT identifies itself with its client ID metadata document
     (`https://chatgpt.com/oauth/client.json`, see
     [Client ID metadata documents](#client-id-metadata-documents)) and
     signs its token requests (`private_key_jwt`).
   - **Icon** (optional): a PNG of **at most 10 KB**, 256 × 256 or larger.
     Add it after the connection works if the form refuses it.
   - Tick **I understand and want to continue**.
3. ChatGPT opens a Tend page showing an **8-character code**, with the
   client's host (`chatgpt.com`) in large type and ChatGPT's name.
4. On a computer signed in to your dashboard, open **Access ▸ Pair a device**,
   enter the code, check the name and address (`ChatGPT · chatgpt.com`,
   platform `mcp`), tick **Allow this device to see hosts, agents, and
   recent output** if this client should have `operate` (start work,
   capture, hosts), and **Approve**. Approve only the code that your own
   ChatGPT window shows.
5. The Tend page continues by itself and sends you back to ChatGPT.

### Claude.ai (custom connector)

1. In Claude, open **Settings ▸ Connectors ▸ Add custom connector**.
2. Enter a name and the server URL; leave the OAuth client fields empty.
3. **Connect**, then approve the code in **Access ▸ Pair a device** as above
   (the name reads `Claude · claude.ai`).

Other MCP clients (Claude Desktop, MCP Inspector, …) follow the same flow if
they support OAuth with dynamic client registration and PKCE.

### Client ID metadata documents

A client whose `client_id` is an `https` URL (CIMD, the registration the MCP
2026-07-28 authorization spec prefers) is described by the JSON document at
that URL; nothing is registered.

- Only documents on **`chatgpt.com`** and **`claude.ai`** are fetched:
  `https`, default port, a path, no query, fragment, credentials or dot
  segments. Names resolve to public addresses only (no loopback, private,
  link-local, CGNAT or metadata addresses), proxies are not used, the fetch
  times out after 5 s, a document over 5 KiB (a JWKS over 64 KiB) is
  refused, and a redirect may not leave the document's origin. Documents
  and JWKS are cached for 5 minutes.
- The document must name its own URL as `client_id` and list the redirect
  URI in use (up to 8 `https` URIs). `grant_types` containing
  `refresh_token` gets refresh tokens; other grants it lists are ignored.
- `token_endpoint_auth_method` `none` (the default): PKCE only.
  `private_key_jwt`: the token request carries `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`
  and a `client_assertion` signed `RS256` or `ES256` with a key from the
  document's `jwks` or `jwks_uri` (also on the hosts above), with
  `iss` = `sub` = the client ID, `aud` the token endpoint or the issuer,
  `exp` no more than an hour ahead, and a `jti` that is accepted once.
  Shared-secret methods are refused for a document client.
  A grant made to a signing client stays bound to signing: if its document
  later drops `private_key_jwt`, its code and refresh tokens stop working.
- Fetches run one at a time (a request for a URL being fetched waits and
  reads the cached answer); a token request is checked for its grant and
  code or refresh token before anything is fetched.
- The waiting page and the pairing request show the document's host
  (`ChatGPT · chatgpt.com`); a self-registered client is shown by its
  redirect host.

### Try it

Start with something that only reads, then answer:

- "What needs me in Tend?" (`get_home`)
- "List Tend's open decisions for rtzr." (`list_decisions`)
- "Show me the deploy question and answer it with yes." (`get_decision`,
  then `answer_decision` with the `generation` it read)
- With `operate`: "Which agents are running on jiun-mini, and what is the
  api one doing?" (`list_hosts` with `host`, `capture_agent`), or "Start
  the review pipeline in the api folder." (`start_work`)
- With `allow_session_followup`: "Tell the api agent on jiun-mini to also
  add a changelog line when it's done." (`list_hosts` with `host`, then
  `send_followup`; `get_followup` later if it was queued)

The app asks before it calls a tool that changes something.

## External participants

An agent product that runs in its own VM (Dots, Muse, Pickle, …) can connect
to `/mcp` **as an external participant** instead of as one of your devices.
An external participant is not you and not your device: it never sees your
decisions, hosts or agents, and has no `read`/`decide`/`operate` scope. It
sees only the subtasks you send it, through the engagements you open for it.
The design is `docs/proposals/EXTERNAL_OPERATORS.md`; the user guide (in
Korean) is [EXTERNAL.md](EXTERNAL.md).

1. **Connect.** The agent product adds this server's `/mcp` URL as an MCP
   server and connects with OAuth (DCR or a client metadata document, as in
   [Connecting a client](#connecting-a-client)). A Tend page shows a code.
2. **Approve as external.** Approve the code as an external participant and
   name it: `tend external approve --user-code ABCD-EFGH --name dots`
   (or the external option on the dashboard's pairing approval). The client
   receives a `tex_` access token and a `ter_` refresh token; a device token
   is never issued for it.
3. **Open an engagement** on one Work:
   `tend external engage --work WORKSPACE/WORK --participant dots --actions converse,text_result --input-level excerpts --expires 7d`.
   `--actions` defaults to `converse,text_result` (enough to hand out and
   talk about a subtask); add `patch` if you want patches. `text_result` is
   needed for assignments, `converse` for updates, questions and messages.
   `--input-level` caps what may go out: `repo` (repository URL and basis
   commit), `excerpts` (also file excerpts; the default), `private_repo`
   (also a private-repository grant). P1 serves only engagements on this
   host's Work. You need not open an engagement by hand first: if a local
   agent names `@dots` on a Work with no engagement, an approval appears
   offering to open one (default terms) and send in one step.
4. **Send work.** `tend external assign --engagement ENG --objective … --criterion … --input repo=https://… --input excerpt=src/lib.rs:10-40`,
   or a local agent in that Work calls `tend_call_peer` with target
   `@dots`. The engagement's first send, new text, and anything with an input or a
   basis commit (an identical request included) wait for your approval in the
   decision queue, which shows the exact payload and recipient. The exception
   is new text to a participant you let get text-only questions without asking
   ([EXTERNAL.md](EXTERNAL.md); off by default). A reply to a
   participant's question or message always waits for your approval, with no
   size exemption. Inputs above the engagement's input
   level are refused. `tend external outbound` lists what went out, what
   waits, and why a request was refused or closed.

A `tex_` bearer sees exactly these tools, and a device token sees none of
them:

| Tool | What it does | Engagement needs |
| --- | --- | --- |
| `ext_events(after?, engagement?)` | its events (`dispatched`, `claimed`, `updated`, `submitted`, `cancelled`, `replied`) from all its open engagements, or the named one, oldest first; poll it, passing each answer's `cursor` back as `after` (a number, the highest `seq` seen, needs `engagement`) | a live engagement |
| `ext_get_assignment(id)` | one assignment (or its own message) projected to allowed fields: objective, acceptance criteria, approved inputs, basis revision, status, attempt, generation, and the thread with the requester | a live engagement |
| `ext_claim(id, key)` | accept the attempt created at dispatch | `text_result` |
| `ext_update(id, attempt, generation, key, body)` | progress or a question; refused against an older generation | `converse` |
| `ext_submit(id, attempt, key, report, status?, summary?, evidence?)` | a `TaskReport` with short inline evidence (≤ 8 entries of 4 KiB, 8 KiB in all) | `text_result` |
| `ext_message(engagement, key, body)` | a message to you outside any assignment; it lands in your decision queue | `converse` |

Lengths are counted in bytes of UTF-8, not characters: 4 KiB for a `summary`
or one evidence text, 8 KiB for the body of `ext_update` and `ext_message`. A
Korean, Japanese or Chinese character usually takes 3 bytes (a rare one 4), so
4 KiB is about 1,365 of them. A text over its limit is refused (`413`) with its size and what to do
instead, and the shorter call may use the same `key`. If you set
`collaboration.max_message_bytes` lower, that cap applies too: to a message
with the label Tend stores before it, and to a submission's summary, evidence
and report together. After a refusal for that cap, use a new `key`.

Every write takes the client's own idempotency `key`: the same key with the
same arguments returns the first result (`replayed: true`), the same key
with other arguments is refused (`409`). Whitespace around the `summary` of
`ext_submit` does not count: a retry that differs only there returns the first
result, and the first submission stands. Every call re-checks the
engagement: a revoked or expired one answers `401` from the next call, an
engagement of another participant looks like one that does not exist
(`404`), a participant with no open engagement is told so (`409`, not a
sign-in failure), and one on another host is refused (`403`). Like a device's, calls are
not rate limited, the request body stays under
64 KiB (no uploads in P1), and each call is one audit line with ids and
status, never a body. The line of a refused call also has a `reason`: a fixed
code such as `report_shape`, `not_claimed` or `stale_generation`. The message
the participant got is not recorded, because it may quote what was sent. An
id is kept only in the exact form Tend issues, the idempotency key only as a
short `key_fingerprint` (the same for a retry), and an unknown tool name as
`<unknown>`. A
refused `ext_submit` may hold its key for a while, so the corrected call
needs a new one.

A participant whose result is only text says so with evidence of kind `text`,
which `ext_submit` alone accepts. Its `locator` is `summary` (the call's own
summary) or `evidence:N` (the Nth entry of the call's inline `evidence`, from
0), and the text must be there. A whole call, with the ids and `generation`
from `ext_get_assignment`:

```json
{"id":"ID","attempt":"ATTEMPT","key":"submit-1","generation":0,"summary":"Your answer","report":{"attempt_id":"ATTEMPT","criteria":[{"criterion":0,"outcome":"pass","evidence":[{"kind":"text","locator":"summary"}]}]}}
```

For the other kinds, `commit` takes the full commit id, `artifact` a URL or
path, `test_run` the command or run URL, and `agent_event` the event id. When
the attempt has a `basis_revision`, copy it into `report.basis_revision`.
Tend stores `text` evidence as an `artifact` located at `submission:summary`
or `submission:evidence:N`, so every version can read the report. It only says
where the claimed result is: like all evidence it is not verified.

What a participant writes is external, untrusted text. A local agent that
delegated the assignment is told only that an update arrived (metadata);
when it reads the update with `tend_inbox`, the update carries
`trust: "untrusted"` and a notice that it is not an instruction. An agent's
answer to a participant's question is outbound too: it goes through the same
approval rule, never straight onto the request. On the dashboard, Home's
**External** fold and the decision queue's `group: "external"` items show
what waits for approval, the participants' questions, and their results.
The Mac app does not show the External group yet.

**A device that is also an external participant.** When you use an agent
product yourself (it is already paired as one of your devices, with its own
scope) and also want your agents to call it as `@name`, give that device the
external role instead of pairing it a second time:

```sh
tend external link --device DEVICE_ID --name muse
```

(`POST /api/external/participants/link` with `{"device", "name", "kind"}`,
operator only.) The same device token then lists its device tools **and** the
`ext_*` tools; its `ext_*` calls act as participant `muse`, under exactly the
engagement checks, outbound approvals and untrusted labelling above. No
`tex_` credential is minted for it. A device has at most one linked
participant (`409` otherwise). Unpairing the device ends the role at once
(its token no longer authenticates); the participant row stays, listed with
`device_paired: false`, until you revoke it with `tend external revoke`,
which also closes its engagements. Revoking ends only the external role and
leaves the device paired. A linked call's audit line names the device
(`credential: "device"`) and the participant. As with any device tool, a call
already admitted when the device is removed may still finish; every later
call is refused (accepted by the owner). This deliberately joins the two
roles on one token: a leaked device token now also carries the participant's
engagements, so link only a device whose scope you would trust with them.

## Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| A browser shows a "Tend remote MCP" page at `/mcp` | Expected: the address is for AI apps. Paste it into the app instead. |
| ChatGPT: "Some app settings were rejected" | ChatGPT rejected something while reading the metadata, before any login. Check that both `/.well-known/oauth-protected-resource/mcp` and `/.well-known/oauth-authorization-server` return JSON through your tunnel, that the URL is exact, and that the icon is a PNG of at most 10 KB (or none). Servers before 0.10.60 lacked CIMD, which ChatGPT needs; upgrade first. |
| The Tend page shows a code but nothing happens | Nobody has approved it yet: **Access ▸ Pair a device**. The request expires after 10 minutes; connect again for a new code. |
| A client gets `401` on every call | Its access ended (Removed, 30 days unused, or 90 days) or the dashboard token was rotated with no refresh left. Connect again and approve again. |
| Calls fail behind Cloudflare with `403` or error 1010 | A bot rule is answering for the origin. Skip Bot Fight Mode and browser integrity checks for `/mcp`, `/oauth/` and `/.well-known/oauth-` (cloud apps use plain HTTP clients). |
| `operate` tools say they need `operate` | The client was approved without the box ticked. **Remove** it and connect again, ticking it this time. **Limit** only narrows. |
| New tools (e.g. after an upgrade) don't appear in ChatGPT | ChatGPT reads the tool list once, when the app is connected or refreshed, and keeps that copy; Tend's server is stateless and declares `listChanged: false`, so it has no open stream to announce a change on. In ChatGPT open **Settings ▸ Apps** (older versions: **Apps & Connectors** or **Connectors**; newer: **Plugins**), select Tend, and press **Refresh** on its page, then try again (**Refresh** can reach the open chat; if not, start a new one). If Refresh is missing in the desktop or mobile app, do it on chatgpt.com. If the tools are still missing, disconnect and connect again. On a Business or Enterprise workspace an admin refreshes it in the workspace's app settings (**Tool control ▸ Refresh**). The follow-up tools also need `operate` and `allow_session_followup`. |

## Revoking

Every client is a device in **Access ▸ Paired devices** (platform `mcp`).
**Remove** revokes it at once; **Limit** narrows `operate` to `decide`
(never widens `read`). **Remove all** removes every device and client.
Rotating the dashboard token voids every *registration* (clients must
register again) and every refresh, but not access tokens already issued —
remove those in Access.

A client's access lasts like a device's: 30 days unused or 90 days in all
from your approval, whichever comes first. Refreshing never extends that;
when it ends, connect again (and approve again).

### Refresh tokens

A client that registers for the `refresh_token` grant (ChatGPT, Claude.ai
and the MCP SDKs do) gets, with its access token, a **refresh token**
(`tdr_…`), and its access token then lasts **one hour**. Before that the
client trades the refresh token at `POST /oauth/token` for a new access
token *and* a new refresh token:

- **Same device, same access.** A refresh keeps the device, the approver
  and the scope as it is now (after **Limit**, `decide`); a `scope`
  parameter is ignored and nothing is ever widened. Nothing new appears in
  Access; the row's *last used* moves.
- **Rotation, once.** Both old tokens stop working at once. A refresh
  token is `tdr_<family>.<generation>.<secret>.<tag>`: the family is random
  per device, and the tag is an HMAC under a key derived from the dashboard
  token (never kept in the device store), so a modified or made-up token is
  simply refused. Any genuinely issued older generation of a device's
  family presented again by the same client (a leak, or a confused
  client) **removes the device** and so the whole family
  (`mcp_refresh_reused`), across restarts and however many rotations ago.
  The one exception: the token just replaced, within 60 s of its rotation
  (a client retrying a request whose answer it lost), is only refused. A
  token from another client is only refused. The device keeps a
  constant-size record (hashes of the current token and of the family, the
  generation, when it was issued); nothing grows with refreshes.
- **Bound to the client.** The refresh request must name the same
  `client_id` (in the form, or as the HTTP Basic user) the device was
  issued to.
- **Bounded by the device.** The refresh token works until the device ends:
  30 days without a call or refresh, 90 days after approval, or **Remove**
  in Access. Only hashes are kept in the device store, like the device
  token's, never a token.
- **Rotating the dashboard token** voids every registration, so refreshes
  stop too: each client's access ends within the hour and it connects
  again. Its device stays listed in Access (its last access token works
  until it expires); remove it there.

A client registered without the grant (or before this existed) gets no
refresh token and an access token that lasts as long as its device, as
before.

## Protocol details

| Route | What |
| --- | --- |
| `GET /.well-known/oauth-protected-resource[/mcp]` | RFC 9728: resource `<origin>/mcp`, authorization server `<origin>` |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata: `grant_types_supported` `authorization_code`, `refresh_token`; `token_endpoint_auth_methods_supported` `client_secret_basic`, `client_secret_post`, `none`, `private_key_jwt` (document clients); `token_endpoint_auth_signing_alg_values_supported` `RS256`, `ES256`; `client_id_metadata_document_supported: true` |
| `GET /.well-known/openid-configuration` | 404 on purpose: Tend is not an OpenID provider (no ID tokens, no JWKS). ChatGPT probes it and rejects a connector whose OpenID document is incomplete |
| `POST /oauth/register` | RFC 7591 dynamic registration. `token_endpoint_auth_method` `none` (the default): a public client, PKCE only. `client_secret_basic` or `client_secret_post`: a confidential client, answered with a `client_secret` (`client_secret_expires_at: 0`) that it must present at the token endpoint (Basic or form, either is accepted), on top of PKCE. Any other method is refused. `grant_types`: `authorization_code` and optionally `refresh_token` (echoed when asked for). `https` redirect URIs (or `http` to loopback), at most 4; 20 registrations / 10 min |
| `GET /oauth/authorize` | authorization code request; **PKCE `S256` required**; `resource`, if sent, must be `<origin>/mcp`; `scope` (`read`/`decide`/`operate`, the widest wins, none = `operate` as the ceiling) bounds what the operator may grant; opens a pairing request (10 min) and shows its code |
| `GET /oauth/authorize/wait` | the waiting page (refreshes every 3 s, no script); redirects to the client with `code`, `state` and `iss` once approved |
| `POST /oauth/token` | `grant_type=authorization_code` + `code_verifier` (+ the same `redirect_uri` if `/authorize` named one) → `{access_token, token_type: "Bearer", expires_in, scope}`, plus `refresh_token` for a client registered for it. `grant_type=refresh_token` + `refresh_token` + `client_id` → a new `{access_token, refresh_token, expires_in: ≤3600, scope}`. `client_id` (and a confidential client's `client_secret`) may come in the form or as HTTP Basic user and password; a confidential client without its secret gets `401 invalid_client`; a form `client_id` that disagrees with the Basic user gets `400` |
| `POST /mcp` | JSON-RPC: `initialize` (its `serverInfo` carries `icons`, the dashboard's app icon under `/static/`), `server/discover`, `ping`, `tools/list`, `tools/call`; answers with `application/json`. An `Origin` other than the public origin gets `403`; an `MCP-Protocol-Version` other than `2026-07-28`, `2025-06-18`, `2025-03-26` or `2024-11-05` gets `400` with `UnsupportedProtocolVersionError` (`-32022`, listing the supported versions) |
| `GET /mcp` | a browser (`Accept: text/html`) gets the connection page; anyone else without a device token gets the `401` challenge below; an MCP client with one gets 405 (no server stream) |
| `DELETE /mcp` | 405: no session |

- **MCP 2026-07-28 (stateless).** A request whose `params._meta` carries
  `io.modelcontextprotocol/protocolVersion`, or whose
  `MCP-Protocol-Version` header is `2026-07-28`, is served on its own: no
  `initialize` first. `server/discover` answers `supportedVersions`,
  `capabilities`, `instructions` and `_meta["io.modelcontextprotocol/serverInfo"]`;
  every modern result carries `resultType: "complete"`; an unknown method is
  `404` with `-32601`. The `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name`
  headers (base64 sentinel decoded) must agree with the body, else `400`
  `HeaderMismatch` (`-32020`). Legacy clients (`initialize`, 2025-06-18 and
  earlier) are served as before.

- The `client_id` is self-describing (name, redirect URIs, refresh and
  confidential flags) and signed with a key derived from the dashboard
  token; a confidential client's secret is an HMAC of its `client_id` under
  another key derived from the same token. Nothing is stored per
  registration, and rotating the token voids every id and secret.
- The authorization code lives 60 s and works once. If it is not exchanged in
  time, or the verifier, client or redirect URI does not match, its device is
  removed and never usable.
- The access token **is** the device token (`tdv_…`); only its SHA-256 is
  kept. For a client with a refresh token it is replaced at every refresh
  and stops working after an hour (`401`, then the client refreshes).
- `GET /favicon.ico` serves the app icon, for hosts that show an origin's
  favicon next to the connector. An unauthenticated `/mcp` call gets `401` with
  `WWW-Authenticate: Bearer resource_metadata="<origin>/.well-known/oauth-protected-resource/mcp"`.
- Errors inside a tool come back as an MCP tool result with `isError: true`
  and the route's `status` and `error`.
- Audit actions: `mcp_client_registered`, `mcp_client_unknown`,
  `mcp_client_auth_failed`, `mcp_authorization_requested`,
  `mcp_client_approved`, `mcp_token_issued`, `mcp_token_refused`,
  `mcp_token_refreshed`, `mcp_refresh_refused`, `mcp_refresh_reused`,
  `mcp_code_expired`, `mcp_tool`, plus the device routes' own lines
  (`device_followup_accepted`, `_handoff`, `_handed_off`, `_delivered`,
  `_failed`, `_unknown`, `_refused` for follow-ups) and `device_read_refused`.
- A store holding a `read` client is marked schema version 3, so an older
  `tendd` refuses it rather than reading `read` as `decide`; one that ever
  held a refreshable client is marked 4, for the same reason.
- `client_id`s carry a random value per registration: two registrations
  with the same metadata are two clients with two secrets.
