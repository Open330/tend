# Auditing Claude subagent usage for a Tend request

Run this local, read-only audit on one machine at a time. Supply the parent transcript and the child transcripts from the same recording. No data is sent to a service.

```sh
python3 scripts/request_usage.py --inventory "$parent.jsonl" "$parent"/subagents/agent-*.jsonl
```

Set `parent` to the parent transcript path without the .jsonl suffix. Inventory includes local identifiers. Keep it private. Each entry shows the direct tokens for one launch, excluding its descendants. A missing child file can leave a launch with an empty usage object. Do not add these entries to the report totals.

For a verified association from a launcher or operator record, supply a private JSONL file with one object per link.

```json
{"session_id":"example-session","tool_use_id":"toolu_example","request_id":"req_example"}
```

```sh
python3 scripts/request_usage.py --bindings "$bindings" "$parent.jsonl" "$parent"/subagents/agent-*.jsonl
```

The supplied request ID is a trusted input. The audit checks the launch and result relationship in the transcript. It cannot verify that an operator selected the right Tend request. Leave the binding out when only timestamps, a shared session or a similar prompt suggest a link. An unbound launch inherits a verified ancestor's request when the chain is unique. A more specific link takes precedence.

Each Claude message ID contributes once. Conflicting token counts are excluded and counted under `conflicting_usage`. Ambiguous links stay unattributed. A response without usage, or with every count at zero as some gateways write it, is unknown: it adds to `unmeasured_messages` and never to the token totals. The four token fields cover ordinary input, cache writes, cache reads and output. No price is assumed. Parent turns, tool-result summaries and provider invoices are outside the measurement. Diagnostics count unmatched launches and invalid records. Missing transcripts and incomplete logs limit coverage. Runs that keep no transcript, such as `claude -p --no-session-persistence` and `codex exec --ephemeral`, are absent rather than zero.

Run `python3 scripts/test_request_usage.py` for the regression suite.
