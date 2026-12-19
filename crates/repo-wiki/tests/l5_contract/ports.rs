//! 主题一：端口语义 —— trait object 静态面 + **序列/并发**等价。
//!
//! # 与 `l5_port_contract` 的分工（不重复）
//! `l5_port_contract` 逐**方法**做单点对拍：每个方法各开一对独立库、调一次、比一次。
//! 本模块锁的是它**结构上覆盖不到**的三类性质：
//!
//! 1. **静态 auto-trait 面**：`Arc<dyn Port>` 必须同时满足 `Send + Sync + 'static`。
//!    L10 组合根把三面塞进 `Arc<L5Ports>` 并跨 `tokio::spawn` 传递；任一侧 trait
//!    掉一个 supertrait 或引入非 `'static` 借用，组合根会在**装配期**编译失败，
//!    而单点对拍（`&dyn` 借用形态）完全测不到这一面。
//! 2. **序列等价**：同一**输入序列**（含成功 / 失败 / 幂等重放 / 二次归档 / 悬空
//!    锚点等状态相关调用）经端口与固有方法执行，**输出序列逐项相等**（含错误变体
//!    与文案）。单点对拍每次都从干净状态出发，因此测不到「前一步的副作用是否被
//!    后一步以相同方式观察到」——而端口实现一旦在某个方法里漏了副作用转发，
//!    恰好只在**跨方法序列**里显形。
//! 3. **并发收敛**：N 个并发写经端口与固有方法，最终**计数与索引 epoch 收敛到同一
//!    值**。这是不变量（与交错无关），不是时序断言。
//!
//! # 确定性
//! 序列用例是**固定脚本**（无随机、无 sleep）；并发用例只断言**终态守恒量**
//! （`count` / `epoch`），不断言任何中间顺序。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::sync::Arc;

use nexus_contracts::domain::{Quest, Task, ThinkingMode};
use nexus_contracts::knowledge::{IdempotencyKey, WikiEntryId};
use nexus_contracts::task::TaskStatus;
use repo_wiki::ports::{IndexState, WikiLifecyclePort, WikiWritePort};
use repo_wiki::{ArchiveReason, IscmAnchor, Layer, WikiEntry, WikiError, WikiStore};

use crate::support::{entry, entry_with_dim, open_store, sensitive_entry, DIM};

/// 静态 auto-trait 断言 —— `dyn Port` 必须 `Send + Sync + 'static`。
///
/// WHY 写成泛型函数而非 `Arc<dyn Port>` 变量：变量只证明「能构造」，
/// 泛型约束证明「满足 L10 组合根跨 `tokio::spawn` 传递所需的全部 auto-trait」。
fn assert_send_sync_static<T: Send + Sync + 'static + ?Sized>() {}

/// 锚点投影 —— 剔除按调用时刻生成的 `anchor_id` 与时间戳。
fn anchor_projection(anchor: &IscmAnchor) -> String {
    format!(
        "layer={:?}, crate_name={}, entity_id={}, is_dangling={}",
        anchor.layer, anchor.crate_name, anchor.entity_id, anchor.is_dangling
    )
}

/// 错误面统一投影 —— `Debug` 带变体名与载荷，`Display` 带文案，两者同时比对。
fn err_outcome(error: &WikiError) -> String {
    format!("Err(debug={error:?}; display={error})")
}

/// 结果投影 —— `Ok` 比 `Debug`，`Err` 比「变体 + 文案」。
fn outcome<T: std::fmt::Debug>(result: Result<T, WikiError>) -> String {
    match result {
        Ok(value) => format!("Ok({value:?})"),
        Err(error) => err_outcome(&error),
    }
}

