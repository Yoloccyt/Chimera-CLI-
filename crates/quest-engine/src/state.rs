//! Quest 生命周期纯状态机 — 单写者槽位、revision 与终态派生。
//!
//! 本模块不访问 EventBus、不写磁盘、不 await；所有状态变更由持有槽位锁的
//! `QuestEngine` 调用。锁释放后才由引擎映射并发布事件。

#![allow(missing_docs)]

use serde::{Deserialize, Serialize};

use nexus_contracts::{Quest, Task, TaskStatus, ThinkingMode};
use nexus_events::QuestStatus;

use crate::error::QuestError;

/// Quest 生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuestLifecycleState {
    Created,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl QuestLifecycleState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    fn from_quest_status(status: QuestStatus) -> Self {
        match status {
            QuestStatus::Completed => Self::Completed,
            QuestStatus::Failed => Self::Failed,
            QuestStatus::Cancelled => Self::Cancelled,
        }
    }
}

/// Quest 终止原因（仅内存态，不写入 L0 `Quest`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalReason {
    AllTasksCompleted,
    TaskFailed { task_id: String },
    Cancelled { reason: String },
    BudgetExhausted,
}

/// 终态事件发布位图：状态提交与事件发布分离，失败可重试且不重复。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TerminalEmissionState {
    /// 是否由显式 `cancel_quest` 进入取消终态（需要额外发 `QuestCancelled`）。
    pub quest_cancelled_required: bool,
    /// `QuestCancelled` 是否已成功发布。
    pub quest_cancelled_sent: bool,
    /// `ExecutionCompleted` 是否已成功发布。
    pub execution_completed_sent: bool,
    /// `QuestCompleted` 是否已成功发布。
    pub quest_completed_sent: bool,
}

impl TerminalEmissionState {
    pub fn for_cancel() -> Self {
        Self {
            quest_cancelled_required: true,
            ..Self::default()
        }
    }

    pub fn for_completion() -> Self {
        Self::default()
    }

    pub fn is_complete(&self) -> bool {
        if self.quest_cancelled_required {
            self.quest_cancelled_sent && self.quest_completed_sent
        } else {
            self.execution_completed_sent && self.quest_completed_sent
        }
    }
}

/// 终态事件种类；顺序由 `pending_terminal_events` 固定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalEventKind {
    QuestCancelled,
    ExecutionCompleted,
    QuestCompleted,
}

/// 单个 Quest 的唯一可变槽位。
#[derive(Debug, Clone)]
pub struct QuestSlot {
    pub quest: Quest,
    pub state: QuestLifecycleState,
    pub revision: u64,
    pub terminal: Option<TerminalReason>,
    /// 终态事件发布位图；`None` 表示尚未进入终态。
    pub terminal_emission: Option<TerminalEmissionState>,
}

/// 一次任务状态更新的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskUpdateOutcome {
    pub old_status: TaskStatus,
    pub transitioned: bool,
    pub completed: u32,
    pub total: u32,
    pub all_terminal: bool,
    /// 仅当本次更新首次预留终态时返回，供引擎在锁外发布终态事件。
    pub terminal_status: Option<QuestStatus>,
}

impl QuestSlot {
    pub fn new(quest: Quest) -> Self {
        Self {
            quest,
            state: QuestLifecycleState::Created,
            revision: 0,
            terminal: None,
            terminal_emission: None,
        }
    }

    pub fn restored(quest: Quest) -> Self {
        let all_terminal = all_tasks_terminal(&quest.tasks);
        let state = if all_terminal {
            QuestLifecycleState::from_quest_status(derive_quest_status(&quest.tasks))
        } else if quest.tasks.iter().any(|t| t.status == TaskStatus::Paused) {
            QuestLifecycleState::Paused
        } else if quest
            .tasks
            .iter()
            .any(|t| matches!(t.status, TaskStatus::Running | TaskStatus::Completed))
        {
            QuestLifecycleState::Running
        } else {
            QuestLifecycleState::Created
        };
        let terminal_emission = all_terminal.then_some(TerminalEmissionState {
            quest_cancelled_required: false,
            quest_cancelled_sent: true,
            execution_completed_sent: true,
            quest_completed_sent: true,
        });
        Self {
            quest,
            state,
            revision: 0,
            terminal: None,
            terminal_emission,
        }
    }

