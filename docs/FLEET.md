# Tend Fleet

Tend Fleet is the physical-host control plane above the existing
session/window/pane model:

```text
local tendd
  FleetManager
    ├─ in-process      ─ host local ─ session ─ window ─ pane (agent)
    ├─ SSH stdio relay ─ host dev ─ session ─ window ─ pane (agent)
    ├─ SSH stdio relay ─ host gpu ─ session ─ window ─ pane (agent)
    └─ per-host cache  ─ host prod ─ last known snapshot while offline
```

The controller is always published as the first, in-process `local` host.
Each configured remote host gets one independent, persistent OpenSSH process. The
remote command is `tend relay --stdio`, which talks only to that user's local
owner-only tendd Unix socket. Fleet does not expose a remote TCP port, forward
an agent socket, or copy terminal contents continuously.

This is distinct from Tend's historical “pane host” terminology. A Fleet host
is a physical node. tmux, cmux, rmux, herdr, and zellij remain backend kinds inside
that node.

## Human attention across clients

An agent can explicitly request a required decision with
`tend msg attention "Approve staging deployment?" --action approval`, or call
`tend_request_attention` with `body` and `action` (`approval`, `choice`, or
`information`). Retain the request ID and wait with `tend_wait_reply`; reuse a
UUID `dispatch_id` for retries. Read the response body: completion is not consent.

The source host stores the durable request and response. Each connected Mac
aggregates operator requests from all its Fleet hosts into Attention and Inbox,
posts a local macOS notification, and keeps a Dock badge until answered. Another
Mac reading that source sees the same resolution. Notification deduplication is
per device; dismissing or reading a notification never answers a request.

Register the other machines in Fleet on **each** Mac you use; `local` is included
automatically. Registration is not bidirectional or an automatic mesh. Read-only
hosts can be viewed; replying needs a control connection. Keep the app, CLI,
daemon and relay on the same version with this feature, enable collaboration,
and refresh agents' MCP connections. Existing `msg send human --human-action`
requests work too. A disconnected host retains its last known messages; initial
reads and replies require that source to be reachable.

## Prerequisites

- Install the same Tend version on the controller and every remote host.
- Run tendd for the same Unix user on every remote host.
- Configure and test non-interactive OpenSSH authentication and host-key trust.
- Put users, ports, keys, ProxyJump, and other SSH policy in `~/.ssh/config`.

For example:

```sshconfig
Host tend-devbox
  HostName devbox.example.com
  User june
  IdentityFile ~/.ssh/id_ed25519
  IdentitiesOnly yes
```

Then verify the transport before adding it:

```bash
ssh -T -o BatchMode=yes tend-devbox tend relay --stdio
```

The command emits one JSON hello frame and waits for requests; `Ctrl-C` is
expected for this manual probe.

## Inventory and metadata

No setup is required for the controller node:

```bash
tend fleet status
tend fleet host show local
tend fleet host doctor local
tend fleet host label local environment=development
tend fleet host annotate local tend.dev/owner=platform
```

`local` has the same stable NodeId and topology shape as a remote node, but it
does not use SSH and is always connected in control mode. It cannot be added,
removed, disabled, or disconnected. User metadata is stored under
`[fleet.local]`. tendd owns the truthful `tend.io/local`,
`tend.io/transport`, and `kubernetes.io/{hostname,os,arch}` labels; selectors
may use them, but user configuration cannot override them.

Register hosts through the CLI so Tend validates and atomically updates the
TOML inventory:

```bash
tend fleet host add dev tend-devbox \
  --label environment=development \
  --label region=icn \
  --annotation tend.dev/owner=platform \
  --mode observe

tend fleet host doctor dev
tend fleet host list
tend fleet host show dev
```

The first remote-host command enables outbound SSH Fleet connections. The
local node remains available when `[fleet] enabled = false`. Host mutations
ask tendd to restart itself so the connection set and authorization policy are reloaded together.
If the daemon cannot be reached, the config edit remains valid and the CLI
prints a reminder to restart it manually.

