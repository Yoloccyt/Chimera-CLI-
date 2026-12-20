//! 有界、定序、可取消的槽位扇出原语
//!
//! 对应架构层:L8 Parliament
//!
//! WHY: 角色 Opinion 生成与免疫探针都需要“有限并发 + 超时取消 + 结果按固定槽位
//! 定序”。`FuturesUnordered` 的完成顺序不确定，直接 push 会让计票/事件/决议哈希
//! 依赖调度顺序；本模块把每个 future 绑定到下标槽位，输出时按下标顺序过滤，
//! 保证同输入得到确定顺序。

use std::future::Future;
use std::time::Duration;

/// 扇出结果：槽位按固定下标存放，超时未完成保持 `None`
#[derive(Debug)]
pub(super) struct FanOutOutcome<T> {
    /// 按槽位下标存放的结果（未完成=`None`）
    pub slots: Vec<Option<T>>,
    /// 已完成数量
    pub completed: usize,
    /// 是否触发整体 deadline
    pub timed_out: bool,
}

impl<T> FanOutOutcome<T> {
    /// 过滤 `None` 并**保留下标顺序**（canonical order）
    ///
    /// 返回 `(有序结果, 是否超时, 完成数)`
    pub(super) fn into_ordered(self) -> (Vec<T>, bool, usize) {
        let timed_out = self.timed_out;
        let completed = self.completed;
        let items = self.slots.into_iter().flatten().collect();
        (items, timed_out, completed)
    }
}

/// 并发收集 n 个 future（槽位下标 0..n），最多 n 路并发（天然有界），
/// 可选整体 deadline；超时立即 drop 未完成 future（取消安全），已完成槽位保留。
///
/// # 参数
/// - `n`: 槽位数量（角色数/探针数）
/// - `deadline`: 整体超时；`None` 表示不设超时
/// - `make`: 按下标构造 future 的工厂（每个下标恰好调用一次）
pub(super) async fn collect_n<F, Fut, T>(
    n: usize,
    deadline: Option<Duration>,
    mut make: F,
) -> FanOutOutcome<T>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = T>,
{
    use futures::stream::{FuturesUnordered, StreamExt};

    if n == 0 {
        return FanOutOutcome {
            slots: Vec::new(),
            completed: 0,
            timed_out: false,
        };
    }

    let mut stream: FuturesUnordered<_> = (0..n)
        .map(|idx| {
            let fut = make(idx);
            async move { (idx, fut.await) }
        })
        .collect();

    let mut slots: Vec<Option<T>> = (0..n).map(|_| None).collect();
    let mut completed = 0usize;

    let collect_all = async {
        while let Some((idx, value)) = stream.next().await {
            if let Some(slot) = slots.get_mut(idx) {
                if slot.is_none() {
                    *slot = Some(value);
                    completed += 1;
                }
            }
        }
    };

    let timed_out = match deadline {
        Some(d) => tokio::time::timeout(d, collect_all).await.is_err(),
        None => {
            collect_all.await;
            false
        }
    };

    FanOutOutcome {
        slots,
        completed,
        timed_out,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn collect_n_preserves_slot_order() {
        let outcome = collect_n(3, None, |idx| async move {
            // 故意让后面的槽位先完成
            let delay = (3 - idx) as u64 * 5;
            tokio::time::sleep(Duration::from_millis(delay)).await;
            idx
        })
        .await;
        let (items, timed_out, completed) = outcome.into_ordered();
        assert_eq!(items, vec![0, 1, 2]);
        assert!(!timed_out);
        assert_eq!(completed, 3);
    }

    #[tokio::test]
    async fn collect_n_timeout_keeps_completed_slots() {
        let outcome = collect_n(3, Some(Duration::from_millis(20)), |idx| async move {
            if idx == 0 {
                idx
            } else {
                tokio::time::sleep(Duration::from_secs(5)).await;
                idx
            }
        })
        .await;
        assert!(outcome.timed_out);
        assert_eq!(outcome.completed, 1);
        let (items, _, _) = outcome.into_ordered();
        assert_eq!(items, vec![0]);
    }

    #[tokio::test]
    async fn collect_n_zero_slots() {
        let outcome: FanOutOutcome<u8> = collect_n(0, None, |_| async { 0 }).await;
        assert_eq!(outcome.completed, 0);
        assert!(!outcome.timed_out);
    }
}
