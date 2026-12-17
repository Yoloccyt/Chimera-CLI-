# ADR-371：L5 取消 × 熔断语义修正——`WorkflowError → RetryClass` 分类真值源与取消不入失败窗口（DEC-L5-88~92）

- **状态**：✅ Accepted（2026-12-12，W-V8 P4 收口）
- **涉及 crate**：`repo-wiki`（L5，唯一改动 crate）
- **前置**：ADR-365 DEC-L5-65（per-class 熔断，默认 `None`）、ADR-365 DEC-L5-68（5.7 取消终态归一，遗留项 ②「取消仍会 `breaker.record(class, false)`」）
- **裁决来源**：spec `refactor-l5-contract-surface-and-safety-closure` §2.4 Q-03（2026-12-12 用户显式授权：**按 `RetryClass::Cancelled` 分流**）
- **无**：crate 数变化 / feature flag / NexusEvent 变体 / 依赖（`Cargo.toml`·`Cargo.lock` 零 diff）/ 性能阈值 / schema / L0 / `nexus-compute` / 台账变更

---

## 1. 背景

ADR-365 DEC-L5-65 立了 per-class 失败率熔断器 `FailureRateBreaker`，ADR-365 DEC-L5-68
把「节点被取消」的两条到达路径归一为同一终态语义 `cancelled`。但 DEC-L5-68 自己在
**遗留项 ②** 里如实登记了一个未闭合的面：

> **取消仍会 `breaker.record(class, false)`**（`driver.rs:262`，默认 `breaker=None` 故默认零影响，待裁决）

改动前 `driver.rs` 的记账点在**取消归一之前**：

```rust
// 改动前
if let Some(breaker) = breaker.as_ref() {
    breaker.record(spec.resource, result.is_ok());   // ← 早于取消归一
}
match result {
    Ok(output) => { /* ... */ }
    Err(error) => {
        if matches!(error, WorkflowError::Cancelled) {   // ← 归一在记账之后
            return cancel_exit(&sink, &spec, attempt);
        }
        // ...
    }
}
```

于是节点**自报** `Err(WorkflowError::Cancelled)` 以 `success = false` 进入失败窗口。

### 1.1 语义论证（可判定）

熔断窗口回答的问题是「**这一类下游现在还要不要打**」——它的每个样本都在给
「下游健康度」投票。取消是**调用方主动撤回**，不是下游劣化：

- 下游劣化 ⇒ 后续同类请求大概率仍失败 ⇒ 熔断（拒打）**正确**；
- 调用方撤回 ⇒ 下游健康度**未获任何证据** ⇒ 把撤回当成劣化证据，等于让
  「用户取消一批任务」把熔断器打开，进而拒绝后续**健康**的同类请求
  —— 这是把调用方行为误判为下游故障。

### 1.2 与既有口径不一致（同一事实两种待遇）

`driver.rs` 改动前的注释自陈：**内核级 Deadline / Cancelled 终止不经本路径**
（节点 future 被 drop，`record` 根本不被调用），因此内核 drop 路径的取消**本就不入窗**。

于是同一个「节点被取消」的事实，在熔断面上**取决于竞态**——`run_cpu_chunked` 的块间
`tokio::task::yield_now().await` 正是两条路径的竞争点：走自报路径入窗（算劣化），
走内核 drop 路径不入窗（不算劣化）。这与 DEC-L5-68 修掉的「终态取决于竞态」是**同一种病**，
只是发生在熔断面而非终态面。

### 1.3 补充取证（三项，逐条给行号）

