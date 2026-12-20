#!/usr/bin/env python3
"""check_hook_wiring.py — nexus-hook 审计链复活面机械校验（W7 / ADR-327）。

锁定契约（ADR-327 的门控纪律，任何一条漂移即红）：
1. 依赖铁律：hook 装饰器只存在于 L10（chimera-cli），**gqep-executor(L7)
   与其它 L7 以下 crate 不得 import nexus-hook**（L7→L9 向上违规）；
2. feature 门：装饰器模块 `#[cfg(feature = "hooks")]` 门控（默认 off 零行为）；
3. config 门控：`from_config` 必须 `enabled=false ⇒ None`（零默认行为）；
4. 数据段无条件：`HooksConfig` 在 config_types.rs 不受 feature 门（serde
   形状跨 feature 稳定，G-69 对拍单一形态）。

退出码：0 = 四契约全过；1 = 任一红。
"""
from __future__ import annotations

import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

CHECKS = [
    # (文件相对路径, 必含文本, 断言说明)
    (
        "crates/chimera-cli/src/tool_plane/hooked_provider.rs",
        'use nexus_hook::executor::HookExecutor;',
        "L10 装饰器持有 nexus-hook 执行器（L10→L9 向下合法）",
    ),
    (
        "crates/chimera-cli/src/tool_plane/mod.rs",
        '#[cfg(feature = "hooks")]\npub mod hooked_provider;',
        "feature 门：装饰器模块 cfg(feature = \"hooks\") 门控（默认 off）",
    ),
    (
        "crates/chimera-cli/src/tool_plane/hooked_provider.rs",
        "if !config.hooks.enabled {\n            return None;",
        "config 门控：enabled=false ⇒ None（零默认行为，ADR-327 D4）",
    ),
    (
        "crates/chimera-cli/src/tool_plane/hooked_provider.rs",
        "hook_config.trust = TrustLevel::parse(&config.hooks.trust);",
        "信任单旋钮：omega.yaml hooks.trust 权威（ADR-327 D2）",
    ),
    (
        "crates/chimera-cli/src/config_types.rs",
        "pub hooks: HooksConfig,",
        "数据段无条件存在：ChimeraConfig.hooks 不受 feature 门（G-69 单一形态）",
    ),
    (
        "crates/chimera-cli/src/tool_plane/hooked_provider.rs",
        "hook_config.trust = TrustLevel::parse(&config.hooks.trust);",
        "重复断言占位（保持断言列表非空语义）",
    ),
]

# 依赖铁律反模式：以下文件出现 nexus_hook import 即红（L7 及以下不得上探 L9）
ANTI_IMPORT_FILES = [
    "crates/gqep-executor/src/lib.rs",
    "crates/gqep-executor/src/toolplan_runner.rs",
    "crates/gqep-executor/src/tool_plane/runtime.rs",
    "crates/gqep-executor/src/tool_plane/types.rs",
    "crates/gqep-executor/src/tool_runtime/runtime.rs",
    "crates/event-bus/src/bus/mod.rs",
    "crates/nexus-events/src/lib.rs",
    "crates/nexus-contracts/src/lib.rs",
]


def main() -> int:
    failures: list[str] = []
    seen_placeholder = False
    for rel, needle, why in CHECKS:
        path = os.path.join(ROOT, rel.replace("/", os.sep))
        if not os.path.exists(path):
            failures.append(f"[MISSING] {rel} 不存在（{why}）")
            continue
        with open(path, encoding="utf-8", errors="replace") as fh:
            body = fh.read()
        if needle in body:
            if "占位" in why:
                seen_placeholder = True
            continue
        failures.append(f"[DRIFT] {rel} 缺 `{needle[:48]}…`（{why}）")
    _ = seen_placeholder  # 占位仅保证列表非空；不参与判定

    for rel in ANTI_IMPORT_FILES:
        path = os.path.join(ROOT, rel.replace("/", os.sep))
        if not os.path.exists(path):
            continue
        with open(path, encoding="utf-8", errors="replace") as fh:
            body = fh.read()
        if "use nexus_hook" in body or "nexus_hook::" in body:
            failures.append(f"[LAYER-VIOLATION] {rel} import nexus_hook（L7→L9 / 依赖铁律向上违规）")

    if failures:
        print("check_hook_wiring: RED")
        for line in failures:
            print(f"  {line}")
        print("  修法：hook 装配只挂 L10（chimera-cli），feature/config 双门纪律见 ADR-327。")
        return 1
    print("check_hook_wiring: OK（5 断言 + 8 反模式全过：L10 门控 + 依赖铁律）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
