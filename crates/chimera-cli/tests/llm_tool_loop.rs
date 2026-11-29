//! LLM 工具循环契约（Phase 7 / T7.1–T7.5，ADR-232）
//!
//! 全程用 `MockLlmClient` + 进程内探针 provider：无网络、无 API key、不依赖真实
//! 厂商。断言只押在两处客观事实：**模型看到的请求体**（`seen_requests`）与
//! **工具真的被调用了几次/是否并发**（provider 侧计数）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use event_bus::{EventBus, NexusEvent};
use gqep_executor::tool_plane::{
    BoundedToolScheduler, CleanupState, ToolDescriptor, ToolError, ToolInvocation, ToolProvider,
    ToolRegistry, ToolRuntime, ToolRuntimeConfig,
};
use nexus_contracts::affinity::{AffinityResponse, ContentBlock, MessageRole};
use nexus_contracts::tool_admission::TruncationCause;
use nexus_contracts::tool_effects::SideEffectIndex;
use nexus_contracts::tool_plan::SideEffectDecl;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use chimera_cli::composition::tool_exec_policy;
use chimera_cli::config_types::{ToolPolicyAction, ToolPolicyConfig, ToolPolicyRuleDef};
use chimera_cli::llm::client::{LlmClient, LlmLoopError};
use chimera_cli::llm::tool_loop::{LlmToolLoop, LlmToolLoopConfig, ASK_REQUIRED_MARKER};
use chimera_cli::llm::{
    tool_decls, DenyWrites, LlmError, MockLlmClient, ToolApproval, TuiApproval,
};
use chimera_tui::approval_gate::{ApprovalGate, ApprovalTicket};

// ============================================================
// 探针 provider
// ============================================================

/// 三个工具：`probe.echo`(只读) / `probe.write`(写) / `probe.slow`(只读、长耗时)
/// / `probe.hold`(只读、时长按 call_id 末位递减 —— 供在飞窗口与归位形状判据取执行区间)
#[derive(Clone)]
struct ProbeProvider {
    live: Arc<std::sync::atomic::AtomicUsize>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
    calls: Arc<Mutex<Vec<String>>>,
    /// 每条调用的 `(call_id, 进入序号, 离开序号)` —— 区间重叠判据的无时钟源
    intervals: Arc<Mutex<Vec<(String, u64, u64)>>>,
    tick: Arc<std::sync::atomic::AtomicU64>,
}

impl ProbeProvider {
    fn new() -> Self {
        Self {
            live: Arc::default(),
            peak: Arc::default(),
            calls: Arc::default(),
            intervals: Arc::default(),
            tick: Arc::default(),
        }
    }

    fn peak(&self) -> usize {
        self.peak.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn intervals(&self) -> Vec<(String, u64, u64)> {
        self.intervals.lock().unwrap().clone()
    }
}

#[async_trait]
impl ToolProvider for ProbeProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        let descriptor = |name: &str, side_effect: SideEffectDecl| ToolDescriptor {
            name: format!("probe.{name}"),
            provider: "probe".to_string(),
            description: format!("probe tool {name}"),
            side_effect,
            timeout_ms: 30_000,
            max_concurrency: 16,

            max_rps: 0,
            max_burst: 0,
            tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
            access: nexus_contracts::spec::tool_access::AccessSet::default(),
            input_schema: Some(r#"{"type":"object"}"#.to_string()),
        };
        vec![
            descriptor("echo", SideEffectDecl::ReadOnly),
            descriptor("write", SideEffectDecl::Write),
            descriptor("slow", SideEffectDecl::ReadOnly),
            descriptor("hold", SideEffectDecl::ReadOnly),
        ]
    }

    async fn invoke(
        &self,
        inv: &ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        use std::sync::atomic::Ordering;
        let start = self.tick.fetch_add(1, Ordering::SeqCst);
        let now = self.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        self.calls.lock().unwrap().push(inv.tool.clone());
        match inv.tool.as_str() {
            // 长耗时且必须响应取消（真实进程面靠 kill_on_drop，这里等价用 select）
            "probe.slow" => {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    _ = cancel.cancelled() => {}
                }
            }
            // 时长按 call_id 末位数字递减（h0 最慢 → h7 最快），使**完成序恰为派发序的逆序**
            // 且可复现：等长计时器在单线程 runtime 上可能按入队序到期，那时"逐位 zip"的
            // 退化形状会碰巧全绿，判据就成了无牙的空转。判据本身不测时长，只测落位。
            "probe.hold" => {
                let delay = match inv.call_id.chars().last().and_then(|c| c.to_digit(10)) {
                    Some(d) => Duration::from_millis(90 - u64::from(d) * 10),
                    None => Duration::from_millis(120),
                };
                tokio::time::sleep(delay).await;
            }
            _ => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        let finish = self.tick.fetch_add(1, Ordering::SeqCst);
        self.intervals
            .lock()
            .unwrap()
            .push((inv.call_id.clone(), start, finish));
        self.live.fetch_sub(1, Ordering::SeqCst);
        Ok(format!("{}:{}", inv.tool, inv.args_json))
    }
}

fn runtime() -> (Arc<ToolRuntime>, ProbeProvider) {
    runtime_with_policy(seccore::execpolicy::ExecPolicy::with_default_action(
        seccore::execpolicy::PolicyAction::Allow,
    ))
}

fn runtime_with_policy(
    policy: seccore::execpolicy::ExecPolicy,
) -> (Arc<ToolRuntime>, ProbeProvider) {
    let provider = ProbeProvider::new();
    let mut registry = ToolRegistry::new();
    registry
        .register(Arc::new(provider.clone()))
        .expect("register probe provider");
    let scheduler = Arc::new(BoundedToolScheduler::new(16, 16, 256, 16));
    let runtime = Arc::new(ToolRuntime::new(
        Arc::new(registry),
        Arc::new(policy),
        scheduler,
        ToolRuntimeConfig {
            default_timeout_ms: 30_000,
            max_payload_bytes: 4_096,
            max_batch: 64,
            cleanup_timeout_ms: 30_000,
        },
    ));
    (runtime, provider)
}

fn loop_config() -> LlmToolLoopConfig {
    LlmToolLoopConfig {
        max_turns: 8,
        max_tool_calls: 32,
        max_parallel_tools: 8,
        max_repeat_tool_calls: 3,
        max_total_tokens: u64::MAX,
        system_prompt: "测试系统提示".to_string(),
        ..LlmToolLoopConfig::default()
    }
}

fn tool_calls_in(blocks: &[ContentBlock]) -> Vec<(String, String, String)> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse {
                id,
                name,
                input_json,
            } => Some((id.to_string(), name.to_string(), input_json.to_string())),
            _ => None,
        })
        .collect()
}

/// 取出某轮请求里被回填的全部 `ToolResult`（"结果有没有喂回模型"的直接证据）
fn fed_results(
    request: &nexus_contracts::affinity::AffinityRequest,
) -> Vec<(String, String, bool)> {
    request
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((tool_use_id.to_string(), content.to_string(), *is_error)),
            _ => None,
        })
        .collect()
}

// ============================================================
// T7.1 / T7.2 —— 单轮回填与声明映射
// ============================================================

