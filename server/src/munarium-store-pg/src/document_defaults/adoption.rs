// SPDX-License-Identifier: Apache-2.0
//! A read-only effect estimate followed by a short conditional write.
//! No source or binding rows are locked during the review.

use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

pub const CAPABILITY: &str = "document-defaults";

/// Deployment and memory settings supplied by the operator command.
pub struct Proposal {
    pub workers: bool,
    pub expected: u32,
    pub environment: String,
    pub cache_growth: u64,
    pub cache_read_bytes: i64,
}

pub struct Review {
    state: Snapshot,
    workers: bool,
    effect: Value,
}

impl Review {
    pub fn effect(&self) -> &Value {
        &self.effect
    }
}

pub enum Decision {
    Accepted,
    Busy,
    Changed,
    Refused,
}

/// Console data excludes every tenant's counts and the decision history.
pub async fn status(
    pool: &PgPool,
    environment: &str,
) -> sqlx::Result<(bool, bool, Vec<String>, Vec<String>)> {
    sqlx::query_as::<_, (bool, bool, Vec<String>, Vec<String>)>(
        "SELECT larger_cache, larger_workers,
             ARRAY(SELECT replica_id FROM server_replica_heartbeats
                    WHERE environment_id=$1 AND expires_at>statement_timestamp()
                      AND (running_larger_workers<>larger_workers OR running_larger_cache<>larger_cache)
                    ORDER BY replica_id),
             ARRAY(SELECT replica_id FROM server_replica_heartbeats
                    WHERE environment_id=$1 AND expires_at>statement_timestamp()
                      AND (running_larger_workers IS NULL OR running_larger_cache IS NULL)
                    ORDER BY replica_id)
           FROM document_defaults WHERE singleton"
    ).bind(environment).fetch_one(pool).await
}

#[derive(Serialize, PartialEq, sqlx::FromRow)]
struct Replica {
    environment_id: String,
    replica_id: String,
    plane: String,
    version: String,
    replica_count: i32,
    capable: bool,
    pool_bytes: Option<i64>,
    worker_bytes: Option<i64>,
    running_larger_cache: Option<bool>,
    running_larger_workers: Option<bool>,
    current_identity: Option<String>,
    proposed_identity: Option<String>,
}

#[derive(PartialEq)]
struct Snapshot {
    cache: bool,
    workers: bool,
    replicas: Vec<Replica>,
    /// Servers that stopped reporting without signing off.
    unconfirmed: Vec<(String, String)>,
    jobs: Vec<(String, String)>,
}

async fn snapshot(db: &mut PgConnection, workers: bool) -> sqlx::Result<Snapshot> {
    let (cache, active) = sqlx::query_as(
        "SELECT larger_cache, larger_workers FROM document_defaults WHERE singleton",
    )
    .fetch_one(&mut *db)
    .await?;
    let jobs = if workers {
        sqlx::query_as(
            "SELECT tenant_id, job_id FROM index_build_jobs WHERE state='running' ORDER BY tenant_id, job_id",
        )
        .fetch_all(&mut *db)
        .await?
    } else {
        Vec::new()
    };
    let replicas = sqlx::query_as(
        "SELECT environment_id, replica_id, plane, version, replica_count,
                COALESCE($1 = ANY(capabilities), false) AS capable,
                document_pool_bytes AS pool_bytes, document_worker_bytes AS worker_bytes,
                running_larger_cache, running_larger_workers,
                document_worker_identity AS current_identity, document_next_identity AS proposed_identity
           FROM server_replica_heartbeats
          WHERE expires_at > statement_timestamp()
          ORDER BY environment_id, replica_id"
    ).bind(CAPABILITY).fetch_all(&mut *db).await?;
    let unconfirmed = sqlx::query_as(
        "SELECT replica_id, instance_id FROM server_replica_heartbeats
          WHERE expires_at <= statement_timestamp()
            AND expires_at > statement_timestamp() - make_interval(secs => $1::double precision)
          ORDER BY environment_id, replica_id",
    )
    .bind(crate::fleet::UNCONFIRMED_SECS as f64)
    .fetch_all(db)
    .await?;
    Ok(Snapshot {
        cache,
        workers: active,
        replicas,
        unconfirmed,
        jobs,
    })
}

fn known<T: Serialize>(v: Option<T>) -> Value {
    v.map_or_else(|| json!("unknown"), |n| json!(n))
}

