//! MAPPO + SHARP 三元分解奖励 E2E（Milestone C-6，设计 §12.1 目标形态）
//!
//! 对应方案（CHIMERA_V3_专项优化方案_v2.21基线.md §6 C-6）：
//! MAPPO/SHARP 落地于 `parliament/src/{mappo,sharp}.rs`，验收 = 三元分解奖励 E2E。
//! 实现遵循项目占位先例（MTPE 伪预测 / GSOE 规则式策略）：Actor/Critic 为
//! 规则式（特征加权 + 在线统计）而非神经网络——R2 冻结（ADR-042）不触训练面，
//! 替换为生产实现时不得破坏既有接口契约。
//!
//! 核心断言覆盖：
//! - Shapley 效率公理 Σφᵢ = v(all) − v(∅)（Ω₅ Credit 数学正确性）
//! - Agent-wise 优势归一化（Dr.MAS 修复：每 agent 独立 baseline/std，非全局）
//! - 三元分解奖励：global(0.3) + shapley(0.5) + process(0.2) 三通道

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use parliament::mappo::{
    ActorNetwork, AgentAdvantages, AgentRewards, CentralizedCritic, JointAction, ParliamentState,
    MAPPO,
};
use parliament::sharp::{Outcome, VerificationStage, SHARP};
use parliament::{ParliamentError, ParliamentErrorKind};

/// 构造三元组观测：Skeptic 高风险特征、Security 边界特征、Execution 效率特征
fn parliament_state() -> ParliamentState {
    ParliamentState {
        skeptic_obs: vec![0.9, 0.2, 0.7],
        security_obs: vec![0.3, 0.8, 0.1],
        execution_obs: vec![0.6, 0.4, 0.9],
    }
}

/// 构造带已知 coalition 值的 SHARP（单例/双人/三人组全覆盖，便于公理验证）
fn sharp_with_full_coalitions() -> SHARP {
    let mut sharp = SHARP::new();
    sharp.set_coalition_value(["Skeptic"], 1.0).unwrap();
    sharp.set_coalition_value(["Security"], 0.5).unwrap();
    sharp.set_coalition_value(["Execution"], 0.5).unwrap();
    sharp
        .set_coalition_value(["Skeptic", "Security"], 2.0)
        .unwrap();
    sharp
        .set_coalition_value(["Skeptic", "Execution"], 1.8)
        .unwrap();
    sharp
        .set_coalition_value(["Security", "Execution"], 1.2)
        .unwrap();
    sharp
        .set_coalition_value(["Skeptic", "Security", "Execution"], 3.0)
        .unwrap();
    sharp
}

/// MAPPO 联合决策：三个 agent（Skeptic/Security/Execution）各自出动作，
/// 且 approve 方向与已知线性打分符号严格一致
#[test]
fn joint_decision_returns_three_actions() {
    let mappo = MAPPO::new(vec![
        vec![1.0, 0.0, -1.0], // Skeptic：score = 0.9 - 0.7 = +0.2 ≥ 0 → approve
        vec![0.0, 1.0, -0.5], // Security：score = 0.8 - 0.05 = +0.75 ≥ 0 → approve
        vec![-1.0, 0.0, 0.0], // Execution：score = -0.6 < 0 → reject
    ])
    .unwrap();
    let state = parliament_state();
    let joint: JointAction = mappo.joint_decision(&state).unwrap();
    assert!(joint.skeptic.approve, "Skeptic 线性得分 +0.2 ≥ 0 应批准");
    assert!(joint.skeptic.confidence > 0.5 && joint.skeptic.confidence <= 1.0);
    assert!(joint.security.approve, "Security 线性得分 +0.75 ≥ 0 应批准");
    assert!(joint.security.confidence > 0.5 && joint.security.confidence <= 1.0);
    assert!(
        !joint.execution.approve,
        "Execution 线性得分 -0.6 < 0 应否决"
    );
    assert!(joint.execution.confidence < 0.5 && joint.execution.confidence >= 0.0);
}