| # | 取证 | 证据 |
|---|---|---|
| ① | `WorkflowError` 是 L0 枚举，**6 变体**，**自身无 `retry_class`** | `crates/nexus-contracts/src/spec/workflow_contract.rs` 的 `enum WorkflowError`（`InvalidInput` / `Cancelled` / `DeadlineExceeded` / `Transient` / `Permanent` / `DependencyFailed`）；全枚举无任何 `retry_class` 方法或字段 |
| ② | `RetryClass::Cancelled` **已存在**于 L0，且 `to_workflow_message` 映射到 `W::Cancelled` | `crates/nexus-contracts/src/spec/l5_error.rs` 的 `enum RetryClass`（5 变体，含 `Cancelled`）；同文件 `impl RetryClass` 的 `to_workflow_message` 中 `Self::Cancelled => W::Cancelled` |
| ③ | `wiki_error_to_workflow` **穷举无通配臂，且无任何 `WikiError → Cancelled` 臂** | `crates/repo-wiki/src/workflow/error_map.rs` 的 `wiki_error_to_workflow`：全 `match` 逐变体列举、无 `_`/`other` 兜底臂，且六个分支组里**没有任何一臂产出 `WorkflowError::Cancelled`** |

取证 ③ 直接决定：**不得**为 `wiki_error_to_workflow` 新增 `Cancelled` 臂（见 §3 ③），
故分类面必须**独立存在**。

---

## 2. 决策

### DEC-L5-88（建立 `WorkflowError → RetryClass` 分类真值源，落 L5）

新增 `crates/repo-wiki/src/workflow/retry_class.rs`，导出
`pub fn workflow_error_retry_class(error: &WorkflowError) -> RetryClass`
（`crates/repo-wiki/src/workflow/retry_class.rs:76`）。

**穷举 6 变体、无通配臂**（新增 `WorkflowError` 变体而漏分类即**编译失败**）：

| `WorkflowError` | → `RetryClass` | 入熔断窗口？ | 理由 |
|---|---|---|---|
| `Cancelled` | `Cancelled` | ❌ **不入窗** | 调用方主动撤回，非下游劣化 |
| `InvalidInput(_)` | `Permanent` | ✅ 入窗 | 输入缺陷，重放必然同样被拒 |
| `DependencyFailed(_)` | `Permanent` | ✅ 入窗 | 前驱已失败，属确定性传播 |
| `Permanent(_)` | `Permanent` | ✅ 入窗 | 确定性失败，重试无意义 |
| `Transient(_)` | `Transient` | ✅ 入窗 | 真实抖动，仍是下游健康度证据 |
| `DeadlineExceeded` | `Transient` | ✅ 入窗 | 与重试环既有可重试口径一致（见下） |

**WHY `DeadlineExceeded` 映射 `Transient` 而非 `RetryClass::Deadline`**：
重试环既有语义把 `Transient` 与 `DeadlineExceeded` 同列为可重试
（`crates/repo-wiki/src/workflow/driver.rs:606`）。若此处返回 `Deadline`，
分类面会声称「这不是瞬态」而重试环同时声称「这可重试」——两个面在「是否可重试」
这一维度上自相矛盾。映射到 `Transient` 让两面在该维度保持一致。

### DEC-L5-89（落 L5 而非 L0）

裁决落 **L5 `repo_wiki::workflow::retry_class`**，不上提 L0 `nexus-contracts`。三条理由：

1. **L0 面棘轮是硬门**：G-105（`scripts/check_l0_pubfn_ratchet.py`）是 L0-A `pub fn`
   的 **only-decrease** 棘轮。实测该门**当前即为红**（`live=344 listed=338`，6 条
   `[GAP] NEW pub fn`）。新增一个 L0 `pub fn` 会让既有红条目数**增加**，而本波次纪律是
   「既有红条目数不得增加」；若改 `scripts/l0_pubfn_freeze.txt` 补基线行，则等于为本波次
   新增台账行，同样违反纪律。
2. **单一消费方**：全仓唯一消费点是 `driver.rs` 的熔断窗口。`gsoe-evolution` 的
   `breaker` 是 L4 `decay_engine::ShadowModeCircuitBreaker`，观测的是
   `VerificationResult` 而非 `WorkflowError`，与本分类面**无关**——上提 L0 会让契约面
   为单一消费方的策略买单。
3. **它是策略不是契约**：「这次失败算不算下游劣化」是 repo-wiki 熔断器的**调度策略**；
   L0 `RetryClass` 的语义是「调度重试建议」，二者职责不同。

### DEC-L5-90（熔断窗口判据）

