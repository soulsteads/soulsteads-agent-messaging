#!/usr/bin/env python3
"""Minimal deterministic native Codex reply for the released Workspace smoke only."""
import json
import sys

if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.157.1")
    raise SystemExit(0)
if sys.argv[1:] != ["app-server", "--listen", "stdio://"]:
    raise SystemExit("unexpected fixture arguments")


def send(value):
    print(json.dumps(value), flush=True)


def notice(method, value):
    send({"method": method, "params": value})


thread_id = "quickstart-fixture"
turn_id = "quickstart-turn"
thread = None
for line in sys.stdin:
    command = json.loads(line)
    method = command["method"]
    params = command.get("params") or {}
    if "id" not in command:
        continue
    if method == "initialize":
        value = {"userAgent": "fixture", "platformFamily": "unix", "platformOs": "fixture"}
    elif method == "model/list":
        value = {"data": [{
            "id": "fixture", "model": "fixture", "displayName": "Fixture",
            "description": "", "hidden": False, "isDefault": True,
            "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": ""}],
            "defaultReasoningEffort": "low",
        }], "nextCursor": None}
    elif method == "thread/start":
        thread = {"id": thread_id, "cwd": params["cwd"], "preview": "", "name": None,
                  "updatedAt": 1791933600, "status": {"type": "idle"}, "turns": []}
        value = {"thread": thread, "model": "fixture", "modelProvider": "fixture", "cwd": params["cwd"],
                 "reasoningEffort": "low", "approvalPolicy": "on-request", "sandbox": {"type": "workspaceWrite"}}
    elif method == "thread/read":
        value = {"thread": thread}
    elif method == "turn/start":
        assert params["input"][0]["text"] == "Quickstart test"
        send({"id": command["id"], "result": {"turn": {"id": turn_id, "status": "inProgress", "items": [], "error": None}}})
        notice("turn/started", {"threadId": thread_id, "turn": {"id": turn_id, "status": "inProgress"}})
        text = "Quickstart test reply"
        notice("item/agentMessage/delta", {"threadId": thread_id, "turnId": turn_id, "itemId": "reply", "delta": text})
        notice("item/completed", {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "reply", "text": text}})
        notice("turn/completed", {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed", "items": [], "error": None}})
        continue
    else:
        send({"id": command["id"], "error": {"code": -32601, "message": "Unimplemented fixture method"}})
        continue
    send({"id": command["id"], "result": value})
