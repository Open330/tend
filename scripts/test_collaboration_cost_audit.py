"""Regression checks for attribution, pairing and bounded duplicate reporting."""
import contextlib
import datetime as dt
import io
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "cost_audit", Path(__file__).with_name("collaboration-cost-audit.py"))
audit = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(audit)


class CostAuditTests(unittest.TestCase):
    def test_history_bursts_exclude_failures_long_and_straddling_groups(self):
        at = audit.timestamp("2027-01-01T10:00:00Z")
        table = {}
        for seconds, ok in [(1, True), (2, True), (0, False), (61, True), (-1, True)]:
            row = {"operation": "decision_history", "ok": ok, "response_bytes": 300,
                   "first_at": (at - dt.timedelta(seconds=seconds)).isoformat()}
            audit.add_decision_read(table, row, 3, at - dt.timedelta(minutes=1), at, "unknown")
        entry = table["decision_history"]
        self.assertEqual((entry["burst_records"], entry["burst_calls"],
                          entry["burst_response_bytes"]), (1, 3, 300))

    def test_default_path_matches_platform_and_absolute_xdg_override(self):
        for platform, suffix in [("darwin", "Library/Application Support"),
                                 ("linux", ".local/share"), ("win32", "AppData/Roaming")]:
            with self.subTest(platform=platform), patch.object(audit.sys, "platform", platform), \
                    patch.dict(audit.os.environ, {}, clear=True):
                self.assertEqual(audit.default_audit_path(),
                                 Path.home() / suffix / "tend/collaboration-audit.ndjson")
        with tempfile.TemporaryDirectory() as directory, \
                patch.dict(audit.os.environ, {"XDG_DATA_HOME": directory}):
            self.assertEqual(audit.default_audit_path(), Path(directory) / "tend/collaboration-audit.ndjson")
        with patch.object(audit.sys, "platform", "darwin"), \
                patch.dict(audit.os.environ, {"XDG_DATA_HOME": "relative"}):
            self.assertEqual(audit.default_audit_path(),
                             Path.home() / "Library/Application Support/tend/collaboration-audit.ndjson")

    def test_rotation_retains_usage_and_separates_experiment_executables(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            rotated = ledger.with_name(ledger.name + ".1")
            base = {"operation": "list", "read_view": "full", "ok": True,
                    "response_bytes": 100, "elapsed_us": 1000}
            installed = dict(base, at="2026-10-20T01:00:00Z",
                             actor={"client_kind": "unknown", "executable": "/Applications/Tend.app/Tend"})
            experiment = dict(base, at="2026-10-20T02:00:00Z",
                              actor={"client_kind": "unknown", "executable": "/tmp/experiment/Tend"})
            rotated.write_text(json.dumps(dict(installed, at="2026-10-19T01:00:00Z")) + "\n" +
                               json.dumps(installed) + "\n")
            ledger.write_text(json.dumps(experiment) + "\n")
            since = dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc)
            report = audit.summarize(ledger, [], since, 300)
            self.assertEqual(report["ipc"][0]["calls"], 2)
            self.assertEqual(report["ipc"][0]["response_bytes"], 200)
            self.assertEqual(report["audit_files"], [str(rotated), str(ledger)])
            self.assertEqual(report["observed_from"], "2026-10-20T01:00:00+00:00")
            self.assertEqual(report["observed_to"], "2026-10-20T02:00:00+00:00")
            self.assertEqual(len(report["ipc_shapes"]), 2)
            ledger.unlink()  # Between rotation and the next append, .1 is still evidence.
            report = audit.summarize(ledger, [], since, 300)
            self.assertTrue(report["audit_available"])
            self.assertEqual(report["ipc"][0]["calls"], 1)

    def test_coalesced_console_reads_count_every_read(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"actor": {"client_kind": "unknown"}, "operation": "decision_queue",
                    "read_view": "full", "query_limit": 500, "scope": "all", "ok": True}
            coalesced = dict(base, at="2026-10-20T01:05:00Z", first_at="2026-10-20T01:00:00Z",
                             coalesced_reads=60, response_bytes=6000, max_response_bytes=150,
                             elapsed_us=600)
            single = dict(base, at="2026-10-20T01:10:00Z", response_bytes=90, elapsed_us=20)
            ledger.write_text(json.dumps(coalesced) + "\n" + json.dumps(single) + "\n")
            since = dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc)
            report = audit.summarize(ledger, [], since, 300)
            row = report["ipc"][0]
            self.assertEqual((row["operation"], row["calls"]), ("decision_queue", 61))
            self.assertEqual(row["response_bytes"], 6090)
            self.assertEqual(row["response_bytes_samples"], 61)
            self.assertEqual(row["max_response_bytes"], 150)
            self.assertEqual(row["max_elapsed_us"], 20)
            self.assertEqual(report["observed_from"], "2026-10-20T01:00:00+00:00")
            shape = report["ipc_shapes"][0]
            self.assertEqual((shape["calls"], shape["elapsed_us_samples"]), (61, 61))

    def test_decision_reads_separate_logical_physical_route_and_edges(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            actor = {"client_kind": "dashboard", "caller_pid": 4242, "executable": "/opt/tend"}
            base = {"actor": actor, "operation": "decision_queue", "read_view": "full",
                    "query_limit": 500, "scope": "all", "ok": True}
            rows = [
                # Straddles `since`: 10 reads, some before the window.
                dict(base, at="2026-10-20T00:02:00Z", first_at="2026-10-19T23:58:00Z",
                     coalesced_reads=10, response_bytes=1000, max_response_bytes=400,
                     conditional_unchanged=True),
                dict(base, at="2026-10-20T01:00:00Z", response_bytes=90, request_bytes=60,
                     via_fleet={"controller": "secret-host", "actor": "person@example",
                                "surface": "ios", "device": True}),
                dict(base, at="2026-10-20T01:01:00Z", query_limit=50,
                     via_fleet={"controller": "secret-host", "actor": "person@example",
                                "surface": "Free Form id-123"}),
                dict(base, at="2026-10-20T01:02:00Z", ok=False, error="unknown request rq-secret",
                     actor={"client_kind": "unknown", "caller_pid": 7}),
                dict(base, at="2026-10-20T01:03:00Z", operation="list"),  # not a decision read
                dict(base, at="2026-10-19T23:00:00Z"),  # before since
            ]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            since = dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc)
            report = audit.summarize(ledger, [], since, 300)
            (row,) = report["decision_reads"]
            self.assertEqual(row["operation"], "decision_queue")
            self.assertEqual((row["logical_calls"], row["physical_records"]), (13, 4))
            self.assertEqual((row["coalesced_records"], row["max_coalesced_reads"]), (1, 10))
            self.assertEqual((row["records_straddling_since"], row["calls_straddling_since"]), (1, 10))
            self.assertEqual((row["failed_calls"], row["error_records"]), (1, 1))
            self.assertEqual((row["response_bytes"], row["response_bytes_records"]), (1090, 2))
            self.assertEqual(row["max_response_bytes"], 400)
            self.assertEqual((row["request_bytes"], row["request_bytes_records"]), (60, 1))
            self.assertEqual(row["by_route"], {"unrecorded": 11, "via_fleet": 2})
            self.assertEqual(row["via_fleet_surfaces"], {"ios (device)": 1, "other": 1})
            self.assertEqual(row["by_client"], {"dashboard": 12, "unknown": 1})
            self.assertEqual(row["by_query_limit"], {"50": 1, "500": 12})
            # A coalesced flag is the last read's: counted per line, not per read.
            self.assertEqual((row["conditional_records"], row["conditional_unchanged_records"]), (1, 1))
            # Logical totals agree with the existing per-client IPC rows.
            ipc_decision = sum(r["calls"] for r in report["ipc"] if r["operation"] == "decision_queue")
            self.assertEqual(ipc_decision, row["logical_calls"])
            # The IPC rows must not extrapolate the last read's flag to all 10 reads.
            ipc_rows = [r for r in report["ipc"] if r["operation"] == "decision_queue"]
            self.assertEqual(sum(r.get("conditional_samples", 0) for r in ipc_rows), row["conditional_records"])
            self.assertEqual(sum(r.get("conditional_hits", 0) for r in ipc_rows),
                             row["conditional_unchanged_records"])
            encoded = json.dumps(report)
            for secret in ("secret-host", "person@example", "rq-secret", "Free Form", "4242"):
                self.assertNotIn(secret, encoded)

    CONDITIONAL_FIELDS = ("conditional_logical_samples", "conditional_logical_hits",
                          "conditional_unknown_reads", "conditional_unknown_records")

    @staticmethod
    def replay_window(minute, flags, counted=True):
        """One ledger line for a window of polls, merged as the daemon does.

        Each flag is a read's `conditional_unchanged`, None when unrecorded.
        """
        line = {"actor": {"client_kind": "dashboard"}, "operation": "decision_queue", "ok": True,
                "at": f"2026-10-20T01:{minute + 4:02}:00Z"}
        if flags[-1] is not None:
            line["conditional_unchanged"] = flags[-1]
        if len(flags) > 1:
            line.update(first_at=f"2026-10-20T01:{minute:02}:00Z", coalesced_reads=len(flags))
            if counted:
                line.update(conditional_samples=sum(flag is not None for flag in flags),
                            conditional_hits=sum(flag is True for flag in flags))
        return line

    def replay(self, rows):
        """Return the only decision row, after checking it against the IPC row."""
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            report = audit.summarize(ledger, [], dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
        (row,), (ipc,) = report["decision_reads"], report["ipc"]
        self.assertEqual([ipc.get(field, 0) for field in self.CONDITIONAL_FIELDS],
                         [row[field] for field in self.CONDITIONAL_FIELDS])
        self.assertEqual(row["logical_calls"], row["conditional_logical_samples"] +
                         row["conditional_unknown_reads"] + row["conditional_no_outcome_reads"])
        return row

    def conditional(self, row):
        return tuple(row[field] for field in self.CONDITIONAL_FIELDS)

    def test_conditional_replay_of_idle_polling_is_exact(self):
        row = self.replay([
            self.replay_window(0, [False] + [True] * 59),  # first read fills the cache
            self.replay_window(5, [True] * 60),
            self.replay_window(10, [True] * 59 + [False]),  # last flag alone would say "miss"
            self.replay_window(15, [True]),  # a lone read needs no counts
        ])
        self.assertEqual(row["logical_calls"], 181)
        self.assertEqual(self.conditional(row), (181, 179, 0, 0))
        # The line-based fields keep their old meaning.
        self.assertEqual((row["conditional_records"], row["conditional_unchanged_records"]), (4, 3))

    def test_conditional_replay_keeps_legacy_coalesced_reads_unknown(self):
        row = self.replay([
            self.replay_window(0, [False] + [True] * 9),
            self.replay_window(5, [True] * 20, counted=False),
            self.replay_window(10, [None] * 5, counted=False),
            self.replay_window(15, [False]),  # legacy single line: its flag is exact
            self.replay_window(20, [None]),
            self.replay_window(25, [None, True, None]),
            self.replay_window(30, [None, None]),  # recorded zero is known, not legacy
        ])
        self.assertEqual(self.conditional(row), (12, 10, 25, 2))
        self.assertEqual(row["conditional_no_outcome_reads"], 5)

    def test_conditional_replay_gives_failed_reads_no_outcome(self):
        failed = dict(self.replay_window(5, [None]), ok=False, error="unavailable")
        row = self.replay([self.replay_window(0, [True] * 10), failed,
                           dict(failed, conditional_unchanged=True)])
        self.assertEqual(self.conditional(row), (10, 10, 0, 0))
        self.assertEqual((row["failed_calls"], row["conditional_no_outcome_reads"]), (2, 2))

    def test_invalid_conditional_counts_are_unknown(self):
        line = self.replay_window(0, [True] * 4, counted=False)
        for counts in [{"conditional_samples": 4}, {"conditional_hits": 4},
                       {"conditional_samples": 5, "conditional_hits": 4},
                       {"conditional_samples": 3, "conditional_hits": 4},
                       {"conditional_samples": 4, "conditional_hits": -1},
                       {"conditional_samples": 4, "conditional_hits": True},
                       {"conditional_samples": "4", "conditional_hits": 4}]:
            with self.subTest(counts=counts):
                self.assertEqual(self.conditional(self.replay([dict(line, **counts)])), (0, 0, 4, 1))

    VIEW_FIELDS = ("logical_calls", "physical_records", "conditional_logical_samples",
                   "conditional_logical_hits", "conditional_unknown_reads",
                   "conditional_no_outcome_reads", "response_bytes", "response_bytes_records")

    def views(self, row):
        """Return stats by view and by shape, after checking that each level adds up."""
        views = row["by_decision_filter"]
        for field in self.VIEW_FIELDS:
            self.assertEqual(sum(view[field] for view in views), row[field], field)
            for view in views:
                self.assertEqual(sum(shape[field] for shape in view["shapes"]), view[field], field)
        return ({view["decision_filter"]: tuple(view[field] for field in self.VIEW_FIELDS) for view in views},
                {(view["decision_filter"], shape["relay_declared"], shape["query_limit_band"]):
                 shape["logical_calls"] for view in views for shape in view["shapes"]})

    def test_queue_views_replay_mixes_filters_coalescing_and_legacy_lines(self):
        window = self.replay_window
        row = self.replay([
            dict(window(0, [False] + [True] * 59), decision_filter="include", query_limit=500,
                 response_bytes=6000),
            dict(window(5, [True]), decision_filter="include", query_limit=500, decision_relay=True,
                 response_bytes=100),
            dict(window(5, [None]), decision_filter="include", query_limit=100, ok=False, error="down"),
            dict(window(10, [True] * 20, counted=False), decision_filter="hide", query_limit=100,
                 response_bytes=2000),
            dict(window(15, [False, True, None]), decision_filter="ordinary", decision_relay=True,
                 query_limit=501, response_bytes=300),
            dict(window(20, [None]), decision_filter="only", query_limit=50),
            # Legacy lines without the field: unknown, never assumed to be `include`.
            dict(window(25, [True] * 10), query_limit=500, response_bytes=1000),
            window(30, [True] * 4, counted=False),
        ])
        views, shapes = self.views(row)
        self.assertEqual(views, {
            "include": (62, 3, 61, 60, 0, 1, 6100, 2),
            "hide": (20, 1, 0, 0, 20, 0, 2000, 1),
            "ordinary": (3, 1, 2, 1, 0, 1, 300, 1),
            "only": (1, 1, 0, 0, 0, 1, 0, 0),
            "unknown": (14, 2, 10, 10, 4, 0, 1000, 1)})
        self.assertEqual(list(views), ["include", "hide", "ordinary", "only", "unknown"])
        self.assertEqual(shapes, {
            ("include", False, "51-100"): 1, ("include", False, "101-500"): 60,
            ("include", True, "101-500"): 1, ("hide", False, "51-100"): 20,
            ("ordinary", True, "over-500"): 3, ("only", False, "0-50"): 1,
            ("unknown", False, "101-500"): 10, ("unknown", False, "unrecorded"): 4})
        self.assertEqual((row["decision_filter_missing_calls"], row["decision_filter_unexpected_calls"]), (14, 0))

    def test_queue_views_never_echo_unexpected_values_and_stay_bounded(self):
        unexpected = ["secret-filter", "Include", "include ", "unknown", "", 7, True, ["include"], {"only": 1}]
        rows = [dict(self.replay_window(0, [True] * 2), decision_filter=value) for value in unexpected]
        rows.append(dict(self.replay_window(0, [True]), decision_filter=None))
        # Many distinct limits and non-boolean relay claims must not add groups.
        rows += [dict(self.replay_window(0, [True]), decision_filter=f"secret-{limit}", query_limit=limit,
                      decision_relay="secret-relay") for limit in range(1000)]
        row = self.replay(rows)
        views, shapes = self.views(row)
        self.assertEqual(list(views), ["unknown"])
        self.assertEqual(shapes, {
            ("unknown", False, "0-50"): 51, ("unknown", False, "51-100"): 50,
            ("unknown", False, "101-500"): 400, ("unknown", False, "over-500"): 499,
            ("unknown", False, "unrecorded"): 19})
        self.assertEqual((row["decision_filter_missing_calls"], row["decision_filter_unexpected_calls"]), (1, 1018))
        self.assertNotIn("secret", json.dumps(row))

    def test_decision_history_has_no_queue_views(self):
        row = self.replay([dict(self.replay_window(0, [None]), operation="decision_history",
                                decision_filter="only")])
        self.assertFalse([key for key in row if "decision_filter" in key])

    def test_text_report_lists_queue_views(self):
        now = dt.datetime.now(dt.timezone.utc).isoformat()
        rows = [dict(self.replay_window(0, [False, True, True]), at=now, first_at=now,
                     decision_filter="hide", response_bytes=30),
                dict(self.replay_window(0, [True]), at=now, decision_filter="secret-filter")]
        out = io.StringIO()
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            with patch.object(audit.sys, "argv", ["audit", "--audit", str(ledger)]), \
                    contextlib.redirect_stdout(out):
                audit.main()
        self.assertIn("filter hide: 3 calls / 1 lines; conditional 2 unchanged / 3 exact, 0 unknown, "
                      "0 no outcome; 30 bytes / 1 measured lines", out.getvalue())
        self.assertIn("filter unknown: 1 calls / 1 lines", out.getvalue())
        self.assertNotIn("secret-filter", out.getvalue())

    def test_text_report_separates_exact_and_unknown_conditional_reads(self):
        now = dt.datetime.now(dt.timezone.utc).isoformat()
        rows = [dict(self.replay_window(0, [False, True, True]), at=now, first_at=now),
                dict(self.replay_window(0, [True, True], counted=False), at=now, first_at=now)]
        out = io.StringIO()
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            with patch.object(audit.sys, "argv", ["audit", "--audit", str(ledger)]), \
                    contextlib.redirect_stdout(out):
                audit.main()
        self.assertIn("conditional: 2 unchanged / 2 lines", out.getvalue())
        self.assertIn("conditional reads: 2 unchanged / 3 exact; unknown coverage: 2 reads / 1 lines; "
                      "no outcome: 0 reads", out.getvalue())

    def test_decision_relay_counts_only_boolean_true_as_relay_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"actor": {"client_kind": "cli"}, "ok": True}
            rows = [
                # Coalesced relayed reads count per logical call.
                dict(base, operation="decision_queue", at="2026-10-20T01:05:00Z",
                     first_at="2026-10-20T01:00:00Z", coalesced_reads=5, decision_relay=True),
                dict(base, operation="decision_history", at="2026-10-20T01:06:00Z",
                     decision_relay=True),
                # Not the boolean true: never relay_reported, never local.
                dict(base, operation="decision_queue", at="2026-10-20T01:07:00Z", decision_relay="true"),
                dict(base, operation="decision_queue", at="2026-10-20T01:08:00Z", decision_relay=1),
                dict(base, operation="decision_queue", at="2026-10-20T01:09:00Z", decision_relay=False),
                dict(base, operation="decision_queue", at="2026-10-20T01:10:00Z"),
                # A recorded via_fleet wins over the client's hint.
                dict(base, operation="decision_queue", at="2026-10-20T01:11:00Z", decision_relay=True,
                     via_fleet={"surface": "ios"}),
            ]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            report = audit.summarize(ledger, [], dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
            routes = {row["operation"]: row["by_route"] for row in report["decision_reads"]}
            self.assertEqual(routes["decision_queue"],
                             {"relay_reported": 5, "unrecorded": 4, "via_fleet": 1})
            self.assertEqual(routes["decision_history"], {"relay_reported": 1})
            self.assertNotIn("local", json.dumps(report["decision_reads"]))
            self.assertTrue(any("unverified" in c for c in report["decision_read_caveats"]))

    def test_decision_reads_absent_without_decision_rows_and_text_output_runs(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            ledger.write_text(json.dumps({"at": "2026-10-20T01:00:00Z", "operation": "list",
                                          "actor": {"client_kind": "watch"}, "ok": True}))
            report = audit.summarize(ledger, [], dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
            self.assertEqual(report["decision_reads"], [])
            ledger.write_text(json.dumps({"at": dt.datetime.now(dt.timezone.utc).isoformat(),
                                          "operation": "decision_history", "query_limit": True,
                                          "actor": {"client_kind": "cli"}, "ok": True}))
            out = io.StringIO()
            with patch.object(audit.sys, "argv", ["audit", "--audit", str(ledger)]), \
                    contextlib.redirect_stdout(out):
                audit.main()
            self.assertIn("decision_history: 1 calls / 1 lines", out.getvalue())
            self.assertIn("query_limit: {'unrecorded': 1}", out.getvalue())  # bool is not a limit

    def test_pairs_provider_formats_and_keeps_ui_separate(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            ledger = root / "audit.ndjson"
            ledger.write_text(json.dumps({"at": "2026-10-20T01:00:00Z", "operation": "list",
                                          "actor": {"client_kind": "watch"}, "ok": True}) + "\n")
            codex = root / "codex.jsonl"
            rows = []
            for i, minute in enumerate((1, 2, 20)):
                for payload in [
                    {"type": "custom_tool_call", "call_id": str(i), "name": "exec",
                     "input": "text(ALL_TOOLS.filter(x => x.name.includes('tend')))"},
                    {"type": "custom_tool_call_output", "call_id": str(i), "output": "한글"},
                ]:
                    rows.append({"timestamp": f"2026-10-20T01:{minute:02}:00Z",
                                 "type": "response_item", "payload": payload})
            codex.write_text("\n".join(json.dumps(row) for row in rows) + '\n{"incomplete":')
            claude = root / "claude.jsonl"
            claude.write_text("\n".join(json.dumps(row) for row in [
                {"timestamp": "2026-10-20T01:01:00Z", "type": "assistant", "message": {"content": [
                    {"type": "tool_use", "id": "one", "name": "mcp__tend__tend_room_context", "input": {}}]}},
                {"timestamp": "2026-10-20T01:01:01Z", "type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "one", "content": "private result"}]}},
            ]))
            report = audit.summarize(ledger, [codex, claude, codex],
                                     dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
            self.assertEqual(report["sessions_scanned"], 2)
            self.assertEqual(report["ipc"], [{"client": "watch", "operation": "list", "calls": 1, "failed": 0}])
            by_tool = {row["tool"]: row for row in report["tool_results"]}
            discovery = by_tool["exec:tend-discovery (mixed output)"]
            self.assertEqual(discovery["calls"], 3)
            self.assertEqual(discovery["output_bytes"], 18)  # UTF-8, not character count.
            self.assertEqual(discovery["same_result_repeats"], 1)
            self.assertEqual(discovery["same_result_repeat_bytes"], 6)
            self.assertEqual(by_tool["mcp__tend__tend_room_context"]["calls"], 1)
            self.assertNotIn("private result", json.dumps(report))

    def test_ipc_metrics_keep_legacy_rows_and_do_not_count_invalid_samples(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"at": "2026-10-20T01:00:00Z", "actor": {"client_kind": "mcp"},
                    "operation": "list", "ok": True}
            rows = [base, dict(base, response_bytes=100, elapsed_us=2000),
                    dict(base, response_bytes=300, elapsed_us=4000),
                    dict(base, response_bytes=-1, elapsed_us=True)]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            report = audit.summarize(ledger, [], dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
            row = report["ipc"][0]
            self.assertEqual(row["calls"], 4)
            self.assertEqual(row["response_bytes_samples"], 2)
            self.assertEqual(row["response_bytes"], 400)
            self.assertEqual(row["max_response_bytes"], 300)
            self.assertEqual(row["elapsed_us_samples"], 2)
            self.assertEqual(row["elapsed_us"], 6000)
            self.assertEqual(row["max_elapsed_us"], 4000)

    def test_body_relative_cost_has_coverage_and_zero_body_is_not_a_ratio(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"at": "2026-10-20T01:00:00Z", "actor": {"client_kind": "cli"}, "operation": "list", "ok": True}
            rows = [base, dict(base, response_bytes=300, response_body_bytes=100,
                              response_extra_bytes=200, response_structure_bytes=180,
                              response_body_json_bytes=120, response_escape_bytes=20, conditional_unchanged=False,
                              response_unique_body_bytes=50, response_duplicate_body_bytes=50, response_extra_unique_bytes=250),
                    dict(base, response_bytes=60, response_body_bytes=0, response_extra_bytes=60,
                         response_structure_bytes=60, response_body_json_bytes=0,
                         response_escape_bytes=0, conditional_unchanged=True,
                         response_unique_body_bytes=0, response_duplicate_body_bytes=0, response_extra_unique_bytes=60)]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            since = dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc)
            row = audit.summarize(ledger, [], since, 300)["ipc"][0]
            self.assertEqual(row["response_body_bytes_samples"], 2)
            self.assertEqual(row["response_extra_bytes"], 260)
            self.assertEqual(row["extra_per_body_byte"], 2.6)
            self.assertEqual(row["conditional_hits"], 1)
            self.assertEqual(row["response_duplicate_body_bytes"], 50)
            self.assertEqual(row["extra_per_unique_body_byte"], 6.2)
            ledger.write_text(json.dumps(rows[-1]))
            self.assertIsNone(audit.summarize(ledger, [], since, 300)["ipc"][0]["extra_per_body_byte"])

    def test_request_cost_uses_only_paired_wire_and_original_body_samples(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"at": "2026-10-20T01:00:00Z", "actor": {"client_kind": "mcp"},
                    "operation": "send", "ok": True}
            rows = [dict(base, message_bytes=999),  # No wire measurement: excluded.
                    dict(base, request_bytes=200, message_bytes=20),
                    dict(base, request_bytes=100, message_bytes=0),
                    dict(base, request_bytes=True, message_bytes=0),
                    dict(base, request_bytes=5, message_bytes=10)]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            since = dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc)
            row = audit.summarize(ledger, [], since, 300)["ipc"][0]
            self.assertEqual(row["request_cost_samples"], 2)
            self.assertEqual(row["request_body_bytes"], 20)
            self.assertEqual(row["request_extra_bytes"], 280)
            self.assertEqual(row["request_extra_per_body_byte"], 14)
            ledger.write_text(json.dumps(rows[2]))
            self.assertIsNone(audit.summarize(ledger, [], since, 300)["ipc"][0]["request_extra_per_body_byte"])

    def test_shapes_separate_preview_badges_and_waits_with_latency_coverage(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"at": "2026-10-20T01:00:00Z", "actor": {"client_kind": "watch"}, "operation": "list"}
            rows = [dict(base, read_view="preview", query_limit=500, response_bytes=9000, elapsed_us=20000),
                    dict(base, read_view="metadata", query_limit=500, response_bytes=100, elapsed_us=1000),
                    dict(base, read_view="metadata", query_limit=500, response_bytes=110, elapsed_us=2000),
                    dict(base, read_view="metadata", query_limit=500, elapsed_us=True),
                    dict(base, operation="wait", read_view="outcome", response_bytes=80, elapsed_us=30000000)]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            report = audit.summarize(ledger, [], dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
            preview, badges, wait = report["ipc_shapes"]
            self.assertEqual(preview["view"], "preview")
            self.assertEqual(badges["calls"], 3)
            self.assertEqual(badges["response_bytes_samples"], 2)
            self.assertEqual(badges["elapsed_us_samples"], 2)
            self.assertEqual((badges["p50_elapsed_us"], badges["p95_elapsed_us"]), (1000, 2000))
            self.assertFalse(badges["elapsed_includes_wait"])
            self.assertTrue(wait["elapsed_includes_wait"])

    def test_shape_filters_do_not_merge_queued_claimed_and_all_scope_reads(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger = Path(directory) / "audit.ndjson"
            base = {"at": "2026-10-20T01:00:00Z", "actor": {"client_kind": "watch"},
                    "operation": "list", "read_view": "metadata", "query_limit": 500}
            rows = [dict(base, status="queued", scope="all"),
                    dict(base, status="claimed", scope="all"), dict(base, scope="caller")]
            ledger.write_text("\n".join(json.dumps(row) for row in rows))
            shapes = audit.summarize(ledger, [], dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)["ipc_shapes"]
            self.assertEqual(len(shapes), 3)
            self.assertEqual({(row["status"], row["scope"]) for row in shapes},
                             {("queued", "all"), ("claimed", "all"), (None, "caller")})
            self.assertTrue(all(row["p95_elapsed_us"] is None for row in shapes))

    def test_missing_audit_and_source_mentions_do_not_invent_model_calls(self):
        self.assertIsNone(audit.tend_call("Bash", {"command": "rg tend src/main.rs"}))
        self.assertIsNone(audit.tend_call("unrelated_tend_room_context", {}))
        with tempfile.TemporaryDirectory() as directory:
            report = audit.summarize(Path(directory) / "missing", [],
                                     dt.datetime(2026, 10, 20, tzinfo=dt.timezone.utc), 300)
            self.assertFalse(report["audit_available"])
            self.assertEqual(report["tool_results"], [])


if __name__ == "__main__":
    unittest.main()
