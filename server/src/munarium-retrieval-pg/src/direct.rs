// SPDX-License-Identifier: Apache-2.0
//! The two halves of a DIRECT collection build:
//! extraction with **no transaction anywhere near it**, and a short,
//! insert-only commit.
//!
//! The existing `build_collection_index` holds one transaction around the
//! whole build — extraction, document-intelligence escalation (a slow HTTP
//! call on the worst day), embedding, and every chunk insert. That shape is
//! §7.2's named problem: a long transaction pinning a connection and holding
//! back vacuum for however long a corpus takes to extract. It stays untouched
//! because it is the live path with live behaviour; the direct build gets the
//! split shape instead, and the split is the point:
//!
//! 1. [`PgRetrieval::extract_collection_prepared`] does every slow thing —
//!    fetch, extract, chunk, embed — against ordinary reads, accumulating the
//!    prepared chunks in memory. Nothing is written.
//! 2. The CALLER computes the version identity from what was actually
//!    extracted (the `idx2-` spec hash — which is why extraction must come
//!    first: a real spec carries real per-source outcomes).
//! 3. [`PgRetrieval::commit_prepared_index`] writes the version row, the
//!    chunk rows and the extraction records in one transaction that does
//!    nothing but insert — bounded by insert speed, not by extraction.
//!
//! The same prepared chunks then feed the datastore sink, which is the other
//! half of §7.2: one extraction/embedding pass, two indexes.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use pgvector::Vector;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use tokio::io::{AsyncReadExt, BufReader};

use munarium_core::retrieval::CollectionInfo;
use munarium_core::{KernelError, Result};
use munarium_extract::{PageRegions, RegionMissing};

use munarium_store_pg::jobs::{lock_generation, BuildJobs, JobFence};

pub use crate::collection_retention::RetentionExclusions;
use crate::collections::{partition_name, ChunkBatch, CHUNK_INSERT_BATCH};
use crate::in_parts::{may_hold_number_form, OnlyInParts, WholePassage};
use crate::index_build_metrics::{
    IndexBuildPhase, IndexBuildTimer, NoopSourceReadMetrics, SourceReadMetrics, SpoolWorker,
};
use crate::provenance::{visit_index_chunks, SourceOutcome, SpanAudit};
use crate::{local_embed, storage_err, PgRetrieval};

/// One source of a prepared build, as identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSource {
    pub source_id: String,
    pub filename: String,
    pub content_hash: String,
    pub media_type: String,
    pub bytes_len: i64,
    /// The calendar date stated at upload, as `YYYY-MM-DD`.
    pub document_date: Option<String>,
}

/// One extracted-and-embedded chunk, engine-neutral.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BuiltChunk {
    pub chunk_id: String,
    pub source_id: String,
    pub source_path: String,
    pub source_content_hash: String,
    pub ordinal: u32,
    pub text: String,
    pub embedding: Vec<f32>,
    pub metadata: serde_json::Value,
}

/// What one source's extraction produced, for the spec's own record.
#[derive(Debug, Clone)]
pub struct PreparedExtraction {
    pub source_id: String,
    /// `extracted` | `empty` | `failed` — the datastore spec vocabulary.
    pub status: &'static str,
    pub method: Option<String>,
    pub extracted_text_sha256: Option<String>,
    /// The raw extraction result, kept so the commit can record it through
    /// the same `note_extraction` the ordinary build uses.
    pub(crate) raw: munarium_extract::Extracted,
    located_outcome: Option<(PreparedSource, SourceOutcome)>,
}

/// Everything extraction produced, held in memory between the two halves.
#[derive(Debug)]
pub struct PreparedBuild {
    pub info: CollectionInfo,
    pub sources: Vec<PreparedSource>,
    pub chunks: Vec<BuiltChunk>,
    pub outcomes: Vec<PreparedExtraction>,
    pub max_chars: usize,
    exclusions: RetentionExclusions,
    exact: bool,
    tenant_id: String,
}

/// The preparation fields used to compute a direct build's identity.
pub struct PreparedSummary<'a> {
    pub info: &'a CollectionInfo,
    pub sources: &'a [PreparedSource],
    pub outcomes: &'a [PreparedExtraction],
    pub max_chars: usize,
    pub exclusions: &'a RetentionExclusions,
}

impl PreparedBuild {
    pub fn summary(&self) -> PreparedSummary<'_> {
        PreparedSummary {
            info: &self.info,
            sources: &self.sources,
            outcomes: &self.outcomes,
            max_chars: self.max_chars,
            exclusions: &self.exclusions,
        }
    }
}

/// Execution limits for a queued PostgreSQL direct build. These values never
/// enter the canonical build specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectSpoolLimits {
    parallel_sources: usize,
    preparation_bytes: usize,
    spool_bytes: u64,
    seal_bytes: u64,
    /// Each attempt takes a share of the disk that is free when it starts.
    /// `spool_bytes` then counts only if that cannot be read.
    shares_disk: bool,
}

impl DirectSpoolLimits {
    pub fn new(
        parallel_sources: usize,
        preparation_bytes: usize,
        spool_bytes: u64,
    ) -> Result<Self> {
        use munarium_limits::Limit;
        Limit::BuildSources
            .check(parallel_sources as u64)
            .map_err(KernelError::InvalidInput)?;
        let minimum = Limit::BuildMemory.definition().minimum * parallel_sources as u64;
        if (preparation_bytes as u64) < minimum {
            return Err(KernelError::InvalidInput(
                Limit::BuildMemory.refusal(minimum, Some(preparation_bytes as u64)),
            ));
        }
        Limit::BuildMemory
            .check(preparation_bytes as u64)
            .map_err(KernelError::InvalidInput)?;
        Limit::BuildDisk
            .check(spool_bytes)
            .map_err(KernelError::InvalidInput)?;
        Ok(Self {
            parallel_sources,
            preparation_bytes,
            spool_bytes,
            seal_bytes: 0,
            shares_disk: false,
        })
    }

    /// Let each attempt take a share of the disk that is free at its start.
    pub fn sharing_disk(mut self) -> Self {
        self.shares_disk = true;
        self
    }

    /// Spool bytes that an attempt which follows the disk would get now,
    /// beside the live attempts. None if the disk cannot be read.
    pub fn disk_share(self, staging_root: &Path) -> Option<u64> {
        space::current_share(staging_root, self, |path| fs4::available_space(path))
    }

    /// Parallel sources, total preparation bytes and temporary disk quota.
    pub fn bounds(self) -> (usize, usize, u64) {
        (
            self.parallel_sources,
            self.preparation_bytes,
            self.spool_bytes,
        )
    }

    /// Include temporary sealing space in the same volume check.
    pub fn with_seal_budget(mut self, bytes: u64) -> Self {
        self.seal_bytes = bytes;
        self
    }

    fn slot_bytes(self) -> usize {
        self.preparation_bytes / self.parallel_sources
    }
}

/// Attempt-local ownership of prepared rows. Only the owning tenant and
/// generation can open the stream or commit it through `PgRetrieval`.
pub struct SpooledBuild {
    summary: Box<PreparedBuild>,
    spool: DirectSpool,
    fence: JobFence,
    collection_id: String,
    stop: crate::Cancellation,
}

impl SpooledBuild {
    pub fn summary(&self) -> PreparedSummary<'_> {
        self.summary.summary()
    }

    fn require_owner(&self, tenant: &str, collection_id: &str, fence: &JobFence) -> Result<()> {
        fence.require_tenant(tenant)?;
        if self.fence != *fence || self.collection_id != collection_id {
            return Err(KernelError::InvalidInput(
                "direct spool belongs to another build attempt".into(),
            ));
        }
        self.check_stop()
    }

    fn check_stop(&self) -> Result<()> {
        if self.stop.is_cancelled() {
            return Err(self.fence.stale());
        }
        Ok(())
    }

    fn audits(&self) -> SpoolAudits<'_> {
        let located = self.summary.outcomes.iter();
        SpoolAudits {
            exact: self.summary.exact,
            sources: located
                .filter_map(|outcome| outcome.located_outcome.as_ref())
                .map(|(pinned, receipt)| {
                    let audit = SpanAudit::default();
                    (pinned.source_id.as_str(), (pinned, receipt, audit))
                })
                .collect(),
        }
    }
}

