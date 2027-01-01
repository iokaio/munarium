// SPDX-License-Identifier: Apache-2.0
//! Startup source for tenant tool sets and validation of configured tool lists.

use munarium_access::{is_reserved_mcp_set_name, is_valid_mcp_set_name, DEFAULT_MCP_SET};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestToolSetBackend {
    inner: std::sync::Mutex<TestToolSetData>,
}

#[cfg(test)]
impl TestToolSetBackend {
    #[cfg(feature = "code-mode")]
    pub(crate) fn compute_switch(
        &self,
        tenant: &str,
    ) -> Result<crate::mcp_compute_switch::Switch, ()> {
        use crate::mcp_compute_switch::{Switch, KEY};
        let data = self.inner.lock().map_err(|_| ())?;
        if data.fail_snapshot {
            return Err(());
        }
        let key = (tenant.to_owned(), KEY.to_owned());
        Ok(Switch {
            enabled: data.builtin_enabled.get(&key).copied().unwrap_or(false),
            changed_by: data
                .builtin_actions
                .get(&key)
                .and_then(|actions| actions.first())
                .map(|action| action.actor_uid.clone()),
            decision_id: None,
        })
    }

    pub(crate) fn set_fail_snapshot(&self, fail: bool) {
        self.inner.lock().unwrap().fail_snapshot = fail;
    }

    pub(crate) fn set_fail_resolve(&self, fail: bool) {
        self.inner.lock().unwrap().fail_resolve = fail;
    }

    pub(crate) fn seed_raw_operator_set(
        &self,
        tenant: &str,
        name: &str,
        version: i64,
        enabled: bool,
        tools: Vec<String>,
    ) {
        let mut data = self.inner.lock().unwrap();
        data.sets.insert(
            (tenant.to_string(), name.to_string()),
            TestOperatorSet {
                current_version: version,
                enabled,
                retired: false,
                updated_by: "seed-operator".into(),
                versions: vec![ToolSetVersionRow {
                    tenant_id: tenant.to_string(),
                    name: name.to_string(),
                    version,
                    tools,
                    created_by: "seed-operator".into(),
                }],
                actions: Vec::new(),
            },
        );
    }
}

#[cfg(test)]
#[derive(Default)]
struct TestToolSetData {
    builtin_enabled: BTreeMap<(String, String), bool>,
    sets: BTreeMap<(String, String), TestOperatorSet>,
    builtin_actions: BTreeMap<(String, String), Vec<ToolSetActionRow>>,
    fail_snapshot: bool,
    fail_resolve: bool,
}

#[cfg(test)]
#[derive(Clone)]
struct TestOperatorSet {
    current_version: i64,
    enabled: bool,
    retired: bool,
    updated_by: String,
    versions: Vec<ToolSetVersionRow>,
    actions: Vec<ToolSetActionRow>,
}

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
    pub policy: Option<std::sync::Arc<crate::mcp_set_policy::Policy>>,
    /// Tool names present in the running catalog, in catalog order.
    pub tools: Vec<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum UnavailableReason {
    PolicyMismatch,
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
            Self::PolicyMismatch => "policy-mismatch",
            Self::ResearchAlias => "research-alias",
            Self::Unknown => "unknown",
            Self::Disabled => "disabled",
            Self::Retired => "retired",
            Self::Empty => "empty",
            Self::TooManyTools => "too-many-tools",
        }
    }
}

pub(crate) const OPERATOR: &str = "operator";
pub(crate) const OPERATOR_TOOLS: &[&str] = &[
    "status",
    "attention",
    "list_work",
    "report",
    "explain_problem",
];

pub(crate) const AUDIT: &str = "audit";
pub(crate) const AUDIT_TOOLS: &[&str] = &[
    "audit_search",
    "usage_report",
    "mcp_activity",
    "list_tokens",
    "trace_answer",
    "get_evidence",
];

#[cfg(feature = "code-mode")]
pub(crate) const EVIDENCE: &str = "evidence";

pub(crate) fn builtin_default_enabled(name: &str) -> bool {
    matches!(name, DEFAULT_MCP_SET | AUDIT | OPERATOR)
}

pub(crate) fn builtin(name: &str) -> Option<ResolvedToolSet> {
    match name {
        DEFAULT_MCP_SET => Some(research_builtin()),
        AUDIT => Some(audit_builtin()),
        OPERATOR => Some(operator_builtin()),
        #[cfg(feature = "code-mode")]
        EVIDENCE => Some(evidence_builtin()),
        _ => None,
    }
}

#[cfg(feature = "code-mode")]
pub(crate) fn evidence_builtin() -> ResolvedToolSet {
    ResolvedToolSet {
        name: EVIDENCE.into(),
        version: 1,
        source: ToolSetSource::Builtin,
        policy: None,
        tools: vec!["get_evidence", "compute_evidence"],
    }
}

pub(crate) fn operator_builtin() -> ResolvedToolSet {
    ResolvedToolSet {
        name: OPERATOR.into(),
        version: 1,
        source: ToolSetSource::Builtin,
        policy: None,
        tools: OPERATOR_TOOLS.to_vec(),
    }
}

pub(crate) fn audit_builtin() -> ResolvedToolSet {
    ResolvedToolSet {
        name: AUDIT.into(),
        version: 1,
        source: ToolSetSource::Builtin,
        policy: None,
        tools: AUDIT_TOOLS.to_vec(),
    }
}

