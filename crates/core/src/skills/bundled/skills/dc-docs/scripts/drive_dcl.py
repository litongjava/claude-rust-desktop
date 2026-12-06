#!/usr/bin/env python3
"""Drive the dcl REPL through a real PTY and capture rendered screens.

- macOS / Linux: uses `tmux` (no extra Python dependencies).
- Windows: uses ConPTY via `pywinpty` and `pyte` (`pip install pywinpty pyte`).
"""

import argparse
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time

# Win32 input mode: CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _
WIN32_KEYS = {
    "enter": "\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_",
    "esc": "\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_",
    "space": "\x1b[32;57;32;1;0;1_\x1b[32;57;32;0;0;1_",
    "tab": "\x1b[9;15;9;1;0;1_\x1b[9;15;9;0;0;1_",
    "right": "\x1b[39;77;0;1;0;1_\x1b[39;77;0;0;0;1_",
    "left": "\x1b[37;75;0;1;0;1_\x1b[37;75;0;0;0;1_",
    "up": "\x1b[38;72;0;1;0;1_\x1b[38;72;0;0;0;1_",
    "down": "\x1b[40;80;0;1;0;1_\x1b[40;80;0;0;0;1_",
    "ctrl+u": "\x1b[85;22;21;1;8;1_\x1b[85;22;21;0;8;1_",
}

TMUX_KEYS = {
    "enter": "C-m",
    "esc": "Escape",
    "space": "Space",
    "tab": "Tab",
    "right": "Right",
    "left": "Left",
    "up": "Up",
    "down": "Down",
    "ctrl+u": "C-u",
}

MOCK_PROVIDERS = [
    {
        "id": "fixture",
        "name": "Fixture",
        "base_url": "http://127.0.0.1:1/v1",
        "api_key": "fixture-only",
        "api_format": "openai",
        "enabled": True,
        "models": [
            {
                "id": "fixture-model",
                "name": "Fixture",
                "enabled": True,
                "context_window": 128000,
                "max_tokens": 4096,
                "supports_web_search": False,
                "supports_vision": False,
            }
        ],
    }
]


def seed_trust(data_dir, cwd):
    if os.name == "nt":
        folder = os.path.abspath(cwd)
        if not folder.startswith("\\\\?\\"):
            folder = "\\\\?\\" + folder
    else:
        folder = os.path.realpath(cwd)
    path = os.path.join(data_dir, "config", "startup-prompts.json")
    current = {}
    if os.path.exists(path):
        try:
            with open(path, encoding="utf-8") as handle:
                current = json.load(handle)
        except (OSError, ValueError):
            current = {}
    folders = list(current.get("trusted_folders", []))
    if folder not in folders:
        folders.append(folder)
    current.update(
        {
            "trusted_folders": folders,
            "bypass_accepted": True,
            "full_access_accepted": True,
        }
    )
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(current, handle)


def seed_mock_providers(data_dir):
    path = os.path.join(data_dir, "config", "providers.json")
    if not os.path.exists(path):
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(MOCK_PROVIDERS, handle)


def slug(text):
    cleaned = re.sub(r"[^A-Za-z0-9]+", "-", text.strip()).strip("-")
    return cleaned or "step"


