#!/usr/bin/env python3
"""L9 层契约静态门禁。

检查项：
1. quest-engine 生产依赖不得出现 parliament / chimera-cli / chimera-tui；
2. L10（chimera-cli / nexus-app-server）生产源码不得重新引入 parliament 或合成
   ParentSelected/VariantApproved；
3. L10 生产源码不得构造 quest-engine 的 growth 组件（SearchTreeManager/
   LongTaskMap/LongTermCreditAssigner）；
4. L9 生产依赖不得新增 L9→L8 边（既有允许边：chimera-mas→parliament、
   efficiency-monitor→decb-governor）；
5. quest-engine 保留终态事件位图状态机（TerminalEmissionState）且终态契约测试存在；
6. nexus-hook 必须存在 policy 模块（HookPolicy 端口）；
7. L10 运行时所有权（R3-W1）：chimera-cli 命令层生产源码不得直接构造 QuestRuntime
   （须经 `AppContext::ensure_quest_runtime`）；组合根 `composition.rs` 中
   `QuestRuntime::start*` 只允许出现一次（`ensure_quest_runtime` 内），且不得调用
   `QuestBackend::with_engine_and_ports(`（该构造器仅限独立宿主）。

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
L9_CRATES = (
    "quest-engine",
    "gea-activator",
    "efficiency-monitor",
    "chimera-mas",
    "mas-sched",
    "nexus-hook",
)
L8_CRATES = ("parliament", "decb-governor")
ALLOWED_L9_TO_L8 = {
    "chimera-mas": {"parliament"},
    "efficiency-monitor": {"decb-governor"},
}
GROWTH_CTOR_RE = re.compile(
    r"\b(?:SearchTreeManager|LongTaskMap|LongTermCreditAssigner)::"
    r"(?:new|default|from_bytes|from_bytes_with)\b"
)


def _read(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def _production_text(path: Path) -> str:
    """去掉文件尾部 `#[cfg(test)]` 段，仅保留生产源码面。"""
    text = _read(path)
    marker = text.find("#[cfg(test)]")
    return text if marker < 0 else text[:marker]


def _strip_line_comments(text: str) -> str:
    """剥除行注释（`//` 起）后的代码面 —— R3-W1 守卫只扫真实代码，不扫注释文本。"""
    return "\n".join(line.split("//", 1)[0] for line in text.splitlines())


def _dependencies(text: str) -> list[str]:
    if "[dependencies]" not in text:
        return []
    section = text.split("[dependencies]", 1)[1]
    if "[dev-dependencies]" in section:
        section = section.split("[dev-dependencies]", 1)[0]
    return re.findall(r"(?m)^\s*([A-Za-z0-9_-]+)\s*=", section)


def check_repo(root: Path) -> list[str]:
    violations: list[str] = []

    cargo = root / "crates/quest-engine/Cargo.toml"
    if not cargo.exists():
        violations.append("missing crates/quest-engine/Cargo.toml")
    else:
        deps = _dependencies(_read(cargo))
        for dep in FORBIDDEN_CARGO:
            if dep in deps:
                violations.append(f"quest-engine production dependency forbidden: {dep}")

    # 2/3. L10 生产源码面检查
    l10_roots = [
        root / "crates/chimera-cli/src",
        root / "crates/nexus-app-server/src",
    ]
    for src_root in l10_roots:
        if not src_root.exists():
            continue
        for path in sorted(src_root.rglob("*.rs")):
            text = _production_text(path)
            rel = path.relative_to(root).as_posix()
            if rel == "crates/chimera-cli/src/quest_loop.rs" and "parliament::" in text:
                violations.append(f"{rel} imports parliament")
            for event in FORBIDDEN_CLI_EVENTS:
                if event in text:
                    violations.append(f"{rel} synthesizes {event}")
            if GROWTH_CTOR_RE.search(text):
                violations.append(f"{rel} constructs L9 growth component")

    # 4. L9→L8 新增生产边冻结（仅检查盘上存在的 crate manifest）
    for crate in L9_CRATES:
        manifest = root / "crates" / crate / "Cargo.toml"
        if not manifest.exists():
            continue
        deps = set(_dependencies(_read(manifest)))
        for l8 in L8_CRATES:
            if l8 in deps and l8 not in ALLOWED_L9_TO_L8.get(crate, set()):
                violations.append(f"{crate} adds forbidden L9->L8 production edge: {l8}")

    # 5. 终态事件位图状态机与契约测试存在性
    state = root / "crates/quest-engine/src/state.rs"
    if not state.exists() or "TerminalEmissionState" not in _read(state):
        violations.append("quest-engine state kernel missing TerminalEmissionState")
    terminal_test = root / "crates/quest-engine/tests/terminal_contract.rs"
    if not terminal_test.exists() or "QuestCompleted" not in _read(terminal_test):
        violations.append("quest-engine terminal contract test missing")

    # 6. Hook 策略模块
    policy = root / "crates/nexus-hook/src/policy.rs"
    if not policy.exists() or "HookPolicy" not in _read(policy):
        violations.append("nexus-hook policy module missing HookPolicy")

    # 7. L10 运行时所有权（R3-W1）
    commands_dir = root / "crates/chimera-cli/src/commands"
    if commands_dir.exists():
        for path in sorted(commands_dir.rglob("*.rs")):
            text = _strip_line_comments(_production_text(path))
            rel = path.relative_to(root).as_posix()
            if "QuestRuntime::start" in text:
                violations.append(
                    f"{rel} constructs QuestRuntime directly "
                    "(use AppContext::ensure_quest_runtime)"
                )
    comp = root / "crates/chimera-cli/src/composition.rs"
    if not comp.exists():
        violations.append("missing crates/chimera-cli/src/composition.rs")
    else:
        comp_text = _strip_line_comments(_production_text(comp))
        if "ensure_quest_runtime" not in comp_text:
            violations.append("composition root missing AppContext::ensure_quest_runtime")
        if comp_text.count("QuestRuntime::start") > 1:
            violations.append(
                "composition root starts QuestRuntime outside ensure_quest_runtime"
            )
        if "with_engine_and_ports(" in comp_text:
            violations.append("composition root uses QuestBackend::with_engine_and_ports")

    return violations


def _write(root: Path, rel: str, content: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def selftest() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        _write(root, "crates/quest-engine/Cargo.toml", '[dependencies]\nnexus-contracts = "1"\n')
        _write(root, "crates/quest-engine/src/state.rs", "pub struct TerminalEmissionState;\n")
        _write(
            root,
            "crates/quest-engine/src/runtime.rs",
            "pub fn run() {}\n",
        )
        _write(
            root,
            "crates/quest-engine/tests/terminal_contract.rs",
            "fn t() { let _ = NexusEvent::QuestCompleted; }\n",
        )
        _write(
            root,
            "crates/chimera-cli/src/quest_loop.rs",
            "pub use quest_engine::runtime::spawn_quest_lifecycle_bridge;\n",
        )
        _write(root, "crates/chimera-cli/src/l9_adapters.rs", "pub fn adapt() {}\n")
        _write(root, "crates/nexus-hook/src/policy.rs", "pub struct HookPolicy;\n")
        _write(
            root,
            "crates/chimera-cli/src/composition.rs",
            "pub fn ensure_quest_runtime() { let _ = QuestRuntime::start_with_ports(); }\n",
        )
        _write(
            root,
            "crates/chimera-mas/Cargo.toml",
            '[dependencies]\nparliament = "1"\n',
        )
        if check_repo(root):
            print("selftest failed: clean fixture reported violations")
            print("\n".join(check_repo(root)))
            return 1

        # 反例 1：quest-engine 禁止依赖
        _write(
            root,
            "crates/quest-engine/Cargo.toml",
            '[dependencies]\nparliament = "1"\n',
        )
        # 反例 2：L10 合成事件 + 构造 growth 组件
        _write(
            root,
            "crates/chimera-cli/src/quest_loop.rs",
            "use parliament::x;\nlet _ = NexusEvent::VariantApproved;\n"
            "let _ = SearchTreeManager::new();\n",
        )
        # 反例 3：新增 L9→L8 边
        _write(
            root,
            "crates/chimera-mas/Cargo.toml",
            '[dependencies]\nparliament = "1"\ndecb-governor = "1"\n',
        )
        # 反例 4：终态状态机/测试缺失
        _write(root, "crates/quest-engine/src/state.rs", "pub struct Other;\n")
        _write(root, "crates/quest-engine/tests/terminal_contract.rs", "fn t() {}\n")
        # 反例 5：运行时所有权回归（命令层直启 + 组合根额外直启/旧构造器）
        _write(
            root,
            "crates/chimera-cli/src/commands/run.rs",
            "let _ = QuestRuntime::start_with_ports(bus, engine, cfg, ports);\n",
        )
        _write(
            root,
            "crates/chimera-cli/src/composition.rs",
            "pub fn ensure_quest_runtime() { let _ = QuestRuntime::start(); }\n"
            "let _ = QuestRuntime::start_with_ports(bus, engine, cfg, ports);\n"
            "let _ = QuestBackend::with_engine_and_ports(engine, bus, ports);\n",
        )
        violations = check_repo(root)
        expected_markers = (
            "quest-engine production dependency forbidden: parliament",
            "synthesizes NexusEvent::VariantApproved",
            "constructs L9 growth component",
            "forbidden L9->L8 production edge: decb-governor",
            "missing TerminalEmissionState",
            "terminal contract test missing",
            "constructs QuestRuntime directly (use AppContext::ensure_quest_runtime)",
            "composition root starts QuestRuntime outside ensure_quest_runtime",
            "composition root uses QuestBackend::with_engine_and_ports",
        )
        joined = "\n".join(violations)
        missing = [marker for marker in expected_markers if marker not in joined]
        if missing:
            print("selftest failed: bad fixture markers not detected: " + ", ".join(missing))
            print(joined)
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
