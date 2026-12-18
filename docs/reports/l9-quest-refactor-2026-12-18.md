# L9 Quest 层深度重构收口报告（2026-12-18）

> 基线：分支 `refactor/l8-parliament-round1` / HEAD `5aa2c422` → 隔离 worktree `worktree-l9-quest-exec`  
> 事实源：当前工作树源码与命令输出；历史 v3.4.0 蓝图只作设计意图参考

## 1. 交付摘要

本批完成 L9 六 crate 的运行时闭合与契约硬化，并补必要的 L10 装配：

| 波次 | 交付 |
|---|---|
| WP0 | 隔离 worktree；导入并复验既有 S1/Con-02 未提交增量 |
| WP1 | WAL 进程内互斥/有界/损坏备份/压缩；检查点原子写、大小上限、同 Quest 串行、WAL 卫星态重放 |
| WP2 | Quest 终态单写者/幂等、phase/observability、Failed 终态检查点、构造器统一与事件提交矩阵 |
| WP3 | 订阅者 Lag 续跑、Ambient 恢复保留、搜索树/任务地图/信用/记分卡不变量修复 |
| WP4 | GEA 错误分类/观测；MonitorHandle、标准告警规则、冷却原子化 |
| WP5 | MAS 委托账本 INV-7/INV-9、失败补偿、`release_agent`、错误分类/观测 |
| WP6 | 调度只读预览、影子独立状态机、续期上限、调度观测 |
| WP7 | Hook 有界审计、全路径审计、信任/超时 fail-closed、观测 |
| WP8 | CLI 配置映射、TTG/WAL/Monitor 生命周期接线、QuestCancelled 清理、Hook feature 对齐 |
| WP9/10 | ADR-400、CODE_WIKI 收口段、本报告、全量回归与门禁 |

## 2. 关键缺陷与修复证据

- 终态并发：`QuestEngine` 新增 `terminal_claims`/`phases`；`complete_quest` 单写者、重复幂等；`complete_quest` 缺失 Quest 不伪造 `QuestCompleted`；终态检查点先于事件同步保存。
- 持久化：`CheckpointWal` 增互斥、记录上限、损坏备份和 `compact`；`CheckpointManager::with_policy` 默认 WAL；`save_blocking` 使用 `.tmp` + `sync_all` + rename；`recover_pending` 幂等重放 `.bin/.sat`。
- 订阅韧性：`control.rs`、`metrics_sync.rs`、`ambient_mode.rs` 对 `SlowConsumerDropped` 计数后继续；Ambient resume 失败保留跟踪。
- 组件：`SearchTreeManager` 单根、拒绝重复/自环；`LongTaskMap` 单地图与 `try_record_step`；Shapley 时间权重；Scorecard 低分 `Defer`。
- 委托：`DelegationLedger`（117 MiB，INV-7/INV-9）+ `RootOrchestrator` 两阶段事务与补偿。
- 调度：`PeerSchedulerPreview` 零副作用；`ShadowScheduler` 不再调用 inner mutating 方法；`max_renewals`。
- Hook：审计默认 4096 环形；信任拒绝/沙箱/超时/预算路径均留审计；信任拒绝按 ADR-327 D2 不置 `interrupted`（仅 hook 不执行），Pre 类沙箱拒绝/超时/启动失败 fail-closed。
- L10：`QuestConfig::to_engine`；`build_checkpoint_engine` 装配 WAL+TTG；经验闭环持有 `MonitorHandle`；`agent spawn` 后释放预留；根 E2E `week7_security` 同步 `Arc<EfficiencyMonitor>`。
- Windows 进程清理：`seccore::sandbox::taskkill_process_tree` 将 `taskkill` 退出码 128（PID 已不存在）视为已终止，修复 `cancellation_kills_process_tree_and_restores_sandbox_owner` 在本地/覆盖率构建下把竞态误报 `CleanupState::Unknown`。
- 基线回归修复：`efficiency-monitor/src/auditor.rs` 第 6 维注释按 ADR-276 D5 恢复「无载体」标注（本分支确无 `spawn_cost_subscriber` 生产挂载），`zero_traffic_adjudication_locks` 3/3 复绿；`chimera-tui` 议会面板将用户可见 `severity={:?}` 改为 `ParliamentAlertSeverity::as_str()`（US-01 Debug 泄漏红线），`i18n_hardcode_invariant_test` 4/4 复绿；`repo-wiki` 写连接与读池统一 `busy_timeout(5s)`，消除插桩/慢盘下 `DatabaseBusy` flake（`store_public_api` 连续 5 次复测通过）。

