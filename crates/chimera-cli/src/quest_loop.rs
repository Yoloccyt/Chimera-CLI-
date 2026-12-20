//! Quest 生命周期桥的 L10 兼容入口。
//!
//! 运行实现已归位到 L9 `quest_engine::runtime`；本模块只保留旧导入路径，
//! 不再在组合根持有 L9 组件或构造 L8 裁决器。

pub use quest_engine::runtime::{spawn_quest_lifecycle_bridge, QuestLoopHandles};
