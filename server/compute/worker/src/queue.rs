// SPDX-License-Identifier: Apache-2.0
//! Pull-based admission. Control carries no evidence. Only a single
//! authenticated transfer can consume a ticket and run the child.
mod state;
mod transport;
use super::{expired, failed, supervisor, unavailable, Credentials, Error, Metrics, OPEN_WITHIN};
use crate::capacity::{Class, Ledger, Reservation};
use munarium_compute_wire::{
    queue as protocol, v2 as wire,
    v2::{done::Outcome, Done, Failure},
    *,
};
use prost::Message;
use state::State;
use std::{
    io::{self, Read},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, Notify, Semaphore},
    time::{sleep_until, timeout, timeout_at, Instant},
};
use tokio_stream::{wrappers::ReceiverStream, StreamExt};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tonic::{transport::Server, Request, Response, Status, Streaming};
use wire::{
    control_request::Frame as Control, transfer_reply::Frame as Reply,
    transfer_request::Frame as Transfer,
};

pub(crate) const CONTROL_BYTES: usize = 4096;
// Budget within the fixed parent allowance for established sockets,
// control backlogs and first frames, independent of admitted runs.
const PENDING: usize = 16;
pub(crate) const BACKLOG: usize = 32;
type ControlTx = mpsc::Sender<Result<wire::ControlReply, Status>>;
type TransferTx = mpsc::Sender<Result<wire::TransferReply, Status>>;
const QUEUE_AGE_SECONDS: u32 = 600;
const QUEUE_AGE: Duration = Duration::from_secs(QUEUE_AGE_SECONDS as u64);

#[derive(Clone, Debug)]
struct Connection {
    rotation: crate::tls::Rotation,
    id: u64,
    start: Instant,
}
struct Config {
    environment: String,
    queue: String,
    misses: u64,
    silence: Duration,
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}
impl Config {
    fn read() -> io::Result<Self> {
        fn number(key: &str, default: u64) -> io::Result<u64> {
            match std::env::var_os(key) {
                None => Ok(default),
                Some(v) => v
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(invalid),
            }
        }
        fn name(key: &str, default: &str) -> io::Result<String> {
            let value = match std::env::var(key) {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => return Ok(default.into()),
                Err(_) => return Err(invalid()),
            };
            if value.is_empty()
                || value.trim() != value
                || value.len() > 1024
                || value.chars().any(char::is_control)
            {
                return Err(invalid());
            }
            Ok(value)
        }
        Ok(Self {
            environment: name("COMPUTE_ENVIRONMENT", "local")?,
            queue: name("COMPUTE_QUEUE", "default")?,
            misses: number("COMPUTE_EXCLUDE_TICKETS", 8)?,
            silence: Duration::from_millis(number("COMPUTE_EXCLUDE_MS", 3000)?),
        })
    }
}

#[derive(Clone)]
struct QueueService {
    control_bytes: usize,
    cfg: Arc<Config>,
    welcome: wire::Welcome,
    large: bool,
    state: Arc<Mutex<State>>,
    wake: Arc<Notify>,
    metrics: Arc<Metrics>,
    opening: Arc<Semaphore>,
    tasks: TaskTracker,
    stop: CancellationToken,
}
fn closed() -> Status {
    Status::unavailable("queue unavailable")
}
fn send(tx: &TransferTx, frame: Reply) -> Result<(), Failure> {
    tx.try_send(Ok(wire::TransferReply { frame: Some(frame) }))
        .map_err(|_| unavailable("cancelled"))
}
fn refuse(tx: &TransferTx, f: Failure) {
    let _ = send(tx, Reply::Refused(wire::Refused { failure: Some(f) }));
}
async fn first<T: Message + Default + 'static>(
    req: Request<Streaming<T>>,
    s: &QueueService,
) -> Result<(Connection, T, Streaming<T>), Box<Status>> {
    let conn = req
        .extensions()
        .get::<Connection>()
        .cloned()
        .ok_or_else(closed)?;
    let _guard = s
        .opening
        .try_acquire()
        .map_err(|_| Status::resource_exhausted("pending calls"))?;
    let mut stream = req.into_inner();
    let frame = tokio::select! {biased;
        _=s.stop.cancelled()=>return Err(Box::new(closed())),
        r=timeout(OPEN_WITHIN,stream.message())=>r.map_err(|_|Status::deadline_exceeded("first frame"))??,
    };
    Ok((
        conn,
        frame.ok_or_else(|| Status::invalid_argument("missing first frame"))?,
        stream,
    ))
}

