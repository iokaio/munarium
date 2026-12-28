// SPDX-License-Identifier: Apache-2.0
//! Startup source for tenant tool sets and validation of configured tool lists.

use munarium_access::{is_reserved_mcp_set_name, is_valid_mcp_set_name, DEFAULT_MCP_SET};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const MAX_TOOLS: usize = 7;
pub(crate) const RESEARCH_VERSION: i64 = 1;
pub(crate) const RESEARCH_TOOLS: &[&str] = &[
    "list",
    "search",
    "ask",
    "get_session",
    "close_session",
    "get_evidence",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ToolSetSource {
    Builtin,
    Console,
    File,
}

#[allow(dead_code)]
impl ToolSetSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Console => "console",
            Self::File => "file",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ResolvedToolSet {
    pub name: String,
    pub version: i64,
    pub source: ToolSetSource,
    /// Tool names present in the running catalog, in catalog order.
    pub tools: Vec<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum UnavailableReason {
    ResearchAlias,
    Unknown,
    Disabled,
    Retired,
    Empty,
    TooManyTools,
}

impl UnavailableReason {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::ResearchAlias => "research-alias",
            Self::Unknown => "unknown",
            Self::Disabled => "disabled",
            Self::Retired => "retired",
            Self::Empty => "empty",
            Self::TooManyTools => "too-many-tools",
        }
    }
}

pub(crate) fn research_builtin() -> ResolvedToolSet {
    ResolvedToolSet {
        name: DEFAULT_MCP_SET.to_string(),
        version: RESEARCH_VERSION,
        source: ToolSetSource::Builtin,
        tools: RESEARCH_TOOLS.to_vec(),
    }
}

/// Count the saved tool list BEFORE dropping unknown tools or filtering by scope.
/// A list with 0 or more than 7 entries is unavailable as a whole; never truncated.
pub(crate) fn resolve_tool_list(
    raw_tools: &[String],
) -> Result<Vec<&'static str>, UnavailableReason> {
    if raw_tools.is_empty() {
        return Err(UnavailableReason::Empty);
    }
    if raw_tools.len() > MAX_TOOLS {
        return Err(UnavailableReason::TooManyTools);
    }
    let tools = crate::mcp_tools::CATALOG
        .iter()
        .filter(|spec| raw_tools.iter().any(|name| name == spec.name))
        .map(|spec| spec.name)
        .collect();
    Ok(tools)
}

/// Resolve a tool set from compiled built-ins and the optional startup file.
pub(crate) fn resolve_configured(
    settings: &crate::mcp::McpSettings,
    tenant: &str,
    name: &str,
    is_named_route: bool,
) -> Result<ResolvedToolSet, UnavailableReason> {
    if !is_named_route {
        if !settings.tool_sets_enabled {
            return Ok(research_builtin());
        }
        if let Some(file) = &settings.tool_sets_file {
            return match file.get(tenant, DEFAULT_MCP_SET) {
                Some(FileSet::Builtin { enabled: false }) => Err(UnavailableReason::Disabled),
                Some(FileSet::Builtin { enabled: true }) | None => Ok(research_builtin()),
                Some(FileSet::Operator { .. }) => Err(UnavailableReason::Unknown),
            };
        }
        return Ok(research_builtin());
    }
    if name == DEFAULT_MCP_SET {
        return Err(UnavailableReason::ResearchAlias);
    }

    if let Some(file) = &settings.tool_sets_file {
        return match file.get(tenant, name) {
            None => Err(UnavailableReason::Unknown),
            Some(FileSet::Builtin { enabled: false }) => Err(UnavailableReason::Disabled),
            Some(FileSet::Builtin { enabled: true }) => Err(UnavailableReason::Unknown),
            Some(FileSet::Operator { enabled: false, .. }) => Err(UnavailableReason::Disabled),
            Some(FileSet::Operator {
                enabled: true,
                version,
                tools,
            }) => {
                let tools = resolve_tool_list(tools)?;
                Ok(ResolvedToolSet {
                    name: name.to_string(),
                    version: *version,
                    source: ToolSetSource::File,
                    tools,
                })
            }
        };
    }
    Err(UnavailableReason::Unknown)
}

#[derive(Debug)]
pub(crate) struct ToolSetsFile {
    entries: BTreeMap<String, BTreeMap<String, FileSet>>,
    digest: String,
}

