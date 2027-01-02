// SPDX-License-Identifier: Apache-2.0
//! Worker admission. Keep this ledger under the ticket lock. An offer is
//! only a snapshot. Bind takes a second reading before spending any room.
mod cgroup;
use cgroup::Reading;
use munarium_compute_wire::queue::{
    LARGE_MIN_MILLICORES, LARGE_RESERVATION_BYTES, STANDARD_MIN_MILLICORES,
    STANDARD_RESERVATION_BYTES,
};
use std::{
    env, fs, io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
type Result<T> = io::Result<T>;
fn rule(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s)
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
const MIB: u64 = 1 << 20;
const LIVE_MARGIN: u64 = 64 * MIB;
const PARENT: u64 = 256 * MIB;
const INCLUDED_CONNECTIONS: u64 = 16;
const CPU_PARENT: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Standard,
    Large,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    pub bytes: u64,
    pub millicores: u64,
    pub runs: u64,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Set {
    standard: u64,
    large: u64,
}
impl Set {
    fn field(&mut self, class: Class) -> &mut u64 {
        match class {
            Class::Standard => &mut self.standard,
            Class::Large => &mut self.large,
        }
    }
    fn add(mut self, class: Class) -> Option<Self> {
        let n = self.field(class);
        *n = n.checked_add(1)?;
        Some(self)
    }
    fn cost(self, cfg: Settings) -> Option<Cost> {
        let runs = self.standard.checked_add(self.large)?;
        // The quota is shared. The scheduler cannot enforce a larger
        // fraction for a large child than for its busy neighbours.
        let each = if self.large > 0 {
            cfg.large
        } else {
            cfg.standard
        };
        let bytes = self
            .standard
            .checked_mul(STANDARD_RESERVATION_BYTES)?
            .checked_add(self.large.checked_mul(LARGE_RESERVATION_BYTES)?)?;
        Some(Cost {
            bytes,
            millicores: runs.checked_mul(each)?,
            runs,
        })
    }
}
#[derive(Clone, Copy, Debug)]
struct Settings {
    memory: Option<u64>,
    cpu: Option<u64>,
    parallelism: Option<u64>,
    connections: u64,
    standard: u64,
    large: u64,
}
fn value(name: &str) -> Result<Option<u64>> {
    env::var_os(name)
        .map(|v| {
            v.to_str()
                .and_then(|s| s.parse().ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, name))
        })
        .transpose()
}
impl Settings {
    fn control_bytes(self) -> Result<usize> {
        // Tag, length and opaque 16-byte ID per connection, plus the
        // revision and enclosing frame. gRPC has a u32 message length.
        self.connections
            .checked_mul(18)
            .and_then(|n| n.checked_add(32))
            .and_then(|n| u32::try_from(n).ok())
            .map(|n| (n as usize).max(crate::queue::CONTROL_BYTES))
            .ok_or_else(|| rule("COMPUTE_CONNECTIONS produces an oversized Membership frame"))
    }
    fn read() -> Result<Self> {
        let s = Self {
            memory: value("COMPUTE_MEMORY_BYTES")?,
            cpu: value("COMPUTE_CPU_MILLICORES")?,
            connections: value("COMPUTE_CONNECTIONS")?.unwrap_or(INCLUDED_CONNECTIONS),
            parallelism: value("COMPUTE_PARALLELISM")?,
            standard: value("COMPUTE_STANDARD_MILLICORES")?.unwrap_or(STANDARD_MIN_MILLICORES),
            large: value("COMPUTE_LARGE_MILLICORES")?.unwrap_or(LARGE_MIN_MILLICORES),
        };
        s.control_bytes()?;
        if s.standard < STANDARD_MIN_MILLICORES
            || s.large < LARGE_MIN_MILLICORES
            || s.large < s.standard
        {
            return Err(rule("COMPUTE_STANDARD_MILLICORES must be >=500, COMPUTE_LARGE_MILLICORES >=1000 and >= standard"));
        }
        Ok(s)
    }
}
fn limit(actual: Option<u64>, specified: Option<u64>) -> Result<u64> {
    match (actual, specified) {
        (Some(a), Some(b)) if b > a => Err(invalid()),
        (_, Some(b)) => Ok(b),
        (Some(a), None) => Ok(a),
        _ => Err(invalid()),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    pub usable: Cost,
    pub reserved: Cost,
    pub clean_file_bytes: u64,
    pub pressure: bool,
    pub shrunk: bool,
    pub standard: bool,
    pub large: bool,
}
#[derive(Debug)]
struct Resources {
    usable: Cost,
    cgroup_limit: Option<u64>,
    cgroup_usage: u64,
    memory_limit: u64,
    free: u64,
    pid_room: u64,
    fd_room: u64,
    clean: u64,
    pressure: bool,
}
impl Resources {
    fn from_reading(r: Reading, cfg: Settings, fd_limit: u64, fds: u64) -> Result<Self> {
        let memory = limit(r.memory, cfg.memory)
            .map_err(|_| rule("set COMPUTE_MEMORY_BYTES at or below the cgroup limit"))?;
        let cpus = r
            .cpus
            .ok_or_else(invalid)?
            .checked_mul(1000)
            .ok_or_else(invalid)?;
        let cpu = limit(r.cpu, cfg.cpu)
            .map_err(|_| rule("set COMPUTE_CPU_MILLICORES at or below the cgroup quota"))?
            .min(cpus);
        if cfg.cpu.is_some_and(|n| n > cpus) {
            return Err(rule("COMPUTE_CPU_MILLICORES exceeds CPU affinity"));
        }
        // Long periods would consume the Ready and cleanup margins.
        if r.period_us > 100_000 {
            return Err(rule("CPU quota period exceeds 100 ms"));
        }
        let threads = cpu.div_ceil(1000).max(2);
        // Runtime + main, blocking service work and short-lived operations.
        let fixed = threads.checked_add(12).ok_or_else(invalid)?;
        let pid_budget = r.pids.unwrap_or(u64::MAX).saturating_sub(fixed) / 4;
        let extra = cfg.connections.saturating_sub(INCLUDED_CONNECTIONS);
        // Include the HTTP/2 receive window, queued replies, TLS and framing.
        // Larger membership lists occupy a decoded vector and one heap
        // allocation per ID in each queued frame. Charge four times
        // the extra encoded bytes across every connection and slot.
        let growth = (cfg.control_bytes()? - crate::queue::CONTROL_BYTES) as u64;
        let parent = growth
            .checked_mul(4 * crate::queue::BACKLOG as u64)
            .and_then(|per| per.checked_mul(cfg.connections))
            .and_then(|bytes| bytes.checked_add(PARENT + extra * 2 * MIB))
            .ok_or_else(|| rule("COMPUTE_CONNECTIONS exceeds Membership memory budget"))?;
        let fd_budget = fd_limit
            .checked_sub(96 + extra)
            .filter(|n| *n >= 8)
            .ok_or_else(|| rule("descriptor limit cannot cover COMPUTE_CONNECTIONS and one run"))?
            / 8;
        let runs = cfg
            .parallelism
            .unwrap_or(u64::MAX)
            .min(pid_budget)
            .min(fd_budget);
        Ok(Self {
            usable: Cost {
                bytes: memory.checked_sub(parent).ok_or_else(|| {
                    rule("memory must cover parent, COMPUTE_CONNECTIONS and reserve")
                })?,
                millicores: cpu
                    .checked_sub(CPU_PARENT)
                    .ok_or_else(|| rule("CPU must cover parent"))?,
                runs,
            },
            cgroup_limit: r.memory,
            cgroup_usage: r.used + r.clean,
            memory_limit: memory,
            free: r.free.unwrap_or(memory).min(memory.saturating_sub(r.used)),
            pid_room: r.pid_room.unwrap_or(u64::MAX),
            fd_room: fd_limit.saturating_sub(fds),
            clean: r.clean,
            pressure: r.pressure,
        })
    }
    fn read(cfg: Settings) -> Result<Self> {
        let mut fds = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit only writes into this stack value.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut fds) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let used = fs::read_dir("/proc/self/fd")?.try_fold(0u64, |n, fd| fd.map(|_| n + 1))?;
        Self::from_reading(
            Reading::read().map_err(|_| rule("missing or invalid process or cgroup control"))?,
            cfg,
            fds.rlim_cur,
            used,
        )
    }
}

