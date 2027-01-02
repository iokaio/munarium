// SPDX-License-Identifier: Apache-2.0
//! Cursor, item state and operator denial events for document-source sync.
//! A full enumeration records visits against the epoch in its scoped checkpoint.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

use chrono::{DateTime, Utc};
use munarium_matrix_types::dto::{
    DocumentSkipStatus, DocumentSourceItemStatus, PendingDocumentDenial,
};
use sqlx::{Acquire, Postgres, QueryBuilder, Transaction};

use crate::{new_id, MatrixStore, Result, StoreError};

#[derive(Clone, PartialEq, Eq)]
pub struct DocumentSourceKey {
    pub tenant: String,
    pub asset_ref: String,
}

impl DocumentSourceKey {
    fn name_and_version(&self) -> Result<(&str, i32)> {
        self.asset_ref
            .rsplit_once('@')
            .and_then(|(name, version)| {
                version
                    .parse::<u32>()
                    .ok()
                    .and_then(|version| i32::try_from(version).ok())
                    .filter(|&version| version > 0)
                    .map(|version| (name, version))
            })
            .ok_or_else(|| StoreError::Conflict("invalid document source asset reference".into()))
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DocumentItemState {
    pub path: String,
    pub version: String,
    pub content_hash: Option<String>,
    pub mapped_class: Option<String>,
    pub server_path: Option<String>,
    pub generation: i64,
    pub principal_digest: Option<String>,
    pub present: bool,
    pub provenance: Option<serde_json::Value>,
}

#[derive(Debug)]
pub struct DocumentDenial {
    pub item_id: String,
    pub reason: &'static str,
    pub mapped_class: Option<String>,
    pub server_path: Option<String>,
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentMeter {
    pub items: u64,
    pub bytes: u64,
    pub unchanged: u64,
    pub skips: BTreeMap<&'static str, u64>,
    pub latest_modified_at: Option<DateTime<Utc>>,
}

/// Serialize workers for one tenant and asset version through row locking.
/// Dropping an unfinished page rolls back the cursor and all local changes.
pub struct DocumentPage {
    tx: Transaction<'static, Postgres>,
    key: DocumentSourceKey,
    cursor: Option<String>,
    pending_cursor: Option<String>,
    use_pending_cursor: bool,
    scope_id: Option<String>,
    enumeration_id: Option<String>,
    enumeration_epoch: i64,
    close_incomplete: bool,
}

pub struct DocumentEnumerationPage<'a> {
    pub seen: &'a [String],
    pub complete: bool,
}

#[derive(Debug, Default)]
pub struct DocumentPageCommit {
    pub deletions: u64,
    pub cancelled: bool,
}

impl MatrixStore {
    /// List a page of current skip diagnostics within one source and tenant.
    pub async fn list_document_skips(
        &self,
        key: &DocumentSourceKey,
        after: &str,
        limit: i64,
    ) -> Result<Vec<DocumentSkipStatus>> {
        let rows: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT item_id, reason, observed_at FROM matrix.document_source_skips
             WHERE tenant_id = $1 AND asset_ref = $2 AND item_id > $3
             ORDER BY item_id LIMIT $4",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .bind(after)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(item_id, reason, observed_at)| DocumentSkipStatus {
                item_id,
                reason,
                observed_at,
            })
            .collect())
    }

    /// Abandon an active traversal without discarding item state or visit marks.
    /// The next traversal starts without a cursor and uses a fresh epoch.
    pub async fn reset_document_pass(&self, key: &DocumentSourceKey) -> Result<bool> {
        self.reset_reviewed_pass(key, None).await
    }

    /// An optional enumeration id pins the reviewed traversal, even when a new
    /// traversal has started for the same asset version.
    pub async fn reset_reviewed_pass(
        &self,
        key: &DocumentSourceKey,
        expected_id: Option<&str>,
    ) -> Result<bool> {
        let mut tx = self.pool().begin().await?;
        if expected_id.is_some() {
            let (name, version) = key.name_and_version()?;
            lock_document_asset(&mut tx, &key.tenant, name).await?;
            let latest = sqlx::query_scalar::<_, Option<i32>>(
                "SELECT max(version) FROM matrix.assets
                  WHERE tenant_id = $1 AND kind = 'DocumentSource' AND name = $2",
            )
            .bind(&key.tenant)
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            if latest != Some(version) {
                return Ok(false);
            }
        }
        let affected = sqlx::query(
            "UPDATE matrix.document_source_cursors
             SET cursor = NULL, pending_cursor = NULL, enumeration_id = NULL, updated_at = now()
             WHERE tenant_id = $1 AND asset_ref = $2 AND enumeration_id IS NOT NULL
               AND ($3::text IS NULL OR enumeration_id = $3)",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .bind(expected_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(affected != 0)
    }

    pub async fn document_pass_id(&self, key: &DocumentSourceKey) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT enumeration_id FROM matrix.document_source_cursors
              WHERE tenant_id = $1 AND asset_ref = $2",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.and_then(|(id,)| id))
    }

    /// Lock one asset version's checkpoint. This does not serialize against
    /// `sourceClass` changes. Sync workers use `begin_document_sync_page`.
    pub async fn begin_document_page(&self, key: &DocumentSourceKey) -> Result<DocumentPage> {
        Self::lock_document_page(self.pool().begin().await?, key).await
    }

    /// Serialize uploads with source class changes. Return no page for an
    /// asset version that was superseded before this page could start.
    pub async fn begin_document_sync_page(
        &self,
        key: &DocumentSourceKey,
    ) -> Result<Option<DocumentPage>> {
        let (name, version) = key.name_and_version()?;
        let mut tx = self.pool().begin().await?;
        lock_document_asset(&mut tx, &key.tenant, name).await?;
        let newest: Option<i32> = sqlx::query_scalar(
            "SELECT max(version) FROM matrix.assets
             WHERE tenant_id = $1 AND kind = 'DocumentSource' AND name = $2",
        )
        .bind(&key.tenant)
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        if newest.is_some_and(|newest| newest != version) {
            return Ok(None);
        }
        // The worker lists, downloads and uploads while it holds the page.
        crate::session::may_wait(&mut tx, None).await?;
        Ok(Some(Self::lock_document_page(tx, key).await?))
    }

    async fn lock_document_page(
        mut tx: Transaction<'static, Postgres>,
        key: &DocumentSourceKey,
    ) -> Result<DocumentPage> {
        sqlx::query(
            "INSERT INTO matrix.document_source_cursors (tenant_id, asset_ref)
             VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .execute(&mut *tx)
        .await?;
        let (cursor, pending_cursor, scope_id, enumeration_id, enumeration_epoch) = sqlx::query_as(
            "SELECT cursor, pending_cursor, scope_id, enumeration_id, enumeration_epoch
             FROM matrix.document_source_cursors
             WHERE tenant_id = $1 AND asset_ref = $2 FOR UPDATE",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .fetch_one(&mut *tx)
        .await?;
        Ok(DocumentPage {
            tx,
            key: key.clone(),
            cursor,
            pending_cursor,
            use_pending_cursor: false,
            scope_id,
            enumeration_id,
            enumeration_epoch,
            close_incomplete: false,
        })
    }

    /// Read one committed upload in the caller's scoped asset partition.
    pub async fn document_source_item_status(
        &self,
        key: &DocumentSourceKey,
        scope: &str,
        item_id: &str,
    ) -> Result<Option<DocumentSourceItemStatus>> {
        let found: Option<(String, Option<serde_json::Value>)> = sqlx::query_as(
            "SELECT item.server_path, item.provenance
             FROM matrix.document_source_items item
             JOIN matrix.document_source_cursors checkpoint USING (tenant_id, asset_ref)
             WHERE item.tenant_id = $1 AND item.asset_ref = $2 AND checkpoint.scope_id = $3
               AND item.item_id = $4 AND item.present AND item.server_path IS NOT NULL",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .bind(scope)
        .bind(item_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(
            found.map(|(server_path, provenance)| DocumentSourceItemStatus {
                asset_ref: key.asset_ref.clone(),
                item_id: item_id.into(),
                server_path,
                provenance,
            }),
        )
    }

    pub async fn list_document_denials(
        &self,
        tenant: &str,
        after: &str,
        limit: i64,
    ) -> Result<Vec<PendingDocumentDenial>> {
        type Row = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            DateTime<Utc>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, asset_ref, item_id, reason, mapped_class, server_path, observed_at
             FROM matrix.document_source_denials
             WHERE tenant_id = $1 AND id > $2 AND acknowledged_at IS NULL
             ORDER BY id LIMIT $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, asset_ref, item_id, reason, mapped_class, server_path, observed_at)| {
                    PendingDocumentDenial {
                        id,
                        asset_ref,
                        item_id,
                        reason,
                        mapped_class,
                        server_path,
                        observed_at,
                    }
                },
            )
            .collect())
    }

    /// Tenant-scoped and retryable. The original acknowledgment time survives replay.
    pub async fn acknowledge_document_denial(&self, tenant: &str, id: &str) -> Result<()> {
        let affected = sqlx::query(
            "UPDATE matrix.document_source_denials
             SET acknowledged_at = COALESCE(acknowledged_at, now())
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected();
        if affected == 0 {
            return Err(StoreError::NotFound {
                kind: "document denial",
                id: id.into(),
            });
        }
        Ok(())
    }
}

pub(crate) async fn lock_document_asset(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    name: &str,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array($1::text, $2::text)::text, 7278))")
        .bind(tenant)
        .bind(name)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn retire_superseded_document_classes(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    name: &str,
    version: i32,
    class: &str,
) -> Result<()> {
    loop {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "WITH previous AS (
                 SELECT item.asset_ref, item.item_id, item.mapped_class, item.server_path
                 FROM matrix.assets AS asset
                 JOIN matrix.document_source_items AS item
                     ON item.tenant_id = asset.tenant_id AND item.asset_ref = asset.name || '@' || asset.version
                 WHERE asset.tenant_id = $1 AND asset.kind = 'DocumentSource'
                   AND asset.name = $2 AND asset.version < $3
                   AND item.server_path IS NOT NULL AND item.mapped_class <> $4
                 LIMIT 256
             )
             UPDATE matrix.document_source_items AS item
             SET server_path = NULL, mapped_class = NULL, content_hash = NULL,
                 provenance = NULL, generation = generation + 1
             FROM previous
             WHERE item.tenant_id = $1 AND item.asset_ref = previous.asset_ref AND item.item_id = previous.item_id
             RETURNING previous.asset_ref, previous.item_id, previous.mapped_class, previous.server_path",
        )
        .bind(tenant)
        .bind(name)
        .bind(version)
        .bind(class)
        .fetch_all(&mut **tx)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut denials = BTreeMap::<_, Vec<_>>::new();
        for (asset_ref, item_id, class, path) in rows {
            denials.entry(asset_ref).or_default().push(DocumentDenial {
                item_id,
                reason: "acl_removed",
                mapped_class: Some(class),
                server_path: Some(path),
            });
        }
        for (asset_ref, batch) in denials {
            insert_denials(
                tx,
                &DocumentSourceKey {
                    tenant: tenant.into(),
                    asset_ref,
                },
                &batch,
            )
            .await?;
        }
    }
}

