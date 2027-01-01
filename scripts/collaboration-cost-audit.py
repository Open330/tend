#!/usr/bin/env python3
"""Summarize local Tend traffic and recorded tool-output bytes, without bodies.

Daemon audit counts are IPC operations, NOT model calls. Optional Codex/Claude
session files measure recorded tool output, NOT billable model tokens. Nothing
is sent anywhere and no live agent, mailbox, or read marker is changed.
"""
import argparse
import collections
import datetime as dt
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sys


def default_audit_path():
    override = os.environ.get("XDG_DATA_HOME")
    if override and Path(override).is_absolute():
        data_home = Path(override)
    elif sys.platform == "darwin":
        data_home = Path.home() / "Library/Application Support"
    elif sys.platform == "win32":
        data_home = Path(os.environ.get("APPDATA") or Path.home() / "AppData/Roaming")
    else:
        data_home = Path.home() / ".local/share"
    return data_home / "tend/collaboration-audit.ndjson"


def audit_files(path):
    # Tend keeps one rotated generation. Do not glob backups or unrelated logs.
    return [candidate for candidate in (path.with_name(path.name + ".1"), path)
            if candidate.is_file()]


def audit_records(paths):
    for path in paths:
        yield from records(path)


def records(path):
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            try:
                value = json.loads(line)
                if isinstance(value, dict):
                    yield value
            except (ValueError, UnicodeError):
                continue  # A live writer can leave an incomplete last line.


def timestamp(value):
    try:
        return dt.datetime.fromisoformat(value.replace("Z", "+00:00")).astimezone(dt.timezone.utc)
    except (ValueError, TypeError, AttributeError):
        return None


def payload_bytes(value):
    if isinstance(value, str):
        return value.encode("utf-8")
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def tend_call(name, arguments):
    # Exact direct tools; arbitrary source paths or prose mentioning Tend
    # are not enough to classify an execution as a Tend call.
    if re.fullmatch(r"(?:mcp__tend__|tend[.:])?tend_[a-z_]+", name):
        return name, arguments
    raw = arguments if isinstance(arguments, str) else json.dumps(arguments)
    if name in ("exec", "functions.exec"):
        if re.search(r"tools\.mcp__tend__tend_\w+\s*\(", raw):
            return "exec:tend-tools (mixed output)", raw
        if "ALL_TOOLS" in raw and "tend" in raw:
            return "exec:tend-discovery (mixed output)", raw
    if name in ("exec", "functions.exec", "exec_command", "functions.exec_command", "Bash"):
        if re.search(r"\btend\s+(?:msg|peers|identity|reload|doctor|fleet)\b", raw):
            return "shell:tend (mixed output)", raw
    return None


def session_events(path):
    """Yield paired calls/results for both recorded provider formats."""
    pending = {}
    for row in records(path):
        at = timestamp(row.get("timestamp"))
        item = row.get("payload", {})
        if row.get("type") == "response_item":
            if item.get("type") in ("function_call", "custom_tool_call"):
                pending[item.get("call_id")] = (at, item.get("name", ""), item.get("arguments", item.get("input", {})))
            elif item.get("type") in ("function_call_output", "custom_tool_call_output"):
                call = pending.pop(item.get("call_id"), None)
                if call:
                    yield (at or call[0], call[1], call[2], item.get("output", ""))
        message = row.get("message", {})
        content = message.get("content", []) if isinstance(message, dict) else []
        if not isinstance(content, list):
            continue
        for item in content:
            if not isinstance(item, dict):
                continue
            if item.get("type") == "tool_use":
                pending[item.get("id")] = (at, item.get("name", ""), item.get("input", {}))
            elif item.get("type") == "tool_result":
                call = pending.pop(item.get("tool_use_id"), None)
                if call:
                    yield (at or call[0], call[1], call[2], item.get("content", ""))


DECISION_READ_OPERATIONS = ("decision_queue", "decision_history")
KNOWN_CLIENTS = ("cli", "watch", "mcp", "dashboard")
# A Fleet surface is a short label (`ios`, ...); anything else is reported as
# `other` so a free-form value cannot leak an identifier into the report.
SURFACE_LABEL = re.compile(r"[a-z][a-z0-9_-]{0,31}")