/// 一轮工具调用 → 结果回填 → 第二轮收敛
#[tokio::test]
async fn loop_executes_tool_and_feeds_result_back() {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("c1", "probe.echo", r#"{"x":1}"#)]),
        MockLlmClient::final_text("done"),
    ]));
    let tools = provider.descriptors();
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "用一下工具",
            &tools,
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");

    assert_eq!(outcome.text, "done");
    assert_eq!(outcome.stop, chimera_cli::llm::LlmLoopStop::Final);
    assert_eq!(outcome.turns, 2, "工具轮 + 收敛轮");
    assert_eq!(outcome.tool_calls, 1);
    assert_eq!(provider.calls(), vec!["probe.echo".to_string()]);

    // 第二轮请求必须带 Tool 角色消息,且结果块对得上 c1
    let seen = client.seen_requests();
    assert_eq!(seen.len(), 2);
    let fed_back = fed_results(&seen[1]);
    assert_eq!(fed_back.len(), 1, "必须回填一条工具结果");
    assert_eq!(fed_back[0].0, "c1", "结果必须按 tool_use_id 对应回调用");
    assert!(!fed_back[0].2, "成功结果 is_error=false");
    assert!(
        fed_back[0].1.contains("probe.echo"),
        "内容来自 provider 返回"
    );
}

/// A11：LLM 直达共享 runtime 时，配置 Deny 必须在 provider 之前短路。
#[tokio::test]
async fn loop_direct_runtime_deny_never_calls_provider() {
    let policy = seccore::execpolicy::ExecPolicy::with_default_action(
        seccore::execpolicy::PolicyAction::Allow,
    )
    .add_rule(seccore::execpolicy::ExecPolicyRule {
        pattern: seccore::execpolicy::RulePattern::new("probe.echo", "*"),
        action: seccore::execpolicy::PolicyAction::Deny,
    });
    let (runtime, provider) = runtime_with_policy(policy);
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("d1", "probe.echo", r#"{"x":1}"#)]),
        MockLlmClient::final_text("denied"),
    ]));
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "调用被拒工具",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("Deny 应作为工具结果回喂，而非终止循环");

    assert_eq!(outcome.text, "denied");
    assert_eq!(outcome.tool_calls, 1);
    assert_eq!(
        outcome.denied_tool_calls, 0,
        "公开计数仅统计审批拒绝，runtime 策略拒绝不得改变既有口径"
    );
    assert!(provider.calls().is_empty(), "Deny 后 provider 必须零调用");
    let seen = client.seen_requests();
    assert_eq!(seen.len(), 2);
    let fed = fed_results(&seen[1]);
    assert_eq!(fed.len(), 1);
    assert!(fed[0].2, "Deny 必须以 is_error 回填");
    assert!(fed[0].1.contains("denied"), "实际: {:?}", fed[0]);
}

/// A11：显式 Ask 规则不能因工具只读而被 `approved=true` 旁路。
#[tokio::test]
async fn loop_readonly_policy_ask_requires_approval_before_provider() {
    struct CountingApproval {
        allowed: bool,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ToolApproval for CountingApproval {
        async fn approve(&self, _inv: &ToolInvocation, _side_effect: SideEffectDecl) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.allowed
        }
    }

    let policy = seccore::execpolicy::ExecPolicy::with_default_action(
        seccore::execpolicy::PolicyAction::Allow,
    )
    .add_rule(seccore::execpolicy::ExecPolicyRule {
        pattern: seccore::execpolicy::RulePattern::new("probe.echo", "*"),
        action: seccore::execpolicy::PolicyAction::Ask,
    });
    let (runtime, provider) = runtime_with_policy(policy);
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("a1", "probe.echo", "{}")]),
        MockLlmClient::final_text("asked"),
    ]));
    let approval_calls = Arc::new(AtomicUsize::new(0));
    let approval = CountingApproval {
        allowed: false,
        calls: Arc::clone(&approval_calls),
    };
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "调用显式 Ask 的只读工具",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &approval,
        )
        .await
        .expect("Ask 拒绝应回填模型而非终止循环");

    assert_eq!(
        approval_calls.load(Ordering::SeqCst),
        1,
        "显式 Ask 必须逐条审批"
    );
    assert!(
        provider.calls().is_empty(),
        "未获批的 Ask 不得调用 provider"
    );
    assert_eq!(outcome.denied_tool_calls, 1);
}

/// A11：配置中的历史名 `text.echo` 必须覆盖 LLM 发布的 canonical `echo.echo`。
#[tokio::test]
async fn loop_configured_deny_alias_never_calls_provider() {
    struct CanonicalEchoProbe(ProbeProvider);

    #[async_trait]
    impl ToolProvider for CanonicalEchoProbe {
        fn provider_id(&self) -> &str {
            self.0.provider_id()
        }

        fn descriptors(&self) -> Vec<ToolDescriptor> {
            let mut descriptors = self.0.descriptors();
            descriptors.retain(|descriptor| descriptor.name == "probe.echo");
            for descriptor in &mut descriptors {
                descriptor.name = "echo.echo".to_string();
            }
            descriptors
        }

        async fn invoke(
            &self,
            inv: &ToolInvocation,
            cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            self.0.invoke(inv, cancel).await
        }
    }

    let config = chimera_cli::ChimeraConfig {
        tool_policy: ToolPolicyConfig {
            default_action: ToolPolicyAction::Allow,
            rules: vec![ToolPolicyRuleDef {
                pattern: "text.echo".to_string(),
                action: ToolPolicyAction::Deny,
            }],
            ..ToolPolicyConfig::default()
        },
        ..chimera_cli::ChimeraConfig::default()
    };
    let probe = ProbeProvider::new();
    let provider = Arc::new(CanonicalEchoProbe(probe.clone()));
    let mut registry = ToolRegistry::new();
    registry
        .register(provider.clone())
        .expect("register canonical echo probe");
    let runtime = Arc::new(ToolRuntime::new(
        Arc::new(registry),
        tool_exec_policy(&config),
        Arc::new(BoundedToolScheduler::new(4, 4, 16, 4)),
        ToolRuntimeConfig::default(),
    ));
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("d1", "echo.echo", r#"{"x":1}"#)]),
        MockLlmClient::final_text("denied"),
    ]));
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "调用被拒工具",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("Deny 应作为工具结果回喂，而非终止循环");

    assert_eq!(outcome.text, "denied");
    assert!(probe.calls().is_empty(), "配置 Deny 后 provider 必须零调用");
}

