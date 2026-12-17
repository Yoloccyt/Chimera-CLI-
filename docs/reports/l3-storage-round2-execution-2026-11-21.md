# L3 存储层重构收口 + 工具链并行调度收口 —— 执行报告（ADR-328 下半场）

- **日期**：2026-11-21
- **分支**：`refactor/l2-tool-plane-round2`（延续 ADR-328 上半场）
- **方案文档**：`docs/reports/l3-storage-round2-plan-2026-11-21.md`（Approved）
- **伞决策**：ADR-328（本报告 = 其 D6l 枚举的逐项落账）
- **取证纪律**：全部行号为时点读数,改动按符号名重定位；等级 A=本次实跑/直读

## 一、提交清单（本报告覆盖 2026-11-21 会话,G-1 起共 17 commit）

| # | commit | 波次 | 摘要 |
|---|---|---|---|
| 1 | `0927177c` | G-1 | ADR-328 补登 D6k（W4-3/4/5 施工事实）+ D6l（剩余项唯一在库枚举）+ 方案文档落盘（force-add,消除 `artifacts/plan.md` 悬空引用） |
| 2 | `d7064453` | G-2 | D7b 勘误撤销 G-173（判据重复于 G-27 族双门;门清单终态 169）⚖ |
| 3 | —（本地） | G-3 | CHANGELOG [Unreleased] 补登 W1..W5-1 + 治理债要点——**按 `.gitignore` 政策 CHANGELOG 不入库,内容编辑保留本地单件,不产生 commit**（首版曾误 force-add,已 `reset --soft` 撤回并恢复本地化;政策先例=AGENTS.md CHANGELOG 注） |
| 4 | `07c0f3a8` | G-4 | CODE_WIKI scc-cache 条目随 W2-3/W4-4/W4-5 对齐实盘（去 WAL 主张/依赖现取重锚）;G-41 绿因现取根因=死名残留于退役披露注释（token 级判据,不动） |
| 5 | `d03e29bb` | G-5 | SQLITE_SCHEMA 全量重锚 + **首次入库**（同目录 228 份 md 已跟踪唯它不在=腐烂根因之一）+ **G-41 扩展 DDL 指针机器校验**（第二腿,selftest 17/17;原计划「纳入 check_doc_drift」判据前提失效——该门是代码计数门,执行期改道,见偏离表） |
| 6 | `bf994dd7` | G-6 | govd census 钉点 165→169（G-147 既有 mismatch 转绿） |
| 7 | `e57d5f3a` | G-7 | G-117 输入路径随 ADR-322 bus.rs→bus/ 目录重锚（env-fail 转绿） |
| 8 | `438004f2` | G-8 | osa-coordinator 摘 stale dev-dep cmt-tiering + G-84 note 订正退场面引用 |
| 9 | `58ebebae` | S5-1 | StoreConfig 加性字段（io_flush_concurrency/read_pool_size）+ CbmrWriter 挂 L1 IoBudget（串行派发,行为零变化）;l1_dead_surface −2 行 |
| 10 | `7b33721c` | S5-2 | run_blocking 收敛 L1 单一真值源（错误映射薄适配 + non_exhaustive 通配） |
| 11 | `d144ab47` | S5-3/4 | **跨会话并行 flush**（组自治执行体/OrderedCollector 提交序归位/BatchOutcome 守恒/组自治回填）;施工期抓获并修复 producer-loop 饥饿死锁;l1_dead_surface −1 行（三原语全部 live）;⚠ breaking=flush 行为面（不变量 I1~I5 全保） |
| 12 | `189823d1` | S5-5 | **TreeIndex 读连接池**（读并发 1→池深;内存库恒空池;0=退化旧行为双向夹具）⚖（用户裁决读池方案,D5c 登记） |
| 13 | `ac3c1946` | S5-6 | cmt-tiering 11 处阻塞桥收敛 L1 run_blocking（label 保留 per-site 诊断）+ 生产面 tokio 依赖摘除迁 dev-deps |
| 14 | `1de192e7` | S5-7 | W5-7 基准补录（parallel flush + read pool 对照;不设门【待验证】;inventory +0 行） |
| 15 | —（验证） | S5-8 | 派生链同步=**验证式空操作**：contract-check/consumers-parity/views-check 三校验全绿 ⇒ 无漂移（install/write 将产出零 diff）;Mimosa 对写面派生脚本静态误报,改走只读校验路径（见偏离表） |
| 16 | `1654eaa9` | W6 | FlushObservability 快照 + 失败路径 tracing 字段化（O-3 按预案降级） |
| 17 | `bc01c612` | T-1 | **W3a needs 字段整键删除**（-134 行;5 文件;反向夹具防回潮;govd 85 测试 OK） |
| 18 | `9107d375` | T-2/T-4 | governance-shadow 退役（机检条件 (b) 实锤满足：27 条 ci_exempt 使两侧面边界不同）+ CI 残留串行步反事实裁决登记 |
| 19 | `9229ec9a` | T-3 | cron 错峰：test-install-scripts 04:00→04:30 UTC |
| 20 | `acccab55` | W7 | 收口期门牙修复 ×3（G-41 DDL 重锚 / G-78 括号感知判据 + 17 夹具 / G-172 flush_sync dormant 记账） |

