// SPDX-License-Identifier: Apache-2.0
//! Optional collection and lineage visibility for the duration of a single MCP
//! tool call. Native calls outside that scope keep their normal authority.

use crate::mcp_tool_sets::{ResolveError, ResolvedToolSet, UnavailableReason};
use munarium_access::DEFAULT_MCP_SET;
use munarium_core::storage::StorageBackend;
use munarium_runbooks::RunbookDoc;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Read first, so that each version can require exactly its own members.
#[derive(Deserialize)]
struct Version {
    version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version1 {
    #[serde(rename = "version")]
    _version: u32,
    collections: Vec<Box<RawValue>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version2 {
    #[serde(rename = "version")]
    _version: u32,
    collections: Vec<Box<RawValue>>,
    lineages: Vec<Box<RawValue>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectionRule {
    tenant: String,
    collection: String,
    sets: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LineageRule {
    tenant: String,
    lineage: String,
    sets: Box<RawValue>,
}

/// One kind of rule. Both kinds are checked by the same code.
trait Rule: DeserializeOwned {
    const LIST: &'static str;
    const SUBJECT: &'static str;
    /// Tenant, subject and sets.
    fn parts(self) -> (String, String, Box<RawValue>);
}

impl Rule for CollectionRule {
    const LIST: &'static str = "collections";
    const SUBJECT: &'static str = "collection";
    fn parts(self) -> (String, String, Box<RawValue>) {
        (self.tenant, self.collection, self.sets)
    }
}

impl Rule for LineageRule {
    const LIST: &'static str = "lineages";
    const SUBJECT: &'static str = "lineage";
    fn parts(self) -> (String, String, Box<RawValue>) {
        (self.tenant, self.lineage, self.sets)
    }
}

/// Sets by tenant, then by the collection or lineage that they may read.
type Rules = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub digest: String,
    tenants: Rules,
    /// None for a version 1 file, which says nothing about lineages.
    lineages: Option<Rules>,
}

fn parse_rules<R: Rule>(rows: &[Box<RawValue>]) -> Result<Rules, String> {
    let (list, subject) = (R::LIST, R::SUBJECT);
    let mut rules = Rules::new();
    for (i, raw) in rows.iter().enumerate() {
        // Decode each original object strictly (including duplicate keys).
        // On error, recover its labels for diagnostics only.
        let (tenant, id, sets) = serde_json::from_str::<R>(raw.get())
            .map_err(|error| {
                let v: serde_json::Value = serde_json::from_str(raw.get()).unwrap_or_default();
                format!(
                    "{list}[{i}] tenant '{}' {subject} '{}': {error}",
                    v["tenant"].as_str().unwrap_or("?"),
                    v[subject].as_str().unwrap_or("?")
                )
            })?
            .parts();
        let at = format!("{list}[{i}] tenant '{tenant}' {subject} '{id}'");
        for (key, value) in [("tenant", &tenant), (subject, &id)] {
            if value.is_empty() || value.trim() != value {
                return Err(format!(
                    "{at}: {key} must be nonempty without surrounding whitespace"
                ));
            }
        }
        let mut names = BTreeSet::new();
        let sets = serde_json::from_str::<Vec<String>>(sets.get())
            .map_err(|error| format!("{at}: sets: {error}"))?;
        for name in sets {
            if !munarium_access::is_valid_mcp_set_name(&name) || !names.insert(name.clone()) {
                return Err(format!(
                    "{at}: invalid or duplicate member of sets '{name}'"
                ));
            }
        }
        if rules.entry(tenant).or_default().insert(id, names).is_some() {
            return Err(format!("{at}: duplicate {subject} rule"));
        }
    }
    Ok(rules)
}

impl Policy {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let error = |e: serde_json::Error| e.to_string();
        let Version { version } = serde_json::from_slice(bytes).map_err(error)?;
        let (collections, lineages) = match version {
            1 => {
                let doc: Version1 = serde_json::from_slice(bytes).map_err(|e| {
                    format!("version 1: {e}. Rules for lineages need \"version\": 2")
                })?;
                (doc.collections, None)
            }
            2 => {
                let doc: Version2 = serde_json::from_slice(bytes).map_err(error)?;
                (doc.collections, Some(doc.lineages))
            }
            other => return Err(format!("unsupported version {other}, expected 1 or 2")),
        };
        Ok(Self {
            digest: hex::encode(Sha256::digest(bytes)),
            tenants: parse_rules::<CollectionRule>(&collections)?,
            lineages: lineages
                .map(|rows| parse_rules::<LineageRule>(&rows))
                .transpose()?,
        })
    }

    pub fn allows(&self, tenant: &str, set: &str, id: &str, name: &str) -> bool {
        self.tenants
            .get(tenant)
            .and_then(|rules| rules.get(id).or_else(|| rules.get(name)))
            .map_or(set == DEFAULT_MCP_SET, |names| names.contains(set))
    }

    /// `path` is the memory version that is read after its ancestors, root
    /// first. Reading a branch returns the facts of all of them, so every rule
    /// on the path must name the set. Versions above the first rule have none,
    /// and without a rule only `research` may read.
    fn allows_lineage(&self, tenant: &str, set: &str, path: &[String]) -> bool {
        let Some(lineages) = &self.lineages else {
            return true;
        };
        let rule = |id: &String| lineages.get(tenant).and_then(|rules| rules.get(id));
        let starts_with_rule = path.first().and_then(rule).is_some();
        (starts_with_rule || set == DEFAULT_MCP_SET)
            && path
                .iter()
                .filter_map(rule)
                .all(|names| names.contains(set))
    }

    /// Can no rule hide a lineage of this tenant from the set?
    fn allows_every_lineage(&self, tenant: &str, set: &str) -> bool {
        self.lineages.as_ref().is_none_or(|rules| {
            set == DEFAULT_MCP_SET
                && rules
                    .get(tenant)
                    .into_iter()
                    .flat_map(BTreeMap::values)
                    .all(|names| names.contains(set))
        })
    }
}

/// Research always uses this replica's policy. Named sets also require
/// agreement across the live membership, including replicas without files.
pub(crate) async fn effective(
    state: &crate::state::AppState,
    named: bool,
) -> Result<Option<Arc<Policy>>, ResolveError> {
    let local = &state.mcp.settings.set_policy;
    if !named {
        return Ok(local.clone());
    }
    let live = crate::replica_fleet::live_replicas(state)
        .await
        .map_err(ResolveError::Storage)?;
    let digest = local.as_ref().map(|p| p.digest.as_str());
    if live
        .iter()
        .any(|r| r.mcp_set_policy_sha256.as_deref() != digest)
    {
        return Err(ResolveError::Unavailable(UnavailableReason::PolicyMismatch));
    }
    Ok(local.clone())
}

struct View {
    policy: Arc<Policy>,
    set: String,
    tenant: String,
}

tokio::task_local! {
    static CURRENT: View;
}

pub(crate) async fn scope<F: std::future::Future>(
    set: &ResolvedToolSet,
    tenant: &str,
    future: F,
) -> F::Output {
    let Some(policy) = &set.policy else {
        return future.await;
    };
    CURRENT
        .scope(
            View {
                policy: policy.clone(),
                set: set.name.clone(),
                tenant: tenant.into(),
            },
            future,
        )
        .await
}

pub(crate) fn filter(
    tenant: &str,
    retrieval: munarium_retrieval::Retrieval,
) -> munarium_retrieval::Retrieval {
    if let Ok((policy, set, matching)) =
        CURRENT.try_with(|v| (v.policy.clone(), v.set.clone(), tenant == v.tenant))
    {
        let tenant = tenant.to_owned();
        retrieval.with_collection_filter(move |info| {
            matching && policy.allows(&tenant, &set, &info.id, &info.name)
        })
    } else {
        retrieval
    }
}

/// Audit projections can come from stored SQL rows rather than retrieval.
/// Apply the same view to those rows only during a policy-scoped MCP call.
pub(crate) fn active() -> bool {
    CURRENT.try_with(|_| ()).is_ok()
}

pub(crate) fn allows_stored(tenant: &str, id: &str, name: &str) -> bool {
    CURRENT
        .try_with(|v| v.tenant == tenant && v.policy.allows(tenant, &v.set, id, name))
        .unwrap_or(true)
}

/// True only during a policy-scoped MCP call whose file has lineage rules.
pub(crate) fn lineages_active() -> bool {
    CURRENT
        .try_with(|v| v.policy.lineages.is_some())
        .unwrap_or(false)
}

/// May the current call read this memory version? An unknown version is the
/// store's own `NotFound`, which callers answer exactly like a hidden one.
pub(crate) async fn lineage_visible(
    store: &dyn StorageBackend,
    tenant: &str,
    version_id: &str,
) -> munarium_core::Result<bool> {
    if !lineages_active() {
        return Ok(true);
    }
    let path = store.lineage(version_id).await?;
    Ok(CURRENT
        .try_with(|v| v.tenant == tenant && v.policy.allows_lineage(tenant, &v.set, &path))
        .unwrap_or(true))
}

/// The lineages named in the policy that this set may read, for the console
/// preview. None if the file has no lineage rules.
pub(crate) async fn readable_lineages(
    state: &crate::state::AppState,
    set: &ResolvedToolSet,
    tenant: &str,
) -> Option<munarium_core::Result<Vec<String>>> {
    let rules = set.policy.as_ref()?.lineages.as_ref()?;
    let read = async {
        let store = state.store_for(tenant).await?;
        let mut readable = Vec::new();
        for id in rules.get(tenant).into_iter().flat_map(BTreeMap::keys) {
            match lineage_visible(store.as_ref(), tenant, id).await {
                Ok(true) => readable.push(id.clone()),
                Ok(false) | Err(munarium_core::KernelError::NotFound { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(readable)
    };
    Some(scope(set, tenant, read).await)
}

/// May the current call read the ledger facts behind these recorded turns? A
/// turn records the memory version of each fact layer. Turns from earlier
/// releases do not, and their runbook may have changed since. Such facts are
/// readable only if the rules cannot hide any lineage from this set.
pub(crate) async fn recorded_facts_visible(
    state: &crate::state::AppState,
    tenant: &str,
    session: &str,
    ordinal: Option<i32>,
) -> bool {
    if !lineages_active() {
        return true;
    }
    let (Some(pool), Ok(store)) = (state.pg_pool(), state.store_for(tenant).await) else {
        return false;
    };
    let Ok(versions) = sqlx::query_scalar::<_, Option<String>>(
        "SELECT DISTINCT layer->>'memory_version'
           FROM session_turns
          CROSS JOIN LATERAL jsonb_array_elements(hierarchy->'layers') AS layer
          WHERE tenant_id=$1 AND session_id=$2 AND ($3::int IS NULL OR ordinal=$3)
            AND layer->>'block'='fact_slice'",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .fetch_all(pool)
    .await
    else {
        return false;
    };
    for version in versions {
        let visible = match version {
            Some(version) => lineage_visible(store.as_ref(), tenant, &version)
                .await
                .unwrap_or(false),
            None => CURRENT
                .try_with(|v| v.tenant == tenant && v.policy.allows_every_lineage(tenant, &v.set))
                .unwrap_or(false),
        };
        if !visible {
            return false;
        }
    }
    true
}

/// The memory version that this layer of a research profile reads.
pub(crate) fn fact_version(doc: &RunbookDoc, profile: &str, layer: &str) -> Option<String> {
    let retrieval = doc.spec.retrieval.as_ref()?;
    let profile = retrieval
        .research_profiles
        .iter()
        .find(|p| p.name == profile)?;
    let layer = profile.layers.iter().find(|l| l.name == layer)?;
    crate::evidence_providers::fact_version(&layer.sources).map(String::from)
}

pub(crate) fn cursor_binding() -> Option<String> {
    CURRENT
        .try_with(|v| format!("\n{}\n{}", v.set, v.policy.digest))
        .ok()
}

/// Stored turns can contain text derived from several collections. Removing
/// individual names from a stored answer would not remove that text.
pub(crate) async fn session_visible(
    state: &crate::state::AppState,
    access: &munarium_access::AccessCtx,
    id: &str,
    runbook: &str,
) -> bool {
    if !active() {
        return true;
    }
    let Ok((doc, _)) =
        crate::runbooks_api::load_runbook_with_status(state, &access.tenant_id, runbook, true)
            .await
    else {
        return false;
    };
    let Ok(retrieval) = state.retrieval_for(&access.tenant_id) else {
        return false;
    };
    let mut names = Vec::new();
    for spec in doc.spec.effective_collections() {
        if let Ok(info) = retrieval.collection_by_name(&spec.name).await {
            if info.status == "active" && access.permits(info.access_level, &info.compartments) {
                names.push(info.name);
            }
        }
    }
    let Some(pool) = state.pg_pool() else {
        return false;
    };
    if !recorded_facts_visible(state, &access.tenant_id, id, None).await {
        return false;
    }
    !names.is_empty()
        && sqlx::query_scalar::<_, bool>(
            "SELECT NOT EXISTS (
            SELECT 1 FROM session_turns
             WHERE tenant_id=$1 AND session_id=$2
               AND (NOT (collections_searched <@ $3::text[])
                    OR EXISTS (SELECT 1 FROM jsonb_array_elements(skipped) AS item
                               WHERE (item->>'collection' = ANY($3)) IS NOT TRUE)))",
        )
        .bind(&access.tenant_id)
        .bind(id)
        .bind(names)
        .fetch_one(pool)
        .await
        .unwrap_or(false)
}