/// A reservation is deliberately not a semaphore permit. Losing the owner
/// never makes an unconfirmed process group's room available to another job.
#[must_use]
pub struct Reservation {
    class: Class,
    quarantine: Arc<AtomicBool>,
    confirmed: bool,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.confirmed {
            self.quarantine.store(true, Ordering::Release)
        }
    }
}

pub struct Ledger {
    settings: Settings,
    initial: Cost,
    active: Set,
    quarantine: Arc<AtomicBool>,
    large: bool,
}
impl Ledger {
    pub fn discover(large: bool) -> Result<Self> {
        Self::startup(large)
            .inspect_err(|error| tracing::error!(%error,"worker capacity check failed"))
    }
    fn startup(large: bool) -> Result<Self> {
        let settings = Settings::read()?;
        let now = Resources::read(settings)?;
        let ledger = Self {
            settings,
            initial: now.usable,
            active: Set::default(),
            large,
            quarantine: Arc::default(),
        };
        let s = ledger.room(&now)?;
        if !s.standard || (large && !s.large) {
            let (profile, bytes, cpu) = if !s.standard {
                ("standard", STANDARD_RESERVATION_BYTES, settings.standard)
            } else {
                ("large", LARGE_RESERVATION_BYTES, settings.large)
            };
            tracing::error!(
                profile,
                cgroup_limit_bytes = ?now.cgroup_limit,
                cgroup_usage_bytes = now.cgroup_usage,
                clean_file_bytes = now.clean,
                memory_limit_bytes = now.memory_limit,
                free_bytes = now.free,
                required_free_bytes = bytes + LIVE_MARGIN,
                usable_bytes = now.usable.bytes,
                required_bytes = bytes,
                usable_millicores = now.usable.millicores,
                required_millicores = cpu,
                usable_runs = now.usable.runs,
                pid_room = now.pid_room,
                fd_room = now.fd_room,
                pressure = now.pressure,
                "worker startup capacity insufficient"
            );
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                if large {
                    "large profile does not fit memory, CPU, descriptors, pids or live headroom"
                } else {
                    "standard profile does not fit memory, CPU, descriptors, pids or live headroom"
                },
            ));
        }
        Ok(ledger)
    }
    /// Size the async runtime to the effective CPU budget before serving.
    pub fn runtime_threads() -> Result<usize> {
        let r = Settings::read()
            .and_then(Resources::read)
            .inspect_err(|error| tracing::error!(%error,"worker CPU check failed"))?;
        (r.usable.millicores + CPU_PARENT)
            .div_ceil(1000)
            .max(2)
            .try_into()
            .map_err(|_| invalid())
    }
    pub(crate) fn control_bytes(&self) -> Result<usize> {
        self.settings.control_bytes()
    }
    pub(crate) fn connections(&self) -> usize {
        self.settings.connections as usize
    }
    pub fn quarantined(&self) -> bool {
        self.quarantine.load(Ordering::Acquire)
    }
    pub fn snapshot(&self) -> Result<Snapshot> {
        self.room(&Resources::read(self.settings)?)
    }
    // Called under the same ticket lock as snapshot and Bind.
    pub(crate) fn report(
        &self,
        r: Snapshot,
        draining: bool,
        quarantined: bool,
    ) -> munarium_compute_wire::v2::Capacity {
        munarium_compute_wire::v2::Capacity {
            usable_bytes: r.usable.bytes,
            reserved_bytes: r.reserved.bytes,
            usable_millicores: r.usable.millicores,
            reserved_millicores: r.reserved.millicores,
            draining,
            quarantined,
            usable_runs: r.usable.runs,
            reserved_runs: r.reserved.runs,
            standard_millicores: self.settings.standard,
            large_millicores: self.settings.large,
            reserved_large: self.active.large,
            rotating: false,
        }
    }
    fn room(&self, r: &Resources) -> Result<Snapshot> {
        let usable = r.usable;
        let reserved = self.active.cost(self.settings).ok_or_else(invalid)?;
        let shrunk = usable.bytes < self.initial.bytes
            || usable.millicores < self.initial.millicores
            || usable.runs < self.initial.runs;
        let stopped = self.quarantined() || r.pressure || shrunk;
        let fits = |class| {
            let Some(next) = self
                .active
                .add(class)
                .and_then(|set| set.cost(self.settings))
            else {
                return false;
            };
            !stopped
                && next.bytes <= usable.bytes
                && next.millicores <= usable.millicores
                && next.runs <= usable.runs
                // Keep the safety margin even if the quota is also in use
                // by an ancestor. A dedicated cgroup is required.
                && next.bytes - reserved.bytes + LIVE_MARGIN <= r.free
                && r.pid_room >= 4
                && r.fd_room >= 8
        };
        Ok(Snapshot {
            usable,
            reserved,
            clean_file_bytes: r.clean,
            pressure: r.pressure,
            shrunk,
            standard: fits(Class::Standard),
            large: self.large && fits(Class::Large),
        })
    }
    pub fn reserve(&mut self, class: Class) -> Result<Reservation> {
        self.take(class, &Resources::read(self.settings)?)
    }
    fn take(&mut self, class: Class, now: &Resources) -> Result<Reservation> {
        let s = self.room(now)?;
        if !match class {
            Class::Standard => s.standard,
            Class::Large => s.large,
        } {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.active = self.active.add(class).ok_or_else(invalid)?;
        Ok(Reservation {
            class,
            quarantine: self.quarantine.clone(),
            confirmed: false,
        })
    }
    /// Only after the task has reaped its group and discarded its buffers.
    /// An unused Ready can also be released once its stream has closed.
    pub fn release(&mut self, mut hold: Reservation) -> Result<()> {
        if !Arc::ptr_eq(&hold.quarantine, &self.quarantine) {
            return Err(invalid());
        }
        let n = self.active.field(hold.class);
        *n = n.checked_sub(1).ok_or_else(invalid)?;
        hold.confirmed = true;
        Ok(())
    }
}

