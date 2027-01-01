// SPDX-License-Identifier: Apache-2.0
use munarium_compute_wire::{
    v2::{transfer_request::Frame, FailureKind::*, *},
    *,
};
use prost::Message;
use sha2::{Digest, Sha256};

fn open() -> Open {
    Open {
        date_columns: Vec::new(),
        protocol_version: PROTOCOL_VERSION,
        run_id: "run".into(),
        profile: STANDARD.into(),
        artifact_sha256: Sha256::digest(b"x\n").to_vec(),
        program_sha256: Sha256::digest(b"f").to_vec(),
        table_bytes: 2,
        program_bytes: 1,
        expected_rows: Some(0),
        columns: vec![Column {
            name: "x".into(),
            nullable: false,
        }],
        output_bytes: 32768,
        deadline_ms: 15000,
    }
}
#[test]
fn admission() {
    let mut o = open();
    o.deadline_ms = u64::MAX;
    o.table_bytes = 33554432;
    o.program_bytes = 8192;
    o.expected_rows = Some(100000);
    assert_eq!(validate_open(&o).unwrap().as_millis(), 15000);
    for (bad, kind) in [
        (
            Open {
                table_bytes: 33554433,
                ..o.clone()
            },
            EvidenceNotComputable,
        ),
        (
            Open {
                expected_rows: Some(100001),
                ..o.clone()
            },
            EvidenceNotComputable,
        ),
        (
            Open {
                program_bytes: 8193,
                ..o.clone()
            },
            ProgramLimit,
        ),
        (
            Open {
                output_bytes: 32769,
                ..o.clone()
            },
            ProgramLimit,
        ),
        (
            Open {
                deadline_ms: 0,
                ..o.clone()
            },
            ComputeTimeout,
        ),
        (
            Open {
                artifact_sha256: vec![],
                ..o.clone()
            },
            InvalidInput,
        ),
        (
            Open {
                profile: "huge".into(),
                ..o.clone()
            },
            ComputeUnavailable,
        ),
        (
            Open {
                columns: vec![o.columns[0].clone(); 2],
                ..o.clone()
            },
            EvidenceNotComputable,
        ),
    ] {
        assert_eq!(validate_open(&bad).unwrap_err().kind(), kind);
    }
    o.expected_rows = None;
    validate_open(&o).unwrap();
    o.columns = (0..65536)
        .map(|i| Column {
            name: i.to_string(),
            nullable: false,
        })
        .collect();
    validate_open(&o).unwrap();
    o.columns.push(Column {
        name: "more".into(),
        nullable: false,
    });
    assert!(validate_open(&o).is_err());
    let mut o = open();
    o.columns[0].name = "x".repeat(MAX_OPEN_BYTES - 1000);
    let pad = MAX_OPEN_BYTES - o.encoded_len();
    o.columns[0].name.push_str(&"x".repeat(pad));
    validate_open(&o).unwrap();
    o.columns[0].name.push('x');
    assert!(validate_open(&o).is_err());
}

#[test]
fn large_profile() {
    let at = Open {
        profile: LARGE.into(),
        deadline_ms: u64::MAX,
        table_bytes: 268435456,
        program_bytes: 8192,
        expected_rows: Some(1000000),
        ..open()
    };
    assert_eq!(validate_open(&at).unwrap().as_millis(), 45000);
    let (mut bytes, mut rows, mut program) = (at.clone(), at.clone(), at.clone());
    bytes.table_bytes += 1;
    rows.expected_rows = Some(1000001);
    program.program_bytes += 1;
    for (bad, limit) in [
        (bytes, "table_bytes"),
        (rows, "rows"),
        (program, "program_bytes"),
    ] {
        assert_eq!(validate_open(&bad).unwrap_err().limit, limit);
    }
    // A reply is checked against the profile of its own request.
    let done = Done {
        worker_sha256: vec![1; 32],
        rows_read: 1000000,
        outcome: Some(done::Outcome::CanonicalJson(b"1".to_vec())),
        ..Default::default()
    };
    for (profile, valid) in [(LARGE, true), (STANDARD, false), ("huge", false)] {
        let o = Open {
            profile: profile.into(),
            expected_rows: None,
            ..at.clone()
        };
        assert_eq!(validate_done(&o, &done).is_ok(), valid, "{profile}");
    }
}

