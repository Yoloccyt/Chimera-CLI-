# L3 存储层系统性重构收口 + 工具链并行调度收口 —— 执行方案（ADR-328 下半场）

- **日期**：2026-11-21
- **状态**：Approved（计划评审通过，波次分批实施）
- **伞决策**：ADR-328「L3 Storage 层系统性重构与 IO 调度收口」（本方案 = 其 D6 波次计划的下半场枚举，消除 `artifacts/plan.md` 悬空引用）
- **取证时点**：HEAD = `7bed8f36`（分支 `refactor/l2-tool-plane-round2`，工作树 clean）
- **证据等级**：A=本次直读/直跑可复核；B=登记面文本；C=文档主张未核对；D=盘上缺失/零载体。行号为时点读数，改动前按符号名重定位。

---

## 第 0 部分 · 前置澄清

### (a) 关键假设清单

| # | 假设 | 依据 | 若不成立的影响与替代路径 |
|---|---|---|---|
| A1 | 分支策略 = 继续 `refactor/l2-tool-plane-round2` | ADR-328 全部已落波次在此分支，基线对照（ADR-328 附录 A）连续 | 中途换分支会令基线对照失效；如需按层拆 PR 在本轮完成后处理 |
| A2 | ADR-328 为唯一伞，本轮不取新 ADR 号 | 剩余项均在 D3/D4/D6 框架内；接口偏离按其自身先例（D5b）以勘误节登记 | 执行期新裁决 ⇒ ADR-329+ 顺延（adr_index.md 现最大号 ADR-328） |
| A3 | `artifacts/plan.md`（ADR-328:9 引用）不在盘上 | A 级核验：仓库无 `artifacts/` 目录 | 剩余项编号以本方案枚举为准，G-1 同批登记进 ADR-328 D6l |
| A4 | 基线 `[SUM] ok=149/mismatch=11/env-fail=2/skip=7`（ADR-328 附录 A.2，B 级）全为既有红 | A.2 已用 worktree（`tmp/l3-baseline` @ 6608fbed）逐门归因 | 本轮只修其中 2 条（G-147、G-117），其余按「读数不变」验收 |
| A5 | 「W4-2」无落盘记录（commit 与 ADR 均无） | git log + ADR D6 各节 | 视为计划编号空洞，不追认不补造 |
| A6 | `io_flush_concurrency=4`、`read_pool_size=4` 为初值 | 与既有 DEFAULT_CONCURRENCY=8 / govd pr jobs=4 同量级 | 两者【假设】/【待验证】，W5-7 同轮配对后可调；不设机器门（ADR-328:305 裁决首轮只记录不设门） |
| A7 | doctor 是否持有 CbmrWriter/AppServer 句柄未验证 | `doctor/probes.rs:344/459/476` 现只消费 scc stats | O-3 带降级路径：不可达 ⇒ 纯 tracing 聚合并登记理由 |
| A8 | 全量回归基线 2 failed（r11 报告：65）用例本轮不追查 | 时点既有 | 验收口径=「不新增 failed」；重跑先现取用例名登记 |

### (b) 待确认核心问题（已全部裁决）