# The queue views a daemon records as `decision_filter`. Any other value is
# folded into `unknown`, never echoed.
DECISION_FILTERS = ("include", "hide", "ordinary", "only")
# Inclusive upper bounds: `query_limit` is caller-chosen, so exact values would
# let one caller create any number of groups.
QUERY_LIMIT_BANDS = ((50, "0-50"), (100, "51-100"), (500, "101-500"))
QUERY_LIMIT_BAND_ORDER = (*(name for _, name in QUERY_LIMIT_BANDS), "over-500", "unrecorded")


def count(value):
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def conditional_reads(row, reads):
    """Return (samples, hits, unknown reads) for the reads a line stands for.

    A single read's own flag is exact. A coalesced line is exact only with
    valid `conditional_samples`/`conditional_hits`; otherwise all its reads are
    unknown, since the flag describes only the last one. Failed reads have no
    conditional outcome.
    """
    if row.get("ok") is False:
        return 0, 0, 0
    if reads > 1:
        samples, hits = count(row.get("conditional_samples")), count(row.get("conditional_hits"))
        if samples is not None and hits is not None and hits <= samples <= reads:
            return samples, hits, 0
        return 0, 0, reads
    unchanged = row.get("conditional_unchanged")
    return (1, int(unchanged), 0) if isinstance(unchanged, bool) else (0, 0, 0)


def decision_read_route(row):
    """Route evidence recorded on the line itself, never inferred.

    `via_fleet` is written only when a Fleet controller relayed the call.
    Its absence is not proof of a local caller (older daemons and the read
    path may not record it), so it stays `unrecorded`, not `local`. The
    controller/actor fields are identifiers and are never reported.

    `decision_relay: true` is a routing hint the CLI declares about itself
    for a relayed decision queue/history read; the daemon does not verify
    it, so it is `relay_reported`, never `via_fleet`. Only the JSON boolean
    `true` counts (no truthy strings or numbers), and its absence or `false`
    still says nothing about locality, so those stay `unrecorded`. A
    recorded `via_fleet` takes precedence.
    """
    via = row.get("via_fleet")
    if not isinstance(via, dict):
        return ("relay_reported" if row.get("decision_relay") is True else "unrecorded"), None
    surface = via.get("surface")
    surface = surface if isinstance(surface, str) and SURFACE_LABEL.fullmatch(surface) else "other"
    return "via_fleet", (surface, via.get("device") is True)


def query_limit_band(limit):
    if limit is None:
        return "unrecorded"
    return next((name for upper, name in QUERY_LIMIT_BANDS if limit <= upper), "over-500")


def new_view_reads():
    return {"logical_calls": 0, "physical_records": 0,
            "conditional_logical_samples": 0, "conditional_logical_hits": 0,
            "conditional_unknown_reads": 0, "conditional_no_outcome_reads": 0,
            "response_bytes": 0, "response_bytes_records": 0}


def add_queue_view(entry, row, reads, conditional):
    """Split decision_queue reads by view, then by declared relay and limit band.

    Every key comes from a fixed set, so a ledger yields at most 5 views of
    2 x 5 shapes whatever its lines contain.
    """
    recorded = row.get("decision_filter")
    view = recorded if isinstance(recorded, str) and recorded in DECISION_FILTERS else "unknown"
    if view == "unknown":
        reason = "missing" if recorded is None else "unexpected"
        entry[f"decision_filter_{reason}_calls"] += reads
    shape = (row.get("decision_relay") is True, query_limit_band(count(row.get("query_limit"))))
    totals, shapes = entry["by_decision_filter"].setdefault(view, (new_view_reads(), {}))
    samples, hits, unknown = conditional
    wire = count(row.get("response_bytes"))
    for stats in (totals, shapes.setdefault(shape, new_view_reads())):
        stats["logical_calls"] += reads
        stats["physical_records"] += 1
        stats["conditional_logical_samples"] += samples
        stats["conditional_logical_hits"] += hits
        stats["conditional_unknown_reads"] += unknown
        stats["conditional_no_outcome_reads"] += reads - samples - unknown
        if wire is not None:
            stats["response_bytes"] += wire
            stats["response_bytes_records"] += 1