    /// 恢复并携带持久化元数据（revision / 终态事件位图），用于跨重启对账。
    pub fn restored_with_emission(
        quest: Quest,
        revision: u64,
        emission: Option<TerminalEmissionState>,
    ) -> Self {
        let mut slot = Self::restored(quest);
        slot.revision = revision;
        if let Some(emission) = emission {
            slot.terminal_emission = Some(emission);
        }
        slot
    }

    pub fn terminal_status(&self) -> Option<QuestStatus> {
        match self.state {
            QuestLifecycleState::Completed => Some(QuestStatus::Completed),
            QuestLifecycleState::Failed => Some(QuestStatus::Failed),
            QuestLifecycleState::Cancelled => Some(QuestStatus::Cancelled),
            QuestLifecycleState::Created
            | QuestLifecycleState::Running
            | QuestLifecycleState::Paused => None,
        }
    }

    pub fn pending_terminal_events(&self) -> Vec<TerminalEventKind> {
        let Some(emission) = self.terminal_emission else {
            return Vec::new();
        };
        if emission.is_complete() {
            return Vec::new();
        }
        let mut pending = Vec::new();
        if emission.quest_cancelled_required {
            if !emission.quest_cancelled_sent {
                pending.push(TerminalEventKind::QuestCancelled);
            }
        } else if !emission.execution_completed_sent {
            pending.push(TerminalEventKind::ExecutionCompleted);
        }
        if !emission.quest_completed_sent {
            pending.push(TerminalEventKind::QuestCompleted);
        }
        pending
    }

    /// 标记单个终态事件已发布；返回是否首次置位（幂等）。
    pub fn mark_terminal_event_sent(&mut self, kind: TerminalEventKind) -> bool {
        let Some(emission) = self.terminal_emission.as_mut() else {
            return false;
        };
        let target = match kind {
            TerminalEventKind::QuestCancelled => &mut emission.quest_cancelled_sent,
            TerminalEventKind::ExecutionCompleted => &mut emission.execution_completed_sent,
            TerminalEventKind::QuestCompleted => &mut emission.quest_completed_sent,
        };
        if *target {
            false
        } else {
            *target = true;
            true
        }
    }

    pub fn snapshot_quest(&self) -> Quest {
        self.quest.clone()
    }

    pub fn is_paused(&self) -> bool {
        self.state == QuestLifecycleState::Paused
    }

    pub fn update_task(
        &mut self,
        task_id: &str,
        status: TaskStatus,
    ) -> Result<TaskUpdateOutcome, QuestError> {
        let task_index = self
            .quest
            .tasks
            .iter()
            .position(|t| t.task_id == task_id)
            .ok_or_else(|| QuestError::TaskNotFound(task_id.to_string()))?;
        let old_status = self.quest.tasks[task_index].status;
        let total = self.quest.tasks.len() as u32;

        // 终态 Quest 只允许同态幂等更新（既有回归测试依赖此行为）。
        if self.state.is_terminal() || self.terminal_emission.is_some() {
            if old_status == status {
                let completed = count_completed(&self.quest.tasks);
                return Ok(TaskUpdateOutcome {
                    old_status,
                    transitioned: false,
                    completed,
                    total,
                    all_terminal: all_tasks_terminal(&self.quest.tasks),
                    terminal_status: None,
                });
            }
            return Err(QuestError::InvalidStatus(format!(
                "quest terminal: {:?}->{:?}",
                self.state, status
            )));
        }

        if !is_valid_task_transition(old_status, status) {
            return Err(QuestError::InvalidStatus(format!(
                "{old_status:?}->{status:?}"
            )));
        }

        let transitioned = old_status != status;
        if transitioned {
            self.quest.tasks[task_index].status = status;
            self.revision += 1;
        }
        let completed = count_completed(&self.quest.tasks);
        let all_terminal = all_tasks_terminal(&self.quest.tasks);

        if transitioned {
            if self.state == QuestLifecycleState::Created
                && matches!(status, TaskStatus::Running | TaskStatus::Paused)
            {
                self.state = if status == TaskStatus::Paused {
                    QuestLifecycleState::Paused
                } else {
                    QuestLifecycleState::Running
                };
            } else if self.state == QuestLifecycleState::Paused && status == TaskStatus::Running {
                self.state = QuestLifecycleState::Running;
            }
        }

        let mut terminal_status = None;
        if all_terminal && transitioned && self.terminal_emission.is_none() {
            let status = derive_quest_status(&self.quest.tasks);
            self.reserve_terminal(status);
            terminal_status = Some(status);
        }

        Ok(TaskUpdateOutcome {
            old_status,
            transitioned,
            completed,
            total,
            all_terminal,
            terminal_status,
        })
    }

