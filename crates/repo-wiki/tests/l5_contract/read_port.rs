//! 主题八：L5 读端口 `WikiReadPort`（W-V8 P2 / ADR-369）。
//!
//! # 本模块锁什么
//! 读面端口的**对象安全静态面**、**逐方法等价**、**边界逐字一致**、**随机参数等价**，
//! 以及 `list_anchors_by_entity` 的**上限行为变更**。
//!
//! # WHY 与 `l5_port_contract` / `ports` 的分工（不重复）
//! - `l5_port_contract` 逐**方法**单点对拍写面 / 生命周期面；`ports` 锁写面端口的
//!   **序列 / 并发**等价与 auto-trait 面。
//! - 本模块只锁**读面**。读方法**无存储副作用**，因此在**同一个** store 上先后经端口与
//!   固有方法调用即观察到**逐字相同的状态** —— 这比「两个独立库」的对拍更强：时间戳与
//!   UUIDv7 由存储侧按调用时刻生成，双库对拍必须投影剔除这些字段，单库可直接全字段相等。
//!
//! # 确定性纪律
//! 全部用例为固定脚本或 proptest 随机参数；不依赖 sleep / 竞态 / 未同步窗口。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::sync::Arc;

use nexus_contracts::knowledge::WikiEntryId;
use proptest::prelude::*;
use repo_wiki::ports::WikiReadPort;
use repo_wiki::store::{DEFAULT_LIST_LIMIT, MAX_SEARCH_LIMIT};
use repo_wiki::{ArchiveReason, Layer, WikiEntry, WikiError, WikiStore};

use crate::support::{open_store, DIM};

/// 静态 auto-trait 断言 —— `dyn Port` 必须 `Send + Sync + 'static`。
///
/// WHY 写成泛型函数而非 `Arc<dyn Port>` 变量：变量只证明「能构造」，泛型约束证明
/// 「满足 L10 组合根跨 `tokio::spawn` 传递所需的全部 auto-trait」。
fn assert_send_sync_static<T: Send + Sync + 'static + ?Sized>() {}

/// 错误面统一投影 —— `Debug` 带变体名与载荷，`Display` 带文案，两者同时比对。
fn err_outcome(error: &WikiError) -> String {
    format!("Err(debug={error:?}; display={error})")
}

/// 结果投影 —— `Ok` 比 `Debug`（本模块全部 `Ok` 载荷都 derive `Debug` 且字段全量可见），
/// `Err` 比「变体 + 文案」。
fn outcome<T: std::fmt::Debug>(result: Result<T, WikiError>) -> String {
    match result {
        Ok(value) => format!("Ok({value:?})"),
        Err(error) => err_outcome(&error),
    }
}

/// 构造带指定标签的合法条目（`DIM` 维、Current 态）。
fn tagged(id: &str, tags: &[&str]) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content-{id} body"),
        tags.iter().map(|tag| (*tag).to_string()).collect(),
        vec![0.5; DIM],
    )
}

/// 固定夹具：6 条条目（其中 `rp-6` 已归档）+ 3 个跨层锚点。
///
/// WHY 需要归档条目：`list_by_tag` / `list_all` / `list_all_page` 含 Historical，
/// 而 `list_by_tag_current` / `list_all_current` 排除它 —— 没有归档行就测不出
/// 「含 / 不含」两条路径的差异。
async fn seed(store: &WikiStore) {
    store
        .insert(tagged("rp-1", &["skill", "alpha"]))
        .await
        .expect("seed rp-1");
    store
        .insert(tagged("rp-2", &["skill", "beta"]))
        .await
        .expect("seed rp-2");
    store
        .insert(tagged("rp-3", &["alpha"]))
        .await
        .expect("seed rp-3");
    store
        .insert(tagged("rp-4", &["beta", "gamma"]))
        .await
        .expect("seed rp-4");
    store
        .insert(tagged("rp-5", &["skill"]))
        .await
        .expect("seed rp-5");
    store
        .insert(tagged("rp-6", &["archived"]))
        .await
        .expect("seed rp-6");
    store
        .archive(WikiEntryId::new("rp-6"), ArchiveReason::Explicit)
        .await
        .expect("archive rp-6");

    store
        .create_anchor(
            Layer::L5_Knowledge,
            "repo-wiki".to_string(),
            "rp-1".to_string(),
        )
        .await
        .expect("anchor rp-1 / L5");
    store
        .create_anchor(
            Layer::L9_Quest,
            "quest-engine".to_string(),
            "rp-1".to_string(),
        )
        .await
        .expect("anchor rp-1 / L9");
    store
        .create_anchor(
            Layer::L5_Knowledge,
            "repo-wiki".to_string(),
            "rp-3".to_string(),
        )
        .await
        .expect("anchor rp-3 / L5");
}

