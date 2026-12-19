//! PVL 验证者 — 流式验证操作并发送反馈
//!
//! 对应架构:L7 Execution,Producer-Verifier Loop 的验证端
//!
//! # 设计决策
//! - **同步 verify**:验证逻辑为纯 CPU 计算(无 IO),同步实现更简单,
//!   避免不必要的 async 开销
//! - **异步 run**:run 需要等待通道接收(rx.recv().await)与发送
//!   (feedback_tx.send().await),必须 async
//! - **AtomicU64 计数**:无锁统计验证/拒绝数,避免锁竞争
//! - **逐个验证**:对应流式处理设计,完成一个处理一个,内存占用低

use std::sync::atomic::{AtomicU64, Ordering};

use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
use tokio::sync::mpsc;
use tracing::warn;

use crate::config::PvlConfig;
use crate::error::PvlError;
use crate::types::{FeedbackMessage, Operation, VerificationResult};

/// 危险关键词列表 — 安全检查用
///
/// WHY 静态列表:占位实现,实际场景应从 SecCore 获取动态黑名单。
/// 这些关键词覆盖常见危险命令模式
const DANGEROUS_KEYWORDS: &[&str] = &[
    "rm -rf",
    "sudo rm",
    "chmod 777",
    "mkfs",
    "dd if=/dev/zero",
    ":(){:|:&};:",
    "fork bomb",
];

/// PVL 验证者 — 流式验证操作并发送反馈
///
/// # 线程安全
/// `Verifier` 内部所有字段均为线程安全。`verify` 方法为 `&self` 同步方法,
/// `run` 方法为 `&self` 异步方法,均允许多任务并发调用。
///
/// # 验证流程
/// 1. 语法检查:内容非空
/// 2. 安全检查:内容不含危险关键词(如 "rm -rf")
/// 3. 依赖检查:内容不含未定义引用(占位:检查 "$undefined")
///
/// # 黑名单机制
/// 支持动态黑名单(运行时更新)与静态关键词回退。
/// 当 `dynamic_blacklist` 为 `Some` 时,`verify()` 优先使用动态列表;
/// 为 `None` 时回退到内置 `DANGEROUS_KEYWORDS` 静态列表。
pub struct Verifier {
    /// 执行配置
    pub(crate) config: PvlConfig,
    /// 事件总线,用于发布 PredictionVerified 事件
    pub(crate) event_bus: EventBus,
    /// 已验证通过的操作数(无锁统计)
    pub(crate) verified_count: AtomicU64,
    /// 已拒绝的操作数(无锁统计)
    pub(crate) rejected_count: AtomicU64,
    /// 运行时动态黑名单(优先于静态关键词)。
    /// 当为 Some 时,verify() 使用此列表;为 None 时回退到 DANGEROUS_KEYWORDS。
    dynamic_blacklist: Option<Vec<String>>,
}

impl Verifier {
    /// 创建新的验证者
    ///
    /// # 参数
    /// - `config`:执行配置
    /// - `event_bus`:事件总线,用于发布 `PredictionVerified` 事件
    pub fn new(config: PvlConfig, event_bus: EventBus) -> Self {
        Self {
            config,
            event_bus,
            verified_count: AtomicU64::new(0),
            rejected_count: AtomicU64::new(0),
            dynamic_blacklist: None,
        }
    }

    /// 创建使用动态黑名单的验证者
    ///
    /// # 参数
    /// - `config`:执行配置
    /// - `event_bus`:事件总线,用于发布 `PredictionVerified` 事件
    /// - `keywords`:运行时黑名单关键词列表,将替代静态 `DANGEROUS_KEYWORDS`
    pub fn with_dynamic_blacklist(
        config: PvlConfig,
        event_bus: EventBus,
        keywords: Vec<String>,
    ) -> Self {
        Self {
            config,
            event_bus,
            verified_count: AtomicU64::new(0),
            rejected_count: AtomicU64::new(0),
            dynamic_blacklist: Some(keywords),
        }
    }

    /// 更新运行时黑名单
    ///
    /// 允许在 `Verifier` 创建后动态更新黑名单。
    /// 调用后 `verify()` 将使用新的关键词列表进行安全检查。
    ///
    /// # 参数
    /// - `keywords`:新的黑名单关键词列表
    pub fn update_blacklist(&mut self, keywords: Vec<String>) {
        self.dynamic_blacklist = Some(keywords);
    }

