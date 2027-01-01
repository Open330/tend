# Tend readiness without systemd

For a Linux or macOS host without a working systemd user bus, run the
foreground watcher from the checkout under a supervisor or in a terminal.
Choose one scheduler per host. Stop the systemd timer first if it is active.
The fallback lock covers only other instances of this wrapper under the same
home directory.

```sh
python3 scripts/readiness-watch.py --expect-host june-mba
```

Replace the example host with the expected Fleet alias, repeat the option
for more hosts, or omit it for local checks. The wrapper starts the
[readiness checker](HEALTH.md) immediately and waits 300 seconds between
the end of one check and the next run. Ctrl-C or SIGTERM stops the watcher.
Its POSIX lock releases on exit, including crashes. Leave the lock file
in place. A duplicate invocation exits with code 1.

The watcher prints JSON containing host aliases. Its private snapshot is
`~/.local/state/tend-readiness/watch.json`. The systemd snapshot
`latest.json` is independent, so running the fallback preserves evidence
of a stalled timer.

## Check the watcher independently

Run this read-only probe from a second terminal or a separate monitoring
service. Route nonzero results to the operator through that service.

```sh
python3 scripts/readiness-watch.py --status --expect-host june-mba
```

A zero exit means the watcher lock is held and a valid report covering the
expected hosts is at most 900 seconds old. A missing lock or missing,
future-dated or stale report exits 1. Unreadable, incomplete or malformed
evidence exits 3. Allow the first scan to finish before checking. A fresh
scan may contain findings. Check the full health evidence separately.

```sh
python3 scripts/reliability-evidence.py --expect-host june-mba \
  --snapshot "$HOME/.local/state/tend-readiness/watch.json" --json
```

The wrapper does not install a scheduler, restart itself or send notifications.
