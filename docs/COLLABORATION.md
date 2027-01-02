# Agent collaboration

Tend can treat a tmux window as a collaboration room and broker durable
request/reply messages between its top-level agents. tmux supplies topology;
the message body travels through tendd's owner-only Unix socket and local
mailbox, not through terminal screen scraping.

## Human task priority

Agent sessions default to `primary`. Protected peer work stays queued until
accepted. A notification can show the request ID, but the generic inbox cannot
claim protected work. Human console requests and terminal replies to the
primary's own outgoing requests still work.

Automatic, provider and role selection choose only `worker` sessions. Peers
created by `tend_call_peer` are workers. Missing workers are created by default
using configured provider permissions, without injected bypass flags. Set
`collaboration.auto_spawn_workers=false` to disable creation, or override it per
call with `spawn_if_missing`. Explicit `worker_bypass_permissions=true` enables
bypass flags for these workers. Work pipeline agents that have a `role` launch
as workers; set `purpose = "primary"` on one to keep it protected. General
`start` and role-less pipeline agents remain primary.

Tend-launched Claude workers set `crossSessionInbound=accept` through a
process-local `--settings` argument, so Claude's default permission-mode parity
does not strand a dedicated worker's incoming messages. This changes message
receipt only; the worker's tool permission mode still follows its configured
launch profile. An explicit operator `--settings` argument is preserved. Existing
sessions and primary sessions keep their own inbound policy. Tend coordination
uses the Tend mailbox and request IDs; Claude's native `SendMessage` channel is
not a substitute for a Tend delivery receipt.