pub(crate) fn research_builtin() -> ResolvedToolSet {
    ResolvedToolSet {
        name: DEFAULT_MCP_SET.to_string(),
        version: RESEARCH_VERSION,
        source: ToolSetSource::Builtin,
        policy: None,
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

    if let Some(set) = builtin(name).filter(|_| settings.tool_sets_enabled) {
        let enabled = settings.tool_sets_file.as_ref().map_or_else(
            || builtin_default_enabled(name),
            |file| file.builtin_enabled(tenant, name),
        );
        return enabled.then_some(set).ok_or(UnavailableReason::Disabled);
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
                    policy: None,
                    tools,
                })
            }
        };
    }
    Err(UnavailableReason::Unknown)
}

#[derive(Debug)]
pub(crate) struct ToolSetsFile {
    #[cfg(feature = "code-mode")]
    pub(crate) path: Option<std::path::PathBuf>,
    #[cfg(feature = "code-mode")]
    pub(crate) compute: BTreeMap<String, crate::mcp_compute_switch::FileChange>,
    entries: BTreeMap<String, BTreeMap<String, FileSet>>,
    digest: String,
}

#[derive(Debug, PartialEq, Eq)]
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
    #[cfg(feature = "code-mode")]
    #[serde(default)]
    compute_evidence: Vec<crate::mcp_compute_switch::FileChange>,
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
                (None, None) if builtin(&name).is_some() => FileSet::Builtin { enabled },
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

        #[cfg(feature = "code-mode")]
        let compute = {
            let mut changes = BTreeMap::new();
            for entry in document.compute_evidence {
                if entry.tenant.trim().is_empty()
                    || entry.changed_by.trim().is_empty()
                    || entry.changed_by.len() > 256
                    || entry.decision_id.trim().is_empty()
                    || entry.decision_id.len() > 128
                    || entry.changed_by.contains('\0')
                    || entry.decision_id.contains('\0')
                {
                    return Err(
                        "compute_evidence requires a tenant, changed_by and decision_id".into(),
                    );
                }
                if changes.insert(entry.tenant.clone(), entry).is_some() {
                    return Err("duplicate compute_evidence switch for one tenant".into());
                }
            }
            changes
        };
        Ok(Self {
            #[cfg(feature = "code-mode")]
            path: None,
            #[cfg(feature = "code-mode")]
            compute,
            entries,
            digest: hex::encode(Sha256::digest(bytes)),
        })
    }

    #[cfg(feature = "code-mode")]
    pub(crate) fn same_sets(&self, other: &Self, tenant: &str) -> bool {
        self.entries.get(tenant) == other.entries.get(tenant)
    }

    pub(crate) fn builtin_enabled(&self, tenant: &str, name: &str) -> bool {
        match self.get(tenant, name) {
            Some(FileSet::Builtin { enabled }) => *enabled,
            None => builtin_default_enabled(name),
            Some(FileSet::Operator { .. }) => false,
        }
    }

    pub(crate) fn get(&self, tenant: &str, name: &str) -> Option<&FileSet> {
        self.entries.get(tenant)?.get(name)
    }

    pub(crate) fn tenant_entries(&self, tenant: &str) -> impl Iterator<Item = (&str, &FileSet)> {
        self.entries
            .get(tenant)
            .into_iter()
            .flatten()
            .map(|(name, entry)| (name.as_str(), entry))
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
    save_operator_set_pg(
        pool,
        tenant,
        name,
        tools,
        enabled_on_create,
        actor_uid,
        decision_id,
        None,
    )
    .await
    .map_err(ApplyToolSetError::into_kernel)
}

#[allow(clippy::too_many_arguments)]
async fn save_operator_set_pg(
    pool: &sqlx::PgPool,
    tenant: &str,
    name: &str,
    tools: &[String],
    enabled_on_create: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
    expected: Option<&ExpectedToolSetState>,
) -> Result<ToolSetHead, ApplyToolSetError> {
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(ApplyToolSetError::Invalid(
            "tenant and actor_uid are required".into(),
        ));
    }
    if !is_valid_mcp_set_name(name) {
        return Err(ApplyToolSetError::Invalid(format!(
            "invalid tool set name '{name}'"
        )));
    }
    if is_reserved_mcp_set_name(name) {
        return Err(ApplyToolSetError::Invalid(format!(
            "tool set name '{name}' is reserved for built-in sets and cannot be created or edited"
        )));
    }
    validate_tools(tools).map_err(ApplyToolSetError::Invalid)?;

    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
    lock_set(&mut tx, tenant, name)
        .await
        .map_err(ApplyToolSetError::Storage)?;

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
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

    if let Some(expected) = expected {
        match (expected, &existing) {
            (ExpectedToolSetState::Absent, None) => {}
            (ExpectedToolSetState::Absent, Some(_)) => {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{name}' already exists; review again"
                )));
            }
            (
                ExpectedToolSetState::Operator {
                    version,
                    enabled,
                    retired: false,
                },
                Some((cur_version, cur_enabled, false, _, _)),
            ) if cur_version == version && cur_enabled == enabled => {}
            (ExpectedToolSetState::Operator { .. }, _) => {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{name}' changed since review"
                )));
            }
            #[cfg(feature = "code-mode")]
            (ExpectedToolSetState::Compute { .. }, _) => {
                return Err(ApplyToolSetError::Invalid(
                    "a switch review cannot save an operator set".into(),
                ));
            }
            (ExpectedToolSetState::Builtin { .. }, _) => {
                return Err(ApplyToolSetError::Invalid(
                    "built-in review state cannot save an operator set".into(),
                ));
            }
        }
    }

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
            .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
            (1_i64, enabled_on_create, "create")
        }
        Some((_, _, true, _, _)) => {
            return Err(ApplyToolSetError::Invalid(format!(
                "tool set '{name}' is retired and its name cannot be reused"
            )));
        }
        Some((current_version, enabled, false, updated_by, Some(current_tools)))
            if expected.is_none() && current_tools == tools =>
        {
            tx.commit()
                .await
                .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
            return Ok(ToolSetHead {
                tenant_id: tenant.to_string(),
                name: name.to_string(),
                current_version,
                enabled,
                retired: false,
                updated_by,
            });
        }
        Some((_, _, false, _, Some(current_tools)))
            if expected.is_some()
                && canonical_tools(&current_tools).ok() == canonical_tools(tools).ok() =>
        {
            return Err(ApplyToolSetError::Invalid(
                "the proposed tool list matches the current version".into(),
            ));
        }
        Some((_, _, false, _, None)) => {
            return Err(ApplyToolSetError::Storage(
                munarium_core::KernelError::Storage(
                    "MCP tool set is missing its current version".into(),
                ),
            ));
        }
        Some((current_version, enabled, false, _, Some(_))) => {
            let next_version = current_version
                .checked_add(1)
                .ok_or_else(|| ApplyToolSetError::Invalid("tool set version overflow".into()))?;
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
            .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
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
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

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
    .await
    .map_err(ApplyToolSetError::Storage)?;

    tx.commit()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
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
    set_operator_enabled_pg(pool, tenant, name, enabled, actor_uid, decision_id, None)
        .await
        .map_err(ApplyToolSetError::into_kernel)
}