/// Dr.MAS 修复：优势按 agent 独立归一化（(r − baseline)/std），非全局共享统计
#[test]
fn compute_advantages_agent_wise_normalized() {
    let mut mappo = MAPPO::new(vec![vec![1.0], vec![1.0], vec![1.0]]).unwrap();
    // 观察 3 轮：Skeptic 波动大（[1,2,3]）、Security 恒定（[1,1,1]）、Execution 波动小（[2,2,3]）
    mappo.observe(&AgentRewards {
        skeptic: 1.0,
        security: 1.0,
        execution: 2.0,
    });
    mappo.observe(&AgentRewards {
        skeptic: 2.0,
        security: 1.0,
        execution: 2.0,
    });
    mappo.observe(&AgentRewards {
        skeptic: 3.0,
        security: 1.0,
        execution: 3.0,
    });
    // 第 4 轮：三 agent 同得 2.0，但各自归一化结果不同（std 不同 → 尺度不同）
    let adv: AgentAdvantages = mappo.compute_advantages(&AgentRewards {
        skeptic: 2.0,
        security: 2.0,
        execution: 2.0,
    });
    // Security std=0 → (2−1)/(0+1e-8) 巨大正数；Skeptic std=√(2/3) → (2−2)/std=0
    assert!(
        adv.security > adv.skeptic,
        "恒定 agent 的新奖励应显著为正优势"
    );
    assert!(
        (adv.skeptic - 0.0).abs() < 1e-5,
        "均值处优势≈0（未归一化尺度差异）"
    );
    // 不同 std 的 agent 用不同尺度归一化（Dr.MAS 修复本质）：
    // Execution 均值 7/3≈2.33，第 4 轮 2.0 低于均值 → 负优势
    assert!(adv.execution < 0.0, "低于均值的奖励 → 负优势");
}

/// Critic 在线统计（Welford）：baseline=均值、std=样本标准差
#[test]
fn critic_tracks_baseline_and_std() {
    let mut critic = CentralizedCritic::default();
    for _ in 0..3 {
        critic.observe(&AgentRewards {
            skeptic: 1.0,
            security: 2.0,
            execution: 3.0,
        });
    }
    // 三 agent 各自均值
    assert!((critic.baseline_skeptic() - 1.0).abs() < 1e-6);
    assert!((critic.baseline_security() - 2.0).abs() < 1e-6);
    assert!((critic.baseline_execution() - 3.0).abs() < 1e-6);
    // 恒定序列 → std=0
    assert!(critic.std_skeptic().abs() < 1e-6);
}

/// Critic 对非有限奖励免疫：NaN/±inf 不得污染 Welford mean/m2
#[test]
fn critic_ignores_non_finite_rewards() {
    let mut mappo = MAPPO::new(vec![vec![1.0], vec![1.0], vec![1.0]]).unwrap();
    mappo.observe(&AgentRewards {
        skeptic: 1.0,
        security: 2.0,
        execution: 3.0,
    });
    mappo.observe(&AgentRewards {
        skeptic: 3.0,
        security: 2.0,
        execution: 3.0,
    });
    mappo.observe(&AgentRewards {
        skeptic: f32::NAN,
        security: f32::INFINITY,
        execution: f32::NEG_INFINITY,
    });
    mappo.observe(&AgentRewards {
        skeptic: f32::INFINITY,
        security: 2.0,
        execution: 3.0,
    });
    assert!((mappo.critic().baseline_skeptic() - 2.0).abs() < 1e-6);
    assert!((mappo.critic().baseline_security() - 2.0).abs() < 1e-6);
    assert!((mappo.critic().baseline_execution() - 3.0).abs() < 1e-6);
    assert!(mappo.critic().std_skeptic().is_finite());
    // 样本 [1.0, 3.0] 的样本标准差 = sqrt(((1-2)^2 + (3-2)^2) / (2-1)) = sqrt(2)
    assert!((mappo.critic().std_skeptic() - 2.0f32.sqrt()).abs() < 1e-6);
    assert!(mappo.critic().std_security().abs() < 1e-6);
    assert!(mappo.critic().std_execution().abs() < 1e-6);
}