#[test]
fn chunks() {
    let p = Frame::Program(vec![b'f']);
    let t = Frame::Table(b"x\n".to_vec());
    for bad in [
        vec![t.clone()],
        vec![p.clone(), p.clone()],
        vec![p.clone(), Frame::Table(vec![])],
        vec![p.clone(), Frame::Table(vec![0; MAX_CHUNK_BYTES + 1])],
        vec![Frame::Open(open())],
        vec![p.clone(), t.clone(), t.clone()],
        vec![p.clone()],
        vec![Frame::Program(vec![0]), t.clone()],
        vec![p.clone(), Frame::Table(vec![1, 2])],
    ] {
        let mut input = Upload::new(open()).unwrap();
        let res = bad
            .into_iter()
            .try_for_each(|f| input.push(TransferRequest { frame: Some(f) }));
        assert!(res.is_err() || input.finish().is_err());
    }
    let mut input = Upload::new(open()).unwrap();
    for frame in [p, t] {
        input.push(TransferRequest { frame: Some(frame) }).unwrap()
    }
    assert_eq!(input.finish().unwrap().table, b"x\n");
}

#[test]
fn output_and_diagnostics() {
    let mut done = Done {
        worker_sha256: vec![1; 32],
        ..Default::default()
    };
    assert!(validate_done(&open(), &done).is_err());
    for len in [32768, 32769] {
        done.outcome = Some(done::Outcome::CanonicalJson(
            format!("\"{}\"", "x".repeat(len - 2)).into_bytes(),
        ));
        assert_eq!(validate_done(&open(), &done).is_ok(), len == 32768);
        assert!(validate_done(
            &Open {
                output_bytes: 1,
                ..open()
            },
            &done
        )
        .is_err());
    }
    done.outcome = Some(done::Outcome::CanonicalJson(b" 1".to_vec()));
    assert!(validate_done(&open(), &done).is_err());
    for kind in [0, 999] {
        done.outcome = Some(done::Outcome::Failure(Failure {
            kind,
            ..Default::default()
        }));
        assert!(validate_done(&open(), &done).is_err());
    }
    let marker = "sensitive-sample";
    let failure = Failure::new(ProgramFailed, marker, &"€".repeat(500));
    assert_eq!(failure.message.len(), 1023);
    for text in [
        format!("{failure:?}"),
        format!("{:?}", Frame::Program(marker.into())),
        format!("{:?}", Frame::Table(marker.into())),
        format!(
            "{:?}",
            Column {
                name: marker.into(),
                nullable: true
            }
        ),
        format!("{:?}", done::Outcome::CanonicalJson(marker.into())),
    ] {
        assert!(!text.contains(marker));
        assert!(!text.contains("115, 101, 110"));
    }
}