/// Compares the passages of a spool with the receipts of their documents.
struct SpoolAudits<'a> {
    exact: bool,
    sources: HashMap<&'a str, (&'a PreparedSource, &'a SourceOutcome, SpanAudit)>,
}

impl SpoolAudits<'_> {
    fn add(&mut self, chunk: &BuiltChunk) -> Result<()> {
        if !self.exact {
            return Ok(());
        }
        let source = self.sources.get_mut(chunk.source_id.as_str());
        let (source, _, audit) = source.ok_or_else(|| {
            KernelError::Storage("prepared chunks include an unknown source".into())
        })?;
        audit_prepared_chunk(audit, source, chunk)
    }

    fn finish(self) -> Result<()> {
        let mut sources = self.sources.values();
        if sources.any(|(_, receipt, audit)| !receipt.matches(audit)) {
            return Err(KernelError::Storage(
                "prepared chunks differ from their source outcome".into(),
            ));
        }
        Ok(())
    }
}

mod space;

/// The bytes that this process can still write where `path` is.
pub fn free_bytes(path: &Path) -> std::io::Result<u64> {
    fs4::available_space(path)
}

/// A queued attempt's process reservation. Source tasks and blocking work
/// keep their own references so a cancelled future cannot return bytes
/// that are still in use. Only the builder interprets admission outcomes.
pub trait DirectBuildGuard: Send + Sync {
    fn insufficient_space(&self);
    fn unavailable_space(&self);
}

const SPOOL_DIR: &str = "direct-spool-v1";
const OWNER_LOCK: &str = "owner.lock";
const ROOT_LOCK: &str = "reclaim.lock";
const CHUNKS_FILE: &str = "chunks";

fn spool_io(e: io::Error) -> KernelError {
    KernelError::Storage(format!("direct spool I/O: {e}"))
}

fn spool_root_lock(staging_root: &Path) -> Result<(PathBuf, File)> {
    fs::create_dir_all(staging_root).map_err(spool_io)?;
    let root = staging_root.join(SPOOL_DIR);
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(spool_io(e)),
    }
    let metadata = fs::symlink_metadata(&root).map_err(spool_io)?;
    if !metadata.is_dir() {
        return Err(KernelError::Storage(
            "direct spool root is not a private directory".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(KernelError::Storage(
                "direct spool root permits group or other access".into(),
            ));
        }
    }
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(ROOT_LOCK))
        .map_err(spool_io)?;
    guard.lock().map_err(spool_io)?;
    Ok((root, guard))
}

/// Reclaim only private spool directories whose OS lock is no longer held.
/// The root lock serializes this scan with creation of a new owner lock.
/// No spool is ever resumed, including when its former DB lease is still live.
pub async fn reclaim_direct_spools(staging_root: PathBuf) -> Result<usize> {
    tokio::task::spawn_blocking(move || {
        let (root, _guard) = spool_root_lock(&staging_root)?;
        let mut removed = 0;
        for entry in fs::read_dir(root).map_err(spool_io)? {
            let entry = entry.map_err(spool_io)?;
            if !entry.file_type().map_err(spool_io)?.is_dir()
                || !entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.len() == 32 && uuid::Uuid::parse_str(name).is_ok())
            {
                continue;
            }
            let dir = entry.path();
            let lock_path = dir.join(OWNER_LOCK);
            match fs::symlink_metadata(&lock_path) {
                Ok(m) if m.is_file() => {
                    let lock = match OpenOptions::new().read(true).write(true).open(lock_path) {
                        Ok(file) => file,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(spool_io(e)),
                    };
                    match lock.try_lock() {
                        Ok(()) => drop(lock),
                        Err(TryLockError::WouldBlock) => continue,
                        Err(TryLockError::Error(e)) => return Err(spool_io(e)),
                    }
                }
                // A crash between directory creation and creating its lock.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => continue,
                Err(e) => return Err(spool_io(e)),
            }
            removed += usize::from(remove_spool_dir(&dir).map_err(spool_io)?);
        }
        Ok(removed)
    })
    .await
    .map_err(spool_task)?
}

