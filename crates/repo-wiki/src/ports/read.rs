//! 读面端口 — L10 只依赖本 trait,不依赖 `WikiStore` 具体类型(W-V8 P2 / ADR-369)。
//!
//! # WHY 需要本端口
//! W-V7 P4(ADR-362 DEC-L5-53)把写面 / 生命周期面端口化后,L10 仍有读操作直连
//! `WikiStore` 具体类型(`commands/wiki.rs` 的 `list_by_tag` 与
//! `list_anchors_by_entity`)。读面与写面一样属于「每次调用都可能碰存储」的数据面,
//! 把它留在端口外会让「L10 组合根只依赖端口」这条依赖倒置在读侧留一个缺口。
//!
//! # WHY 单 trait 而非按语义分面
//! 既有端口面是**按变更频率 / 权限**分面,不是按返回值类型分面:
//! 写面(`WikiWritePort`,10 方法)= 每次调用都改存储状态;
//! 生命周期面(`WikiLifecyclePort`,6 方法)= 低频运维动作 + 只读观测。
//! 读面 11 方法**全部**是「无存储副作用的查询」,变更频率、权限与失败处置同质,
//! 合成一个 trait 与既有分面口径一致;再按「列举 / 锚点 / 能力」拆成三面,只会让
//! L10 组合根多持两个 `Arc<dyn>` 而获得不到任何隔离收益(读面没有「只读观测 vs 改状态」
//! 这种需要隔离的语义差),并使 `L5Ports` 由四面膨胀为六面。
//!
//! # WHY 不并入 L0 `KnowledgeSearchPort`
//! `KnowledgeSearchPort`(L0,`spec/knowledge.rs`)的语义是**检索**:输入查询 + 可选
//! 查询嵌入,返回按相关度排序的 `KnowledgeHit`。本端口覆盖的是**列举 / 锚点 / 能力查询**:
//! 按 tag 列举、按主键精确读取、分页、锚点审计、journal 模式。两者合并会让
//! `KnowledgeSearchPort` 由 3 方法膨胀到 14 方法且语义混杂,更会把 L5 自有领域类型
//! (`IscmAnchor` / `Layer`)拖进 L0 —— 与 ADR-344「知识检索契约归 L0、L5 只做实现」
//! 的所有权划分冲突。故本端口是「暴露 L5 自有契约」的所有者面,与 `knowledge_ports`
//! 的「实现 L0 已定义契约」适配面**并存不合并**(与 ADR-362 同款分工)。
//!
//! # WHY 落 L5 内部而非上提 L0
//! `list_anchors_by_entity` / `list_anchors_by_layer` 返回 `IscmAnchor`(L5 类型,
//! `src/iscm.rs`),`list_anchors_by_layer` 入参是 L5 枚举 `Layer`。上提 L0 必须先把
//! `IscmAnchor` / `Layer` 一起上提,那会把 L5 领域模型泄漏进契约层(违反 ADR-033
//! 「L0 = 纯类型 + 受控纯逻辑、零业务依赖」),并触发 `scripts/l0_pubfn_freeze.txt`
//! 只减不增棘轮;而 L10→L5 属**向下依赖**,在 §2.2 依赖铁律内合法,无需 L0 中转。
//!
//! # WHY 签名与 `WikiStore` 固有方法逐字一致
//! 端口实现必须是**零逻辑薄转发**:参数 / 返回类型只要与固有方法有一处不同,适配层
//! 就得做转换(拆包、丢字段、重建对象),那不再是转发而是第二份实现,两条路径会随
//! 时间漂移。故本 trait 的每个方法签名都取自 `store::reads` 的真实签名
//! (差异处见各方法 doc)。
//!
//! # WHY `with_read_conn_sync` 刻意排除
//! `WikiStore::with_read_conn_sync` 是**同步连接级逃生舱**:它把 `&rusqlite::Connection`
//! 交给调用方闭包,由调用方自行组织 SQL(现网唯一消费者是 `chimera grep` 的
//! `AgentGrep::search`)。端口面的意义是「按方法收敛语义」,而连接级逃生舱一旦进端口,
//! 端口就退化为「`&Connection` 的转发器」——任何 SQL 都能绕过端口面执行,依赖倒置
//! 在该方法上完全失效;且它返回的是同步 `Result`,与本 trait 的 `BoxFuture` 异步面
//! 不同构,强行纳入需要 `spawn_blocking` 包装(改变调用方既有的阻塞语义)。
//! 故**刻意保留在端口之外**,并在契约头登记为唯一剩余缺口。

use crate::error::WikiError;
use crate::iscm::{IscmAnchor, Layer};
use crate::types::WikiEntry;

use super::write::BoxFuture;

