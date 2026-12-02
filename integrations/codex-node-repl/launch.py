"""Opt-in dcl stdio preset for a locally installed Codex desktop runtime."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import NamedTuple


class Runtime(NamedTuple):
    repl: Path
    node: Path
    modules: Path
    codex: Path


def resource_roots(platform):
    if platform == "darwin":
        for parent in (Path("/Applications"), Path.home() / "Applications"):
            for app in ("ChatGPT.app", "Codex.app"):
                yield parent / app / "Contents/Resources"
        return
    if platform == "linux":
        # Ask the distro where its desktop package lives. A separately installed
        # `codex` CLI or a Windows executable visible from WSL is not a runtime.
        for command in (("/usr/bin/dpkg-query", "-L", "chatgpt"), ("/usr/bin/rpm", "-ql", "chatgpt"),
                        ("/usr/bin/pacman", "-Qlq", "chatgpt-bin")):
            if Path(command[0]).is_file():
                result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True,
                                        text=True, errors="replace", timeout=10)
                if result.returncode == 0:
                    for entry in result.stdout.splitlines():
                        if entry.endswith("/resources/app.asar"):
                            yield Path(entry).parent
        return
    if platform != "win32":
        raise ValueError(f"Unsupported platform: {platform}.")
    # WindowsApps need not be listable; config.toml can point at a removed version.
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    query = (
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); "
        "Get-AppxPackage -Name OpenAI.Codex | "
        "Where-Object PackageFamilyName -eq 'OpenAI.Codex_2p2nqsd0c76g0' | "
        "Sort-Object { [version]$_.Version } -Descending | Select-Object -ExpandProperty InstallLocation"
    )
    result = subprocess.run([str(shell), "-NoProfile", "-NonInteractive", "-Command", query],
                            stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8-sig",
                            errors="replace", check=True, timeout=10)
    for location in result.stdout.splitlines():
        yield Path(location.strip()) / "app/resources"


def runtime(platform):
    windows = platform == "win32"
    suffix = ".exe" if windows else ""
    for root in resource_roots(platform):
        if not root.is_absolute():
            continue
        cua = root / "cua_node"
        bin_dir = cua / "bin"
        cli_paths = [root / ("codex" + suffix)]
        if platform == "darwin":
            cli_paths.insert(0, root / "codex-cli/CodexCLI.app/Contents/MacOS/codex")
        for cli in cli_paths:
            rt = Runtime(bin_dir / ("node_repl" + suffix), bin_dir / ("node" + suffix),
                         (bin_dir if windows else cua / "lib") / "node_modules", cli)
            if rt.modules.is_dir() and all(p.is_file() and os.access(p, os.X_OK) for p in (rt.repl, rt.node, cli)):
                return rt
    raise ValueError(f"No installed {platform} desktop package with an executable node_repl, bundled Node, "
                     "module directory and Codex CLI found. The standalone CLI is not enough.")


def codex_home():
    return Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex").resolve()


def reference_exists(path):
    try:
        return path.is_file()
    except PermissionError:
        return False


def plugin_files(home, plugin, files):
    parent = home / "plugins/cache/openai-bundled" / plugin
    try:
        versions = [p for p in parent.iterdir() if re.fullmatch(r"[0-9]+(?:\.[0-9]+)*", p.name)]
    except (FileNotFoundError, NotADirectoryError, PermissionError):
        return None
    for p in sorted(versions, key=lambda p: tuple(map(int, p.name.split("."))), reverse=True):
        if all(reference_exists(p / f) for f in files):
            return {f: str(p / f) for f in files}
    return None


def server_env(rt, with_sky):
    if with_sky and not (rt.modules / "@oai/sky/package.json").is_file():
        raise ValueError("This Codex package does not contain @oai/sky.")
    # Preserve the platform's profile/temp paths, not credentials, Node preloads,
    # display access or trusted services/pipes inherited from another host.
    windows = {"SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "PATH", "PATHEXT", "TEMP", "TMP",
               "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "PROGRAMFILES", "PROGRAMFILES(X86)",
               "PROGRAMW6432", "USERNAME", "USERDOMAIN", "HOMEDRIVE", "HOMEPATH", "CODEX_WINDOWS_REGISTERED_CORE"}
    unix = {"HOME", "USER", "LOGNAME", "TMPDIR", "PATH", "LANG", "LC_ALL", "LC_CTYPE", "DEEPSEEK_CODE_MCP_INSTANCE"}
    keep = windows if sys.platform == "win32" else unix
    env = {k: v for k, v in os.environ.items() if k in keep}
    if sys.platform == "win32":
        env["NODE_REPL_UNTRUSTED_ENV_ALLOWLIST"] = "CODEX_WINDOWS_REGISTERED_CORE"
    return {**env, "CODEX_HOME": str(codex_home()), "CODEX_CLI_PATH": str(rt.codex),
            "NODE_REPL_NODE_PATH": str(rt.node), "NODE_REPL_NODE_MODULE_DIRS": str(rt.modules),
            "NODE_REPL_TRUSTED_CODE_PATHS": str(rt.modules),
            "NODE_REPL_TRUSTED_SERVICES": json.dumps({"sky": "@oai/sky/service"} if with_sky else {})}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name, help_text in [("config", "print a dcl mcpServers fragment; write nothing"),
                            ("serve", "run the MCP server on inherited stdin/stdout")]:
        commands.add_parser(name, help=help_text).add_argument(
            "--with-sky", action="store_true", help="probe the bundled Sky service on macOS or Windows")
    commands.add_parser("paths", help="locate the current runtime and optional local plugin references")
    args = parser.parse_args()
    if getattr(args, "with_sky", False) and sys.platform == "linux":
        raise ValueError("Computer Use is not supported in the Linux desktop preview; omit --with-sky for JS.")
    rt = runtime(sys.platform)
    if args.command == "paths":
        home = codex_home()
        api = {"win32": "sky-window2-api.md", "darwin": "sky-window-api.md"}.get(sys.platform)
        api_doc = rt.modules / "@oai/sky/docs" / api if api else None
        info = {"node_repl": str(rt.repl), "sky_api": str(api_doc) if api_doc and reference_exists(api_doc) else None,
                "computer-use": plugin_files(home, "computer-use", ("docs/guidance.md", "docs/api.md", "docs/confirmations.md")),
                "browser": plugin_files(home, "browser", ("scripts/browser-client.mjs", "scripts/browser-service.mjs"))}
    else:
        env = server_env(rt, args.with_sky)
        if args.command == "serve":
            # No shell, stdout banner, protocol translation or detached helper.
            if sys.platform != "win32":
                os.execve(rt.repl, [str(rt.repl)], env)  # keep dcl's PID and stdio ownership
            return subprocess.run([str(rt.repl)], env=env).returncode
        server_args = ["-I", str(Path(__file__).resolve()), "serve"]
        if args.with_sky:
            server_args.append("--with-sky")
        info = {"mcpServers": {"node_repl": {"command": sys.executable, "args": server_args}}}
    print(json.dumps(info, indent=2))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"codex-node-repl: {error}")
