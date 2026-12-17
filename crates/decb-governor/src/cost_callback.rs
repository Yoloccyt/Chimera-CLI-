//! DECB 成本回算 — 将实际成本回写到 decb-governor 的预算核算
//!
//! 对应架构层:L8 Parliament(decb-governor)
//!
//! # 职责
//! 当 mca-gateway 完成一次会话后，通过 `StreamSessionCompleted` 事件
//! 携带的 `cost_actual_micro` 字段，回写到 decb-governor 的预算消耗统计，
//! 使预算利用率计算包含真实成本。
//!
//! # 依赖方向(§2.2 铁律)
//! decb-governor(L8) 不向上依赖 L9，成本通过值对象传入。

use std::sync::{Arc, Mutex};

use crate::governor::DecbGovernor;
use crate::types::BudgetConsumption;

/// DECB 成本回算 — 将实际成本回写到 decb-governor 的预算核算
///
/// 当 mca-gateway 完成一次会话后，通过 `StreamSessionCompleted` 事件
/// 携带的 `cost_actual_micro` 字段，回写到 decb-governor 的预算消耗统计，
/// 使预算利用率计算包含真实成本。（注：生产接线现走 `cost_subscriber::spawn_cost_subscriber`（A-12）；本类型当前无生产构造点）
///
/// # 线程安全
/// 内部持有 `Arc<Mutex<DecbGovernor>>`，与主线程通过 Mutex 同步。
/// 每次 `record_cost` 调用加锁后调用 `DecbGovernor::record_consumption`，
/// 锁内操作 < 1ms，不跨 await，符合持锁规范(§4.4 反模式清单)。
pub struct DecbCostCallback {
    /// DECB 治理器引用
    governor: Arc<Mutex<DecbGovernor>>,
}

impl DecbCostCallback {
    /// 创建成本回算回调
    pub fn new(governor: Arc<Mutex<DecbGovernor>>) -> Self {
        Self { governor }
    }

    /// 记录实际成本
    ///
    /// 将实际成本（微元）经 [`BudgetConsumption::from_session_micro`] 统一换算为美分后，
    /// 调用 `DecbGovernor::record_consumption`。
    /// `route_key` 仅用于日志追踪，不参与预算核算；首 Token 延迟属于时延指标，
    /// 不参与预算核算，也不计入上下文加载次数。
    ///
    /// # 参数
    /// - `route_key`: 路由通道标识（仅日志）
    /// - `cost_micro`: 实际成本(微元，1 美分 = 10,000 微元)
    /// - `_ttft_ms`: 首 Token 延迟(毫秒，保留参数以兼容既有调用签名)
    ///
    /// # 错误处理
    /// 锁中毒或 `record_consumption` 返回错误时仅记 warning，不 panic。
    pub fn record_cost(&self, route_key: &str, cost_micro: u64, _ttft_ms: u32) {
        let consumption = BudgetConsumption::from_session_micro(cost_micro);
        match self.governor.lock() {
            Ok(gov) => {
                if let Err(e) = gov.record_consumption(&consumption) {
                    tracing::warn!(error = %e, route_key, cost_micro, "DECB 成本回算失败");
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, route_key, "DECB 治理器锁中毒");
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use crate::config::DecbConfig;

    fn make_callback() -> (DecbCostCallback, Arc<Mutex<DecbGovernor>>) {
        let governor = Arc::new(Mutex::new(
            DecbGovernor::new(DecbConfig::default()).unwrap(),
        ));
        let callback = DecbCostCallback::new(governor.clone());
        (callback, governor)
    }

    #[test]
    fn test_record_cost_updates_consumption() {
        let (callback, governor) = make_callback();

        // 记录实际成本 5000 微元 = 0.5 美分
        callback.record_cost("zhipu/glm-5.2", 5000, 200);

        // 验证消耗已更新
        let gov = governor.lock().unwrap();
        let stats = gov.get_stats();
        assert!(
            (stats.total_consumption - 0.5).abs() < 1e-9,
            "total_consumption should be 0.5, got {}",
            stats.total_consumption
        );
    }

    #[test]
    fn test_record_cost_multiple_times() {
        let (callback, governor) = make_callback();

        callback.record_cost("deep_seek/deepseek-v4-flash", 1000, 100);
        callback.record_cost("zhipu/glm-5.2", 2000, 150);

        let gov = governor.lock().unwrap();
        let stats = gov.get_stats();
        assert!(
            (stats.total_consumption - 0.3).abs() < 1e-9,
            "total_consumption should be 0.3, got {}",
            stats.total_consumption
        );
    }

    #[test]
    fn test_record_cost_zero_cost() {
        let (callback, governor) = make_callback();

        // 零成本回算不应导致错误
        callback.record_cost("x/y", 0, 0);

        let gov = governor.lock().unwrap();
        let stats = gov.get_stats();
        assert!(
            (stats.total_consumption - 0.0).abs() < 1e-6,
            "zero cost should not change consumption"
        );
    }

    #[test]
    fn test_record_cost_handles_lock_error_gracefully() {
        let governor = Arc::new(Mutex::new(
            DecbGovernor::new(DecbConfig::default()).unwrap(),
        ));
        let callback = DecbCostCallback::new(Arc::clone(&governor));

        // 工作线程持锁后 panic，使外层 Arc<Mutex<DecbGovernor>> 真实中毒
        let poisoner = {
            let governor = Arc::clone(&governor);
            std::thread::spawn(move || {
                let _guard = governor.lock().unwrap();
                panic!("poison governor mutex for test");
            })
        };
        assert!(
            poisoner.join().is_err(),
            "持锁线程应 panic 以使外层互斥锁中毒"
        );
        assert!(governor.is_poisoned(), "外层互斥锁应处于中毒状态");

        // 锁中毒时 record_cost 仅记 warning 不 panic，且不修改消耗
        callback.record_cost("x/y", 1000, 100);

        let gov = governor.lock().unwrap_or_else(|e| e.into_inner());
        let stats = gov.get_stats();
        assert!(
            (stats.total_consumption - 0.0).abs() < 1e-9,
            "锁中毒时消耗应保持不变，实际 {}",
            stats.total_consumption
        );
    }
}