async fn set_operator_enabled_pg(
    pool: &sqlx::PgPool,
    tenant: &str,
    name: &str,
    enabled: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
    expected: Option<&ExpectedToolSetState>,
) -> Result<ToolSetHead, ApplyToolSetError> {
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(ApplyToolSetError::Invalid(
            "tenant and actor_uid are required".into(),
        ));
    }
    if is_reserved_mcp_set_name(name) {
        return Err(ApplyToolSetError::Invalid(format!(
            "use set_builtin_enabled for built-in set '{name}'"
        )));
    }
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
    lock_set(&mut tx, tenant, name)
        .await
        .map_err(ApplyToolSetError::Storage)?;

    let existing: Option<(i64, bool, bool)> = sqlx::query_as(
        "SELECT current_version, enabled, retired
           FROM mcp_tool_sets
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

    let (version, cur_enabled, retired) = match existing {
        Some(row) => row,
        None if expected.is_some() => {
            return Err(ApplyToolSetError::Stale(format!(
                "tool set '{name}' no longer exists"
            )));
        }
        None => {
            return Err(ApplyToolSetError::NotFound(name.to_string()));
        }
    };
    if let Some(expected) = expected {
        match expected {
            ExpectedToolSetState::Operator {
                version: exp_ver,
                enabled: exp_en,
                retired: false,
            } if !retired && version == *exp_ver && cur_enabled == *exp_en => {}
            ExpectedToolSetState::Operator { .. } => {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{name}' changed since review"
                )));
            }
            _ => {
                return Err(ApplyToolSetError::Invalid(
                    "enable or disable requires a non-retired operator set".into(),
                ));
            }
        }
        if cur_enabled == enabled {
            return Err(ApplyToolSetError::Invalid(format!(
                "tool set '{name}' is already in the requested state"
            )));
        }
    }
    if retired {
        return Err(ApplyToolSetError::Invalid(format!(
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
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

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
    .await
    .map_err(ApplyToolSetError::Storage)?;

    tx.commit()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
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
    retire_operator_set_pg(pool, tenant, name, actor_uid, decision_id, None)
        .await
        .map_err(ApplyToolSetError::into_kernel)
}

async fn retire_operator_set_pg(
    pool: &sqlx::PgPool,
    tenant: &str,
    name: &str,
    actor_uid: &str,
    decision_id: Option<&str>,
    expected: Option<&ExpectedToolSetState>,
) -> Result<ToolSetHead, ApplyToolSetError> {
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(ApplyToolSetError::Invalid(
            "tenant and actor_uid are required".into(),
        ));
    }
    if is_reserved_mcp_set_name(name) {
        return Err(ApplyToolSetError::Invalid(format!(
            "built-in tool set '{name}' cannot be retired"
        )));
    }
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
    lock_set(&mut tx, tenant, name)
        .await
        .map_err(ApplyToolSetError::Storage)?;

    let existing: Option<(i64, bool, bool)> = sqlx::query_as(
        "SELECT current_version, enabled, retired
           FROM mcp_tool_sets
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

    let (version, cur_enabled, retired) = match existing {
        Some(row) => row,
        None if expected.is_some() => {
            return Err(ApplyToolSetError::Stale(format!(
                "tool set '{name}' no longer exists"
            )));
        }
        None => {
            return Err(ApplyToolSetError::NotFound(name.to_string()));
        }
    };
    if let Some(expected) = expected {
        match expected {
            ExpectedToolSetState::Operator {
                version: exp_ver,
                enabled: exp_en,
                retired: false,
            } if !retired && version == *exp_ver && cur_enabled == *exp_en => {}
            ExpectedToolSetState::Operator { .. } => {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{name}' changed since review"
                )));
            }
            _ => {
                return Err(ApplyToolSetError::Invalid(
                    "retire requires a non-retired operator set".into(),
                ));
            }
        }
    }
    if retired {
        return Err(ApplyToolSetError::Invalid(format!(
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
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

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
    .await
    .map_err(ApplyToolSetError::Storage)?;

    tx.commit()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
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
/// `research`, `audit` and `operator`). Records an audited action row in the same transaction.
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
    set_builtin_enabled_pg(pool, tenant, name, enabled, actor_uid, decision_id, None)
        .await
        .map_err(ApplyToolSetError::into_kernel)
}

// The tenant switch shares the audited setting store, never the set
// resolver. Its reserved key cannot be assigned to an operator set.
pub(crate) fn is_valid_setting_name(name: &str) -> bool {
    #[cfg(feature = "code-mode")]
    if name == crate::mcp_compute_switch::KEY {
        return true;
    }
    is_valid_mcp_set_name(name)
}

fn setting_version(name: &str) -> Option<i64> {
    #[cfg(feature = "code-mode")]
    if name == crate::mcp_compute_switch::KEY {
        return Some(1);
    }
    builtin(name).map(|set| set.version)
}

async fn set_builtin_enabled_pg(
    pool: &sqlx::PgPool,
    tenant: &str,
    name: &str,
    enabled: bool,
    actor_uid: &str,
    decision_id: Option<&str>,
    expected: Option<&ExpectedToolSetState>,
) -> Result<bool, ApplyToolSetError> {
    if tenant.trim().is_empty() || actor_uid.trim().is_empty() {
        return Err(ApplyToolSetError::Invalid(
            "tenant and actor_uid are required".into(),
        ));
    }
    #[cfg(feature = "code-mode")]
    if name == crate::mcp_compute_switch::KEY && (expected.is_none() || decision_id.is_none()) {
        return Err(ApplyToolSetError::Invalid(
            "review the compute switch change first".into(),
        ));
    }
    let version = setting_version(name).ok_or_else(|| {
        ApplyToolSetError::Invalid(format!(
            "built-in tool set '{name}' is not available in this Server version"
        ))
    })?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
    lock_set(&mut tx, tenant, name)
        .await
        .map_err(ApplyToolSetError::Storage)?;

    if let Some(expected) = expected {
        let ExpectedToolSetState::Builtin {
            enabled: exp_enabled,
        } = expected
        else {
            return Err(ApplyToolSetError::Invalid(
                "built-in enablement requires a built-in review state".into(),
            ));
        };
        let cur_enabled: bool = sqlx::query_scalar(
            "SELECT enabled FROM mcp_builtin_tool_set_states
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(tenant)
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?
        .unwrap_or_else(|| builtin_default_enabled(name));
        if cur_enabled != *exp_enabled {
            return Err(ApplyToolSetError::Stale(
                "built-in set enablement changed since review".into(),
            ));
        }
        if cur_enabled == enabled {
            return Err(ApplyToolSetError::Invalid(
                "the built-in set is already in the requested state".into(),
            ));
        }
    }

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
    .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;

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
    .await
    .map_err(ApplyToolSetError::Storage)?;

    tx.commit()
        .await
        .map_err(|e| ApplyToolSetError::Storage(storage_err(e)))?;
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
    let mut set = resolve_membership(state, tenant, name, is_named_route).await?;
    set.policy = crate::mcp_set_policy::effective(state, is_named_route).await?;
    Ok(set)
}

async fn resolve_membership(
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
    #[cfg(test)]
    if state.pg_pool().is_none() {
        if let Some(backend) = state.mcp.tool_sets_test_backend.get() {
            return resolve_from_test_backend(backend, tenant, name);
        }
    }
    let Some(pool) = state.pg_pool() else {
        return resolve_configured(settings, tenant, name, is_named_route)
            .map_err(ResolveError::Unavailable);
    };
    if let Some(set) = builtin(name) {
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT enabled
               FROM mcp_builtin_tool_set_states
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(tenant)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(|e| ResolveError::Storage(storage_err(e)))?;
        return enabled
            .unwrap_or_else(|| builtin_default_enabled(name))
            .then_some(set)
            .ok_or(ResolveError::Unavailable(UnavailableReason::Disabled));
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
        policy: None,
        tools,
    })
}

// ---------------------------------------------------------------------------
// Console read snapshots and conditional reviewed writes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperatorToolSetRecord {
    pub name: String,
    pub current_version: i64,
    pub enabled: bool,
    pub retired: bool,
    pub updated_by: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TenantToolSetsSnapshot {
    pub research_enabled: bool,
    pub audit_enabled: bool,
    pub operator_enabled: bool,
    #[cfg(feature = "code-mode")]
    pub evidence_enabled: bool,
    pub operator_sets: Vec<OperatorToolSetRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ToolSetHistory {
    pub versions: Vec<ToolSetVersionRow>,
    pub actions: Vec<ToolSetActionRow>,
}

#[allow(dead_code)]
pub(crate) const HISTORY_LIMIT: i64 = 50;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ExpectedToolSetState {
    Absent,
    Operator {
        version: i64,
        enabled: bool,
        retired: bool,
    },
    Builtin {
        enabled: bool,
    },
    #[cfg(feature = "code-mode")]
    Compute {
        enabled: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReviewedToolSetAction {
    Create,
    Edit,
    Enable,
    Disable,
    Retire,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReviewedToolSetChange {
    pub action: ReviewedToolSetAction,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    pub expected: ExpectedToolSetState,
}

#[derive(Debug)]
pub(crate) enum ApplyToolSetError {
    ReadOnlyFile,
    Disabled,
    StoreUnavailable(String),
    NotFound(String),
    Invalid(String),
    Stale(String),
    Storage(munarium_core::KernelError),
}

impl ApplyToolSetError {
    fn into_kernel(self) -> munarium_core::KernelError {
        match self {
            Self::ReadOnlyFile => munarium_core::KernelError::InvalidInput(
                "MCP tool sets are managed by MUNARIUM_MCP_TOOL_SETS_FILE; database writes are read-only"
                    .into(),
            ),
            Self::Disabled => {
                munarium_core::KernelError::InvalidInput("MCP tool sets are disabled".into())
            }
            Self::StoreUnavailable(msg) => munarium_core::KernelError::Storage(msg),
            Self::NotFound(id) => munarium_core::KernelError::NotFound {
                kind: "mcp_tool_set",
                id,
            },
            Self::Invalid(msg) | Self::Stale(msg) => munarium_core::KernelError::InvalidInput(msg),
            Self::Storage(err) => err,
        }
    }
}

pub(crate) fn has_console_store(state: &crate::state::AppState) -> bool {
    #[cfg(test)]
    if state.mcp.tool_sets_test_backend.get().is_some() {
        return true;
    }
    state.pg_pool().is_some()
}

fn canonical_tools(tools: &[String]) -> Result<Vec<String>, String> {
    validate_tools(tools)?;
    let ordered = resolve_tool_list(tools).map_err(|_| "invalid tool list".to_string())?;
    Ok(ordered.into_iter().map(str::to_owned).collect())
}

/// Load current versions only for one tenant's main Tool sets page.
pub(crate) async fn load_tenant_snapshot(
    state: &crate::state::AppState,
    tenant: &str,
) -> munarium_core::Result<TenantToolSetsSnapshot> {
    #[cfg(test)]
    if state.pg_pool().is_none() {
        if let Some(backend) = state.mcp.tool_sets_test_backend.get() {
            let data = backend
                .inner
                .lock()
                .map_err(|_| munarium_core::KernelError::Storage("test backend lock".into()))?;
            if data.fail_snapshot {
                return Err(munarium_core::KernelError::Storage(
                    "tenant tool set inventory unavailable".into(),
                ));
            }
            let enabled = |name: &str| {
                data.builtin_enabled
                    .get(&(tenant.into(), name.into()))
                    .copied()
                    .unwrap_or_else(|| builtin_default_enabled(name))
            };
            let research_enabled = enabled(DEFAULT_MCP_SET);
            let audit_enabled = enabled(AUDIT);
            let mut operator_sets = Vec::new();
            for ((row_tenant, name), set) in &data.sets {
                if row_tenant != tenant {
                    continue;
                }
                let tools = set
                    .versions
                    .iter()
                    .find(|v| v.version == set.current_version)
                    .map(|v| v.tools.clone())
                    .unwrap_or_default();
                operator_sets.push(OperatorToolSetRecord {
                    name: name.clone(),
                    current_version: set.current_version,
                    enabled: set.enabled,
                    retired: set.retired,
                    updated_by: set.updated_by.clone(),
                    tools,
                });
            }
            return Ok(TenantToolSetsSnapshot {
                research_enabled,
                audit_enabled,
                operator_enabled: enabled(OPERATOR),
                #[cfg(feature = "code-mode")]
                evidence_enabled: enabled(EVIDENCE),
                operator_sets,
            });
        }
    }

    let pool = state.pg_pool().ok_or_else(|| {
        munarium_core::KernelError::Storage(
            "MCP tool sets store requires PostgreSQL (MUNARIUM_STORE=postgres)".into(),
        )
    })?;
    let states: Vec<(String, bool)> =
        sqlx::query_as("SELECT name,enabled FROM mcp_builtin_tool_set_states WHERE tenant_id=$1")
            .bind(tenant)
            .fetch_all(pool)
            .await
            .map_err(storage_err)?;
    let enabled = |name: &str| {
        states
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(|| builtin_default_enabled(name), |(_, on)| *on)
    };
    let research_enabled = enabled(DEFAULT_MCP_SET);
    let audit_enabled = enabled(AUDIT);

    type CurrentRow = (String, i64, bool, bool, String, Vec<String>);
    let rows: Vec<CurrentRow> = sqlx::query_as(
        "SELECT s.name, s.current_version, s.enabled, s.retired, s.updated_by, v.tools
           FROM mcp_tool_sets s
           JOIN mcp_tool_set_versions v
             ON v.tenant_id = s.tenant_id
            AND v.name = s.name
            AND v.version = s.current_version
          WHERE s.tenant_id = $1
          ORDER BY s.name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;

    let operator_sets = rows
        .into_iter()
        .map(
            |(name, current_version, enabled, retired, updated_by, tools)| OperatorToolSetRecord {
                name,
                current_version,
                enabled,
                retired,
                updated_by,
                tools,
            },
        )
        .collect();

    Ok(TenantToolSetsSnapshot {
        research_enabled,
        audit_enabled,
        operator_enabled: enabled(OPERATOR),
        #[cfg(feature = "code-mode")]
        evidence_enabled: enabled(EVIDENCE),
        operator_sets,
    })
}

/// Bounded immutable version and action history read for one selected set.
#[allow(dead_code)]
pub(crate) async fn load_set_history(
    state: &crate::state::AppState,
    tenant: &str,
    name: &str,
    limit: i64,
) -> munarium_core::Result<ToolSetHistory> {
    let limit = limit.clamp(1, HISTORY_LIMIT);
    #[cfg(test)]
    if state.pg_pool().is_none() {
        if let Some(backend) = state.mcp.tool_sets_test_backend.get() {
            let data = backend
                .inner
                .lock()
                .map_err(|_| munarium_core::KernelError::Storage("test backend lock".into()))?;
            let max = limit as usize;
            if setting_version(name).is_some() {
                let actions = data
                    .builtin_actions
                    .get(&(tenant.into(), name.into()))
                    .map(|rows| rows.iter().take(max).cloned().collect())
                    .unwrap_or_default();
                return Ok(ToolSetHistory {
                    versions: Vec::new(),
                    actions,
                });
            }
            let Some(set) = data.sets.get(&(tenant.to_string(), name.to_string())) else {
                return Ok(ToolSetHistory {
                    versions: Vec::new(),
                    actions: Vec::new(),
                });
            };
            let versions = set.versions.iter().rev().take(max).cloned().collect();
            let actions = set.actions.iter().take(max).cloned().collect();
            return Ok(ToolSetHistory { versions, actions });
        }
    }

    let pool = state.pg_pool().ok_or_else(|| {
        munarium_core::KernelError::Storage(
            "MCP tool sets store requires PostgreSQL (MUNARIUM_STORE=postgres)".into(),
        )
    })?;
    type VerRow = (i64, Vec<String>, String);
    let versions: Vec<VerRow> = sqlx::query_as(
        "SELECT version, tools, created_by
           FROM mcp_tool_set_versions
          WHERE tenant_id = $1 AND name = $2
          ORDER BY version DESC
          LIMIT $3",
    )
    .bind(tenant)
    .bind(name)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;

    type ActRow = (String, String, i64, bool, String, Option<String>);
    let actions: Vec<ActRow> = sqlx::query_as(
        "SELECT action_id, action, set_version, enabled, actor_uid, decision_id
           FROM mcp_tool_set_actions
          WHERE tenant_id = $1 AND name = $2
          ORDER BY recorded_at DESC, action_id DESC
          LIMIT $3",
    )
    .bind(tenant)
    .bind(name)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;

    Ok(ToolSetHistory {
        versions: versions
            .into_iter()
            .map(|(version, tools, created_by)| ToolSetVersionRow {
                tenant_id: tenant.to_string(),
                name: name.to_string(),
                version,
                tools,
                created_by,
            })
            .collect(),
        actions: actions
            .into_iter()
            .map(
                |(action_id, action, set_version, enabled, actor_uid, decision_id)| {
                    ToolSetActionRow {
                        action_id,
                        tenant_id: tenant.to_string(),
                        name: name.to_string(),
                        action,
                        set_version,
                        enabled,
                        actor_uid,
                        decision_id,
                    }
                },
            )
            .collect(),
    })
}

pub(crate) async fn apply_reviewed_change(
    state: &crate::state::AppState,
    tenant: &str,
    change: &ReviewedToolSetChange,
    actor_uid: &str,
    decision_id: &str,
) -> Result<ToolSetHead, ApplyToolSetError> {
    if state.mcp.settings.tool_sets_file.is_some() {
        return Err(ApplyToolSetError::ReadOnlyFile);
    }
    if !state.mcp.settings.enabled || !state.mcp.settings.tool_sets_enabled {
        return Err(ApplyToolSetError::Disabled);
    }
    if decision_id.trim().is_empty() {
        return Err(ApplyToolSetError::Invalid(
            "a decision ID is required".into(),
        ));
    }
    // Only a reviewed switch change may write the reserved storage row.
    #[cfg(feature = "code-mode")]
    let compute_change;
    #[cfg(feature = "code-mode")]
    let change = if change.name == crate::mcp_compute_switch::KEY {
        let ExpectedToolSetState::Compute { enabled } = change.expected else {
            return Err(ApplyToolSetError::Invalid(
                "review the compute switch first".into(),
            ));
        };
        if !change.tools.is_empty()
            || !matches!(
                change.action,
                ReviewedToolSetAction::Enable | ReviewedToolSetAction::Disable
            )
        {
            return Err(ApplyToolSetError::Invalid(
                "expected a switch change".into(),
            ));
        }
        compute_change = ReviewedToolSetChange {
            expected: ExpectedToolSetState::Builtin { enabled },
            ..change.clone()
        };
        &compute_change
    } else {
        change
    };
    if !is_valid_setting_name(&change.name) {
        return Err(ApplyToolSetError::Invalid(format!(
            "invalid tool set name '{}'",
            change.name
        )));
    }

    #[cfg(test)]
    if state.pg_pool().is_none() {
        if let Some(backend) = state.mcp.tool_sets_test_backend.get() {
            return apply_reviewed_change_test(backend, tenant, change, actor_uid, decision_id);
        }
    }

    let pool = state.pg_pool().ok_or_else(|| {
        ApplyToolSetError::StoreUnavailable(
            "MCP tool sets store requires PostgreSQL (MUNARIUM_STORE=postgres)".into(),
        )
    })?;
    apply_reviewed_change_pg(pool, tenant, change, actor_uid, decision_id).await
}

async fn apply_reviewed_change_pg(
    pool: &sqlx::PgPool,
    tenant: &str,
    change: &ReviewedToolSetChange,
    actor_uid: &str,
    decision_id: &str,
) -> Result<ToolSetHead, ApplyToolSetError> {
    match change.action {
        ReviewedToolSetAction::Create | ReviewedToolSetAction::Edit => {
            let tools = canonical_tools(&change.tools).map_err(ApplyToolSetError::Invalid)?;
            save_operator_set_pg(
                pool,
                tenant,
                &change.name,
                &tools,
                false,
                actor_uid,
                Some(decision_id),
                Some(&change.expected),
            )
            .await
        }
        ReviewedToolSetAction::Enable | ReviewedToolSetAction::Disable => {
            let target_enabled = change.action == ReviewedToolSetAction::Enable;
            if let Some(version) = setting_version(&change.name) {
                let enabled = set_builtin_enabled_pg(
                    pool,
                    tenant,
                    &change.name,
                    target_enabled,
                    actor_uid,
                    Some(decision_id),
                    Some(&change.expected),
                )
                .await?;
                Ok(ToolSetHead {
                    tenant_id: tenant.to_string(),
                    name: change.name.clone(),
                    current_version: version,
                    enabled,
                    retired: false,
                    updated_by: actor_uid.to_string(),
                })
            } else {
                set_operator_enabled_pg(
                    pool,
                    tenant,
                    &change.name,
                    target_enabled,
                    actor_uid,
                    Some(decision_id),
                    Some(&change.expected),
                )
                .await
            }
        }
        ReviewedToolSetAction::Retire => {
            retire_operator_set_pg(
                pool,
                tenant,
                &change.name,
                actor_uid,
                Some(decision_id),
                Some(&change.expected),
            )
            .await
        }
    }
}

#[cfg(test)]
fn resolve_from_test_backend(
    backend: &TestToolSetBackend,
    tenant: &str,
    name: &str,
) -> Result<ResolvedToolSet, ResolveError> {
    let data = backend
        .inner
        .lock()
        .map_err(|_| ResolveError::Storage(munarium_core::KernelError::Storage("lock".into())))?;
    if data.fail_resolve {
        return Err(ResolveError::Storage(munarium_core::KernelError::Storage(
            "tool set store unavailable".into(),
        )));
    }
    if let Some(set) = builtin(name) {
        let enabled = data
            .builtin_enabled
            .get(&(tenant.into(), name.into()))
            .copied()
            .unwrap_or_else(|| builtin_default_enabled(name));
        return if enabled {
            Ok(set)
        } else {
            Err(ResolveError::Unavailable(UnavailableReason::Disabled))
        };
    }
    let Some(set) = data.sets.get(&(tenant.to_string(), name.to_string())) else {
        return Err(ResolveError::Unavailable(UnavailableReason::Unknown));
    };
    if set.retired {
        return Err(ResolveError::Unavailable(UnavailableReason::Retired));
    }
    if !set.enabled {
        return Err(ResolveError::Unavailable(UnavailableReason::Disabled));
    }
    let raw_tools = set
        .versions
        .iter()
        .find(|v| v.version == set.current_version)
        .map(|v| v.tools.as_slice())
        .unwrap_or(&[]);
    let tools = resolve_tool_list(raw_tools).map_err(ResolveError::Unavailable)?;
    Ok(ResolvedToolSet {
        name: name.to_string(),
        version: set.current_version,
        source: ToolSetSource::Console,
        policy: None,
        tools,
    })
}

#[cfg(test)]
fn apply_reviewed_change_test(
    backend: &TestToolSetBackend,
    tenant: &str,
    change: &ReviewedToolSetChange,
    actor_uid: &str,
    decision_id: &str,
) -> Result<ToolSetHead, ApplyToolSetError> {
    let mut data = backend.inner.lock().map_err(|_| {
        ApplyToolSetError::Storage(munarium_core::KernelError::Storage("lock".into()))
    })?;
    let action_row = |action: &str, version: i64, enabled: bool| ToolSetActionRow {
        action_id: format!("mtsa-{}", uuid::Uuid::now_v7().simple()),
        tenant_id: tenant.to_string(),
        name: change.name.clone(),
        action: action.to_string(),
        set_version: version,
        enabled,
        actor_uid: actor_uid.to_string(),
        decision_id: Some(decision_id.to_string()),
    };
    let key = (tenant.to_string(), change.name.clone());

    match change.action {
        ReviewedToolSetAction::Create => {
            if is_reserved_mcp_set_name(&change.name) {
                return Err(ApplyToolSetError::Invalid(format!(
                    "tool set name '{}' is reserved for built-in sets",
                    change.name
                )));
            }
            if change.expected != ExpectedToolSetState::Absent {
                return Err(ApplyToolSetError::Invalid(
                    "create requires an absent set state".into(),
                ));
            }
            let tools = canonical_tools(&change.tools).map_err(ApplyToolSetError::Invalid)?;
            if data.sets.contains_key(&key) {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{}' already exists; review again",
                    change.name
                )));
            }
            data.sets.insert(
                key,
                TestOperatorSet {
                    current_version: 1,
                    enabled: false,
                    retired: false,
                    updated_by: actor_uid.to_string(),
                    versions: vec![ToolSetVersionRow {
                        tenant_id: tenant.to_string(),
                        name: change.name.clone(),
                        version: 1,
                        tools,
                        created_by: actor_uid.to_string(),
                    }],
                    actions: vec![action_row("create", 1, false)],
                },
            );
            Ok(ToolSetHead {
                tenant_id: tenant.to_string(),
                name: change.name.clone(),
                current_version: 1,
                enabled: false,
                retired: false,
                updated_by: actor_uid.to_string(),
            })
        }
        ReviewedToolSetAction::Edit => {
            if is_reserved_mcp_set_name(&change.name) {
                return Err(ApplyToolSetError::Invalid(format!(
                    "built-in tool set '{}' cannot be edited",
                    change.name
                )));
            }
            let ExpectedToolSetState::Operator {
                version: expected_version,
                enabled: expected_enabled,
                retired: false,
            } = change.expected
            else {
                return Err(ApplyToolSetError::Invalid(
                    "edit requires a non-retired operator set".into(),
                ));
            };
            let tools = canonical_tools(&change.tools).map_err(ApplyToolSetError::Invalid)?;
            let Some(set) = data.sets.get_mut(&key) else {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{}' no longer exists",
                    change.name
                )));
            };
            if set.retired
                || set.current_version != expected_version
                || set.enabled != expected_enabled
            {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{}' changed since review",
                    change.name
                )));
            }
            let cur_canonical = set
                .versions
                .iter()
                .find(|v| v.version == set.current_version)
                .and_then(|v| canonical_tools(&v.tools).ok())
                .unwrap_or_default();
            if cur_canonical == tools {
                return Err(ApplyToolSetError::Invalid(
                    "the proposed tool list matches the current version".into(),
                ));
            }
            let next_version = set
                .current_version
                .checked_add(1)
                .ok_or_else(|| ApplyToolSetError::Invalid("tool set version overflow".into()))?;
            set.current_version = next_version;
            set.updated_by = actor_uid.to_string();
            set.versions.push(ToolSetVersionRow {
                tenant_id: tenant.to_string(),
                name: change.name.clone(),
                version: next_version,
                tools,
                created_by: actor_uid.to_string(),
            });
            let enabled = set.enabled;
            set.actions
                .insert(0, action_row("update", next_version, enabled));
            Ok(ToolSetHead {
                tenant_id: tenant.to_string(),
                name: change.name.clone(),
                current_version: next_version,
                enabled,
                retired: false,
                updated_by: actor_uid.to_string(),
            })
        }
        ReviewedToolSetAction::Enable | ReviewedToolSetAction::Disable => {
            let target_enabled = change.action == ReviewedToolSetAction::Enable;
            let action_name = if target_enabled { "enable" } else { "disable" };
            if let Some(version) = setting_version(&change.name) {
                let ExpectedToolSetState::Builtin {
                    enabled: expected_enabled,
                } = change.expected
                else {
                    return Err(ApplyToolSetError::Invalid(
                        "built-in enablement requires a built-in review state".into(),
                    ));
                };
                let key = (tenant.to_string(), change.name.clone());
                let cur_enabled = data
                    .builtin_enabled
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| builtin_default_enabled(&change.name));
                if cur_enabled != expected_enabled {
                    return Err(ApplyToolSetError::Stale(
                        "built-in set enablement changed since review".into(),
                    ));
                }
                if cur_enabled == target_enabled {
                    return Err(ApplyToolSetError::Invalid(
                        "the built-in set is already in the requested state".into(),
                    ));
                }
                data.builtin_enabled.insert(key.clone(), target_enabled);
                data.builtin_actions
                    .entry(key)
                    .or_default()
                    .insert(0, action_row(action_name, version, target_enabled));
                Ok(ToolSetHead {
                    tenant_id: tenant.to_string(),
                    name: change.name.clone(),
                    current_version: version,
                    enabled: target_enabled,
                    retired: false,
                    updated_by: actor_uid.to_string(),
                })
            } else {
                if is_reserved_mcp_set_name(&change.name) {
                    return Err(ApplyToolSetError::Invalid(format!(
                        "built-in tool set '{}' is not available in this Server version",
                        change.name
                    )));
                }
                let ExpectedToolSetState::Operator {
                    version: expected_version,
                    enabled: expected_enabled,
                    retired: false,
                } = change.expected
                else {
                    return Err(ApplyToolSetError::Invalid(
                        "enable or disable requires a non-retired operator set".into(),
                    ));
                };
                let Some(set) = data.sets.get_mut(&key) else {
                    return Err(ApplyToolSetError::Stale(format!(
                        "tool set '{}' no longer exists",
                        change.name
                    )));
                };
                if set.retired
                    || set.current_version != expected_version
                    || set.enabled != expected_enabled
                {
                    return Err(ApplyToolSetError::Stale(format!(
                        "tool set '{}' changed since review",
                        change.name
                    )));
                }
                if set.enabled == target_enabled {
                    return Err(ApplyToolSetError::Invalid(format!(
                        "tool set '{}' is already in the requested state",
                        change.name
                    )));
                }
                set.enabled = target_enabled;
                set.updated_by = actor_uid.to_string();
                let ver = set.current_version;
                set.actions
                    .insert(0, action_row(action_name, ver, target_enabled));
                Ok(ToolSetHead {
                    tenant_id: tenant.to_string(),
                    name: change.name.clone(),
                    current_version: ver,
                    enabled: target_enabled,
                    retired: false,
                    updated_by: actor_uid.to_string(),
                })
            }
        }
        ReviewedToolSetAction::Retire => {
            if is_reserved_mcp_set_name(&change.name) {
                return Err(ApplyToolSetError::Invalid(format!(
                    "built-in tool set '{}' cannot be retired",
                    change.name
                )));
            }
            let ExpectedToolSetState::Operator {
                version: expected_version,
                enabled: expected_enabled,
                retired: false,
            } = change.expected
            else {
                return Err(ApplyToolSetError::Invalid(
                    "retire requires a non-retired operator set".into(),
                ));
            };
            let Some(set) = data.sets.get_mut(&key) else {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{}' no longer exists",
                    change.name
                )));
            };
            if set.retired
                || set.current_version != expected_version
                || set.enabled != expected_enabled
            {
                return Err(ApplyToolSetError::Stale(format!(
                    "tool set '{}' changed since review",
                    change.name
                )));
            }
            set.enabled = false;
            set.retired = true;
            set.updated_by = actor_uid.to_string();
            let ver = set.current_version;
            set.actions.insert(0, action_row("retire", ver, false));
            Ok(ToolSetHead {
                tenant_id: tenant.to_string(),
                name: change.name.clone(),
                current_version: ver,
                enabled: false,
                retired: true,
                updated_by: actor_uid.to_string(),
            })
        }
    }
}