`crates/repo-wiki/src/workflow/driver.rs:242` 的调用点由 `breaker.record(resource,
result.is_ok())` 改为经**抽取的** `record_breaker_outcome`
（`crates/repo-wiki/src/workflow/driver.rs:517`），判据为：

```rust
match result {
    Ok(_) => breaker.record(resource, true),
    Err(error) => {
        // 取消 = 调用方主动撤回 ⇒ 既不记失败也不记成功（窗口样本数不变）。
        if workflow_error_retry_class(error) != RetryClass::Cancelled {
            breaker.record(resource, false);
        }
    }
}
```

**WHY 抽取成独立函数而非内联**：与同文件既有的 `breaker_precheck` / `failure_verdict` /
`cancel_exit` 同款理由——`execute` 贴 200 行红线（`scripts/audit_fnlen.py`），且
「判定 + 记账 + WHY 论证」是一个自洽整体，内联只会让重试环离红线更近。

**`breaker = None`（默认）**：函数首行 `let Some(breaker) = breaker else { return; }`
⇒ 整段不执行，**零开销、零行为变更**（与 W-V7 逐字等价）。

### DEC-L5-91（作用域边界：只作用于熔断窗口，**不得**外溢到重试环）

分类函数的返回值**只**用于熔断窗口判定。`failure_verdict`
（`crates/repo-wiki/src/workflow/driver.rs:601`）的
`matches!(error, Transient(_) | DeadlineExceeded)` 是**既有重试语义，本波次一行未改**。

理由：重试回答的是「这次失败**值不值得再打一次**」，熔断回答的是「这一类下游
**现在还要不要打**」。两者不同轴——一个瞬态失败**既**值得重试**又**是下游劣化的
证据；取消**既**不值得重试**又**不是劣化证据。改用 `RetryClass` 驱动 `retryable`
会改变重试行为（如 `DeadlineExceeded` 若按 `RetryClass::Deadline` 判就会退出重试环），
属**超出本波次授权的行为变更**。

### DEC-L5-92（信封映射零改动，`wiki_error_to_workflow` 逐字保留）

`crates/repo-wiki/src/workflow/error_map.rs` **一行未改**：不新增任何
`WikiError → Cancelled` 臂，不改任何既有臂。守护测试
`crates/repo-wiki/tests/workflow_error_map_parity.rs` 实测 **4 passed**（与基线逐字一致）。

分类面与信封面因此是**并列但独立**的两条边，**不是同一份数据的两种写法**：

| 面 | 方向 | 回答的问题 | 唯一真值源 | 受何承诺约束 |
|---|---|---|---|---|
| 信封映射 | `WikiError → WorkflowError` | 落哪个**变体**、带什么 payload | `error_map.rs` | `workflow_error_map_parity` 的零行为变更承诺 |
| 失败性质分类 | `WorkflowError → RetryClass` | 算不算**下游劣化** | `retry_class.rs`（本 ADR 新增） | 穷举无通配臂 |

---

## 3. 备选方案对比

### ① 维持现状（取消入窗）为何被否

**否**。三条可判定的理由：

1. **语义错**：熔断样本是「下游健康度投票」，取消不携带任何健康度信息（§1.1）。
2. **与既有口径不一致**：内核 drop 路径的取消本就不入窗（`driver.rs` 原注释自陈），
   自报路径入窗 ⇒ 同一事实两种待遇，终态/熔断**取决于竞态**（§1.2）——与 DEC-L5-68
   修掉的病同源。
3. **可被误用**：用户取消一批任务即可把熔断器打开，拒绝后续**健康**的同类请求；
   「调用方行为」被当成「下游故障」，熔断器的保护语义反转为误伤。

### ② 硬编码 `matches!(result, Err(WorkflowError::Cancelled))` 为何被否

**否**（spec §2.4 Q-03 明确禁止）。理由是**新增变体静默漏判**：

`WorkflowError` 是 L0 枚举，未来新增变体（例如某种新的失败类别）时，硬编码的
`matches!` 只认 `Cancelled` 一个变体，新增变体会**自动落入「非取消」分支**——
听起来安全，但问题在于它把「是否入窗」的定义**散落在调用点**，而非收敛到一处可穷举的
真值源：

