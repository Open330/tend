# Measured Mac first run

A timed XCUITest of Tend.app on a fresh GitHub-hosted macOS runner, from
Start to Clean up, as a person does it:

Start task → type the task, pick the folder → "Answer it in the agent's
tab" → **What you'll see next** → separate worktree → Start → the agent's
tab shows the provider's first-run dialogs → answer each in the pane →
the result on Home → Accept → Create PR… → Commit Them → Create PR →
Clean up.

- `claude` is a stand-in that draws the dialogs real Claude Code drew
  (`dialogs/`, pinned to Tend's matchers by
  `worker_startup::tests::mac_first_run_stand_in_draws_the_guided_dialogs`)
  and, like a real agent, leaves its change uncommitted.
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
labelled `mac-first-run`, and on each release's DMG (`release.yml`). It is
CI only: it writes into the runner's home and drives the real mouse and
keyboard.