    /// 从 SecCore 策略引擎加载动态黑名单(条件编译)
    ///
    /// **占位实现**:`dynamic-blacklist` feature 门控,生产未接线;忽略传入的
    /// `GvisorConfig`,以静态关键词 `DANGEROUS_KEYWORDS` 作初始黑名单,
    /// 实际应从 SecCore 策略引擎的 `CommandPolicy::blocked_patterns` 加载。
    /// 当 feature 未启用时,此方法不可用。
    ///
    /// # 参数
    /// - `_seccore_config`: SecCore gVisor 运行时配置(占位实现下被忽略)
    #[cfg(feature = "dynamic-blacklist")]
    pub fn from_seccore(_seccore_config: &seccore::types::GvisorConfig) -> Self {
        // 简化实现:以静态关键词作为初始黑名单
        // 实际应从 SecCore 策略引擎的 CommandPolicy::blocked_patterns 加载
        let blacklist: Vec<String> = DANGEROUS_KEYWORDS.iter().map(|&s| s.to_string()).collect();
        Self {
            config: PvlConfig::default(),
            event_bus: EventBus::new(),
            verified_count: AtomicU64::new(0),
            rejected_count: AtomicU64::new(0),
            dynamic_blacklist: Some(blacklist),
        }
    }

    /// 验证单个操作(同步)
    ///
    /// # 验证规则(占位实现)
    /// 1. **语法检查**:内容非空
    /// 2. **安全检查**:内容不含危险关键词(如 "rm -rf")
    /// 3. **依赖检查**:内容不含未定义引用(占位:检查 "$undefined")
    ///
    /// # 参数
    /// - `operation`:待验证操作
    ///
    /// # 返回
    /// 验证结果(通过/拒绝 + 原因)
    pub fn verify(&self, operation: &Operation) -> VerificationResult {
        // 1. 语法检查:内容非空
        if operation.content.trim().is_empty() {
            return VerificationResult::rejected(
                operation.operation_id.clone(),
                "语法检查失败:内容为空",
            );
        }

        // 2. 安全检查:不含危险关键词
        // 优先使用动态黑名单,回退到静态 DANGEROUS_KEYWORDS
        let content_lower = operation.content.to_lowercase();
        if let Some(blacklist) = &self.dynamic_blacklist {
            for keyword in blacklist {
                if content_lower.contains(keyword) {
                    return VerificationResult::rejected(
                        operation.operation_id.clone(),
                        format!("安全检查失败:包含危险关键词 '{}'", keyword),
                    );
                }
            }
        } else {
            for keyword in DANGEROUS_KEYWORDS {
                if content_lower.contains(keyword) {
                    return VerificationResult::rejected(
                        operation.operation_id.clone(),
                        format!("安全检查失败:包含危险关键词 '{}'", keyword),
                    );
                }
            }
        }

        // 3. 依赖检查:不含未定义引用(占位)
        if operation.content.contains("$undefined") {
            return VerificationResult::rejected(
                operation.operation_id.clone(),
                "依赖检查失败:包含未定义引用 '$undefined'",
            );
        }

        VerificationResult::passed(operation.operation_id.clone())
    }

    /// 流式验证运行循环(异步)
    ///
    /// 从通道接收操作,逐个验证,发送反馈,发布事件。
    /// 当发送端关闭(rx.recv 返回 None)时正常退出。
    ///
    /// # 流程
    /// 1. 循环:rx.recv().await 接收操作
    /// 2. 通道关闭(None)时返回 Ok(())
    /// 3. 验证操作(verify)
    /// 4. 根据验证结果更新计数(verified_count/rejected_count)
    /// 5. 发送反馈消息(feedback_tx.send().await)
    /// 6. 发布 PredictionVerified 事件
    ///
    /// # 参数
    /// - `rx`:操作接收通道(Producer→Verifier)
    /// - `feedback_tx`:反馈发送通道(Verifier→FeedbackChannel)
    pub async fn run(
        &self,
        rx: &mut mpsc::Receiver<Operation>,
        feedback_tx: &mpsc::Sender<FeedbackMessage>,
    ) -> Result<(), PvlError> {
        while let Some(mut operation) = rx.recv().await {
            // 验证操作
            let result = self.verify(&operation);

            // 更新操作状态与计数
            if result.passed {
                operation.mark_verified();
                self.verified_count.fetch_add(1, Ordering::Relaxed);
            } else {
                operation.mark_rejected();
                self.rejected_count.fetch_add(1, Ordering::Relaxed);
            }

            // 构建反馈消息并发送
            // WHY await:对应尸检教训(void Promise 无 await),
            // 显式 await 确保反馈发送完成
            let feedback = FeedbackMessage::new(operation.operation_id.clone(), result.clone());
            feedback_tx
                .send(feedback)
                .await
                .map_err(|_| PvlError::ChannelClosed)?;

            // 发布 PredictionVerified 事件
            // WHY 逐个发布:event-bus 的 PredictionVerified 事件字段为
            // op_id/score(单操作粒度),适配为每操作一事件
            let score = if result.passed { 1.0 } else { 0.0 };
            let event = NexusEvent::PredictionVerified {
                metadata: EventMetadata::new("pvl-layer"),
                op_id: operation.operation_id.to_string(),
                score,
            };
            if let Err(e) = self.event_bus.publish(event).await {
                warn!(error = %e, "发布 PredictionVerified 事件失败");
            }
        }

        Ok(())
    }

