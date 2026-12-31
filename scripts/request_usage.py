"""Offline Claude subagent tokens by explicit Tend request binding. See docs/REQUEST_USAGE.md."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re


FIELDS = ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")


def identifier(value):
    return isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9_.:-]{1,256}", value) is not None


def records(path):
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            if line.strip():
                row = json.loads(line)
                if not isinstance(row, dict):
                    raise ValueError("expected an object")
                yield row


def summarize(paths, bindings=(), *, inventory=False):
    """Resolve a binding only through a unique Agent/Task call and its result."""
    links = defaultdict(set)
    for link in bindings:
        if not isinstance(link, dict) or not all(identifier(link.get(k)) for k in
                                                 ("session_id", "tool_use_id", "request_id")):
            raise ValueError("invalid binding")
        links[link["session_id"], link["tool_use_id"]].add(link["request_id"])

    calls = defaultdict(set)
    results = defaultdict(set)
    events = defaultdict(set)
    counts = Counter()
    for path in dict.fromkeys(path.resolve() for path in paths):
        for row in records(path):
            sid = row.get("sessionId")
            message = row.get("message")
            if not isinstance(message, dict) or not identifier(sid):
                continue
            content = message.get("content")
            blocks = [b for b in content if isinstance(b, dict)] if isinstance(content, list) else []
            if row.get("type") == "user":
                result = row.get("toolUseResult")
                child = result.get("agentId") if isinstance(result, dict) else None
                replies = [b for b in blocks if b.get("type") == "tool_result"]
                if identifier(child) and len(replies) == 1 and not replies[0].get("is_error"):
                    tool = replies[0].get("tool_use_id")
                    if identifier(tool):
                        results[sid, tool].add(child)
                continue
            if row.get("type") != "assistant":
                continue
            agent = row.get("agentId")
            for block in blocks:
                if (block.get("type") == "tool_use" and block.get("name") in ("Agent", "Task")
                        and identifier(block.get("id"))):
                    calls[sid, block["id"]].add(agent if identifier(agent) else None)
            if not row.get("isSidechain") and not identifier(agent):
                continue  # Never add the parent's aggregate or a tool result's reported usage.
            mid = message.get("id")
            usage = message.get("usage")
            if not identifier(mid):
                counts["missing_usage_or_id"] += 1
                continue
            who = (sid, agent if identifier(agent) else None)
            if not isinstance(usage, dict):
                counts["missing_usage_or_id"] += 1
                events[mid].add((*who, None))
                continue
            values = tuple(usage.get(field) for field in FIELDS)
            if not all(type(v) is int and v >= 0 for v in values):
                counts["invalid_usage"] += 1
                continue
            # A gateway that reports nothing writes zeros. No real response has none: unknown, not free.
            events[mid].add((*who, values if any(values) else None))

    parents = defaultdict(set)
    for key, sources in calls.items():
        for child in results.get(key, ()):
            parents[key[0], child].add(key)
    counts["spawn_calls"] = len(calls)
    counts["unresolved_calls"] = sum(len(results.get(k, ())) != 1 for k in calls)
    counts["unknown_bindings"] = len(links.keys() - calls.keys())

    def owner(sid, agent):
        seen = set()
        while agent and agent not in seen:
            seen.add(agent)
            edges = parents.get((sid, agent), ())
            if len(edges) != 1:
                return None
            key, = edges
            if len(results[key]) != 1 or len(calls[key]) != 1:
                return None
            if key in links:
                return next(iter(links[key])) if len(links[key]) == 1 else None
            agent, = calls[key]
        return None

    totals = defaultdict(Counter)
    direct = defaultdict(Counter)
    for variants in events.values():
        amounts = {values for _, _, values in variants if values}
        if len(amounts) > 1:
            counts["conflicting_usage"] += 1
            continue
        owners = {owner(sid, agent) for sid, agent, _ in variants}
        request = next(iter(owners)) if len(owners) == 1 else None
        if amounts:
            tokens = dict(zip(FIELDS, amounts.pop()))
            tokens["messages"] = 1
        else:
            tokens = {"unmeasured_messages": 1}
        totals[request].update(tokens)
        places = {(sid, agent) for sid, agent, _ in variants}
        if inventory and len(places) == 1:
            sid, agent = next(iter(places))
            edges = parents.get((sid, agent), ())
            if len(edges) == 1:
                edge, = edges
                if len(results[edge]) == 1 and len(calls[edge]) == 1:
                    direct[edge].update(tokens)
    report = {"diagnostics": dict(counts), "unattributed": dict(totals.pop(None, {})),
              "requests": dict(totals)}
    if inventory:
        report["calls"] = [
            {"session_id": sid, "tool_use_id": tool,
             "child_ids": sorted(results.get((sid, tool), ())),
             "direct_usage": dict(direct.get((sid, tool), {}))}
            for sid, tool in sorted(calls)
        ]
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inventory", action="store_true", help="also show local call and child IDs")
    parser.add_argument("--bindings", type=Path, help="local JSONL of verified request to tool links")
    parser.add_argument("sessions", type=Path, nargs="+", help="Claude parent and child JSONL files")
    args = parser.parse_args()
    try:
        report = summarize(args.sessions, records(args.bindings) if args.bindings else (),
                           inventory=args.inventory)
    except (OSError, ValueError) as error:
        parser.error(f"cannot read audit input ({type(error).__name__})")
    print(json.dumps(report, sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
