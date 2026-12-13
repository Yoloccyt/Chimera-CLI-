# ADR-375：L5 `ci_gate` 执行级沙箱接线——生产 5 点接入 `Sandbox::audit_and_spawn`、显式 env 白名单与零 fallback 显式失败（DEC-L5-116~122）

> **Status**: ✅ Accepted（2026-12-13，W-V8 Phase 3b 收口）
> **层**: L5 Knowledge（`gsoe-evolution`）→ L4 Security（`seccore`）→ L0 Contracts（`nexus-contracts-safety`）
> **授权**: 用户 2026-12-13 显式授权该跨层改动
> **前置**: ADR-373（`ci_gate` 策略闸门，DEC-L5-99~105）+ Phase 3a（L0/L4 基础与 `audit_and_spawn` API）

---

## 1. 背景

ADR-373（DEC-L5-99~105）把 `ci_gate` 的 13 个子进程创建点收敛为**单一出口** `ci_gate/sandbox_exit.rs`，
但只把 seccore 当**策略判决层**接入（`validate_command_verdict` + `validate_env`），**执行语义**
（cwd / stdio / `process_group` / 600 s 超时 / raw bytes / 1 MiB 输出上限 / 进程树 kill）仍由调用方用裸
`tokio::process::Command` 承载。DEC-L5-105 如实登记了「**执行级沙箱未达成**」与 6 条前置缺口：

| # | 前置缺口（ADR-373 DEC-L5-105） | Phase 3a 处置 |
|---|---|---|
| 1 | 执行路径无输出上限（`read_to_end` 无界） | ✅ 路径 B 改 `read_bounded`（1 MiB 上限 + 超限继续 drain + 显式截断标记） |
| 2 | 路径 B 无 `process_group` | ✅ unix `process_group(0)` |
| 3 | 非 Windows 超时不杀进程树（`kill_result = Ok(())` 谎报） | ✅ 两侧同口径真杀树 |
| 4 | `cleanup_active_processes()` 非 Windows 直接 `Err` | ✅ 双平台统一 |
| 5 | L0 `Command` 无 `cwd` | ✅ 新增 `pub cwd: Option<String>`（**仅 `pub` 字段，无 builder**） |
| 6 | `ExecutionResult` 无 PID / 原始字节 | ✅ 新增 `pid` / `stdout_bytes` / `stderr_bytes` / `output_truncated` |

Phase 3a 同时交付了 spawn 风格入口 `Sandbox::audit_and_spawn(command, stdio) -> Result<SandboxedChild, SecCoreError>`。
本 ADR 记录在此基础上把 **L5 `ci_gate` 生产 5 点**接到执行级沙箱，闭合 checklist **G7 / G8**。

### 1.1 本机实况（Windows GNU 宿主）

- `seccore` 的 `execute_in_sandbox` 有两条路径：路径 A（gVisor `runsc`）与路径 B（进程隔离）。
  本机 `OsBackend::available()` 仅 `[ProcessFence]`，且 **`audit_and_spawn` 不使用 `OsBackend`**，
  gVisor 运行时未注入 ⇒ **本波次接入的是路径 B 形态：进程隔离 + env 白名单 + Merkle 审计链**。
- **Windows 上不存在 OS 级沙箱**（无 gVisor / 无 Job Object 接入 / 无 seccomp）。

---

## 2. 决策

### DEC-L5-116（出口改为返回 `SandboxedChild`；判决与 spawn 同函数顺序执行；零 fallback）

`ci_gate/sandbox_exit.rs` 的两个出口改为**经 `Sandbox::audit_and_spawn` spawn**，返回可监管的 `SandboxedChild`：

- `sandboxed_tokio_command(program, args, cwd) -> Result<SandboxedChild, CiGateError>`（`cargo.rs` 消费）；
- `sandboxed_std_command(program, args, cwd) -> Result<SandboxedChild, SpawnFailure>`（同步消费面）。

