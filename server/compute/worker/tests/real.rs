// SPDX-License-Identifier: Apache-2.0
#![cfg(all(target_os = "linux", not(feature = "test-engine")))]
mod common;

use common::*;
use munarium_compute_wire::v2::{Done, FailureKind};
use munarium_compute_wire::{
    v2::{done::Outcome, TransferReply},
    validate_done,
};
use sha2::{Digest, Sha256};
use tonic::Streaming;

async fn execute(client: &mut Client, program: &[u8]) -> Done {
    finish(submit(client, example(program), program, TABLE).await).await
}

const ENDLESS: &[u8] = b"rows => { for (;;) {} }";

/// A program that runs until its work is used up. The amount of work grows
/// with the table: two seconds or more for this. Returns the engine's process.
async fn endless(
    f: &Fixture,
    c: &mut Client,
    input: &(munarium_compute_wire::v2::Open, Vec<u8>),
) -> (Streaming<TransferReply>, i32) {
    let stream = submit(c, input.0.clone(), ENDLESS, &input.1).await;
    let run = child(f).await;
    // The guest memory is in place, so the engine has set up its process.
    tokio::time::timeout(GUARD, async {
        loop {
            let status = std::fs::read_to_string(format!("/proc/{run}/status")).unwrap();
            let field = |name: &str| -> Option<u64> {
                let line = status.lines().find_map(|l| l.strip_prefix(name))?;
                line.split_whitespace().next()?.parse().ok()
            };
            if field("VmHWM:") > Some(128 << 10) && field("Seccomp_filters:") > Some(0) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    (stream, run)
}

#[tokio::test]
async fn killed_worker_leaves_no_engine() {
    let mut f = Fixture::start().await;
    let input = padded(ENDLESS, 32 << 20, 1000);
    let mut c = f.client();
    let (_stream, run) = endless(&f, &mut c, &input).await;
    kill_worker_during(&mut f, run, std::time::Duration::from_millis(1500)).await;
}

/// An engine that a signal ends has sent no reply. The caller gets a failure
/// at once, and the run gives back its slot, process and memory.
#[tokio::test]
async fn an_engine_ended_by_a_signal_gives_everything_back() {
    let mut f = Fixture::start().await;
    let input = padded(ENDLESS, 32 << 20, 1000);
    let mut c = f.client();
    let want = execute(&mut c, PROGRAM).await.outcome;
    assert!(matches!(want, Some(Outcome::CanonicalJson(_))));
    let mut before = None;
    for _ in 0..3 {
        for signal in [libc::SIGSEGV, libc::SIGABRT, libc::SIGKILL] {
            let (stream, run) = endless(&f, &mut c, &input).await;
            assert!(running(run), "the run is active");
            let start = std::time::Instant::now();
            assert_eq!(unsafe { libc::kill(run, signal) }, 0);
            let Some(Outcome::Failure(failure)) = finish(stream).await.outcome else {
                panic!("signal {signal}: expected a failure")
            };
            eprintln!("signal {signal}: failure after {:?}", start.elapsed());
            assert_eq!(failure.kind(), FailureKind::ComputeUnavailable);
            assert!(failure.limit.is_empty(), "{}", failure.limit);
            assert!(!std::path::Path::new(&format!("/proc/{run}")).exists());
            c.reserved(0).await;
            assert_eq!(execute(&mut c, PROGRAM).await.outcome, want);
        }
        // The first round fills the worker's own buffers.
        let now = idle_resources(&f).await;
        let first = *before.get_or_insert(now);
        eprintln!("(fds, files, RSS KiB) {first:?} -> {now:?}");
        assert_eq!((first.0, first.1), (now.0, now.1));
        assert!(now.2 <= first.2 + 4096);
    }
    f.stop().await;
}

#[tokio::test]
async fn real_memory_limit_and_cleanup() {
    let mut f = Fixture::start().await;
    let mut a = f.client();
    let mut b = a.clone();
    let (limit, ok) = tokio::join!(
        execute(&mut a, b"rows => new Uint8Array(300 * 1024 * 1024).length"),
        execute(&mut b, PROGRAM)
    );
    let Some(Outcome::Failure(failure)) = limit.outcome else {
        panic!("expected a memory failure")
    };
    assert_eq!(failure.kind(), FailureKind::ProgramLimit);
    assert_eq!(failure.limit, engine::Limit::Memory.as_str());
    assert_eq!(
        ok.outcome,
        Some(Outcome::CanonicalJson(br#"{"east":1,"west":2}"#.to_vec()))
    );
    eprintln!(
        "real memory failure peak {}, concurrent success peak {}",
        limit.peak_memory_bytes, ok.peak_memory_bytes
    );
    let before = idle_resources(&f).await;
    for n in 0..50 {
        // Every second pair has a neighbor that fails in the program, in its
        // form, or at the limit of work or memory.
        let (other, limit) = [
            (&b"rows => { throw new Error('x') }"[..], ""),
            (b"rows => rows.length; 1", ""),
            (b"rows => { for (;;) {} }", "work"),
            (
                b"rows => new Uint8Array(300 * 1024 * 1024).length",
                "memory",
            ),
        ][n / 2 % 4];
        let other = if n % 2 == 0 { other } else { PROGRAM };
        let (l, r) = tokio::join!(execute(&mut a, PROGRAM), execute(&mut b, other));
        assert_eq!(l.outcome, ok.outcome);
        match &r.outcome {
            Some(Outcome::Failure(f)) if n % 2 == 0 => assert_eq!(f.limit, limit),
            outcome => assert!(n % 2 == 1 && *outcome == ok.outcome),
        }
        for done in [l, r] {
            assert!(done.peak_memory_bytes > 0 && done.peak_memory_bytes <= engine::PROCESS_BYTES);
        }
        assert!(f.children().is_empty());
    }
    let after = idle_resources(&f).await;
    eprintln!("100 real runs (fds, files, RSS KiB) {before:?} -> {after:?}");
    assert_eq!((before.0, before.1), (after.0, after.1));
    assert!(after.2 <= before.2 + 4096);
    a.reserved(0).await;
    f.stop().await;
}

// Use the production optimization level for a throughput assertion under
// the production deadline.
#[cfg(not(debug_assertions))]
#[tokio::test]
async fn two_full_tables() {
    let mut fixture = Fixture::start().await;
    let mut a = fixture.client();
    let mut b = a.clone();
    let (o, table) = padded(
        PROGRAM,
        engine::MAX_TABLE_BYTES as usize,
        engine::MAX_ROWS as usize,
    );
    let start = std::time::Instant::now();
    let (l, r) = tokio::join!(
        submit(&mut a, o.clone(), PROGRAM, &table),
        submit(&mut b, o.clone(), PROGRAM, &table)
    );
    let (l, r) = tokio::join!(finish(l), finish(r));
    let elapsed = start.elapsed();
    eprintln!("both full requests, connection included, {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(10));
    for done in [l, r] {
        validate_done(&o, &done).unwrap();
        assert_eq!(
            done.outcome,
            Some(Outcome::CanonicalJson(
                br#"{"east":50000,"west":50000}"#.to_vec()
            ))
        );
        assert!(done.peak_memory_bytes <= engine::PROCESS_BYTES);
        eprintln!(
            "full request {} us, observed process peak {} bytes",
            done.total_micros, done.peak_memory_bytes
        );
    }
    assert!(fixture.children().is_empty());
    fixture.stop().await;
}

/// A table and a memory use far above the standard limits, next to a standard
/// run on the same worker.
#[cfg(not(debug_assertions))]
#[tokio::test]
async fn full_large_table() {
    // Client and worker share a cgroup. Keep only the descriptor between
    // requests so the client's 256 MiB buffer cannot prevent admission.
    async fn request(
        client: &mut Client,
        o: &munarium_compute_wire::v2::Open,
        corrupt: bool,
    ) -> Done {
        let (tx, stream, reply) = begin(client, o.clone()).await;
        assert!(matches!(
            reply,
            munarium_compute_wire::v2::transfer_reply::Frame::Admitted(_)
        ));
        let bytes = o.table_bytes as usize;
        let rows = o.expected_rows.unwrap() as usize;
        let mut table = tokio::task::spawn_blocking(move || large(PROGRAM, bytes, rows).1)
            .await
            .unwrap();
        if corrupt {
            *table.last_mut().unwrap() = b' ';
        }
        let stream = upload(tx, stream, PROGRAM, &table).await;
        drop(table);
        finish(stream).await
    }
    let (rows, bytes) = (
        engine::LARGE.rows as usize,
        engine::LARGE.table_bytes as usize,
    );
    let o = large(PROGRAM, bytes, rows).0;
    let mut fixture = Fixture::large().await;
    let mut client = fixture.client();
    for _ in 0..2 {
        let start = std::time::Instant::now();
        let done = request(&mut client, &o, false).await;
        validate_done(&o, &done).unwrap();
        let expected = br#"{"east":500000,"west":500000}"#.to_vec();
        assert_eq!(done.outcome, Some(Outcome::CanonicalJson(expected)));
        assert_eq!(done.rows_read, engine::LARGE.rows);
        let peak = done.peak_memory_bytes;
        assert!(peak > engine::STANDARD.process_bytes && peak <= engine::LARGE.process_bytes);
        eprintln!(
            "full large request {:?}, run {} us, process peak {peak} bytes",
            start.elapsed(),
            done.run_micros
        );
        assert!(fixture.children().is_empty());
    }
    let done = request(&mut client, &o, true).await;
    let Some(Outcome::Failure(f)) = done.outcome else {
        panic!("expected a refusal")
    };
    assert_eq!(f.kind(), FailureKind::EvidenceHashMismatch);
    let done = execute(&mut client, PROGRAM).await;
    assert!(done.peak_memory_bytes <= engine::STANDARD.process_bytes);
    assert!(matches!(done.outcome, Some(Outcome::CanonicalJson(_))));
    fixture.stop().await;
}

#[tokio::test]
async fn worked_example() {
    let mut fixture = Fixture::start().await;
    assert!(fixture.get("ready").await.starts_with("HTTP/1.1 200"));
    let mut client = fixture.client();
    let desc = client.welcome().await.unwrap();
    let o = example(PROGRAM);

    assert_eq!(
        format!("{:x}", Sha256::digest(PROGRAM)),
        "60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42"
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(TABLE)),
        "aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af"
    );
    let done = finish(submit(&mut client, o.clone(), PROGRAM, TABLE).await).await;
    validate_done(&o, &done).unwrap();
    assert_eq!(done.worker_sha256, desc.worker_sha256);
    assert!(fixture.children().is_empty());
    if let Some(Outcome::Failure(f)) = &done.outcome {
        panic!("unexpected {:?} {}", f.kind(), f.reason)
    }
    let Some(Outcome::CanonicalJson(bytes)) = done.outcome else {
        panic!()
    };
    assert_eq!(bytes, br#"{"east":1,"west":2}"#);
    assert_eq!(
        format!("{:x}", Sha256::digest(&bytes)),
        "9ac0f744d6c1fa30f0f12cf395a0c9dd6be5ef4f2c0b6ab4b6189e689fccd336"
    );
    assert_eq!(done.rows_read, 4);
    assert!(
        done.fuel_used > 0 && done.peak_memory_bytes > 0 && done.total_micros >= done.run_micros
    );
    eprintln!(
        "worker wall {} us, fuel {}, peak {} bytes",
        done.total_micros, done.fuel_used, done.peak_memory_bytes
    );
    fixture.stop().await;
}

#[tokio::test]
async fn calendar_comes_from_the_artifact_even_when_the_guest_reads_nothing() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let program = b"rows => 0";
    let table = b"day\n2024-03-01\n\n2024-02-30\n";
    let mut o = open(program, table);
    o.columns[0].name = "day".into();
    o.expected_rows = Some(3);
    o.date_columns.push(0);
    let done = finish(submit(&mut c, o.clone(), program, table).await).await;
    validate_done(&o, &done).unwrap();
    assert_eq!(done.outcome, Some(Outcome::CanonicalJson(b"0".to_vec())));
    assert_eq!(done.dates.len(), 1);
    let d = &done.dates[0];
    assert_eq!((d.column, d.missing, d.invalid), (0, 1, 1));
    assert_eq!((d.years[0].year, d.years[0].months), (2024, 4));
    f.stop().await;
}
