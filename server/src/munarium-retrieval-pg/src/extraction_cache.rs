// SPDX-License-Identifier: Apache-2.0
//! Reuse only verified, complete, source-independent extraction results.

use std::sync::Arc;

use munarium_core::{sources::SourceKey, KernelError, Result};
use munarium_extract::{
    Coordinates, Extracted, ExtractionMethod, ExtractionStatus, Located, PageSpan,
};
use munarium_store_pg::source_retention;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};

use crate::{
    direct::{PreparedSource, RecordBuffer, SpoolSourceBudget},
    index_build_metrics::{ExtractionCacheReason, IndexBuildPhase, IndexBuildTimer},
    storage_err, Cancellation, PgRetrieval,
};

const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_COORDINATE_BYTES: usize = 1024 * 1024;

struct CacheKey<'a> {
    collection: &'a str,
    source: &'a PreparedSource,
    content: [u8; 32],
    descriptor: [u8; 32],
}

type CachedRow = (Vec<u8>, Vec<u8>);
type CoordinatesRecord = (ExtractionMethod, Vec<PageSpan>, Coordinates);

impl PgRetrieval {
    pub(crate) fn observe_cache(&self, reason: ExtractionCacheReason) {
        if self.extraction_reuse {
            if let Some(observer) = &self.index_build_observer {
                observer.extraction_cache(reason);
            }
        }
    }

    pub(crate) async fn assert_collection_build_readable(&self, collection_id: &str) -> Result<()> {
        let result = self
            .assert_scope_readable("collection", collection_id)
            .await;
        if matches!(&result, Err(KernelError::InvalidInput(message)) if message.starts_with(source_retention::DENIED_PREFIX))
        {
            self.observe_cache(ExtractionCacheReason::BlockedRetention);
        }
        result
    }

    pub(crate) async fn read_collection_extraction(
        &self,
        collection: &str,
        source: &PreparedSource,
        budget: Option<SpoolSourceBudget>,
        stop: Option<&Cancellation>,
        mut timer: Option<&mut IndexBuildTimer<'_>>,
    ) -> Result<Located> {
        if self.extraction_reuse || budget.is_some() {
            check_cancelled(stop)?;
        }
        let cache = if self.extraction_reuse && self.sources.backend_id() == "pg" {
            let content = decode_snapshot_sha256(&source.content_hash)?;
            // Located dispatch can use the extension for generic media. Paths
            // and source IDs otherwise belong to the current build, not the cache.
            let suffix = self.exact_max_chars.and_then(|_| {
                source
                    .filename
                    .rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_lowercase())
            });
            let descriptor = serde_json::json!([
                self.extraction_profile_sha256(),
                source.media_type,
                suffix,
                self.doc_intel
                    .as_ref()
                    .is_some_and(|p| p.supports(&source.media_type)),
            ]);
            Some(CacheKey {
                collection,
                source,
                content,
                descriptor: Sha256::digest(descriptor.to_string()).into(),
            })
        } else {
            None
        };

        if let Some(timer) = timer.as_deref_mut() {
            timer.phase(IndexBuildPhase::Fetch);
        }
        if let Some(cache) = &cache {
            if let Some(mut hit) = self.cached_extraction(cache, None, stop).await? {
                if let Some(budget) = budget {
                    budget.check_output(&mut hit)?;
                }
                self.observe_cache(ExtractionCacheReason::Hit);
                return Ok(hit);
            }
        }

