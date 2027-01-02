// SPDX-License-Identifier: Apache-2.0
//! Application registrations, their keys, the tokens issued for them and the
//! receipts and history of each operation. Callers map the driver errors,
//! because these may quote identifiers.
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use sqlx::{types::Json, PgExecutor, Result};

/// One operation ID of one actor. Its row holds the public receipt.
#[derive(Clone, Copy)]
pub struct Operation<'a> {
    pub tenant: &'a str,
    pub actor: &'a str,
    pub id: &'a str,
}

impl Operation<'_> {
    /// Takes the operation ID. False means that it was used before. A second
    /// first attempt waits here for the transaction of the other one.
    pub async fn reserve(&self, db: impl PgExecutor<'_>, fingerprint: &str) -> Result<bool> {
        let created = sqlx::query(
            "INSERT INTO application_operations(tenant_id,actor,operation_id,fingerprint,receipt)
            VALUES($1,$2,$3,$4,'{}') ON CONFLICT DO NOTHING",
        )
        .bind(self.tenant)
        .bind(self.actor)
        .bind(self.id)
        .bind(fingerprint)
        .execute(db)
        .await?;
        Ok(created.rows_affected() == 1)
    }

    /// The fingerprint of the earlier request and its receipt.
    pub async fn earlier(&self, db: impl PgExecutor<'_>) -> Result<Option<(String, Value)>> {
        sqlx::query_as(
            "SELECT fingerprint,receipt FROM application_operations
            WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3",
        )
        .bind(self.tenant)
        .bind(self.actor)
        .bind(self.id)
        .fetch_optional(db)
        .await
    }

    pub async fn receipt(&self, db: impl PgExecutor<'_>) -> Result<Option<Value>> {
        sqlx::query_scalar(
            "SELECT receipt FROM application_operations
                WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3",
        )
        .bind(self.tenant)
        .bind(self.actor)
        .bind(self.id)
        .fetch_optional(db)
        .await
    }

    pub async fn exists(&self, db: impl PgExecutor<'_>) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM application_operations WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3)")
            .bind(self.tenant)
            .bind(self.actor)
            .bind(self.id)
            .fetch_one(db)
            .await
    }

    /// Stores the receipt of a reserved operation.
    pub async fn finish(&self, db: impl PgExecutor<'_>, receipt: &Value) -> Result<()> {
        sqlx::query("UPDATE application_operations SET receipt=$4 WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3")
            .bind(self.tenant)
            .bind(self.actor)
            .bind(self.id)
            .bind(receipt)
            .execute(db)
            .await?;
        Ok(())
    }

    /// Stores an operation that was not reserved together with its receipt.
    pub async fn record(
        &self,
        db: impl PgExecutor<'_>,
        fingerprint: &str,
        receipt: &Value,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO application_operations(tenant_id,actor,operation_id,fingerprint,receipt)
        VALUES($1,$2,$3,$4,$5)",
        )
        .bind(self.tenant)
        .bind(self.actor)
        .bind(self.id)
        .bind(fingerprint)
        .bind(receipt)
        .execute(db)
        .await?;
        Ok(())
    }

    pub async fn audit(&self, db: impl PgExecutor<'_>, app: &str, entry: &Entry<'_>) -> Result<()> {
        sqlx::query("INSERT INTO application_audit(tenant_id,application_id,revision,actor,event,operation_id,key_id,jti,signing_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(self.tenant)
            .bind(app)
            .bind(entry.revision)
            .bind(self.actor)
            .bind(entry.event)
            .bind(self.id)
            .bind(entry.key_id)
            .bind(entry.jti)
            .bind(entry.signing_id)
            .execute(db)
            .await?;
        Ok(())
    }

    /// History of a grant. The actor is the application, and the subject is
    /// copied from the issued token.
    pub async fn audit_grant(
        &self,
        db: impl PgExecutor<'_>,
        entry: &Entry<'_>,
        request_id: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO application_audit(tenant_id,application_id,revision,actor,event,operation_id,key_id,jti,signing_id,request_id,grant_subject)
            SELECT $1,$2,$3,$2,$4,$5,$6,$7,$8,$9,grant_subject FROM access_tokens
            WHERE tenant_id=$1 AND application_id=$2 AND jti=$7")
            .bind(self.tenant)
            .bind(self.actor)
            .bind(entry.revision)
            .bind(entry.event)
            .bind(self.id)
            .bind(entry.key_id)
            .bind(entry.jti)
            .bind(entry.signing_id)
            .bind(request_id)
            .execute(db)
            .await?;
        Ok(())
    }
}

