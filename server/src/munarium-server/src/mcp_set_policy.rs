// SPDX-License-Identifier: Apache-2.0
//! Optional collection visibility for the duration of a single MCP tool call.
//! Native calls outside that scope keep their normal authority.

use crate::mcp_tool_sets::{ResolveError, ResolvedToolSet, UnavailableReason};
use munarium_access::DEFAULT_MCP_SET;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    collections: Vec<Box<RawValue>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    tenant: String,
    collection: String,
    sets: Box<RawValue>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub digest: String,
    tenants: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
}

impl Policy {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let doc: Document = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if doc.version != 1 {
            return Err(format!("unsupported version {}, expected 1", doc.version));
        }
        let mut policy = Self {
            digest: hex::encode(Sha256::digest(bytes)),
            tenants: BTreeMap::new(),
        };
        for (i, raw) in doc.collections.iter().enumerate() {
            // Decode each original object strictly (including duplicate keys).
            // On error, recover its labels for diagnostics only.
            let Rule {
                tenant,
                collection,
                sets,
            } = serde_json::from_str::<Rule>(raw.get()).map_err(|error| {
                let v: serde_json::Value = serde_json::from_str(raw.get()).unwrap_or_default();
                format!(
                    "collections[{i}] tenant '{}' collection '{}': {error}",
                    v["tenant"].as_str().unwrap_or("?"),
                    v["collection"].as_str().unwrap_or("?")
                )
            })?;
            let at = format!("collections[{i}] tenant '{tenant}' collection '{collection}'");
            for (key, value) in [("tenant", &tenant), ("collection", &collection)] {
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
            if policy
                .tenants
                .entry(tenant)
                .or_default()
                .insert(collection, names)
                .is_some()
            {
                return Err(format!("{at}: duplicate collection rule"));
            }
        }
        Ok(policy)
    }

    pub fn allows(&self, tenant: &str, set: &str, id: &str, name: &str) -> bool {
        self.tenants
            .get(tenant)
            .and_then(|rules| rules.get(id).or_else(|| rules.get(name)))
            .map_or(set == DEFAULT_MCP_SET, |names| names.contains(set))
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
