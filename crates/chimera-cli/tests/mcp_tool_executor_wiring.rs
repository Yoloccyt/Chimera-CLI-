//! 工具面集成验收 — 四环接入接线矩阵（deepdive §6.4 / P1-ADR-256 → W2 修订）。
//!
//! 覆盖面：四环前置无旁路（policy/sandbox 对 `mcp.*` 同样生效）、**W2 fail-loud
//! 语义**（url 型 server 显式失败，不再伪造 success:true）、未知工具 route 归因、
//! 组合根唯一装配反向断言（UnifiedExecutorAdapter）、ADR-253 调和
//! （零第二 JSON-RPC 栈）、R11 W1 声明表穿透 + MCP 并行解封。
//!
//! 运行：`cargo test -p chimera-cli --test mcp_tool_executor_wiring -- --test-threads=1`

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![allow(deprecated)] // McpToolExecutor/CompositeToolExecutor 于 W2 退役；proptest 段仍直测其固有行为
#![forbid(unsafe_code)]

use std::sync::Arc;

use chimera_cli::composition::{build, tool_runtime_policy};
use chimera_cli::config_types::{
    McpConfig, McpServerConfig, ToolPolicyAction, ToolPolicyConfig, ToolPolicyRuleDef,
};
use chimera_cli::ChimeraConfig;
use gqep_executor::tool_plane::{
    BoundedToolScheduler, ToolInvocation, ToolOrigin, ToolPriority, ToolRegistry, ToolRuntime,
    ToolRuntimeConfig, ToolStatus,
};
use gqep_executor::tool_runtime::{DispatchError, DispatchRequest};
use tokio_util::sync::CancellationToken;

/// 带 mcp server 注册的配置（TEST-NET-1 文档段地址——SSRF 白名单放行，
/// 且 InProcessClient 默认传输下全程零 socket）。
fn config_with_mcp_server(id: &str, url: &str) -> ChimeraConfig {
    ChimeraConfig {
        mcp: McpConfig {
            servers: vec![McpServerConfig {
                id: id.to_string(),
                url: Some(url.to_string()),
                ..Default::default()
            }],
            // R10 WP-T1:声明集缺省空集(fail-closed 语义不变)
            declared_side_effects: Vec::new(),
        },
        ..ChimeraConfig::default()
    }
}

/// 带 tool_policy deny 规则的配置（ADR-246 声明式源；Z-1 口径：policy 定向
/// 须写全名——program 匹配是精确小写，通配 `mcp.*` 不可行）。
fn config_with_deny_rule(pattern: &str) -> ChimeraConfig {
    ChimeraConfig {
        tool_policy: ToolPolicyConfig {
            rules: vec![ToolPolicyRuleDef {
                pattern: pattern.to_string(),
                action: ToolPolicyAction::Deny,
            }],
            ..Default::default()
        },
        ..ChimeraConfig::default()
    }
}

/// 集成 1（deepdive §6.4 / W2 语义）：未注册 server → Err 含 `route: tool not
/// found`。W2 起 transport delegate = UnifiedExecutorAdapter → tool_plane 注册表
/// resolve miss ⇒ NotFound 归因（原 2PC 面 `mcp server not registered` 文案随
/// 模拟路径一并退役）。
#[tokio::test]
async fn unregistered_server_fails_with_route_text() {
    let ctx = build(&ChimeraConfig::default()).expect("组合根装配应成功");
    let req = DispatchRequest {
        tool_name: "mcp.ghost.tool".to_string(),
        args_json: "{}".to_string(),
    };
    let result = ctx.tool_runtime.dispatch(&req).await;
    match &result {
        // W4b（V11 / ADR-325 D6）：typed 链下注册表 miss 按真实层归因回
        // `Route` 变体（W2 期被 InProc 一刀切盖成 `Transport` 的层型精度
        // 缺陷在此收口；"tool not found" 语义段保留）。
        Err(DispatchError::Route(msg)) => {
            assert!(
                msg.contains("tool not found"),
                "错误文案须携带 route 语义段（tool_plane 注册表 miss 归因），实际: {msg}"
            );
        }
        other => panic!("未注册 server 应归因 Route 层（typed 精确归因），实际: {other:?}"),
    }
}

