// SPDX-License-Identifier: Apache-2.0
//! The worker supplies capacity. Only its designated lookup owner may
//! consume a ticket in PostgreSQL. Head is a routing hint, never a grant.
use super::registry::Registry;
use munarium_compute_wire::{
    queue::{HeadStatus, PROTOCOL_VERSION},
    v2::{
        self, control_reply::Frame as Reply, control_request::Frame as SendFrame,
        queue_client::QueueClient,
    },
};
use munarium_store_pg::compute::queue::{Claim, Reservation, Ticket};
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::Instant};
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;
use uuid::Uuid;

struct Active {
    offer: v2::Pull,
    expires: Instant,
    selected: bool,
}

#[derive(Default)]
struct Session {
    members: v2::Membership,
    capacity: Option<v2::Capacity>,
    sequence: u64,
    active: Option<Active>,
    looking_up: bool,
    claiming: bool,
}

impl Session {
    fn membership(&mut self, m: v2::Membership) -> Result<(), ()> {
        m.validate(self.members.revision).map_err(|_| ())?;
        self.members = m;
        self.active = None;
        Ok(())
    }

    fn pull(
        &mut self,
        welcome: &v2::Welcome,
        me: Uuid,
        offer: v2::Pull,
    ) -> Result<Option<i64>, ()> {
        let capacity = self.capacity.as_ref().ok_or(())?;
        offer
            .validate(welcome, &self.members, self.sequence)
            .map_err(|_| ())?;
        if !self.members.owners.iter().any(|o| o == me.as_bytes()) || offer.ticket > i64::MAX as u64
        {
            return Err(());
        }
        self.sequence = offer.ticket;
        let expires = Instant::now() + Duration::from_millis(offer.lifetime_ms.into());
        let lookup = offer.lookup_owner == me.as_bytes();
        self.active = Some(Active {
            offer,
            expires,
            selected: false,
        });
        // A concurrent shutdown or live limit reduction can invalidate
        // capacity. Let the ticket time out and retain existing transfers.
        Ok(capacity.unsealed_limit().ok().filter(|_| lookup))
    }

    fn start_claim(&mut self, me: Uuid, head: v2::Head) -> Result<ClaimAction, ()> {
        if !self.head(me, head)? {
            return Ok(ClaimAction::Ignore);
        }
        if self.claiming {
            return Ok(ClaimAction::Cancel);
        }
        self.claiming = true;
        Ok(ClaimAction::Start)
    }

    fn head(&mut self, me: Uuid, head: v2::Head) -> Result<bool, ()> {
        let Some(active) = &mut self.active else {
            return if head.ticket > self.sequence {
                Err(())
            } else {
                Ok(false)
            };
        };
        if head
            .validate(&self.members, &active.offer)
            .map_err(|_| ())?
            == HeadStatus::Late
            || active.expires <= Instant::now()
            || active.selected
            || head.owner != me.as_bytes()
        {
            return Ok(false);
        }
        active.selected = true;
        Ok(self
            .capacity
            .as_ref()
            .is_some_and(|c| c.unsealed_limit().is_ok()))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ClaimAction {
    Ignore,
    Cancel,
    Start,
}

fn respond(result: Reservation, ticket: u64, revision: u64) -> Option<SendFrame> {
    let owner = match result {
        Reservation::Reserved(id) => id.as_bytes().to_vec(),
        Reservation::Empty => Vec::new(),
        Reservation::Limited | Reservation::Stale => return None,
    };
    Some(SendFrame::Head(v2::Head {
        ticket,
        revision,
        owner,
    }))
}

struct Link {
    channel: Channel,
    hello: v2::Hello,
    welcome: v2::Welcome,
    worker: Uuid,
    tx: mpsc::Sender<v2::ControlRequest>,
    rx: tonic::Streaming<v2::ControlReply>,
}

impl Link {
    async fn open(reg: &Registry, channel: Channel, limit: usize) -> Result<Self, ()> {
        let hello = v2::Hello {
            protocol_version: PROTOCOL_VERSION,
            environment: reg.environment.clone(),
            queue: reg.name.clone(),
            owner: reg.owner.boot.as_bytes().to_vec(),
            nonce: Uuid::new_v4().as_bytes().to_vec(),
        };
        let (tx, stream) = mpsc::channel(8);
        tx.try_send(v2::ControlRequest {
            frame: Some(SendFrame::Hello(hello.clone())),
        })
        .map_err(|_| ())?;
        let mut rx = QueueClient::new(channel.clone())
            .max_encoding_message_size(4096)
            .max_decoding_message_size(limit)
            .control(ReceiverStream::new(stream))
            .await
            .map_err(|_| ())?
            .into_inner();
        let Some(Reply::Welcome(welcome)) =
            rx.message().await.map_err(|_| ())?.and_then(|r| r.frame)
        else {
            return Err(());
        };
        // Fixed engine coefficients, independent of the peer's report.
        welcome
            .validate(&hello.nonce, 1_000_000_000, 256)
            .map_err(|_| ())?;
        let worker = Uuid::from_slice(&welcome.worker).map_err(|_| ())?;
        Ok(Self {
            channel,
            hello,
            welcome,
            worker,
            tx,
            rx,
        })
    }

    fn send(&self, frame: SendFrame) -> Result<(), ()> {
        self.tx
            .try_send(v2::ControlRequest { frame: Some(frame) })
            .map_err(|_| ())
    }
}

fn ids(members: &v2::Membership) -> Result<Vec<Uuid>, ()> {
    members
        .owners
        .iter()
        .map(|id| Uuid::from_slice(id).map_err(|_| ()))
        .collect()
}

struct Offer {
    worker: Uuid,
    pull: v2::Pull,
    connected: Vec<Uuid>,
    expires: Instant,
}

impl Offer {
    fn ticket(&self) -> Ticket<'_> {
        Ticket {
            worker: self.worker,
            number: self.pull.ticket as i64,
            connected: &self.connected,
            fits: &self.pull.fits,
        }
    }
}

// A claim remains attached to the authenticated channel that advertised it.
// Transfer must use this channel and nonce. Neither Head nor Cleanup is an
// instruction to fetch or disclose evidence.
pub(super) type Grant = (
    Claim,
    Channel,
    v2::Hello,
    v2::Welcome,
    v2::Pull,
    v2::Membership,
    Instant,
);

struct Registration {
    registry: Arc<Registry>,
    worker: Uuid,
    nonce: Uuid,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut seen) = self.registry.sessions.lock() {
            if seen
                .get(&self.worker)
                .is_some_and(|(nonce, _)| *nonce == self.nonce)
            {
                seen.remove(&self.worker);
            }
        }
    }
}