#[derive(Debug)]
pub(crate) enum FileSet {
    Builtin {
        enabled: bool,
    },
    Operator {
        enabled: bool,
        version: i64,
        tools: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    #[serde(default)]
    sets: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    tenant: String,
    name: String,
    enabled: bool,
    #[serde(default, deserialize_with = "present")]
    version: Option<i64>,
    #[serde(default, deserialize_with = "present")]
    tools: Option<Vec<String>>,
}

// A missing member is allowed for built-ins. An explicit null is still a
// member and is not a version or a tool list.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

impl ToolSetsFile {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let document: Document = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid tool sets document: {error}"))?;
        if document.version != 1 {
            return Err(format!(
                "unsupported tool sets format version {}",
                document.version
            ));
        }

        let mut entries: BTreeMap<String, BTreeMap<String, FileSet>> = BTreeMap::new();
        for Entry {
            tenant,
            name,
            enabled,
            version,
            tools,
        } in document.sets
        {
            if tenant.trim().is_empty() || !is_valid_mcp_set_name(&name) {
                return Err("every entry needs a tenant and a valid set name".into());
            }
            let set = match (version, tools) {
                (None, None) if name == DEFAULT_MCP_SET => FileSet::Builtin { enabled },
                (Some(version), Some(tools)) if version >= 1 && !is_reserved_mcp_set_name(&name) => {
                    validate_tools(&tools).map_err(|error| format!("set '{name}': {error}"))?;
                    FileSet::Operator { enabled, version, tools }
                }
                _ => return Err(format!(
                    "set '{name}' must name a supported built-in with only an enablement flag, or an operator set with a non-reserved name, a positive version and tools"
                )),
            };
            if entries
                .entry(tenant)
                .or_default()
                .insert(name.clone(), set)
                .is_some()
            {
                return Err(format!("set '{name}' is listed twice for one tenant"));
            }
        }

        Ok(Self {
            entries,
            digest: hex::encode(Sha256::digest(bytes)),
        })
    }

    pub(crate) fn get(&self, tenant: &str, name: &str) -> Option<&FileSet> {
        self.entries.get(tenant)?.get(name)
    }

    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }
}