| 问题 | 裁决 |
|---|---|
| 本轮范围 | **全收口**：L3 下半场 + 治理债 14 项 + 工具链尾巴 |
| G-173 缺门（manifest 169≠声称 170、脚本 NOT-FOUND） | **勘误撤销**：ADR-328 增 D7b 节。理由=判据重复（G-27 族双门 `check_await_across_guard.py`+`check_lock_await.sh` 已全量覆盖 crates/*/src 锁跨 await + DashMap 重入零容差）+ 台账只减不增；门清单 169=终态 |
| W5-4 读并发方案 | **读连接池**：同一 DB 文件，1 写连接 + N 读连接（WAL 多读单写），零 schema 变更。反事实：文件分片引入跨片查询合并/启动修复跨片化/旧库迁移三重复杂度，收益仅在写侧（段文件本就是主存）。ADR-328「分片数」措辞以 D5c 勘误登记为「读并发度=池深」 |

---

## 第 1 部分 · 事实基线现取表（2026-11-21，HEAD=7bed8f36）

### 1.1 L3 层成员（唯一权威源，A 级）
- `scripts/check_dependency_rules.sh:90-91` `layer_of()`：`scc-cache|cmt-tiering|session-store) echo 3`；`.ps1:89-92` 镜像一致（parity 由 `check_layer_map_parity.py` 强制）；`Cargo.toml:44/:69` members 对拍一致。

### 1.2 成员装配态与规模（A 级）

| crate | src | tests | benches | 契约头(lib.rs:1-8) | 生产消费者 | 装配态 |
|---|---|---|---|---|---|---|
| scc-cache | 9 文件/3,750 行 | 6 文件（104 #[test]+19 tokio+1 proptest） | 3 | L3/**memory**/PRODUCERS 5/CONSUMERS 2 | chimera-cli(:95)、mca-gateway(:48) | **PRODUCTION-WIRED**：`composition.rs:354 SccCache::new`→`AppContext.scc`(:111)，doctor 真实消费（probes.rs:344/459/476） |
| cmt-tiering | 6 文件/1,991 行（W2-1 后 −78%） | 5 文件（52+16+4 proptest） | 1 | L3/**sqlite**/PRODUCERS **0**/CONSUMERS 1 | chimera-cli(:55) | **PRODUCTION-WIRED 仅 TUI 路径**：`commands/tui.rs:281`→`experience_loop.rs:339 ExperienceCardStorage::new`（:348 降级内存态） |
| session-store | 9 文件/7,101 行 | 3 文件（71+21+1 proptest） | 2 | L3/**sqlite**/PRODUCERS **0**/CONSUMERS 2 | chimera-cli(:49)、nexus-app-server(:32) | 写面 **WIRED**（`composition.rs:759 CbmrWriter::open`→`AppServer::with_session_store`，:761-770 N-4 降级）；读面 **WIRED**（`server.rs:376`→`:412 replay_thread_from_store`，ADR-292 D4） |

三 crate 均 `#![forbid(unsafe_code)]`；src 内零 mpsc/unbounded/VecDeque；锁跨 await 双豁免表均无 L3 条目。

### 1.3 L3 出入站依赖边（A 级，dep_edge_freeze 198 内部边）
- **入站 5 生产边**：chimera-cli→{scc-cache:231, cmt-tiering:36, session-store:57}、mca-gateway→scc-cache:139、nexus-app-server→session-store:157
- **出站 9 条**：scc-cache→{event-bus:199, nexus-contracts:200, nexus-core:201, nexus-events:202}；cmt-tiering→{event-bus:81, nexus-contracts:82, nexus-core:83}；session-store→{nexus-contracts:210, nexus-core:211（DP-5/W3-1 授权向下边）}
- **dev-dep**：gea-activator/hcw-window→scc-cache（合法豁免）；chimera-mas:97、seccore:71→cmt（dev 面）；osa-coordinator:44→cmt = **stale**（src 零引用）→ 本轮摘除
- 边方向核实：`session-store/Cargo.toml:19 nexus-core`，nexus-core 无反向依赖，实际 use 在 `tree.rs:59 PragmaCapable` ⇒ L3→L1 向下合法

### 1.4 事件面（A 级）
NexusEvent **155 变体**（本轮**不变不增**）；`bus/mod.rs:73 CRITICAL_MPSC_VARIANTS=18`、`:80 CRITICAL_TOTAL=22`；cmt 三变体零生产构造点登记于 `event_ownership_baseline.txt:35-37`（禁删，保留）。

