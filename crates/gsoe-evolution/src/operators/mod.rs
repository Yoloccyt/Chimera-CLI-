//! L5 进化算子、卡片反馈与父本/变体事件消费模块。

pub mod card_feedback;
pub mod feedback;
pub mod parent_context;
pub mod router;
pub mod variant_subscriber;

pub use card_feedback::{spawn_card_feedback_loop, SharedOperatorRouter};
pub use feedback::{
    lock_feedback_state, ApprovedVariant, EvolutionFeedbackState, FeedbackMetrics,
    ParentSelectionRecord, APPROVED_CAP, PARENT_HISTORY_CAP, VISIT_MAP_CAP,
};
pub use parent_context::{ParentContextProvider, ParentSelection};
pub use router::{
    EvolutionOperatorRouter, MemorySynthesizer, OperatorAggregate, OperatorSelectionRecord,
    PreparedExecution, HISTORY_CAP,
};
pub use variant_subscriber::spawn_variant_event_subscriber;