/// Configure before creating the runtime. Large uploads must return their
/// pages on free instead of raising glibc's adaptive per-arena threshold.
pub fn prepare_allocator() -> Result<()> {
    #[cfg(target_env = "gnu")]
    // SAFETY: called during single-threaded worker startup, with a positive threshold.
    if unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) } == 0 {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Class::*;
    fn fixture(mib: u64, cpu: u64) -> (Ledger, Resources) {
        let settings = Settings {
            cpu: None,
            memory: None,
            parallelism: None,
            connections: INCLUDED_CONNECTIONS,
            standard: 500,
            large: 1000,
        };
        let reading = Reading {
            memory: Some(mib * MIB),
            cpu: Some(cpu),
            cpus: Some(12),
            ..Reading::default()
        };
        let now = Resources::from_reading(reading, settings, 1024, 10).unwrap();
        (
            Ledger {
                settings,
                active: Set::default(),
                initial: now.usable,
                large: true,
                quarantine: Arc::default(),
            },
            now,
        )
    }
    #[test]
    fn boundaries() {
        for (memory, cpu, classes) in [
            (576, 750, &[Standard][..]),
            (896, 1250, &[Standard, Standard]),
            (1600, 1250, &[Large]),
            (1920, 2250, &[Standard, Large]),
            (1920, 2250, &[Large, Standard]),
            (3264, 3250, &[Large, Large, Standard]),
        ] {
            for (m, c, pass) in [
                (memory - 1, cpu, false),
                (memory, cpu - 1, false),
                (memory, cpu, true),
                (memory + 1, cpu + 1, true),
            ] {
                let (mut l, r) = fixture(m, c);
                let mut held = Vec::new();
                for class in classes {
                    if let Ok(t) = l.take(*class, &r) {
                        held.push(t)
                    }
                }
                assert_eq!(held.len() == classes.len(), pass, "{m} {c}");
                while let Some(h) = held.pop() {
                    l.release(h).unwrap()
                }
                assert_eq!(l.room(&r).unwrap().reserved, Cost::default());
            }
        }
    }
    #[test]
    fn holds_survive_panics_and_shrink() {
        let (mut l, mut r) = fixture(4096, 4000);
        let hold = l.take(Large, &r).unwrap();
        assert!(std::panic::catch_unwind(|| {
            let _hold = hold;
            panic!("forced")
        })
        .is_err());
        assert!(l.quarantined() && !l.room(&r).unwrap().standard);
        assert_eq!(l.room(&r).unwrap().reserved.runs, 1);
        let (l, _) = fixture(4096, 4000);
        r.usable.bytes -= 1;
        assert!(!l.room(&r).unwrap().standard);
        r.usable.bytes += 1;
        r.pressure = true;
        assert!(!l.room(&r).unwrap().standard);
        r.pressure = false;
        r.free = 383 * MIB;
        assert!(!l.room(&r).unwrap().standard);
        r.free += MIB;
        for (p, f, ok) in [(3, 8, false), (4, 7, false), (4, 8, true)] {
            r.pid_room = p;
            r.fd_room = f;
            assert_eq!(l.room(&r).unwrap().standard, ok)
        }
    }
    #[test]
    fn reports_the_ledger_ceiling_and_mixed_charges() {
        let (mut ledger, mut r) = fixture(8192, 8000);
        ledger.settings.standard = 750;
        ledger.settings.large = 1500;
        r.usable.runs = 2;
        ledger.initial = r.usable;
        let a = ledger.take(Standard, &r).unwrap();
        let b = ledger.take(Large, &r).unwrap();
        let room = ledger.room(&r).unwrap();
        let c = ledger.report(room, false, false);
        assert!(!room.standard && !room.large);
        assert_eq!(
            (c.usable_runs, c.reserved_runs, c.reserved_large),
            (2, 2, 1)
        );
        assert_eq!(
            (
                c.standard_millicores,
                c.large_millicores,
                c.reserved_millicores
            ),
            (750, 1500, 3000)
        );
        ledger.release(b).unwrap();
        ledger.release(a).unwrap();
    }
    #[test]
    fn ceilings() {
        assert!(limit(None, None).is_err());
        assert_eq!(limit(None, Some(9)).unwrap(), 9);
        assert!(limit(Some(8), Some(9)).is_err());
        let (mut l, r) = fixture(4096, 4000);
        let active: Vec<_> = (0..3).map(|_| l.take(Standard, &r).unwrap()).collect();
        assert!(!l.room(&r).unwrap().large);
        let mut active = active;
        l.release(active.pop().unwrap()).unwrap();
        let big = l.take(Large, &r).unwrap();
        assert_eq!(l.room(&r).unwrap().reserved.millicores, 3000);
        l.release(big).unwrap();
        assert_eq!(l.room(&r).unwrap().reserved.millicores, 1000);
        for h in active {
            l.release(h).unwrap()
        }
        assert!(Set {
            standard: u64::MAX,
            large: 1
        }
        .cost(l.settings)
        .is_none());
    }
}
