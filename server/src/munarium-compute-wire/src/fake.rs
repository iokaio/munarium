// SPDX-License-Identifier: Apache-2.0
//! Scripted test double. Uses the generated gRPC transport over an in-memory
//! duplex stream. It never parses a program or reads from a network socket.
use crate::{
    v2::{
        done::Outcome,
        queue_server::{Queue, QueueServer},
        transfer_reply::Frame,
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
    pub description: Welcome,
    offers: Arc<Mutex<std::collections::HashMap<u64, Offer>>>,
    ticket: Arc<AtomicU64>,
    pub refusal: Option<Failure>,
    /// Returned verbatim to allow tests of malformed replies. By default
    /// the result is null and rows_read matches the manifest.
    pub done: Option<Done>,
    pub delay: Duration,
    pub withhold_cleanup: bool,
    pause: Option<Pause>,
    pub disconnect: Option<Disconnect>,
    slots: Arc<Semaphore>,
    bytes: Arc<AtomicU64>,
    cancellations: Arc<AtomicU64>,
    opened: Arc<Mutex<Vec<(String, u64)>>>,
}

impl Default for FakeWorker {
    fn default() -> Self {
        static ID: AtomicU64 = AtomicU64::new(1);
        let limits = standard_limits(1_000_000_000, 256);
        Self {
            ticket: Default::default(),
            offers: Default::default(),
            description: Welcome {
                protocol_version: PROTOCOL_VERSION,
                worker_sha256: vec![7; 32],
                worker: u128::from(ID.fetch_add(1, Ordering::Relaxed))
                    .to_be_bytes()
                    .to_vec(),
                nonce: vec![],
                connection_age_seconds: 600,
                profiles: vec![limits],
            },
            refusal: None,
            done: None,
            delay: Duration::ZERO,
            withhold_cleanup: false,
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
        worker
            .description
            .profiles
            .push(large_limits(1_000_000_000, 256));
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

    /// Configure the fake first, then pass the channel to QueueClient::new.
    /// Cloned workers and channels share admission slots and counters.
    pub fn channel(&self) -> Channel {
        let (tx, rx) = mpsc::channel(1);
        let service = QueueServer::new(self.clone()).max_decoding_message_size(MAX_REQUEST_BYTES);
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
        mut input: Streaming<TransferRequest>,
        o: Open,
        mut upload: queue::Upload,
    ) -> Result<Done, Box<Status>> {
        while let Some(request) = input.message().await? {
            if let Some(transfer_request::Frame::Table(bytes)) = &request.frame {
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

type Control = mpsc::Sender<Result<ControlReply, Status>>;
struct Offer {
    hello: Hello,
    members: Membership,
    pull: Pull,
    control: Control,
}
struct CleanupGuard(Control, u64, u64);
impl Drop for CleanupGuard {
    fn drop(&mut self) {
        let _ = self.0.try_send(Ok(ControlReply {
            frame: Some(control_reply::Frame::Cleanup(Cleanup {
                ticket: self.1,
                generation: self.2,
            })),
        }));
    }
}

#[tonic::async_trait]
impl Queue for FakeWorker {
    type ControlStream = ReceiverStream<Result<ControlReply, Status>>;
    type TransferStream = ReceiverStream<Result<TransferReply, Status>>;
    async fn control(
        &self,
        request: Request<Streaming<ControlRequest>>,
    ) -> Result<Response<Self::ControlStream>, Status> {
        use control_reply::Frame as R;
        use control_request::Frame as F;
        let mut rx = request.into_inner();
        let Some(F::Hello(hello)) = rx.message().await?.and_then(|r| r.frame) else {
            return Err(Status::invalid_argument("expected Hello"));
        };
        let (tx, output) = mpsc::channel(16);
        let members = Membership {
            owners: vec![hello.owner.clone()],
            revision: 1,
        };
        let mut welcome = self.description.clone();
        welcome.nonce.clone_from(&hello.nonce);
        let message = |frame| ControlReply { frame: Some(frame) };
        let capacity = Capacity {
            usable_bytes: 2 << 30,
            usable_millicores: 1000,
            usable_runs: 2,
            ..Default::default()
        };
        for r in [
            R::Welcome(welcome.clone()),
            R::Membership(members.clone()),
            R::Capacity(capacity),
        ] {
            tx.send(Ok(message(r)))
                .await
                .map_err(|_| Status::unavailable("control"))?;
        }
        let fake = self.clone();
        tokio::spawn(async move {
            let mut ping = tokio::time::interval(Duration::from_millis(150));
            let mut waiting = false;
            let mut outstanding = None;
            loop {
                let reply = tokio::select! {
                    _=tx.closed()=>break,
                    _=ping.tick()=> {
                        if tx.send(Ok(message(R::Ping(1)))).await.is_err(){break;}
                        if !waiting {continue;}
                        if let Some((_,since))=outstanding {
                            if tokio::time::Instant::now() < since {continue;}
                        }
                        let pull=Pull{worker:welcome.worker.clone(),ticket:fake.ticket.fetch_add(1,Ordering::Relaxed)+1,revision:1,lookup_owner:hello.owner.clone(),lifetime_ms:750,fits:welcome.profiles.iter().map(|p|p.profile.clone()).collect()};
                        if let Ok(mut offers)=fake.offers.lock(){
                            if let Some((n,_))=outstanding.take(){offers.remove(&n);}
                            offers.insert(pull.ticket,Offer{hello:hello.clone(),members:members.clone(),pull:pull.clone(),control:tx.clone()});
                        }
                        outstanding=Some((pull.ticket,tokio::time::Instant::now()+Duration::from_millis(750)));
                        R::Pull(pull)
                    }
                    msg=rx.message()=>match msg {
                        Ok(Some(r))=>match r.frame {
                            Some(F::Demand(d))=>{waiting=d.waiting;continue;}
                            Some(F::Head(h)) if !h.owner.is_empty()=>R::Head(h),
                            _=>continue,
                        },
                        _=>break,
                    }
                };
                if tx.send(Ok(message(reply))).await.is_err() {
                    break;
                }
            }
            if let (Some((n, _)), Ok(mut offers)) = (outstanding, fake.offers.lock()) {
                offers.remove(&n);
            }
        });
        Ok(Response::new(ReceiverStream::new(output)))
    }

    async fn transfer(
        &self,
        request: Request<Streaming<TransferRequest>>,
    ) -> Result<Response<Self::TransferStream>, Status> {
        let mut input = request.into_inner();
        let Some(transfer_request::Frame::Bind(bind)) =
            input.message().await?.and_then(|r| r.frame)
        else {
            return Err(Status::invalid_argument("expected Bind"));
        };
        let offer = self
            .offers
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&bind.ticket))
            .ok_or_else(|| Status::invalid_argument("ticket"))?;
        let cleanup = (!self.withhold_cleanup)
            .then(|| CleanupGuard(offer.control, bind.ticket, bind.generation));
        let (tx, rx) = mpsc::channel(2);
        if let Err(f) = bind.validate(&offer.hello, &offer.members, &offer.pull) {
            let _ = tx.try_send(Ok(TransferReply {
                frame: Some(Frame::Refused(Refused { failure: Some(f) })),
            }));
            return Ok(Response::new(ReceiverStream::new(rx)));
        }
        let _ = tx.try_send(Ok(TransferReply {
            frame: Some(Frame::Ready(Ready {
                ticket: bind.ticket,
                generation: bind.generation,
                lifetime_ms: 1000,
            })),
        }));
        let worker = self.clone();
        tokio::spawn(async move {
            let _cleanup = cleanup;
            let Some(transfer_request::Frame::Open(o)) =
                input.message().await.ok().flatten().and_then(|r| r.frame)
            else {
                return;
            };
            if let Ok(mut opened) = worker.opened.lock() {
                opened.push((o.profile.clone(), o.deadline_ms));
            }
            if worker.disconnect == Some(Disconnect::Open) {
                return;
            }
            let admission = queue::validate_open(&bind, &o).and_then(|budget| {
                if let Some(f) = worker.refusal.clone() {
                    return Err(f);
                }
                let permits = if o.profile == LARGE { 2 } else { 1 };
                let slot = worker
                    .slots
                    .clone()
                    .try_acquire_many_owned(permits)
                    .map_err(|_| {
                        Failure::new(FailureKind::Overloaded, "busy", "All slots are busy.")
                    })?;
                Ok((budget, slot, queue::Upload::new(&bind, o.clone())?))
            });
            let (budget, _slot, upload) = match admission {
                Err(f) => {
                    let _ = tx
                        .send(Ok(TransferReply {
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
                .send(Ok(TransferReply {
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
                        .send(r.map_err(|e| *e).map(|d| TransferReply {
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
