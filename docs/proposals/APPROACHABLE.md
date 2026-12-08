# Approachable Tend: one task, one place to answer, one result

Status: approved (2026-11-29). Wave 17. P0 and P1 shipped; the owner approved
P2–P5, which run in parallel. P3 and P4 build on the Task contract below.

The owner's request: popular tools like T3 Code are widely used, but Tend is
hard to approach. Its mental model is unusual and it doesn't blend in.
Improve the whole experience and make it easier to approach. Discuss it with
a Tend peer and agree.

This plan was agreed by a Claude lead and a Codex peer after two independent
analyses and one reconciliation round. Codex's change in round 2 (the
checkout default in P2) is folded in below.

## Diagnosis

**T3 Code's loop:** project → thread (a prompt) → the agent works (optionally
in a worktree) → diff → one-click PR. The same threads show on desktop, web
and phone.

**Tend's first contact:** "the operations platform for your team of coding
agents". The README's first lesson is tmux basics. About twenty nouns
(Work, workspace, run, pane, room, peer, worker, primary, lead, route,
pipeline, host, fleet, …) appear before the first result. There are two
ways to start, an agent or a Work, and the user has to pick one before
knowing which they need. "Review" means three different things.

Users think in a task and its result, not in agents and panes. Tend already
has every piece of that loop; the first-run paths just lead to different
objects.

### Today's first ten minutes

A walkthrough, not a measurement (P5 measures it). Screens are from the
`mac-shots` capture of current `main` on the hosted macOS runner, against
the demo fixture fleet.

1. **0–2 min, README.** Five browser lessons, starting with tmux basics,
   come before the first install command, which is the CLI. The Mac cask is
   under More install options. In the CLI, `tend` opens watch when agents are
   tracked; otherwise a new agent needs tmux and an accepted setup preview,
   then opens watch with no prompt (`crates/tend-cli/src/start.rs`). Likely
   drop: topology before the first prompt.
2. **2–6 min, Tend for Mac.** A seven-step Welcome Guide: tools, first agent
   (folder + provider), notifications, a workbench tour, a flow page.
   An empty Home offers two buttons, Start Work and New Agent. Start Work
   takes a prompt and a folder but also shows Team, which on a fresh config is
   a preset gallery (Install, Design your own, Describe with an agent; the
   single-agent preset is "solo"). Likely drop: two ways to start, and no
   obvious place to continue.
3. **6–10 min, web and phone.** The recommended dashboard setup is
   `tend init --component dashboard` and a bootstrap URL (a manual token setup
   is documented too). Its Start Work is opt-in, gated by write access and
   `allow_work_start`, and asks for a Work ID. iOS needs HTTPS from another
   device, pairing approval and operate scope, and a start also needs an
   eligible host, a known project and a configured pipeline. These are a
   later handoff, not a first run.