/// `ToolDescriptor` → `ToolDecl`：只暴露三件事，schema 缺省有兜底
#[test]
fn tool_decls_maps_descriptor() {
    let mut without_schema = ToolDescriptor {
        name: "x.y".to_string(),
        provider: "x".to_string(),
        description: "desc".to_string(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 1,
        max_concurrency: 1,

        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        access: nexus_contracts::spec::tool_access::AccessSet::default(),
        input_schema: None,
    };
    without_schema.timeout_ms = 1;
    let decls = tool_decls(&[without_schema]);
    assert_eq!(decls.len(), 1);
    assert_eq!(&*decls[0].name, "x.y");
    assert_eq!(&*decls[0].description, "desc");
    assert_eq!(
        &*decls[0].parameters_schema,
        chimera_cli::llm::FALLBACK_OBJECT_SCHEMA,
        "缺 schema 必须走兜底而不是空字符串"
    );
    // WHY 断言里没有 timeout/max_concurrency：执行属性不得进 prompt(占 token 且像可协商参数)
    let json = serde_json::to_string(&decls).expect("decl serializable");
    assert!(!json.contains("timeout"), "执行属性不得泄漏: {json}");
    assert!(
        !json.contains("max_concurrency"),
        "执行属性不得泄漏: {json}"
    );
}

/// mock 必须记录每一轮请求体（否则"回填是否发生"无法证明）
#[tokio::test]
async fn mock_client_records_requests() {
    let client = MockLlmClient::new([MockLlmClient::final_text("ok")]);
    let request = chimera_cli::llm::mock::request_with("hi", vec![]);
    let response: AffinityResponse = client.complete(&request).await.expect("mock complete ok");
    assert_eq!(tool_calls_in(&response.blocks).len(), 0);
    assert_eq!(client.seen_count(), 1);
    assert_eq!(client.seen_requests()[0].messages.len(), 1);

    // 脚本耗尽必须报错(防止"模型还在要工具"被静默当成结束)
    let exhausted = client.complete(&request).await;
    assert!(matches!(
        exhausted,
        Err(LlmError::Protocol(message)) if message.contains("脚本已耗尽")
    ));
}

// ============================================================
// T7.3 —— 并行、上限与重复
// ============================================================

/// 8 个 ToolUse：批宽 8 ⇒ 峰值 ≤ 8 且确实并发（≥2）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loop_parallel_tool_calls_bounded() {
    let (runtime, provider) = runtime();
    let calls: Vec<(String, String, String)> = (0..8)
        .map(|i| {
            (
                format!("c{i}"),
                "probe.echo".to_string(),
                format!(r#"{{"i":{i}}}"#),
            )
        })
        .collect();
    let script = [
        MockLlmClient::tool_use(
            &calls
                .iter()
                .map(|(id, name, args)| (id.as_str(), name.as_str(), args.as_str()))
                .collect::<Vec<_>>(),
        ),
        MockLlmClient::final_text("8 done"),
    ];
    let client = Arc::new(MockLlmClient::new(script));
    let mut cfg = loop_config();
    cfg.max_parallel_tools = 8;
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), cfg);

    let outcome = chain
        .run(
            "并行",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");

    assert_eq!(outcome.tool_calls, 8);
    assert_eq!(provider.calls().len(), 8, "8 个调用必须全部派发");
    let peak = provider.peak();
    assert!(peak <= 8, "峰值在飞 {peak} 必须 ≤ max_parallel_tools=8");
    assert!(peak >= 2, "峰值 {peak} 说明根本没并行,批派发退化成串行");
}

/// 轮数耗尽 ⇒ `MaxTurns`（不是 Final，调用方据此知道"没谈完"）
#[tokio::test]
async fn loop_stops_at_max_turns() {
    let (runtime, provider) = runtime();
    let script: Vec<AffinityResponse> = (0..4)
        .map(|i| {
            // 每轮参数不同 ⇒ 只有"轮数"会上限,不会被重复检测抢先
            let args = format!(r#"{{"turn":{i}}}"#);
            MockLlmClient::tool_use(&[("c", "probe.echo", args.as_str())])
        })
        .collect();
    let client = Arc::new(MockLlmClient::new(script));
    let mut cfg = loop_config();
    cfg.max_turns = 2;
    cfg.max_repeat_tool_calls = 99; // 让"重复"不抢先,专测轮数
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), cfg);

    let outcome = chain
        .run(
            "一直要工具",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");
    assert_eq!(outcome.stop, chimera_cli::llm::LlmLoopStop::MaxTurns);
    assert_eq!(outcome.turns, 2);
}

/// 调用数上限 ⇒ `MaxToolCalls`，且**不执行**超出的那一批
#[tokio::test]
async fn loop_stops_at_max_tool_calls() {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("a", "probe.echo", "{}"), ("b", "probe.echo", "{}")]),
        MockLlmClient::tool_use(&[("c", "probe.echo", "{}")]),
        MockLlmClient::final_text("never"),
    ]));
    let mut cfg = loop_config();
    cfg.max_tool_calls = 2;
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), cfg);

    let outcome = chain
        .run(
            "两个就够",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");
    assert_eq!(outcome.stop, chimera_cli::llm::LlmLoopStop::MaxToolCalls);
    assert_eq!(outcome.tool_calls, 2, "第三次的批次必须整体不派发");
    assert_eq!(provider.calls().len(), 2);
}

/// 同 `(tool,args)` 重复超上限 ⇒ `MaxRepeatToolCalls`（模型打转的确定性信号）
#[tokio::test]
async fn loop_detects_repeated_tool_calls() {
    let (runtime, provider) = runtime();
    let same = || MockLlmClient::tool_use(&[("c", "probe.echo", r#"{"same":1}"#)]);
    let client = Arc::new(MockLlmClient::new([
        same(),
        same(),
        same(),
        MockLlmClient::final_text("never"),
    ]));
    let mut cfg = loop_config();
    cfg.max_repeat_tool_calls = 2;
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), cfg);

    let outcome = chain
        .run(
            "重复吧",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");
    assert_eq!(
        outcome.stop,
        chimera_cli::llm::LlmLoopStop::MaxRepeatToolCalls,
        "第 3 次同参调用必须掐断"
    );
    assert_eq!(outcome.tool_calls, 2);
}

/// Thinking 块必须原样回到下一轮请求（状态守恒）
#[tokio::test]
async fn loop_preserves_thinking_blocks() {
    let (runtime, provider) = runtime();
    let thinking = MockLlmClient::response(vec![
        ContentBlock::Thinking {
            thinking: "先查文件再决定".to_string().into_boxed_str(),
            signature: Some("sig-1".to_string().into_boxed_str()),
        },
        ContentBlock::ToolUse {
            id: "c1".to_string().into_boxed_str(),
            name: "probe.echo".to_string().into_boxed_str(),
            input_json: "{}".to_string().into_boxed_str(),
        },
    ]);
    let client = Arc::new(MockLlmClient::new([
        thinking,
        MockLlmClient::final_text("ok"),
    ]));
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), loop_config());

    chain
        .run(
            "想想再答",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");

    let seen = client.seen_requests();
    let preserved: Vec<&ContentBlock> = seen[1]
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .flat_map(|m| m.blocks.iter())
        .filter(|block| matches!(block, ContentBlock::Thinking { .. }))
        .collect();
    assert_eq!(preserved.len(), 1, "Thinking 块必须逐字回传");
    match preserved[0] {
        ContentBlock::Thinking {
            thinking,
            signature,
        } => {
            assert_eq!(&**thinking, "先查文件再决定");
            assert_eq!(signature.as_ref().map(|s| &**s), Some("sig-1"));
        }
        _ => unreachable!("filtered to Thinking"),
    }
}

/// 未知工具：不炸循环，把错误当结果喂回模型
#[tokio::test]
async fn loop_unknown_tool_feeds_error_to_model() {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("c1", "no.such.tool", "{}")]),
        MockLlmClient::final_text("recovered"),
    ]));
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "调个不存在的",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("未知工具不得打断循环");
    assert_eq!(outcome.text, "recovered");
    assert_eq!(
        provider.calls(),
        Vec::<String>::new(),
        "未知工具不可能被执行"
    );

    let results = fed_results(&client.seen_requests()[1]);
    assert_eq!(results.len(), 1);
    assert!(results[0].2, "未知工具必须以 is_error 回填");
}

// ============================================================
// T7.4 —— 审批
// ============================================================

/// 只读工具在默认档下自动放行
#[tokio::test]
async fn loop_readonly_tools_auto_approved() {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("c1", "probe.echo", "{}")]),
        MockLlmClient::final_text("done"),
    ]));
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "读一下",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");
    assert_eq!(provider.calls(), vec!["probe.echo".to_string()]);
    assert_eq!(outcome.denied_tool_calls, 0);
}

