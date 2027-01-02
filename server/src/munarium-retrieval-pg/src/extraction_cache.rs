// SPDX-License-Identifier: Apache-2.0
//! Reuse only verified, complete, source-independent extraction results.

use std::sync::Arc;

use munarium_core::{sources::SourceKey, KernelError, Result};
use munarium_extract::{
    Coordinates, Extracted, ExtractionMethod, ExtractionStatus, Layout, Located, PageSpan,
};
use munarium_store_pg::source_retention;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};

use crate::{
    collection_retention::RetentionExclusions,
    direct::{PreparedSource, RecordBuffer, SpoolSourceBudget},
    index_build_metrics::{ExtractionCacheReason, SourceReadMetrics},
    storage_err, Cancellation, PgRetrieval,
};

use munarium_limits::Limit;
use munarium_store_pg::document_defaults;

struct CacheKey<'a> {
    collection: &'a str,
    exclusions: &'a RetentionExclusions,
    source: &'a PreparedSource,
    content: [u8; 32],
    descriptor: [u8; 32],
    larger_cache: bool,
}

type CachedRow = (Vec<u8>, Vec<u8>);

/// The coordinates of an entry. A layout is the fourth item of the array and
/// left out when there is none. Only a located profile records one, so every
/// other profile keeps the record that earlier releases write and read.
struct CoordinatesRecord(ExtractionMethod, Vec<PageSpan>, Coordinates, Layout);

impl<'de> serde::Deserialize<'de> for CoordinatesRecord {
    fn deserialize<D: serde::Deserializer<'de>>(reader: D) -> std::result::Result<Self, D::Error> {
        struct Items;
        impl<'de> serde::de::Visitor<'de> for Items {
            type Value = CoordinatesRecord;

            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("an array of three or four items")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut items: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let missing = |at| <A::Error as serde::de::Error>::invalid_length(at, &"3 or 4");
                Ok(CoordinatesRecord(
                    items.next_element()?.ok_or_else(|| missing(0))?,
                    items.next_element()?.ok_or_else(|| missing(1))?,
                    items.next_element()?.ok_or_else(|| missing(2))?,
                    items.next_element()?.unwrap_or_default(),
                ))
            }
        }
        reader.deserialize_seq(Items)
    }
}

impl PgRetrieval {
    pub(crate) fn observe_cache(&self, reason: ExtractionCacheReason) {
        if self.extraction_reuse {
            if let Some(observer) = &self.index_build_observer {
                observer.extraction_cache(reason);
            }
        }
    }

