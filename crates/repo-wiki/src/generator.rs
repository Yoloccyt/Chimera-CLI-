//! Wiki 生成器 — 从 Quest 结果提取知识条目
//!
//! 对应架构层:L5 Knowledge
//!
//! # 职责
//! 将 `nexus_contracts::domain::Quest` 中已完成的 Task 转化为 `WikiEntry`,
//! 实现知识沉淀(ISCM:跨层共享索引)。
//!
//! # 嵌入生成两条路径(WHY,W-V7 P4 依赖倒置后)
//! 1. **L0 端口语义路径**(`with_embedder` + [`WikiGenerator::embed_async`]):
//!    注入 `nexus_contracts::knowledge::TextEmbeddingPort` 的**任意**实现 —— L5
//!    不再认识任何具体编码器,只认 L0 契约(依赖倒置)。维度由端口实现决定
//!    (原实现是 L2 nmc-encoder 的 `TextPerceptor`:ONNX 可用时 384 维语义嵌入
//!    all-MiniLM-L6-v2,无模型时降级为字节频率统计 text_dim 维,默认 256;
//!    该适配现由调用方在 L10/L9 侧提供)。
//! 2. **占位哈希路径**(默认,`new()`/关联函数/同步 [`WikiGenerator::embed`]):
//!    内容 SHA-256 扩展为 512-dim 确定性占位向量(与 `nexus_core::CLV::DIMENSION`
//!    对齐),满足去重与测试需求。
//!
//! # 维度契约(WHY)
//! 两条路径输出维度不同,调用方须保证 `WikiConfig.vector_dim` 与所选路径的
//! 嵌入维度一致(详见 `types.rs` 注释)。占位路径保持历史 512 维零破坏;
//! `with_vector_dim` 显式指定输出维度,端口输出维度不符时回退到该维度的占位向量。
//!
//! # WHY 同步 `embed()` 只能走占位路径(不可用 `block_on`)
//! L0 `TextEmbeddingPort::embed` 是**异步**方法,而 [`WikiGenerator::embed`] 是
//! **同步**方法,且被 `generate_from_quest` / `generate_ingest_entries` /
//! `knowledge_ports::WikiTextEmbedder`(经 `spawn_blocking`)调用。若在同步方法内
//! 用 `block_on` / `futures::executor::block_on` 驱动异步端口,会阻塞当前 runtime
//! 线程,而端口 future 恰恰需要该线程推进 ⇒ 在 async 上下文**死锁**。
//! 因此:同步面恒走 SHA-256 占位(生产零端口注入 ⇒ 行为逐位不变),语义嵌入只经
//! 新增的异步 [`WikiGenerator::embed_async`] 暴露。

use std::sync::Arc;

use chrono::Utc;
use nexus_contracts::knowledge::{EmbeddingError, TextEmbeddingPort};
use nexus_contracts::{Quest, TaskStatus};
use sha2::{Digest, Sha256};

use crate::types::WikiEntry;

/// Wiki 生成器 — 可选注入 L0 文本嵌入端口,默认占位哈希嵌入
pub struct WikiGenerator {
    /// 可选的 L0 文本嵌入端口(W-V7 P4 依赖倒置)
    ///
    /// 字段名保留历史 `text_encoder` 字样以便 diff 可追溯,但类型已由 L2
    /// `nmc_encoder::TextPerceptor` 倒置为 L0 `TextEmbeddingPort`:L5 只认契约,
    /// 不再认识任何具体编码器。`None` 时走占位哈希路径(默认,向后兼容);
    /// `Some` 时经 [`Self::embed_async`] 走端口语义路径。
    text_encoder: Option<Arc<dyn TextEmbeddingPort>>,
    /// 显式输出维度;None 时占位路径用 512,端口路径保留端口自身维度
    vector_dim: Option<usize>,
}

impl Default for WikiGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl WikiGenerator {
    /// 创建无编码器的生成器(占位哈希路径,行为与历史版本一致)
    pub fn new() -> Self {
        Self {
            text_encoder: None,
            vector_dim: None,
        }
    }

