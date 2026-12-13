// ============================================================
// 单尾二项检验 — 核心统计算法
// ============================================================

/// 计算二项系数 C(n, k) — 从 n 次试验中选 k 次的组合数
///
/// 使用迭代乘法避免阶乘溢出:C(n, k) = prod_{i=0}^{k-1} (n-i) / (i+1)
///
/// # 算法选择
///
/// - **迭代乘法**:O(k) 时间复杂度;中间值使用 u128,避免 n <= 32 的
///   中间乘法溢出(R3-E06-4 订正旧注释的 n <= 10)
/// - **对数空间**:大 n 的 PMF 走对数路径,避免组合数溢出
///
/// # 边界
/// - k > n:返回 0(不可能)
/// - k = 0 或 k = n:返回 1
/// - 超过 u64 表示范围的组合数饱和为 u64::MAX(该辅助函数不用于大 n PMF)
#[inline]
pub(super) fn binomial_coefficient(n: u32, k: u32) -> u64 {
    if k > n {
        return 0;
    }
    // 取 min(k, n-k) 减少迭代次数
    let k = k.min(n - k);
    let mut result: u128 = 1;
    for i in 0..k {
        let Some(product) = result.checked_mul((n - i) as u128) else {
            return u64::MAX;
        };
        result = product / (i + 1) as u128;
    }
    u64::try_from(result).unwrap_or(u64::MAX)
}

/// 计算二项分布概率质量函数 PMF: P(X = k | n, p)
///
/// 公式: C(n, k) * p^k * (1-p)^(n-k)
///
/// # 参数
/// - `k`: 成功次数
/// - `n`: 总试验次数
/// - `p`: 单次成功概率
///
/// # 返回
/// P(X = k | n, p),范围 [0.0, 1.0]
#[inline]
pub(super) fn binomial_pmf(k: u32, n: u32, p: f64) -> f64 {
    if k > n || !p.is_finite() || !(0.0..=1.0).contains(&p) {
        return 0.0;
    }
    if n <= 32 {
        let c = binomial_coefficient(n, k) as f64;
        let p_k = p.powi(k as i32);
        let q_nk = (1.0 - p).powi((n - k) as i32);
        return c * p_k * q_nk;
    }
    binomial_log_pmf(k, n, p).exp()
}

/// 对数域 PMF,避免大 n 组合数溢出;非法概率返回负无穷(概率为 0)。
fn binomial_log_pmf(k: u32, n: u32, p: f64) -> f64 {
    if k > n || !p.is_finite() || !(0.0..=1.0).contains(&p) {
        return f64::NEG_INFINITY;
    }
    if (p == 0.0 && k > 0) || (p == 1.0 && k < n) {
        return f64::NEG_INFINITY;
    }

    let symmetric_k = k.min(n - k);
    let log_coefficient: f64 = (0..symmetric_k)
        .map(|i| ((n - i) as f64).ln() - ((i + 1) as f64).ln())
        .sum();
    let log_p = if p == 0.0 { 0.0 } else { p.ln() };
    let log_q = if p == 1.0 { 0.0 } else { (1.0 - p).ln() };
    log_coefficient + (k as f64) * log_p + ((n - k) as f64) * log_q
}

/// 计算二项分布生存函数 SF: P(X >= k | n, p)
///
/// 单尾右尾概率 — 用于单尾二项检验(观察值 K 越大越显著)。
///
/// 公式: SF(k, n, p) = sum_{i=k}^{n} PMF(i, n, p)
///
/// # 参数
/// - `k`: 观察到的回归次数(检验统计量)
/// - `n`: 总运行次数
/// - `p`: 零假设下的单次回归概率(典型 0.5)
///
/// # 返回
/// P(X >= k | n, p),范围 [0.0, 1.0]
///
/// # 边界
/// - k = 0:返回 1.0(必然事件)
/// - k > n:返回 0.0(不可能事件)
/// - n = 0:返回 1.0(k = 0 时)或 0.0(k > 0 时)
///
/// # 数值稳定性
///
/// N <= 32 时直接求和;N > 32 时在对数域逐项递推,避免组合数溢出。
pub(super) fn binomial_sf(k: u32, n: u32, p: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if k > n {
        return 0.0;
    }
    if !p.is_finite() || !(0.0..=1.0).contains(&p) {
        return 0.0;
    }
    if n <= 32 {
        let sum: f64 = (k..=n).map(|i| binomial_pmf(i, n, p)).sum();
        return sum.clamp(0.0, 1.0);
    }

    let mut sum = 0.0;
    let mut log_pmf = binomial_log_pmf(k, n, p);
    for i in k..=n {
        if i > k {
            let previous = i - 1;
            if p == 0.0 || p == 1.0 {
                log_pmf = f64::NEG_INFINITY;
            } else {
                log_pmf += ((n - previous) as f64 / i as f64).ln() + p.ln() - (1.0 - p).ln();
            }
        }
        sum += log_pmf.exp();
    }
    sum.clamp(0.0, 1.0)
}