Labels follow Kubernetes key/value rules and are meant for selection:

```bash
tend fleet host label dev tier=worker accelerator=gpu
tend fleet host label dev tier=worker --overwrite
tend fleet host label dev accelerator-              # remove
tend fleet host tag dev region=icn                   # visible alias of label
```

Annotation keys use the same namespaced key rules but their values may hold
descriptive text or URLs:

```bash
tend fleet host annotate dev tend.dev/runbook=https://example.invalid/dev
```

The controller alias is human-friendly configuration identity. The relay also
creates `$XDG_DATA_HOME/tend/host-id` as an owner-only stable UUID. Rename an
SSH alias, hostname, or inventory alias without changing node identity. Tend
refuses two live aliases that report the same node UUID, preventing accidental
double control of one machine.

Supported selector requirements are:

- `environment=production` and `environment==production`
- `environment!=production`
- `region in (icn,nrt)` and `region notin (iad,sfo)`
- `accelerator` (key exists) and `!accelerator` (key does not exist)
- comma-separated AND, such as `environment=production,region in (icn,nrt)`

## Access policy and connection policy

Every host has two independent policies:

The local node is always connected and always uses `control`; these settings
apply to remote inventory entries:

- `mode = "observe"` allows snapshots and on-demand captures but rejects
  prompt delivery. This is the default.
- `mode = "control"` additionally permits exact-pane prompt delivery.
  With a current relay, the dashboard's operator and paired devices with
  `operate` can also Retry or Discard a failed start. The owning daemon
  records the choice for that start attempt and supplies its receipt.
- `connect = "auto"` keeps a relay connected with bounded exponential
  reconnect backoff.
- `connect = "on_demand"` remains disconnected until `tend fleet connect`.

Use `tend fleet host disable` to keep metadata but suppress all connections, and
`tend fleet host enable` to restore it.

## Operating the fleet

```bash
tend fleet status
tend fleet status -l 'environment=production,region in (icn,nrt)'
tend fleet status -o wide
tend fleet status -L environment,region
tend fleet status --show-labels
tend fleet status -o json                 # `--json` remains compatible
tend fleet watch
tend watch --fleet --selector 'accelerator=gpu'

tend fleet panes local
tend fleet capture local '%12'
tend fleet send local '%12' 'Please summarize the current result.'
tend fleet attach local '%12'

tend fleet connect dev
tend fleet disconnect dev
tend fleet refresh dev
tend fleet panes dev
tend fleet capture dev '%12'
tend fleet send dev '%12' 'Please summarize the current result.'
tend fleet attach dev '%12'
```

A bare pane id or `session/window/pane` path is accepted only when unique
across all backend endpoints on that physical host. If even the display path
is ambiguous, `tend fleet panes HOST --json` prints the complete `PaneKey` JSON
accepted by capture/send/attach and MCP tools. Internally, every command carries
the complete node/backend/session/window/pane identity, and the relay verifies
that identity again against a fresh pane list before a control action.
The local adapter performs the same exact-key verification in process; local
attach jumps directly without opening an SSH TTY.

The default fleet status table is compact. Use `-L` for selected
Kubernetes-style label columns, `--show-labels` for the complete label map,
`-o wide` for host/version/latency details as space permits, or `-o json`
for the machine interface.

`tend fleet status` and `tend status` show the fleet’s **Your turn** count
from the daemon. It matches Home, deduplicates decisions seen through
several relays, and adds `+` when coverage is partial. Host selection
narrows the table. `ATTN` shows each host's share of the fleet count.
Older daemons report per-host queue counts.

Use `--coverage` to check whether each host's decision queue was read in full.

```sh
tend fleet status --coverage --expect-host june-mba --json
```

`--coverage` cannot be combined with `--why`, `--expand-turn`, `--show-labels`
or `-L`. `--expect-host` requires `--coverage`, is repeatable, and always lists
that alias, even when the selector leaves it out. A host absent from the Fleet snapshot appears with
`missing: true` and `snapshot: null`. The flag never connects to the host.

