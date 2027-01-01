"""Evaluate two adjacent hours of tend health schema 1, without reading the ledger."""
import re
from datetime import datetime, timedelta, timezone


# A decision read may sit in a coalesced record for five minutes. After two
# such intervals of silence we cannot rely on this ledger for a live check.
MAX_LAG = timedelta(minutes=10)
HOUR = timedelta(hours=1)
METRICS = {"queue_reads_per_hour", "queue_share", "error_share", "non_queue_calls_per_hour"}


def _instant(value):
    # Rust writes RFC3339 with up to nine fractional digits. Python 3.10
    # accepts fractions of exactly three or six digits and needs a UTC offset.
    text = re.sub(r"\.(\d+)", lambda m: "." + m[1][:6].ljust(6, "0"), value)
    stamp = datetime.fromisoformat(text.replace("Z", "+00:00"))
    if stamp.tzinfo is None:
        raise ValueError
    return stamp


def _window(window, end):
    if _instant(window["end"]) != end or _instant(window["start"]) != end - HOUR:
        raise ValueError
    if window["coverage"] == "missing" and window["counts"] is None:
        return None
    counts = window["counts"]
    queue = counts["queue"]
    conditional = queue["conditional"]
    reads, failed = queue["calls"], queue["failed"]
    samples, hits = conditional["samples"], conditional["hits"]
    boundary = counts["boundary_calls"]
    calls, failures = counts["calls"], counts["failed"]
    missing, unknown = queue["no_outcome_calls"], conditional["unknown_calls"]
    numbers = (reads, failed, samples, hits, boundary, calls, failures, missing, unknown)
    if any(type(n) is not int or not 0 <= n < 2**64 for n in numbers):
        raise ValueError
    if (reads != counts["queue_reads"] or hits > samples or boundary > calls
            or not failed <= failures <= calls or reads - failed > calls - failures
            or samples + missing + unknown + failed != reads):
        raise ValueError
    return {
        "spanned": window["coverage"] == "spanned",
        "calls": calls, "failed": failures, "boundary_calls": boundary,
        "queue_reads": reads, "queue_failed": failed, "queue_unchanged": hits, "queue_samples": samples,
        "queue_unchanged_share": hits / samples if samples else None,
        "queue_outcome_coverage": samples / (reads - failed) if reads > failed else None,
    }


def traffic(health: dict, *, now=None) -> dict:
    """Check for observed IPC anomalies. A quiet ledger cannot prove improvement."""
    evidence = {}

    def result(status, detail):
        return dict(status=status, detail=detail, **evidence)

    try:
        if type(health["schema"]) is not int or health["schema"] != 1:
            return result("unknown", "Unsupported IPC report schema")
        stamp = _instant(health["generated_at"])
        ledger = health["ledger"]
        if ledger["recording"] is not True:
            return result("unknown", "IPC recording disabled or unavailable")
        current = evidence["current"] = _window(health["current"], stamp)
        baseline = evidence["baseline"] = _window(health["baseline"], stamp - HOUR)
        if not current:
            return result("unknown", "No retained IPC records for the current hour")
        if not timedelta(0) <= (now or datetime.now(timezone.utc)) - stamp <= MAX_LAG:
            return result("unknown", "Stale or future IPC report")
        lag = stamp - _instant(ledger["last_record_at"])
        if not timedelta(0) <= lag <= MAX_LAG:
            return result("unknown", "No recent IPC ledger update or inconsistent clock")
        if current["queue_failed"]:
            return result("problem", "Queue reads failed in the current hour")
        verdicts = {row["metric"]: row["verdict"] for row in health["comparisons"]}
        if any(verdicts.get(key) == "elevated" for key in METRICS):
            return result("problem", "Elevated IPC traffic or error share in tend health")
        if not baseline:
            return result("unknown", "No retained IPC baseline")
        if not current["spanned"] or not baseline["spanned"]:
            return result("unknown", "Partial IPC ledger coverage")
        # Growth comparisons alone miss a busy polling loop at steady state.
        # Discount all boundary calls, even those for other operations.
        if any(w["queue_reads"] - w["boundary_calls"] >= 600
               and w["queue_samples"] * 100 < 95 * w["queue_reads"]
               for w in (current, baseline)):
            return result("unknown", "High polling volume with less than 95% outcome coverage")
        if all(w["queue_unchanged"] - w["boundary_calls"] >= 600
               and w["queue_unchanged"] * 100 >= 99 * w["queue_samples"]
               for w in (current, baseline)):
            return result("problem", "Sustained unchanged polling in both hours. Check relay readers.")
        if not current["queue_reads"] or not baseline["queue_reads"]:
            return result("unknown", "An hour has no recorded queue reads. Verify polling activity.")
        if not current["queue_samples"] or not baseline["queue_samples"]:
            return result("unknown", "An hour has no recorded queue outcomes")
        # A quiet non-queue workload alone should not invalidate a polling comparison.
        if verdicts.get("non_queue_calls_per_hour") not in ("insufficient", "not_elevated"):
            return result("unknown", "Missing non-queue IPC comparison")
        if any(verdicts.get(key) != "not_elevated" for key in METRICS - {"non_queue_calls_per_hour"}):
            return result("unknown", "Insufficient IPC comparisons")
        # tend health flags increases only. Use the same factor in reverse as
        # a reason to check for a gap, not as evidence that polling stopped.
        if current["queue_reads"] * 2 <= baseline["queue_reads"]:
            return result("unknown", "Queue reads fell by at least half. Verify polling continuity.")
        return result("ok", "No observed IPC elevation. Polling continuity and wire bytes unverified.")
    except (KeyError, TypeError, ValueError, OverflowError, AttributeError):
        return result("unknown", "Missing or inconsistent IPC evidence")
