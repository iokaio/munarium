// SPDX-License-Identifier: Apache-2.0
//! Answers that a reviewer may certify, and the exact evidence behind them.
//! Callers map the driver errors, because a conflict of two writers is an
//! expected result here.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgExecutor, PgPool, Postgres, Result, Transaction};

/// A transaction that reads one snapshot. Owner writes lock evidence and then
/// invalidate the answer by trigger, so this gives up the inverse lock order
/// before the usual deadlock detector runs.
pub async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout='250ms'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Makes the transaction serializable. Only before its first query.
pub async fn serializable(db: impl PgExecutor<'_>) -> Result<()> {
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .execute(db)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct Record {
    pub id: i64,
    pub author: String,
    pub session_id: Option<String>,
    pub runbook_ref: Option<String>,
    pub collections: Vec<String>,
    pub claim_ids: Vec<String>,
    pub state: String,
    pub contents: Option<Value>,
    pub reviewer: Option<String>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

/// These answers without their contents.
pub async fn list(db: impl PgExecutor<'_>, tenant: &str, ids: &[i64]) -> Result<Vec<Record>> {
    sqlx::query_as(
        "SELECT id,author,session_id,runbook_ref,collections,claim_ids,
          state,NULL::jsonb AS contents,reviewer,reviewed_at,created_at,ended_at
          FROM certified_answers WHERE tenant_id=$1 AND id=ANY($2)",
    )
    .bind(tenant)
    .bind(ids)
    .fetch_all(db)
    .await
}

/// What a reviewer may see.
pub struct Reader<'a> {
    pub level: i32,
    pub compartments: &'a [String],
    pub all_compartments: bool,
    /// `None` permits every runbook.
    pub runbooks: Option<&'a [String]>,
}

/// Answers for review after the ID `after`, without their contents. The
/// statement applies all limits of the reader before it counts rows.
pub async fn page(
    db: impl PgExecutor<'_>,
    tenant: &str,
    after: i64,
    reader: &Reader<'_>,
    rows: i64,
) -> Result<Vec<Record>> {
    sqlx::query_as(
        "SELECT id,author,session_id,runbook_ref,collections,claim_ids,
        state,NULL::jsonb AS contents,reviewer,reviewed_at,created_at,ended_at
        FROM certified_answers z WHERE tenant_id=$1 AND id>$2
        AND (reviewed_at IS NOT NULL OR state='candidate')
        AND ($3 OR cardinality(claim_ids)=0)
        AND (runbook_ref IS NULL OR $4::text[] IS NULL OR split_part(runbook_ref,'@',1)=ANY($4))
        AND NOT EXISTS(SELECT FROM unnest(z.collections) x(id)
            WHERE NOT EXISTS(SELECT FROM collections c WHERE c.tenant_id=$1 AND c.id=x.id AND c.status='active'
                AND c.access_level<=$5 AND ($3 OR c.compartments <@ $6::text[])))
        ORDER BY id LIMIT $7",
    )
    .bind(tenant)
    .bind(after)
    .bind(reader.all_compartments)
    .bind(reader.runbooks)
    .bind(reader.level)
    .bind(reader.compartments)
    .bind(rows)
    .fetch_all(db)
    .await
}

/// How many of these collections are active and visible to the reader.
pub async fn visible_collections(
    db: impl PgExecutor<'_>,
    tenant: &str,
    collections: &[String],
    reader: &Reader<'_>,
) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM collections WHERE tenant_id=$1
            AND id=ANY($2) AND status='active' AND access_level<=$3
            AND ($4 OR compartments <@ $5::text[])",
    )
    .bind(tenant)
    .bind(collections)
    .bind(reader.level)
    .bind(reader.all_compartments)
    .bind(reader.compartments)
    .fetch_one(db)
    .await
}

