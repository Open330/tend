# `tend health`

Has collaboration traffic or its error rate changed? `tend health` compares a
recent window of daemon IPC calls with the period just before it.

```sh
tend health                          # last 24h against the 7 days before it
tend health --since 6h --compare 2d
tend health --explain                # per-operation counts and limits
tend health --json                   # everything, for scripts
```

Durations are a whole number and `m`, `h`, `d` or `w`, up to 366 days. All
times are UTC. The command always exits 0 when it can print a report; read the
verdicts, not the exit code.

## What it reads

Only `collaboration-audit.ndjson` and its rotated `.1`, at the location this
config gives the daemon. It changes nothing and does not contact the daemon.
At most the newest 64 MiB of each file is read, one line at a time; lines over
1 MiB are skipped and counted. If the live file is cut this way, `.1` is not
read, because records between the two would be missing.

The output has counts and operation names only: no message bodies, error text,
agents, hosts, request ids or paths.

## Coverage

| Value | Meaning |
| --- | --- |
| `spanned` | Retained records reach back past the window's start. |
| `partial` | The ledger starts inside the window, or some of it was skipped or unreadable. |
| `missing` | Nothing is retained. Counts are `null` (unknown), not zero. |

Hourly rates divide by **retained** hours, so a 7-day baseline with two days
left is not understated. With under an hour retained (or less than the whole
window, if that is shorter) there is no rate. The ledger cannot show that the
daemon was down: that looks like silence, even in a `spanned` window.

## Verdicts

`elevated`, `not_elevated`, or `insufficient` with a reason. `not_elevated`
is not a clean bill of health, and falls in traffic are not flagged.

| Metric | Elevated when |
| --- | --- |
| `non_queue_calls_per_hour` | At least 2x the baseline |
| `error_share` | At least 2x and 1 point higher, 10 or more failures, and failures per hour at least 2x |
| `queue_reads_per_hour` (`decision_queue` reads) | At least 2x the baseline |
| `queue_share` (`decision_queue` reads / all calls) | 20 points higher, and queue reads per hour at least 2x |

The two queue metrics answer different questions: the rate catches more
polling even when it already was most of the traffic, the share catches polling
taking over. One chatty console can raise both. If the daemon began recording
queue reads partway through the baseline, their baseline rate is understated
and growth can be reported that did not happen.

Each needs 100 matching calls on both sides, an hour retained in the current
window, and a baseline retaining at least as much time as the current window.
Nothing is judged if a file is unreadable, over 1% of lines were skipped, or
collaboration is disabled in the config.

## Reading the counts

- **Coalesced reads.** The daemon merges identical console decision reads for
  up to 5 minutes. Each line counts as all its reads, in the window of its last
  one. `boundary_calls` are those on lines that began before the window; some
  belong to the window before. The newest reads may not be written yet. A line
  whose merge cannot be real (no reads, a failed call, or a first read after
  its last) is skipped as malformed.
- **Failed queue reads** count as queue reads and as failures: retries are
  polling too. They never count as conditional samples.
- **Relay-declared reads** are a caller's own unverified claim. An undeclared
  read is not proof of a local caller.
- **Conditional hits.** Coalesced lines may carry `conditional_samples` and
  `conditional_hits`. Without them only the last read's result is known, so all
  of the line's calls are `unknown_calls`. The overall `conditional` counts and
  `conditional_hit_share` mix mailbox and queue reads, so they do not describe
  queue polling. Use the queue fields below for that.
- **Unchanged is not free.** It means the queue still matched the caller's
  copy. The daemon read and compared the whole queue to find out, and the call
  still happened. At most the reply is smaller; a very small queue is sent in
  full anyway. Coalescing shortens the ledger, not the work. To cut the cost,
  look at `queue_reads_per_hour`, not at a high unchanged share.
- Calls are IPC operations, including UI polling. They are not model calls or
  tokens.

### Queue outcomes

`counts.queue` covers `decision_queue` reads only, and
`counts.queue_relay_declared` the relay-declared part of them. Every read is in
exactly one of these:

| Field | Reads |
| --- | --- |
| `failed` | Failed, so without an outcome |
| `conditional.samples` | Outcome known; `conditional.hits` of them were unchanged |
| `conditional.unknown_calls` | On a coalesced line without usable counters |
| `no_outcome_calls` | Succeeded with no outcome recorded, such as an unconditional read |

Each window has two shares for them, prefixed `queue_` or
`queue_relay_declared_`:

- `unchanged_share` is `hits / samples`, or `null` (shown as `unknown`) without
  samples.
- `outcome_coverage` is `samples / (calls - failed)`, or `null` without a
  successful read. With low coverage, the unchanged share describes only a few
  of the reads.