/// 写工具未获批 ⇒ **不执行**并回填 ask_required
#[tokio::test]
async fn loop_denied_write_is_not_executed() {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("w1", "probe.write", r#"{"path":"x"}"#)]),
        MockLlmClient::final_text("told me"),
    ]));
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "写个文件",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("被拒不等于失败");
    assert_eq!(
        provider.calls(),
        Vec::<String>::new(),
        "未获批的写调用绝不能进 provider"
    );
    assert_eq!(outcome.denied_tool_calls, 1);
    assert_eq!(outcome.tool_calls, 1, "派发计数仍要如实记录");

    let results = fed_results(&client.seen_requests()[1]);
    assert_eq!(
        results,
        vec![("w1".to_string(), ASK_REQUIRED_MARKER.to_string(), true)]
    );
}

/// 审批口径来自工具表(而非 provider 自觉):同一 provider 内读写并存时按声明分档
#[tokio::test]
async fn loop_requires_approval_for_write_tools() {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("r1", "probe.echo", "{}"), ("w1", "probe.write", "{}")]),
        MockLlmClient::final_text("mixed"),
    ]));
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "一读一写",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");
    assert_eq!(
        provider.calls(),
        vec!["probe.echo".to_string()],
        "同批里只读执行、写不执行"
    );
    assert_eq!(outcome.denied_tool_calls, 1);
}

// ============================================================
// 第三波 B3 —— 弹窗档与 DenyWrites 的等价性 / R3 per-invocation
// ============================================================

/// 一轮「一读两写」的四条可对照口径（全部现取自同一趟执行，不事后重算）
#[derive(Debug, PartialEq, Eq)]
struct RunObs {
    /// provider 侧真实调用序（顺序即派发序，能同时抓「多执行」和「换顺序」）
    calls: Vec<String>,
    tool_calls: usize,
    denied: usize,
    /// 第二轮请求里被回填的 (call_id, content, is_error)，有序
    fed: Vec<(String, String, bool)>,
}

/// 用给定审批档跑一次「一读两写」。
///
/// 每次调用都新建 runtime/provider/client —— 两侧若共用计数面，等价性断言就成了
/// 自我印证（第一侧的调用会混进第二侧的 `calls`）。
async fn run_one_read_two_write(ask: &dyn ToolApproval) -> RunObs {
    let (runtime, provider) = runtime();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[
            ("r1", "probe.echo", "{}"),
            ("w1", "probe.write", r#"{"path":"a"}"#),
            ("w2", "probe.write", r#"{"path":"b"}"#),
        ]),
        MockLlmClient::final_text("收敛"),
    ]));
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), loop_config());

    let outcome = chain
        .run(
            "一读两写",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            ask,
        )
        .await
        .expect("被拒不等于失败");
    RunObs {
        calls: provider.calls(),
        tool_calls: outcome.tool_calls,
        denied: outcome.denied_tool_calls,
        fed: fed_results(&client.seen_requests()[1]),
    }
}

