// SPDX-License-Identifier: Apache-2.0
//! Aggregate observations of index builds. The observer receives no identifiers.

use std::time::{Duration, Instant};

use munarium_core::KernelError;
use munarium_extract::{Extracted, ExtractionStatus, FailureClass};

mod spool;
pub(crate) use spool::SpoolWorker;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexBuildKind {
    Collection,
    Shape,
    Direct,
    DirectSpool,
    Semantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexBuildOutcome {
    Completed,
    AlreadyBuilt,
    Partial,
    Deferred,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexBuildPhase {
    Plan,
    Fetch,
    Extract,
    Prepare,
    Write,
    Commit,
    Maintenance,
    Finish,
    Cache,
    Verify,
    Stage,
    SpoolSync,
    Seal,
    Publish,
    Embed,
}

impl IndexBuildPhase {
    pub const ALL: [Self; 15] = [
        Self::Plan,
        Self::Fetch,
        Self::Extract,
        Self::Prepare,
        Self::Write,
        Self::Commit,
        Self::Maintenance,
        Self::Finish,
        Self::Cache,
        Self::Verify,
        Self::Stage,
        Self::SpoolSync,
        Self::Seal,
        Self::Publish,
        Self::Embed,
    ];

    fn applies_to(self, kind: IndexBuildKind) -> bool {
        use IndexBuildKind::*;
        match self {
            // A semantic build can keep its passages only in parts. It then
            // goes through the same phases as a direct one.
            Self::Cache | Self::Verify | Self::Stage | Self::Seal | Self::Publish => {
                matches!(kind, Direct | DirectSpool | Semantic)
            }
            Self::SpoolSync => matches!(kind, DirectSpool | Semantic),
            Self::Embed => kind == Semantic,
            _ => true,
        }
    }
}

/// Every intended source belongs to exactly one of these outcome counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceOutcomes {
    pub intended: u64,
    pub indexed: u64,
    pub cache_hit: u64,
    pub reused: u64,
    pub empty: u64,
    pub failed: u64,
    pub deferred: u64,
    pub cancelled: u64,
    pub uncommitted: u64,
    pub not_attempted: u64,
}

impl SourceOutcomes {
    fn accounted_for(&self) -> u64 {
        self.indexed
            + self.cache_hit
            + self.reused
            + self.empty
            + self.failed
            + self.deferred
            + self.cancelled
            + self.uncommitted
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexBuildMetrics {
    pub kind: IndexBuildKind,
    pub outcome: IndexBuildOutcome,
    pub sources: SourceOutcomes,
    /// Bytes read from the source store, including inputs that yielded no chunks.
    pub source_bytes: u64,
    /// Chunks produced in this build's committed transaction.
    pub committed_chunks: u64,
    pub phases: [Duration; IndexBuildPhase::ALL.len()],
    pub total: Duration,
}

impl IndexBuildMetrics {
    pub fn phase_durations(&self) -> impl Iterator<Item = (IndexBuildPhase, Duration)> + '_ {
        IndexBuildPhase::ALL
            .into_iter()
            .zip(self.phases)
            .filter(|(phase, _)| phase.applies_to(self.kind))
    }
}

pub trait IndexBuildObserver: Send + Sync {
    fn index_build_finished(&self, metrics: &IndexBuildMetrics);
    fn extraction_cache(&self, _reason: ExtractionCacheReason) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionCacheReason {
    Hit,
    MissAbsent,
    MissDescriptor,
    BlockedRetention,
    HashMismatch,
}

impl ExtractionCacheReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::MissAbsent => "miss_absent",
            Self::MissDescriptor => "miss_descriptor",
            Self::BlockedRetention => "blocked_retention",
            Self::HashMismatch => "hash_mismatch",
        }
    }
}

/// One clock read per phase change. Exclusive wall times account for the
/// whole call, including the last phase on an early return or future drop.
#[derive(Default)]
pub struct IndexBuildTimer<'a>(Option<Observation<'a>>);

struct Observation<'a> {
    observer: &'a dyn IndexBuildObserver,
    kind: IndexBuildKind,
    started: Instant,
    phase_started: Instant,
    phase: IndexBuildPhase,
    phases: [Duration; IndexBuildPhase::ALL.len()],
    sources: SourceOutcomes,
    open_sources: u64,
    source_cached: bool,
    pending_cached: u64,
    reused_build: bool,
    source_bytes: u64,
    chunks: u64,
    committed: bool,
    outcome: IndexBuildOutcome,
}

