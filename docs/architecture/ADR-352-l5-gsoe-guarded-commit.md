# ADR-352：GSOE 唯一安全提交与数值边界（gsoe-evolution Task 5）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-12
- 关联：ADR-349（DEC-L5-09 决策 2「L5 只做领域适配」与决策 3「R2 冻结不扩大」）、ADR-342（DEC-L5-03 正式验证归 L4、证据绑定 proposal、breaker 先观察）、ADR-343（DEC-L5-04 候选 CI 隔离）、ADR-334（L5 W0 缺陷修复裁决，evolve_once 拆 propose/commit）；实现提交 `d1f69f1b`（feat(gsoe-evolution): Task5 GSOE 唯一安全提交与数值边界(D-05/06/14/19)）；契约测试 `crates/gsoe-evolution/tests/guarded_commit_contract.rs`

## 背景

ADR-349 以红灯契约测试 `guarded_commit_contract` 冻结了 gsoe-evolution 的提交面失败边界。审查（诊断编号 D-05 / D-06 / D-14 / D-19）暴露四类缺陷：

1. **公共进化入口不唯一**：存在绕过 formal gate 与 breaker 的裸 `evolve_once` 公共路径——任何调用方都可以不采集形式化证据、不经熔断器观察就推进世代。
2. **构造器静默回退**：`new` 在配置非法时静默回退到 `EvolutionPolicy::default()`，把「配置错误」伪装成「正常进化」。
3. **配置开关错位**：形式化验证开关 `enable_formal_verification` 挂在引擎级 `GsoeConfig` 上，但实际生效点在 AEGIS Critic 内部——引擎侧存在「看着能关、实际不生效」的假开关。
4. **数值边界缺失**：NaN / ∞ 的选择压力可穿过校验（NaN 与任何值比较恒为 false）；超大 `rollout_count` 未被上界拒绝，可触发 `Vec::with_capacity` 级别的内存放大。

此外，AEGIS Critic 的接受臂只输出「被接受的候选 spec」，**不携带任何 CI 证据**，下游组合根无从判断该候选是否真跑过回归——且一旦被接受即存在被自动 promote 的风险。

## 决策

1. **公共进化入口唯一化为 `evolve_once_guarded`。** 完整流程固定为 propose（纯计算，零状态变更）→ collector.collect（证据采集）→ commit（绑定校验 → breaker 观测 → Strict 门禁裁决 → 同步提交 + 事件）。**不存在绕过 formal gate / breaker 的公共路径**；公共 `evolve_once` 已删除。
   - 代码证据：`crates/gsoe-evolution/src/engine.rs:445-454`（`pub async fn evolve_once_guarded`）、`crates/gsoe-evolution/src/engine.rs:377-381`（`fn propose_evolution` 自述「零状态变更」）、`crates/gsoe-evolution/src/engine.rs:29-34`（模块头「唯一安全提交」声明）。

2. **提交阶段同步化，半提交窗口按构造消除。** `apply_commit`（内存变更）与 `publish_commit_events`（事件发布）之间**零 `.await`**；调用方取消只可能发生在提交函数返回之前（尚无副作用）或之后（提交与事件已完整落地），「状态已变更但事件未发布」的窗口不存在。事件发布用 `publish_blocking`（§4.4 反模式 8），发布失败仅 warn 不阻断进化。
   - 代码证据：`crates/gsoe-evolution/src/engine/commit.rs:1-29`（模块头 D-06 半提交窗口消除说明）、`crates/gsoe-evolution/src/engine/commit.rs:62-92`（`fn apply_commit`）、`crates/gsoe-evolution/src/engine.rs:238-251`（`pub async fn commit`：`apply_commit` → `publish_commit_events` 无 await 夹层）。

3. **拒绝路径在任何状态变更之前发布 Critical 审计事件。** formal gate 拒绝 → `FormalVerificationFailed`；breaker 拒绝 → `ShadowBreakerTripped`。此时 `generation` / `current_policy` / 信号计数均未变更。
   - 代码证据：`crates/gsoe-evolution/src/engine.rs:273-283`（两条拒绝路径）、`crates/gsoe-evolution/src/engine.rs:319-351`（`publish_formal_failures` / `publish_breaker_trip`）。

4. **breaker 先观察、后裁决门禁。** `breaker.observe(&observed)` 在 `gate.evaluate(&evidence)` **之前**执行——被拒绝的证据也必须进入熔断器观测，否则「连续拒绝」这一退化信号会被门禁提前短路掉。
   - 代码证据：`crates/gsoe-evolution/src/engine.rs:269-272`（observe → evaluate 顺序）。

