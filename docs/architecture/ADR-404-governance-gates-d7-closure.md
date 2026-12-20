# ADR-404 · 治理门禁 D7 清零：fn 拆分与四账本复核收口

> Status: **Accepted（2026-12-20）**
> 变更 ID：`governance-gates-d7-closure` ｜ 分支：`worktree-l9-quest-round1` ｜ 基线：`78397829`（L9 Round 3 收口后）
> 上游：`docs/reports/L9-initial-diagnosis-and-refactor-directions_2026-12-18.md` §1.2 D7（治理门禁清零 · P0 前置）、§2.2 门禁实跑红线清单
> 相关 ADR：ADR-033 / ADR-177 / ADR-188 / ADR-199 / ADR-213 / ADR-220 / ADR-310 / ADR-311 / ADR-312 / ADR-329 / ADR-334 / ADR-344 / ADR-400 / ADR-402 / ADR-403
> 证据：`docs/reports/d7-governance-gates-closure-2026-12-20.md`

## 0. 取号证据

- 分支 `worktree-l9-quest-round1` 磁盘现取 `docs/architecture/ADR-*.md` 最大主编号 = **403**（ADR-402/403 为 R3 同批落盘）；`ADR-404` 无文件占用，`docs/` / `scripts/` 全域 grep 0 命中。
- `docs/architecture/adr_index.md` 追加「2026-12-20 · 治理门禁 D7 清零」登记段（`adr_index_sync.py` rc=0）。

## 1. 背景

L9 初始诊断（2026-12-18）把 **D7「治理门禁清零」列为 P0 前置**（"所有代码改动的先决条件"），但 R1/R2/R3 均因范围纪律未处理，其中 `audit_fnlen` 因 `quest-engine::runtime` 拆分后又新增 1 个 NEW 而恶化。本轮开工实测六门仍红（均为阻塞门，见 `scripts/gate_manifest.toml`）：

| 门 | 脚本 | 开工实测（基线 `78397829`） |
|---|---|---|
| G-fnlen | `scripts/audit_fnlen.py --check` | rc=1：3 NEW（`commands/evolve.rs::execute` 202、`commands/mod.rs::dispatch` 243、`quest-engine/src/runtime.rs::spawn_quest_lifecycle_bridge_inner` 232）+ 1 GROWTH（`composition.rs::build_with_sharding` 230→269） |
| G-105 | `scripts/check_l0_pubfn_ratchet.py` | rc=1：6 NEW（`spec/workflow_contract::{as_str×3,new×3}`；live=344 listed=338） |
| G-91 | `scripts/check_contract_consumers.py` | rc=1：27 GAP + 18 STALE（defs=313 baseline=163 gaps=172） |
| G-123/124 | `scripts/check_contract_zero_consumers.py` | rc=1：15 violations（NEW 9 / STALE 3 / UNREGISTERED 2 / CLAIM 失配） |
| G-66/67 | `scripts/check_event_ownership.py` | rc=1：2 GAP-E（`AffinityUnknownField`、`VariantApproved`，prod_ctor=0 未登记） |
| G-51/53 | `scripts/check_impl_maturity_claims.py` | rc=1：`nexus-contracts.NOT-IMPL-CN=3`（`workflow_contract.rs:367/376/387` 叙述性「未实现本入口」）+ 1 STALE（`chimera-mas.PLACEHOLDER-CN=2` 实测 0） |

另在验证 `r2_unfreeze` 特性时发现既有测试编译错误：`crates/chimera-cli/tests/l5_workflow_e2e.rs:434` 以 `EventBus` 调用要求 `WorkflowPlaneEnv` 的 `WorkflowPlane::new`（与上列六门无关的既存债）。

## 2. 决策

- **D1（G-fnlen）拆 4 个超 200 行函数（行为等价，零公开 API 变更）**：
  - `quest-engine/src/runtime.rs::spawn_quest_lifecycle_bridge_inner` 232 → **79 行**（+ 私有事件处理器 `bridge_on_quest_created` 27 / `bridge_on_checkpoint_loaded` 23 / `bridge_on_quest_progress` 61 / `bridge_on_quest_completed` 86；`subscribe-before-spawn`、锁不跨 await、无端口不合成事件、lag 对账语义全部原样保留）；
  - `chimera-cli/src/commands/evolve.rs::execute` 202 → **139 行**（+ 私有 `load_evolution_request` 13 / `run_operator_stage` 20 / `run_improvement_stage` 25 / `run_aegis_stage` 20 / `print_evolution_summary` 20；严格门 `?` 传播与首点 hydrate/尾点 flush 顺序不变）；
  - `chimera-cli/src/commands/mod.rs::dispatch` 243 → **198 行**（+ 私有 `dispatch_exec` 57 / `dispatch_wiki` 42；权限门、`shutdown_shared_tool_plane`、`exec_exit_code`/`std::process::exit` 文案不变）；
  - `chimera-cli/src/composition.rs::build_with_sharding` 269 → **149 行**（+ 私有 `build_event_bus` 48 / `quest_engine_from_env` 14 / `assemble_tool_runtime_chain` 33 + `ToolRuntimeAssembly` DTO / `resolve_cross_vendor_providers` 20 / `build_evolution_orchestrator` 25（cfg r2_unfreeze）/ `build_workflow_plane` 6；sharding→logger→WAL→critical 旁路→hook 注册文本锁窗口顺序与 `r2_island_repayment`/`r2_unfreeze` cfg 占位保持不变）；
  - 台账：`scripts/fnlen_baseline.txt` **只删 1 行**（`composition.rs::build_with_sharding|230`，拆分后不再命中）→ measured 8→4、baseline 5→4；其余 4 条既有登记不动；`--emit` 会冲掉手写「合流裁决」注释因此不重刷。
