//! Auditor 跨进程边界场景 —— 同库多进程 / 异常终止 / 慢消费者 / 进程内等价路径
//!
//! # 与 `auditor_cross_process_gap.rs` 的分工
//! 那份文件把**缺口**钉成可执行契约（「写入跨过进程边界(SQLite)，事件没有」）；
//! 本文件补齐 ADR-357 遗留待办「真实 CLI ingest 审计计数」的**四类边界场景**，
//! 把「缺口刻画」推进到「场景可执行」。
//!
//! # 四个场景与通过标准
//! | 场景 | 通过标准 |
//! |------|----------|
//! | S1 进程内等价路径 | auditor 的 `WikiUpdated` 计数 **==** bus 实际投递数，且 > 0 |
//! | S2 同库多进程 | 每个 Quest 的条目**全有或全无**（无半提交）；成功进程数 ≥ 2/3；总计数 == 完整落库的 Quest 数 × 2 |
//! | S3 异常终止原子性 | 被 kill 的子进程**不留半提交**：计数 ∈ {0, 全量}；`PRAGMA integrity_check` = ok；无撕裂行 |
//! | S4 慢消费者欠计可观测 | 欠计确实发生（auditor 计数 < 发布数），且缺口被 bus 上报的 `SlowConsumerDropped.lag` 解释 |
//!
//! # 事实基础（全部已核实，见各场景注释）
//! - `ingest_quest` 是**写线程单事务**落库（`repo-wiki/src/store/ingest.rs:101`），
//!   失败整体回滚、原文写明「半提交不可达」（同文件 `:110`）⇒ S2/S3 的「全有或全无」
//!   是**库层契约**，不是测试运气；
//! - 条目 ID 规则：摘要条目 = `quest_id`，Completed Task 条目 = `{quest_id}::{task_id}`
//!   （`repo-wiki/src/store/ingest.rs:61-63`）；
//! - rusqlite 0.41.1 默认 `sqlite3_busy_timeout(db, 5000)`
//!   （`rusqlite-0.41.1/src/inner_connection.rs:90`）⇒ 同库多进程写入会**串行等待**
//!   最多 5s 而不是立刻 SQLITE_BUSY，这是 S2 可行的前提；
//! - `WikiUpdated` 的 severity = Normal（`nexus-events/src/registry.rs:171`）⇒ 不进
//!   Critical mpsc 旁路、不落盘，跨进程无事件通道（`auditor_cross_process_gap.rs` 已钉）。
//!
//! # 为何不做「跨进程通信超时」场景
//! 仓库内**不存在**跨进程事件通道：事件面是纯进程内 `tokio::broadcast`
//! （`event-bus/src/bus/subscribe.rs:229`）。没有通道就没有「超时」这个概念 ——
//! 构造它只能测自己写的胶水。按**范畴错误**登记不实现。
//!
//! 运行：`cargo test -p chimera-cli --test auditor_cross_process_scenarios -- --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chimera_cli::experience_loop::spawn_experience_loop;
use efficiency_monitor::RuntimeAuditor;
use event_bus::{EventBus, EventBusError};
use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use nexus_events::{EventMetadata, NexusEvent};
use quest_engine::QuestEngine;
use repo_wiki::{WikiEntry, WikiStore};

/// S1：进程内写入条目数（每次 `insert` 至少发布 1 个 `WikiUpdated`）。
const IN_PROCESS_WRITES: usize = 5;

/// S2：同库并发子进程数。
const CONCURRENT_PROCESSES: usize = 3;

/// S2：单个 Quest 沉淀后的条目数（1 摘要 + 1 Completed Task）。
const ENTRIES_PER_QUEST: usize = 2;

/// S3：被 kill 的子进程写入的 Task 数（落库后应为 1 摘要 + N 个 Task 条目）。
const KILLED_QUEST_TASKS: usize = 2_000;

/// 向量维度（与 `WikiConfig::with_path` 的 `vector_dim = 512` 对齐）。
const DIM: usize = 512;