## 3. 文档—代码冲突裁决

| 冲突 | 裁决 |
|---|---|
| 既有 L9 spec 写 50 成员/122 脏行/L9 干净 | 实测 48 成员、132 脏行、S1/Con-02 已改；以实测为准（见本报告与 ADR-400 §0） |
| v3.4 §14 `search-tree-manager` 独立 crate / 3 参 `expand_node` | 实际在 `quest-engine`，两参签名；不改历史正文，施工以代码为准 |
| v3.4 §16.4 `StopRuling` 等原型事件名 | 实际为 `StopRulingIssued`；未采纳事件不伪造 |
| CODE_WIKI §3.9 称 nexus-hook 生产零引用 | 实际存在 feature-gated 组合根接线；§3.9 追加收口段说明 |
| CODE_WIKI L9 `rusqlite` 等旧依赖描述 | 以各 crate `Cargo.toml` 实取为准 |

## 4. 验证记录

- `cargo test -p quest-engine -p gea-activator -p efficiency-monitor -p chimera-mas -p mas-sched -p nexus-hook --all-features --no-fail-fast --jobs 2`：**1644 passed / 0 failed / 15 ignored**。
- `cargo check --workspace --all-targets --features hooks --jobs 2` rc=0；全 workspace 覆盖率测试（`cargo llvm-cov --no-report --workspace --features hooks`，`PROPTEST_CASES=64`）49 crate 测试全过，导出后 `coverage_gate.py --check coverage`：**AGG=92.46% / 49 crates 全 OK / rc=0**；`cargo test -p quest-engine --test checkpoint_atomic_wal` 7/7（含 17MiB 超旧 16MiB WAL 上限回归用例）。
- L10 定向：`l9_wiring` 2/2；`quest_loop` 3/3；`experience_loop` 10/10；`config` 31/31；`hook_wiring --features r2_island_repayment` 5/5。
- feature 编译：`chimera-cli --features hooks --all-targets` rc=0；`--features r2_island_repayment --all-targets` rc=0。
- clippy：七个改动 crate `--all-targets -- -D warnings` rc=0；fmt 全改动 crate rc=0。
- 静态门禁：`check_dependency_rules.sh` rc=0；`check_composition_root.py` rc=0；`check_config_sample_parity.py` rc=0；`check_hook_wiring.py` rc=0。
- 既有红项（非本批引入）：`check_event_ownership.py` 的 `[GAP-E] AffinityUnknownField`；`crate_contract.py --check` 5 项（chimera-cli/faae-router/nexus-compute/nexus-contracts×2）。

## 5. 已知限制与残余

- 本地覆盖率：通过 `scripts/run_local_coverage_gnu.sh` 组装 `profiler_builtins` 并以 `rust-lld --no-gc-sections` 运行本地 `cargo llvm-cov`；全 workspace `--features hooks`（本地 `PROPTEST_CASES=64` 控速）全部测试通过后由 `scripts/llvm_cov_export_windows.py`（短路径硬链接绕过 Windows 32K 命令行上限）导出，`coverage_gate.py --check coverage` 结果为 **AGG=92.46% / MIN=85 / 49 crates 全 OK / rc=0**（含 `(other)` 68.91%）。该脚本仅在缺失时用 `RUSTC_BOOTSTRAP=1` 从已安装 `rust-src` 编译 sysroot `profiler_builtins` 空壳并拼接 LLVM 22 `libclang_rt.profile` 对象，不改变正常构建；CI `coverage.yml` 仍为发布水位权威。六 L9 crate 单独 `--all-features` 实测聚合行覆盖 93.33%（23211 行 / 1549 未覆盖）。
- 检查点/WAL 大小上限：`CheckpointPolicy::wal_record_limit()` 派生化（`2 × max_checkpoint_bytes + 64KiB`，钳至 `u32::MAX`），`CheckpointManager::with_policy` 注入 `CheckpointWal::with_max_record_bytes`；新增 17MiB 检查点经 WAL 保存的回归用例（断言 WAL 记录可超过旧 16MiB 默认值），`quest-engine` WAL/检查点测试全绿。
- 基准：重跑 `checkpoint_bench`（最大 median 9.10ms < 15ms）、`dag_bench`（1.27ms < 5ms）、`gate_compute`（eviction 7.81µs < 500µs；resolve_conflicts 95.31µs < 200µs）、`mas_benchmark`（scheduler_dequeue 351ns < 50µs）、`immune_probe`（668ns < 10µs）、`shadow_stats`（728µs < 50ms）、`dedup_bench`（34.29ms < 120ms）、`pdca_bench`（1.80µs < 20µs）、`delegation_bench` 零延迟组（79.5µs）；`delegation_fanout/64` 本地 104.6ms > 40ms 系 Windows 定时器粒度（约 12.5–15.6ms × 8 波，`DelegationExecutor` 本次未改）且非 L9 回归，CI Linux 仍按原阈值。
- `mas_benchmark` 因新委托账本暴露的生命周期问题已修：基准迭代现显式 `release_agent`，不再累积到 117MB 准入上限。
- L6/L7 在途改动未带入本 worktree，合并集成分支时需重跑相关 L10 测试。
- 合并交接：主工作树 `D:/Chimera CLI`（`refactor/l8-parliament-round1`）仍有 132 条未提交改动，且与本分支重叠 17 个文件（`chimera-cli` 的 composition/config/experience_loop、`efficiency-monitor` 的 auditor/集成测试、`mas-sched` 的 broker_guardrail/error/scheduler、`quest-engine` 的 engine/lib/terminal_contract、`CODE_WIKI/adr_index`、`examples/config.sample.yaml`、`scripts/event_ownership_baseline.txt`、`scripts/perf_thresholds.toml`），因此**不得自动合并**；须先将主工作树在途改动落盘，再合入本分支并逐文件对拍，合并后重跑 `coverage.yml` 与 `ci.yml` 全量验收。
- `nexus-hook` 无独立 bench/集成原文件，新增 `tests/hook_contract.rs` 为 4 条黑盒契约。