fn remove_spool_dir(dir: &Path) -> io::Result<bool> {
    for name in [CHUNKS_FILE, space::QUOTA, OWNER_LOCK] {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn spool_task(e: tokio::task::JoinError) -> KernelError {
    KernelError::Storage(format!("direct spool worker stopped: {e}"))
}

struct DirectSpool {
    _guard: Option<std::sync::Arc<dyn DirectBuildGuard>>,
    dir: PathBuf,
    owner: Option<File>,
    bytes: u64,
    passages: u64,
    limits: DirectSpoolLimits,
}

impl DirectSpool {
    fn create(
        staging_root: &Path,
        limits: DirectSpoolLimits,
        guard: Option<std::sync::Arc<dyn DirectBuildGuard>>,
    ) -> Result<Self> {
        let (root, _guard) = spool_root_lock(staging_root)?;
        let mut limits = limits;
        limits.spool_bytes = space::check(
            &root,
            limits,
            |path| fs4::available_space(path),
            guard.as_deref(),
        )?;
        let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).map_err(spool_io)?;
        let mut spool = Self {
            _guard: guard,
            dir,
            owner: None,
            bytes: 0,
            passages: 0,
            limits,
        };
        let owner = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(spool.dir.join(OWNER_LOCK))
            .map_err(spool_io)?;
        owner.lock().map_err(spool_io)?;
        spool.owner = Some(owner);
        space::record(&spool.dir, limits).map_err(spool_io)?;
        File::create_new(spool.dir.join(CHUNKS_FILE)).map_err(spool_io)?;
        Ok(spool)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_source(
        &mut self,
        source: &PreparedSource,
        extracted: &munarium_extract::Located,
        exact: bool,
        max_chars: usize,
        stop: &crate::Cancellation,
        fence: &JobFence,
        metrics: Option<&SpoolWorker>,
    ) -> Result<(Option<SourceOutcome>, usize)> {
        check_preparation_stop(stop, fence)?;
        let file = OpenOptions::new()
            .append(true)
            .open(self.dir.join(CHUNKS_FILE))
            .map_err(spool_io)?;
        let mut writer = BufWriter::new(file);
        let mut record = RecordBuffer {
            bytes: Vec::new(),
            limit: self.limits.slot_bytes(),
        };
        let mut ordinal = 0;
        if let Some(metrics) = metrics {
            metrics.foreground(IndexBuildPhase::Prepare);
        }
        let outcome = visit_index_chunks(extracted, exact, max_chars, |text, metadata| {
            if stop.is_cancelled() {
                return Err(fence.stale());
            }
            let chunk = built_chunk(source, ordinal, text, metadata)?;
            if let Some(metrics) = metrics {
                metrics.foreground(IndexBuildPhase::Stage);
            }
            record.bytes.clear();
            serde_json::to_writer(&mut record, &chunk).map_err(|e| {
                KernelError::Storage(format!("cannot encode direct spool record: {e}"))
            })?;
            let length = u32::try_from(record.bytes.len())
                .map_err(|_| KernelError::Storage("direct spool frame exceeds uint32".into()))?;
            let digest = Sha256::digest(&record.bytes);
            self.bytes = self
                .bytes
                .checked_add(4 + digest.len() as u64 + u64::from(length))
                .filter(|&n| n <= self.limits.spool_bytes)
                .ok_or_else(|| {
                    KernelError::Storage(format!(
                        "direct spool quota exhausted: {}",
                        munarium_limits::Limit::BuildDisk.refusal(
                            self.limits.spool_bytes,
                            self.bytes
                                .checked_add(4 + digest.len() as u64 + u64::from(length))
                        )
                    ))
                })?;
            write_frame(&mut writer, length, &digest, &record.bytes)?;
            ordinal += 1;
            if let Some(metrics) = metrics {
                metrics.foreground(IndexBuildPhase::Prepare);
            }
            Ok(())
        })?;
        if let Some(metrics) = metrics {
            metrics.foreground(IndexBuildPhase::Stage);
        }
        writer.flush().map_err(spool_io)?;
        self.passages += ordinal as u64;
        Ok((outcome, ordinal))
    }

    async fn reader(&self) -> Result<DirectSpoolReader> {
        let file = tokio::fs::File::open(self.dir.join(CHUNKS_FILE))
            .await
            .map_err(spool_io)?;
        if file.metadata().await.map_err(spool_io)?.len() != self.bytes {
            return Err(KernelError::Storage("direct spool length changed".into()));
        }
        Ok(DirectSpoolReader {
            file: BufReader::new(file),
            remaining: self.bytes,
            record_limit: self.limits.slot_bytes(),
        })
    }

    fn finish_writes(self) -> Result<Self> {
        OpenOptions::new()
            .write(true)
            .open(self.dir.join(CHUNKS_FILE))
            .and_then(|file| file.sync_data())
            .map_err(spool_io)?;
        Ok(self)
    }
}

fn write_frame(writer: &mut impl Write, length: u32, digest: &[u8], bytes: &[u8]) -> Result<()> {
    writer.write_all(&length.to_le_bytes()).map_err(spool_io)?;
    writer.write_all(digest).map_err(spool_io)?;
    writer.write_all(bytes).map_err(spool_io)
}

fn check_preparation_stop(stop: &crate::Cancellation, fence: &JobFence) -> Result<()> {
    if stop.is_cancelled() {
        return Err(fence.stale());
    }
    Ok(())
}

pub(crate) struct RecordBuffer {
    pub(crate) bytes: Vec<u8>,
    pub(crate) limit: usize,
}

impl Write for RecordBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let needed = self.bytes.len().saturating_add(bytes.len());
        if needed > self.limit {
            return Err(io::Error::other("record exceeds byte limit"));
        }
        if needed > self.bytes.capacity() {
            let capacity = self
                .bytes
                .capacity()
                .saturating_mul(2)
                .max(needed)
                .min(self.limit);
            self.bytes
                .try_reserve_exact(capacity - self.bytes.len())
                .map_err(io::Error::other)?;
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The para chunker in sink form. Keep only the unfinished packed paragraph
/// and emit long-paragraph splits directly from the input slice.
pub(crate) fn visit_chunks(
    text: &str,
    max_chars: usize,
    mut visit: impl FnMut(String) -> Result<()>,
) -> Result<()> {
    let mut current = String::new();
    for mut paragraph in text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        if !current.is_empty() && current.len() + paragraph.len() + 2 > max_chars {
            visit(std::mem::take(&mut current))?;
        }
        while paragraph.len() > max_chars {
            let floor = paragraph.floor_char_boundary(max_chars);
            let split = if floor == 0 {
                paragraph.ceil_char_boundary(1)
            } else {
                floor
            };
            let (chunk, rest) = paragraph.split_at(split);
            visit(chunk.to_string())?;
            paragraph = rest;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(paragraph);
    }
    if !current.is_empty() {
        visit(current)?;
    }
    Ok(())
}

impl Drop for DirectSpool {
    fn drop(&mut self) {
        drop(self.owner.take());
        if let Err(e) = remove_spool_dir(&self.dir) {
            tracing::warn!(error = %e, "could not remove attempt-owned direct spool");
        }
    }
}

/// Read handle for a single prepared attempt. The borrow keeps its owner
/// lock held for the life of the reader.
pub struct SpooledChunks<'a> {
    build: &'a SpooledBuild,
    reader: DirectSpoolReader,
}

impl SpooledChunks<'_> {
    pub async fn next_chunk(&mut self) -> Result<Option<BuiltChunk>> {
        self.build.check_stop()?;
        self.reader
            .next_chunk()
            .await
            .map(|result| result.map(|(chunk, _)| chunk))
    }
}

struct DirectSpoolReader {
    file: BufReader<tokio::fs::File>,
    remaining: u64,
    record_limit: usize,
}

impl DirectSpoolReader {
    async fn next_chunk(&mut self) -> Result<Option<(BuiltChunk, usize)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let length = self.file.read_u32_le().await.map_err(spool_io)? as usize;
        let frame_bytes = 36 + length as u64;
        if length > self.record_limit || frame_bytes > self.remaining {
            return Err(KernelError::Storage(
                "invalid direct spool frame length".into(),
            ));
        }
        let mut digest = [0; 32];
        self.file.read_exact(&mut digest).await.map_err(spool_io)?;
        let mut bytes = vec![0; length];
        self.file.read_exact(&mut bytes).await.map_err(spool_io)?;
        if Sha256::digest(&bytes)[..] != digest {
            return Err(KernelError::Storage(
                "direct spool frame failed hash verification".into(),
            ));
        }
        self.remaining -= frame_bytes;
        let chunk = serde_json::from_slice(&bytes)
            .map_err(|_| KernelError::Storage("cannot decode direct spool record".into()))?;
        Ok(Some((chunk, length)))
    }
}

fn built_chunk(
    source: &PreparedSource,
    ordinal: usize,
    text: String,
    metadata: serde_json::Value,
) -> Result<BuiltChunk> {
    Ok(BuiltChunk {
        chunk_id: format!("{}#{ordinal}", source.source_id),
        source_id: source.source_id.clone(),
        source_path: source.filename.clone(),
        source_content_hash: source.content_hash.clone(),
        ordinal: u32::try_from(ordinal)
            .map_err(|_| KernelError::Storage("chunk ordinal exceeds uint32".into()))?,
        embedding: local_embed(&text),
        metadata,
        text,
    })
}

fn audit_prepared_chunk(
    audit: &mut SpanAudit,
    source: &PreparedSource,
    chunk: &BuiltChunk,
) -> Result<()> {
    let ordinal = audit.chunks;
    if chunk.source_id != source.source_id
        || chunk.source_path != source.filename
        || chunk.source_content_hash != source.content_hash
        || i64::from(chunk.ordinal) != ordinal
        || chunk.chunk_id != format!("{}#{ordinal}", source.source_id)
    {
        return Err(KernelError::Storage(
            "prepared chunk does not match its pinned source".into(),
        ));
    }
    audit.add(&chunk.text, &chunk.metadata);
    Ok(())
}

fn outcome(
    source: &PreparedSource,
    mut raw: munarium_extract::Extracted,
    located: Option<SourceOutcome>,
) -> PreparedExtraction {
    let status = match raw.status {
        munarium_extract::ExtractionStatus::Ok => "extracted",
        munarium_extract::ExtractionStatus::Empty => "empty",
        munarium_extract::ExtractionStatus::Failed => "failed",
    };
    let extracted_text_sha256 =
        (!raw.text.is_empty()).then(|| hex::encode(Sha256::digest(raw.text.as_bytes())));
    raw.text = String::new();
    raw.pages = Vec::new();
    PreparedExtraction {
        source_id: source.source_id.clone(),
        status,
        method: Some(raw.method.as_str().to_string()),
        extracted_text_sha256,
        raw,
        located_outcome: located.map(|outcome| (source.clone(), outcome)),
    }
}

struct SnapshotSource {
    prepared: PreparedSource,
    bytes_len: i64,
}

#[derive(Clone, Copy)]
pub(crate) struct SpoolSourceBudget {
    expected_len: usize,
    slot_bytes: usize,
}

impl SpoolSourceBudget {
    pub(crate) fn expected_len(self) -> usize {
        self.expected_len
    }

