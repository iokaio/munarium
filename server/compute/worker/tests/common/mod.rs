// SPDX-License-Identifier: Apache-2.0
use munarium_compute_wire::{
    v2::{queue_client::QueueClient, transfer_reply::Frame as Reply, transfer_request::Frame, *},
    *,
};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use sha2::{Digest, Sha256};
use std::{fs, net::SocketAddr, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream},
    process::{Child, Command},
    sync::mpsc,
    time::{sleep, timeout},
};

use tonic::{
    transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity},
    Streaming,
};

/// Removes a default setting in `Fixture::spawn`.
pub const UNSET: &str = "(unset)";
/// Only guards against a wait that never ends, also on a busy computer.
pub const GUARD: Duration = Duration::from_secs(30);
#[allow(dead_code)] // Some integration binaries only use the transfer helpers.
pub mod owner;
use owner::Owner;
pub struct Ca {
    pub pem: String,
    issuer: Issuer<'static, KeyPair>,
}
impl Ca {
    pub fn new() -> Self {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        Self {
            pem: params.self_signed(&key).unwrap().pem(),
            issuer: Issuer::new(params, key),
        }
    }
    pub fn issue(&self, name: &str) -> (String, String) {
        let san = if name == "expired.test" {
            "server.test"
        } else {
            name
        };
        let mut params = CertificateParams::new(vec![san.into()]).unwrap();
        if name == "expired.test" {
            params.not_after = rcgen::date_time_ymd(2020, 1, 1)
        }
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &self.issuer).unwrap();
        (cert.pem(), key.serialize_pem())
    }
    pub fn identity(&self, name: &str) -> Identity {
        let (cert, key) = self.issue(name);
        Identity::from_pem(cert, key)
    }
}

pub struct Fixture {
    pub ca: Ca,
    pub dir: tempfile::TempDir,
    pub process: Child,
    pub rpc: SocketAddr,
    pub ops: SocketAddr,
    /// Keep both ports for the worker. See `reserve`.
    _ports: [TcpSocket; 2],
}

/// A free port that stays taken for everybody but the worker. This socket never
/// listens, and both set `SO_REUSEADDR`, so the worker can bind the same port. A
/// listener that is closed first does not do: a process that another test starts
/// at that moment still holds a copy of it, and the worker then stops.
fn reserve() -> TcpSocket {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_reuseaddr(true).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    socket
}