def run_windows(args, argv, cwd):
    try:
        import pyte
        import winpty
    except ImportError as error:  # noqa: BLE001
        sys.exit(f"missing dependency: {error}\nRun: pip install pywinpty pyte")

    def render(buffer, rows, cols):
        screen = pyte.HistoryScreen(cols, rows, history=6000)
        pyte.Stream(screen).feed(buffer)
        lines = []
        for line in screen.history.top:
            lines.append("".join(line[column].data for column in range(cols)).rstrip())
        lines.extend(screen.display)
        return [line.rstrip() for line in lines]

    env = os.environ.copy()
    if env.get("TERM", "").lower() in ("", "dumb"):
        env["TERM"] = "xterm-256color"
    process = winpty.PtyProcess.spawn(argv, cwd=cwd, env=env, dimensions=(args.rows, args.cols))
    chunks = []
    lock = threading.Lock()
    stop = False

    def reader():
        while not stop:
            try:
                data = process.read(8192)
            except EOFError:
                break
            except Exception:  # noqa: BLE001 - the PTY closes on exit
                break
            if not data:
                break
            with lock:
                chunks.append(data)

    threading.Thread(target=reader, daemon=True).start()

    def text():
        with lock:
            return "".join(chunks)

    def wait_for(needle, timeout):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if needle in text():
                return True
            if not process.isalive():
                return False
            time.sleep(0.2)
        return False

    def wait_quiet(idle, timeout):
        deadline = time.time() + timeout
        last = len(text())
        quiet_since = time.time()
        while time.time() < deadline:
            time.sleep(0.3)
            now = len(text())
            if now != last:
                last = now
                quiet_since = time.time()
            elif time.time() - quiet_since >= idle:
                return True
            if not process.isalive():
                return False
        return False

    def send(data, wait=0.5):
        try:
            process.write(data)
        except Exception as error:  # noqa: BLE001
            print("write failed:", error)
        time.sleep(wait)

    if not wait_for("Type / to browse", args.startup_timeout):
        tail = "\n".join(render(text(), args.rows, args.cols)[-20:])
        print("startup failed; last screen:\n" + tail)
        if process.isalive():
            process.terminate()
        stop = True
        return 1

    failures = 0
    for index, step in enumerate(args.steps, start=1):
        if step.startswith("@"):
            name = step[1:].lower()
            if name not in WIN32_KEYS:
                print(f"unknown key: {name}")
                failures += 1
                continue
            send(WIN32_KEYS[name], 0.4)
        elif step.startswith("="):
            send(step[1:], 0.4)
        else:
            send(step, 0.4)
            send(WIN32_KEYS["enter"], 0.4)
        wait_quiet(args.quiet, 30)
        lines = render(text(), args.rows, args.cols)
        tail = [line for line in lines if line.strip()][-args.rows:]
        path = os.path.join(args.outdir, f"{index:02d}-{slug(step)}.txt")
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("\n".join(tail))
        print(f"{path}: {len(tail)} lines")
        if not tail:
            failures += 1

    send(WIN32_KEYS["esc"], 1.0)
    send("/exit", 0.3)
    send(WIN32_KEYS["enter"], 2.5)
    if process.isalive():
        process.terminate()
    time.sleep(0.5)
    stop = True
    return 1 if failures else 0


