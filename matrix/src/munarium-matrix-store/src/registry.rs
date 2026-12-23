// SPDX-License-Identifier: Apache-2.0
//! The asset registry: apply, resolve, list.
//!
//! The apply rule is the same one the server uses for shapes, and for the same
//! reason: **the same version with different bytes is refused.** Assets are
//! provenance — a sealed artifact names `open-pipeline-by-region@2`, and if
//! that name could come to mean different SQL next week the citation would be
//! a lie. Publishing new content means publishing a new version.

use crate::{MatrixStore, Result, StoreError};

/// `(kind, name, version, yaml, yaml_hash, source_name, created_at)` — the
/// asset row, named so the two read paths below agree on its shape by
/// construction rather than by matching tuple arity at a glance.
type AssetRow = (String, String, i32, String, String, Option<String>, String);
type SourceVersions = std::collections::BTreeMap<(String, String), Vec<(i32, Option<String>)>>;
use munarium_matrix_types::{
    document_sources::{confluence, DocumentConnector},
    parse_asset, Asset, DocumentSourceDoc,
};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub struct StoredAsset {
    pub tenant_id: String,
    pub kind: String,
    pub name: String,
    pub version: u32,
    pub yaml: String,
    pub yaml_hash: String,
    pub source_name: Option<String>,
    pub created_at: String,
}

impl StoredAsset {
    pub fn asset_ref(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }

    pub fn parse(&self) -> std::result::Result<Asset, munarium_matrix_types::ParseError> {
        parse_asset(&self.yaml)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub asset_ref: String,
    pub kind: String,
    /// True when the applied bytes were already there. An idempotent re-apply
    /// is a normal part of GitOps, so it is a success, not a conflict.
    pub unchanged: bool,
}

fn hash(yaml: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(yaml.as_bytes())))
}

/// OAuth grants are dedicated to a document source. Policy and scan changes
/// can advance the asset version without replacing the underlying grant.
pub fn confluence_grant_id(asset: &DocumentSourceDoc) -> Option<String> {
    let connection = confluence::Connection::parse(&asset.spec).ok()?;
    let confluence::Site::Cloud(cloud) = connection.site else {
        return None;
    };
    let confluence::Authentication::OAuth { client_id, .. } = connection.auth else {
        return None;
    };
    Some(hex::encode(Sha256::digest(
        serde_json::json!([cloud, client_id, connection.identity]).to_string(),
    )))
}

/// The source an asset belongs to, denormalized for listing and joins.
fn source_of(asset: &Asset) -> Option<String> {
    match asset {
        Asset::DataSource(_) | Asset::DocumentSource(_) | Asset::QueryDocument(_) => None,
        Asset::QueryContract(c) => Some(c.spec.source.clone()),
        Asset::ClaimMapping(m) => Some(m.spec.source.clone()),
        Asset::MetricView(m) => Some(m.spec.source.clone()),
        Asset::DataView(m) => Some(m.spec.source.clone()),
    }
}

