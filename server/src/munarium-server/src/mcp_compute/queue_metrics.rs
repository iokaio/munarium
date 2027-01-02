// SPDX-License-Identifier: Apache-2.0
//! Queue-wide demand for the worker HPA. Scraping never waits for PostgreSQL.
use super::Registry;
use crate::state::AppState;
use munarium_compute_wire::{
    queue::{
        LARGE_MIN_MILLICORES as LC, LARGE_RESERVATION_BYTES as LB, STANDARD_MIN_MILLICORES as SC,
        STANDARD_RESERVATION_BYTES as SB,
    },
    v2::Capacity,
};
use munarium_store_pg::compute::queue_metrics::{load, QueueLoad};
use std::{
    collections::HashMap,
    fmt::Write,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{self, Instant, MissedTickBehavior};
use uuid::Uuid;

const REFRESH: Duration = Duration::from_secs(5);
const MAX_AGE: Duration = Duration::from_secs(15);
type Samples = HashMap<Uuid, (Capacity, Instant)>;

#[derive(Default)]
pub(super) struct Gauges(Mutex<Option<Arc<Snapshot>>>);

struct Snapshot {
    start: Instant,
    timestamp: f64,
    members: HashMap<Uuid, Limits>,
    waiting: u128,
    claimed: u128,
    sealed: u128,
    cleanup: u128,
    oldest: f64,
    usable: Cost,
    reserved: Cost,
    desired: Option<u128>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Cost {
    bytes: u128,
    cpu: u128,
}

impl Cost {
    fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.cpu += other.cpu;
    }
}

// Bind uses the same CPU charge for every run sharing a worker with a
// large program. The independent run ceiling covers pids, fds and the
// operator's parallelism setting even when memory and CPU are plentiful.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Limits {
    unit: Cost,
    runs: u128,
    standard: u128,
    large: u128,
}

impl Limits {
    fn read(c: Capacity) -> Option<Self> {
        let limits = Self {
            unit: Cost {
                bytes: c.usable_bytes.into(),
                cpu: c.usable_millicores.into(),
            },
            runs: c.usable_runs.into(),
            standard: c.standard_millicores.into(),
            large: c.large_millicores.into(),
        };
        // Old workers omit these fields. Never substitute an unbounded pool.
        if c.unsealed_limit().is_err()
            || c.usable_runs == 0
            || c.standard_millicores < SC
            || c.standard_millicores > c.usable_millicores
            || c.large_millicores < LC.max(c.standard_millicores)
            || c.reserved_large > c.reserved_runs
            || c.reserved_runs > c.usable_runs
        {
            return None;
        }
        let used = limits.jobs(
            (c.reserved_runs - c.reserved_large).into(),
            c.reserved_large.into(),
        );
        (used.bytes == c.reserved_bytes as u128 && used.cpu == c.reserved_millicores as u128)
            .then_some(limits)
    }

    fn jobs(self, standard: u128, large: u128) -> Cost {
        Cost {
            bytes: standard * SB as u128 + large * LB as u128,
            cpu: (standard + large) * if large > 0 { self.large } else { self.standard },
        }
    }

    fn fits(self, s: u128, l: u128) -> bool {
        let cost = self.jobs(s, l);
        s + l <= self.runs && cost.bytes <= self.unit.bytes && cost.cpu <= self.unit.cpu
    }

    fn standard_slots(self) -> u128 {
        self.runs
            .min(self.unit.cpu / self.standard)
            .min(self.unit.bytes / SB as u128)
    }

    fn desired(self, demand: Cost, standard: u128, large: u128) -> Option<u128> {
        let by_cpu = demand.cpu.checked_mul(10)?.div_ceil(7 * self.unit.cpu);
        let by_memory = (10 * demand.bytes).div_ceil(7 * self.unit.bytes);
        let by_runs = (10 * (standard + large)).div_ceil(7 * self.runs);
        let standard_slots = self.standard_slots();
        let mixed_slots = self.runs.min(self.unit.cpu / self.large);
        let large_slots = mixed_slots.min(self.unit.bytes / LB as u128);
        if large != 0 && large_slots == 0 {
            return None;
        }
        // Pack large programs first. Count spare places on each full
        // worker and on the last, partly filled worker separately.
        let full = large / large_slots.max(1);
        let tail = large % large_slots.max(1);
        let spare =
            |n: u128| ((self.unit.bytes - n * LB as u128) / SB as u128).min(mixed_slots - n);
        let free = full * spare(large_slots) + if tail == 0 { 0 } else { spare(tail) };
        let packed =
            full + u128::from(tail != 0) + standard.saturating_sub(free).div_ceil(standard_slots);
        Some(by_cpu.max(by_memory).max(by_runs).max(packed))
    }
}

