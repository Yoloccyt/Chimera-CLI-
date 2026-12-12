//! A1 红灯契约测试 —— `WikiUpdated` 的**生产投递**（写入 → 共享总线）。
//!
//! # 锁什么
//! 1. **绿（通路对照）**：`WikiStore::with_event_bus(bus)` 直连注入后，写入必须
//!    在总线上产生一条 `NexusEvent::WikiUpdated` —— 证明事件面本身是通的，
//!    红测试的失败原因只可能落在「生产装配没有注入 bus」这一处；
//! 2. **红（生产装配缺口）**：生产装配路径（`AppContext::workflow.get()` →
//!    `chimera_cli::db_open::open_wiki_store`）产出的 store 写入后，**组合根的
//!    共享总线 `AppContext::bus` 必须收到 `WikiUpdated`**。
//!
//! # 红灯根因（ADR-357 DEC-L5-17）
//! - `crates/chimera-cli/src/db_open.rs:43-48`：`open_wiki_store` 不注入 bus；
//! - `crates/repo-wiki/src/store/writer.rs:246-262`：`publish_wiki_updated`
//!   在 `ctx.bus == None` 时**静默 return** ⇒ 生产零投递；
//! - `crates/efficiency-monitor/src/auditor.rs:461-462`：`count("WikiUpdated")`
//!   恒为 0 ⇒ 经验沉淀率分子恒 0（指标在结构上不可能反映真实沉淀）。
//!
//! # 本测试不依赖未实现 API
//! 只用当前已存在的公开面：`composition::build` / `AppContext::bus` /
//! `AppContext::workflow` / `WorkflowPlane::get` / `WikiStore::open` /
//! `WikiStore::with_event_bus` / `EventBus::subscribe`。
//! 修复落地（Task 1：`open_wiki_store_with_bus` + 生产装配注入共享 bus）后，
//! 第 2 个测试由红转绿。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::time::Duration;

use chimera_cli::composition::build;
use chimera_cli::ChimeraConfig;
use event_bus::{EventBus, NexusEvent};
use repo_wiki::{WikiEntry, WikiStore};

/// `WikiStore::open` 的默认 `vector_dim`（`repo_wiki::types::WikiConfig`）。
const DIM: usize = 512;

/// 事件接收超时上限（生产写线程提交后即发布，正常远小于此）。
const RECV_TIMEOUT: Duration = Duration::from_secs(5);

fn entry(entry_id: &str) -> WikiEntry {
    WikiEntry::new(
        entry_id,
        "L5 经验沉淀",
        "写入条目正文",
        vec!["l5-audit".to_string()],
        vec![0.0; DIM],
    )
}

/// 绿（对照）：直连 `with_event_bus` ⇒ 写入必产生 `WikiUpdated`。
///
/// 这条测试锁住「事件面本身是通的」——它是第 2 条红灯的判别基准：
/// 若第 2 条转红而本条也转红，说明是事件面坏了而不是装配缺线。
#[tokio::test]
async fn direct_with_event_bus_delivers_wiki_updated() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let bus = EventBus::new();
    // WHY 先 subscribe 再写：broadcast 只向订阅时刻之后的投递者发事件。
    let mut rx = bus.subscribe();
    let store = WikiStore::open(&tmp.path().join("wiki.db"))
        .expect("打开 WikiStore 失败")
        .with_event_bus(bus.clone());

    store
        .insert(entry("a1-direct"))
        .await
        .expect("写入条目失败");

    let event = rx
        .recv_timeout(RECV_TIMEOUT)
        .await
        .expect("直连注入 bus 后必须收到 WikiUpdated");
    assert!(
        matches!(event, NexusEvent::WikiUpdated { .. }),
        "期望 WikiUpdated，实得 {event:?}"
    );
}

/// 红（目标缺口）：生产装配路径写入 ⇒ 共享总线必须收到 `WikiUpdated`。
///
/// 生产写路径 = `chimera wiki --ingest` 用的同一个 store：
/// `crates/chimera-cli/src/commands/wiki.rs` 经 `ctx.workflow.get()` 取
/// `WikiWorkflowPlane.store`，其构造点是
/// `crates/chimera-cli/src/composition.rs:747` → `db_open::open_wiki_store`。
/// 该路径今天不注入 bus ⇒ 事件零投递 ⇒ 本断言超时失败。
#[tokio::test]
async fn production_assembly_path_delivers_wiki_updated_to_shared_bus() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let mut cfg = ChimeraConfig::default();
    // WHY 改写 db_path：生产 store 必须落在临时目录，不得触碰用户 HOME 下的知识库。
    cfg.repo_wiki.db_path = tmp.path().join("wiki.db").to_string_lossy().to_string();

    let ctx = build(&cfg).expect("组合根装配应成功");
    // WHY 先 subscribe 再写：broadcast 只向订阅时刻之后的投递者发事件。
    let mut rx = ctx.bus.clone().subscribe();

    let plane = ctx
        .workflow
        .get()
        .await
        .expect("工作流平面（生产 store 持有者）应可打开");
    // WHY 走 `plane.ports.write` 而非兼容句柄：端口聚合与 store 由同一 `WikiStore`
    // 实例同源派生，故本断言同时锁住「端口面也持有注入了共享总线的那个实例」。
    plane
        .ports
        .write
        .insert(entry("a1-production"))
        .await
        .expect("写入条目失败");

    let event = rx.recv_timeout(RECV_TIMEOUT).await;
    assert!(
        matches!(event, Ok(NexusEvent::WikiUpdated { .. })),
        "生产装配路径写入后共享总线必须收到 WikiUpdated（根因：open_wiki_store 未注入 bus \
         ⇒ publish_wiki_updated 静默跳过），实得 {event:?}"
    );
}
