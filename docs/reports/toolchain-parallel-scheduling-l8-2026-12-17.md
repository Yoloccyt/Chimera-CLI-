# L8 批次 · 工具链并行调度与域优化报告（A-25~A-30，2026-12-17）

> 分支：`refactor/l8-parliament-round1` ｜ 基线：`d50b04ad` ｜ 计划：`C:\Users\30324\.qoder-cn\plans\infinite-storm-osprey.md`（§4 W4）
> 设计来源：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §4/§6（A-25~A-31）
> 保护基线：`git diff --numstat -- .github/workflows/slo.yml .github/workflows/bench_check.yml` 全程恒为 `31 4` / `2 0`

## 1. 落地项与提交

| Task | 提交 | 内容 |
|---|---|---|
| A-25 | `16dafb81` | `scripts/govd`：`ResourceBudget`/`Task.memory_gb`、`policy.toml [resources]`、`derive_jobs_for_tasks`、`cli.py` resource/memory/disk 谓词 + `_blocker`、`executor.py` wrapper cargo 互斥、`--jobs auto`；`unittest discover -s scripts/govd/tests` 全绿 |
| A-26（部分+余部+修复） | `aa5e707f` / `ea8b14bb` / `5f92bd9b` | `gate_manifest.toml`：G-12~G-15 `needs`/`priority`/`timeout_s`；163 个缺省门按 kind 补显式 `timeout_s`（light=300 / heavy=1800，与 `govd/policy.timeout_for` 默认值一致）；修复子行筛选带入的 G-172 块尾重复行（`5f92bd9b`） |
| A-27（部分+余部） | `1b97ff9d` / `65c70a06` | `ci.yml` 静态门省略 `--jobs 4`（由 govd 推导）；新增 `.github/actions/rust-ci-setup/action.yml` 并在 7 个 job 复用（钉定 `dtolnay/rust-toolchain@1.97.1`，components 可选） |
| A-28（部分+余部） | `1b97ff9d` / `1f92b9f4` | `release.yml`：`docker.needs=[build,test]`、`release.needs=[build,test,docker,dual-build]`；新增 G-174 门 `scripts/check_release_gate_order.py`（selftest 5/5；旧样式负例 rc=1 双发现）+ gate_manifest 登记 |
| A-29（部分+余部） | `1b97ff9d` / 本报告 | `fuzz` cron→`30 3 * * 1`；`deny` cron→`30 5 * * *`；`audit`/`deny`/`zizmor`/`test-install-scripts` 增 concurrency（test-install-scripts 不取消）；`coverage`/`slo` 04:00 碰撞仅登记不修改（Q-11） |
| A-30 | `2686b4c7` | `govd/report.py`：`to_json` 加性两键 `resource_wait_s`（exclusive+group 总等待秒）与 `per_gate_pareto`（按耗时降序 `[{task_id,duration_s,cum_share}]`）；测试 + 门数普查常量 170→171（G-174） |

## 2. 夜间时刻表与并发组（TT-11 文本断言，2026-12-17 实测）

| workflow | cron（UTC） | concurrency | 说明 |
|---|---|---|---|
| `fuzz.yml` | `30 3 * * 1` | 无（不取消） | 错峰避开 stress 每日 03:00 |
| `deny.yml` | `30 5 * * *` | `deny-licenses-${ref}` cancel=true | 错峰避开 perf_redline 05:00 |
| `audit.yml` | 既有 | `security-audit-${ref}` cancel=true | 新增 concurrency |
| `zizmor.yml` | 既有 | `zizmor-${ref}` cancel=true | 新增 concurrency |
| `test-install-scripts.yml` | 既有 | `test-install-scripts-${ref}` cancel=false | 新增 concurrency（不取消运行中） |
| `coverage.yml` / `slo.yml` | 均 04:00 | — | **碰撞仅登记**（Q-11：`slo.yml` 工作树含用户未提交改动，不改） |
| `release.yml` | — | 无 | 不取消（发布链） |

TT-11 断言命令（全过）：
```
grep -n "cron:" .github/workflows/fuzz.yml .github/workflows/deny.yml
  → fuzz.yml:33 '30 3 * * 1' ; deny.yml:17 '30 5 * * *'
grep -n "cancel-in-progress" .github/workflows/release.yml .github/workflows/fuzz.yml
  → none (expected)
git diff --numstat -- .github/workflows/slo.yml .github/workflows/bench_check.yml
  → 31 4 / 2 0（未触碰）
```

## 3. 验证命令与结果（2026-12-17）

| 检查 | 命令 | rc |
|---|---|---:|
| manifest schema | `py -3 scripts/check_manifest_schema.py` | 0（171 gates = 164 light + 7 heavy，含 WT 的 L7 G-173） |
| CI↔manifest parity | `py -3 scripts/check_ci_manifest_parity.py` | 0（driver_covered=87 / unmatched=0 / gate_missing=0） |
| workflow 词法 | `py -3 scripts/check_workflow_yaml_lexical.py` | 0（12 files / 2713 lines / 0 findings） |
| G-174 正例/自测/负例 | `check_release_gate_order.py`／`--selftest`／`--file old_release.yml` | 0 / 5-5 PASS / 1（双发现） |
| govd 单测 | `py -3 -m unittest discover -s scripts/govd/tests` | 0（134 tests OK） |
| provenance | `py -3 scripts/check_gates_provenance.py` | 1（既有 5 个 L5 批次脚本未登记；`check_release_gate_order.py` 未被点名） |
| coe 观察期检查 | `py -3 scripts/check_coe_observability.py` | 2（UNDECIDABLE：`gh` 未认证；见 §4） |

## 4. 观测、收益测量与明确未做（诚实登记）

- **A-30 观测**：`report.json` 新增 `resource_wait_s` / `per_gate_pareto` 已在 `to_json(..., telemetry=...)` 路径生效并经单测锁定；旧键形状未变。
- **同轮 A/B 测量未执行**：`--jobs 1` vs `auto` 交替 3 轮需长时间真实跑 `gate_manifest --ci` 全量静态门（~百门、含 heavy 需 cargo）——本轮未跑，收益数字一律【待验证】。解锁条件：CLI 交互环境静默执行 `py -3 scripts/run_gate_manifest.py --ci --jobs {1,auto}` 各 3 轮取 `[SUM]` 对照。
- **CI 时长采集未做**：本机无 `gh` 凭据；`check_coe_observability.py` 返回 rc=2（gh auth login 缺失）。解锁条件：`gh auth login` 或注入 `GH_TOKEN` 后跑 `py -3 scripts/check_coe_observability.py`。
- **`actionlint`**：本机未安装（`which actionlint` 空）；CI `zizmor`/`actionlint` 步骤执行。
- **A-27 拆分 `check` job 评估**：spec 要求「实测关键路径降 ≥20% 才实施」；无实测数据 ⇒ **不实施**，仅记录（本条）。
- **观察期门**（`continue-on-error: true` 的 slo/perf_redline exec/stress/ci benchmark/audit outdated）：按 Q-11 默认只登记切换条件，不翻转；翻转由 `check_coe_observability.py` 在 CI 判定。
- **L7 交织未暂存**：`gate_manifest.toml`（G-173 块/170 门头）、`composition.rs`（with_arbiter/with_batch_inflight）的 L7 残部与 `experience_loop.rs`/`commands/tui.rs` 的 L8 hunks 留在工作树（详见 `tmp/l8-baseline-2026-12-17/s04-commits.md`）。