// DNS refreshes every three seconds. A worker reports capacity every
// quarter second, and a boot lease expires after three seconds.
fn current(expected: Option<(usize, Instant)>, samples: &Samples, now: Instant) -> bool {
    expected.is_some_and(|(count, at)| {
        count > 0 && count == samples.len() && now.duration_since(at) < Duration::from_secs(6)
    }) && samples.values().all(|(c, at)| {
        now.duration_since(*at) < Duration::from_secs(3) && Limits::read(*c).is_some()
    })
}

fn calculate(
    rows: Vec<QueueLoad>,
    samples: &Samples,
    start: Instant,
    timestamp: f64,
) -> Option<Snapshot> {
    let mut members = HashMap::new();
    let mut usable = Cost::default();
    let mut reserved = Cost::default();
    let mut demand = Cost::default();
    let mut unit = Limits::read(samples.values().next()?.0)?;
    let (mut standard, mut large) = (0, 0);
    let (mut claimed, mut sealed, mut cleanup) = (0, 0, 0);
    let (mut spare_s, mut spare_l) = (false, false);
    let mut same_size = true;
    let mut all_large = true;
    let mut waiting = QueueLoad::default();
    for row in rows {
        let Some(id) = row.worker else {
            waiting = row;
            continue;
        };
        let capable = row.large_capable?;
        let c = samples.get(&id)?.0;
        let limits = Limits::read(c)?;
        if members.insert(id, limits).is_some() {
            return None;
        }
        // Different pid or descriptor ceilings above the number of jobs
        // that fit cannot change packing. Use the tightest raw ceiling
        // for the utilization target, independent of iteration order.
        same_size &= unit.unit == limits.unit
            && unit.standard == limits.standard
            && unit.large == limits.large
            && unit.standard_slots() == limits.standard_slots();
        unit.runs = unit.runs.min(limits.runs);
        all_large &= capable;
        usable.add(limits.unit);
        reserved.add(Cost {
            bytes: c.reserved_bytes.into(),
            cpu: c.reserved_millicores.into(),
        });
        claimed += row.claimed as u128;
        sealed += row.sealed as u128;
        cleanup += row.cleanup as u128;
        // The database can lead Bind or lag cleanup. Take the larger
        // count per boot and profile, never sum two views of a claim.
        let s = (row.standard as u128).max((c.reserved_runs - c.reserved_large).into());
        let l = (row.large as u128).max(c.reserved_large.into());
        standard += s;
        large += l;
        demand.add(limits.jobs(s, l));
        spare_s |= limits.fits(s + 1, l);
        spare_l |= capable && limits.fits(s, l + 1);
    }
    if members.len() != samples.len() {
        return None;
    }
    let s = waiting.standard as u128;
    let l = waiting.large as u128;
    // Waiting work does not yet have neighbours.
    demand.add(unit.jobs(s, 0));
    demand.add(unit.jobs(0, l));
    let exhausted =
        (waiting.oldest_standard > 1.0 && !spare_s) || (waiting.oldest_large > 1.0 && !spare_l);
    let desired = if same_size && (large + l == 0 || all_large) {
        unit.desired(demand, standard + s, large + l).map(|n| {
            if exhausted {
                n.max(members.len() as u128 + 1)
            } else {
                n
            }
        })
    } else {
        // Operators can run unlike workers manually, but a replica of
        // unknown size is not a meaningful autoscaling unit.
        None
    };
    Some(Snapshot {
        start,
        timestamp,
        members,
        waiting: s + l,
        claimed,
        sealed,
        cleanup,
        oldest: waiting.oldest_standard.max(waiting.oldest_large),
        usable,
        reserved,
        desired,
    })
}