    pub fn reserve_completion(&mut self) -> Option<QuestStatus> {
        if self.terminal_emission.is_some() {
            return None;
        }
        let status = derive_quest_status(&self.quest.tasks);
        self.reserve_terminal(status);
        Some(status)
    }

    fn reserve_terminal(&mut self, status: QuestStatus) {
        self.terminal_emission = Some(TerminalEmissionState::for_completion());
        self.state = QuestLifecycleState::from_quest_status(status);
        self.revision += 1;
        self.terminal = Some(match status {
            QuestStatus::Completed => TerminalReason::AllTasksCompleted,
            QuestStatus::Failed => {
                let task_id = self
                    .quest
                    .tasks
                    .iter()
                    .find(|t| t.status == TaskStatus::Failed)
                    .map(|t| t.task_id.clone())
                    .unwrap_or_default();
                TerminalReason::TaskFailed { task_id }
            }
            QuestStatus::Cancelled => TerminalReason::Cancelled {
                reason: "task_cancelled".to_string(),
            },
        });
    }

    pub fn cancel(&mut self, requested_by: &str) -> Result<bool, QuestError> {
        if self.state == QuestLifecycleState::Cancelled {
            return Ok(false);
        }
        if self.state.is_terminal() {
            return Err(QuestError::InvalidStatus(format!(
                "cannot cancel terminal quest: {:?}",
                self.state
            )));
        }
        self.state = QuestLifecycleState::Cancelled;
        self.terminal = Some(TerminalReason::Cancelled {
            reason: requested_by.to_string(),
        });
        self.terminal_emission = Some(TerminalEmissionState::for_cancel());
        self.revision += 1;
        Ok(true)
    }

    pub fn pause(&mut self) -> Result<bool, QuestError> {
        if self.state.is_terminal() {
            return Err(QuestError::InvalidStatus(format!(
                "cannot pause terminal quest: {:?}",
                self.state
            )));
        }
        if self.state == QuestLifecycleState::Paused {
            return Ok(false);
        }
        self.state = QuestLifecycleState::Paused;
        self.revision += 1;
        Ok(true)
    }

    pub fn resume(&mut self) -> Result<bool, QuestError> {
        if self.state.is_terminal() {
            return Err(QuestError::InvalidStatus(format!(
                "cannot resume terminal quest: {:?}",
                self.state
            )));
        }
        if self.state != QuestLifecycleState::Paused {
            return Ok(false);
        }
        self.state = QuestLifecycleState::Running;
        self.revision += 1;
        Ok(true)
    }

    pub fn set_checkpoint_id(&mut self, checkpoint_id: &str) -> bool {
        let should_update = self
            .quest
            .checkpoint_id
            .as_deref()
            .is_none_or(|current| checkpoint_id > current);
        if should_update {
            self.quest.checkpoint_id = Some(checkpoint_id.to_string());
            self.revision += 1;
        }
        should_update
    }

    pub fn set_priority(&mut self, priority: u8) -> bool {
        if self.quest.priority == priority {
            return false;
        }
        self.quest.priority = priority;
        self.revision += 1;
        true
    }

    pub fn set_thinking_mode(&mut self, mode: ThinkingMode) -> bool {
        if self.quest.thinking_mode == mode {
            return false;
        }
        self.quest.thinking_mode = mode;
        self.revision += 1;
        true
    }
}

pub fn count_completed(tasks: &[Task]) -> u32 {
    tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .count() as u32
}

pub fn all_tasks_terminal(tasks: &[Task]) -> bool {
    tasks.iter().all(|t| {
        matches!(
            t.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
        )
    })
}

/// 与 S1 已实现口径一致：Failed > Cancelled > Completed，空集合或未完成回退 Failed。
pub fn derive_quest_status(tasks: &[Task]) -> QuestStatus {
    use TaskStatus::*;
    if tasks.iter().any(|t| t.status == Failed) {
        QuestStatus::Failed
    } else if tasks.iter().any(|t| t.status == Cancelled) {
        QuestStatus::Cancelled
    } else if !tasks.is_empty() && tasks.iter().all(|t| t.status == Completed) {
        QuestStatus::Completed
    } else {
        QuestStatus::Failed
    }
}

