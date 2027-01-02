// SPDX-License-Identifier: Apache-2.0
//! Each process has separate buffer and temporary disk pools. Only memory
//! reservations have a small working allowance outside their pool.
pub(crate) mod pieces;
pub(crate) mod staged;
pub(crate) mod waiting;
use crate::error::{ApiError, CustomError};
use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http_body_util::BodyExt;
use munarium_limits::Limit;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::time::{timeout_at, Instant};

pub const SMALL: usize = Limit::WorkingBytes.max() as usize;
pub const PUBLIC: usize = Limit::SmallBody.max() as usize;

#[derive(Debug)]
pub struct Budget {
    resource: Limit,
    pub limit: u64,
    pub default: u64,
    pub source: &'static str,
    /// Memory limit of the container, where one was found.
    pub container: Option<u64>,
    // Keep the exact total even beyond the range of the exported gauges.
    // No guard crosses an await or a buffer allocation.
    usage: Mutex<Usage>,
    pub build_bytes: AtomicU64,
    pub build_wait_ns: AtomicU64,
    pub current: AtomicU64,
    pub peak: AtomicU64,
    pub refusals: AtomicU64,
    /// Replies that were larger than the room reserved for them.
    pub above: AtomicU64,
    /// Wakes those who wait for room whenever some is given back.
    freed: tokio::sync::Notify,
}

/// What to do about a reply that can never fit, before the name of the setting
/// that makes the pool larger.
pub const FEWER_ROWS: &str = "Ask for fewer rows with limit, or raise";
pub const FEWER_FACTS: &str = "Ask for fewer facts with fact_limit, or raise";
pub const WHOLE: &str = "Server returns this list as a whole, so raise";

/// Memory for one reply, reserved before the work that produces it. A handler
/// returns it as an `Extension` of the response, and the reply takes it over.
#[derive(Debug, Clone)]
pub struct Room(Arc<Mutex<Option<(Reservation, usize)>>>);

impl Room {
    fn new(reservation: Reservation, size: usize) -> Self {
        Self(Arc::new(Mutex::new(Some((reservation, size)))))
    }

    /// More room for a reply that turned out larger than it was expected to
    /// be. As for the first room, only work that changed nothing may ask.
    pub fn at_least(&self, size: usize, smaller: &str) -> Result<(), CustomError> {
        let mut held = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((reservation, reserved)) = held.as_mut() {
            if size > *reserved {
                reservation.grow_or_never(size, smaller)?;
                *reserved = size;
            }
        }
        Ok(())
    }

    /// The reservation, with the size it was made for.
    fn take(self) -> Option<(Reservation, usize)> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

impl Budget {
    pub fn from_env() -> Result<Arc<Self>, String> {
        let container = [
            "/sys/fs/cgroup/memory.max",
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
        ]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok()?.trim().parse::<u64>().ok())
        .filter(|&bytes| bytes > 0 && bytes < (1 << 60));
        let value = std::env::var(crate::settings::REQUEST_MEMORY_BYTES.name).ok();
        Self::new(container, value.as_deref())
    }