5. **构造器显式失败：`try_new` 取代静默回退的 `new`。** `try_new(config)` 先 `config.validate()?` 再 `config.to_initial_policy()?`，非法配置返回 `GsoeError::ConfigError` / `InvalidPolicy`，绝不构造出「拿着默认策略的引擎」。便捷构造器 `with_event_bus` 保持 `-> Self` 签名（既有装配面不变），内部转调 `try_new`，失败时 **panic**（fail-loud，非法配置属程序员错误）。
   - 代码证据：`crates/gsoe-evolution/src/engine.rs:121-134`（`pub fn try_new`）、`crates/gsoe-evolution/src/engine.rs:136-151`（`with_event_bus` 的 panic 语义与「不用 `.expect()` 以规避 expect_used lint」说明）、`crates/gsoe-evolution/src/engine.rs:647-670`（`test_try_new_rejects_invalid_config_without_fallback`）。

6. **`enable_formal_verification` 归位 `AegisCriticConfig`，从 `GsoeConfig` 移除。** 引擎配置不再含任何形式化验证开关——「看着能关实际不生效」的假开关消失。`AegisCriticConfig` 局部管理 M0 守卫开关与反奖励黑客 tolerance（默认 2.0），提供 `new()`（M0 启用，fail-closed）/ `m0(bool, f64)` / `testing_disabled()` 三种构造。
   - 代码证据：`crates/gsoe-evolution/src/config.rs:20-36`（`GsoeConfig` 五字段，**不含** formal 开关；注释自陈「Task 5 配置开关归位」）、`crates/gsoe-evolution/src/aegis/critic.rs:84-89`（`AegisCriticConfig` 两字段）、`crates/gsoe-evolution/src/aegis/critic.rs:91-129`（三种构造）、`crates/gsoe-evolution/src/aegis/critic.rs:309-316`（`run_m0_guard` 的开关短路点）。

7. **NaN / ∞ 与超大 rollout 在配置边界 fail-closed。** ① 选择压力必须 `is_finite()` 且非负——**`is_finite` 先行**（NaN 与 ±∞ 的任何比较都为 false，单写 `< 0.0` 会让 NaN 漏过）；② `default_rollout_count` 必须 `≥ 2` 且 `≤ MAX_ROLLOUT_COUNT`（65536，超限是内存放大攻击面，`Vec::with_capacity(u32::MAX)` 会直接 OOM）；③ `max_generation` 不得为 0；④ 候选策略在 propose 边界二次显式校验（策略字段公开可写，变异/注入路径不能只依赖构造器）。
   - 代码证据：`crates/gsoe-evolution/src/config.rs:13-18`（`MAX_ROLLOUT_COUNT = 65_536` 及其内存边界理由）、`crates/gsoe-evolution/src/config.rs:61-70`（`is_finite` 先行 + WHY 注释）、`crates/gsoe-evolution/src/config.rs:79-94`（rollout 上下界）、`crates/gsoe-evolution/src/config.rs:95-99`（`max_generation` 非零）、`crates/gsoe-evolution/src/engine.rs:419-427`（propose 边界候选二次校验）。

8. **AEGIS 接受臂改为 `AcceptedCandidate { spec, evidence }`，不自动 promote。** 证据只能在 Critic 内部经 `CandidateBinding::materialize` **真实物化**后生成（`CandidateCiEvidence::from_materialized_binding`），Err 臂为 fail-closed 防御位——证据构造失败即拒绝该候选。接受臂携带候选 spec 与物化绑定的 CI 通过证据，供调用方走**灰度登记**（`SpecRegistry::set_candidate`），**不得自动 promote**：active 版本保持不变，promote 须经独立治理步骤。
   - 代码证据：`crates/gsoe-evolution/src/aegis/critic.rs:46-57`（`struct AcceptedCandidate { spec, evidence }` 及其「不得自动 promote」自述）、`crates/gsoe-evolution/src/aegis/critic.rs:255-281`（CI 通过 → 物化证据 → 构造 `AcceptedCandidate`；Err 臂转拒绝）、`crates/chimera-cli/src/composition.rs:455-481`（`register_aegis_candidate`：登记谱系 + `set_candidate` 绑证据，**不 promote**）、`crates/gsoe-evolution/src/aegis/critic.rs:60-66`（`CriticVerdict.accepted: Option<AcceptedCandidate>`）。

9. **单 lineage 约束保留。** 多候选通过时仅取首个——已有接受变体时，后续候选直接拒绝，不再跑昂贵 CI。
   - 代码证据：`crates/gsoe-evolution/src/aegis/critic.rs:231-239`（单 lineage 拒绝臂）。