/// 重复参与者名不得破坏集合语义与效率公理
#[test]
fn shapley_duplicate_all_preserves_efficiency() {
    let mut sharp = SHARP::new();
    sharp.set_coalition_value(["A"], 1.0).unwrap();
    sharp.set_coalition_value(["B"], 2.0).unwrap();
    sharp.set_coalition_value(["A", "B"], 5.0).unwrap();
    let duplicated = vec!["A".to_string(), "A".to_string(), "B".to_string()];
    let phi_a = sharp.compute_shapley("A", &duplicated).unwrap();
    let phi_b = sharp.compute_shapley("B", &duplicated).unwrap();
    assert!(
        (phi_a + phi_b - 5.0).abs() < 1e-5,
        "去重后 n=2，Σφ 应等于 v({{A,B}})=5.0，实际 {}",
        phi_a + phi_b
    );
    // 重复登记 ["A","A"] 与 ["A"] 等价
    sharp.set_coalition_value(["A", "A"], 3.0).unwrap();
    assert!((sharp.coalition_value(&["A".to_string()]) - 3.0).abs() < 1e-6);
    assert!((sharp.coalition_value(&duplicated[..2]) - 3.0).abs() < 1e-6);
}

/// Shapley 效率公理：Σφᵢ = v(全体) − v(∅)（v(∅)=0）
#[test]
fn shapley_satisfies_efficiency_axiom() {
    let sharp = sharp_with_full_coalitions();
    let all = ["Skeptic", "Security", "Execution"].map(String::from);
    let phi_skeptic = sharp.compute_shapley("Skeptic", &all).unwrap();
    let phi_security = sharp.compute_shapley("Security", &all).unwrap();
    let phi_execution = sharp.compute_shapley("Execution", &all).unwrap();
    let total = phi_skeptic + phi_security + phi_execution;
    assert!(
        (total - 3.0).abs() < 1e-4,
        "效率公理：Σφ = v(全体)=3.0，实际 {total}"
    );
}

/// Shapley 对称性：价值贡献相同 → 信用相同（Skeptic/Execution 在双人组中对称）
#[test]
fn shapley_symmetric_agents_equal_credit() {
    let mut sharp = SHARP::new();
    // 完全对称设定：Skeptic 与 Execution 可互换
    sharp.set_coalition_value(["Skeptic"], 1.0).unwrap();
    sharp.set_coalition_value(["Security"], 0.5).unwrap();
    sharp.set_coalition_value(["Execution"], 1.0).unwrap();
    sharp
        .set_coalition_value(["Skeptic", "Security"], 1.8)
        .unwrap();
    sharp
        .set_coalition_value(["Skeptic", "Execution"], 2.0)
        .unwrap();
    sharp
        .set_coalition_value(["Security", "Execution"], 1.8)
        .unwrap();
    sharp
        .set_coalition_value(["Skeptic", "Security", "Execution"], 3.0)
        .unwrap();
    let all = ["Skeptic", "Security", "Execution"].map(String::from);
    let phi_skeptic = sharp.compute_shapley("Skeptic", &all).unwrap();
    let phi_execution = sharp.compute_shapley("Execution", &all).unwrap();
    assert!(
        (phi_skeptic - phi_execution).abs() < 1e-5,
        "对称性：φ(Skeptic)={phi_skeptic} ≈ φ(Execution)={phi_execution}"
    );
}

/// 三元分解：global = team_reward × 0.3 均分给三 agent
#[test]
fn decompose_splits_global_and_process() {
    let sharp = sharp_with_full_coalitions();
    let outcome = Outcome {
        verification: VerificationStage::LogicPass,
    };
    let rewards = sharp.decompose(10.0, &outcome);
    // global 通道：10.0 × 0.3 = 3.0 附加在每个 agent 上
    let all = ["Skeptic", "Security", "Execution"].map(String::from);
    let phi_skeptic = sharp.compute_shapley("Skeptic", &all).unwrap();
    let expected_skeptic = 3.0 + phi_skeptic * 0.5 + 1.0 * 0.2;
    assert!((rewards.skeptic - expected_skeptic).abs() < 1e-4);
    // 三 agent 均含 global 通道
    let phi_security = sharp.compute_shapley("Security", &all).unwrap();
    let expected_security = 3.0 + phi_security * 0.5 + 1.0 * 0.2;
    assert!((rewards.security - expected_security).abs() < 1e-4);
}

