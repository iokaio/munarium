// SPDX-License-Identifier: Apache-2.0
//! Aggregate observations of index builds. The observer receives no identifiers.

use std::time::{Duration, Instant};

use munarium_core::KernelError;
use munarium_extract::{Extracted, ExtractionStatus, FailureClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexBuildKind {
    Collection,
    Shape,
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
}

impl IndexBuildPhase {
    pub const ALL: [Self; 8] = [
        Self::Plan,
        Self::Fetch,
        Self::Extract,
        Self::Prepare,
        Self::Write,
        Self::Commit,
        Self::Maintenance,
        Self::Finish,
    ];
}

/// Every intended source belongs to exactly one of these outcome counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceOutcomes {
    pub intended: u64,
    pub indexed: u64,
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
        IndexBuildPhase::ALL.into_iter().zip(self.phases)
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
pub(crate) struct IndexBuildTimer<'a>(Option<Observation<'a>>);

struct Observation<'a> {
    observer: &'a dyn IndexBuildObserver,
    kind: IndexBuildKind,
    started: Instant,
    phase_started: Instant,
    phase: IndexBuildPhase,
    phases: [Duration; IndexBuildPhase::ALL.len()],
    sources: SourceOutcomes,
    source_open: bool,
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
                source_open: false,
                source_bytes: 0,
                chunks: 0,
                committed: false,
                outcome: IndexBuildOutcome::Cancelled,
            }
        }))
    }

    pub(crate) fn phase(&mut self, phase: IndexBuildPhase) {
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
            m.sources.reused = m.sources.intended;
        }
    }

    pub(crate) fn begin_source(&mut self) {
        self.phase(IndexBuildPhase::Fetch);
        if let Some(m) = &mut self.0 {
            m.source_open = true;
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
            m.source_open = false;
            m.chunks += chunks as u64;
            match (extracted.failure, extracted.status, chunks) {
                (Some(FailureClass::Deferred), _, _) => m.sources.deferred += 1,
                (Some(FailureClass::Cancelled), _, _) => m.sources.cancelled += 1,
                (Some(_), _, _) | (_, ExtractionStatus::Failed, _) => m.sources.failed += 1,
                (_, _, 0) => m.sources.empty += 1,
                _ => m.sources.uncommitted += 1,
            }
        }
    }

    pub(crate) fn committed(&mut self) {
        if let Some(m) = &mut self.0 {
            m.committed = true;
            m.sources.indexed = std::mem::take(&mut m.sources.uncommitted);
        }
    }

    pub(crate) fn finish<T>(&mut self, result: &munarium_core::Result<T>) {
        if let Some(m) = &mut self.0 {
            use IndexBuildOutcome::*;
            m.outcome = match result {
                Err(KernelError::ExtractionDeferred(_)) => Deferred,
                Err(_) => Failed,
                Ok(_) if m.sources.reused > 0 => AlreadyBuilt,
                Ok(_) if m.sources.cancelled > 0 => Cancelled,
                Ok(_) if m.sources.deferred > 0 => Deferred,
                Ok(_) if m.sources.intended > 0 && m.sources.indexed == m.sources.intended => {
                    Completed
                }
                Ok(_) => Partial,
            };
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
        if m.source_open {
            match m.outcome {
                IndexBuildOutcome::Cancelled => sources.cancelled += 1,
                IndexBuildOutcome::Deferred => sources.deferred += 1,
                _ => sources.failed += 1,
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
