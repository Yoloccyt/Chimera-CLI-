/// 带 CAS 守卫的 state 行 upsert(参数序:schema_version, new_revision,
/// payload, updated_at, expected_revision)。
///
/// `ON CONFLICT … WHERE state.revision = ?5` 把「比较 + 写入」合并进单条
/// SQL 语句:SQLite 语句执行期间持有写锁且对最新已提交行求值,并发写者
/// 后提交时 WHERE 判假 → 0 行 → `RevisionConflict`——不存在
/// read-check-write 的 TOCTOU 窗口(评审 I-1 修复)。
///
/// 空库 + `expected != 0` 的洞由前置快读拦截(见 `save`);并发抢先插入的
/// 情况同样落到 ON CONFLICT 路径,被 WHERE 判假拒绝。
pub(super) const UPSERT_STATE_GUARDED_SQL: &str = "
    INSERT INTO state (id, schema_version, revision, payload, updated_at)
    VALUES (1, ?1, ?2, ?3, ?4)
    ON CONFLICT (id) DO UPDATE SET
        schema_version = excluded.schema_version,
        revision = excluded.revision,
        payload = excluded.payload,
        updated_at = excluded.updated_at
    WHERE state.revision = ?5";
