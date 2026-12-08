# Antigravity CLI (`agy`)

Google's Antigravity CLI succeeded the Gemini CLI, which Google retired for
consumer tiers in June 2026. tend no longer supports the Gemini CLI; agy is the
supported way to run Gemini models under tend. agy keeps the `~/.gemini`
directory, but none of the hook wiring the Gemini CLI used carries over:

| | Gemini CLI (retired) | Antigravity CLI (`agy`) |
| --- | --- | --- |
| Hook config | `hooks` key inside `~/.gemini/settings.json` | its own `~/.gemini/config/hooks.json` |
| Events | `SessionStart`, `BeforeAgent`, `AfterAgent`, `BeforeTool`, `AfterTool`, `Notification`, `SessionEnd` | `SessionStart`, `PreInvocation`, `PostInvocation`, `PreToolUse`, `PostToolUse`, `Stop` |
| Payload | snake_case, `session_id` | camelCase protojson, `conversationId` |
| tend hook | `tend hook gemini` (now a silent no-op) | `tend hook agy` |

Hooks written into `settings.json` make agy log
`loaded 0 named hooks from 0 hooks.json file(s)` and carry on, so agy needs its
own init component. If an older tend wired the Gemini CLI on this host,
`tend init` removes those `settings.json` entries and leaves the rest of the
file, and agy's `hooks.json`, alone. `tend doctor` reports any that remain.
Rows and rules an older tend stored under the `gemini_cli` kind still load: a
row decodes as `unknown`, and a rule's `gemini_cli` agent filter matches no
agent.

## Install

```sh
tend init --component agy-hooks
tend doctor          # → "Hooks · Antigravity — hook installed in …"
```

That writes a single `tend` key into `~/.gemini/config/hooks.json`:

```json
{
  "tend": {
    "SessionStart":   [{ "type": "command", "command": "tend hook agy --event session_start",   "timeout": 10 }],
    "PreInvocation":  [{ "type": "command", "command": "tend hook agy --event pre_invocation",  "timeout": 10 }],
    "PostInvocation": [{ "type": "command", "command": "tend hook agy --event post_invocation", "timeout": 10 }],
    "Stop":           [{ "type": "command", "command": "tend hook agy --event stop",            "timeout": 10 }],
    "PreToolUse":  [{ "matcher": "*", "hooks": [{ "type": "command", "command": "tend hook agy --event pre_tool_use",  "timeout": 10 }] }],
    "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "tend hook agy --event post_tool_use", "timeout": 10 }] }]
  }
}
```

`hooks.json` is keyed by hook **name**, so tend owns exactly one top-level key.
Entries written by agy's own `/hooks` command, by plugins, or by hand are never
touched, and `tend init --uninstall --component agy-hooks` drops only the `tend`
key.

`tend doctor` reports this line only when agy is actually installed, and it
requires **all six** events to be wired — a block left over from an older tend
reports as broken rather than healthy, because a partial block yields a row
that never shows a prompt or a tool.

Two shapes matter and are easy to get backwards: `PreToolUse`/`PostToolUse`
wrap their handlers in a `{matcher, hooks[]}` group, while the lifecycle events
take a flat handler list. A handler in the wrong shape is dropped without an
error.

> **agy caches hooks in a long-lived backend process.** Editing `hooks.json`
> does not take effect in an agy session that is already running — restart it.
> The same cache means a stale hook can outlive the file that declared it.

## Global agent integration

The `agent-mcp`, `agent-instructions`, and `agent-skills` components (see
[Global agent integration](AGENT_INTEGRATION.md)) cover agy as well as Codex
and Claude Code, so an agy session can use Tend's MCP tools — peer requests,
`tend_request_attention`, the inbox — and knows when to use them:

```sh
tend init --component agent-instructions,agent-skills,agent-mcp
agy mcp list         # → tend  stdio  enabled  tend mcp
```

