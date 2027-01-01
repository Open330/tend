# Measured Mac first run

A timed XCUITest of Tend.app on a fresh GitHub-hosted macOS runner, from
Start to Clean up, as a person does it:

Start task → type the task, pick the folder → "Answer it in the agent's
tab" → **What you'll see next** → separate worktree → Start → the agent's
tab opens attached and focused (the C9-B handoff) on the provider's
first-run dialogs → type each answer → Tend returns to the task's panel on
Home by itself → the agent asks permission to write, and Home shows the
question with the agent's terminal: **Type Here** → Enter → **Stop Typing** →
the result, next in the list → Accept → Create PR… → Commit Them → Create PR
→ Clean up.

All of it is on the Home a new install opens on (what waits for you). A key
that does not reach the focused terminal, or a handoff that does not come
back, fails the run. So does the task's older panel showing before the
question: the run goes on to its end, and fails with how long it showed.

Then, off the clock, the board: a task's panel floats over it in the narrow
window and takes it out of the accessibility tree, and closing the panel
brings back its **Questions** filter, which takes a click. The run passes
only when it gets this far.

- `claude` is a stand-in that draws the dialogs real Claude Code drew
  (`dialogs/`, pinned to Tend's matchers by
  `worker_startup::tests::mac_first_run_stand_in_draws_the_guided_dialogs`),
  then, a few seconds into the task, the Write permission dialog (reported
  through the notify-only `permission_notice` hook, as `tend init` installs
  it), and, like a real agent, leaves its change uncommitted.
- `gh` is the first-run gate's stand-in; the push goes to a local bare
  repository.
- The test (`apps/tend-macos/FirstRunUITests`) has no app target of its own:
  it drives the Tend.app it is given, so it builds in seconds.
- Output: `timings.json` (each phase's time from launch, clicks and key
  presses so far), `summary.md` (also the job summary), screenshots in
  `shots/`, the xcresult.

Not on this clock: installing Tend, tmux (the first-run gate times its
one-press install) and the provider sign-in, which needs a person to
approve it in a browser (`scripts/first-run-real/signin.sh` times it up to
that step).

Runs nightly on main and by hand (`macos-app.yml`), on a pull request
labelled `mac-first-run`, and on each release's DMG (`release.yml`). It
writes into the runner's home and drives the real mouse and keyboard, so
`run.sh` refuses to run on a person's Mac. In a macOS VM kept for tests it
runs with `MAC_FIRST_RUN_TEST_VM=1` and `RUNNER_TEMP` set to an existing
directory; that needs Xcode, xcodegen, and a profile Tend and Claude have
not written to.

## What the first runs found (C6-D)

Before → after, on the same hosted runner:

- **Accept on Home** moved the card to Recent activity; Create PR… was only
  in the task's panel, one more click away (Accept at 10 clicks, the panel
  at 11). Accept on a Home Your-turn card now opens that task's panel
  (a single local Accept only; never for bulk actions or a pending remote
  receipt, and not if the person has already moved on): 1 click saved.
- **Create PR… never showed** in the task's panel: its row was a `Group`
  whose `.task` (which asks whether the result was accepted) had no child
  to run on. It is a stack now.
- **Commit Them opened below the panel's fold** after Create PR…; the
  preview (and its result or refusal) now scrolls into view.
- The guide's "What you'll see next" needed an extra click to open; fixed.

First full pass (run 47031958947): launch to Clean up in **65.5 s**, 15
clicks and 6 key presses; Accept → Done at 52.7 s, Create PR at 60.6 s.
About 9 s of it is Start → the agent's tab showing the first dialog.

XCTest reports the task panel's buttons as not hittable (its hit test lands
on the board under the floating panel in a narrow window); the test clicks
them where the window draws them and keeps that time (about 3 s each) off
the clock.
