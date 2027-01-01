// SPDX-License-Identifier: Apache-2.0
//! All ticket transitions run under the same lock as reservations. No
//! owner holds the lock while waiting for a frame or for a child.
use super::*;
use std::collections::BTreeMap;
use wire::control_reply::Frame as Reply;
use wire::control_request::Frame;

type Id = Vec<u8>;
const FRESH: Duration = Duration::from_secs(1);
const PING: Duration = Duration::from_millis(300);
const LOOKUP: Duration = Duration::from_millis(100);
const OFFER: Duration = Duration::from_millis(protocol::TICKET_LIFETIME_MS as u64);

#[derive(Default)]
struct Penalty {
    length: u64,
    through: u64,
    until: Option<Instant>,
}
impl Penalty {
    fn claimed(&mut self) {
        *self = Self::default()
    }
    fn miss(&mut self, sequence: u64, now: Instant, bound: u64, timeout: Duration) {
        self.length = self.length.saturating_mul(2).max(1).min(bound);
        self.through = sequence.saturating_add(self.length);
        self.until = now.checked_add(timeout);
    }
    fn excluded(&self, sequence: u64, now: Instant) -> bool {
        self.through > sequence && self.until.is_some_and(|end| now < end)
    }
}

struct Peer {
    hello: wire::Hello,
    conn: Connection,
    tx: ControlTx,
    control_bytes: usize,
    pong: Option<Instant>,
    ping: Option<(u64, Instant)>,
    penalty: Penalty,
    aged: bool,
    closed: bool,
    waiting: bool,
    _retire: tokio_util::sync::DropGuard,
}
impl Peer {
    fn rotating(&self) -> bool {
        self.conn.rotation.borrow().is_some()
    }
    fn send(&mut self, mut reply: Reply) {
        if self.rotating() {
            match &mut reply {
                Reply::Capacity(c) => c.rotating = true,
                Reply::Ping(_) | Reply::Welcome(_) | Reply::Withdraw(_) => {}
                _ => return,
            }
        }
        let item = wire::ControlReply { frame: Some(reply) };
        if item.encoded_len() > self.control_bytes {
            tracing::error!("oversized Membership or Control reply");
            self.closed = true;
        } else if self.tx.try_send(Ok(item)).is_err() {
            self.closed = true
        }
    }
    fn eligible(&self, now: Instant) -> bool {
        !self.closed
            && !self.rotating()
            && !self.tx.is_closed()
            && self.pong.is_some_and(|t| now.duration_since(t) < FRESH)
    }
}

