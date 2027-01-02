// SPDX-License-Identifier: Apache-2.0
//! L1 hydration and eviction.
//!
//! Brings an artifact from L2 to a local directory, verifying as it goes, and
//! reclaims space when the cache grows past its high watermark.
//!
//! ## Everything keys on the full [`ArtifactCacheKey`]
//!
//! Single-flight, residency, leases, eviction and quarantine all key on
//! `{isolation_domain, logical_version_id, artifact_id}` — never on the
//! artifact id alone. Identical content in two tenants legitimately produces
//! one content hash, so coalescing on it would let one tenant's request warm,
//! evict, or quarantine another's cache entry, and would let a caller reach
//! another domain's bytes by presenting a hash it happened to know.
//!
//! ## The publication order is the safety property
//!
//! Download into the key's `.partial` directory (one per key; single-flight
//! guarantees one hydration per key at a time), verify every component
//! against the manifest, fsync each file, then atomically rename to the
//! sealed leaf and write `COMPLETE` last. A reader therefore never observes a
//! half-written artifact at a sealed path, and a crash leaves a `.partial`
//! directory that startup reconciliation removes rather than a
//! plausible-looking broken artifact.
//!
//! ## Artifacts that an earlier process left
//!
//! [`L1Cache::reconcile_startup`] takes the directory for this process alone
//! and counts the sealed artifacts that it finds. Nobody gets one of them
//! before [`L1Cache::hydrate`] has compared all its bytes with the manifest,
//! and the manifest with the artifact id. One that differs is removed and
//! fetched again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::model::ArtifactManifest;
use crate::store::ArtifactStore;
use crate::verify::{
    validate_manifest, verify_component, verify_component_file, verify_manifest_bytes, Limits,
    ReaderCapabilities,
};
use crate::{ArtifactCacheKey, Error};

/// Written last, after everything else is durable.
pub const COMPLETE_MARKER: &str = "COMPLETE";
const PARTIAL_SUFFIX: &str = ".partial";
/// Held for the life of the process that uses the directory. The name cannot
/// be an isolation domain.
const OWNER_LOCK: &str = ".owner.lock";

/// Why an artifact is resident, which decides whether it may be evicted.
///
/// These are separately budgeted on purpose (§9.1): staged prewarm must never
/// be able to starve the serving-required set, and neither may evict an
/// artifact an open request is reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Residency {
    /// A cache miss brought it in. First to be evicted.
    Opportunistic,
    /// A `staged` binding being prewarmed. Evictable before required, never
    /// before an open request.
    StagedPrewarm,
    /// In the scope's serving-required set. Evicting it would withdraw the
    /// replica's readiness.
    ServingRequired,
    /// An open request or a session pin is reading it right now.
    Pinned,
}

/// What the cache holds for one key.
#[derive(Debug, Clone)]
pub struct ResidentArtifact {
    pub key: ArtifactCacheKey,
    pub path: PathBuf,
    pub bytes: u64,
    pub residency: Residency,
    pub last_access: SystemTime,
}

impl ResidentArtifact {
    fn unused_for(&self, quiet: Duration) -> bool {
        self.residency == Residency::Opportunistic
            && self.last_access.elapsed().unwrap_or_default() >= quiet
    }
}

/// High and low watermarks, not "delete one file when full".
///
/// Evicting exactly enough to fit the next arrival guarantees the next arrival
/// evicts again; going down to a low watermark amortizes the work and stops the
/// cache spending its life at the boundary.
#[derive(Debug, Clone, Copy)]
pub struct CacheBudget {
    pub high_watermark_bytes: u64,
    pub low_watermark_bytes: u64,
}

impl CacheBudget {
    pub fn new(high: u64, low: u64) -> Result<Self, Error> {
        if low >= high {
            return Err(Error::Invalid(format!(
                "low watermark {low} must be below high watermark {high}; equal or inverted \
                 watermarks make eviction either continuous or impossible"
            )));
        }
        Ok(Self {
            high_watermark_bytes: high,
            low_watermark_bytes: low,
        })
    }
}

/// The local artifact cache.
pub struct L1Cache {
    /// `None`: this process keeps no artifacts.
    root: Option<PathBuf>,
    budget: CacheBudget,
    state: Mutex<CacheState>,
    /// Signalled whenever a hydration finishes, so waiters wake instead of
    /// polling. Paired with `CacheState::in_flight`.
    finished: Condvar,
    /// The lock on the directory, from `reconcile_startup` on.
    owner: OnceLock<std::fs::File>,
}

/// What became of the artifacts that an earlier process left.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskReuse {
    /// Not checked yet, because nobody asked for them.
    pub waiting: usize,
    /// Checked and in use again without a download.
    pub reused: usize,
    /// Different from their manifest or not readable, so removed.
    pub rejected: usize,
}

/// An artifact of an earlier process that nobody has checked yet.
struct Unchecked {
    bytes: u64,
    sealed_at: SystemTime,
}

#[derive(Default)]
struct CacheState {
    resident: HashMap<ArtifactCacheKey, ResidentArtifact>,
    /// Counted in `resident_bytes` and evicted before everything else.
    unchecked: HashMap<ArtifactCacheKey, Unchecked>,
    reuse: DiskReuse,
    /// When an unchecked artifact was last found or asked for.
    last_reuse: Option<Instant>,
    // Preserve exact subtraction even if the exported u64 sum saturates.
    resident_bytes: u128,
    /// Keys whose bytes were found corrupt. Quarantine is per KEY, so one
    /// tenant's corrupt copy never suppresses another tenant's identical
    /// content, and never reveals that the other tenant holds it.
    quarantined: HashSet<ArtifactCacheKey>,
    /// Keys currently being hydrated, so concurrent misses inside ONE
    /// authorized domain share the work instead of racing.
    in_flight: HashSet<ArtifactCacheKey>,
}

impl CacheState {
    fn insert(&mut self, key: ArtifactCacheKey, artifact: ResidentArtifact) {
        let bytes = u128::from(artifact.bytes);
        if let Some(old) = self.resident.insert(key, artifact) {
            self.resident_bytes -= u128::from(old.bytes);
        }
        self.resident_bytes += bytes;
    }

    fn use_resident(
        &mut self,
        key: &ArtifactCacheKey,
        residency: Residency,
    ) -> Option<ResidentArtifact> {
        let existing = self.resident.get_mut(key)?;
        existing.residency = existing.residency.max(residency);
        existing.last_access = SystemTime::now();
        Some(existing.clone())
    }

    fn remove_unchecked(&mut self, key: &ArtifactCacheKey) {
        if let Some(old) = self.unchecked.remove(key) {
            self.resident_bytes -= u128::from(old.bytes);
        }
    }
}

impl L1Cache {
    pub fn new(root: impl Into<PathBuf>, budget: CacheBudget) -> Result<Self, Error> {
        let root = root.into();
        std::fs::create_dir_all(&root)?;
        Ok(Self::at(Some(root), budget))
    }