pub(crate) fn validate_tools(tools: &[String]) -> Result<(), String> {
    if !(1..=MAX_TOOLS).contains(&tools.len()) {
        return Err(format!("expected one to {MAX_TOOLS} tools"));
    }
    let mut seen = BTreeSet::new();
    for tool in tools {
        if crate::mcp_tools::find(tool).is_none() {
            return Err(format!("unknown catalog tool '{tool}'"));
        }
        if !seen.insert(tool) {
            return Err(format!("repeated tool '{tool}'"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// PostgreSQL per-tenant versioned store and request-time resolution
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum ResolveError {
    Unavailable(UnavailableReason),
    Storage(munarium_core::KernelError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ToolSetHead {
    pub tenant_id: String,
    pub name: String,
    pub current_version: i64,
    pub enabled: bool,
    pub retired: bool,
    pub updated_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ToolSetVersionRow {
    pub tenant_id: String,
    pub name: String,
    pub version: i64,
    pub tools: Vec<String>,
    pub created_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ToolSetActionRow {
    pub action_id: String,
    pub tenant_id: String,
    pub name: String,
    pub action: String,
    pub set_version: i64,
    pub enabled: bool,
    pub actor_uid: String,
    pub decision_id: Option<String>,
}

fn storage_err(e: sqlx::Error) -> munarium_core::KernelError {
    munarium_core::KernelError::Storage(e.to_string())
}

#[allow(dead_code)]
fn ensure_writable(state: &crate::state::AppState) -> munarium_core::Result<&sqlx::PgPool> {
    if state.mcp.settings.tool_sets_file.is_some() {
        return Err(munarium_core::KernelError::InvalidInput(
            "MCP tool sets are managed by MUNARIUM_MCP_TOOL_SETS_FILE; database writes are read-only"
                .into(),
        ));
    }
    state.pg_pool().ok_or_else(|| {
        munarium_core::KernelError::Storage(
            "MCP tool sets store requires PostgreSQL (MUNARIUM_STORE=postgres)".into(),
        )
    })
}

#[allow(dead_code)]
async fn lock_set(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    name: &str,
) -> munarium_core::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('mcp-tool-set/' || $1, 0))")
        .bind(format!("{tenant}\u{1f}{name}"))
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
    Ok(())
}

#[allow(dead_code)]
async fn insert_action(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    name: &str,
    action: &str,
    set_version: i64,
    enabled: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
) -> munarium_core::Result<()> {
    let action_id = format!("mtsa-{}", uuid::Uuid::now_v7().simple());
    sqlx::query(
        "INSERT INTO mcp_tool_set_actions
            (action_id, tenant_id, name, action, set_version, enabled, actor_uid, decision_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(&action_id)
    .bind(tenant)
    .bind(name)
    .bind(action)
    .bind(set_version)
    .bind(enabled)
    .bind(actor_uid)
    .bind(decision_id)
    .execute(&mut **tx)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Create or update an operator-defined tool set for one tenant. Each save
/// of a changed list appends an immutable version row (starting at 1 and incrementing by 1) and
/// writes an audited action row in the same transaction. Retired names cannot
/// be edited or reused.
#[allow(dead_code)]
pub(crate) async fn save_operator_set(
    state: &crate::state::AppState,
    tenant: &str,
    name: &str,
    tools: &[String],
    enabled_on_create: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
) -> munarium_core::Result<ToolSetHead> {
    let pool = ensure_writable(state)?;
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(munarium_core::KernelError::InvalidInput(
            "tenant and actor_uid are required".into(),
        ));
    }
    if !is_valid_mcp_set_name(name) {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "invalid tool set name '{name}'"
        )));
    }
    if is_reserved_mcp_set_name(name) {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "tool set name '{name}' is reserved for built-in sets and cannot be created or edited"
        )));
    }
    validate_tools(tools).map_err(munarium_core::KernelError::InvalidInput)?;

    let mut tx = pool.begin().await.map_err(storage_err)?;
    lock_set(&mut tx, tenant, name).await?;

    type SavedSet = (i64, bool, bool, String, Option<Vec<String>>);
    let existing: Option<SavedSet> = sqlx::query_as(
        "SELECT s.current_version, s.enabled, s.retired, s.updated_by, v.tools
           FROM mcp_tool_sets s
           LEFT JOIN mcp_tool_set_versions v
             ON v.tenant_id = s.tenant_id AND v.name = s.name AND v.version = s.current_version
          WHERE s.tenant_id = $1 AND s.name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;

    let (next_version, enabled, action) = match existing {
        None => {
            sqlx::query(
                "INSERT INTO mcp_tool_sets
                    (tenant_id, name, current_version, enabled, retired, updated_by)
                 VALUES ($1, $2, 1, $3, false, $4)",
            )
            .bind(tenant)
            .bind(name)
            .bind(enabled_on_create)
            .bind(actor_uid)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
            (1_i64, enabled_on_create, "create")
        }
        Some((_, _, true, _, _)) => {
            return Err(munarium_core::KernelError::InvalidInput(format!(
                "tool set '{name}' is retired and its name cannot be reused"
            )));
        }
        Some((current_version, enabled, false, updated_by, Some(current_tools)))
            if current_tools == tools =>
        {
            tx.commit().await.map_err(storage_err)?;
            return Ok(ToolSetHead {
                tenant_id: tenant.to_string(),
                name: name.to_string(),
                current_version,
                enabled,
                retired: false,
                updated_by,
            });
        }
        Some((_, _, false, _, None)) => {
            return Err(munarium_core::KernelError::Storage(
                "MCP tool set is missing its current version".into(),
            ));
        }
        Some((current_version, enabled, false, _, Some(_))) => {
            let next_version = current_version.checked_add(1).ok_or_else(|| {
                munarium_core::KernelError::InvalidInput("tool set version overflow".into())
            })?;
            sqlx::query(
                "UPDATE mcp_tool_sets
                    SET current_version = $3, updated_at = now(), updated_by = $4
                  WHERE tenant_id = $1 AND name = $2",
            )
            .bind(tenant)
            .bind(name)
            .bind(next_version)
            .bind(actor_uid)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
            (next_version, enabled, "update")
        }
    };

    sqlx::query(
        "INSERT INTO mcp_tool_set_versions (tenant_id, name, version, tools, created_by)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(tenant)
    .bind(name)
    .bind(next_version)
    .bind(tools)
    .bind(actor_uid)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;

    insert_action(
        &mut tx,
        tenant,
        name,
        action,
        next_version,
        enabled,
        actor_uid,
        decision_id,
    )
    .await?;

    tx.commit().await.map_err(storage_err)?;
    Ok(ToolSetHead {
        tenant_id: tenant.to_string(),
        name: name.to_string(),
        current_version: next_version,
        enabled,
        retired: false,
        updated_by: actor_uid.to_string(),
    })
}

/// Enable or disable an existing operator-defined tool set without changing
/// its version. Refuses retired sets and built-in names.
#[allow(dead_code)]
pub(crate) async fn set_operator_enabled(
    state: &crate::state::AppState,
    tenant: &str,
    name: &str,
    enabled: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
) -> munarium_core::Result<ToolSetHead> {
    let pool = ensure_writable(state)?;
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(munarium_core::KernelError::InvalidInput(
            "tenant and actor_uid are required".into(),
        ));
    }
    if is_reserved_mcp_set_name(name) {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "use set_builtin_enabled for built-in set '{name}'"
        )));
    }
    let mut tx = pool.begin().await.map_err(storage_err)?;
    lock_set(&mut tx, tenant, name).await?;

    let existing: Option<(i64, bool)> = sqlx::query_as(
        "SELECT current_version, retired
           FROM mcp_tool_sets
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;

    let (version, retired) = existing.ok_or_else(|| munarium_core::KernelError::NotFound {
        kind: "mcp_tool_set",
        id: name.to_string(),
    })?;
    if retired {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "tool set '{name}' is retired and cannot be enabled or disabled"
        )));
    }

    sqlx::query(
        "UPDATE mcp_tool_sets
            SET enabled = $3, updated_at = now(), updated_by = $4
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(name)
    .bind(enabled)
    .bind(actor_uid)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;

    let action = if enabled { "enable" } else { "disable" };
    insert_action(
        &mut tx,
        tenant,
        name,
        action,
        version,
        enabled,
        actor_uid,
        decision_id,
    )
    .await?;

    tx.commit().await.map_err(storage_err)?;
    Ok(ToolSetHead {
        tenant_id: tenant.to_string(),
        name: name.to_string(),
        current_version: version,
        enabled,
        retired: false,
        updated_by: actor_uid.to_string(),
    })
}

