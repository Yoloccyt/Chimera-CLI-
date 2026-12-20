# ADR-402 · L9 Round 3 边界契约与延期项裁决

> Status: **Accepted（2026-12-20）**
> 变更 ID：`l9-quest-layer-refactor-r3` ｜ 波次：L9 Round 3 ｜ 分支：`worktree-l9-quest-round1` ｜ 基线：`719f27d1`（v2.9.30-omega）
> 上游：`docs/reports/l9-refactor-execution-2026-12-19.md` §4、`docs/reports/l9-r2-execution-2026-12-19.md` §3、`docs/architecture/ADR-398`、`ADR-400`、`ADR-401`
> 相关 ADR：ADR-049 / ADR-145 / ADR-146 / ADR-257 / ADR-398 / ADR-399 / ADR-400 / ADR-401 / ADR-403

## 0. 取号证据

- 分支 `worktree-l9-quest-round1` 磁盘现取 `docs/architecture/ADR-*.md` 最大主编号 = **401**；`ADR-402` / `ADR-403` 无文件占用，`docs/` 全域 grep 0 命中。
- `docs/architecture/adr_index.md` 末尾登记止于 ADR-401；本 ADR 与 ADR-403 由同批追加登记段（`adr_index_sync.py` rc=0）。
- 跨分支说明：被弃并行分支 `worktree-l9-quest-exec` 另持一份 `ADR-400-l9-quest-layer-refactor-contract.md`（同日更早尝试），与本分支 `ADR-400-l9-state-runtime-persistence-hook-policy.md` 同号异名；裁决见 D7。

## 1. 背景

Round 1（ADR-400，W0–W9）与 Round 2（ADR-401，R2-W1–R2-W8）完成后，两份执行记录留下可裁决的收口项与跨层延期项：

1. R2 §3 未完成——三入口仍各自启动 `QuestRuntime`（`run.rs:487`、`tui.rs:325/410`、`nexus-app-server/src/backend.rs:44`），运行时句柄未收归组合根 `AppContext`；
2. R2 §3 未完成——`mas-sched` 的 `peer_limits` 表无硬容量上限（`scheduler.rs` 注释登记 AD-4 待治理）；
3. R2 §3 未完成——8 项量化指标与覆盖率未完成全量采集（本地 Windows GNU `cargo llvm-cov` 受限）；
4. R1 §4 / R2 §3 的跨层范围外项（真实 L7 子代理执行、OS 级沙箱、跨进程检查点目录、持久 outbox、旧 `.bin/.sat` 退役）尚未裁决；
5. 文档/注释漂移：`efficiency-monitor/src/auditor.rs` 仍引用已按 ADR-399 删除的 `DecbCostCallback`；`quest-engine/src/error.rs` 的 `WalError` 注释仍描述已退役 WAL；`quest-engine/src/engine.rs` 的桥归属注释仍写旧位置；R2 执行记录 §3 对 `SchedulerStats` 未接 `/metrics`/TUI 的表述已被 `a72a7cec` 补掉；
6. 双 L9 分支并存：`worktree-l9-quest-exec`（9 提交）与 `worktree-l9-quest-round1`（112 提交）均从 `5aa2c422` 分叉且互不为祖先。

本轮（R3）按用户既有范围纪律**只改 L9 六 crate + 必要 L10 适配点/门禁/文档**，不改 L0 核心类型、不新增 `NexusEvent` 变体、不新建 crate、不改 `.github/workflows`（需单独授权）。

## 2. 决策

- **D1 L9 固定义务与非职责边界**：
  - `quest-engine`：Quest 状态内核/终态事件发布、原子检查点（`.cpk` 信封 + 旧格式过渡）、TTG、仲裁、生命周期桥与 `QuestRuntime`；**不依赖** L8/L10（`ParliamentStopPolicyAdapter` 等端口适配器只驻 L10 组合根）。
  - `gea-activator` / `efficiency-monitor` / `chimera-mas` / `mas-sched` / `nexus-hook`：职责边界沿用 ADR-400/401；L9→L8 生产边仅既有允许项（`chimera-mas→parliament`、`efficiency-monitor→decb-governor`），由 G-176 冻结。
  - 跨层通信仍只走 EventBus（L9 无头运行时只消费既有事件）；不新增事件变体、不触碰 `CRITICAL_MPSC_VARIANTS`、不触碰 `UNLEARNABLE_SECURITY_RULES`（`seccore/src/policy.rs:421-428`，6 条）。
- **D2 运行时所有权归位（R3-W1）**：`AppContext` 持有进程内唯一 `QuestRuntime`（`OnceLock<Arc<QuestRuntime>>` + `ensure_quest_runtime(engine, config, ports)` 幂等启动 + 只读 `quest_runtime()`）；`run` / TUI（普通 + 协议）/ `build_app_server` 统一经 `AppContext` 取用，不再由命令层直启。`nexus-app-server` 新增 `QuestBackend::with_engine_and_shared_runtime(engine, bus, runtime)` 注入共享运行时；`new`/`with_engine`/`with_engine_and_ports` 仅保留给独立（非组合根）使用场景，组合根路径不得调用。
  - TUI 普通模式仍以 `ctx.engine.with_checkpoint_capability(dir)` 派生引擎视图启动运行时（视图与 `ctx.engine` 浅共享状态，保留 Ambient 检查点评分能力）。
  - 首次调用决定 `config`/`ports`（入口互斥：同一进程只运行一个入口）；后续调用返回同一 `Arc`，若配置不一致仅 `warn!`，不二次启动。
  - G-176（`scripts/check_l9_contracts.py`）新增检查：`crates/chimera-cli/src/commands/` 生产代码不得调用 `QuestRuntime::start*`；`composition.rs` 生产代码不得调用 `QuestRuntime::start*` / `with_engine_and_ports(`，且必须提供 `ensure_quest_runtime`。