/// 读面端口必须满足 L10 组合根跨任务传递所需的全部 auto-trait。
#[test]
fn read_port_trait_object_is_send_sync_and_static() {
    assert_send_sync_static::<dyn WikiReadPort>();
}

/// `Arc<dyn WikiReadPort>` 必须真的能跨 `tokio::spawn` 传递并跑通一次读面调用。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arc_dyn_read_port_survives_a_spawned_task() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "read-port-spawn.db");
    seed(&store).await;

    let read: Arc<dyn WikiReadPort> = Arc::new(store.clone());
    let moved = Arc::clone(&read);
    let handle = tokio::spawn(async move { moved.list_by_tag("skill".to_string()).await });
    let via_port = handle.await.expect("任务必须完成").expect("端口读必须成功");

    assert_eq!(via_port.len(), 3, "skill 标签必须命中 rp-1 / rp-2 / rp-5");
    assert_eq!(
        via_port,
        store
            .list_by_tag("skill".to_string())
            .await
            .expect("固有读必须成功"),
        "跨任务端口读与固有读必须逐项相等"
    );
}

/// 同一**输入序列**经端口与固有方法执行 ⇒ 输出序列逐项相等（11 个端口方法全覆盖）。
///
/// # 违反后果
/// 端口实现一旦在任一方法里做了转换（拆包 / 丢字段 / 重建对象）或漏转发，
/// 本序列会在该步分叉；`Arc<dyn>` 形态的单点构造测试测不到这一面。
#[tokio::test]
async fn read_port_matches_inherent_methods_on_the_same_input_sequence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "read-port-sequence.db");
    seed(&store).await;
    let port: &dyn WikiReadPort = &store;

    let mut port_steps: Vec<String> = Vec::new();
    let mut inherent_steps: Vec<String> = Vec::new();
    macro_rules! step {
        ($port_expr:expr, $inherent_expr:expr) => {{
            port_steps.push($port_expr);
            inherent_steps.push($inherent_expr);
        }};
    }

    // ① 能力查询
    step!(
        outcome(port.journal_mode().await),
        outcome(store.journal_mode().await)
    );
    // ② 按主键精确读取（命中）
    step!(
        outcome(port.get("rp-1".to_string()).await),
        outcome(store.get("rp-1".to_string()).await)
    );
    // ③ 默认上限按 tag 列举（含 Historical）
    step!(
        outcome(port.list_by_tag("skill".to_string()).await),
        outcome(store.list_by_tag("skill".to_string()).await)
    );
    // ④ 显式上限按 tag 列举
    step!(
        outcome(port.list_by_tag_bounded("skill".to_string(), 2).await),
        outcome(store.list_by_tag_bounded("skill".to_string(), 2).await)
    );
    // ⑤ Current-only 按 tag 列举
    step!(
        outcome(port.list_by_tag_current("skill".to_string(), 10).await),
        outcome(store.list_by_tag_current("skill".to_string(), 10).await)
    );
    // ⑥ 全文检索 id-only 通道
    step!(
        outcome(port.search_fulltext_ids("content".to_string(), 10).await),
        outcome(store.search_fulltext_ids("content".to_string(), 10).await)
    );
    // ⑦ 全量列举（含 Historical）
    step!(
        outcome(port.list_all().await),
        outcome(store.list_all().await)
    );
    // ⑧ 分页列举
    step!(
        outcome(port.list_all_page(2, 1).await),
        outcome(store.list_all_page(2, 1).await)
    );
    // ⑨ Current-only 全量列举
    step!(
        outcome(port.list_all_current(10).await),
        outcome(store.list_all_current(10).await)
    );
    // ⑩ 按实体列举锚点
    step!(
        outcome(port.list_anchors_by_entity("rp-1".to_string()).await),
        outcome(store.list_anchors_by_entity("rp-1".to_string()).await)
    );
    // ⑪ 按层列举锚点
    step!(
        outcome(port.list_anchors_by_layer(Layer::L5_Knowledge).await),
        outcome(store.list_anchors_by_layer(Layer::L5_Knowledge).await)
    );

    assert_eq!(
        port_steps.len(),
        11,
        "端口方法数漂移（新增/删除方法未同步本序列）"
    );
    for (index, (left, right)) in port_steps.iter().zip(inherent_steps.iter()).enumerate() {
        assert_eq!(
            left,
            right,
            "第 {} 步端口与固有方法分叉：port={left} inherent={right}",
            index + 1
        );
    }
    // 序列必须真的命中数据（否则「两边都空」会让等价断言恒真）。
    assert!(
        port_steps[2].contains("rp-1") && port_steps[2].contains("rp-5"),
        "list_by_tag 必须命中夹具条目，实测 {}",
        port_steps[2]
    );
    assert!(
        port_steps[9].contains("repo-wiki") && port_steps[9].contains("quest-engine"),
        "list_anchors_by_entity 必须命中两条跨层锚点，实测 {}",
        port_steps[9]
    );
}

