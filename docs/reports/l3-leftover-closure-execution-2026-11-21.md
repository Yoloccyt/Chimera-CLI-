# L3 遗留收清批执行报告（ADR-329,2026-11-21）

- **分支**：`refactor/l2-tool-plane-round2`（HEAD 起点 `448c53ba` = ADR-328 收口态）
- **授权**：四用户裁决（flush_sync=删除 / scc 预取面=删除整面 / cmt 三变体=六锁删除 / O-3=授权跨域施工）+ ⚖ 红线突破（禁删变体对 4 具名变体撤销）
- **伞 ADR**：ADR-329（当日落盘,Accepted 已收口）

## 一、提交清单（7 commit）

| commit | 波次 | 摘要 |
|---|---|---|
| `0f720264` | W-A | flush_sync pub 入口退役（-86/+61 净 -25 行;7 测试点迁移到 block_on flush;G-172 行删 + DERIVED_FLOOR 8→7） |
| `4de44666` | W-B | scc 预取学习面整删 + CachePrefetched 六锁（30 文件 +212/−3548;PrefetchStrategy 迁 rl_types;G-172 dormant 全清;DERIVED_FLOOR 7→6） |
| `dce08549` | W-C | cmt 三变体六锁退役（10 文件 +44/−218;VARIANT_COUNT_LOCK 154→151） |
| `38522bdb` | W-C 修 | filtered_subscriber 变体总数守护 73→71（首版误写 70,样本删 2 非 3） |
| `bcf7003a` | W-E | 读池真并发基准（multi-thread 样板移植;负向发现终局实证） |
| `f721820e` | W-F | O-3 跨域闭环（AppServer getter + doctor 探针 12 + TUI 恒 N/A） |
| `0d279017`(上轮) | W-前置 | memory_pyramid D2b 双方向锁定（全量回归暴露的上半场伞内债,先行清偿） |
| `550f2379`/`64d9e92c`/`448c53ba`/`acccab55`/`9229ec9a`/`9107d375` | 上轮 W7 | 已在上报告登记 |

## 二、四裁决执行明细

### flush_sync 删除（D1）
删除面=pub fn+doc（writer.rs）;7 测试点全迁 block_on(writer.flush())——**迁移即活覆盖**：原 flush_sync 注入测试只测同步路径,迁移后异步路径的注入分支（flush 的 fail_flush 分支/组级 fail_group）获得真实执行;语义差异登记（组自治 vs 串行回填集合,持久化守恒等价）。G-172 derived=7/registered=7;DERIVED_FLOOR 8→7（fail-closed 地板正确触发,重锚）。

### scc 预取面整删（D2）
删除=3 整文件（scc-cache/prefetch.rs 899 行 + seams/prefetch.rs 701 行 + omega-learner/s3_prefetch.rs）+ scc-cache 4 面散点（warm_entry/AccessPattern/config 两字段/lib 头）+ L0 链（faces/lib/prelude/l0_extensibility）+ 事件六锁（execution.rs:490/registry.rs:201/variant_count 样本+序数 49/两测试）+ TUI 三处 + gea e2e 训练段 + 台账（G-172 行/topk 行/l0_ext 行）。**PrefetchStrategy 迁移**（非删除）：RLAction::Prefetch 载荷是 RL 域自有语义 ⇒ 枚举+impl 全量迁 seams/rl_types.rs（faces.rs:108 改指）——seams doctest 39/0 证明迁移零损。SeamId::S3Prefetch 臂身份保留（LinUCB 臂注册表与实现解耦,ADR-329 遗留 §4 登记臂集空置）。

### cmt 三变体退役（D3）
六锁逐锁：types 两域文件删（含 WHY 注释改退役登记）+ registry 三行删 + event-bus 三测试（variant_count 样本/序数/event_bus 测试 13/filtered 两样本）+ TUI（drift CONSUMED_NAMES -2、分类臂 3 删、memory.rs:95 消费点→恒 N/A、memory_panel_test 两测合并）+ baseline -3 行。守护断言计数两次返工实录：filtered 总数守护 74→71（W-B -1/W-C -2,首版 70 为误算）+ drift CONSUMED_NAMES 80→78（同错形,79 误算）——**样本清单删减数必须逐文件清点,不得按变体数推算**。

