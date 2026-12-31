// SPDX-License-Identifier: Apache-2.0
//! Direct authorization code flow. The database owns the five-minute attempt.
//! No database connection is held over a network request.

use super::{Claims, Direct, Verifier};
use crate::console_sessions::{constant_time_eq, random_hex64};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

type Result<T> = std::result::Result<T, &'static str>;
const PROVIDER: &str = "provider_unavailable";
const STORAGE: &str = "attempt_store_unavailable";
const LIMIT: i64 = 20_000;

#[derive(Debug)]
pub(super) struct CachedDiscovery {
    until: tokio::time::Instant,
    result: Result<Endpoints>,
}

#[derive(Debug, Clone)]
pub(super) struct Endpoints {
    pub(super) keys: Url,
    authorize: Url,
    token: Url,
    end: Option<Url>,
}

impl Verifier {
    // One shared refresh per verifier. The key cache may await this lock,
    // so discovery never acquires the key cache or opens a database transaction.
    pub(super) async fn endpoints(&self) -> Result<Endpoints> {
        let mut cache = self.direct_discovery.as_ref().ok_or(PROVIDER)?.lock().await;
        if let Some(entry) = cache
            .as_ref()
            .filter(|entry| tokio::time::Instant::now() < entry.until)
        {
            return entry.result.clone();
        }
        let result = self.load_endpoints().await;
        let ttl = if result.is_ok() {
            super::REFRESH
        } else {
            super::RETRY
        };
        *cache = Some(CachedDiscovery {
            until: tokio::time::Instant::now() + ttl,
            result: result.clone(),
        });
        result
    }

    #[cfg(test)]
    pub(crate) async fn expire_discovery(&self) {
        let mut cache = self.direct_discovery.as_ref().unwrap().lock().await;
        cache.as_mut().unwrap().until = tokio::time::Instant::now();
    }

    async fn load_endpoints(&self) -> Result<Endpoints> {
        let (document, keys) = self.discovery().await.map_err(|_| PROVIDER)?;
        let endpoint = |key: &str| {
            let raw = document
                .endpoints
                .get(key)
                .and_then(|v| v.as_str())
                .ok_or(PROVIDER)?;
            self.endpoint(raw).map_err(|_| PROVIDER)
        };
        let authorize = endpoint("authorization_endpoint")?;
        if authorize.query_pairs().any(|(name, _)| {
            matches!(
                name.as_ref(),
                "client_id"
                    | "response_type"
                    | "scope"
                    | "redirect_uri"
                    | "state"
                    | "nonce"
                    | "code_challenge"
                    | "code_challenge_method"
                    | "response_mode"
                    | "request"
                    | "request_uri"
            )
        }) {
            return Err(PROVIDER);
        }
        Ok(Endpoints {
            keys,
            authorize,
            token: endpoint("token_endpoint")?,
            end: document
                .endpoints
                .contains_key("end_session_endpoint")
                .then(|| endpoint("end_session_endpoint"))
                .transpose()?,
        })
    }

    pub(crate) async fn end_session(&self) -> Option<Url> {
        self.endpoints().await.ok()?.end
    }
}

fn digest(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

fn registration(client: &Direct, verifier: &Verifier, fleet: &str) -> String {
    digest(
        &serde_json::json!([
            client.redirect_uri,
            verifier.issuer,
            verifier.audience,
            fleet
        ])
        .to_string(),
    )
}

pub(crate) async fn new_attempt(
    pool: &PgPool,
    fleet: &str,
    client: &Direct,
    verifier: &Verifier,
    page: &str,
) -> Result<(Url, String)> {
    let mut authorize = verifier.endpoints().await?.authorize;
    let state = random_hex64();
    let binding = random_hex64();
    let pkce = random_hex64();
    let nonce = random_hex64();
    // Serialize admission across replicas. Each statement sees commits made
    // before it acquired the lock. Keep used rows briefly to diagnose reuse.
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await
        .map_err(|_| STORAGE)?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('munarium.console_oidc_attempts', 0))",
    )
    .execute(&mut *tx)
    .await
    .map_err(|_| STORAGE)?;
    // Bound cleanup after an idle period. At capacity always make room for
    // the new browser, even if every older attempt is still live.
    sqlx::query(
        "WITH oldest AS (
            SELECT state_hash, expires_at FROM console_oidc_attempts
            ORDER BY expires_at, state_hash LIMIT 64
         ), pruned AS (
            DELETE FROM console_oidc_attempts WHERE state_hash IN (
                SELECT state_hash FROM oldest WHERE expires_at <= statement_timestamp()
                UNION ALL
                (SELECT state_hash FROM oldest
                 WHERE (SELECT count(*) FROM console_oidc_attempts) >= $7
                 ORDER BY expires_at, state_hash LIMIT 1)
            )
         )
         INSERT INTO console_oidc_attempts (state_hash, browser_hash, registration, nonce, verifier, page)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(digest(&state))
    .bind(digest(&binding))
    .bind(registration(client, verifier, fleet))
    .bind(&nonce)
    .bind(&pkce)
    .bind(page)
    .bind(LIMIT)
    .execute(&mut *tx)
    .await
    .map_err(|_| STORAGE)?;
    tx.commit().await.map_err(|_| STORAGE)?;
    authorize
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &verifier.audience)
        .append_pair("redirect_uri", &client.redirect_uri)
        .append_pair("scope", "openid")
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &digest(&pkce))
        .append_pair("code_challenge_method", "S256");
    Ok((authorize, binding))
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

