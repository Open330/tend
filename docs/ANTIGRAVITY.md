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
| `write_file`, `edit_file` and other file writers | `allow` only for a plain file with an extension (not a dotfile, and not a name git reads in a git directory: `HEAD`, `ORIG_HEAD`, `config`, `config.worktree`, `commondir`, `gitdir`, `index`, `packed-refs`, any case) directly in the session's own `artifactDirectoryPath` (plan mode keeps its plan there), every path argument checked; otherwise `deny`. Subdirectories are refused so no git directory (with `core.fsmonitor`) can be built there for a later `git -C … status` |
| `call_mcp_tool` | `allow` only for server `tend` and only its reporting tools: `tend_reply`, `tend_update_request`, `tend_inbox`, `tend_wait`, `tend_status`, `tend_guide`, `tend_file_result`, and `tend_request_attention` when its arguments name no host, pane or spawn. Everything else — `tend_call_peer`, `tend_send_prompt`, `tend_start_agent`, `tend_start_work`, `tend_manage_tmux`, `tend_swap_account`, `tend_work_queue`, other servers — is `deny` |
| anything else (subagents, browser actions, unknown tools) | `deny` |

A deny reaches the model as a tool error carrying the reason —
`Tend: this agy session is read-only (--mode plan); <why>. Use read-only
commands …, or report what you would run instead.` — and the turn keeps going.
(Answering agy's own menu with *No, cancel* ends the turn instead.)

`run_command` is checked against an **allowlist**, built to be safe by
construction rather than by naming dangerous cases: two review rounds of a
denylist each found new bypasses (an expansion hiding an option, `$'\''`
quoting, zsh `printf %d` arithmetic, abbreviated long options, output-file
operands). A command line is auto-approved only when both steps pass; any
doubt is a `deny`, which costs the model one tool error.

**1. Lexing.** The line is split on `&&`, `||`, `;`, `|` and newlines into
simple commands. The whole line is denied when, outside quotes, it holds
anything but letters, digits, `- _ . / : , @ + % ^ =`, blanks and those
separators — so no `$`, backtick, `\`, `{ }`, `( )`, `< >`, glob (`* ? [ ]`),
`~`, `#`, `!`, lone `&`, non-ASCII or control character (`\r` included) —
or a word starts with `=` (zsh `=cmd`) or `^` (zsh extended glob). The only
redirections are the whole words `2>/dev/null`, `>/dev/null` and `2>&1`.
Quotes are literal wrappers only:

- single quotes may hold anything but `\` (fish reads `\'` there) and
  control characters — `!`, globs, `$`, `|` are literal text inside them
  (`rg --glob '!DerivedData/**'`, `rg 'end$'`); two single-quoted strings
  may not touch (`'a''b'` is `a'b` under zsh `RC_QUOTES`);
- double quotes may not hold `$`, a backtick, `\` or `!`, the only
  characters a shell still reads there; globs and separators inside them are
  literal (`rg -n "a|b"`).

So the words Tend checks are exactly the words the program receives.

**2. Per-command allowlists.** The first word must be one of the commands
below, never a path (`./x`, `/bin/rm`) or `NAME=value`. Every word that
starts with `-` must be on that command's option list, spelled exactly —
abbreviations (`--out`, `--onel`) are not accepted — and a short-option
cluster (`-la`, `-sb`, `-vv`) may hold only that command's no-value letters.
A value given as the next word (`-n 10`, `--glob X`) may not itself start
with `-`, and after `--` no word may, so a word a program might read as an
option is always checked as one.

| Command | Accepted |
| --- | --- |
| `git` | global `-C <dir>` and `--no-pager` only, then: `status`, `diff`, `show`, `log`, `rev-parse`, `merge-base`, `ls-files`, `ls-tree`, `blame`, `grep`, `describe`, `shortlog`, `cat-file` (`-t/-s/-p/-e`), `rev-list`, each with its own curated read options (log/show: `--oneline`, `-n N`, `-<N>`, `--stat`, `--graph`, `--decorate`, `--all`, `--format=`, `--pretty=`, `--since=`, `--until=`, `--author=`, `--grep=`, `-p`, `--name-only`, `--name-status`, `--follow`, `--first-parent`, `--reverse`, `--date=`, `-S`, `-G`, `--no-merges`, …); `branch` (`--list`, `-a`, `-r`, `-v`, `-vv`, `--show-current`, `--contains`, `--merged`, `--no-merged`, `--sort=`, `--format=`; a pattern only with `--list`); `tag` (`-l`/`--list`, `--sort=`, `-n`/`-n<N>`, `--contains`, `--points-at`; a pattern only with `-l`/`--list`); `worktree list`; `remote [-v]`; `stash list`; `config --get/--get-all/--get-regexp/--list/-l` with keys. `-c`, `--output`, `--ext-diff`, `--textconv`, `--filters`, `-O`, `--open-files-in-pager`, `--exec`, `--upload-pack` are on no list |
| `ls`, `cat`, `wc`, `pwd`, `cd <dir>`, `echo` | their display options; `echo` any words |
| `head`, `tail` | `-n N`, `-c N`, `-<N>` (not `tail -f`) |
| `grep` | `-n -i -r -R -l -L -c -v -w -E -F -o -h -H -s -q -x -I`, `-A/-B/-C N`, `-e PAT`, `-m N`, `--include=`, `--exclude=`, `--exclude-dir=` |
| `rg` | `-n -i -l -c -w -F -S -u -o -L -s -x -v -q -N`, `--hidden`, `--no-ignore`, `--files`, `-g`/`--glob`, `-t`/`--type`, `-A/-B/-C N`, `-e PAT`, … (not `--pre`, `--hostname-bin`, `-z`, `--json`) |
| `find` | paths, then only `-name -iname -path -ipath -type -maxdepth -mindepth -newer -size -mtime -print -print0 -not -o -a` |
| `sort`, `uniq`, `cut`, `tr`, `nl` | `sort -n -r -u -f -b -h -V -k N -t X`; `uniq -c -d -u -i` with at most one file, given last; `cut -d -f -c -b`; `tr -d -s -c` with one or two sets; `nl -ba` |
| `jq` | `-r -c -e -s -S -n -j`, `--arg name value`, filter first (not `--rawfile`, `--slurpfile`, `-L`) |
| `diff` | `-u -r -q`, exactly two paths |
| `stat`, `du`, `file`, `which`, `basename`, `dirname`, `date`, `true`, `tree` | `stat -L -c/-f FMT`; `du -s -h -a -k -c -d N`; `file` no options; `date` or `date +FORMAT`; `tree -L N -a -d -I PAT` (not `-o`, `-R`) |
| `sed` | only `sed -n 'N,Mp' file…` (digits only) |

Everything else is denied: `printf` (zsh evaluates a `%d` argument as
arithmetic), `test`/`[`, `awk`, `python`, `node`, `sh`, `env`, `xargs`,
`less`, `more`, `man`, `fd`, unknown commands. The deny reason names the
word that failed, and the model is told to read with `cat`, `jq`, `rg` or
`sed -n` instead.

**3. Where git runs.** A reviewed tree can carry a bare repository as plain
tracked files (`fx/evil.git/HEAD`, `config`, `refs/…`). git run in or under
it takes it as the repository before the real `.git` above, and its `config`
runs code on a read (`core.fsmonitor` on `git status`, `diff.external` on
`git diff`). So the hook resolves every directory git could run in on the
line — the call's `Cwd` (else the payload's `cwd` or first
`workspacePaths`), each `cd`, each `git -C`, `..` read both physically and
the shell's logical way — and denies the call when, walking up as git does,
a directory with `HEAD` beside `refs`, `objects` or `commondir` comes before
any `.git`. A `cd` into one is denied too. When the directory cannot be told
(no `Cwd`, `cd -`, a relative `cd` under `CDPATH`), `git` is denied with a
hint to pass `git -C <absolute dir>`.

A session started without `--mode plan` is untouched: the hook prints
nothing and agy prompts as before. There is no environment switch; the
launch argv is the single source. Switching modes inside the TUI
(`shift+tab`) does not change the launch argv, so a session started in plan
mode stays read-only for the hook — relaunch without `--mode plan` to write.

### Folder trust

agy asks "Do you trust the contents of this project?" once per exact folder
(not its subfolders), so every new worktree asks again, before the session
starts. A start Tend makes in a folder is the person's grant to work there —
a pane they opened, a Work they placed, a peer asked for in a folder another
session already works in — so every agy Tend launches carries
`--settings '{"trustedWorkspaces":["<cwd>","<resolved cwd>"]}'` and never
shows the menu. `--settings` is per session and never saved: agy's own
`settings.json` trusted list is left as it was. A caller's own inline
`--settings` object gets the folder merged into its `trustedWorkspaces`; a
settings *file* is left alone. On Windows Tend does not add it (PowerShell can
mangle an inline JSON argument, which would stop agy from starting at all),
so there the menu stays the person's, as below.

An agy started outside Tend can still show the menu. Tend never types into
it; the screen manifest marks the pane as waiting and Tend names the gate
("Antigravity is asking you to trust this folder — open the agent to
answer") on Your turn and in the first-run guide.

## Permission mode at launch

agy has no permission card Tend can answer, so a prompt in its TUI just
stalls the pane. Every agy Tend starts — Primary or Worker, whatever
`[collaboration] worker_bypass_permissions` says — therefore gets
`--dangerously-skip-permissions`, except one whose options start it
read-only (`--mode plan`): skip-permissions would override plan mode and let
it write, so that session gets no bypass and the
[PreToolUse hook](#read-only-sessions---mode-plan) decides each tool call.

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
