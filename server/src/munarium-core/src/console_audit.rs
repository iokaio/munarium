// SPDX-License-Identifier: Apache-2.0
//! The audit of actions in the admin console: one record for each attempt.

use crate::{KernelError, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Records are in the order of time, then ID.
pub type Position = (DateTime<Utc>, Uuid);

/// The outcome of an attempt that has not finished.
pub const UNKNOWN: &str = "unknown";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleAction {
    pub tenant_id: String,
    pub id: Uuid,
    pub at: DateTime<Utc>,
    pub instance_id: String,
    pub session_id: Option<String>,
    pub auth_kind: String,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub display_name: Option<String>,
    pub product: String,
    pub action: String,
    pub target: Option<String>,
    pub decision_id: Option<String>,
    pub reason: Option<String>,
    pub outcome: String,
    pub refusal_code: Option<String>,
    pub detail: Option<String>,
    pub duration_ms: Option<i64>,
}

impl ConsoleAction {
    pub fn position(&self) -> Position {
        (self.at, self.id)
    }
}

#[derive(Clone, Debug)]
pub struct Finish {
    pub outcome: String,
    pub refusal_code: Option<String>,
    pub duration_ms: i64,
    /// Replaces the target if the action has made one.
    pub target: Option<String>,
}

/// Every part that is set must match.
#[derive(Clone, Copy, Debug, Default)]
pub struct Filter<'a> {
    /// The operator's subject.
    pub operator: Option<&'a str>,
    pub product: Option<&'a str>,
    pub action: Option<&'a str>,
    pub outcome: Option<&'a str>,
    /// Inclusive.
    pub from: Option<DateTime<Utc>>,
    /// Exclusive.
    pub to: Option<DateTime<Utc>>,
    pub id: Option<Uuid>,
    /// Only records before this one.
    pub before: Option<Position>,
}

#[async_trait]
pub trait ConsoleAuditStore: Send + Sync {
    /// Record the attempt before anything is checked or changed.
    async fn begin(&self, action: ConsoleAction) -> Result<()>;

    /// Finish an open attempt of this tenant. An error if there is none.
    async fn finish(&self, tenant: &str, id: Uuid, finish: Finish) -> Result<()>;

    /// The newest records of one tenant first.
    async fn list(
        &self,
        tenant: &str,
        filter: Filter<'_>,
        limit: usize,
    ) -> Result<Vec<ConsoleAction>>;
}

pub fn unavailable() -> KernelError {
    KernelError::Storage("console action audit store unavailable".into())
}

pub fn missing() -> KernelError {
    KernelError::Storage("console action attempt is missing".into())
}
