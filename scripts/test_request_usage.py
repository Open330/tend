import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from request_usage import summarize


def spawn(tool="a", child="child", parent=None, name="Agent"):
    return [
        {"sessionId": "s", "agentId": parent, "type": "assistant",
         "message": {"content": [{"type": "tool_use", "name": name, "id": tool,
                                   "input": {"prompt": "private text"}}],
                     "id": "m-" + tool, "usage": usage()}},
        {"sessionId": "s", "type": "user", "toolUseResult": {"agentId": child},
         "message": {"content": [{"type": "tool_result", "tool_use_id": tool}]}}
    ]


def usage():
    return dict(input_tokens=1, cache_creation_input_tokens=2, cache_read_input_tokens=3,
                output_tokens=4)


def message(child="child"):
    return {"sessionId": "s", "agentId": child, "type": "assistant",
            "message": {"id": "msg-" + child, "usage": usage()}}


def link(tool="a", request="req_1"):
    return {"request_id": request, "session_id": "s", "tool_use_id": tool}


class RequestUsage(unittest.TestCase):
    def report(self, rows, links=None, **kwargs):
        with TemporaryDirectory() as d:
            f = Path(d) / "session.jsonl"
            f.write_text("".join(json.dumps(r) + "\n" for r in rows))
            return summarize([f, f], [link()] if links is None else links, **kwargs)

    def test_unique_child_excludes_parent_and_duplicate_replay(self):
        rows = [message(), *spawn()]
        report = self.report(rows * 2)
        self.assertEqual(report["requests"], {"req_1": dict(messages=1, **usage())})
        self.assertEqual(report["unattributed"], {})
        self.assertNotIn("private text", json.dumps(report))
        self.assertNotIn("child", json.dumps(report))

    def test_nested_task_inherits_and_specific_binding_overrides(self):
        rows = [*spawn(), *spawn("b", "grandchild", "child", "Task"), message("grandchild")]
        self.assertEqual(self.report(rows)["requests"]["req_1"]["messages"], 2)
        result = self.report(rows, [link(), link("b", "req_2")])
        self.assertEqual(result["requests"]["req_2"]["messages"], 1)
        self.assertEqual(result["requests"]["req_1"]["messages"], 1)

    def test_ambiguous_and_missing_do_not_charge(self):
        for rows, links in [
            (spawn(), []), (spawn(), [link(), link(request="req_2")]),
            (spawn()[:1], [link()]), (spawn(name="AgentStatus"), [link()]),
            (spawn() + spawn("b"), [link()]), (spawn() + spawn(child="other"), [link()]),
            (spawn(parent="child"), []),
        ]:
            report = self.report(rows + [message()], links)
            self.assertFalse(report["requests"])
            self.assertGreaterEqual(report["unattributed"]["messages"], 1)

    def test_conflicting_usage_is_excluded(self):
        other = message()
        other["message"]["usage"]["input_tokens"] = 1000
        report = self.report([*spawn(), message(), other])
        self.assertFalse(report["requests"])
        self.assertEqual(report["diagnostics"]["conflicting_usage"], 1)

    def test_failed_launch_and_invalid_usage(self):
        rows = spawn()
        rows[1]["message"]["content"][0]["is_error"] = True
        bad = message()
        bad["message"]["usage"]["output_tokens"] = -1
        report = self.report(rows + [bad], inventory=True)
        self.assertEqual(report["diagnostics"]["invalid_usage"], 1)
        self.assertEqual(report["calls"][0]["child_ids"], [])
        self.assertFalse(report["requests"])

    def test_inventory_shows_direct_usage_even_without_bindings(self):
        rows = [*spawn(), *spawn("b", "grandchild", "child"), message("grandchild")]
        report = self.report(rows, [], inventory=True)
        self.assertEqual(report["unattributed"]["messages"], 2)
        self.assertEqual([c["direct_usage"]["messages"] for c in report["calls"]], [1, 1])

    def test_unmeasured_usage_is_unknown_not_zero(self):
        for value in (dict.fromkeys(usage(), 0), None):
            gateway = message()
            gateway["message"]["usage"] = value
            report = self.report([*spawn(), gateway], inventory=True)
            self.assertEqual(report["requests"], {"req_1": {"unmeasured_messages": 1}})
            self.assertEqual(report["calls"][0]["direct_usage"], {"unmeasured_messages": 1})
            # A replay that does carry the counts is the measurement.
            report = self.report([*spawn(), gateway, message()])
            self.assertEqual(report["requests"], {"req_1": dict(messages=1, **usage())})

    def test_session_isolation(self):
        other = message()
        other["sessionId"] = "other"
        report = self.report([*spawn(), other])
        self.assertFalse(report["requests"])
        self.assertEqual(report["unattributed"]["messages"], 1)


if __name__ == "__main__":
    unittest.main()