#[cfg(feature = "test-worker")]
mod service {
    use super::*;
    use fake::FakeWorker;
    use tokio::{
        sync::mpsc,
        time::{timeout, Duration},
    };
    use tokio_stream::wrappers::ReceiverStream;
    use transfer_reply::Frame as Reply;
    use v2::queue_client::QueueClient;
    async fn start(
        fake: &FakeWorker,
        o: Open,
    ) -> (
        mpsc::Sender<TransferRequest>,
        tonic::Streaming<TransferReply>,
    ) {
        use control_reply::Frame as R;
        use control_request::Frame as F;
        let mut client = QueueClient::new(fake.channel());
        let (ctx, crx) = mpsc::channel(4);
        let hello = Hello {
            protocol_version: 2,
            queue: "default".into(),
            environment: "local".into(),
            owner: vec![1; 16],
            nonce: vec![2; 16],
        };
        for frame in [
            F::Hello(hello.clone()),
            F::Demand(Demand {
                waiting: true,
                aged_large: false,
            }),
        ] {
            ctx.send(ControlRequest { frame: Some(frame) })
                .await
                .unwrap();
        }
        let mut control = client
            .control(ReceiverStream::new(crx))
            .await
            .unwrap()
            .into_inner();
        let pull = timeout(Duration::from_secs(2), async {
            loop {
                match control.message().await.unwrap().unwrap().frame.unwrap() {
                    R::Welcome(w) => w.validate(&hello.nonce, 1_000_000_000, 256).unwrap(),
                    R::Capacity(c) => assert_eq!(c.usable_runs, 2),
                    R::Pull(p) => break p,
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        let bind = Bind {
            worker: pull.worker,
            owner: hello.owner,
            nonce: hello.nonce,
            ticket: pull.ticket,
            generation: 1,
            profile: o.profile.clone(),
            program_bytes: o.program_bytes,
            table_bytes: o.table_bytes,
        };
        let (tx, rx) = mpsc::channel(2);
        tx.send(TransferRequest {
            frame: Some(Frame::Bind(bind.clone())),
        })
        .await
        .unwrap();
        let mut stream = timeout(
            Duration::from_secs(2),
            client.transfer(ReceiverStream::new(rx)),
        )
        .await
        .unwrap()
        .unwrap()
        .into_inner();
        if o.table_bytes <= standard_limits(0, 0).table_bytes {
            let Reply::Ready(ready) = next(&mut stream).await else {
                panic!()
            };
            ready.validate(&bind).unwrap();
            tx.send(TransferRequest {
                frame: Some(Frame::Open(o)),
            })
            .await
            .unwrap();
        }
        (tx, stream)
    }
    async fn next(stream: &mut tonic::Streaming<TransferReply>) -> Reply {
        timeout(Duration::from_secs(2), stream.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .frame
            .unwrap()
    }
    #[tokio::test]
    async fn refusal_before_data_and_full_chunk() {
        let fake = FakeWorker::default();
        let (_tx, mut response) = start(
            &fake,
            Open {
                table_bytes: 33554433,
                ..open()
            },
        )
        .await;
        let Reply::Refused(r) = next(&mut response).await else {
            panic!()
        };
        assert_eq!(r.failure.unwrap().kind(), EvidenceNotComputable);
        assert_eq!(fake.table_bytes(), 0);
        let table = vec![1; MAX_CHUNK_BYTES];
        let o = Open {
            table_bytes: table.len() as u64,
            artifact_sha256: Sha256::digest(&table).to_vec(),
            ..open()
        };
        let (tx, mut response) = start(&fake, o.clone()).await;
        assert!(matches!(next(&mut response).await, Reply::Admitted(_)));
        for frame in [Frame::Program(b"f".to_vec()), Frame::Table(table)] {
            tx.send(TransferRequest { frame: Some(frame) })
                .await
                .unwrap()
        }
        drop(tx);
        let Reply::Done(done) = next(&mut response).await else {
            panic!()
        };
        validate_done(&o, &done).unwrap();
        assert!(matches!(
            done.outcome,
            Some(done::Outcome::CanonicalJson(_))
        ));
        assert!(response.message().await.unwrap().is_none());
        assert_eq!(fake.table_bytes(), MAX_CHUNK_BYTES as u64);
    }
    #[tokio::test]
    async fn deterministic_pause() {
        let mut fake = FakeWorker::default();
        let pause = fake.pause_after_upload();
        let (tx, mut response) = start(&fake, open()).await;
        assert!(matches!(next(&mut response).await, Reply::Admitted(_)));
        for frame in [Frame::Program(b"f".to_vec()), Frame::Table(b"x\n".to_vec())] {
            tx.send(TransferRequest { frame: Some(frame) })
                .await
                .unwrap()
        }
        drop(tx);
        timeout(Duration::from_secs(2), pause.wait()).await.unwrap();
        assert_eq!(fake.available_slots(), 1);
        assert!(timeout(Duration::from_millis(20), response.message())
            .await
            .is_err());
        pause.resume();
        assert!(matches!(next(&mut response).await, Reply::Done(_)));
    }
    #[tokio::test]
    async fn cancel_releases_slot() {
        let mut fake = FakeWorker::default();
        fake.delay = Duration::from_secs(10);
        for stage in 0..3 {
            let (tx, mut rx) = start(&fake, open()).await;
            assert!(matches!(next(&mut rx).await, Reply::Admitted(_)));
            if stage > 0 {
                for frame in [
                    Frame::Program(b"f".to_vec()),
                    Frame::Table(b"x\n"[..stage].to_vec()),
                ] {
                    tx.send(TransferRequest { frame: Some(frame) })
                        .await
                        .unwrap();
                }

                timeout(Duration::from_secs(2), async {
                    while fake.table_bytes() != if stage == 1 { 1 } else { 3 } {
                        tokio::task::yield_now().await
                    }
                })
                .await
                .unwrap();
            }
            if stage == 2 {
                drop(tx);
                tokio::time::sleep(Duration::from_millis(20)).await;
                drop(rx)
            } else {
                drop((rx, tx))
            }
            timeout(Duration::from_secs(2), async {
                while fake.cancelled() <= stage as u64 || fake.available_slots() != 2 {
                    tokio::task::yield_now().await
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "stage {stage}, slots {}, cancelled {}",
                    fake.available_slots(),
                    fake.cancelled()
                )
            });
        }
    }
}

#[test]
fn transfer_and_error_budgets() {
    let o = Open {
        output_bytes: 1,
        ..open()
    };
    let done = Done {
        worker_sha256: vec![1; 32],
        outcome: Some(done::Outcome::Failure(Failure::limited(
            ProgramLimit,
            "output",
        ))),
        ..Default::default()
    };
    validate_done(&o, &done).unwrap();
    let failure = Upload::new(o).unwrap().finish().err().unwrap();
    assert_eq!(failure.kind(), ComputeUnavailable);
    assert_eq!(failure.reason, "short_input");
}
