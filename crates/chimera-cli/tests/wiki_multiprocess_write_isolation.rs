//! Wiki 多进程写入隔离 —— 4 个子进程各自独立临时 DB 并发 ingest，互不干扰
//!
//! # 本测试覆盖的异常场景
//! **并发写入隔离**：4 个 one-shot `chimera wiki --ingest` 子进程同时启动，
//! 每个进程指向**自己**的 `wiki-{i}.db`。验证：
//! - 每个库恰好 2 条条目（1 Quest 摘要 + 1 Completed 任务条目）；
//! - 每个库只含**自己**的 Quest（`get("quest-iso-{i}")` 为 `Some`）；
//! - **隔离破窗检测**：对每个 `j != i`，`get("quest-iso-{j}")` **必须**为 `None`
//!   —— 只要有一个库出现别人的 Quest，就说明 DB 路径隔离或配置回退失效；
//! - 每个库为自己的 Quest 建了 ISCM 锚点。
//!
//! # 本波次只登记、不实现的两个场景（诚实边界）
//! 1. **进程异常终止**（子进程被强杀 / 中途崩溃时的半提交与 WAL 恢复）：
//!    全仓**零** `Child::kill` / `taskkill` / `wait_timeout` 先例 —— 没有可抄的
//!    跨平台杀进程 + 超时等待夹具（Windows 下 `Child::kill` 与 POSIX 语义、
//!    退出码口径均不同），本波次不新造该夹具。
//! 2. **订阅侧超时**（订阅者长时间不消费导致 broadcast lag / SlowConsumerDropped）：
//!    该语义属 `event-bus` 的进程内契约，与「多进程写入隔离」不同轴；
//!    且需要构造可控的慢消费者夹具，本波次只登记不实现。
//!
//! 运行：`cargo test -p chimera-cli --test wiki_multiprocess_write_isolation -- --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::{Command, Stdio};

use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use repo_wiki::WikiStore;

/// 并发子进程数量。
const WORKERS: usize = 4;

/// 第 i 个子进程的 Quest 标识（隔离破窗检测的探针键）。
fn quest_id_of(i: usize) -> String {
    format!("quest-iso-{i}")
}

/// 第 i 个子进程的夹具：1 个 Completed 任务 ⇒ 2 条条目 + 2 个锚点。
fn quest_fixture(i: usize) -> Quest {
    Quest {
        quest_id: quest_id_of(i),
        title: format!("多进程写入隔离夹具 #{i}"),
        tasks: vec![Task {
            task_id: "t-1".into(),
            description: format!("子进程 {i} 的已完成任务：验证独立 DB 互不干扰"),
            status: TaskStatus::Completed,
            dependencies: Vec::new(),
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

/// 4 个子进程并发 ingest 各自独立 DB，验证写入互不干扰。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_ingest_into_isolated_dbs_does_not_interfere() {
    // 1 个 tempdir 放 4 份 quest JSON + 4 个 DB；另 1 个 tempdir 作隔离 HOME
    // （子进程可能写 `~/.chimera/*`，不隔离会污染真实 home）。
    let work = tempfile::tempdir().expect("创建工作临时目录失败");
    let home = tempfile::tempdir().expect("创建隔离 HOME 目录失败");

    let mut quest_paths: Vec<PathBuf> = Vec::with_capacity(WORKERS);
    let mut db_paths: Vec<PathBuf> = Vec::with_capacity(WORKERS);
    for i in 0..WORKERS {
        let quest_path = work.path().join(format!("quest-{i}.json"));
        std::fs::write(
            &quest_path,
            serde_json::to_vec(&quest_fixture(i)).expect("Quest 序列化失败"),
        )
        .expect("写入 Quest JSON 失败");
        quest_paths.push(quest_path);
        db_paths.push(work.path().join(format!("wiki-{i}.db")));
    }

    // ── 4 次 spawn()：真正并发（先全部拉起，再逐个 wait）───────────────
    // stdin 置 null：`--ingest` 从文件读 Quest，不读 stdin；置 null 与
    // `Command::output()` 的默认口径一致，杜绝任何交互式 prompt 挂起。
    let mut children = Vec::with_capacity(WORKERS);
    for i in 0..WORKERS {
        let child = Command::new(env!("CARGO_BIN_EXE_chimera"))
            .arg("wiki")
            .args([
                "--ingest",
                quest_paths[i].to_str().expect("路径转 str 失败"),
            ])
            .arg("--json")
            .env("CHIMERA_REPO_WIKI__DB_PATH", &db_paths[i])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("RUST_LOG", "error")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn 第 {i} 个 chimera wiki --ingest 子进程失败: {e}"));
        children.push(child);
    }

    // ── 逐个 wait_with_output()：子进程 rc 必须为 0 ─────────────────────
    for (i, child) in children.into_iter().enumerate() {
        let output = child
            .wait_with_output()
            .unwrap_or_else(|e| panic!("等待第 {i} 个子进程失败: {e}"));
        assert!(
            output.status.success(),
            "第 {i} 个子进程必须 rc=0，实际退出码 {:?}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        println!(
            "[子进程 {i}] rc=0, stdout={}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }

    // ── 逐库验证：自身存在 + 他人零存在（隔离破窗检测）──────────────────
    for (i, db_path) in db_paths.iter().enumerate() {
        let store =
            WikiStore::open(db_path).unwrap_or_else(|e| panic!("打开 wiki-{i}.db 失败: {e}"));

        // ① 条目数 = 2
        let count = store.count().await.expect("统计条目失败");
        assert_eq!(
            count, 2,
            "wiki-{i}.db 应恰有 2 条条目（1 Quest 摘要 + 1 Completed 任务条目），实际 {count}"
        );

        // ② 自己的 Quest 存在
        let own = store
            .get(quest_id_of(i))
            .await
            .expect("读取自身 Quest 条目失败");
        assert!(
            own.is_some(),
            "wiki-{i}.db 必须含自身 Quest 条目 {}",
            quest_id_of(i)
        );

        // ③ 隔离破窗检测：任何 j != i 的 Quest 必须零存在
        for j in 0..WORKERS {
            if j == i {
                continue;
            }
            let foreign = store
                .get(quest_id_of(j))
                .await
                .expect("读取他人 Quest 条目失败");
            assert!(
                foreign.is_none(),
                "隔离破窗：wiki-{i}.db 出现了本应只属于 wiki-{j}.db 的 Quest 条目 {}",
                quest_id_of(j)
            );
        }

        // ④ 自身 ISCM 锚点非空
        let anchors = store
            .list_anchors_by_entity(quest_id_of(i))
            .await
            .expect("查询自身 Quest 锚点失败");
        assert!(
            !anchors.is_empty(),
            "wiki-{i}.db 必须为 {} 至少建 1 个 ISCM 锚点",
            quest_id_of(i)
        );

        println!(
            "[wiki-{i}.db] count={count}, own={} 存在, 3 个他人 Quest 全为 None, anchors={}",
            quest_id_of(i),
            anchors.len()
        );
    }
}
