// SPDX-License-Identifier: Apache-2.0
//! Database-clock leases and the transaction that records one run.
use sqlx::{PgConnection, PgPool};

pub mod queue;
pub mod queue_metrics;
pub mod registry;

/// A COMMIT can still be in flight when admission times out. A row lock
/// cannot see an uncommitted INSERT. Serialize recovery with that transaction
/// and read the invocation in the next statement, with a fresh snapshot.
pub async fn lock_run_admission(db: &mut PgConnection, invocation: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('mcp-run/' || $1, 0))")
        .bind(invocation)
        .execute(db)
        .await
        .map(|_| ())
}

pub async fn acquire(
    pool: &PgPool,
    tenant: &str,
    jti: &str,
    id: &str,
    remaining_ms: i64,
) -> sqlx::Result<bool> {
    // Keep a two-second cleanup margin even if the client disconnects.
    let write = sqlx::query(
        "INSERT INTO mcp_compute_leases (tenant_id,token_jti,invocation_id,expires_at)
         VALUES ($1,$2,$3,clock_timestamp()+($4::bigint+2000)*interval '1 millisecond')
         ON CONFLICT (tenant_id,token_jti) DO UPDATE SET invocation_id=EXCLUDED.invocation_id,
         expires_at=EXCLUDED.expires_at WHERE mcp_compute_leases.expires_at<=clock_timestamp()",
    )
    .bind(tenant)
    .bind(jti)
    .bind(id)
    .bind(remaining_ms)
    .execute(pool)
    .await?;
    Ok(write.rows_affected() == 1)
}

pub struct Completion<'a> {
    pub invocation: &'a str,
    pub tenant: &'a str,
    pub token: &'a str,
    pub evidence: &'a str,
    pub artifact_hash: &'a str,
    pub program_sha256: &'a str,
    pub result_sha256: Option<&'a str>,
    pub worker: Option<&'a str>,
    pub fuel: Option<i64>,
    pub peak: Option<i64>,
    pub rows: Option<i64>,
    pub worker_ms: Option<i64>,
    pub elapsed_ms: i64,
    pub outcome: &'a str,
    pub status: i32,
    pub program: Option<&'a [u8]>,
    pub release: bool,
}

impl Completion<'_> {
    /// Only for the owner of an execution whose COMMIT acknowledgement
    /// was lost or late. Lock the invocation first so any pending completion
    /// finishes. A durable success that we cannot release loses its digest.
    pub async fn withhold_unconfirmed(&self, db: &mut PgConnection) -> sqlx::Result<bool> {
        let saved:Option<String>=sqlx::query_scalar(
            "SELECT outcome FROM mcp_invocations WHERE tenant_id=$1 AND invocation_id=$2 FOR UPDATE"
        ).bind(self.tenant).bind(self.invocation).fetch_one(&mut *db).await?;
        if saved.as_deref() == Some("completed") {
            sqlx::query("UPDATE mcp_compute_completions SET outcome=$3,result_sha256=NULL
                WHERE tenant_id=$1 AND invocation_id=$2 AND outcome='completed' RETURNING invocation_id")
                .bind(self.tenant).bind(self.invocation).bind(self.outcome).fetch_one(&mut *db).await?;
            sqlx::query(
                "UPDATE mcp_invocations SET outcome='withheld',outcome_status=$3
                WHERE tenant_id=$1 AND invocation_id=$2",
            )
            .bind(self.tenant)
            .bind(self.invocation)
            .bind(self.status)
            .execute(db)
            .await?;
        }
        Ok(saved.is_some())
    }

    /// The caller holds the evidence lock until this transaction commits.
    /// A missing invocation or duplicate completion cannot count as success.
    pub async fn save(&self, db: &mut PgConnection) -> sqlx::Result<()> {
        let summary = match self.outcome {
            "completed" | "refused" => self.outcome,
            _ => "withheld",
        };
        sqlx::query(
            "UPDATE mcp_invocations SET outcome=$3,outcome_status=$4,outcome_at=clock_timestamp()
           WHERE tenant_id=$1 AND invocation_id=$2 AND outcome IS NULL RETURNING invocation_id",
        )
        .bind(self.tenant)
        .bind(self.invocation)
        .bind(summary)
        .bind(self.status)
        .fetch_one(&mut *db)
        .await?;
        sqlx::query(
            "INSERT INTO mcp_compute_completions
            (invocation_id,tenant_id,evidence_id,artifact_hash,program_sha256,result_sha256,
             worker,fuel_used,peak_memory_bytes,rows_read,worker_ms,elapsed_ms,outcome)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING invocation_id",
        )
        .bind(self.invocation)
        .bind(self.tenant)
        .bind(self.evidence)
        .bind(self.artifact_hash)
        .bind(self.program_sha256)
        .bind(self.result_sha256)
        .bind(self.worker)
        .bind(self.fuel)
        .bind(self.peak)
        .bind(self.rows)
        .bind(self.worker_ms)
        .bind(self.elapsed_ms)
        .bind(self.outcome)
        .fetch_one(&mut *db)
        .await?;
        if let Some(program) = self.program {
            sqlx::query(
                "INSERT INTO mcp_compute_programs (invocation_id,tenant_id,evidence_id,program)
                   VALUES ($1,$2,$3,$4) RETURNING invocation_id",
            )
            .bind(self.invocation)
            .bind(self.tenant)
            .bind(self.evidence)
            .bind(program)
            .fetch_one(&mut *db)
            .await?;
        }
        if self.release {
            sqlx::query("DELETE FROM mcp_compute_leases WHERE tenant_id=$1 AND token_jti=$2 AND invocation_id=$3")
                .bind(self.tenant).bind(self.token).bind(self.invocation).execute(db).await?;
        }
        Ok(())
    }
}

