//! 后端无关的 SQLite schema 迁移契约。
//!
//! L1 只定义版本校验、事务边界与迁移步骤;具体 rusqlite 适配留在 L3/L5。
//! 所有待执行步骤必须位于同一事务,版本号只在全部成功后写入。

use crate::error::NexusError;

/// 单个 schema 迁移步骤。
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// 严格递增版本号,从 1 开始且不允许空洞。
    pub version: u32,
    /// 稳定步骤名,用于日志与审计。
    pub name: &'static str,
    /// 执行迁移的闭包;实现不得自行提交事务。
    pub apply: fn(&dyn MigrationConnection) -> Result<(), NexusError>,
}

/// 迁移执行所需的数据库连接能力。
///
/// 实现方负责把 `begin/commit/rollback` 映射为同一连接上的真实事务。
pub trait MigrationConnection {
    /// 读取当前 schema 版本。
    fn current_version(&self) -> Result<u32, NexusError>;
    /// 写入目标 schema 版本;由迁移框架在事务内调用。
    fn set_version(&self, version: u32) -> Result<(), NexusError>;
    /// 检查表中是否存在指定列;默认 false,需要条件 DDL 的适配器应覆盖。
    fn has_column(&self, _table: &str, _column: &str) -> Result<bool, NexusError> {
        Ok(false)
    }
    /// 执行一个或多个 SQL 语句。
    fn execute_batch(&self, sql: &str) -> Result<(), NexusError>;
    /// 开启写事务。
    fn begin(&self) -> Result<(), NexusError>;
    /// 提交写事务。
    fn commit(&self) -> Result<(), NexusError>;
    /// 回滚写事务。
    fn rollback(&self) -> Result<(), NexusError>;
}

/// 一次迁移执行报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// 迁移前版本。
    pub from: u32,
    /// 迁移后版本。
    pub to: u32,
    /// 本次实际执行的版本号,按升序排列。
    pub applied: Vec<u32>,
}

/// 校验并执行全部待迁移步骤。
///
/// 迁移表必须从 1 开始连续编号;数据库版本高于迁移表时显式拒绝,
/// 避免旧二进制静默打开新 schema。任一步骤失败都会回滚并保持原版本。
pub fn run_migrations(
    connection: &dyn MigrationConnection,
    migrations: &[Migration],
) -> Result<MigrationReport, NexusError> {
    for (index, migration) in migrations.iter().enumerate() {
        let expected = u32::try_from(index + 1)
            .map_err(|_| NexusError::SchemaMigrationError("迁移版本超出 u32 范围".into()))?;
        if migration.version != expected {
            return Err(NexusError::SchemaMigrationError(format!(
                "迁移版本必须连续且从 1 开始: 位置 {} 期望 {}, 实际 {} ({})",
                index, expected, migration.version, migration.name
            )));
        }
    }

    let from = connection.current_version()?;
    let latest = migrations.last().map_or(0, |migration| migration.version);
    if from > latest {
        return Err(NexusError::SchemaMigrationError(format!(
            "数据库 schema 版本 {from} 高于迁移表版本 {latest}"
        )));
    }

    let pending: Vec<&Migration> = migrations
        .iter()
        .filter(|migration| migration.version > from)
        .collect();
    if pending.is_empty() {
        return Ok(MigrationReport {
            from,
            to: latest,
            applied: Vec::new(),
        });
    }

    connection.begin()?;
    let result = (|| {
        for migration in &pending {
            (migration.apply)(connection)?;
        }
        connection.set_version(latest)?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            if let Err(error) = connection.commit() {
                let _ = connection.rollback();
                return Err(error);
            }
            Ok(MigrationReport {
                from,
                to: latest,
                applied: pending.iter().map(|migration| migration.version).collect(),
            })
        }
        Err(error) => {
            let _ = connection.rollback();
            Err(error)
        }
    }
}
