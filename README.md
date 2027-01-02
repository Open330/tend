<div align="center">

<img src="assets/logo.svg" alt="Tend logo" width="300" />

**You run several coding agents in tmux, and one has been waiting for your
answer while you looked at another.** Tend tells you which one stopped and
takes you to its pane.

[![CI](https://github.com/Open330/tend/actions/workflows/ci.yml/badge.svg)](https://github.com/Open330/tend/actions/workflows/ci.yml)
![MSRV](https://img.shields.io/badge/MSRV-1.89-informational)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)
![status](https://img.shields.io/badge/status-beta-yellow)

[Try tend](https://open330.github.io/tend/learn/) · [Website](https://open330.github.io/tend/) · **English** · [한국어](README.ko.md)

</div>

---

<div align="center">
  <img src="docs/first-look.gif" alt="In tmux, `tend status` reports one agent in Your turn; `tend go` opens the window where Claude Code asks whether to drop a column, and answering lets it finish" width="860" />
  <br />
  <sub>Ten seconds, not sped up: real Claude Code and Tend, a sample project, canned model replies (<a href="scripts/first-look">how it was recorded</a>).</sub>
</div>

## Get started

You need tmux 3.x and an agent CLI you already use in it, such as Claude Code
or Codex.

**1. Install** (macOS or Linux, no Rust, no root)

```bash
brew install open330/tap/tend
```

Without Homebrew:

```bash
curl -fsSL https://raw.githubusercontent.com/Open330/tend/main/scripts/install.sh | sh
```

It checks the release's SHA-256 and prints the line to add if `~/.local/bin`
is not on your `PATH`.

**2. See your agents**

```bash
tend status
```

The first run starts Tend's daemon and finds the Claude Code and Codex you
started yourself. Nothing in your tmux is renamed or restarted, and no
settings change.

**3. Go to the one waiting for you**

```bash
tend go
```

`tend watch` keeps all of them on one screen. `tend new "Fix the login
timeout"` starts a task in the current checkout.

Without hooks Tend reads the agents' screens, so a new version of an agent
can show a question Tend does not recognize yet. `tend init --component
claude-hooks,codex-hooks` connects their hooks, which report questions
directly; it shows every change and backs up the files first.

To look around without installing or calling an agent, run
[the tour](docs/INSTALL.md#try-before-installing). Windows and building from
source: [More install options](#more-install-options). Your phone:
[Tend on your phone](#tend-on-your-phone). Coming from Muxa, Tend's old name:
[docs/MIGRATING_FROM_MUXA.md](docs/MIGRATING_FROM_MUXA.md).

### Tend for Mac

```bash
brew install --cask open330/tap/tend-app
```

Open Tend and choose **Start task**. Describe what needs to get done,
pick a project folder and an installed agent, then press **Start**. The agent
starts with its own permission prompts; each one
shows on Home as a card you answer with **Allow once** or **Deny**. Tick
**Run unattended** only for a project where you want the agent to act
without asking (Tend remembers it per project). Anything Start still needs
is listed above the button with its fix: tmux (one press when Homebrew is
installed, `brew install tmux`), an agent CLI, signing in to it, or trusting
the folder. Your text stays in the box while you fix it.
When the agent asks something or hits an error, the task moves to
**Your turn**; when it is done, to **Finished**. Open it to answer, and use
Changes to see the diff. The app carries its own `tend` and `tendd`; you
need an agent CLI (Claude Code, Codex, Antigravity CLI or opencode)
installed. Choose **Task options** to use a team or route. The Welcome
Guide (Help › Welcome Guide…) is there when you want a tour.

<div align="center">
  <a href="docs/demo-video/tend-demo.mp4"><img src="docs/demo-video/poster.png" alt="Tend for Mac's Home after answering an agent's question: the answered card has moved to In progress and the agent's panel says Working" width="900" /></a>
  <br />
  <sub>▶ <a href="docs/demo-video/tend-demo.mp4">Watch the 70-second demo</a> — Tend for Mac, then iPhone and iPad (<a href="docs/demo-video/tend-demo-ko.mp4">한국어 자막</a>).</sub>
</div>

### More from the terminal

`tend` opens watch directly when agents are already tracked. Otherwise,
choose **Start task**, view existing terminals, or try the demo. Starting a
task for the first time previews and backs up hook and tmux changes;
cancelling setup also cancels the launch. The agent keeps its own permission
prompts and Tend opens its pane when a first-run or trust question needs an
answer. `tend attend --cycle` goes through every agent that needs you. Run
`tend --help --all` for the full command list. MCP is optional. Tend also
works with herdr on macOS or Linux, and with rmux on Windows 11; see
[Platforms](#platforms).

`tend onboard --quick` is a three-step practice run: open watch, inspect the
agents' states, and jump to the one waiting on you. It makes no agent API
calls and removes its private sandbox on exit.

## The words you need

| Word | What it is |
| --- | --- |
| **Project** | The folder where the code changes. |
| **Task** | One thing you asked for, from the first prompt to its result. The CLI and docs call it *Work*. |
| **Agent** | The coding agent doing the task: a conversation you can return to. |
| **Your turn** | Everything that is waiting on you: a question, an error, a result to accept. |

"Review" can mean three different things. This guide uses:

- **Ask for feedback** — another agent looks at the work (`tend peer`).
- **Accept result** — you decide a result an agent reported (`tend review`, Your turn).
- **View changes** — the Git diff of what changed.

Workspaces, runs, panes, rooms, peers, workers, pipelines, routes and the
fleet are all still there for when you want them; see
[Organize work in tmux](#organize-work-in-tmux) and [docs/WORK_MODEL.md](docs/WORK_MODEL.md).

## Why tend

- **Keeps your setup.** Reads agent state from Claude Code, Codex,
  Antigravity CLI (`agy`) and Copilot CLI hooks and opencode plugin events,
  with screen detection for hook-less agents. Agents you start yourself show
  up too; nothing has to be relaunched through Tend.
- **Tells you who is waiting.** Home's Your turn on Mac, web and phone,
  notifications, the tmux status line and the `tend watch` TUI.
- **Takes you there.** Open the task to answer it, or `tend go` to focus
  the pane blocked longest; `--cycle` tabs through every agent that needs you.
- **Shows what changed.** On Mac, Changes shows the Git diff of an agent's
  folder beside its terminal, and a result an agent reports waits in Your
  turn for you to accept.
- **Grows with you.** Let agents give each other feedback, run a team of
  agents on one task, follow them across hosts, or let one agent drive the
  rest through `tend mcp`. Attention never requires any of it; see
  [Direction](docs/DIRECTION.md).

> [!IMPORTANT]
> Beta. Event ingest, the daemon, CLI, live TUI, desktop notifications,
> stats, and reports work end-to-end, but APIs may still change before 1.0.

## What You Get

| Surface | What it does |
| --- | --- |
| Tend for Mac | Native app that opens on Home (tasks in Your turn / In progress / Finished lanes), plus Explore, Inbox, Ask, Shells, and Files, with a libghostty terminal and notifications; native PTYs remain owned by `tendd`. |
| Tend for iPhone and iPad | Home on your phone: answer questions and decide results, and, if you allow it, see hosts and agents and start new work. Pairs with one dashboard. See [Tend on your phone](#tend-on-your-phone). |
| ChatGPT and Claude (remote MCP) | Ask ChatGPT or Claude.ai what needs you, answer it, and, if you allow it, check hosts and start new work, through the dashboard's `/mcp` endpoint. Each app is approved like a phone. See [Tend from ChatGPT or Claude](#tend-from-chatgpt-or-claude). |
| Tend for Windows | Tray app with a Home window (WebView2) and toasts for what needs you. See [docs/WINDOWS.md](docs/WINDOWS.md#tend-for-windows-the-app). |
| Dashboard | Optional loopback web UI served by `tendd`: Home (the Mac's lanes), Explore (every host's panes), Settings (access, paired devices, sharing), and Explore → Messages with the collaboration graph and sequence; plus [OIDC pane/window sharing](docs/DASHBOARD.md#invite-someone-to-a-pane) with view or prompt permissions. See [docs/DASHBOARD.md](docs/DASHBOARD.md). |
| `tend status-line` | One-line tmux `status-right` summary for the active pane. |
| `tend peek` | `prefix + q` overlay: each pane's live screen dimmed under a box with its handle (`@claude`) and tmux pane id, its agent's state, summary, latest prompt/response, and the prompts waiting in Claude Code's or Codex's queue (`⧗3`) and the Tend requests waiting for it (`inbox 2`); a separate Links panel below shows roles, primary/worker purpose and request/reply state, with full pane IDs and connecting arrows following the real pane layout — including how long ago you last prompted it and which pane was prompted most recently; press a digit to jump, or `|` for a scrollable reader (`Tab` toggles terminal history). |
| `tend sidebar show` | Persistent left/right agent explorer, with matching pane colors and sidebar-aware focus zoom. [Usage](docs/SIDEBAR.md). |
| `tend watch` | Main TUI. Opens on who waits for you and what they ask; `Tab` shows every session, window and pane with previews, prompts and the mailbox. |
| `tend dashboard` | `tend watch` on its Work board: Works first, `P` prompts and `A` interrupts every live agent of the selected Work. |
| `tend go` | Jump to the agent blocked on input/choice/error longest. |
| `tend stats` / `tend stats report` | Local analytics for prompt history, agent state duration, tmux foreground time, and human thinking time. |
| `tend timeline` | Full-screen TUI timeline of agent work, waiting, errors, human interaction, and tmux foreground time. |
| `tend stats activity` | Raw duration ledger query for debugging exactly what fed stats/report. |
| `tend automation` | Rules that act on agent state — the built-in one resumes a session after its usage cap resets. |
| `tend swap` | Restart agents on their own accounts with `--all --to same --when-idle`, or move agents onto another account (configured accounts, or the optional `aas` provider) and resume them in place — the rate-limited ones, named panes, or all. Part of the optional account module (`[modules] accounts`, on when your config already uses accounts). See [docs/ACCOUNT_SWAP.md](docs/ACCOUNT_SWAP.md). |
| BarShelf widget (macOS) | Menu-bar popover summary of active, working, waiting, and error agents, per host (local or SSH). See [docs/WATCH.md](docs/WATCH.md#macos-menu-bar-with-barshelf). |
| Notifications | Optional desktop alerts when agents need attention. |

## Platforms

| | macOS | Linux | Windows 11 (x64) | iPhone and iPad |
| --- | --- | --- | --- | --- |
| `tend` and `tendd` | Homebrew, release archive, source | Homebrew, release archive, source | `install-tend.ps1`, source | no |
| Panes it watches | tmux, herdr, rmux | tmux, herdr, rmux | rmux, or tmux inside WSL2 | no |
| App | Tend for Mac (Homebrew cask, notarized DMG) | none; use the dashboard | Tend for Windows tray app (in the release zip) | Tend for iPhone and iPad (TestFlight, owner's devices only; build it yourself otherwise) |
| Web dashboard | yes | yes | yes | in Safari, or through the app |

Release archives exist for `aarch64-apple-darwin`, `x86_64-apple-darwin`,
`aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu` and
`x86_64-pc-windows-msvc`. None of the apps are
in the App Store, the Mac App Store or winget. The Mac app is signed and
notarized; the Windows binaries are not code-signed.

## More install options

### macOS

The cask (above) installs Tend for Mac: notarized, and updated through
Homebrew since it has no built-in updater. The app carries its own `tend`
and `tendd`, so it works without the formula; `brew install open330/tap/tend`
puts the CLI on your `PATH`.
See [docs/INSTALL.md](docs/INSTALL.md#tend-for-mac).

### Linux

The same Homebrew formula works with Homebrew on Linux (arm64 and x86_64).
Without Homebrew, use the install script [above](#get-started): it puts the
release's `tend` and `tendd` in `~/.local/bin`. The releases need glibc, so
Alpine has to build from source. `tend init` can also install a systemd user
unit for `tendd`.

### Windows

Windows 11 (x64) gets the CLI, the daemon and the tray app from each release,
per user and without administrator rights:

```powershell
irm https://github.com/Open330/tend/releases/latest/download/install-tend.ps1 -OutFile install-tend.ps1
powershell -ExecutionPolicy Bypass -File install-tend.ps1
```

It checks the SHA-256, puts Tend on your PATH, starts tendd at logon and
tend-app with Windows. Run it again to upgrade, or with `-Uninstall` to
remove it. The binaries are not code-signed yet, and there is no winget
package. See [docs/WINDOWS.md](docs/WINDOWS.md#install-a-release) for what
Windows shows about that, and for rmux, which tend needs to see panes.

### From source

Requires Rust 1.89+:

```bash
git clone https://github.com/Open330/tend.git
cd tend
cargo install --path crates/tendd --locked
cargo install --path crates/tend-cli --locked
tend init
```

Verify:

```bash
tend daemon start
tend daemon status
tend doctor --observe
tend status
tend watch
```

### Build Tend for Mac

The native macOS app embeds a libghostty terminal while keeping shells and
agents in `tendd`, so closing the app does not stop them. Ghostty, its Swift
surface, and the required Zig compiler are pinned and verified; Tend builds its
own local XCFramework instead of consuming a prebuilt terminal binary.

```bash
brew install xcodegen
apps/tend-macos/Scripts/build-app.sh --open
```

After building, run `apps/tend-macos/Scripts/smoke-test.sh` for a
non-interactive product smoke test.

See [Tend for Mac](docs/MACOS.md) for the architecture, build inputs, and IPC
contract.

## Tend on your phone

Tend for iPhone and iPad shows Home from one Tend dashboard: what needs you,
what is in progress, and what finished. It is on TestFlight for the owner's
own devices only, not in the App Store; anyone else builds it from
[apps/tend-ios](apps/tend-ios/README.md).

The phone talks to the dashboard, so the dashboard has to be on and
reachable from the phone over HTTPS: keep it on loopback and put a reverse
proxy or tunnel that terminates TLS in front of it (see
[docs/DASHBOARD.md](docs/DASHBOARD.md)). Plain
`http://` works only for loopback addresses (`127.0.0.1`, `localhost` or
`[::1]`), for local and simulator development.

**Pairing.** Enter the dashboard's address in the app. It shows a code such
as `BCDF-GHJK`. In the dashboard, open **Settings → Manage access… →
Devices** and type that code. The phone never receives the dashboard token
and never types into panes; it gets its own key.

**Scopes.** The approving operator picks one:

- **decide** (the default): read and answer questions, and accept or reject
  results, on every host that dashboard covers.
- **operate** (a separate, unticked box): also see each host's state, its
  agents and their latest output, and start **new** work from a host's
  pipelines in a project folder its agents already use. It cannot name or
  stop an existing Work, and starting work needs `[dashboard]
  allow_work_start` on.

**The risk.** Deciding is real authority: an answer can tell an agent to go
ahead. Work started from the phone runs agents with permissions bypassed, as
any `tend work up` does. Approve only a code shown on a device you are
holding right now; a code someone sends you pairs *their* device. A paired
device lasts at most 90 days (30 days unused). **Limit to deciding** or
**Remove** it in the same Devices list the moment you lose it; removing the
approving operator or rotating the dashboard token does not unpair it. The
details are in [docs/DASHBOARD.md](docs/DASHBOARD.md#paired-devices).

## Tend from ChatGPT or Claude

The dashboard can serve a **remote MCP** endpoint, `https://<your
dashboard>/mcp`, so a cloud assistant can read and answer Tend for you.
Examples: "what needs me in Tend?", "answer the deploy question with
yes", "what is rtzr doing?", "start the review pipeline in the api
folder". It is off by default.

1. **Turn it on.** It needs an HTTPS dashboard (the same reverse proxy or
   tunnel the phone uses), `auth = "token"`, and `remote_mcp = true` under
   `[dashboard]`. Restart `tendd`.
2. **Add Tend to the app.** In ChatGPT, use **Plugins** (add a custom MCP
   server); in Claude.ai, use **Settings → Connectors → Add custom
   connector**. Enter the name `Tend` and the URL `https://<your
   dashboard>/mcp`, and choose **OAuth**. Leave the client ID and secret
   empty. ChatGPT's optional icon must be a PNG of at most 10 KB.
3. **Approve it.** The app opens a Tend page with an 8-character code. In
   the dashboard, open **Access → Pair a device**, enter the code, check
   that the name reads `ChatGPT · chatgpt.com` (or `Claude · claude.ai`),
   and **Approve**. Tick **Allow this device to see hosts, agents, and
   recent output** only if the app should get **operate**.

There is **no token to copy**: OAuth hands the app its own key, which you
can **Limit** or **Remove** in **Access → Paired devices** at any time. The
app gets the phone's scopes (**read**, **decide**, opt-in **operate**) and
nothing else: no typing into panes, no Fleet commands, and no secrets.
Answering a question is real authority, just as it is from the phone.
Setup, troubleshooting and the protocol are in
[docs/REMOTE_MCP.md](docs/REMOTE_MCP.md)
([한국어 가이드](docs/REMOTE_MCP.ko.md)).

## Advanced: learn tmux and `tend watch`

[Try tend in your browser](https://open330.github.io/tend/learn/) before installing.
Type directly in the terminal and follow one key at a time.

| Start here | What you can try |
| --- | --- |
| [tmux basics](https://open330.github.io/tend/learn/?track=basics) | Attach to a prepared session from a normal shell, learn session → window → pane, move and zoom panes, and switch windows. |
| [Watch and collaboration](https://open330.github.io/tend/learn/?track=attention) | Answer a waiting agent, request a review, and read the reply in the mailbox. |
| [Workspace navigation](https://open330.github.io/tend/learn/?track=workspace) | Browse and search the watch tree to connect to sessions, windows, and panes. |
| [Inspect a screen](https://open330.github.io/tend/learn/?track=inspect) | Use previews, raw terminal output, inspector sizing, and help. |
| [Free exploration](https://open330.github.io/tend/learn/?track=free) | Explore several sessions and windows with the shortcut reference alongside. |

When a continue action appears, press **Alt + Enter** (Option + Return on Mac)
to advance without clicking. Switching guides keeps the same terminal and
request history. This is a browser-local simulation; it runs no real shell commands or agent API calls.

tmux, [rmux](https://rmux.io) and [herdr](https://herdr.dev) can be observed
at the same time; zellij has a CLI baseline.

<div align="center">
  <img src="docs/demo.gif" alt="tend watch: seventeen agent sessions on one screen with the ones that need you first, the inspector, and tend attend jumping to the agent in error" width="900" />
  <br />
  <sub><code>tend watch</code> — the fleet, the inspector, and <code>tend attend</code>.</sub>
</div>

`tend onboard` is the full 16-step tour in real tmux;
`tend onboard --quick --print` shows the short written guide. To take the
full tour without installing, run it in a throwaway tmux server. The script
runs the real `tend onboard` from a checksum-verified copy of the release
binary, deletes it on exit, and never touches your existing tmux server. It
needs network access and a supported release platform; the live tour also
needs tmux. `tend onboard --print` gives a non-interactive guide.

```bash
curl -fsSL https://raw.githubusercontent.com/Open330/tend/main/scripts/onboard.sh | sh
```

## Organize work in tmux

Optional: you can keep using your own tmux layout. If you want tend to manage
where agents run as well, it gives tmux a work model.

Tend treats tmux as a work execution adapter, not just a collection of terminal
panes. The durable logical model is Workspace → Work → Run → Agent session:

| tmux object | Tend meaning | How it is used |
| --- | --- | --- |
| **session** | Workspace execution context | Contains active Run windows for one managed workspace. |
| **window** | One active Work Run | Carries a link to stable Work identity and cwd; closing it ends the Run. |
| **pane** | Agent execution surface | Binds an implementer, reviewer, or helper Agent session to that Run. |

The intended workflow is equally direct:

1. Start a work ID once; Tend creates or reuses the workspace session, creates
   its work window, and starts the first agent pane.
2. Add implementer, reviewer, or helper agents as additional panes in that
   Work Run. Other Work items use sibling Run windows.
3. Observe, preview, message, and control those agents through `tend watch`,
   or let an agent use the same policy through `tend mcp`.
4. Close an agent pane, work window, or whole workspace session explicitly.
   Tend refuses to terminate unmanaged tmux objects.

An optional Linear/GitHub/Jira issue is a reference attached to Work, not the
Work identity or local board stage. See [the Work domain model](docs/WORK_MODEL.md).
In short: **Workspace → Work → Run → Agent session**, with tmux as the current
binding. Run `tend onboard` for one continuous safe scenario.
It creates a private throwaway tmux server, daemon, and mailbox, then lets you
type `tmux new-session`, see the hierarchy, prove detach/attach persistence,
start sandboxed agents, and use the real Tend watch, attend, and messaging
workflow. It never touches your existing tmux server and removes the sandbox on
exit.

### Clear a stale agent record

Reinstalling Tend preserves its registry. A cmux record can outlive the agent
because cmux observation is partial; an unseen surface does not prove an exit.
`tend registry prune` only removes orphan rows without a pane, surface, or pid.
For a stale record that still carries a pane, find its `agent_session_id` in
`tend status --json`, then run:

```sh
tend registry forget <agent_session_id>
# Add --yes to skip the confirmation.
```

This removes exactly one registry row without stopping its process or terminal.
Later hooks or scans may register an active agent again. Prompt history is kept.

### Ask for human attention

An agent can run `tend msg attention "Approve staging deployment?" --action approval`,
or use the `tend_request_attention` MCP tool. Required approval, choice, and
information requests appear in Tend for Mac's Attention, Inbox, Dock badge, and
notifications across connected Fleet hosts. A response on one client resolves
the same durable request on other connected clients. See [Fleet setup](docs/FLEET.md#human-attention-across-clients).

### Collaborate from `tend watch`

<div align="center">
  <img src="docs/demo-collab.gif" alt="tend watch: the collaboration mailbox, messaging the session under the cursor, and asking claude a headless question" width="900" />
  <br />
  <sub><code>M</code> mailbox · <code>m</code> message the row under the cursor · <code>a</code>/<code>A</code> headless ask.</sub>
</div>

The model is simple: **one tmux window is one room**. Interactive watch and
dashboard messages are sent by the operator console, so either popup can be
opened from an agent or a spare shell pane. Agent-initiated MCP and `tend msg`
requests still use that agent's pane identity.

One-time setup: add the following to `~/.config/tend/config.toml`, restart
`tendd`, and run `tend init` to install the `prefix+s` watch popup.

```toml
[collaboration]
enabled = true
wake = "idle_only"
# Default: deliver operator messages directly; keep agent messages as notices.
wake_payload = "operator_full"
```

Install shared collaboration instructions, the symlinked skill, and MCP for
detected Codex, Claude Code, and Antigravity CLI (`agy`) installations, then
restart running agents.
The standard preset includes this setup.

```bash
tend init --component agent-instructions,agent-skills,agent-mcp
```

Init adds Codex's required pane environment forwarding to `[mcp_servers.tend]`
while preserving existing variables and other settings:

```toml
env_vars = ["RMUX", "RMUX_PANE", "TMUX", "TMUX_PANE", "TEND_SOCKET"]
```

Tend also recovers the pane from process ancestry across active pane backends
for existing default-endpoint Codex registrations, so older setups fail safely
rather than appearing paneless.

See [Global agent integration](docs/AGENT_INTEGRATION.md) for canonical paths,
updates, and removal; [MCP setup](docs/MCP.md) also covers manual registration.

Connected agents are told that room peers can serve as read-only reviewers or
narrowly scoped execution subagents.

You can call a colleague directly from a connected Claude or Codex
conversation. The agent maps the mention to Tend's durable peer-call tool:

```text
@peer review the current changes
@codex /review-plan-feedback using commit abc123 as context
@peer's report: summarize it and apply only valid advice
```

`@peer` and `@tend-peer` are reserved for Tend collaboration. New requests use
the peer-call tool; references to an existing peer report use the durable
mailbox report tool and never imply a GitHub PR without an explicit PR reference.
`@peer` chooses a healthy same-window agent deterministically; `@claude`,
`@codex`, `@agy`, `@alias`, and `role:name` narrow the target. Calls default
to `REVIEW · READ-ONLY`. Executing changes requires an explicit task
authorization, and creating a new agent pane requires a separate confirmation.
Restart an already-running agent after upgrading Tend or changing registered
skills so its MCP process loads the new tool and templates.

Agents reported as synthetic by `tend doctor` are omitted from collaboration
until a hook event establishes a stable session identity. Submit a prompt or
restart that agent, then check again.

Then:

1. Run two agents in two panes of the same tmux window.
2. Press `prefix+s` from any pane and select the recipient's session, window,
   or pane. Parent rows resolve to the lowest numeric live agent and show the
   exact target in the composer title.
3. Press `m`, type the request, and press `Enter`. At any point in the draft,
   `/` opens reusable skills registered with `tend skill add`; selection inserts
   at the cursor and a second `Enter` sends. Press `M` to read and reply from
   the mailbox.

Press `prefix+M` from an agent pane, or `Alt-M` on its row in local watch, to
move it into a new session/window or an existing window without restarting.
The shared menu supports destination search, follow/stay, split direction,
and undo. On a window row, `Alt-M` moves every pane and the layout together;
`Ctrl-W` in the popup switches pane/window scope. See [moving a running agent](docs/WATCH.md#move-a-running-agent).

The default tmux prefix is **Ctrl and b together, then release both keys**.
Press `s` next to open watch. Inside watch, use these keys without the prefix:

| Key | Action |
| --- | --- |
| `j` / `↓`, `k` / `↑` | Select the next / previous item |
| `h` / `l`, `←` / `→` | Move to a parent or child |
| `/` | Search agents and workspaces |
| `Enter` | Connect to the selected target |
| `o` | Preview the selected pane |
| `m` | Compose a message |
| `M` | Open the mailbox |
| `?` | Show all keyboard shortcuts |
| `q` | Close watch and return to the original pane |

`M` on a window combines its room; on a session it combines all windows and
groups the read-only history by window. On the collaboration screen, `v`
toggles the newest-first table and chronological sequence (`tend watch
--screen collab --collab-layout sequence` starts there directly). The web
dashboard adds a cross-room node-edge graph, sequence drill-down, filters, and
cursor pagination. Durable history is indexed in `collaboration.sqlite3`; an
existing `collaboration.json` is imported once and retained as a migration
backup until you remove or archive that duplicate copy.

For request/reply details, see
[docs/COLLABORATION.md](docs/COLLABORATION.md); for skill registration and
composer controls, see [docs/WATCH.md](docs/WATCH.md).

For install modes, `tend init` presets, systemd, manual hook wiring, and
rollback details, see [docs/INSTALL.md](docs/INSTALL.md).

## Core Commands

Managed tmux policy binds a workspace context to a session, an active Work Run
to a window, and an Agent session to a pane. `tend onboard` teaches that mapping
in sixteen live steps on a private sandbox. You create a real session and
window, inspect the tree, detach and reattach, split a pane and let the tour
bring up two scripted agents, then use real `tend watch` — including the
`j`/`k`, `Enter` and `?` keys it is driven with — `tend attend`, and `tend msg`
against a real sandbox mailbox. The narration observes tmux and Tend state; it
does not intercept your keys. Korean is selected automatically for a Korean
locale, can be requested with `--lang ko`, and can be toggled with `F2` during
the tour. `--print` emits the same sixteen-step workflow without starting tmux.

| Command | Purpose |
| --- | --- |
| `tend status [--all\|--flat\|--json] [-v]` | What needs you: your turn (decisions and agents waiting on you), working agents, and one `Idle (N): … today · Earlier (M)` line for the rest (Earlier = idle over a day, as on Home). A prompt that is tend's own delivery marker reads as the task's title or sender. `--all`: every agent as a session / window / pane tree; `--flat`: one row per agent; `--json`: the versioned snapshot, unchanged. `-v` shows prompts as delivered and lists where each row's state came from (`hook`, `provider_record`, `~screen`, `~timing`, …; `~` marks a heuristic). |
| `tend review waiting ID --recheck RFC3339 [--note TEXT]` | Record work happening outside Tend. The asker sees the update. The re-check is the earliest of the chosen date, 30 days from now, and the decision deadline. The question also returns when the asker updates it or with `tend review waiting ID --clear`. |
| `tend your-turn [--filter questions\|approvals\|results]` | Show the decision queue or one category. `tend review queue` also opens this queue. |
| `tend messages list --mailbox sent` | See sent commands and their replies. `tend msg` is also available. |
| `tend watch [--view session\|window\|pane] [--fold-earlier]` | Who waits for you first; `Tab`, or one of these options, opens the live workspace → work → agent tree. Older sessions and their agents appear by default. Shift+E toggles the age fold, and Shift+P toggles agents without panes. |
| `tend dashboard [--since today]` | The watch Work board: per-agent and Work-wide prompt/interrupt, messages and mailbox as an agent, collaboration counts, and an ACT/WACT summary. |
| `tend attend [--cycle] [--list]` | Focus or list agents needing attention. |
| `tend status-line [--pane %N]` | tmux status-line output. |
| `tend peek [--plain] [--expanded]` | Per-pane overlay for the current tmux window; `--plain` prints it as text. The overlay is a tmux popup, so where nothing can draw one — a front-end that attaches no client (cmux), or a control-mode client (`tmux -CC` — amux, iTerm2) — peek prints the text report instead and says why on stderr. |
| `tend recap [--pane %N]` | Recent prompts from retained disk history. |
| `tend agent search 'question'` / `tend agent read EVENT_ID` | Search historical Claude/Codex conversations and commands with a Korean/English question, then inspect surrounding evidence and paired tool results. [Guide](docs/AGENT_RECORDS.md). |
| `tend peers` / `tend identity` / `tend msg` | Discover and name same-window agents, then exchange durable request/reply messages. |
| `tend workers [--idle-hours N] [--json]` | List every worker tend launched for peer work, across all rooms: state, observed idle time, open requests, and flags (`error` = never reused, so a replacement may be spawned; `long-idle`; `possible-overlap`, informational). Read-only; only sessions positively known to be workers are listed. It also lists launches still holding capacity without a registered worker; `tend workers release <launch-id> --reason <why>` frees an uncertain one after you check its launcher stopped (refused while a live process still matches; audited; never stops a process). `tend doctor` summarises the same findings. |
| `tend skill add/list/show/remove` | Manage reusable `/` prompt templates for watch/dashboard messages, watch ask, and MCP peer calls. |
| `tend fleet host add/list/label/annotate/doctor` | Manage physical SSH nodes and Kubernetes-style labels/annotations. |
| `tend fleet status/watch/capture/send/attach` | Central host → session → window → pane(agent) observation and control. |
| `tend stats --since today` | Focused WACT/ACT/WORK/WAIT summary; group by day/project/agent/session. Add `--graph` for graph-only WACT over time or `--verbose` for diagnostic columns. |
| `tend stats report --since week` | All breakdowns (day/project/agent/session) as focused ACT/WACT tables; add `--json` or `--markdown` to export. |
| `tend timeline --since today` | Interactive session-grouped timeline; filter with `--session main` / `--agent codex`, sort with `--sort waiting`, or use `--view heatmap`. |
| `tend stats activity --type agent\|tmux\|human` | Raw activity ledger intervals. |
| `tend registry sync` / `prune` / `forget` / `panes` | Backfill the registry, drop orphan rows, forget an exact agent session, or list pane hosts. |
| `tend proc register --name X [--pid N]` | Surface an arbitrary background process (script, game, automation loop) as a pid-tracked row in `tend status`. |
| `tend proc run --detach --name X -- <cmd>` | Run a command in a tend-owned PTY; it also appears in `tend status` as a task. `tend proc attach/detach X` reconnects or leaves it. |
| `tend agent start --agent codex [--host auto\|native\|tmux]` | Start an allowlisted agent. `auto` uses tmux inside tmux and a tend-owned PTY in a plain terminal. |
| `tend work init` | Describe a work pipeline in your own words; an agent writes the `[ticket]`/`[[route]]`/`[pipeline.*]` config, validated and shown before anything is written. |
| `tend work compose "implementer in claude, reviewer in codex after it"` | Draft one pipeline from a description without writing anything: the reply is the same JSON `tend work pipeline set --from-json` accepts, validated like it, so Tend.app can show it for review first. |
| `tend ask providers` / `tend ask provider add anthropic-work --engine anthropic` / `tend ask provider use codex` | List the Ask providers with what each needs, and compose the list: an instance names its engine (Claude Code, Codex, Antigravity CLIs; Anthropic, OpenAI APIs; Apple Intelligence on a Mac, with no key), its model, and its own key variable, so several keys for one engine can coexist. `use` makes one the default and saves it as `[ask] agent`. |
| `tend automation list` / `tend automation test resume-after-limit` | Inspect the rule engine and see what a rule would do right now without firing it. A rule reacts to an agent event (a session limit, a wait for input, an idle stretch) after a delay, with guards that a rule cannot opt out of. See [docs/AUTOMATION.md](docs/AUTOMATION.md). |
| `tend config show` / `tend config set --from new.toml` | Read and replace the daemon's `config.toml` through tendd, which parses and validates before writing. Tend.app's Settings › Advanced edits the same file the same way. |
| `tend work preset apply solo --route '.*'` | Write a built-in pipeline (`solo`, `pair`, `triad`) into `config.toml` without an agent turn; `tend work options --json` prints the routes, pipelines, skills, and presets a launcher can offer. |
| `tend work up eng-1234 --body "..."` | Resolve the ticket, route it to a workspace, and create whichever pipeline agent panes are missing — delivering the request to the ones already running. Re-running converges; also `tend_start_work` over MCP. See [docs/PIPELINE.md](docs/PIPELINE.md). |
| `tend work start tend-onboarding --workspace tend --agent codex ...` | Create/reuse workspace session `tend`, create/reuse its work window, and add an agent pane. |
| `tend workspace list/show/view/close` | Inspect, give the current terminal an independent grouped view of, or explicitly close workspace/project sessions. |
| `tend window rename NAME` | Give a tmux window a stable normalized name, or restore process-based naming with `--auto`. |
| `tend work list/show/close [--workspace tend]` | Inspect Work and its current Run binding, or explicitly close that Run window. |
| `tend agent start --host tmux --workspace tend --work tend-onboarding ...` | Add an allowlisted agent pane to one managed tmux Work window; also exposed as MCP `tend_start_agent`. |
| `tend agent control (--pane %N\|--session pty-N) --action interrupt` | Interrupt or explicitly terminate one managed tmux pane or tend-owned PTY agent session. |
| `tend onboard [--tour live] [--lang auto\|en\|ko]` | Sixteen live steps on a throwaway tend: real tmux, watch, attend, and mailbox. Refuses to nest inside an existing tmux session. `F2` switches language, `--no-quiz` offers `F12` immediately, and `--print` emits the written guide. |
| `tend automation list/test/log` | Rules that watch agent state and act on it — resume a session once its usage cap resets, nudge an idle agent, interrupt a stuck one. Ships enabled with no rules; `pause`, `cooldown`, per-rule hourly caps, a fire-time re-check, and a durable ledger keep it from running away. See [docs/AUTOMATION.md](docs/AUTOMATION.md). |
| `tend mcp` | MCP stdio server so a coding agent can orchestrate tend — inspect agents, send prompts, capture panes, wait for changes (`claude mcp add --scope user tend -- tend mcp`, see [docs/MCP.md](docs/MCP.md)). |
| `tend snapshot` | Capture this multiplexer's workspace — sessions, windows, panes, geometry, working directories, each pane's own command line, and tend's Work, workspace and role/task/alias marks — into `$XDG_DATA_HOME/tend/snapshots`. |
| `tend restore [DIR] [--run]` | Rebuild a workspace from a snapshot, marks included: sessions and windows it creates get their workspace and Work back and their panes their role, task and alias (never a worker grant, never on top of marks a target already has, and never onto a session that was already there). Prints the plan unless `--run`, because restoring into a server that still has those sessions adds panes rather than replacing them. `--boot` is the login-hook form: it restores only into a server with no sessions, starting it if needed — `tend init --component restore-at-login` registers it with systemd, launchd or Task Scheduler. |
| `tend reload mcp [--codex-home DIR]` | Ask the existing Codex app-server to refresh all configured MCP connections for that profile. It reports queued acceptance and connection verification; exit 2 means refresh is pending, unverified, or still needs a client-side reconnect it lists (a standalone Codex CLI is named with its session id to resume). It does not restart panes or app-server. `--all` targets discovered stale shared Codex profiles; `--dry-run` previews scope. |
| `tend reload mux [--snapshot DIR]` | Explicit name for the full multiplexer reload below. |
| `tend reload [--snapshot DIR]` | Snapshot, restart the multiplexer, and put the workspace back — the way to pick up a new tmux/rmux build without rebuilding thirty panes by hand. Run it from outside the server it restarts; a pane tend tracked comes back on its own conversation, and an agent the reload cut off mid-turn is sent `continue` once it has resumed (`--continue TEXT` to change it, `--no-continue` to skip). |
| `tend init` | Interactive install/uninstall wizard. |
| `tend doctor [--observe [--self-test]] [-v]` | Setup diagnostics. `--observe` answers "can Tend see my agents?", read-only: per provider, hook installed and the last event's age; per pane, observed, seen without hooks, or not observed, with why and the fix. `--self-test` builds a private tend (its own tendd, socket, data and tmux server, the live tour's sandbox), makes a stand-in agent wait there, runs the real `tend go` from another pane and checks which pane tmux made active, then tears it all down; any failed step fails the command. |
| `tendd` | Daemon process. |

Common stats queries:

```bash
tend stats --since today --group-by session
tend stats --since yesterday --group-by project
tend stats report --since last-week
tend timeline --since today --session main
tend timeline --since today --exclude-session 'monitor*'
tend stats --since month --exclude-pane '%42' --exclude-session 'monitor*'
tend timeline --since today --group-by kind --sort waiting
tend timeline --view heatmap --since 12w
tend timeline --day 2026-06-06
tend stats activity --since today --type human
```

`--since` accepts `today`, `yesterday`, `week` for a rolling 7-day window,
`month` for a rolling 30-day window, `last-week` / `"last week"` for the
previous Monday-Sunday calendar week, `last-month` / `"last month"` for the
previous calendar month, rolling durations like `24h`/`7d`/`4w`, local dates
like `2026-06-06`, RFC3339 timestamps, and `all`. See
[docs/ACTIVITY.md](docs/ACTIVITY.md) for ledger semantics, including
`HUMAN`, `THINK`, and `ACT`.

`tend stats`, `tend stats report`, and `tend timeline` also accept
`--exclude-pane` and `--exclude-session` for long-lived monitoring scopes.
Patterns are case-sensitive and support `*` and `?`, e.g.
`--exclude-session 'monitor*'`.

## Supported Agents

**Hook-based (authoritative).** These wire into their existing hook/event
systems, so tend gets exact state transitions:

| Agent | Status | Config |
| --- | --- | --- |
| Claude Code | Supported | `~/.claude/settings.json` |
| OpenAI Codex | Supported | `~/.codex/config.toml` |
| Google Antigravity CLI (`agy`) | Supported | `~/.gemini/config/hooks.json` — [details](docs/ANTIGRAVITY.md) |
| opencode | Supported (plugin events) | `~/.config/opencode/plugins/tend.ts` (1.x), `plugins/tend/tui.ts` (2.x) — [details](docs/OPENCODE.md) |
| GitHub Copilot CLI | Supported (watched, not launched) | `~/.copilot/hooks/tend.json` — [details](docs/COPILOT.md) |

The Google Gemini CLI is no longer supported; use its successor, the
Antigravity CLI. `tend init` removes the hooks an older tend wrote into
`~/.gemini/settings.json`, and `tend doctor` points out any that remain.

The daemon also reads Codex session-rollout logs every two seconds to recover activity and
turn completion when hooks miss an update. Quota percentages and credits are
telemetry; an actual limit failure is needed before showing a quota error.

**Screen-detected (fallback).** Agents with no hooks are classified from
their pane contents via TOML manifests — bundled for `agy`, `codex`, `cursor-agent`,
`amp`, `copilot`, `aider`, and `goose`, extensible per user. Hooks win when
present, with one carve-out: `agy` fires no hook for an approval prompt, so its
panes stay screen-inferred for that one signal. See
[docs/SCREEN_DETECTION.md](docs/SCREEN_DETECTION.md).

On [herdr](https://herdr.dev) hosts, tend additionally surfaces every
agent herdr's own detection sees, with no manifest needed.

## Fleet Hosts

Run tendd locally as a central controller for this machine and several
SSH-reachable machines. The controller appears immediately as the `local`
node, without Fleet configuration. Each physical node keeps its own stable UUID and label/annotation metadata;
the controller maintains one persistent outbound SSH stdio relay and an
independent last-known cache per node. `observe` is the default, while
`control` must be granted per host. No remote TCP listener is opened.

```bash
tend fleet status --why --json            # queue counts by kind, action, age and host
tend fleet status                         # local is already present
tend fleet status -L environment,region   # opt-in label columns
tend fleet status -o wide                 # hostname/version/latency when space permits
tend fleet host label local environment=development
tend fleet host add dev tend-devbox --label environment=development --mode observe
tend fleet host doctor dev
tend fleet watch
# equivalent entry point: tend watch --fleet
# `tend init` also binds this view to tmux prefix+S (local watch stays prefix+s)
# with only local, this is the full native watch with no redundant host row
```

See [docs/FLEET.md](docs/FLEET.md) for selectors, TUI controls, security,
performance, MCP tools, and dashboard APIs.

## Pane Backends

tend observes agents across terminal-multiplexer backends and can watch
several at once (e.g. during a tmux→herdr migration):

| Host | Status | Notes |
| --- | --- | --- |
| tmux | Full | The default backend. |
| [rmux](https://rmux.io) | Initial CLI backend | Pane discovery, capture, focus, and targeted input; see [docs/RMUX.md](docs/RMUX.md). The host on native Windows — see [docs/WINDOWS.md](docs/WINDOWS.md). |
| [herdr](https://herdr.dev) | Full | Via herdr's socket API; see [docs/HERDR.md](docs/HERDR.md). |
| cmux | Labs (adopt-only) | Identifies the current surface from hook env, focuses it and sends targeted text; no full inventory, pid map or capture. See [docs/CMUX.md](docs/CMUX.md). |
| zellij | Labs (adopt-only) | Observes hooked panes and jumps to them; no capture or send. The planned WASM plugin was dropped. |

See [docs/MULTI_HOST.md](docs/MULTI_HOST.md) for observing multiple hosts
simultaneously.

## More Docs

| Topic | Doc |
| --- | --- |
| Install and wiring | [docs/INSTALL.md](docs/INSTALL.md) |
| Onboarding and work/agent policy (한국어) | [docs/ONBOARDING.ko.md](docs/ONBOARDING.ko.md) |
| Work pipelines (`tend work up`) | [docs/PIPELINE.md](docs/PIPELINE.md) · [한국어](docs/PIPELINE.ko.md) |
| MCP control plane (`tend mcp`) | [docs/MCP.md](docs/MCP.md) |
| ChatGPT and Claude.ai (remote MCP) | [docs/REMOTE_MCP.md](docs/REMOTE_MCP.md) · [한국어](docs/REMOTE_MCP.ko.md) |
| herdr host support | [docs/HERDR.md](docs/HERDR.md) |
| rmux host support | [docs/RMUX.md](docs/RMUX.md) |
| Native Windows (install, rmux, the tray app) | [docs/WINDOWS.md](docs/WINDOWS.md) |
| Tend for Mac | [docs/MACOS.md](docs/MACOS.md) |
| Tend for iPhone and iPad (build and test) | [apps/tend-ios/README.md](apps/tend-ios/README.md) |
| Paired devices (phone pairing and scopes) | [docs/DASHBOARD.md#paired-devices](docs/DASHBOARD.md#paired-devices) |
| Multi-host observation | [docs/MULTI_HOST.md](docs/MULTI_HOST.md) |
| Physical SSH fleet | [docs/FLEET.md](docs/FLEET.md) |
| Antigravity CLI (`agy`) support | [docs/ANTIGRAVITY.md](docs/ANTIGRAVITY.md) |
| Screen-manifest detection | [docs/SCREEN_DETECTION.md](docs/SCREEN_DETECTION.md) |
| Live TUI and prompt composer | [docs/WATCH.md](docs/WATCH.md) |
| CLI dashboard | [docs/DASHBOARD_CLI.md](docs/DASHBOARD_CLI.md) |
| Stats, reports, activity ledger | [docs/ACTIVITY.md](docs/ACTIVITY.md) |
| Timeline TUI and dashboard graph | [docs/TIMELINE.md](docs/TIMELINE.md) |
| Configuration reference | [docs/CONFIGURATION.md](docs/CONFIGURATION.md) |
| Web dashboard | [docs/DASHBOARD.md](docs/DASHBOARD.md) |
| External sinks | [docs/SINKS.md](docs/SINKS.md) |
| Zellij plan | [docs/ZELLIJ.md](docs/proposals/ZELLIJ.md) |
| Architecture and development | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| Agent collaboration | [docs/COLLABORATION.md](docs/COLLABORATION.md) |

## Development

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

## License

MIT OR Apache-2.0.

The third-party product logos in `apps/tend-macos/Resources/Assets.xcassets/AgentLogos` are trademarks of their owners and are not covered by this licence; see [AgentLogos-NOTICE.md](apps/tend-macos/Resources/AgentLogos-NOTICE.md).

### Peek expanded reader

Inside peek, press `|` to read the active pane in fullscreen. Use `j/k`, arrows, `PgUp/PgDn`, or `Home/End` to scroll; `n/p` changes panes, `r` refreshes the reading snapshot, `|`/`Esc` returns to the overlay, and `q` closes it. `Tab` switches between saved agent text and terminal history. Saved responses may be capped at ingestion; terminal history includes everything tmux still retains, but cannot recover discarded scrollback.

`tend peek --expanded` opens the reader directly. Existing tmux `prefix + |` split bindings are preserved. To assign that key to the reader instead:

```tmux
bind-key | display-popup -B -E -w 100% -h 100% -x 0 -y 0 "tend peek --expanded"
```

---
<p align="center"><sub>Part of <a href="https://github.com/Open330">Open330</a> · open source tools for AI-agent workflows · <a href="https://open330.github.io">open330.github.io</a></sub></p>