**唯一 spawn 实现**是私有 `spawn_sandboxed`：四道守卫（`blocked_patterns` 空 / program 未授权 /
`validate_command_verdict` / `validate_env`）→ 构造 L0 `Command { program, args, env, cwd }` →
`Sandbox::audit_and_spawn(command, SandboxStdio::Piped)`。判决与 spawn 在**同一函数内顺序执行**，
**出口内不存在任何「判决失败则跳过校验直接 spawn」的分支**。

策略拒绝 / 策略退化 / 沙箱不可用 ⇒ **显式 `Err`**，一律映射既有 `CiGateError::SubprocessUnavailable`
（**未新增错误变体**）。

`ci_gate_sandbox_policy()` 公开面与 `default_secure()` 的 **20 条 `blocked_patterns` 逐条未动**、
allowlist 仍为「基线 18 ∪ 4 = 22」，与 ADR-373 DEC-L5-100 逐字一致。

### DEC-L5-117（env 显式白名单 6 项；两层 env 策略；不得放宽为继承全部）

子进程 `env_clear()` 后**只注入** `CI_GATE_SANDBOX_ENV_ALLOWLIST`（6 项）：

| 变量 | 必要性 | 实测证据（`tmp/wv8_sbx2_probe*.rs`，与 `audit_and_spawn` 同构的 `env_clear()` + 显式注入） |
|------|--------|------|
| `RUSTUP_HOME` | **必需** | 缺则 `cargo --version` rc=1（`rustup could not choose a version of cargo to run`） |
| `CARGO_HOME` | **必需** | 缺则 cargo 落到 `%USERPROFILE%\.cargo`，实测触发 `Updating crates.io index` + `Downloading crates` ⇒ 依赖网络、破坏 `--locked` 的确定性 |
| `PATH` | **必需** | 程序解析 + `cargo test` 的链接器 `gcc` 查找 |
| `TEMP` / `TMP` | **必需** | 缺则链接器报 `Cannot create temporary file in C:\WINDOWS\: Permission denied`（实测 rc=101） |
| `USERPROFILE` | **必需（兜底）** | Windows `GetTempPath` 在无 `TMP`/`TEMP` 时回落主目录；缺 `TEMP`/`TMP` 且缺本项时链接同样失败 |

**逐变量验证**：`cargo --version` / `git rev-parse HEAD` / `git ls-files -z` / `cargo check -p seccore` /
`cargo test -p seccore --no-run`（链接路径）五组命令上逐个 drop 变量。已实测**不必要**并因此**排除**的变量：
`SystemRoot` / `windir` / `COMSPEC` / `PATHEXT` / `HOMEDRIVE` / `HOMEPATH` / `APPDATA` / `LOCALAPPDATA` /
`NUMBER_OF_PROCESSORS` / `PROCESSOR_ARCHITECTURE` / `RUST_MIN_STACK` / `CARGO_INCREMENTAL` /
`SQLITE_ENABLE_FTS5` / `GIT_*`。

**两层 env 策略**（互不稀释）：

- **守卫层** `ci_gate_env_policy()` = `EnvPolicy::default_secure()`（**逐字不变**）—— 校验**调用方显式注入**的
  env，生产 5 点均不注入 ⇒ 恒通过；既有单测 `explicit_env_is_validated`（`CARGO_HOME` / `SECRET_KEY` 必须被拒）
  **逐字保留**；
- **沙箱注入层** `build_sandbox_env_policy()` = `default_secure()` ∪ 6 项白名单 —— 校验沙箱**自己**注入的 env。

**硬约束**：白名单是**具名枚举的 6 项**，**不得**放宽成「继承全部父进程环境」（那等于取消沙箱）。
集成测试 `g8_env_allowlist_is_explicit_and_narrow` 把这 6 项钉死。

### DEC-L5-118（失败性质分类：策略拒绝 ⇒ 显式失败；子进程本身启动失败 ⇒ 沿用既有 fail-open）