/// 构造 Quest 夹具：`task_count` 个 Completed Task。
///
/// # 参数
/// - `quest_id`：Quest 标识（同时决定条目 ID 前缀）；
/// - `task_count`：Completed Task 数（Task ID = `t-{i}`）。
///
/// # 返回
/// 每个 Task 均 `Completed` ⇒ ingest 后应产出 `1 + task_count` 条条目。
fn quest_fixture(quest_id: &str, task_count: usize) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: format!("auditor 跨进程场景 {quest_id}"),
        tasks: (0..task_count)
            .map(|i| Task {
                task_id: format!("t-{i}"),
                description: format!("任务 {i}：{quest_id} 的第 {i} 个已完成任务"),
                status: TaskStatus::Completed,
                dependencies: Vec::new(),
            })
            .collect(),
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

/// 把 Quest 夹具写成 JSON 文件（`chimera wiki --ingest <path>` 的输入）。
///
/// # 参数
/// - `dir`：输出目录；
/// - `quest_id`：Quest 标识；
/// - `task_count`：Completed Task 数。
///
/// # 返回
/// 写入的 JSON 文件路径。
fn write_quest_json(dir: &Path, quest_id: &str, task_count: usize) -> PathBuf {
    let path = dir.join(format!("{quest_id}.json"));
    std::fs::write(
        &path,
        serde_json::to_vec(&quest_fixture(quest_id, task_count)).expect("Quest 序列化失败"),
    )
    .expect("写入 Quest JSON 失败");
    path
}

/// 读 auditor 快照里的 `WikiUpdated` 计数（缺键 = 0）。
///
/// # 参数
/// - `auditor`：审计器句柄。
///
/// # 返回
/// auditor 观察到的 `WikiUpdated` 事件数。
fn wiki_updated_count(auditor: &RuntimeAuditor) -> u64 {
    auditor
        .snapshot()
        .event_counts
        .get("WikiUpdated")
        .copied()
        .unwrap_or(0)
}

/// 启动 `chimera wiki --ingest` 子进程（写入指定 DB）。
///
/// # 参数
/// - `quest_path`：Quest JSON 路径；
/// - `db_path`：目标 DB 路径；
/// - `home`：子进程的 HOME（隔离 `~/.chimera` 经验库，避免污染真实 home）。
///
/// # 返回
/// 已启动的子进程句柄（尚未 wait）。
fn spawn_ingest_child(quest_path: &Path, db_path: &Path, home: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("wiki")
        .args([
            "--ingest",
            quest_path.to_str().expect("Quest 路径转 str 失败"),
        ])
        .arg("--json")
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("RUST_LOG", "error")
        .spawn()
        .expect("启动 chimera wiki --ingest 子进程失败")
}

/// 等待子进程退出（放 `spawn_blocking`：`Child::wait` 是阻塞调用，不能占住
/// tokio worker —— 同文件的 S1 需要 worker 跑 auditor 订阅循环）。
///
/// # 参数
/// - `child`：子进程句柄。
///
/// # 返回
/// 子进程的退出状态。
async fn wait_child(child: Child) -> std::process::ExitStatus {
    tokio::task::spawn_blocking(move || {
        // WHY `let mut child`：`Child::wait` 取 `&mut self`，闭包捕获的绑定需可变。
        let mut child = child;
        child.wait().expect("等待子进程退出失败")
    })
    .await
    .expect("spawn_blocking join 失败")
}

