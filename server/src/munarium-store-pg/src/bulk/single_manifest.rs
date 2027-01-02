// SPDX-License-Identifier: Apache-2.0
//! Bulk uploads whose manifest came in one request (`bulk_uploads`). The
//! outcome of each file is a statement of its own, so a chunk that stops
//! half way keeps what it has recorded.
use super::{ManifestFile, Session, BULK_SQL_CHUNK};
use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};

/// What a source path holds: the hash of its bytes and its document date.
pub type StoredFacts = (String, Option<String>);

/// What the manifest declares for a file: SHA-256, media type, document date.
pub type Declared = (String, String, Option<String>);

/// The bulk uploads of one tenant.
pub struct Uploads<'a> {
    pool: &'a PgPool,
    tenant: &'a str,
}

impl<'a> Uploads<'a> {
    pub fn new(pool: &'a PgPool, tenant: &'a str) -> Self {
        Self { pool, tenant }
    }

    /// Ends the overdue sessions of the tenant, then stores a new session
    /// with every file pending.
    pub async fn open(
        &self,
        id: &str,
        uid: &str,
        label: Option<&str>,
        files: &[ManifestFile],
    ) -> Result<()> {
        sqlx::query(
            "UPDATE bulk_uploads SET status = 'expired'
             WHERE tenant_id = $1 AND status = 'open' AND expires_at < now()",
        )
        .bind(self.tenant)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        sqlx::query(
            "INSERT INTO bulk_uploads (tenant_id, bulk_id, label, total, created_by, expires_at)
             VALUES ($1, $2, $3, $4, $5, now() + interval '7 days')",
        )
        .bind(self.tenant)
        .bind(id)
        .bind(label)
        .bind(files.len() as i32)
        .bind(uid)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        for chunk in files.chunks(BULK_SQL_CHUNK) {
            let mut insert = sqlx::QueryBuilder::new(
                "INSERT INTO bulk_upload_files
                 (tenant_id, bulk_id, filename, sha256, bytes_len, media_type, document_date) ",
            );
            insert.push_values(chunk, |mut b, (filename, sha, len, media, date)| {
                b.push_bind(self.tenant)
                    .push_bind(id)
                    .push_bind(filename)
                    .push_bind(sha)
                    .push_bind(len)
                    .push_bind(media)
                    .push_bind(date)
                    .push_unseparated("::text::date");
            });
            insert
                .build()
                .execute(self.pool)
                .await
                .map_err(storage_err)?;
        }
        Ok(())
    }

