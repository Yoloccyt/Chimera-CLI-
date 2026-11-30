//! D-01：写 future 被取消后，SQLite 提交与 HNSW epoch 必须仍保持一致。
#![allow(clippy::expect_used, clippy::unwrap_used, deprecated)]
#![forbid(unsafe_code)]

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use repo_wiki::{WikiEntry, WikiStore};
use rusqlite::Connection;

struct WakeFlag(AtomicBool);

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

fn waker() -> (Arc<WakeFlag>, Waker) {
    let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    (flag, waker)
}

fn entry(id: &str, content: &str, embedding: Vec<f32>) -> WikiEntry {
    WikiEntry::new(id, id, content, vec![], embedding)
}

async fn wait_for_entry(store: &WikiStore, id: &str) {
    for _ in 0..1000 {
        if store
            .get(id.to_string())
            .await
            .expect("读取取消后的条目失败")
            .is_some()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("写线程未在超时前提交已取消的写入: {id}");
}

#[tokio::test]
async fn aborted_write_cannot_leave_stale_dense_index() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("cancelled-write.db");
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");

    let mut baseline = vec![0.0; 512];
    baseline[0] = 1.0;
    store
        .insert(entry("baseline", "baseline", baseline.clone()))
        .await
        .expect("写入基线条目失败");
    let baseline_hits = store
        .hybrid_query("no-sparse-match", Some(&baseline), 1)
        .await
        .expect("构建基线 dense 索引失败");
    assert!(
        !baseline_hits.is_empty(),
        "baseline dense search 必须非空，实际 hits={baseline_hits:?}"
    );
    assert_eq!(baseline_hits[0].doc_id, "baseline");

    // 先排队一个必然回滚的大批次，延迟后续命令且不推进 epoch；回滚由 SQLite
    // trigger 注入，避免任何正常写回执掩盖本测试要观察的取消窗口。
    let injector = Connection::open(&db_path).expect("打开故障注入连接失败");
    injector
        .execute_batch(
            "CREATE TRIGGER fail_last_batch_entry
             BEFORE INSERT ON entries WHEN NEW.entry_id = 'batch-last'
             BEGIN SELECT RAISE(ABORT, 'injected batch rollback'); END;",
        )
        .expect("注入批次回滚失败");
    let mut batch = Vec::with_capacity(2001);
    for index in 0..2000 {
        batch.push(entry(
            &format!("batch-{index}"),
            "batch rollback fixture",
            vec![0.25; 512],
        ));
    }
    batch.push(entry("batch-last", "fail", vec![0.25; 512]));

    let batch_store = store.clone();
    let mut blocking_batch = Box::pin(batch_store.insert_batch(batch));
    let (_, batch_waker) = waker();
    assert!(
        matches!(
            Future::poll(
                blocking_batch.as_mut(),
                &mut Context::from_waker(&batch_waker)
            ),
            Poll::Pending
        ),
        "大批次应仍在写线程执行"
    );
    drop(blocking_batch);

    let writing_store = store.clone();
    let mut cancelled = vec![0.0; 512];
    cancelled[1] = 1.0;
    let mut write = Box::pin(writing_store.insert(entry("cancelled", "cancelled", cancelled)));
    let (woken, write_waker) = waker();
    assert!(
        matches!(
            Future::poll(write.as_mut(), &mut Context::from_waker(&write_waker)),
            Poll::Pending
        ),
        "取消写入应已入队并等待回执"
    );

    // oneshot send 会唤醒 future，但 epoch/计数/事件更新发生在下一次 poll。
    // 在唤醒后、continuation 前丢弃 future，确定性覆盖该取消窗口。
    for _ in 0..1000 {
        if woken.0.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(woken.0.load(Ordering::Acquire), "写线程未返回回执");
    drop(write);
    wait_for_entry(&store, "cancelled").await;

    let mut query = vec![0.0; 512];
    query[1] = 1.0;
    let hits = store
        .hybrid_query("no-sparse-match", Some(&query), 1)
        .await
        .expect("取消后的 dense 检索失败");
    assert!(
        !hits.is_empty(),
        "取消后的 dense search 必须非空，实际 hits={hits:?}"
    );
    assert_eq!(
        hits[0].doc_id, "cancelled",
        "已提交条目必须使 dense 索引失效；陈旧命中={:?}",
        hits
    );
}
