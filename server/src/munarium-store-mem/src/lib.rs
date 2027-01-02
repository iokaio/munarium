// SPDX-License-Identifier: Apache-2.0
//! In-memory StorageBackend. Semantics mirror the reference kernel:
//! seq allocation happens under one write lock (the BEGIN IMMEDIATE
//! equivalent), supersession resolution delegates to the reference
//! `ledger::resolve_slice`, and every store stamps seq from the single
//! lineage counting domain so one pin bounds everything.

// Production code returns typed errors instead of panicking; tests are exempt.
// The policy, its two exemptions and the per-site record are in
// server/docs/panic-boundaries.md (P15/R32).
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]

pub mod budget;
pub mod console_audit;
pub mod console_sessions;
pub mod determinism;
pub mod evidence;
pub mod platform_authority;
pub mod sources;
pub use budget::MemBudgetStore;
pub use evidence::MemEvidenceStore;
pub use sources::MemSourceStore;

use async_trait::async_trait;
use munarium_core::ledger::{resolve_slice, FactQuery};
use munarium_core::promises::status_as_of;
use munarium_core::storage::{NewClaim, StorageBackend};
use munarium_core::types::*;
use munarium_core::{KernelError, Result};
use std::collections::{BTreeMap, HashMap};
use tokio::sync::RwLock;

#[derive(Default)]
struct State {
    /// version_id -> parent_id
    versions: HashMap<String, Option<String>>,
    version_meta: HashMap<String, serde_json::Value>,
    /// lineage root -> highest seq given to any version of the lineage
    given: HashMap<String, Seq>,
    /// claims per version (append order)
    claims: HashMap<String, Vec<Claim>>,
    anchors: HashMap<String, Vec<Anchor>>,
    promises: HashMap<String, Vec<Promise>>,
    /// (version, key, scope) -> (count, budget, seq_stamp)
    counters: HashMap<String, Vec<CounterRow>>,
    digests: HashMap<String, Vec<Digest>>,
    /// Persisted gate findings per version (2026-08-17), append order.
    findings: HashMap<String, Vec<(usize, munarium_core::storage::StoredFinding)>>,
    // Separate from the injected ID stream so a finding never changes a later claim ID.
    last_finding: usize,
}

struct CounterRow {
    key: String,
    #[allow(dead_code)]
    scope_path: String,
    count: u64,
    budget: Option<u64>,
    seq: Seq,
}

pub struct MemStore {
    state: RwLock<State>,
    ids: determinism::IdGenerator,
}

impl Default for MemStore {
    fn default() -> Self {
        Self::with_id_generator(determinism::random_ids())
    }
}

impl MemStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hold one ledger view through review selection and any decision append.
    pub async fn with_review_ledger<T>(
        &self,
        read: impl FnOnce(
            &HashMap<String, Vec<Claim>>,
            &HashMap<String, Vec<(usize, munarium_core::storage::StoredFinding)>>,
        ) -> T,
    ) -> T {
        let state = self.state.read().await;
        read(&state.claims, &state.findings)
    }

    async fn append_batch(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Option<Seq>,
        findings: &[GateFinding],
    ) -> Result<Vec<Claim>> {
        if claims.is_empty() {
            return Ok(Vec::new());
        }
        // One write lock spans the whole batch: all claims land or none does.
        let mut s = self.state.write().await;
        let head = s.head_of(version_id)?;
        if let Some(expected) = expected_head {
            if expected != head {
                return Err(KernelError::HeadConflict {
                    expected,
                    actual: head,
                });
            }
        }
        // Validate every supersedes_id BEFORE the first mutation.
        let existing: std::collections::HashSet<String> = s
            .lineage_claims(version_id)?
            .iter()
            .map(|c| c.id.clone())
            .collect();
        for claim in &claims {
            if let Some(sup) = &claim.supersedes_id {
                if !existing.contains(sup) {
                    return Err(KernelError::NotFound {
                        kind: "claim",
                        id: sup.clone(),
                    });
                }
            }
        }
        let first = s.allocate(version_id, claims.len() as Seq)?;
        let mut out = Vec::new();
        for (i, claim) in claims.into_iter().enumerate() {
            let stored = Claim {
                id: format!("claim-{}", (self.ids)()),
                version_id: version_id.to_string(),
                seq: first + i as Seq,
                claim_type: claim.claim_type,
                subject: claim.subject,
                key: claim.key,
                value: claim.value,
                scope_path: claim.scope_path,
                status: claim.status,
                provenance: claim.provenance,
                supersedes_id: claim.supersedes_id,
                entity_id: claim.entity_id,
                evidence: claim.evidence,
                confidence: claim.confidence,
                shape_ref: claim.shape_ref,
                origin: claim.origin,
            };
            s.claims
                .entry(version_id.to_string())
                .or_default()
                .push(stored.clone());
            out.push(stored);
        }
        if let Some(last) = out.last() {
            s.add_findings(version_id, last.seq, findings);
        }
        Ok(out)
    }

    /// Inject identity generation; callers must supply unique IDs per store.
    /// Timestamps already supplied by callers retain their existing semantics.
    pub fn with_id_generator(ids: determinism::IdGenerator) -> Self {
        Self {
            state: RwLock::new(State::default()),
            ids,
        }
    }
}