    pub fn new(container: Option<u64>, configured: Option<&str>) -> Result<Arc<Self>, String> {
        let fallback = Limit::RequestMemory.default_value();
        // Never more than the container has, and never less than earlier
        // releases gave a container of 1 GiB or more.
        let default = container.map_or(fallback, |bytes| (bytes / 2).max(fallback.min(bytes)));
        let (limit, source) = match configured {
            Some(v) if !v.trim().is_empty() => {
                let n = v
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| "MUNARIUM_REQUEST_MEMORY_BYTES must be a positive byte count")?;
                Limit::RequestMemory.check(n)?;
                (n, "environment")
            }
            _ if container.is_some_and(|bytes| bytes / 2 >= default) => (default, "container"),
            _ if container.is_some() => (default, "upgrade_floor"),
            _ => (default, "default"),
        };
        Ok(Self::pool(
            Limit::RequestMemory,
            limit,
            default,
            source,
            container,
        ))
    }

    pub fn disk(configured: Option<&str>) -> Result<Arc<Self>, String> {
        let default = Limit::DownloadDisk.default_value();
        let (limit, source) = match configured.map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => {
                let n = v
                    .parse::<u64>()
                    .map_err(|_| "MUNARIUM_DOWNLOAD_DISK_BYTES must be a positive byte count")?;
                Limit::DownloadDisk.check(n)?;
                (n, "environment")
            }
            None => (default, "default"),
        };
        Ok(Self::pool(
            Limit::DownloadDisk,
            limit,
            default,
            source,
            None,
        ))
    }

    /// A pool beside the request memory with a size worked out elsewhere.
    pub fn share(resource: Limit, limit: u64, default: u64, source: &'static str) -> Arc<Self> {
        Self::pool(resource, limit, default, source, None)
    }

    fn pool(
        resource: Limit,
        limit: u64,
        default: u64,
        source: &'static str,
        container: Option<u64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            resource,
            limit,
            default,
            source,
            container,
            usage: Mutex::default(),
            build_bytes: 0.into(),
            build_wait_ns: 0.into(),
            current: 0.into(),
            peak: 0.into(),
            refusals: 0.into(),
            above: 0.into(),
            freed: Default::default(),
        })
    }

    fn publish(&self, total: u128) {
        let visible = u64::try_from(total).unwrap_or(u64::MAX);
        self.current.store(visible, Relaxed);
        self.peak.fetch_max(visible, Relaxed);
    }

    /// Bytes already produced by an operation cannot be refused. Keep
    /// them visible to subsequent admissions until their owner releases them.
    pub fn reply(self: &Arc<Self>, size: usize) -> Reservation {
        let mut r = Reservation {
            pool: self.clone(),
            held: 0,
            build: 0,
        };
        r.grow_reply(size);
        r
    }

    /// Room for a reply of at most `size` bytes. Only for work that changed
    /// nothing yet, because a full pool refuses it. `smaller` says how the
    /// caller gets a reply that fits, if the pool can never hold this one.
    pub fn room(self: &Arc<Self>, size: usize, smaller: &str) -> Result<Room, CustomError> {
        let mut reservation = self.reserve(0)?;
        reservation.grow_or_never(size, smaller)?;
        Ok(Room::new(reservation, size))
    }

    /// A gRPC reply whose largest size was not known before the read. Its
    /// encoded size is reserved before it is encoded, beside the message.
    pub fn message<T: prost::Message>(
        self: &Arc<Self>,
        message: T,
        smaller: &str,
    ) -> Result<tonic::Response<T>, tonic::Status> {
        let size = message.encoded_len().saturating_mul(2);
        let room = self.room(size, smaller).map_err(|e| e.to_status())?;
        let mut response = tonic::Response::new(message);
        response.extensions_mut().insert(room);
        Ok(response)
    }

    fn count_refusal(&self) {
        // Writers of the counter hold this short lock.
        let _usage = self.usage();
        let n = self.refusals.load(Relaxed).saturating_add(1);
        self.refusals.store(n, Relaxed);
    }

    /// The charge of a finished reply of `len` bytes. It replaces the room
    /// that was reserved for it. A small reply needs no room, so it is never
    /// above it.
    fn settle(self: &Arc<Self>, room: Option<Room>, len: usize) -> Reservation {
        let Some((mut charge, size)) = room.and_then(Room::take) else {
            return self.reply(len);
        };
        if len > size.max(SMALL) {
            self.above.fetch_add(1, Relaxed);
        }
        charge.grow_reply(len);
        charge.shrink_to(len);
        charge
    }

    /// One protected allowance for each small operation. Larger operations
    /// account for simultaneously live copies, including object-store buffers.
    pub fn copies(
        self: &Arc<Self>,
        bytes: usize,
        count: usize,
    ) -> Result<Reservation, CustomError> {
        self.reserve(if self.resource == Limit::RequestMemory && bytes <= SMALL {
            0
        } else {
            bytes.saturating_mul(count)
        })
    }

    /// An in-flight source can release the parent build's reservation only
    /// by finishing. It may therefore run ahead of not-yet-claimed builds.
    pub fn extraction_pool(self: &Arc<Self>) -> munarium_extract::ExtractionMemory {
        let pool = self.clone();
        munarium_extract::ExtractionMemory::new(
            usize::try_from(self.limit).unwrap_or(usize::MAX),
            move |size, final_try| {
                let mut usage = pool.usage();
                let next = usage.bytes.saturating_add(size as u128);
                if next > u128::from(pool.limit) {
                    if !final_try {
                        return Err(String::new());
                    }
                    pool.refusals
                        .store(pool.refusals.load(Relaxed).saturating_add(1), Relaxed);
                    return Err(CustomError::at_capacity(pool.resource, pool.limit as usize).detail);
                }
                usage.bytes = next;
                pool.publish(next);
                Ok(Reservation {
                    pool: pool.clone(),
                    held: size as u64,
                    build: 0,
                })
            },
        )
    }

    pub fn reserve(self: &Arc<Self>, size: usize) -> Result<Reservation, CustomError> {
        let mut r = Reservation {
            pool: self.clone(),
            held: 0,
            build: 0,
        };
        r.grow_to(size)?;
        Ok(r)
    }

    /// Charge a storage window even when it fits inside the request allowance.
    pub fn reserve_exact(self: &Arc<Self>, size: usize) -> Result<Reservation, CustomError> {
        let mut r = self.reserve(0)?;
        r.grow_exact(size)?;
        Ok(r)
    }
}

