// SPDX-License-Identifier: Apache-2.0
//! Issue and check of capability access tokens.
//!
//! Application and grant tokens also need their registration; `applications`
//! checks those.

use crate::config::{AuthMode, Config};
use crate::state::TOKEN_REVOKED_DETAIL;
use munarium_access::{AccessClaims, AccessCtx, AccessError, CapabilityKeys};
use munarium_api_types as dto;
use munarium_core::{KernelError, Result};

pub(crate) struct CapabilityTokens {
    keys: CapabilityKeys,
    /// HS256 secret, for deployments without an Ed25519 key.
    secret: Option<Vec<u8>>,
    default_ttl: u64,
    check_revocation: bool,
    /// Without authentication no caller is a named person.
    open: bool,
    /// The issuance record; None on the memory store.
    records: Option<sqlx::PgPool>,
}

impl std::fmt::Debug for CapabilityTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CapabilityTokens([redacted])")
    }
}

impl CapabilityTokens {
    pub(crate) fn new(config: &Config, records: Option<sqlx::PgPool>) -> Self {
        Self {
            keys: config.token_keys.clone(),
            secret: config.token_secret.clone(),
            default_ttl: config.token_ttl_secs,
            check_revocation: config.token_revocation_check,
            open: matches!(config.auth, AuthMode::Disabled),
            records,
        }
    }

    /// For the application exchange, which prepares and records its own claims.
    pub(crate) fn keys(&self) -> &CapabilityKeys {
        &self.keys
    }

    /// The signature and the lifetime. Revocation is a separate check.
    pub(crate) fn verify(&self, token: &str) -> std::result::Result<AccessClaims, AccessError> {
        self.keys.verify(self.secret.as_deref(), token)
    }

    pub(crate) async fn issue(
        &self,
        issued_by: &str,
        tenant_id: &str,
        req: dto::IssueTokenRequest,
    ) -> Result<dto::IssueTokenResponse> {
        self.issue_in(None, issued_by, tenant_id, req).await
    }

    /// `db` records the token in the caller's transaction.
    pub(crate) async fn issue_in(
        &self,
        db: Option<&mut sqlx::PgConnection>,
        issued_by: &str,
        tenant_id: &str,
        req: dto::IssueTokenRequest,
    ) -> Result<dto::IssueTokenResponse> {
        if munarium_access::requires_named_person(&req.scopes) && self.open {
            return Err(KernelError::Forbidden(
                "requested scope requires a management credential".into(),
            ));
        }
        let keys = &self.keys;
        let prefix = if keys.signing_id().is_some() {
            "ed"
        } else {
            "tok"
        };
        let jti = format!("{prefix}-{}", uuid::Uuid::now_v7().simple());
        let ttl = match req.ttl_secs {
            Some(ttl) => crate::limit_notice::adjust(munarium_limits::Limit::TokenTtl, ttl.into()),
            None => self.default_ttl,
        };
        let claims = munarium_access::prepare_claims(
            req.uid.trim(),
            tenant_id,
            req.access_level,
            req.compartments.clone(),
            req.scopes.clone(),
            req.runbook_refs.clone(),
            req.mcp_sets.clone(),
            ttl,
            jti.clone(),
        )
        .map_err(|e| KernelError::InvalidInput(e.to_string()))?;

        let token = if keys.signing_id().is_some() {
            keys.sign(&claims)
        } else {
            let secret = self.secret.as_deref().ok_or_else(|| {
                KernelError::InvalidInput(
                    "token issuance requires MUNARIUM_TOKEN_SECRET or an Ed25519 signing key"
                        .into(),
                )
            })?;
            munarium_access::mint(secret, &claims)
        }
        .map_err(|_| KernelError::InvalidInput("token signing unavailable".into()))?;
        let expires_at = chrono::DateTime::<chrono::Utc>::from_timestamp(claims.exp, 0)
            .ok_or_else(|| KernelError::InvalidInput("token expiry out of range".into()))?;

        // Issuance audit (pg mode). The memory store keeps dev friction-free.
        if let Some(pool) = &self.records {
            let insert = sqlx::query(
                "INSERT INTO access_tokens
               (tenant_id, jti, uid, access_level, compartments, scopes,
                runbook_refs, mcp_sets, issued_by, expires_at, signing_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
            )
            .bind(tenant_id)
            .bind(&jti)
            .bind(&claims.sub)
            .bind(claims.lvl)
            .bind(&claims.cmp)
            .bind(&claims.scopes)
            .bind(&claims.rb)
            .bind(&claims.mcp_sets)
            .bind(issued_by)
            .bind(expires_at)
            .bind(keys.signing_id());
            match db {
                Some(db) => insert.execute(db).await,
                None => insert.execute(pool).await,
            }
            .map_err(|e| KernelError::Storage(e.to_string()))?;
        }

        Ok(dto::IssueTokenResponse {
            token,
            jti,
            expires_at: expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        })
    }

    /// Whether the record of this token decides. A static token has no record,
    /// and the record of an application's token has its own reader.
    pub(crate) fn reads_record(&self, jti: &str) -> bool {
        !jti.is_empty()
            && !crate::applications::is_application_token(jti)
            && (self.check_revocation || jti.starts_with("ed-"))
    }

    /// Only an HS256 token can go unchecked.
    pub(crate) async fn check_recorded(&self, access: &AccessCtx) -> Result<()> {
        if !self.reads_record(&access.jti) {
            return Ok(());
        }
        let Some(pool) = &self.records else {
            return Ok(());
        };
        lookup(pool, access, false).await
    }

    /// Code Mode requires an issuance row for every token even when general
    /// checks are disabled.
    pub(crate) async fn require_recorded<'a>(
        db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
        access: &AccessCtx,
    ) -> Result<()> {
        lookup(db, access, true).await
    }
}