/// 起一个「按表应答」的弹窗接收端：`verdicts` 未列出的 call_id 一律答 No。
///
/// 返回闸门与任务句柄；任务在闸门的全部克隆 drop 后退出，并把**它实际被问到的
/// call_id 序列**作为返回值交出 —— 这条序列就是「审批粒度」的直接证据，
/// 不必再去读循环内部实现。
fn popup_verdicts(
    verdicts: &[(&'static str, bool)],
) -> (ApprovalGate, tokio::task::JoinHandle<Vec<String>>) {
    // 显式 `::<ApprovalTicket>`：`unbounded_channel` 的 `T` 只靠函数返回类型反推，
    // 在 `let` 点尚未定型（rustc 会就地报 E0282 而非回溯别名）。
    let (gate, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalTicket>();
    let verdicts = verdicts.to_vec();
    let task = tokio::spawn(async move {
        let mut asked = Vec::new();
        while let Some((request, reply)) = rx.recv().await {
            let allowed = verdicts
                .iter()
                .find(|(id, _)| *id == request.call_id.as_str())
                .is_some_and(|(_, verdict)| *verdict);
            asked.push(request.call_id);
            let _ = reply.send(allowed);
        }
        asked
    });
    (gate, task)
}

/// 计划 B3 硬判据：`gate=None`（`DenyWrites`）与「每条都弹窗、人人答 No」
/// （`TuiApproval`）必须逐位等价。
///
/// WHY 这是 `gate=None` 回落路径的反向证明：编排器里 `None ⇒ DenyWrites`、
/// `Some ⇒ TuiApproval`。若「全拒的弹窗」与「不弹的直拒」在这四条口径上不等，
/// 说明接了 TUI 的进程多做（或少做）了某件本不该做的事 —— 那正是本批唯一的
/// 行为改点破裂的位置，不是测试写松了。
#[tokio::test]
async fn popup_answered_no_is_identical_to_deny_writes() {
    let without = run_one_read_two_write(&DenyWrites).await;

    let (gate, answered) = popup_verdicts(&[]);
    let asker = TuiApproval::new(gate.clone());
    let with = run_one_read_two_write(&asker).await;
    // 先交出全部克隆，接收端才会退出；否则 await 会永久等待
    drop(gate);
    drop(asker);
    let asked = answered.await.expect("接收端不 panic");

    assert_eq!(
        asked,
        vec!["w1".to_string(), "w2".to_string()],
        "弹窗只该问写工具，且两条各问一次"
    );
    assert_eq!(
        with, without,
        "闸门档全拒时必须与不接闸门的现状逐位相同（不多放行、不改回填序）"
    );
}

/// 拒绝项 R3（ADR-232 D6）：一次 Yes 不得为后续写调用背书。
///
/// 这条同时是本仓第一例「获批写调用真的穿过循环进 provider」的测试 ——
/// 此前审批面只测过拒绝侧，执行侧的 `approved=true` 通路无人走过。
#[tokio::test]
async fn one_yes_does_not_endorse_later_writes() {
    let (gate, answered) = popup_verdicts(&[("w1", true)]);
    let asker = TuiApproval::new(gate.clone());
    let obs = run_one_read_two_write(&asker).await;
    drop(gate);
    drop(asker);
    let asked = answered.await.expect("接收端不 panic");

    assert_eq!(
        asked,
        vec!["w1".to_string(), "w2".to_string()],
        "同批两条写必须各问一次；只问一条即为批量背书（R3）"
    );
    assert_eq!(
        obs.calls,
        vec!["probe.echo".to_string(), "probe.write".to_string()],
        "获批的写执行、未获批的写绝不进 provider"
    );
    assert_eq!(obs.tool_calls, 3, "三条都算派发");
    assert_eq!(obs.denied, 1, "只有 w2 记拒");
    assert_eq!(obs.fed.len(), 3, "三条都要有回执，一条都不能静默丢");
    assert_eq!(obs.fed[1].0, "w1");
    assert!(!obs.fed[1].2, "获批执行的调用不得以 is_error 回填");
    assert_eq!(
        obs.fed[2],
        ("w2".to_string(), ASK_REQUIRED_MARKER.to_string(), true),
        "未获批的 w2 按 ask_required 回填，且位置仍在 w1 之后"
    );
}

// ============================================================
// 第四波 S2 —— 问人与执行解耦（只读不得等人类回答）
// ============================================================

/// 病形（`ADR-233` 追加节九 D1）：`dispatch` 的审批循环**全部走完**才开始派发，
/// 于是一条待答的写调用会把同批三条只读调用一起按住，人的思考时长被计入批启动延迟。
///
/// 判据形状＝在**票据到手、尚未回答**的窗口内观察 provider 侧是否已留下只读调用记录。
/// 旧结构下该集合恒空（执行段还没开始）⇒ 轮询到时限后红。
#[tokio::test]
async fn readonly_calls_run_while_write_is_still_awaiting_human() {
    let (runtime, provider) = runtime();
    let observed = provider.clone(); // ProbeProvider 的计数器是 Arc 共享，clone 即可旁观
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[
            ("r1", "probe.echo", "{}"),
            ("w1", "probe.write", r#"{"path":"a"}"#),
            ("r2", "probe.echo", r#"{"i":2}"#),
            ("r3", "probe.echo", r#"{"i":3}"#),
        ]),
        MockLlmClient::final_text("收敛"),
    ]));
    let descriptors = provider.descriptors();
    let (gate, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalTicket>();
    let asker = TuiApproval::new(gate.clone());

    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());
    let run = tokio::spawn(async move {
        chain
            .run(
                "三读一写",
                &descriptors,
                &SideEffectIndex::empty(),
                &CancellationToken::new(),
                &asker,
            )
            .await
    });

    let (request, reply) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("写调用应在超时内发票")
        .expect("通道未断");
    assert_eq!(request.call_id, "w1", "本批唯一的写调用");

    // 票据与回执都在手上、**尚未 send** ⇒ 此刻仍是"等人回答"的窗口。
    let mut seen_while_waiting: Vec<String> = Vec::new();
    for _ in 0..20 {
        seen_while_waiting = observed.calls();
        if !seen_while_waiting.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        seen_while_waiting.iter().any(|c| c == "probe.echo"),
        "写调用 w1 的票据已到手但未回答，400ms 内 provider 只收到 {:?} ⇒ \
         只读调用仍被'先问完再执行'的结构按住（本批的三条 probe.echo 一条也没开始）",
        seen_while_waiting
    );

    drop(request);
    reply.send(false).expect("回执通道应仍在");
    let outcome = run.await.expect("任务不 panic").expect("循环应正常收敛");
    assert_eq!(outcome.denied_tool_calls, 1, "w1 答 No ⇒ 记一次拒");
    assert_eq!(outcome.tool_calls, 4, "四条都算派发");
    assert_eq!(
        observed
            .calls()
            .iter()
            .filter(|c| c.as_str() == "probe.write")
            .count(),
        0,
        "被拒的写调用绝不能进 provider"
    );
}

/// 窗口形状判据（用户裁决：同时在问的弹窗 ≤8）。**两端都要钉住。**
///
/// 下界 `≥2` 才是有牙的那一半：旧结构串行问人 ⇒ 峰值恒 1；把窗口整个删掉 ⇒ 峰值=批长。
/// 只断"≤8"是恒不了一条反例的弱断言，故与上界同时断。
#[tokio::test]
async fn ask_window_bounds_outstanding_popups_on_both_sides() {
    const N_WRITE: usize = 20;
    let (runtime, provider) = runtime();
    // 参数逐条不同 + 抬高重复阈值：否则先撞 `max_repeat_tool_calls` 的重复检测，
    // 测到的会是"循环提前收敛"，不是问人窗口。
    let calls: Vec<(String, String, String)> = (0..N_WRITE)
        .map(|i| {
            (
                format!("w{i}"),
                "probe.write".to_string(),
                format!(r#"{{"path":"p{i}"}}"#),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.0.as_str(), c.1.as_str(), c.2.as_str()))
        .collect();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&refs),
        MockLlmClient::final_text("收敛"),
    ]));
    let descriptors = provider.descriptors();
    let (gate, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalTicket>();

    let tally = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (t, p) = (Arc::clone(&tally), Arc::clone(&peak));

    // 应答端：**攒票不放**，直到静默期才整批答 No。
    //
    // WHY 必须攒：若"收到就答"，收票与计票在同一个顺序循环里 —— 答完上一条才收下一条，
    // 在问数永远是 1，这条"峰值"断言结构上不可能 >1（自证空转的假断言，ADR-234 A2 禁止的形状）。
    // 攒住不回 ⇒ 在问数只能由 ask 窗口的额度决定，实测峰值才真的是窗口宽度。
    let responder = tokio::spawn(async move {
        let mut asked = 0usize;
        let mut held: Vec<ApprovalTicket> = Vec::new();
        loop {
            tokio::select! {
                biased;
                maybe = rx.recv() => match maybe {
                    Some(ticket) => {
                        let now = t.fetch_add(1, Ordering::SeqCst) + 1;
                        p.fetch_max(now, Ordering::SeqCst);
                        asked += 1;
                        held.push(ticket);
                    }
                    None => break,
                },
                // 静默 ⇒ 在问的就是窗口能容纳的全部，先归零计数再放行
                // （顺序反了会把"上一批未清"与"下一批新到"叠成 2×窗口，误判成不限流）
                _ = tokio::time::sleep(Duration::from_millis(60)) => {
                    let batch: Vec<ApprovalTicket> = std::mem::take(&mut held);
                    t.fetch_sub(batch.len(), Ordering::SeqCst);
                    for (_request, reply) in batch {
                        let _ = reply.send(false);
                    }
                }
            }
        }
        for (_request, reply) in held {
            let _ = reply.send(false);
        }
        asked
    });

    let asker = TuiApproval::new(gate.clone());
    let mut cfg = loop_config();
    cfg.max_repeat_tool_calls = 99;
    cfg.max_tool_calls = 99;
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), cfg);
    let outcome = chain
        .run(
            "二十条写",
            &descriptors,
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &asker,
        )
        .await
        .expect("全拒也应正常收敛");

    // 交出全部发送端克隆，应答端才会退出
    drop(gate);
    drop(asker);
    let asked = responder.await.expect("应答端不 panic");

    let observed_peak = peak.load(Ordering::SeqCst);
    assert_eq!(asked, N_WRITE, "每条写各问一次（R3：不得复用答处）");
    assert_eq!(outcome.tool_calls, N_WRITE);
    assert_eq!(outcome.denied_tool_calls, N_WRITE, "全部答 No ⇒ 全部记拒");
    assert!(
        (2..=8).contains(&observed_peak),
        "在问峰值应落在 2..=8（窗口生效且未退化成串行或不限流），实测 {observed_peak}"
    );
}

// ============================================================
// S3 —— 有界在飞窗口：延后 ≠ 拒绝
// ============================================================

/// 300 条只读调用、执行窗口 8 ⇒ **一条都不许变成 `Overloaded`**。
///
/// WHY 这条判据存在：L7 调度器在 `waiters > max_waiters` 时直接回
/// `Err(ToolError::Overloaded)`（延后被当成拒绝）。若派发侧没有有界窗口、
/// 把整批一次交出，就会击穿它 —— 那是削减（结果凭空变错误），不是并行。
/// 窗口 8 ⇒ 同时排队者 ≤8，远低于 256，本条即把这条边界钉成断言。
///
/// WHY 用 cfg 字段而不是环境变量：`CHIMERA_LLM_MAX_TOOL_CALLS` 只在
/// `LlmToolLoopConfig::from_env()` 里解析一次，解析正确性与派发形状无关
/// （该 env 键目前无测试覆盖，属另一条腿，登记在波次报告的缺口清单里）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_of_300_readonly_yields_zero_overloaded() {
    const N: usize = 300;
    let (runtime, provider) = runtime();
    // 参数逐条不同：否则先撞 max_repeat_tool_calls 的重复检测，测不到派发
    let calls: Vec<(String, String, String)> = (0..N)
        .map(|i| {
            (
                format!("c{i}"),
                "probe.echo".to_string(),
                format!(r#"{{"i":{i}}}"#),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.0.as_str(), c.1.as_str(), c.2.as_str()))
        .collect();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&refs),
        MockLlmClient::final_text("300 done"),
    ]));
    let mut cfg = loop_config();
    cfg.max_tool_calls = N;
    cfg.max_repeat_tool_calls = N;
    cfg.max_parallel_tools = 8;
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), cfg);

    let outcome = chain
        .run(
            "三百条只读",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("300 条只读应正常收敛");

    assert_eq!(outcome.tool_calls, N, "派发了多少条就要记多少条");
    let fed = fed_results(client.seen_requests().last().expect("第二轮请求存在"));
    assert_eq!(
        fed.len(),
        N,
        "每条调用都必须有回执交回模型，一条不许凭空消失"
    );
    assert_eq!(
        fed.iter()
            .filter(|(_, _content, is_error)| *is_error)
            .count(),
        0,
        "任何 is_error 都说明有调用没被执行 —— 超界即削减。样例：{:?}",
        fed.iter()
            .filter(|(_, _, e)| *e)
            .take(3)
            .collect::<Vec<_>>()
    );
    // 回执的 id 集合必须与派发集合相同（不只是数量相同 —— 防"张冠李戴"式补齐）
    let mut ids: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
    let mut fed_ids: Vec<&str> = fed.iter().map(|r| r.0.as_str()).collect();
    ids.sort_unstable();
    fed_ids.sort_unstable();
    assert_eq!(ids, fed_ids, "回执 id 集合应与派发 id 集合逐一咬合");
}