    /// The cache of a process that leaves all artifacts to others. It is
    /// always empty, and it refuses to fetch one.
    pub fn elsewhere() -> Self {
        let none = CacheBudget {
            high_watermark_bytes: 0,
            low_watermark_bytes: 0,
        };
        Self::at(None, none)
    }

    fn at(root: Option<PathBuf>, budget: CacheBudget) -> Self {
        Self {
            root,
            budget,
            state: Mutex::new(CacheState::default()),
            finished: Condvar::new(),
            owner: OnceLock::new(),
        }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    fn directory(&self) -> Result<&Path, Error> {
        self.root()
            .ok_or_else(|| Error::Unsupported("this process keeps no artifacts".into()))
    }

    /// The cache state. The lock is poisoned only if a thread panicked while
    /// holding it, and no critical section in this file can unwind part-way:
    /// each is a map or set operation, a clone or a saturating sum. The guard
    /// is therefore recovered, so one panic elsewhere cannot make every later
    /// hydration panic, and the in-flight guard can always release its key
    /// (P15/R32).
    fn state(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sealed_path(&self, key: &ArtifactCacheKey) -> Result<PathBuf, Error> {
        Ok(self.directory()?.join(key.l1_relative_path()?))
    }

    pub fn resident(&self, key: &ArtifactCacheKey) -> Option<ResidentArtifact> {
        self.state().resident.get(key).cloned()
    }

    /// A verified artifact for a reader: it counts as used now, and its
    /// residency is raised to `residency`. Nothing is fetched.
    pub fn use_resident(
        &self,
        key: &ArtifactCacheKey,
        residency: Residency,
    ) -> Option<ResidentArtifact> {
        self.state().use_resident(key, residency)
    }

    pub fn is_quarantined(&self, key: &ArtifactCacheKey) -> bool {
        self.state().quarantined.contains(key)
    }

    /// Artifact count and payload bytes on disk from the same snapshot,
    /// unchecked artifacts of an earlier process included.
    pub fn occupancy(&self) -> (usize, u64) {
        let state = self.state();
        (
            state.resident.len() + state.unchecked.len(),
            total_bytes(&state),
        )
    }

    pub fn disk_reuse(&self) -> DiskReuse {
        let state = self.state();
        DiskReuse {
            waiting: state.unchecked.len(),
            ..state.reuse
        }
    }

    pub fn used_bytes(&self) -> u64 {
        total_bytes(&self.state())
    }

    /// The largest verified artifact.
    pub fn largest_bytes(&self) -> Option<u64> {
        self.state().resident.values().map(|r| r.bytes).max()
    }

    /// The other verified artifacts are the first to leave from now on. Those
    /// that nobody used or needed for `quiet` are the result, for
    /// [`Self::evict_unused`].
    pub fn need_only(
        &self,
        needed: &HashSet<ArtifactCacheKey>,
        quiet: Duration,
    ) -> Vec<ArtifactCacheKey> {
        let mut state = self.state();
        let others = state.resident.values_mut();
        let others = others.filter(|r| r.residency < Residency::Pinned && !needed.contains(&r.key));
        let mut unused = Vec::new();
        for other in others {
            if other.residency > Residency::Opportunistic {
                other.residency = Residency::Opportunistic;
                other.last_access = SystemTime::now();
            } else if other.unused_for(quiet) {
                unused.push(other.key.clone());
            }
        }
        unused
    }

    /// Hydrate an artifact from a store into L1.
    ///
    /// Idempotent: an already-resident key returns immediately with its
    /// residency raised if the caller asked for a stronger one — a serving
    /// requirement must be able to promote something a miss brought in.
    ///
    /// Single-flight by the FULL cache key: a concurrent caller for the same
    /// key blocks until the download in progress finishes and then returns its
    /// result, rather than fetching the same bytes twice. Concurrent callers
    /// for DIFFERENT keys never block each other, including two domains holding
    /// identical content.
    ///
    /// Blocking is correct here: this is a synchronous API run on a bounded
    /// blocking pool, and the alternative — duplicating a multi-gigabyte fetch
    /// under exactly the load that makes it expensive — is worse.
    pub fn hydrate(
        &self,
        key: &ArtifactCacheKey,
        store: &dyn ArtifactStore,
        reader: &ReaderCapabilities,
        limits: &Limits,
        residency: Residency,
    ) -> Result<ResidentArtifact, Error> {
        {
            let mut st = self.state();
            if st.quarantined.contains(key) {
                return Err(Error::Integrity(format!(
                    "{key} is quarantined; it will not be re-fetched until an operator or a \
                     verified republish clears it"
                )));
            }
            if let Some(existing) = st.use_resident(key, residency) {
                return Ok(existing);
            }
            // True single-flight: a second caller WAITS for the download in
            // progress rather than starting its own or being turned away.
            // Racing would fetch the same bytes twice under exactly the load
            // that makes that expensive -- a cold replica admitting traffic --
            // and refusing would make a concurrent miss look like a failure.
            //
            // The wait re-checks the predicate rather than breaking out on the
            // first wake. `Condvar::wait` may wake spuriously, and a wake that
            // was not this key finishing would otherwise fall straight through
            // and start the duplicate download this exists to prevent.
            while st.in_flight.contains(key) {
                st = self
                    .finished
                    .wait(st)
                    .unwrap_or_else(PoisonError::into_inner);
            }

            // The hydration this call waited on has finished. Take its result.
            if st.quarantined.contains(key) {
                return Err(Error::Integrity(format!(
                    "{key} was quarantined by the hydration this call waited on"
                )));
            }
            if let Some(existing) = st.use_resident(key, residency) {
                return Ok(existing);
            }
            // Neither resident nor quarantined: it failed transiently -- a
            // timeout, say. This caller tries for itself, because one caller's
            // transient failure is not every caller's.
            st.in_flight.insert(key.clone());
        }

        // The in-flight mark is released by a guard, not by straight-line
        // code after the download: a panic inside `hydrate_inner` (a store
        // implementation that panics, a poisoned lock it holds) would
        // otherwise leave the key in `in_flight` forever, and every later
        // caller for it would wait on the condvar for a wake that never comes.
        let outcome = {
            let _guard = InFlightGuard { cache: self, key };
            match self.reuse_from_disk(key, reader, limits, residency) {
                Some(reused) => Ok(reused),
                None => self.hydrate_inner(key, store, reader, limits, residency),
            }
        };
        {
            let mut st = self.state();
            // Quarantine BEFORE waking, so a waiter observes the final state
            // rather than a window in which the key is neither in flight nor
            // yet marked bad. (The guard removed the in-flight mark; waiters
            // re-check the predicate under this same lock.)
            if let Err(Error::Integrity(_)) = &outcome {
                st.quarantined.insert(key.clone());
            }
        }
        self.finished.notify_all();

        match outcome {
            Ok(resident) => {
                // Make room, but never by evicting what was JUST brought in:
                // the new entry has the freshest access time but may have the
                // weakest residency (an opportunistic shadow fetch beside a
                // serving-required set already over the low watermark), and
                // the residency-first victim order would then pick it every
                // time — download, self-evict, hand the caller a path that no
                // longer exists. An eviction failure is a filesystem error on
                // some OTHER key's leaf; the hydration itself succeeded and is
                // accounted, so it is reported as the success it is.
                let _ = self.evict_to_low_watermark_except(Some(key));
                Ok(resident)
            }
            // Integrity failures quarantined above, before waking waiters. A
            // timeout or a missing file does not quarantine: doing so would let
            // one flaky fetch permanently unserve an artifact that is fine.
            Err(e) => Err(e),
        }
    }

    /// Take an artifact of an earlier process back into use, or remove it.
    /// The caller holds the in-flight mark of the key.
    ///
    /// The local copy is only a cache, so a difference is no evidence about
    /// the store: nothing is quarantined, and the download decides.
    fn reuse_from_disk(
        &self,
        key: &ArtifactCacheKey,
        reader: &ReaderCapabilities,
        limits: &Limits,
        residency: Residency,
    ) -> Option<ResidentArtifact> {
        let expected = {
            let mut st = self.state();
            let bytes = st.unchecked.get(key)?.bytes;
            st.last_reuse = Some(Instant::now());
            bytes
        };
        let path = self.sealed_path(key).ok()?;
        let checked = self.check_leaf(key, &path, expected, reader, limits);
        if checked.is_err() {
            // `hydrate_inner` removes what is left, or reports why it cannot.
            let _ = std::fs::remove_dir_all(&path);
        }
        let mut st = self.state();
        st.last_reuse = Some(Instant::now());
        st.remove_unchecked(key);
        if checked.is_err() {
            st.reuse.rejected += 1;
            return None;
        }
        st.reuse.reused += 1;
        let resident = ResidentArtifact {
            key: key.clone(),
            path,
            bytes: expected,
            residency,
            last_access: SystemTime::now(),
        };
        st.insert(key.clone(), resident.clone());
        Some(resident)
    }

    /// Every byte of a leaf against the manifest, and the manifest against the
    /// artifact id, as a download does it. The files are read in pieces and not
    /// mapped: a read error on a mapped file would end the process.
    fn check_leaf(
        &self,
        key: &ArtifactCacheKey,
        path: &Path,
        expected: u64,
        reader: &ReaderCapabilities,
        limits: &Limits,
    ) -> Result<(), Error> {
        let manifest_bytes = std::fs::read(path.join(crate::shard::MANIFEST))?;
        verify_manifest_bytes(&manifest_bytes, &key.artifact_id)?;
        let manifest: ArtifactManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| Error::Invalid(format!("manifest does not parse: {e}")))?;
        validate_manifest(&manifest, reader, limits)?;
        // An optional component that is absent differs too: only the store
        // can say whether it exists.
        let declared: u64 = manifest.components.iter().map(|c| c.bytes_len).sum();
        if declared.saturating_add(manifest_bytes.len() as u64) != expected
            || declared > self.budget.high_watermark_bytes
        {
            return Err(Error::Integrity("the files have another size".into()));
        }
        for c in &manifest.components {
            verify_component_file(c, std::fs::File::open(path.join(&c.path))?)?;
        }
        Ok(())
    }

    fn hydrate_inner(
        &self,
        key: &ArtifactCacheKey,
        store: &dyn ArtifactStore,
        reader: &ReaderCapabilities,
        limits: &Limits,
        residency: Residency,
    ) -> Result<ResidentArtifact, Error> {
        let sealed = self.sealed_path(key)?;
        let partial = sealed.with_extension(PARTIAL_SUFFIX.trim_start_matches('.'));
        if partial.exists() {
            // Left by a crash. Removed rather than resumed: a partial directory
            // carries no record of which components were verified, so resuming
            // would mean trusting bytes nobody checked.
            std::fs::remove_dir_all(&partial)?;
        }
        std::fs::create_dir_all(&partial)?;

        let result = (|| -> Result<u64, Error> {
            // The manifest is fetched and hash-checked BEFORE it is parsed, so
            // a substituted manifest cannot direct what gets read.
            let manifest_bytes = store.get_component(crate::shard::MANIFEST, None)?;
            verify_manifest_bytes(&manifest_bytes, &key.artifact_id)?;
            let manifest: ArtifactManifest = serde_json::from_slice(&manifest_bytes)
                .map_err(|e| Error::Invalid(format!("manifest does not parse: {e}")))?;
            validate_manifest(&manifest, reader, limits)?;

            let declared: u64 = manifest.components.iter().map(|c| c.bytes_len).sum();
            if declared > self.budget.high_watermark_bytes {
                return Err(Error::Limit(format!(
                    "artifact declares {declared} bytes, over the whole cache high watermark \
                     of {}; it can never be resident and waiting for space would never end",
                    self.budget.high_watermark_bytes
                )));
            }

            let mut written = 0u64;
            for c in &manifest.components {
                if !store.exists(&c.path)? {
                    if c.required {
                        // Absence is NOT an integrity failure: no byte was
                        // observed to disagree with the manifest. An
                        // eventually-consistent listing, or a read that lands
                        // between a component put and a republished manifest,
                        // must not quarantine a key that is fine — the
                        // quarantine is reserved for a hash or length that
                        // was checked and did not match.
                        return Err(Error::Io(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("required component {:?} is absent from the store", c.path),
                        )));
                    }
                    continue;
                }
                let bytes = store.get_component(&c.path, None)?;
                verify_component(c, &bytes)?;
                let target = partial.join(&c.path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                write_durably(&target, &bytes)?;
                written += bytes.len() as u64;
            }
            write_durably(&partial.join(crate::shard::MANIFEST), &manifest_bytes)?;
            written += manifest_bytes.len() as u64;
            Ok(written)
        })();

        let bytes = match result {
            Ok(b) => b,
            Err(e) => {
                // A failed download is excluded from accounting and never
                // opened; leaving it would let a corrupt tree be mistaken for
                // a sealed one after a restart.
                let _ = std::fs::remove_dir_all(&partial);
                return Err(e);
            }
        };

        if let Some(parent) = sealed.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if sealed.exists() {
            std::fs::remove_dir_all(&sealed)?;
        }
        std::fs::rename(&partial, &sealed)?;
        // COMPLETE is written last and is still not trusted on its own: a
        // reader verifies the manifest regardless. It marks a directory as
        // having finished, not as having been checked.
        std::fs::write(sealed.join(COMPLETE_MARKER), b"")?;

        let resident = ResidentArtifact {
            key: key.clone(),
            path: sealed,
            bytes,
            residency,
            last_access: SystemTime::now(),
        };
        self.state().insert(key.clone(), resident.clone());
        Ok(resident)
    }

    /// Raise or lower why an artifact is resident.
    pub fn set_residency(&self, key: &ArtifactCacheKey, residency: Residency) -> Result<(), Error> {
        let mut st = self.state();
        let entry = st
            .resident
            .get_mut(key)
            .ok_or_else(|| Error::Invalid(format!("{key} is not resident")))?;
        entry.residency = residency;
        Ok(())
    }

    /// Evict least-recently-used evictable artifacts until below the low
    /// watermark.
    ///
    /// Returns the keys evicted. If nothing evictable remains, this returns
    /// without error: refusing a HYDRATION for lack of space is the caller's
    /// decision to make with a specific resource-exhausted error, and deleting
    /// an in-use shard to make room would be worse than being full.
    pub fn evict_to_low_watermark(&self) -> Result<Vec<ArtifactCacheKey>, Error> {
        self.evict_to_low_watermark_except(None)
    }

    /// `evict_to_low_watermark`, sparing one key — the one a hydration has
    /// just brought in and is about to hand to its caller.
    fn evict_to_low_watermark_except(
        &self,
        except: Option<&ArtifactCacheKey>,
    ) -> Result<Vec<ArtifactCacheKey>, Error> {
        let mut evicted = Vec::new();
        loop {
            let victim = {
                let st = self.state();
                let used = total_bytes(&st);
                if used <= self.budget.low_watermark_bytes {
                    break;
                }
                // What nobody asked for since the start goes first. Then the
                // weakest residency, then least recently used. Sorting by
                // residency before recency is what stops a busy prewarm from
                // evicting the serving-required set.
                let unchecked = st
                    .unchecked
                    .iter()
                    .filter(|(key, _)| !st.in_flight.contains(key))
                    .min_by_key(|(_, leaf)| leaf.sealed_at)
                    .map(|(key, _)| key.clone());
                unchecked.or_else(|| {
                    st.resident
                        .values()
                        .filter(|r| r.residency < Residency::Pinned)
                        .filter(|r| except != Some(&r.key) && !st.in_flight.contains(&r.key))
                        .min_by(|a, b| {
                            a.residency
                                .cmp(&b.residency)
                                .then_with(|| a.last_access.cmp(&b.last_access))
                        })
                        .map(|r| r.key.clone())
                })
            };
            let Some(key) = victim else { break };
            self.evict(&key)?;
            evicted.push(key);
        }
        Ok(evicted)
    }

    /// Remove one artifact from L1. Its bytes remain in L2, so this is a cache
    /// operation and never data loss.
    ///
    /// A key that is being hydrated stays: its bytes are checked just now. A
    /// hydration that begins during the removal waits for its end.
    pub fn evict(&self, key: &ArtifactCacheKey) -> Result<(), Error> {
        self.evict_if(key, |_| true)
    }

    /// [`Self::evict`], unless a reader took the artifact meanwhile.
    pub fn evict_unused(&self, key: &ArtifactCacheKey, quiet: Duration) -> Result<(), Error> {
        self.evict_if(key, |r| r.unused_for(quiet))
    }

    fn evict_if(
        &self,
        key: &ArtifactCacheKey,
        leaves: impl Fn(&ResidentArtifact) -> bool,
    ) -> Result<(), Error> {
        let path = self.sealed_path(key)?;
        {
            let mut st = self.state();
            if st.in_flight.contains(key) || st.resident.get(key).is_some_and(|r| !leaves(r)) {
                return Ok(());
            }
            if let Some(r) = st.resident.remove(key) {
                st.resident_bytes -= u128::from(r.bytes);
            } else if st.unchecked.contains_key(key) {
                st.remove_unchecked(key);
            } else {
                return Ok(());
            }
            st.in_flight.insert(key.clone());
        }
        let removed = {
            let _guard = InFlightGuard { cache: self, key };
            if path.exists() {
                std::fs::remove_dir_all(&path)
            } else {
                Ok(())
            }
        };
        self.finished.notify_all();
        Ok(removed?)
    }

    /// Clear a quarantine, after an operator has looked or a verified
    /// republish has happened.
    pub fn clear_quarantine(&self, key: &ArtifactCacheKey) {
        self.state().quarantined.remove(key);
    }

    /// Take the directory for this process alone and look at what an earlier
    /// process left there. Call it once, before the first hydration.
    ///
    /// Another process that holds the directory is a refusal, and nothing was
    /// removed then: two caches over one directory would each delete what the
    /// other believes resident. A process that never calls this does not take
    /// part in the lock.
    ///
    /// A `.partial` directory has no record of what was verified, so it is
    /// removed, and so is a sealed directory without its marker or with
    /// anything but plain files. The other sealed artifacts stay. They count
    /// in the used bytes, and [`Self::hydrate`] checks one before its first
    /// use. Nothing outside the three levels of the artifact layout is touched
    /// and no link is followed. Returns how many directories were removed.
    pub fn reconcile_startup(&self) -> Result<usize, Error> {
        let root = self.directory()?;
        if self.owner.get().is_some() {
            return Ok(0);
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(OWNER_LOCK))?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => Error::Invalid(format!(
                "{} is in use by another process; each process needs its own directory",
                root.display()
            )),
            std::fs::TryLockError::Error(e) => Error::Io(std::io::Error::new(
                e.kind(),
                format!("{} cannot be locked: {e}", root.display()),
            )),
        })?;
        if self.owner.set(lock).is_err() {
            return Ok(0);
        }

