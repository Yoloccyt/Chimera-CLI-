# ADR-373：L5 `ci_gate` 子进程策略闸门——13 个子进程创建点收敛为单一出口、经 seccore 策略层判决与零 fallback 显式失败（DEC-L5-99~105）

- **状态**：✅ Accepted（2026-12-13，W-V8 P6 收口）
- **涉及 crate**：`gsoe-evolution`（L5，**唯一改动 crate**）+ `seccore`（L4，**零代码改动**，仅 `lib.rs:6` 的 `CONSUMERS` 契约头 4→5 登记）
- **前置**：ADR-363 DEC-L5-54~56（`ci_gate` 模块拆分为入口 + 6 私有子模块；本 ADR 在其上**追加第 7 个私有子模块** `sandbox_exit`）、ADR-187（L5→L4 向下边合法 + `scripts/dep_edge_freeze.txt` 登记先例 `gsoe-evolution|decay-engine`）、ADR-054 决策 3（`CommandPolicy::default_secure()` 语义冻结迁移至 L0 `nexus-contracts-safety`）、ADR-330（L4 安全层重构：`Sandbox` 接线与 Merkle 链现状）
- **裁决来源**：spec `refactor-l5-contract-surface-and-safety-closure` Task 6（P6 `CargoCiGate` 子进程沙箱化，**Q-01 已于 2026-12-12 批准 ⇒ 由条件阶段升为强制阶段**）；6.1 取证与设计提案 `docs/reports/l5-ci-gate-sandbox-design-2026-12-13.md`（A 13 点语义表 / B 15 维等价性矩阵 / C 3 候选策略矩阵 / D 本机实测 / E 回归面 / F 推荐方案 / Q1~Q10）
- **新增（两项，均已显式披露）**：① L5→L4 依赖边 `gsoe-evolution → seccore`（Q-01 授权，本波次「不新增依赖」的唯一例外；已登记 `scripts/dep_edge_freeze.txt:231`；`Cargo.lock` 仅 `gsoe-evolution` 块 +1 行 `"seccore",`）；② 唯一新增公开项 `gsoe_evolution::ci_gate::ci_gate_sandbox_policy`（**策略审计面，非新模块路径**）
- **无**：crate 数变化（仍 48）/ feature flag / NexusEvent 变体 / 性能阈值（`scripts/perf_thresholds.toml` **零 diff**）/ schema / L0 / `nexus-compute` / 新增 `#[allow]` / `blocked_patterns` 删减 / 既有测试弱化

---

## 1. 背景

### 1.1 缺口（6.1 实测，非推断）

`crates/gsoe-evolution/src/ci_gate/**` 共 **13 个裸 `Command::new` 调用点**（`cargo.rs:73`；`materialize.rs:316`、`:365`；`supervise.rs:146`、`:160`、`:195`、`:230`、`:280`、`:291`、`:319`、`:330`、`:385`、`:409`），且 `ci_gate/` 全域 `seccore|Sandbox|sandbox` **零命中**、L10 `commands/evolve.rs:438` 的装配亦无沙箱包装 ⇒ `UNLEARNABLE_SECURITY_RULES` 第 4 条「最小权限底线」在 L5 CI 门上是**未接线**状态。

13 点中**只有 5 点是生产路径**（`cargo.rs:73` / `materialize.rs:316` / `:365` / `supervise.rs:146` / `:160`），其余 **8 点在 `#[cfg(test)] mod tests` 内**（其中 `280/291` 与 `319/330` 是同一语句的 `cfg(windows)` / `cfg(not(windows))` 双分支）。

### 1.2 seccore 在本机的实际执行路径（Windows GNU 宿主，探针实测）

| 判定 | 证据 |
|---|---|
| **路径 B（进程隔离降级）** | ① `OsBackend::available() = [ProcessFence]`、`select() = Some(ProcessFence)`；② `GvisorRuntime::detect()` 把 `platform = std::env::consts::OS`（`gvisor.rs:331-335`）⇒ Windows = `"windows"`，`is_available()` 首行 `if self.platform != "linux" { return false }`（`gvisor.rs:343-349`）；③ 默认 `runsc_path = "/usr/local/bin/runsc"`（`types.rs:194`）在 Windows 不存在 ⇒ `with_gvisor_config` 不注入 runtime ⇒ `execute_in_sandbox` 的 `gvisor_runtime` 过滤为空（`sandbox.rs:911-914`）⇒ 走 `else` 分支（`sandbox.rs:953`） |
| gVisor 路径 A | **本机不可达**（平台 + 二进制双否定） |

### 1.3 三项决定性实测（决定「不接执行沙箱」）

