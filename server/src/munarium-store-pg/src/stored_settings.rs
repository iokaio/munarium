// SPDX-License-Identifier: Apache-2.0
//! What a tenant has stored, for the settings page of the console. The
//! projections leave credentials, provider YAML and audit payloads in the
//! tables that own them.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use serde_json::Value;
use sqlx::PgPool;

#[derive(Debug, Clone, Copy)]
pub enum Setting {
    InferenceBindings,
    ActiveIndexes,
    TokenBudgets,
    Vocabulary,
    Governance,
    Prices,
    /// Migration 0039 stores activation as row presence. There is no boolean
    /// column, and a tenant without an activation row uses legacy mode.
    CommandRecovery,
    SourceRetention,
    AccessTokens,
}

/// Name, current settings and time of the last change.
pub type Stored = (String, Option<Value>, Option<DateTime<Utc>>);

impl Setting {
    fn sql(self) -> &'static str {
        match self {
            Self::InferenceBindings => {
                "SELECT collection_id, jsonb_build_object('provider', provider_config, 'state', state, 'revision', revision, 'embedding', embedding, 'rerank', rerank, 'timeout_ms', timeout_ms), updated_at FROM collection_inference_bindings WHERE tenant_id = $1 ORDER BY collection_id"
            }
            Self::ActiveIndexes => {
                "SELECT id, jsonb_build_object('collection', collection_id, 'shape', shape_ref), activated_at FROM index_versions WHERE tenant_id = $1 AND active ORDER BY id"
            }
            Self::TokenBudgets => {
                "SELECT 'Tenant token budgets'::text, budgets, updated_at FROM max_tokens_budgets WHERE tenant_id = $1"
            }
            Self::Vocabulary => {
                "SELECT 'Tenant vocabulary settings'::text, settings || jsonb_build_object('revision', revision), NULL::timestamptz FROM vocabulary_settings WHERE tenant_id = $1"
            }
            Self::Governance => {
                "SELECT DISTINCT ON (collection_id) collection_id, jsonb_build_object('revision', revision, 'policy', policy), recorded_at FROM collection_governance WHERE tenant_id = $1 ORDER BY collection_id, revision DESC"
            }
            Self::Prices => {
                "SELECT id, snapshot, NULL::timestamptz FROM monetary_prices WHERE tenant_id = $1 ORDER BY id"
            }
            Self::CommandRecovery => {
                "SELECT 'Command recovery'::text, jsonb_build_object('enabled', count(*) > 0), max(activated_at) FROM command_recovery_policies WHERE tenant_id = $1"
            }
            Self::SourceRetention => {
                "SELECT source_id, jsonb_build_object('denied', denied, 'hold', hold, 'cleanup_state', cleanup_state), updated_at FROM source_retention WHERE tenant_id = $1 ORDER BY source_id"
            }
            Self::AccessTokens => {
                "SELECT jti, jsonb_build_object('scopes', scopes, 'expires_at', expires_at, 'revoked_at', revoked_at), COALESCE(revoked_at, issued_at) FROM access_tokens WHERE tenant_id = $1 ORDER BY issued_at DESC, jti"
            }
        }
    }

    pub async fn read(self, pool: &PgPool, tenant: &str) -> Result<Vec<Stored>> {
        sqlx::query_as(self.sql())
            .bind(tenant)
            .fetch_all(pool)
            .await
            .map_err(storage_err)
    }
}