impl DocumentPage {
    /// Record a skip transactionally with the current enumeration page.
    pub async fn record_skip(&mut self, item_id: &str, reason: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO matrix.document_source_skips
               (tenant_id, asset_ref, item_id, reason, seen_epoch)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, asset_ref, item_id) DO UPDATE
             SET reason = EXCLUDED.reason, seen_epoch = EXCLUDED.seen_epoch,
                 observed_at = now()",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(item_id)
        .bind(reason)
        .bind(self.enumeration_epoch)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// An item successfully listed for ingestion is no longer a skip.
    pub async fn clear_skip(&mut self, item_id: &str) -> Result<()> {
        sqlx::query(
            "DELETE FROM matrix.document_source_skips
             WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = $3",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(item_id)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }
    /// Queue denials for uploads of this source under a superseded class.
    /// The worker must have opened the page with `begin_document_sync_page`.
    pub async fn retire_superseded_classes(&mut self, class: &str) -> Result<()> {
        let (name, version) = self.key.name_and_version()?;
        retire_superseded_document_classes(&mut self.tx, &self.key.tenant, name, version, class)
            .await
    }

    pub fn cursor(&self) -> Option<&str> {
        if self.use_pending_cursor {
            self.pending_cursor.as_deref().or(self.cursor.as_deref())
        } else {
            self.cursor.as_deref()
        }
    }

    /// Resume a folder traversal from a pending position while leaving its
    /// committed checkpoint unchanged until the traversal completes.
    pub fn use_pending_cursor(&mut self) {
        self.use_pending_cursor = true;
    }

    /// Adopt pre-scope rows for this immutable asset version once. A later
    /// attempt to use the same checkpoint for a different scope refuses.
    pub async fn bind_scope(&mut self, id: &str) -> Result<bool> {
        if let Some(scope) = &self.scope_id {
            return Ok(scope == id);
        }
        sqlx::query(
            "UPDATE matrix.document_source_cursors SET scope_id = $3
             WHERE tenant_id = $1 AND asset_ref = $2",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(id)
        .execute(&mut *self.tx)
        .await?;
        self.scope_id = Some(id.into());
        Ok(true)
    }

    pub fn enumeration_id(&self) -> Option<&str> {
        self.enumeration_id.as_deref()
    }

    pub fn start_enumeration(&mut self, id: String) -> Result<()> {
        self.enumeration_epoch = self
            .enumeration_epoch
            .checked_add(1)
            .ok_or_else(|| StoreError::Conflict("document enumeration epoch exhausted".into()))?;
        self.enumeration_id = Some(id);
        Ok(())
    }

    /// Close an incomplete pass on commit, preserving this page's visit marks.
    pub fn close_incomplete_enumeration(&mut self) {
        self.close_incomplete = true;
    }

    pub async fn item(&mut self, id: &str) -> Result<Option<DocumentItemState>> {
        Ok(sqlx::query_as(
            "SELECT path, version, content_hash, mapped_class, server_path, generation, principal_digest, present, provenance
             FROM matrix.document_source_items WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = $3",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(id)
        .fetch_optional(&mut *self.tx)
        .await?)
    }

    /// Read the mark for a present item in this checkpoint's bound scope.
    /// The checkpoint lock keeps the active epoch stable while listing.
    pub async fn visited_in_active_pass(&mut self, id: &str) -> Result<bool> {
        if self.enumeration_id.is_none() {
            return Ok(false);
        }
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM matrix.document_source_items
                 WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = $3
                   AND seen_epoch = $4 AND present
             )",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(id)
        .bind(self.enumeration_epoch)
        .fetch_one(&mut *self.tx)
        .await?)
    }

    pub async fn count_present(&mut self, ids: &[&str]) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM matrix.document_source_items
             WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = ANY($3) AND present",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(ids)
        .fetch_one(&mut *self.tx)
        .await?)
    }

