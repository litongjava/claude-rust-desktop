#!/usr/bin/env python3
"""Run one dcl turn over stream-json and accept steer messages while it runs.

run:   steer_run.py run --prompt-file TASK.md --out PREFIX [--deny-unlisted] -- DCL [dcl args...]
send:  steer_run.py send PREFIX "correction text"

`run` starts dcl with --input-format/--output-format stream-json, sends the
task as the first user frame, and creates the FIFO PREFIX.in. Each line written
to that FIFO (use `send`) becomes a user frame; dcl hands it to the model at the
next tool boundary and prints a `queued_input` event. stdout goes to
PREFIX-stdout.jsonl, stderr to PREFIX-stderr.log. After the first `result`
event stdin is closed; dcl then runs any undelivered steer messages as one more
turn and exits. Tool approvals (`can_use_tool`) that the permission mode does
not cover are denied with a message, so the turn never hangs waiting for a host.
"""
import json, os, subprocess, sys, threading, uuid


def frame(text):
    return json.dumps({"type": "user", "message": {"role": "user", "content": text},
                       "parent_tool_use_id": None, "uuid": str(uuid.uuid4())}, ensure_ascii=False) + "\n"


def send(prefix, text):
    fifo = prefix + ".in"
    if not os.path.exists(fifo):
        sys.exit(f"No running steer_run for {prefix} (missing {fifo})")
    # One JSON line per message; the runner turns it into a user frame.
    with open(fifo, "w", encoding="utf-8") as pipe:
        pipe.write(json.dumps({"text": text}, ensure_ascii=False) + "\n")
    print(f"queued steer for {prefix}")


def run(argv):
    if "--" not in argv:
        sys.exit("usage: steer_run.py run --prompt-file F --out PREFIX -- DCL [args]")
    split = argv.index("--")
    opts, command = argv[:split], argv[split + 1:]
    prompt_file = opts[opts.index("--prompt-file") + 1]
    prefix = opts[opts.index("--out") + 1]
    command += ["--input-format", "stream-json", "--output-format", "stream-json"]
    fifo = prefix + ".in"
    if os.path.exists(fifo):
        os.unlink(fifo)
    os.mkfifo(fifo)
    lock = threading.Lock()
    with open(prefix + "-stdout.jsonl", "w", encoding="utf-8") as out, \
         open(prefix + "-stderr.log", "w", encoding="utf-8") as err:
        proc = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=err, text=True, encoding="utf-8")
        print(json.dumps({"pid": proc.pid, "fifo": fifo}), flush=True)
        closed = threading.Event()

        def write(line):
            with lock:
                if closed.is_set():
                    return False
                proc.stdin.write(line)
                proc.stdin.flush()
                return True

        write(frame(open(prompt_file, encoding="utf-8").read()))

        def pump_fifo():
            # O_RDWR keeps the FIFO open between writers, so readline never sees EOF.
            with os.fdopen(os.open(fifo, os.O_RDWR), "r", encoding="utf-8") as pipe:
                for line in pipe:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        text = json.loads(line)["text"]
                    except (ValueError, KeyError, TypeError):
                        text = line
                    if not write(frame(text)):
                        print("steer dropped: stdin already closed", file=sys.stderr, flush=True)

        threading.Thread(target=pump_fifo, daemon=True).start()
        for line in proc.stdout:
            out.write(line)
            out.flush()
            try:
                event = json.loads(line)
            except ValueError:
                continue
            kind = event.get("type")
            if kind == "control_request" and event.get("request", {}).get("subtype") == "can_use_tool":
                request = event["request"]
                write(json.dumps({"type": "control_response", "response": {
                    "subtype": "success", "request_id": event["request_id"],
                    "response": {"behavior": "deny", "message":
                                 f"{request.get('tool_name')} is outside this run's allowed tools"}}}) + "\n")
            elif kind == "result" and not closed.is_set():
                with lock:
                    closed.set()
                    proc.stdin.close()
        code = proc.wait()
    os.unlink(fifo)
    print(json.dumps({"pid": proc.pid, "exit_code": code}), flush=True)
    return code


if __name__ == "__main__":
    if len(sys.argv) >= 4 and sys.argv[1] == "send":
        send(sys.argv[2], " ".join(sys.argv[3:]))
    elif len(sys.argv) >= 2 and sys.argv[1] == "run":
        sys.exit(run(sys.argv[2:]))
    else:
        sys.exit(__doc__)