#[derive(Debug, Default)]
struct Usage {
    bytes: u128,
    builds: u64,
    queue: std::collections::VecDeque<Arc<u64>>,
}

impl Budget {
    /// Leave at least half the pool to requests, even with multiple builders.
    pub fn build_limit(&self) -> u64 {
        self.limit / 2
    }

    pub fn validate_build(&self, bytes: u64) -> Result<(), String> {
        if bytes > self.build_limit() {
            return Err(format!(
                "MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES={bytes} exceeds the build share of {} bytes (half of MUNARIUM_REQUEST_MEMORY_BYTES={})",
                self.build_limit(), self.limit
            ));
        }
        Ok(())
    }

    fn usage(&self) -> std::sync::MutexGuard<'_, Usage> {
        self.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn queue_build(self: &Arc<Self>, bytes: u64) -> BuildTicket {
        let bytes = Arc::new(bytes);
        self.usage().queue.push_back(bytes.clone());
        BuildTicket {
            started: None,
            pool: self.clone(),
            bytes,
        }
    }
}

/// One ticket per builder looking at a queued direct job. No claim or SQL
/// transaction stays open between tries. Dropping a waiter withdraws it.
pub(crate) struct BuildTicket {
    pool: Arc<Budget>,
    bytes: Arc<u64>,
    started: Option<std::time::Instant>,
}

