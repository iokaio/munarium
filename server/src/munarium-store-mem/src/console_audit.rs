// SPDX-License-Identifier: Apache-2.0
//! Console actions of this process.

use async_trait::async_trait;
use munarium_core::console_audit::*;
use munarium_core::Result;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

type Rows = BTreeMap<String, BTreeMap<Position, ConsoleAction>>;

#[derive(Default)]
pub struct MemConsoleAudit(Mutex<Rows>);

impl MemConsoleAudit {
    fn lock(&self) -> Result<MutexGuard<'_, Rows>> {
        self.0.lock().map_err(|_| unavailable())
    }
}

#[async_trait]
impl ConsoleAuditStore for MemConsoleAudit {
    async fn begin(&self, action: ConsoleAction) -> Result<()> {
        self.lock()?
            .entry(action.tenant_id.clone())
            .or_default()
            .insert(action.position(), action);
        Ok(())
    }

    async fn finish(&self, tenant: &str, id: Uuid, finish: Finish) -> Result<()> {
        let mut rows = self.lock()?;
        let row = rows
            .get_mut(tenant)
            .and_then(|rows| rows.values_mut().rev().find(|row| row.id == id))
            .filter(|row| row.outcome == UNKNOWN)
            .ok_or_else(missing)?;
        row.outcome = finish.outcome;
        row.refusal_code = finish.refusal_code;
        row.duration_ms = Some(finish.duration_ms);
        if finish.target.is_some() {
            row.target = finish.target;
        }
        Ok(())
    }

    async fn list(
        &self,
        tenant: &str,
        filter: Filter<'_>,
        limit: usize,
    ) -> Result<Vec<ConsoleAction>> {
        Ok(self
            .lock()?
            .get(tenant)
            .into_iter()
            .flat_map(|rows| rows.values().rev())
            .filter(|r| {
                filter.id.is_none_or(|id| r.id == id)
                    && filter.before.is_none_or(|before| r.position() < before)
                    && filter
                        .operator
                        .is_none_or(|v| r.subject.as_deref() == Some(v))
                    && filter.product.is_none_or(|v| r.product == v)
                    && filter.action.is_none_or(|v| r.action == v)
                    && filter.outcome.is_none_or(|v| r.outcome == v)
                    && filter.from.is_none_or(|v| r.at >= v)
                    && filter.to.is_none_or(|v| r.at < v)
            })
            .take(limit)
            .cloned()
            .collect())
    }
}