/// 条目投影 —— 剔除按写入时刻生成的 `created_at` / `updated_at`。
///
/// WHY 需要：`resolve_anchor` 回读的是**落库后**的条目，两侧各自经历归档等写操作，
/// 时间戳由各自写线程按调用时刻生成，直接比 `Debug` 会恒假。投影只剔除这两个
/// **按设计不可复现**的字段，其余（标识 / 标题 / 正文 / 标签 / 维度 / 时间态）全量比对。
fn entry_projection(entry: &WikiEntry) -> String {
    format!(
        "entry_id={}, title={}, content={}, tags={:?}, dim={}, is_current={}, is_historical={}",
        entry.entry_id,
        entry.title,
        entry.content,
        entry.tags,
        entry.embedding.len(),
        entry.is_current(),
        entry.is_historical()
    )
}

/// `resolve_anchor` 结果投影。
///
/// - `Ok` 走条目投影（剔除时间戳）；
/// - `AnchorDangling` 的 payload 内嵌 **anchor_id**，而两侧的锚点由各自写线程生成
///   （UUIDv7）⇒ 必然不同，只比对**变体 + 稳定文案**；
/// - 其余错误走「变体 + 文案」双串。
fn resolved_outcome(result: Result<WikiEntry, WikiError>) -> String {
    match result {
        Ok(entry) => format!("Ok({})", entry_projection(&entry)),
        Err(error @ WikiError::AnchorDangling(_)) => {
            assert!(
                error.to_string().contains("marked dangling"),
                "悬空锚点错误必须带稳定文案: {error}"
            );
            "Err(AnchorDangling; marked dangling)".to_string()
        }
        Err(error) => err_outcome(&error),
    }
}

fn quest(quest_id: &str) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: "L5 契约套件 Quest".into(),
        tasks: vec![
            Task {
                task_id: "t-0".into(),
                description: "已完成任务 0".into(),
                status: TaskStatus::Completed,
                dependencies: vec![],
            },
            Task {
                task_id: "t-1".into(),
                description: "已完成任务 1".into(),
                status: TaskStatus::Completed,
                dependencies: vec![],
            },
        ],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

/// 两个同输入的独立 store：左走端口，右走固有方法。
struct Pair {
    _dir: tempfile::TempDir,
    port_store: WikiStore,
    inherent_store: WikiStore,
}

fn open_pair() -> Pair {
    let dir = tempfile::tempdir().expect("tempdir");
    Pair {
        port_store: open_store(dir.path(), "port.db"),
        inherent_store: open_store(dir.path(), "inherent.db"),
        _dir: dir,
    }
}

/// 端口 trait object 必须满足 L10 组合根跨任务传递所需的全部 auto-trait。
///
/// # 违反后果
/// `L5Ports` 由单个 `Arc<WikiStore>` 派生三面并被 `tokio::spawn` 的任务持有；
/// 任一端口 trait 失去 `Send`/`Sync` 或带上非 `'static` 借用，组合根会在装配期
/// 编译失败，而所有单点对拍测试仍然全绿。
#[test]
fn port_trait_objects_are_send_sync_and_static() {
    assert_send_sync_static::<dyn WikiWritePort>();
    assert_send_sync_static::<dyn WikiLifecyclePort>();
    // 快照类型必须可自由跨层传递与比较（`IndexState` 不含内部 `Arc`）。
    assert_send_sync_static::<IndexState>();
}

/// `Arc<dyn Port>` 形态必须真的能跨 `tokio::spawn` 传递并跑通一次写面调用。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arc_dyn_port_survives_a_spawned_task() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "spawn.db");
    let write: Arc<dyn WikiWritePort> = Arc::new(store.clone());
    let lifecycle: Arc<dyn WikiLifecyclePort> = Arc::new(store.clone());

    let moved = Arc::clone(&write);
    let handle = tokio::spawn(async move { moved.insert(entry("e-spawn")).await });
    handle.await.expect("任务必须完成").expect("写入必须成功");

    assert_eq!(
        lifecycle.index_state().epoch,
        1,
        "跨任务写入的派生 epoch 必须对生命周期端口可见"
    );
}