        let mut removed = 0;
        for (domain, path) in layout_dirs(root)? {
            for (version, path) in layout_dirs(&path)? {
                for (name, path) in child_dirs(&path)? {
                    let id = name.strip_suffix(PARTIAL_SUFFIX).unwrap_or(&name);
                    if !crate::is_path_element(id) {
                        continue;
                    }
                    let key = ArtifactCacheKey::new(&domain, &version, id);
                    let mut st = self.state();
                    if st.in_flight.contains(&key) || st.resident.contains_key(&key) {
                        continue;
                    }
                    let marker = path.join(COMPLETE_MARKER);
                    let partial = id.len() != name.len();
                    if !partial && !marker.exists() && !path.join(crate::shard::MANIFEST).exists() {
                        continue;
                    }
                    let sealed_at = std::fs::symlink_metadata(&marker).and_then(|m| m.modified());
                    match (partial, sealed_at, plain_bytes(&path)?) {
                        (false, Ok(sealed_at), Some(bytes)) => {
                            st.resident_bytes += u128::from(bytes);
                            st.last_reuse = Some(Instant::now());
                            st.unchecked.insert(key, Unchecked { bytes, sealed_at });
                        }
                        _ => {
                            std::fs::remove_dir_all(&path)?;
                            removed += 1;
                        }
                    }
                }
            }
        }
        Ok(removed)
    }

    /// Remove the artifacts of an earlier process that nobody asked for, once
    /// `quiet` has passed without a request for any of them. Until then a
    /// Server with much on disk may still be checking them one after another.
    /// Returns what became of them all.
    pub fn discard_unchecked(&self, quiet: Duration) -> Result<DiskReuse, Error> {
        let waiting: Vec<_> = {
            let st = self.state();
            let busy = st.unchecked.keys().any(|key| st.in_flight.contains(key));
            if busy || st.last_reuse.is_some_and(|at| at.elapsed() < quiet) {
                Vec::new()
            } else {
                st.unchecked.keys().cloned().collect()
            }
        };
        for key in &waiting {
            // One that was asked for meanwhile is in use and stays.
            if self.state().unchecked.contains_key(key) {
                self.evict(key)?;
            }
        }
        Ok(self.disk_reuse())
    }
}

