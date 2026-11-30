#!/usr/bin/env python3
"""Launch a steerable dcl round. Paths are relative to the calling directory except --dcl."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


HERE = Path(__file__).resolve().parent
STARTUP_SECONDS = 60
LOCK_TEXT = "database is locked"


def options(argv):
    env = os.environ
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--prompt-file", type=Path, required=True)
    p.add_argument("--out", "--out-prefix", type=Path, required=True, help="prefix for run records")
    p.add_argument("--dcl", type=Path, default=env.get("DCL_BINARY"), required=not env.get("DCL_BINARY"))
    p.add_argument("--worktree", type=Path, default=env.get("DCL_WORKTREE") or Path.cwd(),
                   help="target worktree (default: DCL_WORKTREE or current directory)")
    p.add_argument("--model", default=env.get("DCL_MODEL"))
    p.add_argument("--effort", default=env.get("DCL_EFFORT") or "max")
    p.add_argument("--add-dir", action="append", type=Path, help="repeatable; env: DCL_ADD_DIRS (path separator)")
    p.add_argument("--allowed-tools", action="append", help="one tool or pattern per flag; env: DCL_ALLOWED_TOOLS (comma-separated)")
    p.add_argument("--permission-mode", default=env.get("DCL_PERMISSION_MODE") or "accept-edits")
    p.add_argument("--env-file", type=Path, default=env.get("DCL_ENV_FILE"))
    p.add_argument("--pre-source", type=Path, default=env.get("DCL_PRE_SOURCE"), help="Bash environment script (Unix only)")
    p.add_argument("--data-dir", type=Path)
    p.add_argument("--repo", type=Path)
    p.add_argument("--new-branch")
    p.add_argument("--retries", type=int, default=8, help="extra attempts after startup locks (default: 8)")
    p.add_argument("--retry-delay", type=int, default=20, help="seconds between attempts (default: 20)")
    p.add_argument("--detach", action="store_true", help="return after dcl starts; log final status in the background")
    p.add_argument("--self-test", action="store_true", help="exercise the launcher with fake dcl processes only")
    args = p.parse_args(argv)
    if not args.dcl.is_absolute():
        p.error("--dcl must be an absolute path")
    if bool(args.repo) != bool(args.new_branch):
        p.error("--new-branch and --repo must be supplied together")
    if args.pre_source and os.name == "nt":
        p.error("--pre-source requires Unix")
    if min(args.retries, args.retry_delay) < 0:
        p.error("--retries and --retry-delay must be nonnegative")
    if args.add_dir is None:
        args.add_dir = [Path(v) for v in env.get("DCL_ADD_DIRS", "").split(os.pathsep) if v]
    if args.allowed_tools is None:
        args.allowed_tools = [v.strip() for v in env.get("DCL_ALLOWED_TOOLS", "").split(",") if v.strip()]
    return args


def child_environment(args):
    env = os.environ.copy()
    if args.pre_source:
        # Exported variables only. Neither shell output nor values enter the launch log or argv.
        shell = 'source "$1" >/dev/null && exec "$2" -c "import os,json; print(json.dumps(dict(os.environ)))"'
        result = subprocess.run(["bash", "-c", shell, "launch_round", str(args.pre_source.resolve()), sys.executable],
                                cwd=args.worktree, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True)
        env = json.loads(result.stdout)
    if args.env_file:
        for number, line in enumerate(args.env_file.read_text(encoding="utf-8-sig").splitlines(), 1):
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            match = re.fullmatch(r"(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)", line)
            if not match:
                raise ValueError(f"invalid KEY=VALUE in env file at line {number}")
            key, value = match.groups()
            value = value.strip()
            if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                value = value[1:-1]
            env[key] = value
    env.pop("DEEPSEEK_CODE_DATA_DIR", None)
    if args.data_dir:
        env["DEEPSEEK_CODE_DATA_DIR"] = str(args.data_dir.resolve())
    return env


@contextmanager
def own_prefix(prefix):
    # Keep a stable lock inode: successive invocations may reuse a finished prefix,
    # and readers can follow the separate launcher.log throughout a retry.
    with open(str(prefix) + "-launcher.lock", "a+b") as lock:
        lock.seek(0)
        try:
            if os.name == "nt":
                import msvcrt
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            raise ValueError("output prefix is already in use") from exc
        yield


def write_event(file, event):
    print(json.dumps(event), file=file, flush=True)


def startup_lock(proc, prefix, deadline):
    """Inspect only new startup output. Wait for exit before ever retrying."""
    stderr_lock = False
    fatal_stderr = False
    result_lock = False
    successful_result = False
    with open(str(prefix) + "-stdout.jsonl", "rb") as out, open(str(prefix) + "-stderr.log", "rb") as err:
        while True:
            ended = proc.poll() is not None
            for stream in (out, err):
                while True:
                    pos = stream.tell()
                    line = stream.readline()
                    if not line:
                        break
                    if not line.endswith(b"\n") and not ended:
                        stream.seek(pos)
                        break
                    if stream is err:
                        diagnostic = line.strip().lower()
                        if LOCK_TEXT.encode() in diagnostic:
                            stderr_lock = True
                            if diagnostic.startswith(b"error:") or diagnostic == LOCK_TEXT.encode():
                                fatal_stderr = True
                    elif b'"result"' in line:
                        try:
                            event = json.loads(line)
                        except ValueError:
                            continue
                        if not isinstance(event, dict) or event.get("type") != "result":
                            continue
                        failure = event.get("is_error", event.get("subtype") != "success")
                        if failure and LOCK_TEXT in line.decode("utf-8", "replace").lower():
                            result_lock = True
                        elif not failure:
                            successful_result = True
            remaining = deadline - time.monotonic()
            if ended or remaining <= 0 or result_lock or successful_result:
                break
            try:
                proc.wait(timeout=min(0.2, remaining))
            except subprocess.TimeoutExpired:
                pass
    proc.wait()
    # A process that ended during startup can report its only error on
    # stderr. A successful, long-running turn must not replay an early warning.
    return result_lock or (stderr_lock and not successful_result
                           and (ended or (fatal_stderr and proc.returncode != 0)))


def archive_attempt(prefix, attempt, final):
    directory = prefix.parent / "locked-attempts"
    directory.mkdir(exist_ok=True)
    suffixes = ("-stdout.jsonl", "-stderr.log", "-launcher.log")
    while any((directory / (prefix.name + f"-{attempt}" + suffix)).exists() for suffix in suffixes):
        attempt += 1
    for suffix in suffixes:
        src = Path(str(prefix) + suffix)
        dst = directory / (prefix.name + f"-{attempt}" + suffix)
        if suffix == "-launcher.log":
            shutil.copyfile(src, dst)
            with dst.open("a", encoding="utf-8") as log:
                write_event(log, final)
        else:
            src.rename(dst)


def run_attempt(command, tree, env, prefix, log, notify_parent):
    with subprocess.Popen(command, cwd=tree, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, encoding="utf-8") as proc:
        first = proc.stdout.readline()
        if not first:
            raise ValueError("steer_run could not start dcl (check executable and steering endpoint)")
        started = json.loads(first)
        write_event(log, started)
        if notify_parent:
            write_event(sys.stdout, started)  # handshake with detached caller
        locked = startup_lock(proc, prefix, time.monotonic() + STARTUP_SECONDS)
        last = proc.stdout.readline()
        final = json.loads(last) if last else {"pid": started["pid"], "exit_code": proc.returncode or 1}
        return locked, final


def supervise(args, background):
    prompt = args.prompt_file.resolve()
    if not any(ch.isalpha() for ch in prompt.read_text(encoding="utf-8-sig")):
        raise ValueError("prompt file is empty or contains no text")
    if not args.dcl.is_file():
        raise ValueError("--dcl file does not exist")
    if args.dcl.suffix.lower() != ".py" and not os.access(args.dcl, os.X_OK):
        raise ValueError("--dcl is not executable")
    tree = args.worktree.resolve()
    if not tree.exists() and args.new_branch:
        git = ["git", "-C", str(args.repo.resolve())]
        subprocess.run(git + ["fetch", "-q", "origin"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run(git + ["worktree", "add", "-q", "-b", args.new_branch, str(tree), "origin/main"],
                       check=True, stdout=subprocess.DEVNULL)
    if not tree.is_dir():
        raise ValueError("--worktree directory does not exist")
    env = child_environment(args)
    prefix = args.out.resolve()
    prefix.parent.mkdir(parents=True, exist_ok=True)
    executable = [str(args.dcl)]
    if args.dcl.suffix.lower() == ".py":
        executable.insert(0, sys.executable)
    command = [sys.executable, str(HERE / "steer_run.py"), "run", "--prompt-file", str(prompt),
               "--out", str(prefix), "--"] + executable + ["-C", str(tree)]
    if args.model:
        command.extend(["--model", args.model])
    for path in args.add_dir:
        command.extend(["--add-dir", str(path.resolve())])
    command.extend(["--effort", args.effort, "--print", "--permission-mode", args.permission_mode])
    if args.allowed_tools:
        command.extend(["--allowed-tools"] + args.allowed_tools)

    with own_prefix(prefix):
        for attempt in range(1, args.retries + 2):
            with open(str(prefix) + "-launcher.log", "w", encoding="utf-8") as log:
                try:
                    locked, final = run_attempt(command, tree, env, prefix, log, background and attempt == 1)
                    if locked:
                        archive_attempt(prefix, attempt, final)
                except (OSError, ValueError) as exc:
                    write_event(log, {"exit_code": 1, "error": str(exc)})
                    raise
                if not locked or attempt > args.retries:
                    if locked:
                        final["startup_lock_exhausted"] = True
                    write_event(log, final)
                    code = final["exit_code"]
                    return 128 - code if code < 0 else code
            time.sleep(args.retry_delay)


def detach(argv):
    if os.name == "nt":
        flags = {"creationflags": subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP}
    else:
        flags = {"start_new_session": True}
    proc = subprocess.Popen([sys.executable, str(Path(__file__).resolve()), "--worker"] + argv,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            encoding="utf-8", **flags)
    with proc.stdout:
        message = proc.stdout.readline()
    if not message:
        return proc.wait() or 1
    event = json.loads(message)
    if "error" in event:
        raise ValueError(event["error"])
    write_event(sys.stdout, event)
    return 0


def self_test():
    """Exercise the public CLI and its real steering helper, with no model or network."""
    with tempfile.TemporaryDirectory(prefix="dcl round ") as tmp:
        root = Path(tmp)
        prompt = root / "task.md"
        prompt.write_text("只跑本地检查", encoding="utf-8")
        fake = root / "fake dcl.py"
        fake.write_text("""import json, os, pathlib, sys