/// Waits for all readers of this answer, then locks its row.
pub async fn for_update(db: impl PgExecutor<'_>, tenant: &str, id: i64) -> Result<Option<Record>> {
    sqlx::query_as(
        "WITH candidate AS MATERIALIZED (
                SELECT id, pg_advisory_xact_lock(
                    hashtextextended('certified-answer/' || tenant_id || '/' || id, 0)),
                    (SELECT set_config(name, least(nullif(setting::int, 0), 2000)::text, true)
                     FROM pg_settings WHERE name='idle_in_transaction_session_timeout')
                FROM certified_answers WHERE tenant_id=$1 AND id=$2
            )
            SELECT a.* FROM certified_answers a JOIN candidate USING (id)
            WHERE a.tenant_id=$1 FOR UPDATE OF a",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(db)
    .await
}

/// The certified answer to a question, with a shared lock.
///
/// Row locks alone let new readers join ahead of a waiting withdrawal. This
/// queues on the same key as [`for_update`] before it locks the row. The row
/// lock still detects an edit since the snapshot of the transaction. Both
/// queue holders cap idle time at two seconds in case a client disappears,
/// and keep any shorter limit set by the operator.
pub async fn certified(
    db: impl PgExecutor<'_>,
    tenant: &str,
    key: &str,
    rule: &str,
) -> Result<Option<Record>> {
    sqlx::query_as(
        "WITH candidate AS MATERIALIZED (
                SELECT id, pg_advisory_xact_lock_shared(
                    hashtextextended('certified-answer/' || tenant_id || '/' || id, 0)),
                    (SELECT set_config(name, least(nullif(setting::int, 0), 2000)::text, true)
                     FROM pg_settings WHERE name='idle_in_transaction_session_timeout')
                FROM certified_answers
                WHERE tenant_id=$1 AND match_key=$2 AND rule=$3 AND state='certified'
            )
            SELECT a.* FROM certified_answers a JOIN candidate USING (id)
            WHERE a.tenant_id=$1 FOR SHARE OF a",
    )
    .bind(tenant)
    .bind(key)
    .bind(rule)
    .fetch_optional(db)
    .await
}

/// A new candidate. Its identity, collections and claims are those of the
/// record.
pub struct Candidate<'a> {
    pub record: &'a Record,
    pub sources: &'a [String],
    pub rule: &'a str,
    pub key: &'a str,
    pub contents: &'a Value,
}