10. **R2 冻结不扩大。** `evolve_once_guarded` 是 L3 进化主路径（基于执行反馈），不在冻结范围；R2 路径（GSOE×AutoDPO 约束 RL）在 FormalVerifier 落地前完全不存在于运行时，debug build 中 `cfg!(feature = "r2_path")` 命中即 panic。
    - 代码证据：`crates/gsoe-evolution/src/engine.rs:17-28`（R2 冻结声明与本文件路径的边界）、`crates/gsoe-evolution/src/engine.rs:382-394`（debug_assertions + panic 的运行时检测）。

## 备选方案

- **保留公共 `evolve_once` 并标注「仅测试用」**：放弃。公共路径一旦存在就会被生产代码使用——「约定不用」不构成门禁，绕过 gate 的通道即重新打开。
- **`new` 在非法配置时 panic 而非返回 `Result`**：放弃。panic 只适合程序员错误，会把配置文件的运行时错误（如从 TOML 读入的 NaN）变成进程崩溃；`try_new` 给出可传播的错误面，`with_event_bus` 的 panic 只是为保留既有 `-> Self` 装配签名的折衷。
- **把 formal 开关保留在 `GsoeConfig` 并在引擎侧真正接线**：放弃。开关的生效点在 Critic 内部（`run_m0_guard`），引擎侧接线会产生第二处状态源；「两处状态」必然漂移。归位到唯一生效点是更小的改动面。
- **NaN 校验改为 `!(x > 0.0)`**：放弃。`NaN > 0.0` 为 false，故 `!(x > 0.0)` 为 true —— 看起来「拒绝非正」实际放行 NaN。必须显式 `is_finite()`。
- **rollout 超限时静默 clamp 到 `MAX_ROLLOUT_COUNT`**：放弃。静默 clamp 让配置错误不可见，且改变了用户声明的采样规模（GRPO 组大小影响优势估计），属语义变更而非边界保护。显式拒绝才是 fail-closed。
- **接受臂继续只输出 spec，由调用方自行重跑 CI 取证据**：放弃。证据必须在 Critic 内部物化（临时工作区 + 工作树指纹绑定），调用方事后重跑得到的是**另一次**运行的证据，与本次裁决无绑定关系。

## 迁移与回滚

- 本 ADR 对应实现提交 `d1f69f1b`。**破坏性变更面**：公共 `evolve_once` 移除、`GsoeConfig::enable_formal_verification` 字段移除、`GsoeEvolutionEngine::new` 改为 `try_new`（返回 `Result`）。三者均属编译期可见的破坏性变更，调用方在同批内改完（`crates/gsoe-evolution/src/lib.rs` 的 re-export 与 prelude 同步更新）。
- SQLite schema 零变更；事件面零变更（`GsoePolicyUpdated` 与 `EvolutionTriggered` 双事件契约保留，首事件为 `GsoePolicyUpdated` 的既有断言不变）。
- `GsoeConfig` 的 `enable_formal_verification` 移除后，旧配置文件若含该字段——该结构以 serde 默认值处理缺失字段（`#[serde(default)]` 语义由结构体定义决定），**多余字段**的处理取决于 serde 是否开启 `deny_unknown_fields`；本结构未开启，故旧配置文件反序列化**忽略**多余字段、不报错。
- 回滚方式：revert `d1f69f1b`。回滚后 `guarded_commit_contract` 转红（该测试是本决策的回归锁），且公共裸路径重新出现——回滚须连带登记 ADR-349 的契约测试失败结论。

## 后果

- **正向**：GSOE 的进化提交获得唯一入口与全-or-nothing 结构锁——「跳过形式化验证推进世代」在类型层面不再可能。配置错误与数值异常在边界处显式失败，不再以「默认策略」或「静默 clamp」伪装成正常运行。接受臂携带真实物化的 CI 证据，灰度登记有据可依，且**active 版本不会被自动替换**（promote 保留为独立治理动作）。
- **负向**：`try_new` 返回 `Result` 使构造路径多一个错误分支，既有装配点需改写；`with_event_bus` 在非法配置下 panic（fail-loud），若配置文件被外部改坏会以 panic 而非优雅降级呈现——这是刻意选择（非法配置属程序员错误），但运维侧需知晓。`MAX_ROLLOUT_COUNT = 65536` 是硬上界，超限配置从「能跑」变为「不能跑」，属有意的资源边界收口。
- **与 ADR-353 的关系**：本 ADR 的 `commit_for_persistence` 返回 `CommitReceipt`（内存态已提交、事件**待发布**），供有 store 的调用方执行「落盘 → 发布 → 置标」三段序；该持久化机制与 pending proposal 不持久化的语义在 ADR-353 中登记。