impl<'a> IndexBuildTimer<'a> {
    pub(crate) fn start(
        observer: Option<&'a dyn IndexBuildObserver>,
        kind: IndexBuildKind,
    ) -> Self {
        Self(observer.map(|observer| {
            let now = Instant::now();
            Observation {
                observer,
                kind,
                started: now,
                phase_started: now,
                phase: IndexBuildPhase::Plan,
                phases: Default::default(),
                sources: SourceOutcomes::default(),
                open_sources: 0,
                source_cached: false,
                pending_cached: 0,
                reused_build: false,
                source_bytes: 0,
                chunks: 0,
                committed: false,
                outcome: IndexBuildOutcome::Cancelled,
            }
        }))
    }

    pub fn phase(&mut self, phase: IndexBuildPhase) {
        if let Some(m) = &mut self.0 {
            if phase != m.phase {
                let now = Instant::now();
                m.phases[m.phase as usize] += now.duration_since(m.phase_started);
                m.phase_started = now;
                m.phase = phase;
            }
        }
    }

    pub(crate) fn intended_sources(&mut self, count: usize) {
        if let Some(m) = &mut self.0 {
            m.sources.intended = count as u64;
        }
    }

    pub(crate) fn reuse_sources(&mut self) {
        if let Some(m) = &mut self.0 {
            m.reused_build = true;
            m.sources.reused = m.sources.intended;
        }
    }

    /// A source whose passages the version reads from its base.
    pub(crate) fn keep_source(&mut self) {
        if let Some(m) = &mut self.0 {
            m.sources.reused += 1;
        }
    }

    pub(crate) fn begin_source(&mut self) {
        self.phase(IndexBuildPhase::Fetch);
        if let Some(m) = &mut self.0 {
            m.open_sources += 1;
            m.source_cached = false;
        }
    }

    pub(crate) fn source_fetched(&mut self, bytes: usize) {
        self.phase(IndexBuildPhase::Extract);
        if let Some(m) = &mut self.0 {
            m.source_bytes += bytes as u64;
        }
    }

    pub(crate) fn finish_source(&mut self, extracted: &Extracted, chunks: usize) {
        if let Some(m) = &mut self.0 {
            m.record_source(extracted, chunks, m.source_cached);
        }
    }

    pub(crate) fn converged(&mut self) {
        if let Some(m) = &mut self.0 {
            m.reused_build = true;
            m.sources.reused += std::mem::take(&mut m.sources.uncommitted);
            m.pending_cached = 0;
        }
    }

    pub fn partial(&mut self) {
        if let Some(m) = &mut self.0 {
            if m.outcome == IndexBuildOutcome::Completed {
                m.outcome = IndexBuildOutcome::Partial;
            }
        }
    }

    /// A successful return can still represent work deferred to another builder.
    pub fn deferred(&mut self) {
        if let Some(m) = &mut self.0 {
            m.outcome = IndexBuildOutcome::Deferred;
        }
    }

    pub(crate) fn committed(&mut self) {
        if let Some(m) = &mut self.0 {
            m.committed = true;
            m.sources.cache_hit = m.pending_cached;
            m.sources.indexed = std::mem::take(&mut m.sources.uncommitted) - m.pending_cached;
        }
    }

    pub fn finish<T>(&mut self, result: &munarium_core::Result<T>) {
        if let Some(m) = &mut self.0 {
            use IndexBuildOutcome::*;
            m.outcome = match result {
                Err(KernelError::ExtractionDeferred(_)) => Deferred,
                Err(KernelError::Storage(message))
                    if message == munarium_store_pg::jobs::STALE_GENERATION_MESSAGE =>
                {
                    Cancelled
                }
                Err(_) => Failed,
                Ok(_) if m.reused_build => AlreadyBuilt,
                Ok(_) if m.sources.cancelled > 0 => Cancelled,
                Ok(_) if m.sources.deferred > 0 => Deferred,
                Ok(_)
                    if m.sources.intended > 0
                        && m.sources.indexed + m.sources.cache_hit + m.sources.reused
                            == m.sources.intended =>
                {
                    Completed
                }
                Ok(_) => Partial,
            };
        }
    }
}

