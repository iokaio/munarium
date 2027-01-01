// SPDX-License-Identifier: Apache-2.0
//! Resolve each controller independently. In a hybrid hierarchy a v1
//! membership takes precedence over the unified mount for that controller.
use super::{invalid, Result};
use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

#[derive(Default, Debug)]
pub(super) struct Reading {
    pub memory: Option<u64>,
    pub cpu: Option<u64>,
    pub cpus: Option<u64>,
    pub pids: Option<u64>,
    pub pid_room: Option<u64>,
    pub free: Option<u64>,
    pub clean: u64,
    pub used: u64,
    pub pressure: bool,
    pub period_us: u64,
}

fn lower(current: &mut Option<u64>, value: u64) {
    *current = Some(current.unwrap_or(value).min(value));
}

fn number(text: &str) -> Result<u64> {
    text.trim().parse().map_err(|_| invalid())
}

fn optional(dir: &Path, name: &str) -> Result<Option<String>> {
    match fs::read_to_string(dir.join(name)) {
        Ok(s) => Ok(Some(s)),
        Err(e)
            if e.kind() == ErrorKind::NotFound
                || (name == "memory.pressure" && e.raw_os_error() == Some(libc::EOPNOTSUPP)) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn unescape(field: &str) -> Result<PathBuf> {
    let p = field
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\");
    if !p.starts_with('/') || p.split('/').any(|s| matches!(s, ".." | ".")) {
        return Err(invalid());
    }
    Ok(p.into())
}

struct Mount {
    dir: PathBuf,
    root: PathBuf,
    unified: bool,
}

fn locate(proc: &str, mounts: &str, name: &str) -> Result<Mount> {
    let mut unified = None;
    let mut legacy = None;
    for line in proc.lines() {
        let mut fields = line.splitn(3, ':');
        let id = fields.next().ok_or_else(invalid)?;
        let keys = fields.next().ok_or_else(invalid)?;
        let path = fields.next().ok_or_else(invalid)?;
        let target = if keys.split(',').any(|k| k == name) {
            &mut legacy
        } else if id == "0" && keys.is_empty() {
            &mut unified
        } else {
            continue;
        };
        if !path.starts_with('/')
            || path.split('/').any(|s| matches!(s, "." | ".."))
            || target.replace(Path::new(path)).is_some()
        {
            return Err(invalid());
        }
    }
    let v2 = legacy.is_none();
    let path = legacy.or(unified).ok_or_else(invalid)?;
    let mut found: Option<Mount> = None;
    for line in mounts.lines() {
        let (pre, post) = line.split_once(" - ").ok_or_else(invalid)?;
        let mut parts = post.split_whitespace();
        if parts.next() != Some(if v2 { "cgroup2" } else { "cgroup" }) {
            continue;
        }
        if !v2
            && !parts
                .nth(1)
                .ok_or_else(invalid)?
                .split(',')
                .any(|k| k == name)
        {
            continue;
        }
        let mut fields = pre.split_whitespace().skip(3);
        let base = unescape(fields.next().ok_or_else(invalid)?)?;
        let root = unescape(fields.next().ok_or_else(invalid)?)?;
        let Ok(relative) = path.strip_prefix(&base) else {
            continue;
        };
        let dir = root.join(relative);
        // Prefer the mount exposing the largest number of ancestors.
        if found.as_ref().is_none_or(|m| {
            m.dir
                .ancestors()
                .take_while(|p| p.starts_with(&m.root))
                .count()
                <= relative.components().count()
        }) {
            found = Some(Mount {
                dir,
                root,
                unified: v2,
            });
        }
    }
    found.ok_or_else(invalid)
}

fn count_cpus(s: &str) -> Result<u64> {
    let mut next = 0u64;
    let mut count = 0u64;
    for range in s.trim().split(',') {
        let (a, b) = range.split_once('-').unwrap_or((range, range));
        let (a, b) = (number(a)?, number(b)?);
        if a < next || b < a {
            return Err(invalid());
        }
        next = b.checked_add(1).ok_or_else(invalid)?;
        count = count.checked_add(next - a).ok_or_else(invalid)?;
    }
    Ok(count)
}

fn clean_file(stat: &str, v2: bool) -> Result<u64> {
    let field = |key: &str| -> Result<Option<u64>> {
        let name = if v2 {
            key.to_owned()
        } else {
            format!("total_{key}")
        };
        let mut matches = stat
            .lines()
            .filter_map(|s| s.split_once(' '))
            .filter(|(k, _)| *k == name);
        let value = matches.next().map(|(_, v)| number(v)).transpose()?;
        if matches.next().is_some() {
            return Err(invalid());
        }
        Ok(value)
    };
    // Missing breakdown or ambiguous accounting earns no credit.
    let Some(mut clean) = field("inactive_file")? else {
        return Ok(0);
    };
    for key in [
        if v2 { "file_dirty" } else { "dirty" },
        if v2 { "file_writeback" } else { "writeback" },
        "shmem",
        "unevictable",
        if v2 { "file_mapped" } else { "mapped_file" },
    ] {
        let Some(v) = field(key)? else { return Ok(0) };
        clean = clean.saturating_sub(v);
    }
    Ok(clean)
}

impl Reading {
    fn memory(&mut self, d: &Path, v2: bool, leaf: bool) -> Result<()> {
        let limit = if v2 {
            "memory.max"
        } else {
            "memory.limit_in_bytes"
        };
        let Some(limit) = optional(d, limit)? else {
            if v2
                && optional(d, "memory.current")?.is_none()
                && optional(d, "memory.high")?.is_none()
            {
                return Ok(());
            }
            return Err(invalid());
        };
        let high = if v2 {
            fs::read_to_string(d.join("memory.high"))?
        } else {
            "max".into()
        };
        let mut effective = None;
        for text in std::iter::once(&limit).chain(v2.then_some(&high)) {
            if v2 && text.trim() == "max" {
                continue;
            }
            let value = number(text)?;
            if !v2 && value >= (i64::MAX as u64 & !65535) {
                continue;
            }
            lower(&mut effective, value);
        }
        let usage = number(&fs::read_to_string(d.join(if v2 {
            "memory.current"
        } else {
            "memory.usage_in_bytes"
        }))?)?;
        let clean = clean_file(&fs::read_to_string(d.join("memory.stat"))?, v2)?.min(usage);
        if leaf {
            self.clean = clean;
            self.used = usage - clean;
        }
        if let Some(bytes) = effective {
            lower(&mut self.memory, bytes);
            lower(&mut self.free, bytes.saturating_sub(usage - clean));
        }
        if v2 {
            if let Some(psi) = optional(d, "memory.pressure")? {
                let avg = psi
                    .lines()
                    .find_map(|s| s.strip_prefix("full avg10="))
                    .and_then(|s| s.split_whitespace().next())
                    .ok_or_else(invalid)?
                    .parse::<f64>()
                    .map_err(|_| invalid())?;
                if !(0.0..=100.0).contains(&avg) {
                    return Err(invalid());
                }
                // One percent means roughly a full 100 ms CPU period lost
                // to memory stalls over the last ten seconds.
                self.pressure |= avg >= 1.0;
            }
        }
        Ok(())
    }
    fn cpu(&mut self, d: &Path, v2: bool) -> Result<()> {
        let (quota, period) = if v2 {
            let Some(line) = optional(d, "cpu.max")? else {
                return Ok(());
            };
            let mut fields = line.split_whitespace();
            let quota = fields.next().ok_or_else(invalid)?;
            let period = number(fields.next().ok_or_else(invalid)?)?;
            if fields.next().is_some() {
                return Err(invalid());
            }
            (quota.to_owned(), period)
        } else {
            (
                fs::read_to_string(d.join("cpu.cfs_quota_us"))?
                    .trim()
                    .to_owned(),
                number(&fs::read_to_string(d.join("cpu.cfs_period_us"))?)?,
            )
        };
        if period == 0 {
            return Err(invalid());
        }
        if quota == if v2 { "max" } else { "-1" } {
            return Ok(());
        }
        self.period_us = self.period_us.max(period);
        lower(
            &mut self.cpu,
            number(&quota)?.checked_mul(1000).ok_or_else(invalid)? / period,
        );
        Ok(())
    }

    fn scan(proc: &str, mounts: &str) -> Result<Self> {
        let mut r = Self::default();
        for name in ["cpu", "memory", "cpuset", "pids"] {
            let m = locate(proc, mounts, name)?;
            for d in m.dir.ancestors().take_while(|d| d.starts_with(&m.root)) {
                if !d.is_dir() {
                    return Err(invalid());
                }
                match name {
                    "cpu" => r.cpu(d, m.unified)?,
                    "memory" => r.memory(d, m.unified, d == m.dir)?,
                    "cpuset" => {
                        let set = optional(
                            d,
                            if m.unified {
                                "cpuset.cpus.effective"
                            } else {
                                "cpuset.effective_cpus"
                            },
                        )?;
                        if let Some(s) = set {
                            lower(&mut r.cpus, count_cpus(&s)?)
                        } else if !m.unified {
                            lower(
                                &mut r.cpus,
                                count_cpus(&fs::read_to_string(d.join("cpuset.cpus"))?)?,
                            )
                        }
                    }
                    _ => {
                        let max = optional(d, "pids.max")?;
                        if let Some(s) = max {
                            let used = number(&fs::read_to_string(d.join("pids.current"))?)?;
                            if s.trim() != "max" {
                                let n = number(&s)?;
                                lower(&mut r.pids, n);
                                lower(&mut r.pid_room, n.saturating_sub(used));
                            }
                        } else if !m.unified && d != m.root {
                            return Err(invalid());
                        }
                    }
                }
            }
        }
        Ok(r)
    }

    pub fn read() -> Result<Self> {
        let proc = fs::read_to_string("/proc/self/cgroup")?;
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let mut r = Self::scan(&proc, &mounts)?;
        let status = fs::read_to_string("/proc/thread-self/status")?;
        lower(
            &mut r.cpus,
            count_cpus(
                status
                    .lines()
                    .find_map(|s| s.strip_prefix("Cpus_allowed_list:"))
                    .ok_or_else(invalid)?,
            )?,
        );
        if proc != fs::read_to_string("/proc/self/cgroup")? {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(r)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::write;
    #[test]
    fn nested_and_hybrid() {
        let root = tempfile::tempdir().unwrap();
        let d = root.path();
        let child = d.join("child");
        fs::create_dir(&child).unwrap();
        let mounts = format!("1 1 0:1 /prefix {} rw - cgroup2 cgroup rw", d.display());
        for dir in [d, &child] {
            for (key,val) in [("memory.max","max"),("memory.high","2000"),("memory.current","1200"),("memory.stat","inactive_file 500\nfile_dirty 10\nfile_writeback 20\nshmem 100\nunevictable 40\nfile_mapped 30"),("cpu.max","max 100000"),("pids.max","64"),("pids.current","20"),("cpuset.cpus.effective","0-1,4")]{
                write(dir.join(key),val).unwrap()
            }
        }
        write(d.join("cpu.max"), "199999 100000").unwrap();
        write(child.join("cpu.max"), "200000 100000").unwrap();
        write(d.join("memory.max"), "1600").unwrap();
        let proc = "0::/prefix/child";
        let r = Reading::scan(proc, &mounts).unwrap();
        assert_eq!((r.memory, r.free, r.clean), (Some(1600), Some(700), 300));
        assert_eq!((r.cpu, r.cpus, r.pid_room), (Some(1999), Some(3), Some(44)));
        let both = format!(
            "{mounts}\n2 1 0:2 /here {} ro - cgroup cgroup rw,cpu,cpuacct,memory,pids,cpuset",
            d.display()
        );
        for (key, val) in [
            ("memory.limit_in_bytes", "1024"),
            ("memory.usage_in_bytes", "256"),
            ("cpu.cfs_period_us", "100000"),
            ("cpu.cfs_quota_us", "150000"),
            ("cpuset.cpus", "2-4"),
        ] {
            write(d.join(key), val).unwrap()
        }
        let hybrid = Reading::scan("0::/prefix/child\n4:cpu,cpuacct:/here", &both).unwrap();
        assert_eq!((hybrid.cpu, hybrid.memory), (Some(1500), Some(1600)));
        let v1 = Reading::scan("4:cpu,cpuacct,memory,pids,cpuset:/here", &both).unwrap();
        assert_eq!((v1.cpu, v1.free, v1.clean), (Some(1500), Some(768), 0));
        write(child.join("memory.pressure"), "full avg10=0.12 avg60=0.00").unwrap();
        assert!(!Reading::scan(proc, &mounts).unwrap().pressure);
        write(child.join("memory.pressure"), "full avg10=1.00 avg60=0.00").unwrap();
        assert!(Reading::scan(proc, &mounts).unwrap().pressure);
        fs::remove_file(d.join("pids.max")).unwrap();
        let v1 = Reading::scan("4:cpu,cpuacct,memory,pids,cpuset:/here", &both).unwrap();
        assert_eq!(v1.pids, None);
        fs::remove_file(child.join("pids.max")).unwrap();
        assert!(Reading::scan("0::/prefix/child\n4:pids:/here/child", &both).is_err());
        fs::remove_file(child.join("memory.current")).unwrap();
        assert!(Reading::scan(proc, &mounts).is_err());
        assert!(Reading::scan("0::/prefix/../x", &mounts).is_err());
    }
    #[test]
    fn malformed_data() {
        for bad in ["", "0,0", "4-2", "0-18446744073709551615", "2-6,4"] {
            assert!(count_cpus(bad).is_err())
        }
        assert!(clean_file("inactive_file 9\ninactive_file 4", true).is_err());
        assert_eq!(clean_file("inactive_file 200", true).unwrap(), 0);
        assert_eq!(clean_file("total_inactive_file 70\ntotal_dirty 2\ntotal_writeback 6\ntotal_mapped_file 4\ntotal_shmem 5\ntotal_unevictable 3",false).unwrap(),50);
    }
}
