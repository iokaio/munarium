// SPDX-License-Identifier: Apache-2.0
//! Steps of image.sh. They need the certificates and the address of a worker
//! that runs in its container, so a plain test run leaves them out.
#![cfg(all(target_os = "linux", not(feature = "test-engine")))]
#![allow(dead_code)]
mod common;

use common::*;
use munarium_compute_wire::{
    v2::{done::Outcome, Column, FailureKind, Open},
    validate_done,
};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, time::Instant};
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};

fn dir() -> PathBuf {
    std::env::var_os("COMPUTE_TEST_DIR").unwrap().into()
}
fn read(name: &str) -> Vec<u8> {
    std::fs::read(dir().join(name)).unwrap()
}

#[test]
#[ignore = "first step of image.sh"]
fn write_certificates() {
    let ca = Ca::new();
    std::fs::write(dir().join("ca.crt"), &ca.pem).unwrap();
    for (file, name) in [
        ("tls", "worker.test"),
        ("server", "server.test"),
        ("other", "other.test"),
    ] {
        let (cert, key) = ca.issue(name);
        std::fs::write(dir().join(format!("{file}.crt")), cert).unwrap();
        std::fs::write(dir().join(format!("{file}.key")), key).unwrap();
    }
}

fn client(name: &str) -> Client {
    let address = std::env::var("COMPUTE_TEST_ADDRESS").unwrap();
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(read("ca.crt")))
        .domain_name("worker.test")
        .identity(Identity::from_pem(
            read(&format!("{name}.crt")),
            read(&format!("{name}.key")),
        ));
    let endpoint = Endpoint::from_shared(format!("https://{address}")).unwrap();
    Client::new(endpoint.tls_config(tls).unwrap().connect_lazy())
}

