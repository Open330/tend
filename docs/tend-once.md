# Reusing a read-only result

Use one stable task ID per user intention. For Tend peer calls and Fleet dispatches preserve the original dispatch UUID across delivery retries. Check the original request before dispatching again. Independent reviews, new requests, and work on new inputs get separate identities.

For immutable read-only SDK operations on one machine, use the optional tend-once launcher. The command must consume the snapshot on stdin and return one JSON object. An example invocation is

```sh
tend-once --task "$request_id" --step summarize --revision "$revision" --input snapshot.txt -- claude -p --tools '' --output-format json
```

The revision must identify every external dependency including the model, settings, authorization scope and any referenced files. Use a new revision for dirty changes. Use --fresh for an independent recheck. Do not use this for mutations, time-sensitive lookups, confidential outputs, untrusted commands, or automations that infer success solely from process exit. Direct invocations remain unchanged.

The launcher forwards TEND_ONCE_TASK and TEND_ONCE_STEP to the child. It compares task, step, revision, working directory, profile paths, command, executable metadata and exact stdin. Equal local retries share a lock. A successful response needs a nonempty result and either ok=true or a successful Claude result envelope. This checks the protocol only. The caller must still validate the substance. An identical pair of failed attempts stops further unattended retries for that key. A crash leaves the attempt uncertain until inspection and --fresh or expiry.

The private ~/.local/share/tend/once directory holds local SQLite state, including successful output. Records expire after 24 hours and are removed on the next invocation. Aggregate daily counters remain. There is no automatic sharing between machines. Use a single Tend owner for a distributed step. Never use text likeness, elapsed time or session volume as proof of duplicated intent.
