//! Auditor 跨进程缺口契约 —— 「写入跨过了进程边界(SQLite)，事件没有」
//!
//! # 本测试诚实表述的缺口（根因三条）
//!
//! 1. **`event_counts` 是纯进程内状态**：
//!    `efficiency-monitor/src/auditor.rs:248` 的
//!    `event_counts: DashMap<&'static str, u64>` 只存在于当前进程的堆上；
//!    `record_event`(`auditor.rs:334-335`) 的唯一生产调用点是
//!    `chimera-cli/src/experience_loop.rs:279` 的订阅循环。事件经
//!    `EventBus`(tokio broadcast)投递 —— broadcast 通道是进程内对象，
//!    进程退出即消失，不存在任何落盘/重放面。
//!
//! 2. **`spawn_experience_loop` 的唯一生产构造点是 `commands/tui.rs:237`**：
//!    也就是说 one-shot 的 `chimera wiki --ingest` 进程内**根本不存在 auditor**
//!    （该命令面只经 `WorkflowPlane` 开 store，从不装配经验闭环）。
//!    因此进程 A 的写入在进程 A 内既无 auditor 也无跨进程出口。
//!
//! 3. **L5/L9 → L10 的向上依赖禁令堵死了桥接路径**：
//!    `AGENTS.md:182-191` §2.2 依赖铁律只允许
//!    `L(N) ──event-bus── L(M)`(进程内)与 `L(N) ──mcp-mesh─── L(M)`(跨进程)。
//!    repo-wiki(L5) 不可能向上依赖 efficiency-monitor(L10) 去直接写计数；
//!    而 `WikiUpdated` 的 severity = Normal
//!    (`nexus-events/src/registry.rs:171`) ⇒ 永不进 `FileWalCriticalSink`，
//!    也就没有任何落盘后重放的旁路。
//!
//! # 结论口径
//! 「写入跨过进程边界(SQLite 落盘)⇒ 事件不跨过进程边界(broadcast 纯内存)」。
//! 进程 B 无论何时装配 auditor，都**观测不到**进程 A 已提交的 `WikiUpdated`。
//! 本测试用四条断言把这句话钉成可执行契约，并同时证明「接线本身通畅」，
//! 从而把缺口精确定位在**跨进程边界**而非 auditor 本身。
//!
//! 运行：`cargo test -p chimera-cli --test auditor_cross_process_gap -- --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chimera_cli::experience_loop::spawn_experience_loop;
use event_bus::EventBus;
use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use quest_engine::QuestEngine;
use repo_wiki::{WikiEntry, WikiStore};

/// 进程 A 的 Quest 标识（进程 B 用同一标识做对照，避免误判成"看错库"）。
const QUEST_ID: &str = "quest-auditor-cross-process";

