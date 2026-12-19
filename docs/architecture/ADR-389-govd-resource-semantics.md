# ADR-389 · govd 资源语义与并发度规则（A-25）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C6 + 复核）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §4.5 / §6（A-25）/ Q-13
> 相关 ADR：ADR-315（govd 调度器契约）、ADR-328

## 1. 背景

`scripts/govd`（Python stdlib 调度器）已有真 DAG（needs 拓扑序）、`ReadyQueue` 优先级+aging、`exclusive` 互斥、八态 Verdict；但 `_Scheduler._available` 只判 `exclusive` 与 `group cap`，**不执行 `resource`（cpu/io/net）与内存/磁盘并发预算**；`_CARGO_SEMAPHORE` 只锁直接 `cargo` 的 argv[0]，wrapper 门（python/bash/pwsh 包 cargo）可绕开互斥；CI 用 `--jobs 4` 绕过 `resolve_jobs` 的主机资源推导。

## 2. 决策

- **D1 资源模型**：`model.py` 增 `ResourceBudget` / `Task.memory_gb`；`policy.toml` 增 `[resources]`（cpu/io/net/cargo）；`policy.py` 增 `Policy.resources` 与 `derive_jobs_for_tasks`。
- **D2 调度谓词**：`cli.py` `_Scheduler` 增 resource / memory / disk 谓词与 `_blocker` 原因；`_available` 无死锁（等待其他门释放）；修复路径复用 finally 释放。
- **D3 wrapper cargo 互斥**：`executor.run_attempt` 对直接 cargo 与 `detect_indirect_cargo(args)` 命中均 acquire `_CARGO_SEMAPHORE`（`GOVD_CARGO_INDIRECT_PROBE` 仅观测）。
- **D4 `--jobs auto`**：`cli.resolve_jobs` 支持 `auto`（`derive_jobs_for_tasks`）；显式 `--jobs N` 语义保持；stdlib-only 无第三方依赖。

## 3. 验证

- 提交：`16dafb81`（6 文件 +110/−22）。
- `py -3 -m unittest discover -s scripts/govd/tests` **134 tests OK**（含 A-30 新报告用例）；`check_manifest_schema.py` rc=0；`check_ci_manifest_parity.py` rc=0。
- 未跑同轮 A/B（`--jobs 1` vs `auto`）实测 → 收益数字【待验证】（见 ADR-392/报告）。

## 4. 回滚

- `git revert 16dafb81`（`policy.toml [resources]` 未生效可回退；`--jobs 1` 旧行为保留）。
