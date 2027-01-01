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
use sqlx::{Postgres, Transaction};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio::sync::MutexGuard;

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

#[derive(Clone, sqlx::FromRow)]
struct Collection {
    id: String,
    name: String,
    access_level: i32,
    compartments: Vec<String>,
    status: String,
    revision: i64,
    withheld: bool,
}

#[derive(Clone, sqlx::FromRow)]
struct Turn {
    uid: String,
    runbook_ref: String,
    collections_searched: Vec<String>,
    hits: sqlx::types::Json<Vec<CitationIdentity>>,
    envelope: sqlx::types::Json<Vec<StoredEnvelope>>,
}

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

// The shared problem mapper logs Storage once and returns a generic detail.
// Driver messages and details can contain entire failed records.
fn db(operation: &'static str) -> impl FnOnce(sqlx::Error) -> KernelError {
    move |error| {
        let class = match &error {
            sqlx::Error::Database(e) => e.code().unwrap_or("database".into()),
            sqlx::Error::PoolTimedOut => "pool_timeout".into(),
            sqlx::Error::PoolClosed => "pool_closed".into(),
            sqlx::Error::Io(_) => "io".into(),
            sqlx::Error::Tls(_) => "tls".into(),
            sqlx::Error::Protocol(_) => "protocol".into(),
            sqlx::Error::Decode(_) | sqlx::Error::ColumnDecode { .. } => "decode".into(),
            sqlx::Error::RowNotFound => "row_not_found".into(),
            sqlx::Error::Encode(_) => "encode".into(),
            sqlx::Error::ColumnNotFound(_)
            | sqlx::Error::ColumnIndexOutOfBounds { .. }
            | sqlx::Error::TypeNotFound { .. } => "schema".into(),
            sqlx::Error::Configuration(_) => "configuration".into(),
            sqlx::Error::InvalidArgument(_) => "invalid_argument".into(),
            sqlx::Error::WorkerCrashed => "worker_crashed".into(),
            sqlx::Error::BeginFailed | sqlx::Error::InvalidSavePointStatement => {
                "transaction".into()
            }
            _ => "driver".into(),
        };
        KernelError::Storage(format!("curation operation={operation} class={class}"))
    }
}

impl<'a> Store<'a> {
    pub(super) async fn open(records: &'a Records, tenant: &str, write: bool) -> Result<Self> {
        let Some(pool) = &records.pool else {
            return Ok(Self::Mem(records.memory.lock().await));
        };
        let mut tx = pool.begin().await.map_err(db("begin"))?;
        if write {
            // A sequence alone can let a later id commit first. Allocate under
            // this same tenant lock as the count check and idempotency claim.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('curation/' || $1,0))")
                .bind(tenant)
                .execute(&mut *tx)
                .await
                .map_err(db("lock_tenant"))?;
        } else {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(db("read_snapshot"))?;
        }
        Ok(Self::Pg(tx))
    }

