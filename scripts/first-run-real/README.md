# First run with real providers

Times one real first task from a fresh profile to Accept, Create PR and
Clean up, with real Claude Code and Codex. The CI first-run gate
(`scripts/first-run-gate`) uses a stand-in agent; this one shows what a
real provider does on the way.

```bash
scripts/first-run-real/run.sh --claude-token-file T --codex-auth A OUT
scripts/first-run-real/run.sh --bin target/debug --claude-token-file T --codex-auth A OUT
```

- **Sign-in:** dedicated test accounts with a spend cap, not your own. `T`
  holds a Claude long-lived token (`claude setup-token`), `A` a Codex
  `auth.json`. Both are read, never written; if Codex refreshes its sign-in
  during the run, cleanup says so. Sign-in time is not measured.
- **Isolation:** run it on a host nobody is using. Each run gets a new root
  (`mktemp -d /tmp/frr.XXXXXX`) with its own HOME, XDG dirs, `tendd` socket
  and tmux servers. Shims refuse `launchctl`, `brew`, `open`, `osascript`
  and `aas`, so `tend init` cannot touch the host's services.
- **Cleanup:** at the end (`--keep` leaves it; then `cleanup.sh ROOT`). It
  stops each tmux server by its socket, `tendd` by the pid holding its
  socket, and anything else only when its environment shows the root's
  HOME. A root without the owner marker prepare.sh wrote is refused.
- **Create PR** pushes to a bare repository in the fresh home and calls a
  stand-in `gh`. Nothing is uploaded.
- `walk.py` types into a plain terminal the way a person does and answers
  each dialog it meets (Tend's setup preview, the provider's first-run and
  trust prompts). Each answer is a detour in `OUT/<agent>/result.json`, with
  the phase times: started, first prompt, first result, accepted, PR,
  cleaned up.

## Sign-in, up to the step that needs a person

```bash
scripts/first-run-real/signin.sh OUT
```

Runs what Tend's Start box tells a newcomer to run (`claude`, `codex login`)
in a fresh profile with no token or auth.json, answers what comes before
the sign-in (Claude's theme and login method), and stops at the sign-in
URL: approving it needs a person in a browser, so that step is recorded,
not done. Nothing is signed in; the real CLIs are used, never an `aas` shim;
`open` is refused, so no browser opens. The terminal starts with only an
allowlisted environment (none of this host's provider keys), and only the
matched steps and their times are kept (`OUT/<agent>/result.json`), never
the screen.

## Tend arriving in a tmux someone already uses

```bash
scripts/first-run-real/existing-tmux.sh --tag v0.10.52 --claude-token-file T --codex-auth A OUT
scripts/first-run-real/existing-tmux.sh --bin target/debug --hooks --claude-token-file T --codex-auth A OUT
```

Before Tend is installed, the person's own tmux (`tmux -L person -f
/dev/null`, inside the scratch root) gets 7 panes in 2 sessions: vim, a
shell, `tail -f`, `top`, `less`, and Claude and Codex started by hand (their
first-run dialogs answered; Claude set to manual mode). A terminal stand-in
is attached. Then Tend is installed and the person types `tend status` in
their shell. Each provider is asked something that makes it ask first
(Claude: a shell command; Codex: a network command its sandbox must
approve), and `existing.py` times the question on screen, the pane in Your
turn, `tend go` (typed in the person's shell) landing the client on that
pane, and the row leaving Your turn once answered. `--hooks` then runs
`tend init --component claude-hooks,codex-hooks` (preview, Yes) and asks
once more. Pane ids, PIDs, window names, every tmux option and key, and the
agents' PIDs must match a snapshot taken before Tend existed.
`OUT/result.json` has the times and checks.