pub fn is_valid_task_transition(from: TaskStatus, to: TaskStatus) -> bool {
    use TaskStatus::*;
    matches!(
        (from, to),
        (Pending, Running)
            | (Pending, Paused)
            | (Pending, Failed)
            | (Pending, Cancelled)
            | (Running, Paused)
            | (Running, Completed)
            | (Running, Failed)
            | (Running, Cancelled)
            | (Paused, Running)
            | (Paused, Completed)
            | (Paused, Failed)
            | (Paused, Cancelled)
            | (Pending, Pending)
            | (Running, Running)
            | (Paused, Paused)
            | (Completed, Completed)
            | (Failed, Failed)
            | (Cancelled, Cancelled)
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn quest() -> Quest {
        Quest {
            quest_id: "q-1".into(),
            title: "t".into(),
            tasks: vec![Task {
                task_id: "task-0".into(),
                description: "d".into(),
                status: TaskStatus::Pending,
                dependencies: vec![],
            }],
            thinking_mode: ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        }
    }

    #[test]
    fn paused_transitions_are_valid_and_terminal_is_irreversible() {
        assert!(is_valid_task_transition(
            TaskStatus::Running,
            TaskStatus::Paused
        ));
        assert!(is_valid_task_transition(
            TaskStatus::Paused,
            TaskStatus::Running
        ));
        assert!(is_valid_task_transition(
            TaskStatus::Paused,
            TaskStatus::Completed
        ));
        assert!(!is_valid_task_transition(
            TaskStatus::Completed,
            TaskStatus::Paused
        ));
    }

    #[test]
    fn cancel_is_idempotent_and_terminal() {
        let mut slot = QuestSlot::new(quest());
        assert!(slot.cancel("op").unwrap());
        assert!(!slot.cancel("op").unwrap());
        assert_eq!(slot.state, QuestLifecycleState::Cancelled);
        assert!(slot.state.is_terminal());
    }

    #[test]
    fn completion_is_reserved_once() {
        let mut slot = QuestSlot::new(quest());
        slot.update_task("task-0", TaskStatus::Running).unwrap();
        let outcome = slot.update_task("task-0", TaskStatus::Completed).unwrap();
        assert_eq!(outcome.terminal_status, Some(QuestStatus::Completed));
        let again = slot.reserve_completion();
        assert_eq!(again, None);
    }

    #[test]
    fn derive_status_prefers_failed_then_cancelled() {
        let mut q = quest();
        q.tasks[0].status = TaskStatus::Cancelled;
        assert_eq!(derive_quest_status(&q.tasks), QuestStatus::Cancelled);
        q.tasks[0].status = TaskStatus::Failed;
        assert_eq!(derive_quest_status(&q.tasks), QuestStatus::Failed);
    }

    #[test]
    fn completion_emission_bitmap_tracks_pending_events() {
        let mut slot = QuestSlot::new(quest());
        slot.update_task("task-0", TaskStatus::Running).unwrap();
        slot.update_task("task-0", TaskStatus::Completed).unwrap();
        assert_eq!(
            slot.pending_terminal_events(),
            vec![
                TerminalEventKind::ExecutionCompleted,
                TerminalEventKind::QuestCompleted
            ]
        );
        assert!(slot.mark_terminal_event_sent(TerminalEventKind::ExecutionCompleted));
        assert!(!slot.mark_terminal_event_sent(TerminalEventKind::ExecutionCompleted));
        assert_eq!(
            slot.pending_terminal_events(),
            vec![TerminalEventKind::QuestCompleted]
        );
        assert!(slot.mark_terminal_event_sent(TerminalEventKind::QuestCompleted));
        assert!(slot.pending_terminal_events().is_empty());
        assert!(slot.terminal_emission.is_some_and(|e| e.is_complete()));
    }

    #[test]
    fn cancel_emission_requires_quest_cancelled_then_completed() {
        let mut slot = QuestSlot::new(quest());
        assert!(slot.cancel("user").unwrap());
        assert_eq!(
            slot.pending_terminal_events(),
            vec![
                TerminalEventKind::QuestCancelled,
                TerminalEventKind::QuestCompleted
            ]
        );
        assert!(!slot
            .pending_terminal_events()
            .contains(&TerminalEventKind::ExecutionCompleted));
    }

    #[test]
    fn restored_terminal_slot_has_no_pending_events() {
        let mut q = quest();
        q.tasks[0].status = TaskStatus::Completed;
        let slot = QuestSlot::restored(q);
        assert!(slot.pending_terminal_events().is_empty());
        assert!(slot.terminal_emission.is_some_and(|e| e.is_complete()));
    }
}
