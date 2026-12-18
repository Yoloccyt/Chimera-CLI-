//! 委托账本 — INV-7 全局内存准入与 INV-9 委托无环的事务化预留。

use std::collections::HashMap;
use std::sync::Mutex;

use crate::context::budget_model::{AdmissionGate, ContextTier, MemoryBudgetModel};
use crate::error::{MasError, Result};
use crate::invariants::{
    DelegationEdge, InvariantChecker, MEMORY_BUDGET_MB, MEMORY_BUDGET_UTILIZATION,
};

/// 默认全局内存预算上限（MB，来自 INV-7 常量派生）
pub const DEFAULT_MAX_MEMORY_MB: usize =
    (MEMORY_BUDGET_MB as f64 * MEMORY_BUDGET_UTILIZATION) as usize;

const BYTES_PER_MIB: usize = 1024 * 1024;

/// 一次批量委托准入请求
#[derive(Debug, Clone)]
pub struct LedgerAdmission {
    /// 父 Agent ID（None=根）
    pub parent_id: Option<String>,
    /// 子 Agent ID
    pub agent_id: String,
    /// 上下文层级
    pub tier: ContextTier,
    /// 每 Token 字节数
    pub bytes_per_tok: usize,
}

#[derive(Debug, Clone)]
struct LedgerEntry {
    parent_id: Option<String>,
    #[allow(dead_code)]
    tier: ContextTier,
    resident_bytes: usize,
}

/// 委托账本：单锁承载活跃 Agent 与委托边，失败零副作用。
#[derive(Debug)]
pub struct DelegationLedger {
    max_memory_mb: usize,
    active: Mutex<HashMap<String, LedgerEntry>>,
}

impl Default for DelegationLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl DelegationLedger {
    /// 默认 117 MiB 预算
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_memory_mb(DEFAULT_MAX_MEMORY_MB)
    }

    /// 自定义全局预算上限（MB）
    #[must_use]
    pub fn with_max_memory_mb(max_memory_mb: usize) -> Self {
        Self {
            max_memory_mb,
            active: Mutex::new(HashMap::new()),
        }
    }

    /// 单 Agent 驻留字节估算
    #[must_use]
    pub fn resident_bytes_for(tier: ContextTier, bytes_per_tok: usize) -> usize {
        MemoryBudgetModel::new(bytes_per_tok).estimate_resident(tier)
    }

    /// 纯检查单项准入（无副作用）
    pub fn check_admission(
        &self,
        parent_id: Option<&str>,
        agent_id: &str,
        tier: ContextTier,
        bytes_per_tok: usize,
    ) -> Result<()> {
        let admission = LedgerAdmission {
            parent_id: parent_id.map(str::to_string),
            agent_id: agent_id.to_string(),
            tier,
            bytes_per_tok,
        };
        self.check_batch(std::slice::from_ref(&admission))
    }

    /// 纯检查整批准入（含累计内存与候选边环检查，无副作用）
    pub fn check_batch(&self, admissions: &[LedgerAdmission]) -> Result<()> {
        let active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        self.check_locked(&active, admissions)
    }

    fn check_locked(
        &self,
        active: &HashMap<String, LedgerEntry>,
        admissions: &[LedgerAdmission],
    ) -> Result<()> {
        let mut seen_new = std::collections::HashSet::new();
        for admission in admissions {
            if active.contains_key(&admission.agent_id)
                || !seen_new.insert(admission.agent_id.as_str())
            {
                return Err(MasError::AgentAlreadyExists {
                    agent_id: admission.agent_id.clone(),
                });
            }
        }

        let existing_bytes: usize = active.values().map(|e| e.resident_bytes).sum();
        let mut cumulative = existing_bytes;
        for admission in admissions {
            let new_bytes =
                MemoryBudgetModel::new(admission.bytes_per_tok).estimate_resident(admission.tier);
            cumulative = cumulative.saturating_add(new_bytes);
            let m_total_mb = cumulative.div_ceil(BYTES_PER_MIB);
            if m_total_mb > self.max_memory_mb {
                return Err(MasError::AdmissionGateDenied {
                    m_total: m_total_mb,
                    m_budget: self.max_memory_mb,
                    new_agent_tier: format!("{:?}", admission.tier),
                    reason: format!(
                        "delegation ledger budget exceeded: {m_total_mb}MB > {}MB",
                        self.max_memory_mb
                    ),
                });
            }
            AdmissionGate::check(m_total_mb, admission.tier, admission.bytes_per_tok)?;
        }

        let mut edges: Vec<DelegationEdge> = active
            .iter()
            .filter_map(|(child, entry)| {
                entry
                    .parent_id
                    .as_ref()
                    .map(|parent| DelegationEdge::new(parent.clone(), child.clone()))
            })
            .collect();
        for admission in admissions {
            if let Some(parent) = &admission.parent_id {
                edges.push(DelegationEdge::new(
                    parent.clone(),
                    admission.agent_id.clone(),
                ));
            }
        }
        InvariantChecker::check_inv9_delegation_acyclic(&edges)?;
        Ok(())
    }

    /// 先校验再原子插入；失败状态不变
    pub fn register(
        &self,
        agent_id: &str,
        parent_id: Option<&str>,
        tier: ContextTier,
        bytes_per_tok: usize,
    ) -> Result<()> {
        let admission = LedgerAdmission {
            parent_id: parent_id.map(str::to_string),
            agent_id: agent_id.to_string(),
            tier,
            bytes_per_tok,
        };
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        self.check_locked(&active, std::slice::from_ref(&admission))?;
        let resident_bytes = MemoryBudgetModel::new(bytes_per_tok).estimate_resident(tier);
        active.insert(
            agent_id.to_string(),
            LedgerEntry {
                parent_id: parent_id.map(str::to_string),
                tier,
                resident_bytes,
            },
        );
        Ok(())
    }

    /// 释放 Agent 预留（幂等）；返回是否原本存在
    pub fn release(&self, agent_id: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(agent_id)
            .is_some()
    }

    /// 当前活跃 Agent 预留总字节
    #[must_use]
    pub fn resident_bytes(&self) -> usize {
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .map(|e| e.resident_bytes)
            .sum()
    }

    /// 当前活跃 Agent 数
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}