impl BuildTicket {
    fn finish_wait(&mut self) {
        if let Some(started) = self.started.take() {
            self.pool
                .build_wait_ns
                .fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    pub fn try_reserve(&mut self) -> Option<Reservation> {
        let mut usage = self.pool.usage();
        let bytes = *self.bytes;
        if !Arc::ptr_eq(usage.queue.front()?, &self.bytes)
            || bytes > self.pool.build_limit() - usage.builds
            || usage.bytes + u128::from(bytes) > u128::from(self.pool.limit)
        {
            self.started.get_or_insert_with(std::time::Instant::now);
            return None;
        }
        usage.queue.pop_front();
        usage.builds += bytes;
        usage.bytes += u128::from(bytes);
        self.pool.build_bytes.store(usage.builds, Relaxed);
        self.pool.publish(usage.bytes);
        drop(usage);
        self.finish_wait();
        Some(Reservation {
            pool: self.pool.clone(),
            held: bytes,
            build: bytes,
        })
    }
}

impl Drop for BuildTicket {
    fn drop(&mut self) {
        self.finish_wait();
        self.pool
            .usage()
            .queue
            .retain(|entry| !Arc::ptr_eq(entry, &self.bytes));
        self.pool.freed.notify_waiters();
    }
}

#[derive(Debug)]
pub struct Reservation {
    pool: Arc<Budget>,
    held: u64,
    build: u64,
}

impl Reservation {
    /// Charge the full allocation once it no longer fits in the small allowance.
    /// A failed increase leaves the existing reservation intact.
    pub fn grow_to(&mut self, size: usize) -> Result<(), CustomError> {
        if self.pool.resource == Limit::RequestMemory && size <= SMALL {
            return Ok(());
        }
        self.grow_exact(size)
    }

    /// Like `grow_to`, and tells a size that the whole pool cannot hold from
    /// one that fits later.
    fn grow_or_never(&mut self, size: usize, smaller: &str) -> Result<(), CustomError> {
        let pool = &self.pool;
        if size > SMALL && size as u64 > pool.limit {
            pool.count_refusal();
            return Err(CustomError::reply_above_memory(pool.limit, size, smaller));
        }
        self.grow_to(size)
    }

    fn grow_exact(&mut self, size: usize) -> Result<(), CustomError> {
        if self.try_grow(size) {
            return Ok(());
        }
        self.pool.count_refusal();
        Err(CustomError::at_capacity(
            self.pool.resource,
            self.pool.limit as usize,
        ))
    }

    /// False, without a count, if there is no room now.
    fn try_grow(&mut self, size: usize) -> bool {
        if size as u64 <= self.held {
            return true;
        }
        let extra = size as u64 - self.held;
        let mut usage = self.pool.usage();
        let next = usage.bytes.saturating_add(u128::from(extra));
        // Let the first waiter make progress as old requests finish.
        // Even a full build queue cannot fence off the request share.
        let pending = usage
            .queue
            .front()
            .map_or(0, |bytes| **bytes)
            .min(self.pool.build_limit() - usage.builds);
        if next > u128::from(self.pool.limit - pending) {
            return false;
        }
        usage.bytes = next;
        self.held = size as u64;
        self.pool.publish(next);
        true
    }

    /// Returns what is left over once the real size is known.
    pub fn shrink_to(&mut self, size: usize) {
        let size = size as u64;
        if size < self.held && self.build == 0 {
            let mut usage = self.pool.usage();
            usage.bytes -= u128::from(self.held - size);
            self.held = size;
            self.pool.publish(usage.bytes);
            drop(usage);
            self.pool.freed.notify_waiters();
        }
    }

    pub fn grow_reply(&mut self, size: usize) {
        if (self.pool.resource == Limit::RequestMemory && size <= SMALL) || size as u64 <= self.held
        {
            return;
        }
        let extra = size as u64 - self.held;
        let mut usage = self.pool.usage();
        usage.bytes = usage.bytes.saturating_add(u128::from(extra));
        self.held = size as u64;
        self.pool.publish(usage.bytes);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.held != 0 {
            let mut usage = self.pool.usage();
            usage.bytes -= u128::from(self.held);
            if self.build != 0 {
                usage.builds -= self.build;
                self.pool.build_bytes.store(usage.builds, Relaxed);
            }
            self.pool.publish(usage.bytes);
            drop(usage);
            self.pool.freed.notify_waiters();
        }
    }
}

struct HeldBytes {
    bytes: Bytes,
    _reservation: Arc<Reservation>,
}
impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

pub(crate) fn held(bytes: Vec<u8>, reservation: Reservation) -> Bytes {
    Bytes::from_owner(HeldBytes {
        bytes: bytes.into(),
        _reservation: reservation.into(),
    })
}

pub fn response(error: impl Into<ApiError>) -> Response {
    let mut r = error.into().into_response();
    if r.status() == StatusCode::SERVICE_UNAVAILABLE {
        r.headers_mut()
            .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    }
    r
}

pub fn declared(headers: &HeaderMap, body: &Body) -> Result<Option<u64>, CustomError> {
    match headers.get(header::CONTENT_LENGTH) {
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Some)
            .ok_or_else(mismatch),
        None => Ok(http_body::Body::size_hint(body).exact()),
    }
}

pub(crate) fn mismatch() -> CustomError {
    CustomError {
        slug: "invalid-input",
        status: StatusCode::BAD_REQUEST,
        code: tonic::Code::InvalidArgument,
        title: "invalid request body",
        detail: "body length differs from Content-Length".into(),
    }
}

pub fn too_large(detail: String) -> CustomError {
    CustomError {
        slug: "invalid-input",
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: tonic::Code::InvalidArgument,
        title: "request body too large",
        detail,
    }
}

pub fn check_length(declared: Option<u64>, id: Limit, cap: usize) -> Result<(), CustomError> {
    if declared.is_some_and(|n| n > cap as u64) {
        return Err(too_large(id.refusal(cap as u64, declared)));
    }
    Ok(())
}

/// A body that takes longer than `limit` allows.
pub(crate) fn timed_out(limit: Limit, seconds: u64) -> CustomError {
    CustomError {
        slug: "invalid-input",
        status: StatusCode::BAD_REQUEST,
        code: tonic::Code::InvalidArgument,
        title: "invalid request body",
        detail: limit.refusal(seconds, None),
    }
}

pub(crate) fn configured_idle() -> Result<Duration, String> {
    use crate::settings;
    let seconds = settings::values::REQUEST_IDLE_SECS.read()?;
    Limit::RequestIdle
        .check(seconds)
        .map_err(|e| format!("{}: {e}", settings::REQUEST_IDLE_SECS.name))?;
    Ok(Duration::from_secs(seconds))
}

/// Reserve before polling a declared body. For an unknown length, account for
/// each frame before keeping it. Bytes clones retain ownership of the charge.
pub async fn collect(
    pool: &Arc<Budget>,
    body: Body,
    declared: Option<u64>,
    id: Limit,
    cap: usize,
    idle: Duration,
) -> Result<Bytes, CustomError> {
    match collect_upload(pool, body, declared, id, cap, idle, None).await {
        Ok(bytes) => Ok(bytes),
        Err(crate::quotas::Refusal::Failure(ApiError::Custom(e))) => Err(e),
        // No quota decisions are made without a ticket. Fail closed if
        // a future collector introduces a different kind of error.
        Err(_) => Err(CustomError {
            slug: "storage-error",
            status: axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            code: tonic::Code::Internal,
            title: "Request body unavailable",
            detail: "unexpected body accounting failure".into(),
        }),
    }
}

pub(crate) async fn collect_upload(
    pool: &Arc<Budget>,
    mut body: Body,
    declared: Option<u64>,
    id: Limit,
    cap: usize,
    idle: Duration,
    mut upload: Option<&mut crate::quotas::bytes::Upload>,
) -> Result<Bytes, crate::quotas::Refusal> {
    check_length(declared, id, cap)?;
    let mut reservation = pool.reserve(declared.unwrap_or_default() as usize)?;
    let mut data = Vec::new();
    let mut first = None::<Bytes>;
    let mut len = 0usize;
    let stopped = || timed_out(Limit::RequestIdle, idle.as_secs());
    // An empty frame does not count as progress.
    let mut deadline = Instant::now() + idle;
    loop {
        if Instant::now() >= deadline {
            return Err(stopped().into());
        }
        let Some(frame) = timeout_at(deadline, body.frame())
            .await
            .map_err(|_| stopped())?
        else {
            break;
        };
        let frame = frame.map_err(|_| too_large("could not read request body".into()))?;
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        len = len.saturating_add(bytes.len());
        if len > cap {
            return Err(too_large(id.refusal(cap as u64, Some(len as u64))).into());
        }
        if declared.is_some_and(|n| n < len as u64) {
            return Err(mismatch().into());
        }
        if let Some(upload) = upload.as_deref_mut() {
            upload.grow(len).await?;
        }
        reservation.grow_to(len)?;
        deadline = Instant::now() + idle;
        if first.is_none() && data.is_empty() {
            first = Some(bytes);
            continue;
        }
        if data.capacity() < len {
            let capacity = declared.map_or(len, |n| n as usize);
            data.reserve_exact(capacity - data.len());
        }
        if let Some(first) = first.take() {
            data.extend_from_slice(&first);
        }
        data.extend_from_slice(&bytes);
    }
    if declared.is_some_and(|n| n != len as u64) {
        return Err(mismatch().into());
    }
    let bytes = first.unwrap_or_else(|| data.into());
    if len <= SMALL {
        Ok(bytes)
    } else {
        Ok(Bytes::from_owner(HeldBytes {
            bytes,
            _reservation: reservation.into(),
        }))
    }
}

/// Tie the charge to the last live clone of delivered bytes, including
/// frames handed to the transport after the service future has finished.
pub fn delivered(pool: &Arc<Budget>, room: Option<Room>, bytes: Bytes) -> Bytes {
    let charge = pool.settle(room, bytes.len());
    if bytes.len() <= SMALL {
        return bytes;
    }
    Bytes::from_owner(HeldBytes {
        bytes,
        _reservation: charge.into(),
    })
}

/// Ordinary REST responses are already materialized by the handler.
/// Preserve the previous empty body on a transport read failure. SSE
/// and original downloads never enter this collector. `covered` bytes of the
/// reply are in a reservation that the caller holds already.
pub async fn finished(
    pool: &Arc<Budget>,
    room: Option<Room>,
    mut body: Body,
    covered: usize,
) -> pieces::Pieces {
    // Room for this reply is held already, so only a reply without one is
    // counted while it arrives.
    let mut arriving = room.is_none().then(|| pool.reply(0));
    let mut reply = pieces::Pieces::default();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return pieces::Pieces::default();
        };
        if let Ok(bytes) = frame.into_data() {
            reply.push(bytes);
            if let Some(charge) = &mut arriving {
                charge.grow_reply(reply.len().saturating_sub(covered));
            }
        }
    }
    let counted = reply.len().saturating_sub(covered);
    let charge = arriving.unwrap_or_else(|| pool.settle(room, counted));
    reply.held_by(charge)
}

