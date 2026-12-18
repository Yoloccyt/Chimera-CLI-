//! RuntimeAuditor 终态口径属性测试（S1）
//!
//! 不变量：
//! 1. 仅插入 `QuestCompleted{Failed/Cancelled}` 不会改变任何维度评分（原始计数可增）；
//! 2. 可靠交付分子只按成功终态 `QuestCompleted{Completed}` 计，且值落在 [0,1]；
//! 3. 原始快照 `event_counts["QuestCompleted"]` 保留三态总数。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // 测试代码惯用法

use efficiency_monitor::RuntimeAuditor;
use nexus_events::{EventMetadata, NexusEvent, QuestStatus};
use proptest::prelude::*;

fn quest_created(id: impl Into<String>) -> NexusEvent {
    NexusEvent::QuestCreated {
        metadata: EventMetadata::new("prop-test"),
        quest_id: id.into(),
        title: "prop quest".into(),
        task_count: 1,
    }
}

fn quest_completed(id: impl Into<String>, status: QuestStatus) -> NexusEvent {
    NexusEvent::QuestCompleted {
        metadata: EventMetadata::new("prop-test"),
        quest_id: id.into(),
        status,
    }
}

fn checkpoint_saved(id: impl Into<String>) -> NexusEvent {
    NexusEvent::CheckpointSaved {
        metadata: EventMetadata::new("prop-test"),
        quest_id: id.into(),
        checkpoint_id: "cp".into(),
        memory_snapshot_hash: "h".into(),
    }
}

fn execution_completed(id: impl Into<String>) -> NexusEvent {
    NexusEvent::ExecutionCompleted {
        metadata: EventMetadata::new("prop-test"),
        quest_id: id.into(),
        result_hash: "hash".into(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// 插入任意 Failed/Cancelled 终态不改变五维 + 其余两维评分；原始计数增加。
    #[test]
    fn proptest_failed_cancelled_do_not_change_scores(
        created in 0usize..8,
        ok in 0usize..8,
        failed in 0usize..8,
        cancelled in 0usize..8,
        execs in 0usize..8,
        checkpoints in 0usize..8,
    ) {
        prop_assume!(created + ok + failed + cancelled + execs + checkpoints > 0);
        let base = RuntimeAuditor::new();
        let with_other = RuntimeAuditor::new();
        for auditor in [&base, &with_other] {
            for i in 0..created {
                auditor.record_event(&quest_created(format!("q-{i}")));
            }
            for i in 0..ok {
                auditor.record_event(&quest_completed(format!("ok-{i}"), QuestStatus::Completed));
            }
            for i in 0..execs {
                auditor.record_event(&execution_completed(format!("exec-{i}")));
            }
            for i in 0..checkpoints {
                auditor.record_event(&checkpoint_saved(format!("cp-{i}")));
            }
        }
        for i in 0..failed {
            with_other.record_event(&quest_completed(format!("failed-{i}"), QuestStatus::Failed));
        }
        for i in 0..cancelled {
            with_other.record_event(&quest_completed(format!("cancelled-{i}"), QuestStatus::Cancelled));
        }

        let a = base.generate_report();
        let b = with_other.generate_report();
        prop_assert_eq!(a.contract_compliance, b.contract_compliance);
        prop_assert_eq!(a.task_comprehension, b.task_comprehension);
        prop_assert_eq!(a.controllable_execution, b.controllable_execution);
        prop_assert_eq!(a.change_verification, b.change_verification);
        prop_assert_eq!(a.reliable_delivery, b.reliable_delivery);
        prop_assert_eq!(a.experience_accumulation, b.experience_accumulation);
        prop_assert_eq!(a.budget_discipline, b.budget_discipline);

        let raw = with_other
            .snapshot()
            .event_counts
            .get("QuestCompleted")
            .copied()
            .unwrap_or(0);
        prop_assert_eq!(raw, (ok + failed + cancelled) as u64);
    }

    /// 三态计数 + 任意 Created/ExecutionCompleted 下：评分值域 [0,1]，且可靠交付公式严格匹配。
    #[test]
    fn proptest_reliable_delivery_formula_and_range(
        created in 0usize..12,
        completed in 0usize..12,
        failed in 0usize..12,
        cancelled in 0usize..12,
        execs in 0usize..12,
        checkpoints in 0usize..12,
    ) {
        let auditor = RuntimeAuditor::new();
        for i in 0..created {
            auditor.record_event(&quest_created(format!("q-{i}")));
        }
        for i in 0..completed {
            auditor.record_event(&quest_completed(format!("ok-{i}"), QuestStatus::Completed));
        }
        for i in 0..failed {
            auditor.record_event(&quest_completed(format!("failed-{i}"), QuestStatus::Failed));
        }
        for i in 0..cancelled {
            auditor.record_event(&quest_completed(format!("cancelled-{i}"), QuestStatus::Cancelled));
        }
        for i in 0..execs {
            auditor.record_event(&execution_completed(format!("exec-{i}")));
        }
        for i in 0..checkpoints {
            auditor.record_event(&checkpoint_saved(format!("cp-{i}")));
        }

        let report = auditor.generate_report();
        let expected = if created == 0 {
            0.5f32
        } else {
            ((10.0f32 * 0.5 + completed as f32) / (10.0 + created as f32)).clamp(0.0, 1.0)
        };
        let expected_experience = if completed == 0 {
            0.5f32
        } else {
            ((10.0f32 * 0.5 + checkpoints as f32) / (10.0 + completed as f32)).clamp(0.0, 1.0)
        };
        prop_assert!((0.0..=1.0).contains(&report.reliable_delivery));
        prop_assert!((0.0..=1.0).contains(&report.experience_accumulation));
        prop_assert!((report.reliable_delivery - expected).abs() < 1e-6);
        prop_assert!((report.experience_accumulation - expected_experience).abs() < 1e-6);
    }
}
