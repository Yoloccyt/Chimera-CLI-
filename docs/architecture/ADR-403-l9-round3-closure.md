# ADR-403 · L9 Round 3 收口：运行时所有权、调度容量与注释纠漂

> Status: **Accepted（2026-12-20）**
> 变更 ID：`l9-quest-layer-refactor-r3` ｜ 波次：L9 Round 3 ｜ 分支：`worktree-l9-quest-round1` ｜ 基线：`719f27d1`（v2.9.30-omega）
> 上游：ADR-402（边界契约与延期项裁决）、`docs/reports/l9-refactor-execution-2026-12-19.md` §4、`docs/reports/l9-r2-execution-2026-12-19.md` §3
> 证据：`docs/reports/l9-round3-closure-report-2026-12-20.md`

## 0. 取号证据

- 分支 `worktree-l9-quest-round1` 磁盘现取：ADR-402 落盘前 `docs/architecture/ADR-*.md` 最大主编号 = 401；`ADR-402` / `ADR-403` 此前无文件占用，`docs/` 全域 grep 0 命中。
- `docs/architecture/adr_index.md` 已追加「2026-12-20 · L9 Quest Round 3」登记段（`adr_index_sync.py` rc=0）。

## 1. 执行摘要

Round 3 收口 R1/R2 遗留的两项结构性债务与注释漂移，全部路径可独立回滚：

- **R3-W1 单运行时所有权**：`AppContext` 持有进程内唯一 `QuestRuntime`（`OnceLock<Arc<QuestRuntime>>`）；`run` / TUI（普通+协议）/ `build_app_server` 统一经 `ensure_quest_runtime` 取用，命令层不再直启；`QuestBackend::with_engine_and_shared_runtime` 注入共享运行时。
- **R3-W2 调度声明表容量**：`mas-sched` 的 `peer_limits` 声明表硬上限 1024（`with_peer_capacity` 可配），满表拒绝**新** peer（复用既有 `DenyReason::QuotaExceeded` + 独立计数 `denied_peer_capacity`），既有 peer 重声明不受限、不淘汰已声明条目。
- **R3-W3 注释纠漂**：Q-R3-3 等 3 处（`auditor.rs` / `error.rs` / `engine.rs`）；附带修复既有 `state_kernel.rs` 格式漂移（fmt）。
- **R3-W4 门禁与文档**：G-176 新增运行时所有权守卫（含 selftest 反例）、ADR-402/403、`CODE_WIKI.md` §3.9 同步、收口报告。
- **验证**：L9 六 crate 回归 **1657 passed / 0 failed / 15 ignored**（基线 1651/0/15，新增 6 条全部通过）；`chimera-cli` 全量 **673 passed / 0 failed**；`mas-sched + nexus-app-server` 定向 **132 passed / 0 failed**；clippy（8 crate，`-D warnings`）/ fmt / 静态门禁全 rc=0；bench-lite 采样与覆盖率受限状态在收口报告如实登记。

## 2. 决策

- **D1（R3-W1）运行时所有权归位**：
  - `AppContext` 新增私有字段 `quest_runtime: OnceLock<Arc<QuestRuntime>>` / `quest_runtime_config: OnceLock<QuestRuntimeConfig>`，方法 `ensure_quest_runtime(engine: Arc<QuestEngine>, config, ports) -> Arc<QuestRuntime>`（幂等，首次调用启动并缓存；二次调用配置不一致仅 `warn!` 不二次启动）与只读 `quest_runtime()`。
  - `run.rs`：改为 `ctx.ensure_quest_runtime(Arc::new(engine.clone()), {ambient:false, lifecycle_bridge:true}, default_quest_runtime_ports(None))`。
  - `tui.rs`：普通模式传带检查点能力的派生视图 `Arc::clone(&engine)`（`with_checkpoint_capability` 与原 `ctx.engine` 浅共享状态，保留 Ambient 检查点能力，配置取默认）；协议模式传 `Arc::new(ctx.engine.clone())`；删除 `spawn_l9_sidecars`。
  - `composition::build_app_server(ctx)`：先 `ensure_quest_runtime(...)` 再 `QuestBackend::with_engine_and_shared_runtime(ctx.engine, ctx.bus, runtime)`。
  - `nexus-app-server/src/backend.rs`：`_runtime: Option<Arc<QuestRuntime>>`；新增 `with_engine_and_shared_runtime(engine, bus, runtime)`（不自启第二份运行时）；`new`/`with_engine`/`with_engine_and_ports` 保留为独立宿主兼容路径（组合根禁止调用）。
  - `QuestRuntimeConfig` 派生 `PartialEq, Eq`（供一致性校验）。