impl Observation<'_> {
    fn record_source(&mut self, extracted: &Extracted, chunks: usize, cached: bool) {
        self.open_sources -= 1;
        self.chunks += chunks as u64;
        match (extracted.failure, extracted.status, chunks) {
            (Some(FailureClass::Deferred), _, _) => self.sources.deferred += 1,
            (Some(FailureClass::Cancelled), _, _) => self.sources.cancelled += 1,
            (Some(_), _, _) | (_, ExtractionStatus::Failed, _) => self.sources.failed += 1,
            (_, _, 0) => self.sources.empty += 1,
            _ => {
                self.sources.uncommitted += 1;
                self.pending_cached += u64::from(cached);
            }
        }
    }
}

/// Source-read boundaries shared by serial builds and parallel spool workers.
pub(crate) trait SourceReadMetrics: Send {
    fn cache_lookup(&mut self);
    fn fetch(&mut self);
    fn fetched(&mut self, bytes: usize);
    fn extract(&mut self);
    fn cache_hit(&mut self);
}

pub(crate) struct NoopSourceReadMetrics;

impl SourceReadMetrics for NoopSourceReadMetrics {
    fn cache_lookup(&mut self) {}
    fn fetch(&mut self) {}
    fn fetched(&mut self, _bytes: usize) {}
    fn extract(&mut self) {}
    fn cache_hit(&mut self) {}
}

impl SourceReadMetrics for IndexBuildTimer<'_> {
    fn cache_lookup(&mut self) {
        if self
            .0
            .as_ref()
            .is_some_and(|m| IndexBuildPhase::Cache.applies_to(m.kind))
        {
            self.phase(IndexBuildPhase::Cache);
        }
    }

    fn fetch(&mut self) {
        self.phase(IndexBuildPhase::Fetch);
    }

    fn fetched(&mut self, bytes: usize) {
        if self
            .0
            .as_ref()
            .is_some_and(|m| IndexBuildPhase::Verify.applies_to(m.kind))
        {
            self.phase(IndexBuildPhase::Verify);
            if let Some(m) = &mut self.0 {
                m.source_bytes += bytes as u64;
            }
        } else {
            self.source_fetched(bytes);
        }
    }

    fn extract(&mut self) {
        self.phase(IndexBuildPhase::Extract);
    }

    fn cache_hit(&mut self) {
        if let Some(m) = &mut self.0 {
            m.source_cached = IndexBuildPhase::Cache.applies_to(m.kind);
        }
    }
}

impl Drop for IndexBuildTimer<'_> {
    fn drop(&mut self) {
        let Some(m) = self.0.take() else { return };
        let now = Instant::now();
        let mut phases = m.phases;
        phases[m.phase as usize] += now.duration_since(m.phase_started);
        let mut sources = m.sources;
        if m.open_sources > 0 {
            match m.outcome {
                IndexBuildOutcome::Cancelled => sources.cancelled += m.open_sources,
                IndexBuildOutcome::Deferred => sources.deferred += m.open_sources,
                _ => sources.failed += m.open_sources,
            }
        }
        let accounted = sources.accounted_for();
        debug_assert!(accounted <= sources.intended);
        sources.not_attempted = sources.intended.saturating_sub(accounted);
        m.observer.index_build_finished(&IndexBuildMetrics {
            kind: m.kind,
            outcome: m.outcome,
            sources,
            source_bytes: m.source_bytes,
            committed_chunks: if m.committed { m.chunks } else { 0 },
            phases,
            total: now.duration_since(m.started),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_build_metrics_debug_carries_no_identifiers() {
        let report = IndexBuildMetrics {
            kind: IndexBuildKind::Shape,
            outcome: IndexBuildOutcome::Completed,
            sources: SourceOutcomes {
                intended: 1,
                indexed: 1,
                ..Default::default()
            },
            source_bytes: 128,
            committed_chunks: 2,
            phases: [Duration::ZERO; IndexBuildPhase::ALL.len()],
            total: Duration::ZERO,
        };
        let debug = format!("{report:?}").to_ascii_lowercase();
        for forbidden in [
            "tenant",
            "collection",
            "version",
            "path",
            "text",
            "source_id",
            "artifact",
        ] {
            assert!(
                !debug.contains(forbidden),
                "identifier field {forbidden} in {debug}"
            );
        }
    }
}
