# ADR-400 · L9 Quest 层深度重构：生命周期、持久化、不变量与运行时闭合

> Status: **Accepted（2026-12-18）**
> 变更 ID：`deep-refactor-l9-quest-layer`
> 范围：L9 六 crate + 必要 L10 装配点（`config_types` / `composition` / `quest_loop` / `experience_loop` / `commands/agent`）
> 相关 ADR：ADR-026 / ADR-027 / ADR-028 / ADR-033 / ADR-042 / ADR-053 / ADR-065 / ADR-145 / ADR-146 / ADR-177 / ADR-222 / ADR-333 / ADR-398 / ADR-399

## 0. 取号证据

- 磁盘现取：`docs/architecture/ADR-*.md` 最大主编号 = 399；`ADR-400` 落盘前无文件占用。
- 文档口径：`docs/architecture/CODE_WIKI.md` §3.9 保留历史 crate 表，本 ADR 与 §3.9 新增的“2026-12-18 L9 收口”段为现势裁决；v3.4.0 历史蓝图原文不改（承 ADR-398 D8）。
- 基线：分支 `refactor/l8-parliament-round1` / HEAD `5aa2c422` → 隔离 worktree `worktree-l9-quest-exec`；`Cargo.toml` 实测 48 个 workspace 成员。

## 1. 背景

L9 的问题不是模块缺失，而是运行时不变量没有执行面：

1. Quest 终态存在事件双写但直接/并发 `complete_quest` 可重复提交；Failed 终态检查点与 `checkpoint_id` 回写不完整。
2. `CheckpointWal` 无真实互斥、无界读取且生产零调用；检查点直接 `fs::write`，无原子替换/大小上限/同 Quest 保存串行。
3. 控制/Ambient/度量订阅器遇 broadcast Lag 即永久退出；Ambient 恢复失败会丢失跟踪。
4. `chimera-mas` 委托主路径不执行 INV-7/INV-9，无失败补偿；`mas-sched` 影子包装器直接修改被包装调度器。
5. `efficiency-monitor` 的生产订阅句柄被丢弃、无标准规则；`nexus-hook` 审计无界、信任拒绝不审计、Pre 超时语义 fail-open。
6. L10 `QuestConfig` 大部分字段不进入引擎，TTG/WAL/Monitor 在目标路径不可达。

## 2. 决策

- **D1 Quest 生命周期与事件提交**
  - `complete_quest` 用 `terminal_claims` 单写者 + `QuestRuntimePhase` 保证终态只提交一次；重复/并发调用幂等返回；Quest 缺失路径保留既有 `ExecutionCompleted` 兼容行为但不伪造 `QuestCompleted`。
  - 终态检查点在发事件前同步落盘；`all_terminal` 包含 `Completed/Failed/Cancelled`；`cancel_quest` 保留 `QuestCancelled` 单事件，不伪造 `QuestCompleted`。
  - 事件发布失败计数并告警，不回滚已提交状态；`create_quest` 发布失败回滚注册表/phase。
  - 新增 `QuestEngineObservability`（创建/完成/失败/取消/发布失败/检查点失败/订阅 Lag）与 `QuestRuntimePhase`；旧构造器保留源兼容，新增 `try_with_config`/`try_with_parts`；所有构造器 metrics 绑定同一 EventBus。

- **D2 持久化**
  - `CheckpointWal` 使用进程内互斥；单条记录上限默认 16MiB 且可由构造方注入（钳制到 `u32::MAX`）；损坏尾部备份后截断，首条损坏备份后清空并报错；实现 `compact(keep_committed)`；`WalEntry` 增加可选卫星态载荷（`#[serde(default)]` 向后兼容），重放同时恢复 `.bin`/`.sat`。
  - `CheckpointPolicy` 新增 WAL/fsync/大小上限；`CheckpointManager::with_policy` 默认开启 WAL，并将 WAL 单条记录上限按 `2 × max_checkpoint_bytes + 64KiB 信封余量` 自动派生（`wal_record_limit()`，上限钳到 `u32::MAX`），消除策略上限与 WAL 常量漂移；旧 `new`/`with_max_keep` 保持关闭 WAL 的历史行为。
  - 检查点写入改为 `.tmp` + `sync_all` + rename；同 Quest 保存锁在 `spawn_blocking` 内获取（不跨 await）；`recover_pending` 幂等重放并压缩；`restore_from_checkpoint` 尝试恢复 pending。
  - 加载错误改归 `CheckpointLoadFailed`，不再伪装保存失败。

