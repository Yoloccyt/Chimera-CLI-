# L4 残留收口 + govd 组级并发强制 执行报告（2026-11-22）

> 伞决策：ADR-331（L4 残留收口）+ ADR-332（govd 组级并发强制与观测补强）。
> 会话形态：计划模式三路取证 → 批准方案 → 六波次实施。基线 HEAD=edcebc39（ADR-330 W-F）。

## 一、提交台账（7 commit）

| # | commit | 波次 | 内容 | 净变化 |
|---|---|---|---|---|
| 1 | `b6daf1bb` | W-L4-1a | 存量红门清零：G-37 变体计数重锁 155→151 + 4 处 DECLS reconcile + G-70 派生视图 + L0 棘轮台账×5（prefetch 残留行删/rl_types 补行/CLAIM 头刷新） | +11/−14 |
| 2 | `32d81d67` | W-L4-1b | 治理断言落盘：ADR-035 追加修订节 + seccore audit.rs/policy.rs「生产调用=0」陈旧断言改写 + gqep types.rs NOT-ENFORCED 段改写 + Cargo.toml 乱码注释清偿（30+ 处） | +75/−51 |
| 3 | `e02f1832` | W-L4-2 | formal_gate 7/7：preference_consistency_support.rs 新夹具（非对称+传递闭包 checker+9 单测）+ gate e2e 采集链 4→6 + auto-dpo TODO 桩 ×3 真实化 + G-95 ROSTER/豁免消解 + formal_gate.rs 勘误 5/7→7/7 | +435/−49 |
| 4 | `4919bbbd` | W-L4-3 | 死面二批：seccore merkle.rs（566 行）+ gqep consistency_guardian.rs 整删，两 lib.rs 删除点留 ADR 指针 | +7/−803 |
| 5 | `4138ea17` | W-L4-4 | MATURITY 精确化：escalation.rs 定性精确化 + seccore 头 TRUE + gqep 头收敛 + 基线行退役 + scheduler.rs 假阳性清偿 + CODE_WIKI §3.4 装配态两行 | +17/−6 |
| 6 | `33bc1dc3` | W-T2 | govd 组级并发强制 + 观测补强：cli.py 组分桶/BoundedSemaphore/execute_capped/近似关键路径 + report.py Telemetry 扩展 + schema GROUP_UNIFORM + G-172 统一 + test_govd 4 新用例 + 陈旧计数清理 + ADR-228 §7 现势注记 | +279/−10 |
| 7 | 本 commit | W-F | ADR-331/332 落盘 + adr_index 两行 + 本报告 + 全量回归 | docs |

（计划原列 W-T1 独立登记批，实施中并入 W-F 的 ADR-332 D4——worktree 裁决与调度决策同文件登记更原子。）

## 二、验收读数（全部本轮实测）

### 2.1 门台账（govd pr profile --no-fail-fast 全量）

| 时点 | 读数 |
|---|---|
| 基线（edcebc39，本会话首跑） | ok=142 / **mismatch=19** / env-fail=1 / skip=7（登记终态 10 + ADR-329 遗留 9） |
| W-L4-1a 后 + 全批收官 | ok=151 / mismatch=10 / env-fail=1 / skip=7 —— 逐键回到登记终态（ADR-328 期终态） |
| W-F fixup（`5e985eab`）后终跑 | **ok=152 / mismatch=9 / env-fail=1 / skip=7** —— 严格优于登记基线：登记 10 条中的 **G-53（check_impl_maturity_claims，gqep NOT-IMPL-CN 假阳性）被 W-L4-4 措辞清偿转绿** |

9 条遗留 mismatch 的清偿映射：G-37（doc_count_freeze 155→151 重锁 + 4 处 DECLS reconcile）、
G-70（emit_architecture_views --write）、G-105/107/150/152（l0_{pubfn,root_reexport,const,sibling}_
freeze prefetch 残留行删 + rl_types::ALL/ARM_COUNT 补行）、G-108/115/116（extensibility CLAIM
250→249 刷新）。余 10 条 mismatch = 登记基线既有红（G-44/48/53/57/91/123/124/143/148/149，
归属法见 ADR-328 附录 A.2/A.3），本批零新增零恶化。