/// 同一**输入序列**经端口与固有方法执行 ⇒ 输出序列逐项相等（含错误类型与文案）。
///
/// # 序列设计（覆盖状态相关语义）
/// ① insert 新条目 ⇒ `Ok`；
/// ② 同一 entry_id 再次 insert（UPSERT）⇒ `Ok`（写面副作用仍前移 epoch）；
/// ③ 维度不符 ⇒ `Err(InvalidEmbedding)`；
/// ④ `upsert_current` 首写 ⇒ 回执 `replayed=false`；
/// ⑤ 同键同请求重放 ⇒ 回执 `replayed=true`（**零副作用**）；
/// ⑥ 首次归档 ⇒ `changed=true`；
/// ⑦ 二次归档 ⇒ `changed=false`（状态相关，单点对拍测不到）；
/// ⑧ 删除存在条目 ⇒ `Ok`；
/// ⑨ 删除不存在条目 ⇒ `Ok`（幂等）；
/// ⑩ 创建锚点 ⇒ 投影相等；
/// ⑪ 解析锚点 ⇒ 条目相等；
/// ⑫ 标记悬空 ⇒ `Ok`；
/// ⑬ 悬空后再解析 ⇒ `Err(AnchorDangling)`（**前一步副作用被后一步观察到**）；
/// ⑭ 含敏感条目的批 ⇒ 整批 `Err(SensitiveContent)`；
/// ⑮ `ingest_quest` ⇒ 回执相等。
///
/// # 违反后果
/// 端口实现若在任一方法里漏转发副作用（epoch / 归档态 / 悬空标记 / 幂等回执），
/// 序列会在**后续步骤**上分叉，而逐方法单点对拍（每步都从干净状态出发）恒绿。
#[tokio::test]
async fn port_and_inherent_agree_on_a_stateful_call_sequence() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;
    let inherent = &pair.inherent_store;

    let mut port_steps: Vec<String> = Vec::new();
    let mut inherent_steps: Vec<String> = Vec::new();
    macro_rules! step {
        ($port_expr:expr, $inherent_expr:expr) => {{
            port_steps.push($port_expr);
            inherent_steps.push($inherent_expr);
        }};
    }

    // ① 新条目
    let seq1_first = entry("seq-1");
    step!(
        outcome(port.insert(seq1_first.clone()).await),
        outcome(inherent.insert(seq1_first).await)
    );
    // ② UPSERT 同一 entry_id
    let seq1_second = entry("seq-1");
    step!(
        outcome(port.insert(seq1_second.clone()).await),
        outcome(inherent.insert(seq1_second).await)
    );
    // ③ 维度不符
    let bad_dim = entry_with_dim("seq-bad", DIM - 1);
    step!(
        outcome(port.insert(bad_dim.clone()).await),
        outcome(inherent.insert(bad_dim).await)
    );
    // ④ upsert_current 首写
    let key = IdempotencyKey::new("seq-key");
    let seq2_first = entry("seq-2");
    step!(
        outcome(port.upsert_current(seq2_first.clone(), key.clone()).await),
        outcome(
            inherent
                .upsert_current(seq2_first.clone(), key.clone())
                .await
        )
    );
    // ⑤ 同键**同请求**重放（零副作用回执）。
    // WHY 必须复用同一个条目对象：写线程按 `serde_json::to_vec(&entry)` 求请求摘要，
    // 时间戳也在摘要内 —— 重新构造的条目会被判为「请求内容已变化」而落
    // `IdempotencyConflict`（那是正确行为，不是缺陷）。
    step!(
        outcome(port.upsert_current(seq2_first.clone(), key.clone()).await),
        outcome(inherent.upsert_current(seq2_first, key.clone()).await)
    );
    // ⑥ 首次归档
    let id = WikiEntryId::new("seq-2");
    step!(
        outcome(port.archive(id.clone(), ArchiveReason::Explicit).await),
        outcome(inherent.archive(id.clone(), ArchiveReason::Explicit).await)
    );
    // ⑦ 二次归档（状态相关）
    step!(
        outcome(port.archive(id.clone(), ArchiveReason::Superseded).await),
        outcome(
            inherent
                .archive(id.clone(), ArchiveReason::Superseded)
                .await
        )
    );
    // ⑧ 删除存在条目
    step!(
        outcome(port.delete("seq-1".to_string()).await),
        outcome(inherent.delete("seq-1".to_string()).await)
    );
    // ⑨ 删除不存在条目（幂等）
    step!(
        outcome(port.delete("seq-ghost".to_string()).await),
        outcome(inherent.delete("seq-ghost".to_string()).await)
    );
    // ⑩ 创建锚点（两侧 anchor_id 不同 ⇒ 投影比对）
    let port_anchor = port
        .create_anchor(
            Layer::L9_Quest,
            "repo-wiki".to_string(),
            "seq-2".to_string(),
        )
        .await
        .expect("端口建锚点");
    let inherent_anchor = inherent
        .create_anchor(
            Layer::L9_Quest,
            "repo-wiki".to_string(),
            "seq-2".to_string(),
        )
        .await
        .expect("固有建锚点");
    port_steps.push(format!("Ok({})", anchor_projection(&port_anchor)));
    inherent_steps.push(format!("Ok({})", anchor_projection(&inherent_anchor)));
    // ⑪ 解析锚点
    step!(
        resolved_outcome(port.resolve_anchor(port_anchor.anchor_id).await),
        resolved_outcome(inherent.resolve_anchor(inherent_anchor.anchor_id).await)
    );
    // ⑫ 标记悬空
    step!(
        outcome(port.mark_dangling(port_anchor.anchor_id).await),
        outcome(inherent.mark_dangling(inherent_anchor.anchor_id).await)
    );
    // ⑬ 悬空后再解析（依赖 ⑫ 的副作用）
    step!(
        resolved_outcome(port.resolve_anchor(port_anchor.anchor_id).await),
        resolved_outcome(inherent.resolve_anchor(inherent_anchor.anchor_id).await)
    );
    // ⑭ 含敏感条目的批（整批拒绝）
    let dirty = vec![entry("seq-ok"), sensitive_entry("seq-secret")];
    step!(
        outcome(port.insert_batch(dirty.clone()).await),
        outcome(inherent.insert_batch(dirty).await)
    );
    // ⑮ Quest 原子沉淀
    let input = quest("q-seq");
    step!(
        outcome(port.ingest_quest(&input).await),
        outcome(inherent.ingest_quest(&input).await)
    );

    assert_eq!(
        port_steps.len(),
        15,
        "序列步数漂移（脚本被改动而未同步断言）"
    );
    for (index, (left, right)) in port_steps.iter().zip(inherent_steps.iter()).enumerate() {
        assert_eq!(
            left,
            right,
            "第 {} 步端口与固有方法分叉：port={left} inherent={right}",
            index + 1
        );
    }
    assert!(
        port_steps[2].contains("InvalidEmbedding"),
        "维度不符必须落 InvalidEmbedding，实测 {}",
        port_steps[2]
    );
    assert!(
        port_steps[4].contains("replayed: true"),
        "同键重放必须回执 replayed=true，实测 {}",
        port_steps[4]
    );
    assert!(
        port_steps[12].contains("AnchorDangling"),
        "悬空后再解析必须落 AnchorDangling，实测 {}",
        port_steps[12]
    );
    assert!(
        port_steps[13].contains("SensitiveContent"),
        "敏感批必须整批拒绝，实测 {}",
        port_steps[13]
    );
}