/// 构造 Quest 夹具：1 个 Completed 任务 ⇒ 1 摘要条目 + 1 任务条目 = 2 条目。
fn quest_fixture() -> Quest {
    Quest {
        quest_id: QUEST_ID.into(),
        title: "auditor 跨进程缺口契约".into(),
        tasks: vec![Task {
            task_id: "t-1".into(),
            description: "已完成任务：验证 WikiUpdated 是否跨进程进入 auditor".into(),
            status: TaskStatus::Completed,
            dependencies: Vec::new(),
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn write_quest_json(dir: &Path) -> PathBuf {
    let path = dir.join("quest.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&quest_fixture()).expect("Quest 序列化失败"),
    )
    .expect("写入 Quest JSON 失败");
    path
}

/// 子进程硬超时（正常 ingest 为秒级；60s 足够覆盖冷启动与慢速 CI）。
const CHILD_TIMEOUT: Duration = Duration::from_secs(60);

/// 等待子进程退出，超时则杀**整棵进程树**并 panic。
///
/// # WHY 不能直接 `Command::output()`
/// `output()` 无限等待：若 CLI 因端口/锁/后台任务悬挂，测试会一直挂到 nextest
/// 全局超时，且拿不到可诊断信息。这里轮询 `try_wait`，超时后：
/// - Windows：`taskkill /PID <pid> /T /F`（`/T` 含子进程）；
/// - 其他平台：`child.kill()`（测试进程自身通常不再派生后代）。
///
/// 注意：`taskkill` 对「已退出 PID」返回非零属竞争窗口，不影响后续 `wait`；
/// 此处不因 taskkill 自身退出码二次 panic，只保留其输出用于诊断。
fn wait_with_timeout(mut child: Child, context: &str) -> std::process::ExitStatus {
    let deadline = Instant::now() + CHILD_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait 失败") {
            return status;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    #[cfg(windows)]
    let kill_detail = format!(
        "{:?}",
        Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .output()
    );
    #[cfg(not(windows))]
    let kill_detail = match child.kill() {
        Ok(()) => "SIGKILL sent".to_string(),
        Err(error) => format!("child.kill() failed: {error}"),
    };

    let _ = child.wait();
    panic!("{context}：子进程在 {CHILD_TIMEOUT:?} 内未退出，已强制终止。kill 结果：{kill_detail}");
}

/// 启动 ingest 子进程（显式 `spawn`，以便超时强杀），stdout/stderr 落文件。
///
/// 落文件而非 `piped`：无需并发读管道，避免 CLI 日志较多时管道缓冲区写满导致
/// 子进程阻塞、超时误杀；失败时再读回日志作为断言证据。
fn spawn_ingest(
    quest_path: &Path,
    db_path: &Path,
    home: &Path,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Child {
    let stdout = File::create(stdout_path).expect("创建子进程 stdout 日志失败");
    let stderr = File::create(stderr_path).expect("创建子进程 stderr 日志失败");
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("wiki")
        .args(["--ingest", quest_path.to_str().expect("路径转 str 失败")])
        .arg("--json")
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("RUST_LOG", "error")
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("执行 chimera wiki --ingest 失败")
}

/// 读取 auditor 快照里的 `WikiUpdated` 计数（缺键 = 0）。
fn wiki_updated_count(auditor: &efficiency_monitor::RuntimeAuditor) -> u64 {
    auditor
        .snapshot()
        .event_counts
        .get("WikiUpdated")
        .copied()
        .unwrap_or(0)
}

/// 跨进程缺口契约：
/// 进程 A（one-shot `chimera wiki --ingest`）真实落盘 → 进程 B（本测试进程）
/// 装配 `spawn_experience_loop` 后 auditor 的 `WikiUpdated` 计数恒为 0。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wiki_write_crosses_process_boundary_but_event_does_not() {
    // ── 隔离环境：子进程与本进程的 HOME/USERPROFILE 都指向临时目录 ──────────
    // `spawn_experience_loop` 会经 `experience_db_path()`
    // （`experience_loop.rs:132-139`，读 HOME/USERPROFILE）写
    // `~/.chimera/experience_cards.db`；不隔离会污染真实 home。
    let work = tempfile::tempdir().expect("创建工作临时目录失败");
    let home = tempfile::tempdir().expect("创建隔离 HOME 目录失败");
    let db_path = work.path().join("wiki.db");
    let quest_path = write_quest_json(work.path());

    std::env::set_var("HOME", home.path());
    std::env::set_var("USERPROFILE", home.path());

    // ══════════════════════════════════════════════════════════════════════
    // 断言 1：进程 A 真实落地（防空测 —— 缺口结论必须建立在"确实写了"之上）
    // ══════════════════════════════════════════════════════════════════════
    let stdout_path = work.path().join("process-a.stdout.log");
    let stderr_path = work.path().join("process-a.stderr.log");
    let child = spawn_ingest(
        &quest_path,
        &db_path,
        home.path(),
        &stdout_path,
        &stderr_path,
    );
    let status = wait_with_timeout(child, "断言 1：进程 A ingest");

    assert!(
        status.success(),
        "断言 1 失败：进程 A 的 `chimera wiki --ingest` 必须成功落地（防空测前提），\
         实际退出码 {status:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&std::fs::read(&stdout_path).unwrap_or_default()),
        String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default()),
    );

    let store_a = WikiStore::open(&db_path).expect("打开进程 A 落盘的 WikiStore 失败");
    let count_a = store_a.count().await.expect("统计条目失败");
    assert_eq!(
        count_a, 2,
        "断言 1 失败：进程 A 应落 2 条条目（1 Quest 摘要 + 1 Completed 任务条目），实际 {count_a}"
    );

    let summary = store_a
        .get(QUEST_ID.to_string())
        .await
        .expect("读取 Quest 摘要条目失败");
    assert!(
        summary.is_some(),
        "断言 1 失败：进程 A 应落 Quest 摘要条目 entry_id={QUEST_ID}"
    );

    let anchors = store_a
        .list_anchors_by_entity(QUEST_ID.to_string())
        .await
        .expect("查询 Quest 锚点失败");
    assert!(
        !anchors.is_empty(),
        "断言 1 失败：进程 A 应为 entity_id={QUEST_ID} 至少建 1 个 ISCM 锚点"
    );

    let resolved = store_a
        .resolve_anchor(anchors[0].anchor_id)
        .await
        .expect("断言 1 失败：进程 A 的 Quest 锚点必须可解析");
    assert_eq!(
        resolved.entry_id, QUEST_ID,
        "断言 1 失败：Quest 锚点应解析到摘要条目"
    );

    println!(
        "[断言1] 进程 A 落地确认：rc=0, count={count_a}, anchors={}, resolved.entry_id={}",
        anchors.len(),
        resolved.entry_id
    );

    // ══════════════════════════════════════════════════════════════════════
    // 断言 2：进程 B 的 auditor 计数恒 0（进程 A 的写入不得跨进程进入）
    // ══════════════════════════════════════════════════════════════════════
    let bus_b = EventBus::new();
    let engine = Arc::new(QuestEngine::new(bus_b.clone()));
    let handles = spawn_experience_loop(
        bus_b.clone(),
        Arc::clone(&engine),
        false,
        chimera_cli::tool_plane::shared_sandbox_owner(),
        chimera_cli::composition::EvolutionFeedbackPlane::for_test(),
    )
    .await
    .expect("进程 B 装配经验闭环失败");

    // 给订阅循环一次调度机会（若真存在跨进程投递面，此处应已可见）。
    tokio::time::sleep(Duration::from_millis(300)).await;

    let after_spawn = wiki_updated_count(&handles.auditor);
    assert_eq!(
        after_spawn, 0,
        "断言 2 失败：进程 A 的写入不得跨进程进入进程 B 的 auditor（事件是纯进程内 broadcast）。\
         实测 WikiUpdated 计数 = {after_spawn}；若 > 0 说明存在本测试未登记的跨进程事件桥，\
         必须先查明再改结论。"
    );
    println!("[断言2] 进程 B 装配 auditor 后 WikiUpdated 计数 = {after_spawn}（预期 0）");

    // ══════════════════════════════════════════════════════════════════════
    // 断言 3：重开同一 DB 并注入 bus 不会补发历史事件
    // ══════════════════════════════════════════════════════════════════════
    let store_b = WikiStore::open(&db_path)
        .expect("进程 B 重开同一 DB 失败")
        .with_event_bus(bus_b.clone());

    let count_b = store_b.count().await.expect("进程 B 统计条目失败");
    assert_eq!(
        count_b, 2,
        "断言 3 失败：进程 B 重开同一 DB 应读到进程 A 的 2 条条目（写入确实跨过了进程边界），\
         实际 {count_b}"
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let after_reopen = wiki_updated_count(&handles.auditor);
    assert_eq!(
        after_reopen, 0,
        "断言 3 失败：进程 A 的写入不得跨进程进入进程 B 的 auditor（事件是纯进程内 broadcast）。\
         重开同一 DB 并注入 bus 后计数应仍为 0（无历史事件重放面），实测 {after_reopen}。"
    );
    println!(
        "[断言3] 进程 B 重开同一 DB：count={count_b}（写入跨进程），WikiUpdated 计数 = {after_reopen}（事件不跨进程）"
    );

    // ══════════════════════════════════════════════════════════════════════
    // 断言 4：进程内对照（证明接线本身通畅，缺口只在跨进程边界）
    // ══════════════════════════════════════════════════════════════════════
    // 用 with_event_bus 的 store 在**进程 B 内**写一条条目 —— 若 auditor 计数
    // 仍为 0，则缺口不止在跨进程边界，auditor 本身可能未工作，结论需推翻。
    let control_entry = WikiEntry::new(
        "proc-b-control-entry",
        "进程内对照条目",
        "进程 B 内经 with_event_bus 的 store 写入，用于证明 WikiUpdated 投递链路本身通畅",
        vec!["auditor-cross-process".into()],
        vec![0.0_f32; 512],
    );
    store_b
        .insert(control_entry)
        .await
        .expect("断言 4 失败：进程 B 进程内写入对照条目失败");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut in_process = 0_u64;
    while Instant::now() < deadline {
        in_process = wiki_updated_count(&handles.auditor);
        if in_process >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        in_process >= 1,
        "断言 4 失败：进程内对照失败 —— 缺口可能不只在跨进程边界，auditor 本身可能未工作。\
         进程 B 内经 with_event_bus 的 store 写入后，轮询 5s 仍未见 WikiUpdated 计数 ≥ 1（实测 {in_process}）。\
         这意味着本文件对「缺口只在跨进程边界」的结论不成立，必须先排查 \
         store.with_event_bus / publish_wiki_updated / auditor 订阅循环三段接线。"
    );
    println!("[断言4] 进程内对照成功：WikiUpdated 计数 = {in_process}（≥1 ⇒ 接线通畅，缺口仅在跨进程边界）");

    // ── 生命周期收尾：abort 所有后台任务，避免测试进程悬挂 ────────────────
    for handle in handles.join_handles {
        handle.abort();
    }
}