Read `decisions.coverage` for each host, and `decisions.reason` for the cause.

| Value | Meaning |
|---|---|
| `complete` | The queue was read in full, including cards from external participants. |
| `partial` | Some or all of it was not read: it was truncated, a read failed or a kind is missing. |
| `unavailable` | The host is not connected, or nothing was read. |
| `unknown` | Tend cannot tell, for example when the host is missing or tendd is older. |

Decisions may be waiting on any host that is not `complete`. The top-level
`your_turn_coverage` describes the whole board, not only the listed hosts.
`snapshot.last_seen_at` is the last contact time in the Fleet snapshot. A
recent time, or an `online` state, does not show that the queue was read.

The command exits successfully even when coverage is incomplete, so scripts
must check these fields. The output has no decision counts, titles or bodies.
It does include host aliases, connection states and times, so review it before
sharing.

When a host's queue is cut, Home on the web dashboard offers **Show up to N per
host**. It raises the limit from 100 to at most 500 items per host. A queue that
is still cut at 500 stays marked as incomplete.

Your turn groups cards by project and host. Expand a group in Home or use
`tend fleet status --expand-turn` to see each card's `ID@REVISION` and title.
`tend status --expand-turn` shows the local groups. `tend status --json`
lists `id`, `revision` and `title` in `your_turn_cards` for local operators.
Add `--expand-turn` to JSON status to require access to card details. Collapsed CLI groups report how many items have an
approval, an error, or a deadline.

Use **Triage group…** in Home to select cards. The terminal accepts a list
of `ID@REVISION` selections or a project and host. A stale selection reports
`changed since shown`. Plain IDs and project-and-host selections use current
revisions and print a warning. Each submitted card gets a receipt.

```sh
tend review triage waiting CARD_ID_1@REVISION_1 CARD_ID_2@REVISION_2 --recheck 2026-12-10T09:00:00Z
tend review triage snooze-project --host build --project release
tend fleet status --why
```

Outside waits appear under **Waiting on you**. Project snoozes appear under
**Later**. A new, updated, or removed Your turn or FYI card on any host
wakes that project's snoozes. Filing a result for review adds a Your turn card.
Changes to queued or scheduled work also wake the project. An agent can send
heartbeats, use tools, and finish an ordinary turn while the project stays snoozed.
Returning cards show the reason. Both actions expire by the earlier of the
card's deadline and 30 days.

**Dismiss seen** folds the Older and Unknown rows you have already looked at.
It is one step, from `tend status --dismiss-seen` or the **Dismiss seen**
button under Home's Older fold on the Mac and the dashboard. Nothing is
answered, closed or withdrawn. Each row is bound to the revision you saw:

- an Older card to its generation and body;
- an Unknown agent (Working, but no longer vouched for) to its last activity
  and state.

New activity gives a new revision, so the row comes back on its own. Every row
gets a receipt: `dismissed`, or `kept` with a reason (for example `changed
since shown`). The command also prints a batch ID.
`tend status --undo-dismiss BATCH` brings back the rows that batch still hides.
A row that already changed is reported as `kept` (already showing).
`tend status` counts folded rows as `Dismissed (N)`. It offers the command
while Older or Unknown rows show. The marks belong to the operator and are
kept in the daemon's Later store. The Mac and dashboard buttons cover the
Older cards on screen. Unknown agents are this host's and are dismissed from
the terminal.

```sh
tend status --dismiss-seen          # receipts, then: Undo: tend status --undo-dismiss 3f9c0a1b2d4e
tend status --undo-dismiss 3f9c0a1b2d4e
```

When the selector contains only the controller's `local` node, Fleet watch
delegates to the full native `tend watch` surface. There is no redundant host
row, and all existing inspectors, tree/swarm modes, collaboration/mailbox,
ask, previews, command palette, message-skill editing, and configuration
persistence remain available. Once a second physical node is visible, the
host level becomes meaningful and the central Fleet hierarchy is shown.