| Component | File agy reads |
| --- | --- |
| `agent-mcp` | `mcpServers.tend` in `~/.gemini/config/mcp_config.json` |
| `agent-instructions` | a managed block in `~/.gemini/GEMINI.md` (agy's global rules) |
| `agent-skills` | `~/.gemini/config/skills/tend-collaboration` → the shared bundle |

The MCP entry is what `agy mcp add tend tend mcp` would write, minus the
`"disabled": false` agy adds; agy infers `stdio` from `command`. agy starts
stdio servers with its own environment, so `TMUX_PANE`, `TEND_SOCKET`, and the
rest reach `tend mcp` without an `env` block. agy creates `mcp_config.json` as
an empty (0-byte) file, which tend treats as no servers. Other servers and
their `disabled` flags are kept, the file is backed up before each edit, and
uninstall restores whatever `tend` entry was there before. `tend doctor` lists
the agy files with the other agent integration checks, and reports a `tend`
server turned off with `agy mcp disable tend`. The `"disabled": false` that
`agy mcp add` writes counts as the same entry, so re-adding it natively keeps
it Tend-owned. agy's records in the ownership manifest stay readable by older
Tend releases (they see a Claude-format JSON entry), so rolling back Tend does
not break `tend init --uninstall` or `tend doctor`.

agy also discovers skills in `~/.agents/skills`, where the Codex adapter links
the same skill; the `~/.gemini` copy takes precedence, so it loads once. Like
hooks, MCP servers and rules load when an agy session starts: restart running
sessions.

## Global Ask

Open `agy` on the daemon host and sign in once. With Ask enabled, select
**Antigravity CLI (agy)** in Tend for Mac or ask from the terminal:

```sh
tend ask --agent agy "Outline how the test suite is organized"
```

Tend runs Antigravity in headless plan mode with the terminal sandbox
requested. Follow-up questions reuse the exact Antigravity conversation
linked to that Ask conversation. See
[Antigravity headless mode](https://antigravity.google/docs/cli/headless).

## Event mapping

| agy event | tend event | Row effect |
| --- | --- | --- |
| `SessionStart` | `Started` | `Idle`. Fires on a new session only — `agy -c` resumes without it. |
| `PreInvocation`, `invocationNum == 0` | `PromptSubmitted` | `Working`, prompt read from the transcript |
| `PreInvocation`, `invocationNum > 0` | `Heartbeat` | keeps the row warm, refreshes `model` |
| `PreToolUse` | `ToolStarted` | `Working`, tool name from `toolCall.name` |
| `PostToolUse` | `ToolCompleted` | `success` from a non-empty `error` |
| `PostInvocation` | `Heartbeat` | refreshes `model` |
| `Stop` (normal) | `TurnStopped` | `Idle`, response read from the transcript |
| `Stop` (`terminationReason: ERROR`, or non-empty `error`) | `NotificationFired{Error}` | `Error` until the next prompt |

### Turn boundaries

`invocationNum` counts model calls **within one turn** and resets to `0` for
each new user request — verified against agy 1.1.17 across a two-turn session,
where one turn ran four invocations. `PreInvocation` at `0` is therefore the
only place a prompt may be reported; treating every invocation as a turn start
would restate the prompt once per model call.

### Prompts and responses come from the transcript

No agy payload carries prompt or response text — they carry a `transcriptPath`.
tend reads the tail of that JSONL: the last `USER_INPUT`/`USER_EXPLICIT` step
(unwrapped from agy's `<USER_REQUEST>` envelope) for the prompt, and the last
`PLANNER_RESPONSE` step with string `content` for the response. Both fail
silently — a hook runs synchronously inside agy's loop, so a missing or
malformed transcript must cost a blank cell, never a stall.

## Attention comes from the screen

agy fires no hook when it puts an approval prompt up, so nothing in the event
stream can say "this agent is waiting on you" — the single most important thing
tend exists to report.

Normally hooks are absolute: `tendd` skips screen inference entirely on any
pane a live hook row owns. agy is the one documented exception. Its rows are
classified **attention-blind** (`AgentKind::hooks_report_attention` is `false`),
and for those the screen detector keeps running and contributes exactly one
signal — applied to the **real** row, never a second synthetic one:

| Screen says | Row is | Result |
| --- | --- | --- |
| `Blocked` | not waiting, not `Error` | → `WaitingInput` |
| `Idle` | waiting | → `Idle` (releases a stuck wait) |
| anything else | — | nothing |

Three things this deliberately does **not** do:

- **No `Heartbeat`.** The row's `model` is what the hooks reported
  (`gemini-3.7-flash-high`); stamping the manifest name `agy` over it would
  destroy real information.
- **`Working` contributes nothing.** Hooks report it in milliseconds; a screen
  tick is seconds late. Racing them can only fight.
- **A second row is never minted.** `Store::apply` evicts synthetic rows from a
  pane a real row owns, so a synthetic row here would be evicted on the next
  hook event and re-minted on the next tick — a duplicate row flapping forever.

In practice the hooks release the wait on their own: approving the prompt fires
`PostToolUse` → `ToolCompleted` → `Working`. The `Idle` rule above is the
backstop for the one case they can't cover — the hook stream stopping
altogether while the row sits at `WaitingInput`.

Verified against a live agy 1.1.17 pane, on both prompt shapes agy renders
(a numbered command prompt and a file-creation prompt):
`working` → `waiting_input` → approve → `idle`, with the hook-supplied model
and response intact throughout.

## `tend hook agy` is fail-open and silent

agy reads a hook's **stdout as a verdict**. An empty stdout means "no opinion";
a `PreToolUse` reply that is JSON but carries no valid `decision` blocks the
call outright (`tool call denied by pre-tool hook`), and so does a non-zero
exit. `tend hook agy` therefore:

- writes **zero bytes** to stdout on every event — except a `pre_tool_use` in
  a [read-only session](#read-only-sessions---mode-plan), which always gets an
  explicit `auto_approve` or `deny` — and
- exits `0` even when the payload is unparseable, the event flag is unknown, or
  tendd is down.

`tend hook` as a whole also stops aborting on an unreadable `config.toml` — it
degrades to defaults and reports the parse error on stderr — because that check
runs before the handler and would otherwise defeat the guarantee above from
outside it. Every non-hook subcommand still fails loudly on a bad config.

Observation must never be able to block the agent. This is the one hook handler
in tend that swallows its own errors for that reason.

## Read-only sessions (`--mode plan`)

Agents start agy reviewers read-only as
`agy --mode plan --prompt-interactive "<review brief>"`. Plan mode keeps the
model from editing, but agy still stops on **every** shell command — `git diff`
included — with a `Requesting permission for: … Run this command?` menu, and on
reads outside the workspace with `Allow access to this file?`. Nobody watches a
reviewer's pane, so it stalls.

agy's own switches cannot fix this (verified on agy 1.5.26):

- `--dangerously-skip-permissions` overrides plan mode: the session edits
  files. `--mode auto` auto-approves edits too.
- `--settings '{"permissions":{"allow":[…],"deny":[…]}}'` can allow listed
  commands, but a `deny: ["command(*)"]` beats every specific allow, so it
  cannot say "these commands, nothing else" — unlisted commands still prompt.

So the `PreToolUse` hook decides instead. When `tend hook agy --event
pre_tool_use` runs, it walks its own process ancestry to the nearest `agy`
process and reads that process's argv (exactly, not a joined command line, so
`--mode plan` inside a prompt does not count; the last `--mode` wins). If it is
plan mode, the hook prints a decision for **every** tool call and never `ask`.
Allowing is `{"decision":"auto_approve"}`: agy's documented `"allow"` — with or
without `permissionOverrides` such as `command(git status)` — still shows the
prompt in plan and accept-edits mode on agy 1.5.26 (verified live), while
`auto_approve` runs the call without one. Below, *allow* means `auto_approve`:

| Tool | Decision |
| --- | --- |
| `run_command` | `allow` only when every command in the line is read-only (below); otherwise `deny` |
| `read_file`, `search_web`, `update_steps`, other read/list/search tools | `allow` |
| `manage_task` | `allow` for `list` and `status`; `deny` for `send_input` (typing into a task drives it, e.g. a pager's `!cmd`) and `kill` |
| `write_file`, `edit_file` and other file writers | `allow` only for a plain file with an extension (not a dotfile, not a bare `HEAD`/`commondir`) directly in the session's own `artifactDirectoryPath` (plan mode keeps its plan there), every path argument checked; otherwise `deny`. Subdirectories are refused so no git directory (with `core.fsmonitor`) can be built there for a later `git -C … status` |
| `call_mcp_tool` | `allow` for server `tend` and its reading/reporting tools (`tend_reply`, `tend_file_result`, `tend_status`, `tend_wait`, `tend_inbox`, `tend_call_peer` except `intent=task`, `tend_manage_tmux` list/show, …); `deny` for tools that start, stop, type into or re-account agents, and for other servers |
| anything else (subagents, browser actions, unknown tools) | `deny` |

A deny reaches the model as a tool error carrying the reason —
`Tend: this agy session is read-only (--mode plan); <why>. Use read-only
commands …, or report what you would run instead.` — and the turn keeps going.
(Answering agy's own menu with *No, cancel* ends the turn instead.)

A command line is read-only when, after splitting on `&&`, `||`, `;`, `|`,
`&` and newlines (quotes respected), every command is one of:

- `git` with a reading subcommand (`status`, `diff`, `show`, `log`,
  `rev-parse`, `merge-base`, `ls-files`, `ls-tree`, `blame`, `grep`,
  `describe`, `shortlog`, `cat-file`, `rev-list`, `for-each-ref`, …),
  `branch`/`tag` that only list (a name only with `--list`), `worktree list`,
  `remote [-v]`/`remote get-url`, `stash list|show`, `config --get…/--list`
  (the get/list action first, after scope flags such as `--global`).
  Global `-C`, `--no-pager`, `--git-dir`, `--work-tree` are fine; `-c` and
  `--output`, `--ext-diff`, `git grep -O` are not.
- `ls`, `cat`, `head`, `tail`, `wc`, `pwd`, `cd`, `echo`, `printf` (text
  conversions only: zsh evaluates a `%d` argument as arithmetic), `rg`
  (not `--pre`/`--hostname-bin`), `grep`, `find` (not `-exec`/`-execdir`/`-ok`/`-delete`/
  `-fprint*`/`-fls`), `fd` (not `-x`/`-X`), `sort` (not `-o`), `uniq` (one
  file; every word after the first file or `--` counts as one), `cut`, `tr`, `file`, `stat`, `du`, `tree` (not `-o`), `jq`, `diff`,
  `cmp`, `comm`, `nl`, `od`, `hexdump`, `which`, `type`, `test`, `date`
  (display only), `basename`, `dirname`, `realpath`, `readlink`, `true`,
  `false`.
- `sed` only as a line printer: `sed -n 'N,Mp'` (`N`, `N,M`, `$`).

and the line has no command substitution (`$(…)`, backticks, even inside
double quotes), subshell, here-document, process substitution, leading
`VAR=value`, or output redirection other than to `/dev/null` (`2>&1` is
fine; `> file`, `>> file` and `tee` are not). `${…}` is accepted only as a
plain `${NAME}`, and `$[…]` not at all; `$'…'` is read with its `\'`
escapes. A word the shell may still rewrite
(`$VAR`, `$'…'`, `{a,b}`, a leading glob, `!x`) is passed only to the plain
readers above, never to `git`, `sed`, `find`, `sort`, … whose options can
write; abbreviated long options (`sort --out=`, `git grep --open-files=`)
count as the option they abbreviate. `printf -v` and `test -v` are denied
(bash evaluates their array subscript). A `# comment` is checked as code
too, since an interactive zsh may run it. Inline interpreters
(`python3 -c`, `node -e`, `awk`, `sh -c`, …) and programs run by path are
denied: Tend cannot show them read-only. The model is told to read with
`cat`, `jq`, `rg` or `sed -n` instead.

A session started without `--mode plan` is untouched: the hook prints
nothing and agy prompts as before. There is no environment switch; the
launch argv is the single source. Switching modes inside the TUI
(`shift+tab`) does not change the launch argv, so a session started in plan
mode stays read-only for the hook — relaunch without `--mode plan` to write.

### Folder trust

agy asks "Do you trust the contents of this project?" once per exact folder
(not its subfolders), so every new worktree asks again, before the session
starts. Tend has no verified startup probe for agy and never types into its
menus; the screen manifest marks the pane as waiting, and Tend names the gate
("Antigravity is asking you to trust this folder — open the agent to
answer") on Your turn and in the first-run guide. Choose *Yes, I trust this
folder* for the project you picked.

## What agy does not expose

- **No permission/notification hook.** No agy hook fires when it puts an
  approval prompt up, so `WaitingInput` is unreachable from the hook stream.
  tend fills the gap from the screen instead — see
  [Attention comes from the screen](#attention-comes-from-the-screen).
- **No session-end hook.** `Stop` is a turn boundary, not a session boundary, so
  agy rows are reaped by pane liveness like Codex's.
- **`workspacePaths` is empty in print mode.** `cwd` is populated for
  interactive sessions with a folder open and absent for `agy -p`. A hook's own
  process cwd is the directory holding `hooks.json`, so there is nothing to fall
  back to.
- **No rate-limit or cost signal.** `modelName` rides on every payload (more
  than Codex gives), but the usage fields stay `None`.

## Elsewhere in tend

| Surface | Value |
| --- | --- |
| Discovery (`pane_current_command`) | `agy`, `antigravity` |
| `tend agent start --agent` | `agy` (alias `antigravity`) → `agy --dangerously-skip-permissions [-i <prompt>]` |
| `tend watch` spawn form | `agy` |
| `tend timeline --agent` | `antigravity` (alias `agy`) |
| MCP `tend_start_agent` / `tend_call_peer` | `"agy"` |
| Wire / dashboard kind | `antigravity` |
| omp sink | `source: antigravity`, `cli_name: agy` |
