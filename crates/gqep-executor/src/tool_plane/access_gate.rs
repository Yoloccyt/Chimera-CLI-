//! Resource-aware admission with RAII leases and cancellation-safe waiting.
//!
//! The mutex protects only the active lease map. Provider execution never holds it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use nexus_contracts::spec::tool_access::{conflicts, AccessSet};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::types::ToolError;

#[derive(Debug)]
struct ActiveLease {
    access: AccessSet,
}

#[derive(Debug, Default)]
struct GateState {
    next_id: u64,
    active: BTreeMap<u64, ActiveLease>,
}

/// Resource gate shared by every invocation in a tool plane.
#[derive(Debug, Default)]
pub struct ResourceGate {
    state: Mutex<GateState>,
    changed: Notify,
}

impl ResourceGate {
    /// Create an empty resource gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquire a resource lease. Readers share; any writer conflict waits.
    pub async fn acquire(
        self: &Arc<Self>,
        access: AccessSet,
        cancel: CancellationToken,
    ) -> Result<ResourceLease, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(
                "resource acquisition cancelled".into(),
            ));
        }
        loop {
            let notified = self.changed.notified();
            let acquired = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state
                    .active
                    .values()
                    .any(|lease| conflicts(&lease.access, &access))
                {
                    None
                } else {
                    let id = state.next_id;
                    state.next_id = state.next_id.wrapping_add(1);
                    state.active.insert(
                        id,
                        ActiveLease {
                            access: access.clone(),
                        },
                    );
                    Some(id)
                }
            };
            if let Some(id) = acquired {
                return Ok(ResourceLease {
                    gate: Arc::clone(self),
                    id,
                });
            }
            tokio::pin!(notified);
            notified.as_mut().enable();
            tokio::select! {
                _ = notified => {}
                _ = cancel.cancelled() => {
                    return Err(ToolError::Cancelled("resource wait cancelled".into()));
                }
            }
        }
    }

    /// Number of currently active resource leases.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .len()
    }

    fn release(&self, id: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active.remove(&id);
        drop(state);
        self.changed.notify_waiters();
    }
}

/// RAII resource lease. Dropping it wakes conflict waiters.
#[derive(Debug)]
pub struct ResourceLease {
    gate: Arc<ResourceGate>,
    id: u64,
}

impl Drop for ResourceLease {
    fn drop(&mut self) {
        self.gate.release(self.id);
    }
}