- 分类口径分散 ⇒ 第二个消费点（未来任何需要「算不算劣化」的地方）会各自再写一份
  `matches!`，各份之间静默漂移；
- 穷举性丧失 ⇒ 新增变体时**没有编译期信号**提醒补分类，只能靠人记得；
- 而 `workflow_error_retry_class` 的无通配 `match` 把「漏分类」变成**编译失败**，
  这是可机械判定的保证。

### ③ 为 `wiki_error_to_workflow` 新增 `WikiError → Cancelled` 臂为何被否

**否**。该臂会**改变既有信封映射**，违反 `crates/repo-wiki/tests/workflow_error_map_parity.rs`
的零行为变更承诺——该测试用「改动前实现的逐字副本」作 oracle 逐变体对拍
「信封类别 + payload」，新增一臂会让对拍红。

更根本的是**方向不同**：`wiki_error_to_workflow` 是 `WikiError → WorkflowError`
（信封映射），本 ADR 需要的是 `WorkflowError → RetryClass`（失败性质分类）。
从信封映射**反推**分类，等于假定「信封变体 ⇔ 失败性质」，而该假定不成立：
`RetryClass` 五分类在类型上就**无法表达** `WorkflowError::InvalidInput`
（`error_map.rs` 模块 doc 已就这一点论证过为何保留旧信封）。故两条边必须独立。

### ④ 落 L0 `nexus-contracts/src/spec/l5_error.rs` 为何被否

**否**（详见 DEC-L5-89）：G-105 `pub fn` only-decrease 棘轮当前已红（6 条），
新增 L0 `pub fn` 会让条目数**增加**；补基线行则等于新增台账行。且全仓只有
`driver.rs` 一个消费方，`gsoe-evolution` 的 breaker 与 `WorkflowError` 无关。

### ⑤ 让分类函数同时驱动重试环 `retryable` 为何被否

**否**（DEC-L5-91）：会改变重试行为，超出本波次授权。重试与熔断不同轴
（瞬态失败既值得重试又是劣化证据；取消既不值得重试又不是劣化证据）。

---

## 4. 后果

### 正面

- ADR-365 DEC-L5-68 遗留项 ②「取消仍会 `breaker.record(class, false)`」**闭合**。
- 取消的两条到达路径（自报 / 内核 drop）在熔断面上**口径归一**，不再取决于竞态。
- 分类真值源唯一且**穷举**：新增 `WorkflowError` 变体而漏分类即**编译失败**。
- `breaker = None`（默认）时零开销、零行为变更。

### 负面

- **可观察行为变更**（已在 CHANGELOG 显式披露）：启用熔断（`breaker = Some(..)`）时，
  取消**不再**计入 `wiki_workflow_breaker_*` 的失败窗口 —— 同一个取消序列在改动前后
  会得到**不同的熔断器状态**。默认配置（`breaker = None`）不受影响。
- 熔断窗口的样本数在取消场景下比改动前**少**，即熔断器对取消更不敏感（这正是意图）。

### 中性

- `execute` 行数未增长（判据抽成独立函数）；`failure_verdict` / `cancel_exit` /
  `breaker_precheck` 一行未改；重试环语义逐字不变。
- `wiki_error_to_workflow` 逐字未改（`workflow_error_map_parity` 4 passed 守护）。

---

## 5. 风险

- **分类与信封两面的漂移风险**：两条边独立后，若未来有人改 `error_map.rs` 的信封
  却忘了同步分类，会出现「信封是取消但分类判成真失败」（或反之）。缓解：两条边各自
  穷举无通配臂（编译期保证各自完备），且本 ADR 在两张表的 doc 里交叉指认对方是真值源。
- **`DeadlineExceeded` 归 `Transient` 的读法歧义**：读者可能误以为「超时可立即重试」。
  缓解：doc 显式写明该映射只为与重试环的可重试口径对齐，且本函数返回值**只**用于
  熔断窗口判据（`!= RetryClass::Cancelled`）。
- **回滚会恢复「取消入窗」语义**：这是有意的——`git revert` 后行为逐字回到改动前。

---

## 6. 验证