#[tonic::async_trait]
impl wire::queue_server::Queue for QueueService {
    type ControlStream = ReceiverStream<Result<wire::ControlReply, Status>>;
    type TransferStream = ReceiverStream<Result<wire::TransferReply, Status>>;
    async fn control(
        &self,
        req: Request<Streaming<wire::ControlRequest>>,
    ) -> Result<Response<Self::ControlStream>, Status> {
        let (conn, first, mut stream) = first(req, self).await.map_err(|error| *error)?;
        let Some(Control::Hello(h)) = first.frame else {
            return Err(Status::invalid_argument("expected Hello"));
        };
        h.validate(&self.cfg.environment, &self.cfg.queue)
            .map_err(|_| Status::permission_denied("incompatible Hello"))?;
        let (tx, rx) = mpsc::channel(BACKLOG);
        let owner = h.owner.clone();
        let retired = CancellationToken::new();
        self.state
            .lock()
            .map_err(|_| closed())?
            .join(self, conn.clone(), h, tx, retired.clone())
            .ok_or_else(|| Status::already_exists("duplicate control"))?;
        self.wake.notify_one();
        let service = self.clone();
        self.tasks.spawn(async move {
            let end = conn.start + QUEUE_AGE;
            loop {
                let frame = tokio::select! {
                    _=service.stop.cancelled()=>break,
                    _=retired.cancelled()=>break,
                    _=sleep_until(end)=>break,
                    r=stream.message()=>match r{Ok(Some(item))=>item.frame,_=>break},
                };
                let Some(f) = frame else { break };
                let Ok(mut state) = service.state.lock() else {
                    break;
                };
                if state.message(&owner, conn.id, f, Instant::now()).is_none() {
                    break;
                }
                service.wake.notify_one();
            }
            if let Ok(mut state) = service.state.lock() {
                state.leave(&owner, conn.id)
            }
            service.wake.notify_one();
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
    async fn transfer(
        &self,
        req: Request<Streaming<wire::TransferRequest>>,
    ) -> Result<Response<Self::TransferStream>, Status> {
        let (conn, first, stream) = first(req, self).await.map_err(|error| *error)?;
        let Some(Transfer::Bind(b)) = first.frame else {
            return Err(Status::invalid_argument("expected Bind"));
        };
        let (tx, rx) = mpsc::channel(3);
        let response = Response::new(ReceiverStream::new(rx));
        let hold = self
            .state
            .lock()
            .map_err(|_| closed())?
            .bind(self, &conn, &b, Instant::now());
        let hold = match hold {
            Ok(h) => h,
            Err(f) => {
                self.metrics.record(Some(&f));
                refuse(&tx, f);
                return Ok(response);
            }
        };
        let start = Instant::now();
        let service = self.clone();
        self.tasks.spawn(async move {
            let result = service.run(&b, stream, &tx, start).await;
            // Even a disconnected sender must finish process-group cleanup.
            if service
                .state
                .lock()
                .ok()
                .and_then(|mut s| s.release(&b, hold))
                .is_none()
            {
                service.stop.cancel();
                return;
            }
            service.wake.notify_one();
            match result {
                Err(f) => {
                    service.metrics.record(Some(&f));
                    refuse(&tx, f)
                }
                Ok((mut done, begin, deadline)) => {
                    if Instant::now() >= deadline || tx.is_closed() {
                        service.metrics.record(Some(&if tx.is_closed() {
                            unavailable("cancelled")
                        } else {
                            expired()
                        }));
                        return;
                    }
                    done.total_micros = begin.elapsed().as_micros() as u64;
                    done.worker_sha256 = service.welcome.worker_sha256.clone();
                    service.metrics.record(match &done.outcome {
                        Some(Outcome::Failure(f)) => Some(f),
                        _ => None,
                    });
                    let _ = send(&tx, Reply::Done(done));
                }
            }
        });
        self.wake.notify_one();
        Ok(response)
    }
}

async fn upload(
    mut data: protocol::Upload,
    mut stream: Streaming<wire::TransferRequest>,
) -> Result<Input, Failure> {
    while let Some(part) = stream
        .message()
        .await
        .map_err(|_| unavailable("transfer"))?
    {
        data.push(part)?
    }
    data.finish()
}

impl QueueService {
    async fn run(
        &self,
        b: &wire::Bind,
        mut stream: Streaming<wire::TransferRequest>,
        tx: &TransferTx,
        start: Instant,
    ) -> Result<(Done, Instant, Instant), Failure> {
        let lifetime_ms = protocol::READY_LIFETIME_MS;
        let until = start + Duration::from_millis(lifetime_ms.into());
        if Instant::now() >= until {
            return Err(expired());
        }
        send(
            tx,
            Reply::Ready(wire::Ready {
                ticket: b.ticket,
                generation: b.generation,
                lifetime_ms,
            }),
        )?;
        let next = tokio::select! {biased;
            _=tx.closed()=>return Err(unavailable("cancelled")),
            frame=timeout_at(until,stream.message())=>frame.map_err(|_|expired())?.map_err(|_|unavailable("transfer"))?,
        };
        let begin = Instant::now();
        if begin >= until {
            return Err(expired());
        }
        let Some(Transfer::Open(o)) = next.and_then(|item| item.frame) else {
            return Err(incompatible());
        };
        let deadline = begin + protocol::validate_open(b, &o)?;
        let profile = engine::Profile::named(&b.profile).ok_or_else(incompatible)?;
        let data = protocol::Upload::new(b, o)?;
        // One CPU period for scheduling and another for reaping.
        let end = deadline - Duration::from_millis(200);
        if Instant::now() >= end {
            return Err(expired());
        }
        send(
            tx,
            Reply::Admitted(wire::Admitted {
                worker_sha256: self.welcome.worker_sha256.clone(),
            }),
        )?;
        let done = self
            .admitted(data, stream, tx, profile, deadline, end)
            .await
            .unwrap_or_else(failed);
        Ok((done, begin, deadline))
    }
    async fn admitted(
        &self,
        data: protocol::Upload,
        stream: Streaming<wire::TransferRequest>,
        tx: &TransferTx,
        profile: &'static engine::Profile,
        deadline: Instant,
        end: Instant,
    ) -> Result<Done, Failure> {
        let input = tokio::select! {biased;
            _=tx.closed()=>return Err(unavailable("cancelled")),
            _=sleep_until(end)=>return Err(expired()),
            r=upload(data,stream)=>r?,
        };
        let start = Instant::now();
        if start >= end {
            return Err(expired());
        }
        if tx.is_closed() {
            return Err(unavailable("cancelled"));
        }
        let run_until = end.min(start + Duration::from_millis(profile.deadline_ms));
        let mut done =
            supervisor::execute(&input, profile, tx, &self.metrics, deadline, run_until).await?;
        done.worker_sha256 = self.welcome.worker_sha256.clone();
        done.run_micros = start.elapsed().as_micros() as u64;
        done.total_micros = done.run_micros;
        validate_done(&input.open, &done)?;
        Ok(done)
    }

    async fn drive(&self) -> Result<(), Error> {
        loop {
            self.state
                .lock()
                .map_err(|_| invalid())?
                .tick(self, Instant::now())
                .ok_or_else(invalid)?;
            if self.stop.is_cancelled() {
                self.metrics.shutdown();
                return Ok(());
            }
            tokio::select! {
                _=self.stop.cancelled()=>{},
                _=self.wake.notified()=>{},
                _=tokio::time::sleep(Duration::from_millis(40))=>{},
            }
        }
    }
}
pub(super) async fn serve(
    listener: TcpListener,
    ops: TcpListener,
    credentials: Credentials,
    large: bool,
    stop: CancellationToken,
    digest: Vec<u8>,
) -> Result<(), Error> {
    let cfg=Arc::new(Config::read().inspect_err(|_|tracing::error!("check COMPUTE_ENVIRONMENT, COMPUTE_QUEUE, COMPUTE_EXCLUDE_TICKETS and COMPUTE_EXCLUDE_MS"))?);
    let ledger = Ledger::discover(large)?;
    let sockets = Arc::new(Semaphore::new(ledger.connections()));
    let initial = ledger.snapshot()?;
    let ceiling = initial
        .usable
        .runs
        .min(initial.usable.bytes / protocol::STANDARD_RESERVATION_BYTES);
    let streams = u32::try_from(ceiling.saturating_add(PENDING as u64 + 1))?;
    let metrics = Arc::new(Metrics::new());
    metrics.capacity(true, Some(initial), 0, false);
    let tasks = TaskTracker::new();
    let mut worker = vec![0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut worker)?;
    let mut profiles = Vec::new();
    for p in [STANDARD, LARGE]
        .into_iter()
        .take(if large { 2 } else { 1 })
    {
        profiles.push(
            protocol::profile(p, engine::BASE_FUEL, engine::FUEL_PER_BYTE)
                .map_err(|_| invalid())?,
        );
    }
    let welcome = wire::Welcome {
        worker,
        worker_sha256: digest,
        profiles,
        protocol_version: protocol::PROTOCOL_VERSION,
        nonce: Vec::new(),
        connection_age_seconds: QUEUE_AGE_SECONDS,
    };
    let service = QueueService {
        control_bytes: ledger.control_bytes()?,
        cfg,
        welcome,
        large,
        metrics: metrics.clone(),
        tasks: tasks.clone(),
        stop: stop.clone(),
        state: Arc::new(Mutex::new(State::new(ledger))),
        opening: Arc::new(Semaphore::new(PENDING)),
        wake: Arc::new(Notify::new()),
    };
    let counters = metrics.clone();
    let mut sequence = 0u64;
    let incoming = credentials
        .incoming(listener, stop.clone(), metrics.clone())
        .await?
        .filter_map(move |result| {
            let Ok(permit) = sockets.clone().try_acquire_owned() else {
                counters.connection_refused();
                return None;
            };
            sequence = sequence.checked_add(1)?;
            Some(result.map(|(io, rotation)| {
                let connection = Connection {
                    id: sequence,
                    start: Instant::now(),
                    rotation,
                };
                transport::Socket::new(io, connection, permit)
            }))
        });
    // A test can ask tonic to send GOAWAY before the hard socket deadline.
    #[cfg(feature = "test-engine")]
    let age = std::env::var("COMPUTE_TEST_GOAWAY_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(QUEUE_AGE);
    #[cfg(not(feature = "test-engine"))]
    let age = QUEUE_AGE;
    let rpc = Server::builder()
        .max_connection_age(age)
        .max_concurrent_streams(streams)
        .initial_connection_window_size(1 << 20)
        .initial_stream_window_size(65535)
        .add_service(transport::Routes(
            wire::queue_server::QueueServer::new(service.clone()),
            service.control_bytes,
        ))
        .serve_with_incoming_shutdown(incoming, stop.clone().cancelled_owned());
    let result = tokio::select! {
        r=async{service.drive().await?;tokio::time::sleep(Duration::from_secs(48)).await;Ok(())}=>r,
        r=rpc=>r.map_err(Error::from),
        r=std::future::IntoFuture::into_future(axum::serve(ops,metrics.routes()))=>r.map_err(Error::from),
    };
    stop.cancel();
    tasks.close();
    tasks.wait().await;
    result
}
