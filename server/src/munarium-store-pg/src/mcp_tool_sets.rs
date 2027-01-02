// SPDX-License-Identifier: Apache-2.0
//! The MCP tool sets of one tenant: versions of the sets that an operator
//! defined, and switches by name for what the Server itself provides.
//!
//! Every change runs under a lock on the tenant and the name, and it commits
//! only together with its audit record. What a name, a list or a change may
//! be is for the caller to check.

use crate::storage_err;
use munarium_core::Result;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

/// A set and its current version.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ToolSet {
    pub name: String,
    pub current_version: i64,
    pub enabled: bool,
    pub retired: bool,
    pub updated_by: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Version {
    pub version: i64,
    pub tools: Vec<String>,
    pub created_by: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Action {
    pub action_id: String,
    pub action: String,
    pub set_version: i64,
    pub enabled: bool,
    pub actor_uid: String,
    pub decision_id: Option<String>,
}

/// A switch that somebody has set. Without one, the default applies.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Switch {
    pub name: String,
    pub enabled: bool,
    pub updated_by: String,
}

#[derive(Clone, Copy)]
pub struct PgToolSets<'a> {
    pool: &'a PgPool,
    tenant: &'a str,
}

impl<'a> PgToolSets<'a> {
    pub fn new(pool: &'a PgPool, tenant: &'a str) -> Self {
        Self { pool, tenant }
    }

    pub async fn get(&self, name: &str) -> Result<Option<ToolSet>> {
        sqlx::query_as(
            "SELECT s.name, s.current_version, s.enabled, s.retired, s.updated_by, v.tools
               FROM mcp_tool_sets s
               JOIN mcp_tool_set_versions v
                 ON v.tenant_id = s.tenant_id
                AND v.name = s.name
                AND v.version = s.current_version
              WHERE s.tenant_id = $1 AND s.name = $2",
        )
        .bind(self.tenant)
        .bind(name)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)
    }

    /// All sets, by name.
    pub async fn list(&self) -> Result<Vec<ToolSet>> {
        sqlx::query_as(
            "SELECT s.name, s.current_version, s.enabled, s.retired, s.updated_by, v.tools
               FROM mcp_tool_sets s
               JOIN mcp_tool_set_versions v
                 ON v.tenant_id = s.tenant_id
                AND v.name = s.name
                AND v.version = s.current_version
              WHERE s.tenant_id = $1
              ORDER BY s.name",
        )
        .bind(self.tenant)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    pub async fn version(&self, name: &str, version: i64) -> Result<Option<Version>> {
        sqlx::query_as(
            "SELECT version, tools, created_by
               FROM mcp_tool_set_versions
              WHERE tenant_id = $1 AND name = $2 AND version = $3",
        )
        .bind(self.tenant)
        .bind(name)
        .bind(version)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)
    }

    /// The newest versions of a set.
    pub async fn versions(&self, name: &str, limit: i64) -> Result<Vec<Version>> {
        sqlx::query_as(
            "SELECT version, tools, created_by
               FROM mcp_tool_set_versions
              WHERE tenant_id = $1 AND name = $2
              ORDER BY version DESC
              LIMIT $3",
        )
        .bind(self.tenant)
        .bind(name)
        .bind(limit)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    /// The newest audit records of a set or a switch.
    pub async fn actions(&self, name: &str, limit: i64) -> Result<Vec<Action>> {
        sqlx::query_as(
            "SELECT action_id, action, set_version, enabled, actor_uid, decision_id
               FROM mcp_tool_set_actions
              WHERE tenant_id = $1 AND name = $2
              ORDER BY recorded_at DESC, action_id DESC
              LIMIT $3",
        )
        .bind(self.tenant)
        .bind(name)
        .bind(limit)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    pub async fn switch(&self, name: &str) -> Result<Option<Switch>> {
        sqlx::query_as(
            "SELECT name, enabled, updated_by
               FROM mcp_builtin_tool_set_states
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(self.tenant)
        .bind(name)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)
    }

    pub async fn switches(&self) -> Result<Vec<Switch>> {
        sqlx::query_as(
            "SELECT name, enabled, updated_by
               FROM mcp_builtin_tool_set_states
              WHERE tenant_id = $1",
        )
        .bind(self.tenant)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    /// Start a change of this name. Other changes of it wait.
    pub async fn change(&self, name: &str) -> Result<Change> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('mcp-tool-set/' || $1, 0))")
            .bind(format!("{}\u{1f}{name}", self.tenant))
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        Ok(Change {
            tx,
            tenant: self.tenant.into(),
            name: name.into(),
        })
    }
}

