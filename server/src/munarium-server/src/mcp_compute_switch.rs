// SPDX-License-Identifier: Apache-2.0
//! The compute switch is tenant-wide. Its reserved storage key never resolves
//! as an MCP set, and a missing row or an unreadable source never grants use.
use crate::mcp_tool_sets::ToolSetsFile;
use crate::state::AppState;
use serde::Deserialize;

pub(crate) const KEY: &str = "munarium-compute_evidence";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileChange {
    pub tenant: String,
    pub enabled: bool,
    pub changed_by: String,
    pub decision_id: String,
}

#[derive(Debug, Default)]
pub(crate) struct Switch {
    pub enabled: bool,
    pub changed_by: Option<String>,
    pub decision_id: Option<String>,
}

pub(crate) async fn read(state: &AppState, tenant: &str) -> Result<Switch, &'static str> {
    let result = read_source(state, tenant).await;
    if let Err(reason) = &result {
        // Never log a tool document, database error, or request data here.
        tracing::error!(
            reason = *reason,
            "Unable to read compute_evidence switch, treating it as off"
        );
    }
    result
}

async fn read_source(state: &AppState, tenant: &str) -> Result<Switch, &'static str> {
    if let Some(file) = &state.mcp.settings.tool_sets_file {
        let path = file.path.as_ref().ok_or("no tool sets file path")?;
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|_| "tool sets file unreadable")?;
        let fresh = ToolSetsFile::parse(&bytes).map_err(|_| "tool sets file invalid")?;
        // Membership is a startup setting. Never enable compute on a stale set.
        if !file.same_sets(&fresh, tenant) {
            return Err("tenant sets changed since startup. Restart Server to apply the file");
        }
        return Ok(fresh
            .compute
            .get(tenant)
            .map_or_else(Switch::default, |entry| Switch {
                enabled: entry.enabled,
                changed_by: Some(entry.changed_by.clone()),
                decision_id: Some(entry.decision_id.clone()),
            }));
    }
    #[cfg(test)]
    if let Some(backend) = state.mcp.tool_sets_test_backend.get() {
        return backend
            .compute_switch(tenant)
            .map_err(|_| "database unavailable");
    }
    let Some(pool) = state.pg_pool() else {
        return Ok(Switch::default());
    };
    let row: Option<(bool, String)> = sqlx::query_as(
        "SELECT enabled, updated_by FROM mcp_builtin_tool_set_states
         WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(KEY)
    .fetch_optional(pool)
    .await
    .map_err(|_| "database unavailable")?;
    Ok(row.map_or_else(Switch::default, |(enabled, actor)| Switch {
        enabled,
        changed_by: Some(actor),
        decision_id: None,
    }))
}

pub(crate) async fn enabled(state: &AppState, tenant: &str) -> bool {
    read(state, tenant).await.is_ok_and(|switch| switch.enabled)
}

/// Hold the switch row through the commit that authorizes release. File mode
/// has no database row and must consult the operator's current document.
pub(crate) async fn enabled_on(
    state: &AppState,
    db: &mut sqlx::PgConnection,
    tenant: &str,
) -> bool {
    if state.mcp.settings.tool_sets_file.is_some() {
        return enabled(state, tenant).await;
    }
    match sqlx::query_scalar::<_, bool>(
        "SELECT enabled FROM mcp_builtin_tool_set_states
         WHERE tenant_id = $1 AND name = $2 FOR SHARE",
    )
    .bind(tenant)
    .bind(KEY)
    .fetch_optional(db)
    .await
    {
        Ok(value) => value.unwrap_or(false),
        Err(_) => {
            tracing::error!(
                "Unable to read compute_evidence switch at release, treating it as off"
            );
            false
        }
    }
}

pub(crate) async fn available(state: &AppState, tenant: &str) -> bool {
    let settings = &state.mcp.settings;
    settings.enabled
        && settings.tool_sets_enabled
        && settings.compute.is_some()
        && enabled(state, tenant).await
}

#[cfg(test)]
pub(crate) async fn set_for_test(state: &AppState, tenant: &str, on: bool) {
    use crate::mcp_tool_sets::{
        apply_reviewed_change, ExpectedToolSetState, ReviewedToolSetAction, ReviewedToolSetChange,
    };
    if enabled(state, tenant).await == on {
        return;
    }
    let change = ReviewedToolSetChange {
        name: KEY.into(),
        tools: vec![],
        action: if on {
            ReviewedToolSetAction::Enable
        } else {
            ReviewedToolSetAction::Disable
        },
        expected: ExpectedToolSetState::Compute { enabled: !on },
    };
    apply_reviewed_change(state, tenant, &change, "ops", "switch-test")
        .await
        .unwrap();
}