- **D3 组件与订阅者**
  - 控制/Ambient/度量订阅器遇 `SlowConsumerDropped` 计数后继续；Ambient 批量操作加 5s 超时，恢复失败保留 `watchdog_paused`。
  - `SearchTreeManager` 单根重置、拒绝重复节点/自环；`LongTaskMap` 单地图不变量、`try_record_step` 校验 map_id/节点上限，旧 `record_step` 兼容且不 panic；快照保留 `current_map_id`。
  - `LongTermCreditAssigner` 的 Shapley 子集价值纳入 `γ^(n-1-i)` 时间权重（全零奖励等权、效率公理保持）；新增 `try_export_rl_trajectory`，旧方法保留 deprecated 兼容。
  - `LoopScorecard::adjudicate` 低分未收敛改为 `Defer`，不再误判 `AlreadyConverged`。

- **D4 错误分类与可观测**
  - L9 各 crate 提供 `*ErrorKind` 与 `kind()/is_retryable()`，主要错误枚举加 `#[non_exhaustive]`；不新增 L0 公共 trait。
  - `gea-activator`、`efficiency-monitor`、`chimera-mas`、`mas-sched`、`nexus-hook` 增加原子 `*Observability` 快照；不新增 `NexusEvent` 变体。

- **D5 MAS 委托不变量**
  - 新增 `DelegationLedger`：117 MiB 默认预算、字节累计后向上取整、INV-7 `AdmissionGate` + INV-9 委托边环检查、单锁临界区、失败零副作用。
  - `RootOrchestrator::delegate` 两阶段：全批预检 → 逐个创建/登记 → 失败逆序 `release + unregister_agent`；新增 `with_delegation_ledger`、`release_agent`、`observability`。
  - `AgentFactory::unregister_agent` 为 `pub(crate)`，创建事件发布失败回滚注册；保留 `DelegationExecutor`/PDCA library-only 状态，不伪造生产接线。

- **D6 调度控制面**
  - 承 Con-02：单 `Mutex<SchedulerState>` 已落地；本轮新增 `PeerSchedulerPreview` 扩展 trait（不改 `PeerScheduler` 原签名），`SimplePeerScheduler::preview_claim` 零副作用，`ClaimRateGovernor::peek_admit` 不扣限流配额。
  - `ShadowScheduler` 使用独立影子状态机，不调用 inner 的 mutating 方法；`lease_count()` 对外恒 0，新增 doc-hidden `shadow_active_count()`。
  - `LeasePolicy { max_renewals }` 由 mas-sched 自持（默认无限），不改 L0 `Lease`；新增 `SchedulerObservability`。

- **D7 Hook 安全与审计**
  - `HookAudit` 改环形 `VecDeque`（默认 4096，可配置，容量下限 1，`dropped_count`）；默认 `NoopAuditSink` 仍保留内存审计。
  - 信任拒绝、沙箱拒绝、单条超时、总预算超时、启动失败均写审计并计数；信任拒绝按 ADR-327 D2 仅表示 hook 不执行、不置 `interrupted`；Pre 类沙箱拒绝/超时/启动失败 `interrupted=true`（fail-closed），Post 不阻断。
  - 新增 `HookErrorKind`/`HookObservability`；`HookTriggerEvent` 仍为描述符，不在 `HookExecutor` 自动发布动态事件。

- **D8 L10 装配与文档裁决**
  - CLI `QuestConfig` 新增 `checkpoint_interval_tasks: Option<u32>`，`to_engine()` 显式映射 `max_tasks_per_quest/auto_decompose`，legacy 字段非默认时告警；`config.rs` 模板与 `examples/config.sample.yaml` 同步。
  - `build_with_sharding` 使用 `config.quest.to_engine()`；`build_checkpoint_engine` 使用 `CheckpointPolicy`（WAL on）与 `TtgGovernor`，装配失败回退旧路径；TUI 控制/生命周期桥与经验闭环 `MonitorHandle` 保持存活；`agent spawn` 输出后释放一次性 Agent 预算。
  - Hook 注册面与执行面统一在既有 `hooks`/`r2_island_repayment` feature 条件下可达；根 E2E `week7_security` 的 `Arc<EfficiencyMonitor>` 调用同步迁移。
  - 文档-代码冲突以代码实测裁决：v3.4 §14 原型 crate/签名、§16.4 事件名与 CODE_WIKI 旧装配态描述不再作为施工依据；历史蓝图正文不改。
  - Windows `taskkill` 对已退出 PID 返回 128 时按已终止处理（`seccore::sandbox::taskkill_process_tree`），避免取消清理把正常竞态误报为 `CleanupState::Unknown`；同时支持本地全 workspace 覆盖率回归。
  - 基线文本红线修复：`efficiency-monitor::auditor::budget_discipline` 恢复 ADR-276 D5「无载体」标注；`ParliamentAlertSeverity` 新增 `as_str()` 并替换议会面板的 `severity={:?}`（US-01）；`repo-wiki::WikiStore::open_with_config` 写/读连接统一 `busy_timeout(5s)` 消除 `DatabaseBusy` flake。

