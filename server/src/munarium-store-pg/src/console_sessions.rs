// SPDX-License-Identifier: Apache-2.0
//! Console sessions in PostgreSQL, shared by every replica of an environment.
//! `auth_kind` can only be `token` or `proxy`, so bootstrap and direct
//! sign-in are kept beside it.

use crate::storage_err;
use async_trait::async_trait;
use munarium_core::console_sessions::*;
use munarium_core::Result;
use serde_json::Value;
use sqlx::{postgres::PgRow, PgConnection, PgPool, Row};

// The watermark read must see the commit of whoever last held the lock.
const SESSION_TRANSACTION: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

const RECORD_COLUMNS: &str = "session_id, tenant_id, role, created_by, created_at, \
     last_seen_at, idle_secs, expires_at, revoked_at, revoked_reason, \
     CASE WHEN bootstrap THEN 'bootstrap' WHEN EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = console_sessions.session_id) THEN 'oidc' ELSE auth_kind END AS auth_kind, issuer, subject, display_name";

/// The liveness predicate (`$2` idle seconds, `$3` absolute seconds of this
/// replica). Kept identical to [`SessionRecord::live_at`]; the fleet epoch is
/// checked separately ([`current_epoch`]).
const LIVE: &str = "revoked_at IS NULL \
     AND now() < expires_at \
     AND now() < created_at + make_interval(secs => $3::double precision) \
     AND now() < last_seen_at + make_interval(secs => LEAST(idle_secs, $2)::double precision)";

/// Whether a row was issued under its environment's current fleet epoch
/// (`$n` is this replica's environment). With `enabled_only`, the fleet must
/// also be `enabled` now: the rule for honouring a handle. Rows written
/// before migration 0087 have NULLs and never match.
fn current_epoch(n: usize, enabled_only: bool) -> String {
    format!(
        "COALESCE(fleet_environment = ${n} AND fleet_epoch = (
             SELECT f.epoch FROM console_fleet_mode f
              WHERE f.environment_id = ${n}{}), false)",
        if enabled_only {
            " AND f.mode = 'enabled'"
        } else {
            ""
        }
    )
}

fn read(row: PgRow) -> sqlx::Result<SessionRecord> {
    Ok(SessionRecord {
        session_id: row.try_get("session_id")?,
        tenant_id: row.try_get("tenant_id")?,
        role: row.try_get("role")?,
        auth_kind: row.try_get("auth_kind")?,
        issuer: row.try_get("issuer")?,
        subject: row.try_get("subject")?,
        display_name: row.try_get("display_name")?,
        created_by: row.try_get("created_by")?,
        created_at: row.try_get("created_at")?,
        last_seen_at: row.try_get("last_seen_at")?,
        idle_secs: row.try_get("idle_secs")?,
        expires_at: row.try_get("expires_at")?,
        revoked_at: row.try_get("revoked_at")?,
        revoked_reason: row.try_get("revoked_reason")?,
        live: row.try_get("live")?,
        superseded: !row.try_get::<bool, _>("current")?,
    })
}

async fn pending(
    executor: impl sqlx::PgExecutor<'_>,
    identity: Identity<'_>,
) -> Result<Option<Reentry>> {
    let found: Option<(bool, String)> = sqlx::query_as(
        "SELECT signed_out, reentry_nonce FROM console_proxy_session_watermarks
          WHERE tenant_id = $1 AND issuer = $2 AND subject = $3 AND reentry_pending",
    )
    .bind(identity.tenant)
    .bind(identity.issuer)
    .bind(identity.subject)
    .fetch_optional(executor)
    .await
    .map_err(storage_err)?;
    Ok(found.map(|(signed_out, nonce)| Reentry {
        end: Some(if signed_out {
            SessionEnd::SignedOut
        } else {
            SessionEnd::Revoked
        }),
        nonce,
    }))
}

// Serialize proxy session creation with explicit session ends for this
// identity across replicas, including before its first watermark exists.
async fn lock_identity(conn: &mut PgConnection, identity: Identity<'_>) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
             jsonb_build_array('console_proxy_session', $1::text, $2::text, $3::text)::text, 0))",
    )
    .bind(identity.tenant)
    .bind(identity.issuer)
    .bind(identity.subject)
    .execute(conn)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// End a session in the caller's transaction. The session and the watermark
