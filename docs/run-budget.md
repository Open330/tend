# Native launch budgets

The Tend CLI checks the existing Claude UserPromptSubmit and Claude and Codex PreToolUse hooks. Create ~/.local/share/tend/run-budget.json under the user home to enable these rolling limits. Remove the file to disable enforcement.

```json
{"sdk_hour":300,"sdk_workspace_hour":120,"spawn_hour":100,"spawn_session_day":60}
```

Claude print mode including manual -p submissions counts as SDK traffic. The entry point must be sdk-cli, sdk-py or sdk-ts. The directory key is the reported cwd. Native Claude Agent and Task and Codex spawn_agent and Agent share the device spawn limit. The daily key is the parent session ID. Missing keys share a single fallback bucket. Every allowed hook invocation reserves capacity even if execution later fails. A storage or policy error denies matching launches. Interactive prompts, ordinary tools, waits and existing workers remain available.

The adjacent run-budget.sqlite stores timestamps, hashed scope keys and counts by kind and admission decision. Records expire on the next reservation after seven days. To inspect hourly totals, run

```sql
SELECT kind,allowed,sum(n) FROM launches
WHERE stamp > unixepoch()-3600 GROUP BY kind,allowed;
```

These limits cover invocations reaching the installed hooks. Clients with hooks disabled, direct API calls, internal model turns and launches on other devices do not consume local capacity. Each device maintains independent counters. The ledger measures admission decisions and cannot establish token savings on its own.