/// S1：进程内等价路径 —— auditor 的 `WikiUpdated` 计数必须等于 bus 实际投递数。
///
/// # 锁什么
/// 「auditor 的计数在进程内是**可信的地面真值**」。这是后面三个场景的基线：
/// 若进程内 auditor 计数就已经和 bus 投递数对不上，那么「跨进程看不到」就不能
/// 归因于进程边界，缺口定位会失效。
///
/// # 步骤
/// 1. 装配生产 auditor（`spawn_experience_loop` —— `RuntimeAuditor` 的**唯一**生产
///    构造点，`chimera-cli/src/commands/tui.rs:237`）；
/// 2. 另开一个 bus 订阅者独立统计 `WikiUpdated` 投递数（不经过 auditor）；
/// 3. 进程内写入 [`IN_PROCESS_WRITES`] 条条目；
/// 4. 等 auditor 追平后比对两个计数。
///
/// # 通过标准
/// - bus 投递数 ≥ `IN_PROCESS_WRITES`（防空测：写入确实发布了事件）；
/// - auditor 计数 == bus 投递数（等价路径成立）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_process_auditor_count_matches_bus_delivery_count() {
    // `spawn_experience_loop` 会经 `experience_db_path()`
    // （`experience_loop.rs:132-139`，读 HOME/USERPROFILE）写
    // `~/.chimera/experience_cards.db` ⇒ 隔离到临时目录，避免污染真实 home。
    let home = tempfile::tempdir().expect("创建隔离 HOME 目录失败");
    std::env::set_var("HOME", home.path());
    std::env::set_var("USERPROFILE", home.path());

    let work = tempfile::tempdir().expect("创建工作临时目录失败");
    let db_path = work.path().join("wiki.db");

    let bus = EventBus::new();
    // 独立计数订阅者：不经 auditor，直接数 bus 投递。
    let mut rx = bus.subscribe();
    let engine = Arc::new(QuestEngine::new(bus.clone()));
    let handles = spawn_experience_loop(
        bus.clone(),
        Arc::clone(&engine),
        false,
        chimera_cli::tool_plane::shared_sandbox_owner(),
        chimera_cli::composition::EvolutionFeedbackPlane::for_test(),
    )
    .await
    .expect("装配经验闭环失败");

    let store = WikiStore::open(&db_path)
        .expect("打开 WikiStore 失败")
        .with_event_bus(bus.clone());
    for i in 0..IN_PROCESS_WRITES {
        store
            .insert(WikiEntry::new(
                format!("proc-a-{i}"),
                format!("进程内对照条目 {i}"),
                format!("进程内写入，用于比对 auditor 计数与 bus 投递数（第 {i} 条）"),
                vec!["auditor-cross-process".into()],
                vec![0.0_f32; DIM],
            ))
            .await
            .expect("进程内写入失败");
    }

    // 排空订阅者：数 bus 实际投递的 `WikiUpdated` 条数（与 auditor 相互独立）。
    let mut delivered = 0_u64;
    let drain_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < drain_deadline {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Ok(event)) => {
                if event.type_name() == "WikiUpdated" {
                    delivered += 1;
                }
            }
            Ok(Err(EventBusError::SlowConsumerDropped { .. })) => continue,
            Ok(Err(_)) => break,
            Err(_) => break, // 超时 ⇒ 订阅者已排空
        }
    }

    // 等 auditor 追平（订阅循环是异步任务，与本测试的读计数存在时差）。
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut audited = 0_u64;
    while Instant::now() < deadline {
        audited = wiki_updated_count(&handles.auditor);
        if audited == delivered && delivered > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    println!(
        "[S1] bus 投递 WikiUpdated = {delivered}，auditor 计数 = {audited}（写入 {IN_PROCESS_WRITES} 条）"
    );

    assert!(
        delivered >= IN_PROCESS_WRITES as u64,
        "前置条件未满足：bus 只投递了 {delivered} 个 WikiUpdated（应 ≥ {IN_PROCESS_WRITES}）—— \
         写入没有发布事件，结论会变成空测"
    );
    assert_eq!(
        audited, delivered,
        "进程内等价路径不成立：auditor 计数 {audited} != bus 实际投递数 {delivered} —— \
         缺口就不止在跨进程边界，结论需推翻"
    );

    for handle in handles.join_handles {
        handle.abort();
    }
}