### 1.5 治理门与台账（A/B 级）
- 门总数 **169=162 light+7 heavy**；needs 声明 **0**；tasks.toml 10；基线台账 `ok=149/mismatch=11/env-fail=2/unknown=0/skip=7`（B）
- G-172 **绿**：derived=8/registered=8（wired=5/internal=2/dormant=1）/unregistered=0（manifest:2101-2112 + check_l3_producer_presence.py:160-190）
- **census 漂移实锤**：`govd/tests/test_govd.py:40` = 165/158/7 vs manifest 169/162/7（差 4=G-169..172）⇒ G-147 既有 mismatch
- **G-117** env-fail：输入 `bus.rs` 已迁 `bus/` 目录未同步
- G-173：manifest 0 命中 + 脚本 NOT-FOUND（ADR-328:284-285/:332 悬空主张）
- 台账：bench_inventory_freeze 64 dev-only（L3 4 行）；topk 台账门=**G-21**（非 G-22），`topk_sortby_freeze.txt:25`=scc-cache/prefetch.rs:364；perf_thresholds 含 2 个 L3 bench；coverage 无 L3 floor
- 锁守卫：`check_await_across_guard.py`（ALLOWLIST:64+FREEZE:66 双表 1:1）+`check_lock_await.sh`——L3 零条目

### 1.6 测试基线（B 级）
全量 12,389 passed/2 failed/570 targets（r11 2026-11-14，--no-fail-fast --jobs 2）；L3 三 crate **604/0/5 ignored（31 targets）**（ADR-328 A.1）。

### 1.7 L1 io_dispatch 现况（W5-1 已落，A 级直读签名）
`crates/nexus-core/src/io_dispatch.rs`：`IoDispatchError<E>`(:57)、`IoBudget`(:88)→`IoPermit`(:140)、`OrderedCollector<T>`(:158，`into_ordered`:206 缺口⇒`NexusError::IoSequenceGap` error.rs:67)、`BatchOutcome`(:238)、`pub async fn run_blocking`(:314)。**l1_dead_surface_freeze 登记 IoBudget/IoPermit/OrderedCollector 三行零装配（解除条件=W5-5）**。

---

## 第 2 部分 · L3 深度尸检（剩余病灶）

> 上半场已消解病灶见 ADR-328 D6c~D6j。以下为现取仍存活者（现象→证据→根因→处置）：

