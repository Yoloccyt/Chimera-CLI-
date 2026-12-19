# ADR-391 · L8 批发布门序修复与 G-174 守卫（A-28）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C8 + S-43）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §4（A-28）/ Q-12
> 相关 ADR：ADR-390

## 1. 背景

`release.yml` 原 `docker` job `needs: build`（测试未过即可推 GHCR）；`release` job `needs: [build, test, docker]` 不依赖 `dual-build`（双构建交叉验证失败仍可创建 Release）。门序是工作流里的隐式依赖，删 `test` 或 `dual-build` 时无任何机检会红。

## 2. 决策

- **D1 门序修正**：`release.yml`：`docker.needs = [build, test]`；`release.needs = [build, test, docker, dual-build]`（保留 `if: startsWith(ref,'refs/tags/v')` 与既有命令/timeout/权限不变）。
- **D2 G-174 静态门**：新增 `scripts/check_release_gate_order.py`（纯文本解析 `jobs:` 块的 `needs`，不依赖 PyYAML）：
  - C1 `docker.needs ⊇ {build, test}`；C2 `release.needs ⊇ {build, test, docker, dual-build}`；
  - 退出方言：0 全过 / 1 有发现 / 2 文件缺失或无法解析（不判绿）；
  - `--selftest` 内嵌正例（新样式）/负例（旧样式双发现）/缺 job/无法解析 + 仓库真文件断言（5/5 PASS）；
  - `--file` 可对旧文件做负控（旧样式 → rc=1 双发现）。
- **D3 登记**：`scripts/gate_manifest.toml` 追加 `G-174`（light / cross_crate / governance / concurrency 4 / resource io / timeout_s 300，`cmd="{python} scripts/check_release_gate_order.py"`）——已由 `run_gate_manifest` 驱动面覆盖（parity 自动认覆盖）。

## 3. 验证

- 提交：`1b97ff9d`（release.yml needs）+ `1f92b9f4`（G-174 脚本 + 登记）。
- 正例 rc=0；`--selftest` 5/5；旧样式负例 rc=1；`check_manifest_schema.py` rc=0（171 门）；`check_ci_manifest_parity.py` rc=0；`check_gates_provenance.py` 未点名新脚本（仍仅余 L5 既有 5 个脚本红）。
- `scripts/govd/tests/test_govd.py` 门数普查常量同步 170→171（`2686b4c7`）。

## 4. 回滚

- `git revert 1f92b9f4 1b97ff9d`（脚本+登记+needs 单批回退；不影响其它 workflow）。