/// False when the tenant holds `max_records` answers with contents already.
pub async fn add(
    db: impl PgExecutor<'_>,
    tenant: &str,
    new: &Candidate<'_>,
    max_records: i64,
) -> Result<bool> {
    let inserted = sqlx::query("INSERT INTO certified_answers(tenant_id,author,session_id,runbook_ref,collections,source_ids,claim_ids,rule,match_key,contents)
            SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10
            WHERE (SELECT count(*) FROM certified_answers WHERE tenant_id=$1 AND contents IS NOT NULL)<$11")
        .bind(tenant)
        .bind(&new.record.author)
        .bind(&new.record.session_id)
        .bind(&new.record.runbook_ref)
        .bind(&new.record.collections)
        .bind(new.sources)
        .bind(&new.record.claim_ids)
        .bind(new.rule)
        .bind(new.key)
        .bind(new.contents)
        .bind(max_records)
        .execute(db)
        .await?;
    Ok(inserted.rows_affected() > 0)
}

/// Certifies or withdraws an answer and returns it.
pub async fn decide(
    db: impl PgExecutor<'_>,
    tenant: &str,
    id: i64,
    contents: Value,
    certify: bool,
    actor: &Actor<'_>,
) -> Result<Record> {
    sqlx::query_as(
        "UPDATE certified_answers SET contents=$3,
                state=CASE WHEN $4 THEN 'certified' ELSE 'withdrawn' END,
                reviewer=CASE WHEN $4 THEN $5 ELSE reviewer END,
                reviewer_kind=CASE WHEN $4 THEN $6 ELSE reviewer_kind END,
                reviewed_at=CASE WHEN $4 THEN clock_timestamp() ELSE reviewed_at END,
                ended_at=CASE WHEN $4 THEN NULL ELSE clock_timestamp() END
                WHERE tenant_id=$1 AND id=$2 RETURNING *",
    )
    .bind(tenant)
    .bind(id)
    .bind(contents)
    .bind(certify)
    .bind(actor.uid)
    .bind(actor.kind)
    .fetch_one(db)
    .await
}

/// Erases the contents of an answer whose evidence changed.
pub async fn invalidate(db: impl PgExecutor<'_>, tenant: &str, id: i64) -> Result<()> {
    sqlx::query("UPDATE certified_answers SET contents=NULL,state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
                WHERE tenant_id=$1 AND id=$2")
        .bind(tenant)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Erases all answers that use this collection.
pub async fn invalidate_collection(
    db: impl PgExecutor<'_>,
    tenant: &str,
    collection: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE certified_answers SET contents=NULL,state='invalid'
           WHERE tenant_id=$1 AND $2=ANY(collections) AND state IN ('candidate','certified')",
    )
    .bind(tenant)
    .bind(collection)
    .execute(db)
    .await?;
    Ok(())
}

/// How many of these collections have certified answers turned on.
pub async fn enabled(db: impl PgExecutor<'_>, tenant: &str, collections: &[String]) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM certified_answer_settings
             WHERE tenant_id=$1 AND collection_id=ANY($2) AND enabled",
    )
    .bind(tenant)
    .bind(collections)
    .fetch_one(db)
    .await
}

pub async fn set_enabled(
    db: impl PgExecutor<'_>,
    tenant: &str,
    collection: &str,
    enabled: bool,
    actor: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO certified_answer_settings(tenant_id,collection_id,enabled,actor)
        VALUES($1,$2,$3,$4) ON CONFLICT(tenant_id,collection_id) DO UPDATE
        SET enabled=excluded.enabled,actor=excluded.actor,changed_at=clock_timestamp()
        WHERE certified_answer_settings.enabled<>excluded.enabled",
    )
    .bind(tenant)
    .bind(collection)
    .bind(enabled)
    .bind(actor)
    .execute(db)
    .await?;
    Ok(())
}

/// Who did something, and how the Server knows it.
pub struct Actor<'a> {
    pub uid: &'a str,
    pub kind: &'a str,
}

pub async fn audit(
    db: impl PgExecutor<'_>,
    tenant: &str,
    id: Option<i64>,
    actor: &Actor<'_>,
    action: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO certified_answer_events(tenant_id,answer_id,actor,actor_kind,action) VALUES($1,$2,$3,$4,$5)")
        .bind(tenant)
        .bind(id)
        .bind(actor.uid)
        .bind(actor.kind)
        .bind(action)
        .execute(db)
        .await?;
    Ok(())
}

/// The history of an answer without its reads.
pub async fn history(db: impl PgExecutor<'_>, tenant: &str, id: i64) -> Result<Vec<Value>> {
    sqlx::query_scalar("SELECT jsonb_build_object('actor',actor,'actor_kind',actor_kind,'action',action,'at',at)
          FROM certified_answer_events WHERE tenant_id=$1 AND answer_id=$2 AND action<>'read' ORDER BY event_id")
        .bind(tenant)
        .bind(id)
        .fetch_all(db)
        .await
}

/// One reuse of a certified answer.
pub struct Use<'a> {
    pub answer: i64,
    pub uid: &'a str,
    pub session: Option<&'a str>,
    pub runbook: Option<&'a str>,
    pub collections: &'a [&'a String],
}