/// 集成 2（W2 fail-loud 核心登记）：url 型 server 调用**显式失败**。
///
/// 修复前：2PC InProcessClient 模拟面返回编造的 `{success:true}`（调用从未
/// 到达真实 server——方案病灶 P2 的语义伪造）。W2 后：tool_plane 注册表对
/// url 型 server 无条目（ADR-235 D2：HTTP 传输未实现，装配期 warn 跳过）⇒
/// resolve miss ⇒ `route: tool not found`。**假成功 → 显式失败是本批的目的
/// 而非回归**；url 型全链打通随 ADR-235 D2 HTTP 传输批次恢复。
#[tokio::test]
async fn url_server_fails_loud_not_fake_success() {
    let cfg = config_with_mcp_server("docsrv", "http://192.0.2.55:8080");
    let ctx = build(&cfg).expect("组合根装配应成功");
    let req = DispatchRequest {
        tool_name: "mcp.docsrv.render".to_string(),
        args_json: "{}".to_string(),
    };
    let result = ctx.tool_runtime.dispatch(&req).await;
    match &result {
        // W4b（V11）：typed 链下归因 Route 变体（层型精度收口，语义不变）。
        Err(DispatchError::Route(msg)) => {
            assert!(
                msg.contains("tool not found"),
                "url 型 server 必须 fail-loud（不再伪造 success:true），实际: {msg}"
            );
        }
        Ok(outcome) => panic!(
            "url 型 server 不得返回模拟成功（病灶 P2 已根除），实得: {:?}",
            outcome.content_json
        ),
        other => panic!("url 型 fail-loud 应归因 Route 层，实际: {other:?}"),
    }
}

/// 集成 3（W2 回归）：非 mcp 未知工具经 adapter → tool_plane 注册表 miss 失败。
/// 原文案 `unknown builtin tool`（Composite builtin 分派）随模拟面退役；
/// W4b（V11）typed 链下归因 `Route` 变体（层型精度收口，"tool not found"
/// 语义段保留）。
#[tokio::test]
async fn unknown_builtin_still_fails() {
    let cfg = config_with_mcp_server("docsrv", "http://192.0.2.55:8080");
    let ctx = build(&cfg).expect("组合根装配应成功");
    let req = DispatchRequest {
        tool_name: "text.nonexistent".to_string(),
        args_json: "{}".to_string(),
    };
    let result = ctx.tool_runtime.dispatch(&req).await;
    match &result {
        Err(DispatchError::Route(msg)) => {
            assert!(
                msg.contains("tool not found"),
                "未知工具须携带 route 语义段，实际: {msg}"
            );
        }
        other => panic!("unknown builtin 应归因 Route 层，实际: {other:?}"),
    }
}

