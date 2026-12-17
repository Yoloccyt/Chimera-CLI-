# ADR-390 · L8 批 CI 工作流拓扑（A-27）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C8 + S-42）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §4（A-27）/ Q-11
> 相关 ADR：ADR-389（govd 并发度规则）

## 1. 背景

`ci.yml` 的 `check` job 以 `run_gate_manifest.py --ci --jobs 4` 驱动静态门，显式 `--jobs 4` 绕过 `resolve_jobs` 的主机资源压制（runner 2 核自述）；7 个 job 各自重复 `actions/checkout@v4` + `dtolnay/rust-toolchain@1.97.1`(+ components) 的 setup 步骤。

## 2. 决策

- **D1 静态门并发度交由 govd 推导**：`ci.yml` 静态门步骤改为 `python3 scripts/run_gate_manifest.py --ci`（省略 `--jobs 4`，由 ADR-389 的 `derive_jobs_for_tasks` 基于任务资源构成 + 主机资源推导）。
- **D2 抽取 composite action**：新增 `.github/actions/rust-ci-setup/action.yml`（钉定 `dtolnay/rust-toolchain@1.97.1`，`components` 输入：非空走带 components 分支、空走裸安装分支）；`ci.yml` 7 处 `dtolnay/rust-toolchain@1.97.1` 步骤改为 `uses: ./.github/actions/rust-ci-setup`（5 处带 `components: rustfmt clippy`，2 处 doctest/loom 裸用）。
- **D3 `check` job 拆分评估**：按 spec 仅在"实测关键路径降 ≥20%"时实施；本轮无 CI 实测数据 ⇒ **不实施**，评估结论记录于 `docs/reports/toolchain-parallel-scheduling-l8-2026-12-17.md`。
- **D4 保护面**：`slo.yml` / `bench_check.yml` 全程未触碰（`31 4` / `2 0`）。

## 3. 验证

- 提交：`1b97ff9d`（ci.yml 去 `--jobs 4`）+ `65c70a06`（composite action）。
- `check_workflow_yaml_lexical.py` rc=0（12 files / 2713 lines / 0 findings）；`check_ci_manifest_parity.py` rc=0（driver_covered=87 / unmatched=0 / gate_missing=0）。
- `actionlint` 本机未安装（CI 执行）。

## 4. 回滚

- `git revert 65c70a06 1b97ff9d`；语义与抽取前逐字一致（工具链版本未变）。
