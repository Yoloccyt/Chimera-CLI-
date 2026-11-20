//! CMT 核心领域类型 — 能力内存四级分层的统一数据模型
//!
//! 对应架构层:L3 Storage
//! 对应创新点:CMT(Capability Memory Tiering,能力内存四级分层)
//!
//! # 类型职责
//! - `CapabilityId`:能力条目唯一标识(String 别名)
//! - `Tier`:四级分层标识(Hot / Warm / Cold / Ice)
//! - `MigrationReason`:层级迁移原因(LRU 驱逐 / 空闲超时 / 衰减到期 / 访问提升 / 手动操作 等 10 种)
//! - `CapabilityEntry`:统一的能力条目载体,跨四级复用
//!
//! # 设计决策(WHY)
//! - **统一 CapabilityEntry**:四级复用同一载体,通过 `tier` 字段区分所在层级,
//!   避免各层自定义不同结构导致的转换开销与一致性维护成本(参考 mlc-engine)
//! - **CapabilityId 为 String 别名**:便于与 EventBus 事件中的 ID 字段直接交互,
//!   避免额外转换开销(与 MemoryId 保持一致的设计哲学)
//! - **MigrationReason 为 enum**:迁移原因需在事件 payload 中携带,枚举比字符串
//!   更类型安全,且便于消费者按原因做不同处理(如 LRU 驱逐 vs 衰减降级)

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::Deref;

/// 能力条目唯一标识 newtype — 四级存储的统一标识
///
/// WHY:newtype 模式使编译器能拦截 `CapabilityId` 误传为其他 ID 类型,
/// 通过 `Deref<Target=str>` 保持与 `&str` 接口兼容(零运行时开销),
/// `#[serde(transparent)]` 确保与原 `String` 别名序列化向后兼容。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CapabilityId(pub String);

