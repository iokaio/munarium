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
pub(super) struct Grant {
    payload: Option<OfferData>,
    pool: sqlx::PgPool,
}

pub(super) struct BindPermit {
    live: tokio::sync::watch::Receiver<()>,
    trust: Trust,
    cutoff: Instant,
}

impl BindPermit {
    // Check on emission, including when a grant was buffered before rotation.
    pub(super) fn allows(&self) -> bool {
        self.live.has_changed().is_ok()
            && matches!(self.trust.has_changed(), Ok(false))
            && Instant::now() < self.cutoff
    }
}

impl Grant {
    pub(super) fn receive(mut self) -> Option<OfferData> {
        self.payload.take()
    }
}

// The receiver can close even after try_reserve_owned succeeds. The claim
// still belongs to this generation until a caller actually receives it.
impl Drop for Grant {
    fn drop(&mut self) {
        if let Some((claim, ..)) = self.payload.take() {
            let pool = self.pool.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = claim.give_back(&pool, true).await;
                });
            }
        }
    }
}

type OfferData = (
    Claim,
    BindPermit,
    Channel,
    v2::Hello,
    v2::Welcome,
    v2::Pull,
    v2::Membership,
    Instant,
    tokio::sync::oneshot::Receiver<()>,
);

pub(super) struct Waiter {
    pub(super) tx: mpsc::Sender<Grant>,
    pub(super) large_since: Option<Instant>,
}

impl Registry {
    fn demand_snapshot(&self) -> Result<v2::Demand, ()> {
        let pending = self.waiters.lock().map_err(|_| ())?;
        Ok(v2::Demand {
            waiting: !pending.is_empty(),
            aged_large: pending.values().any(|w| {
                w.large_since
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(1))
            }),
        })
    }
}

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
                .is_some_and(|session| session.nonce == self.nonce)
            {
                seen.remove(&self.worker);
                if let Ok(mut samples) = self.registry.samples.lock() {
                    samples.remove(&self.worker);
                }
            }
        }
    }
}