- **D2（R3-W2）`peer_limits` 容量治理**：
  - `scheduler.rs`：新增 `pub const DEFAULT_PEER_CAPACITY: usize = 1024`、`SimplePeerScheduler.peer_capacity`（默认 1024）、`with_peer_capacity(usize)`（`0` 钳到 `1`，与 `ShadowLog::with_capacity` 同先例）；`lib.rs` 再导出常量。
  - `claim_at` 判定顺序：时长 → 任务独占 → 并发配额 → **新 peer 容量**（`!peer_limits.contains_key(peer) && len() >= peer_capacity`）→ 限流 → 提交。容量拒绝以既有 `DenyReason::QuotaExceeded` 承载（L0 `DenyReason` 为 `l0_extensibility_class_freeze.txt` 冻结的 closed 枚举，不新增变体），并单计 `denied_peer_capacity`（不混入 `denied_quota_exceeded`）；拒绝发生在限流扣费前，不消耗频率窗口令牌。
  - `SchedulerStats` 新增 `denied_peer_capacity: u64`；`render_prometheus` 新增 `nexus_mas_sched_denied_peer_capacity_total`。
  - **不淘汰**任何已声明条目：保持 `declared_limit_is_retained_after_handoff_release_and_reap` 锁定的「空闲 peer 声明仍约束 handoff」不变量（评估过的 FIFO 淘汰方案因可被 distinct peer 洪泛挤掉目标声明、削弱 handoff 配额而被否决，见 ADR-402 D3）。
- **D3（R3-W3）注释纠漂**：`efficiency-monitor/src/auditor.rs` 预算纪律注释改指现行写侧入口（`record_consumption(&BudgetConsumption)` / `from_session_micro`；`spawn_cost_subscriber` 当前分支无生产调用点、仅测试/基准驱动；旧 `DecbCostCallback` 已按 ADR-399 D1 删除）；`quest-engine/src/error.rs` 的 `WalError` 标注 WAL 已按 ADR-400 D3 退役（保留兼容，无生产产出点）；`quest-engine/src/engine.rs` 卫星态桥归属注释改指 `quest-engine::runtime`。
- **D4（门禁与文档）**：`scripts/check_l9_contracts.py`（G-176）新增第 7 项：命令层生产代码（剥除行注释后）不得出现 `QuestRuntime::start*`；`composition.rs` 必须含 `ensure_quest_runtime`、`QuestRuntime::start*` 只允许 1 处（`ensure_quest_runtime` 内）、不得调用 `with_engine_and_ports(`；selftest clean fixture 与反例 5 同步。ADR-402/403、`adr_index.md`、`CODE_WIKI.md §3.9` 与收口报告同批落盘。
- **D5（验证与回滚）**：L9 六 crate 改动前后各跑一次全量；`chimera-cli`/`nexus-app-server`/`mas-sched` 定向与全量；`clippy -D warnings`（8 crate all-targets）；`cargo fmt --check`（触及 crate）；依赖铁律/组合根/门禁/文档一致性/ADR 索引；bench-lite 采样 + 覆盖率探针。纯内存状态，无磁盘格式与事件契约变更；分步提交可单提交 `git revert`。

## 3. 验证证据