    async fn turn(&mut self, tenant: &str, input: &AnswerFeedback) -> Result<Turn> {
        let turn = match self {
            Self::Pg(tx) => sqlx::query_as::<_, Turn>(
                "SELECT s.uid, s.runbook_ref, t.collections_searched, t.hits, t.envelope
                 FROM session_turns t JOIN sessions s
                 ON (s.tenant_id,s.id,s.uid)=(t.tenant_id,t.session_id,t.uid)
                 WHERE t.tenant_id=$1 AND t.session_id=$2 AND t.ordinal=$3 FOR SHARE OF s,t",
            )
            .bind(tenant)
            .bind(&input.session_id)
            .bind(input.ordinal)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db("load_turn"))?,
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
                let mut sql = String::from(
                    "SELECT c.id,c.name,c.access_level,c.compartments,c.status,
                     0::bigint AS revision,
                     collection_retention_denied(c.tenant_id,c.id,(SELECT manifest->'retention_exclusions'
                       FROM index_versions WHERE tenant_id=c.tenant_id AND collection_id=c.id AND active)) AS withheld
                     FROM collections c
                     WHERE c.tenant_id=$1 AND ");
                sql.push_str(if by_name { "c.name=$2" } else { "c.id=$2" });
                if write {
                    // Lock the parent before checking a proposal, including when
                    // no vocabulary exists yet. Its FK prevents an initial PUT
                    // racing the revision-zero case.
                    sql.push_str(if by_name {
                        " FOR SHARE OF c"
                    } else {
                        " FOR UPDATE OF c"
                    });
                }
                let mut row = sqlx::query_as::<_, Collection>(&sql)
                    .bind(tenant)
                    .bind(key)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(db("load_collection"))?;
                if let Some(collection) = row.as_mut().filter(|_| write && !by_name) {
                    collection.revision = sqlx::query_scalar(
                        "SELECT revision FROM collection_vocabularies
                         WHERE tenant_id=$1 AND collection_id=$2 FOR SHARE",
                    )
                    .bind(tenant)
                    .bind(key)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(db("load_revision"))?
                    .unwrap_or(0);
                }
                Ok(row)
            }
        }
    }

    async fn denied(&mut self, tenant: &str, ids: &[String]) -> Result<bool> {
        match self {
            Self::Mem(mem) => Ok(mem
                .tenants
                .get(tenant)
                .is_some_and(|t| ids.iter().any(|id| t.denied.contains(id)))),
            Self::Pg(tx) => sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM source_retention
                 WHERE tenant_id=$1 AND source_id=ANY($2) AND denied)",
            )
            .bind(tenant)
            .bind(ids)
            .fetch_one(&mut **tx)
            .await
            .map_err(db("check_retention")),
        }
    }

    async fn find(&mut self, tenant: &str, id: i64) -> Result<CurationRecord> {
        let record = match self {
            Self::Mem(mem) => mem
                .tenants
                .get(tenant)
                .and_then(|t| t.records.get(&id))
                .cloned(),
            Self::Pg(tx) => sqlx::query_scalar::<_, sqlx::types::Json<CurationRecord>>(
                "SELECT record FROM curation_records WHERE tenant_id=$1 AND id=$2",
            )
            .bind(tenant)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db("find_record"))?
            .map(|r| r.0),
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
                let sql = if own_only {
                    "SELECT record FROM curation_records
                     WHERE tenant_id=$1 AND kind=$2 AND id>$3 AND author=$5
                     ORDER BY id LIMIT $4"
                } else {
                    "SELECT record FROM curation_records
                     WHERE tenant_id=$1 AND kind=$2 AND id>$3 ORDER BY id LIMIT $4"
                };
                let mut query = sqlx::query_scalar::<_, sqlx::types::Json<CurationRecord>>(sql)
                    .bind(tenant)
                    .bind(scope)
                    .bind(after)
                    .bind(limit);
                if own_only {
                    query = query.bind(&a.uid);
                }
                Ok(query
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(db("list_records"))?
                    .into_iter()
                    .map(|r| r.0)
                    .collect())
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
            Self::Pg(tx) => {
                sqlx::query(
                    "SELECT pg_advisory_xact_lock(
                     hashtextextended('command-recovery/' || $1 || '/' || $2,0))",
                )
                .bind(tenant)
                .bind(key)
                .execute(&mut **tx)
                .await
                .map_err(db("lock_key"))?;
                let row: Option<(String, Option<String>)> = sqlx::query_as(
                    "SELECT request_hash,response_body FROM command_receipts
                     WHERE tenant_id=$1 AND key=$2
                     UNION ALL SELECT request_hash,response_body FROM idempotency_keys
                     WHERE tenant_id=$1 AND key=$2",
                )
                .bind(tenant)
                .bind(key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db("load_receipt"))?;
                match row {
                    Some((h, Some(id))) if h == hash => Some(id),
                    Some(_) => return Err(KernelError::IdempotencyMismatch),
                    None => None,
                }
            }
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
            Self::Pg(tx) => {
                let n: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM curation_records WHERE tenant_id=$1 AND author=$2",
                )
                .bind(&a.tenant_id)
                .bind(&a.uid)
                .fetch_one(&mut **tx)
                .await
                .map_err(db("count_records"))?;
                if n as usize >= max {
                    return Err(full());
                }
                sqlx::query_scalar("SELECT nextval('curation_record_ids')")
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(db("allocate_id"))
            }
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
        let id = r.id.to_string();
        match self {
            Self::Mem(mut mem) => {
                let t = mem.tenants.get_mut(tenant).ok_or_else(storage)?;
                records.idempotency.store(tenant, key, hash, &id).await;
                t.last_id = r.id;
                t.records.insert(r.id, r.clone());
            }
            Self::Pg(mut tx) => {
                let (session, ordinal, collection) = match &r.content {
                    RecordContent::Answer(f) => {
                        (Some(&f.feedback.session_id), Some(f.feedback.ordinal), None)
                    }
                    RecordContent::Vocabulary(v) => (None, None, Some(&v.collection_id)),
                };
                sqlx::query(
                    "INSERT INTO curation_records
                    (tenant_id,id,author,kind,session_id,ordinal,collection_id,record)
                    VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
                )
                .bind(tenant)
                .bind(r.id)
                .bind(&r.author)
                .bind(r.content.scope())
                .bind(session)
                .bind(ordinal)
                .bind(collection)
                .bind(sqlx::types::Json(r))
                .execute(&mut *tx)
                .await
                .map_err(db("insert_record"))?;
                let inserted = sqlx::query(
                    "INSERT INTO idempotency_keys
                    (tenant_id,key,request_hash,response_body,status_code)
                    VALUES($1,$2,$3,$4,200) ON CONFLICT DO NOTHING",
                )
                .bind(tenant)
                .bind(key)
                .bind(hash)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db("insert_receipt"))?;
                if inserted.rows_affected() != 1 {
                    return Err(KernelError::IdempotencyMismatch);
                }
                tx.commit().await.map_err(db("commit"))?;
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
                for e in t.envelope.0 {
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
                    citations: t.hits.0,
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
                        Self::Pg(tx) => sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM session_turns
                         WHERE tenant_id=$1 AND session_id=$2 AND ordinal=$3 AND uid=$4)",
                        )
                        .bind(tenant)
                        .bind(&f.feedback.session_id)
                        .bind(f.feedback.ordinal)
                        .bind(&r.author)
                        .fetch_one(&mut **tx)
                        .await
                        .map_err(db("check_turn"))?,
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
    ) -> Result<CurationPage> {
        let mut records = Vec::new();
        let mut bytes = 0;
        // A sparse page cannot trigger an unbounded scan of other users' rows.
        // An empty page can have a continuation. Never skip an unread item.
        for _ in 0..8 {
            let batch = self.batch(a, scope, after, 32).await?;
            let last = batch.len() < 32;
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
