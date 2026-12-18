//! L10→L9 配置映射与检查点/TTG 装配契约。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use chimera_cli::composition;
use chimera_cli::config_types::QuestConfig;
use event_bus::EventBus;
use nexus_contracts::{MultimodalInput, UserIntent};
use tempfile::tempdir;

#[test]
fn cli_quest_config_maps_explicit_fields_to_engine() {
    let cfg = QuestConfig {
        auto_decompose: false,
        max_tasks_per_quest: 7,
        checkpoint_interval_tasks: Some(5),
        ..QuestConfig::default()
    };
    let engine_cfg = cfg.to_engine();
    assert_eq!(engine_cfg.max_tasks_per_quest, 7);
    assert!(!engine_cfg.auto_decompose);
    assert_eq!(engine_cfg.checkpoint_interval, 5);

    let default_cfg = QuestConfig::default().to_engine();
    assert_eq!(default_cfg.max_tasks_per_quest, 20);
    assert!(default_cfg.auto_decompose);
    assert_eq!(default_cfg.checkpoint_interval, 3, "None 时使用引擎默认");
}

#[tokio::test]
async fn checkpoint_engine_wires_ttg_and_wal() {
    let tmp = tempdir().unwrap();
    let bus = EventBus::new();
    let engine = composition::build_checkpoint_engine(&bus, tmp.path().to_path_buf());
    assert!(engine.ttg_governor().is_some(), "TUI 检查点引擎应装配 TTG");

    let quest = engine
        .create_quest(UserIntent {
            intent_id: "intent-l9".into(),
            raw_text: "任务。".into(),
            multimodal_inputs: vec![MultimodalInput::Text("任务".into())],
            risk_level: 0,
        })
        .await
        .unwrap();
    engine.save_checkpoint(&quest.quest_id).await.unwrap();
    assert!(
        tmp.path().join("checkpoint.wal").exists(),
        "检查点保存应写入 WAL"
    );
}