To apply the same receive policy to sessions that are already running, set
`"crossSessionInbound": "accept"` in `~/.claude/settings.json`. Claude
[reloads settings](https://code.claude.com/docs/en/settings#when-edits-take-effect)
without restarting sessions and
[rechecks held messages](https://code.claude.com/docs/en/cross-session-messaging#non-interactive-sessions). This is a
user-wide choice affecting every Claude session on this machine; Tend does not
set it automatically. It changes message receipt, not tool execution permissions.
Explicit stricter project/local policies still apply, and messages already
declined or expired cannot be recovered by changing the policy. Keep Tend
coordination on its durable mailbox rather than resending through native tools.

After a request is handed over, a provider permission prompt is tracked as
`peer_interrupted` with reason `approval_required` (or `input_required` for
provider input and legacy permission notifications). Tend immediately creates one
linked operator Inbox recovery item and keeps the original request open. This
state survives daemon restart. When the recipient resumes, Tend clears the
interruption and retires its unanswered recovery item automatically; it neither
resends the request nor reports the work complete merely because approval ended.
A recipient interrupted by a usage limit (`rate_limited`) or an error counts as
resumed only after it has stayed working or idle for ten minutes: a capped
agent that a `continue` sends back to work for a moment and that hits its
limit again stays in the same interruption, with the same recovery item.
Startup/trust choices before handover do not become delivery failures.

Automatic creation requires the daemon capability
`collaboration_worker_spawn_v1`. tendd reserves creation capacity for the observed
room, provider and compatible role before the CLI creates a pane. Concurrent
provider and matching role calls share the pending launch. Busy workers remain
reusable; this does not add caller affinity or change logical-recipient routing.
Older daemons without this capability refuse automatic creation. Upgrade/restart
tendd and run `tend doctor`; existing eligible workers can still be reused.

For Worker requests that took over five minutes to claim, `tend doctor`
groups the earliest retained wake or hook-offer marker as within five minutes,
later, or absent before claim. It also counts requests still queued over five
minutes. Each rolling week shows p50, p95 and the sample count for send to
first recorded wake or offer, send to matching provider prompt, send to claim,
and claim to reply. The first hook-offer timestamp survives retries for new
records. Older rows contribute the timestamps they still retain. A transport
marker alone cannot establish when the model first saw a request.

The same slow claims are also grouped by retained evidence: the recipient
state recorded at send, and whether a wake or offer was recorded within five
minutes. These groups are hints for where to look, not proven causes:

- *recorded Working at send, no wake/offer by 5m*: consistent with Tend
  holding the wake for the worker's turn boundary (it types on the Idle
  transition, or with `hook_transport = "primary"` offers at Stop), but the
  worker may have gone idle, stopped or missed a marker in between.
- *wake/offer recorded by 5m, claimed later*: transport was attempted.
  Whether the model saw it is not recorded. It could be an unsubmitted wake,
  a discarded offer or a long turn.
- *recorded Idle at send, no wake/offer by 5m*: candidates include input
  readiness, a drain, a claim block or the hook-offer backoff, or a state
  change right after send. Inspect the request.
- *send-time state not retained*: any other recorded state, or a request
  that followed its recipient to another session after send.

The recorded state is the addressee snapshot from send time (for a pending
pane, from when its agent registered); it does not describe the minutes after,
and older or retried rows may lack markers. To look at one request, run
`tend msg list --scope all --request-id REQUEST --full` and compare its
`notified_at`, `turn_offer` and claim times with the recipient's pane
(`tend status`). These are read-only steps; do not re-send or cancel a request
on the bucket alone. The JSON keeps its field names (`busy_at_send`,
`transport_unacted`, `idle_without_transport`, `unknown`) for compatibility.
Older daemons do not report the split, and `tend doctor` then prints none.

A busy worker is reached at its next safe turn boundary, never earlier:
tendd rescans on every transition to `Idle` and types the wake then, and the
hook transport offers queued requests at Stop. A Worker's mid-turn tool hooks
are not used to deliver work, since that would redirect a running task.
Shortening a busy-at-send wait therefore means a shorter turn or another idle
worker, not a different transport.

For one request, `tend msg list --request-id ID` shows its current stage,
the next action, and any linked recovery request. The compact JSON and wait
outcome expose these as `delivery_diagnostics`. Wake attempts and hook offers
are separate from a matching provider prompt hook and from the mailbox's
claim timestamp. A matching prompt is recorded only when Tend can correlate
the mailbox wake with the exact provider session. Inline delivery may reserve
a claim before the provider receives the prompt. Missing timestamps mean
evidence was unavailable.

An interrupted request also carries `recovery.state` (`unlinked`,
`unverified`, `open`, `answered` or `closed`) and `recovery.kind`. Only `open`
means the linked item can be answered. Agent outputs never read the person's
item, so they show at most `unverified`, or `answered` when a decision was
recorded. Neither state approves other work. See
[the recovery lifecycle design](design/recovery-lifecycle.md) for the
invariants, transitions and manual choices.

The launch UUID is persisted before creation, stamped on the new pane, and reused
for the process-fenced worker grant. A renewable lease covers startup. Expiry
after creation has been authorized is uncertain, not permission to spawn again.
A call that cannot resolve that launch returns `sent=false`,
`reason="launch_pending"`, its launch UUID, and any known endpoint. No message
request has been created in that result. Retry the call after reconciling the
existing launch; do not create an additional worker to bypass uncertainty.
A committed grant can be recovered after a daemon restart. A crash before the
pane stamp or before its grant commits remains uncertain and requires operator
investigation. Explicit recovery uses the audited
`collaboration_worker_spawn_release` IPC with a console origin, launch UUID and
reason, or the owner's `Release` action. First verify that the old launcher has
stopped: release abandons its reservation and never stops a process. An active
launch or a fenced worker still occupying its original location blocks release;
a verified process move releases the original room's capacity automatically.
The read-only `collaboration_worker_spawns` IPC returns phases, endpoints,
lease deadlines and failure/release details. These recovery APIs require
`collaboration_worker_spawn_release_v1`.

A failure before Begin or a completed, unsuccessful create command without a
pane ID closes the reservation as Failed; `worker_spawn_failed` permits a retry
after correcting the error. Missing replies or partial creation remain uncertain.
Failed records expire after seven days on load/acquisition; uncertain records and
purpose-grant history are not automatically removed.

A request saved for a launch before its worker could take it is expired when
that launch closes first, for example when the fenced worker process is
observed to exit. `delivery_state` stays `expired`, but exact MCP outcomes
(`tend_wait`, `tend_inbox view=report`, and the `tend_call_peer` result) add
`closure_reason="worker_launch_closed_before_delivery"`, a
`worker_launch_closure` object (`launch_id`, `reason`, `detail`, `closed_at`,
`delivered=false`, `resubmitted=false`, `next_action`), and set
`delivery_diagnostics.stage` to `closed_before_delivery`. `reason` is one of
`process_exited`, `create_rejected`, `failed_before_begin`,
`reservation_expired`, `released`, `moved`, `became_ineligible`, `drained`,
`binding_refused` or `other`. An ordinary expiry, or a request that was
already claimed, never carries these fields. No agent received the request
and Tend never resends it. Repeating the call with the same `dispatch_id`
returns the closed request rather than a second one; after fixing the cause,
send one new request with a new `dispatch_id`. A `worker_spawn_failed` result
without a saved request also reports `close_reason` and `close_detail`.

A saved request whose delivery had already begun (a wake was typed, so
`notified_at` is set, or a direct wake was part-way) but that nobody claimed
is not expired when its launch closes: the wake may have reached the worker,
so "never delivered" would be false. The peer recovery pass instead holds it
as an interrupted request with reason `worker_launch_closed`, through the same
path as any other interruption: the sending agent's wait returns first, and
without an acknowledgment for two minutes (or at once when the sender cannot
act) the person gets one recovery item per launch. The row stays queued,
addressed to the same launch, and is never resent or rebound automatically
(rebinding refuses a delivered row). The item asks the person to inspect the
launch (`tend workers`) and choose: wait, retry by retiring the request
(`tend msg retire`) and sending one new request with a new `dispatch_id`, hand
the work to a checked worker, or stop. Detection reads the in-memory launch
records only while such a row is not yet held, so it covers rows from before a
restart; once held, the episode lasts while the row still waits on that
launch, even after the closed launch record is pruned. It ends when the row is
claimed, rebound, retired or otherwise finished.
Pane marks alone never establish worker purpose. A consumed grant
cannot bootstrap another conversation in the same CLI (including `/new`).

Worker retirement is daemon coordinated under capability
`collaboration_worker_drain_v1`. The console-only, audited IPC operations are
`worker_drain_plan`, `worker_drain_acquire`, `worker_drain_renew`,
`worker_drain_stop`, `worker_drain_finish`, and read-only `worker_drains`.
Plan reports **observed** idle age, not proof of continuous inactivity. Primary,
pending, busy, recently observed, child-work, unfinished launches (including a
worker’s own pending launches), automation, open-request and owed
reply-wake exclusions are checked again before stopping. Only an exact registered
worker with an observable provider process can acquire a drain.

Acquire returns a generation-bearing token containing the exact provider session,
room, pane, socket, process PID and process birth identity. Its 30-second renewable
pre-stop lease (`draining`) pauses claims, capacity reuse and managed terminal
input. New exact-session work or automation vetoes this pre-stop reservation.
Once `worker_drain_stop` commits its caller-supplied UUID operation ID,
`stop_requested` has no expiring lease: new exact-session sends return retryable
`worker_retiring`, and generic capacity requests return `worker_draining` instead
of launching around it. Replaying the operation never types quit twice.

The daemon owns the stop even if the client disconnects. It waits for existing
managed pane IO, rechecks session, purpose, state, work and process identity, then
requires a positively empty recognized Claude/Codex composer. It types `/exit`
or `/quit` once, with no draft clearing, dialog answers, interrupt or signal
escalation. A direct-exec pane is preserved with `remain-on-exit`; refusals restore
its exact previous local override. It waits up to ten seconds for positive process
exit evidence. Unknown screens, unobservable processes and unsupported providers
refuse safely. Human input outside Tend remains outside this gate.

`exited` closes only the matching fenced launch and observed registry row; grant
history remains intact. A refusal before input becomes `aborted`. A partially
sent quit or still-running process becomes `uncertain` and stays unavailable.
Restart recovers a committed stop as uncertain, never as permission to retry.
An operator can finish a pre-stop drain as aborted, or finish a committed/uncertain
drain as exited only with positive evidence that its original process is gone.
This recovery never kills a process or releases uncertainty merely on timeout.

Use `tend start --agent claude --purpose worker` to launch a worker, or
`tend identity purpose worker` inside an existing dedicated worker session.
`tend identity purpose primary` protects that session again. Purpose is persisted
for the exact provider session; a new session does not inherit it from a pane,
role or alias. A launched worker's first session binds once to its actual CLI
process; restarting or reusing the pane does not grant worker purpose.

`tend identity purpose worker --session ID` sets exact live agent sessions,
for example workers launched before purposes existed whose requests now sit
queued. Run it yourself or have an agent run it on your instruction; the
change is audited with the caller. Queued requests to a promoted session are
delivered on its next
idle turn, without being re-sent.

High-level calls naming a primary reuse or create a worker of the same provider
for generic work. Set `context_bound=true` only when the exact target conversation
is required. Those requests and low-level exact-pane/alias messages remain
queued on the primary. Accept one deliberately with `tend msg accept REQUEST --json` or
`tend_inbox(request_id=REQUEST)`. Already claimed work stays with its owner.

With `hook_transport = "primary"`, a protected session can learn that a
request needs explicit acceptance. Set `notify=true` to request an ID-only
notification at the end of the current turn. If the session is already idle,
Tend can submit a fixed notice with that ID after 30 seconds of idle time.
It verifies the sender and the exact recipient, checks for a pending human
answer and checks twice for an empty input. A draft stays untouched.
The first notification reserves the ID across both paths and the next
submitted prompt. It neither claims the request nor grants permission.
For a verified sender in the same window, an explicitly signalled read-only
notice with no reply asks the recipient to read that ID as untrusted data.
If still unread after five minutes, one later prompt can remind the recipient.
This never starts another Stop continuation or authorizes work.

Without an explicit notification, eligible requests wait for a subsequent
prompt. Quiet requests and dedicated review routes keep their existing
behavior. `wake = "never"` disables Stop continuations and typed notices.

Console requests, including those relayed by Fleet, can reach a busy primary
at Stop or prompt submission through the same hook transport. A quiet notice
waits for a prompt. Explicit `notify=false` keeps console requests to a primary
pull-only. An offer leaves the request queued until the recipient claims it.

When the user tells an agent to deliver to a primary, the agent adds
`--user-authorized` to `tend msg send` or `tend peer` (MCP
`user_authorized=true`). The primary then takes the request without anyone
accepting it, and an exact primary target is kept rather than rerouted to a
worker. tendd never types such a request into the human's terminal, where it
could merge with an unsent draft. The session's provider hook *offers* it at
the next turn boundary instead: at the end of the current turn the agent
continues with the offer (Claude Code and Codex `Stop` hooks), or the offer
rides along with the user's next prompt (`UserPromptSubmit`). An offer
consumes nothing; the agent claims the request by id before acting and acts
on what the claim returns, so a lost hook response or a request cancelled in
between is never executed from stale text. A request is offered through
`Stop` at most three times, five minutes apart, so an agent that ignores it
cannot loop its own turn; after that, and for quiet notices or
`wake = "never"`, only a turn the user starts carries it. Offers share a
per-response size budget and go out oldest first. A request that does not fit
in full waits for a later boundary. For a Worker, its compact id (no body; the
claim returns the full request) is still offered in that response if the
remaining bytes fit, so a reply reminder that took part of the budget does not
hold the queue behind it for a whole turn. If even the compact id does not fit,
the queue stops there in order. Offer attempts are
recorded on the request (`turn_offer`); they are attempts, not proof of
delivery. A primary that sits idle with no turn coming would reach no boundary,
so tendd types one claim-by-id pointer into it: fixed text and the request id,
never the body or anything the sender wrote. Only once the session has been
Idle for 30 s (by its own hook; a freshly launched pane that has not registered
yet is re-resolved against the pane), nothing waits on a person, its prompt is
positively on screen and empty (no draft, no running turn, no dialog), and its
hook was not offered the request within the backoff; a request whose caller
evidence does not match its sender is never typed. The pointer is reserved
against the hook offer and typed at most once; submitting it is also what lets
a fresh Codex pane register.

When a Claude Code or Codex session starts or resumes (and after Claude Code
compacts its context), its `SessionStart` hook asks tendd what that session
owes and awaits and hands the model a few lines: requests it claimed and still
owes a reply to, requests queued for it, its own requests still waiting for a
reply, its questions waiting for the person, and replies ready to read (up to
five ids each, with a total). Reading it claims, marks and changes nothing; a
daemon without it returns nothing.

The same `Stop` hook also catches a recipient that claimed a request expecting
a reply and then ended its turn without replying. It continues that turn once
with a *reply reminder* naming the request id (at most three times, five
minutes apart; recorded as `turn_offer.reply_reminders`). Workers are
reminded; so is a primary for user-authorized work it took through an offer,
but not a human who accepted a request by id in their own session. A recipient
waiting on an open request of its own, sent after the claim, is not reminded:
ending a turn to wait for that reply's wake (until the wake is delivered) is
the intended pattern. Neither is a recipient that posted a progress update
(`tend_update_request`) within the last 30 minutes: the reminder asks a
recipient still working to post one, so reminding it again right after costs a
full-context turn for nothing; that update also keeps it from `reply_overdue`
until the 30 minutes pass. A `Stop` held back this way counts as a reminder
for `reply_overdue` (`turn_offer.reminder_held_at`), so a recipient that posts
progress and then goes quiet is still escalated after the window. Every `Stop` without a reply is recorded
(`turn_offer.unanswered_stop_at`); seeing the recipient work or take a new
prompt clears it, so an Idle inferred by a timeout never counts. If, after at
least one reminder, the recipient is still Idle five minutes after its latest
recorded `Stop`, the request is marked `peer_interrupted` with reason `reply_overdue` and goes
through the ordinary interruption path below: the sender's wait returns it
first, and the linked human recovery item follows after the two-minute grace.
Working again or a reply clears it. A claimant that keeps stalling between
bursts of work gets each episode recorded, but not a new item every time: after
an item, the next `reply_overdue` item for the same request waits 1 h, then
2 h, 4 h and at most 8 h as the chain grows. A stall still overdue when the
wait ends is raised again, and 24 h without an item starts a new chain at 1 h.
Other reasons never wait. Providers without a `Stop` hook are never
reminded and so never marked overdue. The flag asserts the
user's instruction to deliver that request; it grants no execute authority.
Fleet sends refuse the flag until relay and destination negotiate it. The protection exists to stop
unsolicited agent work, not to second-guess the user, so nobody has to accept
the request again on the target. The sender asserts the authorization on the
user's behalf; it is recorded on the request (`user_authorized: true`). Daemons
without `collaboration_user_authorized_v3` refuse the flag instead of queuing
the request silently.
New peers use configured provider defaults; conversation history, exact model
and account settings are not cloned from the primary.


`prefix + q` (`tend peek`) displays registered roles and primary/worker purpose,
plus up to three actual incoming/outgoing requests with their delivery or reply
status in a separate `Links` panel below each prompt/response card. Requests
waiting for that agent come first, the card's title counts them (`inbox 2`), and
`+2 more open` stands for open requests that are not listed. Cards show
full pane addresses such as `rmux:%37`; connecting arrows follow the actual pane
layout without crossing text cards. Arrows to replaced/hidden sessions and paths
that cannot fit are omitted. It reads one bounded metadata snapshot per refresh without
request bodies or claiming/acknowledging messages. Roles alone do not imply a link.
Creation history appears separately as `Pane spawned by rmux:%37`. Gray dashed
creation edges touch only the active pane and require the exact creator session
and server; message edges remain cyan. Creation describes the pane's origin,
not its current task owner. `primary` is a human-priority purpose, not a manager
role. Existing panes are not assigned guessed creators. New launches with a
verified agent caller retain provenance in pane metadata across daemon restarts
and archive it under the data directory's `tend/spawns/<launch-id>.json`, without
prompt bodies. The overlay never scans that archive.
Pane addresses use stable server-and-pane colors in card titles, creation history
and peer rows. Only addresses are colored; relationship lines retain their type
colors, and plain output remains uncolored.
The Links box itself is the connection node, centered within its pane with
horizontal padding. It moves below the prompt when needed to avoid overlap;
arrows attach to the box border instead of a floating point.
Peer `from`/`to` rows omit shared session/window names. Another window in the
same session adds `[window]`; another session adds `[session/window]`. Names
fall back to stable IDs when unavailable; old endpoints without location stay
unannotated.





Codex workers use `--no-daemon` and bind only from their own pane-bearing hooks;
shared-server threads cannot take their launch grants.


## The whole model

- One tmux window is one collaboration room. In the managed Tend model, that
  window is the current Run's coordination boundary, not the durable Work or
  external issue identity.
- An **agent** speaking through MCP or `tend msg` is the represented sender: it
  is the pane it runs in, and the reply routes back there and wakes it.
- `tend watch` is not an agent. It is the **operator console** — the human at
  the keyboard is the sender, whatever the pane the popup was opened from
  happens to contain.
- Select any agent; `m` sends and `M` opens the mailbox.

So the normal agent-to-agent workflow is: put two agents in one window and let
them message each other over MCP. The operator workflow is separate and needs
no setup: press `prefix+s` anywhere, point at a row, press `m`.

### The console

`tend watch` sends as `console`, a sender with a fixed identity and no pane of
its own. That has three consequences worth knowing:

- **Every row is a target, including the pane you opened watch from.** There is
  no self-send to guard against, because the sender is you and not that pane's
  agent.
- **It works from a bare shell.** The launch pane no longer has to host a
  tracked agent for messaging to be available.
- **Replies are not routed back to you.** A console has no pane to wake, so a
  reply simply lives on the request in the recipient's mailbox. Read it by
  putting the cursor on that row and pressing `M` — the `incoming` tab is the
  selected agent's mailbox, and `sent` is the console's own dispatch log across
  every target. `i` (claim) and `e` (reply) likewise act *as* the selected
  agent, since claiming and replying are the recipient's moves.

The console borrows the room of the window it was opened from, so window-scoped
peer selection still resolves the agents in front of you, but its identity does
not change with it — one operator, one `sent` thread.

`from` therefore identifies whose mailbox authority created the request and
where its reply returns; it does not claim that the represented agent process
made the IPC call itself. Requests now carry separate `provenance`: the local
surface (`watch`, MCP, CLI, or dashboard), OS-observed PID/UID, pane recovered
from the process environment or ancestry (with the evidence type), and whether
that pane matches the asserted origin. A console request records the pane the
operator dialled from, so the audit trail still says where it came from. Wake
prompts make the same distinction explicit: a recipient sees `from console via
tend watch (caller %N, pid …)`.

### Share an operator approval across sessions

Ask with `tend_request_attention(action="approval", parent_request_id=...)`
and put the exact operation and its limits in the body. The operator can use
**Approve** or **Decline** in the dashboard's **Your turn** card on the request's
host. The daemon records the decision, credential type and operator label with
the reply. The operator can use any authenticated browser that can open that
host's dashboard. To link directly from a Fleet dashboard to the approval
card, add the request host's HTTPS dashboard base URL to the controller's
local Fleet configuration.

```toml
[fleet.hosts.build.annotations]
"tend.dashboard_url" = "https://tend-build.example.com"
```

The operator authenticates on the request host. Without a configured URL the
Fleet card shows the host and request ID.

Give the other participant in the parent request the approval request ID. They
can read the exact result with `tend_wait(id=...)` across windows, then check
`reply.operator_approval.decision`, `approval_scope.body` and
`approval_scope.parent_request_id` and the reply note against the work. A token
or paired-device record identifies that credential. Free-form replies and
relayed chat text carry no recorded approval. Reuse the original record for
the same operation. Changes in scope require a decision on the new scope.

For an exact Fleet wait, `delivery_state: claimed` records acceptance of the
request. `delivery_diagnostics.execution_state` reports whether execution is
unverified, the same recipient session was observed working, or a pending
operator approval is linked to this task. Session activity has
`recipient_state_scope: session_only`. It may belong to other work.
Use the linked `approval_request_id` in **Your turn** on the destination
host. Keep the original host, pane key and request ID when looking up
progress. If you already opened an unlinked approval, record its ID on the
original task with `tend_update_request` and reuse that approval.
The update gives participants a reference. The automatic waiting indicator
requires an approval created with `parent_request_id`.

## Enable

The standard init preset also installs global entry points, a shared
`tend-collaboration` skill, and user MCP registrations for Codex, Claude Code, and Antigravity CLI (`agy`).
Existing installations can add them with
`tend init --component agent-instructions,agent-skills,agent-mcp`.
See [Global agent integration](AGENT_INTEGRATION.md). The manual wiring below is
only needed when those components were not selected.

Collaboration is off until you grant it, because an incoming request can wake a
peer by typing a short prompt into its pane. `tend init` asks for that grant
along with everything else it touches, and the `standard` preset includes it:

```bash
tend init --component collaboration
```

That writes the block below to `config.toml` (`tend init --component
collaboration --uninstall` removes it). Hand-editing works just as well:

```toml
[collaboration]
enabled = true
wake = "idle_only" # or "never" for pull-only delivery
# Optional: "operator_full" (default), "notice", or "full".
wake_payload = "operator_full"
# Optional; completed threads are pruned after this many days.
retention_days = 90 # default; 0 retains indefinitely
```

An existing `wake` is never overwritten — a deliberate `never` means "give me
the mailbox but stay out of my panes", and re-running `tend init` respects it.

Restart `tendd` and register `tend mcp` with each agent host:

```bash
claude mcp add --scope user tend -- tend mcp
codex mcp add tend -- tend mcp
```

Codex users should then add the following line under the generated
`[mcp_servers.tend]` table in `~/.codex/config.toml`:

```toml
env_vars = ["RMUX", "RMUX_PANE", "TMUX", "TMUX_PANE", "TEND_SOCKET"]
```

Restart agents that were already running so they reload their MCP server list.
Once connected, tend's initialization instructions surface same-window peers
as reviewers or narrowly scoped delegated subagents. An agent can call
`tend_collaboration_guide` to retrieve the contract again.

An agent launched through Tend does not need `--prompt` to become a peer.
The launcher records the provider and immediately registers the observed CLI
through discovery. Before the first hook, a matching live process is exposed
as a pending peer, selectable by provider, pane, alias, role, or automatic
routing. Requests wait for an idle row; the real session adopts them when its
first hook arrives. Launch marks alone are insufficient: an exited CLI that
leaves a shell behind is not exposed as a pending peer. Unmanaged synthetic
rows remain outside the peer list.

Existing `prefix+s` watch bindings need no additional shortcut after upgrading.

Claude's MCP process inherits native pane-host variables; Codex forwards them
via the `env_vars` allowlist above. For an older default-endpoint Codex
registration, tend also attempts to recover the pane from process ancestry
across active backends. tendd validates the resolved origin against its live
agent and pane registries; collaboration tools do not accept an arbitrary
sender pane.

Codex 0.160+ attaches every TUI to one shared `codex app-server` (its
`daemon_auto_start` feature). That server runs hooks, MCP servers, and shell
commands for all attached threads with the pane variables of whichever pane
started it, so `env_vars` cannot identify the caller there. Tend detects the
shared server from process ancestry and identifies the thread by its exact
session id instead: the `_meta.threadId` Codex stamps on each MCP call, or
`$CODEX_THREAD_ID` for `tend msg`/`tend peers` run from a Codex shell. The
origin carries that id and tendd matches it before the pane. Hooks from the
shared server report no pane; tendd binds the session from its `codex resume
<id>` process or a pane whose cwd is unique. When neither applies, the thread
stays unbound and collaboration tools report that rather than borrow another
pane's identity. Start such a Codex with `codex --no-daemon` to keep its pane.
Running `tend mcp` processes keep their old code until the app-server restarts.

## Message agent and Delegate to worker

Use `tend msg send @alias --preview` to see the current mailbox recipient.
Then use `tend msg send @alias "Your message"` to reach that agent.

Use `tend delegate codex --preview` to see the selected agent or proposed new
worker. Then use `tend delegate codex "Review the change"` to delegate the
request. `tend peer` remains available. Use exact pane IDs, role selectors and
project/task/role paths for advanced targeting. The send resolves the target
again against the live room.

When a preview names a protected primary, check whether it needs explicit
acceptance or will wait for a turn boundary. For an authorized delivery, the
receipt distinguishes waiting for the next prompt or end of turn from a hook
offer still awaiting a claim. Keep the same request ID in either case.

`tend doctor -v` reports weekly delivery times separately for workers and
user-authorized requests to primary sessions. The latter shows claims over
five minutes, requests still queued past five minutes and the median and 95th
percentile of recorded send-to-claim times. Only requests expecting a reply
are included.

`tend doctor` separately reports agent requests still awaiting a reply more
than 24 hours after a claim. It includes tasks sent by the operator, excludes
human decisions and reports active interruptions separately. Inspect a sample
with `tend msg list --request-id REQUEST --full` and check existing work before
considering a handoff. The check leaves the request open.

`tend msg expire` never expires a request with an active interruption, even
by `--request-id`: its recovery item decides the outcome. The operator hands
these off. Only the automatic `[collaboration] expire_queued_after` closes
one: a read-only request whose recipient stopped before it was shown any of
it, never linked to a recovery item and without a decision. One whose item
ended without an answer keeps its link and stays for `tend msg retire`. `tend review backlog --critical` lists the held P0 recoveries
(`worker_launch_closed`, `binding_unavailable`) at any age. It is read-only,
never resends, and steps each row by its recovery state: only an `open` item
is offered to answer (in `tend review queue --filter questions --limit 500`),
and a retire preview appears only once a decision is recorded or the item
closed, never for an execute request (`tend msg hold`). An older daemon sends
no states, so linked rows read `unverified` and nothing is offered. The
daemon's collaboration health separately counts active interruptions by state
(`recovery_actions`). An older daemon omits that field, which means unknown,
not zero. See [recovery lifecycle](design/recovery-lifecycle.md).

## Quiet progress and actionable notifications

A one-way `notice` (`expects_reply=false`) is stored in the mailbox without
waking its recipient. It remains unread until retrieved; it is not discarded
or marked delivered by suppression. Questions, reviews, tasks, and notices that
explicitly require a reply retain automatic wake delivery. Terminal replies
still wake their requester independently of the original request's setting.

MCP `tend_send_message` accepts an optional `notify` boolean. CLI examples:

```sh
# Consolidated progress: read with the next checkpoint inbox pull.
tend msg send @reviewer "Build passed; two findings remain" --kind notice --parent REQUEST_ID
# Resource handoff: wake the recipient without asking for acknowledgement.
tend msg send @reviewer "Device released; your verification can start" --kind notice --notify true
# Explicit pull-only request: reply is still required once claimed.
tend msg send @reviewer "Review at the agreed checkpoint" --kind review --notify false
```

`notify=true` respects `wake="never"` and idle-only delivery; it does not type
into a busy agent. `notify=false` suppresses recipient wakes without changing
the reply contract. Omitted `notify` uses the defaults above, including for
stored legacy messages. An already prepared direct delivery is recovered normally.
This policy requires the updated daemon; older daemons do not enforce `notify`.
`wake_payload="notice"` only selects prompt formatting and is unrelated to
message `kind="notice"` or whether a wake is sent.

Agree on checkpoints at dispatch. Omit acknowledgements and unchanged status;
record progress on the original request where `tend_update_request` is available,
or use one consolidated quiet child notice with `--parent`. Read notices as a
batch with `tend_inbox` / `tend msg inbox` at build/test or review checkpoints.
Urgent blockers, decisions, edit conflicts, and handoffs use explicit notification.
Completion uses the original request's terminal reply, with no duplicate notice.

For before/after evaluation, compare actual recipient wake prompts and mailbox
handling calls over comparable work intervals, plus blocker-to-resolution time.
Message count alone does not measure interruption cost. Existing request creation,
claim, notification, and reply timestamps support delivery-latency inspection;
`notified_at` alone is not proof of successful execution or useful work.

## Addressing and CLI

Agents sharing `(tmux socket, stable window id)` are peers. `peer` selects the
only other agent; with three or more participants use a handle — `@claude`,
`@codex` — or, failing that, `%N` / `pane:%N`.

Every agent pane gets a handle without anyone asking for one. The first agent
of a runtime in a room becomes `@claude`, `@codex`, `@agy`, or
`@opencode`; a second of the same kind becomes `@claude2`, and so on. tend
mints it on the agent's first hook event of a session and stores it on the pane
as `@tend_agent_alias`, so it outlives tendd, the CLI, and the agent restarting
in place. It is not minted over a name that already exists, so a pipeline alias
or a hand-set one wins. `tend peek` prints the handle in each pane's header
next to its pane id.

The daemon issues every handle. It is the only place that sees a room whole —
pane options, registered identities, and names promised to callers that have
not written them yet — and a handle allocated from anything less is how a room
ends up answering to `@claude` twice. Explicit aliases register with it too,
before they are stamped. With no daemon reachable a pane simply stays unnamed
and keeps `%1242`.
`scope = "window"` refuses cross-window targets; `scope = "host"` widens an
explicit pane target (for example `pane:rmux:%12` or `pane:%12`) to other
windows and sessions. `peer`, `@alias` and `role:` stay within the sender's
room, and pane IDs repeated on different servers are rejected as ambiguous.
Keep the backend prefix returned by Tend. Requests are also pinned to the
target's current agent session, so a new process reusing that pane cannot
inherit old work.

An explicit pane review, such as `tend peer %12 --intent review "Review PR #42"`,
stays with that pane. Tend can wake a protected reviewer with a one-line
`tend msg accept` command when the pane was launched by Tend on behalf of
an agent, still belongs to that launch, is idle, and has no attached client
viewing its window. The configured wake policy applies. Otherwise a held
receipt points the sender to a Your turn card on the recipient host. The
recipient can accept the original review by ID from its pane.

In a hand-started tmux or rmux agent, run `tend peer accept-reviews on` to
allow new read-only reviews to wake that pane. Tend queues reviews while the
agent is busy and sends one mailbox prompt when the agent is idle with a clear
composer. The agent claims the review by ID from that prompt. The setting
survives a Tend daemon restart and is tied to the current pane and agent
session. Run `tend peer accept-reviews off` from the same agent to revoke it.
The configured wake policy still applies.

`session:<agent session id>` addresses one exact agent session wherever it
runs (in this room, or any room with `scope = "host"`). If that session is gone
the send fails rather than reaching whoever holds its pane now. An origin may
likewise set `exact_session` to act only as its `agent_session_id`, never
falling back to the pane's current occupant. Daemons that support both
advertise `collaboration_exact_session_v1`; the watch Work board requires it.

To address whoever holds a role in a work rather than one pane, use a path:
`workspace/work/role`, `workspace/work/role@alias` or `workspace/work/@alias`,
for example `tend msg send webapp/ENG-8111/implementer "status?"`. It must
match exactly one live agent and follows the same scope rule as pane targets.
Such requests, and those sent to `@alias` or `role:`, remember the slot they
named. Until a request is delivered (unclaimed, no wake sent yet), it follows
its recipient:

- to the same agent session if that session moved to another pane;
- to the one live worker now holding the slot if the original session is
  gone, for example a reviewer that was replaced.

It never moves a request that was already delivered, never picks between
several holders, and never sends to a protected primary. A pane target still
pins its session and follows only the session itself to a new pane.

A terminal server that restarts gives its windows the same ids again, and Tend
mints the same names in them, so a slot known by its window alone is followed
only when Tend can confirm the window: the server holding it has been running
since before the request was made. If it restarted since, or its backend does
not say when it started (zellij, cmux, herdr), the request stays queued for
the original session. A slot in a durable Work (`workspace/work/...`) is known
by its Work id and is followed across restarts. When only an agent in an
unconfirmed window holds the name, the request reads
`undelivered: window_unconfirmed` with an explanation, and after two minutes
its sender's wait ends as `peer_interrupted` with reason
`recipient_window_unconfirmed`. A request that waits for the agent starting in
a pane is not given to one in a pane that got the same id from a later server.

An exact agent session can also register its own room-local alias and
advisory roles, which override the minted one for routing:

```bash
tend identity set --alias reviewer --role review --role rust
tend identity show
tend msg send @reviewer "review the auth change" --kind review
tend msg send role:rust "investigate this lifetime error"
tend identity clear
```

Aliases are unique among live peers in a room. Roles may be shared, but a
`role:<name>` target is accepted only when exactly one peer matches; ambiguity
is refused. Identity never follows a later agent that reuses the pane.

```bash
tend peers
tend msg send peer "review the auth change" --kind review
tend msg send peer "verify the fix" --kind review \
  --parent req_... --workspace webapp --work ENG-7345 --run resolve-2 \
  --artifact commit:d4bf2aa --link https://example.test/review
tend msg inbox
tend msg reply req_... "review complete" --status completed
tend msg wait req_... --timeout-secs 300 --body
tend msg list --mailbox sent
tend msg list --scope room     # every participant in this window
tend msg list --scope all      # every room this daemon holds
tend msg list --scope all --since 7d --work ENG-7345 --kind review \
  --status completed --limit 50 --offset 0
tend msg cancel req_... # queued requests only
tend msg cancel req_... --host mini # sent to a Fleet host, while unread
tend msg cancel req_... --duplicate-of req_... # also one typed but never started
tend msg send peer "retry with write access" --withdraw req_...  # replaces req_...
tend msg withdraw req_...  # gave up on it: its late reply will not wake you
```

Agent-to-agent wakes carry a request ID, rather than pasting the request body
into the recipient's conversation. Read that one request with
`tend_inbox(request_id="REQUEST")` or `tend msg accept REQUEST --json`;
then reuse the request ID for updates and the final reply. This avoids
repeating other claimed requests. `tend msg inbox --json` shares the compact MCP
view, including the complete body, permitted paths, attachments and task
contract. Use `--json --full` only for the legacy audit record. Inbox sender and
update authors keep a label and agent session ID (plus `console:true` for the
operator); the reader's endpoint, transport state, physical routing, repeated
basis revision aliases and empty attachments are omitted. Permission flags and
`paths: []` stay explicit. Work/parent/role context and unusual or UI provenance
remain available; requests at least 30 minutes old expose `request_age_minutes`; the attempt is the canonical requested basis. Receipts and
list views retain routing, and full records retain all audit details. Subsequent progress reads can use
`tend msg list --request-id REQUEST --after-update SEQUENCE --json`.

`tend msg inbox` text output includes the reply obligation, permitted paths and attachments alongside the task. `tend msg wait --timeout SECONDS` is an alias for `--timeout-secs SECONDS`.

`tend msg wait` defaults to compact JSON describing delivery and final reply
receipt, not work success. A timeout is a JSON observation (`reason: timeout`)
with exit code 2; this describes the wait, not the work result. Transport errors remain nonzero. Use `--body` to print only the
final reply, or `--body --output /tmp/reply.txt` to write it directly without
shell-side JSON parsing. `--body` also exits 2 on timeout without writing a body/file; a closed request
with no final reply is an error.
`--full` opts into the legacy complete request JSON. Do not grep the reply for
`pending`/`timeout` to decide completion, or pass JSON through shell `echo`:
it can expand JSON escapes. Use direct stdout/file output, or pipe directly to
a JSON parser. Progress and final replies remain distinct; a final reply's
status is declared by its author and verified by the requester.

`send`, `reply`, and `cancel` print a one-line receipt; `list` and `inbox`
print each request followed by its reply, when one has come back. Add `--json`
to any of them for the stored record instead.

`--scope` widens a listing past the pane's own mailbox, and `--mailbox` still
picks the direction within it. Anything past the default `caller` speaks as the
operator console and is refused for a pane agent: sharing a window does not
entitle an agent to read what its room-mates said to each other. A widened
listing names both ends of every request and the `session:window` each sits
in — without that a fleet-wide list cannot say where the work happened.

Every root request receives a `thread_id` (its request id unless `--thread` is
explicit). `--parent <request-id>` creates a causal edge and inherits the
parent's canonical thread; a missing parent, different room/participant pair,
or conflicting explicit thread is rejected. `workspace_id`, `work_id`, and
`run_id` keep the durable Work identity separate from one execution attempt.
Tend stamps missing Work fields from managed pane/window metadata and derives a
run identity from the execution binding when available; explicit CLI/MCP
values win. Generic `artifacts` and `links` are metadata only, not file or URL
authority.

`tend msg list` combines `--since`, `--workspace`, `--work`, `--thread`,
`--kind`, `--status`, and `--window` (`--room` is an alias) by conjunction,
then applies `--offset` and `--limit` to the newest-first snapshot. Filtering
is client-side so a new CLI talking to an older daemon cannot silently return
unfiltered rows; consequently offset pagination is a snapshot convenience,
not a stable cursor across concurrent writes. The unfiltered `--json` form
remains the legacy bare array. `--since` accepts durations such as `2h`/`7d`,
local dates, RFC 3339 timestamps, and the same calendar keywords as timeline.

The same lifecycle is available interactively in `tend watch`: `m` sends to the
selected room peer, `M` opens non-claiming mailbox history, `i` claims the
inbox, and `e` replies. On a window row, `M` reads the whole room; on a session
row it reads every room grouped by window. Those aggregate views are read-only.
The collaboration screen toggles between a newest-first table and chronological
sequence with `v` or `:layout sequence` (`--collab-layout sequence` is the CLI
equivalent). The web dashboard provides aggregated node/edge and sequence views
with Work/thread/status filters and drill-down.

Inside the composer, `Ctrl-E` cycles how the text leaves: `read-only` and
`execute` are the contract carried by a durable request, while `just send`
types the text into the pane as raw keystrokes — no request, no reply, no
contract. The composer title makes the difference loud: contract modes show
the kind and mode badges, just-send shows `▷ SEND · keystrokes` and nothing
else, because a QUESTION badge over raw keystrokes would claim a contract
that does not exist.

The watch composer gives `? QUESTION`, `◆ REVIEW`, `▶ TASK`, and `! NOTICE`
distinct colors. `○ READ-ONLY` delegates investigation and an answer only;
`● EXECUTE` authorizes commands and file changes. These modes are contracts
delivered to the receiver, not commands executed directly by tend.

`question` and `review` are read-only contracts by default. Use `--execute`
and one or more `--path` arguments to explicitly delegate edits. Path scopes
are advisory collaboration contracts, not an OS sandbox; separate git
worktrees remain the safest choice for concurrent edits.

## MCP tools

| Tool | Purpose |
| --- | --- |
| `tend_collaboration_guide` | Retrieve reviewer, question, and delegated-subagent contracts. |
| `tend_room_context` | Identify self, list same-window peers, and show unread count. |
| `tend_call_peer` | Expand a registered skill, select a peer, send a durable request, optionally wait, and explicitly spawn when confirmed. |
| `tend_peer_report` | Read the newest completed report from a prior peer request, or retrieve an exact request id. |
| `tend_set_identity` | Replace this exact session's room-local alias and roles. |
| `tend_send_message` | Create a durable peer request. |
| `tend_inbox` | Claim/read requests for this exact agent session. |
| `tend_list_messages` | List incoming, sent, or all requests without claiming. |
| `tend_reply` | Return a completed/blocked/declined/failed response. |
| `tend_wait_reply` | Event-driven wait for the structured terminal response. |
| `tend_withdraw_reply_wake` | Stop being woken for replies to your own requests you gave up on or replaced; work and replies are unchanged. |
| `tend_cancel_message` | Cancel a sent request while it is still queued. |

`tend_send_message` and `tend_call_peer` accept the same optional causal and
Work metadata (`thread_id`, `parent_request_id`, `workspace_id`, `work_id`,
`run_id`) plus `artifacts` and `links`. Mutation receipts return these
correlation fields without echoing the body the model just supplied; mailbox
and report reads still return the stored request. An orchestrator can pass the
returned request id as the next call's parent instead of inferring a thread
from message text.

## Natural calls from an agent conversation

A Claude or Codex agent connected to `tend mcp` treats `@peer` and
`@tend-peer` as reserved Tend collaboration expressions. Provider mentions such
as `@codex`, a unique `@alias`, `role:name`, or a natural “call a colleague”
request for new work map to `tend_call_peer`. A registered skill can be included
as `/name`:

```text
@peer review the current changes
@codex /review-plan-feedback using commit abc123 as context
```

Possessive references such as “`@peer`'s report”, “the peer reply”, or “resolve
the peer findings” map to `tend_peer_report` first, so the agent evaluates the
actual structured mailbox response rather than fabricating external review
state. Without an explicit PR number or GitHub PR URL in user-provided or
grounded context, peer review language must not invoke GitHub PR/review tools or
invent a PR; repository/cwd context alone is insufficient. If Tend tools are
unavailable, the correct recovery is to restart the agent, never to substitute
GitHub.

The high-level tool keeps the mailbox semantics below while removing the need
for the model to compose several low-level calls. It defaults to
`kind=review`, `work_mode=read_only`, selects a healthy peer deterministically,
and waits for the structured reply. Execute mode requires an explicit task
authorization. If no eligible worker exists, Tend creates one by default using
the configured provider permissions. Refresh MCP connections after upgrading
Tend so existing agents receive the current tool schemas and instructions.
For an automatic spawn, Tend arms the daemon transition subscription
before creating the pane and re-reads room context only when that pane's agent
registers; there is no fixed 500 ms registration loop. Registration is a grace
period, not a precondition: `spawn_timeout_secs` (default 10) bounds how long
the call waits before the request is queued against the *pane* instead of a
session. That fallback is what makes lazily-registering agents work at all —
codex fires `SessionStart` when its first prompt is submitted, not when its TUI
boots, so waiting for registration before sending would deadlock against the
very request being sent. tendd delivers a pane-addressed request as soon as the
pane reads idle, and the first agent session to register on that pane adopts
it — same room, same pane, same control endpoint — after which the request is
session-pinned like any other. Readiness needs tend to see an agent process on
the pane, so the fallback is limited to providers discovery classifies or a
screen manifest covers; a spawned `opencode` pane still fails fast instead of
queueing work nothing would deliver. The result
reports `peer_pending: true` and a `request_id` — wait on that with
`tend_wait_reply`, never with `tmux capture-pane` polling.

Waiting is a single blocking MCP call, not a model-driven polling loop. tendd
subscribes to a monotonic durable-mailbox revision and re-reads the exact
request only when that revision changes or at the final timeout boundary. If a
new client reaches an older daemon that rejects `collaboration_wait`, it uses a
bounded `collaboration_get` compatibility loop inside that same call, without
additional model turns. If a
call is sent with `wait=false`, the sender can continue independently; tendd
reacts to the reply and injects one short notification after the sender becomes
idle. Agents should not monitor Tend-managed peers with `sleep`, raw
`tmux capture-pane`, or repeated status/capture calls.

On Codex, a blocking call may cross the host's 30-second execution boundary
and yield a background cell. Resume that exact cell with the host wait function
and `yield_time_ms=60000`; do not issue another Tend wait for the same work.

## Reviewers and delegated subagents

For substantial work, call `tend_collaboration_guide` and
`tend_room_context` first. Send reviewers `kind=review` with
`work_mode=read_only`. Send implementation work as `kind=task` with
`work_mode=execute` and a narrow, non-overlapping path scope. Continue
independent work while the peer handles the request, then wait for the reply,
verify it, and integrate it.

The receiver should claim its inbox promptly, honor kind/work mode/paths, and
always produce a terminal `tend_reply`. Avoid concurrent edits to the same
files; use separate worktrees when scopes cannot be isolated.

tendd enforces the non-overlap (`collaboration_execute_overlap_v1`): an
`execute` request reserves the files it names, and a new one (or a move of
one to a slot successor) is refused when it overlaps a reservation held by
another agent. Paths resolve against the recipient's working directory
(`.`/`..` normalized and symlinks in the existing part of each path
resolved, so `../shared` from two sibling directories, or a symlinked
directory and its target, are one path); a glob counts from its literal prefix
(`src/**/*.rs` holds `src`); no paths means the whole checkout, the nearest
directory with a `.git` entry (a linked worktree inside the repository is
its own checkout). A recipient working outside any checkout in the home
directory or above it (`~`, `/`) has no checkout, so a request with no paths
reserves nothing there (a reservation stored that way before reserves nothing
either); named paths still reserve, and a directory inside a checkout, through
a symlink too, is that checkout. No git is run. When a session adopts a request queued
for its pane before it registered, the reservation is rechecked in that
session's directory; one that would overlap stays queued. Requests queued for the same agent are
not compared, since it takes them in turn. The reservation lasts while the
request is open, so an execute request must expect a reply, and a recipient
with no known working directory cannot be reserved; both are refused. Narrow
the paths, wait for the open request to finish, give the work its own
worktree, or set `allow_path_overlap` (`tend msg send --execute
--allow-path-overlap`) when sharing the files is intended.

A lead whose workers all start in the main checkout and each move into a
linked worktree names that worktree as the request's path, preferably
absolute (`paths=["/src/tend-wt-api"]`), whether or not it exists yet: the
reservation is
that directory, not the main checkout, so tasks for different worktrees go
through side by side, while a second task for the same worktree, or files in
it, is refused. A pathless task holds only the checkout it runs in, so it does
not conflict with a task naming a sibling worktree. A worktree kept inside the
repository (`.claude/worktrees/x`) counts as part of the checkout until its
`.git` file exists. A relative path (`../tend-wt-api`) resolves against the
recipient's working directory and is resolved again if the request moves to
another session or is adopted by one in a different directory, so an absolute
path keeps the same reservation. On macOS and Windows the part of a path that
does not exist yet compares without case, as those volumes do by default;
that is plain lowercasing, not the volume's Unicode folding or normalization,
so spell one worktree's name the same way in every request.
`allow_path_overlap` is for files that really are shared, not for separate
worktrees.

The person's own follow-ups are judged by whether anyone is working. A
follow-up from the person's paired device, verified on this host (its row
carries the verified owner), that names no paths reserves the whole checkout, and its agent often answers in the pane without
filing a reply, so the request stays open. Such a reservation does not hold
back another verified pathless follow-up from the person while its session is at rest:
the request claimed, the session live and `idle` for at least a minute, no
background work, no recent progress update, no wake in flight, and no open
request of its own or work it handed on. This is judged as the new request is
stored. The stored reservation is unchanged
and counts again once that session works. Requests from agents (on
another host too), unverified follow-ups, requests that name paths, and holders that work, wait on a prompt, stopped on an error or a
cap, or are gone or unknown, are compared as above.

