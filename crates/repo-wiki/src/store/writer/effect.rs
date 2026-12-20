use std::sync::atomic::Ordering;

use nexus_events::{EventMetadata, NexusEvent};
use tokio::sync::oneshot;

use crate::error::WikiError;
use crate::store::model::{WriteEffect, WriteOutcome};

use super::WriterContext;

/// 提交后路径的统一出口 — 先应用派生效应,再发回执。
///
/// WHY 先应用后发送(D-01):调用方拿到回执(或中途取消)的那一刻,
/// SQLite 提交对应的 epoch/计数/gauge/事件必须已经落地;若先发回执
/// 后应用效应,「回执先到、效应后到」会打开一个更窄但真实的竞态窗口。
/// 效应应用全部是原子操作,不存在部分失败。
///
/// 发送失败(调用方 future 已 drop)= 取消窗口命中:效应已应用,
/// 仅回执丢失——计数 `write_receipt_dropped` 让该情形可观测。
pub(super) fn deliver<T>(
    respond: oneshot::Sender<Result<T, WikiError>>,
    outcome: Result<WriteOutcome<T>, WikiError>,
    ctx: &WriterContext,
) {
    let result = match outcome {
        Ok(WriteOutcome { value, effect }) => {
            apply_effect(ctx, &effect);
            Ok(value)
        }
        Err(err) => Err(err),
    };
    if respond.send(result).is_err() {
        ctx.metrics
            .write_receipt_dropped
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// 提交后统一应用 `WriteEffect` — D-01 取消窗口的关闭点。
///
/// 运行在写线程内(禁止 `.await`),全部原子操作;任一写入的效应与其
/// SQLite 提交之间存在 happens-before(同线程程序序),调用方 future
/// 被取消不会波及此处。
fn apply_effect(ctx: &WriterContext, effect: &WriteEffect) {
    if effect.count_delta > 0 {
        ctx.entry_count
            .fetch_add(effect.count_delta as usize, Ordering::Relaxed);
    } else if effect.count_delta < 0 {
        ctx.entry_count.fetch_sub(
            effect.count_delta.unsigned_abs() as usize,
            Ordering::Relaxed,
        );
    }
    if effect.count_delta != 0 {
        let count = ctx.entry_count.load(Ordering::Relaxed) as u32;
        ctx.metrics.set_entries(count);
    }
    if effect.epoch_delta > 0 {
        // WHY Release(D13):与读侧 hnsw_epoch.load(Acquire) 配对,使
        // 「读者看到 epoch 前进」与「该次写入已提交」之间建立 happens-before。
        // 两侧皆 Relaxed 时,内存模型允许读者读到陈旧 epoch 而误判索引新鲜
        // ⇒ 跳过重建 ⇒ dense 召回静默漏条目(store.rs:161 的「失效信号不可能
        // 丢失」即依赖此配对)。
        ctx.hnsw_epoch
            .fetch_add(effect.epoch_delta, Ordering::Release);
    }
    if effect.publish {
        publish_wiki_updated(ctx, &effect.wiki_hash, effect.event_delta);
    }
}

/// 发布 `WikiUpdated` — Wiki 内容发生写入后的留痕(B4′ 事件接线)。
///
/// 载荷语义:`wiki_hash` = 本次变更 entry_id 集合的指纹;`delta` = **真实新增**
/// 条目数,`0` 表示本次只更新既有条目(UPSERT 命中)。
/// `efficiency-monitor/src/auditor.rs` 存在 `count("WikiUpdated")` 计数点,
/// 但只有装配面为 WikiStore 注入 bus 时才会产生真实投递;未注入时本函数静默
/// 跳过,该计数只能观测已接线的写入面。delta 把"更新"算成"新增"会让沉淀率
/// 虚高,这是本函数唯一的硬语义。
///
/// 发布失败仅 warn —— 条目已落库,通知是旁路观测面,
/// 不得因广播通道满而把成功的写入报成失败(广播类事件的同款投递纪律)。
/// WHY 同步 + `publish_blocking`(§4.4 反模式 8):写线程是同步上下文。
fn publish_wiki_updated(ctx: &WriterContext, wiki_hash: &str, delta: u32) {
    let Ok(guard) = ctx.bus.lock() else {
        return;
    };
    let Some(bus) = guard.clone() else {
        return;
    };
    drop(guard);
    let event = NexusEvent::WikiUpdated {
        metadata: EventMetadata::new("repo-wiki"),
        wiki_hash: wiki_hash.to_string(),
        delta,
    };
    if let Err(e) = bus.publish_blocking(event) {
        tracing::warn!(error = %e, "发布 WikiUpdated 事件失败");
    }
}
