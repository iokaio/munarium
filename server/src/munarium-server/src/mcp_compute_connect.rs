// SPDX-License-Identifier: Apache-2.0
//! A real loopback TLS listener exercises the boundary before Run.
use super::*;
use crate::test_support::certs::{LeafFault, RunPki};
use munarium_compute_wire::{fake::Disconnect, v2::queue_server::QueueServer};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_stream::{wrappers::TcpListenerStream, StreamExt};
use tonic::transport::{Certificate, Identity, Server, ServerTlsConfig};

struct Listener {
    connection: Connection,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
    files: tempfile::TempDir,
    startup: Arc<tokio::sync::Notify>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Listener {
    async fn start(worker: FakeWorker, close_first: usize) -> Self {
        Self::serve(worker, close_first, false).await
    }
    async fn serve(worker: FakeWorker, close_first: usize, startup_probe: bool) -> Self {
        Self::with_queue(worker, close_first, startup_probe, None).await
    }
    async fn with_queue(
        worker: FakeWorker,
        close_first: usize,
        startup_probe: bool,
        queue: Option<QueueProbe>,
    ) -> Self {
        let pki = RunPki::generate();
        let leaf = pki.leaf(LeafFault::None);
        let client = rcgen::generate_simple_self_signed(vec!["munarium-server".into()]).unwrap();
        let files = tempfile::tempdir().unwrap();
        let [ca, cert, key] = ["ca.pem", "client.pem", "client.key"].map(|n| files.path().join(n));
        std::fs::write(&ca, pki.ca_pem()).unwrap();
        std::fs::write(&cert, client.cert.pem()).unwrap();
        std::fs::write(&key, client.signing_key.serialize_pem()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(leaf.cert_pem, leaf.key_pem))
            .client_ca_root(Certificate::from_pem(client.cert.pem()));
        let mut server = Server::builder().tls_config(tls).unwrap();
        let server = match queue {
            Some(probe) => server.add_service(QueueServer::new(probe)),
            None => server.add_service(QueueServer::new(worker)),
        };
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        let startup = Arc::new(tokio::sync::Notify::new());
        let started = startup.clone();
        let mut startup_probe = startup_probe;
        let incoming = TcpListenerStream::new(listener).filter(move |s| {
            if s.is_err() {
                return true;
            }
            // Let Server's independent startup probe succeed. Count
            // only the connections made on behalf of this request.
            if std::mem::take(&mut startup_probe) {
                started.notify_one();
            }
            count.fetch_add(1, Ordering::SeqCst) >= close_first
        });
        let task = tokio::spawn(server.serve_with_incoming(incoming));
        let connection = Connection::from_lookup(|k| match k {
            "MUNARIUM_COMPUTE_URL" => Some(url.clone()),
            "MUNARIUM_COMPUTE_CA_FILE" => Some(ca.display().to_string()),
            "MUNARIUM_COMPUTE_CERT_FILE" => Some(cert.display().to_string()),
            "MUNARIUM_COMPUTE_KEY_FILE" => Some(key.display().to_string()),
            _ => None,
        })
        .unwrap()
        .unwrap();
        Self {
            connection,
            task,
            accepted,
            startup,
            files,
        }
    }
    fn attempts(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

use munarium_compute_wire::v2;
use tokio::sync::mpsc as probe_channel;
use tokio_stream::wrappers::ReceiverStream;

type Out<T> = probe_channel::Sender<Result<T, tonic::Status>>;
type Binding = (
    v2::Bind,
    tonic::Streaming<v2::TransferRequest>,
    Out<v2::TransferReply>,
);
#[derive(Clone)]
struct QueueProbe {
    pong: Arc<tokio::sync::Notify>,
    before_welcome: Option<probe_channel::Sender<HelloGate>>,
    controls: OutSender,
    binds: probe_channel::Sender<Binding>,
    ticket: Arc<AtomicUsize>,
}
type HelloGate = (Vec<u8>, tokio::sync::oneshot::Sender<()>);
type OutSender = probe_channel::Sender<(Vec<u8>, Out<v2::ControlReply>)>;

#[tonic::async_trait]
impl v2::queue_server::Queue for QueueProbe {
    type ControlStream = ReceiverStream<Result<v2::ControlReply, tonic::Status>>;
    type TransferStream = ReceiverStream<Result<v2::TransferReply, tonic::Status>>;

    async fn control(
        &self,
        request: tonic::Request<tonic::Streaming<v2::ControlRequest>>,
    ) -> Result<tonic::Response<Self::ControlStream>, tonic::Status> {
        use v2::{control_reply::Frame as R, control_request::Frame as F};
        let mut rx = request.into_inner();
        let Some(F::Hello(h)) = rx.message().await?.and_then(|r| r.frame) else {
            return Err(tonic::Status::invalid_argument("Hello"));
        };
        if let Some(gate) = &self.before_welcome {
            let (tx, rx) = tokio::sync::oneshot::channel();
            gate.send((h.nonce.clone(), tx))
                .await
                .map_err(|_| tonic::Status::unavailable("done"))?;
            rx.await.map_err(|_| tonic::Status::unavailable("done"))?;
        }
        let worker = vec![2; 16];
        let (tx, output) = probe_channel::channel(16);
        let frame = |r| Ok(v2::ControlReply { frame: Some(r) });
        for r in [
            R::Welcome(v2::Welcome {
                connection_age_seconds: 600,
                protocol_version: 2,
                nonce: h.nonce.clone(),
                worker: worker.clone(),
                worker_sha256: vec![4; 32],
                profiles: vec![munarium_compute_wire::queue::profile(
                    "standard",
                    1_000_000_000,
                    256,
                )
                .unwrap()],
            }),
            R::Membership(v2::Membership {
                revision: 1,
                owners: vec![h.owner.clone()],
            }),
            R::Capacity(v2::Capacity {
                usable_bytes: 671088640,
                usable_millicores: 1000,
                ..Default::default()
            }),
        ] {
            tx.send(frame(r)).await.unwrap();
        }
        self.controls
            .send((h.nonce, tx.clone()))
            .await
            .map_err(|_| tonic::Status::unavailable("done"))?;
        let ticket = self.ticket.clone();
        let pong = self.pong.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(150));
            loop {
                let r = tokio::select! {
                    _=tick.tick()=>R::Ping(1),
                    m=rx.message()=>match m {
                        Ok(Some(r))=>match r.frame{
                            Some(F::Pong(2))=>{pong.notify_one();continue;}
                            Some(F::Demand(d)) if d.waiting=>R::Pull(v2::Pull{
                                worker:worker.clone(),ticket:ticket.fetch_add(1,Ordering::SeqCst) as u64+1,
                                revision:1,fits:vec!["standard".into()],lifetime_ms:750,lookup_owner:h.owner.clone()
                            }),
                            Some(F::Head(head)) if !head.owner.is_empty()=>R::Head(head),
                            _=>continue,
                        },
                        _=>break,
                    },
                };
                if tx.send(frame(r)).await.is_err() {
                    break;
                }
            }
        });
        Ok(tonic::Response::new(ReceiverStream::new(output)))
    }
    async fn transfer(
        &self,
        request: tonic::Request<tonic::Streaming<v2::TransferRequest>>,
    ) -> Result<tonic::Response<Self::TransferStream>, tonic::Status> {
        let mut rx = request.into_inner();
        let Some(v2::transfer_request::Frame::Bind(bind)) =
            rx.message().await?.and_then(|r| r.frame)
        else {
            return Err(tonic::Status::invalid_argument("Bind"));
        };
        let (tx, output) = probe_channel::channel(2);
        self.binds
            .send((bind, rx, tx))
            .await
            .map_err(|_| tonic::Status::unavailable("done"))?;
        Ok(tonic::Response::new(ReceiverStream::new(output)))
    }
}