| # | 现象 | 证据 | 根因 | 处置 |
|---|---|---|---|---|
| P1 | D7 声称 G-173+门 170，实盘 169、脚本缺 | ADR-328:284-285/:332 | 落档先于实现未回写 | 勘误撤销（D7b）⚖ |
| P2 | D6 施工事实缺 W4-3/4/5（commit 428601f2/8330cb8f/380cce18） | git log vs ADR | W3-1 批更新漏补 | 补登（D6k） |
| P3 | :9 计划引用 `artifacts/plan.md` 悬空 | 盘上无 artifacts/ | 本地快照未入库 | 改指本文档+D6l 枚举 |
| P4 | CODE_WIKI scc 条目仍主张 WAL/WalTrait/wal.rs（:315-324） | A 级 | G-41 修复漏 scc 条目；G-41 是否漏检需现取 | 修文档；门绿文档 stale ⇒ 修判据 |
| P5 | SQLITE_SCHEMA 死表×3 + §4 引用已删 migrator.rs；无机器门守护 | A 级 | W2 退场批下游同步未含此文档 | 删死行+纳入 check_doc_drift 扫描面（改判据不新增门） |
| P6 | G-84 note 仍引已删写点与「入口 26」读数 | manifest | 删条目未同步 note | note 修订 |
| P7 | census 钉点漂移 165 vs 169；G-147 红 | test_govd.py:40 | 加门批未同批更新钉点 | 更新钉点 |
| P8 | G-117 输入路径漂移 | ADR-328 A.2:354 | 判据脚本未随 bus/ 迁移改 | 修判据（env-fail 2→1） |
| P9 | osa stale dev-dep | Cargo.toml:44 | cmt 四层退场后残留 | 删除 |
| P10 | session-store 写面跨会话全局串行 | writer.rs flush 结构 | 上半场未到 W5-3 | 重定义：组=原子调度单位 |
| P11 | TreeIndex 单连接串行读写（tree.rs:98） | A 级 | 上半场未到 W5-4 | 重定义（读池 ⚖） |
| P12 | L3 手写阻塞桥与 L1 原语并存（writer.rs:129-145；cmt 32 处直接 spawn_blocking） | A 级+l1_dead_surface_freeze | W5-1 只建未接（过渡态） | 收敛 L1 单一真值源 |
| P13 | flush_failures 计数无聚合出口 | writer.rs AtomicU64 | W4-1 范围止于正确性 | 补齐（W6） |
| P14 | CHANGELOG L3 小节只有 W0 bullet | CHANGELOG.md:7-23 | 波次未同步权威源 | 补登 |
| P15 | governance-shadow 冗余对拍通道 | ci.yml:569-594 | govd 已默认+阻塞 | 评估退役（机检条件 :553-566） |
| P16 | needs 机制 0 使用 | manifest grep=0；规格书在盘 | W3a 已备未执行 | 删除（T-1） |
| P17 | cron 04:00 三工作流同窗 | bench_check.yml:47 注释点名 | 历史堆积 | 错峰 |
| P18 | CI check job 残留 6 串行静态步+11 selftest 前导 | ci.yml:137-155 | TC-C 收敛遗留 | 保留+登记理由 |
| P19 | 预取学习面 dormant | G-172+D6f | W2-5 已裁决 | 保留不动 |
| P20 | cmt 事件生产者面 PRODUCERS:0 | 契约头+event_ownership_baseline:35-37 | DP-4=A | 保留不动（红线禁删变体） |

---

## 第 3 部分 · 目标架构与接口契约

### 3.1 重构后 L3 模块树

```
crates/scc-cache/src/            【收口，零改动】纯内存；无 rusqlite/无通道/无队列
crates/cmt-tiering/src/          【W5-6 内部收敛】lib.rs error.rs decay.rs experience_card_storage.rs storage_impl.rs types.rs
crates/session-store/src/        【W5-5/W5-3/W5-4/W6 主战场】
  types.rs(StoreConfig+加性字段) writer.rs(CbmrWriter：+IoBudget/+OrderedCollector/+BatchOutcome/+并行flush/+observability_snapshot；−本地run_blocking)
  tree.rs(TreeIndex：writer+readers[N] 读池) 其余不动
```

### 3.2 接线契约（Rust 2021 可编译形态）

```rust
// ===== L1 既有（io_dispatch.rs，本轮零改动）=====
pub async fn run_blocking<F, T, E>(f: F) -> Result<T, IoDispatchError<E>>  // :314
pub struct IoBudget { /* Semaphore 背压：acquire 等待而非丢/无界 */ }        // :88
pub struct OrderedCollector<T> { /* into_ordered 缺口⇒NexusError::IoSequenceGap */ } // :158/:206
pub struct BatchOutcome { /* new(total, ok, fail) 守恒即校验 */ }            // :238

// ===== session-store：StoreConfig 加性字段（types.rs:281）=====
#[serde(default)] pub io_flush_concurrency: usize,   // 跨会话并行 flush 额度；1=串行逃生门；默认 4
#[serde(default)] pub read_pool_size: usize,         // TreeIndex 读池深；默认 4

// ===== CbmrWriter flush 状态机（writer.rs:634 重定义）=====
// Pending(append Ok，W4-1 语义不变) → Grouped(锁内快照分组后立即释放锁，组内=Offset.seq 严格单调)
//   → Dispatched(每组先 acquire() IoPermit 再进 L1 run_blocking；FuturesUnordered 收集)
//   → Persisted | Failed(按 W4-1 持久化边界回填) → Counted(BatchOutcome 守恒) → Observed(tracing)
// 不变量：I1 同会话相对序不变；I2 提交序=归位序（缺口⇒IoSequenceGap⇒Err+回填）；
//        I3 append Ok⇒不丢（W4-1 proptest 续效）；I4 SQLite 单写者；I5 额度等待不持锁

// ===== TreeIndex 读池（tree.rs:97 重定义）=====
pub struct TreeIndex {
    writer: Arc<Mutex<rusqlite::Connection>>,            // 原字段改名，单写者
    readers: Box<[Arc<Mutex<rusqlite::Connection>]]>,    // N=StoreConfig.read_pool_size
    rr: std::sync::atomic::AtomicUsize,                  // 轮询选读连接
}
// 读路径→readers[rr%N]；写路径不动；磁盘格式零变化；公开 API 零变化

// ===== W6 可观测（留 L3）=====
pub struct FlushObservability { groups_total, groups_ok, groups_failed, pending_events, last_flush_latency_ms }
impl CbmrWriter { pub fn observability_snapshot(&self) -> FlushObservability }

// ===== cmt（W5-6）=====
// experience_card_storage.rs 11 个 async 入口(:96-:628) spawn_blocking → L1 run_blocking；
// 错误映射 IoDispatchError→CmtError::StorageError；不挂 IoBudget（无证据的过早约束）
```

