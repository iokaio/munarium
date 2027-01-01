// SPDX-License-Identifier: Apache-2.0
//! Transactional state for two-person console operations.
use crate::{storage_err, tenant_query};
use munarium_core::{sources::SourceKey, KernelError, Result};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Request {
    pub id: Uuid,
    pub request: Value,
    pub digest: String,
    pub outcome: String,
    pub receipt: Option<Value>,
    pub live: bool,
}

/// The newest requests that one list shows.
pub const RECENT: i64 = 100;

pub async fn recent(pool: &PgPool, tenant: &str) -> Result<Vec<Request>> {
    tenant_query(
        "SELECT id, request, digest, outcome, receipt, expires_at > clock_timestamp() AS live
            FROM console_approvals",
        tenant,
    )
    .push(" ORDER BY created_at DESC, id DESC LIMIT ")
    .push_bind(RECENT)
    .build_query_as()
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

pub async fn get(db: &mut PgConnection, tenant: &str, id: Uuid) -> Result<Request> {
    tenant_query(
        "SELECT id, request, digest, outcome, receipt, expires_at > clock_timestamp() AS live
            FROM console_approvals",
        tenant,
    )
    .push(" AND id=$2 FOR UPDATE")
    .build_query_as()
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(storage_err)?
    .ok_or_else(|| KernelError::NotFound {
        kind: "approval",
        id: id.to_string(),
    })
}

pub async fn file(
    db: &mut PgConnection,
    tenant: &str,
    id: Uuid,
    request: &Value,
    digest: &str,
    expiry: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO console_approvals(tenant_id,id,request,digest,expires_at)
        VALUES($1,$2,$3,$4,to_timestamp($5))",
    )
    .bind(tenant)
    .bind(id)
    .bind(request)
    .bind(digest)
    .bind(expiry as f64)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Test the deadline a second time at commit, after any waits for the
/// target locks. A false result requires rolling back the entire operation.
pub async fn finish(
    db: &mut PgConnection,
    tenant: &str,
    id: Uuid,
    outcome: &str,
    receipt: &Value,
) -> Result<bool> {
    let changed = tenant_query(
        "UPDATE console_approvals SET outcome=$3, receipt=$4",
        tenant,
    )
    .push(" AND id=$2 AND outcome='pending' AND expires_at>clock_timestamp()")
    .build()
    .bind(id)
    .bind(outcome)
    .bind(receipt)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(changed.rows_affected() == 1)
}

/// Remember only the verified directory fields needed to reevaluate grants.
/// The session handle is never stored here. Direct OIDC already has its own
/// session-scoped mapping inputs.
pub async fn observe(
    pool: &PgPool,
    environment: &str,
    handle_digest: &str,
    claims: &Value,
) -> Result<()> {
    // A refresh can remove the very last grant, so the tenant is unknown
    // here. Bind the observation to the live handle and verified identity
    // within this fleet. Never associate a proxy token with a direct login.
    sqlx::query("UPDATE console_sessions s SET approval_inputs=$3
         FROM console_fleet_mode f
         WHERE f.environment_id=$1 AND f.mode='enabled' AND s.fleet_environment=f.environment_id
           AND s.fleet_epoch=f.epoch AND s.handle_digest=$2 AND s.auth_kind='proxy'
           AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp()
           AND NOT EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id=s.session_id)
           AND s.issuer=($3::jsonb->>'iss') AND s.subject=($3::jsonb->>'sub')
           AND s.approval_inputs IS DISTINCT FROM $3
           AND (s.approval_inputs IS NULL OR (s.approval_inputs->>'iat')::bigint <= ($3::jsonb->>'iat')::bigint)")
        .bind(environment).bind(handle_digest).bind(claims).execute(pool).await.map_err(storage_err)?;
    Ok(())
}

pub async fn identity(
    db: &mut PgConnection,
    tenant: &str,
    session: &str,
    env: &str,
    idle: i64,
    max: i64,
    direct: bool,
) -> Result<Option<Value>> {
    sqlx::query_scalar::<_,Option<Value>>("SELECT COALESCE(i.mapping_inputs,s.approval_inputs)
        FROM console_sessions s LEFT JOIN console_oidc_identities i USING(session_id)
        WHERE s.tenant_id=$1 AND s.session_id=$2 AND s.fleet_environment=$3
          AND s.auth_kind='proxy' AND (i.session_id IS NOT NULL)=$6
          AND s.issuer=(COALESCE(i.mapping_inputs,s.approval_inputs)->>'iss')
          AND s.subject=(COALESCE(i.mapping_inputs,s.approval_inputs)->>'sub')
          AND s.revoked_at IS NULL AND s.role IN ('view','mgmt')
          AND s.expires_at>clock_timestamp()
          AND s.last_seen_at+make_interval(secs=>LEAST(s.idle_secs,$4)::double precision)>clock_timestamp()
          AND s.created_at+make_interval(secs=>$5::bigint::double precision)>clock_timestamp()
          AND s.fleet_epoch=(SELECT epoch FROM console_fleet_mode WHERE environment_id=$3 AND mode='enabled')
        FOR UPDATE OF s")
        .bind(tenant).bind(session).bind(env).bind(idle).bind(max).bind(direct)
        .fetch_optional(db).await.map(Option::flatten).map_err(storage_err)
}

pub struct Decision<'a> {
    pub tenant: &'a str,
    pub instance: &'a str,
    pub session: &'a str,
    pub issuer: &'a str,
    pub subject: &'a str,
    pub direct: bool,
    pub id: Uuid,
    pub action: &'a str,
}

pub async fn audit(db: &mut PgConnection, event: Decision<'_>) -> Result<()> {
    let id = Uuid::now_v7();
    sqlx::query("WITH recorded AS (
        INSERT INTO console_actions(tenant_id,id,at,instance_id,session_id,auth_kind,issuer,subject,product,action,decision_id,outcome)
        VALUES($1,$2,clock_timestamp(),$3,$4,'proxy',$5,$6,'server',$7,$8,'unknown')
        RETURNING tenant_id,id)
        INSERT INTO console_oidc_actions(tenant_id,id) SELECT tenant_id,id FROM recorded WHERE $9")
        .bind(event.tenant).bind(id).bind(event.instance).bind(event.session).bind(event.issuer).bind(event.subject)
        .bind(event.action).bind(event.id.to_string()).bind(event.direct)
        .execute(&mut *db).await.map_err(storage_err)?;
    tenant_query(
        "UPDATE console_actions SET outcome='ok', duration_ms=0",
        event.tenant,
    )
    .push(" AND id=$2")
    .build()
    .bind(id)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

pub enum Target<'a> {
    New,
    Source(&'a str),
    Promotion(&'a str),
    Activation(&'a str, &'a str),
    Token(&'a str),
    Session(&'a str),
    Application(&'a str),
}

/// The active versions of a shape and the requested one, as (id, active,
/// row version). Collection indexes of the same shape are separate.
pub async fn shape_versions(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    shape: &str,
    index: &str,
) -> Result<Vec<(String, bool, String)>> {
    tenant_query("SELECT id,active,xmin::text FROM index_versions", tenant)
        .push(
            " AND shape_ref=$2 AND collection_id IS NULL AND (active OR id=$3)
            ORDER BY id FOR UPDATE",
        )
        .build_query_as()
        .bind(shape)
        .bind(index)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage_err)
}

/// Record row versions rather than copying protected target contents into
/// the proposal. All changes use the same transaction as the comparison.
pub async fn version(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    target: Target<'_>,
) -> Result<Value> {
    let missing = || KernelError::InvalidInput("approval target unavailable".into());
    Ok(match target {
        Target::New => Value::Null,
        Target::Source(path) => {
            let source = SourceKey::new(tenant, path, "")?;
            crate::source_retention::lock_source(tx, tenant, path).await?;
            let original: Option<String> = tenant_query("SELECT xmin::text FROM sources", tenant)
                .push(" AND source_id=$2 FOR UPDATE")
                .build_query_scalar()
                .bind(source.source_id())
                .fetch_optional(&mut **tx)
                .await
                .map_err(storage_err)?;
            let retention: Option<String> =
                tenant_query("SELECT xmin::text FROM source_retention", tenant)
                    .push(" AND source_id=$2 FOR UPDATE")
                    .build_query_scalar()
                    .bind(source.source_id())
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(storage_err)?;
            json!([original, retention])
        }
        Target::Promotion(index) => {
            let rows: Vec<(String, String, i64)> = tenant_query(
                "SELECT slot,artifact_id,generation
            FROM index_artifact_bindings",
                tenant,
            )
            .push(
                " AND index_version_id=$2
                AND slot IN ('serving','staged') ORDER BY slot FOR UPDATE",
            )
            .build_query_as()
            .bind(index)
            .fetch_all(&mut **tx)
            .await
            .map_err(storage_err)?;
            json!(rows)
        }
        Target::Activation(collection, index) => {
            let rows: Vec<(String, String)> =
                tenant_query("SELECT id,xmin::text FROM index_versions", tenant)
                    .push(" AND collection_id=$2 AND (active OR id=$3) ORDER BY id FOR UPDATE")
                    .build_query_as()
                    .bind(collection)
                    .bind(index)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(storage_err)?;
            json!(rows)
        }
        Target::Token(jti) => {
            let v: String = tenant_query("SELECT xmin::text FROM access_tokens", tenant)
                .push(" AND jti=$2 AND revoked_at IS NULL FOR UPDATE")
                .build_query_scalar()
                .bind(jti)
                .fetch_optional(&mut **tx)
                .await
                .map_err(storage_err)?
                .ok_or_else(missing)?;
            json!(v)
        }
        Target::Session(id) => {
            let v: Value = tenant_query(
                "SELECT jsonb_build_array(created_at,role,issuer,subject,fleet_epoch)
            FROM console_sessions",
                tenant,
            )
            .push(
                " AND session_id=$2 AND revoked_at IS NULL
                AND expires_at>clock_timestamp() FOR UPDATE",
            )
            .build_query_scalar()
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(storage_err)?
            .ok_or_else(missing)?;
            v
        }
        Target::Application(app) => {
            let revision: i64 =
                tenant_query("SELECT revision FROM application_registrations", tenant)
                    .push(" AND application_id=$2 FOR UPDATE")
                    .build_query_scalar()
                    .bind(app)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(storage_err)?
                    .ok_or_else(missing)?;
            let keys: Vec<(String, bool)> = tenant_query(
                "SELECT key_id,revoked_at IS NULL FROM application_keys",
                tenant,
            )
            .push(" AND application_id=$2 ORDER BY key_id FOR UPDATE")
            .build_query_as()
            .bind(app)
            .fetch_all(&mut **tx)
            .await
            .map_err(storage_err)?;
            let workloads: Vec<(String, bool)> = tenant_query(
                "SELECT workload_id,unbound_at IS NULL FROM application_workloads",
                tenant,
            )
            .push(" AND application_id=$2 ORDER BY workload_id FOR UPDATE")
            .build_query_as()
            .bind(app)
            .fetch_all(&mut **tx)
            .await
            .map_err(storage_err)?;
            json!([revision, keys, workloads])
        }
    })
}
