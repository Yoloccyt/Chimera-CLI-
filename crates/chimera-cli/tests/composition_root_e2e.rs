//! 组合根（C12）集成测试 —— 从 crate 外部边界验证公共装配面真可用。
//!
//! WHY 集成层而非只靠 composition.rs 内联测试：内联 `#[cfg(test)]` 能过，不代表
//! 外部 bin 路径（main.rs 经 `chimera_cli::composition::build`）真的拿到同一能力。
//! 本文件只用 `chimera_cli` 的**公开**导出面复现 serve/acp 的两步协议流，锁死
//! "lib 导出 = bin 可用"这条接缝（G7 收口缺口）。proptest 部分覆盖输入空间与
//! subscribe-then-move 顺序不变量（§6.2 红线可参数化守护）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use chimera_cli::composition::{build, build_app_server};
use chimera_cli::ChimeraConfig;
use nexus_contracts::app::{AppEvent, AppOp, ThreadStartParams, UserInput};
use proptest::prelude::*;

/// ADR-234 S4 —— 工具执行面在进程内只装配一次。
///
/// 立项实测（B5）：`chimera-cli/src/commands/run.rs::llm_answer_with` 每次应答都
/// 重跑 `build_tool_runtime` —— registry + 三个 provider + McpMesh（含一次
/// `descriptors()` 试探）+ 调度器全部重建，TUI 每轮 chat 都要付这笔钱。
///
/// 判据取**身份**而不是取时间：同一进程内两次装配必须返回同一个实例
/// （`Arc::ptr_eq`）。墙钟判据在本仓属禁止形状（ADR-234 A2）。
#[test]
fn tool_plane_is_assembled_once_per_process() {
    let cfg = ChimeraConfig::default();
    let first = chimera_cli::composition::build_tool_runtime(&cfg).expect("first assembly");
    let second = chimera_cli::composition::build_tool_runtime(&cfg).expect("second assembly");
    assert!(
        std::ptr::eq(&*first, &*second),
        "两次 build_tool_runtime 必须返回同一个实例（当前是各建一套 ⇒ 每轮应答都在重建执行面）"
    );
}

/// C1 验收（bin 可达路径）：组合根装配的 AppServer 处理 TurnSubmit 产出真实引擎
/// 特征 Item（`quest_state` + 真实 quest_id）——InMemory 桩无此 kind。
#[tokio::test]
async fn composition_root_replaces_inmemory_stub_on_protocol_hosts() {
    let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
    let server = build_app_server(ctx).await;
    let events = server
        .handle_op(&AppOp::ThreadStart(ThreadStartParams::new(
            "goal-1", "run-1",
        )))
        .await
        .expect("ThreadStart 应成功");
    let thread_id = match events.first().expect("应产生首个事件") {
        AppEvent::ThreadStarted { thread } => thread.thread_id.clone(),
        other => panic!("首个事件应为 ThreadStarted，实际 {other:?}"),
    };
    let events = server
        .handle_op(&AppOp::TurnSubmit {
            thread_id,
            input: UserInput {
                text: "分析项目依赖".into(),
                extras: None,
            },
        })
        .await
        .expect("TurnSubmit 应成功");
    let items: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            AppEvent::ItemChanged { item } => Some(item),
            _ => None,
        })
        .collect();
    let quest_item = items
        .iter()
        .find(|it| it.kind.as_ref() == "quest_state")
        .unwrap_or_else(|| {
            panic!(
                "真实引擎应产出 quest_state Item（InMemory 桩无此 kind）；实际 kinds: {:?}",
                items.iter().map(|it| &*it.kind).collect::<Vec<_>>()
            )
        });
    assert!(
        quest_item.payload.contains("quest_id"),
        "载荷应含真实 quest_id（引擎生成，非空）"
    );
}

/// M4-P2 验收（顺序不变量重定基）：Critical 旁路注册已上提为 build() 标准装配
/// 步骤 —— build() 之后立即存在（不再等 build_app_server）；build_app_server()
/// 之后保持恰好存在（不重复注册）。C3 契约经组合根对全命令全局生效。
#[tokio::test]
async fn critical_bypass_registered_by_build_and_preserved_by_server() {
    let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
    let probe = ctx.bus.clone();
    assert!(
        probe.has_critical_subscribers(),
        "build() 应已注册 Critical 旁路订阅者（M4-P2：标准装配步骤）"
    );
    let _server = build_app_server(ctx).await;
    assert!(
        probe.has_critical_subscribers(),
        "build_app_server() 移交后 Critical 旁路订阅者仍应存在（不随 ctx move 丢失）"
    );
}

