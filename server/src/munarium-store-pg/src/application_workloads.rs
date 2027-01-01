// SPDX-License-Identifier: Apache-2.0
//! Workload bindings and the use count of their identity tokens. Callers map
//! the driver errors, because these may quote identifiers.
use sqlx::{PgConnection, PgExecutor, Result};
use uuid::Uuid;

/// The registration and the newest binding of one exact workload identity.
#[derive(sqlx::FromRow)]
pub struct Presented {
    pub revision: i64,
    pub state: String,
    pub mode: Option<String>,
    pub expired: bool,
    /// `None` when this identity was never bound to the application.
    pub workload_id: Option<String>,
    pub stable_id: Option<String>,
    pub authorized_party: Option<String>,
    pub unbound: bool,
    pub binding_expired: bool,
}

pub async fn find(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    issuer: &str,
    subject: &str,
) -> Result<Option<Presented>> {
    sqlx::query_as(
        "SELECT r.revision, r.state, r.registration->>'grant_kind' AS mode,
                r.expires_at<=clock_timestamp() AS expired,
                w.workload_id, w.stable_id, w.authorized_party,
                w.unbound_at IS NOT NULL AS unbound,
                coalesce(w.expires_at<=clock_timestamp(),false) AS binding_expired
         FROM application_registrations r
         LEFT JOIN application_workloads w ON w.tenant_id=r.tenant_id
           AND w.application_id=r.application_id AND w.issuer=$3 AND w.subject=$4
         WHERE r.tenant_id=$1 AND r.application_id=$2
         ORDER BY w.unbound_at DESC NULLS FIRST LIMIT 1",
    )
    .bind(tenant)
    .bind(app)
    .bind(issuer)
    .bind(subject)
    .fetch_optional(db)
    .await
}

/// Whether the binding was removed or has expired, read under the caller's
/// registration lock.
pub async fn state(
    db: impl PgExecutor<'_>,
    tenant: &str,
    workload: &str,
) -> Result<Option<(bool, bool)>> {
    sqlx::query_as(
        "SELECT unbound_at IS NOT NULL, expires_at<=clock_timestamp()
         FROM application_workloads WHERE tenant_id=$1 AND workload_id=$2",
    )
    .bind(tenant)
    .bind(workload)
    .fetch_optional(db)
    .await
}

/// The database time while this policy revision is current, otherwise none.
pub async fn policy_time(
    db: impl PgExecutor<'_>,
    tenant: &str,
    revision: i64,
    digest: &str,
) -> Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT floor(extract(epoch from clock_timestamp()))::bigint
         FROM application_grant_policies
         WHERE tenant_id=$1 AND revision=$2 AND digest=$3 FOR SHARE",
    )
    .bind(tenant)
    .bind(revision)
    .bind(digest)
    .fetch_optional(db)
    .await
}

/// The identity every workload audience of this database has to contain.
pub async fn installation(db: impl PgExecutor<'_>) -> Result<Uuid> {
    sqlx::query_scalar("SELECT installation_id FROM server_installation")
        .fetch_one(db)
        .await
}

pub struct Binding<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub stable_id: &'a str,
    pub authorized_party: Option<&'a str>,
    pub expires_at: i64,
}

pub enum Bound {
    /// The earlier binding of the same identity to this application, if any.
    Done(Option<String>),
    OtherApplication,
    TooMany,
}

