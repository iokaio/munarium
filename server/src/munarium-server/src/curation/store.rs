// SPDX-License-Identifier: Apache-2.0
//! Both backends share the target checks, projection, page filter and limits.
//! PostgreSQL owns the live session and collection catalog today. A memory
//! server cannot invent a target when that catalog is absent.
use super::*;
#[path = "review.rs"]
pub(crate) mod review;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
use munarium_store_pg::curation::{self as records, Collection, CollectionKey};
use sqlx::{Postgres, Transaction};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio::sync::MutexGuard;

/// Records that a page looks at before it ends with a continuation.
const SCAN: usize = 256;

/// Records that one query of a page reads, fewer if they may be large.
pub(super) fn batch_size(record_bytes: usize) -> usize {
    (crate::body_budget::SMALL / record_bytes.max(1)).clamp(1, 32)
}

/// The most memory for a page: its records, the JSON made from them and one
/// batch that was read ahead. A page ends at 2 MiB or after one larger record.
pub(super) fn page_memory(record_bytes: usize, limit: usize) -> usize {
    let records = |count: usize| record_bytes.saturating_mul(count);
    let kept = records(limit).min(crate::body_budget::SMALL.saturating_add(record_bytes));
    let batch = records(batch_size(record_bytes));
    kept.saturating_mul(2).saturating_add(batch)
}

#[derive(Default)]
pub(super) struct Memory {
    tenants: HashMap<String, Tenant>,
}

#[derive(Default)]
struct Tenant {
    records: BTreeMap<i64, CurationRecord>,
    turns: HashMap<(String, i32), Turn>,
    collections: HashMap<String, Collection>,
    denied: HashSet<String>,
    last_id: i64,
    reviews: review::storage::Streams,
}

type Turn = records::Turn<Vec<CitationIdentity>, Vec<StoredEnvelope>>;

#[derive(Clone, Deserialize)]
struct StoredEnvelope {
    collection: String,
    envelope: Envelope,
}

#[derive(Clone, Deserialize)]
struct Envelope {
    index_version: String,
    source_ids: Vec<String>,
}