impl State {
    fn add_findings(&mut self, version: &str, seq: Seq, findings: &[GateFinding]) {
        let rows = self.findings.entry(version.into()).or_default();
        for finding in findings {
            // Every issued ID occupies a live vector slot for the life of the store.
            self.last_finding += 1;
            rows.push((
                self.last_finding,
                munarium_core::storage::StoredFinding {
                    seq,
                    finding: finding.clone(),
                },
            ));
        }
    }

    fn lineage_of(&self, version_id: &str) -> Result<Vec<String>> {
        let mut chain = Vec::new();
        let mut cursor = Some(version_id.to_string());
        while let Some(v) = cursor {
            if !self.versions.contains_key(&v) {
                return Err(KernelError::NotFound {
                    kind: "version",
                    id: v,
                });
            }
            munarium_core::governance::GovernancePolicy::from_stored_metadata(
                self.version_meta.get(&v),
            )?;
            chain.push(v.clone());
            cursor = self.versions.get(&v).cloned().flatten();
        }
        chain.reverse(); // root -> leaf
        Ok(chain)
    }

    fn lineage_claims(&self, version_id: &str) -> Result<Vec<Claim>> {
        let mut all = Vec::new();
        for v in self.lineage_of(version_id)? {
            if let Some(cs) = self.claims.get(&v) {
                all.extend(cs.iter().cloned());
            }
        }
        Ok(all)
    }

    /// The seq that the next write to the lineage of this version takes.
    fn next(&self, version_id: &str) -> Result<Seq> {
        let chain = self.lineage_of(version_id)?;
        Ok(self.given.get(&chain[0]).copied().unwrap_or(0) + 1)
    }

    /// Take `count` consecutive seqs and return the first. They are above
    /// every seq given to any version of the lineage.
    fn allocate(&mut self, version_id: &str, count: Seq) -> Result<Seq> {
        let first = self.next(version_id)?;
        let root = self.lineage_of(version_id)?.swap_remove(0);
        self.given.insert(root, first + count - 1);
        Ok(first)
    }

    /// MAX(seq) over EVERY seq-stamped store of this version and its
    /// ancestors: the highest seq that a read of it sees.
    fn head_of(&self, version_id: &str) -> Result<Seq> {
        let mut head = 0;
        for v in self.lineage_of(version_id)? {
            for c in self.claims.get(&v).into_iter().flatten() {
                head = head.max(c.seq);
            }
            for a in self.anchors.get(&v).into_iter().flatten() {
                head = head.max(a.seq);
            }
            for p in self.promises.get(&v).into_iter().flatten() {
                head = head.max(p.seq).max(p.fulfilled_seq.unwrap_or(0));
            }
            for r in self.counters.get(&v).into_iter().flatten() {
                head = head.max(r.seq);
            }
        }
        Ok(head)
    }
}