async fn lookup<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    access: &AccessCtx,
    require_record: bool,
) -> Result<()> {
    let revoked: Option<(Option<chrono::DateTime<chrono::Utc>>,)> =
        sqlx::query_as("SELECT revoked_at FROM access_tokens WHERE tenant_id = $1 AND jti = $2")
            .bind(&access.tenant_id)
            .bind(&access.jti)
            .fetch_optional(db)
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
    match revoked {
        None if require_record => Err(KernelError::Forbidden(
            "The required token issuance record is missing.".into(),
        )),
        Some((Some(_),)) => Err(KernelError::Unauthenticated(TOKEN_REVOKED_DETAIL.into())),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    const SECRET: &[u8] = b"capability-tokens-fixture-secret";

    fn handle(keys: CapabilityKeys, secret: Option<&[u8]>) -> CapabilityTokens {
        CapabilityTokens {
            keys,
            secret: secret.map(Into::into),
            default_ttl: 600,
            check_revocation: true,
            open: false,
            records: None,
        }
    }

    fn signing_key() -> CapabilityKeys {
        let der = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .unwrap();
        let key = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let bundle = serde_json::json!({"signing": {"kid": "now", "key": key}});
        CapabilityKeys::parse(&bundle.to_string()).unwrap()
    }

    fn request(scopes: &[&str]) -> dto::IssueTokenRequest {
        serde_json::from_value(serde_json::json!({
            "uid": "analyst", "access_level": 1, "compartments": [], "scopes": scopes,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn tokens_need_no_server() {
        let signed = handle(signing_key(), None);
        let shared = handle(CapabilityKeys::default(), Some(SECRET));
        for (tokens, other, prefix) in [(&signed, &shared, "ed-"), (&shared, &signed, "tok-")] {
            let issued = tokens
                .issue("manager", "tenant-a", request(&["query"]))
                .await
                .unwrap();
            assert!(issued.jti.starts_with(prefix), "{}", issued.jti);
            let claims = tokens.verify(&issued.token).unwrap();
            assert_eq!(claims.exp - claims.iat, 600);
            assert!(other.verify(&issued.token).is_err());
            let access = AccessCtx::from(claims);
            assert_eq!(access.tenant_id, "tenant-a");
            tokens.check_recorded(&access).await.unwrap();
        }
    }

    #[tokio::test]
    async fn no_key_issues_nothing() {
        let none = handle(CapabilityKeys::default(), None);
        let refused = none
            .issue("manager", "tenant-a", request(&["query"]))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("MUNARIUM_TOKEN_SECRET"));
    }

    #[test]
    fn debug_output_shows_no_key() {
        let shown = format!("{:#?}", handle(signing_key(), Some(SECRET)));
        assert_eq!(shown, "CapabilityTokens([redacted])");
    }
}