pub async fn record_use(db: impl PgExecutor<'_>, tenant: &str, usage: &Use<'_>) -> Result<()> {
    sqlx::query("INSERT INTO certified_answer_usage(tenant_id,answer_id,uid,session_id,runbook_ref,collections)
            VALUES($1,$2,$3,$4,$5,$6)")
        .bind(tenant)
        .bind(usage.answer)
        .bind(usage.uid)
        .bind(usage.session)
        .bind(usage.runbook)
        .bind(usage.collections)
        .execute(db)
        .await?;
    Ok(())
}

/// One passage at the exact index version that the answer used. `body` is empty
/// if PostgreSQL does not hold the passage and the answer did not use its text.
#[derive(Serialize, Deserialize, sqlx::FromRow)]
pub struct Passage {
    pub collection_id: String,
    pub index_version: String,
    pub source_id: String,
    pub source_path: String,
    pub source_hash: String,
    pub chunk_id: String,
    pub body: String,
}

/// The passages with these IDs. A version with its passages only in the parts of
/// its index gives them without their text.
pub async fn passages(
    db: impl PgExecutor<'_>,
    tenant: &str,
    collection: &str,
    index_version: &str,
    chunks: &[String],
) -> Result<Vec<Passage>> {
    sqlx::query_as(
        "SELECT k.collection_id,$3::text AS index_version,k.source_id,
                    s.filename AS source_path,k.source_hash,k.chunk_id,k.text AS body
                    FROM collection_chunks k JOIN sources s USING(tenant_id,source_id)
                    WHERE k.tenant_id=$1 AND k.collection_id=$2 AND k.chunk_id=ANY($4)
                      AND k.index_version_id=ANY(ARRAY[$3,(SELECT passage_base($1,$3))])
                      AND (k.index_version_id=$3 OR NOT EXISTS (
                          SELECT FROM index_version_replaced r
                           WHERE r.tenant_id=$1 AND r.index_version_id=$3 AND r.source_id=k.source_id))
                      AND NOT EXISTS (SELECT FROM index_passage_places w
                                       WHERE w.tenant_id=$1 AND w.index_version_id=$3)
         UNION ALL
         SELECT v.collection_id,v.id,f.source_id,s.filename,f.source_hash,c.chunk_id,''
           FROM unnest($4::text[]) AS c(chunk_id)
           JOIN index_versions v ON v.tenant_id=$1 AND v.id=$3 AND v.collection_id=$2
           JOIN index_passage_places w ON w.tenant_id=$1 AND w.index_version_id=v.id
           JOIN index_filter_sources f ON f.tenant_id=$1 AND f.index_version_id=v.id
            AND f.source_id=regexp_replace(c.chunk_id,'#(0|[1-9][0-9]*)$','')
            AND f.passages>substring(c.chunk_id FROM '#([0-9]{1,10})$')::bigint
           JOIN sources s ON s.tenant_id=$1 AND s.source_id=f.source_id
          ORDER BY chunk_id",
    )
    .persistent(crate::session::named())
    .bind(tenant)
    .bind(collection)
    .bind(index_version)
    .bind(chunks)
    .fetch_all(db)
    .await
}

/// Locks the passages that are still unchanged and returns one stamp for each.
pub async fn lock_passages(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    passages: &[Passage],
) -> Result<Vec<Value>> {
    if passages.is_empty() {
        return Ok(Vec::new());
    }
    // The join to a JSON recordset alone cannot prune partitions at plan time.
    // Pass the same keys separately and plan with the values on every call.
    let keys: std::collections::BTreeSet<_> =
        passages.iter().map(|p| p.collection_id.as_str()).collect();
    let passages_json = json!(passages);
    let mut stamps: Vec<Value> = sqlx::query_scalar(include_str!("certified_answers/passages.sql"))
        .persistent(crate::session::named())
        .bind(tenant)
        .bind(&passages_json)
        .bind(keys.into_iter().collect::<Vec<_>>())
        .fetch_all(&mut *db)
        .await?;
    if stamps.len() < passages.len() {
        let in_parts = sqlx::query_scalar(include_str!("certified_answers/passages_in_parts.sql"))
            .bind(tenant)
            .bind(&passages_json)
            .fetch_all(db)
            .await?;
        stamps.extend::<Vec<Value>>(in_parts);
    }
    Ok(stamps)
}

/// Locks the collections and returns a stamp and the governance policy of
/// each. The stamps contain row versions, so that they also show a change that
/// was followed by a restoration.
pub async fn lock_collections(
    db: impl PgExecutor<'_>,
    tenant: &str,
    collections: &[String],
) -> Result<Vec<(Value, Option<Value>)>> {
    sqlx::query_as(
            "SELECT jsonb_build_array(c.id,c.xmin::text,c.shape_ref,c.access_level,c.compartments,
                a.xmin::text, g.revision, b.revision, v.revision, i.id, i.xmin::text),g.policy
             FROM collections c JOIN certified_answer_settings a ON a.tenant_id=c.tenant_id AND a.collection_id=c.id AND a.enabled
             LEFT JOIN LATERAL (SELECT revision,policy FROM collection_governance
                WHERE tenant_id=c.tenant_id AND collection_id=c.id ORDER BY revision DESC LIMIT 1) g ON true
             LEFT JOIN collection_inference_bindings b ON b.tenant_id=c.tenant_id AND b.collection_id=c.id
             LEFT JOIN collection_vocabularies v ON v.tenant_id=c.tenant_id AND v.collection_id=c.id
             LEFT JOIN index_versions i ON i.tenant_id=c.tenant_id AND i.collection_id=c.id AND i.active
             WHERE c.tenant_id=$1 AND c.id=ANY($2) AND c.status='active'
                AND NOT collection_retention_denied($1,c.id,i.manifest->'retention_exclusions')
             ORDER BY c.id FOR SHARE OF c,a",
    )
    .bind(tenant)
    .bind(collections)
    .fetch_all(db)
    .await
}

