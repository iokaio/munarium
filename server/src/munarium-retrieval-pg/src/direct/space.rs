// SPDX-License-Identifier: Apache-2.0
//! Admission runs on the blocking pool, under the same root lock as creation
//! and startup reclamation. No source has been fetched at this point.
use super::{spool_io, DirectSpoolLimits, CHUNKS_FILE, OWNER_LOCK};
use munarium_core::{KernelError, Result};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::Path;

pub(super) const QUOTA: &str = "quota";

pub(super) fn record(dir: &Path, limits: DirectSpoolLimits) -> io::Result<()> {
    let mut file = File::create_new(dir.join(QUOTA))?;
    file.write_all(&limits.spool_bytes.to_le_bytes())?;
    file.write_all(&limits.seal_bytes.to_le_bytes())
}

// The owner can finish and remove its files while another builder scans.
// An unlocked directory left by a crash has no further writes to reserve.
fn outstanding(dir: &Path) -> io::Result<u128> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(OWNER_LOCK))?;
    match lock.try_lock() {
        Ok(()) => return Ok(0),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let read = || -> io::Result<u128> {
        let mut quota = File::open(dir.join(QUOTA))?;
        let mut bytes = [0; 8];
        quota.read_exact(&mut bytes)?;
        let spool = u64::from_le_bytes(bytes);
        quota.read_exact(&mut bytes)?;
        let seal = u64::from_le_bytes(bytes);
        // Sample lengths before free space. A concurrent append can only
        // overestimate the remaining need. Seal files can be replaced or
        // deleted, so leave their whole allowance until the owner finishes.
        let written = fs::metadata(dir.join(CHUNKS_FILE))?.len();
        Ok(u128::from(spool.saturating_sub(written)) + u128::from(seal))
    };
    match read() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match lock.try_lock() {
            Ok(()) => Ok(0),
            Err(TryLockError::WouldBlock) => Err(io::Error::other(
                "cannot determine a live direct build's remaining staging quota",
            )),
            Err(TryLockError::Error(e)) => Err(e),
        },
        result => result,
    }
}

pub(super) fn check(
    root: &Path,
    limits: DirectSpoolLimits,
    available: impl FnOnce(&Path) -> io::Result<u64>,
    guard: Option<&dyn super::DirectBuildGuard>,
) -> Result<()> {
    let mut needed = u128::from(limits.spool_bytes) + u128::from(limits.seal_bytes);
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
        match outstanding(&entry.path()) {
            Ok(bytes) => needed = needed.saturating_add(bytes),
            // The owner lock disappeared during cleanup.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(spool_io(e)),
        }
    }
    match available(root) {
        Ok(free) if u128::from(free) < needed => {
            if let Some(guard) = guard {
                guard.insufficient_space();
            }
            Err(KernelError::Storage(format!(
                "insufficient staging space for direct build: need {needed} bytes, available {free} bytes"
            )))
        }
        Ok(_) => Ok(()),
        Err(error) => {
            if let Some(guard) = guard {
                guard.unavailable_space();
            }
            static LOG: std::sync::Once = std::sync::Once::new();
            LOG.call_once(|| tracing::warn!(%error, "cannot read available staging space, continuing direct build"));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct::{DirectSpool, SPOOL_DIR};

    #[test]
    fn accounts_for_live_spools_before_comparing_available_space() {
        let staging = std::env::temp_dir().join(uuid::Uuid::new_v4().simple().to_string());
        let limits = DirectSpoolLimits::new(1, 4096, 100)
            .unwrap()
            .with_seal_budget(40);
        let live = DirectSpool::create(&staging, limits, None).unwrap();
        let root = staging.join(SPOOL_DIR);
        fs::write(live.dir.join(CHUNKS_FILE), [0; 17]).unwrap();
        // 140 for the new attempt, 83 still writable and 40 for the live seal.
        for (free, fits) in [(262, false), (263, true), (264, true)] {
            assert_eq!(check(&root, limits, |_| Ok(free), None).is_ok(), fits);
        }
        fs::remove_file(live.dir.join(QUOTA)).unwrap();
        assert!(
            check(&root, limits, |_| Ok(1000), None).is_err(),
            "unknown live allowance"
        );
        drop(live);
        assert!(check(&root, limits, |_| Ok(139), None).is_err());
        assert!(check(&root, limits, |_| Ok(140), None).is_ok());
        assert!(check(
            &root,
            limits,
            |_| Err(io::ErrorKind::Unsupported.into()),
            None
        )
        .is_ok());
        let large = DirectSpoolLimits::new(1, 4096, u64::MAX)
            .unwrap()
            .with_seal_budget(1);
        assert!(check(&root, large, |_| Ok(u64::MAX), None).is_err());
        fs::remove_file(root.join("reclaim.lock")).unwrap();
        fs::remove_dir(root).unwrap();
        fs::remove_dir(staging).unwrap();
    }
}
