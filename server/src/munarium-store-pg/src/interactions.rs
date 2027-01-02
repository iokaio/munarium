// SPDX-License-Identifier: Apache-2.0
//! The writer of the audit trail. One statement stores a batch of entries and
//! opens or closes their admissions.

use crate::audit_split::receipts::Route;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The request was admitted and has no result yet.
    Admission,
    Result,
    /// The admission ends without a result.
    Cancel,
}

pub struct Entry<'a, L> {
    pub links: Option<&'a L>,
    pub phase: Phase,
    pub tenant_id: &'a str,
    pub id: &'a str,
    pub created_at: DateTime<Utc>,
    /// The tenant of the admission, if there is one.
    pub admitted_as: Option<&'a str>,
    pub uid: &'a str,
    pub session_id: Option<&'a str>,
    pub request_id: &'a str,
    pub plane: &'a str,
    pub method: &'a str,
    pub route_template: Option<&'a str>,
    pub runbook_ref: Option<&'a str>,
    pub collection_ids: Option<&'a [String]>,
    pub token_jti: Option<&'a str>,
    /// JSON text.
    pub request: Option<&'a str>,
    pub response: Option<&'a str>,
    pub status: Option<i32>,
    pub latency_ms: i32,
    /// The application of the token and the subject of its grant, when the
    /// caller knows them.
    pub application_id: Option<&'a str>,
    pub grant_subject: Option<&'a str>,
}

/// Store entries. An entry that is already stored stays as it is, so the same
/// batch can be sent again. The error is the one of the driver: the caller
/// repeats after a lost connection and not after an entry that PostgreSQL
/// refused. `lookup` reads the application and the subject of an entry without
/// them from the record of its token.
pub async fn insert<'a, L: serde::Serialize + Sync + 'a>(
    pool: &PgPool,
    instance_id: &'a str,
    entries: impl Iterator<Item = Entry<'a, L>> + Clone,
    lookup: bool,
    route: Option<&Route>,
) -> sqlx::Result<()> {
    let check = route.map(|_| entries.clone());
    let generation = route.map_or(0, |r| r.active.generation);
    let mut query = sqlx::QueryBuilder::new(
        "WITH input(tenant_id,id,uid,session_id,request_id,plane,method,
            runbook_ref,collection_ids,token_jti,request,response,status,latency_ms,
            instance_id,route_template,created_at,admission,admitted_as,cancelled,
            application_id,grant_subject,body_links,audit_generation) AS (",
    );
    query.push_values(entries, |mut b, item| {
        b.push_bind(item.tenant_id)
            .push_bind(item.id)
            .push_bind(item.uid)
            .push_bind(item.session_id)
            .push_bind(item.request_id)
            .push_bind(item.plane)
            .push_bind(item.method)
            .push_bind(item.runbook_ref)
            .push_bind(item.collection_ids)
            .push_bind(item.token_jti)
            .push_bind(item.request)
            .push_bind(item.response)
            .push_bind(item.status)
            .push_bind(item.latency_ms)
            .push_bind(instance_id)
            .push_bind(item.route_template)
            .push_bind(item.created_at)
            .push_bind(item.phase == Phase::Admission)
            .push_bind(item.admitted_as)
            .push_bind(item.phase == Phase::Cancel)
            .push_bind(item.application_id)
            .push_bind(item.grant_subject)
            .push_bind(item.links.map(sqlx::types::Json))
            .push_bind(generation);
    });
    query.push(
        "), opened AS (
            INSERT INTO interaction_admissions (tenant_id,id,created_at,uid,request_id,plane,method,instance_id,audit_generation)
            SELECT tenant_id,id,created_at,uid,request_id,plane,method,instance_id,audit_generation FROM input WHERE admission
            ON CONFLICT DO NOTHING
         ), closed AS (
            DELETE FROM interaction_admissions pending USING input r
            WHERE NOT r.admission AND pending.tenant_id=r.admitted_as
              AND pending.id=r.id AND pending.created_at=r.created_at AND pending.audit_generation=r.audit_generation
         )
         INSERT INTO interactions
           (tenant_id,id,uid,session_id,request_id,plane,method,runbook_ref,collection_ids,
            token_jti,request,response,status,latency_ms,instance_id,route_template,created_at,
            body_links,audit_generation,application_id,grant_subject)
         SELECT r.tenant_id,r.id,r.uid,r.session_id,r.request_id,r.plane,r.method,r.runbook_ref,
                r.collection_ids,r.token_jti,r.request::jsonb,r.response::jsonb,r.status,r.latency_ms,r.instance_id,
                r.route_template,r.created_at,r.body_links,r.audit_generation,",
    );
    query.push(if lookup {
        "coalesce(r.application_id,a.application_id),
                coalesce(r.grant_subject,a.grant_subject,a.application_id)
         FROM input r LEFT JOIN access_tokens a
           ON a.tenant_id = r.tenant_id AND a.jti = r.token_jti AND a.uid = r.uid
          AND r.application_id IS NULL"
    } else {
        "r.application_id,r.grant_subject FROM input r"
    });
    query.push(" WHERE NOT r.admission AND NOT r.cancelled ON CONFLICT DO NOTHING");
    if let (Some(route), Some(check)) = (route, check) {
        let mut tx = route.begin_batch().await?;
        query.build().execute(&mut *tx).await?;
        verify_batch(&mut tx, check, generation).await?;
        tx.commit().await?;
    } else {
        query.build().execute(pool).await?;
    }
    Ok(())
}