/// 窗口 2、批 8 ⇒ 在飞峰值**恰等于 2**，且确有两调用的执行区间重叠。
///
/// 两端各钉一件事：
/// - `>2` ⇒ 窗口没生效（派发侧不再限流，全压给 L7）；
/// - `==1` ⇒ 窗口退化成串行屏障（chunk 屏障的另一种写法，等于没并行）。
///
/// WHY 判据取 provider 侧的在飞计数而不是墙钟：本仓 `runtime()` 的车道与
/// provider 额度都是 16，所以"≤2"只可能来自派发窗口 —— 归因是干净的。
/// WHY 还要区间重叠：在飞峰值是一个标量高水位，重叠判据把它翻译成
/// "确实存在两条同时在执行"这一形状事实。**禁止**用"总墙钟 < 串行长和"
/// 当判据 —— 那是 flaky 计时断言，不是形状断言。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatch_window_bounds_inflight_without_barrier() {
    const N: usize = 8;
    const WINDOW: usize = 2;
    let (runtime, provider) = runtime();
    let calls: Vec<(String, String, String)> = (0..N)
        .map(|i| {
            (
                format!("h{i}"),
                "probe.hold".to_string(),
                format!(r#"{{"i":{i}}}"#),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.0.as_str(), c.1.as_str(), c.2.as_str()))
        .collect();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&refs),
        MockLlmClient::final_text("hold done"),
    ]));
    let mut cfg = loop_config();
    cfg.max_tool_calls = N;
    cfg.max_repeat_tool_calls = N;
    cfg.max_parallel_tools = WINDOW;
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), cfg);

    let outcome = chain
        .run(
            "八条慢只读",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("八条只读应正常收敛");

    assert_eq!(outcome.tool_calls, N);
    assert_eq!(
        provider.peak(),
        WINDOW,
        "在飞峰值必须恰等于窗口宽度 {WINDOW}（>{WINDOW} 说明窗口未生效，==1 说明退化成串行屏障）"
    );

    // 区间重叠：进入/离开各取一个单调 tick，不读墙钟
    let intervals = provider.intervals();
    assert_eq!(intervals.len(), N, "每条调用各记录一段执行区间");
    let overlapped = intervals.iter().any(|(a, s1, f1)| {
        intervals
            .iter()
            .any(|(b, s2, f2)| a != b && *s1 < *f2 && *s2 < *f1)
    });
    assert!(
        overlapped,
        "必须存在两条调用的执行区间互相重叠（否则窗口只是排队，不是并行）"
    );

    let fed = fed_results(client.seen_requests().last().expect("第二轮请求存在"));
    assert_eq!(fed.len(), N, "限流只延后，不丢弃");
    assert_eq!(
        fed.iter().filter(|(_, _, is_error)| *is_error).count(),
        0,
        "窗口内不得出现 Overloaded/Timeout 之类的错误回执"
    );
}

/// 并发完成下，第 k 条调用的结果必须落在第 k 个槽位（按 `call_id` 归位，不是按到达序）。
///
/// WHY 这条判据补在这里：本仓从未存在计划里点名的 `dispatch_order_is_preserved`
/// target（全库 0 命中，属幽灵名），而 LLM 侧的归位逻辑此前只有源码结构锚点
/// `attribution_behavior_is_not_debug_only` 守 —— 锚点证的是"没用 debug_assert"，
/// 不证"归位真的按 call_id"。行为面此前无人认领，这里补上。
///
/// provider 的返回值里带自己的 `args_json`，于是"结果内容与调用参数逐条咬合"
/// 是一个不依赖完成顺序的确定性判据：完成顺序被调度器打乱时它才真正有牙，
/// 完成顺序恰好同序时它也不会 flaky。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn results_are_attributed_by_call_id_under_concurrent_completion() {
    const N: usize = 8;
    let (runtime, provider) = runtime();
    let calls: Vec<(String, String, String)> = (0..N)
        .map(|i| {
            (
                format!("a{i}"),
                "probe.hold".to_string(),
                format!(r#"{{"seq":{i}}}"#),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.0.as_str(), c.1.as_str(), c.2.as_str()))
        .collect();
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&refs),
        MockLlmClient::final_text("attributed"),
    ]));
    let mut cfg = loop_config();
    cfg.max_tool_calls = N;
    cfg.max_repeat_tool_calls = N;
    // 全批同时在飞：完成顺序由调度器与计时器决定，正是归位逻辑的压力条件
    cfg.max_parallel_tools = N;
    let chain = LlmToolLoop::new(client.clone(), runtime, EventBus::new(), cfg);

    chain
        .run(
            "八条并发完成",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("八条只读应正常收敛");

    let fed = fed_results(client.seen_requests().last().expect("第二轮请求存在"));
    assert_eq!(fed.len(), N, "八条各一份回执");
    for (i, (call_id, content, is_error)) in fed.iter().enumerate() {
        // 请求里的历史顺序 = 槽位顺序（第二轮请求只带一份 Tool 消息）
        let expect = format!(r#"probe.hold:{{"seq":{i}}}"#);
        assert_eq!(
            (call_id.as_str(), content.as_str()),
            (format!("a{i}").as_str(), expect.as_str()),
            "第 {i} 槽位应是自己那条调用的结果（键是 call_id，不是到达序）；\
             出现张冠李戴说明归位退化成逐位 zip"
        );
        assert!(!is_error, "第 {i} 条不应是错误回执：{content}");
        assert!(
            !content.contains(ASK_REQUIRED_MARKER) && !content.contains("attribution_mismatch"),
            "第 {i} 条不得落在任何缺位/拒收标记上：{content}"
        );
    }
}

// ============================================================
// T7.5 —— 预算与取消
// ============================================================

/// token 预算耗尽 ⇒ 发布既有 `BudgetExceeded` 并 `stop=Budget`
#[tokio::test]
async fn loop_budget_exceeded_publishes_event() {
    let (runtime, provider) = runtime();
    // 每轮 usage 固定 10+5=15；上限 20 ⇒ 第 2 轮判超
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("c1", "probe.echo", "{}")]),
        MockLlmClient::tool_use(&[("c2", "probe.echo", r#"{"i":2}"#)]),
    ]));
    let bus = EventBus::new();
    // §4.4 红线 3:先 subscribe 再驱动会产生事件的路径
    let mut rx = bus.subscribe();
    let mut cfg = loop_config();
    cfg.max_total_tokens = 20;
    cfg.max_repeat_tool_calls = 99;
    let chain = LlmToolLoop::new(client, runtime, bus.clone(), cfg);

    let outcome = chain
        .run(
            "烧预算",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &CancellationToken::new(),
            &DenyWrites,
        )
        .await
        .expect("loop ok");
    assert_eq!(outcome.stop, chimera_cli::llm::LlmLoopStop::Budget);
    assert_eq!(outcome.turns, 2, "第二轮请求后判超");

    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("预算事件必须送达")
        .expect("recv ok");
    match event {
        NexusEvent::BudgetExceeded {
            budget_type,
            current,
            limit,
            ..
        } => {
            assert_eq!(budget_type, "llm_total_tokens");
            assert_eq!(limit, 20);
            assert!(current > 20, "current={current} 必须已越限");
        }
        other => panic!("期望 BudgetExceeded,实际 {other:?}"),
    }
}