impl Link {
    fn register(&self, reg: Arc<Registry>) -> Result<Registration, ()> {
        let nonce = Uuid::from_slice(&self.hello.nonce).map_err(|_| ())?;
        let mut sessions = reg.sessions.lock().map_err(|_| ())?;
        if sessions.contains_key(&self.worker) {
            return Err(());
        }
        sessions.insert(
            self.worker,
            (
                nonce,
                format!("sha256:{}", hex::encode(&self.welcome.worker_sha256)),
            ),
        );
        drop(sessions);
        Ok(Registration {
            registry: reg,
            worker: self.worker,
            nonce,
        })
    }
}

impl Session {
    fn offer(&self, worker: Uuid) -> Result<Offer, ()> {
        let active = self.active.as_ref().ok_or(())?;
        Ok(Offer {
            worker,
            pull: active.offer.clone(),
            expires: active.expires,
            connected: ids(&self.members)?,
        })
    }
}

impl Link {
    async fn run(mut self, reg: Arc<Registry>) -> Result<(), ()> {
        let _registered = self.register(reg.clone())?;
        let me = reg.owner.boot;
        let worker = self.worker;
        let large = self
            .welcome
            .profiles
            .iter()
            .any(|p| p.profile == munarium_compute_wire::LARGE);
        let mut state = Session::default();
        let mut ping_by = Instant::now() + Duration::from_secs(1);
        let mut renew = tokio::time::interval(Duration::from_secs(1));
        renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut jobs = tokio::task::JoinSet::new();
        let mut drain = false;
        let mut renew_pending = false;
        loop {
            tokio::select! {
                _=tokio::time::sleep_until(ping_by)=>return Err(()),
                _=renew.tick(), if !renew_pending=>{
                    renew_pending=true;
                    let r=reg.clone();
                    jobs.spawn(async move {
                        Job::Renewed(r.renew_worker(worker,large).await.is_ok())
                    });
                }
                Some(result)=jobs.join_next()=>{
                    match result.map_err(|_|())? {
                        Job::Renewed(ok)=>{
                            renew_pending=false;
                            if !ok {tracing::warn!("Code Mode worker renewal unavailable");}
                        }
                        Job::Drain(ok)=>{
                            drain=false;
                            self.send(SendFrame::DrainGranted(ok))?;
                        }
                        Job::Reserved(ticket,frame)=>{
                            state.looking_up=false;
                            if let Some(frame)=frame {
                                if state.active.as_ref().is_some_and(|a|a.offer.ticket==ticket && a.expires>Instant::now())
                                    && state.capacity.is_some_and(|c|c.unsealed_limit().is_ok()) {
                                    self.send(frame)?;
                                }
                            }
                        }
                        Job::Claimed(ticket,claim)=>{
                            state.claiming=false;
                            let current=state.active.as_ref().filter(|a|a.offer.ticket==ticket && a.expires>Instant::now());
                            if let Some(claim)=claim {
                                if let Some(offer)=current {
                                    let waiter=reg.waiters.lock().map_err(|_|())?.get(&claim.invocation).cloned();
                                    if let Some(permit)=waiter.and_then(|w| w.try_reserve_owned().ok()) {
                                        permit.send((claim,self.channel.clone(),self.hello.clone(),
                                            self.welcome.clone(),offer.offer.clone(),state.members.clone(),offer.expires));
                                        continue;
                                    }
                                }
                                let pool=reg.pool.clone();
                                jobs.spawn(async move {
                                    let _=claim.give_back(&pool,true).await;
                                    Job::Cleaned
                                });
                            }
                            if let Some(offer)=current {
                                self.send(SendFrame::Head(v2::Head{ticket,revision:offer.offer.revision,owner:vec![]}))?;
                            }
                        }
                        Job::Cleaned=>{}
                    }
                }
                msg=self.rx.message()=>{
                    match msg.map_err(|_|())?.and_then(|m|m.frame).ok_or(())? {
                        Reply::Welcome(_)=>return Err(()),
                        Reply::Ping(n)=>{
                            ping_by=Instant::now()+Duration::from_secs(1);
                            self.send(SendFrame::Pong(n))?;
                        }
                        Reply::Capacity(c)=>state.capacity=Some(c),
                        Reply::Membership(m)=>state.membership(m)?,
                        Reply::Pull(p)=>{
                            if let Some(limit)=state.pull(&self.welcome,me,p)? {
                                if state.looking_up {continue;}
                                state.looking_up=true;
                                let r=reg.clone();
                                let offer=state.offer(worker)?;
                                jobs.spawn(async move {
                                    let result=tokio::time::timeout_at(offer.expires,
                                        r.owner.reserve(&r.pool,&offer.ticket(),limit)).await;
                                    let frame=result.ok().and_then(Result::ok)
                                        .and_then(|result| respond(result,offer.pull.ticket,offer.pull.revision));
                                    Job::Reserved(offer.pull.ticket,frame)
                                });
                            }
                        }
                        Reply::Head(h)=>{
                            let (ticket,revision)=(h.ticket,h.revision);
                            match state.start_claim(me,h)? {
                                ClaimAction::Ignore => {}
                                ClaimAction::Cancel=>self.send(SendFrame::Head(v2::Head{ticket,revision,owner:vec![]}))?,
                                ClaimAction::Start=>{
                                let r=reg.clone();
                                let offer=state.offer(worker)?;
                                jobs.spawn(async move {
                                    let claim=tokio::time::timeout_at(offer.expires,
                                        r.owner.claim(&r.pool,&offer.ticket())).await;
                                    Job::Claimed(offer.pull.ticket,claim.ok().and_then(Result::ok).flatten())
                                });
                            }
                            }
                        }
                        Reply::Withdraw(id)=>{
                            if state.active.as_ref().is_some_and(|a|a.offer.ticket==id) {state.active=None;}
                        }
                        Reply::HeadChanged(_)=>{}
                        Reply::VolunteerDrain(on)=>{
                            if on && !drain {
                                let connected=ids(&state.members)?;
                                let r=reg.clone();
                                drain=true;
                                jobs.spawn(async move{
                                    Job::Drain(tokio::time::timeout(Duration::from_millis(450),
                                    r.owner.drain(&r.pool,worker,&connected)).await.ok().and_then(Result::ok).unwrap_or(false))
                                });
                            }
                        }
                        Reply::Cleanup(c)=>{
                            if c.ticket==0 || c.generation==0 {return Err(());}
                            let ticket=i64::try_from(c.ticket).map_err(|_|())?;
                            let generation=i64::try_from(c.generation).map_err(|_|())?;
                            let r=reg.clone();
                            if jobs.len() < r.pool.options().get_max_connections() as usize {
                                jobs.spawn(async move {
                                    let _=sqlx::query("SELECT cq_cleaned_v2($1,$2,$3,$4)")
                                        .bind(r.owner.queue).bind(worker).bind(ticket).bind(generation)
                                        .execute(&r.pool).await;
                                    Job::Cleaned
                                });
                            }
                        }
                    }
                }
            }
        }
    }
}

