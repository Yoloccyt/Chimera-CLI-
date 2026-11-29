//! L5 进化算子、卡片反馈与父本/变体事件消费模块。

pub mod card_feedback;
pub mod parent_context;
pub mod router;
pub mod variant_subscriber;

pub use card_feedback::{spawn_card_feedback_loop, SharedOperatorRouter};
pub use parent_context::{ParentContextProvider, ParentSelection};
pub use router::{
    EvolutionOperatorRouter, MemorySynthesizer, OperatorAggregate, OperatorSelectionRecord,
    HISTORY_CAP,
};
pub use variant_subscriber::{
    spawn_variant_event_subscriber, ApprovedVariant, ApprovedVariantRegistry,
    ParentSelectionHistory, ParentSelectionRecord,
};
