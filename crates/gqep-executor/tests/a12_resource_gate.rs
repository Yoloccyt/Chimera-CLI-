//! A12 ResourceGate: short critical sections, read sharing, cancellation-safe leases.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use gqep_executor::tool_plane::access_gate::ResourceGate;
use nexus_contracts::spec::tool_access::{AccessSet, ResourceRef};
use tokio_util::sync::CancellationToken;

fn read(path: &str) -> AccessSet {
    AccessSet::default().with_read(ResourceRef::path(path))
}

fn write(path: &str) -> AccessSet {
    AccessSet::default().with_write(ResourceRef::path(path))
}

#[tokio::test]
async fn pre_cancelled_acquisition_never_creates_a_lease() {
    let gate = Arc::new(ResourceGate::new());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(gate.acquire(read("repo/a"), cancel).await.is_err());
    assert_eq!(gate.active_count(), 0);
}

#[tokio::test]
async fn readers_share_and_writer_waits_until_lease_drop() {
    let gate = Arc::new(ResourceGate::new());
    let reader_a = gate
        .acquire(read("repo/a"), CancellationToken::new())
        .await
        .unwrap();
    let reader_b = gate
        .acquire(read("repo/a"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(gate.active_count(), 2);

    let writer_gate = Arc::clone(&gate);
    let writer = tokio::spawn(async move {
        writer_gate
            .acquire(write("repo/a"), CancellationToken::new())
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!writer.is_finished());
    drop(reader_a);
    drop(reader_b);
    let lease = writer.await.unwrap();
    assert_eq!(gate.active_count(), 1);
    drop(lease);
    assert_eq!(gate.active_count(), 0);
}

#[tokio::test]
async fn disjoint_writes_run_concurrently_and_cancel_releases_waiter() {
    let gate = Arc::new(ResourceGate::new());
    let a = gate
        .acquire(write("repo/a"), CancellationToken::new())
        .await
        .unwrap();
    let b = gate
        .acquire(write("repo/b"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(gate.active_count(), 2);
    drop(a);
    drop(b);

    let held = gate
        .acquire(write("repo/shared"), CancellationToken::new())
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let waiter_gate = Arc::clone(&gate);
    let waiter_cancel = cancel.clone();
    let waiter = tokio::spawn(async move {
        waiter_gate
            .acquire(write("repo/shared"), waiter_cancel)
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    cancel.cancel();
    assert!(waiter.await.unwrap().is_err());
    assert_eq!(gate.active_count(), 1);
    drop(held);
    assert_eq!(gate.active_count(), 0);
}
