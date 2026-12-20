# ADR-396 · L8 变体安全统一与研究面 fallible 契约（R2-T7）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round2` ｜ 波次：L8 Round 2（Wave B · F-04 / F-09）
> 上游：`task-9-brief.md` §7.2 ADR-396 纲要 ｜ 门禁：G-175 C5（膜厚单一真值源，正文见 ADR-397）
> 相关 ADR：ADR-046、ADR-051、ADR-385、ADR-393（R2 冻结 / Q-14）

## 1. 背景

1. **变体裁决把「分数回归」当唯一 Security 信号**：`ThreeFactorAdjudicator::adjudicate_variant` 原实现仅在 `has_regression` / 质量跌破容忍带时投 Security Reject；当烟雾测试已报告 `security_concerns`（如越权调用、危险命令）但 `avg_score` 上涨时仍可能 `Approve`；当 `variant.avg_score` / `baseline.avg_score` 为 `+∞` 时三票全过返回 `Approve`，为 `NaN` 时落入误导性的 `"Insufficient support"`。
2. **变体池入池缺乏防伪造凭证与边界守卫**：`VariantPool::register` 无法区分「经审议裁决通过的变体」与「直接调用方塞入的变体」；同 ID 更新跳过容量检查；非有限 `expected_performance` 经 `partial_cmp → Ordering::Equal` 可能误删现役第一名；超限时单轮淘汰在跨桶场景可能误删高性能现役。
3. **研究面 MAPPO / SHARP 存在 panic 与公理破坏输入**：`MAPPO::new` 接受任意组数权重导致 `joint_decision` 索引越界 panic；`ActorNetwork::predict` 用 `zip` 静默截断维度不符的观测并产生 `NaN` 置信度；Welford Critic 被单条 NaN/±∞ 奖励永久污染；`SHARP::set_coalition_value` 允许写入 `v(∅) ≠ 0`、非有限价值与重复成员（`["A","A"]`），破坏 Shapley 四公理。

## 2. 决策

- **D1 Security 一票否决统一三类原因**：`SmokeResults` 新增 `pub security_concerns: Vec<String>` 并派生 `Default`；`adjudicate_variant` 保持原签名（YAGNI，不新增 `adjudicate_variant_with_contract`），Security 票统一判定：
  1. `!smoke_results.security_concerns.is_empty()` → `Reject("Security: security concerns detected (...)")`；
  2. `!variant.avg_score.is_finite() || !baseline.avg_score.is_finite()` → `Reject("Security: non-finite avg_score detected")`；
  3. `has_regression` 或质量跌破容忍带 → 保持既有 `Reject("Security: regression detected")`。
  - T9（`f7a3c0e7`）同步订正 `security_threshold` 字段 rustdoc，明确该阈值当前无读取方，实际否决由上述三类条件触发。
- **D2 `VariantAdmissionTicket` 入池凭证与容量/值域修复**：新增字段全私有、仅 `pub(crate) fn issue` 可构造的 `VariantAdmissionTicket`（`lib.rs` re-export）；新增对称最小签发入口 `VariantReview::review_with_ticket` 与 `ThreeFactorAdjudicator::adjudicate_variant_with_ticket`（绑定 `variant_id`），`VariantPool::register_reviewed(contract, ticket)` 先验 ID 匹配（不符返回 `InvalidInput { field: "variant_id", .. }`）；保留原 `review` / `adjudicate_variant` / `register` 兼容入口（非有限性能 fail-closed 拒绝入池并 `warn!`）。`try_register` 对同 ID 更新的新旧 `task_types` 并集逐桶检查，`evict_lowest_if_over` 逐轮淘汰至 `≤ limit` 且同分优先淘汰本次 `admitted_id`，保留 ADR-051 最低性能淘汰语义。
- **D3 MAPPO / ActorNetwork fallible 契约（研究面 BREAKING）**：
  - `ActorNetwork::new` 拒绝空权重与非有限权重；`predict` 返回 `Result`，拒绝观测维度不符、非有限观测与线性打分溢出；
  - `MAPPO::new` 改为返回 `Result`，要求恰好 `AgentRole::ALL.len()`（3）组非空有限权重，从构造期消除 `joint_decision` 越界 panic；
  - `WelfordStat::update` 忽略非有限奖励，`CentralizedCritic::observe` / `MAPPO::observe` 不被 NaN/±∞ 污染。
- **D4 SHARP 集合语义与值域加固（研究面 BREAKING）**：`set_coalition_value` 改为返回 `Result<(), ParliamentError>`，拒绝空集（`v(∅) ≡ 0`）与非有限 `value`，成员排序去重；`coalition_value` 查询同步去重；`compute_shapley` 先以 `BTreeSet<&str>` 对参与者去重再检查 `MAX_EXACT_AGENTS = 8` 上限，并将联盟价值预索引为至多 256 项位掩码表，子掩码枚举零 `String` 克隆、零子集 `Vec` 分配。
  - *备选*：A. 保留 `new` 不校验仅靠文档约定（否决：把 panic 与 NaN 留给运行时）；B. 改为 `Result` 并登记研究面 BREAKING（**采纳**：仓内生产零调用，仅测试与研究面消费）；C. 顺带实现 PPO 梯度训练（否决：违反 R2 Rust-First 冻结闸门，待 R2 解冻 + 稳定观察期通过后再议）。
  - *SemVer 迁移*：`MAPPO::new` / `ActorNetwork::predict` / `SHARP::set_coalition_value` 返回 `Result`，下一 minor/major 版本发布说明按 `?` 传播迁移；`SmokeResults` 字面量构造点补 `security_concerns` 字段或使用 `..Default::default()`（仓内 `quest_loop.rs:423-435` 已同步）。

## 3. 验证

- **提交**：`13f43a6a`（T7 统一变体安全否决语义并加固 MAPPO/SHARP 契约）+ `f7a3c0e7`（T9 订正 `security_threshold` rustdoc）。
- **测试**：`tests/adjudicator_test.rs`（`security_concerns_trigger_veto_*`、非有限分数 Reject）、`tests/l8_refactor_test.rs`（凭证绑定、同 ID 容量并集、非有限性能拒绝、逐轮淘汰与同分决胜）、`tests/mappo_sharp_e2e_test.rs`（n=1/8、重复成员去重、空集/非有限拒绝、维度不符拒绝、Critic 抗 NaN 污染）。
- **回归**：`parliament` **807 passed / 0 failed / 5 ignored**；根 E2E `trinity_loop_e2e` + `variant_governance_e2e` 5/5 passed、`week5_event_flow` 4/4 passed；`cargo clippy -p parliament --all-targets -- -D warnings` / `cargo fmt --check` rc=0。
- **生产零调用核验**：`MAPPO` / `SHARP` 在仓内生产组合根零调用（R2 冻结线），BREAKING 面收敛于研究模块与测试。

## 4. 回滚

- 原子回滚：`git revert 13f43a6a`（注意：T9 `f7a3c0e7` 在 `adjudicator.rs:110` 更新了 rustdoc，整批回滚时先 `git revert <T9-code-sha>` 再 `git revert 13f43a6a`，避免注释冲突）。
- `SmokeResults` 新增字段带 `Default`，serde 快照向后兼容；无数据库 schema 变更、无 `NexusEvent` 变体增删。