/// 集成 4（Z-1 口径）：policy 规则可定向 `mcp.<server>.<tool>` 全名并拦截——
/// 四环 policy 前置对 mcp 分支同样生效（复合器不绕过 PolicyLayer）。
#[tokio::test]
async fn policy_rule_blocks_mcp_tool() {
    let cfg = config_with_deny_rule("mcp.gh.deploy");
    let (rules, action) = tool_runtime_policy(&cfg);
    let policy = rules.into_iter().fold(
        seccore::execpolicy::ExecPolicy::with_default_action(action),
        |policy, rule| policy.add_rule(rule),
    );
    // 独立注册表避免进程级 SharedToolPlane 首装配置污染本用例；安全语义仍走
    // 生产 ToolRuntime 的 policy-before-route 入口。
    let runtime = ToolRuntime::new(
        Arc::new(ToolRegistry::new()),
        Arc::new(policy),
        Arc::new(BoundedToolScheduler::new(1, 1, 8, 1)),
        ToolRuntimeConfig::default(),
    );
    let outcome = runtime
        .invoke(
            ToolInvocation {
                call_id: "policy-mcp".into(),
                tool: "mcp.gh.deploy".into(),
                args_json: "{}".into(),
                timeout_ms: None,
                priority: ToolPriority::Normal,
                origin: ToolOrigin::Cli,
                quest_id: None,
                task_id: None,
                approved: false,
            },
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(outcome.status, ToolStatus::Denied);
    assert!(outcome.error.unwrap_or_default().contains("mcp.gh.deploy"));
}

/// 集成 5：沙箱层对 `mcp.*` 参数同样拦截（ADR-238 D4 对 mcp 生效）——注入形态
/// 归因 Sandbox，且**先于** mesh 调用（零 2PC 事务创建）。
#[tokio::test]
async fn sandbox_still_guards_mcp_args() {
    let cfg = config_with_mcp_server("docsrv", "http://192.0.2.55:8080");
    let ctx = build(&cfg).expect("组合根装配应成功");
    let req = DispatchRequest {
        tool_name: "mcp.docsrv.render".to_string(),
        args_json: "$(rm -rf /)".to_string(),
    };
    let result = ctx.tool_runtime.dispatch(&req).await;
    assert!(
        matches!(result, Err(DispatchError::Sandbox(_))),
        "注入形态应被沙箱层拦截（归因 Sandbox），实际: {result:?}"
    );
}

/// 集成 6（反向，组合根唯一装配 / W2 反转）：`UnifiedExecutorAdapter::
/// from_shared_plane` 全 src 命中仅 composition.rs 与自身模块；旧构造器
/// （McpToolExecutor::from_config / CompositeToolExecutor::new）**零生产装配**
/// （W2 模拟面退役——只在 deprecated 定义模块自身与测试内合法出现）。
#[test]
fn composition_root_single_assembly() {
    let src_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut adapter_hits: Vec<(String, usize)> = Vec::new();
    let mut legacy_hits: Vec<(String, usize)> = Vec::new();
    let mut stack = vec![src_root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("读 src 目录应成功") {
            let path = entry.expect("读目录项应成功").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let adapter_n = text
                    .matches("UnifiedExecutorAdapter::from_shared_plane")
                    .count();
                let legacy_n = text.matches("McpToolExecutor::from_config").count()
                    + text.matches("CompositeToolExecutor::new").count();
                if adapter_n > 0 {
                    adapter_hits.push((path.display().to_string(), adapter_n));
                }
                if legacy_n > 0 {
                    legacy_hits.push((path.display().to_string(), legacy_n));
                }
            }
        }
    }
    // 新装配点唯一：adapter 构造只允许出现在组合根（composition.rs ×1）与
    // 定义模块自身（unified_adapter.rs，模块内单测合法）；其余 = 第二装配点 = 红。
    adapter_hits.sort();
    let others: Vec<_> = adapter_hits
        .iter()
        .filter(|(p, _)| !p.ends_with("composition.rs") && !p.ends_with("unified_adapter.rs"))
        .collect();
    assert!(others.is_empty(), "发现第二装配点: {others:?}");
    let comp = adapter_hits
        .iter()
        .find(|(p, _)| p.ends_with("composition.rs"));
    match comp {
        Some((_, n)) => assert_eq!(*n, 1, "组合根装配形态 = from_shared_plane ×1"),
        None => panic!("组合根未装配 UnifiedExecutorAdapter"),
    }
    // 旧模拟面构造器：生产 src 零装配（deprecated 定义模块自身除外）
    let legacy_others: Vec<_> = legacy_hits
        .iter()
        .filter(|(p, _)| !p.ends_with("mcp_tool_executor.rs"))
        .collect();
    assert!(
        legacy_others.is_empty(),
        "旧模拟面构造器不得再出现在生产装配面: {legacy_others:?}"
    );
}

/// 集成 7（ADR-253 调和）：零第二 JSON-RPC 栈——模块源无 wire 级 jsonrpc
/// 字面量，执行路径唯一经 `execute_transaction`。
#[test]
fn no_second_json_rpc_stack() {
    let src = include_str!("../src/mcp_tool_executor.rs");
    assert!(
        !src.to_lowercase().contains("jsonrpc"),
        "模块不得引入 JSON-RPC wire 字面量（ADR-253 边界）"
    );
    let n = src.matches(".execute_transaction(").count();
    assert_eq!(
        n, 1,
        "执行路径唯一经 execute_transaction 调用（实际 {n} 处）"
    );
}

// 合法 mcp 工具名策略：mcp.<server∈白名单>.<tool∈白名单>
// WHY 顶层 fn：proptest! 生成的是普通 fn（非闭包），不能捕获外层局部变量——
// 策略须以调用表达式内联或顶层函数提供。
fn valid_mcp_name_strategy() -> impl proptest::strategy::Strategy<Value = String> {
    use proptest::prelude::*;
    let seg = prop::collection::vec(
        prop_oneof![Just('a'), Just('G'), Just('9'), Just('-'), Just('_')],
        1..12,
    )
    .prop_map(|v| v.into_iter().collect::<String>());
    (Just("mcp.".to_string()), seg.clone(), seg)
        .prop_map(|(prefix, server, tool)| format!("{prefix}{server}.{tool}"))
}