pub(super) enum Store<'a> {
    Pg(Transaction<'static, Postgres>),
    Mem(MutexGuard<'a, Memory>),
}

impl<'a> Store<'a> {
    pub(super) async fn open(records: &'a Records, tenant: &str, write: bool) -> Result<Self> {
        let Some(pool) = &records.pool else {
            return Ok(Self::Mem(records.memory.lock().await));
        };
        let tx = records::begin(pool, tenant, write).await?;
        Ok(Self::Pg(tx))
    }

    async fn turn(&mut self, tenant: &str, input: &AnswerFeedback) -> Result<Turn> {
        let turn = match self {
            Self::Pg(tx) => records::turn(tx, tenant, &input.session_id, input.ordinal).await?,
            Self::Mem(mem) => mem
                .tenants
                .get(tenant)
                .and_then(|t| t.turns.get(&(input.session_id.clone(), input.ordinal)))
                .cloned(),
        };
        turn.ok_or_else(missing)
    }

    async fn collection(
        &mut self,
        tenant: &str,
        key: &str,
        by_name: bool,
        write: bool,
    ) -> Result<Option<Collection>> {
        match self {
            Self::Mem(mem) => Ok(mem
                .tenants
                .get(tenant)
                .and_then(|t| {
                    t.collections
                        .values()
                        .find(|c| if by_name { c.name == key } else { c.id == key })
                })
                .cloned()),
            Self::Pg(tx) => {
                let key = if by_name {
                    CollectionKey::Name(key)
                } else {
                    CollectionKey::Id(key)
                };
                records::collection(tx, tenant, key, write).await
            }
        }
    }

    async fn denied(&mut self, tenant: &str, ids: &[String]) -> Result<bool> {
        match self {
            Self::Mem(mem) => Ok(mem
                .tenants
                .get(tenant)
                .is_some_and(|t| ids.iter().any(|id| t.denied.contains(id)))),
            Self::Pg(tx) => records::denied(tx, tenant, ids).await,
        }
    }

    async fn find(&mut self, tenant: &str, id: i64) -> Result<CurationRecord> {
        let record = match self {
            Self::Mem(mem) => mem
                .tenants
                .get(tenant)
                .and_then(|t| t.records.get(&id))
                .cloned(),
            Self::Pg(tx) => records::find(tx, tenant, id).await?,
        };
        record.ok_or_else(missing)
    }

    async fn batch(
        &mut self,
        a: &AccessCtx,
        scope: &str,
        after: i64,
        limit: i64,
    ) -> Result<Vec<CurationRecord>> {
        // Foreign flags must not consume a query-only reader's scan budget
        // or produce a continuation. Select the author before either limit.
        let tenant = &a.tenant_id;
        let own_only = scope == SCOPE_QUERY && !a.has_scope(SCOPE_VOCABULARY);
        match self {
            Self::Mem(mem) => Ok(mem
                .tenants
                .get(tenant)
                .into_iter()
                .flat_map(|t| {
                    t.records
                        .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
                })
                .map(|(_, r)| r)
                .filter(|r| r.content.scope() == scope && (!own_only || r.author == a.uid))
                .take(limit as usize)
                .cloned()
                .collect()),
            Self::Pg(tx) => {
                let page = records::Batch {
                    kind: scope,
                    after,
                    limit,
                    author: own_only.then_some(a.uid.as_str()),
                };
                records::batch(tx, tenant, page).await
            }
        }
    }

    async fn replay(
        &mut self,
        records: &Records,
        tenant: &str,
        key: &str,
        hash: &str,
    ) -> Result<Option<CurationRecord>> {
        let receipt = match self {
            Self::Mem(_) => records.idempotency.check(tenant, key, hash).await?,
            Self::Pg(tx) => records::replay(tx, tenant, key, hash).await?,
        };
        match receipt {
            Some(id) => self
                .find(tenant, id.parse().map_err(|_| storage())?)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn reserve(&mut self, a: &AccessCtx, max: usize) -> Result<i64> {
        match self {
            Self::Mem(mem) => {
                let t = mem.tenants.entry(a.tenant_id.clone()).or_default();
                if t.records.values().filter(|r| r.author == a.uid).count() >= max {
                    return Err(full());
                }
                t.last_id.checked_add(1).ok_or_else(storage)
            }
            Self::Pg(tx) => records::reserve(tx, &a.tenant_id, &a.uid, max)
                .await?
                .ok_or_else(full),
        }
    }

    async fn save(
        self,
        records: &Records,
        tenant: &str,
        key: &str,
        hash: &str,
        r: &CurationRecord,
    ) -> Result<()> {
        match self {
            Self::Mem(mut mem) => {
                let id = r.id.to_string();
                let t = mem.tenants.get_mut(tenant).ok_or_else(storage)?;
                records.idempotency.store(tenant, key, hash, &id).await;
                t.last_id = r.id;
                t.records.insert(r.id, r.clone());
            }
            Self::Pg(mut tx) => {
                let (turn, collection) = match &r.content {
                    RecordContent::Answer(f) => (
                        Some((f.feedback.session_id.as_str(), f.feedback.ordinal)),
                        None,
                    ),
                    RecordContent::Vocabulary(v) => (None, Some(v.collection_id.as_str())),
                };
                let new = records::NewRecord {
                    id: r.id,
                    author: &r.author,
                    kind: r.content.scope(),
                    turn,
                    collection,
                    record: r,
                };
                records::save(&mut tx, tenant, key, hash, new).await?;
                records::commit(tx, "commit").await?;
            }
        }
        Ok(())
    }
}

fn full() -> KernelError {
    KernelError::RateLimited("record limit reached for this author".into())
}

impl RecordContent {
    fn scope(&self) -> &'static str {
        match self {
            Self::Answer(_) => SCOPE_QUERY,
            Self::Vocabulary(_) => SCOPE_VOCABULARY,
        }
    }

    fn link(&self) -> Option<&RecordLink> {
        match self {
            Self::Answer(f) => f.feedback.link.as_ref(),
            Self::Vocabulary(p) => p.link.as_ref(),
        }
    }

    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Answer(a), Self::Answer(b)) => {
                a.feedback.session_id == b.feedback.session_id
                    && a.feedback.ordinal == b.feedback.ordinal
            }
            (Self::Vocabulary(a), Self::Vocabulary(b)) => a.collection_id == b.collection_id,
            _ => false,
        }
    }
}

