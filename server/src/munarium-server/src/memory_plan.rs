// SPDX-License-Identifier: Apache-2.0
//! What one process may keep in memory: request buffers, audit records and
//! caches, set against the memory limit of its container. Files that the datastore keeps
//! on disk are not part of it.

use crate::body_budget::Budget;
use crate::settings::Spec;
use crate::state::AppState;
use munarium_limits::Limit;
use munarium_retrieval::executor::L0Cache;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

/// The size of one cache or pool and where it comes from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CacheSize {
    pub limit: u64,
    pub default: u64,
    pub source: &'static str,
}

impl CacheSize {
    /// A share of the request memory, never below the table's default.
    fn resolve(
        id: Limit,
        setting: Spec,
        request_memory: u64,
        share: u64,
        configured: Option<&str>,
    ) -> Result<Self, String> {
        let floor = id.default_value();
        let default = (request_memory / share).max(floor);
        let (limit, source) = match configured.map(str::trim).filter(|v| !v.is_empty()) {
            Some(text) => {
                let bytes = text
                    .parse()
                    .map_err(|_| format!("{} must be a byte count", setting.name))?;
                id.check(bytes)?;
                (bytes, "environment")
            }
            None if default > floor => (default, "request_memory"),
            None => (default, "default"),
        };
        Ok(Self {
            limit,
            default,
            source,
        })
    }

    pub fn bytes(self) -> usize {
        usize::try_from(self.limit).unwrap_or(usize::MAX)
    }
}

/// The pool for audit records, which lies beside the request memory.
pub(crate) fn audit_pool(request_memory: u64) -> Result<Arc<Budget>, String> {
    let setting = crate::settings::AUDIT_MEMORY_BYTES;
    let configured = std::env::var(setting.name).ok();
    let size = CacheSize::resolve(
        Limit::AuditMemory,
        setting,
        request_memory,
        8,
        configured.as_deref(),
    )?;
    Ok(Budget::share(
        Limit::AuditMemory,
        size.limit,
        size.default,
        size.source,
    ))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CacheSizes {
    pub embeddings: CacheSize,
    pub validations: CacheSize,
    pub evidence: CacheSize,
    pub indexes: CacheSize,
}

impl CacheSizes {
    pub fn from_env(request_memory: u64) -> Result<Self, String> {
        Self::from_lookup(request_memory, |name| std::env::var(name).ok())
    }

    fn from_lookup(
        request_memory: u64,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let size = |id, setting: Spec, share| {
            let configured = lookup(setting.name);
            CacheSize::resolve(id, setting, request_memory, share, configured.as_deref())
        };
        Ok(Self {
            embeddings: size(
                Limit::EmbeddingCache,
                crate::settings::EMBEDDING_CACHE_BYTES,
                8,
            )?,
            validations: size(
                Limit::ValidationCache,
                crate::settings::VALIDATION_CACHE_BYTES,
                64,
            )?,
            evidence: size(
                Limit::EvidenceCache,
                crate::settings::EVIDENCE_CACHE_BYTES,
                4,
            )?,
            indexes: size(Limit::IndexMemory, crate::settings::DATASTORE_L0_BYTES, 4)?,
        })
    }
}

/// One cache of this process.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct CacheUse {
    /// `embedding`, `evidence`, `validation` or `l0` (open Datastore indexes),
    /// as in `munarium_cache_bytes`.
    pub cache: String,
    /// The most bytes this cache keeps.
    pub limit_bytes: u64,
    /// Bytes kept now.
    pub used_bytes: u64,
}

/// Request memory, audit records and caches of this process against its
/// container.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct MemoryPlan {
    /// The memory limit of the container. Null when none was found.
    pub container_bytes: Option<u64>,
    /// The pool for large requests and replies, `request.memory_bytes`.
    pub request_bytes: u64,
    /// The pool for audit records, `audit.memory_bytes`.
    pub audit_bytes: u64,
    /// The caches, each with its own limit.
    pub caches: Vec<CacheUse>,
    /// Request memory, audit records and all caches when each is full.
    pub planned_bytes: u64,
    /// What small requests and replies may take beside these pools if every
    /// request slot of REST and gRPC holds one of 2 MiB. They are not counted
    /// one by one and not part of `planned_bytes`, because most are far smaller.
    pub small_bodies_bytes: u64,
    /// Whether `planned_bytes` is less than the container's limit, which also
    /// has to hold small requests and replies, the program and its working
    /// memory. Null without a limit.
    pub fits: Option<bool>,
}

impl MemoryPlan {
    fn new(
        container_bytes: Option<u64>,
        request_bytes: u64,
        audit_bytes: u64,
        caches: Vec<CacheUse>,
        slots: u64,
    ) -> Self {
        let planned_bytes = caches
            .iter()
            .fold(request_bytes.saturating_add(audit_bytes), |sum, c| {
                sum.saturating_add(c.limit_bytes)
            });
        Self {
            container_bytes,
            request_bytes,
            audit_bytes,
            caches,
            planned_bytes,
            small_bodies_bytes: slots.saturating_mul(crate::body_budget::SMALL as u64),
            fits: container_bytes.map(|limit| planned_bytes < limit),
        }
    }

