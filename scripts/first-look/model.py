#!/usr/bin/env python3
"""A stand-in for the model behind a real Claude Code: no account, no cost, no network.
Answers POST /v1/messages by a word in the last user text, always the same way. The CLI, its
screens and its dialogs are real. Runs only inside the first-look container."""
import json, re, sys, time, http.server, socketserver
PLAN = [  # (word in the prompt, thinking seconds, [(kind, payload)...])
    ("runbash", 1, [("text", "I will run the migration."), ("tool", ("Bash", {"command": "make migrate-test", "description": "Apply the migration"}))]),
    ("writefile", 1, [("text", "I will add the file."), ("tool", ("Write", {"file_path": "/home/dev/shop/orders.sql", "content": "alter table orders add column total_cents int;\n"}))]),
    ("fetchpage", 1, [("text", "Reading the page."), ("tool", ("WebFetch", {"url": "https://example.com/", "prompt": "title"}))]),
    ("twoquestions", 1, [("tool", ("AskUserQuestion", {"questions": [{"question": "Which database?", "header": "Database", "multiSelect": False, "options": [{"label": "Postgres", "description": "Already in use"}, {"label": "SQLite", "description": "One file"}]}, {"question": "Which checks should run?", "header": "Checks", "multiSelect": True, "options": [{"label": "Unit", "description": "Fast"}, {"label": "End to end", "description": "Slow"}]}]}))]),
    ("planit", 1, [("tool", ("ExitPlanMode", {"plan": "# Orders migration\n\n1. Add total_cents\n2. Backfill it\n3. Drop total later"}))]),
    ("migrat", 3, [("text", "The new column is in place. One thing to settle before I write the migration."), ("tool", ("AskUserQuestion", {"questions": [{"question": "Drop the old total column now, or keep it for one release?", "header": "Old column", "multiSelect": False, "options": [{"label": "Keep it for one release", "description": "Safe to roll back"}, {"label": "Drop it now", "description": "Smaller table, no way back"}]}]}))]),
    ("readme", 2, [("text", "Done. I shortened the install section and fixed two broken links.")]),
]
def last_text(b):
    for m in reversed(b.get("messages", [])):
        if m["role"] != "user": continue
        c = m["content"]
        if isinstance(c, str): return c, False
        if any(x.get("type") == "tool_result" for x in c): return "", True
        t = " ".join(x.get("text", "") for x in c if x.get("type") == "text" and "<system-reminder>" not in x.get("text", ""))
        if t.strip(): return t, False
    return "", False
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"
    def log_message(self, *a): pass
    def do_HEAD(self): self.send_response(200); self.end_headers()
    def do_GET(self): self._json({"data": []})
    def _json(self, o):
        d = json.dumps(o).encode(); self.send_response(200); self.send_header("content-type", "application/json"); self.send_header("content-length", str(len(d))); self.end_headers(); self.wfile.write(d)
    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        if "count_tokens" in self.path: return self._json({"input_tokens": 10})
        if "/messages" not in self.path: return self._json({})
        text, after_tool = last_text(b); wait, blocks = 0, [("text", "Done.")]
        plan = re.search(r"/home/dev/\.claude/plans/[\w-]+\.md", json.dumps(b))
        said = json.dumps(b.get("messages", []))
        if plan and "planit" in said and b.get("tools"):
            blocks = [("tool", ("ExitPlanMode", {}))] if after_tool else [("tool", ("Write", {"file_path": plan.group(0), "content": "# Orders migration\n\n1. Add total_cents\n2. Backfill it\n3. Drop total later\n"}))]
        elif after_tool: wait, blocks = 1, [("text", "Keeping the old column for one release. The migration is written and its test passes.")]
        elif b.get("tools"):
            for w, s, bl in PLAN:
                if w in text.lower(): wait, blocks = s, bl; break
        if not b.get("stream"):
            time.sleep(min(wait, 1)); return self._json({"id": "msg_1", "type": "message", "role": "assistant", "model": b.get("model"), "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn", "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}})
        self.send_response(200); self.send_header("content-type", "text/event-stream"); self.end_headers()
        def ev(t, **k): self.wfile.write(f"event: {t}\ndata: {json.dumps(dict(type=t, **k))}\n\n".encode()); self.wfile.flush()
        ev("message_start", message={"id": "msg_%d" % time.time_ns(), "type": "message", "role": "assistant", "model": b.get("model"), "content": [], "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 100, "output_tokens": 1}})
        end = time.time() + wait
        while time.time() < end: time.sleep(min(2, max(0, end - time.time()))); ev("ping")
        for i, (k, v) in enumerate(blocks):
            if k == "text":
                ev("content_block_start", index=i, content_block={"type": "text", "text": ""})
                for w in v.split(" "): ev("content_block_delta", index=i, delta={"type": "text_delta", "text": w + " "}); time.sleep(.03)
            else:
                ev("content_block_start", index=i, content_block={"type": "tool_use", "id": "toolu_%d" % time.time_ns(), "name": v[0], "input": {}})
                ev("content_block_delta", index=i, delta={"type": "input_json_delta", "partial_json": json.dumps(v[1])})
            ev("content_block_stop", index=i)
        ev("message_delta", delta={"stop_reason": "tool_use" if blocks[-1][0] == "tool" else "end_turn", "stop_sequence": None}, usage={"output_tokens": 20}); ev("message_stop")
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True; allow_reuse_address = True
S(("127.0.0.1", int(sys.argv[1]) if len(sys.argv) > 1 else 8399), H).serve_forever()