The multi-node Fleet TUI uses the same focused navigation conventions:

- `j`/`k` and Arrow Up/Down move between siblings in focus mode. A singleton
  session/window/pane chain automatically bubbles to the nearest parent with
  siblings, so it never traps the cursor. In always/manual expansion they move
  through visible rows.
- Uppercase `J`/`K` jumps directly between actionable panes across the Fleet.
- `h`/`l` or Left/Right collapses/descends. Space toggles a parent, or marks an
  exact live-agent pane for a broadcast when the cursor is on a pane row.
- `/` filters, `Alt-a` toggles attention-only, `a` opens Ask, `A` opens Ask
  history, `r` refreshes, and `c` connects or disconnects a remote host
  (`local` reports that it is always connected).
- `o`/`p` captures the selected pane. `m` works on a session, window, or pane;
  parent nodes resolve to the lowest-index pane that owns a live agent, while
  an exact pane stays exact. With marks set across local or remote hosts, `m`
  freezes the marked set and sends one ordinary request to each recipient in
  sequence. Observe-only and collaboration-incompatible remote hosts are
  shown as **will be refused** without being called. Delivered recipients are
  unmarked; failed or refused recipients stay marked. `Tab` cycles the durable
  request kind, `Ctrl-E` cycles read-only/execute/just-send, and `/` opens the
  shared message-skill palette. In that palette, `F2`/`Ctrl-A` registers a
  skill and Delete/`Ctrl-D` removes the selected skill. `M` (or `b`) opens that
  pane's mailbox, where `i` claims queued requests and `e` replies. These
  operations use the selected physical host's local tendd over the existing
  SSH relay.
  Each mailbox tab returns its 32 newest requests to keep the interactive
  response bounded; the node remains the durable source of truth.
- Enter attaches directly on `local` or through a separate remote SSH TTY,
  and `?` shows help. `tend init` binds `prefix+s` to local watch and
  `prefix+S` to Fleet watch.
- `--view`, `--layout tree|swarm|work`, `--sort`, and `--theme` use the same values
  as native watch. `focus` expansion follows the selected view depth,
  `manual` changes only through structural keys, and global `J`/`K` jumps
  reveal only the target's ancestors.
- Shift+P shows or hides agents without panes. `--include-paneless` starts with
  them shown. These rows have inspectors, and pane actions are unavailable.

Session inspectors roll up their windows and panes. A selected window fetches
its panes on demand and renders their actual tmux split geometry. Captures are
rate-limited and never performed for collapsed or unselected windows.

## Health and consistency

Host state is one of `disabled`, `connecting`, `online`, `degraded`, `offline`,
`auth_failed`, or `version_skew`. The last good snapshot remains visible while
a host is offline. A successful new handshake clears stale remote identity
before accepting the new snapshot.

Relay snapshots and transitions carry monotonic revisions. A gap marks the
host degraded and triggers reconciliation; a lost subscription reconnects the
relay. Keepalives detect a silent transport, while each host's state machine,
backoff, and task remain independent so one slow host cannot stall the fleet.
`max_parallel_connects` caps simultaneous SSH handshakes.

Durable mailbox changes are propagated as an optional, content-free revision
on the existing relay keepalive frame. The controller publishes that revision
as a host-scoped Fleet invalidation; request bodies remain on the owning node
and are fetched through the normal operator mailbox route. Ordinary liveness
keepalives update controller timestamps silently and do not invalidate UI
snapshots. Periodic authoritative scans likewise publish only when agent,
pane, session, or backend payloads actually differ.