| # | 实测 | 读数 |
|---|---|---|
| ① | `CommandPolicy::default_secure()` 白名单 | **仅 18 个只读命令**（`basename cat cut date dirname echo false head ls printf pwd sort tail tr true uniq wc whoami`，源 `nexus-contracts-safety/src/safety/command_validation.rs:189-194`）⇒ 13 点 program **全部被拒**（`Abuse`）；`sh` 三点**额外**被 Injection（`\|` / `;`）拦；判决顺序 `find_blocked_pattern` 先于 `check_whitelisted` ⇒ **即使加白名单，`sh` 三点仍被拒** |
| ② | `blocked_patterns` | **20 条**（`$(` / 反引号 / `\|` / `;` / `&&` / `\|\|` / `sudo` / `" su "` / `chmod` / `chown` / `../` / `..\` / `/proc/` / `/sys/` / `/etc/passwd` / `/etc/shadow` / `secret` / `password` / `/var/log` / `shred`） |
| ③ | `env_clear()` 对 cargo 的后果 | 仅 `PATH` ⇒ `cargo --version` **rc=1**「rustup could not choose a version of cargo to run」；补 `PATH + SystemRoot + COMSPEC + PATHEXT + TEMP + TMP + USERPROFILE + CARGO_HOME + RUSTUP_HOME`（**9 个，全部被 `validate_env` 判 `not_in_whitelist`**）⇒ **rc=0** `cargo 1.97.1`；空 env ⇒ `echo` 亦「进程启动失败: program not found」 |

### 1.4 与既有 e2e / 静态门的耦合（6.1 §6）

- `tests/e2e/r2_freeze_violation_e2e.rs:86-97` 以 `read_crate_source("gsoe-evolution", "ci_gate.rs")` 字符串级断言 `R2 冻结声明(ADR-042)`（现 `ci_gate.rs:44`）与 `R2 路径在 FormalVerifier 落地前完全冻结`（现 `:46`）⇒ **两行必须逐字保留**；`:153-183` 扫描 `src/**` 非注释行的 4 个 R2 关键词 ⇒ 新增代码行不得含 `evolve_with_constrained_rl` / `ConstrainedRLPolicy` / `train_r2_path` / `GsoeAutoDpoRL`；`:134-146` 要求 `gsoe-evolution/Cargo.toml` 保留 `r2_path` feature 与 `default = []`。
- **G-27 / G-35 当前即红，各 6 条，全部不在 `ci_gate`**（`chimera-cli/src/composition.rs:553` ×1 / `repo-wiki/src/store/hnsw.rs:126` ×4 / `seccore/src/sandbox.rs:116` ×1）；`ci_gate/supervise.rs` **零命中**；两本登记册对 `ci_gate` 零命中 ⇒ 本波次要求「`ci_gate/**` 保持 0、总条目仍为 6 且逐字相同、登记册零新增行」。

---

## 2. 决策

### DEC-L5-99（把 seccore 当**策略判决层**接入，**不**当执行层接入；13 点收敛为单一出口）

新增私有子模块 `crates/gsoe-evolution/src/ci_gate/sandbox_exit.rs`，成为 `ci_gate` **唯一**的子进程创建出口：

- `pub(super) fn sandboxed_tokio_command(program, args, explicit_env) -> Result<tokio::process::Command, CiGateError>`
- `pub(super) fn sandboxed_std_command(program, args, explicit_env) -> Result<std::process::Command, CiGateError>`

出口内**只做一次前置判决 + `Command::new(program).args(args)`**。执行语义（`current_dir` / stdio / `#[cfg(unix)] process_group(0)` / `kill_on_drop` / 600 s 超时 / raw bytes / 1 MiB 输出上限 / 进程树 kill / `std::process::Output` 返回类型）**全部由调用方按原样设置** ⇒ 出口不介入执行面。

**WHY 不接 `Sandbox::audit_and_execute`**：见 §3②（6.1 实测四项破坏 + B1/B3/B5/B8/B10/B12/B15 七维退化）。

### DEC-L5-100（专用策略 = `default_secure()` **逐字保留全部 20 条 `blocked_patterns`** + 仅追加 4 个 `allow_command`；继承环境**不清空**、只校验**显式注入**的 env）

```rust
const PRODUCTION_PROGRAMS: [&str; 4] = ["cargo", "git", "taskkill", "kill"];

fn build_command_policy() -> CommandPolicy {
    let mut policy = CommandPolicy::default_secure();
    for program in PRODUCTION_PROGRAMS {
        policy = policy.allow_command(program);
    }
    policy
}
```

- **WHY 只追加 allow 而不改 `default_secure()` 本体**：后者被 AHIRT 探测率验证与 `Sandbox::with_default_policy` 消费，全局放宽会破坏既有安全边界；UNLEARNABLE 第 1 条「seccomp 不可降」与第 4 条「最小权限底线（默认拒绝 + 显式 allow）」**同时满足**。
- **WHY 只有这 4 个**：`cargo`（`cargo.rs`）、`git`（`materialize.rs` 两点）、`taskkill` / `kill`（`supervise.rs` 进程树回收）。**不含** `powershell.exe` / `sh` / `tasklist`（见 §3④）。
- **WHY 继承环境不清空**：6.1 实测 D10/D11 证明 `env_clear()` 下 cargo 至少需要 9 个非白名单 env 才能工作，而这些 env **全部被 `validate_env` 拒** ⇒ 全量沙箱化必然把 `cargo test` 变成「rustup 报错 + 退出码 1」，即**把执行故障伪装成 `CiFailureKind::TestFailed`**（语义反向 fail-open）。ci_gate 生产 5 点**均不注入** env，故显式 env 校验恒通过。
- 策略为进程级 `OnceLock` 静态、`ci_gate_sandbox_policy()` 返回 `&'static CommandPolicy`（**不 clone** ⇒ 调用方无法篡改实例）。

### DEC-L5-101（四道守卫 + 零 fallback + 错误映射既有 `CiGateError::SubprocessUnavailable`，不新增错误变体）

私有 `enforce_policy_with(policy, program, args, explicit_env)` 顺序执行**四道守卫**，任何一道不过即**显式失败**：

| # | 守卫 | 失败语义 |
|---|---|---|
| 1 | `policy.blocked_patterns.is_empty()`（拦截模式被清空 = 策略退化 / 零信任防线消失） | 显式失败 |
| 2 | `!policy.allowed_commands.contains(&program.to_lowercase())`（未授权 program） | 显式失败 |
| 3 | `seccore::policy::validate_command_verdict(program, args, policy)`（注入 / 越权 / 逃逸 / 泄露 / 篡改 / 滥用六类静态分析） | 显式失败 |
| 4 | `seccore::policy::validate_env(&explicit_env, ci_gate_env_policy())`（显式注入 env 判决） | 显式失败 |

**零 fallback 的结构保证**：判决与 `Command::new` 在**同一函数内顺序执行**，出口内**不存在**任何「策略失败则跳过校验直接 spawn」的分支；四类失败**全部映射既有 `CiGateError::SubprocessUnavailable { reason }`**（**未新增错误变体** ⇒ `tests/error_classification_contract.rs` 等既有错误面断言零回归），拒绝以 `tracing::warn!` + 错误上抛留痕。

### DEC-L5-102（两处**安全行为变更**，显式披露）

| # | 位置 | 变更前（fail-open） | 变更后 |
|---|---|---|---|
| ① | `materialize.rs:320`（原 `:316` 的 `git rev-parse HEAD`） | 策略拒绝 / 策略不可用会沿用既有 swallow 语义**静默降级为 `"ungit"`**（`WorkspaceRevision.head()` 丢失 HEAD 绑定 ⇒ 候选证据链被削弱） | 策略拒绝 / 策略不可用 ⇒ **显式失败**（`?` 上抛 `CiGateError::SubprocessUnavailable`）。**`git` 本身执行失败（exit≠0 / 不可达）的既有 fail-open 行为逐字保留** |
| ② | `materialize.rs:373`（原 `:365` 的 `git ls-files -z`） | 策略拒绝会**静默回落** `collect_workspace_files` | 策略拒绝 / 策略不可用 ⇒ **显式失败**。**`git` 本身执行失败的既有回落逐字保留**；原始字节 NUL 切分（`output.stdout.split(|byte| *byte == 0)`）不受影响 |

另：13 个子进程创建点由「13 处裸调用」收敛为**单一出口**（策略拒绝 ⇒ 显式失败，零 fallback 裸进程）。

### DEC-L5-103（test-only 构造器是**正当的测试夹具**，不是豁免行）

`#[cfg(test)] pub(super) fn test_only_tokio_command / test_only_std_command`（跳过策略校验）供 `supervise.rs` 的 **8 个 `#[cfg(test)]` 调用点**使用。**WHY 正当**：

1. 这 8 点验证的是 `SupervisedChild` **自身**的行为（1 MiB 输出上限 / 进程组回收 / 进程树 kill），其参数含 `|` / `;` / `*` 等被 `blocked_patterns` 拦截的模式、program 亦为 `powershell.exe` / `sh` / `tasklist`；
2. 让它们过策略层只有两条路：① 删 `blocked_patterns`（**直接违反 UNLEARNABLE 第 1 条**，且本波次硬约束禁止）② 把 shell 启动器加进白名单（**§3④ 已否决**）；改写测试为无 shell 元字符形式亦须白名单 shell 启动器；
3. 它们**只存在于测试编译面**，不进生产装配（`#[cfg(test)]`），且**不新增任何门禁豁免行**（`scripts/**` 零 diff：无 allowlist / freeze 行新增）；
4. 结构锁仍成立：8 点仍**经出口文件**取 `Command`（`ci_gate/` 内裸 `Command::new` 直接调用点 = 0），不是绕过出口的旁路。

### DEC-L5-104（唯一新增公开项 + 唯一新增依赖边 + 三处机器账同步）

- **公开面**：`ci_gate.rs` 新增**一条** `pub use sandbox_exit::ci_gate_sandbox_policy;`（`:68`）。**WHY 公开**：安全策略必须可被 crate 外机器审计，它是「策略不降级」硬锁的唯一来源 —— `tests/ci_gate_sandbox_equivalence.rs` 据此断言出口策略的 `blocked_patterns` 与 `default_secure()` **逐条相等**、allowlist 恰为「基线 18 项 ∪ 4 个生产 program = 22 项」。**未新增模块路径**（`mod sandbox_exit;` 为**私有** `mod`，落 `ci_gate.rs:57`），`gsoe_evolution::ci_gate::*` 全部既有公开路径与签名逐字不变。
- **依赖**：`crates/gsoe-evolution/Cargo.toml` + `seccore = { workspace = true }`（L5→L4 向下，§2.2 合法；先例 `gsoe-evolution → decay-engine`）。**只加边、不加包**：`Cargo.lock` 仅 `gsoe-evolution` 块 `dependencies` +1 行 `"seccore",`。
- **三处机器账**：① `scripts/dep_edge_freeze.txt:231` + `gsoe-evolution|seccore # …`（否则 **G-33** 红）；② `crates/seccore/src/lib.rs:6` `CONSUMERS: 4 …` → `CONSUMERS: 5 chimera-cli,gqep-executor,gsoe-evolution,nexus-hook,pvl-layer`（否则 **G-59** 红）；③ `Cargo.lock` 上述 +1 行。**不触发 G-75/G-76**（`gsoe-evolution` 属 `INNER_RING`，作为**源**被 `check_outer_inner_ratchet.py:72-73` 跳过）。

### DEC-L5-105（**执行级沙箱未达成** —— 如实登记 + 6 条前置缺口，属 L0/L4 改动，超出本波次 L5 范围）

本 ADR 接入的是**策略判决层**，**不是**执行级沙箱。`Sandbox::audit_and_execute` / gVisor / Job Object **均未接入**，故**不声称**「沙箱内/外等价」。切执行沙箱前必须先在 L4/L0 补齐以下 **6 条前置缺口**：

| # | 缺口 | 证据 |
|---|---|---|
| 1 | seccore 执行路径**无输出上限**（`read_to_end` 无界）⇒ ci_gate 现有 1 MiB / 流上限（`MAX_CHILD_OUTPUT_BYTES` → `CiGateError::OutputLimitExceeded`）会消失 | `sandbox.rs:1002-1017` vs `supervise.rs:114,133-138` |
| 2 | 沙箱路径 B **不设 `process_group`** ⇒ unix 孙进程回收失效 | `sandbox.rs:1027-1030` |
| 3 | **非 Windows 超时不杀进程树**（`kill_result = Ok(())`） | `sandbox.rs:1027-1038` |
| 4 | `cleanup_active_processes()` **非 Windows 直接 `Err`**；`ActiveProcessLease::drop` 只登记不杀进程 ⇒ 取消路径可能泄漏进程树 | `sandbox.rs:266-287,165-171` |
| 5 | L0 `Command` **无 `cwd` 字段**且沙箱路径 B 从不设 `current_dir` ⇒ `cargo --locked --workspace` 可能对**错误工作树**判绿 | `command_validation.rs:62-69`；`sandbox.rs:972-983` |
| 6 | `ExecutionResult` **无 PID、无原始字节**（`String::from_utf8_lossy`）⇒ `taskkill /PID` 无法构造、`git ls-files -z` 的 NUL 原始字节切分被破坏 | `types.rs:148-159`；`materialize.rs:376-412` |

另登记（本波次同样不接）：**未接入 Merkle 审计链**（只用纯函数判决，不构造 `Sandbox` ⇒ 无 `AuditChain` 无界增长、不发 Critical `SandboxViolation` / `AuditLogged` 事件）；**不注入 EventBus**（避免 CI 门高频调用产生 Critical 事件风暴）。

---

## 3. 备选方案对比

### ① 保持现状（13 处裸子进程）为何被否

**否**。`ci_gate/` 全域 `seccore|Sandbox|sandbox` **零命中** ⇒ `UNLEARNABLE_SECURITY_RULES` 第 4 条「最小权限底线：CapabilityToken 默认拒绝、显式 allow」在 L5 CI 门上**完全未接线**：任何未来把用户可控内容拼进 `program` / `args` 的改动都不会被任何静态判决拦下，而 `materialize.rs` 两点的 fail-open（`"ungit"` / 回落）会把「命令不可用」**静默降级**为「证据链变弱但流程继续」。Q-01 已于 2026-12-12 批准沙箱化、P6 由条件阶段升为**强制阶段** ⇒ 「保持现状」在治理上已不可选。

### ② 全量 `Sandbox::audit_and_execute` 为何被否（逐条引用 6.1 实测）

**否**。它不是「更安全一点的同一件事」，而是**换掉执行语义**，7 条破坏逐条可判定：

1. **无 `cwd`**（`command_validation.rs:62-69` 仅 `program`/`args`/`env`；`sandbox.rs:972-983` 从不设 `current_dir`）⇒ `cargo` 会在**父进程 cwd** 跑，`--locked --workspace` 可能对**错误工作树**判绿；
2. **`env_clear()` 打断 cargo**（实测：仅 PATH ⇒ `cargo --version` **rc=1**「rustup could not choose a version of cargo to run」；补 9 个非白名单 env 才 rc=0）⇒ 把「执行故障」伪装成 `CiFailureKind::TestFailed`（语义反向 fail-open）；
3. **无 `process_group`**（`sandbox.rs:1027-1030`）⇒ `supervise.rs:385` 的 unix 进程组回收测试核心断言在沙箱语义下**不可能成立**；
4. **无 PID**（`ExecutionResult` 无 pid，`types.rs:148-159`）⇒ `taskkill /PID <pid>` / `kill -KILL -<pid>` 无法构造，进程树回收链断裂；
5. **`git -z` raw bytes 丢失**（`ExecutionResult.stdout` 是 `String::from_utf8_lossy`）⇒ 非 UTF-8 路径被 U+FFFD 污染，Windows 侧原「显式 `Err`」退化为**静默错路径**，`tree_digest`（候选绑定完整性）被削弱；
6. **无输出上限**（`read_to_end` 无界）⇒ 1 MiB / 流上限保护消失，`OutputLimitExceeded` 变体**失去可达性**；
7. **20 条 `blocked_patterns` 拒绝测试用 `|` / `;`**（实测 `supervise.rs:291` / `:330` 被 Injection「管道符 `|`」拒、`:385` 被「命令分隔符 `;`」拒）⇒ 要让 13 点全过只能**删拦截模式**（违反 UNLEARNABLE 第 1 条）或**把 shell 启动器加白名单**（见 ④）。

附加成本：`audit_and_execute(&mut self)` **不可并发**（`CiGate: Send + Sync` 现状可并发）⇒ 每调用构造 `Sandbox`；`AuditChain.blocks` 为**无上限内存 Vec**；注入 EventBus 后每次拦截发 Critical `SandboxViolation`（走 mpsc 旁路）+ 每块 `AuditLogged` ⇒ CI 门高频调用即**事件风暴**。

### ③ 单一出口 + 策略校验为何被选

**是**。它在**零执行语义变更**的前提下拿到 6 类静态攻击拦截（注入 / 越权 / 逃逸 / 泄露 / 篡改 / 滥用）+ 白名单 + 显式 env 校验，并且：

- 执行语义（`cwd` / stdio / `process_group` / 600 s 超时 / raw bytes / 1 MiB 上限 / 进程树 kill / `Output` 返回类型）**逐字保留** ⇒ 对 22 passed e2e、对 `supervise.rs` 5 个 Windows + 2 个 unix 测试**零风险**；
- 判决是**纯函数**（`validate_command_verdict` / `validate_env` 借用 API，零 clone）⇒ 无 `&mut self` 并发约束、无 `Sandbox` 每调用分配、无 Merkle 无界增长、无事件面副作用；
- 出口本身即**可机械审计的结构锁**（见 §6 验证 ①）。

### ④ `powershell.exe` / `sh` 为何不进 allowlist

**否**。与 L0 `nexus-contracts-safety/src/safety/command_validation.rs:184-188` 自陈的安全决策一致：**shell 启动器是绕过全部 4 层防御的通道** —— `cmd /c "任意命令"` / `sh -c "…"` 一旦进白名单，白名单通过 + 无 `blocked_pattern` 命中即可执行任意命令，零信任模型在该点失效。故 `powershell.exe` / `sh` / `tasklist` / `curl` **一律不入白名单**（`tests/ci_gate_sandbox_equivalence.rs` 的 `FORBIDDEN_PROGRAMS` 逐个负向断言）。

### ⑤ test-only 构造器为何是正当的（而非豁免行）

见 DEC-L5-103。四条判据：① 它验证的是 `SupervisedChild` 自身行为而非策略；② 过策略层必须删拦截模式或加 shell 白名单（两者均被否）；③ 仅存在于 `#[cfg(test)]` 编译面，不进生产装配；④ **零新增门禁豁免行**（`scripts/**` 零 diff）+ 结构锁仍成立（8 点仍经出口文件取 `Command`）。

### ⑥ 唯一新增公开项 `ci_gate_sandbox_policy` 的取舍

| 选项 | 处置 |
|---|---|
| A：保持全私有 | **否** —— 策略无法被 crate 外机器审计，「策略不降级」失去唯一硬锁来源 |
| B：公开 `&'static CommandPolicy`（**采纳**） | **是** —— 返回 `&'static`（`OnceLock` 支撑，**不 clone** ⇒ 调用方无法篡改实例）；`tests/ci_gate_sandbox_equivalence.rs` 据此断言 20 条 `blocked_patterns` 逐条相等 + allowlist 恰为 22 项 |
| C：公开整个 `sandbox_exit` 模块 | **否** —— `pub mod` 会新增公开模块路径 = 公开面扩大；`mod sandbox_exit;` 保持**私有** + 入口一条 `pub use` |
| D：把 `ci_gate_sandbox_policy` 加进 `lib.rs` 根 re-export | **否** —— 根公开面是 only-decrease 棘轮（`check_l0_pubfn_ratchet` 同族纪律），且 `gsoe_evolution::ci_gate::*` 路径已足够 |

### ⑦ 单一出口 vs 三处各自包装（`cargo.rs` / `materialize.rs` / `supervise.rs` 各写一遍）为何被否

**否**。三处各自包装意味着把「策略构造 + 四道守卫 + 错误映射」复制三份：

1. **策略单点性丢失**：`ci_gate_sandbox_policy()` 的 `OnceLock` 单例保证（`exit_policy_is_a_single_static_instance` 断言 `ptr::eq`）无法覆盖三份副本 ⇒ 三份策略可以漂移（一份改了 allowlist、另两份没改），而「策略不降级」硬锁只锁得住其中一份；
2. **退化守卫漏写即 fail-open**：四道守卫（尤其「`blocked_patterns` 被清空 ⇒ 拒绝执行」）在每处都要重写一遍，漏一处即静默退回裸进程；
3. **结构锁失效**：`ci_gate/` 内裸 `Command::new` 直接调用点 = 0 这条判据**只在「包装函数集中于唯一文件」时**可机械判定；三处各自包装后，扫描口径要么放过真正的裸调用、要么把包装函数本身误判为裸调用；
4. **回归面 ×3**：后续改判决逻辑（如新增一道守卫）要改三处，13 个调用点的回归面无法收敛。

单一出口把上述四项全部压到 1 个文件 + 1 条结构锁。

### ⑧ Windows 降级路径（seccore 路径 B）的风险：为何**登记而不规避**

本机（Windows GNU 宿主）seccore 实际走**路径 B（进程隔离降级）**：gVisor 路径 A 因「平台 ≠ linux」+「`/usr/local/bin/runsc` 不存在」双否定而不可达（§1.2）。该降级路径的风险是**具体的四条语义丢失**（对应 DEC-L5-105 的 6 条前置缺口中的 4 条）：

1. `env_clear()` + 仅注入 `spec.env_whitelist` ⇒ 实测 `cargo --version` rc=1（§1.3③）；
2. 不设 `process_group` ⇒ unix 孙进程回收失效；
3. 非 Windows 超时 `kill_result = Ok(())`（**完全不杀进程树**）+ `cleanup_active_processes()` 非 Windows 直接 `Err`；
4. `read_to_end` 无输出上限 ⇒ 1 MiB / 流上限保护消失。

**处置 = 登记而非规避**：本波次**不接**执行沙箱，故路径 B 的降级语义**不会**进入 ci_gate；风险以 DEC-L5-105 的 6 条前置缺口形式登记。**并且明确**：未来若接执行沙箱，**禁止**沿用 seccore 现状的「自动降级为进程隔离」（`sandbox.rs:953-967`）—— 那正是本 ADR 要杜绝的 **fallback**；执行沙箱不可用时必须**显式 `Err`**。

---

## 4. 后果

### 正面

- L5 CI 门的**策略判决层**首次接线：13 个子进程创建点收敛为单一出口，`ci_gate/` 内裸 `Command::new` 直接调用点 = 0（结构锁可机械判定）。
- 策略拒绝 / 策略退化 / 策略不可用 **一律显式失败**，**零 fallback 裸进程**；四道守卫含「拦截模式被清空 ⇒ 拒绝执行」的退化守卫。
- `default_secure()` 的 20 条 `blocked_patterns` **逐条未动**，仅新增 4 个 allow ⇒ UNLEARNABLE 第 1 条 + 第 4 条同时满足。
- 既有执行语义零变更 ⇒ 22 passed e2e、`supervise.rs` 全部测试、`materialize` 的 raw-bytes NUL 切分与 1 MiB 上限全部保持。

### 负面

- **两处安全行为变更**（DEC-L5-102）：`materialize.rs:320` / `:373` 在**策略拒绝 / 策略不可用**时由 fail-open（`"ungit"` / 回落 `collect_workspace_files`）改为**显式失败**。生产环境若策略层不可达，候选物化会**报错**而不是静默降级（`git` 本身执行失败的既有 fail-open 逐字保留）。
- **执行级沙箱未达成**（DEC-L5-105）：不拿执行隔离、不拿 Merkle 审计链、不发 `SandboxViolation` / `AuditLogged` 事件；6 条前置缺口未修。
- **新增一条 L5→L4 依赖边**（Q-01 授权）+ **一条新增公开项**（策略审计面）。
- test-only 8 点**不经策略层**（`#[cfg(test)]` 编译面，不进生产装配）。

### 中性

- `ci_gate.rs` 的 R2 冻结声明两行（`:44` / `:46`）**逐字未动**；新增 `mod sandbox_exit;`（`:57`）与 `pub use`（`:68`）为**追加**。
- `seccore` **零代码改动**（仅 `lib.rs:6` 契约头 `CONSUMERS` 4→5）。
- 无 crate 数 / feature flag / NexusEvent 变体 / 性能阈值 / schema / L0 / `nexus-compute` 变更。

---

## 5. 风险

| # | 风险 | 缓解 |
|---|---|---|
| R1 | 扩白名单（`cargo`/`git`/`taskkill`/`kill`）被误当「放宽安全边界」 | **专用** `CommandPolicy`（不改 `default_secure()` 本体）+ 20 条 `blocked_patterns` 逐条保留 + `exit_policy_keeps_every_default_blocked_pattern` / `exit_policy_allowlist_is_baseline_plus_four_production_programs` 两条硬锁 |
| R2 | 策略退化（拦截模式被清空 / program 未授权）时静默 spawn | 守卫 1 / 守卫 2 + 出口内**无 fallback 分支**（判决与 spawn 顺序执行）；由 `degraded_policy_without_blocked_patterns_fails_closed` / `policy_without_authorizing_program_fails_closed` 断言 |
| R3 | 策略拒绝被 swallow（`"ungit"` / 回落）⇒ 静默削弱候选证据链 | DEC-L5-102 改为显式失败 |
| R4 | `taskkill` / `kill` 走策略层形成自指（清理器自身被策略校验） | 两者在 allowlist 内且参数为固定形状（`/PID <pid> /T /F`、`-KILL -<pid>`）；若策略拒绝 ⇒ 显式失败而非静默跳过回收 |
| R5 | 新出口写法触发 G-27 / G-35 第 7 条（`seccore/src/sandbox.rs:116` 即跨行 `let` + `.await` 假阳性） | 出口内**无 `.await`**、无锁守卫、命名避开 `task` / `*_guard`；复跑两门确认仍为 6 条且 `ci_gate/**` 零命中 |
| R6 | 新增代码行含 R2 关键词使 e2e `:153-183` 扫描转红 | 出口代码行不含 `evolve_with_constrained_rl` / `ConstrainedRLPolicy` / `train_r2_path` / `GsoeAutoDpoRL`；`r2_freeze_violation_e2e` 复跑 22 passed |
| R7 | `ci_gate_sandbox_policy()` 被外部篡改 | 返回 `&'static`（`OnceLock`），**不 clone**；`exit_policy_is_a_single_static_instance` 断言两次调用 `ptr::eq` |
| R8 | 未来切执行沙箱时静默丢失 1 MiB 上限 / 进程组 / PID | DEC-L5-105 登记 6 条前置缺口（属 L0/L4 改动，超出本波次 L5 范围） |
| R9 | 机器账漏同步（G-33 / G-59 / `Cargo.lock`） | 三处同批同步（DEC-L5-104），复跑 G-33 / `crate_contract.py --check` 确认 |

---

## 6. 验证

### 6.1 红 → 绿证据（SubTask 6.2 / 6.3）

- **红**（`tmp/wv8_p6_red.log`，`cargo test -p gsoe-evolution --no-fail-fast --jobs 2` ⇒ **rc=101**）：`error[E0432]: unresolved import \`sandbox_exit::ci_gate_sandbox_policy\`` —— `crates\gsoe-evolution\src\ci_gate.rs:68:9`：`no \`ci_gate_sandbox_policy\` in \`ci_gate::sandbox_exit\``（附带 4 条 `unused import` warning）⇒ **红因 = 目标 API 未实现，非测试写错**。
- **绿**：同一命令 ⇒ **rc=0，17 个 `test result:` 行 / 566 passed / 0 failed / 0 ignored**（基线 553 + 13 条新增用例）；`--features r2_unfreeze` ⇒ **572 passed / 0 failed**；`r2_freeze_violation_e2e` ⇒ **22 passed**。

### 6.2 13 点改动对照表（现址为 6.3 落地后行号）

| # | 原裸调用点 | 现址 | 出口 | 面 |
|---:|---|---|---|---|
| 1 | `cargo.rs:73` | `cargo.rs:76` | `sandboxed_tokio_command("cargo", args, &[])` | 生产 |
| 2 | `materialize.rs:316` | `materialize.rs:320` | `sandboxed_std_command("git", &["rev-parse","HEAD"], &[])` | 生产 |
| 3 | `materialize.rs:365` | `materialize.rs:373` | `sandboxed_std_command("git", &["ls-files",…,"-z"], &[])` | 生产 |
| 4 | `supervise.rs:146` | `supervise.rs:151` | `sandboxed_tokio_command("taskkill", &["/PID",…,"/T","/F"], &[])` | 生产 |
| 5 | `supervise.rs:160` | `supervise.rs:162` | `sandboxed_tokio_command("kill", &["-KILL", &format!("-{pid}")], &[])` | 生产 |
| 6 | `supervise.rs:195` | `supervise.rs:198` | `test_only_std_command("tasklist", …)` | test-only |
| 7 | `supervise.rs:230` | `supervise.rs:235` | `test_only_tokio_command("powershell.exe", …)` | test-only |
| 8 | `supervise.rs:280` | `supervise.rs:290` | `test_only_tokio_command(…)` | test-only |
| 9 | `supervise.rs:291` | `supervise.rs:302` | `test_only_tokio_command("sh", …)` | test-only |
| 10 | `supervise.rs:319` | `supervise.rs:329` | `test_only_tokio_command(…)` | test-only |
| 11 | `supervise.rs:330` | `supervise.rs:341` | `test_only_tokio_command("sh", …)` | test-only |
| 12 | `supervise.rs:385` | `supervise.rs:397` | `test_only_tokio_command("sh", …)` | test-only |
| 13 | `supervise.rs:409` | `supervise.rs:423` | `test_only_tokio_command("kill", …)` | test-only |

`ci_gate/` 内**真实** `Command::new(` 调用点**只在 `sandbox_exit.rs`**（`cargo.rs:74` 为注释行）；由 `tests/ci_gate_sandbox_equivalence.rs` 的结构锁 `ci_gate_has_no_bare_command_new_outside_sandbox_exit` 机械判定（含「出口文件自身必须真的持有 `Command::new`」的反假绿断言）。

### 6.3 新增用例（13 条）

- `tests/ci_gate_sandbox_equivalence.rs`（4 条，**集成测试面**，只用 crate 公开 API）：① 单一出口结构锁 ② `blocked_patterns` 与 `default_secure()` 逐条相等（20 条）③ allowlist 恰为「基线 18 ∪ 4 生产 program = 22」且 4 个禁止 program 逐个不在 ④ 策略为单一静态实例（`ptr::eq`）。
- `src/ci_gate/sandbox_exit.rs` 的 `#[cfg(test)] mod tests`（9 条）：⑤ `cargo --version` / `git rev-parse HEAD` 经出口与直接 `Command` 的退出码语义 + stdout 一致（**出口 vs 裸 Command 的判定等价**，非沙箱内/外等价）⑥ 未授权 program / 含拦截模式 args / std 出口 ⇒ 显式失败且在 `Command::new` 之前返回（零子进程）⑦ 退化守卫两条（空 `blocked_patterns` / 未授权 program）⑧ test-only 构造器确实跳过校验 ⑨ 显式 env 校验（空 env 通过；`SECRET_KEY` / `CARGO_HOME` 显式失败）。

### 6.4 criterion 实测（SubTask 6.4）

**落点**：**扩展既有 bench 文件** `crates/gsoe-evolution/benches/channel_b_benchmark.rs`（新增 `bench_ci_gate_sandbox_exit` 函数 + `criterion_group!` targets +1），**未新建 bench 文件、未改 `Cargo.toml`**。**WHY 不新建**：实读 `crates/gsoe-evolution/Cargo.toml` 确认 5 个 `[[bench]]` 均为显式 `harness = false` 声明；criterion 必须 `harness = false`，而 cargo 自动发现的 bench target 默认 `harness = true` ⇒ 新建 bench 文件必须改 `Cargo.toml`（本波次禁止）。

**命令**：`cargo bench -p gsoe-evolution --bench channel_b_benchmark --jobs 2 -- ci_gate_sandbox_exit` ⇒ **rc=0**，日志 `tmp/wv8_p6_64_bench.log`（**含真实计时行**，非只有 `Compiling` 行的零执行）。

**两臂（+ 组合臂）真实计时**（10 samples，bench profile / optimized）：

| 臂 | 计时 |
|---|---|
| `ci_gate_sandbox_exit/policy_verdict_only` | **`time: [365.81 ns 368.80 ns 372.43 ns]`** |
| `ci_gate_sandbox_exit/bare_spawn` | **`time: [54.066 ms 54.697 ms 55.728 ms]`** |
| `ci_gate_sandbox_exit/gated_spawn` | **`time: [53.274 ms 54.032 ms 54.851 ms]`** |

**读数判定**：策略判决（四道守卫经公开面重放）中位数 ≈ **369 ns**；裸 `tokio::process::Command` 启动 + `status()`（`git --version`，Windows GNU 宿主）中位数 ≈ **54.7 ms** ⇒ **判决开销约为 spawn 开销的 0.0007%**；`gated_spawn` 与 `bare_spawn` 的置信区间**重叠**（`[53.274, 54.851] ms` vs `[54.066, 55.728] ms`）⇒ **策略闸门对子进程启动路径无显著开销**（差值落在臂序 / 噪声量级）。

**口径诚实说明**：① 两臂**都真实执行**（判决臂真跑 `validate_command_verdict` + `validate_env` + 两条守卫；spawn 臂真起子进程并等待退出）；② 出口内部 `enforce_policy_with` 是私有函数，bench 目标与集成测试同级**不可直接调用** ⇒ 按其四道守卫经 **crate 公开面**（`ci_gate_sandbox_policy()` + seccore 两个纯函数）逐条重放，**未为基准扩大公开面**；③ `bare_spawn` 单次迭代 ≈ 54 ms（Windows 进程创建 + `git` 启动），故两条 spawn 臂各仅 **110 iterations / 10 samples**；④ **阈值待校准，未写入 `scripts/perf_thresholds.toml`**（该文件本波次零 diff）。

**bench 文件纪律**：新增代码**零 `.unwrap()` / `.expect(`**（前提失败用 `match` / `if let Err` + `panic!` 表达），**零新增 `#[allow]`**；`cargo fmt -p gsoe-evolution -- --check` rc=0；`py scripts/check_lint_ratchet.py` rc=0（benches 在 V2 扫描面内）。

### 6.5 收尾复验（2026-12-13 本轮实跑）

本轮（6.4 收尾）实跑，日志落 `tmp/wv8_p6_64_*.log`：

| 命令 | rc | 读数 |
|---|---:|---|
| `cargo bench -p gsoe-evolution --bench channel_b_benchmark --jobs 2 -- ci_gate_sandbox_exit` | 0 | **真实计时行已产出**（§6.4） |
| `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` | 0 | **17 个 `test result:` 行 / 566 passed / 0 failed / 0 ignored** |
| `cargo test -p gsoe-evolution --no-fail-fast --features r2_unfreeze --jobs 2` | 0 | **17 行 / 572 passed / 0 failed / 0 ignored** |
| `cargo clippy -p gsoe-evolution --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning / 0 error** |
| `cargo fmt -p gsoe-evolution -- --check` | 0 | 干净（无输出） |
| `py scripts/check_lint_ratchet.py` | 0 | `crates scanned: 48; opted in: 48; ledger: 48`，**0 offender**（**benches 在 V2 扫描面内** ⇒ 新增 bench 代码零 `.unwrap()`/`.expect(` 成立） |
| `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e --no-fail-fast` | 0 | **22 passed / 0 failed** |
| `bash scripts/check_dependency_rules.sh` | 0 | `disk crates scanned: 48, layer map entries: 48 (expect 48/48)` + `[OK] dependency iron-law audit all pass` |
| `py scripts/crate_contract.py --check` | 1 | **5 GAP 零增加**（`chimera-cli` BACKEND / `faae-router` CONSUMERS / `nexus-compute` CONSUMERS / `nexus-contracts` CONSUMERS / `nexus-contracts` MATURITY，**均非 L5，无 seccore / gsoe-evolution 条目**） |
| `py scripts/check_await_across_guard.py`（G-27） | 1 | **6 条既有红零增加**，`ci_gate/**` **零命中** |
| `bash scripts/check_lock_await.sh`（G-35） | 1 | **同样 6 条**（键逐字相同），`ci_gate/**` 零命中 |
| `py scripts/check_dep_edge_freeze.py`（G-33） | 1 | `internal assembly edges: 196 (baseline: 195)`；唯一 `NEW` = `gqep-executor -> nexus-compute`（**既有红**，HEAD 已含该边且 freeze 未登记）；**本波次新增边 `gsoe-evolution\|seccore` 已正确登记、未进 NEW 列表** |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |

> **注**：`crate_contract.py --check` / G-27 / G-35 / G-33 的 rc=1 均为**既有红**，本波次**未修**且**条目数零增加**。D 盘收尾 `Get-PSDrive D` ⇒ Free **75,661,602,816 B**（≈ 70.47 GiB）。

---

## 7. 回滚

### 触发条件（可机械判定）

1. `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` rc ≠ 0，或出现**新增**失败（基线：17 个 `test result:` 行 / 566 passed / 0 failed / 0 ignored）；
2. `cargo test -p gsoe-evolution --no-fail-fast --features r2_unfreeze --jobs 2` rc ≠ 0（基线 572 passed / 0 failed）；
3. `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e --no-fail-fast` rc ≠ 0 或 passed ≠ **22**；
4. `cargo clippy -p gsoe-evolution --all-targets --jobs 2 -- -D warnings` rc ≠ 0；
5. `cargo fmt -p gsoe-evolution -- --check` rc ≠ 0；
6. `py scripts/check_lint_ratchet.py` rc ≠ 0（**benches 亦在 V2 扫描面内**）；
7. `bash scripts/check_dependency_rules.sh` rc ≠ 0 或自报 crate 数 ≠ 48；
8. `py scripts/crate_contract.py --check` GAP 数 > 5；
9. `py scripts/check_await_across_guard.py`（G-27）条目数 > 6，或 `bash scripts/check_lock_await.sh`（G-35）条目数 > 6，或两门出现任何 `ci_gate/**` 命中；
10. `py scripts/check_dep_edge_freeze.py`（G-33）出现 `gsoe-evolution|seccore` 相关 `NEW` / `STALE`；
11. `tests/ci_gate_sandbox_equivalence.rs` rc ≠ 0（结构锁 / 策略不降级硬锁 / allowlist 精确内容 / 单一静态实例）；
12. `scripts/perf_thresholds.toml` 出现非零 diff（本波次禁止写入阈值）。

### 回滚步骤

1. **代码级（完整回滚）**：`git revert` 6.3 对应改动（互相独立）：
   - `crates/gsoe-evolution/src/ci_gate/sandbox_exit.rs`（新增文件，整体删除）；
   - `crates/gsoe-evolution/src/ci_gate.rs` 的 `mod sandbox_exit;`（`:57`）与 `pub use sandbox_exit::ci_gate_sandbox_policy;`（`:68`）两行（**R2 冻结声明两行 `:44`/`:46` 不动**）;
   - `crates/gsoe-evolution/src/ci_gate/{cargo,supervise,materialize}.rs` 的 13 个调用点改回裸 `Command::new`（`materialize.rs` 两点同时恢复 fail-open 语义）;
   - `crates/gsoe-evolution/Cargo.toml` 的 `seccore = { workspace = true }` + `Cargo.lock` 的 `"seccore",` 一行;
   - `scripts/dep_edge_freeze.txt:231` 的 `gsoe-evolution|seccore` 行、`crates/seccore/src/lib.rs:6` 的 `CONSUMERS: 5 …` → `4 …`;
   - `crates/gsoe-evolution/tests/ci_gate_sandbox_equivalence.rs`（新增测试 target）;
   - `crates/gsoe-evolution/benches/channel_b_benchmark.rs` 的 `bench_ci_gate_sandbox_exit`（新增 group）。
   **回滚后果（有意）**：L5 CI 门的策略判决层**重新消失**（`ci_gate/` 回到 `seccore` 零命中），`materialize.rs` 两点回到 fail-open。
2. **台账**：`scripts/dep_edge_freeze.txt` 是**唯一**被本波次修改的台账（+1 行），回滚须同批摘除；`scripts/perf_thresholds.toml` / `bench_inventory_freeze.txt` / `await_guard_allowlist.txt` / `lock_await_freeze.txt` **零 diff**，回滚无需同步。

---

## 8. 决策键

| 键 | 内容 |
|---|---|
| DEC-L5-99 | 把 seccore 当**策略判决层**接入（`validate_command_verdict` + `validate_env`），**不**接 `Sandbox::audit_and_execute` 执行沙箱；新增私有子模块 `ci_gate/sandbox_exit.rs` 作为**唯一**子进程出口（`sandboxed_tokio_command` / `sandboxed_std_command`，均 `pub(super)`）；执行语义（cwd / stdio / `process_group` / 600 s / raw bytes / 1 MiB / 进程树 kill / `Output`）由调用方**按原样设置** |
| DEC-L5-100 | 专用 `CommandPolicy` = `default_secure()` **逐字保留全部 20 条 `blocked_patterns`** + 仅追加 4 个 `allow_command`（`cargo`/`git`/`taskkill`/`kill`）；**不改 `default_secure()` 本体**；继承环境**不清空**、只校验**显式注入** env（生产 5 点均不注入 ⇒ 恒通过）；策略为 `OnceLock` 进程级静态、`ci_gate_sandbox_policy()` 返回 `&'static` 不 clone |
| DEC-L5-101 | 四道守卫（`blocked_patterns` 空 / program 未授权 / `validate_command_verdict` / `validate_env`）任一不过即**显式失败**；判决与 `Command::new` 同一函数内顺序执行 ⇒ **出口内零 fallback 分支**；四类失败**全部映射既有 `CiGateError::SubprocessUnavailable`**（不新增错误变体），`tracing::warn!` 留痕 |
| DEC-L5-102 | 两处**安全行为变更**（显式披露）：`materialize.rs:320` 由策略拒绝时静默 `"ungit"` → **显式失败**；`materialize.rs:373` 由策略拒绝时回落 `collect_workspace_files` → **显式失败**（`git` 本身执行失败的既有 fail-open / 回落**逐字保留**，raw-bytes NUL 切分不受影响）；13 个创建点由裸调用收敛为单一出口 |
| DEC-L5-103 | `#[cfg(test)] test_only_tokio_command / test_only_std_command`（跳过策略校验）供 `supervise.rs` 8 个 test-only 调用点使用；**正当性四条**：验证对象是 `SupervisedChild` 自身 / 过策略层须删拦截模式或加 shell 白名单（均被否）/ 仅存在于测试编译面 / **零新增门禁豁免行**且结构锁仍成立（8 点仍经出口文件取 `Command`） |
| DEC-L5-104 | 唯一新增公开项 `gsoe_evolution::ci_gate::ci_gate_sandbox_policy`（`ci_gate.rs:68` 一条 `pub use`；`mod sandbox_exit;` 保持**私有** ⇒ 未新增模块路径）；唯一新增依赖边 `gsoe-evolution → seccore`（Q-01 授权，`Cargo.lock` 仅 +1 行 `"seccore",`）；三处机器账同批同步（`dep_edge_freeze.txt:231` +1、`seccore/src/lib.rs:6` `CONSUMERS` 4→5、`Cargo.lock` +1） |
| DEC-L5-105 | **执行级沙箱未达成**（如实登记）：未接 `Sandbox::audit_and_execute` / gVisor / Job Object，**不声称**「沙箱内/外等价」；6 条前置缺口（执行路径无输出上限 / 路径 B 无 `process_group` / 非 Windows 超时不杀进程树 / `cleanup_active_processes()` 非 Windows 直接 `Err` / L0 `Command` 无 `cwd` / `ExecutionResult` 无 PID 与原始字节）**属 L0/L4 改动，超出本波次 L5 范围**；未接入 Merkle 审计链、不注入 EventBus |
