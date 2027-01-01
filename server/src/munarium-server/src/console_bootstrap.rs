// SPDX-License-Identifier: Apache-2.0

use munarium_core::{KernelError, Result};
use munarium_store_pg::DEFAULT_TENANT;
use sha2::{Digest, Sha256};

use crate::{
    config::{AuthMode, ServerRole, StaticRole, StoreKind},
    console_sessions::constant_time_eq,
    state::{AppState, TenantCtx},
};

const TOKEN_PREFIX: &str = "mcb1_";

pub(crate) fn enabled(
    value: Option<&str>,
    store: &StoreKind,
    auth: &AuthMode,
) -> std::result::Result<bool, &'static str> {
    match value {
        None | Some("disabled") => Ok(false),
        Some("enabled") if matches!(auth, AuthMode::Disabled) => {
            Err("MUNARIUM_CONSOLE_BOOTSTRAP=enabled requires MUNARIUM_AUTH_MODE=static")
        }
        Some("enabled") if matches!(store, StoreKind::Memory) => {
            Err("MUNARIUM_CONSOLE_BOOTSTRAP=enabled requires MUNARIUM_STORE=postgres")
        }
        Some("enabled") => Ok(true),
        Some(_) => Err("MUNARIUM_CONSOLE_BOOTSTRAP must be enabled or disabled"),
    }
}

pub(crate) fn configured_management(auth: &AuthMode, tenant: Option<&str>) -> bool {
    matches!(auth, AuthMode::Static(tokens) if tokens.iter().any(
        |(_, id, role)| *role == StaticRole::Mgmt && tenant.is_none_or(|tenant| id == tenant)
    ))
}

pub(crate) fn replaced(state: &AppState) -> bool {
    state.console.proxy.is_some() || configured_management(&state.config.auth, Some(DEFAULT_TENANT))
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn storage(_: sqlx::Error) -> KernelError {
    KernelError::Storage("console bootstrap record unavailable".into())
}

/// Issue once, before binding. An expired row stays put and only the
/// replica whose insert succeeds receives the plaintext to print.
pub(crate) async fn initialize(state: &AppState) -> Result<Option<String>> {
    let Some(pool) = state.pg_pool() else {
        return Ok(None);
    };
    if replaced(state) {
        sqlx::query(
            "UPDATE console_bootstrap SET expires_at = issued_at
              WHERE tenant_id = $1 AND expires_at > clock_timestamp()",
        )
        .bind(DEFAULT_TENANT)
        .execute(pool)
        .await
        .map_err(storage)?;
        return Ok(None);
    }
    // TOKEN_SECRET only issues data-plane access tokens. Those cannot
    // authenticate as a static management principal.
    if !state.console.bootstrap_enabled() || configured_management(&state.config.auth, None) {
        return Ok(None);
    }
    let token = format!("{TOKEN_PREFIX}{}", crate::console_sessions::random_hex64());
    let result = sqlx::query(
        "INSERT INTO console_bootstrap (tenant_id, token_hash, issued_at, expires_at)
         VALUES ($1, $2, now(), now() + interval '24 hours')
         ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(DEFAULT_TENANT)
    .bind(token_hash(&token))
    .execute(pool)
    .await
    .map_err(storage)?;
    Ok((result.rows_affected() == 1).then_some(token))
}

/// The hash binds opaque sessions to the same lifetime as the bootstrap
/// credential, without storing or recovering the plaintext.
pub(crate) async fn active_hash(state: &AppState) -> Result<Option<String>> {
    if !state.console.bootstrap_enabled() || replaced(state) {
        return Ok(None);
    }
    let Some(pool) = state.pg_pool() else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "SELECT token_hash FROM console_bootstrap WHERE tenant_id = $1 AND expires_at > now()",
    )
    .bind(DEFAULT_TENANT)
    .fetch_optional(pool)
    .await
    .map_err(storage)
}

pub(crate) fn tenant() -> TenantCtx {
    TenantCtx {
        tenant_id: DEFAULT_TENANT.to_owned(),
        role: ServerRole::Mgmt,
        disabled_mode: false,
    }
}

pub(crate) async fn verify(state: &AppState, token: &str) -> Result<Option<String>> {
    let Some(random) = token.strip_prefix(TOKEN_PREFIX) else {
        return Ok(None);
    };
    if random.len() != 64 || !random.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    Ok(active_hash(state)
        .await?
        .filter(|hash| constant_time_eq(&token_hash(token), hash)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_startup_validation() {
        let auth = AuthMode::Static(vec![]);
        assert_eq!(enabled(None, &StoreKind::Memory, &auth), Ok(false));
        assert_eq!(
            enabled(Some("enabled"), &StoreKind::Postgres, &auth),
            Ok(true)
        );
        assert!(enabled(Some("enabled"), &StoreKind::Memory, &auth)
            .unwrap_err()
            .contains("MUNARIUM_STORE=postgres"));
        assert!(
            enabled(Some("enabled"), &StoreKind::Postgres, &AuthMode::Disabled)
                .unwrap_err()
                .contains("MUNARIUM_AUTH_MODE=static")
        );
        assert!(enabled(Some("yes"), &StoreKind::Postgres, &auth).is_err());
    }
}