/// The real directories in `dir`, by name. A link is none.
fn child_dirs(dir: &Path) -> Result<Vec<(String, PathBuf)>, Error> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if let Ok(name) = entry.file_name().into_string() {
                found.push((name, entry.path()));
            }
        }
    }
    Ok(found)
}

fn layout_dirs(dir: &Path) -> Result<Vec<(String, PathBuf)>, Error> {
    let mut dirs = child_dirs(dir)?;
    dirs.retain(|(name, _)| crate::is_path_element(name));
    Ok(dirs)
}

/// The bytes of all files below `dir`, or `None` if it holds anything that is
/// neither a file nor a directory.
fn plain_bytes(dir: &Path) -> Result<Option<u64>, Error> {
    let mut bytes = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                bytes = bytes.saturating_add(entry.metadata()?.len());
            } else {
                return Ok(None);
            }
        }
    }
    Ok(Some(bytes))
}

/// Resident bytes, saturating: a sum that cannot overflow keeps every
/// critical section panic-free, which is what makes recovering a poisoned
/// state lock sound.
fn total_bytes(st: &CacheState) -> u64 {
    u64::try_from(st.resident_bytes).unwrap_or(u64::MAX)
}

/// Releases a key's in-flight mark when dropped — on the normal path and on a
/// panic alike. The condvar is signalled by `hydrate` after it has recorded
/// the outcome; on a panic there is no outcome, and the unwinding thread's
/// waiters are woken by the next `notify_all` or by their own re-check.
struct InFlightGuard<'a> {
    cache: &'a L1Cache,
    key: &'a ArtifactCacheKey,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.cache.state().in_flight.remove(self.key);
        if std::thread::panicking() {
            self.cache.finished.notify_all();
        }
    }
}