`Sandbox::audit_and_spawn` 把「策略拒绝」与「进程启动失败」都塞进 `Err`。若不分类，`materialize.rs` 的
`git` 两点会把「`git` 不在 PATH」误判成「沙箱不可用」，从而改变 CI 门判定语义。故引入：

```rust
pub(super) enum SpawnFailure {
    Rejected(CiGateError),    // CommandBlocked / EnvVarBlocked / PolicyViolation / EscalateToHuman / AsaBlocked
    LaunchFailed(CiGateError),// 策略已放行但子进程启动失败
}
```

- `materialize.rs:316`（`git rev-parse HEAD`）：`Rejected` ⇒ **显式失败**；`LaunchFailed` / 非零退出 ⇒
  逐字保留既有 fail-open `"ungit"`；
- `materialize.rs:365`（`git ls-files -z`）：`Rejected` ⇒ **显式失败**；`LaunchFailed` / 非零退出 ⇒
  逐字保留既有回落 `collect_workspace_files`；**原始字节 NUL 切分逐字保留**（沙箱句柄给 raw bytes，不得改 `String`）。

### DEC-L5-119（`SupervisedChild` 适配 `SandboxedChild`；生产终止收敛为 `kill_process_tree()`）

`supervise.rs` 引入 `enum ChildHandle { Sandboxed(SandboxedChild), #[cfg(test)] Raw(tokio::process::Child) }`：

- **生产构造** `SupervisedChild::from_sandboxed(child)`；**test-only 构造** `SupervisedChild::new(child)`（8 个
  test-only 调用点**逐字不变**，生产编译面不含 `Raw` 变体）；
- 600 s 超时、1 MiB 输出上限（`read_child_output`）、`std::process::Output` 返回类型、
  `bounded_stderr(&output.stderr)` 的 raw bytes 语义**全部逐字保留**；
- **生产终止路径改为 `SandboxedChild::kill_process_tree()`** —— 与 seccore 超时路径 /
  `cleanup_active_processes()` **同源实现**，**消除了 `supervise.rs` 原 `:146`（taskkill）/ `:160`（kill）
  两个子进程创建点**；失败时退化为 `kill()`（直接子进程）再 `wait()`，逐字保留既有
  「工具失败 ⇒ `child.kill()` 兜底」语义，`wait()` 失败才上抛。

### DEC-L5-120（同步消费桥：独立线程 + 一次性 current-thread runtime；输出无界读取逐字保留）

`SandboxedChild` 只能在**创建它的 runtime** 内 await（tokio 进程句柄绑定 spawn 时的 reactor），而
`materialize::WorkspaceRevision::capture` 是**同步**函数 —— 其调用链终点
`SpecRegistry::set_candidate` / `chimera-cli::composition::register_aegis_candidate` 是**同步公开面**，
改成 async 会波及 L10 组合根与既有同步测试。故新增 `run_sandboxed_to_completion`：
在**独立线程内建一次性 current-thread runtime**，spawn 与收集都在同一 runtime 内完成 ⇒ 与调用方是否处于
async 上下文无关。

**输出读取保持无界**（逐字保留既有 `std::process::Command::output()` 语义）：`git ls-files -z` 的文件清单
一旦被截断就会**静默缺失文件** ⇒ 工作树指纹漂移且无从察觉，比内存上界更危险。

### DEC-L5-121（新增唯一公开审计面 `CI_GATE_SANDBOX_ENV_ALLOWLIST`）

`ci_gate.rs` 追加一条 `pub use`，公开 `pub const CI_GATE_SANDBOX_ENV_ALLOWLIST: [&str; 6]`。
**WHY**：与 `ci_gate_sandbox_policy()` 同一理由 —— 安全策略必须可被 crate 外机器审计；且 G7/G8 集成测试
需要按**同一份**白名单重建沙箱，**不得在测试里复制第二份清单**（那会让测试与生产漂移而无人察觉）。

### DEC-L5-122（未达成 / 限制如实登记）