/// S2：同库多进程 —— 多个 `chimera wiki --ingest` 进程并发写同一个 DB。
///
/// # 锁什么
/// 「写入跨过进程边界后仍然全有或全无」。`ingest_quest` 是写线程**单事务**落库
/// （`repo-wiki/src/store/ingest.rs:101`，失败整体回滚、`:110` 明言「半提交不可达」），
/// 跨进程时这条契约必须仍然成立。
///
/// # 步骤
/// 1. 父进程**先**建库（让迁移只跑一次，避免并发迁移互相踩）；
/// 2. 生成 [`CONCURRENT_PROCESSES`] 个 **不同** `quest_id` 的 Quest JSON；
/// 3. 同时启动 [`CONCURRENT_PROCESSES`] 个 `chimera wiki --ingest` 子进程，
///    全部指向**同一个** DB 路径；
/// 4. 逐个等待退出，统计成功数；
/// 5. 打开该 DB，逐个核对每个 Quest 的摘要条目与 Task 条目。
///
/// # 通过标准
/// - 成功子进程数 ≥ 2（证明是真并发而非串行退化；rusqlite 默认 5s busy timeout
///   让并发写串行等待而非立刻失败）；
/// - 同一 Quest 的「摘要 + Task」两条目**要么都在、要么都不在**（无半提交）；
/// - 成功子进程的条目必须在（无丢写）；
/// - 总条目数 == 完整落库的 Quest 数 × [`ENTRIES_PER_QUEST`]（无凭空多出、无重复计数）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_processes_on_one_db_commit_all_or_nothing() {
    let work = tempfile::tempdir().expect("创建工作临时目录失败");
    let home = tempfile::tempdir().expect("创建隔离 HOME 目录失败");
    let db_path = work.path().join("wiki.db");

    // 先建库并跑完迁移 ⇒ 子进程只做纯写入（否则并发迁移可能互相踩）。
    drop(WikiStore::open(&db_path).expect("预建 DB 失败"));

    let mut quests = Vec::new();
    for k in 0..CONCURRENT_PROCESSES {
        let quest_id = format!("quest-concurrent-{k}");
        let path = write_quest_json(work.path(), &quest_id, 1);
        quests.push((quest_id, path));
    }

    // 先全部 spawn 再 wait ⇒ 真正并发。
    let mut children = Vec::new();
    for (_, path) in &quests {
        children.push(spawn_ingest_child(path, &db_path, home.path()));
    }

    let mut succeeded = 0_usize;
    let mut outcomes = Vec::with_capacity(CONCURRENT_PROCESSES);
    for (index, child) in children.into_iter().enumerate() {
        let status = wait_child(child).await;
        let ok = status.success();
        println!("[S2] 子进程 {index} 退出状态 = {status:?}（成功 = {ok}）");
        if ok {
            succeeded += 1;
        }
        outcomes.push(ok);
    }

    let store = WikiStore::open(&db_path).expect("打开并发写入后的 DB 失败");
    let total = store.count().await.expect("统计条目失败");

    let mut fully_landed = 0_usize;
    for (index, (quest_id, _)) in quests.iter().enumerate() {
        let summary_present = store
            .get(quest_id.clone())
            .await
            .expect("读取摘要条目失败")
            .is_some();
        let task_present = store
            .get(format!("{quest_id}::t-0"))
            .await
            .expect("读取 Task 条目失败")
            .is_some();
        println!("[S2] {quest_id}：摘要存在 = {summary_present}，Task 存在 = {task_present}");

        assert_eq!(
            summary_present, task_present,
            "S2 半提交被打破：{quest_id} 的摘要条目与 Task 条目只落了一半 \
             （摘要 = {summary_present}，Task = {task_present}）"
        );
        if outcomes[index] {
            assert!(
                summary_present && task_present,
                "S2 丢写：子进程 {index} 退出成功，但 {quest_id} 的条目不在库里"
            );
        }
        if summary_present {
            fully_landed += 1;
        }
    }

    println!("[S2] 成功子进程 = {succeeded}/{CONCURRENT_PROCESSES}，完整落库 Quest = {fully_landed}，总条目 = {total}");

    assert!(
        succeeded >= 2,
        "并发写入失败过多：成功 {succeeded}/{CONCURRENT_PROCESSES}（应 ≥ 2）—— \
         同库多进程写入未能在 rusqlite 默认 5s busy timeout 内串行完成"
    );
    assert_eq!(
        total,
        (fully_landed * ENTRIES_PER_QUEST) as u32,
        "总条目数与完整落库的 Quest 数不符：总条目 = {total}，完整落库 Quest = {fully_landed} \
         （每个 Quest 应恰好 {ENTRIES_PER_QUEST} 条）"
    );
}