def finish_queue_views(views):
    rows = []
    for view in (*DECISION_FILTERS, "unknown"):
        if view not in views:
            continue
        totals, shapes = views[view]
        ordered = sorted(shapes.items(), key=lambda item: (item[0][0], QUERY_LIMIT_BAND_ORDER.index(item[0][1])))
        rows.append({"decision_filter": view, **totals,
                     "shapes": [{"relay_declared": relay, "query_limit_band": band, **stats}
                                for (relay, band), stats in ordered]})
    return rows


def new_decision_reads(operation):
    views = {"by_decision_filter": {}, "decision_filter_missing_calls": 0,
             "decision_filter_unexpected_calls": 0} if operation == "decision_queue" else {}
    if operation == "decision_history":
        views.update(burst_records=0, burst_calls=0, burst_response_bytes=0)
    return {"operation": operation, "logical_calls": 0, "physical_records": 0,
            "coalesced_records": 0, "max_coalesced_reads": 0,
            "failed_calls": 0, "error_records": 0,
            "response_bytes": 0, "response_bytes_records": 0,
            "max_response_bytes": 0, "request_bytes": 0, "request_bytes_records": 0,
            "records_straddling_since": 0, "calls_straddling_since": 0,
            "by_route": collections.Counter(), "via_fleet_surfaces": collections.Counter(),
            "by_client": collections.Counter(), "by_query_limit": collections.Counter(),
            "conditional_records": 0, "conditional_unchanged_records": 0,
            "conditional_logical_samples": 0, "conditional_logical_hits": 0,
            "conditional_unknown_reads": 0, "conditional_unknown_records": 0,
            "conditional_no_outcome_reads": 0, **views}