async fn impact(
    db: &mut PgConnection,
    request: &Proposal,
    state: &Snapshot,
) -> sqlx::Result<Value> {
    let extra = if request.workers || state.cache {
        0
    } else {
        request.cache_growth
    };
    // One full rebuild of each currently active collection. An unchanged
    // registry (inline PDF or pinned limits) causes no change of identity.
    let profile = state
        .replicas
        .first()
        .and_then(|r| {
            Some((
                r.current_identity.as_deref()?,
                r.proposed_identity.as_deref()?,
            ))
        })
        .filter(|(before, after)| {
            state.replicas.iter().all(|r| {
                r.current_identity.as_deref() == Some(*before)
                    && r.proposed_identity.as_deref() == Some(*after)
            })
        });
    let without_active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM collections c WHERE c.status='active' AND NOT EXISTS
            (SELECT FROM index_versions v WHERE v.tenant_id=c.tenant_id
             AND v.collection_id=c.id AND v.active)",
    )
    .fetch_one(&mut *db)
    .await?;
    let mut counts = Some((0_i64, 0_i64, Some(0_u64), 0_i64));
    let mut revisions = 0_i64;
    if request.workers && !state.workers {
        counts = match profile {
            None => None,
            Some((before, after)) if before != after => {
                // The manifest holds the PDF identity. The additional slot
                // count changes the reuse profile digest, not that field.
                let before = before.split(";slots=").next().unwrap_or(before);
                let after = after.split(";slots=").next().unwrap_or(after);
                // Extract the identity once per active manifest. A manifest
                // can include a long source list. Never detoast it per binding.
                let (collections, documents, bytes, ocr, unknown): (i64, i64, Option<String>, i64, bool) =
                    sqlx::query_as(
                        "WITH profiles AS MATERIALIZED (
                             SELECT v.tenant_id, v.collection_id, v.manifest->>'extractors' AS identity
                               FROM index_versions v
                               JOIN collections c ON c.tenant_id=v.tenant_id AND c.id=v.collection_id
                              WHERE v.active AND c.status='active'
                         ), eligible AS (
                             SELECT p.tenant_id, p.collection_id, s.bytes_len, s.extraction_method,
                                    strpos(p.identity,$1)>0 AS affected,
                                    p.identity IS NULL OR
                                        (strpos(p.identity,$1)=0 AND strpos(p.identity,$2)=0) AS unknown
                               FROM profiles p
                               JOIN collection_sources b USING (tenant_id, collection_id)
                               JOIN sources s ON s.tenant_id=b.tenant_id AND s.source_id=b.source_id
                              WHERE NOT EXISTS (SELECT FROM source_retention r
                                     WHERE r.tenant_id=s.tenant_id AND r.source_id=s.source_id AND r.denied)
                         )
                         SELECT count(DISTINCT (tenant_id,collection_id)) FILTER (WHERE affected),
                                count(*) FILTER (WHERE affected),
                                CASE WHEN bool_or(affected AND bytes_len<0) THEN NULL
                                     ELSE coalesce(sum(bytes_len) FILTER (WHERE affected),0)::text END,
                                count(*) FILTER (WHERE affected AND extraction_method='ocr'),
                                coalesce(bool_or(unknown),false)
                           FROM eligible"
                    )
                    .bind(before)
                    .bind(after)
                    .fetch_one(&mut *db)
                    .await?;
                (!unknown).then_some((
                    collections,
                    documents,
                    bytes.and_then(|s| s.parse().ok()),
                    ocr,
                ))
            }
            _ => counts,
        };
    } else if extra > 0 {
        revisions = sqlx::query_scalar(
            "SELECT count(*) FROM collection_sources b
             JOIN collections c ON c.tenant_id=b.tenant_id AND c.id=b.collection_id
             JOIN sources s ON s.tenant_id=b.tenant_id AND s.source_id=b.source_id
             WHERE c.status='active' AND s.storage_backend='pg'
               AND NOT EXISTS (SELECT FROM source_retention r WHERE r.tenant_id=s.tenant_id
                               AND r.source_id=s.source_id AND r.denied)",
        )
        .fetch_one(db)
        .await?;
    }
    let docs = counts.map(|c| c.1);
    Ok(json!({
        "basis": "Current source bindings per active collection on a full next build. Actual reuse and future charges are unknown.",
        "collections_without_active_index":without_active,
        "collections":known(counts.map(|c|c.0)), "documents":known(docs),
        "bytes":known(counts.and_then(|c|c.2)), "recorded_ocr":known(counts.map(|c|c.3)),
        "paid":if docs==Some(0) {json!(0)} else {json!("unknown")},
        "extra_bytes_per_revision":extra,
        "extra_bytes_upper_bound_for_current_bindings":known(extra.checked_mul(revisions as u64))
    }))
}

