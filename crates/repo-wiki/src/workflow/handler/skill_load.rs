use nexus_contracts::workflow_contract::{
    BoxFuture, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};
use nexus_core::CLV;
use serde::{Deserialize, Serialize};

use super::{check_entry, sha256_hex, SkillLoadTask};

/// SkillLoad 节点输入（JSON）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillLoadInput {
    /// 目标技能 ID（加载器索引键）
    pub skill_id: String,
    /// 技能自身嵌入（CLV 分量，自相似度 = 1.0 恒过门控）
    pub embedding: Vec<f32>,
}

impl WorkflowTask for SkillLoadTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::SkillLoad
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let parsed: SkillLoadInput = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("SkillLoad 输入解析失败: {error}"))
            })?;
            let clv = CLV::from_vec(parsed.embedding)
                .map_err(|error| WorkflowError::InvalidInput(format!("技能嵌入非法: {error}")))?;
            let window = self.loader.index_count().max(1);
            // 见模块级 doc：full_load 取全集（并列嵌入正确性），缓存去重
            let loaded = self.loader.load_skills(&clv, window, window).await;
            let skill = loaded
                .iter()
                .find(|item| item.metadata.skill_id == parsed.skill_id)
                .ok_or_else(|| {
                    WorkflowError::Permanent(format!(
                        "技能 '{}' 未在加载窗内命中(索引数 {window})",
                        parsed.skill_id
                    ))
                })?;
            let body_bytes = skill.body.code.len() as f64;
            let digest = sha256_hex(skill.body.code.as_bytes());
            self.sinks.skills.lock().await.push(skill.clone());
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: vec![parsed.skill_id],
                metrics: vec![("body_bytes".to_string(), body_bytes)],
            })
        })
    }
}