/// A revocation or suspension either wins the race or waits for the
/// completion commit. Missing records are interpreted by the authority layer.
pub async fn lock_authority(db: &mut PgConnection, tenant: &str, jti: &str) -> sqlx::Result<()> {
    let app: Option<Option<String>> = sqlx::query_scalar(
        "SELECT application_id FROM access_tokens
        WHERE tenant_id=$1 AND jti=$2 FOR SHARE",
    )
    .bind(tenant)
    .bind(jti)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(Some(id)) = app {
        sqlx::query("SELECT 1 FROM application_registrations WHERE tenant_id=$1 AND application_id=$2 FOR SHARE")
            .bind(tenant).bind(id).fetch_optional(&mut *db).await?;
        if jti.starts_with("grant-") {
            sqlx::query("SELECT 1 FROM application_grant_policies WHERE tenant_id=$1 FOR SHARE")
                .bind(tenant)
                .fetch_optional(db)
                .await?;
        }
    }
    Ok(())
}

pub async fn lock_builtin(
    db: &mut PgConnection,
    tenant: &str,
    name: &str,
) -> sqlx::Result<Option<bool>> {
    sqlx::query_scalar(
        "SELECT enabled FROM mcp_builtin_tool_set_states
        WHERE tenant_id=$1 AND name=$2 FOR SHARE",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(db)
    .await
}

pub async fn lock_tools(
    db: &mut PgConnection,
    tenant: &str,
    name: &str,
) -> sqlx::Result<Option<Vec<String>>> {
    // Take the head lock before reading immutable membership. A concurrent
    // edit may have published a version outside the first statement's snapshot.
    let Some(version) = sqlx::query_scalar::<_, i64>(
        "SELECT current_version FROM mcp_tool_sets
         WHERE tenant_id=$1 AND name=$2 AND enabled AND NOT retired FOR SHARE",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "SELECT tools FROM mcp_tool_set_versions WHERE tenant_id=$1 AND name=$2 AND version=$3",
    )
    .bind(tenant)
    .bind(name)
    .bind(version)
    .fetch_optional(db)
    .await
}

/// Has recovery already recorded this refusal in both audit tables?
pub async fn refusal_recorded(
    db: &mut PgConnection,
    tenant: &str,
    invocation: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM mcp_compute_completions c JOIN mcp_invocations i
                     USING (tenant_id, invocation_id) WHERE c.tenant_id=$1 AND c.invocation_id=$2
                     AND i.outcome='refused' AND c.outcome='refused')",
    )
    .bind(tenant)
    .bind(invocation)
    .fetch_one(db)
    .await
}
