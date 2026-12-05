#!/usr/bin/env python3
"""Minimal ACP client for smoke-testing `dcl acp`.

Usage: acp_smoke.py <dcl> <cwd> <prompt> [<prompt> ...]
Each prompt runs in the same ACP session; permission requests are approved
unless ACP_REJECT=1.
"""
import json, os, subprocess, sys, threading

dcl, cwd, *prompts = sys.argv[1:]
proc = subprocess.Popen([dcl, "acp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
nid = 0
replies = {}
cv = threading.Condition()


def send(msg):
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()


def call(method, params):
    global nid
    nid += 1
    mid = nid
    send({"jsonrpc": "2.0", "id": mid, "method": method, "params": params})
    with cv:
        cv.wait_for(lambda: mid in replies, timeout=180)
    return replies.pop(mid)


def reader():
    for line in proc.stdout:
        msg = json.loads(line)
        if "method" in msg:
            if msg["method"] == "session/update":
                u = msg["params"]["update"]
                kind = u["sessionUpdate"]
                if kind in ("agent_message_chunk", "agent_thought_chunk"):
                    tag = "MSG" if kind == "agent_message_chunk" else "THK"
                    print(f"[{tag}] {u['content']['text']!r}")
                else:
                    print(f"[{kind}] {json.dumps(u, ensure_ascii=False)[:240]}")
            elif msg["method"] == "session/request_permission":
                tc = msg["params"]["toolCall"]
                print(f"[PERMISSION] {tc['title']} kind={tc['kind']}")
                opt = "reject_once" if os.environ.get("ACP_REJECT") else "allow_once"
                send({"jsonrpc": "2.0", "id": msg["id"],
                      "result": {"outcome": {"outcome": "selected", "optionId": opt}}})
        else:
            with cv:
                replies[msg["id"]] = msg
                cv.notify_all()


threading.Thread(target=reader, daemon=True).start()
print("initialize:", json.dumps(call("initialize", {"protocolVersion": 1, "clientCapabilities": {}})["result"])[:200])
sid = call("session/new", {"cwd": cwd, "mcpServers": []})["result"]["sessionId"]
print("session:", sid)
for text in prompts:
    print(f"--- prompt: {text}")
    r = call("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": text}]})
    print("result:", json.dumps(r, ensure_ascii=False))
proc.stdin.close()
proc.wait(timeout=10)
