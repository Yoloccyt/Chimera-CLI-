# ADR-397 · L8 状态/并发卫生、零拷贝扇出与 G-175 静态门禁（R2-T6 / R2-T8 / R2-T0·T9）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round2` ｜ 波次：L8 Round 2（Wave B / Wave C · F-08 / F-10 / F-11 / F-12）
> 上游：`task-9-brief.md` §5 / §7.2 ADR-397 纲要 ｜ 门禁：G-175 C4 / C5（`scripts/check_l8_governance_invariants.py`）
> 相关 ADR：ADR-046（决策 7 / INV-11）、ADR-064、ADR-187、ADR-386、ADR-388、ADR-393

## 1. 背景

1. **膜厚双真值源与 `load → store` 竞态**：`ImmuneSystem` 自持 `membrane_thickness: AtomicU8`，同时内部 `MembraneController` 也持有 `thickness: AtomicU8`，二者可分裂；`thicken`/`thin` 采用非原子 `load → store`，并发调节丢失更新；`assess_paradox_risk` 调节后二次读取厚度，并发下读到其他线程改写值。
2. **滑动窗口时钟冻结与乱序回拨**：`StabilityMirror` 以事件自带时间戳或最后到达时间评估窗口，长时间无新事件时 60s/10s 窗口被冻结；乱序旧事件经 `store` 回拨 `last_update_ts`，使已过期事件「复活」。Critical 膜档（6~7）下非关键 Normal 广播持续灌入镜像，形成探针正反馈失明。
3. **执行链与 `ReasoningState` 双轨漂移**：`ReasoningState` 七态转移表仅用于 proptest，未接入 `deliberate_with_policy` / `run_deliberation`；`DeliberationCache` 同 `proposal_id` 不同风险桶/内容反复插入会挤占其他提案槽位；`collect_opinions_filtered` 每次审议对每个角色深拷贝 `Quest`/`Proposal`（50 任务 × 5 角色）。
4. **多余宏依赖与门禁缺口**：`ModelJudge` 使用 `#[async_trait]`（每调用堆分配 boxed future），而原生 AFIT / 手写 boxed future 已可替代；上述五类病灶（C1~C5）均可通过编译与既有单测，缺乏机器防回潮门。

## 2. 决策

- **D1 单原子膜厚 + CAS 线性一致 + Critical 膜过滤（C5）**：删除 `ImmuneSystem.membrane_thickness` 重复字段，`MembraneController` 为唯一真值源（公开 `membrane_thickness()` 委托 `self.membrane.thickness()`）；`thicken`/`thin` 改为单条 `AtomicU8::fetch_update(AcqRel, Acquire, ...)`（饱和 `0..=7`）；新增 `adjust_for_risk(cascade_risk) -> u8` 返回本次 CAS 线性化点的精确厚度（`>0.7` 增厚 / `<0.3` 变薄 / 含 NaN 其余不变）。Critical 膜档（6~7）经 `tokio::sync::watch::channel(MembraneTier)` 通知 Normal 消费任务，仅过滤非关键 Normal 广播；全部 Critical 事件与 Normal 定级的安全记账事件 `CapabilityFrozen` 全厚度放行（保持 ADR-064 observation-not-control，不回控 `StrategyCapGuard`）。
  - *备选*：引入 `tokio::sync::Mutex` 包裹整个 `ImmuneSystem`（否决：重锁且不必要，单原子 CAS 零锁修复）。