/// 集合类返回值必须**结构相等**（不靠字符串投影）—— 证明端口没有丢字段 / 改顺序。
#[tokio::test]
async fn read_port_collections_are_structurally_equal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "read-port-structural.db");
    seed(&store).await;
    let port: &dyn WikiReadPort = &store;

    assert_eq!(
        port.list_by_tag("skill".to_string())
            .await
            .expect("端口 list_by_tag"),
        store
            .list_by_tag("skill".to_string())
            .await
            .expect("固有 list_by_tag")
    );
    assert_eq!(
        port.list_all_current(10)
            .await
            .expect("端口 list_all_current"),
        store
            .list_all_current(10)
            .await
            .expect("固有 list_all_current")
    );
    assert_eq!(
        port.list_anchors_by_entity("rp-1".to_string())
            .await
            .expect("端口 list_anchors_by_entity"),
        store
            .list_anchors_by_entity("rp-1".to_string())
            .await
            .expect("固有 list_anchors_by_entity")
    );
    assert_eq!(
        port.list_anchors_by_layer(Layer::L5_Knowledge)
            .await
            .expect("端口 list_anchors_by_layer"),
        store
            .list_anchors_by_layer(Layer::L5_Knowledge)
            .await
            .expect("固有 list_anchors_by_layer")
    );
    assert_eq!(
        port.search_fulltext_ids("content".to_string(), 10)
            .await
            .expect("端口 search_fulltext_ids"),
        store
            .search_fulltext_ids("content".to_string(), 10)
            .await
            .expect("固有 search_fulltext_ids")
    );
    assert_eq!(
        port.get("rp-1".to_string()).await.expect("端口 get"),
        store.get("rp-1".to_string()).await.expect("固有 get")
    );
    assert_eq!(
        port.journal_mode().await.expect("端口 journal_mode"),
        store.journal_mode().await.expect("固有 journal_mode")
    );
}