    pub(crate) async fn read_collection_extraction(
        &self,
        (collection, exclusions): (&str, &RetentionExclusions),
        source: &PreparedSource,
        budget: Option<SpoolSourceBudget>,
        stop: Option<&Cancellation>,
        timer: &mut dyn SourceReadMetrics,
    ) -> Result<Located> {
        if self.extraction_reuse || budget.is_some() {
            check_cancelled(stop)?;
        }
        let cache = if self.extraction_reuse && self.sources.backend_id() == "pg" {
            timer.cache_lookup();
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
                exclusions,
                source,
                content,
                descriptor: Sha256::digest(descriptor.to_string()).into(),
                larger_cache: match self.cache_defaults {
                    Some(enabled) => enabled,
                    None => document_defaults::load(&self.pool).await?.larger_cache,
                },
            })
        } else {
            None
        };

        if let Some(cache) = &cache {
            if let Some(mut hit) = self.cached_extraction(cache, None, stop).await? {
                if let Some(budget) = budget {
                    budget.check_output(&mut hit)?;
                }
                timer.cache_hit();
                self.observe_cache(ExtractionCacheReason::Hit);
                return Ok(hit);
            }
        }

        timer.fetch();
        let key = SourceKey::new(&self.tenant_id, &source.filename, &source.content_hash)?;
        let _room;
        let bytes = match budget {
            Some(budget) => self.sources.get_bounded(&key, budget.read_limit()).await?,
            None => {
                _room = match self.room_for(source.bytes_len, stop).await {
                    Ok(room) => room,
                    Err(refused) => return Ok(Located::unknown(refused)),
                };
                self.sources.get(&key).await?
            }
        };
        timer.fetched(bytes.len());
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
        let bytes = Arc::new(bytes);
        timer.extract();
        let mut result = self
            .extract_build_source(
                &source.media_type,
                &source.filename,
                Arc::clone(&bytes),
                stop,
                Some(crate::carried::CarriedSource {
                    scope: crate::carried::Scope::Collection(collection),
                    source_id: &source.source_id,
                    content_hash: &source.content_hash,
                    media_type: &source.media_type,
                }),
            )
            .await?;
        let cache = cache.filter(|key| {
            cacheable_extraction(
                &result,
                self.exact_max_chars.is_some(),
                &bytes,
                key.larger_cache,
            )
        });
        drop(bytes);
        if let Some(budget) = budget {
            budget.check_output(&mut result)?;
        }
        if self.extraction_reuse {
            check_cancelled(stop)?;
        }
        if let Some(cache) = cache {
            let extracted = &result.extracted;
            // Retain the successful result even if the optional cache write
            // cannot afford the original, encoded parameters, packet and
            // driver buffers (including spare capacity during growth).
            let Some(capacity) = coordinate_bytes(&result, cache.larger_cache) else {
                return Ok(result);
            };
            let write_bytes = extracted
                .text
                .len()
                .saturating_add(capacity)
                .saturating_mul(5);
            let _write = match self
                .extraction_budget
                .as_ref()
                .map(|pool| pool.reserve(write_bytes))
                .transpose()
            {
                Ok(guard) => guard,
                Err(detail) => {
                    tracing::warn!(%detail, "skipped extraction cache write");
                    return Ok(result);
                }
            };
            if let Some(coordinates) = encode_cache_coordinates(&result, cache.larger_cache) {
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
            let inserted = sqlx::query(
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
            if inserted.rows_affected() == 1 {
                self.assert_extraction_cache_readable(&mut tx, key).await?;
                self.link_cache_source(tx, key, stop).await?;
                // The caller holds this exact result already.
                return Ok(None);
            }
        }
        let sizes = document_defaults::lock_cache_sizes(
            &mut tx,
            &self.tenant_id,
            key.collection,
            &key.content,
            &key.descriptor,
        )
        .await?;
        self.assert_extraction_cache_readable(&mut tx, key).await?;
        let Some((text_bytes, coordinate_bytes)) = sizes else {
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
        // A capable Server may still be writing small entries during the
        // rolling restart. Recheck the one-way choice only for a larger hit,
        // under the size lock, before charging or fetching either value.
        let mut read_larger = key.larger_cache;
        if self.cache_defaults == Some(false)
            && (text_bytes as u64 > Limit::CacheText.cache_bound(false)
                || coordinate_bytes as u64 > Limit::CacheCoordinates.cache_bound(false))
        {
            read_larger = document_defaults::cache_enabled(&mut tx).await?;
        }
        let size = cache_read_bytes(read_larger, text_bytes, coordinate_bytes)?;
        // A competing insert already won. We hold the write reservation
        // and a complete extraction. Never wait for a second reservation
        // while holding either the first one or a database lock.
        let _read = if let Some(memory) = &self.extraction_budget {
            if populate.is_some() {
                match memory.reserve(size) {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        self.link_cache_source(tx, key, stop).await?;
                        return Ok(None);
                    }
                }
            } else {
                // Commit the read-only probe before any wait. In particular,
                // deny-and-erase can use this same pool connection.
                tx.commit().await.map_err(storage_err)?;
                let guard = self.wait_cache_memory(memory.clone(), size, stop).await?;
                check_cancelled(stop)?;
                tx = self.pool.begin().await.map_err(storage_err)?;
                source_retention::lock_source(&mut tx, &self.tenant_id, &key.source.filename)
                    .await?;
                let current = document_defaults::lock_cache_sizes(
                    &mut tx,
                    &self.tenant_id,
                    key.collection,
                    &key.content,
                    &key.descriptor,
                )
                .await?;
                self.assert_extraction_cache_readable(&mut tx, key).await?;
                check_cancelled(stop)?;
                let Some((text, coordinates)) = current else {
                    if self
                        .doc_intel
                        .as_ref()
                        .is_some_and(|provider| provider.supports(&key.source.media_type))
                    {
                        return Err(KernelError::ExtractionDeferred(
                            "extraction cache entry evicted while waiting for memory, refusing to repeat a possible paid call".into()
                        ));
                    }
                    self.observe_cache(ExtractionCacheReason::MissAbsent);
                    return Ok(None);
                };
                let required = cache_read_bytes(read_larger, text, coordinates)?;
                if required > size {
                    return Err(KernelError::ExtractionDeferred(format!(
                        "request.memory_bytes: cache entry changed during admission, requires {required} bytes, reserved {size} bytes"
                    )));
                }
                Some(guard)
            }
        } else {
            None
        };
        check_cancelled(stop)?;
        let (text, coordinates): CachedRow = sqlx::query_as(
            "SELECT text_bytes, coordinates FROM extraction_cache
             WHERE tenant_id=$1 AND collection_id=$2 AND content_sha256=$3 AND descriptor_sha256=$4
             FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(key.collection)
        .bind(key.content.as_slice())
        .bind(key.descriptor.as_slice())
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
        let CoordinatesRecord(method, pages, coordinates, layout) =
            decode_cache_coordinates(&coordinates)?;
        let text = String::from_utf8(text)
            .map_err(|_| KernelError::Storage("invalid extraction cache text".into()))?;
        let fits = match &layout {
            Layout::Measured(regions) => regions.fits(&text),
            Layout::LastSaved(breaks) => breaks.is_sorted(),
            Layout::None | Layout::NoPages(_) => true,
        };
        if !fits {
            return Err(KernelError::Storage(
                "invalid extraction cache layout".into(),
            ));
        }
        self.link_cache_source(tx, key, stop).await?;
        Ok(Some(Located {
            extracted: Extracted {
                text,
                status: ExtractionStatus::Ok,
                method,
                pages,
                layout,
                note: None,
                failure: None,
            },
            coordinates,
            partial: false,
            gap: None,
        }))
    }

    async fn wait_cache_memory(
        &self,
        memory: munarium_extract::ExtractionMemory,
        size: usize,
        stop: Option<&Cancellation>,
    ) -> Result<Box<dyn Send>> {
        let cancel = stop.map(Cancellation::child).unwrap_or_default();
        let _cancel_on_drop = cancel.guard();
        let wait = self.extractors.queue_wait();
        let result = tokio::task::spawn_blocking(move || {
            memory.acquire(size, ExtractionMethod::Text, wait, &cancel)
        })
        .await
        .map_err(|e| KernelError::Storage(format!("cache admission failed: {e}")))?;
        check_cancelled(stop)?;
        result.map_err(|failure| {
            KernelError::ExtractionDeferred(
                failure
                    .note
                    .unwrap_or_else(|| "request.memory_bytes: cache admission failed".into()),
            )
        })
    }

    async fn link_cache_source(
        &self,
        mut tx: Transaction<'_, Postgres>,
        key: &CacheKey<'_>,
        stop: Option<&Cancellation>,
    ) -> Result<()> {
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
        check_cancelled(stop)
    }

    async fn assert_extraction_cache_readable(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        key: &CacheKey<'_>,
    ) -> Result<()> {
        let denied: bool = sqlx::query_scalar(
            "SELECT collection_retention_denied($1, $2, $4) OR EXISTS (
                SELECT 1 FROM source_retention
                 WHERE tenant_id=$1 AND source_id=$3 AND denied)",
        )
        .bind(&self.tenant_id)
        .bind(key.collection)
        .bind(&key.source.source_id)
        .bind(sqlx::types::Json(key.exclusions))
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

fn cache_read_bytes(larger_cache: bool, text: i32, coordinates: i32) -> Result<usize> {
    for (limit, size) in [
        (Limit::CacheText, text),
        (Limit::CacheCoordinates, coordinates),
    ] {
        let bound = limit.cache_bound(larger_cache);
        if size as u64 > bound {
            return Err(KernelError::ExtractionDeferred(
                limit.refusal(bound, Some(size as u64)),
            ));
        }
    }
    Ok(cache_reservation(text as usize, coordinates as usize))
}

/// Packet, driver and result copies, plus decoded spans and strings.
pub fn cache_reservation(text: usize, coordinates: usize) -> usize {
    text.saturating_mul(5)
        .saturating_add(coordinates.saturating_mul(8))
}

/// Count the same JSON bytes that will be written, including escaping
/// and repeated names. Stop at the active bound without allocating a
/// coordinate buffer or reserving the full allowance for a small entry.
fn coordinate_bytes(result: &Located, larger_cache: bool) -> Option<usize> {
    struct Count {
        bytes: usize,
        limit: usize,
    }
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.len() > self.limit - self.bytes {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            self.bytes += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count {
        bytes: 0,
        limit: Limit::CacheCoordinates.cache_bound(larger_cache) as usize,
    };
    if write_coordinates(&mut count, result).is_err() {
        let detail = Limit::CacheCoordinates.refusal(count.limit as u64, None);
        tracing::warn!(%detail,"skipped extraction cache coordinates");
        return None;
    }
    Some(count.bytes)
}

fn write_coordinates(out: impl std::io::Write, result: &Located) -> serde_json::Result<()> {
    let Extracted {
        method,
        pages,
        layout,
        ..
    } = &result.extracted;
    let coordinates = &result.coordinates;
    match layout {
        Layout::None => serde_json::to_writer(out, &(method, pages, coordinates)),
        layout => serde_json::to_writer(out, &(method, pages, coordinates, layout)),
    }
}

fn encode_cache_coordinates(result: &Located, larger_cache: bool) -> Option<Vec<u8>> {
    let mut record = RecordBuffer {
        bytes: Vec::new(),
        limit: Limit::CacheCoordinates.cache_bound(larger_cache) as usize,
    };
    write_coordinates(&mut record, result)
        .map_err(|_| {
            let detail = Limit::CacheCoordinates.refusal(record.limit as u64, None);
            tracing::warn!(%detail, "skipped extraction cache coordinates");
        })
        .ok()?;
    Some(record.bytes)
}

fn decode_cache_coordinates(bytes: &[u8]) -> Result<CoordinatesRecord> {
    let CoordinatesRecord(method, mut pages, mut coordinates, mut layout) =
        serde_json::from_slice(bytes)
            .map_err(|_| KernelError::Storage("invalid extraction cache coordinates".into()))?;
    pages.shrink_to_fit();
    layout.shrink();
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
    Ok(CoordinatesRecord(method, pages, coordinates, layout))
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

fn cacheable_extraction(result: &Located, exact: bool, bytes: &[u8], larger_cache: bool) -> bool {
    let extracted = &result.extracted;
    let limit = Limit::CacheText.cache_bound(larger_cache);
    if extracted.text.len() as u64 > limit {
        let detail = Limit::CacheText.refusal(limit, Some(extracted.text.len() as u64));
        tracing::warn!(%detail, "skipped extraction cache text");
        return false;
    }
    extracted.status == ExtractionStatus::Ok
        && extracted.failure.is_none()
        && extracted.note.is_none()
        && !result.partial
        && result.gap.is_none()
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
    fn a_record_without_layout_keeps_the_form_of_earlier_releases() {
        let mut result = Located::unknown(Extracted {
            text: "Pier".into(),
            status: ExtractionStatus::Ok,
            method: ExtractionMethod::PdfTextLayer,
            pages: vec![PageSpan {
                number: 1,
                start: 0,
                end: 4,
            }],
            layout: Layout::None,
            note: None,
            failure: None,
        });
        let (method, pages) = (result.extracted.method, result.extracted.pages.clone());
        let earlier = serde_json::to_vec(&(method, &pages, &result.coordinates)).unwrap();
        assert_eq!(encode_cache_coordinates(&result, false).unwrap(), earlier);
        let CoordinatesRecord(_, seen, _, layout) = decode_cache_coordinates(&earlier).unwrap();
        assert_eq!((seen, layout), (pages, Layout::None));
        result.extracted.layout = Layout::LastSaved(vec![2]);
        let record = encode_cache_coordinates(&result, false).unwrap();
        let CoordinatesRecord(_, _, _, layout) = decode_cache_coordinates(&record).unwrap();
        assert_eq!(layout, Layout::LastSaved(vec![2]));
        assert!(decode_cache_coordinates(b"[\"text\"]").is_err());
    }

    #[test]
    fn larger_cache_text_boundary() {
        for (larger, bound) in [(false, 16 * 1024 * 1024), (true, 128 * 1024 * 1024)] {
            let mut text = String::with_capacity(bound + 1);
            text.extend(std::iter::repeat_n('x', bound));
            let mut result = Located::unknown(Extracted {
                text,
                status: ExtractionStatus::Ok,
                method: ExtractionMethod::Text,
                pages: Vec::new(),
                layout: munarium_extract::Layout::None,
                note: None,
                failure: None,
            });
            assert!(cacheable_extraction(&result, false, b"x", larger));
            result.extracted.text.push('x');
            let before = Limit::CacheText.refusals();
            assert!(!cacheable_extraction(&result, false, b"x", larger));
            assert!(Limit::CacheText.refusals() > before);
        }
    }

    #[test]
    fn larger_cache_coordinates_boundary() {
        for (larger, bound) in [(false, 1024 * 1024), (true, 16 * 1024 * 1024)] {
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
            let overhead = encode_cache_coordinates(&result, larger).unwrap().len();
            let name_bytes = bound - overhead;
            result.coordinates = Coordinates::Cells(vec![cell("x".repeat(name_bytes).into())]);
            assert_eq!(
                encode_cache_coordinates(&result, larger).unwrap().len(),
                bound
            );
            result.coordinates = Coordinates::Cells(vec![cell("x".repeat(name_bytes + 1).into())]);
            let before = Limit::CacheCoordinates.refusals();
            assert!(encode_cache_coordinates(&result, larger).is_none());
            assert!(Limit::CacheCoordinates.refusals() > before);
        }
    }
    #[tokio::test]
    async fn stale_workers_leave_synchronous_builds_unwritten_and_indexes_readable() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            return;
        };
        let tenant = format!("dock-{}", uuid::Uuid::new_v4());
        let store = munarium_store_pg::PgStore::connect(&url, &tenant)
            .await
            .unwrap();
        let pool = store.pool();
        let current = document_defaults::load(pool).await.unwrap().larger_workers;
        let pg = PgRetrieval::new(pool.clone(), &tenant).with_worker_defaults(current);
        let collection = pg
            .ensure_collection("piers", "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        let (id, _, _) = pg
            .put_source("", "text/plain", "pier.txt", Some("para"), b"Pier")
            .await
            .unwrap();
        pg.bind_source(&collection, &id, None).await.unwrap();
        let built = pg
            .build_collection_index(&collection, 400, 1, true)
            .await
            .unwrap();
        let stale = pg
            .clone()
            .with_exact_spans(500)
            .with_worker_defaults(!current);
        let err = stale
            .build_collection_index(&collection, 500, 1, false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("restart"), "{err}");
        let err = stale.build_index("para", 400, 1, false).await.unwrap_err();
        assert!(err.to_string().contains("restart"), "{err}");
        assert_eq!(
            sqlx::query_as::<_, (String, bool)>(
                "SELECT id,active FROM index_versions WHERE tenant_id=$1"
            )
            .bind(&tenant)
            .fetch_all(pool)
            .await
            .unwrap(),
            [(built.id, true)]
        );
    }

    /// Exercise both passes through the collection reader, including the
    /// successful extraction returned when a cache write is too large.
    #[tokio::test]
    #[ignore = "full-size extractions with disposable PostgreSQL"]
    async fn full_cache_values_and_one_over() {
        #[derive(Default)]
        struct Read {
            hit: bool,
            extracted: bool,
        }
        impl SourceReadMetrics for Read {
            fn cache_lookup(&mut self) {}
            fn fetch(&mut self) {}
            fn fetched(&mut self, _: usize) {}
            fn extract(&mut self) {
                self.extracted = true;
            }
            fn cache_hit(&mut self) {
                self.hit = true;
            }
        }

        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("private database");
        let tenant = format!("lake-{}", uuid::Uuid::new_v4());
        let db = munarium_store_pg::PgStore::connect(&url, &tenant)
            .await
            .unwrap();
        let pg = PgRetrieval::new(db.pool().clone(), &tenant)
            .with_exact_spans(64)
            .with_extraction_reuse(true);
        let collection = pg
            .ensure_collection("harbor", "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        let exclusions = RetentionExclusions::new();
        // The last rows cross a power of ten, adding one byte each to the
        // serialized row number. Verify the final length with the real encoder.
        for (larger, text_bytes, coordinate_bytes, cells, gap, shift) in [
            (false, 16_777_216, 1_048_576, 12_167, 90_000, 72),
            (true, 134_217_728, 16_777_216, 186_806, 900_000, 61),
        ] {
            let pg = pg.clone().with_cache_defaults(larger);
            for (ext, media) in [("txt", "text/plain"), ("csv", "text/csv")] {
                for extra in [0, 1] {
                    let filename = format!("lake-{larger}-{extra}.{ext}");
                    let input = if ext == "txt" {
                        vec![b'x'; text_bytes + extra]
                    } else {
                        let tail = shift + extra;
                        let mut csv = b"x\n".repeat(cells - tail);
                        csv.resize(csv.len() + gap, b'\n');
                        csv.extend(b"x\n".repeat(tail));
                        csv
                    };
                    let (source_id, content_hash, _) = pg
                        .put_source("", media, &filename, Some("para"), &input)
                        .await
                        .unwrap();
                    let length = input.len();
                    drop(input);
                    pg.bind_source(&collection, &source_id, None).await.unwrap();
                    let source = PreparedSource {
                        source_id,
                        filename,
                        content_hash,
                        media_type: media.into(),
                        bytes_len: length as i64,
                        document_date: None,
                    };
                    for pass in 1..=2 {
                        let mut read = Read::default();
                        let result = pg
                            .read_collection_extraction(
                                (&collection, &exclusions),
                                &source,
                                None,
                                None,
                                &mut read,
                            )
                            .await
                            .unwrap();
                        assert_eq!(result.extracted.status, ExtractionStatus::Ok);
                        assert!(!result.partial);
                        if ext == "txt" {
                            assert_eq!(result.extracted.text.len(), text_bytes + extra);
                            assert!(result.extracted.text.bytes().all(|b| b == b'x'));
                        } else {
                            let mut record = Vec::new();
                            write_coordinates(&mut record, &result).unwrap();
                            assert_eq!(record.len(), coordinate_bytes + extra);
                            assert_eq!(result.extracted.text, "x\n".repeat(cells).trim_end());
                            let Coordinates::Cells(spans) = result.coordinates else {
                                panic!("missing CSV coordinates")
                            };
                            assert_eq!(spans.len(), cells);
                            assert_eq!(spans.last().unwrap().row as usize, cells + gap);
                        }
                        let expected_hit = pass == 2 && extra == 0;
                        eprintln!(
                            "larger={larger} {ext} extra={extra} pass={pass} hit={}",
                            read.hit
                        );
                        assert_eq!((read.hit, read.extracted), (expected_hit, !expected_hit));
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn larger_cache_hit_reserves_before_fetch_and_retries() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            return;
        };
        let tenant = format!("piers-{}", uuid::Uuid::new_v4());
        let db = munarium_store_pg::PgStore::connect(&url, &tenant)
            .await
            .unwrap();
        let pg = PgRetrieval::new(db.pool().clone(), &tenant).with_extraction_reuse(true);
        let collection = pg
            .ensure_collection("harbor", "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        let (source_id, _, _) = pg
            .put_source("", "text/plain", "pier.txt", Some("para"), b"Pier")
            .await
            .unwrap();
        pg.bind_source(&collection, &source_id, None).await.unwrap();
        let content = Sha256::digest(b"Pier").into();
        let source = PreparedSource {
            source_id,
            filename: "pier.txt".into(),
            content_hash: hex::encode(content),
            media_type: "text/plain".into(),
            bytes_len: 4,
            document_date: None,
        };
        let mut key = CacheKey {
            collection: &collection,
            larger_cache: true,
            exclusions: &RetentionExclusions::new(),
            source: &source,
            content,
            descriptor: Sha256::digest(b"lake profile").into(),
        };
        for (larger, text_mib, coordinate_mib, charge) in
            [(false, 16, 1, 92_274_688), (true, 128, 16, 805_306_368)]
        {
            key.descriptor = Sha256::digest([u8::from(larger)]).into();
            key.larger_cache = larger;
            let mut result = Located::unknown(
                munarium_extract::ExtractorRegistry::new().extract("text/plain", b"Pier"),
            );
            result.coordinates = Coordinates::Cells(vec![CellSpan {
                start: 0,
                end: 4,
                sheet: "".into(),
                row: 1,
                column: 1,
                value_kind: CellValueKind::Literal,
            }]);
            let name_bytes = coordinate_mib * 1024 * 1024
                - encode_cache_coordinates(&result, larger).unwrap().len();
            if let Coordinates::Cells(cells) = &mut result.coordinates {
                cells[0].sheet = "a".repeat(name_bytes).into();
            }
            let record = encode_cache_coordinates(&result, larger).unwrap();
            assert_eq!(record.len(), coordinate_mib * 1024 * 1024);
            assert_eq!(coordinate_bytes(&result, larger), Some(record.len()));
            drop(result);
            let text = vec![b'x'; text_mib * 1024 * 1024];
            pg.cached_extraction(&key, Some((&text, &record)), None)
                .await
                .unwrap();
            drop((text, record));
            if larger {
                key.larger_cache = false;
                let blocked = pg.cached_extraction(&key, None, None).await.err().unwrap();
                assert!(blocked.to_string().contains("extraction.text_bytes"));
                // A capable process started before cache adoption can read a
                // new entry without changing its own write policy or recipe.
                let earlier = pg.clone().with_cache_defaults(false);
                assert_eq!(
                    earlier.extraction_profile_sha256(),
                    pg.clone()
                        .with_cache_defaults(true)
                        .extraction_profile_sha256()
                );
                let mixed = earlier
                    .cached_extraction(&key, None, None)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(mixed.extracted.text.len(), text_mib * 1024 * 1024);
                assert!(mixed.extracted.text.bytes().all(|b| b == b'x'));
                let Coordinates::Cells(cells) = mixed.coordinates else {
                    panic!()
                };
                assert_eq!(cells[0].sheet.len(), name_bytes);
                key.larger_cache = true;
            } else {
                key.larger_cache = true;
                let mixed = pg
                    .clone()
                    .with_cache_defaults(true)
                    .cached_extraction(&key, None, None)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(mixed.extracted.text.len(), text_mib * 1024 * 1024);
                key.larger_cache = false;
            }
            let denied = pg
                .clone()
                .with_extraction_pool(munarium_extract::ExtractionMemory::new(1, |_, _| {
                    Err::<(), _>("busy".into())
                }));
            let err = denied
                .cached_extraction(&key, None, None)
                .await
                .err()
                .unwrap();
            for part in [
                "request.memory_bytes",
                &format!("requires {charge} bytes"),
                "pool is 1 bytes",
            ] {
                assert!(err.to_string().contains(part), "{err}");
            }
            let hit = pg
                .clone()
                .with_extraction_pool(munarium_extract::ExtractionMemory::new(
                    charge,
                    move |size, _| {
                        assert_eq!(size, charge);
                        Ok(())
                    },
                ))
                .cached_extraction(&key, None, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(hit.extracted.text.len(), text_mib * 1024 * 1024);
            let Coordinates::Cells(cells) = hit.coordinates else {
                panic!("missing cell");
            };
            assert_eq!(cells[0].sheet.len(), name_bytes);
        }
    }
}
