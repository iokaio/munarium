// SPDX-License-Identifier: Apache-2.0
//! Steps of image.sh. They need the certificates and the address of a worker
//! that runs in its container, so a plain test run leaves them out.
#![cfg(all(target_os = "linux", not(feature = "test-engine")))]
#![allow(dead_code)]
mod common;

use common::*;
use munarium_compute_wire::{
    v1::{
        compute_client::ComputeClient, done::Outcome, run_reply::Frame as Reply, Column,
        DescribeRequest, FailureKind, Open,
    },
    validate_done, MAX_REPLY_BYTES,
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
    ComputeClient::new(endpoint.tls_config(tls).unwrap().connect_lazy())
        .max_decoding_message_size(MAX_REPLY_BYTES)
}

#[tokio::test]
#[ignore = "second step of image.sh"]
async fn example_limits_and_two_full_tables() {
    assert!(client("other").describe(DescribeRequest {}).await.is_err());
    let describe = || async {
        client("server")
            .describe(DescribeRequest {})
            .await
            .unwrap()
            .into_inner()
    };
    let before = describe().await;
    eprintln!("worker {}", hex(&before.worker_sha256));

    let o = example(PROGRAM);
    let done = finish(submit(&mut client("server"), o.clone(), PROGRAM, TABLE).await).await;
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
        let run = submit(&mut client("server"), example(program), program, TABLE).await;
        let Some(Outcome::Failure(f)) = finish(run).await.outcome else {
            panic!("the program must fail")
        };
        assert_eq!(
            (f.kind(), f.limit.as_str()),
            (FailureKind::ProgramLimit, limit)
        );
    }

    let (o, table) = padded(
        PROGRAM,
        engine::MAX_TABLE_BYTES as usize,
        engine::MAX_ROWS as usize,
    );
    let start = Instant::now();
    let one =
        || async { finish(submit(&mut client("server"), o.clone(), PROGRAM, &table).await).await };
    let (left, right) = tokio::join!(one(), one());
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

    let (o, table) = wide(300);
    let done = finish(submit(&mut client("server"), o.clone(), PROGRAM, &table).await).await;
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
    assert_eq!(describe().await.available_slots, 2);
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

#[tokio::test]
#[ignore = "third step of image.sh"]
async fn a_full_large_table_runs_alone() {
    let mut c = client("server");
    for (program, memory) in [
        (PROGRAM, false),
        // All memory that the program can get, beside the table.
        (
            &b"rows => {const a=[];for(;;)a.push(new Uint8Array(1e6).fill(1))}"[..],
            true,
        ),
    ] {
        let (o, table) = large(
            program,
            engine::LARGE.table_bytes as usize,
            engine::LARGE.rows as usize,
        );
        let start = Instant::now();
        let run = submit(&mut c, o.clone(), program, &table).await;
        let (_tx, _stream, second) = begin(&mut client("server"), example(PROGRAM)).await;
        let Reply::Refused(second) = second else {
            panic!("a run beside a large one must be refused")
        };
        assert_eq!(second.failure.unwrap().kind(), FailureKind::Overloaded);
        let done = finish(run).await;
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
    // Both places are free again, and a standard run still works.
    let done = finish(submit(&mut c, example(PROGRAM), PROGRAM, TABLE).await).await;
    assert!(matches!(done.outcome, Some(Outcome::CanonicalJson(_))));
    let describe = c.describe(DescribeRequest {}).await.unwrap().into_inner();
    assert_eq!(describe.available_slots, 2);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