The central TUI subscribes to compact, selector-scoped Fleet cache
invalidations and coalesces bursts before fetching one coherent filtered
snapshot. The server installs the stream before acknowledging it and the
client then performs a fresh snapshot, closing the startup race. Refreshes are
coalesced for 75 ms and capped at four snapshots per second. With a current
daemon it performs a slow 15-second reconciliation poll; an older daemon that
does not advertise `fleet_subscribe` falls back to one-second polling. A daemon
with `fleet_host_revisions_v1` stamps every published host change with a
`content_revision` (one counter per daemon, seeded with its start time, so it
keeps rising across restarts); `fleet_snapshot` accepts a `hosts` list and
returns `fleet_revisions`, each host's stamp read under the same lock as the
snapshot. A client holding a host at an equal or newer stamp skips the
update; otherwise it reads just that host. Silent bookkeeping (timestamps,
latency) never moves a stamp; a silent change of state or error is published. Idle
frames redraw at most once per second, while input and state changes repaint
immediately.

The local adapter consumes Store transitions directly and refreshes backend
topology at `refresh_secs`; backend scans run on blocking workers rather than
the async IPC executor. It maintains its own revisioned Fleet snapshot, so
selectors and UI rendering never clone or rewrite the authoritative local
Store.

The central cache stores agent/topology metadata only. Pane captures are
bounded, sanitized for terminal control sequences, and requested only when a
consumer selects them. Window capture parallelism and payload sizes are also
bounded. Prompt text is sent over stdin, never interpolated into a remote shell
command, and is not included in manager audit logs.

Decision queue reads (Home, `/api/decisions`, push, the app) are shared
rather than repeated. For a remote host, the manager answers a page from the last
read of it over the connection (`if_unchanged` token, in-flight joins, and the
reuse window). Any mailbox revision, agent transition, changed snapshot, or
write command on that host ends that reuse. A page that holds the whole queue,
with nothing cut and every source read, also answers any other page that it
fits. When the queue is short, the limit-100 and limit-500 polls share one read.
A page that was cut answers only its own limit. On the local host, reads that
queue up behind each other share one daemon read per page under the same rule.
Every read they share starts after all of them asked. A command queued between
reads keeps them apart, so a read never misses a write that was queued ahead of it.

The reuse window is 10 s. It grows to 20 s and then 30 s, the maximum, as
successive reads find the same queue, but only when all of these hold:

- The relay's `hello` lists both `mailbox_watch` and `fleet_decision_events_v1`.
  With the second, review changes arrive as mailbox revisions too.
- The page is complete, and every item is a review, an FYI without a deadline
  or recheck time, or an eligible question (below).
- The relay was heard from in the last 15 s. Otherwise the 10 s limit applies
  until it is heard again.

A question is eligible while its asker is live: a snapshot from the last 5
minutes shows that session, not stopped. A page with a question also has a
cooldown. Its window grows only after every read for 60 s has found the same
queue with every asker live. One read without that evidence restarts the 60 s.

These keep the whole page at 10 s, because they can change without a signal:
waiting agents, unanswerable items, people's assignments, a question or FYI with
a deadline or recheck time, and questions from tendd itself or an external participant. So
does a host too old to say whether an item is a question or an FYI. On a busy
host, agent transitions and snapshot changes often end reuse before the window
can grow.

Any sign of change listed above still ends reuse at once and starts the window
over at 10 s. No version has to match: a relay adds `fleet_decision_events_v1`
only while it holds its daemon's `decision_subscribe` stream, and with an older
relay or daemon the window stays at 10 s. If that stream drops, the relay asks
for a resync and the controller negotiates again on a new connection.

The relay passes the `if_unchanged` token on to its own daemon, which still
reads the queue fresh under the operator's scope and leaves it out of the IPC
reply only when its token is exactly the one sent. A daemon without this
answers in full, and the relay compares the token itself.

Within that read, the daemon keeps the longest recent page of open reviews in
memory. While its review database is unchanged, that page answers every limit
up to its own, or any limit if it holds all open reviews. So polls at limits
100 and 500 do not decode the same reviews twice. Any write to the database
drops the page, and a page over 8 MiB is not kept. Only reviews are reused this
way; the rest of the queue is still read each time.