impl Store<'_> {
    async fn snapshot(&mut self, a: &AccessCtx, input: Submission) -> Result<RecordContent> {
        match input {
            Submission::Answer(mut feedback) => {
                let t = self.turn(&a.tenant_id, &feedback).await?;
                if t.uid != a.uid {
                    return Err(missing());
                }
                let mut indexes = Vec::new();
                let mut sources = Vec::new();
                for e in t.envelope {
                    if !t.collections_searched.contains(&e.collection) {
                        return Err(storage());
                    }
                    sources.extend(e.envelope.source_ids);
                    indexes.push(TurnIndex {
                        collection: e.collection,
                        index_version: e.envelope.index_version,
                    });
                }
                if t.hits
                    .iter()
                    .any(|hit| !t.collections_searched.contains(&hit.collection))
                {
                    return Err(storage());
                }
                if feedback.note.as_deref() == Some("") {
                    feedback.note = None;
                }
                Ok(RecordContent::Answer(FeedbackSnapshot {
                    feedback,
                    runbook_ref: t.runbook_ref,
                    collections_searched: t.collections_searched,
                    indexes,
                    citations: t.hits,
                    source_ids: sources,
                }))
            }
            Submission::Vocabulary(p) => Ok(RecordContent::Vocabulary(p)),
        }
    }

    async fn visible(&mut self, a: &AccessCtx, r: &CurationRecord, write: bool) -> Result<bool> {
        let tenant = &a.tenant_id;
        let own = a.uid == r.author;
        // Reading or replaying one's own history follows the transcript rule.
        // Scope, the pinned runbook and source retention still apply.
        let author_read = own && !write;
        let permitted =
            |c: &Collection| c.status == "active" && a.permits(c.access_level, &c.compartments);
        match &r.content {
            RecordContent::Vocabulary(v) => {
                let Some(c) = self
                    .collection(tenant, &v.collection_id, false, write)
                    .await?
                else {
                    return Ok(false);
                };
                if c.withheld || (!author_read && !permitted(&c)) {
                    return Ok(false);
                }
                if write && c.revision != v.revision {
                    return Err(invalid("vocabulary changed, reload before proposing"));
                }
                Ok(true)
            }
            RecordContent::Answer(f) => {
                let name = f.runbook_ref.split('@').next().unwrap_or_default();
                if !a.permits_runbook(name)
                    || (!own
                        && (!a.has_scope(SCOPE_VOCABULARY) || f.collections_searched.is_empty()))
                {
                    return Ok(false);
                }
                if !write {
                    let present = match self {
                        Self::Mem(mem) => mem.tenants.get(tenant).is_some_and(|t| {
                            t.turns
                                .contains_key(&(f.feedback.session_id.clone(), f.feedback.ordinal))
                        }),
                        Self::Pg(tx) => {
                            let turn = &f.feedback;
                            records::has_turn(
                                &mut *tx,
                                tenant,
                                &turn.session_id,
                                turn.ordinal,
                                &r.author,
                            )
                            .await?
                                // Feedback outlives a turn that the retention has removed.
                                || munarium_store_pg::session_removal::removed(
                                    &mut **tx,
                                    tenant,
                                    &turn.session_id,
                                )
                                .await?
                                .is_some()
                        }
                    };
                    if !present {
                        return Ok(false);
                    }
                }
                for name in &f.collections_searched {
                    let Some(c) = self.collection(tenant, name, true, write).await? else {
                        return Ok(false);
                    };
                    if c.withheld || (!author_read && !permitted(&c)) {
                        return Ok(false);
                    }
                }
                let mut ids = f.source_ids.clone();
                ids.extend(f.citations.iter().map(|c| c.source_id.clone()));
                Ok(!self.denied(tenant, &ids).await?)
            }
        }
    }

    pub(super) async fn page(
        &mut self,
        a: &AccessCtx,
        scope: &str,
        mut after: i64,
        limit: usize,
        batch_size: usize,
    ) -> Result<CurationPage> {
        let mut records = Vec::new();
        let mut bytes = 0;
        // A sparse page cannot trigger an unbounded scan of other users' rows.
        // An empty page can have a continuation. Never skip an unread item.
        for _ in 0..SCAN.div_ceil(batch_size) {
            let batch = self.batch(a, scope, after, batch_size as i64).await?;
            let last = batch.len() < batch_size;
            for record in batch {
                let id = record.id;
                if self.visible(a, &record, false).await? {
                    bytes += serde_json::to_vec(&record).map_err(|_| storage())?.len();
                    if records.len() == limit
                        || (!records.is_empty() && bytes > crate::body_budget::SMALL)
                    {
                        return Ok(CurationPage {
                            records,
                            next_after: Some(after),
                        });
                    }
                    records.push(record);
                }
                after = id;
            }
            if last {
                return Ok(CurationPage {
                    records,
                    next_after: None,
                });
            }
        }
        Ok(CurationPage {
            records,
            next_after: Some(after),
        })
    }
}

impl Records {
    pub(super) async fn append(
        &self,
        a: &AccessCtx,
        key: &str,
        hash: &str,
        input: Submission,
    ) -> Result<CurationRecord> {
        let tenant = &a.tenant_id;
        let mut store = Store::open(self, tenant, true).await?;
        if let Some(record) = store.replay(self, tenant, key, hash).await? {
            if record.author != a.uid || !store.visible(a, &record, false).await? {
                return Err(missing());
            }
            return Ok(record);
        }
        if let (Store::Pg(tx), Submission::Vocabulary(proposal)) = (&mut store, &input) {
            crate::vocabulary_api::check_fleet(&self.fleet, tx, &proposal.groups).await?;
        }
        let content = store.snapshot(a, input).await?;
        if let Some(RecordLink::Corrects(id) | RecordLink::Withdraws(id)) = content.link() {
            let prior = store.find(tenant, *id).await?;
            if prior.author != a.uid || !content.same_target(&prior.content) {
                return Err(missing());
            }
        }
        let mut record = CurationRecord {
            id: 0,
            author: a.uid.clone(),
            // The data plane binds the verified token subject to the supplied uid.
            // Static callers carry no token ID and assert their own names.
            author_kind: if a.jti.is_empty() {
                IdentityKind::Asserted
            } else {
                IdentityKind::Capability
            },
            created_at: chrono::Utc::now().to_rfc3339(),
            content,
        };
        if !store.visible(a, &record, true).await? {
            return Err(missing());
        }
        record.id = store.reserve(a, self.max_records).await?;
        if serde_json::to_vec(&record).map_err(|_| storage())?.len() > self.record_bytes {
            return Err(invalid("stored record exceeds the byte limit"));
        }
        store.save(self, tenant, key, hash, &record).await?;
        Ok(record)
    }
}