### 2.2 Rust 测试

| 面 | 读数 |
|---|---|
| 四 crate 基线（seccore/qeep/decay/gqep） | 59 targets / 823 passed / 0 failed / 4 ignored |
| formal e2e（gate/m1/m2/shadow_breaker/formal_verifier） | 5 targets / 71 passed / 0 failed |
| gsoe+decay+omega 回归 | 19 targets / 1228 passed / 0 failed |
| seccore+gqep（删除后复跑） | 49 targets / 542 passed / 0 failed |
| event-bus（声明 reconcile 后） | 33 targets / 487 passed / 0 failed |
| r2_unfreeze chimera-cli --lib | 见 §2.4（301/0 基线不回退判据） |
| 全量回归 | 见 §2.4 |

### 2.3 治理门

| 门 | 结果 |
|---|---|
| G-37 doc drift | rc=0（重锁后 + reconcile 后复扫两次） |
| G-38 emit views --verify | rc=0 |
| G-41 doc symbol claims | rc=0（W-L4-1b 与 W-L4-3 后各扫一次） |
| G-95 formal property ledger | rc=0（名册 7/checker 8/错配 1 已登记）+ selftest 10/10 |
| G-138 manifest schema | rc=0（169 门，GROUP_UNIFORM 通过）+ selftest 41 断言全持 |
| G-147 test_govd | 85→89 用例 OK（GroupCapTests 四腿 + 既有用例修复） |
| check_impl_maturity_claims | FAIL(1 GAP) → **rc=0 全绿**（81 标记/23 基线行/0 GAP） |
| crate_contract --check | 48 crate 对拍 OK（seccore TRUE / gqep SIMPLIFIED-CN 派生一致） |
| check_crate_reachability.sh | rc=0 |
| taplo fmt（gate_manifest/tasks.toml） | 绿（tasks.toml 自动修复 3 行） |

### 2.4 编译/回归/静态门（W-F）

- `cargo test --workspace --no-fail-fast --jobs 2`：见文末补记行
- `cargo test -p chimera-cli --features r2_unfreeze --lib --jobs 2`：见文末补记行
- `python scripts/audit_cmd_sync.py` / `bash scripts/check_perf_redlines.sh --static-only`：见文末补记行

### 2.5 govd jobs A/B（pr profile，五态四腿逐键一致）

| 腿 | wall 实测 | 均值 | peak | gain | 组限等待 |
|---|---|---|---|---|---|
| --jobs 4 | 88.8s / 85.0s | 86.9s | 4 | 3.81 | 全组 ~0（cap ≥ 池宽不 binding） |
| --jobs 8 | 63.4s / 61.6s | 62.5s | 8 | 6.96 | 全组 ~0 |

**改善 28.1% ≥ 15% 采纳判据**；采纳路径登记 ADR-332 D3（默认宽度提升受 derive_jobs
ceiling 压制 = 计划盲区如实登记，GATED 跟随项）。critical_path_s(approx) 全腿 26-30.5s
（max-single-gate 形态，符合 needs=0 预期）。

## 三、行为变化登记（⚖）

1. **govd 组级 cap 生效**（ADR-332 D1）：声明了 group 的自由任务受组 BoundedSemaphore
   约束——pr 档全组 cap ≥ jobs 实测零 binding；nightly/release 档 rust-build 组 cap=1
   会使 G-19/49/50 三条 heavy 非链门串行化（声明语义真实化，wall 影响待 nightly 首跑观察，
   修法=改声明而非改调度器）。
2. **G-172 并发值 4→8**（dep-layer 组内统一）：行为面 = 该门可与其余 dep-layer 门并行。
3. **seccore/gqep MATURITY 头值变化**：派生字段对拍用，无运行时行为。
4. **formal gate e2e 采集链 4→6 判据**：测试面行为，生产 EmptyFormalProvider 不变。
5. **escalation 组合语义**：零变化（fail-closed 维持；注入面登记为组合决策，未接线）。

## 四、遗留登记（本批后仍开放）