    pub(crate) fn of(state: &AppState) -> Self {
        Self::with_indexes(state, state.datastore_parts().map(|parts| &*parts.l0))
    }

    /// Open indexes count only where this process can open any.
    pub(crate) fn with_indexes(state: &AppState, open: Option<&L0Cache>) -> Self {
        let cache = |cache: &str, limit, used: usize| CacheUse {
            cache: cache.into(),
            limit_bytes: limit,
            used_bytes: used as u64,
        };
        let mut caches = vec![
            cache(
                "embedding",
                state.cache_sizes.embeddings.limit,
                state.providers.cached_embeddings().1,
            ),
            cache(
                "evidence",
                state.cache_sizes.evidence.limit,
                state.evidence_tables.occupancy().1,
            ),
            cache(
                "validation",
                state.cache_sizes.validations.limit,
                state.shapes.cached().1,
            ),
        ];
        caches.extend(open.map(|open| CacheUse {
            cache: "l0".into(),
            limit_bytes: state.cache_sizes.indexes.limit,
            used_bytes: open.resident_bytes(),
        }));
        Self::new(
            state.memory.container,
            state.memory.limit,
            state.audit_memory.limit,
            caches,
            (state.config.max_concurrency as u64).saturating_mul(crate::sizing::PLANES),
        )
    }

    /// The sentence for the log and the console, when the sum does not fit.
    pub(crate) fn warning(&self) -> Option<String> {
        let container = self.container_bytes.filter(|_| self.fits == Some(false))?;
        Some(format!(
            "request memory, audit records and caches may take {} bytes together, and small requests in all slots up to {} more, but the container has {container}. \
             Raise the container's memory limit or lower MUNARIUM_REQUEST_MEMORY_BYTES, MUNARIUM_AUDIT_MEMORY_BYTES and the cache sizes",
            self.planned_bytes, self.small_bodies_bytes
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn cache_sizes_follow_request_memory_unless_they_are_set() {
        let sizes = |memory, set: &[(&str, &str)]| {
            CacheSizes::from_lookup(memory, |name| {
                let found = set.iter().find(|(n, _)| *n == name)?;
                Some(found.1.to_string())
            })
        };
        let small = sizes(256 * MIB, &[]).unwrap();
        assert_eq!(small.embeddings.limit, 64 * MIB);
        assert_eq!(small.validations.limit, 8 * MIB);
        // The largest artifact, and room for smaller ones beside it.
        assert_eq!(small.evidence.limit, 288 * MIB);
        assert_eq!(small.indexes.limit, 256 * MIB);
        assert_eq!(small.embeddings.source, "default");
        let large = sizes(8192 * MIB, &[]).unwrap();
        assert_eq!(large.embeddings.limit, 1024 * MIB);
        assert_eq!(large.validations.limit, 128 * MIB);
        assert_eq!(large.evidence.limit, 2048 * MIB);
        assert_eq!(large.indexes.limit, 2048 * MIB);
        assert_eq!(large.validations.source, "request_memory");
        let set = sizes(
            8192 * MIB,
            &[
                ("MUNARIUM_EMBEDDING_CACHE_BYTES", " 0 "),
                ("MUNARIUM_VALIDATION_CACHE_BYTES", ""),
            ],
        )
        .unwrap();
        assert_eq!(
            (set.embeddings.limit, set.embeddings.source),
            (0, "environment")
        );
        assert_eq!(set.embeddings.default, 1024 * MIB);
        assert_eq!(set.validations.limit, 128 * MIB);
        let refused = sizes(MIB, &[("MUNARIUM_VALIDATION_CACHE_BYTES", "64MB")]).unwrap_err();
        assert_eq!(
            refused,
            "MUNARIUM_VALIDATION_CACHE_BYTES must be a byte count"
        );
    }

    #[test]
    fn a_sum_above_the_container_is_named() {
        let cache = |limit_bytes| CacheUse {
            cache: "embedding".into(),
            limit_bytes,
            used_bytes: 0,
        };
        let fits = MemoryPlan::new(Some(1000), 500, 100, vec![cache(300), cache(99)], 2);
        assert_eq!((fits.planned_bytes, fits.fits), (999, Some(true)));
        assert_eq!(fits.warning(), None);
        let full = MemoryPlan::new(Some(1000), 500, 100, vec![cache(300), cache(100)], 2);
        assert_eq!(full.fits, Some(false));
        let warning = full.warning().unwrap();
        assert!(warning.contains("take 1000 bytes") && warning.contains("container has 1000"));
        assert!(warning.contains("up to 4194304 more"));
        let unknown = MemoryPlan::new(None, 500, 100, vec![cache(u64::MAX)], u64::MAX);
        assert_eq!((unknown.planned_bytes, unknown.fits), (u64::MAX, None));
        assert_eq!(unknown.warning(), None);
    }
}
