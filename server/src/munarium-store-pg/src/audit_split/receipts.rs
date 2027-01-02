// SPDX-License-Identifier: Apache-2.0
//! Proof of work on the work primary. The audit primary owns the result.
//! Neither reads nor a deployment without an active pair need a receipt.
use super::{identify, snapshot, unavailable, Coverage, Pair, Snapshot};
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub struct Route {
    pub pair: Arc<Pair>,
    pub active: Coverage,
}

impl Route {
    pub async fn open(pair: Arc<Pair>) -> sqlx::Result<Self> {
        let (mut w, mut a) = tokio::try_join!(snapshot(&pair.work), snapshot(&pair.audit))?;
        let (active, other) = tokio::try_join!(identify(&mut w, true), identify(&mut a, false))?;
        if active != other {
            return Err(unavailable());
        }
        super::same_owners(&mut w, &mut a).await?;
        tokio::try_join!(w.commit(), a.commit())?;
        Ok(Self { pair, active })
    }

    pub fn destination(&self) -> &PgPool {
        if self.active.writer == self.active.work {
            &self.pair.work
        } else {
            &self.pair.audit
        }
    }

    // Serialize changes of authority against short database transactions only.
    // External I/O, including payment and body upload, happens outside this lock.
    pub async fn begin_batch(&self) -> sqlx::Result<Snapshot> {
        let mut tx = self.destination().begin().await?;
        let ok: Option<bool> = sqlx::query_scalar(
            "SELECT true FROM audit_site s JOIN audit_generations g USING(generation)
              WHERE s.ready AND s.installation=$1 AND s.epoch=$2 AND s.site=$3
                AND g.writer=s.site AND g.generation=$4 AND NOT g.sealed
              FOR SHARE OF s,g",
        )
        .bind(self.active.installation)
        .bind(self.active.epoch)
        .bind(self.active.writer)
        .bind(self.active.generation)
        .fetch_optional(&mut *tx)
        .await?;
        if ok.is_none() {
            return Err(unavailable());
        }
        Ok(tx)
    }
}

#[derive(Clone)]
pub struct Effect {
    pub coverage: Coverage,
    pub tenant: String,
    pub id: String,
    pub at: DateTime<Utc>,
}

tokio::task_local! {static EFFECT: Arc<OnceLock<Effect>>;}

pub fn scope<F: std::future::Future>(
    slot: Arc<OnceLock<Effect>>,
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    EFFECT.scope(slot, future)
}

pub fn current() -> Option<Effect> {
    EFFECT.try_with(|v| v.get().cloned()).ok().flatten()
}

/// The caller owns the transaction. A repeated immutable effect ID may
/// confirm the same decision, never replace a different one.
pub async fn record(
    conn: &mut PgConnection,
    tenant: &str,
    id: &str,
    decision: &str,
) -> sqlx::Result<()> {
    let Some(effect) = current() else {
        return Ok(());
    };
    if tenant != effect.tenant || id.is_empty() {
        return Err(unavailable());
    }
    let c = &effect.coverage;
    let saved = sqlx::query(
        "WITH active AS (
            SELECT generation FROM audit_site WHERE ready AND site=work_site
              AND installation=$1 AND epoch=$2 AND generation=$3 FOR SHARE)
         INSERT INTO audit_effect_receipts AS r
           (tenant_id,interaction_id,created_at,generation,effect_id,decision)
         SELECT $4,$5,$6,generation,$7,$8 FROM active
         ON CONFLICT (tenant_id,interaction_id,created_at,generation,effect_id)
         DO UPDATE SET decision=r.decision WHERE r.decision=excluded.decision",
    )
    .bind(c.installation)
    .bind(c.epoch)
    .bind(c.generation)
    .bind(tenant)
    .bind(effect.id)
    .bind(effect.at)
    .bind(id)
    .bind(decision)
    .execute(conn)
    .await?;
    if saved.rows_affected() != 1 {
        return Err(unavailable());
    }
    Ok(())
}

// Keep a position between scans so an unresolved admission cannot starve
// newer receipts. A restart may recheck any page without repeating work.
type Row = (DateTime<Utc>, String, String, DateTime<Utc>, i64, String);
#[derive(Default)]
pub struct Reconciler {
    after: Option<Row>,
}

