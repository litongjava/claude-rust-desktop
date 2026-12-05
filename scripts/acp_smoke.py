#!/usr/bin/env python3
"""Minimal ACP client for smoke-testing `dcl acp`.

Usage: acp_smoke.py <dcl> <cwd> <prompt> [<prompt> ...]

Each prompt runs in the same ACP session; permission requests are approved
unless ACP_REJECT=1. With ACP_CANCEL=<seconds>, the last prompt is cancelled
after that delay. Afterwards the script lists the sessions of <cwd>, restarts
`dcl acp`, loads the session and prints the replayed history.
Extra `dcl` options (for example `--permission-mode ask`) go in DCL_ACP_ARGS.
"""
import json, os, subprocess, sys, threading

dcl, cwd, *prompts = sys.argv[1:]
cwd = os.path.realpath(cwd)
extra = os.environ.get("DCL_ACP_ARGS", "").split()


class Client:
    def __init__(self):
        self.proc = subprocess.Popen([dcl, *extra, "acp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     text=True, bufsize=1)
        self.nid = 0
        self.replies = {}
        self.cv = threading.Condition()
        self.quiet = False
        threading.Thread(target=self.reader, daemon=True).start()

    def send(self, msg):
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params):
        self.nid += 1
        self.send({"jsonrpc": "2.0", "id": self.nid, "method": method, "params": params})
        return self.nid

    def wait(self, mid):
        with self.cv:
            self.cv.wait_for(lambda: mid in self.replies, timeout=300)
        return self.replies.pop(mid)

    def call(self, method, params):
        return self.wait(self.request(method, params))

    def reader(self):
        for line in self.proc.stdout:
            msg = json.loads(line)
            if "method" in msg:
                if msg["method"] == "session/update":
                    u = msg["params"]["update"]
                    kind = u["sessionUpdate"]
                    if kind.endswith("_chunk"):
                        tag = {"agent_message_chunk": "MSG", "agent_thought_chunk": "THK"}.get(kind, "USR")
                        print(f"[{tag}] {u['content']['text'][:200]!r}")
                    else:
                        print(f"[{kind}] {json.dumps(u, ensure_ascii=False)[:240]}")
                elif msg["method"] == "session/request_permission":
                    tc = msg["params"]["toolCall"]
                    print(f"[PERMISSION] {tc['title']} kind={tc['kind']}")
                    opt = "reject_once" if os.environ.get("ACP_REJECT") else "allow_once"
                    self.send({"jsonrpc": "2.0", "id": msg["id"],
                               "result": {"outcome": {"outcome": "selected", "optionId": opt}}})
            else:
                with self.cv:
                    self.replies[msg["id"]] = msg
                    self.cv.notify_all()

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=30)


client = Client()
init = client.call("initialize", {"protocolVersion": 1, "clientCapabilities": {}})["result"]
print("initialize:", json.dumps(init["agentCapabilities"]))
created = client.call("session/new", {"cwd": cwd, "mcpServers": []})["result"]
sid = created["sessionId"]
models = created.get("models", {})
print("session:", sid, "model:", models.get("currentModelId"), "available:", len(models.get("availableModels", [])))
cancel_after = os.environ.get("ACP_CANCEL")
for index, text in enumerate(prompts):
    print(f"--- prompt: {text}")
    mid = client.request("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": text}]})
    if cancel_after and index == len(prompts) - 1:
        threading.Timer(float(cancel_after), lambda: (print("--- cancel"), client.send(
            {"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}))).start()
    print("result:", json.dumps(client.wait(mid), ensure_ascii=False))
listed = client.call("session/list", {"cwd": cwd})["result"]
print("list:", [(s["sessionId"][:8], s.get("title", "")[:40]) for s in listed["sessions"]])
client.close()

print("--- restart and load")
client = Client()
client.call("initialize", {"protocolVersion": 1, "clientCapabilities": {}})
loaded = client.call("session/load", {"sessionId": sid, "cwd": cwd, "mcpServers": []})
print("load:", json.dumps(loaded.get("result", loaded), ensure_ascii=False)[:300])
client.close()