/// Locks a claim that is still the accepted one and returns its stamp.
pub async fn lock_claim(
    db: impl PgExecutor<'_>,
    tenant: &str,
    id: &str,
    version: &str,
    seq: i64,
) -> Result<Option<Value>> {
    sqlx::query_scalar("SELECT jsonb_build_array(c.xmin::text,m.xmin::text,h.current_seq)
                FROM claims c JOIN memory_versions m ON (m.tenant_id,m.id)=(c.tenant_id,c.version_id)
                JOIN lineage_heads h ON (h.tenant_id,h.lineage_root_id)=(m.tenant_id,m.lineage_root_id)
                WHERE c.tenant_id=$1 AND c.id=$2 AND c.version_id=$3 AND c.seq=$4 AND c.status='accepted'
                 AND NOT EXISTS(SELECT FROM claims d WHERE d.tenant_id=$1 AND d.version_id=c.version_id
                     AND d.subject=c.subject AND d.key=c.key AND d.status='disputed'
                     AND NOT EXISTS(SELECT FROM claims next WHERE next.tenant_id=$1 AND next.supersedes_id=d.id))
                 AND m.status='active' AND NOT EXISTS (SELECT FROM claims s WHERE s.tenant_id=$1 AND s.supersedes_id=c.id)
                 FOR SHARE OF c,m,h")
        .bind(tenant)
        .bind(id)
        .bind(version)
        .bind(seq)
        .fetch_optional(db)
        .await
}

/// Locks the session, its first turn and its runbook while the session of this
/// user is still usable, and returns their stamp. `idle_seconds` 0 means that
/// a session never becomes idle.
pub async fn lock_turn(
    db: impl PgExecutor<'_>,
    tenant: &str,
    session: &str,
    uid: &str,
    runbook: Option<&str>,
    idle_seconds: f64,
) -> Result<Option<Value>> {
    sqlx::query_scalar("SELECT jsonb_build_array(t.xmin::text,r.xmin::text)
                FROM sessions s JOIN session_turns t ON (t.tenant_id,t.session_id,t.uid)=(s.tenant_id,s.id,s.uid)
                JOIN runbooks r ON (r.tenant_id,r.runbook_ref)=(s.tenant_id,s.runbook_ref)
                WHERE s.tenant_id=$1 AND s.id=$2 AND s.uid=$3 AND s.runbook_ref=$4 AND t.ordinal=1
                AND r.status='active' AND s.state<>'expired' AND (s.state<>'open' OR $5::float8=0 OR
                    COALESCE(s.last_turn_at,s.created_at)>=clock_timestamp()-make_interval(secs=>$5))
                FOR SHARE OF s,t,r")
        .bind(tenant)
        .bind(session)
        .bind(uid)
        .bind(runbook)
        .bind(idle_seconds)
        .fetch_optional(db)
        .await
}