/// S3：异常终止原子性 —— 被 kill 的 `chimera wiki --ingest` 子进程不得留下半提交。
///
/// # 锁什么
/// 「进程被异常终止时，存储层要么全提交、要么全回滚，且不留撕裂行」。
/// `ingest_quest` 的单事务保证（`store/ingest.rs:101`）在**进程被 kill** 时
/// 仍必须成立 —— 这是 WAL + 单事务的崩溃安全承诺，不是「正常退出」才有的性质。
///
/// # 步骤
/// 1. 父进程先建库（迁移只跑一次）；
/// 2. 启动一个写入 [`KILLED_QUEST_TASKS`] 个 Task 的 `chimera wiki --ingest` 子进程；
/// 3. 等到 DB 的 WAL 文件出现（子进程已进入写路径）后立刻 `kill`（Windows 下为
///    TerminateProcess，无清理、无 commit）；
/// 4. 重新打开 DB，做完整性检查与撕裂行检查。
///
/// # 通过标准
/// - `PRAGMA integrity_check` == `ok`；
/// - 无撕裂行（每行 `embedding` BLOB 长度必须 == 512 × 4 字节）；
/// - 条目计数 ∈ {0, 全量}（**半提交不可达**）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_ingest_process_leaves_no_partial_commit() {
    let work = tempfile::tempdir().expect("创建工作临时目录失败");
    let home = tempfile::tempdir().expect("创建隔离 HOME 目录失败");
    let db_path = work.path().join("wiki.db");

    drop(WikiStore::open(&db_path).expect("预建 DB 失败"));

    let quest_id = "quest-killed";
    let quest_path = write_quest_json(work.path(), quest_id, KILLED_QUEST_TASKS);
    let expected_entries = KILLED_QUEST_TASKS + 1; // 摘要 + 每个 Completed Task

    let mut child = spawn_ingest_child(&quest_path, &db_path, home.path());

    // 等 WAL 文件出现 = 子进程已打开 DB 并进入写路径。
    let wal_path = db_path.with_extension("db-wal");
    let wal_deadline = Instant::now() + Duration::from_secs(30);
    while !wal_path.exists() && Instant::now() < wal_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let wal_seen = wal_path.exists();
    // 留一点余量让事务真正开始，再异常终止。
    tokio::time::sleep(Duration::from_millis(20)).await;
    child.kill().expect("kill 子进程失败");
    let status = wait_child(child).await;
    println!("[S3] 子进程被 kill，退出状态 = {status:?}，WAL 已出现 = {wal_seen}");

    // ── 完整性检查 ────────────────────────────────────────────────────────
    let conn = rusqlite::Connection::open(&db_path).expect("打开 DB 做完整性检查失败");
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("执行 PRAGMA integrity_check 失败");
    assert_eq!(
        integrity, "ok",
        "S3 崩溃安全被打破：被 kill 后 DB 完整性检查未通过（integrity_check = {integrity}）"
    );

    let torn: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM entries WHERE length(embedding) != ?1",
            [(DIM * 4) as i64],
            |row| row.get(0),
        )
        .expect("统计撕裂行失败");
    assert_eq!(
        torn,
        0,
        "S3 撕裂行被打破：{torn} 行的 embedding BLOB 长度 != {} 字节（半写行）",
        DIM * 4
    );
    drop(conn);

    // ── 半提交不可达 ──────────────────────────────────────────────────────
    let store = WikiStore::open(&db_path).expect("重新打开 DB 失败");
    let count = store.count().await.expect("统计条目失败");
    println!("[S3] 被 kill 后条目数 = {count}（期望 0 或 {expected_entries}）");

    assert!(
        count == 0 || count == expected_entries as u32,
        "S3 半提交被打破：条目数 = {count}，必须 ∈ {{0, {expected_entries}}} —— \
         ingest_quest 是单事务（store/ingest.rs:101），被 kill 后只能是全回滚或全提交"
    );
}