### 测试（`crates/repo-wiki/tests/workflow_cancel_breaker.rs`，7 条断言）

| # | 断言 | 对应 checklist |
|---|---|---|
| 1 | `workflow_error_retry_class(&Cancelled) == RetryClass::Cancelled`；其余 5 变体**均不**返回 `Cancelled`（穷举） | E3 |
| 2 | 自报取消**不**入窗（breaker 仍 `Closed`，后续同 class 健康节点被放行） | E5 |
| 3 | 「先取消 + 再真失败」⇒ 失败率只按**真失败**计算（取消不稀释真失败率） | E6 |
| 4 | `breaker = None`（默认）行为与 W-V7 **逐字等价** | E7 |
| 5 | 内核 drop 路径与自报路径在熔断面上**口径一致**（都不入窗） | E8 |
| 6 | 五类真失败**仍**入窗（未误伤），逐变体独立验证熔断触发 | E9 |
| 7 | 重试环 `retryable` 判定**未被改动**（`Cancelled` 不进重试环；`Transient` / `DeadlineExceeded` 仍进） | E10 |

**测试设计裁决（WHY 断言 2/3/5 用多次运行而非单 run 多节点）**：自报取消走
`Commit::Halt`（停止整轮调度），故**同一 run 内最多只能有一个取消样本**——写成
双节点 run 时第二个取消节点根本不会被派发，窗口只有 1 个样本，达不到 `min_samples = 2`，
断言会**恒绿**（假通过）。熔断窗口是 **port 级共享**（`WikiShared.breaker`），跨运行累计，
故用「同一 port 上连续多次单节点运行」复现同一窗口读数，语义等价且无竞态。

- 红证据（阶段一，分类函数未实现）：
  `cargo test -p repo-wiki --test workflow_cancel_breaker --no-fail-fast --jobs 2`
  ⇒ **rc=101**，`error[E0432]: unresolved import repo_wiki::workflow::retry_class`
- 红证据（阶段二，分类函数已实现但 `driver.rs` 未改）：
  同一命令 ⇒ **rc=101，`4 passed; 3 failed`**，三条失败恰为断言 2 / 3 / 5，
  失败读数均为 `left: Failed / right: Succeeded`（健康节点被熔断前置拒绝）
  ⇒ 红因确认为「**取消仍入窗**」
- 绿证据：同一命令 ⇒ **rc=0，7 passed / 0 failed / 0 ignored**

### 回归与门禁

| 命令 | rc | 读数 |
|---|---:|---|
| `cargo test -p repo-wiki --no-fail-fast --jobs 2` | 0 | **50 target / 524 passed / 0 failed / 8 ignored**（基线 49/517/0/8 ⇒ +1 target、+7 passed、**0 新增失败**） |
| `cargo test -p repo-wiki --test workflow_breaker` | 0 | **15 passed**（基线逐字不变） |
| `cargo test -p repo-wiki --test workflow_cancel_terminal_parity` | 0 | **7 passed**（基线逐字不变） |
| `cargo test -p repo-wiki --test workflow_cancellation` | 0 | **3 passed**（基线逐字不变） |
| `cargo test -p repo-wiki --test workflow_cpu_cancel_chunked` | 0 | **9 passed**（基线逐字不变） |
| `cargo test -p repo-wiki --test workflow_error_map_parity` | 0 | **4 passed**（**证明 `wiki_error_to_workflow` 未被改动**） |
| `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` | 0 | 0 warning |
| `cargo fmt -p repo-wiki -- --check` | 0 | — |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |
| `py scripts/check_lint_ratchet.py` | 0 | 48/48 opted in，0 offender |
| `py scripts/check_compute_offload_reachability.py` | 0 | **12 entries**（G-87，`RESULT: OK`） |
| `py scripts/crate_contract.py --check` | 1 | **5 GAP 零增加**（`chimera-cli` / `faae-router` / `nexus-compute` / `nexus-contracts` ×2，均非 L5） |
| `py scripts/check_l0_pubfn_ratchet.py` | 1 | 6 条既有红**零增加**（分类函数落 L5，不触碰 L0 `pub fn` 面） |
| `py scripts/check_l0_purity.py` | 0 | 0 impurity |
| `git diff --stat -- Cargo.toml Cargo.lock` | 0 | 零 diff |