| Step | Screen |
| --- | --- |
| Welcome | ![Welcome Guide, first step](approachable/before-onboarding-light-en.png) |
| Tools | ![Welcome Guide, tool checklist](approachable/before-onboarding-checklist-light-en.png) |
| First agent | ![Welcome Guide, first agent](approachable/before-onboarding-firstAgent-light-en.png) |
| Workbench tour | ![Welcome Guide, workbench tour](approachable/before-onboarding-workbench-light-en.png) |
| Flow | ![Welcome Guide, flow](approachable/before-onboarding-flow-light-en.png) |
| Home | ![Home with the fixture fleet](approachable/before-home-light-en.png) |
| Start Work | ![Home's Start Work sheet](approachable/before-home-start-work-light-en.png) |

## Agreed

- **First vocabulary: Project, Task, Agent, Your turn.** "Task" is the UI
  word for Work. Run, pane, room, peer, worker, lead, pipeline, route and
  fleet move behind details. No protocol or IPC renames. tmux and Fleet keep
  all their power. No chat renderer rewrite.
- **"Review" splits in three:** *Ask for feedback* (another agent reviews),
  *Accept result* (the person decides a reported result), *View changes*
  (the Git diff).

| # | Size | What |
| --- | --- | --- |
| P0 | S | README and positioning. Lead with "Start a task, see when it needs you, review the changes". Mac app install first, CLI second; tmux lessons under Advanced. Extend the shared glossary (`apps/shared/Strings`) with the user words and the internal words they stand for. |
| P1 | S | First run. The Welcome Guide becomes optional. Home's empty state is one "Start a task" box (folder + prompt + detected agent) plus "Your existing sessions" (observed and shown, **not** auto-adopted). |
| P2 | M | One default loop. Start a task mints the Work id and runs one agent; the same task row is where you answer, follow progress and see the result. Checkout: the default is "Use this checkout", with "Use a separate worktree" beside it, remembered per project. When another Tend task is active in the same checkout, recommend isolation and show the base branch. Route and Fleet isolation policies still apply. CLI `tend new "prompt"` gets the same defaults and ID minting as Mac; its worktree option must really provision isolation, not assume `tend work start` creates one. |
| P3 | M | Result next to the conversation. The Changes view and the linked PR on the task detail (Mac first; web and iOS show a diff summary and the PR link). "Accept result" lives there. |
| P4 | M | The same words and defaults on web and iOS, scopes respected. Team, templates, routes and remote placement are disclosed progressively. |
| P5 | — | Measure time to first prompt and to first result: a fixture walkthrough on the CI runner, and fresh users, before and after. |

### Why the checkout default (Codex, round 2)

A new worktree can leave out uncommitted changes, local config and installed
dependencies, so the very first prompt can fail or answer against code the
user didn't expect. The first task therefore runs in the checkout the user
picked. Isolation is one click away and is recommended exactly when it
matters: another Tend task is already active in that checkout.

## Task contract (P2)

Version 1, 2026-11-29, after two Codex review rounds. Written by the P2 lead. P3
(task detail: changes, PR, Accept result) and P4 (web/iOS) read it, and so
does the CLI. A change to it ships as an edit to this section first.

**A Task is a Work.** The UI says Task; the store, IPC and CLI keep `work`.
There is no new record type.

### Identity and record

- **Id.** `WorkIdentity { workspace_id, work_id }`, the pair every Work has.
  A start mints `work_id = TASK-<STEM>-<8 hex>`: `STEM` is the first four
  ASCII words of the prompt, upper-cased, joined with `-`, at most 25
  characters; no ASCII words gives `TASK-<8 hex>`. Valid for
  `normalize_work_id`, never a queue id, at most 64 characters. Show the
  title, not the id. Off this Mac the locator is `{host, workspace_id,
  work_id}`.
- **Workspace.** A matching `[[route]]` `workspace` wins, else
  `workspace_id_for_cwd(repo root)`. If that name is already used by Work
  whose `checkout.source` is a different root, append `-<4 hex>` of the
  root's hash. The managed layout is unchanged: workspace = session, Run =
  window, agent = pane.
- **Metadata.** On the `WorkRecord`: `title` = the prompt's first line (at
  most 60 characters), `stage = in_progress` (not `auto`, which shows an
  idle agent as Queued). On the `WorkPlan`: `prompt` = the whole prompt,
  `cwd` = where the agent runs.
- **`WorkPlan.checkout`** (new, optional; older Work has none and reads as
  unknown, never as "this checkout"):

  ```json
  {
    "mode": "checkout" | "worktree",
    "selected": "/abs/folder/the/person/picked",
    "source": "/abs/git/toplevel/of/selected" | null,
    "path": "/abs/dir/the/agent/runs/in",
    "branch": "feature-x" | null,
    "base": "main" | "<sha>" | null,
    "base_commit": "<sha>" | null,
    "start_snapshot": "<sha>" | null
  }
  ```

  - Not a Git folder: `source`, `branch`, `base`, `base_commit`,
    `start_snapshot` are null and only `checkout` mode is possible.
  - Detached `HEAD`: `branch` null, `base` = the commit. Unborn branch
    (no commit yet): `base_commit` null, worktree mode refused.
  - `checkout` mode: `path` = `selected`; `branch` = the branch checked out
    at start; `base` = the same; `base_commit` = `HEAD` at start;
    `start_snapshot` = a commit of the whole tree at start, tracked and
    untracked (not ignored) files, written through a temporary index
    (`GIT_INDEX_FILE=… git add -A; git write-tree; git commit-tree`, parent
    `HEAD`, or none when unborn). It touches nothing in the working tree or
    the real index and is pinned at
    `refs/tend/task/<workspace_id>/<work_id>/start` so it is never collected.
  - `worktree` mode: the branch `task/<work_id lower-cased>` is created from
    `base_commit` (the OID captured in the preview, not a moving name) and
    must not exist yet; `path` = the new worktree plus the same subdirectory
    `selected` had inside `source`; `start_snapshot = base_commit`. The
    destination must not exist, unless it carries this Work's own created
    receipt on the same branch (then it is a retry and is reused). The
    receipt is required, not best-effort: no receipt, no start. The
    worktree leaves out uncommitted edits, local config and installed
    dependencies; the preview says so when `dirty`.

### Changes (what P3 shows)

