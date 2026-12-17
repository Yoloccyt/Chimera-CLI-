//! `WorkflowError → RetryClass` 分类真值源 —— W-V8 P4（Q-03 裁决）
//!
//! 对应架构层：L5 Knowledge（repo-wiki）。
//!
//! # WHY 需要它
//! 熔断窗口要回答的是「**这次失败算不算下游劣化**」，而 `WorkflowError`
//! （L0，`nexus-contracts/src/spec/workflow_contract.rs`，6 变体）**自身不带**
//! `retry_class`；判定此前只由 `driver.rs` 的 `breaker.record(resource,
//! result.is_ok())` 单点决定 —— 于是「调用方主动撤回（取消）」与「下游真的
//! 坏了」被混为一谈，用户取消一批任务就能把熔断器打开，进而拒绝后续**健康**
//! 的同类请求。
//!
//! 本函数把这一判定从「`is_ok()` 的副产品」提升为**独立且穷举的分类面**。
//!
//! # WHY 与 `error_map.rs` 并列但独立
//! `workflow/error_map.rs` 的 `wiki_error_to_workflow` 是
//! `WikiError → WorkflowError` 的**信封映射**唯一真值源，穷举无通配臂且
//! **没有任何 `WikiError → Cancelled` 臂**。本函数是**反方向**的另一条边：
//!
//! | 面 | 方向 | 回答的问题 | 唯一真值源 |
//! |---|---|---|---|
//! | 信封映射 | `WikiError → WorkflowError` | 跨 L5→L0 边界时落哪个**变体**、带什么 payload | `error_map.rs` |
//! | 失败性质分类 | `WorkflowError → RetryClass` | 这次失败**算不算下游劣化** | **本模块** |
//!
//! 二者**不是同一份数据的两种写法**：前者受 `tests/workflow_error_map_parity.rs`
//! 的「零行为变更」承诺约束，**不得**为它新增 `WikiError → Cancelled` 臂
//! （那会改变既有信封映射）；本函数因此必须独立存在，而不是从信封映射反推。
//!
//! # WHY 穷举无通配臂
//! 新增 `WorkflowError` 变体而漏分类即**编译失败**。通配臂会把未知失败静默
//! 归入某一类 —— 旧实现的 `other => WorkflowError::Transient(...)` 兜底曾把
//! 确定性失败判成可重试，重试策略于是反复重放必然失败的请求（ADR-359 D-15）。
//!
//! # WHY 落 L5 而非 L0
//! ① **L0 面棘轮**：G-105（`scripts/check_l0_pubfn_ratchet.py`）是 L0-A `pub fn`
//!    的 only-decrease 棘轮，新增 `pub fn` 会让既有红条目数增加；本波次纪律是
//!    「既有红条目数不得增加」，故不落 L0。
//! ② **单一消费方**：全仓唯一消费点是 `workflow/driver.rs` 的熔断窗口；
//!    `gsoe-evolution` 的 `breaker` 是 L4 `decay_engine::ShadowModeCircuitBreaker`，
//!    观测的是 `VerificationResult` 而非 `WorkflowError`，与本分类面无关。
//! ③ **它是策略不是契约**：「这次失败算不算下游劣化」是 repo-wiki 熔断器的
//!    **调度策略**；L0 `RetryClass` 的语义是「调度重试建议」，二者职责不同。
//!
//! # 作用域边界（**只**用于熔断窗口）
//! 本函数的返回值**不得**用于改变重试环的 `retryable` 判定 —— 现状
//! `driver.rs::failure_verdict` 的 `matches!(error, Transient(_) |
//! DeadlineExceeded)` 是既有重试语义，改走 `RetryClass` 会改变重试行为。
//! 本波次只修熔断窗口，不动重试环。

use nexus_contracts::spec::l5_error::RetryClass;
use nexus_contracts::workflow_contract::WorkflowError;

/// `WorkflowError` → [`RetryClass`] 的分类真值源（**穷举 6 变体，无通配臂**）。
///
/// # 返回值语义
/// 返回「这次失败属于哪一类」。熔断窗口的判据是
/// `workflow_error_retry_class(error) != RetryClass::Cancelled`：
/// 只有**取消**（调用方主动撤回）不入窗，其余五类真失败照旧入窗。
///
/// # WHY `DeadlineExceeded` 映射到 `Transient` 而非 `RetryClass::Deadline`
/// ① spec §5.3 钉死本映射；
/// ② 重试环既有语义把 `Transient` 与 `DeadlineExceeded` 同列为可重试
///   （`driver.rs::failure_verdict`）。若此处返回 `Deadline`，分类面会声称
///   「这不是瞬态」而重试环同时声称「这可重试」，两个面在「是否可重试」这一
///   维度上自相矛盾。映射到 `Transient` 让两面在该维度保持一致。
///
/// # WHY `InvalidInput` / `DependencyFailed` 映射到 `Permanent`
/// 二者都是**确定性**失败：同一请求重放必然同样被拒（输入缺陷），或前驱已失败
/// （传播形态）。它们**必须**计入熔断窗口 —— 若被判成取消，下游的确定性劣化
/// 会被熔断器视而不见（fail-open）。
///
/// # WHY 不改 `wiki_error_to_workflow`
/// 见模块 doc：信封映射受 `tests/workflow_error_map_parity.rs` 的零行为变更
/// 承诺约束，本函数是**反向独立面**，不得反向污染信封映射。
#[must_use]
pub fn workflow_error_retry_class(error: &WorkflowError) -> RetryClass {
    match error {
        // 取消 = 调用方主动撤回，**不是**下游劣化 ⇒ 熔断窗口必须排除。
        WorkflowError::Cancelled => RetryClass::Cancelled,

        // 确定性失败：重放必然同样被拒 ⇒ 必须计入窗口（防 fail-open）。
        WorkflowError::InvalidInput(_) => RetryClass::Permanent,
        WorkflowError::DependencyFailed(_) => RetryClass::Permanent,
        WorkflowError::Permanent(_) => RetryClass::Permanent,

        // 可退避重试的抖动类：仍计入窗口（未误伤）。
        WorkflowError::Transient(_) => RetryClass::Transient,
        WorkflowError::DeadlineExceeded => RetryClass::Transient,
    }
}