> **注**：`check_l0_pubfn_ratchet.py` 的 rc=1 与 `crate_contract.py --check` 的 rc=1
> 均为**既有红**（前 6 条 `[GAP] NEW pub fn`，后 5 条 GAP），本波次**未修**且**条目数零增加**。

---

## 7. 回滚

### 触发条件（可机械判定）

1. `cargo test -p repo-wiki --test workflow_cancel_breaker --no-fail-fast --jobs 2` rc ≠ 0；
2. `cargo test -p repo-wiki --no-fail-fast --jobs 2` 出现**新增**失败（基线 50 target / 524 passed / 0 failed / 8 ignored）；
3. `cargo test -p repo-wiki --test workflow_error_map_parity --no-fail-fast --jobs 2` rc ≠ 0（信封映射被动）；
4. `cargo test -p repo-wiki --test workflow_breaker --no-fail-fast --jobs 2` rc ≠ 0（熔断器状态机被动）；
5. `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` rc ≠ 0；
6. `py scripts/check_lint_ratchet.py` rc ≠ 0；
7. `py scripts/check_compute_offload_reachability.py` rc ≠ 0；
8. `py scripts/crate_contract.py --check` GAP 数 > 5；
9. `py scripts/check_l0_pubfn_ratchet.py` 条目数 > 6；
10. `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` 输出非 `Total: 0`。

### 回滚步骤

1. **配置级（部分缓解）**：把 `breaker` 置 `None`（本就是默认值）—— 熔断整段不执行，
   「取消是否入窗」在观测面上不可见。适用于「只想停止行为变更、不想动代码」的场景。
2. **代码级（完整回滚）**：`git revert` 本 ADR 对应的三处改动（互相独立）：
   - `crates/repo-wiki/src/workflow/retry_class.rs`（新增文件）+ `src/workflow/mod.rs` 的
     `pub mod retry_class;` 一行；
   - `crates/repo-wiki/src/workflow/driver.rs` 的 `record_breaker_outcome` 函数与
     `:242` 的调用点（改回 `breaker.record(spec.resource, result.is_ok())`）
     及两行 `use` 导入；
   - `crates/repo-wiki/tests/workflow_cancel_breaker.rs`（新增测试 target）。

   **回滚后果（有意）**：恢复「**取消入窗**」语义 —— 自报取消重新以 `success = false`
   进入熔断失败窗口，熔断面重新取决于竞态。
3. 台账：本 ADR **无台账变更**（未动任何 `scripts/*_freeze*.txt`），回滚无需同步台账。

---

## 8. 决策键

| 键 | 内容 |
|---|---|
| DEC-L5-88 | 建立 `WorkflowError → RetryClass` 分类真值源 `workflow_error_retry_class`，落 L5 `workflow/retry_class.rs`；**穷举 6 变体无通配臂**；`Cancelled → Cancelled`、`InvalidInput`/`DependencyFailed`/`Permanent → Permanent`、`Transient`/`DeadlineExceeded → Transient` |
| DEC-L5-89 | 落 **L5 不上提 L0**（G-105 `pub fn` only-decrease 棘轮已红 6 条不得增加 / 单一消费方 / 策略非契约） |
| DEC-L5-90 | 熔断窗口判据 = `workflow_error_retry_class(error) != RetryClass::Cancelled`；抽成 `record_breaker_outcome`（`driver.rs:517`），`breaker = None` 时零开销 |
| DEC-L5-91 | 作用域边界：分类返回值**只**用于熔断窗口，**不得**驱动重试环 `retryable`（`failure_verdict` 既有语义一行未改） |
| DEC-L5-92 | `wiki_error_to_workflow` **逐字未改**（不新增 `Cancelled` 臂）；分类面与信封面**并列但独立**，`workflow_error_map_parity` 4 passed 守护 |

## 附：代码证据锚点漂移注（W-V8 H11，2026-12-13）