        let key = SourceKey::new(&self.tenant_id, &source.filename, &source.content_hash)?;
        let bytes = match budget {
            Some(budget) => self.sources.get_bounded(&key, budget.read_limit()).await?,
            None => self.sources.get(&key).await?,
        };
        if let Some(timer) = timer {
            timer.source_fetched(bytes.len());
        }
        if let Some(budget) = budget {
            if bytes.len() != budget.expected_len()
                || hex::encode(Sha256::digest(&bytes)) != source.content_hash
            {
                self.observe_cache(ExtractionCacheReason::HashMismatch);
                return Err(KernelError::Storage(
                    "fetched source differs from direct-build snapshot".into(),
                ));
            }
        } else {
            self.assert_build_bytes(&bytes, &source.content_hash)?;
        }
        if self.extraction_reuse || budget.is_some() {
            check_cancelled(stop)?;
        }
        let mut result = self
            .extract_build_source(&source.media_type, &source.filename, &bytes, stop)
            .await;
        let cacheable = cache.is_some()
            && cacheable_extraction(&result, self.exact_max_chars.is_some(), &bytes);
        if let Some(budget) = budget {
            budget.check_output(&mut result)?;
        }
        if self.extraction_reuse {
            check_cancelled(stop)?;
        }
        if let Some(cache) = cache.filter(|_| cacheable) {
            let extracted = &result.extracted;
            if let Some(coordinates) = encode_cache_coordinates(&result) {
                if let Some(mut stored) = self
                    .cached_extraction(
                        &cache,
                        Some((extracted.text.as_bytes(), &coordinates)),
                        stop,
                    )
                    .await?
                {
                    if let Some(budget) = budget {
                        budget.check_output(&mut stored)?;
                    }
                    return Ok(stored);
                }
            }
        }
        Ok(result)
    }

    /// Lock only for lookup/population. The source-retention lock is shared
    /// with change and cleanup, and the entry lock orders concurrent eviction.
    async fn cached_extraction(
        &self,
        key: &CacheKey<'_>,
        populate: Option<(&[u8], &[u8])>,
        stop: Option<&Cancellation>,
    ) -> Result<Option<Located>> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        source_retention::lock_source(&mut tx, &self.tenant_id, &key.source.filename).await?;
        check_cancelled(stop)?;

        if let Some((text, coordinates)) = populate {
            sqlx::query(
                "INSERT INTO extraction_cache
                    (tenant_id, collection_id, content_sha256, descriptor_sha256, text_bytes, coordinates)
                 VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
            )
            .bind(&self.tenant_id)
            .bind(key.collection)
            .bind(key.content.as_slice())
            .bind(key.descriptor.as_slice())
            .bind(text)
            .bind(coordinates)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        }
        let row: Option<CachedRow> = sqlx::query_as(
            "SELECT text_bytes, coordinates FROM extraction_cache
             WHERE tenant_id=$1 AND collection_id=$2 AND content_sha256=$3 AND descriptor_sha256=$4
             FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(key.collection)
        .bind(key.content.as_slice())
        .bind(key.descriptor.as_slice())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage_err)?;
        self.assert_extraction_cache_readable(&mut tx, key).await?;
        let Some((text, coordinates)) = row else {
            // The probe already counted a miss before extraction. Eviction
            // can also make this re-read miss after a conflicting insert.
            if populate.is_none() {
                let same_content: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM extraction_cache
                     WHERE tenant_id=$1 AND collection_id=$2 AND content_sha256=$3)",
                )
                .bind(&self.tenant_id)
                .bind(key.collection)
                .bind(key.content.as_slice())
                .fetch_one(&mut *tx)
                .await
                .map_err(storage_err)?;
                self.observe_cache(if same_content {
                    ExtractionCacheReason::MissDescriptor
                } else {
                    ExtractionCacheReason::MissAbsent
                });
            }
            return Ok(None);
        };
        let (method, pages, coordinates) = decode_cache_coordinates(&coordinates)?;
        let text = String::from_utf8(text)
            .map_err(|_| KernelError::Storage("invalid extraction cache text".into()))?;
        sqlx::query(
            "INSERT INTO extraction_cache_sources
                (tenant_id, source_id, collection_id, content_sha256, descriptor_sha256)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(&key.source.source_id)
        .bind(key.collection)
        .bind(key.content.as_slice())
        .bind(key.descriptor.as_slice())
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        check_cancelled(stop)?;
        tx.commit().await.map_err(storage_err)?;
        check_cancelled(stop)?;
        Ok(Some(Located {
            extracted: Extracted {
                text,
                status: ExtractionStatus::Ok,
                method,
                pages,
                note: None,
                failure: None,
            },
            coordinates,
            partial: false,
            gap: None,
        }))
    }

    async fn assert_extraction_cache_readable(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        key: &CacheKey<'_>,
    ) -> Result<()> {
        let denied: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM source_retention r
                WHERE r.tenant_id=$1 AND r.denied AND (r.source_id=$3 OR EXISTS(
                    SELECT 1 FROM collection_sources s WHERE s.tenant_id=r.tenant_id
                    AND s.collection_id=$2 AND s.source_id=r.source_id)))",
        )
        .bind(&self.tenant_id)
        .bind(key.collection)
        .bind(&key.source.source_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)?;
        if denied {
            self.observe_cache(ExtractionCacheReason::BlockedRetention);
            return Err(source_retention::denied());
        }
        Ok(())
    }
}