impl CapabilityId {
    /// 从任意可转换为 String 的值构造 ID
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 返回内部字符串引用(零拷贝)
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for CapabilityId {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for CapabilityId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for CapabilityId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl From<String> for CapabilityId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for CapabilityId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl fmt::Display for CapabilityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 能力分层 — 四级存储层级标识
///
/// 对应 CMT 创新点的四级架构:
/// - `Hot`:热层,内存 DashMap + LRU,容量 256,访问延迟 < 1μs
/// - `Warm`:温层,SQLite WAL 模式,容量 4096,访问延迟 < 5ms
/// - `Cold`:冷层,SQLite 附加数据库,容量 65536,访问延迟 < 50ms
/// - `Ice`:冰层,归档只读文件,无容量上限,访问延迟 < 500ms
///
/// # 单一类型源（ADR-328 D7 / DP-7，2026-11-20）
///
/// 本类型此前是 cmt-tiering 自有的 `pub enum Tier`，与 L0
/// `nexus_contracts::ArchiveTier` **同名同义**（Hot/Warm/Cold/Ice 四变体一一对应），
/// 靠 `Tier::to_archive_tier()` 适配器互转——两份枚举是纯重复，且两份 serde 形态
/// 不同（本 crate 为 PascalCase、L0 原为 snake_case）。
///
/// 现改为 **L0 单一类型源**：`pub use` 别名。收益：
/// - 消除双枚举与适配器（L3 少一份 `to_archive_tier` 与其 3 处调用点）；
/// - `Tier` 的 serde 线格式**保持 PascalCase 逐字节不变** ⇒ `crates/cmt-tiering/src/ice.rs`
///   用 `serde_json::to_vec(&CapabilityEntry)` 落盘的 Ice 归档文件**不受影响**
///   （详见 `nexus_contracts::ArchiveTier` 的 serde 说明段）；
/// - `Tier::as_str()` / `Tier::parse_tier()` 由 L0 提供，**事件载荷口径零变化**
///   （`CapabilityTiered.from_tier` / `to_tier` 仍是 `"Hot"` 这类 PascalCase）。
///
/// **别名 ⇒ 全部既有调用点（`Tier::Hot` / `Tier::as_str()` / `Tier::parse_tier()`）
/// 零改动**；本 crate 内不再需要 `to_archive_tier()`（`Tier` 即 `ArchiveTier`）。
pub use nexus_contracts::ArchiveTier as Tier;


/// 能力条目 — 四级存储的统一载体
///
/// 跨 Hot/Warm/Cold/Ice 复用同一结构,通过 `tier` 字段区分所在层级。
/// 各层对字段的填充要求一致(与 mlc-engine 的 MemoryEntry 设计保持一致)。
///
/// # 字段语义
/// - `id`:能力唯一标识(调用方生成 UUIDv7)
/// - `content`:能力内容(自然语言文本或序列化 JSON)
/// - `tier`:当前所在层级(跨层迁移时更新)
/// - `created_at`:条目首次写入时间(不变)
/// - `last_accessed_at`:最后访问时间(每次 get 更新,LRU 与衰减依据)
/// - `access_count`:访问次数(衰减公式 `priority = access_count × exp(-Δt / τ)` 的输入)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CapabilityEntry {
    /// 能力条目唯一标识(UUIDv7,由调用方生成)
    pub id: CapabilityId,
    /// 能力内容(自然语言文本或序列化 JSON)
    pub content: String,
    /// 当前所在层级(用于跨层迁移时校验)
    pub tier: Tier,
    /// 创建时间(UTC,条目首次写入时设置,不变)
    pub created_at: DateTime<Utc>,
    /// 最后访问时间(UTC,LRU 驱逐与衰减计算依据,每次 get 更新)
    pub last_accessed_at: DateTime<Utc>,
    /// 访问次数(用于热度统计与衰减公式)
    pub access_count: u64,
}

impl CapabilityEntry {
    /// 创建新能力条目,`created_at` 与 `last_accessed_at` 自动设为当前 UTC
    ///
    /// # 参数
    /// - `id`:条目唯一标识(接受 `CapabilityId`/`String`/`&str`,通过 `Into<CapabilityId>` 转换)
    /// - `content`:能力内容
    /// - `tier`:初始层级
    pub fn new(id: impl Into<CapabilityId>, content: impl Into<String>, tier: Tier) -> Self {
        let now = Utc::now();
        Self {
            id: id.into(),
            content: content.into(),
            tier,
            created_at: now,
            last_accessed_at: now,
            access_count: 0,
        }
    }

    /// 标记被访问:更新 `last_accessed_at` 与 `access_count`
    ///
    /// WHY:每次 get 调用此方法,实现 LRU 语义(最近访问的不易被驱逐)
    /// 与衰减公式输入(access_count 越高,衰减后优先级越高)
    pub fn touch(&mut self) {
        self.last_accessed_at = Utc::now();
        self.access_count = self.access_count.saturating_add(1);
    }