    pub(crate) fn read_limit(self) -> usize {
        self.slot_bytes / 2
    }

    pub(crate) fn check_output(self, located: &mut munarium_extract::Located) -> Result<()> {
        let extracted = &mut located.extracted;
        const MAX_NOTE_BYTES: usize = 256;
        extracted.note = match (extracted.status, extracted.note.take()) {
            (munarium_extract::ExtractionStatus::Ok, _) | (_, None) => None,
            (_, Some(note)) => Some(note[..note.floor_char_boundary(MAX_NOTE_BYTES)].to_owned()),
        };
        let text_len = extracted.text.len();
        let regions_bytes = extracted.layout.bytes();
        let charge = extracted
            .text
            .capacity()
            .saturating_add(
                extracted
                    .pages
                    .capacity()
                    .saturating_mul(size_of::<munarium_extract::PageSpan>()),
            )
            .saturating_add(extracted.note.as_ref().map_or(0, String::capacity));
        let limit = self.slot_bytes / 2;
        // Rectangles are an addition to the text. Leave them out before
        // refusing a document that fits without them.
        if let munarium_extract::Layout::Measured(regions) = &mut located.extracted.layout {
            if charge.saturating_add(regions_bytes) > limit {
                **regions = PageRegions::missing(text_len, RegionMissing::TooManyLines);
            }
        }
        let charge = charge.saturating_add(located.coordinate_bytes());
        if charge > limit {
            return Err(KernelError::Storage(format!(
                "extraction exceeds direct-build output limit per slot: {}",
                munarium_limits::Limit::BuildMemory
                    .refusal((self.slot_bytes / 2) as u64, Some(charge as u64))
            )));
        }
        Ok(())
    }
}

impl PgRetrieval {
    /// The slow half: fetch, extract, chunk and embed every bound source —
    /// with no transaction open anywhere.
    pub async fn extract_collection_prepared(
        &self,
        collection_id: &str,
        max_chars: usize,
    ) -> Result<PreparedBuild> {
        self.extract_collection_prepared_with(collection_id, max_chars, |_, _| async { Ok(()) })
            .await
    }

