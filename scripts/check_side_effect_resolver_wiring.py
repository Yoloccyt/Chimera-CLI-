#!/usr/bin/env python3
"""check_side_effect_resolver_wiring.py — 副作用真值源三消费面接线机械校验
（W7 / ADR-325 D4；上轮 G-NEW2 登记的落地）。

锁定契约：副作用判定的**单一真值源** = L0 `spec/tool_effects.rs` 的
`resolve_effect` / `resolve_effect_with_descriptor`——三个消费面必须全部经
resolver，任何消费面私设本地优先序（或退回 descriptor-only 旧表）即红
（W3b 病灶形态：LLM 面断链导致用户 declared 声明静默失效）。

三消费面：
1. PlanRunner `effective_side_effect`（计划面，三级序）；
2. LLM `resolve_llm_side_effect`（LLM 面，四级序 + 双格式归一查找）；
3. streaming `resolve`（流式面，三级真值序：注入 capability → 前缀启发 → 保守）。

退出码：0 = 三面全经 resolver 且无绕过形态；1 = 任一红。
"""
from __future__ import annotations

import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

CHECKS = [
    # (文件相对路径, 必含文本, 断言说明)
    (
        "crates/nexus-contracts/src/spec/tool_effects.rs",
        "pub fn resolve_effect(",
        "L0 真值源本体：resolve_effect 三级序",
    ),
    (
        "crates/nexus-contracts/src/spec/tool_effects.rs",
        "pub fn resolve_effect_with_descriptor(",
        "L0 真值源本体：resolve_effect_with_descriptor 四级序",
    ),
    (
        "crates/gqep-executor/src/toolplan_runner.rs",
        "resolve_effect(\n        node.side_effect,",
        "计划面消费：effective_side_effect 经 L0 resolve_effect",
    ),
    (
        "crates/chimera-cli/src/llm/tool_loop.rs",
        "resolve_effect_with_descriptor(None, declared_effect, from_registry)",
        "LLM 面消费：Mcp 形态走四级序（源 3 配置 > 源 4 hints）",
    ),
    (
        "crates/chimera-cli/src/llm/tool_loop.rs",
        "resolve_effect_with_descriptor(from_registry, declared_effect, None)",
        "LLM 面消费：Plain 形态 capability 直通（descriptor 源不双计）",
    ),
    (
        "crates/chimera-cli/src/llm/tool_loop.rs",
        "fn build_batch_plan(",
        "LLM 批载体：BatchPlan 构造经同一判定（W-U2 接通）",
    ),
    (
        "crates/gqep-executor/src/streaming_dispatch.rs",
        "pub fn with_side_effect_resolver",
        "流式面：capability 注入真值源在位（W-S 上移）",
    ),
    (
        "crates/gqep-executor/src/streaming_dispatch.rs",
        "fn resolve(&self, name: &str) -> SideEffect",
        "流式面：三级真值序 resolve 入口（capability → 前缀启发 → 保守）",
    ),
]

# 绕过形态：dispatch 派发判定不得直接查 descriptor-only 旧表
#（必须经 resolve_llm_side_effect——W3b 病灶的机械判据）。
ANTI_PATTERNS = [
    (
        "crates/chimera-cli/src/llm/tool_loop.rs",
        "let side_effect = side_effects\n                .get(",
        "dispatch 派发判定不得直查旧 descriptor-only 表（必须经 resolve_llm_side_effect）",
    ),
]


def main() -> int:
    failures: list[str] = []
    for rel, needle, why in CHECKS:
        path = os.path.join(ROOT, rel.replace("/", os.sep))
        if not os.path.exists(path):
            failures.append(f"[MISSING] {rel} 不存在（{why}）")
            continue
        with open(path, encoding="utf-8", errors="replace") as fh:
            body = fh.read()
        if needle not in body:
            failures.append(f"[DRIFT] {rel} 缺 `{needle[:48]}…`（{why}）")

    for rel, anti, why in ANTI_PATTERNS:
        path = os.path.join(ROOT, rel.replace("/", os.sep))
        with open(path, encoding="utf-8", errors="replace") as fh:
            body = fh.read()
        if anti in body:
            failures.append(f"[BYPASS] {rel} 出现绕过形态 `{anti[:48]}…`（{why}）")

    if failures:
        print("check_side_effect_resolver_wiring: RED")
        for line in failures:
            print(f"  {line}")
        print("  修法：消费面一律经 L0 resolver（tool_effects.rs 单一真值源），勿私设优先序。")
        return 1
    print("check_side_effect_resolver_wiring: OK（8 正断言 + 1 反模式全过）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
