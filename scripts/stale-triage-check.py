"""Time one explicit Stale pass on 100 decisions across private Fleet daemons."""
import datetime
import json
import shlex
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.request import Request, urlopen

from fleet_fixture import Host, executable, stop, wait_for


def age_rows(path, table, payload, timestamp, column, *, prefix=None):
    cutoff = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=8)
    stamp = int(cutoff.timestamp()) * 1_000_000_000
    assert path.is_file(), path
    with sqlite3.connect(path) as db:
        old_rows = db.execute(f"SELECT id, {payload} FROM {table}").fetchall()
        for row_id, raw in old_rows:
            item = json.loads(raw)
            if prefix is None or item["body"].startswith(prefix):
                item[timestamp] = cutoff.isoformat()
                db.execute(f"UPDATE {table} SET {payload} = ?, {column} = ? WHERE id = ?",
                           (json.dumps(item), stamp, row_id))


def seed_questions(host):
    pane = host.tmux("list-panes", "-F", "#{pane_id}").splitlines()[0]
    agent = {"kind": "claude_code", "agent_session_id": "c9-question-asker",
             "pane": pane, "tmux_socket": host.env["TEND_TMUX_SOCKET"], "cwd": str(host.root / "local")}
    host.ipc("ingest", event={"id": agent, "type": "started", "at": datetime.datetime.now(datetime.timezone.utc).isoformat()})
    origin = {key: agent[key] for key in ("pane", "agent_session_id")}
    origin["socket"] = agent["tmux_socket"]
    for label, count, action in (("Wait", 41, "information"),
                                 ("Recent", 6, "approval")):
        for index in range(count):
            host.ipc("collaboration_send", origin=origin, target="human", request={
                "kind": "question", "body": f"{label} question {index}", "expects_reply": True,
                "notify": False, "work_mode": "read_only", "human_action": action, "paths": [],
            })


def seed_results(host, label, count, make_target):
    for index in range(count):
        host.ipc("review_create", review={
            "target": make_target(index), "summary": f"{label} result {index}",
            "requested_by": {"kind": "agent"},
        })


def seed_unknown_and_earlier(path):
    snapshot = json.loads(path.read_text())
    template = next(agent for agent in snapshot["agents"] if agent["agent_session_id"] == "c9-question-asker")
    old = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=8)).isoformat()
    for label, state in (("unknown", "working"), ("earlier", "idle")):
        row = {**template, "agent_session_id": f"c9-{label}", "pane": None, "state": state,
               "started_at": old, "state_entered_at": old, "last_event_at": old, "last_activity_at": old,
               "last_prompt": f"Fixture {label}", "last_prompt_at": old, "last_response_at": old}
        if state == "working":
            row["working_unverified_since"] = old
        snapshot["agents"].append(row)
    path.write_text(json.dumps(snapshot))