async fn snapshot(reg: &Registry) -> Option<Snapshot> {
    let start = Instant::now();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    let rows = load(&reg.pool, reg.owner.queue).await.ok()?;
    let expected = *reg.expected.lock().ok()?;
    let samples = reg.samples.lock().ok()?;
    if !current(expected, &samples, Instant::now()) {
        return None;
    }
    calculate(rows, &samples, start, timestamp)
}

/// Owned by the registry supervisor, which drops this future at boot change.
/// A failed read clears the previous value instead of refreshing its age.
pub(super) async fn refresh(reg: Arc<Registry>) {
    let mut tick = time::interval(REFRESH);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let value = time::timeout(Duration::from_secs(1), snapshot(&reg))
            .await
            .ok()
            .flatten()
            .map(Arc::new);
        if let Ok(mut cache) = reg.gauges.0.lock() {
            *cache = value;
        }
    }
}

fn visible(
    view: &Snapshot,
    expected: Option<(usize, Instant)>,
    samples: &Samples,
    now: Instant,
) -> bool {
    now.duration_since(view.start) < MAX_AGE
        && current(expected, samples, now)
        && view.members.len() == samples.len()
        && samples
            .iter()
            .all(|(id, (c, _))| view.members.get(id) == Limits::read(*c).as_ref())
}

fn cached(reg: &Registry) -> Option<Arc<Snapshot>> {
    let view = reg.gauges.0.lock().ok()?.clone()?;
    let expected = *reg.expected.lock().ok()?;
    let samples = reg.samples.lock().ok()?;
    visible(&view, expected, &samples, Instant::now()).then_some(view)
}

pub(crate) fn render(state: &AppState, out: &mut String) {
    let Some(owner) = state.mcp.queue.get() else {
        return;
    };
    let registry = owner.borrow().clone();
    let view = registry.as_deref().and_then(cached);
    emit(view.as_deref(), out);
}