/// Permanently retire an operator-defined tool set without changing its
/// version. Built-in sets such as `research` cannot be retired.
#[allow(dead_code)]
pub(crate) async fn retire_operator_set(
    state: &crate::state::AppState,
    tenant: &str,
    name: &str,
    actor_uid: &str,
    decision_id: Option<&str>,
) -> munarium_core::Result<ToolSetHead> {
    let pool = ensure_writable(state)?;
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(munarium_core::KernelError::InvalidInput(
            "tenant and actor_uid are required".into(),
        ));
    }
    if is_reserved_mcp_set_name(name) {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "built-in tool set '{name}' cannot be retired"
        )));
    }
    let mut tx = pool.begin().await.map_err(storage_err)?;
    lock_set(&mut tx, tenant, name).await?;

    let existing: Option<(i64, bool)> = sqlx::query_as(
        "SELECT current_version, retired
           FROM mcp_tool_sets
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;

    let (version, retired) = existing.ok_or_else(|| munarium_core::KernelError::NotFound {
        kind: "mcp_tool_set",
        id: name.to_string(),
    })?;
    if retired {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "tool set '{name}' is already retired"
        )));
    }

    sqlx::query(
        "UPDATE mcp_tool_sets
            SET enabled = false, retired = true, retired_at = now(),
                updated_at = now(), updated_by = $3
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(name)
    .bind(actor_uid)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;

    insert_action(
        &mut tx,
        tenant,
        name,
        "retire",
        version,
        false,
        actor_uid,
        decision_id,
    )
    .await?;

    tx.commit().await.map_err(storage_err)?;
    Ok(ToolSetHead {
        tenant_id: tenant.to_string(),
        name: name.to_string(),
        current_version: version,
        enabled: false,
        retired: true,
        updated_by: actor_uid.to_string(),
    })
}