| 验证项 | 命令 | 结果 |
|---|---|---|
| L9 六 crate 基线（改前） | `cargo test -p quest-engine -p efficiency-monitor -p mas-sched -p gea-activator -p nexus-hook -p chimera-mas --jobs 2 --no-fail-fast` | 73 suites / **1651 passed / 0 failed / 15 ignored** |
| L9 六 crate 改后 | 同上 | 74 suites / **1657 passed / 0 failed / 15 ignored**（+4 mas-sched 单测 +2 proptest） |
| `mas-sched` + `nexus-app-server` | `cargo test -p mas-sched -p nexus-app-server --jobs 2 --no-fail-fast` | 132 passed / 0 failed（含 `shared_runtime_injected_without_second_start`、`peer_capacity_*`、`peer_capacity.rs` 2 属性测试） |
| `chimera-cli` 库 | `cargo test -p chimera-cli --lib --jobs 2` | 311 passed / 0 failed（含 `composition_quest_runtime_is_shared_single_instance`、`run_reuses_context_owned_quest_runtime`、`tui_runtime_is_owned_by_app_context_and_shared`） |
| `chimera-cli` 全量 | `cargo test -p chimera-cli --jobs 2 --no-fail-fast` | 61 suites / **673 passed / 0 failed / 0 ignored** |
| Clippy | `cargo clippy -p quest-engine -p efficiency-monitor -p mas-sched -p nexus-app-server -p chimera-cli -p gea-activator -p chimera-mas -p nexus-hook --all-targets --jobs 2 -- -D warnings` | rc=0（2m37s） |
| Format | `cargo fmt -p quest-engine -p efficiency-monitor -p mas-sched -p nexus-app-server -p chimera-cli -- --check` | rc=0（含修复既有 `state_kernel.rs` 漂移） |
| G-176 契约门禁 | `py -3 scripts/check_l9_contracts.py` / `--selftest` | rc=0 / selftest passed（新增第 7 项 + 反例 5） |
| 依赖铁律 | `bash scripts/check_dependency_rules.sh` | rc=0（48/48；`chimera-mas` 11/16） |
| 组合根 / 门禁对拍 | `py -3 scripts/check_composition_root.py` / `scripts/audit_gate_parity.py` | rc=0（11 canonical / no parity gap） |
| 性能红线静态 | `py -3 scripts/check_perf_redlines.py --static-only` | rc=0（total=131 unknown=0；invariants PASS） |
| 手动冒烟 | `cargo run -q -p chimera-cli -- --version`；`CHIMERA_RUN_CHUNK_DELAY_MS=0 cargo run -q -p chimera-cli -- run "分析依赖并给出优化建议"` | `chimera 2.9.30-omega` rc=0；`run` rc=0，`QuestCreated` 已发布并输出 `[done]` |

## 4. 覆盖率与量化验收状态（如实登记）

- **覆盖率**：`cargo llvm-cov -p mas-sched --lib --tests --jobs 2 --no-cfg-coverage --no-report` 在本机 Windows GNU 复现既有 `os error 193`（`%1 不是有效的 Win32 应用程序`，rc=101），未取得本地覆盖率百分比；由 CI `coverage.yml` 裁决，不伪造数字。
- **性能基准**：`bench-lite` 采样（sample-size 10 / measurement 1s / warm-up 0.5s）覆盖 `gea-activator::gate_compute` 与 `quest-engine::{checkpoint_bench, dag_bench, ttg_select}`，读数见收口报告 §5。criterion 对照 `target/criterion` 中 12-19 旧存档 baseline 对 **未改动**的 `gea-activator` 打印“Performance has regressed”（+10%~+127%）：本轮 `gea-activator` 零源码改动，旧存档采样设置/机器状态未留档，不归因于 R3 改动，不改阈值/冻结表；仅作本机参考，待安静机器/CI 校准。`mas-sched` 无 criterion 靶（既有事实），W2 容量判定为 O(1) 检查，以单测/属性测试与计数守恒证据为准。

## 5. 回滚

- 触发条件：L9 六 crate 回归任一失败；`check_l9_contracts.py`（含 selftest）rc≠0；clippy `-D warnings` / fmt rc≠0；`AppContext::ensure_quest_runtime` 被绕过或运行时重复启动；`peer_limits` 计数不守恒。
- 回滚粒度：按提交逆序 `git revert`（R3-W1 / R3-W2 / R3-W3 / 文档批各自独立）；纯内存状态，无数据迁移；不删除用户检查点目录；不回改历史 ADR/报告原文。

## 6. 取舍与后续

- W1 契约：`ensure_quest_runtime` 首次配置生效；三入口进程内互斥（同进程多入口并发首调不在当前产品形态内）。
- W2 契约：满表拒绝而非淘汰（保 handoff 配额不变量）；容量不足时应显式调大 `with_peer_capacity` 或按 peer 生命周期治理（后续独立 ADR）。
- 未做（范围外，见 ADR-402 D4）：真实 L7 子代理执行、OS 级沙箱/进程树强制回收、跨进程共享检查点目录、持久 outbox、旧 `.bin/.sat` 退役、`HookSpec.argv` 字段化。
- 并行分支 `worktree-l9-quest-exec` 按 ADR-402 D7 登记为被弃尝试，不合入、不删除（待用户确认后退役）。