fn encode_cache_coordinates(result: &Located) -> Option<Vec<u8>> {
    let mut record = RecordBuffer {
        bytes: Vec::new(),
        limit: MAX_COORDINATE_BYTES,
    };
    serde_json::to_writer(
        &mut record,
        &(
            result.extracted.method,
            &result.extracted.pages,
            &result.coordinates,
        ),
    )
    .ok()?;
    Some(record.bytes)
}

fn decode_cache_coordinates(bytes: &[u8]) -> Result<CoordinatesRecord> {
    let (method, mut pages, mut coordinates): CoordinatesRecord = serde_json::from_slice(bytes)
        .map_err(|_| KernelError::Storage("invalid extraction cache coordinates".into()))?;
    pages.shrink_to_fit();
    if let Coordinates::Cells(cells) = &mut coordinates {
        cells.shrink_to_fit();
        // Serde reconstructs an Arc for every name. Restore the contiguous
        // sharing used by the extractor and charged by the spool budget.
        let mut previous: Option<&Arc<str>> = None;
        for cell in cells {
            if let Some(sheet) = previous.filter(|sheet| *sheet == &cell.sheet) {
                cell.sheet = Arc::clone(sheet);
            }
            previous = Some(&cell.sheet);
        }
    }
    Ok((method, pages, coordinates))
}

fn decode_snapshot_sha256(hash: &str) -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(hash, &mut bytes)
        .map_err(|_| KernelError::Storage("invalid source snapshot digest".into()))?;
    Ok(bytes)
}

fn check_cancelled(stop: Option<&Cancellation>) -> Result<()> {
    if stop.is_some_and(Cancellation::is_cancelled) {
        return Err(KernelError::InvalidInput(
            "source extraction cancelled".into(),
        ));
    }
    Ok(())
}

fn cacheable_extraction(result: &Located, exact: bool, bytes: &[u8]) -> bool {
    let extracted = &result.extracted;
    extracted.status == ExtractionStatus::Ok
        && extracted.failure.is_none()
        && extracted.note.is_none()
        && !result.partial
        && result.gap.is_none()
        && extracted.text.len() <= MAX_TEXT_BYTES
        && match extracted.method {
            ExtractionMethod::Ocr => false,
            // The unlocated PDF reader cannot identify pages with missing text.
            ExtractionMethod::PdfTextLayer => exact,
            ExtractionMethod::Text => std::str::from_utf8(bytes).is_ok(),
            _ => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_extract::{CellSpan, CellValueKind};

    #[test]
    fn text_at_the_cache_limit_is_eligible_and_one_byte_more_is_skipped() {
        let mut result = Located::unknown(Extracted {
            text: "x".repeat(16 * 1024 * 1024),
            status: ExtractionStatus::Ok,
            method: ExtractionMethod::Text,
            pages: Vec::new(),
            note: None,
            failure: None,
        });
        assert!(cacheable_extraction(&result, false, b"x"));
        result.extracted.text.push('x');
        assert!(!cacheable_extraction(&result, false, b"x"));
    }

    #[test]
    fn coordinate_encoding_skips_rows_larger_than_one_mebibyte() {
        let mut result = Located::unknown(
            munarium_extract::ExtractorRegistry::new().extract("text/plain", b"x"),
        );
        let cell = |name: Arc<str>| CellSpan {
            start: 0,
            end: 1,
            sheet: name,
            row: 1,
            column: 1,
            value_kind: CellValueKind::Literal,
        };
        result.coordinates = Coordinates::Cells(vec![cell("".into())]);
        let overhead = encode_cache_coordinates(&result).unwrap().len();
        let name_bytes = 1024 * 1024 - overhead;
        result.coordinates = Coordinates::Cells(vec![cell("x".repeat(name_bytes).into())]);
        assert_eq!(
            encode_cache_coordinates(&result).unwrap().len(),
            1024 * 1024
        );
        result.coordinates = Coordinates::Cells(vec![cell("x".repeat(name_bytes + 1).into())]);
        assert!(encode_cache_coordinates(&result).is_none());
    }
}