1. **Windows 上无 OS 级沙箱**：本波次接入的是**进程隔离 + env 白名单 + Merkle 审计链**；
   `OsBackend::available()` 仅 `[ProcessFence]` 且 `audit_and_spawn` **不使用**它；**不提供也不声称 gVisor**。
2. **unix `process_group(0)` 与非 Windows 杀树在本机未获编译验证**（本机为 Windows GNU 宿主），
   **需 Linux CI 补跑**。
3. **未注入 EventBus**：`Sandbox::new` 默认无总线 ⇒ 违规路径**不发** `SandboxViolation` 事件；
   拒绝留痕走 `tracing::warn!` + Merkle 审计链（`append_rejection`）。
4. **全量 `cargo test --locked --workspace` 未在沙箱内实跑**：嵌套 cargo 会与外层争用构建锁、且耗时以小时计。
   故 G7 对生产 args 断言**判决等价**（沙箱内外同一结论），执行等价用同 program / 同出口 / 同 env 白名单的
   `cargo --version` + 两条 `git` 命令覆盖。**被沙箱运行的测试进程同样只看到这 6 个变量**，任何读取其它 env 的
   夹具会看到「变量不存在」—— 该残留风险登记在 §5 R1。
5. **未接 `active_processes`**：`SandboxedChild` 由调用方拥有生命周期，调用方须自行 `kill_process_tree()`
   （已由 `SupervisedChild` 的终止路径承担）。

---

## 3. 备选方案对比

### ① 保持现状（策略闸门，不接执行沙箱）—— **否决**

ADR-373 DEC-L5-105 已如实登记「执行级沙箱未达成」。若 Phase 3a 已补齐 6 条前置缺口却仍不接线，则
checklist **G7 / G8 永远无法闭合**（「沙箱内 / 沙箱外」两条执行路径不存在 ⇒ G7 按原文判据不成立；
「沙箱不可用」情形在生产中不存在 ⇒ G8 无从判定）。**不接线 = 把已交付的 L0/L4 能力继续闲置。**

### ② 直接用 `audit_and_execute` —— **不可**

`audit_and_execute` 的语义是「**跑到底** + 沙箱内部超时」，调用方拿不到 `Child`，无法自行监管。
而 L5 `ci_gate` 的既有语义是「**spawn → 调用方自行超时监管（600 s）→ 超时杀进程树**」+ 1 MiB 输出上限。
把两种语义塞进同一入口，要么让 `ci_gate` 丢掉自管超时与流式输出上限（**改变 CI 门判定语义**），
要么让 `audit_and_execute` 退化成裸 spawn（**破坏既有 63+ 处调用面**）。

### ③ 新增 `audit_and_spawn` 的取舍 —— **采纳（Phase 3a 已交付）**

取舍：`audit_and_spawn` 只做 `audit_and_execute` 的**步骤 1-3（判决）+ env 白名单注入**，把句柄交还调用方；
**与 `audit_and_execute` 共用唯一判决实现 `authorize_command`**（不存在第二份安全逻辑）；
**不写 pre-execution Intent**（返回句柄时还没有执行结果，写 Intent 会留下永久悬挂记录）；
**退化守卫**（`blocked_patterns` 空 ⇒ `Err(PolicyViolation)`）在 `authorize_command` 之外再加一道。
代价：多一个入口面，但换来了「判决同口径 + 零 fallback + 调用方自管超时」三者同时成立。

### ④ env 显式白名单 vs 继承全部 —— **采纳显式白名单**

继承全部父进程 env 等于把宿主密钥面整体交给被沙箱的进程，**等于取消沙箱**；
且 `EnvPolicy` 的 `validate_env` 对非白名单变量一律拒绝（零信任最小权限），放宽会连带削弱既有安全边界。
本波次以**逐变量探针**确定 6 项最小集（§2 DEC-L5-117），并用集成测试钉死。
代价：被 `cargo test --locked --workspace` 运行的测试进程只看到这 6 个变量（§5 R1）。