/// Write a file and flush it to stable storage before returning.
///
/// The publication order — components, manifest, rename, `COMPLETE` — only
/// protects against a crash if each step is durable before the next; a
/// buffered write that the rename outruns leaves a `COMPLETE`-marked leaf
/// whose files are truncated. A reader re-hashes every component, so this is
/// never silent, but a leaf that verifies after a crash beats one that has to
/// be re-fetched.
fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// A cloneable handle, since the cache is shared across request tasks.
pub type SharedL1Cache = Arc<L1Cache>;

#[cfg(test)]
mod tests {
    use super::*;
    // Building a seedable artifact needs the lexical engine: a build without
    // it refuses to seal (shard.rs `lexical_component`), so those tests and
    // their helpers compile only with `lexical-tantivy`.
    #[cfg(feature = "lexical-tantivy")]
    use crate::{model::*, shard::ShardWriter, store::LocalFileStore, PreparedChunk};
    #[cfg(feature = "lexical-tantivy")]
    use sha2::{Digest, Sha256};
    #[cfg(feature = "lexical-tantivy")]
    use std::collections::BTreeMap;

    #[cfg(feature = "lexical-tantivy")]
    fn spec() -> BuildSpec {
        BuildSpec {
            spec_version: 1,
            scope: Scope {
                kind: ScopeKind::Collection,
                id: "c".into(),
            },
            sources: vec![],
            snapshot: Snapshot { watermark_seq: 1 },
            shape: ShapeRef {
                shape_ref: "para".into(),
                version: 1,
            },
            chunker: Chunker {
                name: "para".into(),
                version: "para@1".into(),
                params: BTreeMap::new(),
            },
            extractor: Extractor {
                name: "x".into(),
                version: "1".into(),
                config: BTreeMap::new(),
                per_source: vec![],
            },
            embedder: None,
            lexical_analysis: LexicalAnalysis {
                contract_version: 1,
                tokenizer: "t".into(),
                stemmer: "s".into(),
                stop_terms_ref: StopTerms {
                    list_ref: "r".into(),
                    sha256: "e".repeat(64),
                },
                index_options: IndexOptions {
                    positions: true,
                    case_folding: None,
                    accent_folding: None,
                },
            },
            reconstructed: false,
        }
    }

    #[cfg(feature = "lexical-tantivy")]
    fn plan() -> ArtifactBuildPlan {
        ArtifactBuildPlan {
            plan_version: 1,
            envelope: Envelope {
                format_version: 1,
                feature_bits: vec!["records.v1".into()],
            },
            lexical: LexicalEngine {
                engine_id: "tantivy".into(),
                engine_revision: "0.22.0".into(),
                positions: true,
                segments: None,
                compression: None,
            },
            vector: None,
            records: RecordsFormat {
                format: "munarium-records@1".into(),
                compression: None,
            },
            range_map: None,
            shaper: Shaper {
                policy_version: 1,
                decisions: vec![],
            },
        }
    }

    #[cfg(feature = "lexical-tantivy")]
    /// Build a small artifact into a store and return its id.
    fn seed(dir: &Path, n: usize) -> (LocalFileStore, String) {
        let store = LocalFileStore::new(dir).unwrap();
        let mut w = ShardWriter::new(None);
        for i in 0..n {
            let text = format!("chunk number {i} with some words in it");
            w.add(PreparedChunk {
                chunk_id: format!("c{i}"),
                source_id: "s".into(),
                source_path: "p.md".into(),
                node_id: None,
                ordinal: i as u32,
                text: text.clone(),
                text_sha256: Sha256::digest(text.as_bytes()).into(),
                embedding: None,
                metadata: BTreeMap::new(),
            })
            .unwrap();
        }
        let sealed = w.seal(&spec(), &plan(), &store).unwrap();
        sealed.publish_manifest(&store).unwrap();
        (store, sealed.artifact_id)
    }

    fn key(domain: &str, id: &str) -> ArtifactCacheKey {
        ArtifactCacheKey::new(domain, "idx2-v1", id)
    }

    fn cache(root: &Path) -> L1Cache {
        L1Cache::new(root, CacheBudget::new(10_000_000, 5_000_000).unwrap()).unwrap()
    }

