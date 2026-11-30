//! D-01：写 future 被取消后，SQLite 提交与 HNSW epoch 必须仍保持一致。
#![allow(clippy::expect_used, clippy::unwrap_used, deprecated)]
#![forbid(unsafe_code)]

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use event_bus::EventBus;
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
    let bus = EventBus::new();
    let mut events = bus.subscribe();
    let store = WikiStore::open(&db_path)
        .expect("打开 WikiStore 失败")
        .with_event_bus(bus);

    let mut baseline = vec![0.0; 512];
    baseline[0] = 1.0;
    store
        .insert(entry("baseline", "baseline", baseline.clone()))
        .await
        .expect("写入基线条目失败");
    while let Ok(Some(nexus_events::NexusEvent::WikiUpdated { wiki_hash, .. })) = events
        .try_recv_matching(|event| matches!(event, nexus_events::NexusEvent::WikiUpdated { .. }))
    {
        assert_eq!(
            wiki_hash, "d72aaf74f7981bf6f50ea2e69b2bf6abd2ff0bbbc36635052b1e6edb54d92240",
            "排空的事件必须属于 baseline"
        );
    }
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

    // 写线程在唤醒 oneshot 等待方之前已应用 epoch/计数/事件；此处丢弃 future，
    // 验证调用方 continuation 不参与派生状态更新。
    for _ in 0..1000 {
        if woken.0.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(woken.0.load(Ordering::Acquire), "写线程未返回回执");
    drop(write);
    wait_for_entry(&store, "cancelled").await;
    let committed_count = store.count().await.expect("计数");
    assert!(committed_count >= 2, "基线与取消写必须均已提交");
    assert_eq!(
        store.metrics().entries_total.get(),
        i64::from(committed_count)
    );
    assert_eq!(store.write_queue_metrics().depth, 0);
    assert_eq!(store.write_queue_metrics().started, 3);
    assert!(store.write_queue_metrics().cancelled >= 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Some(nexus_events::NexusEvent::WikiUpdated {
            wiki_hash, delta, ..
        })) = events.try_recv_matching(|event| {
            matches!(event, nexus_events::NexusEvent::WikiUpdated { .. })
        }) {
            assert_eq!(delta, 1);
            // 独立按 SHA-256("cancelled" + NUL) 计算，排除 baseline 事件误绿。
            assert_eq!(
                wiki_hash, "65d7f83b129303f014ec49aba95a8d76ce628c0a70d84f7bfe51c0002a9df67a",
                "必须收到 cancelled 条目的提交事件，而非 baseline 事件"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "取消写提交后未发布事件"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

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

#[tokio::test]
async fn bounded_queue_applies_backpressure_without_dropping_writes() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("bounded-queue.db");
    let config = repo_wiki::WikiConfig::with_path(&db_path).write_queue_capacity(1);
    let store = WikiStore::open_with_config(config).expect("打开 WikiStore 失败");
    let first_store = store.clone();
    let batch: Vec<_> = (0..20_000)
        .map(|index| entry(&format!("batch-{index}"), "batch", vec![0.0; 512]))
        .collect();
    let mut first = Box::pin(first_store.insert_batch(batch));
    let (_, waker) = waker();
    assert!(matches!(
        Future::poll(first.as_mut(), &mut Context::from_waker(&waker)),
        Poll::Pending
    ));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while store.write_queue_metrics().started == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "写线程未开始第一条命令"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let second_store = store.clone();
    let mut second = Box::pin(second_store.insert(entry("second", "second", vec![0.0; 512])));
    assert!(matches!(
        Future::poll(second.as_mut(), &mut Context::from_waker(&waker)),
        Poll::Pending
    ));
    assert_eq!(
        store.write_queue_metrics().depth,
        1,
        "第二条命令应占满有界队列"
    );
    let third_store = store.clone();
    let mut third = Box::pin(third_store.insert(entry("third", "third", vec![0.0; 512])));
    assert!(matches!(
        Future::poll(third.as_mut(), &mut Context::from_waker(&waker)),
        Poll::Pending
    ));
    assert_eq!(
        store.write_queue_metrics().depth,
        2,
        "队列中一条、等待空位一条；等待者不得挤占队列容量"
    );
    assert_eq!(store.write_queue_metrics().started, 1);

    tokio::time::timeout(Duration::from_secs(10), async {
        first.await.expect("批次写入");
        second.await.expect("第二条写入");
        third.await.expect("第三条写入");
    })
    .await
    .expect("队列背压解除后写入应完成");
    assert_eq!(store.count().await.expect("计数"), 20_002);
    let snapshot = store.write_queue_metrics();
    assert_eq!(snapshot.depth, 0);
    assert_eq!(snapshot.started, 3);
    assert_eq!(snapshot.cancelled, 0);
    assert!(snapshot.wait_total_ns > 0, "应观测到真实排队等待");
}
