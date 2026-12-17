# ADR-392 · L8 批夜间时刻表、并发组与观察期门（A-29 / A-30）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C8 + S-44/S-45）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §4（A-29/A-30）/ Q-11
> 相关 ADR：ADR-389、ADR-390

## 1. 背景

夜间时刻表碰撞：`coverage.yml` 与 `slo.yml` 同 04:00 UTC；`perf_redline.yml` 与 `deny.yml` 同 05:00 UTC；`stress.yml` 每日 03:00 与 `fuzz.yml` 周一 03:00；`audit`/`deny`/`zizmor`/`test-install-scripts` 缺 concurrency 组。多门仍处 `continue-on-error: true` 观察期。

## 2. 决策

- **D1 错峰**：`fuzz.yml` cron `0 3 * * 1` → `30 3 * * 1`；`deny.yml` `0 5 * * *` → `30 5 * * *`。`coverage`/`slo` 04:00 碰撞**仅登记不修改**（Q-11：`slo.yml` 工作树含用户未提交改动）。
- **D2 并发组**：`audit.yml`（`security-audit-${ref}` cancel=true）、`deny.yml`（`deny-licenses-${ref}` cancel=true）、`zizmor.yml`（`zizmor-${ref}` cancel=true）、`test-install-scripts.yml`（`test-install-scripts-${ref}` cancel=false）新增 concurrency；`release`/`fuzz` 不取消。
- **D3 观察期门**：按 Q-11 默认只登记切换条件、不翻转 `continue-on-error`；判定权归 `scripts/check_coe_observability.py`（CI 执行）。
- **D4 观测与收益测量（A-30）**：`govd/report.py::to_json` 加性两键：`resource_wait_s`（exclusive+group 资源等待总秒）与 `per_gate_pareto`（按 `duration_s` 降序 `[{task_id,duration_s,cum_share}]`）；旧键形状不变；单测锁定（`test_report_adds_resource_wait_and_pareto_additively`）。
- **D5 未测登记**：同轮 A/B（`--jobs 1` vs `auto`）与 CI 时长采集未执行（无 `gh` 凭据）；`check_coe_observability.py` 本机 rc=2（`gh auth login` 缺失，UNDECIDABLE）；收益数字一律【待验证】——解锁条件见报告 §4。

## 3. 验证

- 提交：`1b97ff9d`（cron/concurrency）+ `d83f7b73`（报告）+ `2686b4c7`（report.py）。
- TT-11 文本断言全过（cron 值 / concurrency 组 / release·fuzz 无 cancel / `slo.yml`+`bench_check.yml` numstat 恒 `31 4` / `2 0`）。
- `py -3 -m unittest discover -s scripts/govd/tests` 134 tests OK；`check_workflow_yaml_lexical.py` rc=0。

## 4. 回滚

- 逐 workflow `git revert`（`1b97ff9d` 含 7 workflow 改动）或 `git apply -R` 对应 hunk；`slo.yml`/`bench_check.yml` 未被触碰。