/// 序列跑完后的**终态**也必须一致（计数 + 索引状态快照）。
#[tokio::test]
async fn port_and_inherent_converge_to_the_same_terminal_state() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;
    let port_lifecycle: &dyn WikiLifecyclePort = &pair.port_store;
    let inherent_lifecycle: &dyn WikiLifecyclePort = &pair.inherent_store;

    for id in ["term-0", "term-1", "term-2"] {
        port.insert(entry(id)).await.expect("端口写入");
        pair.inherent_store
            .insert(entry(id))
            .await
            .expect("固有写入");
    }
    port.delete("term-1".to_string()).await.expect("端口删除");
    pair.inherent_store
        .delete("term-1".to_string())
        .await
        .expect("固有删除");

    assert_eq!(
        pair.port_store.count().await.expect("count"),
        pair.inherent_store.count().await.expect("count"),
        "序列终态条目数必须一致"
    );
    assert_eq!(
        port_lifecycle.index_state(),
        inherent_lifecycle.index_state(),
        "序列终态索引状态快照必须一致"
    );
    assert_eq!(
        port_lifecycle.index_state().epoch,
        4,
        "3 次 insert + 1 次 delete 必须前移 4 次 epoch"
    );
}

/// N 个并发写经端口与固有方法 ⇒ 终态守恒量收敛到同一值。
///
/// # 为什么不变量而非时序
/// 并发写的**交错顺序**不可预测，但「N 个互不相同的 entry_id 全部落库」与
/// 「epoch 恰好前移 N 次」在任意交错下都成立；两侧收敛到同一终态即证明端口在
/// 并发面与固有方法等价。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_port_writes_converge_to_the_inherent_terminal_state() {
    const N: usize = 12;

    let pair = open_pair();
    let port: Arc<dyn WikiWritePort> = Arc::new(pair.port_store.clone());
    let inherent: Arc<WikiStore> = Arc::new(pair.inherent_store.clone());

    let mut port_tasks = tokio::task::JoinSet::new();
    let mut inherent_tasks = tokio::task::JoinSet::new();
    for index in 0..N {
        let port = Arc::clone(&port);
        port_tasks.spawn(async move { port.insert(entry(&format!("conc-{index}"))).await });
        let inherent = Arc::clone(&inherent);
        inherent_tasks.spawn(async move { inherent.insert(entry(&format!("conc-{index}"))).await });
    }
    while let Some(joined) = port_tasks.join_next().await {
        joined
            .expect("任务不 panic")
            .expect("端口并发写必须全部成功");
    }
    while let Some(joined) = inherent_tasks.join_next().await {
        joined
            .expect("任务不 panic")
            .expect("固有并发写必须全部成功");
    }

    let port_count = pair.port_store.count().await.expect("count");
    let inherent_count = pair.inherent_store.count().await.expect("count");
    assert_eq!(port_count, N as u32, "端口侧必须恰好落库 N 条");
    assert_eq!(port_count, inherent_count, "两侧终态计数必须收敛");

    let port_lifecycle: &dyn WikiLifecyclePort = &pair.port_store;
    let inherent_lifecycle: &dyn WikiLifecyclePort = &pair.inherent_store;
    assert_eq!(
        port_lifecycle.index_state().epoch,
        N,
        "N 次真实新增必须前移 N 次 epoch"
    );
    assert_eq!(
        port_lifecycle.index_state(),
        inherent_lifecycle.index_state(),
        "两侧终态索引状态快照必须收敛"
    );
}

