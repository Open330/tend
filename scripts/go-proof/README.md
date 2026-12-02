# go proof

`run.sh <tend> <tendd> <out-dir>` checks, on private tmux servers, that an
ask reaches tend and that `tend go` lands on the exact pane. CI runs it in
the `sandbox` job and uploads `report.json` (with phase timings) and the
daemon log.

- Two tmux servers, both `-L <name> -f /dev/null` and named per run: a
  *work* server and a *decoy* whose pane ids (`%1`, `%2`) collide with the
  work server's. Each has one attached client (a real pty via `script`).
- `fixture` is a provider-shaped stand-in. tmux starts it as a pane's own
  command, as `claude` and as `codex` (symlinks), so tend neither launches,
  names nor owns it. It sends its provider's hook payloads from
  `payloads/<provider>/` through `tend hook <provider> --event <event>`,
  from inside its pane, in file order; then it waits like a permission
  dialog. A line typed into the pane sends the `answer-*` payloads.
- Asserted: both asks show in tendd on the work server's exact panes;
  `tend go` from the work server's caller pane moves that server's client to
  the longest-waiting pane, then (once it is answered) to the other; the
  decoy client never moves; every pane's id, pid, session, window name,
  title and pane options (tend's ownership marks) are unchanged; both
  stand-ins are still the same processes.

The payloads are pinned files: the fields and values Claude Code and Codex
send on these hooks (`SessionStart`, `UserPromptSubmit`, `PreToolUse`,
`Notification` with `permission_prompt` / `PermissionRequest`,
`PostToolUse`), written out in full rather than trimmed to what tend reads,
so an adapter that starts depending on another field is tested against it.
They are simulated stand-ins, not a run of the real providers; a change in a
provider's hook wire format has to be copied here by hand.

Locally, never run it against your own tmux: `tend go` scans every server in
the tmux socket directory. Give it its own `TMUX_TMPDIR`, and on macOS run it
under `sandbox-exec` with `/private/tmp/tmux-$UID` denied.