fn describe(request: &Proposal, state: &Snapshot, impact: Value) -> Value {
    let mut reasons = Vec::new();
    let live = state.replicas.len();
    let expected = request.expected as usize;
    if live != expected {
        let issue = if live < expected {
            "shortfall"
        } else {
            "excess"
        };
        reasons.push(format!("replica {issue}: {live} live, {expected} expected"));
    }
    for (replica, instance) in &state.unconfirmed {
        reasons.push(format!(
            "{replica}: {instance} stopped reporting and did not sign off; confirm that it has stopped or wait {} minutes",
            crate::fleet::UNCONFIRMED_SECS / 60
        ));
    }
    let adopted = if request.workers {
        state.workers
    } else {
        state.cache
    };
    if adopted {
        reasons.push("already adopted".to_string());
    }
    for (tenant, job) in &state.jobs {
        reasons.push(format!("running build {job} for tenant {tenant}"));
    }
    let proposed = state
        .replicas
        .first()
        .and_then(|r| r.proposed_identity.as_ref());
    let mut replicas = Vec::new();
    for r in &state.replicas {
        let id = &r.replica_id;
        if r.environment_id != request.environment {
            reasons.push(format!("{id}: other environment {}", r.environment_id));
        }
        if !r.capable {
            reasons.push(format!("{id}: missing {CAPABILITY} capability"));
        }
        if request.workers && r.proposed_identity.as_ref() != proposed {
            reasons.push(format!("{id}: inconsistent proposed worker identity"));
        }
        let restart = r
            .running_larger_cache
            .zip(r.running_larger_workers)
            .map(|flags| flags != (state.cache, state.workers));
        if restart.is_none() {
            reasons.push(format!("{id}: missing running flags"));
        }
        let required = if request.workers {
            r.worker_bytes.filter(|n| *n >= 0)
        } else {
            Some(request.cache_read_bytes)
        };
        let pool = r.pool_bytes.filter(|n| *n > 0);
        if pool.is_none() {
            reasons.push(format!("{id}: missing memory pool"));
        }
        if request.workers
            && (required.is_none() || r.current_identity.is_none() || r.proposed_identity.is_none())
        {
            reasons.push(format!("{id}: missing worker profile or reservation"));
        }
        let fits = pool.zip(required).map(|(pool, needed)| pool >= needed);
        if let (true, Some(pool), Some(required)) = (request.workers, pool, required) {
            if pool < required {
                reasons.push(format!(
                    "{id}: pool {pool} bytes, one full job requires {required} bytes"
                ));
            }
        }
        let mut item = json!(r);
        item["restart_required"] = known(restart);
        item["required_bytes"] = known(required);
        item["pool_sufficient"] = known(fits);
        replicas.push(item);
    }
    json!({
        "switch":if request.workers {"larger_workers"} else {"larger_cache"},
        "larger_cache":state.cache, "larger_workers":state.workers,
        "environment":request.environment, "expected":expected, "live":live,
        "replicas":replicas,"impact":impact,"refusals":reasons
    })
}

pub async fn preview(pool: &PgPool, request: &Proposal) -> sqlx::Result<Review> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let state = snapshot(&mut tx, request.workers).await?;
    let numbers = impact(&mut tx, request, &state).await?;
    tx.commit().await?;
    let effect = describe(request, &state, numbers);
    Ok(Review {
        state,
        workers: request.workers,
        effect,
    })
}

/// Record a proposal after the command has verified the operator's digest.
/// Refuse if live readiness is missing or changed since this review.
pub async fn record(
    pool: &PgPool,
    reviewed: Review,
    actor: &str,
    review: &str,
) -> sqlx::Result<Decision> {
    let Review {
        state,
        workers,
        effect,
    } = reviewed;
    if !effect["refusals"].as_array().is_some_and(Vec::is_empty) {
        return Ok(Decision::Refused);
    }
    // The scan is complete. Use a fresh statement snapshot after the lock:
    // a claim or heartbeat may have committed while the operator's effect
    // was being counted. No upload or source table is locked for writing.
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    let lock = if workers {
        "SELECT singleton FROM document_defaults WHERE singleton FOR UPDATE SKIP LOCKED"
    } else {
        "SELECT singleton FROM document_defaults WHERE singleton FOR NO KEY UPDATE SKIP LOCKED"
    };
    if sqlx::query(lock).fetch_optional(&mut *tx).await?.is_none() {
        tx.rollback().await?;
        return Ok(Decision::Busy);
    }
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("LOCK TABLE server_replica_heartbeats IN SHARE MODE")
        .execute(&mut *tx)
        .await?;
    if snapshot(&mut tx, workers).await? != state {
        tx.rollback().await?;
        return Ok(Decision::Changed);
    }
    let update = if workers {
        "UPDATE document_defaults SET larger_workers=true WHERE singleton"
    } else {
        "UPDATE document_defaults SET larger_cache=true WHERE singleton"
    };
    sqlx::query(update).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO document_defaults_history(switch_name,operator_label,review_sha256,reviewed_effect)
         VALUES ($1,$2,$3,$4)"
    ).bind(effect["switch"].as_str()).bind(actor).bind(review).bind(&effect)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Decision::Accepted)
}