- **D2（G-105 `l0_pubfn_freeze.txt`）**：6 个 `workflow_contract::{as_str×3,new×3}` 均为 `DagId/NodeId/WorkflowRunId` 的 ID newtype 公共契约（生产消费面：`chimera-cli/evolve.rs`、`commands/wiki.rs`、`composition.rs`、`repo-wiki` workflow port、L5 driver/registry；删 `as_str` / 收窄可见性不可行）。按复核后追加 6 行并逐行附理由；live=344 = listed=344。
- **D3（G-91 `contract_consumer_baseline.txt`）**：
  - 删除 18 条 STALE（`BoxFuture/HarnessSpec/NodeId/NodeSpec/Recoverable/RecoveryStrategy/ResourceClass/RetryPolicy/Workflow* 10 条`，已达 ≥2 消费者）+ 1 条重复 `CertifyPayload`；更新过时注释（"以下 12 个 workflow_*"→ 留 3 个仍 <2 消费者待接线）。
  - 27 个 GAP 经审计逐名复核后**带理由追加**（按定义模块分组：`spec/tool_admission` 8 个引 ADR-310 D5、`spec/knowledge` 6 个引 ADR-344 D1、`formal_dtos/formal_props` 5 个 A6、`tool_name` 2 个 W1/L2 §6.1、`variant` 1 个 ADR-051/049、`protocol/app` 1 个 WI-01/23、`core_domain/rl_types/token_evidence` 4 个）；每条理由含"单/零消费者原因 + 计划消费方或既有边界"。`baseline 172 == gaps 172`。
  - 全量证据表（定义 file:line、职责、消费数、理由）见收口报告 §3 与 `scripts/contract_consumer_baseline.txt` 行尾注释。
- **D4（G-123/124 `contract_zero_consumer.txt`）**：随 D3 后执行 `py -3 scripts/check_contract_zero_consumers.py --write` 重建机器派生台账（rows=80；CLAIM 由脚本重算：`defs=313 zero=80 one=92 ge2=141 gap=172 baseline=172 sum=OK`）；**禁止手改派生台账**。
- **D5（G-66/67 `event_ownership_baseline.txt`）**：按 ADR-188 决策 1 带证据追加 2 行（不新增/删除 `NexusEvent` 变体、不动 Critical 安全事件账本行）：
  - `VariantApproved` — `RESERVED-BY-ADR-400 D4/ADR-398 Q-R2-2/ADR-188 D1`：L10 合成路径已移除（不伪造 L5 基线）；消费方 `gsoe-evolution/operators/variant_subscriber.rs`；test_ctor=3。
  - `AffinityUnknownField` — `RESERVED-BY-ADR-334 F4/ADR-188 D1`：repo-wiki 原生产者已按 W0-F4 摘除（语义错配，`repo-wiki/src/lib.rs:202`）；`mca-gateway`（GATED，ADR-177）仅注释声明未构造；test_ctor=1。
  - 同步 footer 手抄计数：`133 owned / 17 without` → `132 owned / 18 without`；人工判定前缀行数注释 `现 2 行` → `现 4 行`（D5 新增 2 行均带 `RESERVED-BY-ADR-*` 前缀，2+2=4；复核修复见 §3 后注）。
- **D6（G-51/53 `impl_maturity`）**：`workflow_contract.rs:367/376/387` 是 `WorkflowTask` 双入口默认拒绝的**语义描述**（默认返回 `Permanent` 拒绝，行为锁 `crates/nexus-contracts/tests/workflow_contract.rs` 精确断言错误文本 `permanent failure: task is not CPU-executable`），非本 crate 未完工桩；按既有先例（`impl_maturity_baseline.txt` 注：gqep `scheduler.rs:114` 叙述性假阳性「同批措辞清偿」；脚本 NEGATION 注：假阳性「reworded at the source instead」）在源头改写为「未提供实现的入口…」「handler 未提供本入口实现」，**不新增 allowance 行**；删除 STALE 行 `chimera-mas.PLACEHOLDER-CN=2`（实测 0）。
- **D7（附带修复）**：`crates/chimera-cli/tests/l5_workflow_e2e.rs` 的 `WorkflowPlane::new` 改为 `WorkflowPlaneEnv::from_config(&ChimeraConfig::default(), bus)`（仅测试文件；使 `--features r2_unfreeze --tests` 可编译，得以验证 D1 的 evolve 拆分）。
- **D8（边界与回滚）**：不新建 crate；不改 `NexusEvent` 变体集与 `CRITICAL_MPSC_VARIANTS`；不改 L0 closed 枚举、L0 核心领域类型字段；不触碰 `UNLEARNABLE_SECURITY_RULES`；不改 `.github/workflows`；不改门禁脚本判定逻辑（除零改动）；所有台账只做「删 STALE/带复核理由追加/D4 机器重建」三类动作。按工作包分步提交，可单提交 `git revert`；纯内存/文档，无数据迁移。