> **追加口径**：本小节由 W-V8 波次「`driver.rs` 行号锚点漂移处置」于 2026-12-13 **在文件末尾追加**；本 ADR 的**任何既有段落、表格、决策键与验证记录均未修改、未删除、未重排**。本节只登记正文所引 `crates/repo-wiki/src/workflow/driver.rs` 行号锚点的现势位置与漂移来源，**不改写正文里的锚点文字**。
>
> **取证口径**：现势 = 实读工作树 `crates/repo-wiki/src/workflow/driver.rs`（2026-12-13 现取：1,331 行 / 57,709 B / LF）；「拆分前」= `tmp/wv8_h11_driver_BEFORE.rs`（H11 拆分前工作树快照，1,178 行）；另参照 `git show HEAD:crates/repo-wiki/src/workflow/driver.rs`（`cd95734d`，1,132 行，**该快照尚无 `record_breaker_outcome`**）。
>
> **漂移来源判定**：**H11 拆分** = 该锚点在 H11 之前逐字指向所声明内容、位移由 H11 拆分造成；**拆分前已陈旧** = 该锚点在 H11 之前的快照里已不指向所声明内容，且所指内容在 H11 前后行号未变；**两者兼有** = 拆分前已陈旧，且所指内容亦被 H11 位移。

| 原锚点 | 原指向内容 | 现势行号 | 漂移来源 | 现势证据片段 |
|---|---|---|---|---|
| `driver.rs:262`（§1 引用块） | 取消仍会 `breaker.record(class, false)` 的**内联**记账点 | 调用点 `:1237`（已改为 `record_breaker_outcome`）；`breaker.record` 实现体 `:447` / `:452` | 拆分前已陈旧（本 ADR DEC-L5-90 已把该内联点抽取为 `record_breaker_outcome`；拆分前 `:262` 实为 `last_error = error.clone();`） | `1237` = `record_breaker_outcome(breaker.as_ref(), spec.resource, &result);`；`447` = `Ok(_) => breaker.record(resource, true),` |
| `crates/repo-wiki/src/workflow/driver.rs:606`（§2.1 WHY `DeadlineExceeded`） | 重试环既有可重试判据 `let retryable = matches!(` | `:527`（`failure_verdict` 内） | **H11 拆分**（拆分前 `:606` 逐字命中） | `527` = `let retryable = matches!(` |
| `driver.rs:242`（DEC-L5-90 / §7 回滚） | `record_breaker_outcome` 调用点 | `:1237`（`run_attempt` 内） | **H11 拆分**（拆分前 `:242` 逐字命中） | `1237` = `record_breaker_outcome(breaker.as_ref(), spec.resource, &result);` |
| `driver.rs:517`（DEC-L5-90 / §8 决策键表） | `fn record_breaker_outcome` | `:438` | **H11 拆分**（拆分前 `:517` 逐字命中） | `438` = `fn record_breaker_outcome(` |
| `driver.rs:601`（DEC-L5-91） | `fn failure_verdict` | `:522` | **H11 拆分**（拆分前 `:601` 逐字命中） | `522` = `fn failure_verdict(` |

**补充说明**：

- 本 ADR 的 5 个锚点中 **4 个在 H11 之前逐字正确**（`:606` / `:242` / `:517` / `:601`），位移**全部**由 H11 拆分造成 ⇒ 记为「H11 拆分」；唯一例外 `:262` 指向的是**已被本 ADR 自己抽取掉**的内联记账点，现势按「调用点 + 实现体」如实登记。
- H11 把重试环单跳体抽取为 `run_attempt`（`:1193`）、失败臂抽取为 `handle_failed_attempt`（`:1277`），故调用点 `:242` 现位于 `run_attempt` 内（`:1237`）；`failure_verdict` / `record_breaker_outcome` 两个函数体位置亦随之位移。
- 同名锚点亦镜像于 `docs/architecture/adr_index.md` 的 ADR-371 行；索引文件本次**未改**（处置口径见 `docs/reports/l5-followup-progress.md` 的 `## W-V8：P9 代码证据锚点漂移处置` 节）。
- 本节**不改变**本 ADR 任何决策（DEC-L5-88~92）与其验证记录；锚点现势仅供读者回读代码。