// 集成 proptest（deepdive §6.4）：任意合法工具名 + 空注册表 → 恒 Err（文案
// 携带 `route:`）且零 TCP——InProcessClient 构造 + registry 先于 client 校验。
// WHY proptest! 位于文件顶层：该宏生成自己的 #[test]，不能嵌套在 #[test] 内
// （「cannot test inner items」）。
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn no_network_on_default(name in valid_mcp_name_strategy(), args in ".*") {
        use chimera_cli::mcp_tool_executor::McpToolExecutor;
        use gqep_executor::ToolExecutor as _;
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("current_thread runtime 构造应成功");
        let exec = McpToolExecutor::from_config(&ChimeraConfig::default());
        let result = rt.block_on(exec.execute(&name, &args));
        let err = match result {
            Ok(_) => panic!("空注册表下任意调用不得成功: name={name:?}"),
            Err(e) => e,
        };
        prop_assert!(err.contains("route:"), "name={:?} err={}", name, err);
    }
}

// ===========================================================================
// R11 W1（ADR-295 D1）：声明表穿透 + MCP 并行解封
// ===========================================================================
//
// 修复前的事实链：McpToolExecutor.declared_side_effects() 已返回配置表
// （R10 WP-T1），但 SandBoxedDispatchChain / exec_plan.rs 三装饰器只转发
// capability_of / declared_tools，批量声明表在装饰器链被静默丢弃 ⇒
// `effective_side_effect` 第三优先级查表恒空 ⇒ MCP 工具恒判「可能写」
// 整层串行（并行封顶 = 0）。以下测试锁住修复后的两条语义：
// ① 声明表穿透全链（build() 组合根 → 装饰器 → SandBoxedDispatchChain → Composite → Mcp）；
// ② 声明只读的工具在计划层内真并行，未声明仍保守串行（fail-closed 不放宽）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chimera_cli::exec_plan::{OpTimeoutExecutor, RuntimeToolExecutor};
use gqep_executor::tool_runtime::SandBoxedDispatchChain;
use gqep_executor::toolplan_runner::{PlanGuards, PlanRunner, ToolExecutor};
use nexus_contracts::tool_plan::{SideEffectDecl, ToolNode, ToolOp, ToolPlan};

/// 记录「同时在飞峰值」并按批量声明表自报只读的探针执行器——
/// 判据口径与 `gqep-executor/tests/toolplan_capability_table.rs` 一致
/// （峰值是结构性证据，不用受宿主抖动影响的墙钟比值）。
struct SideEffectProbeExecutor {
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    readonly_names: Vec<String>,
}

impl SideEffectProbeExecutor {
    fn new(readonly_names: Vec<String>) -> Self {
        Self {
            in_flight: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            readonly_names,
        }
    }
}

#[async_trait]
impl ToolExecutor for SideEffectProbeExecutor {
    async fn execute(&self, _tool_name: &str, args_json: &str) -> Result<String, String> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(args_json.to_string())
    }

    // 刻意不覆写 capability_of：走查表路径（声明表是本批的唯一供给面）
    fn declared_tools(&self) -> Vec<String> {
        self.readonly_names.clone()
    }

    fn declared_side_effects(&self) -> Vec<(String, SideEffectDecl)> {
        self.readonly_names
            .iter()
            .map(|n| (n.clone(), SideEffectDecl::ReadOnly))
            .collect()
    }
}

