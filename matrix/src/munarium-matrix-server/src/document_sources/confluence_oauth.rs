// SPDX-License-Identifier: Apache-2.0
//! Durable, serialized exchange for a Confluence Cloud grant.

use std::{io, time::Duration};

use munarium_matrix_docsource::{DocError, Result};
use munarium_matrix_docsource_confluence::{
    check_refresh_token, OAuthAccess, OAuthRefreshStore, OAuthRotation, OAuthSession,
    RefreshExchange, SecretRef, EXCHANGE_TIMEOUT,
};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::time::{timeout, timeout_at, Instant};
use zeroize::Zeroizing;

use crate::config::resolve_secret;

#[cfg(test)]
mod tests;

const DB_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_DEADLINE: Duration = Duration::from_secs(22);
const MAX_PLAINTEXT_BYTES: usize = 192 * 1024;

#[derive(Clone)]
pub(super) struct PostgresRefreshStore {
    pub pool: PgPool,
    pub tenant: String,
    pub asset_name: String,
    pub asset_version: i32,
    pub grant_id: String,
    pub key_id: String,
    pub initial_ref: SecretRef,
}

#[derive(sqlx::FromRow)]
struct TokenRow {
    key_id: String,
    grant_id: String,
    asset_version: i32,
    generation: i64,
    sealed_tokens: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    refresh: Zeroizing<String>,
    access: Option<OAuthAccess>,
}

#[derive(Default)]
struct PlaintextSize(usize);

