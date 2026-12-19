//! 经验卡片反馈闭环 — ExperienceCardBus → EvolutionOperatorRouter。
//!
//! 对应架构层：L5 Knowledge。卡片携带的算子、评分与状态直接驱动路由统计；
//! 中分广播与高分 Critical mpsc 双流均在 spawn 前同步订阅。

use std::sync::{Arc, Mutex};

use event_bus::ExperienceCardBus;
use nexus_contracts::ExperienceCard;

use crate::operators::router::EvolutionOperatorRouter;

/// 路由器共享句柄。
pub type SharedOperatorRouter = Arc<Mutex<EvolutionOperatorRouter>>;

fn apply_card(router: &SharedOperatorRouter, card: &ExperienceCard) {
    if let Ok(mut router) = router.lock() {
        router.record_result(
            &card.method_family,
            card.operator,
            card.score,
            card.execution_status,
        );
    }
}

/// 启动双流卡片反馈任务，返回句柄供组合根管理生命周期。
///
/// # 示例
///
/// ```no_run
/// use std::sync::{Arc, Mutex};
/// use event_bus::ExperienceCardBus;
/// use gsoe_evolution::operators::card_feedback::spawn_card_feedback_loop;
/// use gsoe_evolution::operators::router::EvolutionOperatorRouter;
/// use nexus_contracts::OperatorSelectionStrategy;
///
/// # async fn demo() {
/// let card_bus = ExperienceCardBus::new();
/// let router = Arc::new(Mutex::new(
///     EvolutionOperatorRouter::new(OperatorSelectionStrategy::ThreeFactor),
/// ));
/// let handle = spawn_card_feedback_loop(&card_bus, router.clone());
/// # }
/// ```
pub fn spawn_card_feedback_loop(
    card_bus: &ExperienceCardBus,
    router: SharedOperatorRouter,
) -> tokio::task::JoinHandle<()> {
    let mut rx_normal = card_bus.subscribe();
    let mut rx_critical = card_bus.subscribe_critical();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                result = rx_normal.recv() => {
                    match result {
                        Ok(card) => apply_card(&router, &card),
                        Err(err) if matches!(
                            err,
                            tokio::sync::broadcast::error::RecvError::Lagged(_)
                        ) => {
                            tracing::debug!(error = %err, "反馈闭环广播滞后,继续");
                        }
                        Err(_) => break,
                    }
                }
                result = rx_critical.recv() => {
                    match result {
                        Some(card) => apply_card(&router, &card),
                        None => break,
                    }
                }
            }
        }
    })
}