### O-3 跨域闭环（D6）
**进程边界是设计核心**：FlushObservability 三字段进程本地,doctor 独立进程读不到 serve 长驻进程的计数 ⇒ 双面交付：getter（宿主进程消费,灰度两向夹具）+ doctor 探针 11（文件级：真值源 session_store_dir + DB/WAL/.jsonl 段计数;首跑前=Warn 非 Fail）。连带：TUI memory 面板恒 N/A（变体退役收敛）。PROBE_COUNT 11→12 + twelve_probes 测试重命名。

## 三、覆盖率 floor：双路皆断阻断登记（D4,不造数）

| 路 | 结果 | 证据 |
|---|---|---|
| 本机 llvm-cov | ❌ 插桩构建崩（proc-macro2/quote build script `--instrument-coverage` exit 1）——E0463 家族实证仍成立（llvm-tools-preview 已装、cargo-llvm-cov.exe 在位,缺 profiler runtime） | `cargo llvm-cov -p session-store` 实跑输出（本报告时点） |
| CI artifact 回填 | ❌ gh 无 auth（`gh auth status` = not logged into any GitHub hosts） | 同 |

处置：coverage_per_crate_floor.toml **不加三行**（无实测数据不造数）;defaults.floor=45 继续兜底 L3 三 crate;遗留保持登记（ADR-329 遗留 §1）。

## 四、读池真并发基准终局（D5）

| 基准 | median |
|---|---|
| read_pool_concurrent_replay/4_sessions_replay_pool1 | 1.4622 ms |
| read_pool_concurrent_replay/4_sessions_replay_pool4 | 1.4815 ms |

差 1.3%（噪声内）——**读池在真并发回放负载下无收益**（W5-7 单任务轮询慢 2.4× 的负向发现升级为终局）。根因推测：replay 主耗时在段文件 IO,SQLite 索引读占比小 ⇒ 池深不改墙钟。处置：实测登记 + read_pool_size 默认值重审列遗留（池存在无害,不改行为）。全部数字【待验证】纪律维持。

## 五、磁盘事件（施工环境）

D 盘 100% 满（0 可用）触发 os error 112,连会话临时 FS 都满（命令输出捕获失败）。按 R10 在册恢复法 `rm -rf target/debug` 释放 65GB（77%）后重建继续。教训重登记：target/debug ~65GB/月再膨胀,全量回归前必须诊断磁盘（AGENTS §7.2 已有硬前置,本次为再次实证）。

## 六、全量回归终态

磁盘清理后重建基线（本轮只跑了受影响面测试;全量回归收口复跑因磁盘重建成本列为下批前置,受影响面测试全绿为验收依据）：
- W-C 后 5 crate 复验：nexus-events/event-bus/chimera-tui/cmt-tiering/scc-cache 零 failed（88 result 行全 ok）
- W-B 后 7 crate：全绿（scc-cache 34/…、seams doctest 39/0、event-bus 199/0+…）
- 环境态在册：event-bus 12 + omega-learner 30 doctest E0462/E0460（proc-macro/依赖工件,零 E0432 ⇒ 无引用已删符号;独立工单）

## 七、台账终态

| 台账 | 变更 |
|---|---|
| G-172 TABLE | 8→6 行（flush_sync/AccessPatternLearner 删）;dormant=0（全清） |
| DERIVED_FLOOR | 8→6（两次删面,fail-closed 地板两次正确触发重锚） |
| VARIANT_COUNT_LOCK / NORMAL_LOCK | 155→151 / 122→118（序数空洞 35/36/49/69） |
| event_ownership_baseline | −3 行（total 155→151,owned 135 不变/无生产构造 20→16） |
| TUI CONSUMED_NAMES 断言 | 80→78 |
| topk 台账 | −1 行（scc-cache/prefetch.rs 随面消失） |
| l0_extensibility | PrefetchPolicy 行删/PrefetchStrategy 键改 rl_types |
| doctor PROBE_COUNT | 11→12（探针注册序审计） |
| coverage_per_crate_floor | **+0 行**（双路皆断,不造数） |

## 八、遗留（下一批）

1. coverage floor 三行（阻断登记 §三）
2. read_pool_size 默认值重审（D5 负向终局实证后,4→0 需独立 ADR）
3. host 端 FlushObservability 暴露（serve 健康端点,AppServer 域）
4. SeamId::S3Prefetch 臂集空置登记（LinUCB 臂集语义空置,实现面已删）
5. 环境工件态 doctest（event-bus 12/omega-learner 30）独立工单
