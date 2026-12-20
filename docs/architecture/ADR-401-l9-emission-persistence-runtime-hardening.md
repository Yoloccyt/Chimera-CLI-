# ADR-401 · L9 终态发布位图、检查点写入顺序与运行时/Hook/监控加固

> Status: **Accepted（2026-12-19）**
> 变更 ID：`l9-quest-layer-refactor-r2` ｜ 分支：`worktree-l9-quest-round1` ｜ 基线：`d078562b`（ADR-400 首批之后）
> 相关：ADR-400（L9 首批）、ADR-398（L8/L9/L10 边界）

## 1. 背景

ADR-400 首批交付后，深度复核发现第二批结构性缺口：

1. `QuestSlot::terminal_emitted` 同时表示“终态预留”和“终态事件已发布”；锁内预留后锁外发布失败（如 `update_task_status` 进度 `?`、`cancel_quest` 首事件、`ExecutionCompleted`）会留下终态但事件永久缺失，且重复命令不再重试。缺失 Quest 的 `complete_quest` 还会伪造 `ExecutionCompleted`。
2. `CheckpointManager::save_blocking` 先写 `.bin` 再写 `.sat`，崩溃窗口可能让旧读者看到“新 `.bin` + 旧/缺失 `.sat`”；`decode_envelope` 未校验 `schema_version`；恢复未携带 revision/终态发布位图。
3. `StopPolicyPort`/`ExperienceCardSource` 仅测试实现，生产三入口使用无端口运行时；`QuestRuntime::shutdown` 只 abort 不等待；生命周期桥遇 `SlowConsumerDropped` 直接丢事件。
4. `EfficiencyMonitor` 订阅任务无句柄不可取消；悖论 JSONL 在消费路径同步写；`MonitorConfig` 缺 `serde(default)`。
5. `HookPolicy` 仅拒绝 `..`，绝对路径/分隔符可借 basename 绕过；总预算超时未审计；`HookAudit` 无界 O(n) 淘汰且无 dropped 计数；`HookExecutor::new` 默认 Noop sink。
6. MAS 心跳表只增不减，终态/取消/销毁不清理，`shutdown` `try_lock` 可能跳过；GEA 缓存过期项不主动清理；调度 `replay` 的 `original` 参数静默未用。

## 2. 决策