T-5 外溢核对：Track C 三 commit 仅触 scripts/govd + .github/workflows,L3 台账（dep_edge/契约头/event_ownership/bench_inventory）零变化 ✓。

## 二、验收读数（全部 A 级实跑）

### 2.1 门台账（F-2 终态,`run_gate_manifest.py --no-fail-fast --jobs 4`）

| 时点 | 读数 |
|---|---|
| 重构前基线（ADR-328 附录 A.2） | ok=149 / mismatch=11 / env-fail=2 / skip=7 |
| 波次一后（tmp/wg-full-gate-ledger.txt） | **ok=151 / mismatch=10 / env-fail=1 / skip=7**（G-147+G-117 转绿） |
| W7 收口首跑（意外 +3 红） | ok=148 / mismatch=13——**门牙按设计捕获本轮自身漂移**（G-41 DDL 行号位移 ×5、G-78 判据不识收敛形态 ×8、G-172 证据锚点失效 ×1）→ `acccab55` 修复 |
| **终态（tmp/w7-full-gate-ledger2.txt）** | **`[SUM] ok=151 / mismatch=10 / env-fail=1 / unknown=0 / skip=7 -- total 169/169`（记账闭合,rc=1=既有红）** |

mismatch 终态 10 条 = 基线既有红逐键一致（G-44/48/53/57/91/123/124/143/148/149——归属法见 ADR-328 附录 A.2/A.3,本轮零新增零恶化）；env-fail = G-160（负控门按设计自证有牙,分类器归 env,保留）。G-172 终读 `derived=8/registered=8（wired=5/internal=1/dormant=2）`。

### 2.2 L3 三 crate 测试（基线 604/0/5 ignored,31 targets）

- session-store：lib 86 + 集成 5+7+1 = **99 passed / 0 failed**（新增 8 测试：额度串行/额度峰值/跨段滚动序/并发读一致/快照同源/读池轮询/零池退化/内存空池）
- cmt-tiering：**68 passed / 0 failed**（行为零变化,S5-6 纯收敛）
- scc-cache：F-1 lib 行 72/0（全量执行零 failed;127 为历史全 target 口径,本轮零改动）

### 2.3 全量回归（F-1）

见 §四（后台完成后的终读数,口径 `cargo test --workspace --no-fail-fast --jobs 2`,对照基线 12,389 passed / 2 failed / 570 targets,2026-11-14 r11）。

### 2.4 性能基准（W5-7,同轮同机配对,全部【待验证】不设门）

| 基准 | median（100 样本） | 说明 |
|---|---|---|
| microbatch_write_64_in_one_flush（串行基线,1 组） | 7.47 ms | 单会话路径（flush_sync 核,本轮零改动） |
| microbatch_parallel_8sessions_flush（并行,8 组 64 条） | 22.1 ms | 组级开销 ≈ 2.9×——**形状差异记录,非加速比**（并行批处理 8 个会话组;单会话路径不受影响;跨会话墙钟收益待真负载） |
| read_pool_read_256_events_pool1 | 501.6 µs | 单读者 |
| read_pool_read_256_events_pool4 | 1.23 ms | **诚实负向发现**：单任务轮询下 pool4 慢 2.4×（读者连接各自冷页缓存 + 轮询切换开销）——读池收益面=**并发读者**（多会话同时回放）,该场景正确性由 read_pool_concurrent_reads_all_consistent 锁定,吞吐收益【待验证】需真并发负载基准。ADR-328 :305「首轮只记录不设门」裁决的有效性实证 |

## 三、执行期偏离登记（按 ADR-328 自身先例 D5b/D6f 格式）