impl Link {
    fn register(
        &self,
        reg: Arc<Registry>,
        previous: Option<&Registration>,
    ) -> Result<Registration, ()> {
        let nonce = Uuid::from_slice(&self.hello.nonce).map_err(|_| ())?;
        let mut sessions = reg.sessions.lock().map_err(|_| ())?;
        // A new stream for this same worker replaces the guard under
        // the sessions lock. Dropping the old guard keeps its sample.
        if let Some(old) = sessions.get(&self.worker) {
            if !previous.is_some_and(|p| p.worker == self.worker && p.nonce == old.nonce) {
                return Err(());
            }
        }
        sessions.insert(
            self.worker,
            super::registry::LinkedWorker {
                nonce,
                digest: format!("sha256:{}", hex::encode(&self.welcome.worker_sha256)),
                large: self
                    .welcome
                    .profiles
                    .iter()
                    .any(|p| p.profile == munarium_compute_wire::LARGE),
            },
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
    async fn run(
        &mut self,
        reg: Arc<Registry>,
        cleanups: &mut Cleanups,
        mut trust: Trust,
        cutoff: Instant,
    ) -> Result<(), ()> {
        let live = tokio::sync::watch::Sender::new(());
        let me = reg.owner.boot;
        let worker = self.worker;
        let large = self
            .welcome
            .profiles
            .iter()
            .any(|p| p.profile == munarium_compute_wire::LARGE);
        let mut state = Session::default();
        let mut demand = reg.demand.subscribe();
        let mut due = false;
        let mut demand_at = Instant::now();
        let mut ping_by = Instant::now() + Duration::from_secs(1);
        let mut renew = tokio::time::interval(Duration::from_secs(1));
        renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut jobs = tokio::task::JoinSet::new();
        let mut drain = false;
        let mut renew_pending = false;
        loop {
            tokio::select! {
                _=trust.changed()=>return Ok(()),
                _=tokio::time::sleep_until(cutoff)=>return Ok(()),
                _=tokio::time::sleep_until(ping_by)=>return Err(()),
                Ok(())=demand.changed()=>due=true,
                _=tokio::time::sleep_until(demand_at), if due=>{
                    demand_at=Instant::now()+Duration::from_millis(25);
                    // Coalesce status changes. Leave space for ticket traffic and Pong.
                    if self.tx.capacity()>2 {
                        self.send(SendFrame::Demand(reg.demand_snapshot()?))?;
                        due=false;
                    }
                }
                _=renew.tick(), if !renew_pending=>{
                    if reg.demand_snapshot()?.waiting {due=true;}
                    renew_pending=true;
                    let r=reg.clone();
                    jobs.spawn(async move {
                        Job::Renewed(tokio::time::timeout(Duration::from_secs(2),r.renew_worker(worker,large)).await.is_ok_and(|v|v.is_ok()))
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
                                    let waiter=reg.waiters.lock().map_err(|_|())?.get(&claim.invocation).map(|w|w.tx.clone());
                                    if let Some(permit)=waiter.and_then(|w| w.try_reserve_owned().ok()) {
                                        cleanups.retain(|_,tx|!tx.is_closed());
                                        let (notify,done)=tokio::sync::oneshot::channel();
                                        cleanups.insert((ticket,claim.generation as u64),notify);
                                        permit.send(Grant{pool:reg.pool.clone(),payload:Some((claim,BindPermit{live:live.subscribe(),trust:trust.clone(),cutoff},self.channel.clone(),self.hello.clone(),
                                            self.welcome.clone(),offer.offer.clone(),state.members.clone(),offer.expires,done))});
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
                        Reply::Capacity(c)=>{
                            if c.rotating {return Ok(());}
                            reg.samples.lock().map_err(|_|())?.insert(worker,(c,Instant::now()));
                            state.capacity=Some(c);
                        }
                        Reply::Membership(m)=>{
                            state.membership(m)?;
                            // Membership invalidates tickets, not worker capacity.
                        }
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
                        Reply::Cleanup(c)=>confirm(cleanups,c)?,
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

// Bound runs keep their original stream until Cleanup.
type Retired = Arc<std::sync::Mutex<tokio::task::JoinSet<()>>>;
type Cleanups = std::collections::HashMap<(u64, u64), tokio::sync::oneshot::Sender<()>>;

fn confirm(cleanups: &mut Cleanups, c: v2::Cleanup) -> Result<(), ()> {
    if c.ticket == 0 || c.generation == 0 {
        return Err(());
    }
    if let Some(tx) = cleanups.remove(&(c.ticket, c.generation)) {
        let _ = tx.send(());
    }
    Ok(())
}

impl Link {
    async fn connect(
        config: super::Connection,
        addr: std::net::SocketAddr,
        reg: &Registry,
        mut trust: Trust,
    ) -> Result<(Self, Instant, Instant, Trust), ()> {
        #[cfg(test)]
        let test_age = config.rotation;
        let bytes = config.queue.reply_bytes();
        let current = *trust.borrow_and_update();
        let (endpoint, stamp) = tokio::task::spawn_blocking(move || config.dial(Some(addr)))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if Some(stamp) != current {
            return Err(());
        }
        let start = Instant::now();
        let channel = endpoint.connect().await.map_err(|_| ())?;
        let link = Self::open(reg, channel, bytes).await?;
        let large = link
            .welcome
            .profiles
            .iter()
            .any(|p| p.profile == munarium_compute_wire::LARGE);
        let (lifetime, replace) = match link.welcome.connection_age_seconds {
            600 => (600, 540),
            0 | 60 => (60, if large { 10 } else { 40 }),
            _ => return Err(()),
        };
        let cutoff = start + Duration::from_secs(lifetime - if large { 47 } else { 17 });
        let age = Duration::from_secs(replace);
        #[cfg(test)]
        let age = test_age.unwrap_or(age);
        if !matches!(trust.has_changed(), Ok(false)) {
            return Err(());
        }
        Ok((link, start + age, cutoff, trust))
    }

    // The worker retires the old control on Hello. Its bound transfers
    // still have their own senders and deliver Cleanup on this stream.
    async fn retire(mut self, mut cleanups: Cleanups) {
        cleanups.retain(|_, tx| !tx.is_closed());
        while !cleanups.is_empty() {
            let Ok(Some(msg)) = self.rx.message().await else {
                break;
            };
            match msg.frame {
                Some(Reply::Cleanup(c)) => {
                    let _ = confirm(&mut cleanups, c);
                }
                Some(Reply::Ping(n)) => {
                    // Until the next Hello arrives the worker still checks
                    // liveness. A missed Pong would also cut off Cleanup.
                    let _ = self.send(SendFrame::Pong(n));
                }
                _ => {}
            }
        }
    }

    async fn serve(
        reg: Arc<Registry>,
        config: super::Connection,
        addr: std::net::SocketAddr,
        retired: Retired,
        trust: Trust,
        resolved: tokio::sync::watch::Receiver<std::collections::BTreeSet<std::net::SocketAddr>>,
    ) {
        let connect = || {
            tokio::time::timeout(
                Duration::from_secs(2),
                Self::connect(config.clone(), addr, &reg, trust.clone()),
            )
        };
        let Ok(Ok((mut link, mut rotate, mut cutoff, mut generation))) = connect().await else {
            return;
        };

        let Ok(mut registration) = link.register(reg.clone(), None) else {
            return;
        };
        loop {
            let mut cleanups = Cleanups::new();
            let replacement = {
                let active = link.run(reg.clone(), &mut cleanups, generation, cutoff);
                tokio::pin!(active);
                loop {
                    tokio::select! {
                        result = &mut active => if result.is_ok() {break None} else {return},
                        _ = tokio::time::sleep_until(rotate) => {}
                    }
                    if resolved.borrow().contains(&addr) {
                        // Hello can retire the previous stream before Welcome
                        // reaches us. Finish that same bounded handshake.
                        let pending = connect();
                        tokio::pin!(pending);
                        tokio::select! {
                            new = &mut pending => if let Ok(Ok(pair)) = new { break Some(pair) },
                            result = &mut active => match pending.await {
                                Ok(Ok(pair)) => break Some(pair),
                                _ if result.is_ok() => break None,
                                _ => return,
                            }
                        }
                    }
                    rotate = Instant::now() + Duration::from_millis(500);
                }
            };
            if let Ok(mut tasks) = retired.lock() {
                while tasks.try_join_next().is_some() {}
                if !cleanups.is_empty() {
                    tasks.spawn(async move {
                        let _ =
                            tokio::time::timeout(Duration::from_secs(50), link.retire(cleanups))
                                .await;
                    });
                } else {
                    drop(link);
                }
            }
            let Some(replacement) = replacement else {
                // Stop accepting work immediately. Keep bound runs on the
                // retired channel and spread handshakes across the fleet.
                drop(registration);
                let jitter = (Uuid::new_v4().as_u128() % 10_000) as u64;
                tokio::time::sleep(Duration::from_millis(jitter)).await;
                return;
            };
            let Ok(next) = replacement.0.register(reg.clone(), Some(&registration)) else {
                return;
            };
            registration = next;
            (link, rotate, cutoff, generation) = replacement;
        }
    }
}

/// A stream held through a DNS change must not stand in for a different
/// endpoint, even when the old and new address counts are equal.
fn coverage_size<'a>(
    addresses: &std::collections::BTreeSet<std::net::SocketAddr>,
    mut active: impl Iterator<Item = &'a std::net::SocketAddr>,
) -> Option<(usize, Instant)> {
    active
        .all(|addr| addresses.contains(addr))
        .then(|| (addresses.len(), Instant::now()))
}

// Watch once per Server, independently of DNS and of the number of links.
// A failed reload never advances the generation or logs certificate material.
type Trust = tokio::sync::watch::Receiver<Option<[u8; 32]>>;

async fn monitor(config: super::Connection, tx: tokio::sync::watch::Sender<Option<[u8; 32]>>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut failed = false;
    loop {
        tick.tick().await;
        let settings = config.clone();
        match tokio::task::spawn_blocking(move || settings.dial(None)).await {
            Ok(Ok((_, stamp))) => {
                failed = false;
                tx.send_if_modified(|current| {
                    if *current == Some(stamp) {
                        return false;
                    }
                    *current = Some(stamp);
                    true
                });
            }
            _ if !failed => {
                tracing::warn!("Code Mode TLS file reload failed, retaining current connections");
                failed = true;
            }
            _ => {}
        }
    }
}

pub(super) async fn discover(reg: Arc<Registry>, config: super::Connection) {
    #[cfg(test)]
    if let Some(channel) = config.test_channel.clone() {
        let (_sender, trust) = tokio::sync::watch::channel(None);
        if let Ok(mut link) = Link::open(&reg, channel, config.queue.reply_bytes()).await {
            if let Ok(_registration) = link.register(reg.clone(), None) {
                let _ = link
                    .run(
                        reg,
                        &mut Cleanups::new(),
                        trust,
                        Instant::now() + Duration::from_secs(600),
                    )
                    .await;
                return;
            }
        }
        std::future::pending::<()>().await;
    }
    let (tx, mut trust) = tokio::sync::watch::channel(None);
    tokio::select! {
        _ = monitor(config.clone(), tx) => {},
        _ = async {
            if trust.changed().await.is_ok() {
                resolve(reg, config, trust).await;
            }
        } => {},
    }
}

async fn resolve(reg: Arc<Registry>, config: super::Connection, trust: Trust) {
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
    let retired = Retired::default();
    let (resolved, _) = tokio::sync::watch::channel(BTreeSet::new());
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
            if let Ok(mut expected) = reg.expected.lock() {
                *expected = None;
            }
            continue;
        };
        let addresses = addresses.collect::<BTreeSet<_>>();
        peers.retain(|_, task| !task.is_finished());
        if let Ok(mut expected) = reg.expected.lock() {
            *expected = coverage_size(&addresses, peers.keys());
        }
        resolved.send_replace(addresses.clone());
        for addr in addresses {
            peers.entry(addr).or_insert_with(|| {
                streams.spawn(Link::serve(
                    reg.clone(),
                    config.clone(),
                    addr,
                    retired.clone(),
                    trust.clone(),
                    resolved.subscribe(),
                ))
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