/// What one operation adds to the history.
pub struct Entry<'a> {
    pub revision: i64,
    pub event: &'a str,
    pub key_id: Option<&'a str>,
    pub jti: Option<&'a str>,
    pub signing_id: Option<&'a str>,
}

/// A refused exchange.
pub struct RefusedExchange<'a> {
    pub revision: i64,
    pub event: &'a str,
    /// The public key ID that was presented, when it has the right form.
    pub sample: Option<&'a str>,
    pub actor: &'a str,
}

/// Counts a refused exchange in one row for each application, event and five
/// minutes of the database clock.
pub async fn count_exchange_refusal(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    refused: &RefusedExchange<'_>,
) -> Result<()> {
    sqlx::query(
            "INSERT INTO application_audit
                (tenant_id,application_id,revision,actor,event,key_id,recorded_at,refusal_window)
             VALUES ($1,$2,$3,$6,$4,$5,statement_timestamp(),date_bin('5 minutes',statement_timestamp(),timestamptz 'epoch'))
             ON CONFLICT (tenant_id,application_id,event,refusal_window)
             WHERE jti IS NULL AND refusal_window IS NOT NULL
             DO UPDATE SET attempt_count=application_audit.attempt_count+1",
    )
    .bind(tenant)
    .bind(app)
    .bind(refused.revision)
    .bind(refused.event)
    .bind(refused.sample)
    .bind(refused.actor)
    .execute(db)
    .await?;
    Ok(())
}

/// Counts a refused token in one row for each token, event and five minutes.
pub async fn count_token_refusal(
    db: impl PgExecutor<'_>,
    tenant: &str,
    jti: &str,
    event: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO application_audit
        (tenant_id,application_id,revision,key_id,jti,signing_id,actor,event,grant_subject,recorded_at,refusal_window)
        SELECT tenant_id,application_id,application_revision,application_key_id,jti,signing_id,uid,$3,grant_subject,statement_timestamp(),
               date_bin('5 minutes',statement_timestamp(),timestamptz 'epoch')
        FROM access_tokens WHERE tenant_id=$1 AND jti=$2
        ON CONFLICT (tenant_id,jti,event,refusal_window)
        WHERE jti IS NOT NULL AND refusal_window IS NOT NULL
        DO UPDATE SET attempt_count=application_audit.attempt_count+1")
        .bind(tenant)
        .bind(jti)
        .bind(event)
        .execute(db)
        .await?;
    Ok(())
}

/// A registration as the caller's transaction holds it.
#[derive(sqlx::FromRow)]
pub struct Current<T> {
    pub registration: Json<T>,
    pub revision: i64,
    pub state: String,
    pub expired: bool,
}