/// The caller holds the registration lock. Binding the same identity again
/// replaces the earlier binding in the same transaction.
pub async fn bind(
    db: &mut PgConnection,
    tenant: &str,
    app: &str,
    workload: &str,
    binding: &Binding<'_>,
) -> Result<Bound> {
    // Another application's registration is not locked here. The unique index
    // decides between two that bind the same identity at the same time.
    let replaced: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT workload_id, application_id, expires_at<=clock_timestamp()
         FROM application_workloads
         WHERE tenant_id=$1 AND issuer=$2 AND subject=$3 AND unbound_at IS NULL FOR UPDATE",
    )
    .bind(tenant)
    .bind(binding.issuer)
    .bind(binding.subject)
    .fetch_optional(&mut *db)
    .await?;
    let replaced = match replaced {
        Some((_, owner, false)) if owner != app => return Ok(Bound::OtherApplication),
        Some((id, ..)) => {
            unbind(&mut *db, tenant, None, &id).await?;
            Some(id)
        }
        None => None,
    };
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM application_workloads WHERE tenant_id=$1 AND application_id=$2
         AND unbound_at IS NULL AND expires_at>clock_timestamp()",
    )
    .bind(tenant)
    .bind(app)
    .fetch_one(&mut *db)
    .await?;
    if live >= 2 {
        return Ok(Bound::TooMany);
    }
    let added = sqlx::query(
        "INSERT INTO application_workloads
            (tenant_id,workload_id,application_id,issuer,subject,stable_id,authorized_party,expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,to_timestamp($8))
         ON CONFLICT (tenant_id,issuer,subject) WHERE unbound_at IS NULL DO NOTHING",
    )
    .bind(tenant)
    .bind(workload)
    .bind(app)
    .bind(binding.issuer)
    .bind(binding.subject)
    .bind(binding.stable_id)
    .bind(binding.authorized_party)
    .bind(binding.expires_at as f64)
    .execute(db)
    .await?;
    Ok(if added.rows_affected() == 1 {
        Bound::Done(replaced)
    } else {
        Bound::OtherApplication
    })
}

/// `false` when the application has no such binding. Repeating is harmless.
pub async fn unbind(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: Option<&str>,
    workload: &str,
) -> Result<bool> {
    sqlx::query(
        "UPDATE application_workloads SET unbound_at=coalesce(unbound_at,clock_timestamp())
         WHERE tenant_id=$1 AND workload_id=$2 AND ($3::text IS NULL OR application_id=$3)",
    )
    .bind(tenant)
    .bind(workload)
    .bind(app)
    .execute(db)
    .await
    .map(|done| done.rows_affected() == 1)
}

pub async fn list(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
) -> Result<Vec<serde_json::Value>> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('workload_id',workload_id,'issuer',issuer,'subject',subject,
                'stable_id',stable_id,'authorized_party',authorized_party,
                'expires_at',extract(epoch from expires_at)::bigint,
                'last_used_at',last_used_at,'unbound_at',unbound_at)
         FROM application_workloads WHERE tenant_id=$1 AND application_id=$2 ORDER BY workload_id",
    )
    .bind(tenant)
    .bind(app)
    .fetch_all(db)
    .await
}

/// Count one issuance of this token. `false` when it has reached the limit.
/// `expires_at` is the last moment at which any setting accepts the token.
pub async fn use_proof(
    db: &mut PgConnection,
    tenant: &str,
    workload: &str,
    digest: &str,
    limit: i32,
    expires_at: i64,
) -> Result<bool> {
    let counted = sqlx::query(
        "INSERT INTO application_workload_proofs AS p (proof_digest,tenant_id,workload_id,uses,expires_at)
         VALUES ($1,$2,$3,1,to_timestamp($5))
         ON CONFLICT (proof_digest) DO UPDATE SET uses=p.uses+1 WHERE p.uses<$4",
    )
    .bind(digest)
    .bind(tenant)
    .bind(workload)
    .bind(limit)
    .bind(expires_at as f64)
    .execute(&mut *db)
    .await?;
    if counted.rows_affected() != 1 {
        return Ok(false);
    }
    // Keep the table small. Rows this old can no longer match a token.
    sqlx::query(
        "DELETE FROM application_workload_proofs WHERE proof_digest IN (
            SELECT proof_digest FROM application_workload_proofs
            WHERE expires_at<clock_timestamp()-interval '1 day'
            ORDER BY expires_at LIMIT 50 FOR UPDATE SKIP LOCKED)",
    )
    .execute(&mut *db)
    .await?;
    Ok(true)
}

pub async fn record_use(db: impl PgExecutor<'_>, tenant: &str, workload: &str) -> Result<()> {
    sqlx::query(
        "UPDATE application_workloads SET last_used_at=clock_timestamp()
         WHERE tenant_id=$1 AND workload_id=$2
           AND (last_used_at IS NULL OR last_used_at<=clock_timestamp()-interval '5 minutes')",
    )
    .bind(tenant)
    .bind(workload)
    .execute(db)
    .await
    .map(|_| ())
}
