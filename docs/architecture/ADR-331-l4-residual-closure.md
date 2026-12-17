# ADR-331 — L4 残留收口批：治理断言落盘 / formal_gate 7/7 / 死面二批 / MATURITY 精确化

- **状态**: Accepted（2026-11-22，当日单会话实施）
- **背景**: ADR-330（L4 安全层重构伞，2026-11-21）完成主体破坏式重构后，遗留六类残留：
  治理断言未落盘（ADR-035「修订节随批」声称与盘面背离）、formal_gate 5/7（preference-consistency
  无实现）、陈旧 doc 三处、死面二批（merkle.rs / gqep consistency_guardian 零消费者）、
  EvolutionOrchestrator 零驱动未明示登记、seccore MATURITY 头未精确化。
- **裁决**: 按六波次收口（W-L4-1a/1b/2/3/4 本批 + 登记），全部决策如下。

## D1 — 治理断言必须与盘面一致（W-L4-1b）

ADR-330 W-A 的 commit message 与伞 ADR 文本声称「ADR-035 修订节随批」，但 ADR-035 文件
本体（254 行）0 处修订记录——治理断言与盘面背离。
**选择**: ADR-035 末尾追加「修订记录（2026-11-22 补登）」节（PoC 承诺退役裁决 + 三死面
删除映射 + 生效语义），只追加不改写正文（ADR-228 §6 追加节先例）。
**代价**: 无运行时影响；历史 ADR 文件多一节。
**否决**: 反向修改 ADR-330 文本删除「随批」声称——那是改写已发布决策史，比补写事实更差。

## D2 — formal_gate 补齐为 7/7（W-L4-2）

preference-consistency 是注册表（`nexus-contracts/src/spec/formal_props.rs`
`EmptyFormalProvider`）7 属性中唯一零实现项（宿主 auto-dpo 已随 ADR-172 退役）；
`scripts/check_formal_property_ledger.py`（G-95）以 NO-CHECKER 豁免登记该错配，
其消解出口明示「删名册位或补真 checker，需新 ADR」——**本 ADR 即该 ADR**。
**选择**: 以无 auto-dpo 依赖的纯函数 checker 恢复（`tests/e2e/preference_consistency_support.rs`：
非对称性 + 自反拒绝 + Kahn 拓扑传递闭包无环），按 L1-B-3 causal checker 同口径宿根 E2E
夹具（零生产消费者不进生产 crate——避免再造 W-L4-3 正在删除的死面形态）；同步接入
`formal_verifier_gate_e2e.rs` 采集链（4→6 判据），G-95 ROSTER 补行 + 豁免行按
「登记失效必删行」规则消解。causal-consistency 的「无实现」结论同步勘误（夹具
2026-11-16 已存在，W-C2 时点侦察漏检）。
**代价**: +1 夹具文件（~250 行）；m1/m2 e2e 属性表宿主列更新。
**否决**: ① 把 checker 放进 gsoe-evolution 生产码——零生产消费者，违背 W-L4-3 同款口径；
② 从名册删 preference 位——改写 ADR-052/053 已签署的 R2 证据内容，需独立裁决。
**运行时零变化红线**: 生产路径仍 `EmptyFormalProvider`（全 Skipped → fail-closed），
新 checker 仅 E2E 测试层调用；r2_unfreeze GATED 语义不变。

## D3 — 死面治理二批（W-L4-3，破坏式）

二次全域复核（crates/ + tests/ + fuzz/ + benches/）零外部消费者后物理删除：
**seccore merkle.rs**（566 行，4 导出 spec 校验函数全仓零引用；fuzz 的
`canonical_merkle_input` 是 harness spec 自身方法，与本模块无关）与
**gqep consistency_guardian.rs**（`ProjectCompilesInvariant` 零消费者，WI-30 Shadow
奖励消费从未接线，顺带消除一处非命令派发 spawn 死面）。净 −796 行。
**保留裁决**（诚实登记，不删）: seccore `rl_security` 模块与 decay-engine
`DecayEngine`/`CapabilityTokenRegistry`/`DecayLearnerHolder` 三主类型——RL 开发闸门
（2026-08-15 治理决策，持续有效）冻结域 + ADR-002/Milestone D 交付物，处置留待 RL 解冻；
qeep `OrphanDetector` 经 `take_orphan_reports` 传递消费，非死面。
**红线澄清**: v3.4.0 L3917「Merkle 审计链完整性不可篡改」针对 audit.rs 审计链，
merkle.rs 是 spec 完整性校验面，删除不触红线。