/// n 个同层 ToolCall 节点（side_effect 留空 ⇒ 判定全靠声明表）
fn probe_plan(n: usize) -> ToolPlan {
    let nodes = (0..n)
        .map(|i| ToolNode {
            id: format!("t{i}"),
            op: ToolOp::ToolCall,
            tool_name: Some(format!("probe.tool.{i}")),
            args_json: Some(format!(r#"{{"i":{i}}}"#)),
            field: None,
            predicate: None,
            side_effect: None,
        })
        .collect();
    ToolPlan {
        id: format!("side-effect-probe-{n}"),
        nodes,
        edges: Vec::new(),
    }
}

/// 把探针装进生产构造入口（with_optional_delegate）+ 生产装饰器链
/// （RuntimeToolExecutor → OpTimeoutExecutor），返回最外层执行器与峰值句柄。
fn probe_chain(readonly_names: Vec<String>) -> (OpTimeoutExecutor, Arc<AtomicUsize>) {
    let probe = Arc::new(SideEffectProbeExecutor::new(readonly_names));
    let peak = Arc::clone(&probe.peak);
    let runtime = SandBoxedDispatchChain::with_optional_delegate(
        Some(probe as Arc<dyn ToolExecutor>),
        Vec::new(),
        seccore::execpolicy::PolicyAction::Allow,
    )
    .expect("四环链装配（policy/sandbox/route/transport 恒齐备）");
    let outermost = OpTimeoutExecutor {
        inner: Arc::new(RuntimeToolExecutor {
            inner: Arc::new(runtime),
        }),
        per_op_timeout: Duration::from_secs(5),
    };
    (outermost, peak)
}

/// 穿透契约：配置声明表必须经「build() 组合根 → RuntimeToolExecutor →
/// OpTimeoutExecutor」全链到达最外层；缺省配置恒空集（fail-closed 不放宽）。
#[tokio::test]
async fn declared_side_effects_flow_through_full_decorator_chain() {
    use chimera_cli::config_types::DeclaredSideEffectEntry;

    let mut cfg = config_with_mcp_server("docsrv", "http://192.0.2.55:8080");
    cfg.mcp.declared_side_effects.push(DeclaredSideEffectEntry {
        tool: "mcp.docsrv.search".to_string(),
        effect: SideEffectDecl::ReadOnly,
    });
    let ctx = build(&cfg).expect("组合根装配应成功");
    let outermost = OpTimeoutExecutor {
        inner: Arc::new(RuntimeToolExecutor {
            inner: Arc::clone(&ctx.tool_runtime),
        }),
        per_op_timeout: Duration::from_secs(5),
    };
    let table = outermost.declared_side_effects();
    assert_eq!(
        table.len(),
        1,
        "声明表必须穿透装饰器链+SandBoxedDispatchChain+CompositeToolExecutor 到达最外层，实得 {table:?}"
    );
    assert_eq!(table[0].0, "mcp.docsrv.search");
    assert_eq!(table[0].1, SideEffectDecl::ReadOnly);

    // 反向对照：缺省（无声明）配置 ⇒ 最外层查表恒空集
    let ctx_default = build(&config_with_mcp_server("docsrv", "http://192.0.2.55:8080"))
        .expect("组合根装配应成功");
    let outermost_default = OpTimeoutExecutor {
        inner: Arc::new(RuntimeToolExecutor {
            inner: Arc::clone(&ctx_default.tool_runtime),
        }),
        per_op_timeout: Duration::from_secs(5),
    };
    assert!(
        outermost_default.declared_side_effects().is_empty(),
        "缺省配置无声明 ⇒ 恒空集（未知 ⇒ 可能写 ⇒ 串行）"
    );
}

/// 行为契约（解封正向）：声明只读的工具经生产构造入口 + 装饰器链后层内真并行。
/// 修复前本测试必红——声明表在 SandBoxedDispatchChain/装饰器层被丢弃，恒整层串行。
#[tokio::test]
async fn declared_readonly_tools_run_concurrent_through_production_chain() {
    let n = 4;
    let names = (0..n).map(|i| format!("probe.tool.{i}")).collect();
    let (outermost, peak) = probe_chain(names);
    let runner = PlanRunner::new(Box::new(outermost), PlanGuards::default()).with_concurrency(8);
    let summary = runner.run(&probe_plan(n)).await.expect("计划必须执行成功");
    assert_eq!(summary.tool_calls, n);
    assert_eq!(summary.nodes_executed, n);
    assert!(
        peak.load(Ordering::SeqCst) > 1,
        "声明只读 ⇒ 层内必须真并行（峰值 {}，整层串行=1）",
        peak.load(Ordering::SeqCst)
    );
}

/// 行为契约（fail-closed 反向）：无声明 ⇒ 保守串行，与修复前逐字同语义。
#[tokio::test]
async fn undeclared_tools_stay_serial_fail_closed() {
    let n = 4;
    let (outermost, peak) = probe_chain(Vec::new());
    let runner = PlanRunner::new(Box::new(outermost), PlanGuards::default()).with_concurrency(8);
    runner.run(&probe_plan(n)).await.expect("计划必须执行成功");
    assert_eq!(
        peak.load(Ordering::SeqCst),
        1,
        "未声明工具必须按「可能写」保守串行（峰值 1）"
    );
}