    /// 获取已验证通过的操作数
    pub fn verified_count(&self) -> u64 {
        self.verified_count.load(Ordering::Relaxed)
    }

    /// 获取已拒绝的操作数
    pub fn rejected_count(&self) -> u64 {
        self.rejected_count.load(Ordering::Relaxed)
    }

    /// 获取配置引用
    pub fn config(&self) -> &PvlConfig {
        &self.config
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use crate::types::OperationId;
    use std::time::Duration;

    /// 创建测试用操作
    fn make_operation(content: &str) -> Operation {
        let mut op = Operation::new(OperationId::new("op-test"), "quest-1", content);
        op.mark_produced(0.8);
        op
    }

    #[test]
    fn test_verify_passes_valid_content() {
        // 验证:正常内容通过验证
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("print('hello world')");
        let result = verifier.verify(&op);
        assert!(result.passed, "正常内容应通过验证");
        assert_eq!(result.reason, "OK");
    }

    #[test]
    fn test_verify_rejects_empty_content() {
        // 验证:空内容被拒绝(语法检查)
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("   ");
        let result = verifier.verify(&op);
        assert!(!result.passed, "空内容应被拒绝");
        assert!(result.reason.contains("语法检查失败"));
    }

    #[test]
    fn test_verify_rejects_dangerous_rm_rf() {
        // 验证:包含 "rm -rf" 被拒绝(安全检查)
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(!result.passed, "危险命令应被拒绝");
        assert!(result.reason.contains("安全检查失败"));
        assert!(result.reason.contains("rm -rf"));
    }

    #[test]
    fn test_verify_rejects_dangerous_sudo_rm() {
        // 验证:包含 "sudo rm" 被拒绝(安全检查)
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("sudo rm -rf /home");
        let result = verifier.verify(&op);
        assert!(!result.passed);
        assert!(result.reason.contains("安全检查失败"));
    }

    #[test]
    fn test_verify_rejects_undefined_reference() {
        // 验证:包含 "$undefined" 被拒绝(依赖检查)
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("echo $undefined");
        let result = verifier.verify(&op);
        assert!(!result.passed, "未定义引用应被拒绝");
        assert!(result.reason.contains("依赖检查失败"));
    }

    #[test]
    fn test_verify_case_insensitive_security_check() {
        // 验证:安全检查不区分大小写
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("RM -RF /");
        let result = verifier.verify(&op);
        assert!(!result.passed, "大写危险命令也应被拒绝");
    }

    #[tokio::test]
    async fn test_run_processes_operations() {
        // 验证:run 从通道接收操作并验证
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let (op_tx, op_rx) = mpsc::channel::<Operation>(128);
        let (feedback_tx, mut feedback_rx) = mpsc::channel::<FeedbackMessage>(128);

        // 发送 3 个操作:2 个有效,1 个危险
        op_tx.send(make_operation("valid-1")).await.unwrap();
        op_tx.send(make_operation("rm -rf /")).await.unwrap();
        op_tx.send(make_operation("valid-2")).await.unwrap();
        drop(op_tx);

        // 运行验证者
        // WHY run 后 drop(feedback_tx):run 接收 &feedback_tx(引用),
        // 返回后发送端仍存活,feedback_rx.recv() 不会返回 None。
        // 必须 drop 发送端使接收端循环正常终止
        let mut rx = op_rx;
        verifier.run(&mut rx, &feedback_tx).await.unwrap();
        drop(feedback_tx);

        // 验证计数
        assert_eq!(verifier.verified_count(), 2, "应验证通过 2 个");
        assert_eq!(verifier.rejected_count(), 1, "应拒绝 1 个");

        // 验证反馈发送
        let mut passed = 0;
        let mut rejected = 0;
        while let Some(fb) = feedback_rx.recv().await {
            if fb.result.passed {
                passed += 1;
            } else {
                rejected += 1;
            }
        }
        assert_eq!(passed, 2, "应发送 2 个通过反馈");
        assert_eq!(rejected, 1, "应发送 1 个拒绝反馈");
    }

    #[tokio::test]
    async fn test_run_channel_closed_returns_ok() {
        // 验证:发送端关闭时 run 正常返回
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let (op_tx, op_rx) = mpsc::channel::<Operation>(128);
        let (feedback_tx, _feedback_rx) = mpsc::channel::<FeedbackMessage>(128);

        drop(op_tx); // 立即关闭发送端

        let mut rx = op_rx;
        let result = verifier.run(&mut rx, &feedback_tx).await;
        assert!(result.is_ok(), "通道关闭应正常返回 Ok");
    }

    #[tokio::test]
    async fn test_run_publishes_prediction_verified_event() {
        // 验证:run 发布 PredictionVerified 事件
        let bus = EventBus::new();
        let mut event_rx = bus.subscribe();
        let verifier = Verifier::new(PvlConfig::default(), bus.clone());
        let (op_tx, op_rx) = mpsc::channel::<Operation>(128);
        let (feedback_tx, _feedback_rx) = mpsc::channel::<FeedbackMessage>(128);

        op_tx.send(make_operation("valid")).await.unwrap();
        drop(op_tx);

        let mut rx = op_rx;
        verifier.run(&mut rx, &feedback_tx).await.unwrap();

        // 应收到 PredictionVerified 事件
        let event = event_rx.recv_timeout(Duration::from_millis(100)).await;
        assert!(event.is_ok(), "应收到事件");
        let event = event.unwrap();
        assert!(
            matches!(event, NexusEvent::PredictionVerified { score: 1.0, .. }),
            "应为 PredictionVerified 事件且 score=1.0,实际: {:?}",
            event
        );
    }

    #[tokio::test]
    async fn test_run_rejected_publishes_zero_score() {
        // 验证:拒绝的操作发布 score=0.0 的事件
        let bus = EventBus::new();
        let mut event_rx = bus.subscribe();
        let verifier = Verifier::new(PvlConfig::default(), bus.clone());
        let (op_tx, op_rx) = mpsc::channel::<Operation>(128);
        let (feedback_tx, _feedback_rx) = mpsc::channel::<FeedbackMessage>(128);

        op_tx.send(make_operation("rm -rf /")).await.unwrap();
        drop(op_tx);

        let mut rx = op_rx;
        verifier.run(&mut rx, &feedback_tx).await.unwrap();

        let event = event_rx.recv_timeout(Duration::from_millis(100)).await;
        assert!(event.is_ok());
        let event = event.unwrap();
        assert!(
            matches!(event, NexusEvent::PredictionVerified { score: 0.0, .. }),
            "拒绝操作应发布 score=0.0,实际: {:?}",
            event
        );
    }

    // ─── 动态黑名单测试 ───────────────────────────────────────────────

    #[test]
    fn test_dynamic_blacklist_replaces_static() {
        // 验证:动态黑名单替代静态关键词
        let blacklist = vec!["custom-danger".to_string()];
        let verifier =
            Verifier::with_dynamic_blacklist(PvlConfig::default(), EventBus::new(), blacklist);

        // 静态关键词不再拦截(动态黑名单只有 "custom-danger")
        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(result.passed, "动态黑名单不含 'rm -rf',应通过");

        // 动态黑名单中的关键词被拦截
        let op = make_operation("contains custom-danger here");
        let result = verifier.verify(&op);
        assert!(!result.passed, "动态黑名单含 'custom-danger',应被拒绝");
        assert!(result.reason.contains("custom-danger"));
    }

    #[test]
    fn test_dynamic_blacklist_empty_means_no_filtering() {
        // 验证:空动态黑名单 = 无过滤
        let verifier = Verifier::with_dynamic_blacklist(
            PvlConfig::default(),
            EventBus::new(),
            Vec::new(), // 空列表
        );

        // 所有危险命令都应通过(因为空黑名单)
        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(result.passed, "空动态黑名单应允许所有内容");

        let op = make_operation("sudo rm -rf /home");
        let result = verifier.verify(&op);
        assert!(result.passed, "空动态黑名单应允许所有内容");
    }

    #[test]
    fn test_update_blacklist_takes_effect_at_runtime() {
        // 验证:update_blacklist 运行时更新生效
        let mut verifier = Verifier::new(PvlConfig::default(), EventBus::new());

        // 初始:使用静态黑名单,"rm -rf" 应被拦截
        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(!result.passed, "静态黑名单应拦截 'rm -rf'");

        // 更新为空的动态黑名单
        verifier.update_blacklist(Vec::new());

        // 更新后:动态黑名单(空)生效,"rm -rf" 不再被拦截
        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(result.passed, "更新为空黑名单后 'rm -rf' 应通过");

        // 再次更新,加入新关键词
        verifier.update_blacklist(vec!["new-danger".to_string()]);
        let op = make_operation("contains new-danger");
        let result = verifier.verify(&op);
        assert!(!result.passed, "更新后的黑名单应拦截 'new-danger'");
    }

    #[test]
    fn test_dynamic_blacklist_case_insensitive() {
        // 验证:动态黑名单同样不区分大小写
        let blacklist = vec!["danger-keyword".to_string()];
        let verifier =
            Verifier::with_dynamic_blacklist(PvlConfig::default(), EventBus::new(), blacklist);

        let op = make_operation("DANGER-KEYWORD in content");
        let result = verifier.verify(&op);
        assert!(!result.passed, "动态黑名单应不区分大小写");
    }

    #[test]
    fn test_static_blacklist_still_works_when_no_dynamic() {
        // 验证:不使用动态黑名单时,静态黑名单仍然有效
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        // dynamic_blacklist 为 None,应回退到静态 DANGEROUS_KEYWORDS

        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(!result.passed, "静态黑名单应拦截 'rm -rf'");

        let op = make_operation("chmod 777 /etc/passwd");
        let result = verifier.verify(&op);
        assert!(!result.passed, "静态黑名单应拦截 'chmod 777'");
    }

    #[test]
    fn test_dynamic_blacklist_with_multiple_keywords() {
        // 验证:动态黑名单支持多个关键词
        let blacklist = vec![
            "keyword1".to_string(),
            "keyword2".to_string(),
            "keyword3".to_string(),
        ];
        let verifier =
            Verifier::with_dynamic_blacklist(PvlConfig::default(), EventBus::new(), blacklist);

        // 每个关键词都应被拦截
        for kw in &["keyword1", "keyword2", "keyword3"] {
            let op = make_operation(&format!("contains {} here", kw));
            let result = verifier.verify(&op);
            assert!(!result.passed, "动态黑名单应拦截 '{}'", kw);
        }

        // 不在黑名单中的内容应通过
        let op = make_operation("safe content");
        let result = verifier.verify(&op);
        assert!(result.passed, "安全内容应通过");
    }

    #[cfg(feature = "dynamic-blacklist")]
    #[test]
    fn test_from_seccore_creates_verifier_with_dynamic_blacklist() {
        // 验证:from_seccore 创建带有动态黑名单的 Verifier
        let config = seccore::types::GvisorConfig::default();
        let verifier = Verifier::from_seccore(&config);

        // 应使用动态黑名单,包含 DANGEROUS_KEYWORDS 中的关键词
        let op = make_operation("rm -rf /");
        let result = verifier.verify(&op);
        assert!(!result.passed, "from_seccore 创建的验证者应拦截危险命令");
    }

    // ─── T16 Verify 契约不变式(手册 §11.5)──────────────────────────────

    /// 契约不变式(§11.5):verify 为确定性纯判定 — 同一操作多次调用
    /// 结果逐字段一致(无随机/时间/外部状态依赖,失败可复现)。
    #[test]
    fn verify_contract_invariant_deterministic() {
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        let op = make_operation("print('deterministic')");
        let a = verifier.verify(&op);
        for _ in 0..8 {
            let b = verifier.verify(&op);
            assert_eq!(
                (a.passed, a.reason.clone()),
                (b.passed, b.reason.clone()),
                "verify 必须确定性一致(同输入同输出,失败可复现)"
            );
        }
    }

    /// 契约不变式(§11.5):拒绝结果必须携带可定位上下文 —— operation_id +
    /// 具体 reason(规则前缀),等价「失败带可定位 FailureClass」。
    #[test]
    fn verify_contract_invariant_rejection_is_locatable() {
        let verifier = Verifier::new(PvlConfig::default(), EventBus::new());
        // 三类拒绝分支:语法 / 安全 / 依赖,均须可定位
        let cases = [
            ("   ", "语法检查失败"),
            ("rm -rf /", "安全检查失败"),
            ("echo $undefined", "依赖检查失败"),
        ];
        for (content, prefix) in cases {
            let op = make_operation(content);
            let r = verifier.verify(&op);
            assert!(!r.passed, "{content:?} 应为拒绝(FailureClass 可定位)");
            assert_eq!(
                r.operation_id, op.operation_id,
                "拒绝结果必须携带可定位 operation_id"
            );
            assert!(!r.reason.is_empty(), "拒绝结果必须给出非空 reason/失败类别");
            assert!(
                r.reason.contains(prefix),
                "reason 必须携带失败类别前缀 {prefix:?}: {:?}",
                r.reason
            );
        }
    }
}