★ Insight：接线只做「收敛+并行」不新增抽象——三原语在 W5-1 已带「背压等待/缺口显式报错/守恒即校验」不变量落位，L3 侧是把调用形状对准原语而非造第四个调度器（ADR-328 Context.5）。

### 3.3 类型归属
已下沉（不动）：Tier→L0 ArchiveTier、eviction→L1、io_dispatch→L1、PRAGMA→L1（journal_mode=WAL/busy_timeout 留 L3 本地）。留 L3：SessionEvent/SessionId/Offset/CacheStats/CapabilityEntry/StoreError/CmtError/FlushObservability/StoreConfig。

### 3.4 破坏性变更点与兼容窗口
全部非对外破坏：StoreConfig 加性（serde default）、writer 本地 helper 删除（crate 私有）、TreeIndex 字段重排（公开 API 零变化）、cmt 内部替换、G-173 勘误（登记面）。并行 flush 行为变化以 `io_flush_concurrency=1`（env 逃生门 `CHIMERA_STORE_FLUSH_CONCURRENCY`，回滚动作非功能标志）兜底。

---

## 第 4 部分 · 工具链依赖梳理与并行调度重构

### 4.1 分类表
| 域 | 场景 | 类型 | 共享状态 | 副作用/幂等 | 顺序敏感 |
|---|---|---|---|---|---|
| dev 治理 | govd light 门 ×162 | IO+CPU 混合 | 多数只读 | 幂等 | exclusive 链 |
| dev 治理 | heavy ×7（rust-build） | CPU 密集 | target/ | 有产物 | 必须串行 |
| dev 治理 | selftest 前导 ×11 / fmt/typos/taplo/machete | 轻 | 只读 | 幂等 | 步序 |
| dev 治理 | clippy | CPU 密集 | target_clippy* | 幂等 | --jobs 2 |
| dev 测试 | nextest ci-fast | CPU | 独立 tmp | 幂等 | threads=4 钳制 |
| 运行时 | L2 工具调用 | IO 为主 | plane 状态 | 有副作用 | seq 保序+写屏障 |
| 运行时 | L3 存储写 | IO 密集 | SQLite 单写+段文件 | append-only | 同会话严格序 |
| 运行时 | L3 存储读 | IO 密集 | 读池 | 无 | 会话内序 |
| 运行时 | ComputeBridge | CPU | 专用池 | 禁 IO/await | 结果序=输入序 |
| CI | 夜间 cron 七工作流 | 混合 | CI 资源 | 有 | 04:00 同窗 |