**Changes = the diff from `start_snapshot` to the whole tree in `path`
(tracked and untracked, snapshotted the same way).** Files that existed at
start, tracked or not, are not counted as new. In `checkout` mode the diff
includes edits the person makes later; the UI says "Changes in this checkout since the
task started". If `path` is gone, say "This folder no longer exists"; if the
checked-out branch is no longer `branch`, show the diff with "The checkout is
on <other> now". The result a person accepts is pinned: the agent's result is
filed as a Work-targeted review item with its revision (commit or snapshot)
and any `PullRequest` evidence, which is where the PR link comes from;
**Accept result** decides that exact review id, sets the Work `done`, and has
no Git side effect (no merge, no push, no branch delete).

### Start

- **One agent.** One primary agent (`LaunchPurpose::Primary`) in a pane bound
  to the Work (`workspace` + `work` on the launch), started with the prompt.
  No pipeline, no team. Its attention (question, error, result) is attention
  on this Work, so Home and Your turn show **one task row** keyed by
  `WorkIdentity`; answering, following progress and the result all open that
  row. "Open terminal" reaches the pane.
- **Agent.** Explicit choice, then `[mcp.guide] agent`, then the only
  installed provider; several and no default: ask (CLI `--agent`).
- **Permissions.** `bypass_permissions` only from the person's explicit
  consent (the Mac box's "without permission prompts" tick, CLI `--yes`).
- **No tmux.** A task needs the managed tmux (rmux on Windows) layout. The
  Mac box then starts a plain native agent as today, with no task id, and
  says so; the CLI refuses with the install hint.
- **Checkout choice.** Default "Use this checkout", "Use a separate worktree"
  beside it. The Mac remembers the last choice per `source` root
  (`tend.task.checkoutMode.<root>`); the CLI takes `--worktree`, and
  `--here`. Without either, `tend new` at a terminal on a clean checkout of
  the default branch (a remote's `HEAD`, else `main`/`master`) takes the
  worktree, so the agent's edits land on a branch Create PR can open; a
  dirty checkout stays here, and says why. `--json` callers state their
  choice.
- **Busy checkout.** Busy = another local Work, in any workspace, that is
  not done, has a live bound agent, and whose execution directory
  (`checkout.path`, or `plan.cwd` for older Work) has the same canonical Git
  toplevel as the folder being started in. A task in its own worktree
  therefore never makes its source busy. Then the
  preview recommends the worktree and names `base`. Starting in a busy
  checkout needs an explicit yes every time (Mac: a confirm; CLI:
  `--shared-checkout`), even with a remembered "this checkout". Busy is
  checked again at start, under a per-checkout lock (a lock file in the
  checkout's Git common dir) held from the check until the Work is saved,
  so two starts cannot both see the checkout free.
- **Policies still win.** The first `[[route]]` whose pattern matches the
  minted id applies, as for any Work: if it sets `cwd`, `prepare` or
  `worktree`, the quick start refuses with "use `tend work up`" (a catch-all
  `prepare` rule is the person's policy for all Work, so it applies here
  too). Any route whose rendered `cwd` or `worktree.repo` is this root also
  refuses. An enabled Fleet orchestration policy keyed by the resolved
  workspace (or whose `repo` is that workspace) refuses with "use
  `tend work dispatch`"; Fleet policy is workspace-keyed, not path-keyed.
- **Idempotent.** The work id is the idempotency key. A caller may mint it
  first (`tend_work::task_start::mint_id(prompt)`, or any id of the same
  `TASK-…` shape) and pass it as `work_id`; a web or phone start reserves it
  durably before dispatch. Retrying with the same `work_id` and prompt
  returns the same task: the Work is reused, and if it already has a live
  bound agent no second one starts. The same id with a different prompt or
  source is refused. If the launch fails after the Work is saved, the error is
  structured: `{identity, checkout, pane | null, message}`, so a client can
  open, retry or clean up that exact task. A launch that stops for the
  person (a provider prompt at startup) is not a failure: the result carries
  the identity and the pane with `"needs_you": true`, and the task row opens
  there.
- **No drift.** `start` takes the preview's `head_commit` as `expect_head`;
  if the checkout's `HEAD` moved since, it refuses ("The checkout changed
  since you looked; check again") and the client previews again. A minted id
  is created only if absent (re-minted on collision); `work_edit` is never
  used as a blind upsert for a new task.
- **Worktree recovery.** The receipt is begun (`creating`) before
  `git worktree add`. A retry that finds this Work's `creating` receipt and
  a worktree at `path` on the expected branch at `base_commit` completes the
  receipt and reuses it; anything else at `path` refuses.
- **Rust.** `tend_work::task_start::{preview, start, mint_id}` taking
  `TaskStartRequest { prompt, selected, agent, checkout: Here | Worktree,
  shared_checkout, bypass_permissions, work_id: Option }`. tendd, the CLI and
  the dashboard all call these; nobody re-implements a step.
- **Preview** has no side effects (no id reserved, no worktree, no ref):

  ```json
  {
    "selected": "/abs/folder", "source": "/abs/root" | null,
    "branch": "main" | null, "head_commit": "<sha>" | null, "dirty": true,
    "busy_with": [{"workspace_id": "tend", "work_id": "TASK-…", "title": "…"}],
    "recommend_worktree": true,
    "worktree": {"path": "/abs/…", "branch": "task/…", "base": "main"} | null,
    "worktree_blocked": null | "not_git" | "unborn" | "exists",
    "blocked": null | {"reason": "route" | "fleet", "message": "…"},
    "agent": "claude" | null,
    "workspace_id": "app",
    "work_id": "TASK-FIX-THE-LOGIN-1A2B3C4D"
  }
  ```

  `work_id` is the id the preview minted from the draft (or was given).
  A client starts with it, so routes match exactly what was previewed;
  the worktree `path` and `branch` follow from it.

### Surfaces

- **CLI** `tend new "prompt" [--agent A] [--cwd DIR] [--worktree | --here]
  [--shared-checkout] [--yes] [--dry-run] [--json]`: `--dry-run --json`
  prints the preview, `--json` the result. The preview's `first_run` lists
  the provider dialogs a first start may show, each with its safe answer
  (`tend::worker_startup::first_run_guide`, named by the same matchers that
  put them on Your turn); the Start box shows them as "What you'll see
  next".
- **tendd IPC** `task_preview` and `task_start` (capability `task_start_v1`),
  the same function as the CLI. `task_start` requires `work_id`, so a
  timeout or a lost answer is always resumed by that id, never doubled. The Mac uses it and falls back to the bundled
  `tend new --json` on an older daemon.
- **Web and iOS (P4)** version their own HTTP preview/start next to the IPC,
  behind the existing `allow_work_start` and operate scopes, with the folder
  resolved server-side from a host-scoped project, and a `work_id` the server
  reserved before dispatch. The result and diff summary they show come
  from a bounded, authorized host-side read (P3/P4 define it), never from
  the client reading files.
- **Result.**

  ```json
  {
    "identity": {"workspace_id": "tend", "work_id": "TASK-FIX-THE-LOGIN-1A2B3C4D"},
    "checkout": { "…": "the checkout record" },
    "execution": { "…": "StartResult: pane, session, window, agent" }
  }
  ```

## What stays

tmux layout and attach, the raw terminal, `tend work up`, `tend fleet`,
durable review, worker protections, routes and pipelines all stay as they
are. This plan changes what a newcomer sees first, not what an operator can
do.

## After P0 and P1

An empty Home on this Mac is now one Start a task box: the task, a project
folder, a detected agent, and an explicit, remembered tick for starting
agents without permission prompts (Tend starts primaries that way; a
provider-defaults mode is a P2 follow-up). The sessions Tend already sees
are listed below it with Show, never adopted. A first launch opens no guide;
it stays in Help and behind "Take the tour" (#730). The README leads with
the task loop and the Mac app (#729).

![Home's Start a task box on an empty Home](approachable/after-home-empty-light-en.png)

## Rollout

P0 and P1 shipped first. The owner approved P2–P5 on 2026-11-29; they run in
parallel, one lead each, and P3 and P4 build on the Task contract.
P5's baseline is pinned to the revision before P0 (`cf546da4`, v0.10.42) and
the screens above, so the README and first-run changes are measured too,
not taken as the starting point.

## Sources

- T3 Code: [source control](https://github.com/pingdotgg/t3code/blob/main/docs/user/source-control.md)
- Conductor: [first workspace](https://www.conductor.build/docs/first-workspace)
- Claude Code Desktop: [docs](https://code.claude.com/docs/en/desktop)
- Codex app: [introduction](https://openai.com/index/introducing-the-codex-app/)
- cmux: [cmux.com](https://cmux.com/) · Warp: [CLI agents](https://docs.warp.dev/agents/cli-agents/overview/)
- Tend: `docs/WORK_MODEL.md`, `docs/MCP.md`, `docs/REVIEW.md`,
  `apps/tend-macos/Sources/OnboardingView.swift`,
  `apps/tend-macos/Sources/WorkConsoleViews.swift`,
  `crates/tend-cli/src/start.rs`.