def run_tmux(args, argv, cwd):
    if not shutil.which("tmux"):
        sys.exit("tmux is required on macOS/Linux (install tmux or run cargo test --test terminal_pty)")

    session = f"dcl_drive_{os.getpid()}_{int(time.time() * 1000) % 100000}"
    cmd = " ".join(shlex.quote(part) for part in argv) + " repl"
    subprocess.run(
        [
            "tmux",
            "new-session",
            "-d",
            "-s",
            session,
            "-c",
            cwd,
            "-x",
            str(args.cols),
            "-y",
            str(args.rows),
            cmd,
        ],
        check=True,
    )

    def capture():
        result = subprocess.run(
            ["tmux", "capture-pane", "-p", "-t", session],
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            return None
        return result.stdout

    def wait_for(needle, timeout):
        deadline = time.time() + timeout
        while time.time() < deadline:
            screen = capture()
            if screen is None:
                return False
            if needle in screen:
                return True
            time.sleep(0.2)
        return False

    def wait_quiet(idle, timeout):
        deadline = time.time() + timeout
        last = capture()
        quiet_since = time.time()
        while time.time() < deadline:
            time.sleep(0.25)
            now = capture()
            if now is None:
                return False
            if now != last:
                last = now
                quiet_since = time.time()
            elif time.time() - quiet_since >= idle:
                return True
        return False

    try:
        if not wait_for("Type / to browse", args.startup_timeout):
            last = capture() or "<session exited>"
            print("startup failed; last screen:\n" + last)
            return 1

        failures = 0
        for index, step in enumerate(args.steps, start=1):
            if step.startswith("@"):
                name = step[1:].lower()
                if name not in TMUX_KEYS:
                    print(f"unknown key: {name}")
                    failures += 1
                    continue
                subprocess.run(["tmux", "send-keys", "-t", session, TMUX_KEYS[name]], check=True)
            elif step.startswith("="):
                subprocess.run(["tmux", "send-keys", "-t", session, "-l", step[1:]], check=True)
            else:
                before = capture() or ""
                subprocess.run(["tmux", "send-keys", "-t", session, "-l", step], check=True)
                time.sleep(0.25)
                subprocess.run(["tmux", "send-keys", "-t", session, "C-m"], check=True)
                time.sleep(0.5)
                # If a slash-command autocomplete popup consumed the first Enter, press Enter once more.
                after = capture() or ""
                if step.startswith("/") and f"❯ {step}" in after and after.count("\n") == before.count("\n"):
                    subprocess.run(["tmux", "send-keys", "-t", session, "C-m"], check=True)
            wait_quiet(args.quiet, 30)
            screen = capture() or ""
            lines = [line.rstrip() for line in screen.splitlines()]
            path = os.path.join(args.outdir, f"{index:02d}-{slug(step)}.txt")
            with open(path, "w", encoding="utf-8") as handle:
                handle.write("\n".join(lines))
            non_empty = [line for line in lines if line.strip()]
            print(f"{path}: {len(non_empty)} non-empty lines")
            if not non_empty:
                failures += 1

        subprocess.run(["tmux", "send-keys", "-t", session, "Escape"], check=False)
        time.sleep(0.3)
        subprocess.run(["tmux", "send-keys", "-t", session, "-l", "/exit"], check=False)
        subprocess.run(["tmux", "send-keys", "-t", session, "C-m"], check=False)
        time.sleep(0.5)
        return 1 if failures else 0
    finally:
        subprocess.run(["tmux", "kill-session", "-t", session], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def main():
    parser = argparse.ArgumentParser(
        description="Drive dcl REPL in a real PTY (tmux on macOS/Linux, ConPTY on Windows)."
    )
    parser.add_argument("--bin", required=True, help="dcl executable to drive")
    parser.add_argument("--cwd", default=".", help="workspace passed to dcl")
    parser.add_argument("--data-dir", help="throwaway data directory")
    parser.add_argument("--config", help="config.json copied into the data directory")
    parser.add_argument(
        "--mock-provider",
        action="store_true",
        help="seed a valid mock providers.json + startup-prompts.json (no hand-crafted config.json needed)",
    )
    parser.add_argument("--outdir", required=True, help="where screen captures are written")
    parser.add_argument(
        "--steps",
        nargs="*",
        default=["/skills", "/plugins", "/tools"],
        help="steps: '/cmd' sends text+Enter, '=text' types literal text, '@Key' sends key (Enter/Esc/Space/Tab/Left/Right/Up/Down/Ctrl+U)",
    )
    parser.add_argument("--rows", type=int, default=42)
    parser.add_argument("--cols", type=int, default=150)
    parser.add_argument("--startup-timeout", type=float, default=40.0)
    parser.add_argument("--quiet", type=float, default=1.0)
    parser.add_argument("--no-seed-trust", action="store_true")
    args = parser.parse_args()

    cwd = os.path.abspath(args.cwd)
    os.makedirs(args.outdir, exist_ok=True)
    data_dir = args.data_dir
    temp_dir = None
    if (args.config or args.mock_provider) and not data_dir:
        temp_dir = tempfile.mkdtemp(prefix="dcl-pty-")
        data_dir = temp_dir
    try:
        if data_dir:
            os.makedirs(os.path.join(data_dir, "config"), exist_ok=True)
        if args.config and data_dir:
            shutil.copy(args.config, os.path.join(data_dir, "config", "config.json"))
        if args.mock_provider and data_dir and not args.config:
            seed_mock_providers(data_dir)
        if data_dir and (args.config or args.mock_provider) and not args.no_seed_trust:
            seed_trust(data_dir, cwd)

        argv = [args.bin]
        if data_dir:
            argv += ["--data-dir", data_dir]

        if os.name == "nt":
            return run_windows(args, argv, cwd)
        return run_tmux(args, argv, cwd)
    finally:
        if temp_dir:
            shutil.rmtree(temp_dir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