#[async_trait]
impl StorageBackend for MemStore {
    async fn create_version(
        &self,
        parent_id: Option<&str>,
        metadata: Option<serde_json::Value>,
    ) -> Result<String> {
        let mut s = self.state.write().await;
        if let Some(p) = parent_id {
            if !s.versions.contains_key(p) {
                return Err(KernelError::NotFound {
                    kind: "version",
                    id: p.to_string(),
                });
            }
        }
        let assess = metadata
            .as_ref()
            .is_some_and(|m| m.get("governance_transition").is_some());
        let parent_snapshot = parent_id
            .map(|p| -> Result<MeshSnapshot> {
                let mut anchors = BTreeMap::new();
                for v in if assess { s.lineage_of(p)? } else { Vec::new() } {
                    for a in s.anchors.get(&v).into_iter().flatten() {
                        anchors.insert(a.detail_key.clone(), a.clone());
                    }
                }
                Ok(MeshSnapshot {
                    version_id: p.into(),
                    as_of_seq: Some(s.head_of(p)?),
                    facts: if assess {
                        resolve_slice(s.lineage_claims(p)?, &FactQuery::default())
                    } else {
                        Vec::new()
                    },
                    anchors,
                    ..Default::default()
                })
            })
            .transpose()?;
        let metadata = munarium_core::governance::prepare_version_metadata(
            metadata,
            parent_id.and_then(|p| s.version_meta.get(p)),
            parent_snapshot.as_ref(),
        )?;
        let id = format!("memv-{}", (self.ids)());
        if let Some(finding) = munarium_core::governance::policy_finding(&id, metadata.as_ref()) {
            let seq = parent_snapshot
                .as_ref()
                .and_then(|s| s.as_of_seq)
                .unwrap_or(0);
            s.add_findings(&id, seq, &[finding]);
        }
        s.versions.insert(id.clone(), parent_id.map(String::from));
        if let Some(m) = metadata {
            s.version_meta.insert(id.clone(), m);
        }
        Ok(id)
    }

    async fn lineage(&self, version_id: &str) -> Result<Vec<String>> {
        self.state.read().await.lineage_of(version_id)
    }

    async fn head(&self, version_id: &str) -> Result<Seq> {
        self.state.read().await.head_of(version_id)
    }

    async fn append_claim(
        &self,
        version_id: &str,
        claim: NewClaim,
        expected_head: Option<Seq>,
    ) -> Result<Claim> {
        // One write lock spans head-read + append: the BEGIN IMMEDIATE analog.
        let mut s = self.state.write().await;
        let head = s.head_of(version_id)?;
        if let Some(expected) = expected_head {
            if expected != head {
                return Err(KernelError::HeadConflict {
                    expected,
                    actual: head,
                });
            }
        }
        if let Some(sup) = &claim.supersedes_id {
            let exists = s.lineage_claims(version_id)?.iter().any(|c| &c.id == sup);
            if !exists {
                return Err(KernelError::NotFound {
                    kind: "claim",
                    id: sup.clone(),
                });
            }
        }
        let seq = s.allocate(version_id, 1)?;
        let stored = Claim {
            id: format!("claim-{}", (self.ids)()),
            version_id: version_id.to_string(),
            seq,
            claim_type: claim.claim_type,
            subject: claim.subject,
            key: claim.key,
            value: claim.value,
            scope_path: claim.scope_path,
            status: claim.status,
            provenance: claim.provenance,
            supersedes_id: claim.supersedes_id,
            entity_id: claim.entity_id,
            evidence: claim.evidence,
            confidence: claim.confidence,
            shape_ref: claim.shape_ref,
            origin: claim.origin,
        };
        s.claims
            .entry(version_id.to_string())
            .or_default()
            .push(stored.clone());
        Ok(stored)
    }