    /// [`extract_collection_prepared`](Self::extract_collection_prepared)
    /// with a boundary before each source (ClearView R6). `before_source`
    /// receives `(sources done, sources total)` and stops the extraction by
    /// returning an error; a queued build uses it to stop at the next source
    /// after a cancel. Each source is extracted, chunked and embedded as one
    /// unit, so this is also the embedding boundary.
    pub async fn extract_collection_prepared_with<F, Fut>(
        &self,
        collection_id: &str,
        max_chars: usize,
        before_source: F,
    ) -> Result<PreparedBuild>
    where
        F: FnMut(usize, usize) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.extract_prepared(
            collection_id,
            max_chars,
            before_source,
            None,
            &mut IndexBuildTimer::default(),
        )
        .await
    }

    /// [`extract_collection_prepared_with`](Self::extract_collection_prepared_with)
    /// whose in-flight extraction also stops when `stop` is cancelled
    /// (ClearView R6 with R3). A queued build cancels `stop` from its job's
    /// stop signal, so an isolated PDF child is killed and reaped as soon as
    /// the build is cancelled or loses its lease; the source then reads as
    /// `cancelled` and the build stops at its next boundary. An in-process
    /// extraction cannot be interrupted and runs to its end first.
    pub async fn extract_collection_prepared_stoppable<F, Fut>(
        &self,
        collection_id: &str,
        max_chars: usize,
        before_source: F,
        stop: &crate::Cancellation,
    ) -> Result<PreparedBuild>
    where
        F: FnMut(usize, usize) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.extract_prepared(
            collection_id,
            max_chars,
            before_source,
            Some(stop),
            &mut IndexBuildTimer::default(),
        )
        .await
    }

    /// Prepare in memory within a coordinating build observation.
    pub async fn extract_prepared<F, Fut>(
        &self,
        collection_id: &str,
        max_chars: usize,
        mut before_source: F,
        stop: Option<&crate::Cancellation>,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<PreparedBuild>
    where
        F: FnMut(usize, usize) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let (info, snapshot, exclusions) = self.direct_snapshot(collection_id).await?;
        let max_chars = self.chunk_limit(max_chars);
        let exact = self.exact_max_chars.is_some();
        let sources: Vec<_> = snapshot.into_iter().map(|s| s.prepared).collect();
        timer.intended_sources(sources.len());
        let mut chunks = Vec::new();
        let mut outcomes = Vec::with_capacity(sources.len());
        let mut deferred = crate::DeferredDocuments::new(self.extractors.isolated_policy());
        for (done, s) in sources.iter().enumerate() {
            timer.phase(IndexBuildPhase::Plan);
            before_source(done, sources.len()).await?;
            timer.begin_source();
            let extracted = self
                .read_collection_extraction((collection_id, &exclusions), s, None, stop, timer)
                .await?;
            deferred.observe(&s.source_id, &extracted.extracted)?;
            timer.phase(IndexBuildPhase::Prepare);
            let mut ordinal = 0;
            let receipt = visit_index_chunks(&extracted, exact, max_chars, |text, metadata| {
                chunks.push(built_chunk(s, ordinal, text, metadata)?);
                ordinal += 1;
                Ok(())
            })?;
            timer.finish_source(&extracted.extracted, ordinal);
            outcomes.push(outcome(s, extracted.extracted, receipt));
        }

        // The prepared build's spec records each source's outcome, so a
        // rebuild after a deferral has a different version id and extracts
        // the deferred documents again.
        deferred.finish(&self.tenant_id, &format!("collection:{collection_id}"));
        Ok(PreparedBuild {
            info,
            sources,
            chunks,
            outcomes,
            max_chars,
            exclusions,
            exact,
            tenant_id: self.tenant_id.clone(),
        })
    }

    async fn direct_snapshot(
        &self,
        collection_id: &str,
    ) -> Result<(CollectionInfo, Vec<SnapshotSource>, RetentionExclusions)> {
        let info = self.collection_by_id(collection_id).await?;
        let (rows, exclusions) = self.collection_build_sources(collection_id).await?;
        if rows.is_empty() && exclusions.is_empty() {
            return Err(KernelError::InvalidInput(format!(
                "no sources bound to collection '{}' — ingest or bind sources first",
                info.name
            )));
        }

        let sources = rows
            .iter()
            .map(|r| SnapshotSource {
                bytes_len: r.get("bytes_len"),
                prepared: PreparedSource {
                    source_id: r.get("source_id"),
                    filename: r.get("filename"),
                    content_hash: r.get("content_hash"),
                    media_type: r.get("media_type"),
                    bytes_len: r.get("bytes_len"),
                    document_date: r.get("document_date"),
                },
            })
            .collect();
        Ok((info, sources, exclusions))
    }

    /// Prepare a claimed build outside the publication transaction. Each
    /// extraction window reserves both source slots and bytes. Completions
    /// stay in those slots until written in the snapshot's order. Call
    /// `before_source` once per ordered result before writing it, with the
    /// number of sources already written and the total snapshot size.
    #[allow(clippy::too_many_arguments)]
    pub async fn extract_collection_spooled<F, Fut>(
        &self,
        collection_id: &str,
        max_chars: usize,
        staging_root: PathBuf,
        limits: DirectSpoolLimits,
        fence: &JobFence,
        stop: &crate::Cancellation,
        before_source: F,
    ) -> Result<SpooledBuild>
    where
        F: FnMut(usize, usize) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.extract_collection_spooled_measured(
            collection_id,
            max_chars,
            staging_root,
            limits,
            fence,
            stop,
            before_source,
            &mut IndexBuildTimer::default(),
        )
        .await
    }

    /// Spool preparation within a coordinating build observation.
    #[allow(clippy::too_many_arguments)]
    pub async fn extract_collection_spooled_measured<F, Fut>(
        &self,
        collection_id: &str,
        max_chars: usize,
        staging_root: PathBuf,
        limits: DirectSpoolLimits,
        fence: &JobFence,
        stop: &crate::Cancellation,
        mut before_source: F,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<SpooledBuild>
    where
        F: FnMut(usize, usize) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        fence.require_tenant(&self.tenant_id)?;
        let max_chars = self.chunk_limit(max_chars);
        let exact = self.exact_max_chars.is_some();
        let jobs = BuildJobs::new(self.pool().clone());
        if stop.is_cancelled() || !jobs.is_current(fence).await? {
            return Err(fence.stale());
        }
        let (info, snapshot, exclusions) = self.direct_snapshot(collection_id).await?;
        let exclusions = std::sync::Arc::new(exclusions);
        let source_count = snapshot.len();
        timer.intended_sources(source_count);
        check_preparation_stop(stop, fence)?;
        timer.phase(IndexBuildPhase::Stage);
        let guard = self.direct_guard.clone();
        let mut spool =
            tokio::task::spawn_blocking(move || DirectSpool::create(&staging_root, limits, guard))
                .await
                .map_err(spool_task)??;
        // A dropped build cancels its own spooling task or isolated child
        // without cancelling the caller's stop token.
        let stop_parent = stop;
        let stop = &stop_parent.child();
        let stop_on_drop = stop.guard();
        let mut sources = Vec::with_capacity(source_count);
        let mut outcomes = Vec::with_capacity(source_count);
        let mut deferred = crate::DeferredDocuments::new(self.extractors.isolated_policy());
        let mut pending = snapshot.into_iter();
        while pending.len() > 0 {
            let mut window = timer.spool_window(pending.len().min(limits.parallel_sources), stop);
            let mut tasks = tokio::task::JoinSet::new();
            let mut ordered = std::collections::VecDeque::new();
            for source in pending.by_ref().take(limits.parallel_sources) {
                let position = ordered.len();
                ordered.push_back(None);
                let pg = self.clone();
                let stop = stop.clone();
                let fence = fence.clone();
                let collection_id = collection_id.to_owned();
                let exclusions = exclusions.clone();
                let mut worker = window.as_ref().map(|window| window.worker(position));
                tasks.spawn(async move {
                    let mut disabled = NoopSourceReadMetrics;
                    let metrics: &mut dyn SourceReadMetrics = if let Some(worker) = &mut worker {
                        worker.begin();
                        worker
                    } else {
                        &mut disabled
                    };
                    let extracted = pg
                        .extract_snapshot_source(
                            (&collection_id, &exclusions),
                            &source,
                            limits.slot_bytes(),
                            &stop,
                            &fence,
                            metrics,
                        )
                        .await;
                    if let Some(worker) = &worker {
                        worker.ready(&extracted);
                    }
                    (position, source.prepared, extracted)
                });
            }
            let mut next = 0;
            while let Some(joined) = tasks.join_next().await {
                let joined =
                    check_preparation_stop(stop, fence).and_then(|()| joined.map_err(spool_task));
                if let (Some(window), Err(error)) = (&window, &joined) {
                    window.interrupted(None, error);
                }
                let (position, source, extracted) = joined?;
                if let (Some(window), Err(error)) = (&window, &extracted) {
                    window.interrupted(Some(position), error);
                }
                ordered[position - next] = Some((source, extracted?));
                while let Some((source, extracted)) = ordered.front_mut().and_then(Option::take) {
                    if let Some(window) = &window {
                        window.foreground(Some(IndexBuildPhase::Plan));
                    }
                    ordered.pop_front();
                    let boundary = async {
                        before_source(sources.len(), source_count).await?;
                        check_preparation_stop(stop, fence)?;
                        deferred.observe(&source.source_id, &extracted.extracted)
                    }
                    .await;
                    if let (Some(window), Err(error)) = (&window, &boundary) {
                        window.interrupted(Some(next), error);
                    }
                    boundary?;
                    let stop = stop.clone();
                    let owner = fence.clone();
                    let metrics = window.as_ref().map(|window| {
                        window.foreground(Some(IndexBuildPhase::Stage));
                        window.worker(next)
                    });
                    let written = tokio::task::spawn_blocking(move || {
                        let (receipt, chunks) = spool.append_source(
                            &source,
                            &extracted,
                            exact,
                            max_chars,
                            &stop,
                            &owner,
                            metrics.as_ref(),
                        )?;
                        let outcome = outcome(&source, extracted.extracted, receipt);
                        Ok::<_, KernelError>((spool, source, outcome, chunks))
                    })
                    .await
                    .map_err(spool_task)
                    .and_then(|result| result);
                    if let (Some(window), Err(error)) = (&window, &written) {
                        window.interrupted(Some(next), error);
                    }
                    let written = written?;
                    spool = written.0;
                    if let Some(window) = &mut window {
                        window.finish_source(next, &written.2.raw, written.3);
                    }
                    sources.push(written.1);
                    outcomes.push(written.2);
                    next += 1;
                }
                if let Some(window) = &window {
                    window.foreground(None);
                }
            }
        }
        check_preparation_stop(stop, fence)?;
        timer.phase(IndexBuildPhase::SpoolSync);
        let spool = tokio::task::spawn_blocking(move || spool.finish_writes())
            .await
            .map_err(spool_task)??;
        check_preparation_stop(stop, fence)?;
        deferred.finish(&self.tenant_id, &format!("collection:{collection_id}"));
        drop(stop_on_drop);
        Ok(SpooledBuild {
            summary: Box::new(PreparedBuild {
                info,
                sources,
                chunks: Vec::new(),
                outcomes,
                max_chars,
                exclusions: std::sync::Arc::unwrap_or_clone(exclusions),
                exact,
                tenant_id: self.tenant_id.clone(),
            }),
            spool,
            fence: fence.clone(),
            collection_id: collection_id.to_string(),
            stop: stop_parent.clone(),
        })
    }

    async fn extract_snapshot_source(
        &self,
        collection: (&str, &RetentionExclusions),
        source: &SnapshotSource,
        slot_bytes: usize,
        stop: &crate::Cancellation,
        fence: &JobFence,
        metrics: &mut dyn SourceReadMetrics,
    ) -> Result<munarium_extract::Located> {
        let bytes_len = usize::try_from(source.bytes_len)
            .ok()
            // The extractor owns a copy for its blocking task while the
            // original remains available for document-intelligence fallback.
            .filter(|&n| n <= slot_bytes / 4)
            .ok_or_else(|| {
                KernelError::Storage(format!(
                    "source exceeds direct-build input limit per slot: {}",
                    munarium_limits::Limit::BuildMemory.refusal(
                        (slot_bytes / 4) as u64,
                        u64::try_from(source.bytes_len).ok()
                    )
                ))
            })?;
        check_preparation_stop(stop, fence)?;
        let result = self
            .read_collection_extraction(
                collection,
                &source.prepared,
                Some(SpoolSourceBudget {
                    expected_len: bytes_len,
                    slot_bytes,
                }),
                Some(stop),
                metrics,
            )
            .await;
        check_preparation_stop(stop, fence)?;
        result
    }

    /// Open the attempt's chunks for the second sink after PostgreSQL commit.
    pub async fn read_spooled_chunks<'a>(
        &self,
        build: &'a SpooledBuild,
        collection_id: &str,
        fence: &JobFence,
    ) -> Result<SpooledChunks<'a>> {
        build.require_owner(&self.tenant_id, collection_id, fence)?;
        if !BuildJobs::new(self.pool().clone())
            .is_current(fence)
            .await?
        {
            return Err(fence.stale());
        }
        Ok(SpooledChunks {
            build,
            reader: build.spool.reader().await?,
        })
    }

    /// The short half: write the version row, every chunk row and the
    /// extraction records in ONE insert-only transaction.
    ///
    /// Idempotent by version id: an existing row means another builder (or a
    /// retry) already committed this identity, and the chunks it committed
    /// are this build's chunks by construction — the id is a hash of the
    /// inputs that produced them.
    pub async fn commit_prepared_index(
        &self,
        collection_id: &str,
        index_id: &str,
        manifest: &serde_json::Value,
        watermark_seq: u64,
        build: &PreparedBuild,
    ) -> Result<bool> {
        self.commit_prepared_index_fenced(
            collection_id,
            index_id,
            manifest,
            watermark_seq,
            build,
            None,
        )
        .await
    }

    /// [`commit_prepared_index`](Self::commit_prepared_index) for a queued
    /// build, fenced by its job claim (ClearView R4).
    ///
    /// With `Some(fence)`, the commit transaction first locks the job row and
    /// rechecks the claim, so the version commit serializes with every
    /// retirement of that generation: a superseded claim commits nothing and
    /// gets the fence's stale error. The version row and its tenant, job and
    /// generation attribution are committed together. The job row stays locked
    /// until the insert-only transaction commits, which delays a concurrent
    /// lease renewal or cancel by that long; reclaim and cleanup skip the
    /// locked row. `None` is exactly the unfenced commit.
    pub async fn commit_prepared_index_fenced(
        &self,
        collection_id: &str,
        index_id: &str,
        manifest: &serde_json::Value,
        watermark_seq: u64,
        build: &PreparedBuild,
        fence: Option<&JobFence>,
    ) -> Result<bool> {
        self.commit_prepared_index_measured(
            collection_id,
            index_id,
            manifest,
            watermark_seq,
            build,
            fence,
            &mut IndexBuildTimer::default(),
        )
        .await
    }

    /// Commit the spooled attempt as an inactive version. All logical writes,
    /// including the frequency rows, share the locked claim transaction.
    pub async fn commit_spooled_index(
        &self,
        collection_id: &str,
        index_id: &str,
        manifest: &serde_json::Value,
        watermark_seq: u64,
        build: &SpooledBuild,
        fence: &JobFence,
    ) -> Result<bool> {
        self.commit_spooled_index_measured(
            collection_id,
            index_id,
            manifest,
            watermark_seq,
            build,
            fence,
            &mut IndexBuildTimer::default(),
        )
        .await
    }

    /// Commit the ordered spool within a coordinating build observation.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit_spooled_index_measured(
        &self,
        collection_id: &str,
        index_id: &str,
        manifest: &serde_json::Value,
        watermark_seq: u64,
        build: &SpooledBuild,
        fence: &JobFence,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<bool> {
        build.require_owner(&self.tenant_id, collection_id, fence)?;
        self.commit_direct(
            collection_id,
            index_id,
            manifest,
            watermark_seq,
            &build.summary,
            Some(fence),
            Some(build),
            timer,
        )
        .await
    }

    /// Commit memory-prepared chunks within a coordinating build observation.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit_prepared_index_measured(
        &self,
        collection_id: &str,
        index_id: &str,
        manifest: &serde_json::Value,
        watermark_seq: u64,
        build: &PreparedBuild,
        fence: Option<&JobFence>,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<bool> {
        self.commit_direct(
            collection_id,
            index_id,
            manifest,
            watermark_seq,
            build,
            fence,
            None,
            timer,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_direct(
        &self,
        collection_id: &str,
        index_id: &str,
        manifest: &serde_json::Value,
        watermark_seq: u64,
        build: &PreparedBuild,
        fence: Option<&JobFence>,
        spooled: Option<&SpooledBuild>,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<bool> {
        timer.phase(IndexBuildPhase::Write);
        if build.tenant_id != self.tenant_id
            || build.info.id != collection_id
            || build.exact != self.exact_max_chars.is_some()
            || (build.exact && self.exact_max_chars != Some(build.max_chars))
        {
            return Err(KernelError::InvalidInput(
                "prepared build does not match the target recipe or scope".into(),
            ));
        }
        if let Some(fence) = fence {
            fence.require_tenant(&self.tenant_id)?;
        }
        let watermark_seq = crate::pg_watermark(watermark_seq)?;
        // Validate before publishing any rows, including an otherwise replayed
        // build. A caller-supplied ordinal cannot wrap into a negative INTEGER.
        for chunk in &build.chunks {
            i32::try_from(chunk.ordinal).map_err(|_| {
                KernelError::Storage("chunk ordinal exceeds PostgreSQL INTEGER".into())
            })?;
        }
        let only_in_parts = match spooled {
            Some(spooled) => self.passages_only_in_parts(spooled).await?,
            None => None,
        };
        let mut tx = self.pool().begin().await.map_err(storage_err)?;
        munarium_store_pg::source_retention::build_checks_retention(&mut tx).await?;
        if let Some(running) = self.worker_defaults {
            munarium_store_pg::document_defaults::guard_build(&mut tx, running).await?;
        }
        if let Some(fence) = fence {
            if !lock_generation(&mut tx, fence).await? {
                // Dropping `tx` releases the lock; nothing was written.
                return Err(fence.stale());
            }
        }
        if let Some(spooled) = spooled {
            spooled.check_stop()?;
        }
        // The existence check IS the insert: `ON CONFLICT DO NOTHING` makes
        // two builders racing on one identity converge — the loser sees zero
        // rows and reports `false`, exactly as a retry after a completed
        // commit does — where a separate SELECT-then-INSERT turned the race
        // into a primary-key violation for a build that had in fact converged.
        let mut manifest = manifest.clone();
        let snapshot: Vec<_> = build
            .sources
            .iter()
            .map(|s| {
                crate::filter_sources::filter_source(
                    &s.source_id,
                    &s.filename,
                    &s.media_type,
                    &s.content_hash,
                    s.document_date.as_deref(),
                )
            })
            .collect();
        if !build.exclusions.is_empty() {
            manifest["retention_exclusions"] = serde_json::json!(build.exclusions);
        }
        if build.exact {
            manifest["chunker"] = serde_json::json!(crate::EXACT_CHUNKER_VERSION);
            manifest["max_chars"] = serde_json::json!(build.max_chars);
            manifest["location_coverage_sources"] = serde_json::json!(build.sources.len());
        }
        let inserted = sqlx::query(
            "INSERT INTO index_versions
                (tenant_id, id, shape_ref, collection_id, manifest, watermark_seq, active)
             VALUES ($1, $2, $3, $4, $5, $6, false)
             ON CONFLICT (tenant_id, id) DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .bind(&build.info.shape_ref)
        .bind(collection_id)
        .bind(&manifest)
        .bind(watermark_seq)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?
        .rows_affected();
        // The direct spec already includes path, media type and date. A
        // different snapshot under this same spec ID cannot be a replay.
        if !self
            .record_filter_sources(&mut tx, collection_id, index_id, &snapshot)
            .await?
        {
            return Err(KernelError::InvalidInput(
                "direct source metadata differs from the recorded spec".into(),
            ));
        }
        if inserted == 0 {
            self.complete_rows(&mut tx, collection_id, index_id).await?;
            self.assert_build_retention(&mut tx, collection_id, &build.exclusions)
                .await?;
            // A replay can have attached metadata to a pre-upgrade version.
            tx.commit().await.map_err(storage_err)?;
            timer.converged();
            return Ok(false);
        }
        if let Some(fence) = fence {
            sqlx::query(
                "INSERT INTO index_version_job_commits
                     (tenant_id, index_version_id, job_id, job_generation)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&self.tenant_id)
            .bind(index_id)
            .bind(&fence.job_id)
            .bind(fence.generation)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        }

        if let (Some(spooled), Some(passages)) = (spooled, &only_in_parts) {
            self.record_spooled_outcomes(&mut tx, index_id, spooled)
                .await?;
            self.keep_in_parts(&mut tx, collection_id, index_id, passages)
                .await?;
        } else {
            let unchanged = self
                .adopt_base(&mut tx, collection_id, index_id, &manifest)
                .await?;
            if let Some(spooled) = spooled {
                self.insert_spooled_rows(&mut tx, index_id, spooled, &unchanged)
                    .await?;
            } else {
                self.insert_prepared_rows(&mut tx, collection_id, index_id, build, &unchanged)
                    .await?;
            }
        }
        if fence.is_some() && only_in_parts.is_none() {
            // This must use the connection that holds the claim lock.
            self.record_lexeme_frequency_in(&mut tx, collection_id, index_id)
                .await?;
        }
        // The rows of the sources are held from here to the commit.
        let states: Vec<_> = build
            .sources
            .iter()
            .zip(&build.outcomes)
            .map(|(source, outcome)| {
                self.note_extraction(&source.source_id, &source.content_hash, &outcome.raw)
            })
            .collect();
        // The committed chunks of a spool represent its frozen snapshot, so
        // none of its sources may have changed.
        if self.write_extraction_states(&mut tx, &states).await? != states.len()
            && spooled.is_some()
        {
            return Err(KernelError::Storage(
                "source changed before direct-build commit".into(),
            ));
        }
        // After the long work: a denial waits from here to the commit.
        self.assert_build_retention(&mut tx, collection_id, &build.exclusions)
            .await?;
        if let Some(spooled) = spooled {
            spooled.check_stop()?;
        }
        timer.phase(IndexBuildPhase::Commit);
        tx.commit().await.map_err(storage_err)?;
        timer.committed();
        timer.phase(IndexBuildPhase::Maintenance);
        if only_in_parts.is_some() {
            return Ok(true);
        }

        if fence.is_none() {
            self.record_lexeme_frequency(collection_id, index_id)
                .await?;
        }
        // Maintenance runs outside the publication transaction: VACUUM cannot
        // run in one. It changes planner statistics, never logical rows.
        let partition = partition_name(collection_id)?;
        sqlx::query(&format!("VACUUM (ANALYZE) {partition}"))
            .execute(self.pool())
            .await
            .map_err(storage_err)?;
        Ok(true)
    }

    async fn insert_prepared_rows(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection_id: &str,
        index_id: &str,
        build: &PreparedBuild,
        unchanged: &HashSet<String>,
    ) -> Result<()> {
        if build.outcomes.len() != build.sources.len() {
            return Err(KernelError::Storage(
                "prepared build omits source outcomes".into(),
            ));
        }
        let mut chunks_by_source = HashMap::<&str, Vec<&BuiltChunk>>::new();
        for chunk in &build.chunks {
            chunks_by_source
                .entry(&chunk.source_id)
                .or_default()
                .push(chunk);
        }
        for (source, outcome) in build.sources.iter().zip(&build.outcomes) {
            let chunks = chunks_by_source
                .remove(source.source_id.as_str())
                .unwrap_or_default();
            if source.source_id != outcome.source_id {
                return Err(KernelError::Storage(
                    "prepared extraction belongs to a different source".into(),
                ));
            }
            if let Some((pinned, receipt)) = &outcome.located_outcome {
                let mut audit = SpanAudit::default();
                for chunk in &chunks {
                    audit_prepared_chunk(&mut audit, pinned, chunk)?;
                }
                if pinned != source || !receipt.matches(&audit) {
                    return Err(KernelError::Storage(
                        "prepared chunks differ from their source outcome".into(),
                    ));
                }
                self.record_source_outcome(
                    tx,
                    index_id,
                    &source.source_id,
                    &source.content_hash,
                    &source.filename,
                    receipt,
                )
                .await?;
            }
            if unchanged.contains(&source.source_id) {
                continue;
            }
            self.record_chunk_provenance(
                tx,
                index_id,
                &source.source_id,
                &source.filename,
                chunks
                    .into_iter()
                    .map(|chunk| chunk.metadata.clone())
                    .collect(),
            )
            .await?;
        }
        if !chunks_by_source.is_empty() {
            return Err(KernelError::Storage(
                "prepared chunks include an unknown source".into(),
            ));
        }

        let mut batch = ChunkBatch::default();
        for c in &build.chunks {
            if unchanged.contains(&c.source_id) {
                continue;
            }
            batch.push(
                c.chunk_id.clone(),
                &c.source_id,
                &c.source_content_hash,
                i32::try_from(c.ordinal).map_err(|_| {
                    KernelError::Storage("chunk ordinal exceeds PostgreSQL INTEGER".into())
                })?,
                &c.text,
                Vector::from(c.embedding.clone()),
            );
            if batch.len() >= CHUNK_INSERT_BATCH {
                batch
                    .flush(tx, &self.tenant_id, collection_id, index_id)
                    .await?;
            }
        }
        batch
            .flush(tx, &self.tenant_id, collection_id, index_id)
            .await
    }

    /// What to record of a build that keeps its passages only in the parts of
    /// the index, or `None` if they go to PostgreSQL.
    async fn passages_only_in_parts(&self, build: &SpooledBuild) -> Result<Option<OnlyInParts>> {
        let limits = &build.spool.limits;
        // A seal with a byte budget makes one artifact of any size.
        let Some(_) = self
            .passages_in_parts_from
            .filter(|from| build.spool.passages >= *from && limits.seal_bytes == 0)
        else {
            return Ok(None);
        };
        let mut audits = build.audits();
        let mut found = OnlyInParts::default();
        let (mut numbered, mut numbered_bytes) = (Vec::new(), 0);
        let mut reader = build.spool.reader().await?;
        while let Some((c, _)) = reader.next_chunk().await? {
            build.check_stop()?;
            audits.add(&c)?;
            i32::try_from(c.ordinal).map_err(|_| {
                KernelError::Storage("chunk ordinal exceeds PostgreSQL INTEGER".into())
            })?;
            let passage = WholePassage {
                chunk_id: &c.chunk_id,
                ordinal: c.ordinal,
                text_sha256: Sha256::digest(c.text.as_bytes()).into(),
                source_hash: &c.source_content_hash,
                source_path: &c.source_path,
                metadata: &c.metadata,
                embedding: Some(&c.embedding),
            }
            .sha256();
            found.documents.entry(c.source_id).or_default().add(passage);
            if may_hold_number_form(&c.text) {
                if numbered.len() >= CHUNK_INSERT_BATCH
                    || numbered_bytes + c.text.len() > limits.slot_bytes()
                {
                    self.find_number_forms(&numbered, &mut found.number_forms)
                        .await?;
                    numbered.clear();
                    numbered_bytes = 0;
                }
                numbered_bytes += c.text.len();
                numbered.push(c.text);
            }
        }
        audits.finish()?;
        self.find_number_forms(&numbered, &mut found.number_forms)
            .await?;
        Ok(Some(found))
    }

    /// What the build found in each document. The document must still be the
    /// one that was read.
    async fn record_spooled_outcomes(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        index_id: &str,
        build: &SpooledBuild,
    ) -> Result<()> {
        for (source, outcome) in build.summary.sources.iter().zip(&build.summary.outcomes) {
            build.check_stop()?;
            if let Some((_, receipt)) = &outcome.located_outcome {
                self.record_source_outcome(
                    tx,
                    index_id,
                    &source.source_id,
                    &source.content_hash,
                    &source.filename,
                    receipt,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn insert_spooled_rows(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        index_id: &str,
        build: &SpooledBuild,
        unchanged: &HashSet<String>,
    ) -> Result<()> {
        self.record_spooled_outcomes(tx, index_id, build).await?;
        let mut audits = build.audits();
        let mut reader = build.spool.reader().await?;
        let mut batch = ChunkBatch::default();
        let mut provenance = Vec::new();
        let mut batch_bytes = 0;
        while let Some((c, bytes)) = reader.next_chunk().await? {
            build.check_stop()?;
            audits.add(&c)?;
            if unchanged.contains(&c.source_id) {
                continue;
            }
            if batch_bytes + bytes > build.spool.limits.slot_bytes()
                || batch.len() >= CHUNK_INSERT_BATCH
            {
                self.flush_spooled_batch(
                    tx,
                    &build.collection_id,
                    index_id,
                    &mut batch,
                    &mut provenance,
                )
                .await?;
                batch_bytes = 0;
            }
            let ordinal = i32::try_from(c.ordinal).map_err(|_| {
                KernelError::Storage("chunk ordinal exceeds PostgreSQL INTEGER".into())
            })?;
            provenance.push(serde_json::json!({
                "chunk_id": c.chunk_id,
                "source_path": c.source_path,
                "metadata": c.metadata,
            }));
            batch.push(
                c.chunk_id,
                &c.source_id,
                &c.source_content_hash,
                ordinal,
                &c.text,
                Vector::from(c.embedding),
            );
            batch_bytes += bytes;
        }
        audits.finish()?;
        self.flush_spooled_batch(
            tx,
            &build.collection_id,
            index_id,
            &mut batch,
            &mut provenance,
        )
        .await
    }

    async fn flush_spooled_batch(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection_id: &str,
        index_id: &str,
        chunks: &mut ChunkBatch,
        provenance: &mut Vec<serde_json::Value>,
    ) -> Result<()> {
        if provenance.is_empty() {
            return Ok(());
        }
        chunks
            .flush(tx, &self.tenant_id, collection_id, index_id)
            .await?;
        sqlx::query(
            "INSERT INTO chunk_provenance (tenant_id, index_version_id, chunk_id, source_path, metadata)
             SELECT $1, $2, r.chunk_id, r.source_path, r.metadata
               FROM jsonb_to_recordset($3) AS r(chunk_id text, source_path text, metadata jsonb)
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.tenant_id).bind(index_id).bind(serde_json::Value::Array(std::mem::take(provenance)))
        .execute(&mut **tx).await.map_err(storage_err)?;
        Ok(())
    }

    /// Compare-and-swap activation (§7.3 logical activation, steps 2–6): flip
    /// the active pointer to `index_id` only if the CURRENT active version is
    /// still `expected_active` (`None` = "no version was active").
    ///
    /// A failed comparison is the superseded-build outcome: `Ok(false)`, the
    /// pointer untouched, the built version still valid — the caller reports
    /// it rather than deleting anything.
    pub async fn activate_collection_index_cas(
        &self,
        collection_id: &str,
        index_id: &str,
        expected_active: Option<&str>,
    ) -> Result<bool> {
        let mut tx = self.pool().begin().await.map_err(storage_err)?;
        let activated = self
            .activate_collection_index_cas_in(&mut tx, collection_id, index_id, expected_active)
            .await?;
        tx.commit().await.map_err(storage_err)?;
        Ok(activated)
    }

    /// Preserve the action checks and locks when consuming a console approval.
    pub async fn activate_collection_index_cas_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        collection_id: &str,
        index_id: &str,
        expected_active: Option<&str>,
    ) -> Result<bool> {
        // Serialize activations per collection with an advisory lock. The
        // `FOR UPDATE` below locks the CURRENT active row, which is enough
        // when one exists — but when nothing is active it locks nothing, and
        // two concurrent CAS calls with `expected_active = None` would both
        // compare equal, both proceed, and both report `Ok(true)` while only
        // the last writer's version stayed active.
        self.lock_collection_activation(tx, collection_id).await?;
        // Lock the collection's version rows so a concurrent activation
        // serializes against this comparison rather than racing it.
        let current: Option<String> = sqlx::query_scalar(
            "SELECT id FROM index_versions
              WHERE tenant_id = $1 AND collection_id = $2 AND active
              FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(collection_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        if current.as_deref() != expected_active {
            return Ok(false);
        }
        self.prepare_collection_activation(tx, collection_id, index_id)
            .await?;

        sqlx::query(
            "UPDATE index_versions SET active = false, deactivated_at = now()
              WHERE tenant_id = $1 AND collection_id = $2 AND active",
        )
        .bind(&self.tenant_id)
        .bind(collection_id)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        let updated = sqlx::query(
            "UPDATE index_versions
                SET active = true, activated_at = COALESCE(activated_at, now()),
                    deactivated_at = NULL
              WHERE tenant_id = $1 AND id = $2 AND collection_id = $3",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .bind(collection_id)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        if updated.rows_affected() == 0 {
            return Err(KernelError::NotFound {
                kind: "index version",
                id: index_id.to_string(),
            });
        }
        Ok(true)
    }

    /// The current active version of a collection, if any — what a direct
    /// build records as `expected_active_version` before it starts.
    pub async fn current_active_collection_index(
        &self,
        collection_id: &str,
    ) -> Result<Option<String>> {
        sqlx::query_scalar(
            "SELECT id FROM index_versions
              WHERE tenant_id = $1 AND collection_id = $2 AND active",
        )
        .bind(&self.tenant_id)
        .bind(collection_id)
        .fetch_optional(self.pool())
        .await
        .map_err(storage_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk_text;

    #[test]
    fn volume_filling_after_admission_still_reports_a_storage_error() {
        struct FullAfterHeader(bool);
        impl Write for FullAfterHeader {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                self.0 = true;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut disk = FullAfterHeader(false);
        assert!(matches!(
            write_frame(&mut disk, 1, &[0; 32], b"x"),
            Err(KernelError::Storage(_))
        ));
        assert!(disk.0);
    }

    #[test]
    fn direct_spool_limits_accept_only_the_documented_boundaries() {
        const MAX_PREPARATION_BYTES: usize = 1024 * 1024 * 1024;
        assert_eq!(
            DirectSpoolLimits::new(1, 4096, 1).unwrap().slot_bytes(),
            4096
        );
        assert_eq!(
            DirectSpoolLimits::new(32, 32 * 4096, 1)
                .unwrap()
                .slot_bytes(),
            4096
        );
        assert!(DirectSpoolLimits::new(32, MAX_PREPARATION_BYTES, u64::MAX).is_ok());
        for (sources, preparation, spool) in [
            (0, 4096, 1),
            (33, MAX_PREPARATION_BYTES, 1),
            (32, 32 * 4096 - 1, 1),
            (1, MAX_PREPARATION_BYTES + 1, 1),
            (1, 4096, 0),
        ] {
            assert!(matches!(
                DirectSpoolLimits::new(sources, preparation, spool),
                Err(KernelError::InvalidInput(_))
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn spool_root_refuses_mode_0755_without_creating_a_lock() {
        use std::os::unix::fs::PermissionsExt;

        let staging = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!(
                "direct-spool-mode-{}",
                uuid::Uuid::new_v4().simple()
            ));
        let root = staging.join(SPOOL_DIR);
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let result = spool_root_lock(&staging);
        let refused = matches!(&result, Err(KernelError::Storage(message)) if message.contains("permits group or other access"));
        drop(result);
        let lock = root.join("reclaim.lock");
        let created_lock = lock.exists();
        if created_lock {
            fs::remove_file(lock).unwrap();
        }
        fs::remove_dir(root).unwrap();
        fs::remove_dir(staging).unwrap();
        assert!(refused);
        assert!(!created_lock);
    }

    #[test]
    fn chunk_sink_matches_the_legacy_chunker_at_unicode_and_packing_boundaries() {
        for text in [
            "",
            " \n\n\t",
            "échorécho\n\n🐈\n\n abc \n\ndefghijklmnop",
            "a\n\nb\n\nc",
            "a\r\n\r\nb",
        ] {
            for max_chars in 0..=text.len().saturating_add(2) {
                let mut chunks = Vec::new();
                visit_chunks(text, max_chars, |chunk| {
                    chunks.push(chunk);
                    Ok(())
                })
                .unwrap();
                assert_eq!(
                    chunks,
                    chunk_text(text, max_chars),
                    "chunk limit {max_chars}"
                );
            }
        }
    }
}