    /// 显式指定生成嵌入的输出维度(默认占位路径为 512)
    ///
    /// 编码器输出维度不符时使用同维度的确定性占位向量,避免静默破坏
    /// `WikiConfig.vector_dim` 契约。
    pub fn with_vector_dim(mut self, dim: usize) -> Self {
        self.vector_dim = Some(dim);
        self
    }

    /// 注入 L0 文本嵌入端口(语义嵌入路径,W-V7 P4 依赖倒置)
    ///
    /// **BREAKING**:取代已移除的 `with_text_encoder(encoder: nmc_encoder::TextPerceptor)`
    /// —— 后者把 L5 焊死在 L2 具体编码器上。倒置后 L5 只认 L0
    /// `TextEmbeddingPort`,具体编码器(如 nmc-encoder 的 `TextPerceptor`)由调用方
    /// 在 L10/L9 侧适配后注入;`repo-wiki` 的生产依赖面因此不再含 `nmc-encoder`。
    ///
    /// WHY 取 `self` 而非关联函数:保留链式构造中已设置的 `vector_dim`
    /// (旧 `with_text_encoder` 是关联函数,会静默把 `vector_dim` 重置为 `None`)。
    ///
    /// WHY 注入端口只对 [`Self::embed_async`] 生效:同步 [`Self::embed`] 不得
    /// `block_on` 异步端口(死锁,见模块文档),故同步面恒走占位路径。
    #[must_use]
    pub fn with_embedder(mut self, embedder: Arc<dyn TextEmbeddingPort>) -> Self {
        self.text_encoder = Some(embedder);
        self
    }

    /// 关联函数入口(向后兼容):默认占位哈希路径
    ///
    /// 等价于 `WikiGenerator::new().generate_from_quest(quest)`,
    /// 历史调用方(quest-engine/chimera-mas 等)零改动。
    pub fn from_quest_result(quest: &Quest) -> Vec<WikiEntry> {
        Self::new().generate_from_quest(quest)
    }

    /// 从 Quest 结果生成 Wiki 条目(实例方法,同步面恒走占位嵌入)
    ///
    /// 为每个 `TaskStatus::Completed` 的 Task 生成一个 `WikiEntry`:
    /// - `entry_id`:`{quest_id}::{task_id}`(保证全局唯一)
    /// - `title`:Task description 前 50 字符(防止过长)
    /// - `content`:Task description 全文
    /// - `tags`:`["quest", quest_id]`(便于按 Quest 过滤)
    /// - `embedding`:SHA-256 占位(同步 [`Self::embed`];注入端口不改变本路径)
    pub fn generate_from_quest(&self, quest: &Quest) -> Vec<WikiEntry> {
        self.generate_task_entries(quest)
    }

    /// 生成 ingest 计划条目(L5 重构计划 §3.6,`WikiStore::ingest_quest` 专用)
    ///
    /// 在任务条目之外**前置一个确定性 Quest 摘要条目**:
    /// - `entry_id` = `quest_id`(摘要条目即 Quest 实体的知识落点)
    /// - `title` = Quest title(截断到 50 字符);`content` = Quest title 全文
    /// - `tags` = `["quest", quest_id]`
    ///
    /// WHY 摘要条目:Quest 锚点 `entity_id = quest_id`,`resolve_anchor` 按
    /// entry_id 精确解析 ⇒ 锚点要可解析,必须有 `entry_id = quest_id` 的条目
    /// 承载(D-03 的根因正是条目 ID 与锚点 entity_id 错配)。摘要条目使
    /// 「Quest 实体 → 知识条目」成为一等公民,任务条目则按
    /// `{quest_id}::{task_id}` 承接 Task 锚点。
    ///
    /// 与 `generate_from_quest` 的关系:本方法**不替代**它——后者保持
    /// 「只产任务条目」的历史语义(repo-wiki/quest-engine 既有调用方与测试
    /// 依赖该语义),ingest 路径单独走本方法。
    pub fn generate_ingest_entries(&self, quest: &Quest) -> Vec<WikiEntry> {
        let now = Utc::now();
        let summary = WikiEntry {
            entry_id: quest.quest_id.clone(),
            title: Self::truncate_title(&quest.title, 50),
            content: quest.title.clone(),
            tags: vec!["quest".into(), quest.quest_id.clone()],
            embedding: self.embed(&quest.title),
            created_at: now,
            updated_at: now,
            // WHY None: 与任务条目同口径,视为 Current(is_current() 对 None 为 true)
            temporal_meta: None,
        };

        let task_entries = self.generate_task_entries(quest);
        let mut entries = Vec::with_capacity(1 + task_entries.len());
        entries.push(summary);
        entries.extend(task_entries);
        entries
    }