A relay's `decision_queue` read also sends an optional `relay` hint, which the
daemon records only as `decision_relay: true` on that read's audit line. The
CLI declares it itself and nothing verifies it: it grants nothing, is not
Fleet attribution (`via_fleet`), and changes no reply. An absent flag (older
relay or daemon, or any other caller) means unknown, not a local caller.

The dashboard's push sender is the one unattended reader. Each of its reads
asks every host for the alert page (limit 500) and the badge's board page
(limit 100), so at a fixed 15 s a quiet day costs 5,760 reads of each page
per host, even when only a few new requests arrive. The sender now backs off
while it is idle. A read counts as quiet when every host was read in
full, it saw the same queue, badges and registrations as the read before,
nothing was sent, and nothing is owed: no alert pending, no badge
unaccepted, and no APNs back-off running. Each quiet read in a row doubles the wait
(15 s, 30 s, 60 s), and the wait never goes past 60 s. A quiet day drops to
about 1,440 reads of each page. Any other read goes straight back to 15 s:
a change, a send, an unreadable or partial host, or a new registration. So
do these change signals:
a local agent starting or stopping a wait, erring or going idle; a local
mailbox change; and a Fleet update that carries a mailbox revision, a
resync, a host state change, or a change in which agents wait. A
signal brings the next read to at most 15 s after the last one began, never
sooner. The sender never reads more often than it did at the fixed 15 s.
Changes that send no signal reach a phone within 60 s instead of 15 s. These
include a review filed on this host, or on a remote host whose relay does not
advertise `fleet_decision_events_v1`, and a pane title or a working agent's
progress, which change a host's snapshot but not Your turn.
Before it counts badges, each read evaluates snoozes on the operator's own
board, as device Home does. Building that board reads every host's queue again,
so it is skipped when the operator has no mark an evaluation reads (no waiting
snooze, no Later or Dismiss seen card mark): that evaluation would write
nothing. Otherwise it reuses the 100-card board the operator's own Home read
built within the reuse window, or builds one. The sender
evaluates once per operator, not once per device scope. If one operator has
both an operate device and a decide-only device, the read evaluates snoozes
once and then builds each scope's view. Every view comes after every wake is
saved, so neither badge misses a woken snooze. The evaluation never stands in
for the alert page (limit 500).

The push layer itself does not reuse the alert page (limit 500) as the badge's
page. The manager reuse above already covers that, and only where it is provably
equivalent. The alert read and the badge board's device read both leave
external cards out, so they ask for the same filter. When the alert page holds
the whole queue (nothing cut and every source read) and fits in 100 rows, it
answers the board's read. That holds only for the same host's connection, within
the same reuse window, and only until a mailbox revision, agent transition,
snapshot change or write. A cut page or a partial host means a fresh read at
100. The board's operator reads (the ordinary-only and external-only pages)
ask for a different filter, so they are never answered from the alert page. An
older relay without the decision-queue capability is read from its mailbox on
every read: nothing is shared, and nothing is missed.

Interactive reads (Home, `/api/decisions`, the apps) are not paced and keep
the reuse rules above. Neither are failures: an unreadable host is read
again every 15 s.

Mutating requests are never retried automatically. A result distinguishes text
delivery from Enter submission so callers do not duplicate a prompt after a
partial acknowledgement.

## Other interfaces

`tend mcp` exposes `tend_fleet_status`, `tend_fleet_capture`,
`tend_fleet_send_prompt`, and the durable collaboration pair
`tend_fleet_call_peer` / `tend_fleet_wait_reply`. Control tools require an
explicit host and pane and never auto-select or create a remote agent. Remote
hosts recheck observe/control mode on every command, while `local` is
owner-socket control. When a call's bounded wait expires, pass its exact
`pane_key` and `request_id` to the wait tool. The structured request and reply
stay on the selected physical node, so no terminal-capture polling is needed.