/// 在飞补全期间取消 ⇒ `Cancelled{turns, tool_calls}`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loop_cancels_mid_flight() {
    struct Hanging;
    #[async_trait]
    impl LlmClient for Hanging {
        fn provider_id(&self) -> &str {
            "hanging"
        }
        async fn complete(
            &self,
            _request: &nexus_contracts::affinity::AffinityRequest,
        ) -> Result<AffinityResponse, LlmError> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Err(LlmError::Protocol("不该到这里".to_string()))
        }
    }

    let (runtime, provider) = runtime();
    let chain = LlmToolLoop::new(Arc::new(Hanging), runtime, EventBus::new(), loop_config());
    let cancel = CancellationToken::new();
    let firer = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        firer.cancel();
    });

    let started = std::time::Instant::now();
    let result = chain
        .run(
            "永远等下去",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &cancel,
            &DenyWrites,
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_millis(2_000),
        "取消必须立刻打断,不得等 30s"
    );
    let err = result.expect_err("取消必须报错而非假装成功");
    assert!(err.is_cancelled(), "实际: {err}");
}

/// 在飞工具取消 ⇒ 先取消 provider child token、drain invoke、等待 cleanup，
/// 再返回携带守恒批回执的取消错误。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loop_cancel_drains_inflight_tools_and_waits_for_cleanup() {
    struct DroppedOnExit(Arc<AtomicBool>);

    impl Drop for DroppedOnExit {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct CleanupProbe {
        started: Arc<Notify>,
        dropped: Arc<AtomicBool>,
        cleanup_completed: Arc<AtomicBool>,
    }

    #[async_trait]
    impl ToolProvider for CleanupProbe {
        fn provider_id(&self) -> &str {
            "cleanup-probe"
        }

        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![ToolDescriptor {
                name: "probe.cleanup".to_string(),
                provider: self.provider_id().to_string(),
                description: "cancellation cleanup probe".to_string(),
                side_effect: SideEffectDecl::ReadOnly,
                timeout_ms: 30_000,
                max_concurrency: 1,
                max_rps: 0,
                max_burst: 0,
                tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
                access: nexus_contracts::spec::tool_access::AccessSet::default(),
                input_schema: None,
            }]
        }

        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            let _drop_probe = DroppedOnExit(Arc::clone(&self.dropped));
            self.started.notify_one();
            std::future::pending::<()>().await;
            Ok("unreachable".to_string())
        }

        async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
            assert!(
                self.dropped.load(Ordering::SeqCst),
                "cleanup 前必须先 drain/abort provider future"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
            self.cleanup_completed.store(true, Ordering::SeqCst);
            CleanupState::Completed
        }
    }

    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let cleanup_completed = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(CleanupProbe {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
        cleanup_completed: Arc::clone(&cleanup_completed),
    });
    let mut registry = ToolRegistry::new();
    registry
        .register(provider.clone())
        .expect("register cleanup probe");
    let runtime = Arc::new(ToolRuntime::new(
        Arc::new(registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        Arc::new(BoundedToolScheduler::new(4, 4, 16, 4)),
        ToolRuntimeConfig::default(),
    ));
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("s1", "probe.cleanup", "{}")]),
        MockLlmClient::final_text("never"),
    ]));
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            started.notified().await;
            cancel.cancel();
        })
    };

    let started_at = std::time::Instant::now();
    let result = chain
        .run(
            "慢工具",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &cancel,
            &DenyWrites,
        )
        .await;
    canceller.await.expect("canceller task");

    let err = result.expect_err("在飞工具取消必须报错");
    assert!(err.is_cancelled(), "实际: {err}");
    let report = match err {
        LlmLoopError::Cancelled {
            report: Some(report),
            ..
        } => report,
        other => panic!("工具批取消必须携带 drain 后的守恒报告，实际: {other:?}"),
    };
    assert!(report.is_conserved(1), "取消报告必须四段守恒: {report:?}");
    assert_eq!(report.truncated, Some(TruncationCause::Cancelled));
    assert!(
        cleanup_completed.load(Ordering::SeqCst),
        "外层取消返回前 cleanup 必须已完成，不能丢弃 runtime.invoke future"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "provider future 必须已 drain"
    );
    assert!(
        started_at.elapsed() < Duration::from_millis(2_000),
        "取消不应等待 provider 原定时长，实测 {:?}",
        started_at.elapsed()
    );
}

/// cleanup 超时也必须由 runtime 的绝对 deadline 兜底，循环不能提前丢弃 invoke future。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loop_cancel_waits_for_bounded_runtime_cleanup_deadline() {
    struct DroppedOnExit(Arc<AtomicBool>);

    impl Drop for DroppedOnExit {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct HangingCleanupProbe {
        started: Arc<Notify>,
        dropped: Arc<AtomicBool>,
        cleanup_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ToolProvider for HangingCleanupProbe {
        fn provider_id(&self) -> &str {
            "hanging-cleanup-probe"
        }

        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![ToolDescriptor {
                name: "probe.cleanup".to_string(),
                provider: self.provider_id().to_string(),
                description: "bounded cleanup probe".to_string(),
                side_effect: SideEffectDecl::ReadOnly,
                timeout_ms: 30_000,
                max_concurrency: 1,

                max_rps: 0,
                max_burst: 0,
                tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
                access: nexus_contracts::spec::tool_access::AccessSet::default(),
                input_schema: None,
            }]
        }

        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            let _drop_probe = DroppedOnExit(Arc::clone(&self.dropped));
            self.started.notify_one();
            std::future::pending::<()>().await;
            Ok("unreachable".to_string())
        }

        async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
            self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<CleanupState>().await
        }
    }

    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(HangingCleanupProbe {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
        cleanup_calls: Arc::clone(&cleanup_calls),
    });
    let mut registry = ToolRegistry::new();
    registry
        .register(provider.clone())
        .expect("register hanging cleanup probe");
    let runtime = Arc::new(ToolRuntime::new(
        Arc::new(registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        Arc::new(BoundedToolScheduler::new(4, 4, 16, 4)),
        ToolRuntimeConfig {
            cleanup_timeout_ms: 25,
            ..ToolRuntimeConfig::default()
        },
    ));
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("s1", "probe.cleanup", "{}")]),
        MockLlmClient::final_text("never"),
    ]));
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), loop_config());
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            started.notified().await;
            cancel.cancel();
        })
    };

    let started_at = std::time::Instant::now();
    let error = chain
        .run(
            "慢清理",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &cancel,
            &DenyWrites,
        )
        .await
        .expect_err("取消必须报错");
    canceller.await.expect("canceller task");

    assert!(error.is_cancelled());
    let LlmLoopError::Cancelled {
        report: Some(report),
        ..
    } = error
    else {
        panic!("必须返回 cleanup deadline 后的守恒报告");
    };
    assert!(report.is_conserved(1));
    assert_eq!(report.segment_counts(), (0, 1, 0, 0));
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(cleanup_calls.load(Ordering::SeqCst), 1);
    assert!(
        started_at.elapsed() < Duration::from_secs(2),
        "有界 cleanup 不能挂住 LLM loop，实测 {:?}",
        started_at.elapsed()
    );
}

