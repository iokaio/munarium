// SPDX-License-Identifier: Apache-2.0
//! Version 2 framing. The endpoints own the live TLS binding, clocks, ticket
//! consumption, reservation and database checks. A valid frame grants no work.
use crate::{
    incompatible, large_limits, standard_limits,
    v1::{self, Failure, Open},
    v2::{self, transfer_request::Frame, Bind, Profile},
    Input, LARGE, STANDARD,
};
use std::{collections::HashSet, time::Duration};

pub const PROTOCOL_VERSION: u32 = 2;
pub const TICKET_LIFETIME_MS: u32 = 750;
pub const READY_LIFETIME_MS: u32 = 1000;

/// Minimum reservations per active run, after the supervisor's own reserves.
/// The worker can charge more and remains the sole judge of available room.
pub const STANDARD_RESERVATION_BYTES: u64 = 320 << 20;
pub const STANDARD_MIN_MILLICORES: u64 = 500;
pub const LARGE_RESERVATION_BYTES: u64 = 1344 << 20;
pub const LARGE_MIN_MILLICORES: u64 = 1000;

impl v2::Capacity {
    /// Backlog protection only. Subtracting reservations here would charge
    /// bound runs twice. A quarantined worker can report a newly reduced
    /// budget below its current usage but cannot make a Pull.
    pub fn unsealed_limit(&self) -> Result<i64, Failure> {
        let places = (self.usable_bytes / STANDARD_RESERVATION_BYTES)
            .min(self.usable_millicores / STANDARD_MIN_MILLICORES);
        if self.quarantined
            || self.draining
            || self.reserved_bytes > self.usable_bytes
            || self.reserved_millicores > self.usable_millicores
            || self.usable_bytes > i64::MAX as u64
            || self.usable_millicores > i64::MAX as u64
            || places == 0
        {
            return Err(incompatible());
        }
        i64::try_from(places * 2).map_err(|_| incompatible())
    }
}

fn id(bytes: &[u8]) -> bool {
    bytes.len() == 16 && bytes.iter().any(|&b| b != 0)
}

/// Preserve every execution limit. v1's replica slot count has no v2 field.
pub fn profile(name: &str, base: u64, per_byte: u64) -> Result<Profile, Failure> {
    if base == 0 || per_byte == 0 {
        return Err(incompatible());
    }
    let v1::Limits {
        profile,
        rows,
        table_bytes,
        program_bytes,
        output_bytes,
        sandbox_bytes,
        process_bytes,
        run_millis,
        request_millis,
        slots: _,
        fuel_base,
        fuel_per_byte,
        error_bytes,
    } = match name {
        STANDARD => standard_limits(base, per_byte),
        LARGE => large_limits(base, per_byte),
        _ => return Err(incompatible()),
    };
    Ok(Profile {
        profile,
        rows,
        table_bytes,
        program_bytes,
        output_bytes,
        sandbox_bytes,
        process_bytes,
        run_millis,
        request_millis,
        fuel_base,
        fuel_per_byte,
        error_bytes,
    })
}

impl v2::Hello {
    pub fn validate(&self, environment: &str, queue: &str) -> Result<(), Failure> {
        if self.protocol_version != PROTOCOL_VERSION
            || environment.is_empty()
            || queue.is_empty()
            || self.environment != environment
            || self.queue != queue
            || !id(&self.owner)
            || !id(&self.nonce)
        {
            return Err(incompatible());
        }
        Ok(())
    }
}

impl v2::Welcome {
    /// The caller supplies the expected engine coefficients, independently
    /// of the received greeting.
    pub fn validate(&self, nonce: &[u8], base: u64, per_byte: u64) -> Result<(), Failure> {
        if self.protocol_version != PROTOCOL_VERSION
            || !id(&self.worker)
            || self.worker_sha256.len() != 32
            || !id(nonce)
            || self.nonce != nonce
        {
            return Err(incompatible());
        }
        let standard = profile(STANDARD, base, per_byte)?;
        match self.profiles.as_slice() {
            [s] if *s == standard => Ok(()),
            [s, l] if *s == standard && *l == profile(LARGE, base, per_byte)? => Ok(()),
            _ => Err(incompatible()),
        }
    }
}

impl v2::Membership {
    /// A replacement snapshot invalidates every unbound previous offer.
    pub fn validate(&self, previous: u64) -> Result<(), Failure> {
        let mut seen = HashSet::new();
        if self.revision <= previous || self.owners.iter().any(|o| !id(o) || !seen.insert(o)) {
            return Err(incompatible());
        }
        Ok(())
    }
}

impl v2::Pull {
    /// Use the current validated greeting and membership on this connection.
    pub fn validate(
        &self,
        welcome: &v2::Welcome,
        members: &v2::Membership,
        previous: u64,
    ) -> Result<(), Failure> {
        let mut seen = HashSet::new();
        if self.worker != welcome.worker
            || self.ticket <= previous
            || !(1..=TICKET_LIFETIME_MS).contains(&self.lifetime_ms)
            || self.revision != members.revision
            || !members.owners.contains(&self.lookup_owner)
            || self.fits.is_empty()
            || self.fits.iter().any(|p| {
                !seen.insert(p) || !welcome.profiles.iter().any(|limit| limit.profile == *p)
            })
        {
            return Err(incompatible());
        }
        Ok(())
    }
}