### 4.2 DAG 与关键路径
```
[dev 门] govd planner（needs=0 ⇒ 162 light 平铺 4 并行）；互斥簇：exclusive+cargo_semaphore+heavy resource=cpu
  关键路径（2026-11-18 A/B 实测）：check_doc_drift / crate_contract / audit_fnlen；jobs1 398.9s→jobs4 147.0s=2.71×
[CI] check → (e2e ∥ doctest ∥ loom ∥ mca-feature ∥ benchmark ∥ governance-shadow)
[运行时] BatchPlan(seq) → PlanRunner 波次(写屏障) → provider 闸 → L3 IoBudget → run_blocking → SQLite/段文件
```
P18 反事实：clippy 移入 manifest 会与 heavy 在 cargo_semaphore 下互斥变慢；轻步拆 job 徒增 CI 分钟 ⇒ 保留+登记理由。

### 4.3 调度器设计 = 四个既有调度面的收口，不造第五个
反事实：① ADR-328 Context.5 明令；② W5-1 原语正是为背压/保序/守恒而建，只差接线；③ 新调度器=新 crate/新运行时双重撞红线。

| 调度面 | 职责 | 本轮动作 |
|---|---|---|
| govd | 门级并行（pr=4/nightly=2/release=1/local=1） | census/W3a/shadow 退役/cron 错峰 |
| PlanRunner/BatchPlan | 工具调用波次+seq 归因 | 零改动 |
| ComputeBridge | tokio↔rayon 桥（block_in_place） | 零改动 |
| io_dispatch | tokio↔阻塞 IO 桥 | L3 三处手写桥收敛于此 |

背压=IoBudget 等待；有序重组=OrderedCollector 按 Offset.seq；取消/超时=不加组级超时（busy_timeout=5000 已是 IO 级超时，组级超时造「部分持久化+主动放弃」更糟语义）；错误聚合=BatchOutcome 守恒+W4-1 回填；可观测=tracing+flush_failures+env 逃生门。

### 4.4 禁止并行清单
SQLite 并发写（WAL 单写者）；同会话段追加（seq 单调）；cargo 系互相（cargo_semaphore）；rayon 闭包内 IO/await；变异/负控门（G-160 独占）；criterion 同目录；L3 锁跨 await（G-27 族双门）。

### 4.5 并发正确性验证
proptest（既有保批/序保真续效+新增）；确定性断言不比墙钟（Barrier+timeout）；loom=DP-8 暂缓；故障注入沿用 inject_failure（segment.rs:313）+预算饥饿场景；确定性重放=CHIMERA_INDEX_PROBE+k-way replay 逐条等价串行基线。

---

## 第 5 部分 · 分阶段实施计划

编号：W-G→W5′→W6→W7；Track C 与波次二并行（T-1 在 G-6 后）。每项=单原子 commit。关键路径：W-G→S5-1→S5-2→S5-3→S5-4→W6→W7；独立支线 S5-5/S5-6/Track C。

### 波次一 W-G（8 项）
G-1 ADR-328 补登 W4-3/4/5（D6k）+剩余项枚举（D6l）+plan.md 引用改指本文档；G-2 D7b 撤 G-173；G-3 CHANGELOG 补 W1..W5-1；G-4 CODE_WIKI scc 条目去 WAL 主张（先现取 G-41）；G-5 SQLITE_SCHEMA 删死表+纳入 doc-drift 扫描面；G-6 census 165→169；G-7 G-117 路径修复；G-8 osa 摘 stale dev-dep+G-84 note 修订。
验证：门台账 ⇒ ok=151/mismatch=10/env-fail=1/skip=7；cargo check --workspace --all-targets --jobs 2 EXIT=0。