#[derive(Deserialize)]
struct Tokens {
    id_token: Option<String>,
    error: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Attempt {
    browser_hash: String,
    registration: String,
    expired: bool,
    nonce: Option<String>,
    verifier: Option<String>,
    page: String,
}

pub(crate) async fn redeem(
    pool: &PgPool,
    fleet: &str,
    client: &Direct,
    verifier: &Verifier,
    uri: &axum::http::Uri,
    binding: &str,
) -> Result<(Claims, String)> {
    let axum::extract::Query(reply) =
        axum::extract::Query::<Callback>::try_from_uri(uri).map_err(|_| "invalid_state")?;
    let state_hash = digest(&reply.state);
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await
        .map_err(|_| STORAGE)?;
    let row: Attempt = sqlx::query_as(
        "SELECT browser_hash, registration, expires_at <= clock_timestamp() AS expired, nonce, verifier, page
           FROM console_oidc_attempts WHERE state_hash = $1 FOR UPDATE",
    )
    .bind(&state_hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| STORAGE)?
    .ok_or("invalid_state")?;
    if !constant_time_eq(&row.browser_hash, &digest(binding)) {
        return Err("wrong_browser");
    }
    if row.registration != registration(client, verifier, fleet) {
        return Err("wrong_registration");
    }
    if row.expired {
        return Err("attempt_expired");
    }
    let nonce = row.nonce.ok_or("attempt_reused")?;
    let pkce = row.verifier.ok_or("attempt_reused")?;
    let consumed = sqlx::query(
        "UPDATE console_oidc_attempts SET nonce = NULL, verifier = NULL
          WHERE state_hash = $1 AND expires_at > clock_timestamp()",
    )
    .bind(&state_hash)
    .execute(&mut *tx)
    .await
    .map_err(|_| STORAGE)?;
    tx.commit().await.map_err(|_| STORAGE)?;
    if consumed.rows_affected() != 1 {
        return Err("attempt_expired");
    }
    if reply.error.is_some() {
        return Err("provider_error");
    }
    if reply.iss.is_some_and(|iss| iss != verifier.issuer) {
        return Err("wrong_issuer");
    }
    let code = reply.code.filter(|c| !c.is_empty()).ok_or("missing_code")?;
    let endpoint = verifier.endpoints().await?.token;
    let mut request = verifier.client.post(endpoint.clone());
    let mut fields = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", client.redirect_uri.as_str()),
        ("code_verifier", pkce.as_str()),
    ];
    if let Some(secret) = &client.secret {
        // HTTP Basic uses form-encoded credentials (RFC 6749 section 2.3.1).
        // Use the URL library's form serializer on a local copy. The request
        // above always uses the unmodified token endpoint.
        let encode = |value: &str| {
            let mut local = endpoint.clone();
            local.query_pairs_mut().clear().append_pair("", value);
            local
                .query()
                .and_then(|q| q.strip_prefix('='))
                .map(str::to_owned)
                .ok_or(PROVIDER)
        };
        request = request.basic_auth(encode(&verifier.audience)?, Some(encode(secret.expose())?));
    } else {
        fields.push(("client_id", &verifier.audience));
    }
    let tokens: Tokens = verifier
        .send(request.form(&fields))
        .await
        .map_err(|_| PROVIDER)?;
    if tokens.error.is_some() {
        return Err("provider_error");
    }
    let claims = verifier
        .verify(&tokens.id_token.ok_or("provider_error")?)
        .await
        .map_err(|reason| reason.code())?;
    if !claims
        .nonce
        .as_deref()
        .is_some_and(|v| constant_time_eq(v, &nonce))
    {
        return Err("wrong_nonce");
    }
    let now = chrono::Utc::now().timestamp();
    if !(now - 360..=now + 60).contains(&claims.issued_at) {
        return Err("token_age");
    }
    Ok((claims, row.page))
}