impl MatrixStore {
    /// Copy legacy state when the source version identifies one matching principal.
    pub(crate) async fn backfill_class_state(&self) -> Result<()> {
        use munarium_matrix_types::assets::AuthorizationStrategy;
        use std::collections::BTreeMap;
        let rows: Vec<(String, String, i32, String)> = sqlx::query_as(
            "SELECT tenant_id, name, version, yaml FROM matrix.assets WHERE kind = 'DataSource' ORDER BY tenant_id, name, version",
        ).fetch_all(self.pool()).await?;
        let mut sources: SourceVersions = BTreeMap::new();
        for (tenant, name, version, yaml) in rows {
            let class = match parse_asset(&yaml) {
                Ok(Asset::DataSource(source)) => {
                    let auth = &source.spec.authorization;
                    match (auth.strategy, auth.classes.as_slice()) {
                        (AuthorizationStrategy::SourceNative, []) => {
                            Some("source-native".to_string())
                        }
                        (AuthorizationStrategy::SourceNative, [class])
                            if class.credential_ref.is_none()
                                || class.credential_ref == source.spec.credential_ref =>
                        {
                            Some(class.name.clone())
                        }
                        (AuthorizationStrategy::PerClassPrincipals, [class])
                            if class.credential_ref.is_some()
                                && class.credential_ref == source.spec.credential_ref =>
                        {
                            Some(class.name.clone())
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            sources
                .entry((tenant, name))
                .or_default()
                .push((version, class));
        }
        let mappings: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT tenant_id, name, yaml FROM matrix.assets WHERE kind = 'ClaimMapping' ORDER BY tenant_id, name, version",
        ).fetch_all(self.pool()).await?;
        let mut mapping_sources: BTreeMap<(String, String), Vec<Option<String>>> = BTreeMap::new();
        for (tenant, name, yaml) in mappings {
            let source = match parse_asset(&yaml) {
                Ok(Asset::ClaimMapping(mapping)) => Some(mapping.spec.source.clone()),
                _ => None,
            };
            mapping_sources
                .entry((tenant, name))
                .or_default()
                .push(source);
        }
        for ((tenant, mapping), declared) in mapping_sources {
            let [Some(source)] = declared.as_slice() else {
                continue;
            };
            let Some([(_, Some(class))]) = sources
                .get(&(tenant.clone(), source.clone()))
                .map(Vec::as_slice)
            else {
                continue;
            };
            let mut tx = self.pool().begin().await?;
            sqlx::query("UPDATE matrix.mapping_jobs SET class_name=$3 WHERE tenant_id=$1 AND mapping_name=$2 AND class_name IS NULL")
                .bind(&tenant).bind(&mapping).bind(class).execute(&mut *tx).await?;
            sqlx::query("UPDATE matrix.mapping_runs SET class_name=$3 WHERE tenant_id=$1 AND mapping_name=$2 AND class_name IS NULL")
                .bind(&tenant).bind(&mapping).bind(class).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        for ((tenant, source), versions) in sources {
            let fingerprint_unambiguous = versions.len() == 1;
            for (version, class) in versions {
                let Some(class) = class else { continue };
                let version = version.to_string();
                let mut tx = self.pool().begin().await?;
                let marker = sqlx::query("INSERT INTO matrix.class_state_backfilled (tenant_id, source_name, version) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING")
                    .bind(&tenant).bind(&source).bind(&version).execute(&mut *tx).await?;
                if marker.rows_affected() == 1 {
                    sqlx::query("INSERT INTO matrix.class_sync_checkpoints (tenant_id, source_name, entity, version, class_name, watermark, tie_break, event_position, schema_fingerprint, updated_at) SELECT tenant_id, source_name, entity, version, $4, watermark, tie_break, event_position, schema_fingerprint, updated_at FROM matrix.sync_checkpoints WHERE tenant_id=$1 AND source_name=$2 AND version=$3 ON CONFLICT DO NOTHING")
                        .bind(&tenant).bind(&source).bind(&version).bind(&class).execute(&mut *tx).await?;
                    if fingerprint_unambiguous {
                        sqlx::query("UPDATE matrix.sync_runs SET class_name=$3, source_version=$4 WHERE tenant_id=$1 AND source_name=$2 AND class_name IS NULL")
                            .bind(&tenant).bind(&source).bind(&class).bind(&version).execute(&mut *tx).await?;
                        sqlx::query("INSERT INTO matrix.class_schema_fingerprints (tenant_id, source_name, entity, version, class_name, fingerprint, columns_json, observed_at) SELECT tenant_id, source_name, entity, $3, $4, fingerprint, columns_json, observed_at FROM matrix.schema_fingerprints WHERE tenant_id=$1 AND source_name=$2 ON CONFLICT DO NOTHING")
                            .bind(&tenant).bind(&source).bind(&version).bind(&class).execute(&mut *tx).await?;
                    }
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }

    /// Apply one asset. Idempotent for identical bytes; a conflict otherwise.
    pub async fn apply_asset(
        &self,
        tenant: &str,
        asset: &Asset,
        yaml: &str,
    ) -> Result<ApplyOutcome> {
        self.apply_reviewed_asset(tenant, asset, yaml, None).await
    }

    pub(crate) async fn lock_asset(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: &str,
        kind: &str,
        name: &str,
    ) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("matrix.assets:{tenant}:{kind}:{name}"))
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Compare the latest version under the same per-asset lock used for every apply.
    /// Expected version zero means the asset is new.
    pub async fn apply_reviewed_asset(
        &self,
        tenant: &str,
        asset: &Asset,
        yaml: &str,
        expected_version: Option<i32>,
    ) -> Result<ApplyOutcome> {
        let meta = asset.metadata();
        let kind = asset.kind();
        if let Asset::DocumentSource(source) = asset {
            if source.spec.connector == DocumentConnector::Confluence
                && !munarium_matrix_types::validate::is_valid(&asset.validate())
            {
                // Also protect callers that use the store without REST validation.
                return Err(StoreError::Conflict(
                    "invalid Confluence document source".into(),
                ));
            }
        }
        let h = hash(yaml);
        let mut tx = self.pool().begin().await?;
        if matches!(asset, Asset::DocumentSource(_)) {
            crate::document_sources::lock_document_asset(&mut tx, tenant, &meta.name).await?;
        } else {
            Self::lock_asset(&mut tx, tenant, kind, &meta.name).await?;
        }
        if let Some(expected) = expected_version {
            let latest = sqlx::query_scalar::<_, Option<i32>>(
                "SELECT max(version) FROM matrix.assets
                  WHERE tenant_id = $1 AND kind = $2 AND name = $3",
            )
            .bind(tenant)
            .bind(kind)
            .bind(&meta.name)
            .fetch_one(&mut *tx)
            .await?;
            if latest != (expected != 0).then_some(expected) {
                return Err(StoreError::StaleReview);
            }
        }

        let existing: Option<(String,)> = sqlx::query_as(
            "SELECT yaml_hash FROM matrix.assets
              WHERE tenant_id = $1 AND kind = $2 AND name = $3 AND version = $4",
        )
        .bind(tenant)
        .bind(kind)
        .bind(&meta.name)
        .bind(meta.version as i32)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((stored,)) = existing {
            if stored == h {
                return Ok(ApplyOutcome {
                    asset_ref: meta.asset_ref(),
                    kind: kind.to_string(),
                    unchanged: true,
                });
            }
            return Err(StoreError::Conflict(format!(
                "{kind} {} is already applied with different content; bump the version \
                 (a version is provenance — sealed evidence cites it)",
                meta.asset_ref()
            )));
        }

        // A reviewed apply must be reviewed again if the mapping was promoted
        // after the operator read the version they intend to replace.
        if kind == "ClaimMapping"
            && expected_version.is_some_and(|expected| (meta.version as i32) > expected)
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM matrix.mapping_promotions
                                 WHERE tenant_id = $1 AND mapping_name = $2
                                   AND mapping_version = $3 AND demoted_at IS NULL)",
            )
            .bind(tenant)
            .bind(&meta.name)
            .bind(expected_version)
            .fetch_one(&mut *tx)
            .await?
        {
            return Err(StoreError::StaleReview);
        }

        // Preserve idempotence if the row was inserted by an older process
        // that does not use the lock above.
        let inserted = sqlx::query(
            "INSERT INTO matrix.assets (tenant_id, kind, name, version, yaml, yaml_hash, source_name)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(kind)
        .bind(&meta.name)
        .bind(meta.version as i32)
        .bind(yaml)
        .bind(&h)
        .bind(source_of(asset))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            if expected_version.is_some() {
                return Err(StoreError::StaleReview);
            }
            let stored: Option<(String,)> = sqlx::query_as(
                "SELECT yaml_hash FROM matrix.assets
                  WHERE tenant_id = $1 AND kind = $2 AND name = $3 AND version = $4",
            )
            .bind(tenant)
            .bind(kind)
            .bind(&meta.name)
            .bind(meta.version as i32)
            .fetch_optional(&mut *tx)
            .await?;
            return match stored {
                Some((stored,)) if stored == h => Ok(ApplyOutcome {
                    asset_ref: meta.asset_ref(),
                    kind: kind.to_string(),
                    unchanged: true,
                }),
                _ => Err(StoreError::Conflict(format!(
                    "{kind} {} was applied concurrently with different content; bump the version",
                    meta.asset_ref()
                ))),
            };
        }

        // Earlier versions stay resolvable but stop being "latest".
        sqlx::query(
            "UPDATE matrix.assets SET status = 'superseded', updated_at = now()
              WHERE tenant_id = $1 AND kind = $2 AND name = $3 AND version < $4",
        )
        .bind(tenant)
        .bind(kind)
        .bind(&meta.name)
        .bind(meta.version as i32)
        .execute(&mut *tx)
        .await?;

        if let Asset::DocumentSource(source) = asset {
            let grant = confluence_grant_id(source);
            sqlx::query(
                "DELETE FROM matrix.confluence_oauth_tokens
                 WHERE tenant_id = $1 AND asset_name = $2 AND asset_version < $3
                   AND grant_id IS DISTINCT FROM $4",
            )
            .bind(tenant)
            .bind(&meta.name)
            .bind(meta.version as i32)
            .bind(grant.as_deref())
            .execute(&mut *tx)
            .await?;
            let carried_key: Option<String> = sqlx::query_scalar(
                "UPDATE matrix.confluence_oauth_tokens SET asset_version = $3, updated_at = now()
                 WHERE tenant_id = $1 AND asset_name = $2 AND asset_version < $3
                   AND grant_id = $4
                 RETURNING key_id",
            )
            .bind(tenant)
            .bind(&meta.name)
            .bind(meta.version as i32)
            .bind(grant.as_deref())
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(carried_key) = carried_key {
                let configured_key = source.spec.connection.credential_refs.get("encryptionKey");
                if configured_key != Some(&carried_key) {
                    tx.rollback().await?;
                    return Err(StoreError::Conflict(
                        "cannot change the encryption key of a retained Confluence grant; apply a new identity and re-bootstrap".into(),
                    ));
                }
            }
        }

        if let Asset::DocumentSource(source) = asset {
            if source.spec.connector == DocumentConnector::Folder {
                sqlx::query(
                    "INSERT INTO matrix.folder_poll_schedules (tenant_id, source_name, asset_version)
                     SELECT $1, $2, $3 WHERE NOT EXISTS (
                         SELECT 1 FROM matrix.assets
                          WHERE tenant_id = $1 AND kind = 'DocumentSource'
                            AND name = $2 AND version > $3
                     )
                     ON CONFLICT (tenant_id, source_name) DO UPDATE
                        SET asset_version = EXCLUDED.asset_version, next_poll_at = now()
                      WHERE matrix.folder_poll_schedules.asset_version < EXCLUDED.asset_version",
                )
                .bind(tenant)
                .bind(&meta.name)
                .bind(meta.version as i32)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query(
                    "DELETE FROM matrix.folder_poll_schedules
                      WHERE tenant_id = $1 AND source_name = $2 AND asset_version <= $3",
                )
                .bind(tenant)
                .bind(&meta.name)
                .bind(meta.version as i32)
                .execute(&mut *tx)
                .await?;
            }
        }

        tx.commit().await?;

        Ok(ApplyOutcome {
            asset_ref: meta.asset_ref(),
            kind: kind.to_string(),
            unchanged: false,
        })
    }

    /// Resolve `name` (latest) or `name@version` (exact).
    pub async fn get_asset(
        &self,
        tenant: &str,
        kind: &str,
        name_or_ref: &str,
    ) -> Result<StoredAsset> {
        let (name, version) = match name_or_ref.split_once('@') {
            Some((n, v)) => (n, v.parse::<i32>().ok()),
            None => (name_or_ref, None),
        };
        let row: Option<AssetRow> = match version {
            Some(v) => {
                sqlx::query_as(
                    "SELECT kind, name, version, yaml, yaml_hash, source_name, created_at::text
                           FROM matrix.assets
                          WHERE tenant_id = $1 AND kind = $2 AND name = $3 AND version = $4",
                )
                .bind(tenant)
                .bind(kind)
                .bind(name)
                .bind(v)
                .fetch_optional(self.pool())
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT kind, name, version, yaml, yaml_hash, source_name, created_at::text
                           FROM matrix.assets
                          WHERE tenant_id = $1 AND kind = $2 AND name = $3
                          ORDER BY version DESC LIMIT 1",
                )
                .bind(tenant)
                .bind(kind)
                .bind(name)
                .fetch_optional(self.pool())
                .await?
            }
        };
        let (kind, name, version, yaml, yaml_hash, source_name, created_at) =
            row.ok_or_else(|| StoreError::NotFound {
                kind: "asset",
                id: name_or_ref.to_string(),
            })?;
        Ok(StoredAsset {
            tenant_id: tenant.to_string(),
            kind,
            name,
            version: version as u32,
            yaml,
            yaml_hash,
            source_name,
            created_at,
        })
    }

    /// Every asset of a kind. `latest_only` collapses to one row per name.
    pub async fn list_assets(
        &self,
        tenant: &str,
        kind: Option<&str>,
        latest_only: bool,
    ) -> Result<Vec<StoredAsset>> {
        let sql = if latest_only {
            "SELECT DISTINCT ON (kind, name)
                    kind, name, version, yaml, yaml_hash, source_name, created_at::text
               FROM matrix.assets
              WHERE tenant_id = $1 AND ($2::text IS NULL OR kind = $2)
              ORDER BY kind, name, version DESC"
        } else {
            "SELECT kind, name, version, yaml, yaml_hash, source_name, created_at::text
               FROM matrix.assets
              WHERE tenant_id = $1 AND ($2::text IS NULL OR kind = $2)
              ORDER BY kind, name, version DESC"
        };
        let rows: Vec<AssetRow> = sqlx::query_as(sql)
            .bind(tenant)
            .bind(kind)
            .fetch_all(self.pool())
            .await?;
        Ok(rows
            .into_iter()
            .map(
                |(kind, name, version, yaml, yaml_hash, source_name, created_at)| StoredAsset {
                    tenant_id: tenant.to_string(),
                    kind,
                    name,
                    version: version as u32,
                    yaml,
                    yaml_hash,
                    source_name,
                    created_at,
                },
            )
            .collect())
    }

    /// Pin the allowed values for a parameter at introspect time.
    pub async fn pin_parameter_domain(
        &self,
        tenant: &str,
        contract: &str,
        version: u32,
        parameter: &str,
        values: &[String],
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO matrix.parameter_domains
               (tenant_id, contract_name, contract_version, parameter, values_json)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, contract_name, contract_version, parameter)
             DO UPDATE SET values_json = EXCLUDED.values_json, pinned_at = now()",
        )
        .bind(tenant)
        .bind(contract)
        .bind(version as i32)
        .bind(parameter)
        .bind(serde_json::to_value(values).unwrap_or(serde_json::Value::Null))
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn parameter_domain(
        &self,
        tenant: &str,
        contract: &str,
        version: u32,
        parameter: &str,
    ) -> Result<Option<Vec<String>>> {
        let row: Option<(serde_json::Value,)> = sqlx::query_as(
            "SELECT values_json FROM matrix.parameter_domains
              WHERE tenant_id = $1 AND contract_name = $2 AND contract_version = $3
                AND parameter = $4",
        )
        .bind(tenant)
        .bind(contract)
        .bind(version as i32)
        .bind(parameter)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.and_then(|(v,)| serde_json::from_value(v).ok()))
    }

    /// Record the observed schema fingerprint for an entity.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_fingerprint(
        &self,
        tenant: &str,
        source: &str,
        entity: &str,
        version: &str,
        class: &str,
        fingerprint: &str,
        columns: &serde_json::Value,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO matrix.class_schema_fingerprints
               (tenant_id, source_name, entity, fingerprint, columns_json, version, class_name)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (tenant_id, source_name, entity, version, class_name)
             DO UPDATE SET fingerprint = EXCLUDED.fingerprint,
                           columns_json = EXCLUDED.columns_json,
                           observed_at = now()",
        )
        .bind(tenant)
        .bind(source)
        .bind(entity)
        .bind(fingerprint)
        .bind(columns)
        .bind(version)
        .bind(class)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn known_fingerprint(
        &self,
        tenant: &str,
        source: &str,
        entity: &str,
        version: &str,
        class: &str,
    ) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT fingerprint FROM matrix.class_schema_fingerprints
              WHERE tenant_id = $1 AND source_name = $2 AND entity = $3 AND version = $4 AND class_name = $5",
        )
        .bind(tenant)
        .bind(source)
        .bind(entity)
        .bind(version)
        .bind(class)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(|(f,)| f))
    }
}