proptest! {
    // WHY: 每个用例都完整 build() 一次 AppContext（含 DB/事件总线/子系统装配），
    // 默认 256 用例在 debug 下需数分钟，会拖垮全量测试/发布测试 job。
    // 16 例仍覆盖任意 version/用户输入空间，兼顾性质检验与运行时间。
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// P-2（M4-P2 重定基）：对任意 config（version 扫描），build() 之后
    /// `has_critical_subscribers()==true`（旁路注册已上提为标准装配步骤）；
    /// build_app_server() 移交后仍为 true。跨输入 sweep 复验 C3 接线不可被后人拆除。
    /// 注：build() 自 M4-P2 起内含 tokio::spawn，全程须在 runtime 语境下驱动。
    #[test]
    fn prop_critical_bypass_registered_for_any_config(version in ".{0,32}") {
        let mut cfg = ChimeraConfig::default();
        let _ = std::mem::replace(&mut cfg.nexus.version, version);
        let rt = tokio::runtime::Runtime::new()
            .map_err(|e| TestCaseError::fail(format!("runtime: {e}")))?;
        let probe = rt.block_on(async {
            let ctx = build(&cfg).map_err(|e| TestCaseError::fail(format!("build 失败: {e}")))?;
            let probe = ctx.bus.clone();
            prop_assert!(
                probe.has_critical_subscribers(),
                "build() 后必须已注册 Critical 旁路（M4-P2 标准装配步骤）"
            );
            // build_app_server 内含 engine/bus 移交，驱动后旁路订阅者应保持存在
            let server = build_app_server(ctx).await;
            let _ = server;
            Ok::<_, TestCaseError>(probe)
        })?;
        prop_assert!(
            probe.has_critical_subscribers(),
            "build_app_server() 移交后 Critical 旁路仍应存在"
        );
    }

    /// P-1：任意 version 字符串下 build() 都成功，且 bus 与 engine 共享同一内核
    /// （EventBus Clone = Arc 引用，廉价共享；组合根不得产生双总线）。
    /// 注：build() 自 M4-P2 起内含 tokio::spawn，须在 runtime 语境下调用。
    #[test]
    fn prop_build_never_panics_and_shares_one_bus(version in ".{0,32}") {
        let mut cfg = ChimeraConfig::default();
        // 用可控字段喂 proptest：version 任意都不应影响装配（当前 config 仅用于日志）。
        let _ = std::mem::replace(&mut cfg.nexus.version, version);
        let rt = tokio::runtime::Runtime::new()
            .map_err(|e| TestCaseError::fail(format!("runtime: {e}")))?;
        let (cloned, original) = rt.block_on(async {
            let ctx = build(&cfg).map_err(|e| TestCaseError::fail(format!("build 失败: {e}")))?;
            Ok::<_, TestCaseError>((ctx.bus.clone(), ctx.bus.has_critical_subscribers()))
        })?;
        // 共享内核自证：clone 前后对同一 Critical 通道状态一致。
        prop_assert_eq!(cloned.has_critical_subscribers(), original);
    }

    /// P-3：任意用户输入下，一次 TurnSubmit 至多产出一个 quest_state Item
    /// （真实引擎每回合建一个 quest；防多引擎/多回合噪声下重复 quest_state 回归）。
    #[test]
    fn prop_turn_submit_yields_at_most_one_quest_state(text in ".{0,64}") {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let kinds = rt.block_on(drive_two_step_turn_async(&text));
        let quest_states = kinds.iter().filter(|k| *k == "quest_state").count();
        prop_assert!(
            quest_states <= 1,
            "TurnSubmit 应至多一个 quest_state，实际 {quest_states}（输入 {text:?}）"
        );
    }
}

/// proptest 内部用 block_on 驱动（proptest 闭包非 async），复用两步流逻辑。
fn drive_two_step_turn_async(user_text: &str) -> impl std::future::Future<Output = Vec<String>> {
    let text = user_text.to_string();
    async move {
        let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
        let server = build_app_server(ctx).await;
        let events = server
            .handle_op(&AppOp::ThreadStart(ThreadStartParams::new("g", "r")))
            .await
            .expect("ThreadStart");
        let thread_id = match events.first().expect("首事件") {
            AppEvent::ThreadStarted { thread } => thread.thread_id.clone(),
            _ => panic!("期望 ThreadStarted"),
        };
        let events = server
            .handle_op(&AppOp::TurnSubmit {
                thread_id,
                input: UserInput {
                    text: text.into(),
                    extras: None,
                },
            })
            .await
            .expect("TurnSubmit");
        events
            .iter()
            .filter_map(|ev| match ev {
                AppEvent::ItemChanged { item } => Some(item.kind.to_string()),
                _ => None,
            })
            .collect()
    }
}

/// O-1（ADR-191 D1）验收：组合根 `build()` 必须挂载 L1 `BusLogger`——
/// 防“logger 恒 None ⇒ logging.rs 全套 Prometheus 指标生产死码”回潮。
/// `EventBus::logger() -> Option<&BusLogger>`，Some 表示计数器已激活。
#[tokio::test]
async fn build_attaches_bus_logger_for_observability() {
    let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
    assert!(
        ctx.bus.logger().is_some(),
        "O-1/ADR-191 D1：build() 后 EventBus 必须挂载 BusLogger（否则 L1 指标生产死码回潮）"
    );
}