    /// Resolve a path within this checkpoint's bound scope. The asset's
    /// scope is immutable once bound, so its item rows share that scope.
    pub async fn present_item_by_path(
        &mut self,
        path: &str,
    ) -> Result<Option<(String, String, Option<String>)>> {
        if self.scope_id.is_none() {
            return Ok(None);
        }
        let mut matches = sqlx::query_as(
            r#"SELECT item_id, version, principal_digest FROM matrix.document_source_items
               WHERE tenant_id = $1 AND asset_ref = $2 AND path COLLATE "C" = $3 AND present LIMIT 2"#,
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(path)
        .fetch_all(&mut *self.tx)
        .await?;
        if matches.len() > 1 {
            return Err(StoreError::Conflict(
                "document path matches multiple present items".into(),
            ));
        }
        Ok(matches.pop())
    }

    pub async fn has_present_descendants(&mut self, prefix: &str) -> Result<bool> {
        if self.scope_id.is_none() {
            return Ok(true);
        }
        // In byte order '/' and '0' are adjacent. [prefix/, prefix0) covers
        // only descendants, without treating '_' or '%' as wildcards.
        Ok(sqlx::query_scalar(
            r#"SELECT EXISTS (
                   SELECT 1 FROM matrix.document_source_items
                   WHERE tenant_id = $1 AND asset_ref = $2 AND present
                     AND path COLLATE "C" >= $3 AND path COLLATE "C" < $4
               )"#,
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(format!("{prefix}/"))
        .bind(format!("{prefix}0"))
        .fetch_one(&mut *self.tx)
        .await?)
    }

    pub async fn commit(
        self,
        cursor: Option<&str>,
        items: &BTreeMap<String, DocumentItemState>,
        denials: &[DocumentDenial],
        meter: &DocumentMeter,
    ) -> Result<()> {
        self.commit_listing(cursor, items, denials, meter, None, &AtomicBool::new(false))
            .await?;
        Ok(())
    }

    pub async fn commit_listing(
        mut self,
        cursor: Option<&str>,
        items: &BTreeMap<String, DocumentItemState>,
        denials: &[DocumentDenial],
        meter: &DocumentMeter,
        enumeration: Option<DocumentEnumerationPage<'_>>,
        cancel: &AtomicBool,
    ) -> Result<DocumentPageCommit> {
        if enumeration.is_some() && (self.scope_id.is_none() || self.enumeration_id.is_none()) {
            return Err(StoreError::Conflict(
                "document enumeration page has no active scoped pass".into(),
            ));
        }
        for (id, item) in items {
            sqlx::query(
                "INSERT INTO matrix.document_source_items
                    (tenant_id, asset_ref, item_id, path, version, content_hash, mapped_class,
                     server_path, generation, principal_digest, present, provenance)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                 ON CONFLICT (tenant_id, asset_ref, item_id) DO UPDATE SET
                     path = EXCLUDED.path, version = EXCLUDED.version, content_hash = EXCLUDED.content_hash,
                     mapped_class = EXCLUDED.mapped_class, server_path = EXCLUDED.server_path,
                     generation = EXCLUDED.generation,
                     principal_digest = EXCLUDED.principal_digest, present = EXCLUDED.present,
                     provenance = EXCLUDED.provenance",
            )
            .bind(&self.key.tenant)
            .bind(&self.key.asset_ref)
            .bind(id)
            .bind(&item.path)
            .bind(&item.version)
            .bind(&item.content_hash)
            .bind(&item.mapped_class)
            .bind(&item.server_path)
            .bind(item.generation)
            .bind(&item.principal_digest)
            .bind(item.present)
            .bind(&item.provenance)
            .execute(&mut *self.tx)
            .await?;
        }

        insert_denials(&mut self.tx, &self.key, denials).await?;
        let mut outcome = DocumentPageCommit::default();
        let complete = enumeration.as_ref().is_some_and(|pass| pass.complete);
        if let Some(pass) = enumeration {
            if pass.complete {
                // Keep already-published positive changes, but roll back
                // this page's visit marks and inferred deletions if a
                // cancellation leaves its input cursor in place.
                let mut sweep = self.tx.begin().await?;
                mark_seen(&mut sweep, &self.key, self.enumeration_epoch, pass.seen).await?;
                let deletions =
                    delete_unseen(&mut sweep, &self.key, self.enumeration_epoch, cancel).await?;
                sqlx::query(
                    "DELETE FROM matrix.document_source_skips
                     WHERE tenant_id = $1 AND asset_ref = $2 AND seen_epoch <> $3",
                )
                .bind(&self.key.tenant)
                .bind(&self.key.asset_ref)
                .bind(self.enumeration_epoch)
                .execute(&mut *sweep)
                .await?;
                if cancel.load(Ordering::Acquire) {
                    sweep.rollback().await?;
                    self.tx.commit().await?;
                    return Ok(DocumentPageCommit {
                        deletions: 0,
                        cancelled: true,
                    });
                }
                sweep.commit().await?;
                outcome.deletions = deletions;
                self.enumeration_id = None;
            } else {
                mark_seen(&mut self.tx, &self.key, self.enumeration_epoch, pass.seen).await?;
                if self.close_incomplete || cursor.is_none() {
                    self.enumeration_id = None;
                }
            }
        }

        // Keep the reserved key in the checkpoint's existing JSON counter
        // storage. Run metrics expose unchanged separately from skip reasons.
        let mut counters = meter.skips.clone();
        if meter.unchanged != 0 {
            counters.insert("unchanged", meter.unchanged);
        }
        sqlx::query(
            "UPDATE matrix.document_source_cursors
             SET cursor = CASE WHEN $10 AND NOT $11 THEN cursor ELSE $3 END,
                 pending_cursor = CASE
                   WHEN NOT $10 THEN pending_cursor
                   WHEN $11 OR $12 THEN NULL
                   ELSE $3 END,
                 items = items + $4, bytes = bytes + $5,
                 skips = (SELECT COALESCE(jsonb_object_agg(key, n), '{}') FROM (
                    SELECT key, sum(value::bigint) AS n
                    FROM (SELECT * FROM jsonb_each_text(skips)
                          UNION ALL SELECT * FROM jsonb_each_text($6)) AS counts
                    GROUP BY key) AS totals),
                 latest_modified_at = greatest(latest_modified_at, $7), updated_at = now(),
                 enumeration_id = $8, enumeration_epoch = $9
             WHERE tenant_id = $1 AND asset_ref = $2",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(cursor)
        .bind(meter.items.saturating_add(outcome.deletions) as i64)
        .bind(meter.bytes as i64)
        .bind(sqlx::types::Json(&counters))
        .bind(meter.latest_modified_at)
        .bind(&self.enumeration_id)
        .bind(self.enumeration_epoch)
        .bind(self.use_pending_cursor)
        .bind(complete)
        .bind(self.close_incomplete)
        .execute(&mut *self.tx)
        .await?;
        self.tx.commit().await?;
        Ok(outcome)
    }
}

async fn mark_seen(
    tx: &mut Transaction<'_, Postgres>,
    key: &DocumentSourceKey,
    epoch: i64,
    ids: &[String],
) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE matrix.document_source_items SET seen_epoch = $3
         WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = ANY($4) AND present",
    )
    .bind(&key.tenant)
    .bind(&key.asset_ref)
    .bind(epoch)
    .bind(ids)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_denials(
    tx: &mut Transaction<'_, Postgres>,
    key: &DocumentSourceKey,
    denials: &[DocumentDenial],
) -> Result<()> {
    if denials.is_empty() {
        return Ok(());
    }
    QueryBuilder::new(
        "INSERT INTO matrix.document_source_denials
             (id, tenant_id, asset_ref, item_id, reason, mapped_class, server_path) ",
    )
    .push_values(denials, |mut row, denial| {
        row.push_bind(new_id("ddn"))
            .push_bind(&key.tenant)
            .push_bind(&key.asset_ref)
            .push_bind(&denial.item_id)
            .push_bind(denial.reason)
            .push_bind(&denial.mapped_class)
            .push_bind(&denial.server_path);
    })
    .build()
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn delete_unseen(
    tx: &mut Transaction<'_, Postgres>,
    key: &DocumentSourceKey,
    epoch: i64,
    cancel: &AtomicBool,
) -> Result<u64> {
    let mut after: Option<String> = None;
    let mut deleted = 0;
    // The cursor row serializes writes for this scope. Walk the item key in
    // batches so the number of inferred deletes cannot fill worker memory.
    while !cancel.load(Ordering::Acquire) {
        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT item_id, mapped_class, server_path FROM matrix.document_source_items
             WHERE tenant_id = $1 AND asset_ref = $2 AND present
               AND seen_epoch IS DISTINCT FROM $3 AND ($4::text IS NULL OR item_id > $4)
             ORDER BY item_id LIMIT 256",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .bind(epoch)
        .bind(after.as_deref())
        .fetch_all(&mut **tx)
        .await?;
        if rows.is_empty() {
            break;
        }
        after = rows.last().map(|row| row.0.clone());
        let ids: Vec<_> = rows
            .iter()
            .map(|(item_id, _, _)| item_id.as_str())
            .collect();
        sqlx::query(
            "UPDATE matrix.document_source_items
             SET present = false, principal_digest = NULL, content_hash = NULL,
                 generation = generation + CASE WHEN server_path IS NULL THEN 0 ELSE 1 END,
                 mapped_class = NULL, server_path = NULL, provenance = NULL
             WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = ANY($3)",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .bind(&ids)
        .execute(&mut **tx)
        .await?;
        deleted += ids.len() as u64;
        let denials: Vec<_> = rows
            .into_iter()
            .filter_map(|(item_id, mapped_class, server_path)| {
                Some(DocumentDenial {
                    item_id,
                    reason: "deleted",
                    mapped_class,
                    server_path: Some(server_path?),
                })
            })
            .collect();
        insert_denials(tx, key, &denials).await?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_source_versions_must_fit_a_positive_postgres_integer() {
        for version in ["0", "-1", "2147483648", "4294967295", "4294967296"] {
            let key = DocumentSourceKey {
                tenant: "fixture".into(),
                asset_ref: format!("manuals@{version}"),
            };
            assert!(
                matches!(key.name_and_version(), Err(StoreError::Conflict(_))),
                "{version}"
            );
        }
        for version in [1, i32::MAX] {
            let key = DocumentSourceKey {
                tenant: "fixture".into(),
                asset_ref: format!("manuals@{version}"),
            };
            assert_eq!(key.name_and_version().unwrap(), ("manuals", version));
        }
    }
}
