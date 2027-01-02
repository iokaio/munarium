// SPDX-License-Identifier: Apache-2.0
//! Matrix replies to reads. They wait for room, because the caller waits for
//! Matrix anyway and a failed read would cost Matrix the same work again.
use super::{Budget, CustomError, HeldBytes, Reservation, MATRIX_REPLY_BYTES, SMALL};
use bytes::Bytes;
use std::{fmt, sync::Arc, time::Duration};
use tokio::time::{timeout_at, Instant};

/// Why a reply was not read.
#[derive(Debug)]
pub enum Unread {
    TooLarge,
    Interrupted,
    NoRoom(CustomError),
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("Matrix response exceeds its size limit"),
            Self::Interrupted => f.write_str("Matrix response interrupted"),
            Self::NoRoom(e) => write!(f, "no memory for the Matrix response: {}", e.detail),
        }
    }
}

/// How long one reply may wait for room.
pub struct Wait {
    /// For all steps together.
    left: Duration,
    /// The deadline of the request.
    until: Instant,
}

impl Wait {
    pub fn new(left: Duration, until: Instant) -> Self {
        Self { left, until }
    }

    async fn grow(&mut self, charge: &mut Reservation, size: usize) -> Result<(), Unread> {
        let pool = charge.pool.clone();
        let start = Instant::now();
        let end = self.until.min(start + self.left);
        loop {
            // Registered before the attempt, so no release in between is lost.
            let freed = pool.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if size <= SMALL || charge.try_grow(size) {
                self.left = self.left.saturating_sub(start.elapsed());
                return Ok(());
            }
            if size as u64 > pool.limit {
                return charge
                    .grow_or_never(size, "Narrow the data view, or raise")
                    .map_err(Unread::NoRoom);
            }
            if timeout_at(end, freed).await.is_err() {
                pool.count_refusal();
                let limit = pool.limit as usize;
                let refused = CustomError::at_capacity(pool.resource, limit);
                return Err(Unread::NoRoom(refused));
            }
        }
    }
}

/// Collect the reply to a read. A declared length is reserved as a whole
/// before the first byte, so a reply that waits holds nothing.
pub async fn read_remote(
    pool: &Arc<Budget>,
    mut response: reqwest::Response,
    mut wait: Wait,
) -> Result<Bytes, Unread> {
    let size = usize::try_from(response.content_length().unwrap_or(0));
    let size = size.ok().filter(|size| *size <= MATRIX_REPLY_BYTES);
    let size = size.ok_or(Unread::TooLarge)?;
    // Retain room for the parsed copy alongside the bytes.
    let charged = |len: usize| match len {
        0..=SMALL => 0,
        _ => len.saturating_mul(2),
    };
    let largest = MATRIX_REPLY_BYTES.min(usize::try_from(pool.limit / 2).unwrap_or(usize::MAX));
    let mut charge = pool.reply(0);
    wait.grow(&mut charge, charged(size)).await?;
    let mut data = Vec::with_capacity(size);
    loop {
        let chunk = timeout_at(wait.until, response.chunk()).await;
        let Ok(Ok(chunk)) = chunk else {
            return Err(Unread::Interrupted);
        };
        let Some(chunk) = chunk else { break };
        let len = data.len().saturating_add(chunk.len());
        if len > MATRIX_REPLY_BYTES {
            return Err(Unread::TooLarge);
        }
        if len > data.capacity() {
            // An undeclared length grows by a quarter, counted before it is taken.
            let capacity = len.saturating_add(len / 4).min(largest).max(len);
            wait.grow(&mut charge, charged(capacity)).await?;
            data.reserve_exact(capacity - data.len());
        }
        data.extend_from_slice(&chunk);
    }
    data.shrink_to_fit();
    charge.shrink_to(charged(data.len()));
    Ok(Bytes::from_owner(HeldBytes {
        bytes: data.into(),
        _reservation: charge.into(),
    }))
}
