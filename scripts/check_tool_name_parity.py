#!/usr/bin/env python3
"""check_tool_name_parity.py — 工具名双格式归一消费面机械校验（W7 / ADR-325 D6）。

锁定契约：tool_name 的 L0 单一真值（nexus-contracts `spec/tool_name.rs`）——
归一解析必须经 `parse_tool_name` / `canonical_name`，任何消费面不得私设
第三套格式拆分（双格式漂移 = LLM 发布面与计划面命名失配，上轮 W1 病灶）。

三消费面：
1. 统一适配器命名归一（chimera-cli unified_adapter.rs 经 L0 parse）；
2. LLM 面查找键归一（chimera-cli tool_loop.rs canonical_name）；
3. L0 契约本体在场（parse_tool_name / canonical_name pub 导出）。

退出码：0 = 全部消费面经 L0 真值源；1 = 任一断言红（漂移可见）。
"""
from __future__ import annotations

import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

CHECKS = [
    # (文件相对路径, 必含文本, 断言说明)
    (
        "crates/nexus-contracts/src/spec/tool_name.rs",
        "pub fn parse_tool_name(raw: &str)",
        "L0 契约本体：parse_tool_name 统一解析入口",
    ),
    (
        "crates/nexus-contracts/src/spec/tool_name.rs",
        "pub fn canonical_name(parsed: &ParsedToolName)",
        "L0 契约本体：canonical_name 斜杠格式输出",
    ),
    (
        "crates/chimera-cli/src/tool_plane/unified_adapter.rs",
        "parse_tool_name(tool_name)",
        "统一适配器命名归一经 L0（不得私设拆分）",
    ),
    (
        "crates/chimera-cli/src/llm/tool_loop.rs",
        "Ok(name) => canonical_name(name),",
        "LLM 面查找键经 canonical 归一（模型点号回发命中注册表）",
    ),
    (
        "crates/chimera-cli/src/tool_plane/mcp.rs",
        "parse_tool_name",
        "tool_plane 发布面斜杠名经 L0 校验（W1 白名单契约）",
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
            failures.append(f"[DRIFT] {rel} 缺 `{needle}`（{why}）")

    if failures:
        print("check_tool_name_parity: RED")
        for line in failures:
            print(f"  {line}")
        print("  修法：消费面一律经 nexus_contracts::tool_name 归一，勿私设拆分。")
        return 1
    print("check_tool_name_parity: OK（5 断言全过：L0 本体 + 三消费面）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
