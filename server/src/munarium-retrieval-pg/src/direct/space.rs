// SPDX-License-Identifier: Apache-2.0
//! Admission runs on the blocking pool, under the same root lock as creation
//! and startup reclamation. No source has been fetched at this point.
use super::{spool_io, DirectSpoolLimits, CHUNKS_FILE, OWNER_LOCK, ROOT_LOCK, SPOOL_DIR};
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

/// A quarter of the free disk, so that other builds find room as well, and
/// at least the usual allowance where that fits. Half of a smaller rest.
pub(super) fn share(free: u128) -> u64 {
    let usual = u128::from(munarium_limits::Limit::BuildDisk.default_value());
    let share = if free < usual {
        free / 2
    } else {
        usual.max(free / 4)
    };
    u64::try_from(share).unwrap_or(u64::MAX)
}

/// Bytes that the live attempts can still write. The caller holds the root lock.
fn all_outstanding(root: &Path) -> io::Result<u128> {
    let mut others = 0_u128;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir()
            || !entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.len() == 32 && uuid::Uuid::parse_str(name).is_ok())
        {
            continue;
        }
        match outstanding(&entry.path()) {
            Ok(bytes) => others = others.saturating_add(bytes),
            // The owner lock disappeared during cleanup.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(others)
}

/// The spool bytes that a new attempt would get now. Creates nothing: without
/// the spool directory there is no live attempt.
pub(super) fn current_share(
    staging_root: &Path,
    limits: DirectSpoolLimits,
    available: impl Fn(&Path) -> io::Result<u64>,
) -> Option<u64> {
    let root = staging_root.join(SPOOL_DIR);
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(ROOT_LOCK));
    let others = match guard {
        Ok(guard) => {
            guard.lock().ok()?;
            all_outstanding(&root).ok()?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(_) => return None,
    };
    // The first build creates the staging directory.
    let free = root.ancestors().find_map(|path| available(path).ok())?;
    Some(share_beside(free, others + u128::from(limits.seal_bytes)))
}

fn share_beside(free: u64, others: u128) -> u64 {
    share(u128::from(free).saturating_sub(others))
}

/// The spool bytes of a new attempt.
pub(super) fn check(
    root: &Path,
    limits: DirectSpoolLimits,
    available: impl FnOnce(&Path) -> io::Result<u64>,
    guard: Option<&dyn super::DirectBuildGuard>,
) -> Result<u64> {
    let others = all_outstanding(root)
        .map_err(spool_io)?
        .saturating_add(u128::from(limits.seal_bytes));
    let free = available(root);
    let spool = match &free {
        Ok(free) if limits.shares_disk => share_beside(*free, others).max(1),
        _ => limits.spool_bytes,
    };
    let needed = others.saturating_add(u128::from(spool));
    match free {
        Ok(free) if u128::from(free) < needed => {
            if let Some(guard) = guard {
                guard.insufficient_space();
            }
            Err(KernelError::Storage(format!(
                "insufficient staging space for direct build: need {needed} bytes, available {free} bytes"
            )))
        }
        Ok(_) => Ok(spool),
        Err(error) => {
            if let Some(guard) = guard {
                guard.unavailable_space();
            }
            static LOG: std::sync::Once = std::sync::Once::new();
            LOG.call_once(|| tracing::warn!(%error, "cannot read available staging space, continuing direct build"));
            Ok(spool)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct::DirectSpool;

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
        // The reported share leaves out the same 123 bytes and the seal.
        let shown = |free| current_share(&staging, limits.sharing_disk(), move |_| Ok(free));
        assert_eq!(shown(263), Some(50));
        assert_eq!(shown((256 << 30) + 163), Some(64 << 30));
        fs::remove_file(live.dir.join(QUOTA)).unwrap();
        assert_eq!(shown(1000), None);
        assert!(
            check(&root, limits, |_| Ok(1000), None).is_err(),
            "unknown live allowance"
        );
        drop(live);
        assert_eq!(shown(240), Some(100));
        assert!(check(&root, limits, |_| Ok(139), None).is_err());
        assert!(check(&root, limits, |_| Ok(140), None).is_ok());
        assert!(check(
            &root,
            limits,
            |_| Err(io::ErrorKind::Unsupported.into()),
            None
        )
        .is_ok());
        // Without a number the attempt gets a share of what is left.
        const GIB: u64 = 1 << 30;
        let shared = limits.sharing_disk();
        for (free, spool) in [
            (2, 1),
            (8 * GIB - 2, 4 * GIB - 1),
            (8 * GIB, 8 * GIB),
            (256 * GIB, 64 * GIB),
        ] {
            let got = check(&root, shared, |_| Ok(free + 40), None).unwrap();
            assert_eq!(got, spool, "{free}");
        }
        assert!(check(&root, shared, |_| Ok(40), None).is_err());
        let unknown = check(&root, shared, |_| Err(io::ErrorKind::Other.into()), None);
        assert_eq!(unknown.unwrap(), 100);
        let large = DirectSpoolLimits::new(1, 4096, u64::MAX)
            .unwrap()
            .with_seal_budget(1);
        assert!(check(&root, large, |_| Ok(u64::MAX), None).is_err());
        fs::remove_file(root.join("reclaim.lock")).unwrap();
        fs::remove_dir(root).unwrap();
        fs::remove_dir(&staging).unwrap();
        assert_eq!(shown(240), Some(100));
        assert!(!staging.exists(), "reading a limit creates nothing");
    }
}