/// A retry that encountered an existing key must prove it was the same
/// admission or the same result. A cancellation has no reply to confirm.
async fn verify_batch<'a, L: serde::Serialize + Sync + 'a>(
    conn: &mut sqlx::PgConnection,
    rows: impl Iterator<Item = Entry<'a, L>> + Clone,
    generation: i64,
) -> sqlx::Result<()> {
    let mut q=sqlx::QueryBuilder::new(
        "WITH keys(tenant_id,id,created_at,uid,request_id,plane,method,admission,status,request,response,links) AS (");
    if rows.clone().all(|r| r.phase == Phase::Cancel) {
        return Ok(());
    }
    q.push_values(rows.filter(|r| r.phase != Phase::Cancel), |mut b, r| {
        b.push_bind(r.tenant_id)
            .push_bind(r.id)
            .push_bind(r.created_at)
            .push_bind(r.uid)
            .push_bind(r.request_id)
            .push_bind(r.plane)
            .push_bind(r.method)
            .push_bind(r.phase == Phase::Admission)
            .push_bind(r.status)
            .push_bind(r.request)
            .push_bind(r.response)
            .push_bind(r.links.map(sqlx::types::Json));
    });
    q.push("), expected AS (SELECT ")
        .push_bind(generation)
        .push(
            "::bigint AS generation)
      SELECT NOT EXISTS(SELECT FROM keys k,expected g WHERE
       CASE WHEN k.admission THEN NOT EXISTS(
         SELECT FROM interaction_admissions a WHERE a.tenant_id=k.tenant_id
            AND a.id=k.id AND a.created_at=k.created_at AND a.audit_generation=g.generation
            AND a.uid=k.uid AND a.request_id=k.request_id AND a.plane=k.plane AND a.method=k.method)
       ELSE NOT EXISTS(
         SELECT FROM interactions i WHERE i.tenant_id=k.tenant_id
            AND i.id=k.id AND i.created_at=k.created_at AND i.audit_generation=g.generation
            AND i.uid=k.uid AND i.request_id=k.request_id AND i.plane=k.plane AND i.method=k.method
            AND i.status IS NOT DISTINCT FROM k.status
            AND i.request IS NOT DISTINCT FROM k.request::jsonb
            AND i.response IS NOT DISTINCT FROM k.response::jsonb
            AND i.body_links IS NOT DISTINCT FROM k.links)
       END)",
        );
    if !q.build_query_scalar::<bool>().fetch_one(conn).await? {
        return Err(sqlx::Error::Protocol(
            "audit identity or result mismatch".into(),
        ));
    }
    Ok(())
}