/// 边界行为逐字一致：`limit = 0` / `limit > MAX_SEARCH_LIMIT` / 空 tag /
/// 不存在的 entity 与 entry（含**错误类型**与载荷）。
#[tokio::test]
async fn read_port_boundary_behaviour_matches_inherent_verbatim() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "read-port-boundary.db");
    seed(&store).await;
    let port: &dyn WikiReadPort = &store;

    // ── limit = 0：两侧都必须返回空集（不是「无上限」也不是报错）
    let zero_cases: Vec<(&str, String, String)> = vec![
        (
            "list_by_tag_bounded(limit=0)",
            outcome(port.list_by_tag_bounded("skill".to_string(), 0).await),
            outcome(store.list_by_tag_bounded("skill".to_string(), 0).await),
        ),
        (
            "list_by_tag_current(limit=0)",
            outcome(port.list_by_tag_current("skill".to_string(), 0).await),
            outcome(store.list_by_tag_current("skill".to_string(), 0).await),
        ),
        (
            "list_all_page(limit=0)",
            outcome(port.list_all_page(0, 0).await),
            outcome(store.list_all_page(0, 0).await),
        ),
        (
            "list_all_current(limit=0)",
            outcome(port.list_all_current(0).await),
            outcome(store.list_all_current(0).await),
        ),
        (
            "search_fulltext_ids(limit=0)",
            outcome(port.search_fulltext_ids("content".to_string(), 0).await),
            outcome(store.search_fulltext_ids("content".to_string(), 0).await),
        ),
    ];
    for (label, via_port, via_inherent) in &zero_cases {
        assert_eq!(via_port, via_inherent, "{label} 端口与固有方法分叉");
        assert_eq!(via_port, "Ok([])", "{label} 必须返回空集，实测 {via_port}");
    }

    // ── limit > MAX_SEARCH_LIMIT：fail-closed，两侧错误变体与载荷必须逐字一致
    let over = MAX_SEARCH_LIMIT + 1;
    let over_cases: Vec<(&str, String, String)> = vec![
        (
            "list_by_tag_bounded(limit>MAX)",
            outcome(port.list_by_tag_bounded("skill".to_string(), over).await),
            outcome(store.list_by_tag_bounded("skill".to_string(), over).await),
        ),
        (
            "list_by_tag_current(limit>MAX)",
            outcome(port.list_by_tag_current("skill".to_string(), over).await),
            outcome(store.list_by_tag_current("skill".to_string(), over).await),
        ),
        (
            "list_all_page(limit>MAX)",
            outcome(port.list_all_page(over, 0).await),
            outcome(store.list_all_page(over, 0).await),
        ),
        (
            "list_all_current(limit>MAX)",
            outcome(port.list_all_current(over).await),
            outcome(store.list_all_current(over).await),
        ),
        (
            "search_fulltext_ids(limit>MAX)",
            outcome(port.search_fulltext_ids("content".to_string(), over).await),
            outcome(store.search_fulltext_ids("content".to_string(), over).await),
        ),
    ];
    for (label, via_port, via_inherent) in &over_cases {
        assert_eq!(via_port, via_inherent, "{label} 端口与固有方法分叉");
        assert!(
            via_port.contains("SearchLimitExceeded"),
            "{label} 必须 fail-closed 落 SearchLimitExceeded，实测 {via_port}"
        );
        assert!(
            via_port.contains(&format!("actual: {over}"))
                && via_port.contains(&format!("max: {MAX_SEARCH_LIMIT}")),
            "{label} 错误载荷必须带 actual/max，实测 {via_port}"
        );
    }

    // ── 空 tag：LIKE 模式 `%" "%` 命中不到任何标签元素 ⇒ 空集（非报错）
    let empty_tag_port = outcome(port.list_by_tag(String::new()).await);
    let empty_tag_inherent = outcome(store.list_by_tag(String::new()).await);
    assert_eq!(empty_tag_port, empty_tag_inherent, "空 tag 两侧分叉");
    assert_eq!(
        empty_tag_port, "Ok([])",
        "空 tag 必须返回空集，实测 {empty_tag_port}"
    );

    // ── 不存在的 entity / entry：锚点空集 + `get` 返回 `None`（非 EntryNotFound）
    let ghost_entity_port = outcome(
        port.list_anchors_by_entity("ghost-entity".to_string())
            .await,
    );
    let ghost_entity_inherent = outcome(
        store
            .list_anchors_by_entity("ghost-entity".to_string())
            .await,
    );
    assert_eq!(
        ghost_entity_port, ghost_entity_inherent,
        "不存在 entity 两侧分叉"
    );
    assert_eq!(ghost_entity_port, "Ok([])", "不存在 entity 必须返回空集");

    let ghost_entry_port = outcome(port.get("ghost-entry".to_string()).await);
    let ghost_entry_inherent = outcome(store.get("ghost-entry".to_string()).await);
    assert_eq!(
        ghost_entry_port, ghost_entry_inherent,
        "不存在 entry 两侧分叉"
    );
    assert_eq!(
        ghost_entry_port, "Ok(None)",
        "不存在 entry 必须返回 Ok(None)"
    );

    // ── 查询串超长：两侧同为 SearchInputTooLong（载荷一致）
    let long_query = "x".repeat(1025);
    let long_port = outcome(port.search_fulltext_ids(long_query.clone(), 10).await);
    let long_inherent = outcome(store.search_fulltext_ids(long_query, 10).await);
    assert_eq!(long_port, long_inherent, "超长查询两侧分叉");
    assert!(
        long_port.contains("SearchInputTooLong"),
        "超长查询必须落 SearchInputTooLong，实测 {long_port}"
    );
}