impl Bind {
    /// Only after this check may the worker atomically spend the live ticket.
    pub fn validate(
        &self,
        hello: &v2::Hello,
        members: &v2::Membership,
        pull: &v2::Pull,
    ) -> Result<(), Failure> {
        let limit = match self.profile.as_str() {
            STANDARD => standard_limits(0, 0),
            LARGE => large_limits(0, 0),
            _ => return Err(incompatible()),
        };
        if self.worker != pull.worker
            || self.ticket != pull.ticket
            || self.owner != hello.owner
            || self.nonce != hello.nonce
            || members.revision != pull.revision
            || !members.owners.contains(&self.owner)
            || self.generation == 0
            || !pull.fits.contains(&self.profile)
            || self.program_bytes == 0
            || self.program_bytes > limit.program_bytes
            || self.table_bytes > limit.table_bytes
        {
            return Err(incompatible());
        }
        Ok(())
    }
}

impl v2::Ready {
    pub fn validate(&self, bind: &Bind) -> Result<(), Failure> {
        if self.ticket != bind.ticket
            || self.generation != bind.generation
            || !(1..=READY_LIFETIME_MS).contains(&self.lifetime_ms)
        {
            return Err(incompatible());
        }
        Ok(())
    }
}

pub fn validate_open(bind: &Bind, open: &Open) -> Result<Duration, Failure> {
    if open.profile != bind.profile
        || open.program_bytes != bind.program_bytes
        || open.table_bytes != bind.table_bytes
        || open.program_bytes == 0
    {
        return Err(incompatible());
    }
    crate::protocol::validate_versioned_open(open, PROTOCOL_VERSION)
}

/// Receive only the post-Admitted segment. Any error poisons the upload.
pub struct Upload(Option<crate::Upload>);

impl Upload {
    pub fn new(bind: &Bind, open: Open) -> Result<Self, Failure> {
        validate_open(bind, &open)?;
        Ok(Self(Some(crate::Upload::from_validated(open))))
    }

    pub fn push(&mut self, request: v2::TransferRequest) -> Result<(), Failure> {
        let mut inner = self.0.take().ok_or_else(incompatible)?;
        let frame = match request.frame {
            Some(Frame::Program(bytes)) => v1::run_request::Frame::Program(bytes),
            Some(Frame::Table(bytes)) => v1::run_request::Frame::Table(bytes),
            _ => return Err(incompatible()),
        };
        inner.push(v1::RunRequest { frame: Some(frame) })?;
        self.0 = Some(inner);
        Ok(())
    }

    pub fn finish(self) -> Result<Input, Failure> {
        self.0.ok_or_else(incompatible)?.finish()
    }
}

/// The caller must confirm EOF after any terminal frame. Only the pre-Ready
/// refusal is requeueable. A missing acknowledgement never implies refusal.
#[derive(Debug, PartialEq)]
pub enum Admission {
    Ready(v2::Ready),
    Requeue(Failure),
}

pub fn before_ready(bind: &Bind, reply: v2::TransferReply) -> Result<Admission, Failure> {
    use v2::transfer_reply::Frame;
    match reply.frame {
        Some(Frame::Ready(ready)) => {
            ready.validate(bind)?;
            Ok(Admission::Ready(ready))
        }
        Some(Frame::Refused(v1::Refused { failure: Some(f) })) if f.valid() => {
            Ok(Admission::Requeue(f))
        }
        _ => Err(incompatible()),
    }
}

/// After the fence any error is terminal, even if the worker refused Open.
pub fn after_open(welcome: &v2::Welcome, reply: v2::TransferReply) -> Result<(), Failure> {
    use v2::transfer_reply::Frame;
    match reply.frame {
        Some(Frame::Admitted(a))
            if a.worker_sha256.len() == 32 && a.worker_sha256 == welcome.worker_sha256 =>
        {
            Ok(())
        }
        Some(Frame::Refused(v1::Refused { failure: Some(f) })) if f.valid() => Err(f),
        _ => Err(incompatible()),
    }
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum HeadStatus {
    Current,
    Late,
}

impl v2::Head {
    /// Ignore replies overtaken by a membership change or replacement ticket.
    pub fn validate(
        &self,
        members: &v2::Membership,
        pull: &v2::Pull,
    ) -> Result<HeadStatus, Failure> {
        if self.ticket == 0
            || self.revision == 0
            || self.ticket > pull.ticket
            || self.revision > pull.revision
            || members.revision < pull.revision
            || (!self.owner.is_empty() && !id(&self.owner))
        {
            return Err(incompatible());
        }
        if members.revision > pull.revision
            || self.ticket < pull.ticket
            || self.revision < pull.revision
        {
            return Ok(HeadStatus::Late);
        }
        if !self.owner.is_empty() && !members.owners.contains(&self.owner) {
            return Err(incompatible());
        }
        Ok(HeadStatus::Current)
    }
}

impl v2::Cleanup {
    /// Match only on the original authenticated connection.
    pub fn matches(&self, bind: &Bind) -> bool {
        self.ticket == bind.ticket && self.generation == bind.generation
    }
}
