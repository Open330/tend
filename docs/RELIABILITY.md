# Verifying Tend reliability

[Issue #987](https://github.com/Open330/tend/issues/987) holds the shared plan.
Before starting a PR, claim one failure scenario there, identify the affected
environments and link any overlapping work. Keep progress, dependencies and
remaining risks in that issue. Refer to it from each PR and leave it open
until the operator has verified the whole plan.

## Collect evidence on each target

Run this read-only check from the source checkout with the target's `tend`
and `tendd` on `PATH`. Replace `ALIAS` with the Fleet host you expect and
repeat `--expect-host` for each additional host. Replace `FILE` with the
manifest for the approved build on this platform.

```sh
python3 scripts/reliability-evidence.py --expect-host ALIAS \
  --snapshot ~/.local/state/tend-readiness/latest.json --max-age 900 \
  --artifact-manifest FILE --json
```

The manifest is a JSON object of the form
`{"tend":"<64 hex digits>","tendd":"<64 hex digits>"}`. Obtain the SHA-256
digests from a trusted build or release record. Hashing the installed copies
to create their own expected values would hide drift. Matching version
strings alone cannot identify a build. Verifying the running executable also
requires access to the local Linux daemon's socket peer and executable.

Point `--snapshot` at the file produced by the independent
[scheduled check](HEALTH.md#on-a-schedule). The report leaves that file
untouched. With the example settings, a missing snapshot or one older than
15 minutes is a problem. A fresh snapshot that omits an expected host
leaves its monitoring coverage unknown. A fresh scan can also record that
a host is missing. In that case the monitor covered the host, but the live
Fleet check still needs to establish connectivity.

Run the evidence check independently of the scheduled collector. If the
collector stops, it cannot flag its own silence. For local details on a
failed live probe, run `python3 scripts/check-tend-readiness.py --expect-host ALIAS`.

| Exit | Meaning |
| --- | --- |
| 0 | The checks passed for the observed scope. |
| 1 | A problem was detected. Inspect individual checks for other gaps. |
| 2 | Command usage error. |
| 3 | No problem was confirmed, but evidence is missing or inconclusive. |

## Inspect pending reviews of completed requests

The evidence report shows counts in `completed_original_steps`. For a local
preview with IDs, use a single aging snapshot.

```sh
tend review aging --json | python3 scripts/reliability_queue.py --preview-completed
```

Each review appears once, even if several reviews share an original request.
Inspect incomplete patches first, then locate evidence absent from the card,
compare later runs and possible copies, and inspect the remaining evidence.
Use `tend review show REVIEW_ID` to examine the result. No step records a
decision. A reported completion does not verify any evidence. Exit 3 means
the input is invalid or coverage is incomplete. Treat partial counts as
lower bounds and keep the preview private.

## What each PR must show

1. **Implemented.** The author records a failing example, the change,
   the regression test and the commit tested. The reviewer checks the
   relevant rows below against the PR and CI results.
2. **Deployed.** The operator records the target scope and time, verifies
   the installed and running build after restart, and checks coverage.
3. **Verified.** The operator repeats the scenario on the target with
   permission, records the result and any gaps, and assigns the next check
   for each unresolved risk. A passing CI run establishes only the first step.

| Area | Evidence to include |
| --- | --- |
| [Lifecycle](REVIEW.md#what-has-waited-too-long) | Compare `tend review aging --json` with the original requests. A reported completion must leave review pending until a person decides. Mark truncated counts as lower bounds. |
| [Delivery](design/recovery-lifecycle.md) | Use `tend review backlog --older-than 7d --limit 100 --plan --json`. Reconnect the same session and then a replacement in a fixture. Only the original session should clear its stopped state. Check for duplicate execution separately. |
| [Polling](HEALTH.md#queue-traffic-in-ci) | Compare identical filters, load and changes. Require identical pages and no missed updates. Count host reads and response bytes separately. `tend health --since 1h --compare 1h` counts daemon IPC calls. Quiet periods and gaps cannot prove savings. |
| Monitoring | In a fixture, stop collection past the age limit, confirm detection independently, then verify consecutive scheduled timestamps after recovery. Confirm notification receipt separately with consent. |
| Deployment | Match both binaries and the live process to the manifest. Confirm that a mismatched digest fails even when versions agree. Check all expected hosts. |
| Regression | Link CI for the tested commit and show that the new test catches the original failure. Repeat the affected checks after rollout. |

Include a rollback trigger and the last verified build and configuration.
If a change loses updates, duplicates work or bypasses a decision, pause
rollout. The authorized operator restores a compatible backup and repeats
the checks. Preserve pending work. A report never authorizes a resend,
approval, retirement or withdrawal.

Post only aggregate counts, test conditions and links to reviewed evidence.
Keep request bodies, host identifiers, private paths and credentials out of
public records.

## Held recoveries

The independent `held` check runs `tend review backlog --critical --json` at
all ages, including work that could have reached a recipient before a claim was
recorded. Counts can overlap the older claims check. Inspect individual IDs
with `tend review backlog --critical --plan` and look for a recipient turn,
tool use, terminal error and final reply before deciding whether to retry.
A closed recovery question does not prove that the original finished.