## 3. 验证证据

| 验证项 | 结果 |
|---|---|
| `py -3 scripts/audit_fnlen.py --check` | rc=0：`measured >200-line fns: 4; baseline rows: 4`（`[OK]`） |
| `py -3 scripts/check_l0_pubfn_ratchet.py` | rc=0：`live=344 listed=344` |
| `py -3 scripts/check_contract_consumers.py` | rc=0：`defs: 313 (baseline: 172; gaps<2: 172)` |
| `py -3 scripts/check_contract_zero_consumers.py`（`--write` 后） | rc=0：`defs=313 zero=80 one=92 ge2=141 gap=172 baseline=172 rows=80 sum=OK` |
| `py -3 scripts/check_event_ownership.py` | rc=0：`variants=150`、`有生产态构造 132 / 无 18 / 账本 18` |
| `py -3 scripts/check_impl_maturity_claims.py` | rc=0：`WIP markers 77 across 12 crate(s); baseline rows 20` |
| 六门 selftest | `check_l0_pubfn_ratchet --selftest` rc=0；`check_contract_consumers --selftest` rc=0；`check_contract_zero_consumers --selftest` rc=0（32 断言）；`check_event_ownership --selftest` rc=0（24 checks）；`check_impl_maturity_claims --selftest` rc=0（9 类标签 + 四裁决）；`bash scripts/test_fnlen_smoke.sh` rc=0 |
| 代码回归 | `cargo test -p quest-engine -p nexus-contracts` rc=0；`cargo test -p chimera-cli` 全量 rc=0；`--features r2_unfreeze` 三测（`evolve_gated_surfaces`/`evolve_state_persistence`/`l5_workflow_e2e`）rc=0；`--features r2_island_repayment --test hook_wiring` rc=0 |
| 静态 | `cargo fmt -p quest-engine -p chimera-cli -p nexus-contracts -- --check` rc=0；`cargo clippy -p quest-engine -p chimera-cli -p nexus-contracts --all-targets -- -D warnings` rc=0 |
| 其它门 | `check_composition_root.py` / `check_dependency_rules.sh` / `adr_index_sync.py` / `check_doc_consistency.ps1` 等 rc=0（详见收口报告） |

> **独立审查复核注记（2026-12-20）**：CodeReview 子代理对未提交 diff 独立审查结论 APPROVE_WITH_NITS（0 P0/P1/P2），3 条 P3 已修：① D5 人工判定前缀行数注释 `现 3 行` → `现 4 行`（D5 新增 2 行均带前缀，2+2=4）；② 本 ADR 引用的收口报告随文档批落盘（`docs/reports/d7-governance-gates-closure-2026-12-20.md`）；③ `contract_consumer_baseline.txt` 尾行缺换行已补 LF。

## 4. 回滚

- 触发条件：六门任一 rc≠0 或 selftest 失败；功能回归失败；clippy/fmt rc≠0；事件不变量（Critical 安全账本行/事件变体计数）被误改。
- 回滚粒度：按提交逆序 `git revert`（D1 拆分 / D2 / D3+D4 同提交 / D5 / D6 / 文档批）；`contract_zero_consumer.txt` 必须随 `contract_consumer_baseline.txt` 同 rollback（由 `--write` 再生，禁止手改）；`fnlen_baseline.txt` 中 R3 手写「合流裁决」注释按原文保留。

## 5. 后续

- 27 个 GAP 的**计划消费方接线**（L7 `gqep-executor` 接 `tool_admission`（ADR-310 §8 P-B）、`gqep` 接 `tool_name` 解析、L10 `KnowledgePorts` 写装配接 `IdempotencyKey`、L5 `gsoe` AEGIS 接 `VariantId`、RL 训练面接 `PrefetchStrategy` 等）仍属后续跨层任务；本轮只做复核登记，不改消费面行为。
- `mca-gateway` 真实产出 `AffinityUnknownField`、L5 真实基线产出 `VariantApproved` 需独立 ADR / 真实流量（ADR-188 决策 1）；若接线，须同步在 `event_assembly_gated.txt` 与 `event_ownership_baseline.txt` 双向删行。
- 既有 4 条 fnlen 登记（`chimera-tui pipeline.rs::new_internal 465`、`hcw-window compressor.rs::compress 222` 与 2 条测试侧）保留为下一批拆分候选。