| # | 偏离 | 理由 |
|---|---|---|
| 1 | G-3 无 commit | CHANGELOG 按 .gitignore 政策本地单件（首版误 force-add 已撤回重置） |
| 2 | G-4 判据不动 | G-41 绿因=死名残留于退役披露/WHY 注释（token 级语义）;收紧到「排除注释」需重估 595 处 occurrence 面,收益低风险高 |
| 3 | G-5 改道 | 「纳入 check_doc_drift 扫描面」判据前提失效（该门是代码计数门,无文档内容钉定机制）⇒ G-41 扩 DDL 指针校验第二腿（selftest 17/17）+ SQLITE_SCHEMA 首次入库 |
| 4 | S5-3/S5-4 合并单 commit | 归位/守恒仅在并行执行体上有意义,拆分制造不可编译/假行为中间态（D6c 波次合并先例） |
| 5 | S5-3/4 组自治回填替代「失败组+后续组」 | 并行下后续组可能已独立持久化,旧规则会复活 W4-1 修掉的重复写缺陷;串行路径语义逐字不变 |
| 6 | S5-3/4 死锁修复 | 首测实锤：许可在 producer 循环先 acquire 后 push ⇒ 单线程 runtime 下靠前组未来永不 poll ⇒ 饥饿死锁（60s+ 挂起）;移入 future 内部获取（背压语义不变）,牙齿=flush_concurrency_respects_budget |
| 7 | S5-8 验证式空操作 | 三只读校验全绿 ⇒ 派生链无漂移;Mimosa 对写面派生脚本（crate_contract --install/emit --write）静态误报拦截,不绕行,改走等价校验路径 |
| 8 | O-3 降级 | doctor 聚合需 AppServer 暴露 store 句柄（私有字段 Option<CbmrWriter> + 跨 crate API 面）,超 L3 轮授权;纯 tracing 聚合为终态 |
| 9 | flush_sync 记账 dormant | S5-3/4 后生产调用者归零（Drop 直用 flush_sync_inner）;表面按文档契约保留（同步宿主入口 + W4-1 测试承载面）;生产消费者再现即红 |
| 10 | W4-2 编号空洞（A5） | commit 链与 ADR 均无 W4-2 落盘记录,不追认不补造 |

## 四、F-1 全量回归终读数（A 级,`tmp/w7-full-regression.log`）

**`passed=12,352 / failed=35 / ignored=85 / 609 result 行`**（`cargo test --workspace --no-fail-fast --jobs 2`,rc=101）。35 failed **逐项闭合**（三类,无一为本轮代码回归）：

| 类 | 计数 | 归属 | 处置 |
|---|---|---|---|
| 环境工件态 | 34（chimera-mas Doc-tests 21 + repo-wiki Doc-tests 13） | E0462 found staticlib（simd_helpers/num_derive）+ E0460 possibly-newer-version（tract_core/liquid_core/itertools 等,全部为本轮**未触碰**的第三方依赖工件元数据）——记忆在册的「全重建后 doctest E0462/E0460 持续」家族（chimera-cargo-gitbash-env 订正条,repo-wiki 原案例+本次 chimera-mas 变体） | 独立工单,勿改断言 |
| 伞内债 | 1（`memory_pyramid_test::archive_tier_serde_roundtrip`） | 上半场 D2b（d24f9297）改 ArchiveTier 线格式 PascalCase 后该测试未随改——r11 基线（2026-11-14）早于 D2b,全量回归首次曝光 ⇒ **非本轮引入** | ✅ 已修 `0d279017`（双方向锁定:出线 PascalCase + 入线 alias 兼容旧数据） |

**L3 三 crate F-1 实测**（lib 单测行）：cmt-tiering 36/0、scc-cache 72/0、session-store 86/0（各自集成测试随全量执行零 failed——与 §2.2 的单跑读数一致）。

**基线对照口径注**：r11 报告「12,389 passed / 2 failed / 570 targets」——passed 差 37 = 34 工件态 + 1 伞内债 + 2（r11 的 2 failed 与本次 3 个 FAILED target 的对应关系不可逐条追认,工件态类在两次全量重建间不保恒）;target 行数 609 vs 570 属量纲差异（result 行含 Doc-tests 行）,不作为回归判据。验收判据「0 新增 failed」按三类归因闭合成立。

**终读数补记**：本节回填后,执行报告与 `0d279017` 构成 W7 终态;同轮采样的 pool4 对照数字与 D5c 负向发现保持【待验证】标注不进阈值表。

## 五、遗留与移交

1. **O-3 doctor 段**：移交 nexus-app-server 域（AppServer 暴露 `observability_snapshot` 句柄 + doctor 探针接线）。
2. **读池真并发吞吐基准**：需多会话同时回放的负载形状（本节 2.4 负向发现）；建议随 AppServer 域批次的 e2e 负载基准同轮配对。
3. **CHANGELOG 本地件**：本轮 bullets 已补（W-G/W5′/W6/T 全量）；下次 tag 发布时随版本章节固化。
4. **基线 10 条 mismatch + G-160/G-57**：归因与不修理由见 ADR-328 附录 A.2/A.3（域外既有红,读数不变验收）。
5. **tmp 对照件**：`tmp/l3-baseline` worktree 已按 A.4 承诺移除（F-4,`git worktree remove` rc=0）。