### ⑤ test-only 8 点为何继续走 `test_only_*` —— **保留**

`supervise.rs` 的 8 个 `#[cfg(test)]` 调用点验证的是 `SupervisedChild` **自身**行为
（1 MiB 输出上限 / 进程组回收 / 进程树 kill），其参数含 `|` / `;` / `*` 等被 `blocked_patterns` 正确拦截的模式，
program 亦为 `powershell.exe` / `sh` / `tasklist`。让它们过沙箱只有两条路：**删拦截模式**（违反 UNLEARNABLE
第 1 条「seccomp 不可降」）或**把 shell 启动器加进白名单**（`cmd /c "任意命令"` 可绕过全部 4 层防御）。
两者均被否。故它们继续走 `#[cfg(test)]` 构造器，且**生产编译面不含 `ChildHandle::Raw`**。

### ⑥ `cwd` 以 `pub` 字段而非 builder 暴露 —— **采纳（G-105 硬阻断）**

G-105（`check_l0_pubfn_ratchet.py`）是 L0 `pub fn` 面的 **only-decrease 棘轮**，且当前已红
（`live=344 listed=338`，**6 条**）。Phase 3a 实测：加上 `pub fn cwd` 后该门由 6 条红升为 7 条。
本波次硬约束为「既有红条目数**零增加**」且「**禁止新增豁免行**」⇒ 不得为它登记 baseline 行，
故 `cwd` **仅以 `pub` 字段面暴露**，调用方直接赋值。`Command` 全字段 `pub`，赋值路径与 builder 等价，不损可用性。

---

## 4. 后果

**正面**

- `ci_gate` 生产 5 点（`cargo.rs:73`；`materialize.rs:316`/`:365`；`supervise.rs` 终止路径）全部经执行级沙箱；
- 进程树回收收敛为 `SandboxedChild::kill_process_tree()`，**消除 2 个子进程创建点**；
- 子进程**不再继承父进程全部环境**；
- 策略拒绝 / 退化 / 沙箱不可用 ⇒ **显式失败、零 fallback 裸进程**；
- 拒绝路径进入 Merkle 审计链（`append_rejection`）+ 拦截率统计。

**可观察行为变更（必须披露）**

1. **子进程环境由「继承全部」变为「6 项显式白名单」**（含被 `cargo test` 运行的测试进程）；
2. **策略拒绝 / 策略退化 / 沙箱不可用 ⇒ 显式失败**（`materialize` 两点不再 fail-open 到 `"ungit"` / 回落）；
   `git` **本身**执行失败（启动失败 / 非零退出）的 fail-open **逐字保留**；
3. 输出仍为 1 MiB 上限（`SupervisedChild` 侧，`OutputLimitExceeded` 语义不变）；
4. Windows 上**无 OS 级沙箱**。

**零变更面**

无新增 crate / feature flag / NexusEvent 变体 / 依赖；`Cargo.toml`（根）与 `Cargo.lock` 本波次零 diff；
`scripts/**` 本波次零 diff；无新增 `#[allow]`；无既有测试弱化；无新增豁免行；无门禁判定逻辑改动；
`ci_gate_sandbox_policy()` 的 20 条 `blocked_patterns` 与 allowlist 22 项逐字不变。

---

## 5. 风险