/// Reads a registration and locks it until the transaction ends.
pub async fn lock<T>(db: impl PgExecutor<'_>, tenant: &str, app: &str) -> Result<Option<Current<T>>>
where
    T: DeserializeOwned + Send + Unpin + 'static,
{
    sqlx::query_as(
        "SELECT registration,revision,state,expires_at<=clock_timestamp() AS expired
        FROM application_registrations WHERE tenant_id=$1 AND application_id=$2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(app)
    .fetch_optional(db)
    .await
}

/// `expires_at` is in Unix seconds, as everywhere in this file.
pub async fn register(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    created_by: &str,
    registration: &(impl Serialize + Sync),
    expires_at: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO application_registrations(tenant_id,application_id,created_by,registration,expires_at)
            VALUES($1,$2,$3,$4,to_timestamp($5))")
        .bind(tenant)
        .bind(app)
        .bind(created_by)
        .bind(Json(registration))
        .bind(expires_at as f64)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn replace(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    registration: &(impl Serialize + Sync),
    expires_at: i64,
) -> Result<()> {
    sqlx::query("UPDATE application_registrations SET registration=$3, expires_at=to_timestamp($4), revision=revision+1
                    WHERE tenant_id=$1 AND application_id=$2")
        .bind(tenant)
        .bind(app)
        .bind(Json(registration))
        .bind(expires_at as f64)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_state(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    state: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE application_registrations SET state=$3, revision=revision+1
                    WHERE tenant_id=$1 AND application_id=$2",
    )
    .bind(tenant)
    .bind(app)
    .bind(state)
    .execute(db)
    .await?;
    Ok(())
}

/// All keys of an application without their digests.
pub async fn keys(db: impl PgExecutor<'_>, tenant: &str, app: &str) -> Result<Vec<Value>> {
    sqlx::query_scalar("SELECT jsonb_build_object('key_id',key_id,'expires_at',extract(epoch from expires_at)::bigint,
                'last_used_at',last_used_at,'revoked_at',revoked_at) FROM application_keys
                WHERE tenant_id=$1 AND application_id=$2 ORDER BY key_id")
        .bind(tenant)
        .bind(app)
        .fetch_all(db)
        .await
}

pub async fn active_keys(db: impl PgExecutor<'_>, tenant: &str, app: &str) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM application_keys WHERE tenant_id=$1 AND application_id=$2
                    AND revoked_at IS NULL AND expires_at>clock_timestamp()",
    )
    .bind(tenant)
    .bind(app)
    .fetch_one(db)
    .await
}

pub async fn add_key(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    key_id: &str,
    digest: &str,
    expires_at: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO application_keys(tenant_id,application_id,key_id,digest,expires_at)
                    VALUES($1,$2,$3,$4,to_timestamp($5))",
    )
    .bind(tenant)
    .bind(app)
    .bind(key_id)
    .bind(digest)
    .bind(expires_at as f64)
    .execute(db)
    .await?;
    Ok(())
}

/// False when the application has no such key. The first revocation time stays.
pub async fn revoke_key(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    key_id: &str,
) -> Result<bool> {
    let update = sqlx::query(
        "UPDATE application_keys SET revoked_at=COALESCE(revoked_at,clock_timestamp())
                    WHERE tenant_id=$1 AND application_id=$2 AND key_id=$3",
    )
    .bind(tenant)
    .bind(app)
    .bind(key_id)
    .execute(db)
    .await?;
    Ok(update.rows_affected() == 1)
}

/// A registration and the key presented for it, read without a lock.
#[derive(sqlx::FromRow)]
pub struct Presented {
    pub revision: i64,
    pub state: String,
    pub mode: Option<String>,
    pub expired: bool,
    /// `None` when the application has no such key.
    pub digest: Option<String>,
    pub key_revoked: bool,
    pub key_expired: Option<bool>,
}

pub async fn presented_key(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    key_id: &str,
) -> Result<Option<Presented>> {
    sqlx::query_as(
            "SELECT r.revision, r.state, r.registration->>'grant_kind' AS mode, r.expires_at<=clock_timestamp() AS expired,
                    k.digest, k.revoked_at IS NOT NULL AS key_revoked, k.expires_at<=clock_timestamp() AS key_expired
             FROM application_registrations r
             LEFT JOIN application_keys k ON k.tenant_id=r.tenant_id
               AND k.application_id=r.application_id AND k.key_id=$3
             WHERE r.tenant_id=$1 AND r.application_id=$2",
    )
    .bind(tenant)
    .bind(app)
    .bind(key_id)
    .fetch_optional(db)
    .await
}

/// Digest, revoked and expired of a key, read under the lock of its
/// registration.
pub async fn key(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    key_id: &str,
) -> Result<Option<(String, bool, bool)>> {
    sqlx::query_as(
        "SELECT digest, revoked_at IS NOT NULL, expires_at<=clock_timestamp()
                        FROM application_keys WHERE tenant_id=$1 AND application_id=$2 AND key_id=$3",
    )
    .bind(tenant)
    .bind(app)
    .bind(key_id)
    .fetch_optional(db)
    .await
}

/// Writes the time of use at most once in five minutes.
pub async fn record_key_use(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    key_id: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE application_keys SET last_used_at=clock_timestamp()
            WHERE tenant_id=$1 AND application_id=$2 AND key_id=$3 AND
            (last_used_at IS NULL OR last_used_at<=clock_timestamp()-interval '5 minutes')",
    )
    .bind(tenant)
    .bind(app)
    .bind(key_id)
    .execute(db)
    .await?;
    Ok(())
}

/// A token for an application.
pub struct NewToken<'a> {
    pub jti: &'a str,
    pub uid: &'a str,
    pub access_level: i32,
    pub compartments: &'a [String],
    pub scopes: &'a [String],
    pub runbooks: Option<&'a [String]>,
    /// The key or the workload binding that asked for it.
    pub key_id: &'a str,
    pub expires_at: i64,
    pub revision: i64,
    pub signing_id: &'a str,
    pub seconds: i64,
    pub grant: Option<NewGrant<'a>>,
}

