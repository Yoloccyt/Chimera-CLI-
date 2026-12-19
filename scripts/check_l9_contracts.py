#!/usr/bin/env python3
"""L9 层契约静态门禁。

检查项：
1. quest-engine 生产依赖不得出现 parliament / chimera-cli / chimera-tui；
2. L10 quest_loop 兼容模块不得重新引入 parliament 或合成 ParentSelected/VariantApproved；
3. quest-engine runtime 不得直接依赖 parliament；
4. nexus-hook 必须存在 policy 模块（HookPolicy 端口）。

用法：py -3 scripts/check_l9_contracts.py [--selftest]
"""

from __future__ import annotations

import argparse
import re
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

FORBIDDEN_CARGO = ("parliament", "chimera-cli", "chimera-tui")
FORBIDDEN_CLI_EVENTS = (
    "NexusEvent::ParentSelected",
    "NexusEvent::VariantApproved",
)


def _read(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def check_repo(root: Path) -> list[str]:
    violations: list[str] = []

    cargo = root / "crates/quest-engine/Cargo.toml"
    if not cargo.exists():
        violations.append("missing crates/quest-engine/Cargo.toml")
    else:
        text = _read(cargo)
        deps = text.split("[dependencies]", 1)[1].split("[dev-dependencies]", 1)[0]
        for dep in FORBIDDEN_CARGO:
            if re.search(rf"(?m)^\s*{re.escape(dep)}\s*=", deps):
                violations.append(f"quest-engine production dependency forbidden: {dep}")

    cli_loop = root / "crates/chimera-cli/src/quest_loop.rs"
    if cli_loop.exists():
        text = _read(cli_loop)
        if "parliament::" in text:
            violations.append("chimera-cli/quest_loop.rs imports parliament")
        for event in FORBIDDEN_CLI_EVENTS:
            if event in text:
                violations.append(f"chimera-cli/quest_loop.rs synthesizes {event}")

    runtime = root / "crates/quest-engine/src/runtime.rs"
    if runtime.exists() and "parliament::" in _read(runtime):
        violations.append("quest-engine/runtime.rs imports parliament")

    policy = root / "crates/nexus-hook/src/policy.rs"
    if not policy.exists() or "HookPolicy" not in _read(policy):
        violations.append("nexus-hook policy module missing HookPolicy")

    return violations


def selftest() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "crates/quest-engine/src").mkdir(parents=True)
        (root / "crates/chimera-cli/src").mkdir(parents=True)
        (root / "crates/nexus-hook/src").mkdir(parents=True)
        (root / "crates/quest-engine/Cargo.toml").write_text(
            '[dependencies]\nnexus-contracts = "1"\n', encoding="utf-8"
        )
        (root / "crates/quest-engine/src/runtime.rs").write_text(
            "pub fn run() {}\n", encoding="utf-8"
        )
        (root / "crates/chimera-cli/src/quest_loop.rs").write_text(
            "pub use quest_engine::runtime::spawn_quest_lifecycle_bridge;\n",
            encoding="utf-8",
        )
        (root / "crates/nexus-hook/src/policy.rs").write_text(
            "pub struct HookPolicy;\n", encoding="utf-8"
        )
        if check_repo(root):
            print("selftest failed: clean fixture reported violations")
            return 1

        (root / "crates/quest-engine/Cargo.toml").write_text(
            '[dependencies]\nparliament = "1"\n', encoding="utf-8"
        )
        (root / "crates/chimera-cli/src/quest_loop.rs").write_text(
            "use parliament::x;\nlet _ = NexusEvent::VariantApproved;\n", encoding="utf-8"
        )
        if len(check_repo(root)) < 3:
            print("selftest failed: bad fixture not detected")
            return 1
    print("selftest passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()
    if args.selftest:
        return selftest()

    violations = check_repo(ROOT)
    if violations:
        for violation in violations:
            print(f"[FAIL] {violation}")
        return 1
    print("[OK] L9 contract checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