/// of its operator change together. Returns the new nonce, or None if nothing
/// was left to end.
pub async fn end_in(
    conn: &mut PgConnection,
    target: Target<'_>,
    end: SessionEnd,
) -> Result<Option<String>> {
    let (key, tenant, target) = match target {
        Target::Session { tenant, id } => (id, Some(tenant), "session_id = $1 AND tenant_id = $2"),
        Target::Handle { digest } => (digest, None, "handle_digest = $1 AND $2::text IS NULL"),
    };
    let identity: Option<(String, String, String)> = sqlx::query_as(&format!(
        "SELECT tenant_id, issuer, subject FROM console_sessions
          WHERE {target} AND revoked_at IS NULL AND auth_kind = 'proxy'
            AND NOT EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = console_sessions.session_id)"
    ))
    .bind(key)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await
    .map_err(storage_err)?;
    if let Some((tenant, issuer, subject)) = &identity {
        let identity = Identity {
            tenant,
            issuer,
            subject,
        };
        lock_identity(conn, identity).await?;
    }
    let nonce = new_reentry_nonce();
    let changed: bool = sqlx::query_scalar(&format!(
        "WITH ended AS (
             UPDATE console_sessions
                SET revoked_at = clock_timestamp(), revoked_reason = $3
              WHERE {target} AND revoked_at IS NULL
              RETURNING tenant_id, issuer, subject, revoked_at, auth_kind, session_id
         ), watermark AS (
             INSERT INTO console_proxy_session_watermarks
                 (tenant_id, issuer, subject, ended_at, signed_out, reentry_nonce)
             SELECT tenant_id, issuer, subject, revoked_at, $3 = 'sign-out', $4
               FROM ended WHERE auth_kind = 'proxy'
                 AND NOT EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = ended.session_id)
             ON CONFLICT (tenant_id, issuer, subject) DO UPDATE
                 SET ended_at = EXCLUDED.ended_at, signed_out = EXCLUDED.signed_out,
                     reentry_nonce = EXCLUDED.reentry_nonce, reentry_pending = TRUE
         )
         SELECT EXISTS (SELECT FROM ended)"
    ))
    .bind(key)
    .bind(tenant)
    .bind(end.reason())
    .bind(&nonce)
    .fetch_one(conn)
    .await
    .map_err(storage_err)?;
    Ok(changed.then_some(nonce))
}

pub struct PgConsoleSessions {
    pool: PgPool,
    /// The console fleet that this replica belongs to now.
    environment: String,
}

impl PgConsoleSessions {
    pub fn new(pool: PgPool, environment: String) -> Self {
        Self { pool, environment }
    }
}

#[async_trait]
impl ConsoleSessionStore for PgConsoleSessions {
    async fn reentry(&self, identity: Identity<'_>) -> Result<Option<Reentry>> {
        pending(&self.pool, identity).await
    }

    async fn create(&self, new: NewSession, limits: Limits, entry: Entry<'_>) -> Result<Created> {
        sqlx::query(
            "DELETE FROM console_sessions
              WHERE expires_at < now() - make_interval(days => $1::int)",
        )
        .bind(PRUNE_AFTER_DAYS as i32)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        let mut tx = self
            .pool
            .begin_with(SESSION_TRANSACTION)
            .await
            .map_err(storage_err)?;
        if let (Entry::Forwarded { nonce }, Some(issuer), Some(subject)) =
            (entry, &new.issuer, &new.subject)
        {
            let identity = Identity {
                tenant: &new.tenant_id,
                issuer,
                subject,
            };
            lock_identity(&mut tx, identity).await?;
            if let Some(reentry) = pending(&mut *tx, identity).await? {
                if !reentry.matches(nonce) {
                    return Ok(Created::Blocked(Some(reentry)));
                }
                // Rotate in the same transaction as the insert, so a
                // concurrent request cannot redeem the same nonce.
                sqlx::query(
                    "UPDATE console_proxy_session_watermarks
                        SET reentry_nonce = $4, reentry_pending = FALSE
                      WHERE tenant_id = $1 AND issuer = $2 AND subject = $3",
                )
                .bind(identity.tenant)
                .bind(identity.issuer)
                .bind(identity.subject)
                .bind(new_reentry_nonce())
                .execute(&mut *tx)
                .await
                .map_err(storage_err)?;
            } else if nonce.is_some_and(is_reentry_nonce) {
                return Ok(Created::Blocked(None));
            }
        }
        let inserted = sqlx::query(
            "INSERT INTO console_sessions
               (handle_digest, session_id, tenant_id, role, credential_digest,
                binding_secret, created_by, idle_secs, expires_at,
                fleet_environment, fleet_epoch, auth_kind, issuer, subject, display_name, bootstrap)
             SELECT $1, $2, $3, $4, $5, $6, $7, $8::bigint,
                    now() + make_interval(secs => $9::double precision),
                    f.environment_id, f.epoch, $11, $12, $13, $14, $15
               FROM console_fleet_mode f
              WHERE f.environment_id = $10 AND f.mode = 'enabled'",
        )
        .bind(&new.handle_digest)
        .bind(&new.session_id)
        .bind(&new.tenant_id)
        .bind(&new.role)
        .bind(&new.credential_digest)
        .bind(&new.binding_secret)
        .bind(&new.created_by)
        .bind(limits.idle)
        .bind(limits.max)
        .bind(&self.environment)
        .bind(match new.auth_kind {
            "bootstrap" => "token",
            "oidc" => "proxy",
            kind => kind,
        })
        .bind(&new.issuer)
        .bind(&new.subject)
        .bind(&new.display_name)
        .bind((new.auth_kind == "bootstrap").then_some(true))
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        if inserted.rows_affected() != 1 {
            return Ok(Created::Unavailable);
        }
        if let Some(inputs) = &new.mapping_inputs {
            sqlx::query(
                "INSERT INTO console_oidc_identities (session_id, mapping_inputs) VALUES ($1, $2)",
            )
            .bind(&new.session_id)
            .bind(inputs)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        }
        tx.commit().await.map_err(storage_err)?;
        Ok(Created::Yes)
    }

