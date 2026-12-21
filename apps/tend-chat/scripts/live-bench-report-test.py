"""Regression tests for live-bench-report.py: python3 live-bench-report-test.py"""
import importlib.util
import os
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "live_bench_report", os.path.join(os.path.dirname(os.path.abspath(__file__)), "live-bench-report.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

T = 1_700_000_000_000  # a ms clock


def at(s):
    return T + round(s * 1000)


def fleet(*seconds):
    return [f"{at(s)} req GET /api/device/fleet" for s in seconds]


def answer(n, s):
    return f"{at(s)} answer {n}"


def shown(n, s):
    return f"{at(s)} shown {n}"


def event(s, text):
    return f"{at(s)} {text}"


def report(log, shown_lines):
    lines, failures = bench.report("run", log, shown_lines)
    return "\n".join(lines), failures


class Report(unittest.TestCase):
    def test_old_folder_reads_as_before(self):
        # The first app wrote only `shown` lines: every shown answer is timed,
        # and the answers near or after the last fetch are only listed (the
        # log does not say when the app stopped).
        log = ["", *fleet(0, 10, 20, 30, 40, 50, 60), answer(1, 15), answer(2, 30), answer(3, 58), answer(4, 75),
               f"{at(0)} req GET /api/device/events"]
        text, failures = report(log, [shown(1, 15.4), shown(2, 30.8)])
        self.assertEqual(failures, [])
        self.assertIn("7 fleet fetches in 1.0 min = 6.0/min", text)
        self.assertIn("1 event stream(s), 0 other request(s)", text)
        self.assertIn("2 of 2 answers shown: median 0.60 s, p95 0.80 s, worst 0.80 s; missing none", text)
        self.assertIn("not timed: 2 within 5 s of the last fetch or later, not shown "
                      "(old log: when the app stopped is not known) ['3', '4']", text)
        self.assertNotIn("after the app stopped", text)
        self.assertIn("server answers: 4", text)
        self.assertNotIn("no stop line", text)

    def test_old_folder_times_a_late_shown_answer(self):
        # As the first report: an answer shown near the last fetch is timed.
        log = [*fleet(0, 10, 20, 30), answer(1, 10), answer(2, 28)]
        text, failures = report(log, [shown(1, 10.2), shown(2, 28.6)])
        self.assertEqual(failures, [])
        self.assertIn("2 of 2 answers shown: median 0.40 s", text)

    def test_grace_answers_are_listed_apart(self):
        # The app runs 5 s past the window: 3 came in that grace and showed,
        # 4 came in it and did not; neither is timed. 5 came after the stop.
        log = [*fleet(0, 10, 20, 30, 40, 50, 60), answer(1, 15), answer(2, 30), answer(3, 61), answer(4, 63.5),
               answer(5, 70)]
        text, failures = report(log, [event(0, "start"), event(0.3, "loaded"), shown(1, 15.2), shown(2, 30.1),
                                      shown(3, 61.4), event(65, "stop done")])
        self.assertEqual(failures, [])
        self.assertIn("2 of 2 answers shown: median 0.15 s, p95 0.20 s, worst 0.20 s", text)
        self.assertIn("not timed: 1 came in the 5 s grace and showed (3 in 0.40 s); "
                      "1 came in the 5 s grace, not shown yet ['4']; 1 after the app stopped ['5']", text)

    def test_missing_answer_fails(self):
        log = [*fleet(0, 10, 20, 30, 40, 50, 60), answer(1, 15), answer(2, 30)]
        text, failures = report(log, [event(0, "start"), event(0.5, "loaded"), shown(1, 15.2),
                                      event(65, "stop done")])
        self.assertIn("1 of 2 answers shown", text)
        self.assertIn("missing ['2']", text)
        self.assertEqual(failures, ["answers never shown: ['2']"])

    def test_short_normal_run_passes(self):
        # A 12 s run with one answer: a long quiet spell before the stop is
        # not a failure on its own (no gap heuristic).
        log = [*fleet(0.2, 1.7), answer(1, 3)]
        text, failures = report(log, [event(0, "start"), event(0.3, "loaded"), shown(1, 3.05),
                                      event(17, "stop done")])
        self.assertEqual(failures, [])
        self.assertIn("1 of 1 answers shown: median 0.05 s", text)

    def test_stalled_app_fails_by_its_missing_answers(self):
        # Fetches stop at 20 s, the app runs to 125 s: the later answers are
        # in the window, so they are missing, not "in the tail".
        log = [*fleet(0, 10, 20), answer(1, 15), answer(2, 30), answer(3, 45), answer(4, 60)]
        _, failures = report(log, [event(0, "start"), event(0.3, "loaded"), shown(1, 15.1),
                                   event(125, "stop done")])
        self.assertEqual(failures, ["answers never shown: ['2', '3', '4']"])

    def test_mixed_keys_are_timed_and_a_dup_fails(self):
        log = fleet(*range(0, 40, 2)) + [answer("1", 3), answer("q3", 10), answer("s1", 15), answer("s2", 25)]
        seen = [event(0, "start"), event(0.5, "loaded"), shown("1", 3.5), shown("q3", 10.5),
                shown("s1", 15.2), shown("s2", 25.3)]
        text, failures = report(log, seen + [event(40, "stop done")])
        self.assertIn("4 of 4 answers shown", text)
        self.assertEqual(failures, [])
        text, failures = report(log, seen + [event(26, "dup q3"), event(40, "stop done")])
        self.assertIn("shown twice: ['q3']", text)
        self.assertEqual(failures, ["answers shown twice: ['q3']"])

    def test_mixed_failures_are_caught(self):
        log = fleet(*range(0, 40, 2)) + [answer("1", 3), answer("q3", 10), answer("s1", 15), answer("s2", 25)]
        base = [event(0, "start"), event(0.5, "loaded")]
        stop = [event(40, "stop done")]
        # A question that never showed.
        _, failures = report(log, base + [shown("1", 3.5), shown("s1", 15.2), shown("s2", 25.3)] + stop)
        self.assertEqual(failures, ["answers never shown: ['q3']"])
        # A same-words line the server never sent.
        _, failures = report(log, base + [shown("1", 3.5), shown("q3", 10.5), shown("s1", 15.2),
                                          shown("s2", 25.3), shown("s9", 26)] + stop)
        self.assertEqual(failures, ["shown but never sent: ['s9']"])

    def test_dup_and_missing_do_not_cancel(self):
        # One turn shown twice and the next never: both fail, by turn time.
        log = fleet(*range(0, 40, 2)) + [answer("s3000", 3), answer("s15000", 15)]
        _, failures = report(log, [event(0, "start"), event(0.5, "loaded"), shown("s3000", 3.1),
                                   event(3.2, "dup s3000"), event(40, "stop done")])
        self.assertIn("answers never shown: ['s15000']", failures)
        self.assertIn("answers shown twice: ['s3000']", failures)

    def test_early_and_reordered_lines_fail(self):
        log = fleet(*range(0, 40, 2)) + [answer("4", 3), answer("8", 15)]
        base = [event(0, "start"), event(0.5, "loaded")]
        _, failures = report(log, base + [shown("4", 3.1), shown("8", 14), event(40, "stop done")])
        self.assertEqual(failures, ["shown before it was sent: ['8']"])
        # Shown in one batch, but standing in the chat the wrong way round.
        _, failures = report(log, base + [shown("4", 15.1), shown("8", 15.1), event(39, "order 8 4"),
                                          event(40, "stop done")])
        self.assertEqual(failures, ["out of order in the chat"])

    def test_the_final_chat_holds_each_line_once(self):
        log = fleet(*range(0, 40, 2)) + [answer("s3000", 3), answer("s15000", 15)]
        seen = [event(0, "start"), event(0.5, "loaded"), shown("s3000", 3.1), shown("s15000", 15.1)]
        _, failures = report(log, seen + [event(39, "order s3000 s3000"), event(40, "stop done")])
        self.assertIn("in the final chat more than once: ['s3000']", failures)
        self.assertIn("shown but not in the final chat: ['s15000']", failures)
        _, failures = report(log, seen + [event(39, "order s3000 s15000"), event(40, "stop done")])
        self.assertEqual(failures, [])

    def test_a_cover_needs_no_fetch_between(self):
        log = fleet(0, 2, 4.4, 6, 20) + [answer("1", 4.3), answer("b1", 4.6), "%d cover 1 b1" % at(4.6)]
        seen = [event(0, "start"), event(0.5, "loaded"), shown("1", 6.1), shown("b1", 6.1),
                event(39, "order 1 b1"), event(40, "stop done")]
        _, failures = report(log, seen)
        self.assertEqual(failures, ["cover 1/b1 not a journal test: a fetch came between"])
        log = fleet(0, 2, 6, 20) + [answer("1", 4.3), answer("b1", 4.6), "%d cover 1 b1" % at(4.6)]
        _, failures = report(log, seen)
        self.assertEqual(failures, [])

    def test_answer_before_first_fetch_is_not_timed(self):
        # It is in the first snapshot: its delay is the connect, not an update.
        log = [*fleet(5, 15, 25, 35), answer(1, 2), answer(2, 20)]
        text, failures = report(log, [event(4, "start"), event(5.2, "loaded"), shown(1, 5.2),
                                      shown(2, 20.1), event(40, "stop done")])
        self.assertEqual(failures, [])
        self.assertIn("1 of 1 answers shown: median 0.10 s", text)
        self.assertIn("1 before the first fetch ['1']", text)

    def test_explicit_stops_fail(self):
        log = [*fleet(0, 10, 20), answer(1, 5)]
        for why in ["signal", "not-loaded"]:
            _, failures = report(log, [event(0, "start"), event(0.1, "problem = Unauthorized here"),
                                       shown(1, 5.5), event(25, f"stop {why}")])
            self.assertEqual(failures, [f"the app stopped: {why} (see app.txt)"])

    def test_killed_app_fails_even_with_answers_shown(self):
        # New format, no stop line: a crash, not a clean run.
        log = [*fleet(0, 10, 20), answer(1, 12)]
        text, failures = report(log, [event(0, "start"), event(0.2, "loaded"), shown(1, 12.3), "17000"])
        self.assertIn("1 of 1 answers shown", text)
        self.assertEqual(failures, ["no stop line: the app was killed or crashed (see app.txt)"])

    def test_new_event_lines_are_not_answers(self):
        log = [*fleet(0, 10, 20, 30), answer(1, 10)]
        text, failures = report(log, [
            event(0, "start"), event(0.1, "link = live"), event(0.2, "loaded"), event(5, "link = down 1"),
            event(6, "problem = The dashboard is unreachable"), event(7, "problem = none"),
            event(8, "link = live"), shown(1, 10.5), event(35, "stop done")])
        self.assertEqual(failures, [])
        self.assertNotIn("shown but not in the server log", text)
        self.assertIn("problems shown: 1 (The dashboard is unreachable)", text)
        self.assertIn("live signal: 3 change(s), 1 drop(s), last live", text)

    def test_no_valid_sample_fails(self):
        _, failures = report(fleet(0), [event(0, "start"), event(10, "stop done")])
        self.assertEqual(failures, ["1 fleet fetch(es): too few to measure (see app.txt)"])
        _, failures = report(fleet(0, 10, 20), [event(0, "start"), event(0.1, "loaded"), event(25, "stop done")])
        self.assertEqual(failures, ["no answer to time"])

    def test_gap_tail_reported(self):
        log = fleet(*range(0, 40, 2), 60)
        text, _ = report(log, [])
        self.assertIn("gap median 2.00 s / p95 2.00 s / max 22.00 s", text)

    def test_main_exit_status(self):
        with tempfile.TemporaryDirectory() as folder:
            with open(os.path.join(folder, "log"), "w") as f:
                f.write("\n".join([*fleet(0, 10, 20, 30), answer(1, 10)]) + "\n")
            self.assertEqual(bench.main(["report", folder]), 1)  # no shown file: answer 1 missing
            with open(os.path.join(folder, "shown"), "w") as f:
                f.write("\n".join([event(0, "start"), event(0.2, "loaded"), shown(1, 10.2),
                                   event(35, "stop done")]) + "\n")
            self.assertEqual(bench.main(["report", folder]), 0)


if __name__ == "__main__":
    unittest.main()