impl io::Write for PlaintextSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .filter(|size| *size <= MAX_PLAINTEXT_BYTES)
            .ok_or_else(|| io::Error::other("OAuth token payload exceeds its limit"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl OAuthRefreshStore for PostgresRefreshStore {
    async fn refresh(
        &self,
        rejected_generation: Option<i64>,
        exchange: RefreshExchange,
    ) -> Result<OAuthSession> {
        let (tx, row) = self.lock_row().await?;
        let generation = row.generation;
        let (key, tokens) = match self.read_tokens(row).await {
            Ok(prepared) => prepared,
            Err(error) => {
                rollback(tx, Instant::now() + DB_TIMEOUT).await;
                return Err(error);
            }
        };
        if let Some(access) = tokens
            .access
            .filter(|access| Some(generation) != rejected_generation && access.reusable())
        {
            timeout(DB_TIMEOUT, tx.commit())
                .await
                .map_err(|_| DocError::Unavailable)?
                .map_err(|_| DocError::Unavailable)?;
            return Ok(OAuthSession {
                generation,
                access,
                reused: true,
            });
        }
        let Some(next_generation) = generation.checked_add(1) else {
            rollback(tx, Instant::now() + DB_TIMEOUT).await;
            return Err(DocError::Denied);
        };

        // The caller's read deadline can expire while the provider rotates the
        // token. Once the exchange starts, keep the transaction alive through
        // persistence even if the caller drops its future.
        let store = self.clone();
        let exchange_deadline = Instant::now() + EXCHANGE_TIMEOUT;
        tokio::spawn(async move {
            let rotation = timeout_at(exchange_deadline, exchange(tokens.refresh))
                .await
                .map_err(|_| DocError::Unavailable)
                .and_then(|result| result);
            let deadline = (Instant::now() + DB_TIMEOUT).min(exchange_deadline + DB_TIMEOUT);
            let outcome = match rotation {
                Ok(rotation) => {
                    store
                        .persist(tx, key, next_generation, rotation, deadline)
                        .await
                }
                Err(error) => {
                    rollback(tx, deadline).await;
                    Err(error)
                }
            };
            if matches!(outcome, Err(DocError::OAuthRebootstrapRequired)) {
                tracing::warn!(
                    tenant = %store.tenant, asset = %store.asset_name,
                    "Confluence OAuth grant needs re-bootstrapping"
                );
            }
            outcome
        })
        .await
        .map_err(|_| DocError::OAuthRebootstrapRequired)?
    }
}

impl PostgresRefreshStore {
    async fn lock_row(&self) -> Result<(Transaction<'static, Postgres>, TokenRow)> {
        let deadline = Instant::now() + LOCK_DEADLINE;
        let mut tx = timeout(DB_TIMEOUT, self.pool.begin())
            .await
            .map_err(|_| DocError::Unavailable)?
            .map_err(|_| DocError::Unavailable)?;
        let result = timeout_at(deadline, self.load_row(&mut tx))
            .await
            .map_err(|_| DocError::Unavailable)
            .and_then(|result| result);
        match result {
            Ok(row) => Ok((tx, row)),
            Err(error) => {
                rollback(tx, Instant::now() + DB_TIMEOUT).await;
                Err(error)
            }
        }
    }

    async fn load_row(&self, tx: &mut Transaction<'_, Postgres>) -> Result<TokenRow> {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut **tx)
            .await
            .map_err(|_| DocError::Unavailable)?;
        sqlx::query(
            "SELECT set_config('lock_timeout', '21s', true),
                    set_config('statement_timeout', '22s', true),
                    set_config('idle_in_transaction_session_timeout', '25s', true),
                    set_config('synchronous_commit', 'on', true)",
        )
        .execute(&mut **tx)
        .await
        .map_err(|_| DocError::Unavailable)?;

        // Lock the asset before the token row, in the same order as apply and
        // physical deletion. Shared locks let replicas contend on the token row.
        let active: Option<i32> = sqlx::query_scalar(
            "SELECT version FROM matrix.assets AS asset
             WHERE tenant_id = $1 AND kind = 'DocumentSource' AND name = $2
               AND version = $3 AND status = 'active'
               AND NOT EXISTS (
                   SELECT 1 FROM matrix.assets AS newer
                   WHERE (newer.tenant_id, newer.kind, newer.name) =
                         (asset.tenant_id, asset.kind, asset.name)
                     AND newer.version > asset.version
               )
             FOR SHARE",
        )
        .bind(&self.tenant)
        .bind(&self.asset_name)
        .bind(self.asset_version)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| DocError::Unavailable)?;
        if active.is_none() {
            return Err(DocError::Denied);
        }

        let (row, bootstrapping) = match self.select_row(tx).await? {
            Some(row) => (row, false),
            None => {
                // A concurrent bootstrap competes for the primary key. The
                // next statement sees the row committed by the winner.
                let inserted = sqlx::query(
                    "INSERT INTO matrix.confluence_oauth_tokens
                         (tenant_id, asset_name, asset_version, grant_id, key_id)
                     VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
                )
                .bind(&self.tenant)
                .bind(&self.asset_name)
                .bind(self.asset_version)
                .bind(&self.grant_id)
                .bind(&self.key_id)
                .execute(&mut **tx)
                .await
                .map_err(|_| DocError::Unavailable)?
                .rows_affected();
                let row = self.select_row(tx).await?.ok_or(DocError::Unavailable)?;
                (row, inserted == 1)
            }
        };
        if row.key_id != self.key_id
            || row.grant_id != self.grant_id
            || row.asset_version != self.asset_version
            || (row.sealed_tokens.is_none() && !bootstrapping)
        {
            return Err(DocError::Denied);
        }
        sqlx::query("SET LOCAL statement_timeout = '5s'")
            .execute(&mut **tx)
            .await
            .map_err(|_| DocError::Unavailable)?;
        Ok(row)
    }

    async fn select_row(&self, tx: &mut Transaction<'_, Postgres>) -> Result<Option<TokenRow>> {
        sqlx::query_as(
            "SELECT key_id, grant_id, asset_version, generation, sealed_tokens
             FROM matrix.confluence_oauth_tokens
             WHERE tenant_id = $1 AND asset_name = $2 FOR UPDATE",
        )
        .bind(&self.tenant)
        .bind(&self.asset_name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| DocError::Unavailable)
    }

    async fn read_tokens(&self, row: TokenRow) -> Result<(LessSafeKey, Tokens)> {
        let key = self.key()?;
        let tokens = if let Some(sealed) = row.sealed_tokens {
            self.open(&key, row.generation, sealed)?
        } else {
            let reference = self.initial_ref.clone();
            let refresh = timeout(
                DB_TIMEOUT,
                tokio::task::spawn_blocking(move || reference.resolve()),
            )
            .await
            .map_err(|_| DocError::Unavailable)?
            .map_err(|_| DocError::Unavailable)??;
            Tokens {
                refresh,
                access: None,
            }
        };
        check_refresh_token(&tokens.refresh)?;
        Ok((key, tokens))
    }

    fn key(&self) -> Result<LessSafeKey> {
        let encoded = Zeroizing::new(resolve_secret(&self.key_id).map_err(|_| DocError::Denied)?);
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(encoded.trim(), &mut *bytes).map_err(|_| DocError::Denied)?;
        UnboundKey::new(&AES_256_GCM, &*bytes)
            .map(LessSafeKey::new)
            .map_err(|_| DocError::Denied)
    }

    fn associated_data(&self, generation: i64) -> Vec<u8> {
        let mut data = b"confluence-oauth@2\0".to_vec();
        let generation = generation.to_be_bytes();
        for field in [
            self.tenant.as_bytes(),
            self.asset_name.as_bytes(),
            self.grant_id.as_bytes(),
            self.key_id.as_bytes(),
            &generation,
        ] {
            data.extend_from_slice(&(field.len() as u64).to_be_bytes());
            data.extend_from_slice(field);
        }
        data
    }

    fn open(&self, key: &LessSafeKey, generation: i64, sealed: Vec<u8>) -> Result<Tokens> {
        let mut sealed = Zeroizing::new(sealed);
        let (nonce, ciphertext) = sealed
            .split_at_mut_checked(NONCE_LEN)
            .ok_or(DocError::Denied)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| DocError::Denied)?;
        let plaintext = key
            .open_in_place(
                nonce,
                Aad::from(self.associated_data(generation)),
                ciphertext,
            )
            .map_err(|_| DocError::Denied)?;
        serde_json::from_slice(plaintext).map_err(|_| DocError::Denied)
    }

    fn seal(&self, key: &LessSafeKey, generation: i64, tokens: &Tokens) -> Result<Vec<u8>> {
        check_refresh_token(&tokens.refresh)?;
        // Count the escaped JSON without buffering it, then write to a fixed
        // slice with room already allocated for the tag. This prevents freed
        // plaintext copies from buffer growth. Ring's key schedule and
        // reqwest's HTTP body buffers remain outside this zeroization.
        let mut size = PlaintextSize::default();
        serde_json::to_writer(&mut size, tokens).map_err(|_| DocError::Denied)?;
        let mut data = Zeroizing::new(vec![0; size.0 + AES_256_GCM.tag_len()]);
        serde_json::to_writer(&mut data[..size.0], tokens).map_err(|_| DocError::Denied)?;
        data.truncate(size.0);
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| DocError::Unavailable)?;
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(self.associated_data(generation)),
            &mut *data,
        )
        .map_err(|_| DocError::Unavailable)?;
        let mut sealed = Vec::with_capacity(nonce.len() + data.len());
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&data);
        Ok(sealed)
    }

    async fn persist(
        &self,
        mut tx: Transaction<'static, Postgres>,
        key: LessSafeKey,
        generation: i64,
        rotation: OAuthRotation,
        deadline: Instant,
    ) -> Result<OAuthSession> {
        let recovery = DocError::OAuthRebootstrapRequired;
        let tokens = Tokens {
            refresh: rotation.refresh_token,
            access: rotation.access,
        };
        let sealed = match self.seal(&key, generation, &tokens) {
            Ok(sealed) => sealed,
            Err(_) => {
                rollback(tx, deadline).await;
                return Err(recovery);
            }
        };
        let updated = timeout_at(
            deadline,
            sqlx::query(
                "UPDATE matrix.confluence_oauth_tokens
                 SET sealed_tokens = $3, generation = $4, updated_at = now()
                 WHERE tenant_id = $1 AND asset_name = $2 AND generation = $4 - 1",
            )
            .bind(&self.tenant)
            .bind(&self.asset_name)
            .bind(sealed)
            .bind(generation)
            .execute(&mut *tx),
        )
        .await
        .is_ok_and(|result| result.is_ok_and(|row| row.rows_affected() == 1));
        if !updated {
            rollback(tx, deadline).await;
            return Err(recovery);
        }
        timeout_at(deadline, tx.commit())
            .await
            .map_err(|_| recovery)?
            .map_err(|_| recovery)?;
        let access = tokens.access.ok_or(DocError::Denied)?;
        Ok(OAuthSession {
            generation,
            access,
            reused: false,
        })
    }
}

async fn rollback(tx: Transaction<'_, Postgres>, deadline: Instant) {
    let _ = timeout_at(deadline, tx.rollback()).await;
}