- **D1 终态发布位图（R2-W1）**：`QuestSlot` 以 `TerminalEmissionState`（`quest_cancelled_required/sent`、`execution_completed_sent`、`quest_completed_sent`）替代布尔 `terminal_emitted`。锁内只预留位图，锁外按固定顺序发布并逐事件置位；`flush_pending_terminal_events`/`reconcile_pending_terminal_events` 支持失败补发且不重复。正常完成/失败顺序 `ExecutionCompleted → QuestCompleted`；取消顺序 `QuestCancelled → QuestCompleted(Cancelled)`；缺失 Quest 零事件。进度通知失败不阻断终态 flush。不新增持久 outbox，跨崩溃不承诺事件恰好一次。
- **D2 检查点顺序/版本/恢复元数据（R2-W2）**：legacy 双写固定先 `.sat` 后 `.bin`，再写原子 `.cpk`；任一步失败不留下新主文件错配。`decode_envelope` 校验 `schema_version == 2`，未知版本返回 `CheckpointUnsupportedVersion`。信封新增可选 `revision`/`terminal_emission`（`serde(default)`），恢复经 `load_latest_full_with_meta` 回填 `QuestSlot::restored_with_emission`。
- **D3 运行时端口与生命周期（R2-W3/W4）**：拆分 `runtime/ports.rs`，新增 `QuestRuntimePorts`（stop/card/memory_tidy）、`RuntimeStats`、`start_with_ports(bus,engine,config,ports)`、`shutdown_and_wait`。L10 `chimera-cli` 新增 `ParliamentStopPolicyAdapter`（适配 `ThreeFactorAdjudicator::adjudicate_stop`）与 `ExperienceCardBusSource`；`run`/TUI/app-server 使用注入端口，缺省不合成事件。生命周期桥 lag 时按引擎快照对账重建/清理桥接态并补发 pending 终态事件。TUI 协议模式复用共享 Quest 引擎视图。
- **D4 监控运行时（R2-W5）**：新增可取消等待的 `MonitorRuntime`/`start_event_runtime`；`start_event_subscriber` 保留为兼容分离入口。订阅路径 JSONL 改有界 `mpsc` 队列（默认 256，`MonitorConfig.jsonl_queue_capacity`，结构 `#[serde(default)]`）并行消费与阻塞写任务，满队列计 `jsonl_dropped` 不阻塞事件循环；`MonitorStatsSnapshot` 增加 `jsonl_dropped`；新增 `observe`/`evaluate_alerts` 规范入口。
- **D5 Hook 策略/审计补强（R2-W6）**：`HookPolicy::evaluate_program` 默认只接受单段 `Component::Normal` bare basename，拒绝绝对路径、Windows prefix、`/`/`\\`、`.`/`..`、空程序；命令解析改为直接 argv（简单引号，非 shell）。总预算超时、空命令、策略/沙箱/信任拒绝、spawn 失败/超时均写审计；Pre 失败置 `interrupted=true`。`HookAudit` 改 `VecDeque` 有界缓冲并暴露 `dropped()`；`HookExecutor::new` 默认 `TracingAuditSink`，`NoopAuditSink` 仅显式注入。
- **D6 MAS/调度/GEA 加固（R2-W7）**：MAS 心跳表改短锁 `std::sync::Mutex`，终态事件按 task 清理，取消/销毁/drain 按 agent 清理，新增 `shutdown_and_wait`；调度新增 `ShadowLog::replay_deterministic` 并显式保留 `replay(original)` 兼容参数语义；`mas-sched` 新增纯控制面 `plan` 模块（`ToolCallPlan` 校验、确定性拓扑波次、`ready_nodes`、`retry_decision`）；GEA `write_cache` 清理 TTL 过期项并保持采样最旧驱逐。
- **D7 门禁扩展（R2-W8）**：`scripts/check_l9_contracts.py`（G-176）新增 L10 growth 构造禁止、生产合成事件禁止、L9→L8 新增生产边冻结（仅允许既有 `chimera-mas→parliament`、`efficiency-monitor→decb-governor`）、终态状态机/契约测试存在性；`--selftest` 覆盖正例与四类反例。

## 3. 验证证据

- `cargo test -p quest-engine --lib --test terminal_contract --test state_kernel`：306+ 单测、终态/状态测试通过；新增位图/失败补发用例。
- `cargo test -p quest-engine --lib --test checkpoint --test persistence_v2 --test process_crash`：309 单测、19+3+1 集成通过；新增 `.sat` 先写失败阻断 `.bin/.cpk`、未知 schema 拒绝、信封元数据往返。
- `cargo test -p quest-engine --lib runtime::`：8 项通过；新增 lag 对账重建/清理与 `shutdown_and_wait`。
- `cargo check -p chimera-cli --lib --tests` 通过（L10 适配器/三入口端口接线编译）。
- `cargo test -p efficiency-monitor --lib`：165 项通过；新增旧配置缺省字段兼容测试。
- `cargo test -p nexus-hook --jobs 2`：38 项通过（含新增绝对路径/分隔符拒绝、审计溢出 dropped）。
- `cargo test -p chimera-mas --lib`：329 项通过；`cargo test -p mas-sched`：47+8+6 通过；`cargo test -p gea-activator --lib`：78 项通过。
- `py -3 scripts/check_l9_contracts.py --selftest` 与真树检查通过。

## 4. 取舍与后续

- 未建设持久 outbox；终态事件跨崩溃由状态快照/位图恢复对账，不承诺事件恰好一次。
- 真实 L7 子代理执行（Q-3）、OS 级沙箱、多进程检查点目录所有权仍属范围外后续 ADR。
- 旧 `.bin/.sat` 双写保留过渡周期；移除需独立 ADR。
- 本地覆盖率/完整 8 指标基线仍待稳定机器或 CI 采集，不伪造百分比。

## 5. 回滚

各步为独立提交，可单提交 revert；检查点回滚可置 `CHIMERA_L9_CHECKPOINT_LEGACY=0` 或 `with_legacy_compat(false)`，保留已写 `.cpk`/旧双写文件；不删除用户检查点目录。事件契约测试保留顺序与幂等断言，回滚不得删除断言换绿。