    async fn mapping_inputs(&self, handle_digest: &str) -> Result<Option<Value>> {
        sqlx::query_scalar(
            "SELECT mapping_inputs FROM console_sessions JOIN console_oidc_identities USING (session_id)
              WHERE handle_digest = $1 AND revoked_at IS NULL AND expires_at > now()",
        )
        .bind(handle_digest)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)
    }

    async fn resolve(
        &self,
        handle_digest: &str,
        bearer: Bearer<'_>,
        limits: Limits,
        touch: bool,
    ) -> Result<Option<Found>> {
        let (kind, identity, role, direct) = match bearer {
            Bearer::Token => ("token", None, None, false),
            Bearer::Operator {
                identity,
                role,
                direct,
            } => ("proxy", Some(identity), Some(role), direct),
        };
        let predicate = format!(
            "handle_digest = $1 AND {LIVE} AND {} AND auth_kind = $5
             AND EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = console_sessions.session_id) = $10
             AND ($5 = 'token' OR (tenant_id = $6 AND role IN ('view', 'mgmt')
                  AND $7::text IN ('view', 'mgmt') AND issuer = $8 AND subject = $9))",
            current_epoch(4, true)
        );
        let sql = if touch {
            format!(
                "UPDATE console_sessions SET last_seen_at = now(), role = COALESCE($7, role)
                  WHERE {predicate}
              RETURNING session_id, tenant_id, role, credential_digest, binding_secret, COALESCE(bootstrap, false)"
            )
        } else {
            format!(
                "SELECT session_id, tenant_id, role, credential_digest, binding_secret, COALESCE(bootstrap, false)
                   FROM console_sessions WHERE {predicate}"
            )
        };
        let found: Option<(String, String, String, String, String, bool)> = sqlx::query_as(&sql)
            .bind(handle_digest)
            .bind(limits.idle)
            .bind(limits.max)
            .bind(&self.environment)
            .bind(kind)
            .bind(identity.map(|i| i.tenant))
            .bind(role)
            .bind(identity.map(|i| i.issuer))
            .bind(identity.map(|i| i.subject))
            .bind(direct)
            .fetch_optional(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(found.map(
            |(session_id, tenant_id, role, credential_digest, binding_secret, bootstrap)| Found {
                session_id,
                tenant_id,
                role,
                credential_digest,
                binding_secret,
                bootstrap,
            },
        ))
    }

    async fn end(&self, target: Target<'_>, end: SessionEnd) -> Result<Option<String>> {
        let mut tx = self
            .pool
            .begin_with(SESSION_TRANSACTION)
            .await
            .map_err(storage_err)?;
        let nonce = end_in(&mut tx, target, end).await?;
        tx.commit().await.map_err(storage_err)?;
        Ok(nonce)
    }

    async fn list(&self, tenant: &str, limits: Limits, limit: i64) -> Result<Vec<SessionRecord>> {
        let current = current_epoch(5, false);
        sqlx::query(&format!(
            "SELECT {RECORD_COLUMNS}, ({LIVE} AND {current}) AS live, {current} AS current
               FROM console_sessions WHERE tenant_id = $1
              ORDER BY created_at DESC, session_id DESC LIMIT $4"
        ))
        .bind(tenant)
        .bind(limits.idle)
        .bind(limits.max)
        .bind(limit)
        .bind(&self.environment)
        .fetch_all(&self.pool)
        .await
        .and_then(|rows| rows.into_iter().map(read).collect())
        .map_err(storage_err)
    }

    async fn get(
        &self,
        tenant: &str,
        session_id: &str,
        limits: Limits,
    ) -> Result<Option<SessionRecord>> {
        let current = current_epoch(5, false);
        sqlx::query(&format!(
            "SELECT {RECORD_COLUMNS}, ({LIVE} AND {current}) AS live, {current} AS current
               FROM console_sessions WHERE tenant_id = $1 AND session_id = $4"
        ))
        .bind(tenant)
        .bind(limits.idle)
        .bind(limits.max)
        .bind(session_id)
        .bind(&self.environment)
        .fetch_optional(&self.pool)
        .await
        .and_then(|row| row.map(read).transpose())
        .map_err(storage_err)
    }
}
