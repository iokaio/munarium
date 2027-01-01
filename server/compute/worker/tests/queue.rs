// SPDX-License-Identifier: Apache-2.0
//! Real worker, ephemeral mTLS identities and a scripted queue owner.
#![cfg(target_os = "linux")]
#[allow(dead_code)]
mod common;
use common::{Fixture, GUARD};
use munarium_compute_wire::{
    v1::{self, done::Outcome},
    v2::{
        self as wire, control_reply::Frame as Event, control_request::Frame as SendControl,
        queue_client::QueueClient, transfer_reply::Frame as Data,
        transfer_request::Frame as SendData,
    },
    MAX_CHUNK_BYTES,
};
use tokio::{
    sync::mpsc,
    time::{timeout, Duration},
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{transport::Channel, Streaming};

const CONFIG: [(&str, &str); 4] = [
    ("COMPUTE_ENVIRONMENT", "lab"),
    ("COMPUTE_QUEUE", "red"),
    ("COMPUTE_MEMORY_BYTES", "3221225472"),
    ("COMPUTE_CPU_MILLICORES", "1250"),
];

struct Owner {
    client: QueueClient<Channel>,
    hello: wire::Hello,
    welcome: wire::Welcome,
    events: mpsc::Receiver<Event>,
    _requests: mpsc::Sender<wire::ControlRequest>,
}
fn hello(id: u8) -> wire::Hello {
    wire::Hello {
        environment: "lab".into(),
        queue: "red".into(),
        owner: vec![id; 16],
        nonce: vec![id + 30; 16],
        protocol_version: 2,
    }
}
fn client(f: &Fixture, name: &str) -> QueueClient<Channel> {
    QueueClient::new(
        f.endpoint("worker.test", Some(f.ca.identity(name)))
            .connect_lazy(),
    )
}
async fn control(
    c: &mut QueueClient<Channel>,
    h: wire::Hello,
) -> (
    mpsc::Sender<wire::ControlRequest>,
    Result<Streaming<wire::ControlReply>, tonic::Status>,
) {
    let (tx, rx) = mpsc::channel(8);
    tx.send(wire::ControlRequest {
        frame: Some(SendControl::Hello(h)),
    })
    .await
    .unwrap();
    let r = c
        .control(ReceiverStream::new(rx))
        .await
        .map(|r| r.into_inner());
    (tx, r)
}
impl Owner {
    async fn connect(f: &Fixture, id: u8) -> Self {
        Self::with_target(f, id, id).await
    }
    async fn with_target(f: &Fixture, id: u8, target: u8) -> Self {
        Self::start(client(f, "server.test"), id, target).await
    }
    async fn start(mut client: QueueClient<Channel>, id: u8, target: u8) -> Self {
        let hello = hello(id);
        let (tx, r) = control(&mut client, hello.clone()).await;
        let mut stream = r.unwrap();
        let Some(Event::Welcome(welcome)) = stream.message().await.unwrap().unwrap().frame else {
            panic!()
        };
        welcome
            .validate(&hello.nonce, engine::BASE_FUEL, engine::FUEL_PER_BYTE)
            .unwrap();
        let (out, events) = mpsc::channel(128);
        let keep = tx.clone();
        tokio::spawn(async move {
            let mut members = wire::Membership::default();
            let mut capacity = false;
            while let Ok(Some(reply)) = stream.message().await {
                match reply.frame.unwrap() {
                    Event::Ping(n) => {
                        if keep
                            .send(wire::ControlRequest {
                                frame: Some(SendControl::Pong(n)),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Event::Capacity(_) => capacity = true,
                    Event::Membership(m) => {
                        m.validate(members.revision).unwrap();
                        members = m
                    }
                    Event::Pull(p) => {
                        assert!(capacity);
                        capacity = false;
                        assert_eq!(p.revision, members.revision);
                        if p.lookup_owner == vec![id; 16] {
                            let owner = if members.owners.contains(&vec![target; 16]) {
                                vec![target; 16]
                            } else {
                                vec![]
                            };
                            let head = wire::Head {
                                ticket: p.ticket,
                                revision: p.revision,
                                owner,
                            };
                            if keep
                                .send(wire::ControlRequest {
                                    frame: Some(SendControl::Head(head)),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    event => {
                        if out.send(event).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            client,
            hello,
            welcome,
            events,
            _requests: tx,
        }
    }
    async fn event(&mut self) -> Event {
        timeout(GUARD, self.events.recv()).await.unwrap().unwrap()
    }
    async fn bind(&mut self, o: &v1::Open) -> wire::Bind {
        loop {
            if let Event::Head(p) = self.event().await {
                if p.owner == self.hello.owner {
                    return wire::Bind {
                        worker: self.welcome.worker.clone(),
                        ticket: p.ticket,
                        owner: self.hello.owner.clone(),
                        nonce: self.hello.nonce.clone(),
                        generation: p.ticket + 100,
                        profile: o.profile.clone(),
                        program_bytes: o.program_bytes,
                        table_bytes: o.table_bytes,
                    };
                }
            }
        }
    }
    async fn cleanup(&mut self, b: &wire::Bind) {
        loop {
            if let Event::Cleanup(end) = self.event().await {
                assert_eq!((end.ticket, end.generation), (b.ticket, b.generation));
                return;
            }
        }
    }
}
type Upload = mpsc::Sender<wire::TransferRequest>;
type Replies = Streaming<wire::TransferReply>;
async fn send(tx: &Upload, frame: SendData) {
    tx.send(wire::TransferRequest { frame: Some(frame) })
        .await
        .unwrap()
}
async fn next(r: &mut Replies) -> Data {
    timeout(Duration::from_secs(50), r.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .frame
        .unwrap()
}
async fn begin(c: &mut QueueClient<Channel>, b: &wire::Bind) -> (Upload, Replies) {
    let (tx, rx) = mpsc::channel(2);
    send(&tx, SendData::Bind(b.clone())).await;
    let r = c
        .transfer(ReceiverStream::new(rx))
        .await
        .unwrap()
        .into_inner();
    (tx, r)
}
async fn ready(c: &mut QueueClient<Channel>, b: &wire::Bind) -> (Upload, Replies) {
    let (tx, mut r) = begin(c, b).await;
    let Data::Ready(ack) = next(&mut r).await else {
        panic!("expected Ready")
    };
    ack.validate(b).unwrap();
    (tx, r)
}
async fn refused(c: &mut QueueClient<Channel>, b: &wire::Bind) {
    let (_tx, mut r) = begin(c, b).await;
    assert!(matches!(next(&mut r).await, Data::Refused(_)));
    assert!(r.message().await.unwrap().is_none());
}
async fn admit(c: &mut Owner, mut o: v1::Open) -> (wire::Bind, Upload, Replies) {
    let b = c.bind(&o).await;
    let (tx, mut r) = ready(&mut c.client, &b).await;
    o.protocol_version = 2;
    send(&tx, SendData::Open(o)).await;
    let Data::Admitted(a) = next(&mut r).await else {
        panic!("expected admission")
    };
    assert_eq!(a.worker_sha256, c.welcome.worker_sha256);
    (b, tx, r)
}
async fn finish(tx: Upload, mut r: Replies, program: &[u8], table: &[u8]) -> v1::Done {
    send(&tx, SendData::Program(program.to_vec())).await;
    for chunk in table.chunks(MAX_CHUNK_BYTES) {
        send(&tx, SendData::Table(chunk.to_vec())).await
    }
    drop(tx);
    let Data::Done(done) = next(&mut r).await else {
        panic!("expected terminal result")
    };
    assert!(r.message().await.unwrap().is_none());
    done
}

#[tokio::test]
async fn reject_partial_and_mismatched_identities() {
    for config in [
        &CONFIG[..1],
        &CONFIG[1..],
        &[CONFIG[0], ("COMPUTE_QUEUE", " ")],
    ][..]
        .iter()
    {
        let mut bad = Fixture::spawn(config);
        assert!(!timeout(GUARD, bad.process.wait())
            .await
            .unwrap()
            .unwrap()
            .success())
    }
    let mut f = Fixture::with(&CONFIG).await;
    assert!(control(&mut client(&f, "wrong.test"), hello(1))
        .await
        .1
        .is_err());
    let mut c = client(&f, "server.test");
    for mut h in [
        wire::Hello {
            queue: "blue".into(),
            ..hello(1)
        },
        wire::Hello {
            environment: "other".into(),
            ..hello(2)
        },
        hello(3),
    ] {
        if h.owner[0] == 3 {
            h.queue = "x".repeat(5000)
        }
        assert!(control(&mut c, h).await.1.is_err())
    }
    assert!(f.client().describe(v1::DescribeRequest {}).await.is_err());
    f.stop().await;
}

#[tokio::test]
async fn one_connection_one_spend_and_one_cleanup() {
    let mut f = Fixture::with(&CONFIG).await;
    let mut c = Owner::connect(&f, 1).await;
    #[cfg(feature = "test-engine")]
    let (program, table, o) = (&b"check"[..], &b""[..], common::open(b"check", b""));
    #[cfg(not(feature = "test-engine"))]
    let (program, table, o) = (
        common::PROGRAM,
        common::TABLE,
        common::example(common::PROGRAM),
    );
    let b = c.bind(&o).await;
    refused(&mut client(&f, "server.test"), &b).await;
    refused(
        &mut c.client,
        &wire::Bind {
            nonce: vec![8; 16],
            ..b.clone()
        },
    )
    .await;
    let (tx, mut r) = ready(&mut c.client, &b).await;
    timeout(Duration::from_millis(800), async {
        while !f.get("metrics").await.contains("compute_reserved_runs 1") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    refused(&mut c.client, &b).await;
    send(&tx, SendData::Open(o.clone())).await; // v1 Open is terminal
    assert!(matches!(next(&mut r).await, Data::Refused(_)));
    assert!(r.message().await.unwrap().is_none());
    c.cleanup(&b).await;
    assert!(f.children().is_empty());
    let (b, tx, r) = admit(&mut c, o).await;
    let done = finish(tx, r, program, table).await;
    #[cfg(feature = "test-engine")]
    let expected = &b"true"[..];
    #[cfg(not(feature = "test-engine"))]
    let expected = &br#"{"east":1,"west":2}"#[..];
    assert_eq!(
        done.outcome,
        Some(Outcome::CanonicalJson(expected.to_vec()))
    );
    c.cleanup(&b).await;
    timeout(GUARD, async {
        while !f.get("metrics").await.contains("compute_reserved_runs 0") {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    f.stop().await;
}

#[tokio::test]
async fn unused_ready_expires_and_does_not_resurrect_ticket() {
    let mut f = Fixture::with(&CONFIG).await;
    let mut c = Owner::connect(&f, 1).await;
    let b = c.bind(&common::open(b"check", b"")).await;
    let (_tx, mut r) = ready(&mut c.client, &b).await;
    assert!(matches!(next(&mut r).await, Data::Refused(_)));
    assert!(r.message().await.unwrap().is_none());
    c.cleanup(&b).await;
    refused(&mut c.client, &b).await;
    assert!(f.children().is_empty());
    f.stop().await;
}

#[cfg(feature = "test-engine")]
#[tokio::test]
async fn disconnected_transfer_is_reaped_before_returning_room() {
    let mut cfg = CONFIG.to_vec();
    cfg.extend([
        ("COMPUTE_TEST_CLEANUP_MS", "1100"),
        ("COMPUTE_PARALLELISM", "1"),
    ]);
    let mut f = Fixture::with(&cfg).await;
    let mut c = Owner::connect(&f, 1).await;
    let mut o = common::open(b"block", b"");
    o.deadline_ms = 750;
    let (b, tx, r) = admit(&mut c, o).await;
    send(&tx, SendData::Program(b"block".to_vec())).await;
    drop(tx);
    let pid = common::child(&f).await;
    drop(r);
    timeout(Duration::from_secs(3), async {
        loop {
            let m = f.get("metrics").await;
            if m.contains("compute_slots_quarantined 1") {
                assert!(m.contains("compute_reserved_runs 1"));
                assert!(f.get("ready").await.contains("503"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    c.cleanup(&b).await;
    assert!(!common::exists(pid));
    let (next, tx, r) = admit(&mut c, common::open(b"check", b"")).await;
    let done = finish(tx, r, b"check", b"").await;
    assert_eq!(done.outcome, Some(Outcome::CanonicalJson(b"true".to_vec())));
    c.cleanup(&next).await;
    assert!(!f.logs().contains("sensitive"));
    f.stop().await;
}

/// Recreate source tables after reserving all inputs. The
/// enclosing cgroup also includes the clients and their source tables.
#[cfg(not(feature = "test-engine"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "dedicated cgroup, COMPUTE_MIX and COMPUTE_LINKS"]
async fn full_service() {
    let mix = std::env::var("COMPUTE_MIX").unwrap();
    let links: u8 = std::env::var("COMPUTE_LINKS").unwrap().parse().unwrap();
    let program=b"rows => {const a=new Uint8Array(67108864); let n=0; for(;;){n=(n*1664525+1013904223)&67108863; a[n]++}}";
    let mut cfg = CONFIG[..2].to_vec();
    let large_count = mix.matches('l').count();
    let small_count = mix.matches('s').count();
    assert_eq!(large_count + small_count, mix.len());
    let memory = ((256 + 1344 * large_count + 320 * small_count) << 20usize).to_string();
    cfg.push(("COMPUTE_MEMORY_BYTES", &memory));
    if large_count > 0 {
        cfg.push(("COMPUTE_LARGE", "enabled"))
    }
    // The test client shares the worker cgroup. Retaining its table before
    // Bind would charge another 256 MiB against an idle worker's limit.
    let fixture = |c: char| {
        if c == 'l' {
            common::large(program, 256 << 20, 1_000_000)
        } else {
            common::padded(program, 32 << 20, 100_000)
        }
    };
    let headers: Vec<_> = mix.chars().map(|kind| (kind, fixture(kind).0)).collect();
    let mut f = Fixture::with(&cfg).await;
    let mut observers = Vec::new();
    for id in 1..links {
        observers.push(Owner::with_target(&f, id, links).await)
    }
    let mut c = Owner::connect(&f, links).await;
    let mut jobs = Vec::new();
    for (kind, o) in headers {
        let (b, tx, r) = admit(&mut c, o.clone()).await;
        jobs.push((b, tx, r, o, kind));
    }
    let stats = f.get("metrics").await;
    eprintln!(
        "{}",
        stats
            .lines()
            .filter(|s| s.starts_with("compute_"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut tasks = tokio::task::JoinSet::new();
    for (b, tx, r, o, kind) in jobs {
        let (_, table) = fixture(kind);
        tasks.spawn(async move { (b, finish(tx, r, program, &table).await, o, table) });
    }
    let mut active = large_count;
    let mut ok = true;
    while let Some(j) = tasks.join_next().await {
        let (b, done, o, table) = j.unwrap();
        let expected = matches!(done.outcome,Some(Outcome::Failure(ref f)) if f.kind()==v1::FailureKind::ProgramLimit && f.limit=="work");
        eprintln!(
            "{} run_us={} total_us={} peak={} expected={expected}",
            b.profile, done.run_micros, done.total_micros, done.peak_memory_bytes
        );
        let p = engine::Profile::named(&b.profile).unwrap();
        ok &= expected && done.run_micros <= p.deadline_ms * 800;
        if b.profile == munarium_compute_wire::LARGE {
            active -= 1;
        } else if active > 0 && expected {
            let (b, tx, r) = admit(&mut c, o.clone()).await;
            tasks.spawn(async move { (b, finish(tx, r, program, &table).await, o, table) });
        }
    }
    let status = std::fs::read_to_string(format!("/proc/{}/status", f.pid())).unwrap();
    let peak = status
        .lines()
        .find_map(|s| s.strip_prefix("VmHWM:"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    eprintln!("service peak KiB={peak} links={links} mix={mix}");
    assert!(peak < (192 + 32 * small_count + 256 * large_count) * 1024);
    assert!(f.children().is_empty());
    f.stop().await;
    assert!(ok);
}

// Answer every liveness challenge even when the owner's database pool
// cannot serve a lookup. In this fixture only the test can send Head.
struct Link {
    rx: mpsc::Receiver<Event>,
    tx: mpsc::Sender<wire::ControlRequest>,
    client: QueueClient<Channel>,
    hello: wire::Hello,
}
impl Link {
    async fn new(f: &Fixture, id: u8) -> Self {
        let mut client = client(f, "server.test");
        let hello = hello(id);
        let (tx, r) = control(&mut client, hello.clone()).await;
        let mut stream = r.unwrap();
        let (out, rx) = mpsc::channel(128);
        let sender = tx.clone();
        tokio::spawn(async move {
            while let Ok(Some(item)) = stream.message().await {
                match item.frame.unwrap() {
                    Event::Ping(n) => {
                        if sender
                            .send(wire::ControlRequest {
                                frame: Some(SendControl::Pong(n)),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    other => {
                        if out.send(other).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            rx,
            tx,
            client,
            hello,
        }
    }
    async fn event(&mut self) -> Event {
        timeout(Duration::from_secs(4), self.rx.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn send(&self, f: SendControl) {
        self.tx
            .send(wire::ControlRequest { frame: Some(f) })
            .await
            .unwrap()
    }
    async fn head(&self, p: &wire::Pull, owner: Vec<u8>) {
        assert_eq!(self.hello.owner, p.lookup_owner);
        self.send(SendControl::Head(wire::Head {
            ticket: p.ticket,
            revision: p.revision,
            owner,
        }))
        .await;
    }
    async fn pull(&mut self) -> wire::Pull {
        let mut capacity = false;
        loop {
            match self.event().await {
                Event::Capacity(c) => capacity = c.unsealed_limit().is_ok(),
                Event::Pull(p) => {
                    assert!(capacity);
                    return p;
                }
                _ => {}
            }
        }
    }
    async fn wake(&self, aged_large: bool) {
        self.send(SendControl::Demand(wire::Demand {
            waiting: true,
            aged_large,
        }))
        .await
    }
    fn binding(&self, p: &wire::Pull) -> wire::Bind {
        wire::Bind {
            worker: p.worker.clone(),
            ticket: p.ticket,
            owner: self.hello.owner.clone(),
            nonce: self.hello.nonce.clone(),
            generation: 1,
            profile: munarium_compute_wire::STANDARD.into(),
            program_bytes: 5,
            table_bytes: 0,
        }
    }
}
#[tokio::test]
async fn park_coalesce_expire_and_recover() {
    let mut f = Fixture::with(&CONFIG).await;
    let mut c = Link::new(&f, 1).await;
    let first = c.pull().await;
    let b = c.binding(&first);
    refused(&mut c.client, &b).await;
    c.wake(false).await;
    c.wake(false).await;
    c.head(&first, vec![]).await;
    let second = c.pull().await;
    assert_eq!(second.ticket, first.ticket + 1);
    c.send(SendControl::Demand(wire::Demand::default())).await;
    c.head(&second, vec![]).await;
    assert!(timeout(Duration::from_millis(370), c.pull()).await.is_err());
    c.wake(false).await;
    let mut p = c.pull().await;
    for ms in [100, 200, 400, 750] {
        let start = tokio::time::Instant::now();
        let next = c.pull().await;
        assert!(start.elapsed() >= Duration::from_millis(ms - 35));
        assert_eq!(p.ticket + 1, next.ticket);
        p = next;
    }
    c.head(&first, vec![]).await; // well formed, stale
    c.head(&p, c.hello.owner.clone()).await;
    while !matches!(c.event().await,Event::Head(h) if h.ticket==p.ticket) {}
    let bind = c.binding(&p);
    let held = ready(&mut c.client, &bind).await;
    drop(held);
    f.stop().await;
}

#[tokio::test]
async fn silent_lookup_changes_ticket_and_silent_owner_cannot_block_progress() {
    let mut f = Fixture::with(&CONFIG).await;
    let mut a = Link::new(&f, 1).await;
    let first = a.pull().await;
    let mut b = Link::new(&f, 2).await;
    let p = b.pull().await;
    assert!(p.ticket > first.ticket);
    // Both answer all pings and neither can complete a database lookup.
    // With both originally silent at least one must still get a new ticket.
    let (silent, other) = if p.lookup_owner == a.hello.owner {
        (&mut a, &mut b)
    } else {
        (&mut b, &mut a)
    };
    let replacement = loop {
        match other.event().await {
            Event::Pull(next) if next.ticket > p.ticket => break next,
            _ => {}
        }
    };
    assert_eq!(replacement.lookup_owner, other.hello.owner);
    // Silence again. The exclusion of the first owner expires by ticket.
    let fresh = loop {
        if let Event::Pull(next) = silent.event().await {
            if next.ticket > replacement.ticket {
                break next;
            }
        }
    };
    assert_eq!(fresh.lookup_owner, silent.hello.owner);
    silent.head(&fresh, silent.hello.owner.clone()).await;
    while !matches!(silent.event().await,Event::Head(h) if h.ticket==fresh.ticket) {}
    let bind = silent.binding(&fresh);
    let held = ready(&mut silent.client, &bind).await;
    drop(held);
    f.stop().await;
}
#[tokio::test]
async fn volunteer_yields_to_large_only_after_grant() {
    let mut cfg = CONFIG.to_vec();
    cfg.push(("COMPUTE_LARGE", "enabled"));
    let mut f = Fixture::with(&cfg).await;
    let mut c = Link::new(&f, 1).await;
    let first = c.pull().await;
    c.head(&first, c.hello.owner.clone()).await;
    while !matches!(c.event().await, Event::Head(_)) {}
    let bind = c.binding(&first);
    let held = ready(&mut c.client, &bind).await;
    c.wake(true).await;
    while !matches!(c.event().await, Event::VolunteerDrain(true)) {}
    c.send(SendControl::DrainGranted(true)).await;
    // Wait for a fresh report of the drain before dropping the first run.
    timeout(Duration::from_secs(2), async {
        while !f.get("metrics").await.contains("compute_draining 1") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(held);
    while !matches!(c.event().await, Event::Cleanup(_)) {}
    let next = c.pull().await;
    assert_eq!(next.fits, [munarium_compute_wire::LARGE]);
    c.wake(false).await;
    let both = c.pull().await;
    assert!(both
        .fits
        .contains(&munarium_compute_wire::STANDARD.to_string()));
    f.stop().await;
}

// The hosted image job invokes this with files from image::write_certificates.
// Keep both uploads open until both reservations are live.
#[cfg(not(feature = "test-engine"))]
#[tokio::test]
#[ignore = "image.sh supplies the address and ephemeral identities"]
async fn queue_image() {
    use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};
    let dir = std::path::PathBuf::from(std::env::var_os("COMPUTE_TEST_DIR").unwrap());
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let address = std::env::var("COMPUTE_TEST_ADDRESS").unwrap();
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(read("ca.crt")))
        .domain_name("worker.test")
        .identity(Identity::from_pem(read("server.crt"), read("server.key")));
    let channel = Endpoint::from_shared(format!("https://{address}"))
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect_lazy();
    let (o, table) = common::padded(common::PROGRAM, 32 << 20, 100_000);
    let mut c = Owner::start(QueueClient::new(channel), 1, 1).await;
    let (_, tx1, r1) = admit(&mut c, o.clone()).await;
    let (_, tx2, r2) = admit(&mut c, o.clone()).await;
    let (a, b) = tokio::join!(
        finish(tx1, r1, common::PROGRAM, &table),
        finish(tx2, r2, common::PROGRAM, &table)
    );
    for done in [a, b] {
        munarium_compute_wire::validate_done(&o, &done).unwrap();
        assert_eq!(done.worker_sha256, c.welcome.worker_sha256);
        assert_eq!(
            done.outcome,
            Some(Outcome::CanonicalJson(
                br#"{"east":50000,"west":50000}"#.to_vec()
            ))
        );
    }
}

#[cfg(feature = "test-engine")]
#[tokio::test]
async fn root_removal_stops_binds_and_closes_the_old_transport() {
    let mut settings = CONFIG.to_vec();
    settings.push(("COMPUTE_TEST_FAST_RELOAD", "1"));
    settings.push(("COMPUTE_TEST_CONNECTION_MS", "1000"));
    let mut f = Fixture::with(&settings).await;
    let mut link = Link::new(&f, 1).await;
    let Event::Welcome(w) = link.event().await else {
        panic!("expected Welcome")
    };
    assert_eq!(w.connection_age_seconds, 600);
    let ticket = link.pull().await;
    link.head(&ticket, link.hello.owner.clone()).await;
    while !matches!(link.event().await, Event::Head(h) if h.ticket == ticket.ticket) {}
    let bind = link.binding(&ticket);

    // Keep sending Pong. No replacement Hello or liveness timeout should
    // be needed to close this authenticated HTTP/2 connection.
    let root = common::Ca::new();
    let start = tokio::time::Instant::now();
    std::fs::write(f.dir.path().join("ca"), root.pem).unwrap();
    while !matches!(link.event().await, Event::Capacity(c) if c.rotating) {}
    refused(&mut link.client, &bind).await;
    assert!(start.elapsed() < Duration::from_millis(ticket.lifetime_ms.into()));
    tokio::time::timeout_at(start + Duration::from_millis(1400), async {
        while let Some(frame) = link.rx.recv().await {
            assert!(!matches!(frame, Event::Pull(_)));
        }
    })
    .await
    .expect("old control remained open without redial");
    assert!(f.get("ready").await.starts_with("HTTP/1.1 200"));
    f.stop().await;
}

#[tokio::test]
async fn rotation_keeps_cleanup_on_original_control() {
    let mut f = Fixture::with(&CONFIG).await;
    let mut old = Link::new(&f, 1).await;
    let p = old.pull().await;
    old.head(&p, old.hello.owner.clone()).await;
    while !matches!(old.event().await, Event::Head(_)) {}
    let b = old.binding(&p);
    let pending = ready(&mut old.client, &b).await;
    let h = wire::Hello {
        nonce: vec![77; 16],
        ..old.hello.clone()
    };
    let mut replacement = client(&f, "server.test");
    let (_tx, response) = control(&mut replacement, h).await;
    let mut new = response.unwrap();
    assert!(matches!(
        new.message().await.unwrap().unwrap().frame,
        Some(Event::Welcome(_))
    ));
    drop(pending);
    loop {
        if let Event::Cleanup(end) = old.event().await {
            assert_eq!((end.ticket, end.generation), (b.ticket, b.generation));
            break;
        }
    }
    f.stop().await;
}

#[tokio::test]
async fn connection_budget_counts_refusals_and_rejects_oversized_membership() {
    let mut cfg = CONFIG.to_vec();
    cfg.push(("COMPUTE_CONNECTIONS", "227"));
    // A full membership would exceed the old fixed 4 KiB reply limit.
    let mut expanded = Fixture::with(&cfg).await;
    expanded.stop().await;
    cfg.pop();
    cfg.push(("COMPUTE_CONNECTIONS", "238609293"));
    let mut bad = Fixture::spawn(&cfg);
    assert!(!timeout(GUARD, bad.process.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    cfg.pop();
    cfg.push(("COMPUTE_CONNECTIONS", "1"));
    let mut f = Fixture::with(&cfg).await;
    let mut owner = Link::new(&f, 1).await;
    let p = owner.pull().await;
    owner.head(&p, owner.hello.owner.clone()).await;
    while !matches!(owner.event().await, Event::Head(_)) {}
    owner.head(&p, Vec::new()).await;
    timeout(Duration::from_secs(1), async {
        while !matches!(owner.event().await,Event::Head(h) if h.owner.is_empty()) {}
    })
    .await
    .unwrap();
    let replacement = owner.pull().await;
    assert!(replacement.ticket > p.ticket);
    assert!(control(&mut client(&f, "server.test"), hello(2))
        .await
        .1
        .is_err());
    assert!(f
        .get("metrics")
        .await
        .contains("compute_connections_refused_total 1"));
    f.stop().await;
}
