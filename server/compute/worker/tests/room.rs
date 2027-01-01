// SPDX-License-Identifier: Apache-2.0
//! Run the named check in a fresh, limited Linux container. See README.
#![cfg(target_os = "linux")]
#![allow(dead_code)]
mod common;
use munarium_compute_wire::{
    v2::{done::Outcome, Done},
    MAX_REPLY_BYTES,
};
use prost::Message;
use std::{
    fs,
    io::{Read, Write},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};
use worker::capacity::{prepare_allocator, Class, Ledger};

fn sample(pid: u32, peak: &mut [u64; 6]) {
    let text = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    for (field, value) in [
        "VmData:", "VmStk:", "VmPTE:", "RssAnon:", "RssFile:", "VmHWM:",
    ]
    .iter()
    .zip(peak)
    {
        if let Some(line) = text.lines().find_map(|s| s.strip_prefix(field)) {
            *value = (*value).max(line.split_whitespace().next().unwrap().parse().unwrap())
        }
    }
}
fn input(large: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    #[cfg(feature = "test-engine")]
    let (program, open, table) = {
        let program = b"memory";
        let mut o = common::open(program, b"");
        if large {
            o.profile = engine::LARGE.name.into()
        }
        (
            program.to_vec(),
            o,
            vec![1; if large { 256 << 20 } else { 32 << 20 }],
        )
    };
    #[cfg(not(feature = "test-engine"))]
    let (program, open, table) = {
        let program=b"rows => {const a=new Uint8Array(67108864); let n=0; for(;;){n=(n*1664525+1013904223)&67108863; a[n]++}}";
        let (o, t) = if large {
            common::large(program, 256 << 20, 1_000_000)
        } else {
            common::padded(program, 32 << 20, 100_000)
        };
        (program.to_vec(), o, t)
    };
    (program, open.encode_to_vec(), table)
}