/// 读面端口 — 知识库的全部**无存储副作用**查询入口(11 方法)。
///
/// # 语义
/// 与 `WikiStore` 同名固有方法逐字等价(实现为薄转发),含错误变体与文案。
/// 调用方据端口编程即可获得与直接持有 `WikiStore` 相同的行为。
///
/// # 对象安全
/// 所有方法 `&self` + 无泛型 + 无 `Self: Sized` 约束 ⇒ `Arc<dyn WikiReadPort>` 可用。
pub trait WikiReadPort: Send + Sync {
    /// 查询当前 `journal_mode`(能力查询;用于验证 WAL 是否启用)。
    fn journal_mode<'a>(&'a self) -> BoxFuture<'a, Result<String, WikiError>>;

    /// 按主键精确查找;`None` 表示条目不存在(不落 `EntryNotFound`)。
    ///
    /// WHY 入参是 `String` 而非 `WikiEntryId`:固有方法
    /// `WikiStore::get(&self, entry_id: String)` 的真实签名如此;端口若改为
    /// `WikiEntryId`,适配层必须做 `to_string()` 转换 —— 那是逻辑而非转发。
    fn get<'a>(&'a self, entry_id: String) -> BoxFuture<'a, Result<Option<WikiEntry>, WikiError>>;

    /// 按 tag 列举条目(**含 Historical**;物化上限 `DEFAULT_LIST_LIMIT`)。
    fn list_by_tag<'a>(&'a self, tag: String) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>>;

    /// 有界版 `list_by_tag`;`limit > MAX_SEARCH_LIMIT` 由实现 **fail-closed**
    /// (`WikiError::SearchLimitExceeded`),绝不静默截断。
    fn list_by_tag_bounded<'a>(
        &'a self,
        tag: String,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>>;

    /// Current-only 有界版 `list_by_tag`(归档行不进入结果)。
    ///
    /// WHY 带 `limit` 入参(与 spec §5.2 模板不同):固有方法的真实签名是
    /// `(tag, limit)`,端口照抄以保持零逻辑转发。
    fn list_by_tag_current<'a>(
        &'a self,
        tag: String,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>>;

    /// 全文检索的 **id-only** 通道(不物化正文与向量;SQL 层应用 LIMIT)。
    ///
    /// WHY 只收 id 通道不收 `search_fulltext`:`search_fulltext` 物化按相关度排序的
    /// 条目,属**检索**语义(与 L0 `KnowledgeSearchPort` 同族),纳入本端口会让读面
    /// 同时承载「列举 / 锚点 / 能力」与「检索物化」两种语义 —— 与「不并入
    /// `KnowledgeSearchPort`」的分工理由自相矛盾;而 id-only 通道只回 ID、不带
    /// 相关度分数、不物化条目,归列举面。
    fn search_fulltext_ids<'a>(
        &'a self,
        query: String,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<String>, WikiError>>;

    /// 全量列举(**含 Historical**;物化上限 `DEFAULT_LIST_LIMIT`)。
    fn list_all<'a>(&'a self) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>>;

    /// 分页全量列举(`created_at ASC` 的 LIMIT/OFFSET 窗口,含 Historical)。
    ///
    /// WHY 参数序是 `(limit, offset)`:固有方法的真实签名如此,端口照抄。
    fn list_all_page<'a>(
        &'a self,
        limit: usize,
        offset: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>>;

    /// Current-only 有界全量列举(归档行不进入结果)。
    ///
    /// WHY 带 `limit` 入参(与 spec §5.2 模板不同):固有方法的真实签名是 `(limit)`。
    fn list_all_current<'a>(
        &'a self,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>>;

    /// 按实体列举跨层锚点(`created_at ASC`)。
    ///
    /// # 行为变更(ADR-369)
    /// 固有方法自本波次起施加 `DEFAULT_LIST_LIMIT` 上限(此前**无上限**),
    /// 与 `list_by_tag` / `list_all` 的 D-13 有界物化同口径。
    fn list_anchors_by_entity<'a>(
        &'a self,
        entity_id: String,
    ) -> BoxFuture<'a, Result<Vec<IscmAnchor>, WikiError>>;

    /// 按层列举锚点(层内审计)。
    ///
    /// WHY 入参是 `Layer` 而非 `String`(与 spec §5.2 模板不同):固有方法的真实签名
    /// 收 `Layer` 枚举;端口若收 `String`,适配层必须做 `Layer::from_str` 解析,
    /// 而非法层标识返回 `None` —— 端口面就得决定「降级为哪一层」,那是语义决策
    /// 而非转发(固有实现里该决策发生在**读出行之后**的 `row_to_anchor`,不在入参侧)。
    ///
    /// # 已知不对称(登记,本波次不改)
    /// 本方法**仍无上限**:施加 `DEFAULT_LIST_LIMIT` 属另一项可观察行为变更,
    /// 超出本波次授权范围,已在 ADR-369 与契约头登记。
    fn list_anchors_by_layer<'a>(
        &'a self,
        layer: Layer,
    ) -> BoxFuture<'a, Result<Vec<IscmAnchor>, WikiError>>;
}