- **D2 单调时钟与乱序安全**：`last_update_ts` 全部改用 `fetch_max(timestamp_ms, AcqRel)`；`StabilityMirror` 新增 `started_at: Option<Instant>` 与 `now_ms()`——生产 `ImmuneSystem::new` 注入 `with_monotonic_origin(started_at)`，Critical/Normal 消费与两个预算探针统一取 `started_at.elapsed()`，无新事件时窗口照常推进过期；独立单测 `StabilityMirror::new()` 保持 `now_ms() == last_update_ts()` 合成时钟。T9 将两个 monotonic-expiry 测试改为固定原点前向偏移（`origin+120s` 事件 / `origin+300s` 查询），消除 `Instant::now().checked_sub(120s)` 在 fresh-boot 主机（uptime <120s）上的静默跳过。
- **D3 `DeliberationTrace` 接入生产状态守卫（T8）**：新增 `ReasoningEvent::FastPathResolved`（`Debating → Accepted`）与 `(Voting, VetoTriggered) → Vetoed`（Layer-1 投票否决）转移边；`DeliberationTrace::step` 先校验转移再执行副作用，非法转移返回 `InvalidInput { field: "reasoning_transition", .. }` 且不改变状态。`deliberate_with_policy` / `check_layer0_veto` / `deliberate_with_override` / `run_deliberation` 全链接入；被有效票据覆盖的否决经 `Vetoed → Reset → Idle → ProposalSubmitted` 重新提交。明确两项非终态约定：缓存命中在 Layer-0 通过后幂等短路，本地 `trace` 停留 `VetoCheck` 随栈丢弃（无需 `CacheHit` 边）；中止性 `Err(DebateTimeout)` 使 `trace` 停留 `Debating` 随栈丢弃，不补 `Reset`（调用方不得在 `Err` 后复用或假设 `Idle`）。T9 修复 `reasoning.rs` ASCII 状态图并将 `reasoning_proptest.rs` 事件生成器切换为 `prop::sample::select(ReasoningEvent::all().to_vec())`（8 变体全覆盖 1000-case）。
- **D4 缓存同 ID 替换与零拷贝借用扇出（T8）**：`DeliberationCache` 底层改 `VecDeque`（命中移尾、超限 `pop_front` O(1)），插入前 `retain` 驱逐同 `(proposal_id, strategy)` 旧条目，防止单提案重试挤爆 10 槽缓存；删除 Layer-0 否决分支不可达的缓存写入，并将 `ProposalKey`/`content_digest` 下移至 Layer-0 之后。`collect_opinions_filtered` 直接借用 `&Quest` / `&Proposal` / `Option<&CrossVendorAssignment>`（`collect_n` 同帧轮询无 `'static` 约束），消除每角色 `Quest`/`Proposal` 深拷贝与 `Arc` 分配。T9 将 `deliberate_with_policy`（130→97 行）与 `deliberate_with_override`（167→92 行）拆分，生产面 >100 行函数归零。
- **D5 去 `async-trait` 与 G-175 门禁转正（C4 / T0 / T9）**：`ModelJudge::judge` 改为手写 `Pin<Box<dyn Future<Output = ModelDecision> + Send + 'a>>` 保持 `dyn ModelJudge` 对象安全（`RuleBasedJudge` 同步规则经 `Box::pin(std::future::ready(...))` 零异步状态机开销），`Cargo.toml`/`Cargo.lock` 移除 `async-trait`（生产/构建依赖树零命中；dev-dep `gsoe-evolution` 传递依赖留待 L5 批次）。新增 `scripts/check_l8_governance_invariants.py`（G-175）以 `check_l0_purity.blank_rust` + `test_tail_mask` 执行 C1~C5 五条判据（0 通过 / 1 违规 / 2 不可判定）；T9 加固 C2 读取失败显式退 2（非 UTF-8 夹具）与 C3 排除 `publish_skeptic_veto_event` 定义区间误判，自测 32→**35/35**。
  - *未提交边界*：`scripts/gate_manifest.toml` 的 G-175 注册块按既定裁决保留在工作树未提交（该文件含 L7 未提交的 G-173 块，随 L7 批次一并入库，见收口报告 §5）。

## 3. 验证

- **提交**：`ff787e7e`（T0 基线 + G-175 骨架）+ `9b4f395b`（T6 单原子膜厚 + 单调时钟 + 膜过滤）+ `acee19e7`（T8 `DeliberationTrace` + 缓存替换 + 借用扇出 + 去 `async-trait`）+ `f7a3c0e7`（T9 长函数拆分、C2/C3 加固、proptest 同步与文档修复）。
- **测试**：`concurrent_thicken_thin_is_linearizable`（Barrier 齐步并发 CAS）、`adjust_membrane_keeps_single_source_of_truth`、`out_of_order_event_does_not_rewind_budget_window`、`critical_membrane_filters_nonessential_normal_events`、`deliberation_trace_covers_fastpath_simplified_full_and_veto`、`deliberation_trace_rejects_out_of_order_step_without_mutating_state`、`cache_replaces_same_proposal_without_evicting_others`、`collect_opinions_borrows_quest_without_clone`、`observability_exposes_event_bus_health_and_cross_vendor_fallbacks`、G-175 `--selftest` 35/35。
- **回归与静态门**：`parliament` **807 passed / 0 failed / 5 ignored**、`decb-governor` **133 passed / 0 failed / 3 ignored**；`chimera-mas` facade 7/7 passed；G-175 真树 C1~C5 rc=0、`check_manifest_schema.py`（172 gates）、`check_dependency_rules.sh`、`check_outer_inner_ratchet.py`（5=5）、`cargo clippy` / `cargo fmt --check` 全部 rc=0。
- **性能**：`deliberate_full_50tasks` 11.128 µs（T7 后/T8 前）→ 6.774 µs（T8，**-38.8%**，p < 0.05）；`chimera-mas immune_probe` 712.85 ns（< 10 µs CI 门）；T9 `l8-r2-post` 对照见 `docs/reports/l8-round2-closure-report.md` §3。

## 4. 回滚

- 原子回滚：`git revert <T9-docs-sha> f7a3c0e7 acee19e7 9b4f395b ff787e7e`（T9 文档 commit 在前则先回退文档 commit；`gate_manifest.toml` G-175 块未提交，随工作树手工移除即可）。
- `ImmuneSystem::membrane_thickness()` 等公开方法签名不变，`chimera-mas` re-export 零破坏；`ModelJudge` 手写 boxed future 对 `dyn ModelJudge` 调用方签名等价；无持久化 schema 变更。