/// S4：慢消费者欠计可观测 —— auditor 的计数会因慢消费者而欠计，但缺口必须被 bus 报出来。
///
/// # 锁什么
/// 「auditor 的计数**不是**可靠地面真值」。慢消费者场景下 broadcast 通道会丢事件，
/// 生产订阅循环对 `SlowConsumerDropped` 的处理是 `continue`
/// （`chimera-cli/src/experience_loop.rs:280`）—— 即**丢弃了丢弃量**。
/// 本场景证明：欠计确实发生（auditor 计数 < 发布数），且缺口可被 bus 观测到
/// （`SlowConsumerDropped.lag` 报出丢了多少）⇒ 欠计**可被发现**，而不是无声发生。
///
/// # 步骤
/// 1. 建 bus 并订阅一个**不排空**的消费者（典型慢消费者）；
/// 2. 连续发布 `bus 容量 + 512` 个 `WikiUpdated`（必然超出通道容量 ⇒ 必然 Lagged）；
/// 3. 排空订阅者，把收到的 `WikiUpdated` 喂给 auditor（与生产订阅循环同一个
///    `RuntimeAuditor::record_event` 入口）；
/// 4. 比对 auditor 计数、收到条数与 bus 上报的 lag。
///
/// # 通过标准
/// - lag > 0（欠计**可观测**：bus 报出了丢弃量）；
/// - auditor 计数 < 发布数（欠计**确实发生**）；
/// - auditor 计数 + lag ≥ 发布数（缺口被 bus 上报的数量覆盖，不是黑洞）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_consumer_undercount_is_reported_by_the_bus() {
    let bus = EventBus::new();
    let auditor = RuntimeAuditor::new();
    // 慢消费者：订阅后**不**排空，直到发布突发结束。
    let mut rx = bus.subscribe();
    let capacity = bus.capacity();
    let burst = capacity + 512;

    for i in 0..burst {
        bus.publish_blocking(NexusEvent::WikiUpdated {
            metadata: EventMetadata::new("auditor-cross-process-scenarios"),
            wiki_hash: format!("h-{i}"),
            delta: 1,
        })
        .expect("发布 WikiUpdated 失败");
    }

    // 排空：先拿到 Lagged 错误（bus 上报的丢弃量），再收剩余事件。
    let mut received = 0_u64;
    let mut lag = 0_u64;
    loop {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Ok(event)) => {
                if event.type_name() == "WikiUpdated" {
                    // 与生产订阅循环同一个入口（experience_loop.rs:279）。
                    auditor.record_event(&event);
                    received += 1;
                }
            }
            Ok(Err(EventBusError::SlowConsumerDropped { lag: dropped, .. })) => {
                lag = lag.saturating_add(dropped);
                continue;
            }
            Ok(Err(_)) => break,
            Err(_) => break, // 超时 ⇒ 已排空
        }
    }

    let audited = wiki_updated_count(&auditor);
    println!(
        "[S4] 发布 = {burst}（bus 容量 = {capacity}），收到 = {received}，lag = {lag}，auditor 计数 = {audited}"
    );

    assert!(
        lag > 0,
        "前置条件未满足：慢消费者未触发 Lagged（lag = {lag}）—— 发布 {burst} 个事件必须超过 bus 容量 {capacity}"
    );
    assert!(
        audited < burst as u64,
        "欠计未发生：auditor 计数 {audited} == 发布数 {burst} —— 慢消费者场景没有复现"
    );
    assert!(
        audited + lag >= burst as u64,
        "欠计缺口未被 bus 上报覆盖：auditor {audited} + lag {lag} < 发布数 {burst} —— \
         存在既没被审计、也没被 bus 报告的黑洞缺口"
    );
}