// Keep a finite bound on external JSON regardless of the operator's
// admission budget. Management supplies its own smaller protocol limit.
pub const MATRIX_REPLY_BYTES: usize = 1 << 30;

/// Collect an outbound Matrix reply under the same pool. The management
/// client also supplies its existing protocol cap. Keep transport errors
/// distinct so an interrupted write retains its original outcome.
pub async fn remote(
    pool: &Arc<Budget>,
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Bytes, Option<reqwest::Error>> {
    let size = usize::try_from(response.content_length().unwrap_or(0)).map_err(|_| None)?;
    if size > cap {
        return Err(None);
    }
    // Retain room for the parsed copy alongside the bytes.
    let mut reservation = pool.reply(if size > SMALL {
        size.saturating_mul(2)
    } else {
        0
    });
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(Some)? {
        let len = data.len().saturating_add(chunk.len());
        if len > cap {
            return Err(None);
        }
        if len > SMALL {
            reservation.grow_reply(len.saturating_mul(2));
        }
        data.reserve_exact(chunk.len());
        data.extend_from_slice(&chunk);
    }
    Ok(Bytes::from_owner(HeldBytes {
        bytes: data.into(),
        _reservation: reservation.into(),
    }))
}

#[cfg(test)]
mod build_tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn build_wait_records_only_delayed_tickets_once() {
        let pool = Budget::new(None, None).unwrap();
        let elapsed = || pool.build_wait_ns.load(Relaxed);
        let held = pool.queue_build(pool.build_limit()).try_reserve().unwrap();
        assert_eq!(elapsed(), 0);
        let mut waiting = pool.queue_build(1);
        assert!(waiting.try_reserve().is_none());
        assert!(waiting.try_reserve().is_none());
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(elapsed(), 0);
        drop(held);
        let held = waiting.try_reserve().unwrap();
        let first = elapsed();
        assert!(first > 0);
        drop(waiting);
        assert_eq!(elapsed(), first);
        let mut cancelled = pool.queue_build(pool.build_limit());
        assert!(cancelled.try_reserve().is_none());
        std::thread::sleep(std::time::Duration::from_millis(2));
        drop(cancelled);
        assert!(elapsed() > first);
        drop(held);
    }

    #[test]
    fn build_limit_preserves_the_request_share_even_for_small_attempts() {
        let pool = Budget::new(None, Some("16777217")).unwrap();
        for size in [8 * MIB - 1, 8 * MIB] {
            pool.validate_build(size).unwrap();
        }
        let message = pool.validate_build(8 * MIB + 1).unwrap_err();
        assert!(message.contains("8388609") && message.contains("16777217"));
        let a = pool.queue_build(4096).try_reserve().unwrap();
        let mut b = pool.queue_build(8 * MIB);
        assert_eq!(pool.current.load(Relaxed), 4096);
        assert!(b.try_reserve().is_none());
        let request = pool.reserve(8 * MIB as usize + 1).unwrap();
        drop(a);
        let guard = b.try_reserve().unwrap();
        assert_eq!(pool.current.load(Relaxed), pool.limit);
        assert_eq!(pool.build_bytes.load(Relaxed), 8 * MIB);
        drop((guard, request));
        assert_eq!(pool.current.load(Relaxed), 0);
    }

    #[test]
    fn a_waiting_attempt_gets_the_next_free_bytes_under_steady_requests() {
        let pool = Budget::new(None, Some("16777216")).unwrap();
        let first = pool.reserve(10 << 20).unwrap();
        let mut waiter = pool.queue_build(8 * MIB);
        assert!(waiter.try_reserve().is_none());
        let mut next = pool.queue_build(4096);
        assert!(next.try_reserve().is_none());
        drop(first);
        let request = pool.reserve(8 << 20).unwrap();
        for _ in 0..32 {
            assert!(pool.reserve(3 << 20).is_err());
            drop(pool.reserve(SMALL).unwrap());
        }
        let build = waiter.try_reserve().unwrap();
        let reply = pool.reply(4 << 20);
        assert_eq!(pool.current.load(Relaxed), 20 * MIB);
        drop((build, request, reply));
        drop(next);
        drop(pool.reserve(16 << 20).unwrap());
    }

    #[test]
    fn unwinding_or_dropping_a_waiter_releases_the_pool() {
        let pool = Budget::new(None, None).unwrap();
        let stop = std::panic::catch_unwind(|| {
            let _held = pool.queue_build(pool.build_limit()).try_reserve().unwrap();
            let _waiting = pool.queue_build(4096);
            panic!("test builder stopped");
        });
        assert!(stop.is_err());
        assert_eq!(pool.build_bytes.load(Relaxed), 0);
        drop(pool.reserve(pool.limit as usize).unwrap());
        assert_eq!(pool.current.load(Relaxed), 0);
    }
}