fn emit(view: Option<&Snapshot>, out: &mut String) {
    fn gauge(out: &mut String, name: &str, value: impl std::fmt::Display) {
        let _ = writeln!(
            out,
            "# TYPE munarium_compute_{name} gauge\nmunarium_compute_{name} {value}"
        );
    }
    gauge(out, "coverage_complete", u8::from(view.is_some()));
    let Some(v) = view else { return };
    gauge(out, "sample_timestamp_seconds", v.timestamp);
    gauge(out, "queue_waiting", v.waiting);
    gauge(out, "queue_claimed", v.claimed);
    gauge(out, "queue_sealed", v.sealed);
    gauge(out, "queue_cleanup", v.cleanup);
    gauge(out, "queue_oldest_seconds", v.oldest);
    gauge(out, "workers_connected", v.members.len());
    gauge(out, "worker_usable_bytes", v.usable.bytes);
    gauge(out, "worker_reserved_bytes", v.reserved.bytes);
    gauge(out, "worker_usable_millicores", v.usable.cpu);
    gauge(out, "worker_reserved_millicores", v.reserved.cpu);
    if let Some(desired) = v.desired {
        gauge(out, "desired_workers", desired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(id: Uuid, large: i64) -> QueueLoad {
        QueueLoad {
            worker: Some(id),
            large_capable: Some(true),
            large,
            claimed: large,
            ..Default::default()
        }
    }

    #[test]
    fn count_a_claim_once_and_pack_whole_jobs() {
        let now = Instant::now();
        let id = Uuid::new_v4();
        let mut c = Capacity {
            usable_bytes: 2 * LB - 1,
            usable_millicores: 4000,
            usable_runs: 64,
            reserved_runs: 1,
            reserved_large: 1,
            standard_millicores: SC,
            large_millicores: LC,
            reserved_bytes: LB,
            reserved_millicores: LC,
            ..Default::default()
        };
        let samples = HashMap::from([(id, (c, now))]);
        let waiting = QueueLoad {
            large: 3,
            ..Default::default()
        };
        let v = calculate(vec![worker(id, 1), waiting], &samples, now, 42.0).unwrap();
        // At 70% the aggregate bytes would ask for three workers. Each
        // worker is one byte short of fitting a second large program.
        assert_eq!(v.desired, Some(4));
        assert_eq!((v.claimed, v.waiting, v.reserved.bytes), (1, 3, LB.into()));
        c.usable_millicores = 1500;
        let samples = HashMap::from([(id, (c, now))]);
        let v = calculate(vec![worker(id, 1)], &samples, now, 42.0).unwrap();
        assert_eq!(v.desired, Some(1));
        let mut text = String::new();
        emit(Some(&v), &mut text);
        assert!(text.contains("munarium_compute_desired_workers 1\n"));
        let waiting = QueueLoad {
            standard: 1,
            oldest_standard: 1.1,
            ..Default::default()
        };
        let v = calculate(vec![worker(id, 1), waiting], &samples, now, 42.0).unwrap();
        assert_eq!(v.desired, Some(2));
    }

    #[test]
    fn full_workers_cannot_shrink_on_spare_bytes_and_cpu() {
        let now = Instant::now();
        let mut samples = HashMap::new();
        let mut rows = vec![QueueLoad {
            standard: 10,
            ..Default::default()
        }];
        for _ in 0..10 {
            let id = Uuid::new_v4();
            let c = Capacity {
                usable_bytes: 8 << 30,
                usable_millicores: 8000,
                usable_runs: 2,
                reserved_bytes: 2 * SB,
                reserved_millicores: 1500,
                reserved_runs: 2,
                standard_millicores: 750,
                large_millicores: 1500,
                ..Default::default()
            };
            samples.insert(id, (c, now));
            rows.push(QueueLoad {
                standard: 2,
                sealed: 2,
                ..worker(id, 0)
            });
        }
        let v = calculate(rows, &samples, now, 42.0).unwrap();
        assert_eq!(v.desired, Some(22));
        assert_eq!(v.sealed, 20);
    }

    #[test]
    fn compare_effective_places_but_charge_the_smallest_run_ceiling() {
        let now = Instant::now();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let target = |runs| {
            let c = Capacity {
                usable_bytes: 8 << 30,
                usable_millicores: 1999,
                usable_runs: 100,
                standard_millicores: SC,
                large_millicores: LC,
                ..Default::default()
            };
            let samples = HashMap::from([
                (a, (c, now)),
                (
                    b,
                    (
                        Capacity {
                            usable_runs: runs,
                            ..c
                        },
                        now,
                    ),
                ),
            ]);
            let waiting = QueueLoad {
                standard: 5,
                ..Default::default()
            };
            calculate(
                vec![worker(a, 0), worker(b, 0), waiting],
                &samples,
                now,
                42.0,
            )
            .unwrap()
            .desired
        };
        // CPU fits three jobs. Five jobs need two workers by CPU, but
        // three at 70 percent of a three-run ceiling.
        assert_eq!(target(100), Some(2));
        assert_eq!(target(3), Some(3));
        assert_eq!(target(2), None);
    }

    #[test]
    fn missing_worker_suppresses_the_cached_target() {
        let now = Instant::now();
        let id = Uuid::new_v4();
        let c = Capacity {
            usable_runs: 64,
            standard_millicores: SC,
            large_millicores: LC,
            usable_bytes: LB,
            usable_millicores: LC,
            ..Default::default()
        };
        let mut samples = HashMap::from([(id, (c, now))]);
        let view = calculate(vec![worker(id, 0)], &samples, now, 42.0).unwrap();
        let expected = Some((1, now));
        assert!(visible(&view, expected, &samples, now));
        assert!(!visible(&view, Some((2, now)), &samples, now));
        samples.get_mut(&id).unwrap().0.usable_runs = 0;
        assert!(!visible(&view, expected, &samples, now));
        samples.clear();
        samples.insert(Uuid::new_v4(), (c, now));
        let mut text = String::new();
        emit(
            visible(&view, expected, &samples, now).then_some(&view),
            &mut text,
        );
        assert!(text.contains("munarium_compute_coverage_complete 0\n"));
        assert!(!text.contains("desired_workers"));
        assert!(!text.contains("sample_timestamp_seconds"));
    }
}