def add_decision_read(table, row, reads, since, at, client):
    """Fold one ledger line into the per-operation decision read summary.

    Counts physical lines and the logical calls they stand for side by side.
    Attribution comes only from fields written on the line: `via_fleet` and
    the OS-observed `actor.client_kind`; `query_limit` and `caller_pid` are
    reported as recorded facts (limit) or not at all (pid), never as a route.
    """
    operation = row.get("operation")
    if operation not in DECISION_READ_OPERATIONS:
        return
    entry = table.setdefault(operation, new_decision_reads(operation))
    entry["logical_calls"] += reads
    entry["physical_records"] += 1
    if reads > 1:
        entry["coalesced_records"] += 1
        first = timestamp(row.get("first_at"))
        # A rapid group is a lead for tracing readers. Coalescing does
        # not establish a shared caller or identical response content.
        if (operation == "decision_history" and first is not None and since <= first <= at
                and at - first <= dt.timedelta(seconds=1) and row.get("ok") is True):
            entry["burst_records"] += 1
            entry["burst_calls"] += reads
            entry["burst_response_bytes"] += count(row.get("response_bytes")) or 0
        if first is not None and first < since <= at:
            # Part of this line's reads happened before the window; the
            # ledger keeps only sums, so they cannot be split off.
            entry["records_straddling_since"] += 1
            entry["calls_straddling_since"] += reads
    entry["max_coalesced_reads"] = max(entry["max_coalesced_reads"], reads)
    if row.get("ok") is False:
        entry["failed_calls"] += reads
    if isinstance(row.get("error"), str):
        entry["error_records"] += 1  # Counted only: error text can name ids.
    wire = count(row.get("response_bytes"))
    if wire is not None:
        entry["response_bytes"] += wire
        entry["response_bytes_records"] += 1
        largest = count(row.get("max_response_bytes")) if reads > 1 else wire
        entry["max_response_bytes"] = max(entry["max_response_bytes"],
                                          largest if largest is not None else wire // reads)
    wire = count(row.get("request_bytes"))
    if wire is not None:
        entry["request_bytes"] += wire
        entry["request_bytes_records"] += 1
    route, fleet = decision_read_route(row)
    entry["by_route"][route] += reads
    if fleet:
        surface, device = fleet
        entry["via_fleet_surfaces"][f"{surface}{' (device)' if device else ''}"] += reads
    entry["by_client"][client if client in KNOWN_CLIENTS else "unknown"] += reads
    limit = count(row.get("query_limit"))
    entry["by_query_limit"]["unrecorded" if limit is None else str(limit)] += reads
    if isinstance(row.get("conditional_unchanged"), bool):
        # On a coalesced line the flag is the LAST read's only.
        entry["conditional_records"] += 1
        entry["conditional_unchanged_records"] += int(row["conditional_unchanged"])
    samples, hits, unknown = conditional_reads(row, reads)
    entry["conditional_logical_samples"] += samples
    entry["conditional_logical_hits"] += hits
    entry["conditional_unknown_reads"] += unknown
    entry["conditional_unknown_records"] += int(unknown > 0)
    entry["conditional_no_outcome_reads"] += reads - samples - unknown
    if operation == "decision_queue":
        add_queue_view(entry, row, reads, (samples, hits, unknown))


def finish_decision_reads(table):
    rows = []
    for operation in DECISION_READ_OPERATIONS:
        entry = table.get(operation)
        if entry is None:
            continue
        for field in ("by_route", "via_fleet_surfaces", "by_client", "by_query_limit"):
            entry[field] = dict(sorted(entry[field].items()))
        if "by_decision_filter" in entry:
            entry["by_decision_filter"] = finish_queue_views(entry["by_decision_filter"])
        records = entry["physical_records"]
        entry["calls_per_record"] = entry["logical_calls"] / records if records else None
        rows.append(entry)
    return rows


def summarize(audit, sessions, since, repeat_seconds):
    ipc = collections.Counter()
    ipc_failed = collections.Counter()
    ipc_metrics = collections.defaultdict(collections.Counter)
    unknown_at = 0
    shapes = {}
    decision_reads = {}
    ledgers = audit_files(audit)
    observed_from = observed_to = None
    if ledgers:
        for row in audit_records(ledgers):
            at = timestamp(row.get("at"))
            if at is None or at < since:
                continue
            # A coalesced console read stands for `coalesced_reads` calls from
            # `first_at` to `at`; its byte and elapsed fields are their sums.
            reads = row.get("coalesced_reads")
            reads = reads if isinstance(reads, int) and not isinstance(reads, bool) and reads >= 1 else 1
            first = timestamp(row.get("first_at")) if reads > 1 else None
            first = first if first is not None and since <= first <= at else at
            observed_from = min(observed_from, first) if observed_from else first
            observed_to = max(observed_to, at) if observed_to else at
            client = row.get("actor", {}).get("client_kind", "unknown")
            executable = row.get("actor", {}).get("executable")
            executable = executable if isinstance(executable, str) else None
            key = (client, row.get("operation", "unknown"))
            ipc[key] += reads
            add_decision_read(decision_reads, row, reads, since, at, client)
            # Split response shapes: a large preview must not hide small badge reads.
            view = row.get("read_view")
            view = next(iter(view), "unknown") if isinstance(view, dict) else view
            view = view if isinstance(view, str) else "unknown"
            limit = row.get("query_limit")
            limit = limit if isinstance(limit, int) and not isinstance(limit, bool) and limit >= 0 else None
            status, scope = row.get("status"), row.get("scope")
            status = status if isinstance(status, str) else None
            scope = scope if isinstance(scope, str) else None
            shape_key = (client, executable, key[1], view, limit, status, scope)
            shape = shapes.setdefault(shape_key, {"client": client, "operation": key[1],
                "executable": executable,
                "view": view, "query_limit": limit, "status": status, "scope": scope, "calls": 0, "response_bytes": 0,
                "response_bytes_samples": 0, "elapsed_samples": []})
            shape["calls"] += reads
            wire, elapsed = row.get("response_bytes"), row.get("elapsed_us")
            if isinstance(wire, int) and not isinstance(wire, bool) and wire >= 0:
                shape["response_bytes"] += wire
                shape["response_bytes_samples"] += reads
            if isinstance(elapsed, int) and not isinstance(elapsed, bool) and elapsed >= 0:
                # Per-read timings are not kept for coalesced reads: use their mean.
                shape["elapsed_samples"].extend([elapsed // reads] * reads)
            for field in ("request_bytes", "response_bytes", "elapsed_us", "message_bytes", "response_body_bytes", "response_body_json_bytes", "response_unique_body_bytes", "response_duplicate_body_bytes", "response_extra_unique_bytes",
                          "response_extra_bytes", "response_structure_bytes", "response_escape_bytes"):
                value = row.get(field)
                if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
                    metrics = ipc_metrics[key]
                    metrics[field] += value
                    metrics[field + "_samples"] += reads
                    largest = row.get("max_" + field) if reads > 1 else value
                    if not isinstance(largest, int) or isinstance(largest, bool) or largest < 0:
                        largest = value // reads  # only the mean is known
                    metrics["max_" + field] = max(metrics["max_" + field], largest)
            # Paired samples only: old ledger rows cannot supply request framing costs.
            wire, body = row.get("request_bytes"), row.get("message_bytes")
            if isinstance(wire, int) and not isinstance(wire, bool) and isinstance(body, int) and not isinstance(body, bool) and 0 <= body <= wire:
                metrics = ipc_metrics[key]
                metrics["request_body_bytes"] += body
                metrics["request_extra_bytes"] += wire - body
                metrics["request_cost_samples"] += 1
            if isinstance(row.get("conditional_unchanged"), bool):
                # merge_read keeps only the LAST read's flag: count lines, never
                # extrapolate it to the reads a coalesced line stands for.
                ipc_metrics[key]["conditional_samples"] += 1
                ipc_metrics[key]["conditional_hits"] += int(row["conditional_unchanged"])
            samples, hits, unknown = conditional_reads(row, reads)
            if samples or reads > 1:
                metrics = ipc_metrics[key]
                metrics["conditional_logical_samples"] += samples
                metrics["conditional_logical_hits"] += hits
                metrics["conditional_unknown_reads"] += unknown
                metrics["conditional_unknown_records"] += int(unknown > 0)
            if row.get("ok") is False:
                ipc_failed[key] += reads
    stats = {}
    seen_files = set()
    for path in sessions:
        resolved = path.resolve()
        if resolved in seen_files:
            continue
        seen_files.add(resolved)
        previous = {}
        for at, name, arguments, output in session_events(path):
            call = tend_call(name, arguments)
            if call is None:
                continue
            if at is None:
                unknown_at += 1
                continue
            if at < since:
                continue
            label, arguments = call
            stat = stats.setdefault(label, {"tool": label, "calls": 0, "output_bytes": 0,
                                           "max_output_bytes": 0, "same_result_repeats": 0,
                                           "same_result_repeat_bytes": 0})
            data = payload_bytes(output)
            stat["calls"] += 1
            stat["output_bytes"] += len(data)
            stat["max_output_bytes"] = max(stat["max_output_bytes"], len(data))
            # Compare normalized arguments, only within this session and a
            # short window. Repeated output is a review candidate, not a
            # claim that a necessary status check was wasted.
            if isinstance(arguments, str):
                try:
                    arguments = json.loads(arguments)
                except ValueError:
                    pass
            signature = (label, hashlib.sha256(payload_bytes(arguments)).digest())
            digest = hashlib.sha256(data).digest()
            last = previous.get(signature)
            if last and last[1] == digest and 0 <= (at - last[0]).total_seconds() <= repeat_seconds:
                stat["same_result_repeats"] += 1
                stat["same_result_repeat_bytes"] += len(data)
            previous[signature] = (at, digest)
    ipc_rows = []
    for (client, operation), count in sorted(ipc.items()):
        metrics = dict(ipc_metrics[(client, operation)])
        if metrics.get("request_cost_samples", 0):
            body = metrics["request_body_bytes"]
            metrics["request_extra_per_body_byte"] = metrics["request_extra_bytes"] / body if body else None
        if metrics.get("response_body_bytes_samples", 0):
            body = metrics.get("response_body_bytes", 0)
            metrics["extra_per_body_byte"] = metrics.get("response_extra_bytes", 0) / body if body else None
        if metrics.get("response_unique_body_bytes_samples", 0):
            unique = metrics.get("response_unique_body_bytes", 0)
            metrics["extra_per_unique_body_byte"] = metrics.get("response_extra_unique_bytes", 0) / unique if unique else None
        ipc_rows.append({"client": client, "operation": operation, "calls": count,
                         "failed": ipc_failed[(client, operation)], **metrics})
    shape_rows = []
    for shape in shapes.values():
        elapsed = sorted(shape.pop("elapsed_samples"))
        shape["elapsed_us_samples"] = len(elapsed)
        shape["p50_elapsed_us"] = elapsed[math.ceil(len(elapsed) * .5) - 1] if elapsed else None
        shape["p95_elapsed_us"] = elapsed[math.ceil(len(elapsed) * .95) - 1] if elapsed else None
        shape["elapsed_includes_wait"] = shape["operation"] == "wait"
        shape_rows.append(shape)
    return {
        "since": since.isoformat(),
        "units": "UTF-8 bytes of recorded tool results; not billed tokens",
        "caveats": ["IPC calls include watch/UI traffic, which is not model input.",
                    "IPC bytes are daemon wire responses, not final MCP/CLI output or billed tokens; timings exclude audit IO and socket writes.",
                    "Mixed execution outputs can include unrelated commands.",
                    "Body fields count request/reply/update/late/decision text after projection; raw UTF-8 and escaped JSON content exclude quotes.",
                    "extra_per_body_byte compares total IPC bytes beyond raw body text to raw body bytes; metadata is not inherently waste. Zero-body responses have no ratio.",
                    "Legacy or downgraded responses without body counters are unmeasured, not zero-cost.",
                    "Identical short-window results are candidates for review, not proven waste.",
                    "Only supplied session files are measured; provider caching/tokenization is unknown.",
                    "IPC shapes use recorded view, limit, status and scope; human_only and cursor/page position are not recorded.",
                    "IPC conditional_samples/conditional_hits count ledger lines by their flag, which on a coalesced line is only its last read's. conditional_logical_* count reads with an exact outcome; conditional_unknown_* are coalesced lines without valid per-read counts (legacy), never assumed hits or misses."],
        "audit_available": bool(ledgers),
        "audit_files": [str(path) for path in ledgers],
        "observed_from": observed_from.isoformat() if observed_from else None,
        "observed_to": observed_to.isoformat() if observed_to else None,
        "ipc": ipc_rows,
        "ipc_shapes": sorted(shape_rows, key=lambda row: row["response_bytes"], reverse=True),
        "decision_reads": finish_decision_reads(decision_reads),
        "decision_read_caveats": [
            "logical_calls counts the reads a coalesced line stands for; physical_records counts ledger lines.",
            "Successful console decision reads are held for a 5-minute coalescing window: reads at the end of the window may not be written yet, and a line straddling `since` counts reads from before it (records_straddling_since).",
            "Coalesced byte totals are sums over the reads that reported them; *_records counts lines, not reads.",
            "conditional_records/conditional_unchanged_records count lines; on a coalesced line the flag describes only its last read.",
            "logical_calls = conditional_logical_samples + conditional_unknown_reads + conditional_no_outcome_reads. Unknown reads are on coalesced lines without valid per-read counts (legacy); no-outcome reads failed or recorded no conditional result, which is not proof of an unconditional request.",
            "by_route is via_fleet only when the line records it; relay_reported is the CLI's own unverified decision_relay claim, not daemon-observed routing; unrecorded is not proof of a local caller. by_client is the OS-observed client kind; caller pid and query_limit are never used as attribution.",
            "by_decision_filter covers decision_queue only. Its unknown view holds reads whose filter was not recorded (decision_filter_missing_calls, e.g. older daemons) or not recognized (decision_filter_unexpected_calls); neither is assumed to be include. relay_declared is the same unverified claim as relay_reported, regardless of via_fleet.",
            "This section never reports error text, caller pids or Fleet controller/actor names."],
        "sessions_scanned": len(seen_files),
        "unmeasured_calls_without_timestamp": unknown_at,
        "tool_results": sorted(stats.values(), key=lambda s: s["output_bytes"], reverse=True),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--audit", type=Path, default=default_audit_path(),
                        help="Live audit path; also reads its retained .1 generation")
    parser.add_argument("--session", type=Path, action="append", default=[],
                        help="Codex or Claude JSONL; repeat for several sessions")
    parser.add_argument("--hours", type=float, default=24)
    parser.add_argument("--repeat-seconds", type=float, default=300)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if not 0 < args.hours < float("inf") or not 0 < args.repeat_seconds < float("inf"):
        parser.error("hours and repeat-seconds must be finite and positive")
    try:
        since = dt.datetime.now(dt.timezone.utc) - dt.timedelta(hours=args.hours)
        report = summarize(args.audit, args.session, since, args.repeat_seconds)
    except (OSError, OverflowError) as error:
        parser.exit(1, f"audit failed: {error}\n")
    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
        return
    print(f"Since {report['since']}; recorded output bytes, NOT billed tokens")
    print(f"Observed {report['observed_from']} .. {report['observed_to']}; "
          f"{len(report['audit_files'])} retained audit files (not a guaranteed full time window)")
    print("IPC calls (watch/UI calls do not imply model token costs):")
    if not report["audit_available"]:
        print("  Audit file unavailable; IPC usage is unknown, not zero.")
    for row in report["ipc"]:
        print(f"  {row['client']:8} {row['operation']:12} {row['calls']:6} calls {row['failed']:4} failed")
        if row.get("response_bytes_samples"):
            print(f"    IPC responses: {row['response_bytes']} bytes / {row['response_bytes_samples']} measured calls")
        if row.get("elapsed_us_samples"):
            print(f"    request elapsed: mean {row['elapsed_us'] / row['elapsed_us_samples'] / 1000:.2f} ms, "
                  f"max {row['max_elapsed_us'] / 1000:.2f} ms / {row['elapsed_us_samples']} measured calls")
    print("Largest IPC response shapes (request elapsed includes long-poll waiting):")
    for row in report["ipc_shapes"][:10]:
        p95 = row["p95_elapsed_us"]
        latency = f"{p95 / 1000:.2f} ms" if p95 is not None else "unmeasured"
        print(f"  {row['client']}/{row['operation']} view={row['view']} limit={row['query_limit']} status={row['status']} scope={row['scope']}: "
              f"{row['calls']} calls, {row['response_bytes']} bytes "
              f"({row['response_bytes_samples']} measured), p95 {latency}")
        print(f"    executable: {row['executable'] or 'unrecorded'}")
    if report["decision_reads"]:
        print("Console decision reads (logical calls / physical ledger lines):")
    for row in report["decision_reads"]:
        print(f"  {row['operation']}: {row['logical_calls']} calls / {row['physical_records']} lines "
              f"({row['coalesced_records']} coalesced, max {row['max_coalesced_reads']} per line), "
              f"{row['failed_calls']} failed, {row['error_records']} error lines")
        print(f"    responses: {row['response_bytes']} bytes / {row['response_bytes_records']} measured lines, "
              f"max single {row['max_response_bytes']}; straddling since: "
              f"{row['records_straddling_since']} lines / {row['calls_straddling_since']} calls")
        print(f"    route: {row['by_route']} fleet surfaces: {row['via_fleet_surfaces']}")
        print(f"    client: {row['by_client']} query_limit: {row['by_query_limit']}")
        if row.get("burst_records"):
            print(f"    history bursts within 1s: {row['burst_records']} groups, "
                  f"{row['burst_calls']} calls, {row['burst_response_bytes']} measured bytes")
        if row["conditional_records"]:
            print(f"    conditional: {row['conditional_unchanged_records']} unchanged / "
                  f"{row['conditional_records']} lines")
        if row["conditional_logical_samples"] or row["conditional_unknown_reads"]:
            print(f"    conditional reads: {row['conditional_logical_hits']} unchanged / "
                  f"{row['conditional_logical_samples']} exact; unknown coverage: "
                  f"{row['conditional_unknown_reads']} reads / {row['conditional_unknown_records']} lines; "
                  f"no outcome: {row['conditional_no_outcome_reads']} reads")
        for view in row.get("by_decision_filter", []):
            print(f"    filter {view['decision_filter']}: {view['logical_calls']} calls / "
                  f"{view['physical_records']} lines; conditional {view['conditional_logical_hits']} unchanged / "
                  f"{view['conditional_logical_samples']} exact, {view['conditional_unknown_reads']} unknown, "
                  f"{view['conditional_no_outcome_reads']} no outcome; {view['response_bytes']} bytes / "
                  f"{view['response_bytes_records']} measured lines")
    if report["decision_reads"]:
        for caveat in report["decision_read_caveats"]:
            print(f"  Note: {caveat}")
    print(f"Tool results from {report['sessions_scanned']} supplied sessions:")
    for row in report["tool_results"]:
        print(f"  {row['tool']}: {row['calls']} calls, {row['output_bytes']} bytes, "
              f"max {row['max_output_bytes']}; identical repeats {row['same_result_repeats']} "
              f"({row['same_result_repeat_bytes']} bytes)")
    if not args.session:
        print("  Supply --session PATH for actual recorded model-facing tool outputs.")
    for caveat in report["caveats"]:
        print(f"Note: {caveat}")


if __name__ == "__main__":
    main()