fn measure(large: bool, all: Arc<Barrier>) -> bool {
    let p = if large {
        &engine::LARGE
    } else {
        &engine::STANDARD
    };
    let (program, header, table) = input(large);
    all.wait();
    let start = Instant::now();
    let mut command = Command::new(env!("CARGO_BIN_EXE_worker"));
    command
        .env_clear()
        .args(["child", p.name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .current_dir("/");
    // SAFETY: only the async-signal-safe resource calls run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            for (resource, limit) in [
                (libc::RLIMIT_DATA, p.process_bytes),
                (libc::RLIMIT_STACK, 8 << 20),
                (libc::RLIMIT_CORE, 0),
            ] {
                let r = libc::rlimit {
                    rlim_cur: limit,
                    rlim_max: limit,
                };
                if libc::setrlimit(resource, &r) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let pid = child.id();
    let io = thread::spawn(move || {
        stdin.write_all(&(header.len() as u32).to_be_bytes())?;
        stdin.write_all(&header)?;
        stdin.write_all(&program)?;
        if !cfg!(feature = "test-engine") {
            stdin.write_all(&table)?
        }
        let mut raw = [0; 4];
        stdout.read_exact(&mut raw)?;
        let n = u32::from_be_bytes(raw) as usize;
        assert!((1..=MAX_REPLY_BYTES).contains(&n));
        let mut buf = vec![0; n];
        stdout.read_exact(&mut buf)?;
        std::hint::black_box(&table);
        Ok::<_, std::io::Error>(Done::decode(&*buf)?.outcome)
    });
    let mut peak = [0; 6];
    while !io.is_finished() {
        sample(pid, &mut peak);
        if start.elapsed() > Duration::from_millis(p.deadline_ms) {
            child.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(10))
    }
    let exit = child.wait().unwrap();
    let time = start.elapsed().as_millis();
    let result = io.join().unwrap();
    #[cfg(not(feature = "test-engine"))]
    let ok = matches!(&result, Ok(Some(Outcome::Failure(f))) if f.kind()==munarium_compute_wire::v2::FailureKind::ProgramLimit && f.limit=="work");
    #[cfg(feature = "test-engine")]
    let ok = matches!(&result,Ok(Some(Outcome::CanonicalJson(bytes))) if bytes==b"true");
    eprintln!(
        "{} ms={time} exit={exit} expected={ok} KiB data,stack,pte,anon,file,hwm={peak:?}",
        p.name
    );
    exit.success()
        && ok
        && time <= u128::from(p.deadline_ms) * 8 / 10
        && peak[5] + peak[2] <= p.process_bytes / 1024
}

#[test]
#[ignore = "requires an isolated cgroup and COMPUTE_MIX of s and l"]
fn simultaneous() {
    prepare_allocator().unwrap();
    let mix = std::env::var("COMPUTE_MIX").unwrap();
    assert!(!mix.is_empty());
    let mut ledger = Ledger::discover(mix.contains('l')).unwrap();
    let mut held = Vec::new();
    eprintln!("initial {:?}", ledger.snapshot().unwrap());
    for kind in mix.chars() {
        let class = match kind {
            'l' => Class::Large,
            's' => Class::Standard,
            _ => panic!("unknown mix"),
        };
        held.push(ledger.reserve(class).expect("mix does not fit"))
    }
    eprintln!("reserved {:?}", ledger.snapshot().unwrap());
    let all = Arc::new(Barrier::new(held.len()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(
        mix.matches('l').count(),
    ));
    let jobs: Vec<_> = mix
        .chars()
        .map(|c| {
            let all = all.clone();
            let active = active.clone();
            thread::spawn(move || {
                use std::sync::atomic::Ordering::SeqCst;
                let mut ok = measure(c == 'l', all);
                if c == 'l' {
                    active.fetch_sub(1, SeqCst);
                } else if !cfg!(feature = "test-engine") {
                    let start = Instant::now();
                    while ok && active.load(SeqCst) > 0 && start.elapsed() < Duration::from_secs(30)
                    {
                        ok = measure(false, Arc::new(Barrier::new(1)))
                    }
                }
                ok
            })
        })
        .collect();
    let mut ok = true;
    for (job, h) in jobs.into_iter().zip(held) {
        ok &= job.join().unwrap();
        ledger.release(h).unwrap()
    }
    let end = ledger.snapshot().unwrap();
    eprintln!("final {end:?}");
    assert_eq!(end.reserved.runs, 0);
    assert!(ok);
}

#[test]
#[ignore = "run in an isolated Linux cgroup"]
fn turnover() {
    buffers(true)
}

#[test]
#[ignore = "diagnostic control without the allocator setting"]
fn default_allocator() {
    buffers(false)
}

fn buffers(fixed: bool) {
    if fixed {
        prepare_allocator().unwrap()
    }
    let mut ledger = Ledger::discover(false).unwrap();
    let start = ledger.snapshot().unwrap();
    let mut before = [0; 6];
    sample(std::process::id(), &mut before);
    let barrier = Arc::new(Barrier::new(3));
    let mut jobs = Vec::new();
    for offset in 0..2 {
        let hold = ledger.reserve(Class::Standard).unwrap();
        let wait = barrier.clone();
        jobs.push((
            hold,
            thread::spawn(move || {
                for i in 0..100 {
                    let table = vec![1u8; (1 + ((2 * i + offset) * 17) % 31) << 20];
                    std::hint::black_box(&table);
                }
                // Sample with both arenas still alive, as in the service.
                wait.wait();
                wait.wait();
            }),
        ));
    }
    barrier.wait();
    let mut after = [0; 6];
    sample(std::process::id(), &mut after);
    barrier.wait();
    for (hold, job) in jobs {
        job.join().unwrap();
        ledger.release(hold).unwrap()
    }
    eprintln!("200 buffers fixed={fixed} KiB data,stack,pte,anon,file,hwm={before:?} -> {after:?}");
    let end = ledger.snapshot().unwrap();
    assert_eq!(
        (start.usable, start.reserved, start.standard),
        (end.usable, end.reserved, end.standard)
    );
    if fixed {
        assert!(after[3].saturating_sub(before[3]) < 16 * 1024)
    }
}

#[cfg(feature = "test-engine")]
#[test]
#[ignore = "deliberate negative control only in a disposable 480 MiB cgroup"]
fn insufficient_memory() {
    let limit = std::fs::read_to_string("/sys/fs/cgroup/memory.max")
        .or_else(|_| std::fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes"))
        .unwrap();
    assert_eq!(limit.trim().parse::<u64>().unwrap(), 480 << 20);
    let b = Arc::new(Barrier::new(2));
    let other = b.clone();
    let a = thread::spawn(move || measure(false, other));
    let right = measure(false, b);
    assert!(a.join().unwrap() && right);
}
