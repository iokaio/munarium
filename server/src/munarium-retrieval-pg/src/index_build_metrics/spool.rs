// SPDX-License-Identifier: Apache-2.0
//! Exclusive wall-time attribution for an ordered window of parallel reads.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use munarium_core::{KernelError, Result};
use munarium_extract::{Extracted, ExtractionStatus, FailureClass, Located};

use super::{IndexBuildPhase, IndexBuildTimer, Observation, SourceReadMetrics};
use IndexBuildPhase::{Cache, Extract, Fetch, Verify};

/// The coordinator owns the window. Workers can keep running briefly after
/// it closes, but cannot change the snapshot emitted by the coordinator.
pub(crate) struct SpoolWindow<'a, 'observer> {
    observation: &'a mut Observation<'observer>,
    work: Work,
    stop: &'a crate::Cancellation,
}

type Work = Arc<Mutex<Option<Window>>>;

fn lock(work: &Work) -> MutexGuard<'_, Option<Window>> {
    work.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Window {
    slots: Vec<Slot>,
    phase: IndexBuildPhase,
    foreground: Option<IndexBuildPhase>,
    since: Instant,
    elapsed: [Duration; IndexBuildPhase::ALL.len()],
    bytes: u64,
    cancelled: bool,
}

#[derive(Clone, Default)]
struct Slot {
    active: Option<IndexBuildPhase>,
    open: bool,
    cached: bool,
    interruption: Option<Interruption>,
}

#[derive(Clone, Copy)]
enum Interruption {
    Failed,
    Deferred,
    Cancelled,
}

impl From<&KernelError> for Interruption {
    fn from(error: &KernelError) -> Self {
        match error {
            KernelError::ExtractionDeferred(_) => Self::Deferred,
            KernelError::Storage(message)
                if message == munarium_store_pg::jobs::STALE_GENERATION_MESSAGE =>
            {
                Self::Cancelled
            }
            _ => Self::Failed,
        }
    }
}

impl<'a> IndexBuildTimer<'a> {
    pub(crate) fn spool_window<'window>(
        &'window mut self,
        slots: usize,
        stop: &'window crate::Cancellation,
    ) -> Option<SpoolWindow<'window, 'a>> {
        let m = self.0.as_mut()?;
        let now = Instant::now();
        m.phases[m.phase as usize] += now.duration_since(m.phase_started);
        Some(SpoolWindow {
            observation: m,
            stop,
            work: Arc::new(Mutex::new(Some(Window {
                slots: vec![Slot::default(); slots],
                phase: Fetch,
                foreground: None,
                since: now,
                elapsed: Default::default(),
                bytes: 0,
                cancelled: false,
            }))),
        })
    }
}

impl Window {
    fn update_phase(&mut self) {
        // During a join, attribute the wait to the earliest active source in
        // snapshot order. A ready result or unscheduled worker leaves fetch
        // as the fallback. Foreground work owns the clock while staging.
        let phase = self
            .foreground
            .or_else(|| self.slots.iter().find_map(|slot| slot.active))
            .unwrap_or(Fetch);
        if self.phase != phase {
            let now = Instant::now();
            self.elapsed[self.phase as usize] += now.duration_since(self.since);
            self.since = now;
            self.phase = phase;
        }
    }
}

impl SpoolWindow<'_, '_> {
    pub(crate) fn worker(&self, position: usize) -> SpoolWorker {
        SpoolWorker {
            work: Arc::clone(&self.work),
            position,
        }
    }

    /// The worker has prepared and staged this source in snapshot order.
    pub(crate) fn finish_source(&mut self, position: usize, extracted: &Extracted, chunks: usize) {
        let mut work = lock(&self.work);
        if let Some(window) = work.as_mut() {
            let slot = &mut window.slots[position];
            self.observation.open_sources += 1;
            self.observation
                .record_source(extracted, chunks, slot.cached);
            slot.open = false;
        }
    }

    pub(crate) fn interrupted(&self, position: Option<usize>, error: &KernelError) {
        if let Some(work) = lock(&self.work).as_mut() {
            let interruption = Interruption::from(error);
            work.cancelled |= matches!(interruption, Interruption::Cancelled);
            if let Some(position) = position {
                work.slots[position].interruption = Some(interruption);
            }
        }
    }

    pub(crate) fn foreground(&self, phase: Option<IndexBuildPhase>) {
        foreground(&self.work, phase);
    }
}

impl Drop for SpoolWindow<'_, '_> {
    fn drop(&mut self) {
        let Some(mut work) = lock(&self.work).take() else {
            return;
        };
        let now = Instant::now();
        work.elapsed[work.phase as usize] += now.duration_since(work.since);
        let m = &mut self.observation;
        for (total, elapsed) in m.phases.iter_mut().zip(work.elapsed) {
            *total += elapsed;
        }
        m.phase_started = now;
        m.phase = work.phase;
        m.source_bytes += work.bytes;
        let fallback = if work.cancelled || self.stop.is_cancelled() {
            Interruption::Cancelled
        } else {
            Interruption::Failed
        };
        for slot in work.slots.into_iter().filter(|slot| slot.open) {
            match slot.interruption.unwrap_or(fallback) {
                Interruption::Failed => m.sources.failed += 1,
                Interruption::Deferred => m.sources.deferred += 1,
                Interruption::Cancelled => m.sources.cancelled += 1,
            }
        }
    }
}

pub(crate) struct SpoolWorker {
    work: Work,
    position: usize,
}

impl SpoolWorker {
    pub(crate) fn begin(&self) {
        if let Some(work) = lock(&self.work).as_mut() {
            work.slots[self.position].open = true;
            work.slots[self.position].active = Some(Fetch);
            work.update_phase();
        }
    }

    pub(crate) fn ready(&self, result: &Result<Located>) {
        if let Some(work) = lock(&self.work).as_mut() {
            let slot = &mut work.slots[self.position];
            slot.active = None;
            slot.interruption = match result {
                Err(error) => Some(error.into()),
                Ok(located) => match (located.extracted.failure, located.extracted.status) {
                    (Some(FailureClass::Deferred), _) => Some(Interruption::Deferred),
                    (Some(FailureClass::Cancelled), _) => Some(Interruption::Cancelled),
                    (Some(_), _) | (_, ExtractionStatus::Failed) => Some(Interruption::Failed),
                    _ => None,
                },
            };
            work.update_phase();
        }
    }

    pub(crate) fn foreground(&self, phase: IndexBuildPhase) {
        foreground(&self.work, Some(phase));
    }

    fn phase(&self, phase: Option<IndexBuildPhase>) {
        if let Some(work) = lock(&self.work).as_mut() {
            work.slots[self.position].active = phase;
            work.update_phase();
        }
    }
}

fn foreground(work: &Work, phase: Option<IndexBuildPhase>) {
    if let Some(work) = lock(work).as_mut() {
        work.foreground = phase;
        work.update_phase();
    }
}

impl SourceReadMetrics for SpoolWorker {
    fn cache_lookup(&mut self) {
        self.phase(Some(Cache));
    }

    fn fetch(&mut self) {
        self.phase(Some(Fetch));
    }

    fn fetched(&mut self, bytes: usize) {
        if let Some(work) = lock(&self.work).as_mut() {
            work.bytes += bytes as u64;
            work.slots[self.position].active = Some(Verify);
            work.update_phase();
        }
    }

    fn extract(&mut self) {
        self.phase(Some(Extract));
    }

    fn cache_hit(&mut self) {
        if let Some(work) = lock(&self.work).as_mut() {
            work.slots[self.position].cached = true;
        }
    }
}
