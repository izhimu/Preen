#!/usr/bin/env python3
"""Headless Xvfb desktop smoke & screenshot verification harness for Preen.

Seeds an isolated sandbox via `PREEN_HOME_DIR` / `PREEN_CONFIG_DIR` / `PREEN_DATA_DIR`
with realistic mock detected AI clients (Claude Code, Codex CLI, Cursor, Antigravity,
VS Code Copilot), universal `~/.agents/skills`, sample `SKILL.md` packages, and MCP
configs. Launches `preen` under X11/Xvfb with emulated GPU rendering, checks single-
instance relaunch convergence, drives views & modals via keyboard shortcuts, captures
PNG screenshots via ImageMagick `import`, and exits cleanly with `Ctrl+Q`.

Usage:
    python3 Preen/tests/desktop_smoke.py Preen/target/debug/preen --out-dir /tmp/preen-shots
    xvfb-run -a -s "-screen 0 1280x840x24" python3 Preen/tests/desktop_smoke.py Preen/target/debug/preen --no-xvfb
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time


PNG_MAGIC = b"\x89PNG\r\n\x1a\n"


def check_required_tools(need_xvfb: bool, capture_screenshots: bool) -> None:
    required = ["xdotool"]
    if need_xvfb:
        required.append("xvfb-run")
    if capture_screenshots:
        required.append("import")
    missing = [tool for tool in required if shutil.which(tool) is None]
    if missing:
        raise SystemExit(
            f"Missing required system tools for desktop smoke test: {', '.join(missing)}"
        )


def wait_for(predicate, timeout: float, description: str):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = predicate()
        if result:
            return result
        time.sleep(0.15)
    raise AssertionError(f"Timeout ({timeout:.1f}s) waiting for: {description}")


def write_text(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def seed_sandbox(root: Path, locale: str = "zh-CN") -> dict[str, Path]:
    """Populate a realistic isolated user home with detected agents, skills, and MCPs."""
    home = root / "home"
    config_dir = home / ".config" / "preen"
    data_dir = home / ".local" / "share" / "preen"
    runtime_dir = root / "runtime"

    for directory in (home, config_dir, data_dir / "skills", data_dir / "backups"):
        directory.mkdir(parents=True, exist_ok=True)
    runtime_dir.mkdir(mode=0o700, parents=True, exist_ok=True)

    # 1. Claude Code (~/.claude.json + ~/.claude/skills/code-review)
    write_text(
        home / ".claude.json",
        json.dumps(
            {
                "theme": "dark",
                "numStartups": 12,
                "mcpServers": {
                    "context7": {
                        "type": "stdio",
                        "command": "npx",
                        "args": ["-y", "@upstash/context7-mcp"],
                    },
                    "filesystem-ext": {
                        "type": "stdio",
                        "command": "npx",
                        "args": ["-y", "@modelcontextprotocol/server-filesystem", str(home)],
                    },
                },
            },
            indent=2,
        )
        + "\n",
    )
    write_text(
        home / ".claude" / "skills" / "code-review" / "SKILL.md",
        "---\n"
        "name: code-review\n"
        "description: Thorough pull-request review checklist for Rust and TypeScript\n"
        "tags: [review, quality]\n"
        "---\n\n"
        "# Code Review\n\n"
        "Inspect correctness, error handling, security boundaries, and test coverage.\n",
    )

    # 2. Codex CLI (~/.codex/config.toml + ~/.codex/skills/)
    write_text(
        home / ".codex" / "config.toml",
        "# Handwritten user comment preserved by Preen\n"
        'model = "gpt-5"\n\n'
        "[mcp_servers.github-readonly]\n"
        'command = "npx"\n'
        'args = ["-y", "@modelcontextprotocol/server-github"]\n',
    )
    (home / ".codex" / "skills").mkdir(parents=True, exist_ok=True)

    # 3. Cursor (~/.cursor/mcp.json + ~/.cursor/skills/)
    write_text(
        home / ".cursor" / "mcp.json",
        json.dumps(
            {
                "mcpServers": {
                    "context7": {
                        "type": "stdio",
                        "command": "npx",
                        "args": ["-y", "@upstash/context7-mcp"],
                    },
                    "postgres-dev": {
                        "type": "stdio",
                        "command": "npx",
                        "args": [
                            "-y",
                            "@modelcontextprotocol/server-postgres",
                            "postgresql://localhost/dev",
                        ],
                    },
                }
            },
            indent=2,
        )
        + "\n",
    )
    (home / ".cursor" / "skills").mkdir(parents=True, exist_ok=True)

    # 4. Antigravity (~/.gemini/antigravity/mcp_config.json + skills/)
    write_text(
        home / ".gemini" / "antigravity" / "mcp_config.json",
        json.dumps({"mcpServers": {}}, indent=2) + "\n",
    )
    write_text(
        home / ".gemini" / "antigravity" / "skills" / "ui-ergonomics" / "SKILL.md",
        "---\n"
        "name: ui-ergonomics\n"
        "description: Ergonomic desktop interaction & contrast audit rules\n"
        "---\n\n"
        "# UI Ergonomics\n\n"
        "Keep L1/L2/L3 visual hierarchy crisp and maintain WCAG contrast.\n",
    )

    # 5. VS Code Copilot (~/.config/Code/User/mcp.json)
    write_text(
        home / ".config" / "Code" / "User" / "mcp.json",
        json.dumps({"servers": {}}, indent=2) + "\n",
    )

    # 6. Universal standard skills dir (~/.agents/skills/rust-gpui-craft)
    universal_skill = home / ".agents" / "skills" / "rust-gpui-craft"
    write_text(
        universal_skill / "SKILL.md",
        "---\n"
        "name: rust-gpui-craft\n"
        "description: Native GPUI + perch-ui layout, motion, and accessibility guide\n"
        "tags: [rust, gpui, ui]\n"
        "license: MIT\n"
        "---\n\n"
        "# Rust GPUI Craft\n\n"
        "Build zero-jank native desktop views with monotonic surface luminance.\n",
    )
    write_text(universal_skill / "scripts" / "check.sh", "#!/bin/sh\necho ok\n")
    write_text(universal_skill / "references" / "guide.md", "# Reference Notes\n")

    # 7. Pre-seeded Preen managed store skill + preen.toml + state.json
    managed_skill = data_dir / "skills" / "preen-demo-skill"
    write_text(
        managed_skill / "SKILL.md",
        "---\n"
        "name: preen-demo-skill\n"
        "description: Managed demo skill mounted across detected AI clients\n"
        "tags: [demo, workflow]\n"
        "---\n\n"
        "# Preen Demo Skill\n\n"
        "Demonstrates managed symlink mounts, preview expansion, and client switches.\n",
    )
    claude_mount = home / ".claude" / "skills" / "preen-demo-skill"
    claude_mount.parent.mkdir(parents=True, exist_ok=True)
    claude_mount.symlink_to(managed_skill)

    write_text(
        config_dir / "preen.toml",
        "version = 1\n\n"
        "[settings]\n"
        'mount_policy = "symlinkpreferred"\n'
        "backup_retention = 10\n\n"
        "[skills.preen-demo-skill]\n"
        'source = { kind = "local", path = "skills/preen-demo-skill" }\n'
        'agents = ["claude-code"]\n'
        'tags = ["demo", "workflow"]\n'
        'description = "Managed demo skill mounted across detected AI clients"\n\n'
        "[mcp_servers.context7]\n"
        'transport = "stdio"\n'
        'command = "npx"\n'
        'args = ["-y", "@upstash/context7-mcp"]\n'
        'agents = ["claude-code", "cursor"]\n',
    )
    write_text(
        data_dir / "state.json",
        json.dumps(
            {
                "version": 1,
                "managed_skills": {"claude-code": ["preen-demo-skill"]},
                "managed_mcps": {
                    "claude-code": ["context7"],
                    "cursor": ["context7"],
                },
            },
            indent=2,
        )
        + "\n",
    )
    write_text(
        config_dir / "ui.toml",
        f'locale = "{locale}"\n'
        'theme = "preen-dark"\n'
        "window_blur = false\n"
        "reduce_motion = true\n",
    )

    return {
        "home": home,
        "config_dir": config_dir,
        "data_dir": data_dir,
        "runtime_dir": runtime_dir,
    }


def find_preen_windows(env: dict[str, str]) -> list[str]:
    result = subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--name", "^Preen$"],
        capture_output=True,
        text=True,
        env=env,
    )
    return [line.strip() for line in result.stdout.splitlines() if line.strip()]


def send_keys(wid: str, key_spec: str, env: dict[str, str], settle_secs: float = 0.45) -> None:
    subprocess.run(
        ["xdotool", "windowactivate", "--sync", wid],
        check=False,
        capture_output=True,
        env=env,
    )
    subprocess.run(
        ["xdotool", "key", "--window", wid, "--clearmodifiers", key_spec],
        check=True,
        env=env,
    )
    time.sleep(settle_secs)


def verify_and_read_png_size(path: Path) -> tuple[int, int]:
    data = path.read_bytes()
    if len(data) < 24 or not data.startswith(PNG_MAGIC):
        raise AssertionError(f"Captured file is not a valid PNG: {path}")
    width, height = struct.unpack(">II", data[16:24])
    if width < 200 or height < 200:
        raise AssertionError(f"Captured PNG dimensions suspiciously small ({width}x{height}): {path}")
    return width, height


def capture_window(wid: str, out_path: Path, env: dict[str, str]) -> tuple[int, int]:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["import", "-window", wid, str(out_path)],
        check=True,
        env=env,
    )
    return verify_and_read_png_size(out_path)


def run_smoke(args: argparse.Namespace) -> dict[str, object]:
    binary = Path(args.binary).resolve(strict=True)
    out_dir = Path(args.out_dir).resolve() if args.out_dir else None
    if out_dir is not None:
        out_dir.mkdir(parents=True, exist_ok=True)

    capture_enabled = out_dir is not None and not args.no_screenshots

    sandbox_ctx = (
        contextlib.nullcontext(Path(tempfile.mkdtemp(prefix="preen-smoke-")))
        if args.keep_sandbox
        else tempfile.TemporaryDirectory(prefix="preen-smoke-")
    )

    with sandbox_ctx as raw_tmp, contextlib.ExitStack() as cleanup:
        root = Path(raw_tmp)
        paths = seed_sandbox(root, locale=args.locale)
        env = dict(os.environ)
        env.pop("WAYLAND_DISPLAY", None)
        env.update(
            {
                "HOME": str(paths["home"]),
                "PREEN_HOME_DIR": str(paths["home"]),
                "PREEN_CONFIG_DIR": str(paths["config_dir"]),
                "PREEN_DATA_DIR": str(paths["data_dir"]),
                "XDG_CONFIG_HOME": str(paths["home"] / ".config"),
                "XDG_DATA_HOME": str(paths["home"] / ".local" / "share"),
                "XDG_RUNTIME_DIR": str(paths["runtime_dir"]),
                "XDG_SESSION_TYPE": "x11",
                "ZED_ALLOW_EMULATED_GPU": "1",
                "PREEN_WINDOW_BLUR": "0",
                "PERCH_REDUCE_MOTION": "1",
            }
        )

        stdout_log = root / "preen.stdout.log"
        stderr_log = root / "preen.stderr.log"
        out_fh = cleanup.enter_context(stdout_log.open("wb"))
        err_fh = cleanup.enter_context(stderr_log.open("wb"))

        proc = subprocess.Popen(
            [str(binary)],
            cwd=root,
            env=env,
            stdout=out_fh,
            stderr=err_fh,
        )

        def ensure_terminated() -> None:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)

        cleanup.callback(ensure_terminated)

        def check_main_window():
            if proc.poll() is not None:
                err_tail = stderr_log.read_text(encoding="utf-8", errors="replace")[-1200:]
                raise AssertionError(
                    f"Preen exited prematurely with code {proc.returncode}.\nstderr:\n{err_tail}"
                )
            wins = find_preen_windows(env)
            return wins[0] if wins else None

        wid = wait_for(check_main_window, args.timeout, "Preen main window to become visible")
        time.sleep(0.7)
        assert proc.poll() is None, f"Preen crashed shortly after opening (code {proc.returncode})"

        # Single-instance check: re-launching `preen` must wake existing instance & exit 0
        second = subprocess.Popen(
            [str(binary)],
            cwd=root,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            _, second_err = second.communicate(timeout=8)
        except subprocess.TimeoutExpired:
            second.kill()
            second.wait(timeout=3)
            raise AssertionError("Second `preen` launch did not exit cleanly (single-instance check failed)")
        assert second.returncode == 0, f"Second `preen` launch returned {second.returncode}: {second_err}"
        time.sleep(0.35)
        wins_after = find_preen_windows(env)
        assert len(wins_after) == 1, f"Expected 1 visible Preen window, found {len(wins_after)}: {wins_after}"
        wid = wins_after[0]

        shots: list[dict[str, object]] = []

        def snap(name: str) -> None:
            if not capture_enabled or out_dir is None:
                return
            png_path = out_dir / f"{name}.png"
            w, h = capture_window(wid, png_path, env)
            shots.append({"name": name, "path": str(png_path), "width": w, "height": h})

        # Move cursor to a neutral corner so hover styling doesn't randomly highlight a middle row
        subprocess.run(["xdotool", "mousemove", "--window", wid, "8", "8"], check=False, env=env)
        subprocess.run(["xdotool", "windowactivate", "--sync", wid], check=False, env=env)
        time.sleep(0.35)
        snap("01-overview-dark")

        send_keys(wid, "ctrl+2", env)
        snap("02-skills-dark")

        # Click second row (external unmanaged skill `code-review`) to verify external detail layout
        subprocess.run(
            ["xdotool", "mousemove", "--window", wid, "320", "290", "click", "1"],
            check=False,
            env=env,
        )
        subprocess.run(["xdotool", "mousemove", "--window", wid, "8", "8"], check=False, env=env)
        time.sleep(0.35)
        snap("02b-external-skill-dark")

        send_keys(wid, "ctrl+3", env)
        snap("03-mcp-dark")

        send_keys(wid, "ctrl+k", env)
        snap("04-command-palette-dark")
        send_keys(wid, "Escape", env, settle_secs=0.3)

        send_keys(wid, "ctrl+shift+s", env)
        snap("05-sync-preview-dark")
        send_keys(wid, "Escape", env, settle_secs=0.3)

        # Open Settings Workbench (clicking the bottom-left gear reliably under Xvfb even without WM)
        subprocess.run(
            ["xdotool", "mousemove", "--window", wid, "180", "712", "click", "1"],
            check=False,
            env=env,
        )
        subprocess.run(["xdotool", "mousemove", "--window", wid, "8", "8"], check=False, env=env)
        time.sleep(0.55)
        snap("06-settings-dark")
        send_keys(wid, "Escape", env, settle_secs=0.3)

        send_keys(wid, "ctrl+1", env, settle_secs=0.25)
        send_keys(wid, "ctrl+d", env, settle_secs=0.5)
        snap("07-overview-light")

        send_keys(wid, "ctrl+2", env)
        snap("08-skills-light")

        send_keys(wid, "ctrl+3", env)
        snap("09-mcp-light")

        assert proc.poll() is None, f"Preen exited unexpectedly while driving UI (code {proc.returncode})"

        # Attempt clean Ctrl+Q exit
        send_keys(wid, "ctrl+q", env, settle_secs=0.4)
        ctrl_q_exited = False
        try:
            proc.wait(timeout=4)
            ctrl_q_exited = proc.returncode == 0
        except subprocess.TimeoutExpired:
            if args.strict_quit:
                raise AssertionError("Preen did not exit cleanly after Ctrl+Q (--strict-quit enabled)")
            ensure_terminated()

        return {
            "ok": True,
            "binary": str(binary),
            "window_id": wid,
            "single_instance_ok": True,
            "ctrl_q_clean_exit": ctrl_q_exited,
            "sandbox_kept": str(root) if args.keep_sandbox else None,
            "screenshots": shots,
        }


def parse_args(argv: list[str]) -> argparse.Namespace:
    default_bin = Path(__file__).resolve().parents[1] / "target" / "debug" / "preen"
    parser = argparse.ArgumentParser(
        description="Run headless Xvfb GUI smoke & screenshot verification for Preen."
    )
    parser.add_argument(
        "binary",
        nargs="?",
        default=str(default_bin),
        help="Path to the compiled `preen` desktop binary (default: Preen/target/debug/preen)",
    )
    parser.add_argument(
        "--out-dir",
        type=str,
        default=None,
        help="Directory to write captured PNG screenshots (omit to skip screenshot capture)",
    )
    parser.add_argument(
        "--no-screenshots",
        action="store_true",
        help="Skip ImageMagick screenshot capture even when --out-dir is passed",
    )
    parser.add_argument(
        "--no-xvfb",
        action="store_true",
        help="Run directly against current DISPLAY without auto-wrapping in xvfb-run",
    )
    parser.add_argument(
        "--strict-quit",
        action="store_true",
        help="Fail if Ctrl+Q does not exit Preen cleanly within 4 seconds",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=25.0,
        help="Seconds to wait for initial Preen window (default: 25)",
    )
    parser.add_argument(
        "--keep-sandbox",
        action="store_true",
        help="Keep temporary sandbox directory and logs after test completion",
    )
    parser.add_argument(
        "--locale",
        choices=["zh-CN", "en-US"],
        default="zh-CN",
        help="Seeded UI locale for the sandboxed smoke session (default: zh-CN)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON result summary",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    need_auto_xvfb = not args.no_xvfb
    capture_enabled = args.out_dir is not None and not args.no_screenshots
    check_required_tools(need_xvfb=need_auto_xvfb, capture_screenshots=capture_enabled)

    if need_auto_xvfb:
        cmd = [
            "xvfb-run",
            "-a",
            "-s",
            "-screen 0 1280x840x24",
            sys.executable,
            str(Path(__file__).resolve()),
            "--no-xvfb",
            *argv,
        ]
        child_env = dict(os.environ)
        child_env.pop("DISPLAY", None)
        child_env.pop("WAYLAND_DISPLAY", None)
        completed = subprocess.run(cmd, env=child_env)
        return completed.returncode

    summary = run_smoke(args)
    if args.json:
        print(json.dumps(summary, indent=2))
    else:
        shot_count = len(summary["screenshots"])
        print(
            f"OK: Preen desktop smoke passed (window={summary['window_id']}, "
            f"single_instance={summary['single_instance_ok']}, "
            f"ctrl_q_clean_exit={summary['ctrl_q_clean_exit']}, "
            f"screenshots={shot_count})"
        )
        for shot in summary["screenshots"]:
            print(f"  - {shot['name']}: {shot['path']} ({shot['width']}x{shot['height']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