impl Reconciler {
    pub async fn step(&mut self, route: &Route) -> sqlx::Result<usize> {
        let after = self.after.as_ref();
        let rows:Vec<Row>=sqlx::query_as(
            "SELECT recorded_at,tenant_id,interaction_id,created_at,generation,effect_id
             FROM audit_effect_receipts WHERE confirmed_at IS NULL AND
             ($1::timestamptz IS NULL OR
             (recorded_at,tenant_id,interaction_id,created_at,generation,effect_id)>($1,$2,$3,$4,$5,$6))
             ORDER BY recorded_at,tenant_id,interaction_id,created_at,generation,effect_id LIMIT 128"
        ).bind(after.map(|r|r.0)).bind(after.map(|r|&r.1)).bind(after.map(|r|&r.2))
        .bind(after.map(|r|r.3)).bind(after.map(|r|r.4)).bind(after.map(|r|&r.5))
        .fetch_all(&route.pair.work).await?;
        if rows.is_empty() {
            self.after = None;
            return Ok(0);
        }
        let tenants: Vec<_> = rows.iter().map(|r| r.1.as_str()).collect();
        let ids: Vec<_> = rows.iter().map(|r| r.2.as_str()).collect();
        let times: Vec<_> = rows.iter().map(|r| r.3).collect();
        let generations: Vec<_> = rows.iter().map(|r| r.4).collect();
        let mut confirmed = Vec::new();
        for (pool, site) in [
            (&route.pair.work, route.active.work),
            (&route.pair.audit, route.active.audit),
        ] {
            let done:Vec<i64>=sqlx::query_scalar(
                "SELECT r.n FROM unnest($1::text[],$2::text[],$3::timestamptz[],$4::bigint[])
                 WITH ORDINALITY r(tenant_id,id,created_at,generation,n)
                 JOIN audit_generations g ON r.generation=g.generation
                 JOIN interactions i ON i.tenant_id=r.tenant_id AND i.id=r.id
                       AND i.created_at=r.created_at AND i.audit_generation=r.generation
                 JOIN audit_site s ON s.site=$5 AND s.installation=$6 AND s.ready AND s.epoch=$7
                 WHERE i.status IS NOT NULL AND coalesce(
                   (SELECT target_site FROM audit_copies WHERE generation=r.generation AND transferred
                     AND r.created_at>=lower_at AND r.created_at<upper_at),g.owner_site)=s.site"
            ).bind(&tenants).bind(&ids).bind(&times).bind(&generations)
            .bind(site).bind(route.active.installation).bind(route.active.epoch).fetch_all(pool).await?;
            confirmed.extend(done);
        }
        // Absence of a durable result leaves work visible as unresolved.
        // Only acknowledge the exact effects in the bounded scan.
        let effects: Vec<_> = rows.iter().map(|r| r.5.as_str()).collect();
        let count = if confirmed.is_empty() {
            0
        } else {
            sqlx::query("UPDATE audit_effect_receipts e SET confirmed_at=clock_timestamp()
              FROM unnest($1::text[],$2::text[],$3::timestamptz[],$4::bigint[],$5::text[])
              WITH ORDINALITY r(tenant_id,id,created_at,generation,effect_id,n)
              WHERE r.n=ANY($6) AND e.tenant_id=r.tenant_id AND e.interaction_id=r.id
              AND e.created_at=r.created_at AND e.generation=r.generation AND e.effect_id=r.effect_id
              AND e.confirmed_at IS NULL")
              .bind(tenants).bind(ids).bind(times).bind(generations).bind(effects).bind(confirmed)
              .execute(&route.pair.work).await?.rows_affected() as usize
        };
        self.after = if rows.len() == 128 {
            rows.last().cloned()
        } else {
            None
        };
        Ok(count)
    }
}

pub async fn owner(
    pool: &PgPool,
    tenant: &str,
    uid: &str,
    jti: &str,
) -> sqlx::Result<Option<(String, String)>> {
    sqlx::query_as(
        "SELECT application_id,coalesce(grant_subject,application_id) FROM access_tokens
 WHERE tenant_id=$1 AND uid=$2 AND jti=$3 AND application_id IS NOT NULL",
    )
    .bind(tenant)
    .bind(uid)
    .bind(jti)
    .fetch_optional(pool)
    .await
}
