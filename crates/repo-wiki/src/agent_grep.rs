//! Agent Grep — 面向 Agent 的结构化知识搜索(polish-v2.7 closure Stage B-9;
//! W1-R6 起为单通道,原代码通道已下线)
//!
//! 对应架构层: L5 Knowledge(repo-wiki 子模块)
//! 对应 ADR: ADR-049 决策 1(agent-grep 落点 repo-wiki)
//! 对应设计源: `chimera_ultimate_polish_v2.7.md` §3.2(jcode agent-grep:面向 Agent 的代码搜索)
//!
//! # W1-R6 代码通道下线(ADR-L5-7)
//!
//! 原设计为双通道:知识层命中(Wiki 条目)+ 代码层命中(BGPD 定位)。
//! 下线性依据:代码通道依赖 `behavior_localization::HarnessHandbook`,而
//! Handbook 的自动生成(L1/L2 数据填充)从未实现——两处生产构造点
//! (`chimera-cli/src/commands/grep.rs`、本文件 doc 示例)均传
//! `HarnessHandbook::default()`(空 stages/units),`localize` 恒返回空
//! Vec,代码通道是"功能标志式半成品"(用户可见输出恒零命中)。
//! 下线后本模块为单通道知识检索;`behavior_localization` 模块同步退役。
//! 若将来 BGPD Handbook 数据生成落地,双通道可经 ADR 复活(事件/git 留痕
//! 可查本提交)。
//!
//! # 设计决策(WHY)
//!
//! - **组合而非新建检索**: 知识通道复用 `fts` 模块(FTS5 MATCH → LIKE 降级),
//!   本模块零新增索引/零新增依赖——只做结果合成(ADR-049 "与 ISCM 检索融合"方向)
//! - **同步 rusqlite 签名**: 与 fts 模块一致,由调用方负责 `spawn_blocking`
//!   包装(§4.4 红线 2:rusqlite 不得在 async 上下文直接调用)
//! - **命中上限**: 通道截断 Top-N(默认 10),防止大库检索撑爆 Agent 上下文
//!   (Ω₁ Sparse:检索结果也要稀疏化)
//!
//! # 使用示例
//!
//! ```no_run
//! use repo_wiki::agent_grep::{AgentGrep, AgentGrepConfig};
//! use rusqlite::Connection;
//!
//! let conn = Connection::open_in_memory().unwrap();
//! let grep = AgentGrep::new(AgentGrepConfig::default());
//!
//! // 调用方在 spawn_blocking 中执行(rusqlite 同步约束)
//! let report = grep.search(&conn, "verifier timeout").unwrap();
//! println!("knowledge={}", report.knowledge_hits.len());
//! ```

use crate::error::WikiError;
use crate::fts;
use crate::store::{validate_search_input, MAX_SEARCH_LIMIT};
use crate::types::WikiEntry;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

// ============================================================
// 配置与结果类型
// ============================================================

/// 通道默认命中上限(Ω₁ Sparse:防检索结果撑爆 Agent 上下文)
pub const DEFAULT_MAX_HITS_PER_CHANNEL: usize = 10;

/// Agent Grep 配置(W1-R6 起仅知识通道)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentGrepConfig {
    /// 知识通道命中上限
    pub max_knowledge_hits: usize,
}

impl Default for AgentGrepConfig {
    fn default() -> Self {
        Self {
            max_knowledge_hits: DEFAULT_MAX_HITS_PER_CHANNEL,
        }
    }
}

/// 知识通道命中 — Wiki 条目摘要(不携带全文,Agent 需要时按 entry_id 取)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeHit {
    /// 条目 ID(供二次取全文)
    pub entry_id: String,
    /// 条目标题
    pub title: String,
    /// 内容摘要(前 200 字符,Ω₂ Compress:命中列表只给摘要)
    pub snippet: String,
}

/// Agent Grep 结构化报告 — 知识通道命中 + 查询回显(W1-R6 起无代码通道)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentGrepReport {
    /// 原始查询(回显供 Agent 校对)
    pub query: String,
    /// 知识通道命中(Wiki 条目,"是什么/为什么")
    pub knowledge_hits: Vec<KnowledgeHit>,
    /// 知识通道是否走了 LIKE 降级(FTS5 不可用/语法错时 true,供诊断)
    pub knowledge_degraded: bool,
}

impl AgentGrepReport {
    /// 是否无命中
    pub fn is_empty(&self) -> bool {
        self.knowledge_hits.is_empty()
    }
}

// ============================================================
// AgentGrep — 单通道检索合成器
// ============================================================

/// 摘要截断长度(字符数)
const SNIPPET_CHARS: usize = 200;

/// Agent Grep — 知识通道结构化搜索(W1-R6 起单通道)
///
/// 无状态结构:知识通道每次查询传入 `Connection`(与 fts 模块同款
/// 无状态连接使用方式,便于上层连接池管理)。
#[derive(Debug, Default)]
pub struct AgentGrep {
    config: AgentGrepConfig,
}

impl AgentGrep {
    /// 创建 Agent Grep(注入配置)
    pub fn new(config: AgentGrepConfig) -> Self {
        Self { config }
    }

