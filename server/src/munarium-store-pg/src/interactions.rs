// SPDX-License-Identifier: Apache-2.0
//! The writer of the audit trail. One statement stores a batch of entries and
//! opens or closes their admissions.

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
    entries: impl IntoIterator<Item = Entry<'a, L>>,
    lookup: bool,
) -> sqlx::Result<()> {
    let mut query = sqlx::QueryBuilder::new(
        "WITH input(tenant_id,id,uid,session_id,request_id,plane,method,
            runbook_ref,collection_ids,token_jti,request,response,status,latency_ms,
            instance_id,route_template,created_at,admission,admitted_as,cancelled,
            application_id,grant_subject,body_links) AS (",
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
            .push_bind(item.links.map(sqlx::types::Json));
    });
    query.push(
        "), opened AS (
            INSERT INTO interaction_admissions (tenant_id,id,created_at,uid,request_id,plane,method,instance_id)
            SELECT tenant_id,id,created_at,uid,request_id,plane,method,instance_id FROM input WHERE admission
            ON CONFLICT DO NOTHING
         ), closed AS (
            DELETE FROM interaction_admissions pending USING input r
            WHERE NOT r.admission AND pending.tenant_id=r.admitted_as
              AND pending.id=r.id AND pending.created_at=r.created_at
         )
         INSERT INTO interactions
           (tenant_id,id,uid,session_id,request_id,plane,method,runbook_ref,collection_ids,
            token_jti,request,response,status,latency_ms,instance_id,route_template,created_at,
            body_links,application_id,grant_subject)
         SELECT r.tenant_id,r.id,r.uid,r.session_id,r.request_id,r.plane,r.method,r.runbook_ref,
                r.collection_ids,r.token_jti,r.request::jsonb,r.response::jsonb,r.status,r.latency_ms,r.instance_id,
                r.route_template,r.created_at,r.body_links,",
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
    query.build().execute(pool).await?;
    Ok(())
}
