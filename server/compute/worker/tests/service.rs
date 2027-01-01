// SPDX-License-Identifier: Apache-2.0
#![cfg(all(target_os = "linux", feature = "test-engine"))]
mod common;
use common::*;
use munarium_compute_wire::v1::{done::Outcome, run_reply::Frame as Reply, run_request::Frame, *};
use std::{
    fs,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpListener, TcpStream,
    },
    time::{sleep, timeout},
};
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint};

async fn slots(c: &mut Client, n: u32) {
    timeout(GUARD, async {
        loop {
            let d = c.describe(DescribeRequest {}).await.unwrap().into_inner();
            if d.available_slots == n {
                return;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
async fn ready(f: &Fixture, wanted: bool) {
    timeout(GUARD, async {
        while f.get("ready").await.starts_with("HTTP/1.1 200") != wanted {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
fn failure(done: Done) -> Failure {
    let Some(Outcome::Failure(f)) = done.outcome else {
        panic!("expected failure")
    };
    f
}
fn success(done: Done) -> Vec<u8> {
    let Some(Outcome::CanonicalJson(json)) = done.outcome else {
        panic!("expected success")
    };
    json
}

#[tokio::test]
async fn mutually_authenticated_and_rotated() {
    let mut f = Fixture::start().await;
    let mut client = f.client();
    let d = client
        .describe(DescribeRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        d.profiles,
        vec![munarium_compute_wire::standard_limits(
            engine::BASE_FUEL,
            engine::FUEL_PER_BYTE
        )]
    );
    assert_eq!(d.worker_sha256.len(), 32);
    let mut times = vec![];
    let mut handshakes = vec![];
    for _ in 0..20 {
        let endpoint = f.endpoint("worker.test", Some(f.ca.identity("server.test")));
        let start = Instant::now();
        let mut fresh = Client::new(endpoint.connect().await.unwrap());
        handshakes.push(start.elapsed().as_micros());
        fresh.describe(DescribeRequest {}).await.unwrap();
        times.push(start.elapsed().as_micros());
    }
    times.sort();
    handshakes.sort();
    eprintln!(
        "TCP, mutual TLS and HTTP/2 connection median {} us, p95 {} us",
        handshakes[10], handshakes[18]
    );
    eprintln!(
        "fresh mutual TLS connection and Describe median {} us, p95 {} us",
        times[10], times[18]
    );
    for (name, id) in [
        ("worker.test", None),
        ("worker.test", Some(f.ca.identity("other.test"))),
        ("worker.test", Some(f.ca.identity("*.test"))),
        ("worker.test", Some(f.ca.identity("expired.test"))),
        ("worker.test", Some(Ca::new().identity("server.test"))),
        ("wrong.test", Some(f.ca.identity("server.test"))),
    ] {
        let mut bad = f.connect(name, id);
        assert!(timeout(GUARD, bad.describe(DescribeRequest {}))
            .await
            .unwrap()
            .is_err())
    }
    let (tx, stream, reply) = begin(&mut client, open(b"ok", b"42")).await;
    assert!(matches!(reply, Reply::Admitted(_)));
    let (cert, key) = f.ca.issue("replaced.test");
    fs::write(f.dir.path().join("cert"), cert).unwrap();
    ready(&f, false).await;
    assert!(f.get("live").await.starts_with("HTTP/1.1 200"));
    fs::write(f.dir.path().join("key"), key).unwrap();
    ready(&f, true).await;
    assert!(f.client().describe(DescribeRequest {}).await.is_err());
    f.connect("replaced.test", Some(f.ca.identity("server.test")))
        .describe(DescribeRequest {})
        .await
        .unwrap();
    for frame in [Frame::Program(b"ok".to_vec()), Frame::Table(b"42".to_vec())] {
        tx.send(RunRequest { frame: Some(frame) }).await.unwrap();
    }
    drop(tx);
    let done = finish(stream).await;
    assert_eq!(done.worker_sha256, d.worker_sha256);
    assert_eq!(success(done), b"42");
    f.stop().await;
}

#[tokio::test]
async fn admission_transfer_and_deadlines() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let o = open(b"ok", b"42");
    use FailureKind::{EvidenceNotComputable, ProgramLimit};
    for (limit, kind, large) in [
        (
            "table_bytes",
            EvidenceNotComputable,
            Open {
                table_bytes: engine::MAX_TABLE_BYTES + 1,
                ..o.clone()
            },
        ),
        (
            "rows",
            EvidenceNotComputable,
            Open {
                expected_rows: Some(engine::MAX_ROWS + 1),
                ..o.clone()
            },
        ),
        (
            "program_bytes",
            ProgramLimit,
            Open {
                program_bytes: u64::from(engine::MAX_PROGRAM_BYTES) + 1,
                ..o.clone()
            },
        ),
        (
            "output",
            ProgramLimit,
            Open {
                output_bytes: u64::from(engine::MAX_OUTPUT_BYTES) + 1,
                ..o.clone()
            },
        ),
    ] {
        let start = Instant::now();
        let (_tx, _stream, reply) = begin(&mut c, large).await;
        let Reply::Refused(r) = reply else { panic!() };
        let f = r.failure.unwrap();
        assert_eq!((f.kind(), f.limit.as_str()), (kind, limit));
        eprintln!("{limit} refused before data after {:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(15));
    }
    let (tx1, stream1, _) = begin(&mut c, o.clone()).await;
    let (tx2, stream2, _) = begin(&mut c, o.clone()).await;
    let start = Instant::now();
    let (_, _, reply) = begin(&mut c, o.clone()).await;
    let Reply::Refused(r) = reply else { panic!() };
    assert_eq!(r.failure.unwrap().kind(), FailureKind::Overloaded);
    eprintln!("busy refusal {} us", start.elapsed().as_micros());
    assert!(start.elapsed() < Duration::from_secs(10));
    drop((tx1, stream1, tx2, stream2));
    slots(&mut c, 2).await;
    for (table, expected) in [
        (&b"4"[..], "short_input"),
        (b"420", "chunk_length"),
        (b"41", "stored_bytes"),
    ] {
        let d = finish(submit(&mut c, o.clone(), b"ok", table).await).await;
        assert_eq!(failure(d).reason, expected);
        slots(&mut c, 2).await;
    }
    assert_eq!(
        failure(finish(submit(&mut c, o.clone(), b"no", b"42").await).await).reason,
        "program_hash_mismatch"
    );
    assert!(f.children().is_empty());
    let start = Instant::now();
    let (_silent, stream, _) = begin(
        &mut c,
        Open {
            deadline_ms: 500,
            ..o
        },
    )
    .await;
    assert_eq!(
        failure(finish(stream).await).kind(),
        FailureKind::ComputeTimeout
    );
    assert!(start.elapsed() < Duration::from_secs(10));
    slots(&mut c, 2).await;
    let start = Instant::now();
    assert_eq!(
        failure(run(&mut c, b"block", b"42").await).kind(),
        FailureKind::ComputeTimeout
    );
    assert!((Duration::from_secs(9)..Duration::from_secs(15)).contains(&start.elapsed()));
    assert!(f.children().is_empty());
    f.stop().await;
}

#[tokio::test]
async fn caller_disappears_and_child_exits() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let (silent, rx) = tokio::sync::mpsc::channel::<RunRequest>(1);
    assert!(timeout(
        Duration::from_millis(100),
        c.run(tokio_stream::wrappers::ReceiverStream::new(rx))
    )
    .await
    .is_err());
    drop(silent);
    slots(&mut c, 2).await;
    for stage in 0..5 {
        let (tx, stream, r) = begin(&mut c, open(b"block", b"42")).await;
        assert!(matches!(r, Reply::Admitted(_)));
        if stage > 0 {
            tx.send(RunRequest {
                frame: Some(Frame::Program(if stage == 1 {
                    b"blo".to_vec()
                } else {
                    b"block".to_vec()
                })),
            })
            .await
            .unwrap()
        }
        if stage > 2 {
            tx.send(RunRequest {
                frame: Some(Frame::Table(b"42"[..stage - 2].to_vec())),
            })
            .await
            .unwrap()
        }
        drop(tx);
        if stage == 4 {
            child(&f).await;
        }
        drop(stream);
        slots(&mut c, 2).await;
        assert!(f.children().is_empty());
    }
    let stream = submit(&mut c, open(b"block", b"0"), b"block", b"0").await;
    let pid = child(&f).await;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    assert_eq!(
        failure(finish(stream).await).kind(),
        FailureKind::ComputeUnavailable
    );
    for command in ["exit", "empty", "broken", "excess", "after_response"] {
        assert_eq!(
            failure(run(&mut c, command.as_bytes(), b"0").await).kind(),
            FailureKind::ComputeUnavailable
        );
    }
    let descendant = success(run(&mut c, b"descendant", b"0").await);
    let pid: i32 = std::str::from_utf8(&descendant).unwrap().parse().unwrap();
    assert!(pid > 0 && !std::path::Path::new(&format!("/proc/{pid}")).exists());
    assert!(f.children().is_empty());
    f.stop().await;
}

#[tokio::test]
async fn isolation_and_diagnostics() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    assert_eq!(success(run(&mut c, b"check", b"0").await), b"true");
    let mut other = c.clone();
    let (left, right) = tokio::join!(
        run(&mut c, b"sensitive-program", br#""sensitive-row""#),
        run(&mut other, b"ok", b"123")
    );
    assert_eq!(success(left), br#""sensitive-row""#);
    assert_eq!(success(right), b"123");
    let fail = failure(run(&mut c, b"fail", b"0").await);
    assert_eq!((fail.line, fail.column), (Some(2), Some(3)));
    let metrics = f.get("metrics").await;
    assert!(metrics.contains("PROGRAM_FAILED"));
    // A position belongs to one caller's program. It is logged, not kept.
    assert!(!metrics.contains("line") && !metrics.contains("column"));
    let logs = f.logs();
    assert!(logs.contains("PROGRAM_FAILED") && logs.contains(r#""line":2,"column":3"#));
    assert!(!logs.contains("sensitive") && !metrics.contains("sensitive"));
    f.stop().await;
}

#[tokio::test]
async fn hard_memory_limit_and_graceful_shutdown() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let mut other = c.clone();
    assert_eq!(success(run(&mut c, b"limits", b"0").await), b"true");
    let (limited, healthy) = tokio::join!(
        run(&mut c, b"memory", b"0"),
        run(&mut other, b"hold", b"123")
    );
    eprintln!("observed child peak {} bytes", limited.peak_memory_bytes);
    assert!(((230 << 20)..=engine::PROCESS_BYTES).contains(&limited.peak_memory_bytes));
    assert_eq!(success(limited), b"true");
    assert_eq!(success(healthy), b"123");
    assert!(f.children().is_empty());
    let tables = run(&mut c, b"tables", b"0").await;
    eprintln!("page tables up to {} bytes", tables.peak_memory_bytes);
    let failure = failure(tables);
    assert_eq!(failure.kind(), FailureKind::ProgramLimit);
    assert_eq!(failure.limit, "memory");
    assert!(f.children().is_empty());
    let stream = submit(&mut c, open(b"hold", b"42"), b"hold", b"42").await;
    let pid = child(&f).await;
    assert_eq!(unsafe { libc::kill(f.pid() as i32, libc::SIGTERM) }, 0);
    sleep(Duration::from_millis(100)).await;
    assert!(f.client().describe(DescribeRequest {}).await.is_err());
    assert_eq!(success(finish(stream).await), b"42");
    assert!(timeout(GUARD, f.process.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

#[tokio::test]
async fn cleanup_holds_slot_and_withholds_result() {
    let mut f = Fixture::with_cleanup_delay(1400).await;
    let mut c = f.client();
    let o = Open {
        deadline_ms: 600,
        ..open(b"ok", b"42")
    };
    let mut stream = submit(&mut c, o, b"ok", b"42").await;
    assert!(stream.message().await.is_err());
    assert!(f.get("ready").await.starts_with("HTTP/1.1 503"));
    assert_eq!(
        c.describe(DescribeRequest {})
            .await
            .unwrap()
            .into_inner()
            .available_slots,
        1
    );
    slots(&mut c, 2).await;
    assert!(f.get("ready").await.starts_with("HTTP/1.1 200"));
    f.stop().await;
}

#[tokio::test]
async fn unknown_process_is_removed_and_slots_return() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let mut stream = submit(&mut c, open(b"stranger", b"0"), b"stranger", b"0").await;
    let run = child(&f).await;
    let stranger = timeout(GUARD, async {
        loop {
            if let Some(pid) = children_of(run).first() {
                return *pid;
            }
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    assert!(stream.message().await.is_err(), "the result is withheld");
    let start = Instant::now();
    slots(&mut c, 2).await;
    ready(&f, true).await;
    assert!(start.elapsed() < Duration::from_secs(3));
    eprintln!("both slots returned after {:?}", start.elapsed());
    assert!(!exists(stranger) && f.children().is_empty());
    let (a, b) = (&mut c.clone(), &mut c.clone());
    let (a, b) = tokio::join!(run_ok(a), run_ok(b));
    assert_eq!((a, b), (b"42".to_vec(), b"42".to_vec()));
    let logs = f.logs();
    for line in [
        r#""level":"WARN","fields":{"message":"run slot withheld until its cleanup is confirmed"}"#,
        r#""level":"INFO","fields":{"message":"run slot returned"}"#,
    ] {
        assert_eq!(logs.matches(line).count(), 1, "{line}");
    }
    assert!(!logs.contains("stranger") && !logs.contains(&stranger.to_string()));
    f.stop().await;
}
async fn run_ok(c: &mut Client) -> Vec<u8> {
    success(run(c, b"ok", b"42").await)
}

#[tokio::test]
async fn neighbor_process_does_not_withhold_a_result() {
    let mut f = Fixture::start().await;
    let (mut a, mut b) = (f.client(), f.client());
    for _ in 0..100 {
        let (healthy, neighbor) =
            tokio::join!(run(&mut a, b"ok", b"42"), run(&mut b, b"descendant", b"0"));
        assert_eq!(success(healthy), b"42");
        success(neighbor);
    }
    assert!(f.children().is_empty() && !f.logs().contains("withheld"));
    f.stop().await;
}

#[tokio::test]
async fn refuses_to_start_without_the_list_of_children() {
    let mut f = Fixture::spawn(&[("COMPUTE_TEST_CHILDREN_FILE", "/proc/self/absent")]);
    assert_eq!(exit_code(&mut f).await, Some(1));
    assert!(f
        .logs()
        .contains("the kernel does not list child processes"));
}

// The name has no default: without it any certificate of a shared CA would do.
#[tokio::test]
async fn refuses_to_start_without_one_exact_server_name() {
    for name in ["", "*.test", "server.test,other.test"] {
        let mut f = Fixture::spawn(&[("COMPUTE_SERVER_NAME", name)]);
        assert_eq!(exit_code(&mut f).await, Some(1), "{name:?}");
    }
    let mut f = Fixture::spawn(&[("COMPUTE_SERVER_NAME", UNSET)]);
    assert_eq!(exit_code(&mut f).await, Some(1));
}
async fn exit_code(f: &mut Fixture) -> Option<i32> {
    timeout(GUARD, f.process.wait())
        .await
        .expect("the worker must not serve")
        .unwrap()
        .code()
}

#[tokio::test]
async fn call_without_open_ends_and_takes_no_slot() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let (silent, rx) = tokio::sync::mpsc::channel::<RunRequest>(1);
    let mut waiting = f.client();
    let call = tokio::spawn(async move {
        let start = Instant::now();
        let status = waiting
            .run(tokio_stream::wrappers::ReceiverStream::new(rx))
            .await
            .expect_err("no Open was sent");
        (status.code(), start.elapsed())
    });
    sleep(Duration::from_millis(500)).await;
    slots(&mut c, 2).await;
    let (mut a, mut b) = (c.clone(), c.clone());
    let both = tokio::join!(run(&mut a, b"hold", b"1"), run(&mut b, b"hold", b"2"));
    assert_eq!(
        (success(both.0), success(both.1)),
        (b"1".to_vec(), b"2".to_vec())
    );
    let (code, elapsed) = call.await.unwrap();
    drop(silent);
    eprintln!("a call without Open ended after {elapsed:?}");
    assert_eq!(code, tonic::Code::DeadlineExceeded);
    assert!((Duration::from_millis(4900)..Duration::from_secs(14)).contains(&elapsed));
    f.stop().await;
}

#[tokio::test]
async fn killed_worker_leaves_no_run() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let _stream = submit(&mut c, open(b"block", b"0"), b"block", b"0").await;
    let run = child(&f).await;
    // Past exec, where the run has its own name and waits for 60 seconds.
    sleep(Duration::from_millis(200)).await;
    kill_worker_during(&mut f, run, GUARD).await;
}

#[tokio::test]
async fn thousand_runs() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let mut c2 = c.clone();
    for _ in 0..25 {
        let (a, b) = tokio::join!(run(&mut c, b"ok", b"0"), run(&mut c2, b"fail", b"1"));
        assert_eq!(success(a), b"0");
        assert_eq!(failure(b).kind(), FailureKind::ProgramFailed);
    }
    let before = resources(&f);
    let start = Instant::now();
    let mut others = std::collections::BTreeMap::<String, u32>::new();
    for n in 0..500 {
        // One of every 20 second runs ends in another unusual way.
        let (command, deadline_ms) = match n % 100 {
            0 => ("block", 250),
            20 => ("block", 15000), // and the caller leaves
            40 => ("exit", 15000),
            60 => ("after_response", 15000),
            80 => ("descendant", 15000),
            _ => ("fail", 15000),
        };
        let o = Open {
            deadline_ms,
            ..open(command.as_bytes(), b"1")
        };
        let (a, outcome) = tokio::join!(run(&mut c, b"ok", b"0"), async {
            let stream = submit(&mut c2, o, command.as_bytes(), b"1").await;
            if n % 100 == 20 {
                sleep(Duration::from_millis(50)).await;
                drop(stream);
                return "caller left".into();
            }
            match finish(stream).await.outcome.unwrap() {
                Outcome::Failure(f) => format!("{:?}", f.kind()),
                Outcome::CanonicalJson(_) => "success".into(),
            }
        });
        assert_eq!(success(a), b"0");
        *others.entry(outcome).or_default() += 1;
        if n % 100 == 20 {
            slots(&mut c, 2).await;
        }
        assert!(f.children().is_empty());
    }
    let expected = [
        ("COMPUTE_TIMEOUT", 5),
        ("COMPUTE_UNAVAILABLE", 10),
        ("PROGRAM_FAILED", 475),
        ("caller left", 5),
        ("success", 5),
    ];
    assert!(
        others.iter().map(|(k, v)| (k.as_str(), *v)).eq(expected),
        "{others:?}"
    );
    let after = resources(&f);
    eprintln!(
        "1000 runs in {:?}, (fds,files,RSS KiB) {before:?} -> {after:?}",
        start.elapsed()
    );
    assert_eq!(before.0, after.0);
    assert_eq!(before.1, after.1);
    // Allow allocator and async runtime caches, not one retained table per request.
    assert!(after.2 <= before.2 + 4096);
    slots(&mut c, 2).await;
    f.stop().await;
}

/// Callers without a certificate that open connections, send `first` and then
/// nothing more. Each opens the next one as soon as the worker closes one. They
/// do not bind an address: choosing a free port in `bind` can take 10 ms when
/// other containers use many ports, and it would block this whole process.
fn silent_callers(f: &Fixture, count: usize, first: &[u8]) -> tokio::task::JoinSet<()> {
    let mut callers = tokio::task::JoinSet::new();
    for _ in 0..count {
        let (to, first) = (f.rpc, first.to_vec());
        callers.spawn(async move {
            loop {
                if let Ok(mut tcp) = TcpStream::connect(to).await {
                    let _ = tcp.write_all(&first).await;
                    let _ = tcp.read_to_end(&mut vec![]).await;
                } else {
                    sleep(Duration::from_millis(1)).await;
                }
            }
        });
    }
    callers
}

/// What a real TLS client sends first.
async fn client_hello() -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = listener.local_addr().unwrap();
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(Ca::new().pem))
        .domain_name("worker.test");
    let endpoint = Endpoint::from_shared(format!("https://{to}"))
        .unwrap()
        .tls_config(tls)
        .unwrap();
    let attempt = tokio::spawn(async move { endpoint.connect().await.is_ok() });
    let (mut tcp, _) = listener.accept().await.unwrap();
    let mut hello = vec![0; 4096];
    let n = tcp.read(&mut hello).await.unwrap();
    hello.truncate(n);
    attempt.abort();
    hello
}

/// The load tests run one after another. Each needs the processor to itself to
/// say something about the worker.
static ONE_LOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Server's limit for a new connection, including its new attempts.
const CONNECT: Duration = Duration::from_secs(2);

/// Connects as Server does: a caller whose unfinished handshake was removed
/// tries again. Nothing has been sent of a program by then.
async fn connect(f: &Fixture, attempts: &mut u32) -> Client {
    let endpoint = f.endpoint("worker.test", Some(f.ca.identity("server.test")));
    timeout(CONNECT, async {
        loop {
            *attempts += 1;
            let mut client = match endpoint.connect().await {
                Ok(channel) => Client::new(channel),
                Err(_) => continue,
            };
            // With TLS 1.3 a client learns only now that it was removed.
            if client.describe(DescribeRequest {}).await.is_ok() {
                return client;
            }
        }
    })
    .await
    // One attempt: the worker did not answer. Several: it removed them or ended.
    .unwrap_or_else(|_| panic!("no new connection within 2 seconds, {attempts} attempts"))
}

async fn server_gets_through(count: usize, first: &[u8]) {
    let _one = ONE_LOAD.lock().await;
    let f = Fixture::start().await;
    let mut held = connect(&f, &mut 0).await;
    assert_eq!(run_ok(&mut held).await, b"42");
    let (before, _, memory) = resources(&f);
    let callers = silent_callers(&f, count, first);
    sleep(Duration::from_millis(200)).await;
    let (mut times, mut most, mut open, mut peak) = (vec![], 0, 0, 0);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        let (attempt, mut attempts) = (Instant::now(), 0);
        let mut fresh = connect(&f, &mut attempts).await;
        times.push(attempt.elapsed());
        most = most.max(attempts);
        assert_eq!(run_ok(&mut fresh).await, b"42");
        // No load removes a connection that has finished its handshake.
        held.describe(DescribeRequest {}).await.unwrap();
        let (descriptors, _, memory) = resources(&f);
        (open, peak) = (open.max(descriptors), peak.max(memory));
    }
    times.sort();
    eprintln!(
        "{count} callers that send {} bytes: {} new connections, median {:?}, longest {:?}, at most {most} attempts, descriptors {before} -> {open}, RSS {memory} -> {peak} KiB",
        first.len(), times.len(), times[times.len() / 2], times[times.len() - 1],
    );
    assert!(
        open <= before + 64 + 16,
        "64 unfinished handshakes, Server and its runs, not {open}"
    );
    assert!(peak < memory + 32 * 1024, "{peak} KiB");
    drop(callers);
}

/// 16 are as many as the worker once took, 64 as many as it takes now.
async fn all_counts(first: &[u8]) {
    for count in [16, 64, 500] {
        server_gets_through(count, first).await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_connections_do_not_shut_server_out() {
    all_counts(b"").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_that_stop_after_a_byte_do_not_shut_server_out() {
    all_counts(&[22]).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_that_stop_after_a_hello_do_not_shut_server_out() {
    all_counts(&client_hello().await).await;
}

/// A relay to `to` that makes each message `late`, as a network between hosts
/// does. It connects when the first one arrives, so that the worker sees the
/// caller's first message at once.
async fn distant(to: SocketAddr, late: Duration) -> SocketAddr {
    async fn pass(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, late: Duration) {
        let mut bytes = vec![0; 65536];
        while let Ok(n @ 1..) = from.read(&mut bytes).await {
            sleep(late).await;
            if to.write_all(&bytes[..n]).await.is_err() {
                break;
            }
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((caller, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (from, back) = caller.into_split();
                if from.readable().await.is_ok() {
                    if let Ok(worker) = TcpStream::connect(to).await {
                        let (answer, forward) = worker.into_split();
                        tokio::join!(pass(from, forward, late), pass(answer, back, late));
                    }
                }
            });
        }
    });
    address
}
/// Without a minimum time for each handshake the others take the place of this
/// one while its messages travel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_round_trip_of_20_ms_does_not_shut_server_out() {
    let _one = ONE_LOAD.lock().await;
    let mut f = Fixture::start().await;
    let _callers = silent_callers(&f, 500, b"");
    sleep(Duration::from_millis(200)).await;
    f.rpc = distant(f.rpc, Duration::from_millis(10)).await;
    for _ in 0..5 {
        let (start, mut attempts) = (Instant::now(), 0);
        connect(&f, &mut attempts).await;
        eprintln!("distant caller: {:?}, {attempts} attempts", start.elapsed());
    }
}

/// The connection age ends Server's channel while the port is under load. The
/// running call finishes, and the channel then opens a new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_age_under_load_loses_no_run() {
    let _one = ONE_LOAD.lock().await;
    let f = Fixture::spawn(&[("COMPUTE_TEST_CONNECTION_MS", "500")]);
    timeout(GUARD, async {
        while f.client().describe(DescribeRequest {}).await.is_err() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let _callers = silent_callers(&f, 500, b"");
    let mut client = connect(&f, &mut 0).await;
    let (tx, stream, reply) = begin(&mut client, open(b"ok", b"42")).await;
    assert!(matches!(reply, Reply::Admitted(_)));
    sleep(Duration::from_millis(1500)).await;
    for frame in [Frame::Program(b"ok".to_vec()), Frame::Table(b"42".to_vec())] {
        tx.send(RunRequest { frame: Some(frame) }).await.unwrap();
    }
    drop(tx);
    assert_eq!(success(finish(stream).await), b"42");
    timeout(CONNECT, async {
        while client.describe(DescribeRequest {}).await.is_err() {}
    })
    .await
    .expect("the channel connects again");
}

/// A caller that stays silent is closed in any case, also without load.
#[tokio::test]
async fn an_unfinished_handshake_ends_by_itself() {
    let f = Fixture::start().await;
    let mut tcp = TcpStream::connect(f.rpc).await.unwrap();
    let start = Instant::now();
    timeout(GUARD, tcp.read_to_end(&mut vec![]))
        .await
        .unwrap()
        .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(2));
}

fn large_open(program: &[u8], table: &[u8]) -> Open {
    Open {
        profile: munarium_compute_wire::LARGE.into(),
        deadline_ms: 45_000,
        ..open(program, table)
    }
}
async fn refused(c: &mut Client, o: Open) -> Failure {
    let (_tx, _stream, reply) = begin(c, o).await;
    let Reply::Refused(r) = reply else {
        panic!("expected a refusal")
    };
    r.failure.unwrap()
}

#[tokio::test]
async fn large_runs_need_the_setting() {
    let mut f = Fixture::start().await;
    let mut c = f.client();
    let d = c.describe(DescribeRequest {}).await.unwrap().into_inner();
    assert_eq!((d.profiles.len(), d.slots), (1, 2));
    let failure = refused(&mut c, large_open(b"ok", b"42")).await;
    assert_eq!(
        (failure.kind(), failure.reason.as_str()),
        (FailureKind::ComputeUnavailable, "incompatible")
    );
    slots(&mut c, 2).await;
    assert!(f.children().is_empty());
    f.stop().await;
    for value in ["", "yes", "true"] {
        let mut f = Fixture::spawn(&[("COMPUTE_LARGE", value)]);
        assert_eq!(exit_code(&mut f).await, Some(1), "{value:?}");
        assert!(f
            .logs()
            .contains("COMPUTE_LARGE must be enabled or disabled"));
    }
}

#[tokio::test]
async fn a_large_run_is_alone_and_has_its_own_limits() {
    let mut f = Fixture::large().await;
    let mut c = f.client();
    let d = c.describe(DescribeRequest {}).await.unwrap().into_inner();
    let fuel = (engine::BASE_FUEL, engine::FUEL_PER_BYTE);
    assert_eq!(
        d.profiles,
        [
            munarium_compute_wire::standard_limits(fuel.0, fuel.1),
            munarium_compute_wire::large_limits(fuel.0, fuel.1)
        ]
    );
    // Each limit itself is admitted and one above is not, in both profiles.
    for (o, profile) in [
        (open(b"ok", b"42"), &engine::STANDARD),
        (large_open(b"ok", b"42"), &engine::LARGE),
    ] {
        let at = Open {
            table_bytes: profile.table_bytes,
            expected_rows: Some(profile.rows),
            ..o
        };
        let (tx, stream, reply) = begin(&mut c, at.clone()).await;
        assert!(matches!(reply, Reply::Admitted(_)));
        drop((tx, stream));
        slots(&mut c, 2).await;
        let (mut bytes, mut rows) = (at.clone(), at);
        bytes.table_bytes += 1;
        rows.expected_rows = Some(profile.rows + 1);
        assert_eq!(refused(&mut c, bytes).await.limit, "table_bytes");
        assert_eq!(refused(&mut c, rows).await.limit, "rows");
    }
    // A large run keeps every other run out, and waits for none.
    let (tx, stream, _) = begin(&mut c, large_open(b"ok", b"42")).await;
    slots(&mut c, 0).await;
    for o in [large_open(b"ok", b"42"), open(b"ok", b"42")] {
        assert_eq!(refused(&mut c, o).await.kind(), FailureKind::Overloaded);
    }
    for frame in [Frame::Program(b"ok".to_vec()), Frame::Table(b"42".to_vec())] {
        tx.send(RunRequest { frame: Some(frame) }).await.unwrap();
    }
    drop(tx);
    assert_eq!(success(finish(stream).await), b"42");
    slots(&mut c, 2).await;
    let standard = begin(&mut c, open(b"ok", b"42")).await;
    let beside = refused(&mut c, large_open(b"ok", b"42")).await;
    assert_eq!(beside.kind(), FailureKind::Overloaded);
    drop(standard);
    slots(&mut c, 2).await;
    for (table, expected) in [(&b"4"[..], "short_input"), (b"41", "stored_bytes")] {
        let d = finish(submit(&mut c, large_open(b"ok", b"42"), b"ok", table).await).await;
        assert_eq!(failure_reason(d), expected);
        slots(&mut c, 2).await;
    }
    for o in [large_open(b"limits", b"0"), open(b"limits", b"0")] {
        let done = finish(submit(&mut c, o, b"limits", b"0").await).await;
        assert_eq!(success(done), b"true");
    }
    let done = finish(submit(&mut c, large_open(b"memory", b"0"), b"memory", b"0").await).await;
    eprintln!("observed large child peak {} bytes", done.peak_memory_bytes);
    assert!(((990 << 20)..=engine::LARGE.process_bytes).contains(&done.peak_memory_bytes));
    assert_eq!(success(done), b"true");
    // The caller leaves, and the run ends at once.
    let stream = submit(&mut c, large_open(b"block", b"0"), b"block", b"0").await;
    child(&f).await;
    drop(stream);
    slots(&mut c, 2).await;
    assert!(f.children().is_empty());
    let start = Instant::now();
    let done = finish(submit(&mut c, large_open(b"block", b"0"), b"block", b"0").await).await;
    assert_eq!(failure(done).kind(), FailureKind::ComputeTimeout);
    assert!((Duration::from_secs(29)..Duration::from_secs(35)).contains(&start.elapsed()));
    assert!(f.children().is_empty());
    f.stop().await;
}
fn failure_reason(done: Done) -> String {
    failure(done).reason
}