    /// 结构化知识搜索
    ///
    /// # 通道语义
    /// - **知识通道**: `fts::search_fts`(FTS5 MATCH);失败或空结果时降级
    ///   `fts::search_like`(LIKE 全表扫描),`knowledge_degraded` 标记降级
    ///
    /// # 同步约束(§4.4 红线 2)
    /// rusqlite 同步调用,async 上下文必须经 `spawn_blocking` 包装。
    ///
    /// # 错误
    /// - `WikiError`: 知识通道 SQL 执行失败(降级路径也失败时)
    pub fn search(&self, conn: &Connection, query: &str) -> Result<AgentGrepReport, WikiError> {
        let limit = self.config.max_knowledge_hits.min(MAX_SEARCH_LIMIT);
        validate_search_input(query, limit)?;
        if limit == 0 || query.trim().is_empty() {
            return Ok(AgentGrepReport {
                query: query.to_string(),
                knowledge_hits: Vec::new(),
                knowledge_degraded: false,
            });
        }
        let limit = limit as i64;
        // 先取 ranked ID,仅在 SQL 限制后再物化,避免全库正文/向量进入 Agent 上下文。
        let (ids, degraded) = match fts::search_fts_ids(conn, query, limit) {
            Ok(ids) if !ids.is_empty() => (ids, false),
            Ok(_) => (fts::search_like_ids(conn, query, limit)?, true),
            Err(error) if fts::is_compatible_fts_error(&error) => {
                (fts::search_like_ids(conn, query, limit)?, true)
            }
            Err(error) => return Err(error),
        };
        let entries = fts::materialize_ids(conn, &ids, None)?;
        let knowledge_hits = entries.iter().map(entry_to_hit).collect();

        Ok(AgentGrepReport {
            query: query.to_string(),
            knowledge_hits,
            knowledge_degraded: degraded,
        })
    }
}

/// WikiEntry → KnowledgeHit 转换(内容截断为摘要)
fn entry_to_hit(entry: &WikiEntry) -> KnowledgeHit {
    // 按字符边界截断(直接字节切片会截断多字节 UTF-8 字符导致 panic)
    let snippet: String = entry.content.chars().take(SNIPPET_CHARS).collect();
    KnowledgeHit {
        entry_id: entry.entry_id.clone(),
        title: entry.title.clone(),
        snippet,
    }
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::fts::init_fts_table;

    /// 构建带 entries 表 + FTS5 索引的内存库(schema 与 store.rs 生产定义对齐)
    fn setup_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE entries (
                entry_id      TEXT PRIMARY KEY,
                title         TEXT NOT NULL,
                content       TEXT NOT NULL,
                tags          TEXT NOT NULL,
                embedding     BLOB NOT NULL,
                created_at    TEXT NOT NULL,
                updated_at    TEXT NOT NULL,
                temporal_meta TEXT
            );",
        )
        .unwrap();
        init_fts_table(&mut conn).unwrap();
        conn
    }

    fn insert_entry(conn: &Connection, id: &str, title: &str, content: &str) {
        // 与 store.rs 生产 schema 对齐:embedding 为非 NULL BLOB(空向量即可,
        // row_to_entry 按 4 字节 f32 LE 块解码,空 BLOB 解码为空向量)
        conn.execute(
            "INSERT INTO entries (entry_id, title, content, tags, embedding, created_at, updated_at)
             VALUES (?1, ?2, ?3, '[]', ?4, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            rusqlite::params![id, title, content, Vec::<u8>::new()],
        )
        .unwrap();
    }

    #[test]
    fn test_search_knowledge_channel_hits() {
        let conn = setup_conn();
        insert_entry(
            &conn,
            "e1",
            "verifier timeout root cause",
            "verifier timeout is caused by lock contention",
        );
        let grep = AgentGrep::new(AgentGrepConfig::default());
        let report = grep.search(&conn, "verifier timeout").unwrap();

        assert_eq!(report.knowledge_hits.len(), 1);
        assert_eq!(report.knowledge_hits[0].entry_id, "e1");
        assert!(!report.is_empty());
    }

    #[test]
    fn test_search_no_hits_is_empty() {
        let conn = setup_conn();
        let grep = AgentGrep::new(AgentGrepConfig::default());
        let report = grep.search(&conn, "nonexistent-topic-xyz").unwrap();
        assert!(report.is_empty());
    }

    #[test]
    fn test_search_respects_channel_limits() {
        let conn = setup_conn();
        for i in 0..15 {
            insert_entry(
                &conn,
                &format!("e{i}"),
                &format!("verifier doc {i}"),
                "verifier related content",
            );
        }
        let config = AgentGrepConfig {
            max_knowledge_hits: 5,
        };
        let grep = AgentGrep::new(config);
        let report = grep.search(&conn, "verifier").unwrap();
        assert_eq!(report.knowledge_hits.len(), 5);
    }

    #[test]
    fn test_snippet_truncated_at_char_boundary() {
        let conn = setup_conn();
        // 内容含多字节字符且远超 200 字符:截断必须按字符边界
        let long_content = "验".repeat(500) + " verifier";
        insert_entry(&conn, "e1", "verifier 中文文档", &long_content);
        let grep = AgentGrep::new(AgentGrepConfig::default());
        let report = grep.search(&conn, "verifier").unwrap();
        assert_eq!(report.knowledge_hits[0].snippet.chars().count(), 200);
    }

    #[test]
    fn test_query_echoed_in_report() {
        let conn = setup_conn();
        let grep = AgentGrep::new(AgentGrepConfig::default());
        let report = grep.search(&conn, "verify").unwrap();
        assert_eq!(report.query, "verify");
    }
}
