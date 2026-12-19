//! L10 兼容层 — `WikiGenerator` 嵌入端口注入的迁移出口(W-V7 P4 依赖倒置)
//!
//! 对应架构层:L10 Interface;对应任务:SubTask 4.4 依赖倒置(BREAKING)。
//!
//! # WHY 本模块存在
//! `repo_wiki::WikiGenerator::with_text_encoder(nmc_encoder::TextPerceptor)` 在
//! W-V7 P4 被**移除**(BREAKING,零生产调用方已证),取而代之的是
//! `with_embedder(Arc<dyn TextEmbeddingPort>)` —— L5 只认 L0 契约,不再被焊死在
//! L2 具体编码器上。本模块给历史调用方一个稳定的迁移点。
//!
//! # WHY 这里没有 `with_text_encoder_compat`
//! 首选形态本是 `pub trait WikiGeneratorExt { fn with_text_encoder_compat(self,
//! encoder: nmc_encoder::TextPerceptor) -> Self; }`,但 `chimera-cli` 的
//! `[dependencies]` **没有** `nmc-encoder`,而本波次硬约束是「不得新增任何其它
//! 依赖」⇒ 兼容层**因无依赖而简化**:本模块只提供**不引用 `nmc_encoder` 类型**的
//! 便利函数。需要 L2 `TextPerceptor` 适配的调用方,应在**已依赖 nmc-encoder 的
//! 宿主 crate** 内自行实现 `TextEmbeddingPort`,再把 `Arc<dyn TextEmbeddingPort>`
//! 传进来 —— 这正是依赖倒置想要的效果:适配责任回到知道具体编码器的那一层。

use std::sync::Arc;

use nexus_contracts::knowledge::TextEmbeddingPort;
use repo_wiki::WikiGenerator;

/// 以注入的 L0 文本嵌入端口构造 [`WikiGenerator`]。
///
/// 等价于 `WikiGenerator::new().with_embedder(embedder)`;抽成函数是为了让
/// `with_text_encoder` 的历史调用方有一处签名不再绑定 L2 类型的迁移落点。
///
/// # WHY 只包 `new()`
/// 不提供「在已有生成器上追加端口」的变体:`with_embedder` 本身已是链式方法,
/// 再包一层只会制造第二套等价入口。
#[must_use]
pub fn wiki_generator_with_embedder(embedder: Arc<dyn TextEmbeddingPort>) -> WikiGenerator {
    WikiGenerator::new().with_embedder(embedder)
}