    /// 为每个 `TaskStatus::Completed` 的 Task 生成一个任务条目
    /// (`generate_from_quest` / `generate_ingest_entries` 共享的任务条目内核)
    fn generate_task_entries(&self, quest: &Quest) -> Vec<WikiEntry> {
        let now = Utc::now();
        let quest_tag = quest.quest_id.clone();

        quest
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Completed)
            .map(|task| {
                let embedding = self.embed(&task.description);
                let title = Self::truncate_title(&task.description, 50);

                WikiEntry {
                    entry_id: format!("{}::{}", quest.quest_id, task.task_id),
                    title,
                    content: task.description.clone(),
                    tags: vec!["quest".into(), quest_tag.clone()],
                    embedding,
                    created_at: now,
                    updated_at: now,
                    // P3-W11.2: 新生成条目默认无 temporal_meta(视为 Current,向后兼容)
                    // WHY None: is_current() 对 None 返回 true,语义等价于 Current 状态
                    temporal_meta: None,
                }
            })
            .collect()
    }

    /// 生成内容嵌入 — 同步面,恒走 SHA-256 占位哈希路径
    ///
    /// # WHY 不再按注入端口分支(依赖倒置的必然结果)
    /// L0 `TextEmbeddingPort::embed` 是异步的;在同步方法内用 `block_on` 驱动它会
    /// 阻塞当前 runtime 线程,而端口 future 恰恰需要该线程推进 ⇒ 在 async 上下文
    /// **死锁**(见模块文档)。故同步面只保留占位路径。
    ///
    /// # 行为不变性(WHY 可以断言逐位不变)
    /// 倒置前全仓 `with_text_encoder` **零生产调用方**,生产恒走 `None` 分支
    /// ⇒ 本方法对生产调用方(`generate_from_quest` / `generate_ingest_entries` /
    /// `knowledge_ports::WikiTextEmbedder` 的 `spawn_blocking`)输出与倒置前
    /// **逐位一致**(同维度、同 SHA-256 扩展、同归一化)。需要语义嵌入的调用方
    /// 改走 [`Self::embed_async`]。
    pub fn embed(&self, content: &str) -> Vec<f32> {
        let dim = self.vector_dim.unwrap_or(512);
        Self::placeholder_embedding_with_dim(content, dim)
    }

    /// 生成内容嵌入 — 异步面,优先使用注入的 L0 文本嵌入端口
    ///
    /// # 语义
    /// - **未注入端口**:回退到与同步 [`Self::embed`] **逐位一致**的 SHA-256 占位向量。
    /// - **已注入端口**:取端口输出;当 `with_vector_dim` 显式指定了维度而端口输出
    ///   维度不符时,回退到该维度的占位向量并记录 warning —— 避免静默破坏
    ///   `WikiConfig.vector_dim` 契约(与倒置前 `embed()` 的维度守卫同口径)。
    /// - **端口失败**:以 [`EmbeddingError`] **显式上抛**。WHY 不再 fail-open:
    ///   端口是调用方注入的实现,其失败是「注入物不可用」的确定信号;吞掉它会让
    ///   调用方误以为拿到了语义向量,把故障藏进知识库。降级只保留在**维度不符**
    ///   这一「端口可用但与存储契约错配」的情形。
    ///
    /// # WHY 必须是 async 而非同步
    /// 端口契约 `TextEmbeddingPort::embed` 返回 boxed future;本方法在 async 上下文
    /// 直接 `.await` 它,不引入任何 `block_on`,因此无死锁面。
    pub async fn embed_async(&self, content: &str) -> Result<Vec<f32>, EmbeddingError> {
        let dim = self.vector_dim.unwrap_or(512);
        let Some(port) = self.text_encoder.as_ref() else {
            return Ok(Self::placeholder_embedding_with_dim(content, dim));
        };

        let embedding = port.embed(content).await?;
        if self.vector_dim.is_none() || embedding.values.len() == dim {
            return Ok(embedding.values);
        }

        tracing::warn!(
            expected = dim,
            actual = embedding.values.len(),
            "注入端口的嵌入维度不符,回退同维度占位哈希嵌入"
        );
        Ok(Self::placeholder_embedding_with_dim(content, dim))
    }

    /// 将 SHA-256 哈希(32 字节)扩展为 512-dim f32 向量
    ///
    /// WHY:无注入端口时的确定性占位向量,用于验证检索流程与去重。
    ///
    /// 算法:32 字节哈希 → 每字节重复 16 次 → 归一化到 [0, 1]
    /// 32 × 16 = 512,正好填满 CLV 维度。
    #[cfg(test)]
    fn placeholder_embedding(content: &str) -> Vec<f32> {
        Self::placeholder_embedding_with_dim(content, 512)
    }

    /// 按指定维度扩展 SHA-256;512 维时逐字节重复 16 次,与历史输出完全一致
    fn placeholder_embedding_with_dim(content: &str, dim: usize) -> Vec<f32> {
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let hash = hasher.finalize();

        (0..dim)
            .map(|index| f32::from(hash[index % hash.len()]) / 255.0)
            .collect()
    }

    /// 截断标题到指定最大长度(按字符数,非字节数)
    ///
    /// WHY:Task description 可能很长,作为标题需截断以保持可读性。
    /// 按 `char` 而非 `byte` 截断,避免 UTF-8 多字节字符被切断。
    fn truncate_title(s: &str, max_chars: usize) -> String {
        if s.chars().count() <= max_chars {
            return s.to_string();
        }
        let truncated: String = s.chars().take(max_chars).collect();
        format!("{truncated}...")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::knowledge::{EmbeddingSpec, EncoderId, QueryEmbedding};
    use nexus_contracts::{Task, ThinkingMode};
    use nmc_encoder::{PerceptionInput, Perceptor};
    use std::future::Future;
    use std::pin::Pin;

    /// 测试面 L0 端口实现 — 把 L2 `nmc_encoder::TextPerceptor` 适配为
    /// `TextEmbeddingPort`。
    ///
    /// WHY 只存在于测试面:依赖倒置后 L5 生产代码不再引用 nmc-encoder(该依赖已
    /// 降为 `[dev-dependencies]`),具体编码器的适配由调用方在 L10/L9 侧提供;
    /// 这里保留同一适配是为了让原「端口语义路径」的断言语义逐条可验证。
    struct NmcTextEmbedder {
        perceptor: nmc_encoder::TextPerceptor,
    }

    impl TextEmbeddingPort for NmcTextEmbedder {
        fn embed<'a>(
            &'a self,
            text: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<QueryEmbedding, EmbeddingError>> + Send + 'a>>
        {
            Box::pin(async move {
                let input = PerceptionInput::Text(text.to_string());
                let element = self
                    .perceptor
                    .perceive(&input)
                    .map_err(|error| EmbeddingError::Failed(error.to_string()))?;
                Ok(QueryEmbedding {
                    spec: EmbeddingSpec {
                        dim: element.embedding.len(),
                        encoder: EncoderId::new("nmc-text-perceptor"),
                    },
                    values: element.embedding,
                })
            })
        }
    }

    /// 默认 `NmcConfig`(model_dir 空)⇒ 字节频率降级路径,输出 text_dim 维。
    fn nmc_embedder() -> Arc<dyn TextEmbeddingPort> {
        Arc::new(NmcTextEmbedder {
            perceptor: nmc_encoder::TextPerceptor::new(nmc_encoder::NmcConfig::default()),
        })
    }

    fn make_quest_with_tasks(tasks: Vec<Task>) -> Quest {
        Quest {
            quest_id: "q-1".into(),
            title: "测试 Quest".into(),
            tasks,
            thinking_mode: ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        }
    }

    fn make_task(id: &str, desc: &str, status: TaskStatus) -> Task {
        Task {
            task_id: id.into(),
            description: desc.into(),
            status,
            dependencies: vec![],
        }
    }

    #[test]
    fn test_from_quest_result_only_completed() {
        let quest = make_quest_with_tasks(vec![
            make_task("t-1", "任务一", TaskStatus::Completed),
            make_task("t-2", "任务二", TaskStatus::Pending),
            make_task("t-3", "任务三", TaskStatus::Completed),
        ]);

        let entries = WikiGenerator::from_quest_result(&quest);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].entry_id, "q-1::t-1");
        assert_eq!(entries[1].entry_id, "q-1::t-3");
    }

    #[test]
    fn test_from_quest_result_no_completed() {
        let quest = make_quest_with_tasks(vec![
            make_task("t-1", "任务一", TaskStatus::Pending),
            make_task("t-2", "任务二", TaskStatus::Failed),
        ]);

        let entries = WikiGenerator::from_quest_result(&quest);
        assert!(entries.is_empty());
    }

    #[test]
    fn test_entry_tags_contain_quest_id() {
        let quest = make_quest_with_tasks(vec![make_task("t-1", "任务一", TaskStatus::Completed)]);

        let entries = WikiGenerator::from_quest_result(&quest);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].tags.contains(&"quest".to_string()));
        assert!(entries[0].tags.contains(&"q-1".to_string()));
    }

    #[test]
    fn test_entry_embedding_is_512_dim() {
        let quest = make_quest_with_tasks(vec![make_task("t-1", "任务一", TaskStatus::Completed)]);

        let entries = WikiGenerator::from_quest_result(&quest);
        assert_eq!(entries[0].embedding.len(), 512);
    }

    #[test]
    fn test_placeholder_embedding_deterministic() {
        let e1 = WikiGenerator::placeholder_embedding("hello");
        let e2 = WikiGenerator::placeholder_embedding("hello");
        assert_eq!(e1, e2);

        let e3 = WikiGenerator::placeholder_embedding("world");
        assert_ne!(e1, e3);
    }

    #[test]
    fn test_placeholder_embedding_range() {
        let emb = WikiGenerator::placeholder_embedding("test content");
        assert_eq!(emb.len(), 512);
        // 所有值应在 [0, 1] 范围内
        for &v in &emb {
            assert!((0.0..=1.0).contains(&v), "value out of range: {v}");
        }
    }

    #[test]
    fn test_truncate_title_short() {
        assert_eq!(WikiGenerator::truncate_title("短标题", 50), "短标题");
    }

    #[test]
    fn test_truncate_title_long() {
        let long = "a".repeat(100);
        let truncated = WikiGenerator::truncate_title(&long, 50);
        assert_eq!(truncated.len(), 53); // 50 chars + "..."
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn test_truncate_title_unicode() {
        let long = "中".repeat(60);
        let truncated = WikiGenerator::truncate_title(&long, 50);
        // 50 个"中" + "..."
        assert_eq!(truncated.chars().count(), 53);
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn test_entry_title_from_description() {
        let quest = make_quest_with_tasks(vec![make_task(
            "t-1",
            "实现 Wiki 存储层",
            TaskStatus::Completed,
        )]);

        let entries = WikiGenerator::from_quest_result(&quest);
        assert_eq!(entries[0].title, "实现 Wiki 存储层");
        assert_eq!(entries[0].content, "实现 Wiki 存储层");
    }

    // === P1-1:端口语义编码路径测试(依赖倒置后经 embed_async) ===
    //
    // WHY 这三例从同步 `embed()` 迁到异步 `embed_async()`:倒置后端口是 L0
    // 异步契约,同步面不得 `block_on` 它(死锁,见模块文档),故端口语义路径只能
    // 经异步面验证。断言语义(维度 / 确定性 / 可区分 / 维度不符回退占位)逐条不变,
    // 变的只是被测入口与端口实现来源。

    /// 注入端口后 `embed_async` 走 NMC 字节频率降级路径(无 ONNX 模型时 text_dim 维)
    #[tokio::test]
    async fn test_embed_async_with_port_byte_frequency_fallback() {
        let generator = WikiGenerator::new().with_embedder(nmc_embedder());

        let embedding = generator
            .embed_async("Tokio 是 Rust 的异步运行时")
            .await
            .expect("端口路径必须成功");
        // 字节频率降级路径输出维度 = text_dim(默认 256),而非占位路径的 512
        assert_eq!(embedding.len(), 256);
        // 确定性:相同输入两次嵌入结果一致
        let again = generator
            .embed_async("Tokio 是 Rust 的异步运行时")
            .await
            .expect("端口路径必须成功");
        assert_eq!(embedding, again);
    }

    /// 端口语义路径下不同文本产生不同嵌入(字节频率桶计数)
    #[tokio::test]
    async fn test_embed_async_with_port_distinguishes_content() {
        let generator = WikiGenerator::new().with_embedder(nmc_embedder());

        let a = generator
            .embed_async("异步并发")
            .await
            .expect("端口路径必须成功");
        let b = generator
            .embed_async("同步串行")
            .await
            .expect("端口路径必须成功");
        assert_ne!(a, b);
    }

    #[test]
    fn test_explicit_generator_dimension_applies_to_embed_and_quest() {
        let quest =
            make_quest_with_tasks(vec![make_task("t-1", "维度契约", TaskStatus::Completed)]);
        let generator = WikiGenerator::new().with_vector_dim(256);

        assert_eq!(generator.embed("维度契约").len(), 256);
        let entries = generator.generate_from_quest(&quest);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].embedding.len(), 256);
    }

    #[tokio::test]
    async fn test_explicit_dimension_mismatch_uses_configured_placeholder() {
        let generator = WikiGenerator::new()
            .with_embedder(nmc_embedder())
            .with_vector_dim(128);

        let embedding = generator
            .embed_async("显式维度优先")
            .await
            .expect("端口路径必须成功");
        assert_eq!(embedding.len(), 128);
        assert_eq!(
            embedding,
            WikiGenerator::placeholder_embedding_with_dim("显式维度优先", 128)
        );
    }

    /// 默认构造器(无编码器)保持占位哈希路径(512 维,向后兼容)
    #[test]
    fn test_default_generator_keeps_placeholder_path() {
        let generator = WikiGenerator::new();
        let embedding = generator.embed("hello");
        assert_eq!(embedding.len(), 512);
        assert_eq!(embedding, WikiGenerator::placeholder_embedding("hello"));
    }

    // === §3.6:ingest 计划条目(摘要条目 + Completed Task 条目)===

    /// 摘要条目居首且 entry_id = quest_id,任务条目保持 `{quest_id}::{task_id}`
    #[test]
    fn test_generate_ingest_entries_summary_first() {
        let quest = make_quest_with_tasks(vec![
            make_task("t-1", "任务一", TaskStatus::Completed),
            make_task("t-2", "任务二", TaskStatus::Pending),
            make_task("t-3", "任务三", TaskStatus::Completed),
        ]);

        let entries = WikiGenerator::new().generate_ingest_entries(&quest);
        assert_eq!(entries.len(), 3, "1 摘要 + 2 Completed 任务条目");
        assert_eq!(entries[0].entry_id, "q-1");
        assert_eq!(entries[1].entry_id, "q-1::t-1");
        assert_eq!(entries[2].entry_id, "q-1::t-3");
        // 非 Completed Task 不产条目(Pending 的 t-2 缺席)
        assert!(!entries.iter().any(|e| e.entry_id == "q-1::t-2"));
    }

    /// 空 Quest 仍生成摘要条目(Quest 锚点需要 entry_id = quest_id 的落点)
    #[test]
    fn test_generate_ingest_entries_empty_quest_summary_only() {
        let quest = make_quest_with_tasks(vec![]);
        let entries = WikiGenerator::new().generate_ingest_entries(&quest);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry_id, "q-1");
    }

    /// 确定性:同一 Quest 两次生成的条目 ID 与嵌入完全一致(幂等 ingest 的前提)
    #[test]
    fn test_generate_ingest_entries_deterministic() {
        let quest = make_quest_with_tasks(vec![make_task("t-1", "任务一", TaskStatus::Completed)]);
        let generator = WikiGenerator::new();

        let first = generator.generate_ingest_entries(&quest);
        let second = generator.generate_ingest_entries(&quest);
        assert_eq!(first.len(), second.len());
        for (a, b) in first.iter().zip(second.iter()) {
            assert_eq!(a.entry_id, b.entry_id);
            assert_eq!(a.embedding, b.embedding);
        }
    }
}
