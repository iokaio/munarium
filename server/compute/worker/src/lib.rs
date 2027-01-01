// SPDX-License-Identifier: Apache-2.0
//! Linux compute service. Only a fresh child enters the engine.
#![cfg(target_os = "linux")]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]
#[cfg(all(feature = "test-engine", not(debug_assertions)))]
compile_error!("the test engine is restricted to debug builds");

mod child;
mod metrics;
mod supervisor;
mod tls;
pub use child::run as run_child;
pub use tls::{listen, Credentials};

use metrics::Metrics;
use munarium_compute_wire::{
    v1::{
        compute_server::{Compute, ComputeServer},
        done::Outcome,
        run_reply::Frame,
        FailureKind::*,
        *,
    },
    *,
};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, Semaphore},
    time::{sleep_until, timeout_at, Instant},
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tonic::{transport::Server, Request, Response, Status, Streaming};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
/// From the accepted call to its Open frame. No slot is held meanwhile.
const OPEN_WITHIN: Duration = Duration::from_secs(5);
/// A connection closes after this time, when its calls have ended. It then
/// takes the present certificates to open the next one.
fn connection_age() -> Duration {
    #[cfg(feature = "test-engine")]
    if let Some(ms) = std::env::var("COMPUTE_TEST_CONNECTION_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    Duration::from_secs(60)
}
type Replies = mpsc::Sender<Result<RunReply, Status>>;

fn unavailable(reason: &str) -> Failure {
    Failure::new(ComputeUnavailable, reason, "Compute unavailable.")
}
fn expired() -> Failure {
    Failure::new(ComputeTimeout, "deadline", "Compute deadline exceeded.")
}
fn limits() -> Limits {
    standard_limits(engine::BASE_FUEL, engine::FUEL_PER_BYTE)
}

#[derive(Clone)]
struct Service {
    digest: Vec<u8>,
    slots: Arc<Semaphore>,
    opening: Arc<Semaphore>,
    stop: CancellationToken,
    tasks: TaskTracker,
    metrics: Arc<Metrics>,
}

fn frame(frame: Frame) -> RunReply {
    RunReply { frame: Some(frame) }
}

async fn receive(mut upload: Upload, mut stream: Streaming<RunRequest>) -> Result<Input, Failure> {
    while let Some(chunk) = stream
        .message()
        .await
        .map_err(|_| unavailable("transfer"))?
    {
        upload.push(chunk)?;
    }
    upload.finish()
}

impl Service {
    async fn work(
        &self,
        stream: Streaming<RunRequest>,
        upload: Upload,
        tx: &Replies,
        deadline: Instant,
    ) -> Done {
        // Reserve part of the caller's budget for kill, reap and final checks.
        let end = deadline - Duration::from_millis(100);
        let received = tokio::select! {
            biased;
            _=tx.closed()=>Err(unavailable("cancelled")),
            _=sleep_until(end)=>Err(expired()),
            r=receive(upload,stream)=>r
        };
        let input = match received {
            Ok(i) => i,
            Err(f) => return failed(f),
        };
        let start = Instant::now();
        let run_until = end.min(start + Duration::from_millis(engine::MAX_DEADLINE_MS));
        if start >= run_until {
            return failed(expired());
        }
        let result = supervisor::execute(&input, tx, &self.metrics, deadline, run_until).await;
        let elapsed = start.elapsed().as_micros() as u64;
        let mut done = result.unwrap_or_else(failed);
        done.worker_sha256 = self.digest.clone();
        done.run_micros = elapsed;
        done.total_micros = elapsed;
        if let Err(f) = validate_done(&input.open, &done) {
            done.outcome = Some(Outcome::Failure(f))
        }
        done
    }

    fn refuse(&self, tx: Replies, f: Failure) {
        self.metrics.record(Some(&f));
        let _ = tx.try_send(Ok(frame(Frame::Refused(Refused { failure: Some(f) }))));
    }
}

fn failed(f: Failure) -> Done {
    Done {
        outcome: Some(Outcome::Failure(f)),
        ..Default::default()
    }
}

#[tonic::async_trait]
impl Compute for Service {
    type RunStream = ReceiverStream<Result<RunReply, Status>>;
    async fn describe(
        &self,
        _: Request<DescribeRequest>,
    ) -> Result<Response<DescribeReply>, Status> {
        let profile = limits();
        Ok(Response::new(DescribeReply {
            protocol_version: PROTOCOL_VERSION,
            worker_sha256: self.digest.clone(),
            slots: profile.slots,
            available_slots: self.slots.available_permits() as u32,
            profiles: vec![profile],
        }))
    }
    async fn run(
        &self,
        request: Request<Streaming<RunRequest>>,
    ) -> Result<Response<Self::RunStream>, Status> {
        let start = Instant::now();
        let opening = self
            .opening
            .try_acquire()
            .map_err(|_| Status::resource_exhausted("too many pending calls"))?;
        let mut stream = request.into_inner();
        let first = tokio::select! {
            _ = self.stop.cancelled()=> return Err(Status::unavailable("shutdown")),
            frame = timeout_at(start + OPEN_WITHIN, stream.message())=>frame.map_err(|_| Status::deadline_exceeded("Open expired"))??,
        };
        drop(opening);
        let Some(run_request::Frame::Open(o)) = first.and_then(|r| r.frame) else {
            return Err(Status::invalid_argument("expected Open"));
        };
        let (tx, rx) = mpsc::channel(2);
        let response = Response::new(ReceiverStream::new(rx));
        let admission = validate_open(&o).and_then(|budget| {
            let deadline = start + budget;
            if deadline <= Instant::now() {
                return Err(expired());
            }
            if self.stop.is_cancelled() {
                return Err(unavailable("shutdown"));
            }
            let slot = self
                .slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| Failure::new(Overloaded, "busy", "All slots busy."))?;
            Ok((deadline, slot, Upload::new(o)?))
        });
        let (deadline, slot, upload) = match admission {
            Ok(a) => a,
            Err(f) => {
                self.refuse(tx, f);
                return Ok(response);
            }
        };
        let service = self.clone();
        self.tasks.spawn(async move {
            let admitted = Admitted {
                worker_sha256: service.digest.clone(),
            };
            if tx.try_send(Ok(frame(Frame::Admitted(admitted)))).is_err() {
                return;
            }
            let mut done = service.work(stream, upload, &tx, deadline).await;
            drop(slot);
            done.worker_sha256 = service.digest;
            done.total_micros = start.elapsed().as_micros() as u64;
            if Instant::now() >= deadline || tx.is_closed() {
                let f = if tx.is_closed() {
                    unavailable("cancelled")
                } else {
                    expired()
                };
                service.metrics.record(Some(&f));
                return;
            }
            let failure = match &done.outcome {
                Some(Outcome::Failure(f)) => Some(f),
                _ => None,
            };
            service.metrics.record(failure);
            let _ = tx.try_send(Ok(frame(Frame::Done(done))));
        });
        Ok(response)
    }
}