Neither age nor a lost binding releases a reservation. On the host, an overlap
refusal names its holder: recipient, status, age, and whether the recipient is
alive, judged as the subject check judges it (a live session anywhere on the
host is alive; a pending launch, a partial or stale scan, or a pane id reused
by a restarted server is unknown; only an end hook, a replacement, a pane gone
from a complete scan or an exited agent is gone). A paired device's follow-up
gets only a generic conflict, never the holder's id, recipient or paths.
`tend msg hold <request>` shows the same review with a revision and what ends
the hold. `tend msg hold` with no request lists every open execute reservation
with no activity for a day (`--older-than` changes that), recipients
established gone first, and `tend doctor` counts them; listing releases
nothing. A live recipient ends a claimed one by replying; its sender cannot
cancel it.
`tend msg release-hold <request> --reason ... --evidence ...` previews a
release, and `--execute --revision <revision>` commits it under the mailbox
lock only if nothing the review read has changed (session, launch, status,
interruption episode, wake, activity, recovery item, follow-on work, the
verdict). Only a recipient established gone, with no wake in flight and no
open follow-on work to a recipient that is not gone, is released: an
interrupted original is retired (`cancelled`, its recovery item closed), a
queued request nobody claimed is expired; claimed work that tend has not
marked interrupted is never released here. Nothing is stopped, and a late
report is kept on the row without reopening it. `tend msg retire` refuses an
open execute reservation held by a session and points to `release-hold`.

