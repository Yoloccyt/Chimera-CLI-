# ADR-400 · L9 状态内核、原子检查点、运行时归位与 Hook 策略

> Status: **Accepted（2026-12-19）**
> 变更 ID：`l9-quest-layer-refactor` ｜ 分支：`worktree-l9-quest-round1` ｜ 基线：`5aa2c422`
> 相关：ADR-049（L9 内嵌落点）、ADR-145（mas-sched）、ADR-146（nexus-hook）、ADR-398（L8/L9/L10 边界）

## 1. 背景

L9 六个 crate 的层号与依赖方向长期为绿，但生产闭环存在四类结构性缺口：

1. `QuestEngine` 以 `DashMap<String, Quest>` + 独立暂停表表达生命周期，没有单写者、revision 与统一终态预留，并发终态可重复发事件，取消即从注册表移除导致不可审计；
2. 检查点直接 `fs::write` 写 `.bin` 与 `.sat` 两个终文件，`CheckpointWal` 仅在自身测试中使用，注释却宣称已走 WAL；
3. 生命周期桥寄居 `chimera-cli/src/quest_loop.rs`，直接构造 L8 裁决器并合成 `ParentSelected`/`VariantApproved`，`run` 与 `nexus-app-server` 没有共享同一运行时；
4. Hook Pre 超时返回 `interrupted=false`，父环境全量继承，信任拒绝无审计；监控订阅路径不评估规则告警。

## 2. 决策

- **D1 状态内核（`quest-engine::state`）**：每个 Quest 一个 `Mutex<QuestSlot>`；状态转换在锁内完成，`revision` 单调递增，终态用 `terminal_emitted` 预留；释放锁后才发布事件。取消保留 `Cancelled` tombstone，不再删除记录；`QuestEngine` 保留现有公开方法作为兼容门面。
- **D2 事件语义**：`EventBus::publish` 当前无持久失败面，不建设持久 outbox；只承诺进程内终态事件恰好一次，跨崩溃由状态快照/revision 对账。`cancel_quest` 发布 `QuestCancelled` 后补 `QuestCompleted{Cancelled}`，不新增事件变体。
- **D3 检查点原子化**：以单文件 `.cpk` `CheckpointEnvelope`（checkpoint + satellite + SHA-256 checksum）为主格式；同目录临时文件 + fsync + rename；`quest_id` 拒绝空值、路径分隔符、绝对路径与 `.`/`..`。读取优先 `.cpk`，失败回退同 ID 旧 `.bin`，最终回退上一个有效检查点；过渡期双写 `.bin/.sat`。**退役未接线的 `CheckpointWal`**，不实现第二套日志。
- **D4 运行时归位**：生命周期桥实现迁入 `quest-engine::runtime`，L10 `quest_loop.rs` 仅保留兼容 re-export；`QuestRuntime` 统一持有 Ambient 与生命周期桥句柄并支持 `shutdown`/`Drop` 取消；TUI、`run`、`nexus-app-server` 启动该运行时。生产路径不再合成 `ParentSelected`/`VariantApproved`；停止裁决经 `StopPolicyPort`、`ParentSelected` 经 `ExperienceCardSource` 注入，无真实输入不发布 growth 事件。`quest-engine` 不新增对 L8 的生产依赖。
- **D5 Hook 策略**：Pre 类超时、spawn 失败、sandbox/信任拒绝均为 fail-closed（`interrupted=true`）；执行前清理父环境并仅注入最小系统变量与 Hook 变量；审计缓冲有界（4096）；信任拒绝也写审计；`HookPolicy` 从配置派生程序白名单并拒绝父目录穿越。`hooks` 默认仍关闭，不宣称 `ProcessFence` 是 OS 沙箱。
- **D6 错误与监控**：`QuestError` 复用 L0 `Recoverable`/`RecoveryStrategy`，新增 `CheckpointReadFailed` 区分离线读失败与保存失败；监控订阅路径统一 `observe_event_sources`，悖论事件在订阅路径触发 Warning 告警与 JSONL，周期 tick 评估规则告警，Critical 仍只由 mpsc 旁路触发。
- **D7 GEA/MAS/调度/可观测性**：GEA 专家画像与范数合并为单 `RwLock` 一致快照；`RootOrchestrator` 持有创建的 Agent 实例并提供状态推进、取消保留（Terminated 可查询）、销毁/终态清理、monitor 可取消关闭；组合根共享唯一协调器，CLI `agent list/inspect/cancel` 读取真实快照而非心跳推导；`DelegationExecutor` 提供 `AgentRunner` 显式端口；`quest_exec` 按 Quest 优先级映射调度优先级；`ShadowDecision` 记录 claim 完整输入、renew peer 与相对时间，回放复用 `SimplePeerScheduler`；`MonitorStats` 输出观察/规则评估/告警/JSONL 失败计数。`scripts/check_l9_contracts.py` 登记为 G-176 并由 manifest runner 接入 CI。

## 3. 验证证据