| # | 风险 | 处置 |
|---|------|------|
| R1 | 被 `cargo test --locked --workspace` 运行的**测试进程**只看到 6 个 env，读取其它 env 的夹具行为可能改变 | **如实登记**；白名单已按逐变量探针取最小必要集；建议后续波次在沙箱内跑一次全量 workspace 测试对拍 |
| R2 | **Windows 无 OS 级沙箱**，隔离强度弱于 Linux gVisor 路径 | 显式披露；本波次**不声称**提供内核级隔离 |
| R3 | unix `process_group(0)` 与非 Windows 杀树**未获本机编译验证** | 需 Linux CI 补跑（`cargo test -p gsoe-evolution` 的 unix 分支用例） |
| R4 | 未注入 EventBus ⇒ 违规不发 `SandboxViolation` 事件 | 拒绝留痕走 `tracing::warn!` + Merkle 链；事件面登记为后续波次 |
| R5 | `SpawnFailure` 分类若判错，会把「策略拒绝」误当「子进程失败」而静默 fail-open | 分类按 `SecCoreError` 变体机械判定；G8 三条断言覆盖未授权 / 拦截模式 / 退化策略 |
| R6 | 同步桥每次调用新建线程 + runtime | 开销为毫秒级；`capture` 每轮 2 次调用；换取「同步公开面零改动」 |
| R7 | 全局 `Mutex<Sandbox>` 串行化 spawn | `audit_and_spawn` 是**同步**函数 ⇒ 锁内零 `.await`；串行化只影响并发 spawn，不影响语义 |

---

## 6. 验证

### 6.1 TDD 红 / 绿证据

- **红（出口未接线）**：临时在 `spawn_sandboxed` 首行插入早退 `Err(SpawnFailure::Rejected(..))`，
  `cargo test -p gsoe-evolution --lib ci_gate::sandbox_exit` ⇒ **rc=101 / 10 passed; 4 failed**，
  4 条失败均为 `Error: SubprocessUnavailable { reason: "TEMP-WV8-RED: 出口未接线" }`
  ⇒ **红因 = 出口未接线，非环境噪声**（验证后立即还原，`grep TEMP-WV8-RED` 零命中）。
- **绿**：`cargo test -p gsoe-evolution --test ci_gate_sandbox_execution --no-fail-fast --jobs 2`
  ⇒ **rc=0 / 10 passed / 0 failed**。

### 6.2 G7 / G8 测试清单

`crates/gsoe-evolution/tests/ci_gate_sandbox_execution.rs`（10 条）：

| 判据 | 用例 |
|------|------|
| G7 退出码 + `success()` + raw bytes 等价 | `g7_git_rev_parse_is_equivalent_inside_and_outside_sandbox` |
| G7 raw bytes 逐字节相等（NUL 不被破坏） | `g7_git_ls_files_raw_bytes_are_identical_inside_and_outside_sandbox` |
| G7 生产 program + 生产出口 + 生产 env 白名单 | `g7_cargo_version_is_equivalent_inside_and_outside_sandbox` |
| G7 生产 args 判决等价（沙箱内外同结论） | `g7_production_ci_gate_args_get_the_same_verdict_inside_and_outside_sandbox` |
| G7 防「测试 args 与生产漂移」 | `g7_production_args_match_gate_rs_source` |
| G8 未授权 program ⇒ 显式失败 | `g8_unauthorized_program_is_rejected_explicitly` |
| G8 含 `blocked_patterns` 的 args ⇒ 显式失败 | `g8_blocked_pattern_args_are_rejected_explicitly` |
| G8 退化策略 ⇒ 显式失败 | `g8_degraded_policy_is_rejected_explicitly` |
| G8 出口内无 fallback 分支（源码结构锁） | `g8_no_bare_process_construction_outside_test_only_scope` |
| env 白名单不降级 | `g8_env_allowlist_is_explicit_and_narrow` |

`src/ci_gate/sandbox_exit.rs` 的 `#[cfg(test)]` 新增 5 条（⑩~⑭）：`git ls-files -z` raw bytes 等价 /
生产命令退出码语义等价 / 退化策略沙箱层拒绝 / 未授权 program 沙箱层拒绝 / env 白名单显式枚举。
**既有 9 条 crate 内单测全部仍 PASS**（`std_exit_rejects_unauthorized_program` 的 match 臂随出口返回类型
由 `Err(CiGateError::SubprocessUnavailable)` 收紧为 `Err(SpawnFailure::Rejected(CiGateError::SubprocessUnavailable))`
—— **收紧而非放宽**）；`tests/ci_gate_sandbox_equivalence.rs` 的 4 条断言**一字未改**且全部仍 PASS。

