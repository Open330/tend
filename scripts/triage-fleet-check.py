"""Run C7 triage on 208 synthetic agents and four private daemons, including relay loss."""
import datetime
import json
import shlex
import socket
import subprocess
import sys
import tempfile
from pathlib import Path
from urllib.request import Request, urlopen

from fleet_fixture import Host, executable, wait_for


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def seed_agents(host, name):
    pane = host.tmux("list-panes", "-F", "#{pane_id}").splitlines()[0]
    for i in range(52):
        agent = {"kind": "claude_code", "agent_session_id": f"{name}-{i}", "cwd": str(host.root / "app")}
        if name == "build" and i in (0, 51):
            agent["cwd"] = str(host.root / "release")
        if i == 0:
            agent.update(pane=pane, tmux_socket=host.env["TEND_TMUX_SOCKET"])
        if name == "build" and i == 51:
            host.ipc("ingest", event={"id": agent, "type": "prompt_submitted", "prompt": "Build", "at": now()})
            continue
        for event in ("started", "turn_stopped"):
            host.ipc("ingest", event={"id": agent, "type": event, "idle_confirmed": True,
                                      "at": datetime.datetime.now(datetime.timezone.utc).isoformat()})
    return {"pane": pane, "socket": host.env["TEND_TMUX_SOCKET"], "agent_session_id": f"{name}-0"}


def test(root, tend, tendd):
    hosts = [Host(root / name, tend, tendd) for name in ("controller", "build", "design", "qa")]
    controller = hosts[0]
    common = "[collaboration]\nenabled = true\n[notifier]\nenabled = false\n"
    base = "[fleet]\nenabled = true\n"
    script = ["#!/bin/sh", 'while [ "$1" != "--" ] && [ "$#" -gt 0 ]; do shift; done', 'case "$2" in']
    for h in hosts[1:]:
        name = h.root.name
        base += f'[fleet.hosts.{name}]\nssh = "{name}"\nmode = "control"\n'
        env = [f"{k}={v}" for k, v in h.env.items() if k.startswith(("XDG_", "TMUX_", "TEND_")) or k in ("HOME", "PATH", "SHELL")]
        script.append(f"{name}) exec env -i " + shlex.join(env + [str(tend), "relay", "--stdio"]) + " ;;")
    executable(controller.bin / "ssh", "\n".join(script + ["*) exit 1 ;;", "esac", ""]))
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    def cli(*args):
        return subprocess.check_output([tend, "--socket", controller.sock, *args], env=controller.env,
                                       cwd=controller.root, text=True, timeout=50)

    def why():
        return json.loads(cli("fleet", "status", "--why", "--json"))

    def dashboard(path, body=None):
        req = Request(f"http://127.0.0.1:{port}{path}", headers={"Authorization": "Bearer scratch",
                      "Content-Type": "application/json"}, data=None if body is None else json.dumps(body).encode())
        with urlopen(req, timeout=35) as response:
            return json.load(response)

    def board():
        return dashboard("/api/home")

    def apply(cards, action):
        receipts = dashboard("/api/decisions/triage", {"cards": cards, "action": action})
        assert [r["authority"] for r in receipts] == [c["authority"] for c in cards]
        assert all("error" not in r for r in receipts), receipts

    try:
        for h in hosts[1:]:
            h.start(common, "--no-dashboard")
            seed_agents(h, h.root.name)
            for i in range(8):
                h.ipc("review_create", review={"target": {"kind": "work", "workspace": "release", "work": f"task-{i}"},
                                               "summary": f"Review {i}", "requested_by": {"kind": "agent"}})
        controller.start(base + common + f'[dashboard]\nenabled = true\nbind = "127.0.0.1:{port}"\nauth = "token"\ntoken = "scratch"\n')
        origin = seed_agents(controller, "local")
        for i in range(49):
            controller.ipc("collaboration_send", origin=origin, target="human", request={
                "kind": "question", "body": f"Scratch question {i}", "expects_reply": True, "notify": False,
                "work_mode": "read_only", "human_action": "information" if i < 40 else "approval", "paths": []})
        wait_for(lambda: board()["agent_count"] == 208 and why()["decide_now"] == 73, "208 agents and 73 cards", seconds=45)
        before = why()
        assert "9 urgent" in cli("fleet", "status")
        assert "Scratch question" in cli("status", "--verbose")
        cards = [c for g in board()["lanes"]["needs_you"]["groups"] for c in g["items"]]
        information = [c["triage"] for c in cards if c["entry"].get("action") == "information"]
        assert len(information) == 40
        recheck = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=31)
        apply(information, {"waiting": {"recheck_at": recheck.isoformat(), "note": "fixture"}})
        for h in hosts[1:]:
            selection = [c["triage"] for c in cards if c["project"] == "release" and c["host"] == h.root.name]
            assert len(selection) == 8
            apply(selection, "snooze_project")
        after = why()
        assert (after["decide_now"], after["waiting_on_you"], after["deferred"]) == (9, 40, 24), after
        print("fleet status --why before/after:", [(x["decide_now"], x["waiting_on_you"], x["deferred"]) for x in (before, after)])
        cli("fleet", "disconnect", "qa")
        wait_for(lambda: why()["partial_hosts"] >= 1, "partial coverage during outage")
        cli("fleet", "connect", "qa")
        wait_for(lambda: why()["partial_hosts"] == 0, "recovered coverage")
        owner = hosts[1]
        agent = {"kind": "claude_code", "agent_session_id": "build-51", "cwd": str(owner.root / "release")}
        for event in ("heartbeat", "tool_started", "tool_completed"):
            owner.ipc("ingest", event={"type": event, "id": agent, "at": now(), "tool": "Read", "success": True})

        def agent_in(lane):
            return any(card["focus"].get("session_id") == "build-51" and card["project"] == "release"
                       for group in board()["lanes"][lane]["groups"] for card in group["items"] if card["focus"])

        def assert_snoozed():
            counts = why()
            assert (counts["decide_now"], counts["waiting_on_you"], counts["deferred"]) == (9, 40, 24), counts

        wait_for(lambda: agent_in("running"), "working agent in snoozed project")
        assert_snoozed()
        owner.ipc("ingest", event={"type": "turn_stopped", "id": agent, "at": now(), "idle_confirmed": True})
        wait_for(lambda: agent_in("finished"), "ordinary turn finished in snoozed project")
        assert_snoozed()
        owner.ipc("review_create", review={"target": {"kind": "work", "workspace": "release", "work": "new-result"},
                                          "summary": "Review the new release result", "requested_by": {"kind": "agent"}})
        wait_for(lambda: why()["decide_now"] == 34 and why()["deferred"] == 0, "whole project returns across hosts")
        assert why()["recently_woke"] == 24
        assert sum(c.get("snooze_wake", {}).get("reason") == "your_turn"
                   for g in board()["lanes"]["needs_you"]["groups"] for c in g["items"]) == 24
        print("Four hosts and 208 agents recovered from an outage. All 24 cards stayed snoozed through an ordinary turn and returned on a filed review.")
    finally:
        for host in reversed(hosts):
            host.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="c7a-", dir="/tmp") as scratch:
        test(Path(scratch).resolve(), *(Path(arg).resolve() for arg in sys.argv[1:]))