fn ready(bind: &v2::Bind) -> v2::TransferReply {
    v2::TransferReply {
        frame: Some(v2::transfer_reply::Frame::Ready(v2::Ready {
            ticket: bind.ticket,
            generation: bind.generation,
            lifetime_ms: 1000,
        })),
    }
}

#[tokio::test]
async fn idle_control_can_end_before_replacement_welcome() {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let (controls, mut streams) = probe_channel::channel(4);
    let (binds, mut requests) = probe_channel::channel(1);
    let (gate, mut hello) = probe_channel::channel(2);
    let fake = worker();
    let mut endpoint = Listener::with_queue(
        fake.clone(),
        0,
        false,
        Some(QueueProbe {
            pong: Default::default(),
            before_welcome: Some(gate),
            controls,
            binds,
            ticket: Default::default(),
        }),
    )
    .await;
    endpoint.connection.queue.wait_ms = 3500;
    endpoint.connection.rotation = Some(std::time::Duration::from_secs(2));
    let f = example_pool(&url, &fake, 4, |s| {
        s.compute = Some(endpoint.connection.clone())
    })
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(7), async {
        hello.recv().await.unwrap().1.send(()).unwrap();
        let (_, first) = streams.recv().await.unwrap();
        let (nonce, welcome) = hello.recv().await.unwrap();
        first
            .send(Err(tonic::Status::unavailable("retired")))
            .await
            .unwrap();
        first.closed().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        welcome.send(()).unwrap();
        let _second = streams.recv().await.unwrap();
        let _ = tokio::join!(f.run(), async {
            let (b, mut rx, tx) = requests.recv().await.unwrap();
            assert_eq!(b.nonce, nonce);
            tx.send(Ok(ready(&b))).await.unwrap();
            assert!(matches!(
                rx.message().await.unwrap().unwrap().frame,
                Some(v2::transfer_request::Frame::Open(_))
            ));
        });
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn removed_worker_root_retires_a_live_queue_connection() {
    for token_limit in [1, 2] {
        retire_with_outstanding_cleanup(token_limit).await;
    }
}

async fn retire_with_outstanding_cleanup(token_limit: i32) {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let (controls, mut streams) = probe_channel::channel(2);
    let (binds, mut requests) = probe_channel::channel(1);
    let fake = worker();
    let pong = Arc::new(tokio::sync::Notify::new());
    let mut endpoint = Listener::with_queue(
        fake.clone(),
        0,
        false,
        Some(QueueProbe {
            pong: pong.clone(),
            before_welcome: None,
            controls,
            binds,
            ticket: Default::default(),
        }),
    )
    .await;
    endpoint.connection.queue.wait_ms = 1500;
    endpoint.connection.queue.token = token_limit;
    let f = example_pool(&url, &fake, 4, |s| {
        s.compute = Some(endpoint.connection.clone())
    })
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(13), async {
        let (_, tx) = streams.recv().await.unwrap();
        let (_, first) = tokio::join!(f.run(), async {
            let (b, mut rx, tx) = requests.recv().await.unwrap();
            tx.send(Ok(ready(&b))).await.unwrap();
            assert!(matches!(
                rx.message().await.unwrap().unwrap().frame,
                Some(v2::transfer_request::Frame::Open(_))
            ));
            // Break after Open. Its token place must survive until Cleanup.
            b
        });
        let ca = endpoint.files.path().join("ca.pem");
        // An incomplete file must not retire the authenticated stream.
        std::fs::write(&ca, []).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2150)).await;
        tx.send(Ok(v2::ControlReply {
            frame: Some(v2::control_reply::Frame::Ping(2)),
        }))
        .await
        .unwrap();
        pong.notified().await;
        assert!(crate::mcp_compute::worker_version(&f.app).await.is_some());
        std::fs::write(ca, RunPki::generate().ca_pem()).unwrap();
        while crate::mcp_compute::worker_version(&f.app).await.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        // The retiring connection still has its first Cleanup outstanding.
        tx.send(Ok(v2::ControlReply {
            frame: Some(v2::control_reply::Frame::Ping(2)),
        }))
        .await
        .unwrap();
        pong.notified().await;
        let held = || async {
            sqlx::query_scalar::<_, i32>(
                "SELECT token_place FROM cq_run WHERE state='cleanup' AND ticket=$1 AND gen=$2",
            )
            .bind(first.ticket as i64)
            .bind(first.generation as i64)
            .fetch_optional(f.pool())
            .await
            .unwrap()
        };
        let place = held()
            .await
            .expect("the retired run still holds its token place");
        let reply = f.run().await;
        if token_limit == 1 {
            assert_eq!(problem_slug(&reply), "overloaded", "{reply}");
            assert!(reply["structuredContent"]["detail"]
                .as_str()
                .unwrap()
                .contains("token run limit reached"));
        } else {
            // With a spare place the call waits, but no authenticated
            // worker remains when that wait expires.
            assert_eq!(problem_slug(&reply), "compute-unavailable", "{reply}");
            assert_eq!(reply["structuredContent"]["retryable"], false);
            assert_eq!(reply["structuredContent"]["retry_action"], "retry_later");
        }
        assert_eq!(held().await, Some(place));
        assert!(requests.try_recv().is_err());
        assert!(fake.opened().is_empty());
        tx.send(Ok(v2::ControlReply {
            frame: Some(v2::control_reply::Frame::Cleanup(v2::Cleanup {
                ticket: first.ticket,
                generation: first.generation,
            })),
        }))
        .await
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), tx.closed())
            .await
            .unwrap();
        while held().await.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn worker_capacity_is_visible_only_while_linked() {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let pong = Arc::new(tokio::sync::Notify::new());
    let (controls, mut streams) = probe_channel::channel(1);
    let (binds, _requests) = probe_channel::channel(1);
    let fake = worker();
    let endpoint = Listener::with_queue(
        fake.clone(),
        0,
        false,
        Some(QueueProbe {
            pong: pong.clone(),
            before_welcome: None,
            controls,
            binds,
            ticket: Default::default(),
        }),
    )
    .await;
    let f = example_pool(&url, &fake, 4, |s| {
        s.compute = Some(endpoint.connection.clone())
    })
    .await;
    let report = v2::Capacity {
        usable_bytes: 671088640,
        usable_millicores: 1000,
        usable_runs: 2,
        reserved_runs: 1,
        reserved_bytes: 335544320,
        reserved_millicores: 500,
        standard_millicores: 500,
        large_millicores: 1000,
        ..Default::default()
    };
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        let (_, tx) = streams.recv().await.unwrap();
        streams.close();
        loop {
            tx.send(Ok(v2::ControlReply {
                frame: Some(v2::control_reply::Frame::Capacity(report)),
            }))
            .await
            .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let text = crate::metrics::render(&f.app);
            if text.contains("munarium_compute_coverage_complete 1\n") {
                assert!(text.contains("munarium_compute_desired_workers 1\n"));
                break;
            }
        }
        // Observe a Pong from the same stream so the assertion cannot
        // race the Membership change. No newer Capacity has been sent.
        use v2::control_reply::Frame;
        for frame in [
            Frame::Membership(v2::Membership {
                revision: 2,
                owners: vec![vec![3; 16]],
            }),
            Frame::Ping(2),
        ] {
            tx.send(Ok(v2::ControlReply { frame: Some(frame) }))
                .await
                .unwrap();
        }
        pong.notified().await;
        let text = crate::metrics::render(&f.app);
        assert!(text.contains("munarium_compute_coverage_complete 1\n"));
        assert!(text.contains("munarium_compute_desired_workers 1\n"));
        tx.send(Err(tonic::Status::unavailable("gone")))
            .await
            .unwrap();
        loop {
            let text = crate::metrics::render(&f.app);
            if text.contains("munarium_compute_coverage_complete 0\n") {
                assert!(!text.contains("munarium_compute_desired_workers"));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rotated_control_keeps_cleanup_and_revocation_prevents_open() {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let (controls, mut streams) = probe_channel::channel(8);
    let (binds, mut requests) = probe_channel::channel(8);
    let pong = Arc::new(tokio::sync::Notify::new());
    let fake = worker();
    let mut endpoint = Listener::with_queue(
        fake.clone(),
        0,
        false,
        Some(QueueProbe {
            pong: pong.clone(),
            before_welcome: None,
            controls,
            binds,
            ticket: Default::default(),
        }),
    )
    .await;
    endpoint.connection.queue.wait_ms = 5000;
    // The first run still owns its token place through Cleanup. Allow
    // the second Bind while asserting the first place remains occupied.
    endpoint.connection.queue.token = 2;
    endpoint.connection.rotation = Some(std::time::Duration::from_secs(2));
    let f = example_pool(&url, &fake, 4, |s| {
        s.compute = Some(endpoint.connection.clone())
    })
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut call = std::pin::pin!(f.run());
        let (b, mut rx, tx) = tokio::select! {
            binding = requests.recv() => binding.unwrap(),
            reply = &mut call => panic!("first call ended before Bind: {reply}"),
        };
        let (_, first) = tokio::join!(call, async move {
            tx.send(Ok(ready(&b))).await.unwrap();
            assert!(matches!(
                rx.message().await.unwrap().unwrap().frame,
                Some(v2::transfer_request::Frame::Open(_))
            ));
            // Break after Open. Its token place must survive until Cleanup.
            b
        });
        // Setup can outlast a rotation. Only the stream that issued this
        // Bind can confirm its Cleanup, even if earlier Hellos succeeded.
        let original = loop {
            let (nonce, stream) = streams.recv().await.unwrap();
            if nonce == first.nonce {
                break stream;
            }
        };
        // Sending Welcome does not mean the Server has installed the link.
        let (_, next) = streams.recv().await.unwrap();
        // The unbound successor can itself retire before the first
        // call returns. Its closure also ends the wait for its Pong.
        let ping = Ok(v2::ControlReply {
            frame: Some(v2::control_reply::Frame::Ping(2)),
        });
        if next.send(ping).await.is_ok() {
            tokio::select! {
                _ = pong.notified() => {}
                _ = next.closed() => {}
            }
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cq_run WHERE state='cleanup'")
                .fetch_one(f.pool())
                .await
                .unwrap(),
            1
        );
        let mut call = std::pin::pin!(f.run());
        let (b, mut rx, tx) = tokio::select! {
            binding = requests.recv() => binding.unwrap(),
            reply = &mut call => panic!("second call ended before Bind: {reply}"),
        };
        let (reply, ()) = tokio::join!(call, async {
            assert_ne!(b.nonce, first.nonce);
            assert!(b.ticket > first.ticket);
            original
                .send(Ok(v2::ControlReply {
                    frame: Some(v2::control_reply::Frame::Cleanup(v2::Cleanup {
                        ticket: first.ticket,
                        generation: first.generation,
                    })),
                }))
                .await
                .unwrap();
            f.revoke().await;
            tx.send(Ok(ready(&b))).await.unwrap();
            assert!(!matches!(rx.message().await, Ok(Some(_))));
        });
        assert_eq!(problem_slug(&reply), "token-revoked", "{reply}");
        while sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM cq_run)")
            .fetch_one(f.pool())
            .await
            .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reaped_queue_wait_keeps_the_overloaded_reply() {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let mut endpoint = Listener::start(fake.clone(), 0).await;
    endpoint.connection.queue.wait_ms = 1000;
    let f = example_pool(&url, &fake, 4, |s| {
        s.compute = Some(endpoint.connection.clone())
    })
    .await;
    let (reply, reaped) = tokio::join!(
        f.run(),
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let mut db = f.pool().begin().await.unwrap();
                let row:Option<(i64,String,i64)>=sqlx::query_as(
                "UPDATE cq_run SET expire_at=clock_timestamp() WHERE tenant_id=$1 AND state='waiting' AND source_ready RETURNING queue_id,invocation_id,gen"
            ).bind(TENANT).fetch_optional(&mut *db).await.unwrap();
                if let Some((q, id, generation)) = row {
                    assert!(sqlx::query_scalar::<_, bool>("SELECT cq_reap_v2($1,$2,$3)")
                        .bind(q)
                        .bind(id)
                        .bind(generation)
                        .fetch_one(&mut *db)
                        .await
                        .unwrap());
                    db.commit().await.unwrap();
                    return;
                }
                drop(db);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
    );
    reaped.unwrap();
    assert_eq!(problem_slug(&reply), "overloaded", "{reply}");
    assert!(fake.opened().is_empty());
}

#[tokio::test]
async fn queue_never_falls_back_and_releases_waiting_places() {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut old = worker();
    old.description.protocol_version = 1;
    let mut endpoint = Listener::start(old.clone(), 0).await;
    endpoint.connection.queue.wait_ms = 750;
    let f = example_pool(&url, &old, 4, |s| {
        s.compute = Some(endpoint.connection.clone())
    })
    .await;
    assert!(sqlx::query_scalar::<_, bool>("SELECT enabled FROM cq_gate")
        .fetch_one(f.pool())
        .await
        .unwrap());
    let reply = f.run().await;
    assert_eq!(problem_slug(&reply), "compute-unavailable", "{reply}");
    sqlx::query("UPDATE cq_gate SET enabled=false")
        .execute(f.pool())
        .await
        .unwrap();
    assert_eq!(problem_slug(&f.run().await), "compute-unavailable");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cq_run")
            .fetch_one(f.pool())
            .await
            .unwrap(),
        0
    );
    assert_eq!(sqlx::query_scalar::<_,i64>(
        "SELECT count(*) FROM mcp_compute_completions WHERE tenant_id=$1 AND outcome='refused' AND result_sha256 IS NULL")
        .bind(TENANT).fetch_one(f.pool()).await.unwrap(),2);
    assert!(old.opened().is_empty());
}

#[tokio::test]
async fn reconnect_before_describe_but_never_retry_configuration_or_incompatibility() {
    let listener = Listener::start(worker(), 2).await;
    assert!(listener.connection.describe().await.is_some());
    assert_eq!(listener.attempts(), 3);
    let mut incompatible = worker();
    incompatible.description.protocol_version += 1;
    let listener = Listener::start(incompatible, 0).await;
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
    let listener = Listener::start(worker(), 0).await;
    std::fs::write(
        listener.files.path().join("ca.pem"),
        RunPki::generate().ca_pem(),
    )
    .unwrap();
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
    std::fs::remove_file(listener.files.path().join("client.key")).unwrap();
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
}

#[tokio::test]
async fn a_client_certificate_rejected_by_the_worker_is_not_retried() {
    let listener = Listener::start(worker(), 0).await;
    let other = rcgen::generate_simple_self_signed(vec!["munarium-server".into()]).unwrap();
    std::fs::write(listener.files.path().join("client.pem"), other.cert.pem()).unwrap();
    std::fs::write(
        listener.files.path().join("client.key"),
        other.signing_key.serialize_pem(),
    )
    .unwrap();
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
}

#[tokio::test]
async fn repeatedly_closed_connections_share_one_describe_deadline() {
    let listener = Listener::start(worker(), usize::MAX).await;
    let before = tokio::time::Instant::now();
    assert!(listener.connection.describe().await.is_none());
    // Exclude database admission, completion and fixture setup from this check.
    assert!(before.elapsed() < std::time::Duration::from_secs(4));
    assert!(listener.attempts() > 1);
}

#[tokio::test]
async fn reconnect_before_run_only_with_one_admission() {
    for case in ["third", "unreachable", "lost_after_upload"] {
        let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
            return;
        };
        let mut fake = worker();
        if case == "lost_after_upload" {
            fake.disconnect = Some(Disconnect::Uploaded);
        }
        let first = match case {
            "third" => 2,
            "unreachable" => usize::MAX,
            _ => 0,
        };
        let mut listener = Listener::serve(fake.clone(), first, true).await;
        listener.connection.queue.wait_ms = 3500;
        let f = example(&url, &fake, |s| {
            s.compute = Some(listener.connection.clone())
        })
        .await;
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            listener.startup.notified(),
        )
        .await
        .unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(30), f.run())
            .await
            .unwrap();
        if case == "third" {
            assert_eq!(reply["structuredContent"]["derived"], true);
            assert_eq!(listener.attempts(), 3);
        } else {
            assert_eq!(problem_slug(&reply), "compute-unavailable");
            if case == "unreachable" {
                assert!(listener.attempts() > 1);
            } else {
                assert_eq!(listener.attempts(), 1);
            }
        }
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM mcp_invocations),(SELECT count(*) FROM mcp_compute_completions),(SELECT count(*) FROM evidence_access WHERE kind='compute')")
            .fetch_one(f.pool()).await.unwrap();
        assert_eq!(counts, (1, 1, 1));
        assert_eq!(
            fake.table_bytes(),
            if case == "unreachable" {
                0
            } else {
                CSV_BYTES.len() as u64
            }
        );
        f.pool().close().await;
    }
}