/// LLM 自身的取消 drain deadline 必须先于 runtime cleanup deadline 到期：
/// 超时后丢弃尚无终态的 invoke future，但仍返回逐条守恒、显式截断的批回执。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loop_cancel_drain_timeout_drops_cleanup_and_returns_conserved_report() {
    struct DroppedOnExit(Arc<AtomicBool>);

    impl Drop for DroppedOnExit {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct HangingCleanupProbe {
        invoked: Arc<Notify>,
        provider_dropped: Arc<AtomicBool>,
        cleanup_dropped: Arc<AtomicBool>,
        cleanup_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ToolProvider for HangingCleanupProbe {
        fn provider_id(&self) -> &str {
            "llm-drain-probe"
        }

        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![ToolDescriptor {
                name: "probe.cleanup".to_string(),
                provider: self.provider_id().to_string(),
                description: "LLM drain timeout probe".to_string(),
                side_effect: SideEffectDecl::ReadOnly,
                timeout_ms: 30_000,
                max_concurrency: 1,
                max_rps: 0,
                max_burst: 0,
                tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
                access: nexus_contracts::spec::tool_access::AccessSet::default(),
                input_schema: None,
            }]
        }

        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            let _probe = DroppedOnExit(Arc::clone(&self.provider_dropped));
            self.invoked.notify_one();
            std::future::pending::<()>().await;
            Ok("unreachable".to_string())
        }

        async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
            let _probe = DroppedOnExit(Arc::clone(&self.cleanup_dropped));
            self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<CleanupState>().await
        }
    }

    let invoked = Arc::new(Notify::new());
    let provider_dropped = Arc::new(AtomicBool::new(false));
    let cleanup_dropped = Arc::new(AtomicBool::new(false));
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(HangingCleanupProbe {
        invoked: Arc::clone(&invoked),
        provider_dropped: Arc::clone(&provider_dropped),
        cleanup_dropped: Arc::clone(&cleanup_dropped),
        cleanup_calls: Arc::clone(&cleanup_calls),
    });
    let mut registry = ToolRegistry::new();
    registry
        .register(provider.clone())
        .expect("register LLM drain probe");
    let runtime = Arc::new(ToolRuntime::new(
        Arc::new(registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        Arc::new(BoundedToolScheduler::new(4, 4, 16, 4)),
        ToolRuntimeConfig {
            cleanup_timeout_ms: 1_000,
            ..ToolRuntimeConfig::default()
        },
    ));
    let client = Arc::new(MockLlmClient::new([
        MockLlmClient::tool_use(&[("s1", "probe.cleanup", "{}")]),
        MockLlmClient::final_text("never"),
    ]));
    let mut cfg = loop_config();
    cfg.cancel_drain_timeout_ms = 40;
    let chain = LlmToolLoop::new(client, runtime, EventBus::new(), cfg);
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            invoked.notified().await;
            cancel.cancel();
        })
    };

    let started_at = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        chain.run(
            "慢清理",
            &provider.descriptors(),
            &SideEffectIndex::empty(),
            &cancel,
            &DenyWrites,
        ),
    )
    .await
    .expect("LLM cancel_and_drain 必须由自身 deadline 返回")
    .expect_err("在飞工具取消必须报错");
    canceller.await.expect("canceller task");

    assert!(result.is_cancelled(), "实际: {result}");
    let LlmLoopError::Cancelled {
        report: Some(report),
        ..
    } = result
    else {
        panic!("LLM drain 超时后仍必须携带守恒报告");
    };
    assert!(report.is_conserved(1), "取消报告必须四段守恒: {report:?}");
    assert_eq!(report.segment_counts(), (0, 0, 0, 1));
    assert_eq!(report.truncated, Some(TruncationCause::Cancelled));
    assert_eq!(cleanup_calls.load(Ordering::SeqCst), 1);
    assert!(provider_dropped.load(Ordering::SeqCst));
    assert!(
        cleanup_dropped.load(Ordering::SeqCst),
        "LLM drain 超时必须丢弃 cleanup future，不能 detach 成无界后台任务"
    );
    assert!(
        started_at.elapsed() < Duration::from_millis(300),
        "不能等待 runtime 的 1s cleanup deadline，实测 {:?}",
        started_at.elapsed()
    );
}

// ============================================================
// T7.6 —— McaLlmClient 装配（仅 `--features mca` 下编译;只装配,不发网络）
// ============================================================

/// 默认配置里有 provider ⇒ 客户端可装配（不发起任何 HTTP）
#[cfg(feature = "mca")]
#[test]
fn mca_client_assembles_from_config() {
    use chimera_cli::config::ChimeraConfig;
    use chimera_cli::llm::mca_client::McaLlmClient;

    let config = ChimeraConfig::default();
    assert!(
        !config.model_router.providers.is_empty(),
        "前置:默认配置应含 provider(否则本用例证明不了装配路径)"
    );
    let client = McaLlmClient::from_config(&config).expect("默认配置应可装配");
    let label = client.provider_id();
    assert!(label.starts_with("mca:"), "标签应标明来源通道,实际 {label}");
}

/// 无 provider ⇒ `ProviderUnavailable`（CLI 映射为退出码 1 的配置错误）
#[cfg(feature = "mca")]
#[test]
fn mca_client_missing_provider_is_unavailable() {
    use chimera_cli::config::ChimeraConfig;
    use chimera_cli::llm::client::LlmError;
    use chimera_cli::llm::mca_client::McaLlmClient;

    let mut config = ChimeraConfig::default();
    config.model_router.providers.clear();
    let error = McaLlmClient::from_config(&config)
        .err()
        .expect("空 provider 必须报错");
    assert!(
        matches!(error, LlmError::ProviderUnavailable(_)),
        "实际: {error}"
    );
}

/// provider 名 → ProviderId 映射（含未知名落 Custom，不伪造厂商身份）
#[cfg(feature = "mca")]
#[test]
fn mca_provider_name_mapping_is_conservative() {
    use chimera_cli::llm::mca_client::provider_id_from_name;
    use nexus_contracts::affinity::ProviderId;

    assert_eq!(provider_id_from_name("DeepSeek"), ProviderId::DeepSeek);
    assert_eq!(provider_id_from_name("kimi"), ProviderId::Moonshot);
    assert_eq!(provider_id_from_name("qwen"), ProviderId::AlibabaCloud);
    // 未知厂商必须留在 Custom，不能冒充已知通道（路由留痕会失真）
    match provider_id_from_name("some-local-vllm") {
        ProviderId::Custom(name) => assert_eq!(&*name, "some-local-vllm"),
        other => panic!("未知名被误判为已知通道: {other:?}"),
    }
}
