# ADR-385 · L8 Parliament 文档—代码冲突裁决与内嵌落点（C-01~C-25 / Q-01）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-11 / S-31）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §2.6（C-01~C-25）/ §0.3（Q-01）
> 相关 ADR：ADR-051（variant_pool 内嵌不建 crate）、ADR-046 / ADR-063 / ADR-064 / ADR-178、ADR-382（ROTATE 登记）

## 0. 取号证据（三重校验，2026-12-17）

- 磁盘 MAX：`ls docs/architecture/ADR-*.md` 编号排序 → 最大 384；385~393 无占用
- 索引：`grep "ADR-385" docs/architecture/adr_index.md` → 0 命中
- 全域：`grep -rl "ADR-385" docs scripts` → 0 命中（详见 `tmp/l8-baseline-2026-12-17/a02-adr-ids.md`）

## 1. 背景

《v3.4.0 权威规范》§13（:3294-3461）以独立 crate 名书写原型（`three-factor-adjudicator` / `variant-pool` / `behavior-localization` / `conflict-arbitration`），并引用 `HarnessVariant` 等类型；文档顶部横幅（:3-7）已定性"历史蓝图不得照单施工、§4.1 约 40 个新 crate 提案作废"。代码现状是 `parliament` 内嵌实现（`adjudicator.rs`、`variant_pool.rs`、`critical_path.rs`、`conflict_arbitration.rs`）。共 25 条冲突：代码内契约 C-01~C-14、文档-代码 C-15~C-25。

## 2. 决策

- **D1 维持两 crate 内嵌（Q-01 默认）**：`parliament` + `decb-governor` 不拆分、不新建 crate；v3.4 §13 的原型名仅作参考；ADR-051 决策"L8 子模块不新建 crate"继续有效。
- **D2 同名类型不改名（C-01/C-02）**：`ParadoxRiskReport`×2、`ProbeType`×2、`Severity`×2 破坏面大；文档/prelude 注明全路径访问；重命名登记为后续大版本迁移。
- **D3 代码内裁决（C-03~C-14）已由 A-04~A-18 落地**：C-03 两级 cap；C-05/C-09 override 统一 finalize；C-06 `kind()` 归因 Config；C-07 `try_publish_*` + 失败计数；C-08 `try_new` 校验；C-10 冻结能力注释纠偏；C-14 删除调度器（见 ADR-388）。
- **D4 文档侧纠偏（C-15~C-25）**：`CODE_WIKI.md §3.8` 标题 3→2 crates、删 `VoteValue`、方法行号现取（`deliberate :376` / `:431` / `:760`）、依赖表纠偏、分歧度=熵基、追加 Round 1 收口小节；`nexus-events/evolution.rs` 注释（C-16：`ConsensusReached` 广播专属 Critical，非 mpsc 旁路）；`commands/parliament.rs` 去"单例"注释（C-17）；`efficiency-monitor/auditor.rs` 注释按 A-12 更新（R-13）。
- **D5 默认裁决维持**：Q-04（不改 `ConsensusReached` 通道）、Q-06（不加 YAML 配置段）、Q-09（不改事件面）、Q-14（不加 fuzz target）；T-15 研究面（`mappo`/`sharp`/`critical_path`/`variant_pool`/`variant_review`/`conflict_arbitration`/`concentration_probe`/`ImmuneSystem`）登记为后续，**不伪造接线**。

## 3. 验证

- 提交：`6c866df4`（A-19 注释/成熟度基线）+ `5eafa41e`（A-22 文档）。
- `check_doc_consistency.ps1` rc=0；`adr_index_sync.py` rc=0。

## 4. 回滚

- 文档/注释改动按单 commit `git revert`；零生产行为变化，无需数据迁移。
