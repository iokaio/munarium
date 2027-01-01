// SPDX-License-Identifier: Apache-2.0
//! Durable, serialized reservations for query-document paths.

use crate::{MatrixStore, Result, StoreError};
pub use munarium_matrix_types::dto::QueryDocumentSliceStatus;

/// The originally staged bytes and evidence metadata, kept across retries.
#[derive(Debug, Clone, PartialEq)]
pub struct StagedQueryDocument {
    pub tenant: String,
    pub path: String,
    pub document_ref: String,
    pub slice: chrono::NaiveDate,
    pub fingerprint: String,
    pub body: Vec<u8>,
    pub metadata: serde_json::Value,
    pub published: bool,
}

/// Holds a row lock across the Server call. Dropping this guard rolls the
/// transaction back, leaving the committed pending reservation available for
/// a replay of the exact original bytes.
pub struct LockedQueryDocument {
    transaction: sqlx::Transaction<'static, sqlx::Postgres>,
    pub document: StagedQueryDocument,
}

impl LockedQueryDocument {
    pub async fn mark_published(mut self) -> Result<()> {
        sqlx::query("UPDATE matrix.query_document_publications SET state = 'published', published_at = COALESCE(published_at, now()) WHERE tenant_id = $1 AND path = $2")
            .bind(&self.document.tenant)
            .bind(&self.document.path)
            .execute(&mut *self.transaction)
            .await?;
        self.transaction.commit().await?;
        Ok(())
    }
}

impl MatrixStore {
    /// Lock an unfinished capture by its immutable document version and date.
    pub async fn lock_pending_query_document(
        &self,
        tenant: &str,
        document_ref: &str,
        slice: chrono::NaiveDate,
    ) -> Result<Option<LockedQueryDocument>> {
        type Row = (
            String,
            String,
            chrono::NaiveDate,
            String,
            Vec<u8>,
            serde_json::Value,
            String,
        );
        let mut transaction = self.pool().begin().await?;
        crate::session::may_wait(&mut transaction, Some(crate::session::UPLOAD)).await?;
        let row: Option<Row> = sqlx::query_as("SELECT path, document_ref, slice_date, fingerprint, body, metadata, state FROM matrix.query_document_publications WHERE tenant_id = $1 AND document_ref = $2 AND slice_date = $3 AND state = 'pending' FOR UPDATE")
            .bind(tenant).bind(document_ref).bind(slice).fetch_optional(&mut *transaction).await?;
        Ok(row.map(
            |(path, document_ref, slice, fingerprint, body, metadata, state)| LockedQueryDocument {
                transaction,
                document: StagedQueryDocument {
                    tenant: tenant.into(),
                    path,
                    document_ref,
                    slice,
                    fingerprint,
                    body,
                    metadata,
                    published: state == "published",
                },
            },
        ))
    }

    pub async fn has_pending_query_document(
        &self,
        tenant: &str,
        document_ref: &str,
        slice: chrono::NaiveDate,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM matrix.query_document_publications WHERE tenant_id = $1 AND document_ref = $2 AND slice_date = $3 AND state = 'pending')")
            .bind(tenant).bind(document_ref).bind(slice).fetch_one(self.pool()).await?)
    }
    /// The latest job per date, with the independently persisted publication
    /// state. A failed rerun does not erase a previously published slice.
    pub async fn list_query_document_slices(
        &self,
        tenant: &str,
        document_ref: &str,
        dates: &[chrono::NaiveDate],
    ) -> Result<Vec<QueryDocumentSliceStatus>> {
        type Row = (
            String,
            String,
            String,
            Option<serde_json::Value>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as("SELECT DISTINCT ON (j.entity) j.entity, j.id, j.state, j.refusal_json, p.path, p.state FROM matrix.sync_jobs j LEFT JOIN matrix.query_document_publications p ON p.tenant_id = j.tenant_id AND p.document_ref = j.source_name AND p.slice_date::text = j.entity WHERE j.tenant_id = $1 AND j.source_name = $2 AND j.is_query_document ORDER BY j.entity, j.created_at DESC, j.id DESC")
            .bind(tenant).bind(document_ref).fetch_all(self.pool()).await?;
        let mut latest: std::collections::BTreeMap<_, _> = rows
            .into_iter()
            .map(|(slice, id, state, refusal, path, publication_state)| {
                (
                    slice.clone(),
                    QueryDocumentSliceStatus {
                        slice,
                        job_id: Some(id),
                        state,
                        refusal,
                        path,
                        published: publication_state.as_deref() == Some("published"),
                    },
                )
            })
            .collect();
        Ok(dates
            .iter()
            .map(|date| {
                let slice = date.to_string();
                latest.remove(&slice).unwrap_or(QueryDocumentSliceStatus {
                    slice,
                    job_id: None,
                    state: "not_run".into(),
                    refusal: None,
                    path: None,
                    published: false,
                })
            })
            .collect())
    }

    /// Reserve the path once, then take its row lock. A concurrent caller may
    /// insert first; compare its persisted identity while holding the lock.
    /// The insert commits before any network side effect can take place.
    pub async fn reserve_query_document(
        &self,
        proposed: &StagedQueryDocument,
    ) -> Result<LockedQueryDocument> {
        sqlx::query("INSERT INTO matrix.query_document_publications (tenant_id, path, document_ref, slice_date, fingerprint, body, metadata) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (path) DO NOTHING")
            .bind(&proposed.tenant)
            .bind(&proposed.path)
            .bind(&proposed.document_ref)
            .bind(proposed.slice)
            .bind(&proposed.fingerprint)
            .bind(&proposed.body)
            .bind(&proposed.metadata)
            .execute(self.pool()).await?;
        let locked = self
            .lock_query_document(&proposed.tenant, &proposed.path)
            .await
            .map_err(|error| match error {
                StoreError::NotFound { .. } => {
                    StoreError::Conflict("query-document path is already reserved".into())
                }
                other => other,
            })?;
        if locked.document.document_ref != proposed.document_ref
            || locked.document.slice != proposed.slice
            || locked.document.fingerprint != proposed.fingerprint
        {
            return Err(StoreError::Conflict(
                "query-document slice already has a different reserved result".into(),
            ));
        }
        Ok(locked)
    }

    /// Lock an existing publication, including an uncertain pending upload.
    pub async fn lock_query_document(
        &self,
        tenant: &str,
        path: &str,
    ) -> Result<LockedQueryDocument> {
        type Row = (
            String,
            chrono::NaiveDate,
            String,
            Vec<u8>,
            serde_json::Value,
            String,
        );
        let mut transaction = self.pool().begin().await?;
        crate::session::may_wait(&mut transaction, Some(crate::session::UPLOAD)).await?;
        let row: Option<Row> = sqlx::query_as("SELECT document_ref, slice_date, fingerprint, body, metadata, state FROM matrix.query_document_publications WHERE tenant_id = $1 AND path = $2 FOR UPDATE")
            .bind(tenant).bind(path).fetch_optional(&mut *transaction).await?;
        let (document_ref, slice, fingerprint, body, metadata, state) =
            row.ok_or_else(|| StoreError::NotFound {
                kind: "query-document publication",
                id: path.to_owned(),
            })?;
        Ok(LockedQueryDocument {
            transaction,
            document: StagedQueryDocument {
                tenant: tenant.into(),
                path: path.into(),
                document_ref,
                slice,
                fingerprint,
                body,
                metadata,
                published: state == "published",
            },
        })
    }
}