    async fn append_claims(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Option<Seq>,
    ) -> Result<Vec<Claim>> {
        self.append_batch(version_id, claims, expected_head, &[])
            .await
    }
    async fn append_evaluated_claims(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Seq,
        findings: &[GateFinding],
    ) -> Result<Vec<Claim>> {
        self.append_batch(version_id, claims, Some(expected_head), findings)
            .await
    }

    async fn slice_facts(&self, version_id: &str, q: &FactQuery) -> Result<Vec<Claim>> {
        let s = self.state.read().await;
        Ok(resolve_slice(s.lineage_claims(version_id)?, q))
    }

    async fn get_claim(&self, claim_id: &str) -> Result<Option<Claim>> {
        let s = self.state.read().await;
        let claim = s
            .claims
            .values()
            .flatten()
            .find(|c| c.id == claim_id)
            .cloned();
        if let Some(c) = &claim {
            s.lineage_of(&c.version_id)?;
        }
        Ok(claim)
    }

    async fn superseded_by(&self, claim_id: &str) -> Result<Option<String>> {
        let s = self.state.read().await;
        // Earliest superseder by seq — deterministic, matching the pg store.
        Ok(s.claims
            .values()
            .flatten()
            .filter(|c| c.supersedes_id.as_deref() == Some(claim_id))
            .min_by_key(|c| c.seq)
            .map(|c| c.id.clone()))
    }

    async fn lock_anchor(
        &self,
        version_id: &str,
        subject: &str,
        key: &str,
        value: &str,
        scope_path: Option<&str>,
        evidence: Option<serde_json::Value>,
    ) -> Result<Anchor> {
        let mut s = self.state.write().await;
        let seq = s.allocate(version_id, 1)?;
        let anchor = Anchor {
            id: format!("anchor-{}", (self.ids)()),
            version_id: version_id.to_string(),
            detail_key: format!("{subject}.{key}"),
            locked_value: value.to_string(),
            locked_at_scope: scope_path.map(String::from),
            status: AnchorStatus::Locked,
            seq,
            evidence,
        };
        s.anchors
            .entry(version_id.to_string())
            .or_default()
            .push(anchor.clone());
        Ok(anchor)
    }

    async fn anchors(
        &self,
        version_id: &str,
        as_of_seq: Option<Seq>,
    ) -> Result<BTreeMap<String, Anchor>> {
        let s = self.state.read().await;
        let mut out = BTreeMap::new();
        // root -> leaf order: later version wins by overwriting
        for v in s.lineage_of(version_id)? {
            for a in s.anchors.get(&v).into_iter().flatten() {
                if a.status != AnchorStatus::Locked {
                    continue;
                }
                if let Some(pin) = as_of_seq {
                    if a.seq > pin {
                        continue;
                    }
                }
                out.insert(a.detail_key.clone(), a.clone());
            }
        }
        Ok(out)
    }

    async fn register_promise(
        &self,
        version_id: &str,
        key: &str,
        kind: &str,
        description: &str,
        origin_scope: Option<&str>,
        due_scope: Option<&str>,
    ) -> Result<Promise> {
        let mut s = self.state.write().await;
        // Registration advances the ledger clock, matching every
        // other seq-stamped store, so registrations stay orderable under a pin.
        let seq = s.allocate(version_id, 1)?;
        let p = Promise {
            id: format!("prom-{}", (self.ids)()),
            version_id: version_id.to_string(),
            key: key.to_string(),
            kind: kind.to_string(),
            description: description.to_string(),
            origin_scope: origin_scope.map(String::from),
            due_scope: due_scope.map(String::from),
            status: PromiseStatus::Open,
            seq,
            fulfilled_seq: None,
        };
        s.promises
            .entry(version_id.to_string())
            .or_default()
            .push(p.clone());
        Ok(p)
    }