impl Fixture {
    pub async fn start() -> Self {
        Self::with_cleanup_delay(0).await
    }
    pub async fn with_cleanup_delay(delay: u64) -> Self {
        Self::with(&[("COMPUTE_TEST_CLEANUP_MS", &delay.to_string())]).await
    }
    /// A worker whose operator turned on the large setting. Run these tests
    /// with at least 2 GiB, because the worker refuses a smaller container.
    #[allow(dead_code)] // The test with the real engine needs a release build.
    pub async fn large() -> Self {
        Self::with(&[
            ("COMPUTE_LARGE", "enabled"),
            ("COMPUTE_MEMORY_BYTES", "1677721600"),
        ])
        .await
    }
    pub async fn with(extra: &[(&str, &str)]) -> Self {
        let mut f = Self::spawn(extra);
        timeout(GUARD, async {
            // An accepted connection does not show that the worker serves. The
            // kernel completes it while the worker still hashes its own
            // executable, which takes seconds in a debug build. No limit of a
            // test may include that.
            while !f
                .try_get("ready")
                .await
                .is_ok_and(|answer| answer.starts_with("HTTP/1.1 200"))
            {
                if let Some(status) = f.process.try_wait().unwrap() {
                    panic!("worker stopped at startup ({status}):\n{}", f.logs());
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the worker must become ready within 30 seconds");
        f
    }
    /// Starts the worker without waiting. An entry replaces a default setting.
    pub fn spawn(extra: &[(&str, &str)]) -> Self {
        let ca = Ca::new();
        let dir = tempfile::tempdir().unwrap();
        let (cert, key) = ca.issue("worker.test");
        for (name, text) in [("ca", &ca.pem), ("cert", &cert), ("key", &key)] {
            fs::write(dir.path().join(name), text).unwrap()
        }
        let ports = [reserve(), reserve()];
        let [rpc, ops] = ports.each_ref().map(|port| port.local_addr().unwrap());
        let log = fs::File::create(dir.path().join("logs")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_worker"));
        command
            .env_clear()
            .env("COMPUTE_BIND", rpc.to_string())
            .env("COMPUTE_OPS", ops.to_string())
            .env("COMPUTE_CA_FILE", dir.path().join("ca"))
            .env("COMPUTE_CERT_FILE", dir.path().join("cert"))
            .env("COMPUTE_KEY_FILE", dir.path().join("key"))
            .env("COMPUTE_SERVER_NAME", "server.test")
            .env("COMPUTE_MEMORY_BYTES", "939524096")
            .env("COMPUTE_CPU_MILLICORES", "1250")
            .envs(extra.iter().copied())
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .kill_on_drop(true);
        for (key, _) in extra.iter().filter(|(_, value)| *value == UNSET) {
            command.env_remove(key);
        }
        let process = command.spawn().unwrap();
        Self {
            ca,
            dir,
            process,
            rpc,
            ops,
            _ports: ports,
        }
    }

    pub async fn get(&self, path: &str) -> String {
        self.try_get(path).await.unwrap()
    }
    async fn try_get(&self, path: &str) -> std::io::Result<String> {
        let mut tcp = TcpStream::connect(self.ops).await?;
        tcp.write_all(
            format!("GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut data = String::new();
        tcp.read_to_string(&mut data).await?;
        Ok(data)
    }
    pub fn connect(&self, name: &str, client: Option<Identity>) -> Client {
        Client::new(self.endpoint(name, client).connect_lazy())
    }
    pub fn endpoint(&self, name: &str, client: Option<Identity>) -> Endpoint {
        let mut tls = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(self.ca.pem.clone()))
            .domain_name(name);
        if let Some(id) = client {
            tls = tls.identity(id)
        }
        Endpoint::from_shared(format!("https://{}", self.rpc))
            .unwrap()
            .tls_config(tls)
            .unwrap()
    }
    pub fn client(&self) -> Client {
        self.connect("worker.test", Some(self.ca.identity("server.test")))
    }
    pub fn pid(&self) -> u32 {
        self.process.id().unwrap()
    }
    pub fn children(&self) -> Vec<i32> {
        children_of(self.pid() as i32)
    }
    pub fn logs(&self) -> String {
        fs::read_to_string(self.dir.path().join("logs")).unwrap()
    }
    pub async fn stop(&mut self) {
        unsafe {
            libc::kill(self.pid() as i32, libc::SIGTERM);
        }
        let status = timeout(GUARD, self.process.wait()).await.unwrap().unwrap();
        assert!(status.success(), "{status}");
    }
}

pub fn open(program: &[u8], table: &[u8]) -> Open {
    Open {
        date_columns: Vec::new(),
        protocol_version: PROTOCOL_VERSION,
        run_id: "sensitive-id".into(),
        profile: STANDARD.into(),
        artifact_sha256: Sha256::digest(table).to_vec(),
        program_sha256: Sha256::digest(program).to_vec(),
        table_bytes: table.len() as u64,
        program_bytes: program.len() as u64,
        expected_rows: Some(0),
        columns: vec![Column {
            name: "sensitive-column".into(),
            nullable: true,
        }],
        output_bytes: 32768,
        deadline_ms: 15000,
    }
}
// Exactly the UTF-8 bytes in docs/roadmap/codemode.md.
#[cfg(not(feature = "test-engine"))]
pub const PROGRAM: &[u8] = br#"(rows) => {
  const counts = {};
  for (const r of rows) {
    if (r.state === "queued" || r.state === "ready") {
      counts[r.dome] = (counts[r.dome] ?? 0) + 1;
    }
  }
  return counts;
}"#;
#[cfg(not(feature = "test-engine"))]
pub const TABLE: &[u8] = br#""dome","state"
"west","queued"
"east","queued"
"west","ready"
"west","done"
"#;

#[cfg(not(feature = "test-engine"))]
pub fn example(program: &[u8]) -> Open {
    let mut o = open(program, TABLE);
    o.expected_rows = Some(4);
    o.columns = ["dome", "state"]
        .into_iter()
        .map(|name| Column {
            name: name.into(),
            nullable: false,
        })
        .collect();
    o
}

/// `rows` records that fill exactly `bytes`, half in each dome.
#[cfg(not(feature = "test-engine"))]
pub fn padded(program: &[u8], bytes: usize, rows: usize) -> (Open, Vec<u8>) {
    let mut table = Vec::with_capacity(bytes);
    table.extend_from_slice(b"dome,state,note\n");
    let header = table.len();
    for n in 1..=rows {
        table.extend_from_slice(if n % 2 == 0 {
            b"east,queued,"
        } else {
            b"west,queued,"
        });
        table.resize(header + n * (bytes - header) / rows - 1, b'x');
        table.push(b'\n');
    }
    assert_eq!(table.len(), bytes);
    let mut o = example(program);
    o.columns.push(Column {
        name: "note".into(),
        nullable: false,
    });
    o.expected_rows = Some(rows as u64);
    o.table_bytes = bytes as u64;
    o.artifact_sha256 = Sha256::digest(&table).to_vec();
    (o, table)
}
/// The same for the large setting.
#[cfg(not(feature = "test-engine"))]
#[allow(dead_code)] // See above.
pub fn large(program: &[u8], bytes: usize, rows: usize) -> (Open, Vec<u8>) {
    let (mut o, table) = padded(program, bytes, rows);
    o.profile = munarium_compute_wire::LARGE.into();
    o.deadline_ms = 45_000;
    (o, table)
}

// Serialize the ticket exchange only. Clones share one connection and
// can transfer and run concurrently after Ready.
#[derive(Clone)]
pub struct Client {
    pub rpc: QueueClient<Channel>,
    session: std::sync::Arc<tokio::sync::Mutex<Option<Owner>>>,
}
impl Client {
    pub fn new(channel: Channel) -> Self {
        Self {
            rpc: QueueClient::new(channel).max_decoding_message_size(MAX_REPLY_BYTES),
            session: Default::default(),
        }
    }
    pub async fn register(&self) -> Result<Owner, Box<tonic::Status>> {
        use std::sync::atomic::{AtomicU8, Ordering};
        static NEXT: AtomicU8 = AtomicU8::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed) % 220 + 1;
        let h = Hello {
            environment: "local".into(),
            queue: "default".into(),
            ..owner::hello(id)
        };
        Owner::register(self.rpc.clone(), h, id).await
    }
    pub async fn welcome(&self) -> Result<Welcome, Box<tonic::Status>> {
        let mut lock = self.session.lock().await;
        if let Some(owner) = lock.as_mut() {
            owner.idle_capacity().await?;
            return Ok(owner.welcome.clone());
        }
        let owner = self.register().await?;
        let welcome = owner.welcome.clone();
        *lock = Some(owner);
        Ok(welcome)
    }
    /// A full pool offers no ticket. A caller trying the spent ticket
    /// cannot force another run, regardless of profile.
    #[allow(dead_code)] // exercised by service and image
    pub async fn check_full(&self, o: Open) {
        let mut lock = self.session.lock().await;
        let c = lock.as_mut().unwrap();
        let mut b = c.last.clone().unwrap();
        b.profile = o.profile;
        b.table_bytes = o.table_bytes;
        b.program_bytes = o.program_bytes;
        // Watch for longer than one ticket lifetime. A different profile may fit.
        sleep(Duration::from_millis(900)).await;
        assert!(c.offers.has_changed().is_ok(), "Control closed");
        let offered = match b.profile.as_str() {
            STANDARD => c.offers.borrow().standard,
            LARGE => c.offers.borrow().large,
            _ => panic!("unexpected profile"),
        };
        assert!(
            offered <= b.ticket,
            "worker offered {} while full",
            b.profile
        );
        let (_tx, mut replies) = owner::begin(&mut c.client, &b).await;
        let Reply::Refused(r) = owner::next(&mut replies).await else {
            panic!("spent ticket accepted")
        };
        assert_eq!(r.failure.unwrap().kind(), FailureKind::ComputeUnavailable);
        assert!(replies.message().await.unwrap().is_none());
    }
    pub async fn reserved(&self, n: u64) {
        timeout(GUARD, async {
            let mut lock = self.session.lock().await;
            if lock.is_none() {
                *lock = Some(self.register().await.unwrap());
            }
            let rx = &mut lock.as_mut().unwrap().capacity;
            rx.mark_unchanged();
            loop {
                rx.changed().await.unwrap();
                if rx.borrow().reserved_runs == n {
                    return;
                }
            }
        })
        .await
        .unwrap()
    }
}
pub type Sender = mpsc::Sender<TransferRequest>;
pub async fn begin(client: &mut Client, o: Open) -> (Sender, Streaming<TransferReply>, Reply) {
    let mut lock = client.session.lock().await;
    if lock.is_none() {
        *lock = Some(client.register().await.unwrap());
    }
    let c = lock.as_mut().unwrap();
    timeout(GUARD, async {
        loop {
            let b = c.bind(&o).await;
            let (tx, mut stream) = owner::begin(&mut c.client, &b).await;
            match owner::next(&mut stream).await {
                Reply::Ready(r) => {
                    r.validate(&b).unwrap();
                    c.last = Some(b);
                }
                Reply::Refused(r) => {
                    let reason = r.failure.as_ref().unwrap().reason.as_str();
                    if reason == "busy"
                        || (reason == "incompatible" && c.offers.borrow().latest > b.ticket)
                    {
                        continue;
                    }
                    return (tx, stream, Reply::Refused(r));
                }
                other => return (tx, stream, other),
            }
            owner::send(&tx, Frame::Open(o)).await;
            let answer = owner::next(&mut stream).await;
            return (tx, stream, answer);
        }
    })
    .await
    .unwrap()
}

pub async fn submit(
    client: &mut Client,
    o: Open,
    program: &[u8],
    table: &[u8],
) -> Streaming<TransferReply> {
    let (tx, stream, admission) = begin(client, o).await;
    assert!(matches!(admission, Reply::Admitted(_)));
    upload(tx, stream, program, table).await
}
pub async fn upload(
    tx: Sender,
    stream: Streaming<TransferReply>,
    program: &[u8],
    table: &[u8],
) -> Streaming<TransferReply> {
    for frame in program
        .chunks(MAX_CHUNK_BYTES)
        .map(|b| Frame::Program(b.to_vec()))
        .chain(
            table
                .chunks(MAX_CHUNK_BYTES)
                .map(|b| Frame::Table(b.to_vec())),
        )
    {
        if tx
            .send(TransferRequest { frame: Some(frame) })
            .await
            .is_err()
        {
            break;
        }
    }
    drop(tx);
    stream
}
pub async fn finish(mut stream: Streaming<TransferReply>) -> Done {
    let Reply::Done(done) = stream.message().await.unwrap().unwrap().frame.unwrap() else {
        panic!()
    };
    assert!(stream.message().await.unwrap().is_none());
    done
}
#[cfg(feature = "test-engine")]
pub async fn run(client: &mut Client, p: &[u8], t: &[u8]) -> Done {
    finish(submit(client, open(p, t), p, t).await).await
}

pub fn children_of(pid: i32) -> Vec<i32> {
    let mut ids = vec![];
    for task in fs::read_dir(format!("/proc/{pid}/task"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if let Ok(text) = fs::read_to_string(task.path().join("children")) {
            ids.extend(text.split_whitespace().map(|s| s.parse::<i32>().unwrap()))
        }
    }
    ids
}
#[cfg(feature = "test-engine")]
pub fn exists(pid: i32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}
/// False for a process that has ended, even if nobody has reaped it yet.
pub fn running(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit(") ").next().unwrap().starts_with(['Z', 'X']))
}
pub async fn child(f: &Fixture) -> i32 {
    timeout(GUARD, async {
        loop {
            if let Some(pid) = f.children().first() {
                return *pid;
            }
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap()
}
/// The worker gets no chance to clean up. The kernel must end the run, long
/// before it would end by itself.
pub async fn kill_worker_during(f: &mut Fixture, run: i32, within: Duration) {
    assert!(running(run), "the run is active");
    assert_eq!(unsafe { libc::kill(f.pid() as i32, libc::SIGKILL) }, 0);
    let start = std::time::Instant::now();
    while running(run) {
        assert!(start.elapsed() < within, "run survived");
        sleep(Duration::from_millis(1)).await;
    }
    eprintln!("run ended {:?} after the worker", start.elapsed());
    assert!(!f.process.wait().await.unwrap().success());
}

/// The worker opens proc and cgroup files to sample capacity even when
/// idle. Compare the descriptor floor over the same fixed window at both
/// ends. A retained descriptor counts in every sample. Keep the original
/// file and RSS readings and use instantaneous counts for load tests.
pub async fn idle_resources(f: &Fixture) -> (usize, usize, u64) {
    let (first, files, rss) = resources(f);
    let path = format!("/proc/{}/fd", f.pid());
    let (mut low, mut high) = (first, first);
    for _ in 0..20 {
        sleep(Duration::from_millis(1)).await;
        let count = fs::read_dir(&path).unwrap().count();
        low = low.min(count);
        high = high.max(count);
    }
    eprintln!("idle descriptors: first {first}, range {low}..={high}");
    (low, files, rss)
}

pub fn resources(f: &Fixture) -> (usize, usize, u64) {
    assert!(f.children().is_empty());
    let pid = f.pid();
    let fds = fs::read_dir(format!("/proc/{pid}/fd")).unwrap().count();
    let files = fs::read_dir(f.dir.path()).unwrap().count();
    let rss = fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap()
        .lines()
        .find_map(|s| {
            s.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap();
    (fds, files, rss)
}
