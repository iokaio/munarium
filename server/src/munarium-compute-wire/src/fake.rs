// SPDX-License-Identifier: Apache-2.0
//! Scripted test double. Uses the generated gRPC transport over an in-memory
//! duplex stream. It never parses a program or reads from a network socket.
use crate::{
    v1::{
        compute_server::{Compute, ComputeServer},
        done::Outcome,
        run_reply::Frame,
        *,
    },
    *,
};
use hyper_util::rt::TokioIo;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{
    transport::{Channel, Endpoint, Server},
    Request, Response, Status, Streaming,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Disconnect {
    Open,
    Admitted,
    Uploaded,
}

#[derive(Clone)]
pub struct FakeWorker {
    pub description: DescribeReply,
    pub refusal: Option<Failure>,
    /// Returned verbatim to allow tests of malformed replies. By default
    /// the result is null and rows_read matches the manifest.
    pub done: Option<Done>,
    pub delay: Duration,
    pause: Option<Pause>,
    pub disconnect: Option<Disconnect>,
    slots: Arc<Semaphore>,
    bytes: Arc<AtomicU64>,
    cancellations: Arc<AtomicU64>,
    opened: Arc<Mutex<Vec<(String, u64)>>>,
}

impl Default for FakeWorker {
    fn default() -> Self {
        let limits = standard_limits(1, 1);
        Self {
            description: DescribeReply {
                protocol_version: PROTOCOL_VERSION,
                worker_sha256: vec![7; 32],
                slots: limits.slots,
                available_slots: limits.slots,
                profiles: vec![limits],
            },
            refusal: None,
            done: None,
            delay: Duration::ZERO,
            pause: None,
            disconnect: None,
            slots: Arc::new(Semaphore::new(2)),
            bytes: Arc::default(),
            cancellations: Arc::default(),
            opened: Arc::default(),
        }
    }
}

impl FakeWorker {
    /// As with the large setting in the worker.
    pub fn with_large() -> Self {
        let mut worker = Self::default();
        worker.description.profiles.push(large_limits(1, 1));
        worker
    }
}

/// One notification and one permit per validated upload. A test can change
/// state between admission and completion without relying on a timer.
#[derive(Clone)]
pub struct Pause {
    arrived: Arc<Semaphore>,
    resume: Arc<Semaphore>,
}
impl Pause {
    pub async fn wait(&self) {
        if let Ok(permit) = self.arrived.acquire().await {
            permit.forget()
        }
    }
    pub fn resume(&self) {
        self.resume.add_permits(1)
    }
}
impl FakeWorker {
    pub fn pause_after_upload(&mut self) -> Pause {
        let pause = Pause {
            arrived: Arc::new(Semaphore::new(0)),
            resume: Arc::new(Semaphore::new(0)),
        };
        self.pause = Some(pause.clone());
        pause
    }
    pub fn table_bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    /// The profile and the remaining milliseconds of each request so far.
    pub fn opened(&self) -> Vec<(String, u64)> {
        self.opened.lock().map(|v| v.clone()).unwrap_or_default()
    }
    pub fn cancelled(&self) -> u64 {
        self.cancellations.load(Ordering::Relaxed)
    }
    pub fn available_slots(&self) -> usize {
        self.slots.available_permits()
    }

    /// Configure the fake first, then pass the channel to ComputeClient::new.
    /// Cloned workers and channels share admission slots and counters.
    pub fn channel(&self) -> Channel {
        let (tx, rx) = mpsc::channel(1);
        let service = ComputeServer::new(self.clone()).max_decoding_message_size(MAX_REQUEST_BYTES);
        tokio::spawn(async move {
            let _ = Server::builder()
                .add_service(service)
                .serve_with_incoming(ReceiverStream::new(rx))
                .await;
        });
        Endpoint::from_static("http://compute.invalid").connect_with_connector_lazy(
            tower::service_fn(move |_| {
                let tx = tx.clone();
                async move {
                    let (client, server) = tokio::io::duplex(65536);
                    tx.send(Ok::<_, std::io::Error>(server))
                        .await
                        .map_err(|_| std::io::ErrorKind::BrokenPipe)?;
                    Ok::<_, std::io::Error>(TokioIo::new(client))
                }
            }),
        )
    }

    async fn receive(
        &self,
        mut input: Streaming<RunRequest>,
        o: Open,
        mut upload: Upload,
    ) -> Result<Done, Box<Status>> {
        while let Some(request) = input.message().await? {
            if let Some(run_request::Frame::Table(bytes)) = &request.frame {
                self.bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            }
            if let Err(f) = upload.push(request) {
                return Ok(self.error(f));
            }
        }
        if let Err(f) = upload.finish() {
            return Ok(self.error(f));
        }
        if self.disconnect == Some(Disconnect::Uploaded) {
            return Err(Status::unavailable("test disconnect").into());
        }
        if let Some(pause) = &self.pause {
            pause.arrived.add_permits(1);
            if let Ok(permit) = pause.resume.acquire().await {
                permit.forget()
            }
        }
        tokio::time::sleep(self.delay).await;
        if let Some(done) = &self.done {
            return Ok(done.clone());
        }
        if o.output_bytes < 4 {
            return Ok(self.error(Failure::limited(FailureKind::ProgramLimit, "output")));
        }
        Ok(Done {
            outcome: Some(Outcome::CanonicalJson(b"null".to_vec())),
            rows_read: o.expected_rows.unwrap_or_default(),
            worker_sha256: self.description.worker_sha256.clone(),
            ..Default::default()
        })
    }
    fn error(&self, f: Failure) -> Done {
        Done {
            outcome: Some(Outcome::Failure(f)),
            worker_sha256: self.description.worker_sha256.clone(),
            ..Default::default()
        }
    }
}

#[tonic::async_trait]
impl Compute for FakeWorker {
    type RunStream = ReceiverStream<Result<RunReply, Status>>;
    async fn describe(
        &self,
        _: Request<DescribeRequest>,
    ) -> Result<Response<DescribeReply>, Status> {
        Ok(Response::new(DescribeReply {
            available_slots: self.available_slots() as u32,
            ..self.description.clone()
        }))
    }
    async fn run(
        &self,
        request: Request<Streaming<RunRequest>>,
    ) -> Result<Response<Self::RunStream>, Status> {
        let mut input = request.into_inner();
        let Some(run_request::Frame::Open(o)) = input.message().await?.and_then(|r| r.frame) else {
            return Err(Status::invalid_argument("expected Open"));
        };
        if let Ok(mut opened) = self.opened.lock() {
            opened.push((o.profile.clone(), o.deadline_ms));
        }
        if self.disconnect == Some(Disconnect::Open) {
            return Err(Status::unavailable("test disconnect"));
        }
        let (tx, rx) = mpsc::channel(2);
        let offered = |o: &Open| {
            let mut profiles = self.description.profiles.iter();
            profiles.any(|l| l.profile == o.profile)
        };
        let admission = validate_open(&o).and_then(|budget| {
            if !offered(&o) {
                return Err(incompatible());
            }
            if let Some(f) = self.refusal.clone() {
                return Err(f);
            }
            // A large run is the only one.
            let permits = if o.profile == LARGE { 2 } else { 1 };
            let slots = self.slots.clone().try_acquire_many_owned(permits);
            let slot = slots.map_err(|_| {
                Failure::new(FailureKind::Overloaded, "busy", "All slots are busy.")
            })?;
            Ok((budget, slot, Upload::new(o.clone())?))
        });
        let worker = self.clone();
        tokio::spawn(async move {
            let (budget, _slot, upload) = match admission {
                Err(f) => {
                    let _ = tx
                        .send(Ok(RunReply {
                            frame: Some(Frame::Refused(Refused { failure: Some(f) })),
                        }))
                        .await;
                    return;
                }
                Ok(a) => a,
            };
            let admitted = Admitted {
                worker_sha256: worker.description.worker_sha256.clone(),
            };
            if tx
                .send(Ok(RunReply {
                    frame: Some(Frame::Admitted(admitted)),
                }))
                .await
                .is_err()
            {
                worker.cancellations.fetch_add(1, Ordering::Relaxed);
                return;
            }
            if worker.disconnect == Some(Disconnect::Admitted) {
                return;
            }
            let result = tokio::select! {
                biased;
                _=tx.closed()=>None,
                _=tokio::time::sleep(budget)=>Some(Ok(worker.error(Failure::new(FailureKind::ComputeTimeout,"deadline","Request expired.")))),
                r=worker.receive(input,o,upload)=>Some(r)
            };
            if let Some(r) = result {
                if r.is_ok() || worker.disconnect.is_some() {
                    let _ = tx
                        .send(r.map_err(|e| *e).map(|d| RunReply {
                            frame: Some(Frame::Done(d)),
                        }))
                        .await;
                    return;
                }
            }
            worker.cancellations.fetch_add(1, Ordering::Relaxed);
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}
