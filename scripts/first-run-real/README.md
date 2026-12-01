# First run with real providers

Times one real first task from a fresh profile to Accept, Create PR and
Clean up, with real Claude Code and Codex signed in through your own `aas`
accounts. The CI first-run gate (`scripts/first-run-gate`) uses a stand-in
agent; this one shows what a real provider does on the way.

```bash
scripts/first-run-real/run.sh --claude <aas claude account> --codex <aas codex account> OUT
scripts/first-run-real/run.sh --bin target/debug --claude … --codex … OUT   # your build
```

- Run it on a host nobody is using. It starts its own `tendd` and tmux
  servers under `/tmp/frr` (`FRR=` to move it), never the user's, and
  removes them at the end (`--keep` leaves them; `cleanup.sh` removes them).
  Shims refuse `launchctl`, `brew`, `open`, `osascript` and `aas`, so
  `tend init` cannot touch the host's services.
- Sign-in is not timed: the Claude token and a copy of the Codex sign-in
  come from `aas`. Pick accounts no running agent uses; a refreshed Codex
  sign-in is copied back to its profile by `cleanup.sh`.
- Create PR pushes to a bare repository in the fresh home and calls a
  stand-in `gh`. Nothing is uploaded.
- `walk.py` types into a plain terminal the way a person does and answers
  each dialog it meets (Tend's setup preview, the provider's first-run and
  trust prompts). Each answer is a detour in `OUT/<agent>/result.json`, with
  the phase times: started, first prompt, first result, accepted, PR,
  cleaned up.