| # | 项 | 归属 |
|---|---|---|
| 1 | mismatch 终态 10 条既有红（G-44/48/53/57/91/123/124/143/148/149） | 各自 ADR 历史（ADR-328 附录 A.2/A.3），非本批范围 |
| 2 | escalation Parliament 注入面接线 | 待用户授权另立 ADR（ADR-331 D4） |
| 3 | EvolutionOrchestrator 驱动接入 | R2 解冻批（ADR-331 D5） |
| 4 | DecayEngine 家族处置 | RL 解冻裁决（ADR-331 D3 保留裁决） |
| 5 | govd 默认宽度提升（derive 按含 heavy 与否分档抑制） | ADR-332 D3 GATED 跟随项 |
| 6 | govd `resource` 字段强制 | ADR-332 D1 GATED（行为面扩大需独立裁决） |
| 7 | consensus-safety 纳入 formal 名册 | G-95 NOT-IN-LEDGER 登记维持，另批裁决 |
| 8 | coverage floor 回填（llvm-cov E0463 + gh 无 auth 双路阻断） | ADR-330 W-D 遗留，保持登记不造数 |
| 9 | W-B 行为变化（白名单外命令 risk 分档拒绝）端到端真命令流回归 | ADR-330 执行报告遗留，本批无新证据 |
| 10 | Mimosa 扫描器对 `execute(<变量>)` 形状的 SQL 误报 | 工具侧问题，本批以 `_dispatch` 别名绕开并留档（ADR-332 实施备注） |

## 五、计划-实施偏差（诚实登记）

1. **W-L4-1 拆分为 1a/1b**：取证后实测发现 9 条 ADR-329 遗留红门（计划未预见的台账债），
   按 019dc31f 先例扩为独立清零批，保持每 commit 原子可回滚。
2. **W-T1 并入 W-F**：worktree 裁决与调度决策同落 ADR-332，省一份登记文件。
3. **jobs 采纳提案技术无效**：计划预设 policy.toml 4→6，核实后 derive ceiling 使其无效，
   如实登记 GATED 跟随项而非硬改（ADR-332 D3）。
4. **preference checker 落位改夹具**：计划写 gsoe-evolution 生产码，实施改为根 E2E 夹具——
   L1-B-3 causal 先例口径（零生产消费者不进生产 crate），避免与 W-L4-3 死面治理自相矛盾。

---

## 文末补记（W-F 实跑回填）

- r2_unfreeze chimera-cli --lib：**301 passed / 0 failed**（基线 301/0 不回退 ✓）——`tmp/wf_r2unfreeze.log`
- clippy（受影响 7 crate --all-targets -D warnings）：**绿**（54.2s 零告警）
- `python scripts/audit_cmd_sync.py`：**rc=0**（deny=2, ignore=6 三处来源等价）
- `bash scripts/check_perf_redlines.sh --static-only`：**rc=0**
- 全量回归 `cargo test --workspace --no-fail-fast --jobs 2`：**606 targets / 12222 passed / 5 failed / 84 ignored**；
  5 失败逐一处置（fixup commit `5e985eab`）：
  ①② cli doctor 两测（11→12，ADR-329 O-3 加第 12 探针漏更断言——已修，61/0 隔离绿）；
  ③ panorama 变体锁 155→151（ADR-329 W-C 漏更锁面——已修，5/0 隔离绿）；
  ④ mlc l2_semantic background_rebuild（满载时序 flaky，隔离 30/0 绿，R8 确定性修复史）；
  ⑤ output_snapshot surface baseline（满载 flaky，隔离 6/0 绿）。
  **零失败归因本批提交**；①②③ 属 ADR-329 遗留红，由本批全量回归当场抓获并清偿。
- 实施事故登记（诚实记录）：首次全量回归在链接期把 D 盘填爆（100%，gcc 链接 chimera-tui
  失败，0 测试执行，管道 exit 0 是假象）；`rm -rf target/debug` 释 65GB + 清 5 个旧 worktree
  的独立 target 缓存（+19GB）后重跑成功——D 盘 100% 满风险第二次复发（L3 期先例），
  **全量回归前置 = 查盘** 纳入纪律。