/// Whether a switch is on, held until the transaction of the caller ends.
pub async fn hold_switch(
    conn: &mut PgConnection,
    tenant: &str,
    name: &str,
) -> Result<Option<bool>> {
    sqlx::query_scalar(
        "SELECT enabled FROM mcp_builtin_tool_set_states
          WHERE tenant_id = $1 AND name = $2 FOR SHARE",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(conn)
    .await
    .map_err(storage_err)
}

/// A set as a change finds it. `tools` is absent if its version is missing.
#[derive(Debug, sqlx::FromRow)]
pub struct Head {
    pub current_version: i64,
    pub enabled: bool,
    pub retired: bool,
    pub updated_by: String,
    pub tools: Option<Vec<String>>,
}

/// A change in progress. Only [`Change::commit`] keeps it.
pub struct Change {
    tx: Transaction<'static, Postgres>,
    tenant: String,
    name: String,
}

impl Change {
    pub async fn head(&mut self) -> Result<Option<Head>> {
        sqlx::query_as(
            "SELECT s.current_version, s.enabled, s.retired, s.updated_by, v.tools
               FROM mcp_tool_sets s
               LEFT JOIN mcp_tool_set_versions v
                 ON v.tenant_id = s.tenant_id AND v.name = s.name AND v.version = s.current_version
              WHERE s.tenant_id = $1 AND s.name = $2",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(storage_err)
    }

    /// Create the set with version 1.
    pub async fn create(&mut self, tools: &[String], enabled: bool, actor: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO mcp_tool_sets
                (tenant_id, name, current_version, enabled, retired, updated_by)
             VALUES ($1, $2, 1, $3, false, $4)",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(enabled)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        self.insert_version(1, tools, actor).await
    }

    /// Add a version and make it the current one.
    pub async fn update(&mut self, version: i64, tools: &[String], actor: &str) -> Result<()> {
        sqlx::query(
            "UPDATE mcp_tool_sets
                SET current_version = $3, updated_at = now(), updated_by = $4
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(version)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        self.insert_version(version, tools, actor).await
    }

    async fn insert_version(&mut self, version: i64, tools: &[String], actor: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO mcp_tool_set_versions (tenant_id, name, version, tools, created_by)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(version)
        .bind(tools)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn set_enabled(&mut self, enabled: bool, actor: &str) -> Result<()> {
        sqlx::query(
            "UPDATE mcp_tool_sets
                SET enabled = $3, updated_at = now(), updated_by = $4
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(enabled)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn retire(&mut self, actor: &str) -> Result<()> {
        sqlx::query(
            "UPDATE mcp_tool_sets
                SET enabled = false, retired = true, retired_at = now(),
                    updated_at = now(), updated_by = $3
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn switch(&mut self) -> Result<Option<bool>> {
        sqlx::query_scalar(
            "SELECT enabled FROM mcp_builtin_tool_set_states
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(storage_err)
    }

    pub async fn set_switch(&mut self, enabled: bool, actor: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO mcp_builtin_tool_set_states (tenant_id, name, enabled, updated_at, updated_by)
             VALUES ($1, $2, $3, now(), $4)
             ON CONFLICT (tenant_id, name) DO UPDATE SET
                 enabled = EXCLUDED.enabled,
                 updated_at = now(),
                 updated_by = EXCLUDED.updated_by",
        )
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(enabled)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// Add the audit record and commit. The record gets a new ID.
    pub async fn commit(
        mut self,
        action: &str,
        version: i64,
        enabled: bool,
        actor: &str,
        decision_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO mcp_tool_set_actions
                (action_id, tenant_id, name, action, set_version, enabled, actor_uid, decision_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(format!("mtsa-{}", uuid::Uuid::now_v7().simple()))
        .bind(&self.tenant)
        .bind(&self.name)
        .bind(action)
        .bind(version)
        .bind(enabled)
        .bind(actor)
        .bind(decision_id)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        self.tx.commit().await.map_err(storage_err)
    }
}