/// process 通道随验证阶段单调递增：SyntaxPass < LogicPass < SandboxPass；Failed 负分
#[test]
fn decompose_process_scales_with_stage() {
    let sharp = SHARP::new(); // 空 coalition → 全部 φ=0，只看 process 通道
    let syntax = sharp.decompose(
        1.0,
        &Outcome {
            verification: VerificationStage::SyntaxPass,
        },
    );
    let logic = sharp.decompose(
        1.0,
        &Outcome {
            verification: VerificationStage::LogicPass,
        },
    );
    let sandbox = sharp.decompose(
        1.0,
        &Outcome {
            verification: VerificationStage::SandboxPass,
        },
    );
    let failed = sharp.decompose(
        1.0,
        &Outcome {
            verification: VerificationStage::Failed,
        },
    );
    assert!(syntax.skeptic < logic.skeptic, "LogicPass > SyntaxPass");
    assert!(logic.skeptic < sandbox.skeptic, "SandboxPass > LogicPass");
    assert!(failed.skeptic < syntax.skeptic, "Failed 显著低于通过档");
    // 精确值：process × 0.2
    assert!((sandbox.skeptic - (0.3 + 1.5 * 0.2)).abs() < 1e-6);
    assert!((failed.skeptic - (0.3 - 2.0 * 0.2)).abs() < 1e-6);
}

/// 端到端：联合决策 → 环境反馈 → 三元分解奖励 → 优势计算（设计 §12.1 完整链路）
#[test]
fn end_to_end_three_term_reward_flow() {
    let mut mappo = MAPPO::new(vec![
        vec![1.0, 0.0, -1.0],
        vec![0.0, 1.0, -0.5],
        vec![0.5, 0.5, 1.0],
    ])
    .unwrap();
    let sharp = sharp_with_full_coalitions();
    // 1) 联合决策
    let joint = mappo.joint_decision(&parliament_state()).unwrap();
    // 2) 环境反馈 → 三元分解奖励
    let rewards = sharp.decompose(
        8.0,
        &Outcome {
            verification: VerificationStage::SandboxPass,
        },
    );
    // 3) Critic 观察若干轮后计算优势
    for _ in 0..2 {
        mappo.observe(&rewards);
    }
    mappo.observe(&sharp.decompose(
        4.0,
        &Outcome {
            verification: VerificationStage::SyntaxPass,
        },
    ));
    let advantages = mappo.compute_advantages(&rewards);
    // 完整链路产物齐备
    let _ = joint;
    assert!(advantages.skeptic.is_finite());
    assert!(advantages.security.is_finite());
    assert!(advantages.execution.is_finite());
    // SandboxPass 轮 > 此前均值 → 正优势
    assert!(advantages.skeptic > 0.0, "高分轮应产生正优势");
}

/// 指数爆炸保护：agent 数超限（2^n 幂集不可行）→ None
#[test]
fn shapley_guards_exponential_blowup() {
    let sharp = SHARP::new();
    let many: Vec<String> = (0..10).map(|i| format!("agent-{i}")).collect();
    assert!(
        sharp.compute_shapley("agent-0", &many).is_none(),
        "n=10 超出精确 Shapley 上限，必须返回 None"
    );
}

/// 不在参与者集合中的 agent → 0 信用（无贡献即无归因）
#[test]
fn shapley_zero_for_absent_agent() {
    let sharp = sharp_with_full_coalitions();
    let all = ["Skeptic", "Security"].map(String::from);
    let phi = sharp.compute_shapley("Execution", &all).unwrap();
    assert!((phi - 0.0).abs() < 1e-6, "不在集合中 → φ=0");
}

#[test]
fn mappo_rejects_wrong_actor_count() {
    for bad_count in [0usize, 1, 2, 4] {
        let weights = vec![vec![1.0]; bad_count];
        let err = MAPPO::new(weights).expect_err("非 3 组 actor 权重必须拒绝");
        assert_eq!(err.kind(), ParliamentErrorKind::Config);
        assert!(matches!(
            err,
            ParliamentError::InvalidInput {
                field: "actor_weights",
                ..
            }
        ));
    }
    // 恰好 3 组但含空权重 / 非有限权重 → 同样拒绝
    assert!(MAPPO::new(vec![vec![1.0], vec![], vec![1.0]]).is_err());
    assert!(MAPPO::new(vec![vec![1.0], vec![f32::NAN], vec![1.0]]).is_err());
    assert!(MAPPO::new(vec![vec![1.0], vec![1.0], vec![f32::INFINITY]]).is_err());
    assert!(MAPPO::new(vec![vec![1.0], vec![2.0], vec![3.0]]).is_ok());
}