When the web dashboard is enabled, its authenticated read surface includes
`GET /api/fleet?selector=...`. PAT-gated control is available at
`POST /api/fleet/{host}/command` with a serialized `FleetOperation`; dashboard
`auth = "none"` still disables all writes.

Durable collaboration data remains owned by each physical node. Fleet watch
does not copy it into a central database: `m`, `M`, claim, and reply commands
are routed to the selected node's tendd over the authenticated SSH stdio relay.
The `collaboration` capability gates these commands, and `collaboration_get`
separately gates exact reply retrieval. Mixed-version nodes therefore fail
with an upgrade instruction instead of silently degrading durable requests
into keystrokes.

## Security checklist

- Keep the controller dashboard loopback-only unless its documented PAT and
  public-bind controls are intentional.
- Prefer OpenSSH `Host` aliases and review `known_hosts`; Fleet uses
  `BatchMode=yes` and never disables host-key checking.
- Fleet forces `ClearAllForwardings=yes` and does not request agent forwarding.
- Fleet uses a shared OpenSSH connection (`ControlPath`) that is already open,
  but never starts one. When the shared connection does not answer within
  `connect_timeout_secs`, the next attempt opens a connection of its own.
- Start new hosts in observe mode, then promote only the hosts that need
  control with `tend fleet host add ... --mode control --overwrite`.
- Treat access to the controller's tendd socket, config file, and SSH keys as
  shell-equivalent authority.
- Use labels for selection, not secrets. Annotations are displayed in the
  inspector and must not contain credentials either.

See [CONFIGURATION.md](CONFIGURATION.md) for every setting and
[MULTI_HOST.md](MULTI_HOST.md) for local multi-backend observation.

### Paired devices as the owner on every host

A follow-up a paired device (iOS, Tend Chat, a remote MCP client) sends
through this dashboard reaches an agent on another Fleet host as the owner's
own verified command once that host trusts this dashboard as its **hub**:

```sh
tend fleet hub-key                 # on the hub: prints the line below
# on each host, yourself, in a terminal no agent watches (on a Mac, not over SSH):
cat "$HOME/Library/Application Support/tend/trust-hub-code"   # macOS; Linux: ~/.local/share/tend/
tend fleet trust-hub add <node-id> <public-key> --label <hub>  # type that code
tend fleet trust-hub list | remove <node-id>
```

`trust-hub` talks to the host's own tendd, so it works on a host with no
dashboard. A change needs the host's **one-time enrolment code**, which tendd
keeps in an owner-only file and never returns through any Tend surface; the
CLI asks for it on the terminal without echoing it, and tendd replaces it after
every change. tendd also refuses the request from a
process under an agent and, on macOS, from an SSH session: an agent, on another
host or through `ssh -tt localhost`, looks the same there as you do. Use a
terminal on that Mac, or `--dashboard`. That check catches an agent acting for
you in passing; it is no security boundary. A command detached from its parent
(`nohup … &`, a new `tmux` window) reads as yours, over SSH too, and then only
the code is in its way, which any program running as you can read. Changing a
trusted hub's key needs `--replace`.
`--dashboard` keeps the older route through the host's dashboard, authorized
by the dashboard token typed on the terminal (the CLI checks for a key change
first, because a dashboard older than this change replaces a key without
`--replace`). The hub signs
each follow-up for one host, session and text; the host's daemon verifies it
and the agent sees `from the owner via paired device … verified on this
host`, with an `owner_command` record on the request. Hosts that do not trust
the hub keep receiving follow-ups unverified, as before; the follow-up's
`provenance` says which.

The same trust lets a paired device with **operate** access approve or
decline an approval card held by another control host: the hub signs the
decision for that card, generation and submission key, and the host records
it as the device's own decision with a verified operator approval. Only an
explicit approve/decline counts (a plain answer to an approval card is
refused), and an answer given at the host first wins. Devices with `decide`
or `read` scope, observe-only hosts, and hosts that are older or do not
trust the hub keep the refusal, with what to do instead. See
[design/paired-device-provenance.md](design/paired-device-provenance.md) for
the protocol and its residual same-user risk.

