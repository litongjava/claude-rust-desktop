#!/usr/bin/env python3
"""Minimal Codex app-server client for smoke-testing `dcl app-server`.

Usage: app_server_smoke.py <dcl> <cwd> <prompt> [<prompt> ...]

Each prompt runs as one turn of the same thread; approval requests are
accepted unless APP_DECLINE=1. With APP_INTERRUPT=<seconds>, the last turn is
interrupted after that delay. Afterwards the script lists the threads of
<cwd>, restarts the server, resumes the thread and prints its saved turns.
Extra `dcl` options (for example `--permission-mode ask`) go in DCL_APP_ARGS;
APP_APPROVAL sets the thread's approval policy (default on-request).
"""
import json, os, subprocess, sys, threading

dcl, cwd, *prompts = sys.argv[1:]
cwd = os.path.realpath(cwd)
extra = os.environ.get("DCL_APP_ARGS", "").split()


class Client:
    def __init__(self):
        self.proc = subprocess.Popen([dcl, *extra, "app-server"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     text=True, bufsize=1)
        self.nid = 0
        self.replies = {}
        self.cv = threading.Condition()
        self.turn_done = threading.Event()
        threading.Thread(target=self.reader, daemon=True).start()

    def send(self, msg):
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params):
        self.nid += 1
        self.send({"id": self.nid, "method": method, "params": params})
        return self.nid

    def call(self, method, params):
        mid = self.request(method, params)
        with self.cv:
            self.cv.wait_for(lambda: mid in self.replies, timeout=300)
        reply = self.replies.pop(mid)
        if "error" in reply:
            raise SystemExit(f"{method} failed: {reply['error']}")
        return reply["result"]

    def reader(self):
        deltas = []
        for line in self.proc.stdout:
            msg = json.loads(line)
            method = msg.get("method")
            if method is None:
                with self.cv:
                    self.replies[msg["id"]] = msg
                    self.cv.notify_all()
            elif "id" in msg:
                params = msg["params"]
                print(f"[{method}] {params.get('command') or params.get('reason') or ''}")
                decision = "decline" if os.environ.get("APP_DECLINE") else "accept"
                self.send({"id": msg["id"], "result": {"decision": decision}})
            elif method == "item/agentMessage/delta":
                deltas.append(msg["params"]["delta"])
            elif method == "item/completed":
                item = msg["params"]["item"]
                kind = item["type"]
                if kind == "agentMessage":
                    print(f"[agent] {item['text'][:300]!r} ({len(deltas)} deltas)")
                    deltas.clear()
                elif kind == "reasoning":
                    print(f"[reasoning] {' '.join(item['content'])[:160]!r}")
                elif kind == "userMessage":
                    print(f"[user] {item['content'][0].get('text', '')[:160]!r}")
                else:
                    summary = {k: item.get(k) for k in ("status", "command", "exitCode", "tool", "changes") if k in item}
                    print(f"[{kind}] {json.dumps(summary, ensure_ascii=False)[:240]}")
            elif method in ("turn/started", "turn/completed"):
                turn = msg["params"]["turn"]
                print(f"[{method}] {turn['id'][:8]} {turn['status']}")
                if method == "turn/completed":
                    self.turn_done.set()
            elif method == "thread/status/changed":
                status = msg["params"]["status"]
                print(f"[status] {status['type']} {status.get('activeFlags', '')}")

    def initialize(self):
        result = self.call("initialize", {"clientInfo": {"name": "smoke", "title": None, "version": "0"},
                                          "capabilities": {"experimentalApi": True}})
        self.send({"method": "initialized"})
        return result

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=30)


client = Client()
print("initialize:", client.initialize()["userAgent"])
models = client.call("model/list", {"limit": 100})["data"]
print("models:", [(m["id"], m["isDefault"]) for m in models])
approval = os.environ.get("APP_APPROVAL", "on-request")
thread = client.call("thread/start", {"cwd": cwd, "approvalPolicy": approval, "sandbox": "workspace-write"})["thread"]
tid = thread["id"]
print("thread:", tid, "model:", thread["model"])
interrupt_after = os.environ.get("APP_INTERRUPT")
for index, text in enumerate(prompts):
    print(f"--- turn: {text}")
    client.turn_done.clear()
    turn = client.call("turn/start", {"threadId": tid, "input": [{"type": "text", "text": text, "text_elements": []}]})
    if interrupt_after and index == len(prompts) - 1:
        def interrupt(turn_id=turn["turn"]["id"]):
            print("--- interrupt")
            client.call("turn/interrupt", {"threadId": tid, "turnId": turn_id})
        threading.Timer(float(interrupt_after), interrupt).start()
    client.turn_done.wait(timeout=600)
listed = client.call("thread/list", {"cwd": cwd})["data"]
print("list:", [(t["id"][:8], t["name"], t["status"]["type"]) for t in listed])
client.close()

print("--- restart and resume")
client = Client()
client.initialize()
resumed = client.call("thread/resume", {"threadId": tid, "cwd": cwd, "excludeTurns": True})
print("resume:", resumed["thread"]["id"][:8], resumed["model"], resumed["approvalPolicy"])
turns = client.call("thread/turns/list", {"threadId": tid, "sortDirection": "asc", "limit": 100})["data"]
for turn in turns:
    kinds = [item["type"] for item in turn["items"]]
    print(f"turn {turn['id'][:8]} {turn['status']}: {kinds}")
client.close()
