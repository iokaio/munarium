// SPDX-License-Identifier: Apache-2.0
//! One authenticated queue owner shared by the worker integration tests.
use super::{Fixture, GUARD};
use munarium_compute_wire::v2::{
    self as wire, control_reply::Frame as Event, control_request::Frame as SendControl,
    queue_client::QueueClient, transfer_reply::Frame as Data, transfer_request::Frame as SendData,
};
use tokio::{
    sync::{mpsc, watch},
    time::{timeout, Duration},
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{transport::Channel, Streaming};

// Retain both profile histories even when the reader coalesces several Pulls.
#[derive(Default)]
pub struct Offers {
    pub latest: u64,
    pub standard: u64,
    pub large: u64,
}

pub struct Owner {
    pub offers: watch::Receiver<Offers>,
    pub client: QueueClient<Channel>,
    pub hello: wire::Hello,
    pub welcome: wire::Welcome,
    pub last: Option<wire::Bind>,
    pub capacity: watch::Receiver<wire::Capacity>,
    events: mpsc::Receiver<Event>,
    _requests: mpsc::Sender<wire::ControlRequest>,
}
pub fn hello(id: u8) -> wire::Hello {
    wire::Hello {
        environment: "lab".into(),
        queue: "red".into(),
        owner: vec![id; 16],
        nonce: vec![id + 30; 16],
        protocol_version: 2,
    }
}
pub fn client(f: &Fixture, name: &str) -> QueueClient<Channel> {
    QueueClient::new(
        f.endpoint("worker.test", Some(f.ca.identity(name)))
            .connect_lazy(),
    )
}
pub async fn control(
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
    pub async fn connect(f: &Fixture, id: u8) -> Self {
        Self::with_target(f, id, id).await
    }
    pub async fn with_target(f: &Fixture, id: u8, target: u8) -> Self {
        Self::start(client(f, "server.test"), id, target).await
    }
    pub async fn start(client: QueueClient<Channel>, id: u8, target: u8) -> Self {
        Self::register(client, hello(id), target).await.unwrap()
    }
    pub async fn register(
        mut client: QueueClient<Channel>,
        hello: wire::Hello,
        target: u8,
    ) -> Result<Self, Box<tonic::Status>> {
        let id = hello.owner[0];
        let (tx, r) = control(&mut client, hello.clone()).await;
        let mut stream = r?;
        let Some(Event::Welcome(welcome)) = stream
            .message()
            .await?
            .ok_or_else(|| tonic::Status::unavailable("missing Welcome"))?
            .frame
        else {
            panic!()
        };
        welcome
            .validate(&hello.nonce, engine::BASE_FUEL, engine::FUEL_PER_BYTE)
            .unwrap();
        let (reports, capacity_rx) = watch::channel(wire::Capacity::default());
        let (out, events) = mpsc::channel(128);
        let (pulls, offers) = watch::channel(Offers::default());
        let keep = tx.clone();
        tokio::spawn(async move {
            let mut members = wire::Membership::default();
            let mut capacity = false;
            while let Ok(Some(reply)) =
                tokio::select! { _=out.closed()=>return, r=stream.message()=>r }
            {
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
                    Event::Capacity(c) => {
                        capacity = true;
                        reports.send_replace(c);
                    }
                    Event::Membership(m) => {
                        m.validate(members.revision).unwrap();
                        members = m
                    }
                    Event::Pull(p) => {
                        assert!(capacity);
                        capacity = false;
                        assert_eq!(p.revision, members.revision);
                        pulls.send_modify(|seen| {
                            seen.latest = p.ticket;
                            for profile in &p.fits {
                                match profile.as_str() {
                                    munarium_compute_wire::STANDARD => seen.standard = p.ticket,
                                    munarium_compute_wire::LARGE => seen.large = p.ticket,
                                    _ => panic!("unexpected profile"),
                                }
                            }
                        });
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
        Ok(Self {
            offers,
            last: None,
            capacity: capacity_rx,
            client,
            hello,
            welcome,
            events,
            _requests: tx,
        })
    }
    /// Only for a held connection with no pending bind or cleanup assertion.
    /// The stream reader forwards queue events before reading the next
    /// capacity report. Leaving them queued eventually blocks that reader.
    pub async fn idle_capacity(&mut self) -> Result<(), Box<tonic::Status>> {
        let closed = || Box::new(tonic::Status::unavailable("control closed"));
        timeout(GUARD, async {
            loop {
                tokio::select! {
                    biased;
                    event = self.events.recv() => { event.ok_or_else(closed)?; }
                    report = self.capacity.changed() => return report.map_err(|_| closed()),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "held connection received no capacity report within 30 seconds, events {}/{}",
                self.events.len(),
                self.events.max_capacity()
            )
        })
    }
    pub async fn event(&mut self) -> Event {
        timeout(GUARD, self.events.recv()).await.unwrap().unwrap()
    }
    pub async fn bind(&mut self, o: &wire::Open) -> wire::Bind {
        loop {
            if let Event::Head(p) = self.event().await {
                if p.owner == self.hello.owner && p.ticket == self.offers.borrow().latest {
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
    pub async fn cleanup(&mut self, b: &wire::Bind) {
        loop {
            if let Event::Cleanup(end) = self.event().await {
                assert_eq!((end.ticket, end.generation), (b.ticket, b.generation));
                return;
            }
        }
    }
}
pub type Upload = mpsc::Sender<wire::TransferRequest>;
pub type Replies = Streaming<wire::TransferReply>;
pub async fn send(tx: &Upload, frame: SendData) {
    tx.send(wire::TransferRequest { frame: Some(frame) })
        .await
        .unwrap()
}
pub async fn next(r: &mut Replies) -> Data {
    timeout(Duration::from_secs(50), r.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .frame
        .unwrap()
}
pub async fn begin(c: &mut QueueClient<Channel>, b: &wire::Bind) -> (Upload, Replies) {
    let (tx, rx) = mpsc::channel(2);
    send(&tx, SendData::Bind(b.clone())).await;
    let r = c
        .transfer(ReceiverStream::new(rx))
        .await
        .unwrap()
        .into_inner();
    (tx, r)
}