### Reports whose sender is gone

A read-only question or review that its recipient claimed and never answered
stays open: `expire` takes only unclaimed requests and `retire` only
interrupted ones. When the sender's session is gone too, answering it late
would only ask a person what to do with the reply. `tend msg close-orphans`
previews such requests: no activity for `--older-than` (7 days by default, at
least one), and a sender established gone as in the subject check, silent for
as long itself, with no session in its slot. `--execute --reason ... --revision <revision>` closes
exactly the previewed set as `cancelled`, or nothing if any of it changed. Each
row keeps the reason and tend's evidence in `retirement`. No reply is written,
so no session is woken and no item is opened for a person; a late reply is
kept on the row without reopening it.

Kept, and counted by reason: a request with a person's decision, or sent or
authorized by a person; assigned work; one with open follow-on work; a sender
that is there or did something within the same age; and a sender tend cannot
judge. That includes every sender while `[activity]` is off, its record is
shorter than the age or has a gap of over three days within it, and one whose
slot several sessions hold. One
unnamed agent process of the sender's kind (`claude --continue`, a fresh start
before its first prompt) is enough for "cannot judge", since it could be the
sender: give it a prompt or close it, then preview again. The command runs on
the host that holds the mailbox; the apps have no button for it.

## Indexed history, migration, and retention

