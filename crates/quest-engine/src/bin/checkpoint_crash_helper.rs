//! 进程级崩溃测试辅助：持续保存检查点，供父进程中途强杀。

#![forbid(unsafe_code)]

use std::sync::Arc;

use nexus_contracts::{Quest, Task, TaskStatus, ThinkingMode};
use quest_engine::CheckpointManager;

fn quest() -> Quest {
    Quest {
        quest_id: "q-process-crash".into(),
        title: "crash".into(),
        tasks: vec![Task {
            task_id: "task-0".into(),
            description: "persist".into(),
            status: TaskStatus::Pending,
            dependencies: vec![],
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next() else {
        return;
    };
    let Some(marker) = args.next() else {
        return;
    };
    let manager = CheckpointManager::with_max_keep(dir.into(), 64);
    let mut first = true;
    loop {
        let _ = manager.save(Arc::new(quest())).await;
        if first {
            let _ = std::fs::write(&marker, b"ready");
            first = false;
        }
    }
}
