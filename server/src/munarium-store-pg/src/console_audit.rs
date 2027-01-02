// SPDX-License-Identifier: Apache-2.0
//! Console actions in PostgreSQL. `auth_kind` can only be `token` or `proxy`,
//! so the other kinds of sign-in are kept beside it.

use async_trait::async_trait;
use munarium_core::console_audit::*;
use munarium_core::Result;
use sqlx::{postgres::PgRow, PgPool, Row};
use uuid::Uuid;

pub struct PgConsoleAudit {
    pool: PgPool,
}

impl PgConsoleAudit {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn read(row: PgRow) -> sqlx::Result<ConsoleAction> {
    Ok(ConsoleAction {
        tenant_id: row.try_get("tenant_id")?,
        id: row.try_get("id")?,
        at: row.try_get("at")?,
        instance_id: row.try_get("instance_id")?,
        session_id: row.try_get("session_id")?,
        auth_kind: row.try_get("auth_kind")?,
        issuer: row.try_get("issuer")?,
        subject: row.try_get("subject")?,
        display_name: row.try_get("display_name")?,
        product: row.try_get("product")?,
        action: row.try_get("action")?,
        target: row.try_get("target")?,
        decision_id: row.try_get("decision_id")?,
        reason: row.try_get("reason")?,
        outcome: row.try_get("outcome")?,
        refusal_code: row.try_get("refusal_code")?,
        detail: row.try_get("detail")?,
        duration_ms: row.try_get("duration_ms")?,
    })
}

#[async_trait]
impl ConsoleAuditStore for PgConsoleAudit {
    async fn begin(&self, action: ConsoleAction) -> Result<()> {
        let (auth_kind, token_sign_in_kind) = match action.auth_kind.as_str() {
            kind @ ("bootstrap" | "break-glass") => ("token", Some(kind)),
            "oidc" => ("proxy", None),
            kind => (kind, None),
        };
        sqlx::query(
            "WITH recorded AS (
             INSERT INTO console_actions (tenant_id, id, at, instance_id, session_id,
                 auth_kind, issuer, subject, display_name, product, action, target, outcome, token_sign_in_kind, decision_id, reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'unknown', $13, $14, $15)
             RETURNING tenant_id, id)
             INSERT INTO console_oidc_actions (tenant_id, id)
             SELECT tenant_id, id FROM recorded WHERE $16",
        )
        .bind(&action.tenant_id)
        .bind(action.id)
        .bind(action.at)
        .bind(&action.instance_id)
        .bind(&action.session_id)
        .bind(auth_kind)
        .bind(&action.issuer)
        .bind(&action.subject)
        .bind(&action.display_name)
        .bind(&action.product)
        .bind(&action.action)
        .bind(&action.target)
        .bind(token_sign_in_kind)
        .bind(&action.decision_id)
        .bind(&action.reason)
        .bind(action.auth_kind == "oidc")
        .execute(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        Ok(())
    }

    async fn finish(&self, tenant: &str, id: Uuid, finish: Finish) -> Result<()> {
        let updated = sqlx::query(
            "UPDATE console_actions SET outcome = $3, refusal_code = $4, duration_ms = $5,
                 target = COALESCE($6, target)
             WHERE tenant_id = $1 AND id = $2 AND outcome = 'unknown'",
        )
        .bind(tenant)
        .bind(id)
        .bind(&finish.outcome)
        .bind(&finish.refusal_code)
        .bind(finish.duration_ms)
        .bind(&finish.target)
        .execute(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        if updated.rows_affected() != 1 {
            return Err(missing());
        }
        Ok(())
    }

    async fn list(
        &self,
        tenant: &str,
        filter: Filter<'_>,
        limit: usize,
    ) -> Result<Vec<ConsoleAction>> {
        sqlx::query(
            "SELECT tenant_id, id, at, instance_id, session_id,
                    CASE WHEN EXISTS (SELECT FROM console_oidc_actions d
                                      WHERE d.tenant_id = console_actions.tenant_id AND d.id = console_actions.id)
                         THEN 'oidc' ELSE COALESCE(token_sign_in_kind, auth_kind) END AS auth_kind, issuer, subject,
                    display_name, product, action, target, decision_id, reason, outcome, refusal_code, detail, duration_ms
               FROM console_actions WHERE tenant_id = $1
                AND ($2::text IS NULL OR subject = $2)
                AND ($3::text IS NULL OR product = $3)
                AND ($4::text IS NULL OR action = $4)
                AND ($5::text IS NULL OR outcome = $5)
                AND ($6::timestamptz IS NULL OR at >= $6)
                AND ($7::timestamptz IS NULL OR at < $7)
                AND ($8::timestamptz IS NULL OR (at, id) < ($8, $9))
              AND ($10::uuid IS NULL OR id = $10)
              ORDER BY at DESC, id DESC LIMIT $11",
        )
        .bind(tenant)
        .bind(filter.operator)
        .bind(filter.product)
        .bind(filter.action)
        .bind(filter.outcome)
        .bind(filter.from)
        .bind(filter.to)
        .bind(filter.before.map(|(at, _)| at))
        .bind(filter.before.map(|(_, id)| id))
        .bind(filter.id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .and_then(|rows| rows.into_iter().map(read).collect())
        .map_err(|_| unavailable())
    }
}