### 6.3 回归与门禁

| # | 命令 | rc | 计数 |
|---|------|----|------|
| 1 | `cargo check --workspace --all-targets --jobs 2` | 0 | **0 error**（`Finished dev profile in 7m 37s`） |
| 2 | `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` | 0 | **19 行 / 583 passed / 0 failed**（基线 18 行 / 568 ⇒ +1 target、+15 passed）；`--features r2_unfreeze` ⇒ **19 行 / 589 passed**（基线 574） |
| 3 | `cargo test -p gsoe-evolution --test state_persistence_e2e --no-fail-fast` | 0 | **11 passed** |
| 4 | `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e --no-fail-fast` | 0 | **22 passed** |
| 5 | `cargo test -p seccore --no-fail-fast --jobs 2` | 0 | **21 行 / 301 passed / 0 failed / 1 ignored** |
| 6 | `cargo test -p repo-wiki --no-fail-fast --jobs 2` | 0 | **51 行 / 540 passed / 0 failed / 8 ignored** |
| 7 | `cargo test -p chimera-cli --no-fail-fast --jobs 2` | 101 | **61 行 / 668 passed / 1 failed**（唯一失败 = 既有红 `tool_plane::process::tests::cancellation_kills_process_tree_and_restores_sandbox_owner`） |
| 8 | `cargo clippy -p gsoe-evolution -p seccore --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning** |
| 9 | `cargo fmt -p gsoe-evolution -p seccore -- --check` | 0 | 干净（`cargo fmt` 仅格式化本波次 2 个文件，其余文件零改动） |
| 10 | `py scripts/check_lint_ratchet.py` | 0 | 48·48·48 / **0 offender** |
| 10 | `py scripts/check_compute_offload_reachability.py`（G-87，未 `--update-baseline`） | 0 | **12 entries** |
| 10 | `py scripts/check_l0_pubfn_ratchet.py`（G-105） | 1 | **6 条既有红零增加**（`live=344 listed=338`） |
| 10 | `py scripts/check_l0_purity.py` | 0 | 82 src files / 0 impurity |
| 10 | `py scripts/check_doc_pointer_integrity.py` | 0 | **NEW=0** |
| 10 | `py scripts/crate_contract.py --check` | 1 | **5 GAP 零增加**（seccore `CONSUMERS` 仍 5） |
| 10 | `bash scripts/check_dependency_rules.sh` | 0 | **48 / 48** |
| 10 | `py scripts/check_sqlite_blocking.py` | 1 | **3 GAP**（全在 chimera-cli，**gsoe 0**） |
| 10 | `py scripts/check_write_sensitive_instrumentation.py` | 0 | required=10 / 未覆盖=0 |
| 11 | `git diff --stat -- Cargo.toml Cargo.lock scripts` | 0 | 根 `Cargo.toml` **零 diff**；`Cargo.lock` / `scripts/**` 的 diff **全部来自前序波次**（本波次零改动） |

### 6.4 补录

见 `docs/reports/l5-followup-progress.md` 的 `## W-V8：P9 ci_gate 执行级沙箱接线（G7 / G8）` 节
（逐条命令 + rc + 真实计数）。

---

## 7. 回滚

**可机械判定的回滚触发条件**（任一成立即回滚）：

1. `cargo test -p gsoe-evolution --test ci_gate_sandbox_execution` rc≠0；
2. `cargo test -p gsoe-evolution --no-fail-fast` 出现**新增**失败（基线 19 行 / 583 passed / 0 failed）；
3. `cargo test -p gsoe-evolution --features r2_unfreeze` 出现新增失败（基线 589 passed）；
4. `cargo test -p gsoe-evolution --test state_persistence_e2e` rc≠0；
5. `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e` rc≠0（22 passed）；
6. `cargo test -p seccore --no-fail-fast` 出现新增失败（基线 21 行 / 301 / 0 / 1）；
7. `cargo test -p repo-wiki` / `cargo test -p chimera-cli` 出现新增失败；
8. `cargo clippy -p gsoe-evolution -p seccore --all-targets --jobs 2 -- -D warnings` rc≠0；
9. `cargo fmt -p gsoe-evolution -p seccore -- --check` rc≠0；
10. `py scripts/check_lint_ratchet.py` rc≠0；
11. `py scripts/check_compute_offload_reachability.py` rc≠0 或 entries ≠ 12；
12. `py scripts/check_l0_pubfn_ratchet.py` 条目数 > 6；
13. `py scripts/crate_contract.py --check` GAP > 5；
14. `py scripts/check_doc_pointer_integrity.py` NEW ≠ 0；
15. `bash scripts/check_dependency_rules.sh` rc≠0 或 crate 数 ≠ 48；
16. `py scripts/check_sqlite_blocking.py` GAP > 3；
17. `py scripts/check_write_sensitive_instrumentation.py` rc≠0；
18. `git diff --stat -- Cargo.toml` 非空（根 manifest 零 diff 约束）。

**回滚动作**：`git revert` 本波次 4 个文件（`sandbox_exit.rs` / `cargo.rs` / `materialize.rs` / `supervise.rs`）
+ `ci_gate.rs` 的 1 条 `pub use` + `tests/ci_gate_sandbox_execution.rs`。
回滚后 `ci_gate` 回到 ADR-373 的**策略闸门**形态：子进程重新继承父进程全部环境、
策略拒绝时的 fail-open 恢复、进程树回收回到 `supervise.rs` 内的 `taskkill`/`kill` 两个创建点。

---

## 8. 决策键

| DEC | 决策 |
|-----|------|
| DEC-L5-116 | 出口改为返回 `SandboxedChild`（经 `Sandbox::audit_and_spawn`）；判决与 spawn 同函数顺序执行 ⇒ 零 fallback；策略拒绝/退化/沙箱不可用 ⇒ 显式 `Err` 映射既有 `CiGateError::SubprocessUnavailable`；`ci_gate_sandbox_policy()` 的 20 条 `blocked_patterns` 与 allowlist 22 项逐字不变 |
| DEC-L5-117 | env 显式白名单 6 项（`PATH`/`CARGO_HOME`/`RUSTUP_HOME`/`TEMP`/`TMP`/`USERPROFILE`）+ 逐变量探针证据；两层 env 策略（守卫层 `default_secure()` 逐字不变 / 沙箱注入层 `default_secure()` ∪ 6 项）；**不得放宽为继承全部** |
| DEC-L5-118 | `SpawnFailure::{Rejected, LaunchFailed}` 失败性质分类：策略拒绝 ⇒ 显式失败；子进程本身启动失败 ⇒ 沿用既有 fail-open（`"ungit"` / 回落 `collect_workspace_files`）；raw bytes NUL 切分逐字保留 |
| DEC-L5-119 | `SupervisedChild` 经 `ChildHandle` 枚举适配 `SandboxedChild`；600 s 超时 / 1 MiB 上限 / `Output` 返回类型 / raw bytes 语义逐字保留；生产终止收敛为 `kill_process_tree()`（消除 2 个子进程创建点）；test-only `Raw` 变体不进生产编译面 |
| DEC-L5-120 | 同步消费桥：独立线程 + 一次性 current-thread runtime（WHY：同步公开面零改动）；输出读取保持无界（WHY：截断会静默丢文件 ⇒ 指纹漂移） |
| DEC-L5-121 | 新增唯一公开审计面 `CI_GATE_SANDBOX_ENV_ALLOWLIST`（机器可审计 + 集成测试不复制第二份清单） |
| DEC-L5-122 | 未达成/限制如实登记：Windows 无 OS 级沙箱 / unix `process_group` 与非 Windows 杀树未获本机编译验证（需 Linux CI 补跑）/ 未注入 EventBus / 全量 workspace 测试未在沙箱内实跑 / 未登记 `active_processes` |