### 波次二 W5′（8 项）
S5-1 StoreConfig 加性字段+CbmrWriter 挂 IoBudget（暂串行）；S5-2 flush 组体走 L1 run_blocking+删本地 helper+l1_dead_surface_freeze −3 行；S5-3 OrderedCollector 归位+BatchOutcome 守恒；S5-4 跨会话并行 flush（flush_groups_parallel 接缝+env 逃生门）；S5-5 TreeIndex 读池；S5-6 cmt 11 入口收敛；S5-7 基准（bench_microbatch_parallel/bench_read_pool_read，只记录不设门）；S5-8 派生链同步（先 --install 后 --write）。
验证：L3 三 crate ≥610/0；clippy 绿。

### 波次三 W6（4 项）
O-1 FlushObservability 快照；O-2 tracing 字段（groups_total/groups_ok/groups_failed/batch_events/flush_failures_total/flush_latency_ms/queue_depth）；O-3 doctor session-store 段（带降级）；O-4 口径入报告。

### 波次四 W7（6 项）
F-1 全量回归（0 新增 failed）；F-2 门台账终态+记账闭合；F-3 ADR-328→Accepted（已收口）+实测回填；F-4 移除 tmp/l3-baseline worktree；F-5 执行报告落盘；F-6 记忆更新。

### Track C（5 项）
T-1 W3a needs 删除（按规格书）；T-2 shadow 退役评估（机检条件满足才删）；T-3 cron 错峰（04:00→04:30）；T-4 CI 6 串行步登记理由；T-5 外溢核对。

---

## 第 6 部分 · 验收与测试矩阵

### (a) 测试用例（正负双向，谁改回去必红）
| 测试 | 位置 | 断言要点 | 变异牙齿 |
|---|---|---|---|
| flush_concurrency_respects_budget | writer.rs #[cfg(test)]（经 flush_groups_parallel 接缝） | 额度 2、5 组：峰值在飞≤2；全组完成；BatchOutcome.is_balanced | 摘 acquire 红 |
| ordered_collector_gap_errors_and_requeues | 同上 | 缺口⇒IoSequenceGap⇒Err⇒W4-1 边界回填 | 换完成序收集红 |
| flush_groups_preserve_per_session_order | 同上 | 3 会话交错并行⇒每会话 seq 严格递增 | 组内拆并行红 |
| batch_outcome_imbalance_rejected | 同上 | new(5,2,2) 构造即 Err | 绕过校验红 |
| read_pool_concurrent_reads | tree.rs #[cfg(test)] | N=2：Barrier(2)+timeout(2s) 两读者同时持不同连接；结果≡基线 | N=1 timeout 红 |
| read_pool_size_one_degrades | 同上 | =1 逐字等价旧行为 | — |
| 并行 flush 回放一致性 | tests/consistency_matrix.rs | replay≡串行基线逐条 | 序破坏红 |
| 预算饥饿 | consistency_matrix 追加 | 组数>额度：全完成、顺序归位 | 摘 acquire 红 |
| store_via_run_blocking_semantics | cmt #[cfg(test)] | store/query 等价+错误映射 | 纯收敛 |

### (b) 确定性
CHIMERA_INDEX_PROBE 回归；既有 proptest 续效；loom=DP-8 暂缓。
### (c) 基准（同轮配对，全标【待验证】不设门）
bench_microbatch vs bench_microbatch_parallel；bench_read_pool_read（N=1 vs 4）；cmt pragma bench。退化>10% 停下分析（工程纪律）。
### (d) 治理门
门台账 ⇒ ok=151/mismatch=10/env-fail=1/skip=7（G-160 env-fail 按设计保留）；记账不闭合退 2（run_gate_manifest.py:660-668）；本轮零新增门；G-172 保持绿（observability_snapshot 为读侧快照，执行时现取 WRITE_NAMES 判据确认）。
### (e) 量化验收
①L3 ≥610/0；②全量 ≥12389/0 新增 failed；③门台账达标+G-172/G-21/G-27/G-59/G-70/G-90/G-131/G-167 全绿；④l1_dead_surface −3 行；⑤CI check 绿+e2e/mca-feature 无回归；⑥bench 不进 perf_thresholds。

