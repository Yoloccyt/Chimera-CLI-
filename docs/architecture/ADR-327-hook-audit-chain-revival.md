# ADR-327: nexus-hook 审计链复活——Pre/PostToolUse 挂 L10 装饰器（修订 ADR-229 D5）

- **状态**: Accepted (2026-11-19)
- **伞决策**: ADR-325 D5（W-H 波次）
- **被修订**: ADR-229 D5「执行面事件面零新增变体 / 可观测承诺 = ToolMetrics + tracing」——本 ADR 在 **config 门控默认 off** 的前提下复活 nexus-hook 执行链，可观测承诺扩为 **ToolMetrics + tracing + hook 审计计数 + （启用时）hook.* 事件桥**。

## 1. 背景

- 任务要求「工具执行与上下层的事件契约、状态同步、可观测性」；现状执行面零 NexusEvent（composition.rs:551-557，ADR-229 D5 裁决，三处隐形总线教训）。
- nexus-hook（L9，ADR-146）已实现完整 Hook 语义：Pre/PostToolUse 挂载 TOML、seccore 沙箱校验、超时熔断、`TrustLevel` fail-closed（仅 Trusted 执行）、全量 `HookAudit`——**执行面悬空**（HookExecutor 零生产消费者），而 `hook.*` 事件注册面已闭合（composition.rs:470-475 `HookEventBridge::register_all`，14 变体，轨二不占 154 变体数）。
- 复活 = 把悬空的执行链接上，无需新增事件变体（不动 nexus-events 目录）。

## 2. 决策

- **D1 装饰器位次**：`HookedToolProvider`（L10，`hooks` feature 门控）挂 provider **调用边界**——依赖铁律要求 hook 只挂 L10→L9（向下合法），**gqep-executor(L7) 不依赖 nexus-hook(L9)**。五条入口（tool call/tool plan/exec --plan/LLM loop/Quest）全部经共享 tool_plane 的 provider 调用 ⇒ 单点覆盖。
- **D2 信任单旋钮**：omega.yaml `hooks.trust` 为权威（覆盖挂载 TOML 的 trust 字段——单一旋钮，避免「TOML trusted + yaml 默认 ask」不可推理）。语义沿用 nexus-hook：仅 `Trusted` 执行 hook（`Ask`/`Untrusted` = hook 不运行 ⇒ **不构成拒否信号**，工具调用放行——fail-closed 是「不执行 hook」，不是「拒绝工具」）。
- **D3 拒否 vs 可用性**：Pre hook `interrupted`（非零退出码）⇒ `ToolError::Denied`（fail-closed，工具不执行）；**hook 基建故障**（Pre 触发预算超时 / 触发错误）⇒ 放行 + `warn!`（审计面故障不拦截执行——与「hook 明确说拒」区分，测试锁定）。PostToolUse fire-and-forget（spawn 不阻塞返回；executor 内部 spec.timeout_ms 熔断；§4.4 #7 幂等审计可接受）。
- **D4 配置面**：`ChimeraConfig.hooks: HooksConfig { enabled, config_path, trust, pre_timeout_ms }`（serde default，**数据段无条件存在**——serde 形状跨 feature 稳定，G-69 对拍门单一形态）；执行面接线 `#[cfg(feature = "hooks")]` + `enabled=true` 双门。挂载 TOML 默认 `~/.chimera/hooks.toml`，格式 = nexus-hook `HookConfig::from_toml`（trust 字段忽略，见 D2）。
- **D5 最小数据流**：进程级原子计数（pre 拒否数 / post 审计数）经 `hooked_provider::hook_audit_stats()` 暴露——TUI/诊断面消费，**不新增 NexusEvent 变体、不新增 PanelId**。完整 hook 审计面板（事件流展示）另批登记。
- **D6 组合根纪律**：`assemble_tool_plane` 注册面包裹（`wrap_hooks` 闭包，五 provider 单点覆盖）；`SharedToolPlane` OnceLock 语义不变；`config.rs` LazyConfig 增 `hooks` section（16 段）+ `to_chimera_config` 聚合 + omega.yaml 模板段 + `check_config_sample_parity.py --write` 派生（G-69 对拍绿）。

## 3. 行为变化（V17，接 ADR-325 §4）

| 条件 | 行为 |
|---|---|
| 默认（未启用 / 未 --features hooks） | 零行为（原样注册，零装配符号） |
| `--features hooks` + `hooks.enabled=true` + `trust=trusted` + Pre 规则非零退出码 | 该次工具调用 `Denied`（fail-closed）+ pre 拒否计数 +1 |
| 同上 + Pre 预算超时 | 放行 + warn（可用性裁决） |
| 同上 + 调用执行完成 | PostToolUse fire-and-forget 审计 + post 计数 +1 |

## 4. 验证与回滚

- 测试（feature-gated，`--features hooks`）：deny fail-closed / 放行透传 / 预算超时放行 / Ask 级别不构成拒否——4 个端到端装饰器测试。
- 双态编译：默认 + `--features hooks` 全 target 绿；G-69 parity 绿；clippy -D warnings 双态绿。
- 回滚：config `hooks.enabled=false`（运行时回退）/ revert 本批 commit（编译面回退）——默认态零行为，回滚无数据一致性风险。

## 5. 后续

- 完整 TUI hook 审计面板（事件流展示）另批；`hook_audit_stats` 已为数据源。
- W7 新门 `check_hook_wiring.py`（cfg(feature) 装配完整性机械校验）。
- nexus-hook CONSUMERS 计数随 W6 扩展的可达性棘轮刷新。
