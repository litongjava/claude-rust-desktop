#!/usr/bin/env python3
"""Run one dcl turn over stream-json and accept steer messages while it runs.

run:   steer_run.py run --prompt-file TASK.md --out PREFIX -- DCL [dcl args...]
send:  steer_run.py send PREFIX "correction text"

`run` starts dcl with --input-format/--output-format stream-json, sends the
task as the first user frame, and opens a POSIX FIFO (PREFIX.in) or a Windows
named pipe keyed by PREFIX. Each message sent via that endpoint becomes a
user frame; dcl hands it to the model at the
next tool boundary and prints a `queued_input` event. stdout goes to
PREFIX-stdout.jsonl, stderr to PREFIX-stderr.log. After the first `result`
event stdin is closed; dcl then runs any undelivered steer messages as one more
turn and exits. Tool approvals (`can_use_tool`) that the permission mode does
not cover are denied with a message, so the turn never hangs waiting for a host.
"""
from contextlib import contextmanager
import errno
import hashlib
import json
from multiprocessing.connection import Client, Listener
import os
import stat
import subprocess
import sys
import threading
import uuid


def frame(text):
    return json.dumps({"type": "user", "message": {"role": "user", "content": text},
                       "parent_tool_use_id": None, "uuid": str(uuid.uuid4())}, ensure_ascii=False) + "\n"


def endpoint(prefix):
    if os.name == "nt":
        path = os.path.normcase(os.path.realpath(prefix))
        return "\\\\.\\pipe\\dcl-steer-" + hashlib.sha256(os.fsencode(path)).hexdigest()
    return prefix + ".in"


@contextmanager
def steer_input(address):
    if os.name == "nt":
        with Listener(address, family="AF_PIPE") as listener:
            def messages():
                while True:
                    with listener.accept() as conn:
                        yield conn.recv_bytes().decode("utf-8")
            yield messages
    else:
        try:
            os.mkfifo(address, 0o600)
        except FileExistsError:
            if not stat.S_ISFIFO(os.lstat(address).st_mode):
                raise
            # Reuse a FIFO left by an interrupted run only if it has no reader.
            try:
                probe = os.open(address, os.O_WRONLY | os.O_NONBLOCK)
            except OSError as exc:
                if exc.errno != errno.ENXIO:
                    raise
            else:
                os.close(probe)
                raise FileExistsError("steering endpoint is already active")
        try:
            # Open before announcing the PID so a sender can connect immediately.
            fd = os.open(address, os.O_RDWR)
            try:
                def messages():
                    with os.fdopen(os.dup(fd), encoding="utf-8") as pipe:
                        yield from pipe
                yield messages
            finally:
                os.close(fd)
        finally:
            os.unlink(address)


def send(prefix, text):
    address = endpoint(prefix)
    line = json.dumps({"text": text}, ensure_ascii=False) + "\n"
    if os.name == "nt":
        with Client(address, family="AF_PIPE") as conn:
            conn.send_bytes(line.encode("utf-8"))
    else:
        # Open an existing FIFO only; a late send must not create a file.
        with os.fdopen(os.open(address, os.O_WRONLY | os.O_NONBLOCK), "w", encoding="utf-8") as pipe:
            os.set_blocking(pipe.fileno(), True)
            pipe.write(line)
    print(f"queued steer for {prefix}")


def run(argv):
    if "--" not in argv:
        sys.exit("usage: steer_run.py run --prompt-file F --out PREFIX -- DCL [args]")
    split = argv.index("--")
    opts, command = argv[:split], argv[split + 1:]
    prompt_file = opts[opts.index("--prompt-file") + 1]
    prefix = opts[opts.index("--out") + 1]
    command += ["--input-format", "stream-json", "--output-format", "stream-json"]
    address = endpoint(prefix)
    lock = threading.Lock()
    with open(prompt_file, encoding="utf-8-sig") as prompt:
        initial_frame = frame(prompt.read())
    with steer_input(address) as messages, \
         open(prefix + "-stdout.jsonl", "w", encoding="utf-8") as out, \
         open(prefix + "-stderr.log", "w", encoding="utf-8") as err, \
         subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=err, text=True, encoding="utf-8") as proc:
        print(json.dumps({"pid": proc.pid, "fifo": address}), flush=True)
        closed = threading.Event()

        def write(line):
            with lock:
                if closed.is_set():
                    return False
                try:
                    proc.stdin.write(line)
                    proc.stdin.flush()
                except BrokenPipeError:
                    closed.set()
                    return False
                return True

        # A startup failure may precede the first read; still collect its result.
        write(initial_frame)

        def pump_input():
            for line in messages():
                if not line.strip():
                    continue
                try:
                    text = json.loads(line)["text"]
                except (ValueError, KeyError, TypeError):
                    text = line.strip()
                if not write(frame(text)):
                    print("steer dropped: stdin already closed", file=sys.stderr, flush=True)

        threading.Thread(target=pump_input, daemon=True).start()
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
                                 f"This non-interactive run cannot ask for approval to use {request.get('tool_name')}."}}}) + "\n")
            elif kind == "result" and not closed.is_set():
                with lock:
                    closed.set()
                    proc.stdin.close()
        code = proc.wait()
    print(json.dumps({"pid": proc.pid, "exit_code": code}), flush=True)
    return code


if __name__ == "__main__":
    if len(sys.argv) >= 4 and sys.argv[1] == "send":
        try:
            send(sys.argv[2], " ".join(sys.argv[3:]))
        except OSError as exc:
            sys.exit(f"cannot send to steer_run for {sys.argv[2]}: {exc}")
    elif len(sys.argv) >= 2 and sys.argv[1] == "run":
        sys.exit(run(sys.argv[2:]))
    else:
        sys.exit(__doc__)
