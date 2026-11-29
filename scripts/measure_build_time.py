#!/usr/bin/env python3
"""Measure a reproducible Cargo build/check wall-time baseline.

Default target is the A13 hot-path check:
    cargo check -p repo-wiki -p gsoe-evolution --all-targets

The JSON record always includes provenance and the child rc.  The process exit
code mirrors Cargo so this script is safe to use directly in CI or a terminal.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import time
from datetime import datetime, timezone

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_COMMAND = [
    "cargo",
    "check",
    "-p",
    "repo-wiki",
    "-p",
    "gsoe-evolution",
    "--all-targets",
]


def git(*args: str) -> str:
    try:
        proc = subprocess.run(
            ["git", *args],
            cwd=ROOT,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
    except OSError:
        return "unknown"
    return proc.stdout.strip() if proc.returncode == 0 else "unknown"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="write the JSON baseline to this path")
    parser.add_argument(
        "--command",
        nargs=argparse.REMAINDER,
        help="command to measure after --; defaults to the A13 cargo check",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    command = list(args.command) if args.command else list(DEFAULT_COMMAND)
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        print("error: empty command", file=sys.stderr)
        return 2

    started = datetime.now(timezone.utc).isoformat()
    start = time.perf_counter()
    try:
        proc = subprocess.run(command, cwd=ROOT, check=False)
        rc = proc.returncode
    except OSError as exc:
        print(f"error: failed to execute {command[0]!r}: {exc}", file=sys.stderr)
        rc = 127
    wall_seconds = time.perf_counter() - start

    dirty = git("status", "--porcelain")
    record = {
        "started_at_utc": started,
        "finished_at_utc": datetime.now(timezone.utc).isoformat(),
        "root": str(ROOT),
        "commit": git("rev-parse", "HEAD"),
        "dirty": "unknown" if dirty == "unknown" else bool(dirty),
        "command": command,
        "command_display": shlex.join(command),
        "wall_seconds": round(wall_seconds, 6),
        "rc": rc,
        "python": sys.version.split()[0],
        "platform": sys.platform,
        "cpu_count": os.cpu_count(),
    }
    payload = json.dumps(record, ensure_ascii=False, indent=2) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(payload, encoding="utf-8")
        print(f"baseline: {args.output}")
    else:
        print(payload, end="")
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
