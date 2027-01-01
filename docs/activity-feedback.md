# Tool activity feedback

Create the private directory `~/.local/share/tend/activity-v1` to enable feedback for the existing Claude and Codex PostToolUse hooks. Rename the directory to turn it off. No daemon restart is needed. The separate [launch budgets](run-budget.md) are optional and are disabled when their configuration is absent.

The hook attaches one short suggestion when it detects any of these patterns within a session.

- Six reads of the same apparent log target in twelve calls, or ten status-like calls in twelve. Output filters such as `command | tail -20` are excluded from log reads.
- Three consecutive matching tool names, inputs and nontrivial responses.
- At least 80 tool calls and 100,000 serialized response bytes since the last reset.

Suggestions are spaced at least 30 minutes apart. During continuous activity, large-history suggestions are spaced six hours apart. A user prompt resets the observations and preserves the cooldowns. An idle gap longer than 30 minutes discards all state on the next event.

These are heuristics. Preserve user-requested monitoring and required verification. A repeated observation does not imply equivalent side effects or authorize replay. For immutable, read-only SDK steps, see [tend-once](tend-once.md).

The directory contains up to 4096 hashed slots. Each stores counters, timestamps and SHA-256 fingerprints. A slot collision resets the observations for that slot. Lock contention can drop an observation. The feedback code never blocks a launch or stores the command, response or prompt text.