/// `list_anchors_by_entity` 的**上限行为变更**（ADR-369）：施加 `DEFAULT_LIST_LIMIT`。
///
/// # WHY 单独断言
/// 施加前该方法**无上限**（`FROM anchors WHERE entity_id = ?1 ORDER BY created_at ASC`
/// 无 `LIMIT`），大库下一次读回某实体的全部锚点。施加后与 `list_by_tag` / `list_all`
/// 同口径（D-13 有界物化）。这是**可观察行为变更**，必须单独钉住并显式登记：
/// ① 返回条数恰为 `DEFAULT_LIST_LIMIT`；② 端口与固有方法仍逐项相等；
/// ③ 顺序仍为 `created_at ASC`；④ **按层查询仍无上限**（本波次刻意不动，已登记为缺口）。
#[tokio::test]
async fn list_anchors_by_entity_is_bounded_by_default_list_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "read-port-anchor-bound.db");
    let entity = "bound-entity".to_string();

    for index in 0..=DEFAULT_LIST_LIMIT {
        store
            .create_anchor(
                Layer::L5_Knowledge,
                format!("crate-{index}"),
                entity.clone(),
            )
            .await
            .expect("建锚点");
    }

    let port: &dyn WikiReadPort = &store;
    let via_port = port
        .list_anchors_by_entity(entity.clone())
        .await
        .expect("端口 list_anchors_by_entity");
    let via_inherent = store
        .list_anchors_by_entity(entity.clone())
        .await
        .expect("固有 list_anchors_by_entity");

    assert_eq!(
        via_port.len(),
        DEFAULT_LIST_LIMIT,
        "施加上限后必须恰好返回 DEFAULT_LIST_LIMIT 条（夹具共 {} 条）",
        DEFAULT_LIST_LIMIT + 1
    );
    assert_eq!(via_port, via_inherent, "端口与固有方法必须逐项相等");
    assert!(
        via_port.iter().all(|anchor| anchor.entity_id == entity),
        "返回的锚点必须全部属于目标实体"
    );
    assert!(
        via_port
            .windows(2)
            .all(|pair| pair[0].created_at <= pair[1].created_at),
        "截断不得破坏 created_at ASC 顺序"
    );

    // 按层查询**仍无上限**（本波次刻意不动）—— 显式登记该不对称，避免被误读为「已全面有界」。
    let by_layer = store
        .list_anchors_by_layer(Layer::L5_Knowledge)
        .await
        .expect("固有 list_anchors_by_layer");
    assert_eq!(
        by_layer.len(),
        DEFAULT_LIST_LIMIT + 1,
        "按层查询仍无上限（已知缺口，见 ADR-369）"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// 随机 tag / limit / offset / query 组合下端口与固有方法必须等价。
    ///
    /// # 不变量陈述
    /// 对任意（标签、上限、偏移、查询串）组合，端口与固有方法的**结果投影**（含错误变体
    /// 与文案）逐字相等。
    ///
    /// # 违反后果
    /// 端口若对某个参数区间做了与固有方法不同的归一（例如自己 clamp limit、或把越界
    /// 静默截断），固定用例覆盖不到，只有随机组合能暴露。
    #[test]
    fn read_port_matches_inherent_for_random_tag_limit_offset(
        tag in prop::sample::select(vec!["skill", "alpha", "beta", "gamma", "archived", "", "missing"]),
        limit in 0usize..=(MAX_SEARCH_LIMIT + 2),
        offset in 0usize..8,
        query in prop::sample::select(vec!["content", "title", "rp", "zzz", ""]),
    ) {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        // async block 返回 Result 以使 prop_assert! 的 early-return 生效
        let result: Result<(), proptest::test_runner::TestCaseError> = rt.block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let store = open_store(dir.path(), "read-port-proptest.db");
            seed(&store).await;
            let port: &dyn WikiReadPort = &store;
            let tag = tag.to_string();
            let query = query.to_string();

            prop_assert_eq!(
                outcome(port.list_by_tag(tag.clone()).await),
                outcome(store.list_by_tag(tag.clone()).await)
            );
            prop_assert_eq!(
                outcome(port.list_by_tag_bounded(tag.clone(), limit).await),
                outcome(store.list_by_tag_bounded(tag.clone(), limit).await)
            );
            prop_assert_eq!(
                outcome(port.list_by_tag_current(tag.clone(), limit).await),
                outcome(store.list_by_tag_current(tag.clone(), limit).await)
            );
            prop_assert_eq!(
                outcome(port.list_all_page(limit, offset).await),
                outcome(store.list_all_page(limit, offset).await)
            );
            prop_assert_eq!(
                outcome(port.list_all_current(limit).await),
                outcome(store.list_all_current(limit).await)
            );
            prop_assert_eq!(
                outcome(port.search_fulltext_ids(query.clone(), limit).await),
                outcome(store.search_fulltext_ids(query.clone(), limit).await)
            );
            prop_assert_eq!(
                outcome(port.list_anchors_by_entity(tag.clone()).await),
                outcome(store.list_anchors_by_entity(tag.clone()).await)
            );
            Ok(())
        });
        result?;
    }
}