#[test]
fn predict_rejects_dim_mismatch_and_nan() {
    assert!(ActorNetwork::new(vec![]).is_err());
    assert!(ActorNetwork::new(vec![f32::NAN]).is_err());
    assert!(ActorNetwork::new(vec![f32::INFINITY]).is_err());

    let actor = ActorNetwork::new(vec![1.0, -1.0]).unwrap();
    for bad_obs in [
        vec![],
        vec![1.0],
        vec![1.0, 2.0, 3.0],
        vec![f32::NAN, 0.0],
        vec![0.0, f32::INFINITY],
    ] {
        let err = actor
            .predict(&bad_obs)
            .expect_err("维度不符或非有限观测必须拒绝");
        assert!(matches!(
            err,
            ParliamentError::InvalidInput { field: "obs", .. }
        ));
    }

    // 线性打分符号决定 approve，置信度 ∈ [0,1]
    let neg = actor.predict(&[0.5, 1.0]).unwrap(); // score = -0.5
    assert!(!neg.approve && neg.confidence < 0.5);
    let pos = actor.predict(&[1.0, 0.5]).unwrap(); // score = +0.5
    assert!(pos.approve && pos.confidence > 0.5 && pos.confidence <= 1.0);

    // MAPPO::joint_decision 透传任一 actor 的 predict 错误
    let mappo = MAPPO::new(vec![vec![1.0, 1.0], vec![1.0], vec![1.0]]).unwrap();
    let mut state = parliament_state();
    state.security_obs = vec![0.5]; // Security 权重 1 维，但混入 NaN
    state.security_obs[0] = f32::NAN;
    assert!(mappo.joint_decision(&state).is_err());
    state.security_obs = vec![0.5, 0.5]; // 维度不符
    assert!(mappo.joint_decision(&state).is_err());
}

#[test]
fn shapley_rejects_empty_coalition_and_nan() {
    let mut sharp = SHARP::new();
    let empty_err = sharp
        .set_coalition_value(Vec::<String>::new(), 1.0)
        .expect_err("空集 v(∅)≡0 不可登记");
    assert!(matches!(
        empty_err,
        ParliamentError::InvalidInput {
            field: "members",
            ..
        }
    ));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let err = sharp
            .set_coalition_value(["A"], bad)
            .expect_err("非有限联盟价值必须拒绝");
        assert!(matches!(
            err,
            ParliamentError::InvalidInput { field: "value", .. }
        ));
    }
    assert_eq!(sharp.coalition_value(&[]), 0.0);
    assert_eq!(sharp.coalition_value(&["A".to_string()]), 0.0);
}

