//! 主题十：P7 拆分后**公开路径面**编译锁（W-V8 P9 / SubTask 9.1）。
//!
//! # 本模块锁什么
//! P7 把 8 个巨型文件拆成「入口 + 私有子模块」，其**唯一硬约束**是公开路径逐字不变
//! （公开面对拍 repo-wiki **576 = 576** / gsoe **816 = 816**）。但那份对拍是
//! **一次性取证**，不是回归锁：后续任何一次重构只要把某个 `pub` 项挪进私有子模块、
//! 把它降级成 `pub(crate)`、或顺手改掉签名，公开面就会**静默缩小**，而**没有任何
//! 既有测试会红**。本模块把那份对拍固化成**每次 `cargo test` 都会执行**的锁。
//!
//! # 两类断言（为什么必须分两类）
//! 1. **编译期路径锁** —— `const _: <fn 指针 / dyn 类型> = <路径>;`
//!    集成测试是**独立 crate**，只能看见 `pub` 项 ⇒ 路径消失 / 可见性降级 / 签名漂移
//!    一律**编译失败**。用**无语句位置的常量断言**而非 `let` / 函数体：既不产生
//!    `unused` 告警，也**不需要任何 `#[allow]`**（本波次禁止新增 `#[allow]`）。
//! 2. **源码结构锁** —— `include_str!` + 文本断言。集成测试**看不见** `pub(crate)`
//!    项，故「必须保持 `pub(crate)`、不得升级为 `pub`」「`#[cfg(loom)]` 门不得被摘」
//!    这两条只能读源码文本判定。
//!
//! # 与既有 target 的分工（不重复）
//! - `store_public_api` / `read_only_connection_contract` 锁 `with_read_conn_sync` 的
//!   **运行时只读语义**；本模块只锁它的**可见性等级**与**签名形状**。
//! - `hnsw_publish_loom`（`#![cfg(loom)]`）是 `loom_api` 的**真实 loom 路径编译锁**；
//!   本模块补的是**非 loom 构建下也恒成立**的源码结构锁（`#[cfg(loom)]` 门 + 三个
//!   再导出项），确保该受控出口不会在后续拆分中被顺手删掉或去门。
//! - `ports` / `read_port` 锁端口的**运行时等价性**；本模块只锁**路径存在**与
//!   **对象安全**（`dyn` 形态可写出）。
//!
//! # 确定性纪律
//! 全部断言为编译期常量或固定源码文本比对；无 IO（`include_str!` 为编译期读取）、
//! 无并发、无 sleep、无随机。

// ── ① `repo_wiki::workflow::handler::sha256_hex` ──────────────────────────────
// P7 把 `workflow/handler.rs` 拆成「入口 + 4 个私有子模块」后，该 `pub fn` 仍必须
// 留在入口并保持 `pub` —— L10 `chimera-cli/src/composition.rs` 与
// `chimera-cli/src/workflow_chunked.rs` 跨 crate 调用它算 `NodeSpec.input_digest`。
const _: fn(&[u8]) -> String = repo_wiki::workflow::handler::sha256_hex;

// ── ② `WikiStore::with_read_conn_sync` 必须保持 `pub` ────────────────────────
// WHY 用 fn 指针常量而非调用：集成测试 crate 能写下这条常量，本身就是「该方法在
// crate 外可达 ⇒ 它是 `pub`」的编译期证明；签名形状（同步闭包收 `&Connection`、
// 返回 `Result<R, WikiError>`）同时被钉死。`with_read_conn`（异步版）是
// `pub(crate)`，集成测试**不可**引用它 —— 由下方源码结构锁负责。
//
// WHY 先落 `type` 别名：裸写该 fn 指针类型会触发 `clippy::type_complexity`
// （`-D warnings` 阻塞门），而本波次**禁止新增 `#[allow]`** ⇒ 按 clippy 处方把
// 类型因子化为别名（判据零变化）。
type WithReadConnSyncFn = fn(
    &repo_wiki::WikiStore,
    fn(&rusqlite::Connection) -> Result<usize, repo_wiki::WikiError>,
) -> Result<usize, repo_wiki::WikiError>;

const _: WithReadConnSyncFn = repo_wiki::WikiStore::with_read_conn_sync;

// ── ③ `repo_wiki::ports` 四条公开路径（含对象安全）───────────────────────────
// `Option<&dyn Trait>` 常量同时钉住「路径存在」与「trait 仍对象安全」——
// 端口面一旦引入泛型方法或 `Self: Sized` 约束，`dyn` 形态即编译失败。
const _: Option<&dyn repo_wiki::ports::WikiReadPort> = None;
const _: Option<&dyn repo_wiki::ports::WikiWritePort> = None;
const _: Option<&dyn repo_wiki::ports::WikiLifecyclePort> = None;

/// 检索面**不存在** `repo_wiki::ports::WikiSearchPort`（任务书该路径经实读证伪：
/// 全仓 `WikiSearchPort` 零命中）—— 检索面由 L0 `KnowledgeSearchPort` 承载，
/// repo-wiki 侧的实现落 `src/knowledge_ports.rs` 的 `impl KnowledgeSearchPort for WikiStore`。
///
/// 本常量钉住「该 impl 仍在」：若拆分把 `knowledge_ports` 的 trait impl 弄丢或改签名，
/// 泛型约束无法满足 ⇒ 编译失败。WHY 用泛型函数而非 `dyn`：`KnowledgeSearchPort`
/// 的方法返回 `Pin<Box<dyn Future<...> + Send + 'a>>`，`dyn` 形态可写出，但泛型
/// 约束能同时钉住「`WikiStore` 仍是它的实现者」这一更强的事实。
fn assert_l0_search_port<T: nexus_contracts::knowledge::KnowledgeSearchPort>() {}
const _: fn() = assert_l0_search_port::<repo_wiki::WikiStore>;