struct Ticket {
    pull: wire::Pull,
    expires: Instant,
    // The designated lookup can select only one owner per ticket.
    selected: Option<Id>,
    respond_by: Instant,
}
pub(super) struct State {
    pub(super) ledger: Ledger,
    peers: BTreeMap<Id, Peer>,
    members: wire::Membership,
    last: Option<wire::Pull>,
    ticket: Option<Ticket>,
    challenge: u64,
    cursor: usize,
    dirty: bool,
    volunteer: Option<(Id, Instant)>,
    drain: Option<(Id, Instant)>,
    lookup_timeout: Duration,
    pending: bool,
    parked: Option<Instant>,
    next_report: Instant,
    next_drain: Instant,
}
impl State {
    pub(super) fn new(ledger: Ledger) -> Self {
        Self {
            ledger,
            peers: BTreeMap::new(),
            members: Default::default(),
            last: None,
            ticket: None,
            challenge: 0,
            cursor: 0,
            dirty: true,
            volunteer: None,
            drain: None,
            lookup_timeout: LOOKUP,
            pending: false,
            parked: None,
            next_report: Instant::now(),
            next_drain: Instant::now(),
        }
    }
    fn emit(&mut self, r: Reply) {
        for peer in self.peers.values_mut().filter(|p| p.pong.is_some()) {
            if matches!(r, Reply::Pull(_) | Reply::Head(_))
                && !self.members.owners.contains(&peer.hello.owner)
            {
                continue;
            }
            peer.send(r.clone())
        }
    }
    fn withdraw(&mut self) {
        if let Some(t) = self.ticket.take() {
            self.emit(Reply::Withdraw(t.pull.ticket))
        }
    }
    pub(super) fn join(
        &mut self,
        s: &QueueService,
        conn: Connection,
        h: wire::Hello,
        tx: ControlTx,
        retired: CancellationToken,
    ) -> Option<()> {
        if conn.rotation.borrow().is_some()
            || self
                .peers
                .values()
                .any(|p| p.conn.id == conn.id || p.hello.nonce == h.nonce)
        {
            return None;
        }
        let mut peer = Peer {
            hello: h.clone(),
            control_bytes: s.control_bytes,
            conn,
            tx,
            pong: None,
            ping: None,
            penalty: Penalty::default(),
            aged: false,
            closed: false,
            waiting: false,
            _retire: retired.drop_guard(),
        };
        let mut welcome = s.welcome.clone();
        welcome.nonce = h.nonce.clone();
        peer.send(Reply::Welcome(welcome));
        // Rotation retires the old control. Bound transfers keep their original stream.
        self.withdraw();
        self.peers.insert(h.owner, peer);
        self.dirty = true;
        Some(())
    }
    pub(super) fn leave(&mut self, id: &[u8], conn: u64) {
        if self.peers.get(id).is_some_and(|p| p.conn.id == conn) {
            self.peers.remove(id);
            self.dirty = true;
            self.withdraw();
        }
    }
    pub(super) fn message(
        &mut self,
        id: &[u8],
        conn: u64,
        frame: Frame,
        now: Instant,
    ) -> Option<()> {
        let p = self
            .peers
            .get_mut(id)
            .filter(|p| p.conn.id == conn && !p.closed)?;
        if p.rotating() && !matches!(frame, Frame::Pong(_)) {
            return Some(());
        }
        match frame {
            Frame::Hello(_) => return None,
            Frame::Pong(n) => {
                let (sent, when) = p.ping.take()?;
                if n != sent || now.duration_since(when) >= FRESH {
                    return None;
                }
                if p.pong.is_none() {
                    self.dirty = true
                }
                p.pong = Some(now);
            }
            Frame::Demand(d) => {
                p.aged = d.aged_large && d.waiting;
                p.waiting = d.waiting;
                if d.waiting {
                    self.pending = true;
                    self.parked = None;
                }
                if !p.aged && self.drain.as_ref().is_some_and(|(who, _)| who == id) {
                    self.drain = None;
                    self.withdraw()
                }
            }
            Frame::DrainGranted(ok) => {
                if !self
                    .volunteer
                    .as_ref()
                    .is_some_and(|(who, t)| who == id && *t > now)
                {
                    return Some(());
                }
                self.volunteer = None;
                let changed = self.drain.is_some() != (ok && p.aged);
                self.drain =
                    (ok && p.aged).then(|| (id.to_vec(), now + Duration::from_millis(1500)));
                if changed {
                    self.withdraw()
                }
            }
            Frame::Head(h) => {
                let last = self.last.as_ref()?;
                if h.validate(&self.members, last).ok()? == protocol::HeadStatus::Late {
                    return Some(());
                }
                let Some(t) = self.ticket.as_mut() else {
                    return Some(());
                };
                // The selected owner may report cancellation, but cannot
                // choose another owner or reserve again on this ticket.
                let allowed = match &t.selected {
                    None => t.pull.lookup_owner == id,
                    Some(owner) => owner == id && h.owner.is_empty(),
                };
                if now >= t.respond_by || !allowed {
                    return Some(());
                }
                self.lookup_timeout = LOOKUP;
                if h.owner.is_empty() {
                    let lookup_empty = t.selected.is_none();
                    self.emit(Reply::Head(h));
                    self.withdraw();
                    if lookup_empty && !self.pending {
                        // A missed demand notification must not leave an idle
                        // worker parked when a member still reports a waiter.
                        let jitter = self.last.as_ref().map_or(0, |p| {
                            p.ticket
                                .wrapping_mul(97)
                                .wrapping_add(u64::from(p.worker[0]))
                                % 151
                        });
                        self.parked = Some(now + Duration::from_millis(100 + jitter));
                    }
                } else {
                    t.selected = Some(h.owner.clone());
                    t.respond_by = t.expires;
                    self.emit(Reply::Head(h));
                }
            }
        }
        Some(())
    }
    pub(super) fn tick(&mut self, s: &QueueService, now: Instant) -> Option<()> {
        self.peers.retain(|_, p| {
            if p.ping.is_some_and(|(_, t)| now.duration_since(t) >= FRESH) {
                // A bound run retains a sender across normal rotation. A
                // failed liveness check must still end the response stream.
                let _ = p.tx.try_send(Err(Status::unavailable("control expired")));
                return false;
            }
            if p.closed || p.tx.is_closed() {
                return false;
            }
            if p.ping.is_none() && p.pong.is_none_or(|t| now.duration_since(t) >= PING) {
                let Some(n) = self.challenge.checked_add(1) else {
                    return false;
                };
                self.challenge = n;
                p.send(Reply::Ping(n));
                p.ping = Some((n, now));
            }
            !p.closed
        });
        let seq = self.last.as_ref().map_or(0, |p| p.ticket);
        if self.ticket.as_ref().is_some_and(|t| now >= t.respond_by) {
            let t = self.ticket.as_ref()?;
            if t.selected.is_none() {
                self.lookup_timeout = (self.lookup_timeout * 2).min(OFFER)
            }
            if let Some(p) = self
                .peers
                .get_mut(t.selected.as_ref().unwrap_or(&t.pull.lookup_owner))
            {
                p.penalty.miss(seq, now, s.cfg.misses, s.cfg.silence)
            }
            self.withdraw()
        }
        let mut eligible = Vec::new();
        let mut fallback = Vec::new();
        for (id, p) in &self.peers {
            if p.eligible(now) {
                fallback.push(id.clone());
                if !p
                    .penalty
                    .excluded(seq.saturating_sub(u64::from(self.ticket.is_some())), now)
                {
                    eligible.push(id.clone())
                }
            }
        }
        if eligible.is_empty() {
            eligible = fallback
        }
        if self.dirty || eligible != self.members.owners {
            self.withdraw();
            self.members = wire::Membership {
                revision: self.members.revision.checked_add(1)?,
                owners: eligible,
            };
            self.emit(Reply::Membership(self.members.clone()));
            self.dirty = false;
            self.parked = None;
        }
        if self
            .drain
            .as_ref()
            .is_some_and(|(id, t)| now >= *t || !self.members.owners.contains(id))
        {
            self.drain = None;
            self.withdraw()
        }
        if self.volunteer.as_ref().is_some_and(|(_, t)| *t <= now) {
            self.volunteer = None
        }
        let room = self.ledger.snapshot().ok();
        let healthy = room.is_some_and(|r| !r.shrunk) && !self.ledger.quarantined();
        s.metrics
            .capacity(healthy, room, self.peers.len(), self.drain.is_some());
        let ready = s.metrics.ready();
        let report = room.map(|r| {
            self.ledger
                .report(r, s.stop.is_cancelled(), !healthy || !ready)
        });
        let reporting = now >= self.next_report || s.stop.is_cancelled();
        if reporting {
            self.next_report = now + Duration::from_millis(250);
            if let Some(c) = report.as_ref() {
                self.emit(Reply::Capacity(*c))
            }
        }
        if !healthy || !ready || s.stop.is_cancelled() || self.members.owners.is_empty() {
            self.withdraw();
            return Some(());
        }
        let r = room?;
        if s.large
            && self.volunteer.is_none()
            && (self.drain.is_some() || !r.large)
            && now >= self.next_drain
        {
            self.next_drain = now + Duration::from_millis(500);
            if let Some((id, p)) = self.peers.iter_mut().find(|(id, p)| {
                p.aged
                    && self.members.owners.contains(*id)
                    && self.drain.as_ref().is_none_or(|(who, _)| who == *id)
            }) {
                p.send(Reply::VolunteerDrain(true));
                self.volunteer = Some((id.clone(), now + Duration::from_millis(500)));
            }
        }
        let mut fits = Vec::new();
        if r.standard && self.drain.is_none() {
            fits.push(STANDARD.to_owned())
        }
        if r.large {
            fits.push(LARGE.to_owned())
        }
        if self.ticket.as_ref().is_some_and(|t| t.pull.fits != fits) {
            self.withdraw()
        }
        if self.ticket.is_some() || fits.is_empty() {
            return Some(());
        }
        if let Some(check) = self.parked {
            if now < check || !self.peers.values().any(|p| p.waiting) {
                return Some(());
            }
        }
        self.parked = None;
        self.pending = false;
        let c = report?;
        c.unsealed_limit().ok()?;
        if !reporting {
            self.emit(Reply::Capacity(c))
        }
        let owners = &self.members.owners;
        self.cursor = (self.cursor % owners.len() + 1) % owners.len();
        let lookup = owners.get(self.cursor)?.clone();
        let pull = wire::Pull {
            worker: s.welcome.worker.clone(),
            ticket: seq.checked_add(1)?,
            revision: self.members.revision,
            fits,
            lifetime_ms: protocol::TICKET_LIFETIME_MS,
            lookup_owner: lookup,
        };
        self.last = Some(pull.clone());
        self.ticket = Some(Ticket {
            pull: pull.clone(),
            expires: now + OFFER,
            respond_by: now + self.lookup_timeout,
            selected: None,
        });
        self.emit(Reply::Pull(pull));
        Some(())
    }
    pub(super) fn bind(
        &mut self,
        s: &QueueService,
        connection: &Connection,
        b: &wire::Bind,
        now: Instant,
    ) -> Result<(Reservation, ControlTx), Failure> {
        let busy = || unavailable("busy");
        let t = self.ticket.as_ref().ok_or_else(busy)?;
        let peer = self.peers.get(&b.owner).ok_or_else(busy)?;
        b.validate(&peer.hello, &self.members, &t.pull)?;
        let large = b.profile == LARGE;
        if t.selected.as_ref() != Some(&b.owner)
            || self.dirty
            || peer.conn.id != connection.id
            || !peer.eligible(now)
            || s.stop.is_cancelled()
            || !s.metrics.ready()
            || now >= t.expires
            || connection.start.elapsed() + Duration::from_secs(if large { 47 } else { 17 })
                >= QUEUE_AGE
        {
            return Err(busy());
        }
        let original_control = peer.tx.clone();
        let permit = self
            .ledger
            .reserve(if large { Class::Large } else { Class::Standard })
            .map_err(|_| busy())?;
        if Instant::now() >= t.expires || connection.rotation.borrow().is_some() {
            self.ledger.release(permit).map_err(|_| busy())?;
            return Err(busy());
        }
        if let Some(p) = self.peers.get_mut(&b.owner) {
            p.penalty.claimed()
        }
        self.withdraw();
        self.emit(Reply::HeadChanged(true));
        if large {
            self.drain = None;
            self.volunteer = None
        }
        Ok((permit, original_control))
    }
    pub(super) fn release(
        &mut self,
        b: &wire::Bind,
        (hold, original_control): (Reservation, ControlTx),
    ) -> Option<()> {
        self.ledger.release(hold).ok()?;
        self.parked = None;
        let cleanup = wire::Cleanup {
            ticket: b.ticket,
            generation: b.generation,
        };
        let _ = original_control.try_send(Ok(wire::ControlReply {
            frame: Some(Reply::Cleanup(cleanup)),
        }));
        Some(())
    }
}

#[test]
fn silence_doubles_until_ticket_or_time_bound_and_claim_resets() {
    let now = Instant::now();
    let mut p = Penalty::default();
    for (ticket, count) in [(1, 1), (3, 2), (6, 4), (11, 5)] {
        p.miss(ticket, now, 5, FRESH);
        assert!(p.excluded(ticket + count - 1, now));
        assert!(!p.excluded(ticket + count, now));
        assert!(!p.excluded(ticket, now + FRESH));
    }
    p.claimed();
    assert!(!p.excluded(11, now));
    p.miss(12, now, 5, FRESH);
    assert!(!p.excluded(13, now));
}