It also lets the dashboard mark an FYI **seen**, or set one question to **wait
outside Tend**, on a Mac host. Such a host cannot tell a person from an agent
behind a Fleet connection and refuses the unsigned request; a trusted hub signs
who it authenticated, for that one card. Older cleanup, setting several cards
aside at once, and the same actions from the Mac app or the CLI are not signed.
See [design/fleet-person-cleanup.md](design/fleet-person-cleanup.md).

### Event-driven replies and progress

Fleet reply waits share a controller-side subscription per exact host/pane/request.
`mailbox_watch` hosts reconcile on mailbox changes and reconnection rather than
polling every 500 ms; older hosts use capped exponential backoff. Independent
waiters retain their deadlines and release the worker when none remain.
Use `tend_fleet_update_request` for consolidated guidance and `tend_update_request`
for progress on that same durable request. `tend_fleet_wait_reply(after_update=0)`
can return progress before terminal completion. See [MCP.md](MCP.md) for sequence,
retention, authority and compatibility contracts.

The sender can take a request back with `tend_update_request(action=cancel)` or
`tend msg cancel ID --host HOST`. The host that holds it decides, under the same
lock as a claim: it must still be unread, and come from the same node and the
same agent session. `duplicate_of` also ends a request that was typed into an
idle session which has not moved since, with an empty prompt; a tendd restart
in between refuses it. A message sent from `tend fleet watch` records no source
node and cannot be cancelled across hosts. Reading an inbox
listing without claiming leaves no trace, so it does not count as read. The host's relay must
advertise `fleet_sender_cancel_v1`; otherwise nothing is sent. Repeating a cancel
whose answer was lost is safe.

## Work placement and personalized execution paths

See [Fleet Work dispatch](FLEET_ORCHESTRATION.md) for coordinator routing,
selector-based placement, configurable workspace paths, and durable dispatch.

## Preview and synchronize automation settings

```sh
tend fleet sync --from devbox --to local,mac-pro,mac-mini --diff
tend fleet sync --from devbox --to local,mac-pro,mac-mini --apply
```

To share more than automation, or between hosts that are not in a Fleet, use
[`tend config export` / `apply`](CONFIGURATION.md#sharing-settings-between-hosts),
which carries every portable category through a file.

`local` and `localhost` mean the controller's daemon. The default is a preview;
`--diff` makes that intent explicit. Only automation is supported initially
(`--section automation`). Rules are merged by name, source names replace matching
rules, and target-only rules remain. The source engine's enabled switch is copied;
each target's pause stays local. Execution history, firing counters, Fleet SSH
settings, credentials, and other config sections are never synchronized. The diff
shows only changed rules and the engine switch, without unrelated configuration.

All targets must be registered and enabled. Preview reads work in observe mode;
apply requires control mode. All remote targets of `--apply` need a CLI version with
`fleet sync` support; reads use the existing `config show --json` endpoint. SSH
uses the configured binary and optional daemon socket, trusted host keys, and
noninteractive authentication. No SSH configuration is created automatically.

Apply reads and validates all targets first, then writes each independently. It
backs up the previous config with private permissions, rejects a concurrent edit,
and verifies daemon restart before reporting success. If a later host fails,
already-applied hosts stay applied; inspect the error and preview again. An SSH
timeout during apply has an uncertain outcome, so inspect that target before
retrying. Running sync again with identical settings makes no writes or restarts unless
a previous sync saved its config but did not finish reloading. That incomplete
reload is recorded privately beside the config and recovered by the next
`--apply`, even when the file already matches. Concurrent applies on one config
are excluded by a file lock. A later unrelated config edit causes a recovery
conflict instead of being overwritten. Daemons must report absolute config
paths; upgrade an older daemon started with a relative `--config` path, or
restart it with an absolute path.