// ── ④ `repo_wiki::store::loom_api`（仅 `--cfg loom` 构建存在）────────────────
// 本常量只在 loom 构建下编译；`l5_contract` 入口 `main.rs` 带 `#![cfg(not(loom))]`，
// 故它在本 target 下恒不参与编译 —— 真正的 loom 路径编译锁由
// `tests/hnsw_publish_loom.rs` 承担，常驻锁由下方源码结构锁承担。此处保留该条，
// 是为了让「若哪天本套件在 loom 档被打开」时 `loom_api` 路径仍被钉住。
#[cfg(loom)]
const _: Option<&dyn repo_wiki::store::loom_api::PublishCounter> = None;

const STORE_ENTRY: &str = include_str!("../../src/store/mod.rs");
const READS_ENTRY: &str = include_str!("../../src/store/reads/mod.rs");

/// `with_read_conn` 必须**保持 `pub(crate)`**（不得升级为 `pub`）。
///
/// # WHY 只能读源码
/// `pub(crate)` 项在集成测试 crate 里**不可见**，任何引用它的断言都会编译失败 ——
/// 也就是说集成测试在结构上无法证明「它是 `pub(crate)`」，只能证明「它不是 `pub`」
/// 的反面（若它是 `pub`，那它就是可达的，而本模块不引用它）。因此该条判据必须读
/// `src/store/reads/mod.rs` 的文本：既要求 `pub(crate) async fn with_read_conn`
/// 逐字存在，也要求**不存在** `pub async fn with_read_conn`（防可见性升级）。
///
/// # 违反后果
/// 可见性一旦升级，异步读连接包装会变成 L10 可直连的公开面 —— 端口面（ADR-369）
/// 的依赖倒置在该方法上失效，任何 SQL 都能绕过端口执行。
#[test]
fn with_read_conn_stays_pub_crate_and_never_becomes_pub() {
    assert!(
        READS_ENTRY.contains("pub(crate) async fn with_read_conn<F, R>"),
        "`src/store/reads/mod.rs` 必须逐字保留 `pub(crate) async fn with_read_conn<F, R>` —— \
         P7 拆分后该异步读连接包装的可见性等级不得变化"
    );
    assert!(
        !READS_ENTRY.contains("pub async fn with_read_conn"),
        "`with_read_conn` 不得升级为 `pub` —— 异步读连接包装一旦公开，端口面依赖倒置失效"
    );
    assert!(
        READS_ENTRY.contains("pub fn with_read_conn_sync<F, R>"),
        "`with_read_conn_sync` 必须逐字保留 `pub fn with_read_conn_sync<F, R>` —— \
         L10 `commands/grep.rs` 的同步逃生舱依赖它（ADR-369 DEC-L5-82）"
    );
}

/// `#[cfg(loom)] pub mod loom_api` 必须留在 `store` 入口且保持受控出口形态。
///
/// # WHY 锁它
/// P7 把 `store.rs` 拆成「入口 + 4 个子模块」；`loom_api` 是**唯一**跨 crate 的
/// loom 受控出口（`tests/hnsw_publish_loom.rs` 经它复用生产同一段 `publish_protocol`）。
/// 若后续重构把它挪进私有子模块、摘掉 `#[cfg(loom)]` 门、或少导出一项，loom 模型
/// 检验会**编译失败或静默证不到生产代码**（ADR-226 D1：模型与生产必须同一段实现）。
///
/// # 判定口径
/// `#[cfg(loom)]` 必须出现在 `pub mod loom_api` **之前**，且两者之间只允许是
/// 属性行 / doc 行 / 空行（否则该门挂在别的项上，判定不成立）；三个再导出项
/// `publish_protocol` / `PublishCounter` / `PublishSlot` 必须逐字在案。
#[test]
fn loom_api_stays_cfg_gated_at_the_store_entry() {
    let Some(gate_at) = STORE_ENTRY.find("#[cfg(loom)]") else {
        panic!("`src/store.rs` 缺少 `#[cfg(loom)]` 门 —— loom 受控出口可能已被去门");
    };
    let Some(mod_at) = STORE_ENTRY.find("pub mod loom_api") else {
        panic!("`src/store.rs` 缺少 `pub mod loom_api` —— loom 受控出口已被删除或改名");
    };
    assert!(
        gate_at < mod_at,
        "`#[cfg(loom)]` 必须出现在 `pub mod loom_api` 之前（实测 gate@{gate_at} mod@{mod_at}）"
    );

    let between = &STORE_ENTRY[gate_at..mod_at];
    let only_attrs_or_docs = between.lines().skip(1).all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty()
            || trimmed.starts_with("#[")
            || trimmed.starts_with("///")
            || trimmed.starts_with("//!")
    });
    assert!(
        only_attrs_or_docs,
        "`#[cfg(loom)]` 与 `pub mod loom_api` 之间只允许属性行/doc 行 —— \
         两者之间出现其它项意味着该门可能挂在别的项上：{between}"
    );

    assert!(
        STORE_ENTRY
            .contains("pub use super::hnsw::{publish_protocol, PublishCounter, PublishSlot};"),
        "`loom_api` 必须逐字再导出 `publish_protocol` / `PublishCounter` / `PublishSlot` 三项 —— \
         少一项即模型检验证不到生产协议"
    );
}