/// 生命周期端口的 `ensure_index` 与 `index_state` 在**并发调用**下必须自洽。
///
/// # 不变量
/// 任意时刻读到的 `IndexState` 都满足 `built == built_epoch.is_some()`；
/// `ensure_index` 返回的快照必须满足 `built_epoch == Some(epoch)`（索引已追平）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lifecycle_index_state_stays_self_consistent_under_concurrency() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(dir.path(), "lifecycle-concurrent.db");
    let lifecycle: Arc<dyn WikiLifecyclePort> = Arc::new(store.clone());
    let write: Arc<dyn WikiWritePort> = Arc::new(store.clone());

    write.insert(entry("lc-0")).await.expect("预置写入");

    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let lifecycle = Arc::clone(&lifecycle);
        tasks.spawn(async move { lifecycle.ensure_index().await });
    }
    while let Some(joined) = tasks.join_next().await {
        let state: IndexState = joined
            .expect("任务不 panic")
            .expect("ensure_index 必须成功");
        assert!(state.built, "ensure_index 返回时索引必须就位: {state:?}");
        assert_eq!(
            state.built_epoch,
            Some(state.epoch),
            "ensure_index 返回时索引必须已追平当前 epoch: {state:?}"
        );
    }

    let observed = lifecycle.index_state();
    assert!(
        observed.built == observed.built_epoch.is_some(),
        "built 与 built_epoch 必须同真同假: {observed:?}"
    );
}