- **D3 `peer_limits` 容量治理（R3-W2）**：`SimplePeerScheduler` 新增 `peer_capacity`（默认 `DEFAULT_PEER_CAPACITY = 1024`，`with_peer_capacity(usize)` 设置，0 钳到 1）。
  - **满表拒绝新 peer**：仅当 peer 未在 `peer_limits` 中且 `len() >= peer_capacity` 时，在限流扣费前以 `DenyReason::QuotaExceeded` 拒绝（`DenyReason` 为 `l0_extensibility_class_freeze.txt` 冻结的 closed 枚举，不新增变体；L0 契约稳定优先）。
  - 独立计数 `denied_peer_capacity`（`SchedulerStats` + Prometheus `nexus_mas_sched_denied_peer_capacity_total`）与并发配额拒绝区分，可观测、可告警。
  - 既有 peer 重新声明仍放行（不增长表）；**声明保留不变量不变**（不淘汰任何 `peer_limits` 条目：空闲 peer 的声明继续约束 handoff，防止 0→1→2 绕过，见 `declared_limit_is_retained_after_handoff_release_and_reap`）。
  - 拒绝路径零状态副作用且不消耗频率窗口令牌（判定顺序：时长 → 任务独占 → 并发配额 → **新 peer 容量** → 限流 → 提交）。
- **D4 跨层延期项裁决（本轮不做，登记解锁条件）**：
  - 真实 L7 子代理执行（Q-3）：仍以 `AgentRunner` 端口为边界，生产只走显式注入；真实执行需独立 ADR + 真实流量，不在本批伪造。
  - OS 级沙箱 / 进程树强制回收：仍属范围外；`ProcessFence` 仅静态校验，不得表述为 OS 沙箱。
  - 跨进程共享检查点目录所有权（G-3/Q-5）：仍为单进程独占假设，后续独立 ADR。
  - 持久 outbox（终态事件跨崩溃恰好一次）：不做；维持进程内恰好一次 + 位图恢复对账语义。
  - 旧 `.bin/.sat` 双写退役：本批保留过渡双写与回退；移除需独立 ADR 并给出迁移/回滚证据。
  - `HookSpec.argv` 字段化（R2-W6）：维持既有 `command` 直接 argv 解析器 + bare basename 策略，不新增配置字段。
  - `hooks` 默认关闭（Q-1）：不变；任何默认开启需安全评审与独立 ADR。
- **D5 量化验收**：本轮只记录可复现的 `bench-lite` 采样与本机测试证据；`cargo llvm-cov` 若在本机 Windows GNU 仍报 `os error 193`，如实登记「本地未取得覆盖率，由 CI `coverage.yml` 裁决」，不伪造百分比。不做阈值/冻结表变更。
- **D6 文档纠偏（Q-R3-3 等）**：
  - `efficiency-monitor/src/auditor.rs` 注释改指现行成本记账入口（`BudgetConsumption::from_session_micro` + `record_consumption` / `spawn_cost_subscriber` 定义），删除已删 `DecbCostCallback` 引用；
  - `quest-engine/src/error.rs` `WalError` 标注「WAL 已按 ADR-400 D3 退役（`wal.rs` 物理删除），该变体保留兼容、无生产产出点」；
  - `quest-engine/src/engine.rs` 卫星态注释「上游桥」改指 `quest-engine::runtime`；
  - R2 执行记录 §3「`SchedulerStats` 未接 /metrics/TUI」的过时表述不在历史报告中回改，由 ADR-403 与收口报告显式更正（`a72a7cec` 已接入）。
- **D7 双 L9 分支收敛裁决**：`worktree-l9-quest-round1`（112 提交、ADR-400/401、tag `v2.9.30-omega`）为**唯一权威主线**。`worktree-l9-quest-exec`（9 提交、`ADR-400-l9-quest-layer-refactor-contract.md`）为 12-19 更早并行尝试，未推送、与主线内容重叠且 ADR 编号冲突，**不得直接合入**；其独有修复若确需保留须逐条 cherry-pick 并改号，否则登记退役（工作树/分支删除另行确认，不在本批执行）。
- **D8 不可违背约束与回滚**：不新建 crate（ADR-049/385 续）；不新增 `NexusEvent` 变体；不改 L0 `Quest` 字段与 closed 枚举；不改 `UNLEARNABLE_SECURITY_RULES`；不改 `.github/workflows`；未改任何磁盘持久化格式（纯内存状态）；分步提交可单提交 `git revert`。

## 3. 验证

- `py -3 scripts/check_l9_contracts.py` / `--selftest` rc=0（含新增 R3-W1 守卫与反例）。
- `py -3 scripts/adr_index_sync.py` rc=0；`powershell -NoProfile -File scripts/check_doc_consistency.ps1` rc=0。
- L9 六 crate 回归、clippy `-D warnings`、fmt 结果见 ADR-403 与 `docs/reports/l9-round3-closure-report-2026-12-20.md`。

## 4. 回滚

- 本 ADR 为纯文档：`git revert <ADR-402-commit-sha>` 即可；代码侧各工作包独立提交，回滚命令与触发条件见 ADR-403。