/// The person or service a token stands for, and the rule that allowed it.
pub struct NewGrant<'a> {
    pub kind: &'a str,
    pub subject: &'a str,
    pub issuer: Option<&'a str>,
    pub owner: Option<&'a str>,
    pub purpose: &'a str,
    pub rule: &'a str,
    pub policy_revision: i64,
    pub proof_digest: Option<&'a str>,
}

/// False when a token was issued for the same identity proof before.
pub async fn issue(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    token: &NewToken<'_>,
) -> Result<bool> {
    let g = token.grant.as_ref();
    let inserted = sqlx::query("INSERT INTO access_tokens(tenant_id,jti,uid,access_level,compartments,scopes,runbook_refs,issued_by,expires_at,
        application_id,application_revision,application_key_id,signing_id,application_ttl,
        grant_kind,grant_subject,grant_issuer,grant_owner,grant_purpose,grant_rule,grant_revision,grant_proof_digest)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,to_timestamp($9),$10,$11,$8,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21)
        ON CONFLICT (grant_proof_digest) WHERE grant_proof_digest IS NOT NULL DO NOTHING")
        .bind(tenant)
        .bind(token.jti)
        .bind(token.uid)
        .bind(token.access_level)
        .bind(token.compartments)
        .bind(token.scopes)
        .bind(token.runbooks)
        .bind(token.key_id)
        .bind(token.expires_at as f64)
        .bind(app)
        .bind(token.revision)
        .bind(token.signing_id)
        .bind(token.seconds)
        .bind(g.map(|g| g.kind))
        .bind(g.map(|g| g.subject))
        .bind(g.and_then(|g| g.issuer))
        .bind(g.and_then(|g| g.owner))
        .bind(g.map(|g| g.purpose))
        .bind(g.map(|g| g.rule))
        .bind(g.map(|g| g.policy_revision))
        .bind(g.and_then(|g| g.proof_digest))
        .execute(db)
        .await?;
    Ok(inserted.rows_affected() == 1)
}

/// Key ID, signing ID and revision of the revoked token, or none when the
/// application has no such token.
pub async fn revoke_token(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    jti: &str,
) -> Result<Option<(String, String, i64)>> {
    sqlx::query_as("UPDATE access_tokens SET revoked_at=COALESCE(revoked_at,clock_timestamp())
                    WHERE tenant_id=$1 AND application_id=$2 AND jti=$3 RETURNING application_key_id,signing_id,application_revision")
        .bind(tenant)
        .bind(app)
        .bind(jti)
        .fetch_optional(db)
        .await
}

/// As [`revoke_token`], for grants only: revision and signing ID.
pub async fn revoke_grant(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    jti: &str,
) -> Result<Option<(i64, String)>> {
    sqlx::query_as(
        "UPDATE access_tokens SET revoked_at=coalesce(revoked_at,clock_timestamp())
                 WHERE tenant_id=$1 AND application_id=$2 AND jti=$3 AND grant_kind IS NOT NULL
                 RETURNING application_revision,signing_id",
    )
    .bind(tenant)
    .bind(app)
    .bind(jti)
    .fetch_optional(db)
    .await
}

/// At most 51 grants of the application after the token ID `after`.
pub async fn grants(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    after: &str,
) -> Result<Vec<Value>> {
    sqlx::query_scalar(
                "SELECT jsonb_build_object('jti',jti,'kind',grant_kind,'subject',grant_subject,
                  'purpose',grant_purpose,'rule_id',grant_rule,'revision',application_revision,
                  'policy_revision',grant_revision,'scopes',scopes,'access_level',access_level,
                  'compartments',compartments,'runbooks',runbook_refs,'expires_at',extract(epoch from expires_at)::bigint,
                  'revoked',revoked_at IS NOT NULL)
                 FROM access_tokens WHERE tenant_id=$1 AND application_id=$2 AND grant_kind IS NOT NULL
                 AND jti>$3 ORDER BY jti LIMIT 51",
    )
    .bind(tenant)
    .bind(app)
    .bind(after)
    .fetch_all(db)
    .await
}