from time import sleep
args = sys.argv[1:]
sys.stdin.reconfigure(encoding='utf-8')
mode = args[args.index('--model') + 1]
assert json.loads(input())['message']['content'] == '只跑本地检查'
assert os.environ.get('DEEPSEEK_CODE_DATA_DIR') is None
assert os.environ.get('ROUND_CHECK') == 'private test value'
assert 'private test value' not in args
assert args[args.index('--effort') + 1] == 'max'
assert pathlib.Path.cwd() == pathlib.Path(args[args.index('-C') + 1])
marker = pathlib.Path('attempted')
if mode == 'locked' and not marker.exists():
    marker.touch()
    print(json.dumps({'type':'result','is_error':True,'result':'database is locked'}), flush=True)
    sys.exit(12)
if mode == 'stderr-lock':
    print('Error: database is locked', file=sys.stderr)
    sys.exit(14)
if mode == 'detach':
    for _ in range(400):
        if pathlib.Path('release').exists(): break
        sleep(.025)
    else: sys.exit(90)
print(json.dumps({'type':'result','subtype':'success','result':'checked database is locked handling'}), flush=True)
sys.exit(23 if mode == 'normal' else 0)
""", encoding="utf-8")
        env_file = root / "child.env"
        env_file.write_text("ROUND_CHECK='private test value'\nDEEPSEEK_CODE_DATA_DIR=ignored\n", encoding="utf-8")
        base = [sys.executable, str(Path(__file__).resolve()), "--dcl", str(fake), "--worktree", tmp,
                "--prompt-file", str(prompt), "--env-file", str(env_file), "--retry-delay", "0"]

        test_env = {k: v for k, v in os.environ.items() if not k.startswith("DCL_")}
        test_env["DEEPSEEK_CODE_DATA_DIR"] = "inherited-should-be-unset"

        def run(mode, *extra):
            return subprocess.run(base + ["--out", str(root / mode), "--model", mode, *extra],
                                  capture_output=True, env=test_env, timeout=20)

        def records(filename):
            return [json.loads(line) for line in (root / filename).read_text(encoding="utf-8").splitlines()]

        assert run("locked").returncode == 0
        archived = root / "locked-attempts"
        assert sorted(p.name for p in archived.iterdir()) == [
            "locked-1-launcher.log", "locked-1-stderr.log", "locked-1-stdout.jsonl"]
        assert records("locked-attempts/locked-1-launcher.log")[-1]["exit_code"] == 12
        assert records("locked-attempts/locked-1-stdout.jsonl")[-1]["is_error"]
        completed = records("locked-launcher.log")
        assert completed[0]["pid"] == completed[-1]["pid"] and completed[-1]["exit_code"] == 0
        assert run("normal").returncode == 23 and records("normal-launcher.log")[-1]["exit_code"] == 23
        assert run("stderr-lock", "--retries", "1").returncode == 14
        assert len(list(archived.glob("stderr-lock-*-launcher.log"))) == 2
        assert records("stderr-lock-launcher.log")[-1]["startup_lock_exhausted"]
        detached = run("detach", "--detach")
        assert detached.returncode == 0 and "pid" in json.loads(detached.stdout)
        assert "exit_code" not in records("detach-launcher.log")[-1]
        (root / "release").touch()
        for _ in range(200):
            if "exit_code" in records("detach-launcher.log")[-1]:
                break
            time.sleep(.025)
        assert records("detach-launcher.log")[-1]["exit_code"] == 0
        for invalid in ("", " \n123—!"):
            prompt.write_text(invalid, encoding="utf-8")
            assert run("invalid").returncode != 0 and not (root / "invalid-launcher.log").exists()
    print("PASS: locked result retry and archive, stderr lock exhaustion, foreground exit 23, "
          "detached notification, Unicode and empty/text-free prompts, child-only environment")
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    worker = argv[:1] == ["--worker"]
    if worker:
        argv = argv[1:]
    args = options(argv)
    try:
        if args.detach and not worker:
            return detach(argv)
        return supervise(args, worker)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        if worker:
            # A live parent is waiting for the startup handshake. A detached
            # caller that already received it may have closed the pipe.
            try:
                write_event(sys.stdout, {"error": str(exc)})
            except BrokenPipeError:
                pass
        else:
            print(f"launch_round: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