## 3. 兼容与版本

- 不新增 crate、不新增/删除 `NexusEvent` 变体、不新增 feature、不改 L0 核心领域字段。
- 公开 API 破坏/追加面：`MonitorError`/`QuestError`/`MasError`/`SchedError`/`HookError`/`TreeError` 的 `#[non_exhaustive]` 与新增变体；`start_event_subscriber` 改为 `Arc<Self> -> MonitorHandle`；`QuestEngine` 新增阶段/观测类型与方法；`HookAudit` 行为变有界。`PeerScheduler` 原 trait 未破坏，采用预览扩展 trait。
- 版本不随本批强行升级；若按仓规进入 `2.30.0-omega` 发布批次，应在 CHANGELOG/发布 ADR 登记上述破坏性条目。
- 配置/数据兼容：新增配置字段全部 `#[serde(default)]`；旧检查点 `.bin/.sat` 与旧 WAL 命名编码仍可读；WAL 回滚旧代码可忽略（旧代码不读取 pending 但有已落盘文件）。

## 4. 验证摘要

- 六 crate `cargo test -p quest-engine -p gea-activator -p efficiency-monitor -p chimera-mas -p mas-sched -p nexus-hook --all-features --no-fail-fast --jobs 2`：**1644 passed / 0 failed / 15 ignored**。
- L10 定向：`l9_wiring` 2/2、`quest_loop` 3/3、`experience_loop` 10/10、`config` 31/31、`hook_wiring`（r2_island_repayment）5/5。
- feature 组合：`cargo check -p chimera-cli --features hooks --all-targets` 与 `--features r2_island_repayment --all-targets` 均 rc=0。
- clippy：`cargo clippy -p quest-engine -p gea-activator -p efficiency-monitor -p chimera-mas -p mas-sched -p nexus-hook -p chimera-cli --all-targets -- -D warnings` rc=0；fmt 全改动 crate rc=0。
- 静态门禁：依赖铁律、组合根、配置样例 parity、Hook wiring 均 rc=0；事件账本既有 `[GAP-E] AffinityUnknownField`、crate_contract 既有 5 项非 L9 红项未纳入本批修复。

## 5. 残余与后续

- 本地覆盖率：Windows GNU 宿主可经 `scripts/run_local_coverage_gnu.sh` 组装 `profiler_builtins`（rust-src + MSYS2 LLVM 22 compiler-rt）并用 `rust-lld` + `--no-gc-sections` 运行 `cargo llvm-cov`；全 workspace `--features hooks` 实测 **AGG=92.46% / MIN=85 / 49 crates 全 OK**（`coverage_gate.py --check coverage` rc=0）；`scripts/llvm_cov_export_windows.py` 以短路径硬链接规避 Windows 32K `CreateProcess` 命令行上限。六个 L9 crate `--all-features` 实测聚合行覆盖 93.33%。CI `coverage.yml` 仍是发布水位权威。
- 检查点/WAL 上限已统一：`CheckpointWal::with_max_record_bytes` + `CheckpointPolicy::wal_record_limit()`（`2 × max_checkpoint_bytes + 64KiB`，钳至 `u32::MAX`）；部分写/加载/压缩共用同一上限。
- 基准：重跑 `quest-engine`、`gea-activator`、`efficiency-monitor`、`chimera-mas` 受影响的 criterion 组；除 `delegation_fanout/64`（Windows 定时器粒度约 12.5–15.6ms × 8 波，104.6ms > 40ms；被测 `DelegationExecutor` 未改动）外均通过现有阈值，实测值与平台差见收口报告。
- Ambient 维护信号检查点保存仍串行；仅在基线证明为瓶颈后再评估并行（不预先增加通用 fanout）。
- L9 以外工作树的 L6/L7 在途变更未带入本 worktree；合并回集成分支时需重跑受影响 L10 测试。

## 6. 回滚

- 以 WP 为回滚单位：恢复对应 crate 文件、删除本批新增测试/模块（`delegation_ledger.rs`、各新 `tests/*`）；不执行 `git checkout .`/`git stash`。
- 文档回滚为恢复 `docs/architecture/CODE_WIKI.md` §3.9 追加段、ADR-400 与报告；v3.4 历史正文未改，无需回滚。