    /// 更新层级(迁移时调用)
    pub fn with_tier(mut self, tier: Tier) -> Self {
        self.tier = tier;
        self
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_tier_as_str() {
        assert_eq!(Tier::Hot.as_str(), "Hot");
        assert_eq!(Tier::Warm.as_str(), "Warm");
        assert_eq!(Tier::Cold.as_str(), "Cold");
        assert_eq!(Tier::Ice.as_str(), "Ice");
    }

    #[test]
    fn test_tier_parse_tier() {
        assert_eq!(Tier::parse_tier("Hot"), Some(Tier::Hot));
        assert_eq!(Tier::parse_tier("Warm"), Some(Tier::Warm));
        assert_eq!(Tier::parse_tier("Cold"), Some(Tier::Cold));
        assert_eq!(Tier::parse_tier("Ice"), Some(Tier::Ice));
        assert_eq!(Tier::parse_tier("Invalid"), None);
    }


    #[test]
    fn test_capability_entry_new_defaults() {
        let entry = CapabilityEntry::new("cap-1", "内容", Tier::Hot);
        assert_eq!(entry.id.as_str(), "cap-1");
        assert_eq!(entry.content, "内容");
        assert_eq!(entry.tier, Tier::Hot);
        assert_eq!(entry.access_count, 0);
    }

    #[test]
    fn test_capability_entry_touch_increments_access_count() {
        let mut entry = CapabilityEntry::new("cap-1", "内容", Tier::Hot);
        assert_eq!(entry.access_count, 0);
        entry.touch();
        entry.touch();
        assert_eq!(entry.access_count, 2);
    }

    #[test]
    fn test_capability_entry_with_tier() {
        let entry = CapabilityEntry::new("cap-1", "内容", Tier::Hot);
        let migrated = entry.with_tier(Tier::Warm);
        assert_eq!(migrated.tier, Tier::Warm);
    }

    #[test]
    fn test_capability_entry_serialization_roundtrip() {
        let entry = CapabilityEntry::new("cap-1", "内容", Tier::Hot);
        let json = serde_json::to_string(&entry).unwrap();
        let decoded: CapabilityEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(entry, decoded);
    }

    // ============================================================
    // P0-2 修复: INV-8 归档单调性适配器测试(接线验证)
    // ============================================================
    //
    // 验证 cmt 层适配器委托 L0 nexus-contracts 契约的正确性:
    // 合法降级/同层全 Ok,回升全 Err(不改变既有迁移行为,见 tests/migrator.rs)。

    /// 合法方向:6 对降级 + 4 对同层保持,全部 Ok
    #[test]
    fn test_assert_archive_monotonicity_legal_pairs() {
        let legal_pairs = [
            // 降级(严格 level 递增)
            (Tier::Hot, Tier::Warm),
            (Tier::Hot, Tier::Cold),
            (Tier::Hot, Tier::Ice),
            (Tier::Warm, Tier::Cold),
            (Tier::Warm, Tier::Ice),
            (Tier::Cold, Tier::Ice),
            // 同层保持(归档到自身层级为无操作)
            (Tier::Hot, Tier::Hot),
            (Tier::Warm, Tier::Warm),
            (Tier::Cold, Tier::Cold),
            (Tier::Ice, Tier::Ice),
        ];
        for (from, to) in legal_pairs {
            let result = nexus_contracts::assert_archive_monotonicity(from, to);
            assert!(
                result.is_ok(),
                "{from:?} -> {to:?} 为降级或同层,应 Ok,实际: {result:?}"
            );
        }
    }

    /// 回升方向:全部 Err(InvariantViolation),且消息含两级名称
    ///
    /// ADR-328 W2-1：cmt 的 `assert_archive_monotonicity` 包装器随四层退场一并
    /// 退役（它只服务四层迁移入口）⇒ 本断言直接用 **L0 公共 API**
    /// `nexus_contracts::assert_archive_monotonicity`（INV-8 判定的唯一权威源）。
    #[test]
    fn test_assert_archive_monotonicity_reverse_rejected() {
        let reverse_pairs = [
            (Tier::Warm, Tier::Hot),
            (Tier::Cold, Tier::Hot),
            (Tier::Ice, Tier::Hot),
            (Tier::Cold, Tier::Warm),
            (Tier::Ice, Tier::Warm),
            (Tier::Ice, Tier::Cold),
        ];
        for (from, to) in reverse_pairs {
            let result = nexus_contracts::assert_archive_monotonicity(from, to);
            match result {
                Err(violation) => {
                    let msg = violation.msg;
                    let expected_from = format!("{from:?}");
                    let expected_to = format!("{to:?}");
                    assert!(
                        msg.contains(&expected_from),
                        "消息应含源层级 {expected_from},实际: {msg}"
                    );
                    assert!(
                        msg.contains(&expected_to),
                        "消息应含目标层级 {expected_to},实际: {msg}"
                    );
                }
                other => panic!("{from:?} -> {to:?} 为回升方向,应 Err,实际: {other:?}"),
            }
        }
    }
}