#[tokio::test]
#[ignore = "second step of image.sh"]
async fn example_limits_and_two_full_tables() {
    let full = padded(
        PROGRAM,
        engine::MAX_TABLE_BYTES as usize,
        engine::MAX_ROWS as usize,
    );
    let wide_table = wide(300);
    assert!(client("other").welcome().await.is_err());
    let mut c = client("server");
    let before = c.welcome().await.unwrap();
    eprintln!("worker {}", hex(&before.worker_sha256));

    let o = example(PROGRAM);
    let done = finish(submit(&mut c, o.clone(), PROGRAM, TABLE).await).await;
    validate_done(&o, &done).unwrap();
    assert_eq!(done.worker_sha256, before.worker_sha256);
    assert_eq!(
        done.outcome,
        Some(Outcome::CanonicalJson(br#"{"east":1,"west":2}"#.to_vec()))
    );

    for (program, limit) in [
        (&b"rows => { for (;;) {} }"[..], "work"),
        (
            b"rows => new Uint8Array(300 * 1024 * 1024).length",
            "memory",
        ),
    ] {
        let run = submit(&mut c, example(program), program, TABLE).await;
        let Some(Outcome::Failure(f)) = finish(run).await.outcome else {
            panic!("the program must fail")
        };
        assert_eq!(
            (f.kind(), f.limit.as_str()),
            (FailureKind::ProgramLimit, limit)
        );
    }

    let (o, table) = full;
    let start = Instant::now();
    let mut other = c.clone();
    let first = submit(&mut c, o.clone(), PROGRAM, &table);
    let second = submit(&mut other, o.clone(), PROGRAM, &table);
    let (left, right) = tokio::join!(first, second);
    let (left, right) = tokio::join!(finish(left), finish(right));
    eprintln!("two full tables at once: {:?}", start.elapsed());
    for done in [left, right] {
        validate_done(&o, &done).unwrap();
        assert_eq!(
            done.outcome,
            Some(Outcome::CanonicalJson(
                br#"{"east":50000,"west":50000}"#.to_vec()
            ))
        );
        assert!(done.run_micros < 10_000_000 && done.peak_memory_bytes <= engine::PROCESS_BYTES);
        eprintln!(
            "  run {} us, process peak {} bytes",
            done.run_micros, done.peak_memory_bytes
        );
    }

    let (o, table) = wide_table;
    let done = finish(submit(&mut c, o.clone(), PROGRAM, &table).await).await;
    validate_done(&o, &done).unwrap();
    assert_eq!(
        done.outcome,
        Some(Outcome::CanonicalJson(
            br#"{"east":50000,"west":50000}"#.to_vec()
        ))
    );
    eprintln!(
        "300 columns, {} bytes: run {} us, process peak {} bytes",
        table.len(),
        done.run_micros,
        done.peak_memory_bytes
    );
    assert!(done.run_micros < 10_000_000 && done.peak_memory_bytes <= engine::PROCESS_BYTES);
    c.reserved(0).await;
}

/// The most rows, with empty cells between the two that the program reads.
fn wide(columns: usize) -> (Open, Vec<u8>) {
    let rows = engine::MAX_ROWS as usize;
    let empty: Vec<String> = (2..columns).map(|n| format!("c{n}")).collect();
    let mut table = format!("dome,{},state\n", empty.join(",")).into_bytes();
    for n in 0..rows {
        table.extend_from_slice(if n % 2 == 0 { b"east" } else { b"west" });
        table.resize(table.len() + columns - 1, b',');
        table.extend_from_slice(b"queued\n");
    }
    let mut o = example(PROGRAM);
    let state = o.columns.pop().unwrap();
    o.columns.extend(empty.into_iter().map(|name| Column {
        name,
        nullable: true,
    }));
    o.columns.push(state);
    o.expected_rows = Some(rows as u64);
    o.table_bytes = table.len() as u64;
    o.artifact_sha256 = Sha256::digest(&table).to_vec();
    (o, table)
}

async fn concurrent_full_tables(workloads: Vec<(Open, Vec<u8>, &'static [u8])>) {
    use munarium_compute_wire::v2::transfer_reply::Frame::Admitted;
    let mut client = client("server");
    let mut admitted = Vec::new();
    for (open, table, want) in workloads {
        let (tx, stream, reply) = begin(&mut client, open.clone()).await;
        assert!(matches!(reply, Admitted(_)), "full table admission");
        admitted.push((tx, stream, open, table, want));
    }
    // Hold every admission before sending any table. All reservations must
    // coexist in one worker, including in the mixed-profile case.
    client.reserved(admitted.len() as u64).await;
    client.check_full(example(PROGRAM)).await;
    let mut runs = tokio::task::JoinSet::new();
    for (tx, stream, open, table, want) in admitted {
        runs.spawn(async move {
            let done = finish(upload(tx, stream, PROGRAM, &table).await).await;
            validate_done(&open, &done).unwrap();
            assert_eq!(done.outcome, Some(Outcome::CanonicalJson(want.to_vec())));
            eprintln!(
                "profile {}: {} bytes, {} us, peak {} bytes",
                open.profile,
                table.len(),
                done.run_micros,
                done.peak_memory_bytes
            );
        });
    }
    while let Some(result) = runs.join_next().await {
        result.unwrap();
    }
    client.reserved(0).await;
}

async fn kubernetes_standard_tables(runs: usize) {
    let (open, table) = padded(
        PROGRAM,
        engine::MAX_TABLE_BYTES as usize,
        engine::MAX_ROWS as usize,
    );
    concurrent_full_tables(
        (0..runs)
            .map(|_| {
                (
                    open.clone(),
                    table.clone(),
                    &br#"{"east":50000,"west":50000}"#[..],
                )
            })
            .collect(),
    )
    .await;
}

#[tokio::test]
#[ignore = "needs the 2496 MiB chart fixture on a native cgroup v2 node"]
async fn kubernetes_seven_full_standard_tables() {
    kubernetes_standard_tables(7).await;
}

#[tokio::test]
#[ignore = "needs the 3 GiB chart fixture on a native cgroup v2 node"]
async fn kubernetes_eight_full_standard_tables() {
    kubernetes_standard_tables(8).await;
}

#[tokio::test]
#[ignore = "needs the 2 GiB mixed-profile chart fixture on a native cgroup v2 node"]
async fn kubernetes_large_beside_standard() {
    let (standard, standard_table) = padded(
        PROGRAM,
        engine::MAX_TABLE_BYTES as usize,
        engine::MAX_ROWS as usize,
    );
    let (large, large_table) = large(
        PROGRAM,
        engine::LARGE.table_bytes as usize,
        engine::LARGE.rows as usize,
    );
    concurrent_full_tables(vec![
        (large, large_table, br#"{"east":500000,"west":500000}"#),
        (standard, standard_table, br#"{"east":50000,"west":50000}"#),
    ])
    .await;
}

#[tokio::test]
#[ignore = "third step of image.sh"]
async fn a_full_large_table_runs_alone() {
    let mut c = client("server");
    let (template, table) = large(
        PROGRAM,
        engine::LARGE.table_bytes as usize,
        engine::LARGE.rows as usize,
    );
    for (program, memory) in [
        (PROGRAM, false),
        // All memory that the program can get, beside the table.
        (
            &b"rows => {const a=[];for(;;)a.push(new Uint8Array(1e6).fill(1))}"[..],
            true,
        ),
    ] {
        let mut o = template.clone();
        o.program_bytes = program.len() as u64;
        o.program_sha256 = Sha256::digest(program).to_vec();
        let start = Instant::now();
        let (tx, stream, admitted) = begin(&mut c, o.clone()).await;
        assert!(matches!(
            admitted,
            munarium_compute_wire::v2::transfer_reply::Frame::Admitted(_)
        ));
        c.check_full(example(PROGRAM)).await;
        let done = finish(upload(tx, stream, program, &table).await).await;
        validate_done(&o, &done).unwrap();
        eprintln!(
            "full large table in {:?}, run {} us, process peak {} bytes",
            start.elapsed(),
            done.run_micros,
            done.peak_memory_bytes
        );
        assert!(done.peak_memory_bytes <= engine::LARGE.process_bytes);
        match done.outcome.unwrap() {
            Outcome::CanonicalJson(json) if !memory => {
                assert_eq!(json, br#"{"east":500000,"west":500000}"#)
            }
            Outcome::Failure(f) if memory => assert_eq!(
                (f.kind(), f.limit.as_str()),
                (FailureKind::ProgramLimit, "memory")
            ),
            other => panic!("unexpected outcome {other:?}"),
        }
    }
    // The reservation has been released, and a standard run still works.
    let done = finish(submit(&mut c, example(PROGRAM), PROGRAM, TABLE).await).await;
    assert!(matches!(done.outcome, Some(Outcome::CanonicalJson(_))));
    c.reserved(0).await;
}

/// Negative control for the cgroup observer. A missing OOM event still
/// fails image.sh even if this client loses the connection.
#[tokio::test]
#[ignore = "image.sh lowers the memory limit after both admissions"]
async fn memory_control() {
    let mut c = client("server");
    let (o, table) = padded(
        PROGRAM,
        engine::MAX_TABLE_BYTES as usize,
        engine::MAX_ROWS as usize,
    );
    let (a, ra, admitted) = begin(&mut c, o.clone()).await;
    assert!(matches!(
        admitted,
        munarium_compute_wire::v2::transfer_reply::Frame::Admitted(_)
    ));
    let (b, rb, admitted) = begin(&mut c, o).await;
    assert!(matches!(
        admitted,
        munarium_compute_wire::v2::transfer_reply::Frame::Admitted(_)
    ));
    std::fs::write(dir().join("admitted"), []).unwrap();
    tokio::time::timeout(GUARD, async {
        while !dir().join("send").is_file() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (left, right) = tokio::join!(
        upload(a, ra, PROGRAM, &table),
        upload(b, rb, PROGRAM, &table)
    );
    for done in [finish(left).await, finish(right).await] {
        assert!(matches!(done.outcome, Some(Outcome::CanonicalJson(_))));
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