## D4 — MATURITY 精确化与两债清偿（W-L4-4）

`DefaultEscalationHandler` 是**完备的 fail-closed 安全默认实现**（拒绝即契约目的，
行为锁测试覆盖），非未完工占位——escalation.rs:40 措辞精确化后：
seccore 头 `MATURITY: PLACEHOLDER-CN → TRUE`（派生对拍：占位标记清零），基线行
`seccore.PLACEHOLDER-CN=1` 按「到 0 删行」规则退役；
gqep scheduler.rs:114 叙述性假阳性（注释引述历史状态词被 maturity 朴素扫描误计为欠账
声明）措辞清偿，gqep 头收敛 `NOT-IMPL-CN|SIMPLIFIED-CN → SIMPLIFIED-CN`。
**效果**: `check_impl_maturity_claims` 从 FAIL(1 GAP) 转全绿——ADR-330 执行报告登记的
gqep NOT-IMPL-CN 既有红就此清偿。
**escalation 注入缺口裁决**: `with_escalation_handler` 生产调用 = 0 ⇒ risk∈[71,90]
恒被默认 handler 拒绝——登记为 **fail-closed 设计意图**（escalation.rs:42-47 契约原文
即如此设计），非缺陷；生产组合根是否注入 Parliament-backed handler 属组合决策
（seccore L4 不能依赖 parliament L8，注入只能发生在 L10 组合根），**本批不接线**，
实际接线待用户授权后另立 ADR。

## D5 — EvolutionOrchestrator 零驱动登记

`EvolutionOrchestrator::step()`（chimera-cli composition.rs，r2_unfreeze GATED）实装后
全仓仍零调用者——登记为 **GATED-without-driver**：驱动接入属 R2 解冻批（feature 语义
即「运行时零变化」，ADR-330 D3），本批不接驱动、不造装饰调用点。

## D6 — 存量红门清零（W-L4-1a）

全量门台账实测 mismatch=19 = 登记基线 10 + **ADR-329 批次遗留 9**（W3a 预取面退役与
W-C 四变体退役后未同批重锁的台账：G-37 变体计数 155→151、G-70 派生视图、G-105/107/
150/152 L0 棘轮 prefetch 残留行、G-108/115/116 CLAIM 头）——按 `019dc31f`「W0 基线
刷新批」先例清零。台账回到 `ok=151/mismatch=10/env-fail=1/skip=7` 登记终态。

## 验收读数（2026-11-22 实测）

| 波次 | commit | 关键读数 |
|---|---|---|
| W-L4-1a | `b6daf1bb` | 10 门复跑全绿；event-bus 487/0；mismatch 19→10 |
| W-L4-1b | `32d81d67` | G-41 绿；并发语义锁 1/0；G-37 绿 |
| W-L4-2 | `e02f1832` | G-95 rc=0（checker=8/错配=1 已登记）+ selftest 10/10；formal e2e 5 target 71/0；gsoe+decay+omega 1228/0 |
| W-L4-3 | `4919bbbd` | seccore+gqep 542/0；reachability 棘轮 rc=0；G-41/G-37/G-95 回扫绿 |
| W-L4-4 | `4138ea17` | maturity 门 rc=0（0 GAP）；crate_contract 48 crate 对拍 OK |
| 全量回归 | 见执行报告 | `cargo test --workspace --no-fail-fast --jobs 2` |

## 失效条件

- 生产路径出现对 preference/causal checker 的非测试调用（违反运行时零变化）⇒ 本 ADR 决策 2 回滚。
- escalation 组合根注入 Parliament handler 未经新 ADR ⇒ 视为绕过冻结决策。
- DecayEngine 家族处置在 RL 解冻前被擅自删除 ⇒ 违反 A4 保留裁决。
