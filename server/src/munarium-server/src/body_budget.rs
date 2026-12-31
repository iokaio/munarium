// SPDX-License-Identifier: Apache-2.0
//! Each process has separate buffer and download disk pools. Only memory
//! reservations have a small working allowance outside their pool.
use crate::error::{ApiError, CustomError};
use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http_body_util::BodyExt;
use munarium_limits::Limit;
use std::sync::{
    atomic::{AtomicU64, Ordering::Relaxed},
    Arc, Mutex,
};

pub const SMALL: usize = Limit::WorkingBytes.max() as usize;
pub const PUBLIC: usize = Limit::SmallBody.max() as usize;

#[derive(Debug)]
pub struct Budget {
    resource: Limit,
    pub limit: u64,
    pub default: u64,
    pub source: &'static str,
    // Keep the exact total even beyond the range of the exported gauges.
    // No guard crosses an await or a buffer allocation.
    total: Mutex<u128>,
    pub current: AtomicU64,
    pub peak: AtomicU64,
    pub refusals: AtomicU64,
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
        let default = container.map_or(fallback, |bytes| (bytes / 2).max(fallback));
        let (limit, source) = match configured {
            Some(v) if !v.trim().is_empty() => {
                let n = v
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| "MUNARIUM_REQUEST_MEMORY_BYTES must be a positive byte count")?;
                Limit::RequestMemory.check(n)?;
                (n, "environment")
            }
            _ if container.is_some() && default > fallback => (default, "container"),
            _ if container.is_some() => (default, "upgrade_floor"),
            _ => (default, "default"),
        };
        Ok(Self::pool(Limit::RequestMemory, limit, default, source))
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
        Ok(Self::pool(Limit::DownloadDisk, limit, default, source))
    }

    fn pool(resource: Limit, limit: u64, default: u64, source: &'static str) -> Arc<Self> {
        Arc::new(Self {
            resource,
            limit,
            default,
            source,
            total: Mutex::new(0),
            current: 0.into(),
            peak: 0.into(),
            refusals: 0.into(),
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
        };
        r.grow_reply(size);
        r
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

    pub fn reserve(self: &Arc<Self>, size: usize) -> Result<Reservation, CustomError> {
        let mut r = Reservation {
            pool: self.clone(),
            held: 0,
        };
        r.grow_to(size)?;
        Ok(r)
    }
}

#[derive(Debug)]
pub struct Reservation {
    pool: Arc<Budget>,
    held: u64,
}

impl Reservation {
    /// Charge the full allocation once it no longer fits in the small allowance.
    /// A failed increase leaves the existing reservation intact.
    pub fn grow_to(&mut self, size: usize) -> Result<(), CustomError> {
        if (self.pool.resource == Limit::RequestMemory && size <= SMALL) || size as u64 <= self.held
        {
            return Ok(());
        }
        let extra = size as u64 - self.held;
        let mut total = self
            .pool
            .total
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = total.saturating_add(u128::from(extra));
        if next > u128::from(self.pool.limit) {
            // Writers of the refusal counter also hold this short lock.
            let n = self.pool.refusals.load(Relaxed).saturating_add(1);
            self.pool.refusals.store(n, Relaxed);
            drop(total);
            return Err(CustomError::at_capacity(
                self.pool.resource,
                self.pool.limit as usize,
            ));
        }
        *total = next;
        self.held = size as u64;
        self.pool.publish(next);
        Ok(())
    }

    pub fn grow_reply(&mut self, size: usize) {
        if (self.pool.resource == Limit::RequestMemory && size <= SMALL) || size as u64 <= self.held
        {
            return;
        }
        let extra = size as u64 - self.held;
        let mut total = self
            .pool
            .total
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *total = total.saturating_add(u128::from(extra));
        self.held = size as u64;
        self.pool.publish(*total);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.held != 0 {
            let mut total = self
                .pool
                .total
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *total = total.saturating_sub(u128::from(self.held));
            self.pool.publish(*total);
        }
    }
}

struct HeldBytes {
    bytes: Bytes,
    _reservation: Reservation,
}
impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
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

fn mismatch() -> CustomError {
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

/// Reserve before polling a declared body. For an unknown length, account for
/// each frame before keeping it. Bytes clones retain ownership of the charge.
pub async fn collect(
    pool: &Arc<Budget>,
    mut body: Body,
    declared: Option<u64>,
    id: Limit,
    cap: usize,
) -> Result<Bytes, CustomError> {
    check_length(declared, id, cap)?;
    let mut reservation = pool.reserve(declared.unwrap_or_default() as usize)?;
    let mut data = Vec::new();
    let mut first = None::<Bytes>;
    let mut len = 0usize;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| too_large("could not read request body".into()))?;
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        len = len.saturating_add(bytes.len());
        if len > cap {
            return Err(too_large(id.refusal(cap as u64, Some(len as u64))));
        }
        if declared.is_some_and(|n| n < len as u64) {
            return Err(mismatch());
        }
        reservation.grow_to(len)?;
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
        return Err(mismatch());
    }
    let bytes = first.unwrap_or_else(|| data.into());
    if len <= SMALL {
        Ok(bytes)
    } else {
        Ok(Bytes::from_owner(HeldBytes {
            bytes,
            _reservation: reservation,
        }))
    }
}

/// Tie the charge to the last live clone of delivered bytes, including
/// frames handed to the transport after the service future has finished.
pub fn delivered(pool: &Arc<Budget>, bytes: Bytes) -> Bytes {
    if bytes.len() <= SMALL {
        return bytes;
    }
    Bytes::from_owner(HeldBytes {
        _reservation: pool.reply(bytes.len()),
        bytes,
    })
}

/// Ordinary REST responses are already materialized by the handler.
/// Preserve the previous empty body on a transport read failure. SSE
/// and original downloads never enter this collector.
pub async fn finished(pool: &Arc<Budget>, body: Body) -> Bytes {
    let mut charge = pool.reply(0);
    let mut len = 0usize;
    let collected = body
        .map_frame(|frame| {
            if let Some(bytes) = frame.data_ref() {
                len = len.saturating_add(bytes.len());
                charge.grow_reply(len);
            }
            frame
        })
        .collect()
        .await;
    let bytes = collected.map(|data| data.to_bytes()).unwrap_or_default();
    if bytes.len() <= SMALL {
        bytes
    } else {
        Bytes::from_owner(HeldBytes {
            bytes,
            _reservation: charge,
        })
    }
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
        _reservation: reservation,
    }))
}