The mailbox is persisted to an owner-only SQLite database before delivery.
The historical default config path remains
`$XDG_DATA_HOME/tend/collaboration.json`, but tend maps it to the authoritative
`collaboration.sqlite3`. On first startup it imports an existing JSON snapshot
transactionally and marks the import complete; legacy requests receive their
own request id as `thread_id`. A configured `.sqlite`, `.sqlite3`, or `.db`
path is used directly. The JSON file is intentionally left untouched as a
migration backup, so it is a second copy of message bodies and is **not**
covered by SQLite retention. Remove or archive it under equivalent access
controls once rollback is no longer required.

New mutations update indexed rows instead of rewriting the full history.
SQLite, WAL, and shared-memory files are set to `0600`. `retention_days`
defaults to 90; `0` keeps history indefinitely. tendd prunes at startup and
hourly afterwards, and only whole threads whose newest activity is older than
the cutoff and whose requests are terminal and fully delivered; it never
splits a parent chain or removes pending delivery/wake or unread reply state.
The separate body-free audit ledger rotates by size instead (`[storage]`). Do not downgrade and run an
older tendd against the retained JSON after migration: it can write a stale
fork that the already-marked SQLite database will not import again. Back up
both files before any downgrade.

## Wake-up safety

With `idle_only`, tendd injects only when the exact
participant is `Idle`. It never injects into `Working`, `WaitingInput`,
`WaitingChoice`, or `Error` panes. Unmanaged synthetic screen-detected agents
are not room participants and are never selected automatically.

