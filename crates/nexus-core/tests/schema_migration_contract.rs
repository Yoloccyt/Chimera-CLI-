#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::cell::RefCell;

use nexus_core::schema_migration::{run_migrations, Migration, MigrationConnection};
use nexus_core::NexusError;
use proptest::prelude::*;

#[derive(Default)]
struct MockConnection {
    state: RefCell<MockState>,
}

#[derive(Default)]
struct MockState {
    version: u32,
    in_transaction: bool,
    began: usize,
    committed: usize,
    rolled_back: usize,
    executed: Vec<String>,
    fail_sql: Option<String>,
}

impl MigrationConnection for MockConnection {
    fn current_version(&self) -> Result<u32, NexusError> {
        Ok(self.state.borrow().version)
    }

    fn set_version(&self, version: u32) -> Result<(), NexusError> {
        self.state.borrow_mut().version = version;
        Ok(())
    }

    fn execute_batch(&self, sql: &str) -> Result<(), NexusError> {
        let mut state = self.state.borrow_mut();
        if state.fail_sql.as_deref() == Some(sql) {
            return Err(NexusError::SchemaMigrationError(sql.into()));
        }
        state.executed.push(sql.into());
        Ok(())
    }

    fn begin(&self) -> Result<(), NexusError> {
        let mut state = self.state.borrow_mut();
        state.in_transaction = true;
        state.began += 1;
        Ok(())
    }

    fn commit(&self) -> Result<(), NexusError> {
        let mut state = self.state.borrow_mut();
        state.in_transaction = false;
        state.committed += 1;
        Ok(())
    }

    fn rollback(&self) -> Result<(), NexusError> {
        let mut state = self.state.borrow_mut();
        state.in_transaction = false;
        state.rolled_back += 1;
        Ok(())
    }
}

fn apply_v1(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch("v1")
}

fn apply_v2(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch("v2")
}

fn apply_v3(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch("v3")
}

fn apply_noop(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch("v")
}

fn migration(
    version: u32,
    apply: fn(&dyn MigrationConnection) -> Result<(), NexusError>,
) -> Migration {
    Migration {
        version,
        name: "test",
        apply,
    }
}

#[test]
fn applies_all_pending_migrations_in_one_transaction() {
    let connection = MockConnection::default();
    let migrations = [
        migration(1, apply_v1),
        migration(2, apply_v2),
        migration(3, apply_v3),
    ];
    let report = run_migrations(&connection, &migrations).unwrap();
    assert_eq!(report.from, 0);
    assert_eq!(report.to, 3);
    assert_eq!(report.applied, vec![1, 2, 3]);
    assert_eq!(connection.state.borrow().version, 3);
    assert_eq!(connection.state.borrow().began, 1);
    assert_eq!(connection.state.borrow().committed, 1);
    assert_eq!(connection.state.borrow().rolled_back, 0);
}

#[test]
fn skips_already_applied_versions() {
    let connection = MockConnection::default();
    connection.state.borrow_mut().version = 1;
    let migrations = [migration(1, apply_v1), migration(2, apply_v2)];
    let report = run_migrations(&connection, &migrations).unwrap();
    assert_eq!(report.applied, vec![2]);
    assert_eq!(connection.state.borrow().version, 2);
}

#[test]
fn rejects_duplicate_versions_before_begin() {
    let connection = MockConnection::default();
    let migrations = [migration(1, apply_v1), migration(1, apply_v2)];
    assert!(run_migrations(&connection, &migrations).is_err());
    assert_eq!(connection.state.borrow().began, 0);
}

#[test]
fn rejects_version_gaps_before_begin() {
    let connection = MockConnection::default();
    let migrations = [migration(1, apply_v1), migration(3, apply_v3)];
    assert!(run_migrations(&connection, &migrations).is_err());
    assert_eq!(connection.state.borrow().began, 0);
}

#[test]
fn rejects_future_database_version() {
    let connection = MockConnection::default();
    connection.state.borrow_mut().version = 2;
    let migrations = [migration(1, apply_v1)];
    assert!(run_migrations(&connection, &migrations).is_err());
    assert_eq!(connection.state.borrow().began, 0);
}

#[test]
fn rolls_back_and_preserves_version_on_failure() {
    let connection = MockConnection::default();
    connection.state.borrow_mut().fail_sql = Some("v2".into());
    let migrations = [
        migration(1, apply_v1),
        migration(2, apply_v2),
        migration(3, apply_v3),
    ];
    assert!(run_migrations(&connection, &migrations).is_err());
    assert_eq!(connection.state.borrow().version, 0);
    assert_eq!(connection.state.borrow().rolled_back, 1);
    assert_eq!(connection.state.borrow().committed, 0);
}

proptest! {
    #[test]
    fn arbitrary_initial_version_conserves_final_version(
        initial in 0u32..=10,
        target in 1u32..=10,
    ) {
        let connection = MockConnection::default();
        connection.state.borrow_mut().version = initial;
        let migrations: Vec<Migration> = (1..=target)
            .map(|version| migration(version, apply_noop))
            .collect();
        let result = run_migrations(&connection, &migrations);
        if initial > target {
            prop_assert!(result.is_err());
            prop_assert_eq!(connection.state.borrow().version, initial);
        } else {
            let report = result.unwrap();
            prop_assert_eq!(report.from, initial);
            prop_assert_eq!(report.to, target);
            prop_assert_eq!(connection.state.borrow().version, target);
        }
    }
}