    #[cfg(feature = "lexical-tantivy")]
    #[test]
    fn a_poisoned_cache_lock_keeps_hydrating_and_answering() {
        // P15/R32: every L1 method used `.lock().unwrap()`, so one panic while
        // the state lock was held made every later hydration, eviction and
        // residency query panic, and the in-flight guard skipped its cleanup.
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let c = std::sync::Arc::new(cache(l1.path()));
        let held = c.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.state.lock().unwrap();
            panic!("poison the L1 state lock");
        })
        .join();
        assert!(c.state.is_poisoned());

        let k = key("dom", &id);
        assert!(c.resident(&k).is_none());
        assert!(!c.is_quarantined(&k));
        assert_eq!(c.used_bytes(), 0);
        let r = c
            .hydrate(
                &k,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::Opportunistic,
            )
            .unwrap();
        assert_eq!(c.resident(&k).map(|x| x.path), Some(r.path.clone()));
        assert_eq!(c.used_bytes(), r.bytes);
        c.set_residency(&k, Residency::Pinned).unwrap();
        assert!(c.evict_to_low_watermark().unwrap().is_empty());
        c.clear_quarantine(&k);
        c.evict(&k).unwrap();
        assert!(c.resident(&k).is_none());
        assert!(!r.path.exists());
    }

    #[cfg(feature = "lexical-tantivy")]
    #[test]
    fn hydrates_verifies_and_seals() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 3);
        let c = cache(l1.path());
        let k = key("dom", &id);

        let r = c
            .hydrate(
                &k,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::ServingRequired,
            )
            .unwrap();
        assert!(
            r.path.join(COMPLETE_MARKER).exists(),
            "COMPLETE written last"
        );
        assert!(r.path.join("manifest.json").exists());
        assert!(r.bytes > 0);
        // No .partial left behind.
        assert!(!r.path.with_extension("partial").exists());
    }

    #[cfg(feature = "lexical-tantivy")]
    #[test]
    fn hydrating_twice_is_idempotent_and_can_raise_residency() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let c = cache(l1.path());
        let k = key("dom", &id);

        c.hydrate(
            &k,
            &store,
            &ReaderCapabilities::v1(),
            &Limits::default(),
            Residency::Opportunistic,
        )
        .unwrap();
        let again = c
            .hydrate(
                &k,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::ServingRequired,
            )
            .unwrap();
        assert_eq!(
            again.residency,
            Residency::ServingRequired,
            "raised, not reset"
        );
    }

    #[cfg(feature = "lexical-tantivy")]
    /// The isolation property, at the cache layer. Identical CONTENT in two
    /// domains is two entries, two directories, and two independent lifetimes.
    #[test]
    fn identical_content_in_two_domains_is_cached_separately() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let c = cache(l1.path());
        let a = key("dom-a", &id);
        let b = key("dom-b", &id);

        let ra = c
            .hydrate(
                &a,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::Opportunistic,
            )
            .unwrap();
        let rb = c
            .hydrate(
                &b,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::Opportunistic,
            )
            .unwrap();
        assert_ne!(ra.path, rb.path);

        // Evicting one leaves the other entirely alone.
        c.evict(&a).unwrap();
        assert!(c.resident(&a).is_none());
        assert!(c.resident(&b).is_some());
        assert!(rb.path.exists());
    }

    #[cfg(feature = "lexical-tantivy")]
    /// Corruption quarantines the KEY, not the content hash: one domain's bad
    /// copy must never suppress another's good one, nor reveal that the other
    /// holds it.
    #[test]
    fn corruption_quarantines_one_domain_only() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let c = cache(l1.path());

        // Corrupt a component in the shared store.
        let mut body = store
            .get_component(crate::shard::RECORDS_BODY, None)
            .unwrap();
        body[0] ^= 0xff;
        store
            .put_component(crate::shard::RECORDS_BODY, &body)
            .unwrap();

        let a = key("dom-a", &id);
        let err = c
            .hydrate(
                &a,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::Opportunistic,
            )
            .unwrap_err();
        assert!(format!("{err}").contains("integrity"), "{err}");
        assert!(c.is_quarantined(&a));
        // A different domain is NOT quarantined by A's experience.
        assert!(!c.is_quarantined(&key("dom-b", &id)));

        // And a re-request in the quarantined domain is refused without a fetch.
        let err = c
            .hydrate(
                &a,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::Opportunistic,
            )
            .unwrap_err();
        assert!(format!("{err}").contains("quarantined"), "{err}");
        c.clear_quarantine(&a);
        assert!(!c.is_quarantined(&a));
    }

    /// Eviction takes the weakest residency first, so a prewarm cannot displace
    /// the serving-required set, and nothing displaces a pin.
    #[test]
    fn eviction_respects_residency_before_recency() {
        let l1 = tempfile::tempdir().unwrap();
        // Watermarks low enough that everything must be evicted down to one.
        let c = L1Cache::new(l1.path(), CacheBudget::new(300, 150).unwrap()).unwrap();

        let insert = |name: &str, bytes: u64, residency: Residency| {
            let k = key("dom", name);
            let path = c.sealed_path(&k).unwrap();
            std::fs::create_dir_all(&path).unwrap();
            c.state.lock().unwrap().insert(
                k.clone(),
                ResidentArtifact {
                    key: k.clone(),
                    path,
                    bytes,
                    residency,
                    last_access: SystemTime::now(),
                },
            );
            k
        };
        assert_eq!(c.occupancy(), (0, 0));
        insert("opp", 25, Residency::Opportunistic);
        let opportunistic = insert("opp", 100, Residency::Opportunistic);
        let prewarm = insert("pre", 100, Residency::StagedPrewarm);
        let required = insert("req", 100, Residency::ServingRequired);
        let pinned = insert("pin", 100, Residency::Pinned);

        assert_eq!(c.occupancy(), (4, 400));
        let evicted = c.evict_to_low_watermark().unwrap();
        assert_eq!(c.occupancy(), (1, 100));
        assert_eq!(evicted[0], opportunistic, "weakest goes first");
        assert!(evicted.contains(&prewarm));
        assert!(!evicted.contains(&pinned), "a pin is never evicted");
        assert!(c.resident(&pinned).is_some());
        // Required survives if the low watermark is reached before it is needed.
        let _ = required;
    }

    /// After a change of what is needed, the rest stays for a while and is then
    /// named for removal. A pin and a use in between keep it.
    #[test]
    fn what_is_no_longer_needed_is_named_after_a_quiet_time() {
        let l1 = tempfile::tempdir().unwrap();
        let c = L1Cache::new(l1.path(), CacheBudget::new(300, 150).unwrap()).unwrap();
        let insert = |name: &str, residency: Residency| {
            let k = key("dom", name);
            let resident = ResidentArtifact {
                key: k.clone(),
                path: c.sealed_path(&k).unwrap(),
                bytes: 1,
                residency,
                last_access: SystemTime::UNIX_EPOCH,
            };
            c.state.lock().unwrap().insert(k.clone(), resident);
            k
        };
        let needed = HashSet::from([insert("needed", Residency::ServingRequired)]);
        let left = insert("left", Residency::ServingRequired);
        insert("pin", Residency::Pinned);
        let quiet = Duration::from_secs(60);
        assert!(c.need_only(&needed, quiet).is_empty(), "the time starts");
        assert!(c.need_only(&needed, quiet).is_empty());
        assert_eq!(c.need_only(&needed, Duration::ZERO), vec![left.clone()]);
        // A reader that takes it before the removal keeps it.
        c.use_resident(&left, Residency::ServingRequired).unwrap();
        c.evict_unused(&left, Duration::ZERO).unwrap();
        assert!(c.resident(&left).is_some());
        assert!(c.need_only(&needed, Duration::ZERO).is_empty());
        c.evict_unused(&left, Duration::ZERO).unwrap();
        assert!(c.resident(&left).is_none());
    }

    /// Nothing evictable and still over budget is NOT an error here: refusing a
    /// hydration is the caller's decision with a specific error, and deleting
    /// an in-use shard would be worse than being full.
    #[test]
    fn a_cache_of_only_pins_stops_evicting_rather_than_deleting_them() {
        let l1 = tempfile::tempdir().unwrap();
        let c = L1Cache::new(l1.path(), CacheBudget::new(100, 50).unwrap()).unwrap();
        let k = key("dom", "pinned");
        let path = c.sealed_path(&k).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        c.state.lock().unwrap().insert(
            k.clone(),
            ResidentArtifact {
                key: k.clone(),
                path,
                bytes: 999,
                residency: Residency::Pinned,
                last_access: SystemTime::now(),
            },
        );
        assert!(c.evict_to_low_watermark().unwrap().is_empty());
        assert!(c.resident(&k).is_some());
    }

    #[cfg(feature = "lexical-tantivy")]
    /// An artifact bigger than the whole cache is refused up front. Admitting
    /// it would evict everything and still not fit, so the wait would never end.
    #[test]
    fn an_artifact_larger_than_the_cache_is_refused_before_downloading() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 5);
        let c = L1Cache::new(l1.path(), CacheBudget::new(64, 32).unwrap()).unwrap();
        let err = c
            .hydrate(
                &key("dom", &id),
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::ServingRequired,
            )
            .unwrap_err();
        assert!(format!("{err}").contains("high watermark"), "{err}");
    }

    #[test]
    fn startup_reconciliation_removes_partial_directories() {
        let l1 = tempfile::tempdir().unwrap();
        let c = cache(l1.path());
        let stale = l1.path().join("dom").join("idx2-v1").join("abc.partial");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("half.bin"), b"incomplete").unwrap();

        assert_eq!(c.reconcile_startup().unwrap(), 1);
        assert!(!stale.exists());
    }

    /// A store that nobody can reach.
    #[cfg(feature = "lexical-tantivy")]
    struct NoStore;
    #[cfg(feature = "lexical-tantivy")]
    impl ArtifactStore for NoStore {
        fn put_component(&self, _: &str, _: &[u8]) -> Result<(), Error> {
            Err(Error::Unsupported("no store".into()))
        }
        fn get_component(
            &self,
            _: &str,
            _: Option<crate::store::ByteRange>,
        ) -> Result<Vec<u8>, Error> {
            Err(Error::Unsupported("no store".into()))
        }
        fn head_component(&self, _: &str) -> Result<u64, Error> {
            Err(Error::Unsupported("no store".into()))
        }
        fn exists(&self, _: &str) -> Result<bool, Error> {
            Err(Error::Unsupported("no store".into()))
        }
    }

    #[cfg(feature = "lexical-tantivy")]
    fn load(
        c: &L1Cache,
        k: &ArtifactCacheKey,
        store: &dyn ArtifactStore,
    ) -> Result<ResidentArtifact, Error> {
        c.hydrate(
            k,
            store,
            &ReaderCapabilities::v1(),
            &Limits::default(),
            Residency::ServingRequired,
        )
    }

    #[cfg(feature = "lexical-tantivy")]
    #[test]
    fn a_restart_reuses_checked_artifacts_without_the_store() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let (k, unused) = (key("dom", &id), key("other", &id));
        let bytes = {
            let c = cache(l1.path());
            c.reconcile_startup().unwrap();
            load(&c, &unused, &store).unwrap();
            load(&c, &k, &store).unwrap().bytes
        };
        // Not part of the layout, so it stays.
        let own = l1.path().join("notes").join("2026").join("plans");
        std::fs::create_dir_all(&own).unwrap();

        let c = cache(l1.path());
        assert_eq!(c.reconcile_startup().unwrap(), 0);
        assert!(c.resident(&k).is_none(), "not in use before its check");
        assert_eq!(c.occupancy(), (2, 2 * bytes));
        let again = load(&c, &k, &NoStore).unwrap();
        assert_eq!((again.bytes, c.used_bytes()), (bytes, 2 * bytes));

        // The other one waits for a request, and goes when none comes.
        let hour = Duration::from_secs(3600);
        assert_eq!(c.discard_unchecked(hour).unwrap().waiting, 1);
        let end = c.discard_unchecked(Duration::ZERO).unwrap();
        assert_eq!((end.waiting, end.reused, end.rejected), (0, 1, 0));
        assert_eq!(c.occupancy(), (1, bytes));
        assert!(!l1.path().join(unused.l1_relative_path().unwrap()).exists());
        assert!(again.path.exists() && own.exists());
    }

    #[cfg(feature = "lexical-tantivy")]
    #[test]
    fn a_restart_finds_changed_files_and_fetches_them_again() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let k = key("dom", &id);
        let change = || {
            let c = cache(l1.path());
            c.reconcile_startup().unwrap();
            let file = load(&c, &k, &store)
                .unwrap()
                .path
                .join("records/chunks.bin");
            let good = std::fs::read(&file).unwrap();
            let mut bad = good.clone();
            bad[good.len() / 2] ^= 1;
            std::fs::write(&file, &bad).unwrap();
            (file, good)
        };

        let (file, good) = change();
        let c = cache(l1.path());
        c.reconcile_startup().unwrap();
        load(&c, &k, &store).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), good);
        assert_eq!(c.disk_reuse().rejected, 1);
        drop(c);

        // Without the store there is a refusal and not the changed file.
        change();
        let c = cache(l1.path());
        c.reconcile_startup().unwrap();
        assert!(load(&c, &k, &NoStore).is_err());
        assert!(c.resident(&k).is_none() && !file.exists());
        assert_eq!(c.occupancy(), (0, 0));
        assert!(!c.is_quarantined(&k), "the store is not to blame");
    }

    #[cfg(feature = "lexical-tantivy")]
    #[test]
    fn a_directory_in_use_is_refused_and_keeps_its_files() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let first = cache(l1.path());
        first.reconcile_startup().unwrap();
        let held = load(&first, &key("dom", &id), &store).unwrap();
        let partial = l1.path().join("dom").join("idx2-v1").join("abc.partial");
        std::fs::create_dir_all(&partial).unwrap();

        let second = cache(l1.path());
        let refused = second.reconcile_startup().unwrap_err().to_string();
        assert!(refused.contains("in use by another process"), "{refused}");
        assert!(held.path.join(COMPLETE_MARKER).exists() && partial.exists());

        drop(first);
        assert_eq!(second.reconcile_startup().unwrap(), 1);
        assert_eq!(second.disk_reuse().waiting, 1);
    }

    #[cfg(feature = "lexical-tantivy")]
    /// The artifact a hydration just brought in must not be the victim of
    /// the eviction that follows it. With a low watermark below the size of
    /// ANY artifact, every hydration is over the watermark the moment it
    /// lands, and the residency-first victim order would pick the newest
    /// entry whenever it had the weakest residency — download, self-evict,
    /// hand back a path that no longer exists.
    #[test]
    fn a_just_hydrated_artifact_is_not_evicted_by_its_own_hydration() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store_a, id_a) = seed(src.path().join("a").as_path(), 3);
        let (store_b, id_b) = seed(src.path().join("b").as_path(), 4);
        let c = L1Cache::new(l1.path(), CacheBudget::new(1_000_000, 1).unwrap()).unwrap();

        let ka = key("dom", &id_a);
        let a = c
            .hydrate(
                &ka,
                &store_a,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::ServingRequired,
            )
            .unwrap();
        assert!(a.path.exists(), "A survives its own hydration");
        assert!(c.resident(&ka).is_some());

        // An opportunistic fetch beside a serving-required set already over
        // the low watermark: the WEAKEST residency in the cache is the new
        // entry's own. It must still be the one that stays.
        let kb = key("dom", &id_b);
        let b = c
            .hydrate(
                &kb,
                &store_b,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::Opportunistic,
            )
            .unwrap();
        assert!(b.path.exists(), "B survives its own hydration");
        assert!(c.resident(&kb).is_some());
        // Something else made room: A, the only other evictable entry.
        assert!(c.resident(&ka).is_none());
    }

    #[cfg(feature = "lexical-tantivy")]
    /// Absence is not corruption. A required component the store does not
    /// have fails the hydration but does NOT quarantine the key: no byte was
    /// checked and found wrong, and an eventually-consistent listing must not
    /// permanently unserve an artifact that is fine.
    #[test]
    fn a_missing_required_component_fails_without_quarantining() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let manifest: ArtifactManifest =
            serde_json::from_slice(&store.get_component(crate::shard::MANIFEST, None).unwrap())
                .unwrap();
        let required = manifest
            .components
            .iter()
            .find(|c| c.required)
            .expect("a required component");
        std::fs::remove_file(src.path().join(&required.path)).unwrap();

        let c = cache(l1.path());
        let k = key("dom", &id);
        let err = c
            .hydrate(
                &k,
                &store,
                &ReaderCapabilities::v1(),
                &Limits::default(),
                Residency::ServingRequired,
            )
            .unwrap_err();
        assert!(matches!(err, Error::Io(_)), "{err}");
        assert!(!c.is_quarantined(&k), "absence does not quarantine");
        assert!(c.resident(&k).is_none());
    }

    #[cfg(feature = "lexical-tantivy")]
    /// Single-flight, proven with real threads rather than asserted.
    ///
    /// Eight callers race for one key. Exactly one download happens, every
    /// caller gets a resident artifact, and nobody is turned away -- which is
    /// the behaviour the doc comment promises and the earlier implementation
    /// did not have: it returned an error to the second caller.
    #[test]
    fn concurrent_callers_for_one_key_share_a_single_download() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// Counts how many times the bytes were actually fetched.
        struct CountingStore {
            inner: LocalFileStore,
            gets: AtomicUsize,
        }
        impl ArtifactStore for CountingStore {
            fn put_component(&self, p: &str, b: &[u8]) -> Result<(), Error> {
                self.inner.put_component(p, b)
            }
            fn get_component(
                &self,
                p: &str,
                r: Option<crate::store::ByteRange>,
            ) -> Result<Vec<u8>, Error> {
                self.gets.fetch_add(1, Ordering::SeqCst);
                // Slow enough that the other threads are certainly waiting.
                std::thread::sleep(std::time::Duration::from_millis(20));
                self.inner.get_component(p, r)
            }
            fn head_component(&self, p: &str) -> Result<u64, Error> {
                self.inner.head_component(p)
            }
            fn exists(&self, p: &str) -> Result<bool, Error> {
                self.inner.exists(p)
            }
        }

        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (inner, id) = seed(src.path(), 3);
        let store = CountingStore {
            inner,
            gets: AtomicUsize::new(0),
        };
        let c = Arc::new(cache(l1.path()));
        let k = key("dom", &id);

        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let c = Arc::clone(&c);
                    let k = k.clone();
                    let store = &store;
                    scope.spawn(move || {
                        c.hydrate(
                            &k,
                            store,
                            &ReaderCapabilities::v1(),
                            &Limits::default(),
                            Residency::ServingRequired,
                        )
                    })
                })
                .collect();
            for h in handles {
                let r = h.join().unwrap();
                assert!(r.is_ok(), "no caller may be turned away: {r:?}");
            }
        });

        // One artifact has 6 components plus the manifest. If every thread had
        // fetched, this would be eight times that.
        let gets = store.gets.load(Ordering::SeqCst);
        assert!(
            gets <= 8,
            "expected one download's worth of GETs, saw {gets} -- the callers raced"
        );
        assert!(c.resident(&k).is_some());
    }

    #[cfg(feature = "lexical-tantivy")]
    /// Two DOMAINS holding identical content must not block each other: the
    /// single-flight key is the whole cache key, not the content hash.
    #[test]
    fn concurrent_callers_for_different_domains_do_not_block_each_other() {
        let src = tempfile::tempdir().unwrap();
        let l1 = tempfile::tempdir().unwrap();
        let (store, id) = seed(src.path(), 2);
        let c = Arc::new(cache(l1.path()));

        std::thread::scope(|scope| {
            let handles: Vec<_> = ["dom-a", "dom-b", "dom-c"]
                .into_iter()
                .map(|d| {
                    let c = Arc::clone(&c);
                    let k = key(d, &id);
                    let store = &store;
                    scope.spawn(move || {
                        c.hydrate(
                            &k,
                            store,
                            &ReaderCapabilities::v1(),
                            &Limits::default(),
                            Residency::Opportunistic,
                        )
                        .map(|r| r.path)
                    })
                })
                .collect();
            let paths: Vec<_> = handles
                .into_iter()
                .map(|h| h.join().unwrap().unwrap())
                .collect();
            // Three distinct directories: identical content, separate lifetimes.
            let mut sorted = paths.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(sorted.len(), 3, "domains must not share a cache entry");
        });
    }

    #[test]
    fn inverted_watermarks_are_refused() {
        assert!(CacheBudget::new(100, 100).is_err());
        assert!(CacheBudget::new(100, 200).is_err());
        assert!(CacheBudget::new(200, 100).is_ok());
    }
}