    /// What the tenant's sources hold now under these paths.
    pub async fn stored_facts(&self, filenames: &[String]) -> Result<HashMap<String, StoredFacts>> {
        let mut out = HashMap::with_capacity(filenames.len() / 4);
        for chunk in filenames.chunks(BULK_SQL_CHUNK) {
            let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT filename, content_hash, to_char(document_date, 'YYYY-MM-DD') FROM sources
                 WHERE tenant_id = $1 AND filename = ANY($2)",
            )
            .bind(self.tenant)
            .bind(chunk)
            .fetch_all(self.pool)
            .await
            .map_err(storage_err)?;
            out.extend(
                rows.into_iter()
                    .map(|(name, hash, date)| (name, (hash, date))),
            );
        }
        Ok(out)
    }

    /// Which of these sources are bound to at least one collection.
    pub async fn bound_sources(&self, source_ids: &[String]) -> Result<HashSet<String>> {
        let mut out = HashSet::with_capacity(source_ids.len());
        for chunk in source_ids.chunks(BULK_SQL_CHUNK) {
            let rows: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT source_id FROM collection_sources
                 WHERE tenant_id = $1 AND source_id = ANY($2)",
            )
            .bind(self.tenant)
            .bind(chunk)
            .fetch_all(self.pool)
            .await
            .map_err(storage_err)?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// Records that nothing is owed for these files.
    pub async fn skip(&self, id: &str, filenames: &[String]) -> Result<()> {
        for chunk in filenames.chunks(BULK_SQL_CHUNK) {
            sqlx::query(
                "UPDATE bulk_upload_files SET status = 'skipped_existing', updated_at = now()
                 WHERE tenant_id = $1 AND bulk_id = $2 AND filename = ANY($3)",
            )
            .bind(self.tenant)
            .bind(id)
            .bind(chunk)
            .execute(self.pool)
            .await
            .map_err(storage_err)?;
        }
        Ok(())
    }

    /// Ends the session first if its time is over.
    pub async fn session(&self, id: &str) -> Result<Option<Session>> {
        let session: Option<Session> = sqlx::query_as(
            "SELECT label, CASE WHEN status = 'open' AND expires_at < now()
                                THEN 'lapsed' ELSE status END AS status,
                    total::bigint, created_at::text, expires_at::text, completed_at::text
             FROM bulk_uploads WHERE tenant_id = $1 AND bulk_id = $2",
        )
        .bind(self.tenant)
        .bind(id)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)?;
        let Some(mut session) = session else {
            return Ok(None);
        };
        if session.status == "lapsed" {
            sqlx::query(
                "UPDATE bulk_uploads SET status = 'expired'
                 WHERE tenant_id = $1 AND bulk_id = $2 AND status = 'open'",
            )
            .bind(self.tenant)
            .bind(id)
            .execute(self.pool)
            .await
            .map_err(storage_err)?;
            session.status = "expired".into();
        }
        Ok(Some(session))
    }

    /// Stored, skipped, pending and failed files.
    pub async fn counts(&self, id: &str) -> Result<(u64, u64, u64, u64)> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT status, count(*) FROM bulk_upload_files
             WHERE tenant_id = $1 AND bulk_id = $2 GROUP BY status",
        )
        .bind(self.tenant)
        .bind(id)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)?;
        let of = |status: &str| {
            let row = rows.iter().find(|(s, _)| s == status);
            row.map_or(0, |(_, n)| (*n).max(0) as u64)
        };
        Ok((
            of("stored"),
            of("skipped_existing"),
            of("pending"),
            of("failed"),
        ))
    }

    /// The manifest entries of these files. Both protocols keep them in the
    /// same table.
    pub async fn declared(
        &self,
        id: &str,
        filenames: &[String],
    ) -> Result<HashMap<String, Declared>> {
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT filename, sha256, media_type, to_char(document_date, 'YYYY-MM-DD')
             FROM bulk_upload_files
             WHERE tenant_id = $1 AND bulk_id = $2 AND filename = ANY($3)",
        )
        .bind(self.tenant)
        .bind(id)
        .bind(filenames)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|(name, sha, media, date)| (name, (sha, media, date)))
            .collect())
    }

    /// Records the outcome of one file. `stored` stays for the whole session:
    /// a chunk that is sent again reports the file as present, and that must
    /// not hide that this session stored it.
    pub async fn mark(
        &self,
        id: &str,
        filename: &str,
        status: &str,
        error: Option<&str>,
        source_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE bulk_upload_files
             SET status = CASE WHEN status = 'stored' AND $4 = 'skipped_existing'
                               THEN 'stored' ELSE $4 END,
                 error = $5, source_id = COALESCE($6, source_id), updated_at = now()
             WHERE tenant_id = $1 AND bulk_id = $2 AND filename = $3",
        )
        .bind(self.tenant)
        .bind(id)
        .bind(filename)
        .bind(status)
        .bind(error)
        .bind(source_id)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// The first failed files by name, with their errors.
    pub async fn failures(&self, id: &str, limit: i64) -> Result<Vec<(String, Option<String>)>> {
        let mut db = self.pool.acquire().await.map_err(storage_err)?;
        super::failures(&mut db, self.tenant, id, limit).await
    }

    /// Every file that still owes its bytes, by name.
    pub async fn owed(&self, id: &str) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT filename FROM bulk_upload_files
             WHERE tenant_id = $1 AND bulk_id = $2 AND status IN ('pending', 'failed')
             ORDER BY filename",
        )
        .bind(self.tenant)
        .bind(id)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    /// Every file that the session considers present, by name, with the
    /// declared SHA-256 and document date.
    pub async fn landed(&self, id: &str) -> Result<Vec<(String, String, Option<String>)>> {
        sqlx::query_as(
            "SELECT filename, sha256, to_char(document_date, 'YYYY-MM-DD') FROM bulk_upload_files
             WHERE tenant_id = $1 AND bulk_id = $2 AND status IN ('stored', 'skipped_existing')
             ORDER BY filename",
        )
        .bind(self.tenant)
        .bind(id)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    /// Completes the session if it is still open.
    pub async fn complete(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE bulk_uploads SET status = 'completed', completed_at = now()
             WHERE tenant_id = $1 AND bulk_id = $2 AND status = 'open'",
        )
        .bind(self.tenant)
        .bind(id)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }
}