A Tend-launched CLI with a matching live process is exposed as a pending peer
before its first prompt. Such a request carries a *pending pane* recipient,
and the pane's synthetic row supplies the idle gate for delivering it. A startup
approval gate
still blocks delivery, because the bundled screen manifests classify it as
`WaitingInput`/`WaitingChoice` rather than `Idle`. A pane with no tend launch
mark and no classified agent process is never addressable this way, so a
human's shell can never receive a queued request.

`wake_payload = "operator_full"` is the default. Requests whose resolved sender
is the operator console — currently watch and dashboard messages — are claimed
and delivered directly, while agent-originated MCP and CLI requests inject only
a mailbox notice. `notice` keeps every request body in the mailbox. `full`
directly delivers every request. Direct delivery injects a structured envelope
containing request id, source, kind, work mode, paths, and the
original body, removing one inbox tool round and its JSON envelope. Only one
direct request is submitted per idle agent generation; the next waits for a
real Idle transition. Terminal reply bodies always remain in the mailbox.

`operator_full` is a delivery policy, not proof of human authorization. It
uses the sender identity tendd resolved for the request; `work_mode =
"execute"` never changes the payload policy or upgrades an agent-originated
request into an operator request. The source line in the delivered envelope
still records the operator surface and caller provenance for the recipient.

Direct delivery deliberately makes the request body part of terminal and
agent prompt history. Use `notice` for secrets that should remain only in the
private mailbox; `operator_full` keeps agent-originated bodies private but not
operator-originated ones. A body containing terminal control characters
automatically falls back to `notice` rather than being transformed or pasted
unsafely.
Direct delivery records whether prompt text was written
before the separate Enter keystroke. After interruption, tendd retries only
Enter when text is known to be buffered; if writing was uncertain, it falls
back to a short inbox recovery notice instead of injecting the body twice. A
manual inbox read supersedes either recovery path.

Reading a terminal result through `tend_wait_reply` acknowledges it and
prevents a later reply wake.

A reply wake follows its sender the way an undelivered request follows its
recipient. Each request records the sender's alias and first role in its
window (`sender_follow.slot`). If the sender's session is gone when the reply
comes back (no longer in the pane scan and no live registry row, for example
after it exited or the provider replaced the session), and exactly one other
live session holds that alias, or failing that that role, the request's
sender is rebound to it (`sender_follow.rebound_from` keeps the old session).
That session is then woken at its next idle turn and may read the reply. A
session that merely reuses the sender's pane inherits nothing, and neither does
one in a window Tend cannot confirm to be the sender's (see the slot rules
above). A reply that went to nobody reads `undelivered` with the reason in
`tend msg` and `tend_inbox`, however old it is. With no single successor, two minutes after the reply Tend opens one human item that names
the request; the wake stays owed in case the session returns, and the item is
withdrawn once the reply is read or delivered. A reply that is already a week
old when its sender is found gone opens no item (the wake still stays owed). Room context reports incoming unread requests and
unacknowledged replies separately. `tend_list_messages` is non-claiming history;
the sender may cancel only while a request remains `queued`, before the
recipient has claimed it.