## 6. 回滚

按 WP 回滚对应 crate 文件并删除新增测试/模块；文档回滚删除 ADR-400、本报告及 CODE_WIKI §3.9 追加段。无 DB schema/事件变体/配置破坏性迁移。

## 7. Criterion 基准复测记录（2026-12-18）

口径：Windows GNU release，`--warm-up-time 1 --measurement-time 3 --sample-size 30`（各 bench 自带 sample/group 配置的以 bench 为准），原始日志 `tmp/l9-support/bench-*.log`，criterion 数据目录 `D:/Chimera CLI/target/criterion`。

| 阈值键 | 最坏组 | 本次 median | 阈值 | 结论 |
|---|---|---|---|---|
| `checkpoint` | `checkpoint_save/1000` | 9.10 ms | < 15 ms | PASS |
| `dag` | `dag/topo_order/diamond/1000` | 1.27 ms | < 5 ms | PASS |
| `gea_cache` | `activate_eviction_saturated` | 7.81 µs | < 500 µs | PASS |
| `resolve_conflicts` | `resolve_conflicts/512_high_overlap` | 95.31 µs | < 200 µs | PASS |
| `scheduler_dequeue` | `scheduler_dequeue/1000` | 351 ns | < 50 µs | PASS |
| `dedup` | `dedup_semantic/1000` | 34.29 ms | < 120 ms | PASS |
| `shadow_stats` | `bootstrap_n25_b10000` | 728.18 µs | < 50 ms | PASS |
| `immune_probe` | `assess_paradox_risk` | 668 ns | < 10 µs | PASS |
| `pdca_act` | `pdca_act_with_feedback_8_experts` | 1.80 µs | < 20 µs | PASS |
| `delegation` | `delegation_fanout/64` | 104.61 ms | < 40 ms | **本机 FAIL（平台）** |

- `delegation_fanout/64` 本机失败原因：Windows 定时器粒度使 `sleep(1ms)` 实测约 12.5–15.6ms，`DEFAULT_MAX_CONCURRENT_DELEGATION=8` 下 64 任务为 8 波 ≈ 100ms；同次 `delegation_fanout_zero_delay/64` 仅 79.5µs，且 `DelegationExecutor` 本批未改动。阈值保持面向 CI Linux 的原值，不因本机粒度放宽。
- 无注册阈值的基准已记录：`ttg_select`（≤1.95µs）、`efficiency-monitor/monitor_benchmark`（record_event 82.9ns / check_alerts 13.2µs / full_pipeline 43.4µs）。
- 本地 `check_perf_redlines.py thresholds` 除 `delegation` 外全部 PASS；`check_perf_redlines.py all`（lint/inventory/invariants/ignored）PASS rc=0。
- `mas_benchmark` 因新委托账本暴露的生命周期问题已在基准内修复：`task_delegation` 迭代现调用 `release_agent`，不再累积到 117 MiB 准入上限。
