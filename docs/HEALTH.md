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
  copy. The daemon still built and compared the queue page to find out, though it
  may have [reused the reviews in it](FLEET.md#health-and-consistency), and the
  call still happened. At most the reply is smaller; a very small queue is sent in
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

## Readiness check

For the [reliability verification procedure](RELIABILITY.md), combine a fresh
check with the age of the scheduled report, build identity and the state of
pending work.

From a source checkout, `scripts/check-tend-readiness.py` checks this machine's
CLI, running tendd, Fleet coverage, dashboard, notifier and the `tend health`
verdicts. It uses the `tend` on `PATH`. It is read-only: it uses no SSH, starts
nothing and sends no notification.

The readiness scan also flags at least 4,800 confirmed unchanged queue reads
in a day (200 per hour on average). The shorter check in
`scripts/reliability-evidence.py` flags at least 600 in **each** of two adjacent
hours. Both require full ledger coverage and confirmed unchanged responses for
at least 99% of measured queue outcomes in each window. At these volumes,
measurement coverage below 95% of calls makes the comparison inconclusive.
Unmeasured calls never count as changes. Boundary calls are subtracted
from the volume threshold. These are investigation thresholds for steady
polling that can escape the growth comparisons. Several legitimate controllers
can reach them. Check the readers before changing their polling intervals.

For history reads, `python3 scripts/collaboration-cost-audit.py --hours 24`
reports successful groups of two or more reads recorded together within one
second. It excludes groups crossing the start of the window. The byte count
sums measured IPC responses. A group alone cannot establish whether callers
or response contents match.

```sh
# Once
python3 scripts/check-tend-readiness.py --expect-host june-mba

# Every 5 minutes, keeping the latest summary in a file
python3 scripts/check-tend-readiness.py --expect-host june-mba \
  --watch 300 --json --save "$HOME/tend-readiness.json"
```

| Exit code | Meaning |
| --- | --- |
| `0` | Every check passed. |
| `1` | At least one problem was found. |
| `2` | Bad arguments, or `--save` could not write. |
| `3` | No problem was found, but some data was unavailable. |

- `--watch` waits that many seconds after each scan and runs until Ctrl-C, then
  exits with the last scan's code. It does not alert anyone: read the output or
  the saved file, and check `checked_at` to see that it is still running.
- `--save` replaces the file atomically. Its directory must exist.
- A dashboard or notifier that is switched off counts as a problem.
- `--expect-host` is repeatable, and `--expect-version` requires that version of
  both the CLI and tendd.
- The output includes Fleet host aliases. Review it before sharing.

### On a schedule

For hosts without a working user bus, see the [foreground readiness watcher](READINESS_WATCH.md).

On Linux, `scripts/systemd/` has an example user service and timer that scan
every 5 minutes. Nothing installs or enables them for you, and they need no root
or network. Each run is one scan that exits; nothing stays running in between.

From a source checkout, check the units, then install them with the script:

```sh
systemd-analyze --user verify scripts/systemd/tend-readiness.service \
  scripts/systemd/tend-readiness.timer
install -Dm755 -t ~/.local/lib/tend scripts/check-tend-readiness.py
install -Dm644 -t ~/.config/systemd/user scripts/systemd/tend-readiness.service \
  scripts/systemd/tend-readiness.timer
systemctl --user daemon-reload
```

The script is a copy, so install it again after updating the checkout.

To require Fleet hosts, run `systemctl --user edit tend-readiness.service` and
add your own aliases:

```ini
[Service]
Environment="TEND_READINESS_ARGS=--expect-host ALIAS1 --expect-host ALIAS2"
```

Use the same drop-in to change `PATH` if `tend` is not in `~/.local/bin`,
`~/.cargo/bin` or a system directory. The service does not see variables that
only your shell sets.

Try one scan, then turn on the timer:

```sh
systemctl --user start tend-readiness.service
systemctl --user show tend-readiness.service -p Result -p ExecMainStatus
systemctl --user enable --now tend-readiness.timer
systemctl --user list-timers tend-readiness.timer
```

- **Summary.** The latest finished scan is `tend-readiness/latest.json` in
  `~/.local/state` (`~/.config` before systemd 254), readable only by you.
- **Service result.** `Result=success` means that the scan finished, even with
  problems or unavailable data. Read `status` in the summary for the verdict.
- **Failures.** Bad arguments, a missing or crashing script, a failed write, or
  a scan over 4 minutes fail the service. The previous summary stays, so also
  check `checked_at`. See `journalctl --user -u tend-readiness.service`.
- **Logged out.** User timers normally stop when you log out. Lingering
  (`loginctl enable-linger`) keeps them running and may need an administrator.

To remove it:

```sh
systemctl --user disable --now tend-readiness.timer
rm ~/.config/systemd/user/tend-readiness.{service,timer}
rm -rf ~/.config/systemd/user/tend-readiness.service.d
rm ~/.local/lib/tend/check-tend-readiness.py
systemctl --user daemon-reload
```

## Queue traffic in CI

`tend health` reports what a live daemon recorded. To catch polling regressions
before release, CI runs a fixed workload against a private daemon and relay:

```sh
python3 scripts/decision-traffic-check.py target/debug/tend target/debug/tendd
```

A simulated console polls three filters, 100 items per page, over 240 reviews.
After one cold poll it makes 60 more, with a review filed or decided every fifth
poll. Each poll must:

- return the correct current pages, resending only those that changed;
- use exactly one `hello`, one `decision_queues` request and one Fleet reply;
- stay within its byte budgets: 1 KiB per queue reply when nothing changed, and
  about the size of the cold poll when a page did.

It counts IPC commands and bytes and Fleet reply bytes, not elapsed time, CPU or
database work. It does not cover SSH, or the controller's reuse window: it polls
the relay directly.