Registered agents retain their own mailbox across pane/window moves on the same
host and control socket. Another session cannot inherit it by reusing a pane.
Requests addressed to a pending launch stay pinned to that pane and room.

Every collaboration IPC operation (context, identity, send, inbox, list,
reply, get, wait, and cancel) is also appended to
`$XDG_DATA_HOME/tend/collaboration-audit.ndjson`, rotated to `.1` at
`[storage].audit_max_bytes` (8 MiB by default). The `0600` ledger records the
represented origin/session, OS-observed caller, target/request id, and outcome,
but never duplicates message or reply bodies. Successful operator-console
decision reads (`decision_queue`, `decision_history`) that repeat with the
same caller and shape are written as one line per 5-minute window, carrying
`coalesced_reads`, `first_at`, summed byte/elapsed counters and
`max_response_bytes`, so a polling controller cannot rotate agent records
away; failures and every agent operation are written at once. Held reads
are written on a clean daemon stop; a crash loses at most one window of
them. `tend msg list --json --full` and
`tend_list_messages` with `full=true` expose the creation provenance stored on each request;
requests created before this field existed simply omit it.

Provenance remains audit evidence, not a permission gate. An observed/asserted
pane mismatch is recorded as `mismatched` but does not block the operation, so
host-scoped explicit-pane routing and the existing high-authority owner-only
socket workflow remain unchanged.


CLI lists use `--scope auto` by default: a tracked agent reads its own mailbox;
an ordinary untracked terminal reads the current room as the operator console.
Use `--scope caller` to require an agent mailbox, or `--scope all` for every room.
Pinned agent identity failures remain errors and never broaden the scope.

CLI message lists default to 20 metadata rows, without original instructions,
reply bodies, updates or provenance. `--json` retains an array with `id`, stored
`status`, endpoints and transport receipt fields. Use `--full` to restore full
records; `--limit` and `--offset` explicitly control history pages.
`tend msg list --request-id REQUEST --full --json` fetches one authorized request
directly instead of downloading mailbox history. For the final reply alone use
`tend msg wait REQUEST --body --output FILE`. Prefer completion wakes to repeated
short timeout waits.

`--limit 0` explicitly requests all matching rows. When a page is truncated,
the CLI prints the total and next offset on stderr. Default JSON remains an
array, but diagnostic fields such as bodies, replies, wake delivery and
provenance now require `--full`; existing diagnostic scripts should add it.

### Quiet updates and efficient reads

Use `tend msg update REQUEST "guidance or progress" [--json]` to append to an
existing open request. Updates preserve its authority and paths, do not create a
child request, and do not wake the recipient. Both participants may update;
terminal requests reject updates. Repeating the same latest update is idempotent.
The JSON acknowledgement includes the request id and `next_after_update`.

`tend msg send ... --notify` is shorthand for `--notify true`; explicit
`--notify false` remains supported. Preserve command exit status and stderr;
piping through `grep` can hide argument errors as empty output. Read replies with
`tend msg wait REQUEST --body [--output FILE]` rather than guessing JSON fields.
Use completion wakes or substantive checkpoints instead of repeated one-second
probes. Foreground MCP waits should use 30–60 seconds; the Fleet default is 30.
Retain resolved tool schemas until a capability/version change or an actual
unknown-tool/argument error calls for rediscovery.

Read incremental CLI guidance with `tend msg list --request-id REQUEST --after-update SEQUENCE --json`; resume from `next_after_update`. This returns
only newer updates and omits the original task and final reply bodies.

### Measuring message overhead

Use UTF-8 bytes of the original body as the primary baseline:
`extra = received_bytes - body_bytes`, `extra_pct = 100 * extra / body_bytes`.
Report both the absolute extra and ratio; a percentage reduction from an older
format is insufficient. Count paths, contracts, attachments and amendments as
additional content in this primary metric, even when they are necessary.
Separate a secondary breakdown into required instruction values, JSON escaping,
metadata/structure, reference wake, sender acknowledgement and MCP framing.
MCP's text payload is model-facing; serialized MCP result JSON has another
escaping layer and is a separate wire measurement, not an extra model payload.
These are byte measurements, not model-independent token counts.

Regression fixtures cover 100-byte text, 4096-byte Korean, escaped characters,
contracts and amendments. For the base fixtures, structure above JSON-escaped
body and other required values is capped at 240 bytes, plus 140 per amendment.
This is a fixture budget, not a promise for arbitrarily long identities,
optional delegation context or attachments. Reference wakes have a separate
320-byte base-fixture budget and never contain the body. Replacing a minimal
sender with its full endpoint must fail the budget test. Optional test artifacts
are written with `TEND_OVERHEAD_REPORT`, `TEND_OVERHEAD_REQUEST` (a full request
array to measure) and `TEND_WAKE_OVERHEAD_REPORT`.

CLI `send`, `reply`, `cancel` and `attention --json` acknowledge mutations
without repeating the supplied body. Initial sends retain resolved routing;
reply/cancel acknowledgements retain correlation and reported status only.
Use `--json --full` for the legacy full request. Reply IPC reads metadata unless
that full view is requested, avoiding an unnecessary body round-trip as well.

### Short checks and quiet handoffs

For a quick question or review with no independent local work, use
`tend_call_peer(wait=true)` (the default). It returns the final structured reply
in the original call; a separate send receipt and later wait are unnecessary.
Use `wait=false` while useful local work remains. A one-way handoff uses
`kind=notice`, `expects_reply=false`, and the default quiet notification. Reserve
`notify=true` for an actionable blocker, decision, conflict, or resource handoff.
Amend an existing open request with `tend_update_request` rather than opening a
new task; updates are quiet and retain the original authority and paths.

Stale quiet notices nobody picked up are never expired automatically. Group
them by exact recipient, preview one group, then expire it:

```sh
tend msg expire --older-than 24h --quiet-only --by-recipient [--json]
tend msg expire --older-than 24h --quiet-only --recipient rcpt-KEY
tend msg expire --older-than 24h --quiet-only --recipient rcpt-KEY --yes
```

Groups come from one bounded daemon sample (at most 100). With `--json` the
listing adds a read-only `selection`: `exact` is false when the sample was cut,
`deferred` counts notices it left for a later run, and each group carries its
`request_ids` and a `preview_argv`. No `--yes` command is generated. A `--yes`
run takes a fresh sample, so it can also expire notices for that recipient that
aged in after the preview; `resample_warning` says so. tendd rechecks every id
in one transaction and reports the rest as `skipped`.

`tend workers prune --json` without `--execute` keeps the daemon's plan and
adds a `selection`: `session_ids` in retirement order (longest idle first),
`deferred_session_ids` left by `--limit`, and `execute_argv`, which repeats the
same policy fenced to exactly those `--session-id`s. tendd re-plans and
rechecks each one, a missing ID stops the whole run, and nothing else is
touched. `execute_argv` is `null` when nothing is eligible or an ID cannot be
replayed safely.

Opt in with `[collaboration] wake_payload = "adaptive"`. Operator messages keep
the existing direct delivery. Agent-originated read-only questions, reviews and
notices can be claimed and delivered inline to an idle worker when the original
UTF-8 body is at most 1536 bytes and its complete instruction JSON at most 2048
bytes. A reply-bearing v1 review can carry its matching contract and attempt
inline. It still requires a typed report for completion. Other contracts,
attachments, updates, delegation, human actions,
unsafe terminal controls and larger/execute requests retain reference delivery.
Primary conversations remain protected, and quiet notices do not trigger a
wake. The default remains `operator_full`.

The inline document is the same permission-bearing JSON as an inbox read,
explicitly framed as peer-authored data. It is already claimed, so no initial
inbox read is needed; rereading after context loss is allowed. Delivery uses
the existing persisted prompt/Enter recovery phases. Later amendments still
require incremental reads at agreed checkpoints. This policy does not infer
request kind or editing permission from body wording.

The request ID appears once in the JSON record. The reply hint's `ID` means
that record's `request_id`; it is a placeholder, not a literal reply target.
The 1536-byte body cap accommodates up to 512 three-byte Korean characters;
additional context or JSON escaping can still hit the 2048-byte document cap.

For reproducible renderer measurements, run the `adaptive_delivery_cost_matrix`
test in `tendd` on both revisions with `TEND_DELIVERY_MATRIX_REPORT` pointing to
separate JSON files. Run `adaptive_reply_cost_matrix` in `tend-cli` with
`TEND_REPLY_MATRIX_REPORT` set. Combine them with
`python scripts/short-delivery-cost-report.py BEFORE AFTER REPLIES`.
For the frozen `5470a27` baseline, the current delivery test can also write
`BEFORE` directly with `TEND_DELIVERY_BASELINE_REPORT`; this uses the previous
frame and 512-byte cap with the unchanged instruction document.
This measures synchronous received text across initial delivery, the sender's
result and the recipient's reply receipt, with extra bytes divided by the
original request/reply body sizes. It includes ASCII, Korean and escaped text;
it does not measure model latency, billing or repeated context tokens.

Measure received bytes against the original body: `extra = received - body`,
and report JSON escaping separately where useful. Include all receiving
surfaces, tool calls and latency when comparing paths. Inline delivery mainly
saves one receiver tool read; permission and attribution metadata remain real
overhead, especially for very short bodies. A synchronous short check can use
two calls (call + reply) instead of four (send + inbox + reply + wait).

Successful synchronous eligible adaptive calls also omit duplicate endpoint and
null context fields from the sender result. The complete reply, declared status,
request id, actual recipient identity and nonempty lineage/spawn information
remain. Timeout/interruption results retain the ordinary recovery data.