pub async fn serve(
    listener: TcpListener,
    ops: TcpListener,
    credentials: Credentials,
    stop: CancellationToken,
) -> Result<(), Error> {
    supervisor::prepare_parent()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open("/proc/self/exe")?, &mut hash)?;
    let slots = Arc::new(Semaphore::new(limits().slots as usize));
    let metrics = Arc::new(Metrics::new(slots.clone()));
    let tasks = TaskTracker::new();
    let service = Service {
        digest: hash.finalize().to_vec(),
        slots: slots.clone(),
        opening: Arc::new(Semaphore::new(16)),
        stop: stop.clone(),
        tasks: tasks.clone(),
        metrics: metrics.clone(),
    };
    let incoming = credentials
        .incoming(listener, stop.clone(), metrics.clone())
        .await?;
    let grpc = ComputeServer::new(service)
        .max_decoding_message_size(MAX_REQUEST_BYTES)
        .max_encoding_message_size(MAX_REPLY_BYTES);
    let rpc = Server::builder()
        .max_connection_age(connection_age())
        .max_concurrent_streams(32)
        .add_service(grpc)
        .serve_with_incoming_shutdown(incoming, stop.clone().cancelled_owned());
    let result = tokio::select! {
        _=async {stop.cancelled().await;slots.close();tokio::time::sleep(Duration::from_millis(u64::from(limits().request_millis)+1000)).await}=>Ok(()),
        r=rpc=>r.map_err(Error::from),
        r=std::future::IntoFuture::into_future(axum::serve(ops,metrics.routes()))=>r.map_err(Error::from),
    };
    stop.cancel();
    slots.close();
    tasks.close();
    tasks.wait().await;
    result
}

#[test]
fn profiles_match() {
    let l = limits();
    assert_eq!(l.rows, engine::MAX_ROWS);
    assert_eq!(l.table_bytes, engine::MAX_TABLE_BYTES);
    assert_eq!(l.program_bytes, u64::from(engine::MAX_PROGRAM_BYTES));
    assert_eq!(l.output_bytes, u64::from(engine::MAX_OUTPUT_BYTES));
    assert_eq!(l.error_bytes, u64::from(engine::MAX_ERROR_BYTES));
    assert_eq!(MAX_DEPTH, engine::MAX_DEPTH as usize);
    assert_eq!(MAX_COLUMNS, engine::MAX_COLUMNS as usize);
    assert_eq!(l.sandbox_bytes, engine::SANDBOX_BYTES);
    assert_eq!(l.process_bytes, engine::PROCESS_BYTES);
    assert_eq!(u64::from(l.run_millis), engine::MAX_DEADLINE_MS);
    assert_eq!(l.fuel_base, engine::BASE_FUEL);
    assert_eq!(l.fuel_per_byte, engine::FUEL_PER_BYTE);
    assert_eq!((l.request_millis, l.slots), (15_000, 2));
}