def test(root, tend, tendd):
    controller, build, design, offline = hosts = [
        Host(root / name, tend, tendd) for name in ("controller", "build", "design", "offline")
    ]
    common = "[collaboration]\nenabled = true\n[notifier]\nenabled = false\n"
    base = "[fleet]\nenabled = true\n"
    ssh = ["#!/bin/sh", 'while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done', 'case "$2" in']
    for host in hosts[1:]:
        name = host.root.name
        base += f'[fleet.hosts.{name}]\nssh = "{name}"\nmode = "control"\n'
        env = [f"{k}={v}" for k, v in host.env.items()
               if k.startswith(("XDG_", "TMUX_", "TEND_")) or k in ("HOME", "PATH", "SHELL")]
        ssh.append(f"{name}) exec env -i " + shlex.join(env + [str(tend), "relay", "--stdio"]) + " ;;")
    executable(controller.bin / "ssh", "\n".join(ssh + ["*) exit 1 ;;", "esac", ""]))
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]

    def cli(*args):
        return subprocess.check_output([tend, "--socket", controller.sock, *args], env=controller.env,
                                       cwd=controller.root, text=True, timeout=60)

    def why():
        return json.loads(cli("fleet", "status", "--why", "--json"))

    def dashboard(path, body=None):
        data = None if body is None else json.dumps(body).encode()
        req = Request(f"http://127.0.0.1:{port}{path}", data=data,
                      headers={"Authorization": "Bearer scratch", "Content-Type": "application/json"})
        with urlopen(req, timeout=35) as response:
            return json.load(response)

    def board():
        return dashboard("/api/home")

    def stale_cards():
        return [card for group in board()["lanes"]["needs_you"]["groups"] for card in group["items"]
                if card.get("stale")]

    def triage(cards, action):
        for start in range(0, len(cards), 8):
            chunk = [card["triage"] for card in cards[start:start + 8]]
            receipts = dashboard("/api/decisions/triage", {"cards": chunk, "action": action})
            assert [r["authority"] for r in receipts] == [c["authority"] for c in chunk], receipts
            assert all("error" not in receipt for receipt in receipts), receipts

    def work(index):
        return {"kind": "work", "workspace": "release", "work": f"task-{index}"}

    def session(index):
        return {"kind": "session", "session_id": f"standalone-{index}"}

    try:
        for host, label, count, target in ((build, "Snooze", 15, work), (design, "Snooze", 15, work),
                                           (offline, "Offline", 3, work)):
            host.start(common, "--no-dashboard")
            seed_results(host, label, count, target)
            stop(host.process)
            age_rows(host.root / "data/tend/reviews.sqlite3", "review_items", "body", "requested_at",
                     "requested_at_ns")
            host.start_daemon("--no-dashboard")
        controller.start(base + common + f'[dashboard]\nenabled = true\nbind = "127.0.0.1:{port}"\n'
                         'auth = "token"\ntoken = "scratch"\n')
        seed_questions(controller)
        seed_results(controller, "Close", 20, session)
        stop(controller.process)
        seed_unknown_and_earlier(controller.root / "data/tend/state.json")
        age_rows(controller.root / "data/tend/reviews.sqlite3", "review_items", "body", "requested_at",
                 "requested_at_ns")
        age_rows(controller.root / "data/tend/collaboration.sqlite3", "collaboration_requests",
                 "payload", "created_at", "created_at_ns", prefix="Wait ")
        controller.start_daemon()
        wait_for(lambda: why()["decide_now"] == 100, "100 visible decisions", seconds=55)
        cli("fleet", "disconnect", "offline")
        wait_for(lambda: why()["partial_hosts"] == 1 and why()["decide_now"] == 97, "offline host visible", seconds=40)

        started = time.monotonic()
        status = cli("status")
        assert "Stale (91)" in status and "Unknown (1)" in status, status
        assert "Fleet Your turn (97+)" in status, status
        cards = stale_cards()
        assert len(cards) == 91, len(cards)
        counts = board()["counts"]
        assert counts["stale"] == 91 and counts["older"] == 61, counts
        assert counts["finished_earlier"] == 1, counts

        def select(prefix, expected, eligible):
            selected = [card for card in cards
                        if (card["entry"].get("body") or card["entry"].get("summary", "")).startswith(prefix)]
            assert len(selected) == expected and all(eligible(card) for card in selected), selected
            return selected

        waiting = select("Wait ", 41, lambda card: card["entry"]["can_wait_outside"])
        recheck = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=7)
        triage(waiting, {"waiting": {"recheck_at": recheck.isoformat()}})
        triage(select("Snooze ", 30, lambda card: card["triage"]["project_revision"]), "snooze_project")
        closing = select("Close ", 20, lambda card: card["stale_close"])
        signed = dashboard("/api/decisions/older", {
            "action": "preview_stale", "cards": [card["triage"] for card in closing],
        })
        assert signed["confirmation"] and signed["removed"] == signed["kept"] == signed["unconfirmed"] == 0, signed
        targets = [{"host": host["host"], "node_id": host["node_id"],
                    "item": {key: item[key] for key in ("id", "generation", "kind")}}
                   for host in signed["hosts"] for item in host["items"] if item["status"] == "eligible"]
        assert len(targets) == 20, signed
        assert why()["decide_now"] == 26, "preview must leave every card open"
        result = dashboard("/api/decisions/older", {
            "action": "confirm", "items": targets, "confirmation": signed["confirmation"],
        })
        assert result["removed"] == 20 and result["kept"] == result["unconfirmed"] == 0, result
        expected_closed = {(h["host"], item["id"]) for h in signed["hosts"] for item in h["items"]}
        assert {(h["host"], item["id"]) for h in result["hosts"]
                for item in h["items"] if item["status"] == "removed"} == expected_closed

        after = wait_for(lambda: (counts if (counts := why())["decide_now"] == 6 else None),
                         "six fresh decisions left", seconds=30)
        elapsed = time.monotonic() - started
        assert (after["waiting_on_you"], after["deferred"], after["partial_hosts"]) == (41, 30, 1), after
        assert board()["counts"]["coverage"] == "partial"
        assert board()["counts"]["finished_earlier"] == 1
        assert not stale_cards()
        status = cli("status")
        assert "Fleet Your turn (6+)" in status and "Unknown (1)" in status, status
        print(f"Stale pass: 100 seeded; offline coverage visible throughout; 97 → 6 decide-now "
              f"in {elapsed:.2f}s, with 91 receipts (41 waiting, 30 snoozed, 20 closed).")
    finally:
        for host in reversed(hosts):
            host.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="c9a-", dir="/tmp") as scratch:
        test(Path(scratch).resolve(), *(Path(arg).resolve() for arg in sys.argv[1:]))