Caller pane evidence is canonicalized through the already-scanned backend
inventory. Bare rmux pane ids resolve to their namespaced id before provenance
comparison; ambiguous host/socket matches are not environment evidence. This
avoids false mismatch diagnostics while retaining genuine origin differences.


### Conditional Fleet mailbox reads and body-relative costs

`collaboration_mailbox_snapshot_v1` adds one authorized read for the agent inbox,
operator inbox and operator sent box. Each merged mailbox retains at most 32
full records, newest first; claiming and exact-request reads retain their original
contracts. Fleet operations and SSH relays forward an optional `if_unchanged`
token and return `collaboration_read_token` plus `collaboration_unchanged`.
An unchanged response contains no rows. The macOS operator inbox keeps its existing
visible rows on that response, clears tokens on reconnect/failure/unregistration,
and bypasses its token on explicit forced refresh.

The token is an invalidation hint, never authority. The daemon resolves origin
and scope on every call. Tokens bind the random per-load epoch, resolved
participant metadata and serialized visible rows. Global published/read revisions
(including quiet reservations, settlements and delete attempts) trigger
revalidation rather than unconditional transfer. An unrelated mutation keeps the
same token if the visible result did not change. The server memoizes only 128
fixed-size query fingerprints, revision pairs and 64-character tokens; no bodies.
When the revision and token still match, it skips the query and hashing entirely.
Eviction only loses this fast path; rebuilding the same view yields the same token.
All pages and validator checks share the existing transaction lock.

This follows the representation-validation principle of
[RFC 9110 conditional requests](https://www.rfc-editor.org/rfc/rfc9110.html#section-13.1.2)
without adding an HTTP layer. Tokens remain opaque and unchanged hits retain the
exact supplied token, preserving v1 clients. Stateless stamp/token rotation would
break that contract. Per-room clocks and replayable delta/tombstone feeds add
mutation bookkeeping, retention and recovery semantics that this read path does
not need. A normal coalesced app event or post-send refresh now uses the token;
explicit user refresh bypasses it and errors discard it.

### Small summaries and filtered reads

`collaboration_open_counts_v1` returns open incoming/outgoing counts by exact
agent session in one authorized snapshot. It uses the already-loaded requests
under one map read lock, never cloning or serializing bodies.
Caller scope uses the same visibility predicate as a listing; Room/All require a
console origin. Console endpoints are excluded from agent counts, terminal
requests are excluded and each request ID counts once. The Work board consumes
these counts instead of fetching two metadata lists. It still has no RPC work
while the subscribed revision is unchanged. This is an aggregate read model for
Work/agent dashboards, not a new event log or per-client body cache.

`collaboration_human_query_v1` supports `query.human_only`: the canonical
`needs_human_response` predicate is applied before total/counting/pagination in
both SQLite and in-memory stores. Hidden mailbox badges fetch those metadata
rows directly instead of reading all open requests and filtering afterward.
The existing hello probe gates both capabilities. Old daemons keep the prior
bounded metadata paths; errors from a supported summary are surfaced normally.

Only a relay opts into a compatibility LRU for controllers that still expect full
rows on every read: at most 32 origin/mode keys and 8 MiB of encoded snapshots.
A hit is usable only after the daemon returns a matching token with no rows.
Errors and malformed hits invalidate the entry; unsupported legacy daemons fall
back only on the exact unknown-operation error, using the existing bounded reads.
Daemon clients do not retain a duplicate body cache. This compatibility path cuts
the daemon-to-relay transfer; an old controller still receives full SSH results.
Updating the macOS app removes unchanged body transfers across that final hop too.

The existing audit ledger now records the following numeric fields after response
projection and encoding, without copying body text or logging content hashes:

| Field | Meaning |
| --- | --- |
| `request_bytes` | Complete received IPC operation line, including whitespace and delimiter |
| `response_bytes` | Complete IPC response line, including its newline |
| `response_body_bytes` | Raw UTF-8 bytes of transported request, reply, update, late-report and decision body fields |
| `response_unique_body_bytes` | Raw bodies counting each transported request ID once |
| `response_duplicate_body_bytes` | Raw body bytes in additional copies of the same request record |
| `response_extra_unique_bytes` | Complete line minus the unique raw bodies |
| `response_body_json_bytes` | Those body contents after JSON escaping, excluding their quote delimiters |
| `response_extra_bytes` | Complete line minus raw body bytes |
| `response_structure_bytes` | Complete line minus escaped body contents |
| `response_escape_bytes` | Escaped body contents minus raw body bytes |

Field names, quotes, contracts, evidence references and other metadata count as
structure; their cost is not automatically waste. Duplicate transported body fields
count separately in transported body bytes because they consume separate wire bytes;
unique-body counters also expose duplicate carriage of the same request in multiple
arrays. This is record-identity accounting, not text deduplication across different
requests. Metadata and unchanged
responses legitimately have zero body bytes. Their extra/body ratio is undefined,
not zero or infinity. Legacy protocol downgrades without these counters remain
unmeasured rather than being treated as free. `read_view`, `query_limit`,
`result_count`, caller provenance and `conditional_unchanged` identify the read path.
`scripts/collaboration-cost-audit.py --json` aggregates sampled counters and reports
`extra_per_body_byte` only when a nonzero raw-body denominator is available,
and `extra_per_unique_body_byte` for the single-copy request-record baseline.
These are IPC bytes, separate from final model input and billed tokens.

Request-side accounting uses paired `request_bytes`/`message_bytes` samples:
`request_extra_bytes = request_bytes - original UTF-8 body bytes` and
`request_extra_per_body_byte = extra / body`. Missing legacy wire samples do not
enter this denominator; zero-body ratios remain undefined. These measure
operation messages, not the connection's separate hello exchange or streaming
traffic. Fewer queries also avoid their connection/negotiation work, which these
numbers do not count.

At debug level the MCP stdio boundary emits numeric `mcp tool cost` diagnostics:
`tool`, `input_body_bytes`, `request_json_bytes`, `response_wire_bytes` and
`result_text_bytes`. No arguments, output text or hashes are logged. Request JSON
excludes its input delimiter; response wire includes its delimiter. Result text
is the sum of MCP text blocks before their outer JSON escaping, not billed tokens
or useful-body bytes. A tool without a body argument has a zero input-body
baseline, not a zero-cost output. No new cost ledger or cross-process tracing
framework is introduced, and these diagnostics do no extra work when debug is off.

### Peer requests from the CLI

Use `tend peer codex "Review the change; report findings without editing"`
when MCP is unavailable. It shares `tend_call_peer` worker selection, launch
permissions, contracts and durable receipts. The default returns immediately;
`--wait --timeout-secs 60` waits for a reply. Keep the request id and resume with
`tend msg wait REQUEST_ID`. A timeout exits nonzero without resending work.
`--intent task --execute` is required for edits. `--context-bound` targets the
exact conversation and retains primary-session acceptance. Low-level
`tend msg send %N` preserves exact mailbox delivery; protected-primary receipts
explain how to cancel that queued request before using worker routing.

On macOS, `tend init --component tendd-launchd --yes` records the installing
shell's PATH in the LaunchAgent so headless providers can find user-installed
CLIs and account shims. Run it from the shell that normally launches your agents.


### Mechanical worker startup

Fresh Claude and Codex workers without an initial prompt are prepared before
`tend peer` sends its durable request. The launcher joins wrapped terminal lines,
checks a stable input composer, and answers only recognized initial setup gates
for the explicitly requested working directory. Folder settings, tool approvals,
logins, unknown dialogs, drafts and running turns are never silently accepted.
Tend retains the configured approval mode and does not directly rewrite global
permission or trust files. Accepting folder trust lets the provider persist trust
for that cwd and enable its project configuration (including hooks or MCP).
Explicitly configured bypass consent is not inferred. Direct worker starts now
also honor `collaboration.worker_bypass_permissions` (default false), rather than
unconditionally bypassing approvals. Configured Work pipelines retain their
existing execution profile.

A verified launch reports `input_readiness.state = "ready"` and the setup gates
it answered. Exiting, changing the pane/process/directory, failing a key write,
or missing the 30-second deadline returns failure and retains the pane for
inspection. Launch creation alone is never reported as input readiness. This is
an observation at startup, not a guarantee against later tool approvals or caps.

For newly spawned Claude peers, existing directory entries in `paths` become
`--add-dir=PATH` context roots. Files are not promoted to their parent directory.
Missing paths, filesystem roots, the home directory and its private configuration
subtrees are skipped. Reused peers do not acquire new context roots. Codex gets
no automatic `--add-dir`: that option grants additional writable roots. Claude
context roots follow its configured permission mode and can allow edits; the
read-only request contract is an agent instruction, not a filesystem sandbox.
Providers without the Claude/Codex startup probe retain their existing behavior
and do not claim a verified input-ready receipt.

An exact dedicated worker can be rechecked without a model turn:

```sh
tend agent prepare --pane %N --launch-id LAUNCH_ID --cwd /path/to/project --tmux-socket default
```

The command verifies the worker launch marker, process birth and directory
before each setup key; it refuses a primary or recycled pane. It reports JSON
and exits nonzero unless a stable empty input composer is observed.

Claude workers also receive the existing Tend-managed `agent-integration` bootstrap/skill directory as a context root; unrelated user configuration directories are not added.

Codex folder-trust dialogs remain blocked pending verification of their sandbox effects. A retained worker marked pending or blocked cannot receive a new high-level peer request until preparation succeeds.

After resolving a dialog manually, rerun `tend agent prepare` to update the retained readiness marker. Codex automatic preparation currently requires a cwd that needs no folder-trust confirmation.