enum Job {
    Renewed(bool),
    Drain(bool),
    Reserved(u64, Option<SendFrame>),
    Claimed(u64, Option<Claim>),
    Cleaned,
}

pub(super) async fn discover(reg: Arc<Registry>, config: super::Connection) {
    use std::collections::{BTreeMap, BTreeSet};
    let Ok(endpoint) = tonic::transport::Endpoint::from_shared(config.files[0].clone()) else {
        return;
    };
    let Some(host) = endpoint.uri().host() else {
        return;
    };
    let host = host.trim_matches(['[', ']']);
    let port = endpoint.uri().port_u16().unwrap_or(443);
    let mut streams = tokio::task::JoinSet::new();
    let mut peers = BTreeMap::<std::net::SocketAddr, tokio::task::AbortHandle>::new();
    let mut refresh = tokio::time::interval(Duration::from_secs(3));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _=refresh.tick()=>{},
            Some(_)=streams.join_next()=>{
                // Resolve again after a disconnect. Avoid a reconnect loop
                // when a Service is serving a different protocol version.
                tokio::time::sleep(Duration::from_millis(250+u64::from(Uuid::new_v4().as_bytes()[0]))).await;
                while streams.try_join_next().is_some(){}
            }
        }
        let Ok(Ok(addresses)) = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::lookup_host((host, port)),
        )
        .await
        else {
            continue;
        };
        let addresses = addresses.collect::<BTreeSet<_>>();
        peers.retain(|_, task| !task.is_finished());
        // Preserve established streams on a transient DNS omission. The
        // worker rotates them and a retired address is not dialed again.
        for addr in addresses {
            peers.entry(addr).or_insert_with(|| {
                let config = config.clone();
                let reg = reg.clone();
                streams.spawn(async move {
                    let bytes = config.queue.reply_bytes();
                    let Ok(Ok(endpoint)) =
                        tokio::task::spawn_blocking(move || config.dial(Some(addr))).await
                    else {
                        return;
                    };
                    let Ok(channel) = endpoint.connect().await else {
                        return;
                    };
                    if let Ok(Ok(link)) = tokio::time::timeout(
                        Duration::from_secs(2),
                        Link::open(&reg, channel, bytes),
                    )
                    .await
                    {
                        let _ = link.run(reg).await;
                    }
                })
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_designated_peer_looks_up_and_only_empty_parks() {
        let me = Uuid::new_v4();
        let other = Uuid::new_v4();
        let welcome = v2::Welcome {
            worker: Uuid::new_v4().as_bytes().to_vec(),
            profiles: vec![munarium_compute_wire::queue::profile("standard", 1, 1).unwrap()],
            ..Default::default()
        };
        let mut state = Session::default();
        state
            .membership(v2::Membership {
                revision: 1,
                owners: vec![me.as_bytes().to_vec(), other.as_bytes().to_vec()],
            })
            .unwrap();
        let mut pull = v2::Pull {
            worker: welcome.worker.clone(),
            ticket: 1,
            revision: 1,
            fits: vec!["standard".into()],
            lifetime_ms: 750,
            lookup_owner: me.as_bytes().to_vec(),
        };
        assert!(state.pull(&welcome, me, pull.clone()).is_err());
        state.capacity = Some(v2::Capacity {
            usable_bytes: 335544320,
            usable_millicores: 500,
            ..Default::default()
        });
        assert_eq!(state.pull(&welcome, me, pull.clone()), Ok(Some(2)));
        state.capacity.as_mut().unwrap().draining = true;
        let h = v2::Head {
            ticket: 1,
            revision: 1,
            owner: me.as_bytes().to_vec(),
        };
        assert_eq!(state.head(me, h), Ok(false));
        pull.ticket = 2;
        assert_eq!(state.pull(&welcome, me, pull.clone()), Ok(None));
        state.capacity.as_mut().unwrap().draining = false;
        pull.ticket = 3;
        pull.lookup_owner = other.as_bytes().to_vec();
        state.looking_up = true;
        assert_eq!(state.pull(&welcome, me, pull.clone()), Ok(None));
        let mut next = v2::Head {
            ticket: 3,
            revision: 1,
            owner: me.as_bytes().to_vec(),
        };
        assert_eq!(state.start_claim(me, next.clone()), Ok(ClaimAction::Start));
        pull.ticket = 4;
        next.ticket = 4;
        assert_eq!(state.pull(&welcome, me, pull), Ok(None));
        assert_eq!(state.start_claim(me, next), Ok(ClaimAction::Cancel));
        assert!(
            matches!(respond(Reservation::Empty,1,1),Some(SendFrame::Head(h)) if h.owner.is_empty())
        );
        assert!(respond(Reservation::Stale, 1, 1).is_none());
        assert!(respond(Reservation::Limited, 1, 1).is_none());
    }
}