    async fn promises(&self, version_id: &str, as_of_seq: Option<Seq>) -> Result<Vec<Promise>> {
        let s = self.state.read().await;
        let mut out = Vec::new();
        for v in s.lineage_of(version_id)? {
            for p in s.promises.get(&v).into_iter().flatten() {
                if let Some(pin) = as_of_seq {
                    if p.seq > pin {
                        continue; // post-pin registration hidden
                    }
                }
                let mut view = p.clone();
                view.status = status_as_of(p, as_of_seq); // post-pin fulfillment reads open
                if view.status == PromiseStatus::Open {
                    view.fulfilled_seq = None;
                }
                out.push(view);
            }
        }
        out.sort_by(|a, b| a.seq.cmp(&b.seq).then(a.key.cmp(&b.key)));
        Ok(out)
    }

    async fn fulfill_promise(&self, version_id: &str, key: &str) -> Result<bool> {
        let mut s = self.state.write().await;
        // Fulfillment takes the next seq: a pin taken at the current head must
        // still read the promise as open.
        let fulfilled_seq = s.next(version_id)?;
        for v in s.lineage_of(version_id)? {
            if let Some(list) = s.promises.get_mut(&v) {
                if let Some(p) = list
                    .iter_mut()
                    .find(|p| p.key == key && p.status == PromiseStatus::Open)
                {
                    p.status = PromiseStatus::Fulfilled;
                    p.fulfilled_seq = Some(fulfilled_seq);
                    s.allocate(version_id, 1)?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    async fn record_counts(
        &self,
        version_id: &str,
        key: &str,
        scope_path: &str,
        count: u64,
        budget: Option<u64>,
    ) -> Result<()> {
        let mut s = self.state.write().await;
        let seq = s.allocate(version_id, 1)?;
        let rows = s.counters.entry(version_id.to_string()).or_default();
        if let Some(row) = rows
            .iter_mut()
            .find(|r| r.key == key && r.scope_path == scope_path)
        {
            // Re-stamp seq: an updated count is a new observation at the
            // current head — keeping the original stamp leaked future values
            // into pinned reads.
            row.count = count;
            row.seq = seq;
            if budget.is_some() {
                row.budget = budget;
            }
        } else {
            rows.push(CounterRow {
                key: key.to_string(),
                scope_path: scope_path.to_string(),
                count,
                budget,
                seq,
            });
        }
        Ok(())
    }

    async fn counter_totals(
        &self,
        version_id: &str,
        as_of_seq: Option<Seq>,
    ) -> Result<Vec<CounterTotal>> {
        let s = self.state.read().await;
        let mut agg: BTreeMap<String, (u64, Option<u64>)> = BTreeMap::new();
        for v in s.lineage_of(version_id)? {
            for r in s.counters.get(&v).into_iter().flatten() {
                if let Some(pin) = as_of_seq {
                    if r.seq > pin {
                        continue;
                    }
                }
                let entry = agg.entry(r.key.clone()).or_insert((0, None));
                entry.0 = entry
                    .0
                    .checked_add(r.count)
                    .ok_or_else(|| KernelError::Storage("counter total exceeds u64".into()))?;
                entry.1 = match (entry.1, r.budget) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
        }
        Ok(agg
            .into_iter()
            .map(|(key, (total, budget))| CounterTotal { key, total, budget })
            .collect())
    }

    async fn upsert_digest(&self, digest: &Digest) -> Result<()> {
        let mut s = self.state.write().await;
        let list = s.digests.entry(digest.version_id.clone()).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|d| d.tier == digest.tier && d.scope_path == digest.scope_path)
        {
            *existing = digest.clone();
        } else {
            list.push(digest.clone());
        }
        Ok(())
    }

    async fn digests(&self, version_id: &str) -> Result<Vec<Digest>> {
        let s = self.state.read().await;
        let mut out = Vec::new();
        for v in s.lineage_of(version_id)? {
            out.extend(s.digests.get(&v).into_iter().flatten().cloned());
        }
        Ok(out)
    }

    async fn version_metadata(&self, version_id: &str) -> Result<Option<serde_json::Value>> {
        let s = self.state.read().await;
        if !s.versions.contains_key(version_id) {
            return Err(munarium_core::KernelError::NotFound {
                kind: "version",
                id: version_id.to_string(),
            });
        }
        Ok(s.version_meta.get(version_id).cloned())
    }

    async fn record_findings(
        &self,
        version_id: &str,
        seq: Seq,
        findings: &[munarium_core::types::GateFinding],
    ) -> Result<()> {
        let mut s = self.state.write().await;
        s.lineage_of(version_id)?; // unknown version -> the same NotFound as every store
        s.add_findings(version_id, seq, findings);
        Ok(())
    }

    async fn findings(
        &self,
        version_id: &str,
        q: &munarium_core::storage::FindingsQuery,
    ) -> Result<Vec<munarium_core::storage::StoredFinding>> {
        let s = self.state.read().await;
        let mut out = Vec::new();
        for v in s.lineage_of(version_id)? {
            out.extend(
                s.findings
                    .get(&v)
                    .into_iter()
                    .flatten()
                    .map(|(_, f)| f.clone()),
            );
        }
        out.sort_by_key(|f| f.seq);
        out.retain(|f| {
            q.as_of_seq.is_none_or(|pin| f.seq <= pin)
                && q.severity.is_none_or(|sev| f.finding.severity == sev)
                && q.rule_id.as_deref().is_none_or(|r| f.finding.rule_id == r)
                && q.rule_prefix
                    .as_deref()
                    .is_none_or(|p| f.finding.rule_id.starts_with(p))
        });
        // The same default ceiling the Postgres store binds when no limit is
        // given, so a lineage with more than 1000 findings reads the same
        // through both backends.
        out.truncate(q.limit.unwrap_or(1000));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store_with_version() -> (MemStore, String) {
        let store = MemStore::new();
        let v = store.create_version(None, None).await.unwrap();
        (store, v)
    }

    #[tokio::test]
    async fn counter_totals_preserve_exact_boundaries_and_pins() {
        for total in [
            (1u64 << 53) - 1,
            1u64 << 53,
            (1u64 << 53) + 1,
            i64::MAX as u64,
            u64::MAX,
        ] {
            let (store, version) = store_with_version().await;
            store
                .record_counts(&version, "fixture", "first", total - 1, None)
                .await
                .unwrap();
            store
                .record_counts(&version, "fixture", "second", 1, None)
                .await
                .unwrap();
            assert_eq!(
                store.counter_totals(&version, Some(1)).await.unwrap()[0].total,
                total - 1
            );
            assert_eq!(
                store.counter_totals(&version, None).await.unwrap()[0].total,
                total
            );
        }
    }

    #[tokio::test]
    async fn counter_totals_reject_overflow_across_scopes() {
        let (store, version) = store_with_version().await;
        store
            .record_counts(&version, "fixture", "first", u64::MAX, None)
            .await
            .unwrap();
        store
            .record_counts(&version, "fixture", "second", 1, None)
            .await
            .unwrap();
        assert!(matches!(
            store.counter_totals(&version, None).await,
            Err(KernelError::Storage(_))
        ));
        // The failure is a read failure, not permission to corrupt the ledger.
        assert_eq!(
            store.counter_totals(&version, Some(1)).await.unwrap()[0].total,
            u64::MAX
        );
        assert_eq!(store.head(&version).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn append_allocates_monotonic_seq_and_checks_head() {
        let (store, v) = store_with_version().await;
        let c1 = store
            .append_claim(&v, NewClaim::fact("hero", "eyes", "green"), Some(0))
            .await
            .unwrap();
        assert_eq!(c1.seq, 1);

        // stale expected_head => HeadConflict (normal, retryable)
        let err = store
            .append_claim(&v, NewClaim::fact("hero", "home", "harbor"), Some(0))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            KernelError::HeadConflict {
                expected: 0,
                actual: 1
            }
        ));

        let c2 = store
            .append_claim(&v, NewClaim::fact("hero", "home", "harbor"), Some(1))
            .await
            .unwrap();
        assert_eq!(c2.seq, 2);
    }

    #[tokio::test]
    async fn lineage_reads_span_versions_and_supersession_resolves() {
        let (store, v1) = store_with_version().await;
        let c1 = store
            .append_claim(&v1, NewClaim::fact("hero", "eyes", "green"), None)
            .await
            .unwrap();
        let v2 = store.create_version(Some(&v1), None).await.unwrap();
        let mut correction = NewClaim::fact("hero", "eyes", "blue");
        correction.claim_type = ClaimType::Correction;
        correction.supersedes_id = Some(c1.id.clone());
        store.append_claim(&v2, correction, None).await.unwrap();

        let facts = store.slice_facts(&v2, &FactQuery::default()).await.unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].value, "blue");

        // pinned before the correction: original still current
        let pinned = store
            .slice_facts(
                &v2,
                &FactQuery {
                    as_of_seq: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(pinned[0].value, "green");
    }

    #[tokio::test]
    async fn one_pin_bounds_anchors_and_promises_together() {
        let (store, v) = store_with_version().await;
        store
            .append_claim(&v, NewClaim::fact("hero", "eyes", "green"), None)
            .await
            .unwrap(); // seq 1
        store
            .register_promise(&v, "reveal", "setup", "open the letter", None, None)
            .await
            .unwrap(); // seq 2 (registration advances the clock like every store)
        store
            .lock_anchor(&v, "hero", "eyes", "green", None, None)
            .await
            .unwrap(); // seq 3
        store
            .append_claim(&v, NewClaim::fact("hero", "home", "harbor"), None)
            .await
            .unwrap(); // seq 4
        store.fulfill_promise(&v, "reveal").await.unwrap(); // fulfilled_seq 5

        // pin at 1: neither the promise (seq 2) nor the anchor (seq 3) exists
        // yet — registration must NOT leak backwards past its own tick
        assert!(store.anchors(&v, Some(1)).await.unwrap().is_empty());
        assert!(store.promises(&v, Some(1)).await.unwrap().is_empty());

        // pin at 2: promise registered and OPEN; anchor still invisible
        assert!(store.anchors(&v, Some(2)).await.unwrap().is_empty());
        let promises = store.promises(&v, Some(2)).await.unwrap();
        assert_eq!(promises.len(), 1);
        assert_eq!(
            promises[0].status,
            PromiseStatus::Open,
            "post-pin fulfillment must read open"
        );

        // pin at 4: everything registered, fulfillment (seq 5) still open
        assert_eq!(store.anchors(&v, Some(4)).await.unwrap().len(), 1);
        assert_eq!(
            store.promises(&v, Some(4)).await.unwrap()[0].status,
            PromiseStatus::Open
        );

        // head: anchor visible, promise fulfilled
        assert_eq!(store.anchors(&v, None).await.unwrap().len(), 1);
        assert_eq!(
            store.promises(&v, None).await.unwrap()[0].status,
            PromiseStatus::Fulfilled
        );
    }

    #[tokio::test]
    async fn snapshot_rebuilds_digests_under_pin() {
        use munarium_core::storage::load_snapshot;
        let (store, v) = store_with_version().await;
        let mut c = NewClaim::fact("hero", "eyes", "green");
        c.scope_path = Some("ch1".into());
        store.append_claim(&v, c, None).await.unwrap(); // seq 1
        let mut c = NewClaim::fact("hero", "home", "harbor");
        c.scope_path = Some("ch1".into());
        store.append_claim(&v, c, None).await.unwrap(); // seq 2

        // stored digest reflecting head — must NOT be served under a pin
        let head_facts = store.slice_facts(&v, &FactQuery::default()).await.unwrap();
        for d in munarium_core::digests::build_ladder(&v, &head_facts) {
            store.upsert_digest(&d).await.unwrap();
        }

        let pinned = load_snapshot(&store, &v, None, None, Some(1))
            .await
            .unwrap();
        let tier0: Vec<_> = pinned.digests.iter().filter(|d| d.tier == 0).collect();
        assert_eq!(tier0.len(), 1);
        assert!(
            !tier0[0].content.contains("home"),
            "pinned digest must be rebuilt, not served"
        );
    }
}