/// Enable or disable a compiled built-in tool set for one tenant (in 1.7.0-A2,
/// `research` only). Records an audited action row in the same transaction.
#[allow(dead_code)]
pub(crate) async fn set_builtin_enabled(
    state: &crate::state::AppState,
    tenant: &str,
    name: &str,
    enabled: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
) -> munarium_core::Result<bool> {
    let pool = ensure_writable(state)?;
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(munarium_core::KernelError::InvalidInput(
            "tenant and actor_uid are required".into(),
        ));
    }
    if name != DEFAULT_MCP_SET {
        return Err(munarium_core::KernelError::InvalidInput(format!(
            "built-in tool set '{name}' is not available in this Server version"
        )));
    }
    let mut tx = pool.begin().await.map_err(storage_err)?;
    lock_set(&mut tx, tenant, name).await?;

    sqlx::query(
        "INSERT INTO mcp_builtin_tool_set_states (tenant_id, name, enabled, updated_at, updated_by)
         VALUES ($1, $2, $3, now(), $4)
         ON CONFLICT (tenant_id, name) DO UPDATE SET
             enabled = EXCLUDED.enabled,
             updated_at = now(),
             updated_by = EXCLUDED.updated_by",
    )
    .bind(tenant)
    .bind(name)
    .bind(enabled)
    .bind(actor_uid)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;

    let action = if enabled { "enable" } else { "disable" };
    insert_action(
        &mut tx,
        tenant,
        name,
        action,
        RESEARCH_VERSION,
        enabled,
        actor_uid,
        decision_id,
    )
    .await?;

    tx.commit().await.map_err(storage_err)?;
    Ok(enabled)
}

#[allow(dead_code)]
pub(crate) async fn get_operator_version(
    pool: &sqlx::PgPool,
    tenant: &str,
    name: &str,
    version: i64,
) -> munarium_core::Result<Option<ToolSetVersionRow>> {
    let row: Option<(Vec<String>, String)> = sqlx::query_as(
        "SELECT tools, created_by
           FROM mcp_tool_set_versions
          WHERE tenant_id = $1 AND name = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(name)
    .bind(version)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)?;
    Ok(row.map(|(tools, created_by)| ToolSetVersionRow {
        tenant_id: tenant.to_string(),
        name: name.to_string(),
        version,
        tools,
        created_by,
    }))
}

/// Resolve the target tool set once per request. With `MUNARIUM_MCP_TOOL_SETS`
/// disabled, `/mcp` resolves compiled `research` with no database read. When a
/// startup file is configured, the file is the sole source and database rows
/// are ignored. Otherwise PostgreSQL supplies tenant built-in enablement and
/// versioned operator sets; a store read failure returns `ResolveError::Storage`.
pub(crate) async fn resolve_for_request(
    state: &crate::state::AppState,
    tenant: &str,
    name: &str,
    is_named_route: bool,
) -> Result<ResolvedToolSet, ResolveError> {
    let settings = &state.mcp.settings;
    if !is_named_route && !settings.tool_sets_enabled {
        return Ok(research_builtin());
    }
    if is_named_route && name == DEFAULT_MCP_SET {
        return Err(ResolveError::Unavailable(UnavailableReason::ResearchAlias));
    }
    if settings.tool_sets_file.is_some() {
        return resolve_configured(settings, tenant, name, is_named_route)
            .map_err(ResolveError::Unavailable);
    }
    let Some(pool) = state.pg_pool() else {
        return resolve_configured(settings, tenant, name, is_named_route)
            .map_err(ResolveError::Unavailable);
    };
    if !is_named_route {
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT enabled
               FROM mcp_builtin_tool_set_states
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(tenant)
        .bind(DEFAULT_MCP_SET)
        .fetch_optional(pool)
        .await
        .map_err(|e| ResolveError::Storage(storage_err(e)))?;
        return match enabled {
            Some(false) => Err(ResolveError::Unavailable(UnavailableReason::Disabled)),
            Some(true) | None => Ok(research_builtin()),
        };
    }

    let row: Option<(i64, bool, bool, Vec<String>)> = sqlx::query_as(
        "SELECT s.current_version, s.enabled, s.retired, v.tools
           FROM mcp_tool_sets s
           JOIN mcp_tool_set_versions v
             ON v.tenant_id = s.tenant_id
            AND v.name = s.name
            AND v.version = s.current_version
          WHERE s.tenant_id = $1 AND s.name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(|e| ResolveError::Storage(storage_err(e)))?;

    let Some((version, enabled, retired, raw_tools)) = row else {
        return Err(ResolveError::Unavailable(UnavailableReason::Unknown));
    };
    if retired {
        return Err(ResolveError::Unavailable(UnavailableReason::Retired));
    }
    if !enabled {
        return Err(ResolveError::Unavailable(UnavailableReason::Disabled));
    }
    let tools = resolve_tool_list(&raw_tools).map_err(ResolveError::Unavailable)?;
    Ok(ResolvedToolSet {
        name: name.to_string(),
        version,
        source: ToolSetSource::Console,
        tools,
    })
}