/// 零元公理（null player）与可加性公理（additivity）
#[test]
fn shapley_satisfies_null_player_and_additivity_axioms() {
    // 1) 零元公理：Dummy 对所有联盟的边际贡献恒为 0 → φ(Dummy)=0，且不稀释他人信用
    let mut base = SHARP::new();
    base.set_coalition_value(["A"], 1.0).unwrap();
    base.set_coalition_value(["B"], 2.0).unwrap();
    base.set_coalition_value(["A", "B"], 5.0).unwrap();

    let mut with_null = SHARP::new();
    for (members, v) in [
        (vec!["A"], 1.0),
        (vec!["B"], 2.0),
        (vec!["A", "B"], 5.0),
        (vec!["Dummy"], 0.0),
        (vec!["A", "Dummy"], 1.0),
        (vec!["B", "Dummy"], 2.0),
        (vec!["A", "B", "Dummy"], 5.0),
    ] {
        with_null.set_coalition_value(members, v).unwrap();
    }
    let base_all = vec!["A".to_string(), "B".to_string()];
    let ext_all = vec!["A".to_string(), "B".to_string(), "Dummy".to_string()];
    let phi_null = with_null.compute_shapley("Dummy", &ext_all).unwrap();
    assert!(
        phi_null.abs() < 1e-6,
        "零元玩家信用必须为 0，实际 {phi_null}"
    );
    for agent in ["A", "B"] {
        let phi_base = base.compute_shapley(agent, &base_all).unwrap();
        let phi_ext = with_null.compute_shapley(agent, &ext_all).unwrap();
        assert!(
            (phi_base - phi_ext).abs() < 1e-5,
            "加入零元玩家不得改变 {agent} 的信用: {phi_base} vs {phi_ext}"
        );
    }

    // 2) 可加性：φ_{v1+v2}(i) = φ_{v1}(i) + φ_{v2}(i)
    let game1 = sharp_with_full_coalitions();
    let mut game2 = SHARP::new();
    let mut sum_game = SHARP::new();
    let coalitions: [(&[&str], f32); 7] = [
        (&["Skeptic"], 1.0),
        (&["Security"], 0.5),
        (&["Execution"], 1.0),
        (&["Skeptic", "Security"], 1.8),
        (&["Skeptic", "Execution"], 2.0),
        (&["Security", "Execution"], 1.8),
        (&["Skeptic", "Security", "Execution"], 3.0),
    ];
    let all = ["Skeptic", "Security", "Execution"].map(String::from);
    for (members, v2) in coalitions {
        game2
            .set_coalition_value(members.iter().copied(), v2)
            .unwrap();
        let v1 =
            game1.coalition_value(&members.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        sum_game
            .set_coalition_value(members.iter().copied(), v1 + v2)
            .unwrap();
    }
    for agent in ["Skeptic", "Security", "Execution"] {
        let p1 = game1.compute_shapley(agent, &all).unwrap();
        let p2 = game2.compute_shapley(agent, &all).unwrap();
        let p_sum = sum_game.compute_shapley(agent, &all).unwrap();
        assert!(
            (p_sum - (p1 + p2)).abs() < 1e-5,
            "可加性公理失败 {agent}: {p_sum} != {p1} + {p2}"
        );
    }
}

/// 精确 Shapley 边界：n=1 与 n=MAX_EXACT_AGENTS(8) 可算，n=9 返回 None
#[test]
fn shapley_exact_boundaries_n1_and_n8() {
    let mut solo = SHARP::new();
    solo.set_coalition_value(["Solo"], 0.7).unwrap();
    let one = vec!["Solo".to_string()];
    assert!((solo.compute_shapley("Solo", &one).unwrap() - 0.7).abs() < 1e-6);
    let one_dup = vec!["Solo".to_string(), "Solo".to_string()];
    assert!((solo.compute_shapley("Solo", &one_dup).unwrap() - 0.7).abs() < 1e-6);
    assert_eq!(solo.compute_shapley("Absent", &one), Some(0.0));

    // n=8 可加博弈：v(S) = Σ_{i∈S} w_i → φ_i = w_i，Σφ = v(N)
    let mut game8 = SHARP::new();
    let weights: Vec<f32> = (0..8).map(|i| (i as f32 + 1.0) * 0.1).collect();
    let all8: Vec<String> = (0..8).map(|i| format!("agent-{i}")).collect();
    for mask in 1usize..(1usize << 8) {
        let members: Vec<String> = (0..8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| all8[i].clone())
            .collect();
        let value: f32 = (0..8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| weights[i])
            .sum();
        game8.set_coalition_value(members, value).unwrap();
    }
    let mut total = 0.0;
    for (i, agent) in all8.iter().enumerate() {
        let phi = game8
            .compute_shapley(agent, &all8)
            .expect("n=8 应支持精确计算");
        assert!(
            (phi - weights[i]).abs() < 1e-4,
            "可加博弈 φ_{i}={phi} 应等于 {}",
            weights[i]
        );
        total += phi;
    }
    let expected_total: f32 = weights.iter().sum();
    assert!(
        (total - expected_total).abs() < 1e-4,
        "n=8 效率公理: {total} != {expected_total}"
    );

    // 9 项含 1 个重复 → 去重后 n=8 仍可精确计算
    let mut dup9 = all8.clone();
    dup9.push("agent-0".to_string());
    assert!(game8.compute_shapley("agent-0", &dup9).is_some());

    // n=9 个不同参与者 → None
    let all9: Vec<String> = (0..9).map(|i| format!("agent-{i}")).collect();
    assert_eq!(game8.compute_shapley("agent-0", &all9), None);
}
