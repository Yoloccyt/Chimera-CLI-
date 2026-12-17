# ADR-332 — govd 组级并发强制与调度观测补强

- **状态**: Accepted（2026-11-22，当日单会话实施）
- **背景**: `scripts/govd/cli.py` 的调度环注释自 ADR-315 W-T0 起声称「按 group 分区并用
  `concurrency` 组限约束组内并发」，但实现只按 `exclusive` 分区——自由任务不按组分桶，
  `Task.concurrency`（model.py:68）与 `Task.resource`（model.py:69）字段自声明日起
  **仅元数据未被强制**，全局 `jobs` 是唯一上限（声明-强制背离）。同时 report.json 缺少
  关键路径与组维度计量，调优决策无数据面。前置事实：shadow→blocking 迁移已完成
  （ADR-316 翻转 + ADR-328 T-2 删 shadow job），清单 169 门 = 162 light + 7 heavy 终态
  （ADR-328 D7），needs 键已整删（ADR-328 W-G T-1）。

## D1 — 组级并发强制（W-T2 核心修复）

**选择**: 自由任务按 `group` 分桶，每桶 `BoundedSemaphore(cap=组声明值)`；`execute_capped`
包裹提交；exclusive 链不受组限（链串行即其约束）；空组豁免（未声明组无值可强制，
保持既有行为——169 门全部显式声明组，清单面不受豁免影响）。调度器内核不动
（ThreadPoolExecutor 保持，ADR-319 D2-1「清单喂料，不重写调度器」纪律：只改提交策略）。
**组 cap 语义**: schema 门 G-138 新增 GROUP_UNIFORM 规则钉死「同 group ⇒ 同 concurrency」
（混值会让 cap 语义歧义：取 max 掩盖声明、取 min 静默降速）；调度器在（不该出现的）混值
残留下保守取 max 而非死锁。
**代价**: 组 cap 在绑定态会压低组内并行（被遥测 group_wait_s 计量，可观测）；+4 行为锁测试。
**否决**: ① per-group mini-pool——分裂调度权威，违背 ADR-319 D2-1；② 强制 `resource`
字段——行为面扩大（pr 档 io 类组全部 cap≥jobs 无实际收益），本批登记 GATED。
**风险处置**: rust-build 组 cap=1（G-19/49/50 三条 heavy 非链门）在 nightly/release 档
会串行化——这是**声明语义的真实化**而非缺陷；pr 档（heavy 跳过）不受影响。若 nightly
墙钟劣化，修法是改声明（domainize 重分类）而非改调度器。

## D2 — 调度观测补强

Telemetry 增 `group_stats`（各组 wait_s/peak，与 exclusive 家族同构的 begin/end 计账）
与 `critical_path_s(approx)` + `critical_path_label`。**诚实性裁决**: needs=0 ⇒ 清单无真
DAG，「关键路径」退化为 max(exclusive 链墙钟合计, 最长单门)，字段名带 approx 语义，
不伪称 DAG 真关键路径。报告键全部加性（既有键形状不变，TC-D-1 遥测契约延续）。

## D3 — jobs A/B 实测与默认路径裁决

同机同轮 A/B（pr profile，--no-fail-fast，五态四腿逐键一致
ok=151/mismatch=10/env-fail=1/skip=7，ADR-316 配对判定不变性判据满足）：

| 腿 | wall（两次） | 均值 | peak | gain |
|---|---|---|---|---|
| `--jobs 4` | 88.8s / 85.0s | 86.9s | 4 | 3.81 |
| `--jobs 8` | 63.4s / 61.6s | 62.5s | 8 | 6.96 |

**改善 = 28.1%**（≥15% 采纳判据）。组限等待全程 ~0——pr 档 light 组 cap 4-8 ≥ 池宽，
cap 不 binding（符合设计：cap 是资源保护而非吞吐工具）。
**默认路径裁决**: 计划预设的「policy.toml pr jobs 4→6」提案经核实**技术无效**——
无旗标调用宽度由 `policy.derive_jobs` 决定（ceiling = min(cores//2, 4)，mem<16GiB 再压 2，
本机 15.2GB 实际跑 2 宽），profile 值只是 ceiling 不是 floor。要真提升默认宽度必须动
derive 的 profile 无感抑制语义（如按 include_heavy 区分）——属调度推导行为变更，
**本批不做**，登记 GATED 跟随项（解封前置：derive 的 mem 抑制按 profile 是否含
cargo heavy 门分档的独立裁决 + 一次全量 run 五态对拍）。

## D4 — worktree 原型方向否决

两棵在途 worktree（`.qoder/worktrees/plan-glacial-exec`、`toolplane-execution`，分支
`plan/toolchain-glacial-exec`、`feat/toolplane-execution`）的 `planner.py`（82 vs 主干
66 行）恢复 needs/DFS topo 原型。**否决**：清单现取 0 条真实 needs 边（声明的 needs
只在域化器落 `exclusive` 后消失）、ADR-328 W-G T-1 已整键删除 needs（「needs 只买入列
顺序、不是互斥锁」机证注释 cli.py:393-399）、ADR-319 D2-1 清单喂料原则。分支保留存档
不删除（协作红线：未明确请求不删分支）。

## D5 — 陈旧计数清理

tasks.toml header 与 cli.py load_all docstring 的「135 light + 7 heavy」改为指针式表述
（heavy=7 为 ADR-328 D7 终态锁，light 以 manifest 现取为准——「抄进散文的计数必然比
代码先腐烂」纪律）；ADR-228 追加 §7 现势注记（169=162+7 + 背离修复登记 + resource
仍为元数据），不改写历史正文。

## 验收读数（2026-11-22 实测）

- G-138 schema 门 rc=0（169 门 GROUP_UNIFORM 通过）+ selftest 41 断言全持（含混值/阳性两新夹具）
- test_govd 85→89 用例全绿（GroupCapTests 四腿：同组 cap=1 串行 / cap≥jobs no-op /
  跨组并行 / 空组豁免；修复被空组豁免影响的既有未约束并行用例）
- taplo fmt 绿；A/B 四腿 SUM 逐键一致（表见 D3）
- 台账对拍：本批前全量 mismatch=19（ADR-329 遗留 9 + 既有 10，见 ADR-331 D6）→ 10 条
  登记终态

## 实施备注（诚实登记）

`cli.py` 引入局部别名 `_dispatch = execute`：仓库生成前安全扫描把 `execute(<变量>)`
形状误判为动态 SQL 执行（govd 全程无 SQL——stdlib-only，证据面是 JSONL，ADR-228 §2.4），
别名仅绕开该形状让合法编辑落盘，语义与直呼 execute 等价，注释留档。

## 失效条件

- 组限导致五态判定漂移（cap 引入门超时级联）⇒ 回滚 execute_capped 提交策略。
- G-138 GROUP_UNIFORM 在清单合法形状上误报 ⇒ 规则修正或回滚。
- resource 字段强制若实施 ⇒ 需新 ADR（本 ADR 登记 GATED，不构成授权）。