- 新增 `crates/quest-engine/tests/state_kernel.rs`：取消 tombstone、终态事件恰好一次、并发 `complete_quest` 去重、`Recoverable` 映射。
- 新增 `crates/quest-engine/tests/persistence_v2.rs`：非法 `quest_id` 拒绝、`.cpk` + 旧文件双写、损坏 envelope 回退 `.bin`。
- 新增 `crates/efficiency-monitor/tests/ingest_closure.rs`：订阅路径悖论告警、周期规则告警。
- `nexus-hook` 32 项测试（含 Pre 单条超时 fail-closed、信任拒绝审计、路径穿越拒绝）。
- `cargo test -p quest-engine -p efficiency-monitor -p mas-sched -p gea-activator -p nexus-hook` 0 失败；`nexus-app-server` 测试通过；`cargo check -p chimera-cli --tests` 通过。
- 修改过的 L9/app-server crate `clippy -D warnings` 通过；`scripts/check_dependency_rules.sh` 通过（48/48、向上 0、`chimera-mas` 11/16）。
- `scripts/check_l9_contracts.py --selftest` 与真实检查通过；`scripts/gate_manifest.toml` 登记 G-176，`audit_gate_parity.py` 无 parity gap。
- 六个 L9 crate 合并回归 0 失败（仅既有 ignored）；`quest-engine` checkpoint/runtime、`mas-sched` 确定性回放、`chimera-mas` 生命周期与关闭、`nexus-hook` 策略与审计测试均通过。
- 崩溃矩阵证据：写临时文件前（非法 `quest_id` 在创建目录前拒绝）、写临时文件后/rename 前（`test_write_atomic_cleans_temp_on_rename_failure` + 残留临时文件/孤立 sidecar 忽略）、rename 后（save/load 往返与并发保存最新可读）、旧格式写失败（`test_legacy_write_failure_preserves_no_new_envelope`，失败不落新 `.cpk`）、进程被强杀（`tests/process_crash.rs` + `checkpoint_crash_helper`，强杀后最新有效检查点可加载且校验通过）。
- 新增 `crates/chimera-mas/tests/agent_runtime_e2e.rs`：spawn→start→complete→drain、cancel 后 Terminated 可查询再清理、monitor 取消可等待、显式 `AgentRunner` 驱动委托、未注入 runner 返回 `MasError::RunnerNotConfigured`；`chimera-cli` 测试验证组合根共享协调器上 spawn/inspect/list/cancel 读写真实快照。
- 稳定性复跑：`process_crash` 20/20 通过；`agent_runtime_e2e` 20/20 通过（2026-12-19 本机）。
- 覆盖率采集尝试：`cargo llvm-cov -p quest-engine --lib --tests --jobs 2 --no-report` 在本机 Windows GNU 失败（构建脚本无法执行，`os error 193`），未取得本地覆盖率；由 CI 覆盖率 job 裁决，不伪造百分比。
- W7 旧日志边界：`ShadowDecision::Claim.input`/`Renew.peer_id` 缺失时保持 `None`，`ReplayReport` 输出 `unreplayable` 与 `replayable=false`；`legacy_log_without_claim_input_reports_not_replayable` 与 `mas-sched` 全套（43 单测 + 8 属性 + 6 不变量）通过。新增 `SimplePeerScheduler::stats_snapshot()` 暴露 claim 拒绝原因、续期/移交拒绝、过期回收、租约与 `peer_limits` 规模；`peer_limits` 无硬上限的后续治理已在代码注释登记，不宣称已解决。
- W9 冲突收口：C-01~C-10 逐条更新于本 ADR、v3.4 蓝图顶部注记与 `CODE_WIKI.md`（L9 依赖清单、Hook 声明式 argv/静态校验/有界审计、事件生产者与 `VariantApproved` 无合成路径，`wal.rs` 已物理退役；`long_term_credit.rs` 悬空章节引用已清理）。
- 本机 `cargo bench -p quest-engine --bench checkpoint_bench --profile bench-lite`（sample=10, 1s）：`checkpoint_save/10` ≈ 6.3ms、`checkpoint_save/100` ≈ 6.7ms；仍高于历史旧格式基线，阈值需在稳定机器上重采校准，不得作为已达标性能结论。
- 同轮 `dag_bench`/`ttg_select`（bench-lite）：`dag/topo_order` linear/1000 ≈ 228µs、diamond/1000 ≈ 886µs、fanout/1000 ≈ 162µs；`select_mode` simple/medium/complex ≈ 171ns/413ns/1.42µs；`evaluate_complexity/20` ≈ 1.37µs。仅作本机采样记录，不替代 CI 稳定基线。
- 同轮 `gate_compute`（gea-activator, bench-lite）：`gate_compute_with_norms/512d_clv` ≈ 217ns、`activate_dense/128_experts_512d` ≈ 2.0µs、`activate_eviction_saturated` ≈ 6.69µs、`resolve_conflicts/128_mixed` ≈ 15.4µs、`resolve_conflicts/128_high_overlap` ≈ 19.2µs、`resolve_conflicts/512_high_overlap` ≈ 74.9µs；仅本机样本，未做与基线回退对比的门禁结论。

## 4. 取舍与后续

- 未把持久 outbox 与独立 `QuestCommand` 公共命令枚举落入本 ADR 的实施切片；`StopPolicyPort` 与 `ExperienceCardSource` 已作为 L9 端口落地并由运行时按注入结果发布事件，后续仅剩宿主完整接线。三入口仍各自构造其所需引擎视图（TUI 带检查点），完全单引擎统一属后续增量。
- 未改动 L0 `Quest` 字段、未新增 `NexusEvent` 变体、未触碰 `UNLEARNABLE_SECURITY_RULES`。
- 回滚：各实施提交独立；检查点过渡双写允许旧二进制回退；状态/调度/GEA/Hook 改动无磁盘格式依赖。

## 5. 回滚触发

出现正常流程终态事件缺失/重复、恢复失败率非 0、TUI/宿主任务无法取消、Hook 合法命令大面积误拒，或依赖门禁抬升时，按对应实施提交 revert，并保留 `.cpk`/旧检查点文件不删除。