/// An issued token with the present state of its registration and of the grant
/// policy of its tenant.
#[derive(sqlx::FromRow)]
pub struct Live<T> {
    pub application_id: String,
    pub application_revision: Option<i64>,
    pub access_level: i32,
    pub scopes: Vec<String>,
    pub compartments: Vec<String>,
    pub runbook_refs: Vec<String>,
    pub application_ttl: i64,
    pub uid: String,
    pub grant_kind: Option<String>,
    pub grant_subject: Option<String>,
    pub grant_issuer: Option<String>,
    pub grant_rule: Option<String>,
    pub grant_purpose: Option<String>,
    pub grant_revision: Option<i64>,
    pub current_revision: i64,
    pub policy_revision: Option<i64>,
    pub policy_digest: Option<String>,
    /// The time of the database in Unix seconds.
    pub now_seconds: i64,
    pub revoked: bool,
    pub expired: bool,
    pub state: String,
    pub registration: Json<T>,
}

pub async fn live<T>(db: impl PgExecutor<'_>, tenant: &str, jti: &str) -> Result<Option<Live<T>>>
where
    T: DeserializeOwned + Send + Unpin + 'static,
{
    sqlx::query_as(
        "SELECT t.application_id,t.application_revision,t.application_key_id,t.signing_id,
        t.access_level,t.scopes,t.compartments,t.runbook_refs,t.application_ttl,t.uid,
        t.grant_kind,t.grant_subject,t.grant_issuer,t.grant_rule,t.grant_purpose,t.grant_revision,
        r.revision AS current_revision,p.revision AS policy_revision,p.digest AS policy_digest,
        floor(extract(epoch from clock_timestamp()))::bigint AS now_seconds,
        t.revoked_at IS NOT NULL AS revoked,
        t.expires_at<=clock_timestamp() OR r.expires_at<=clock_timestamp() AS expired,
        r.state, r.registration
        FROM access_tokens t JOIN application_registrations r USING (tenant_id,application_id)
        LEFT JOIN application_grant_policies p ON p.tenant_id=t.tenant_id
        WHERE t.tenant_id=$1 AND t.jti=$2",
    )
    .bind(tenant)
    .bind(jti)
    .fetch_optional(db)
    .await
}

/// Makes a grant policy the current one of the tenant. False when a newer
/// revision or other contents under the same revision are stored already.
pub async fn activate_policy(
    db: impl PgExecutor<'_>,
    tenant: &str,
    revision: i64,
    digest: &str,
) -> Result<bool> {
    let changed = sqlx::query("INSERT INTO application_grant_policies(tenant_id,revision,digest)
                VALUES($1,$2,$3) ON CONFLICT (tenant_id) DO UPDATE SET revision=EXCLUDED.revision,digest=EXCLUDED.digest
                WHERE application_grant_policies.revision < EXCLUDED.revision
                   OR (application_grant_policies.revision=EXCLUDED.revision AND application_grant_policies.digest=EXCLUDED.digest)")
        .bind(tenant)
        .bind(revision)
        .bind(digest)
        .execute(db)
        .await?;
    Ok(changed.rows_affected() == 1)
}

/// Locks a registration against changes. False when it does not exist.
pub async fn share(db: impl PgExecutor<'_>, tenant: &str, app: &str) -> Result<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM application_registrations
                    WHERE tenant_id=$1 AND application_id=$2 FOR SHARE",
    )
    .bind(tenant)
    .bind(app)
    .fetch_optional(db)
    .await?;
    Ok(row.is_some())
}

/// Locks the grant policy of the tenant against changes. False without one.
pub async fn share_policy(db: impl PgExecutor<'_>, tenant: &str) -> Result<bool> {
    let row = sqlx::query("SELECT 1 FROM application_grant_policies WHERE tenant_id=$1 FOR SHARE")
        .bind(tenant)
        .fetch_optional(db)
        .await?;
    Ok(row.is_some())
}
