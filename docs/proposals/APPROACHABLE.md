# Approachable Tend: one task, one place to answer, one result

Status: proposal (2026-11-29). Wave 17. P0 and P1 proceed; P2–P4 wait for the
owner's go.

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

P0 and P1 are small and reversible and go now. P2–P4 wait for the owner.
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