---

## 第 7 部分 · 可回溯性设计

### 7.1 追溯矩阵
P1→D7b ✅⚖；P2→D6k ✅；P3→改指 ✅；P4→G-41 ✅；P5→doc-drift ✅；P6→note ✅；P7→census ✅；P8→G-117 ✅；P9→摘依赖 ✅；P10→flush_groups_parallel ✅；P11→读池 ✅⚖；P12→run_blocking 收敛−3 行 ✅；P13→O-1~3 ✅；P14→CHANGELOG ✅；P15→T-2 ✅；P16→T-1 ✅；P17→T-3 ✅；P18→T-4 ✅；P19/P20→保留。
❌ 否证不施工：融合文档 pyramid/experience-card-storage crate/~53 crate（D1）；scc hnsw 后台重建传闻（NOT-FOUND，semantic_cache.rs:25 否决）；L3 锁跨 await 违规（双门+直查均无）。

### 7.2 ADR 清单
ADR-328 修订四节：D6k（W4-3/4/5 施工事实）、D6l（剩余项枚举）、D7b（G-173 勘误撤销）、D5c（读池偏离：「分片数」→「读并发度=池深」）。新号预留 ADR-329+。

### 7.3 台账变更（只减原则）
l1_dead_surface_freeze −3 行；dep_edge_freeze 0；bench_inventory 0；event_ownership_baseline 0；census 钉点 165→169；文档同步若干。

---

## 第 8 部分 · 风险登记册与不做清单

### 8.1 风险登记册
| # | 风险 | 概率 | 影响 | 缓解 | 熔断 | 回滚 |
|---|---|---|---|---|---|---|
| R1 | 并行 flush 段文件损坏/重复 | 低 | 高 | 组=原子+W4-1 rollback_batch+proptest | 回放不等价红 | revert S5-4 或 env=1 |
| R2 | 读池 WAL checkpoint BUSY | 低 | 低 | busy_timeout=5000+wal_autocheckpoint=1000 | 读错误率升 | =1 或 revert |
| R3 | IoBudget 等待持锁死锁 | 低 | 高 | I5 不变量+G-27 双门 | 门红/挂起 | revert S5-1/2 |
| R4 | G-6/T-1 同文件冲突 | 中 | 低 | 顺序执行 | — | 各自 revert |
| R5 | 判据修复误伤 | 低 | 中 | 先 selftest；fail-closed | selftest 红 | revert |
| R6 | OOM | 中 | 中 | --jobs 2；bench 单独跑；D 盘 73.2GB 空闲 | rc101/E0786 | 降 jobs 1 |
| R7 | doctor 句柄不可达 | 中 | 低 | O-3 降级 | — | 降级即终态 |
| R8 | shadow 退役条件不足 | 中 | 低 | 机检条件不满足⇒登记跳过 | — | 不删即无回滚 |

### 8.2 不做清单
①不删 3 个零构造事件变体；②不删预取 dormant 面；③不接 PlanRunner；④不新增 crate/变体/门；⑤不做文件分片/loom/cmt IoBudget；⑥不修 G-57/G-160；⑦不动 CI 6 串行步；⑧不动融合文档层图；⑨不做 GPU/SIMD/R2/RL/Python/Node、scc 不接 io_dispatch；⑩不追 W4-2 空号与基线 2 failed 用例；⑪不重造调度器。

---

## 验证方式（端到端）
1. 波次一后：门台账 ok=151/mismatch=10/env-fail=1/skip=7 + cargo check EXIT=0
2. 波次二后：L3 ≥610/0 + 变异牙齿复跑 + G-59→G-70 按序绿
3. 收口：全量回归 0 新增 failed + 门台账终态 + W5-7 同轮配对入报告 + worktree 清理
4. 每项提交前按工具链 env 块设环境；HEREDOC 提交+逐文件 add；外溢以「同批登记」列逐项核对
