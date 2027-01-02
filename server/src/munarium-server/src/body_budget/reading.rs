// SPDX-License-Identifier: Apache-2.0
//! The memory of a read while its rows arrive from the database and its reply
//! is made from them.
use super::{pieces, Budget, Reservation, Room, SMALL};
use crate::error::{to_status, ApiError, CustomError};
use axum::response::Response;
use munarium_core::KernelError;
use munarium_store_pg::metered::RowMeter;
use serde::Serialize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The step in which rows reserve their memory, so that not each of them
/// takes the lock of the pool.
const STEP: usize = 1 << 20;

fn steps(bytes: usize) -> usize {
    bytes.div_ceil(STEP).saturating_mul(STEP)
}

pub struct Reading {
    pool: Arc<Budget>,
    smaller: &'static str,
    state: Mutex<State>,
}

struct State {
    charge: Reservation,
    /// What the rows take, also while that is too little to be charged.
    rows: usize,
    refused: Option<CustomError>,
}

impl Budget {
    /// Counts one read that changes nothing. `smaller` is the advice for a
    /// reply that the pool can never hold.
    pub fn reading(self: &Arc<Self>, smaller: &'static str) -> Arc<Reading> {
        Arc::new(Reading {
            pool: self.clone(),
            smaller,
            state: Mutex::new(State {
                charge: self.reply(0),
                rows: 0,
                refused: None,
            }),
        })
    }
}

impl RowMeter for Reading {
    fn take(&self, bytes: usize) -> bool {
        let mut state = self.state();
        let need = state.rows.saturating_add(bytes);
        if need > SMALL && !state.charge.try_grow(steps(need)) {
            if let Err(refused) = state.charge.grow_or_never(need, self.smaller) {
                state.refused = Some(refused);
                return false;
            }
        }
        state.rows = need;
        true
    }

    fn give_back(&self, bytes: usize) {
        let mut state = self.state();
        state.rows = state.rows.saturating_sub(bytes);
        let rows = match state.rows {
            0..=SMALL => 0,
            rows => steps(rows),
        };
        state.charge.shrink_to(rows);
    }
}

impl Reading {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The rows are dropped, and the reply holds nothing of them.
    pub fn without_rows(&self) {
        self.give_back(usize::MAX);
    }

    /// The JSON of what was read. Its bytes are reserved beside the rows.
    pub fn json(&self, read: munarium_core::Result<impl Serialize>) -> Result<Response, ApiError> {
        let (charge, rows, refused) = self.finish();
        match (read, refused) {
            (Ok(value), _) => pieces::json(charge, rows, &value, self.smaller),
            (Err(KernelError::Overloaded(_)), Some(refused)) => Err(refused.into()),
            (Err(error), _) => Err(error.into()),
        }
    }

    /// The gRPC message made from what was read.
    pub fn message<T: prost::Message>(
        &self,
        read: munarium_core::Result<T>,
    ) -> Result<tonic::Response<T>, tonic::Status> {
        let (charge, rows, refused) = self.finish();
        match (read, refused) {
            (Ok(reply), _) => message(charge, rows, reply, self.smaller),
            (Err(KernelError::Overloaded(_)), Some(refused)) => Err(refused.to_status()),
            (Err(error), _) => Err(to_status(&error)),
        }
    }

    /// The store may live longer than the read, so nothing stays here.
    fn finish(&self) -> (Reservation, usize, Option<CustomError>) {
        let mut state = self.state();
        let charge = std::mem::replace(&mut state.charge, self.pool.reply(0));
        let rows = std::mem::take(&mut state.rows);
        (charge, rows, state.refused.take())
    }
}

/// Reserves the encoded size of `message` before it is encoded, beside the
/// message. `charge` already holds `rows` bytes for the message.
pub(super) fn message<T: prost::Message>(
    mut charge: Reservation,
    rows: usize,
    message: T,
    smaller: &str,
) -> Result<tonic::Response<T>, tonic::Status> {
    let encoded = message.encoded_len();
    let size = encoded.max(rows).saturating_add(encoded);
    charge
        .grow_or_never(size, smaller)
        .map_err(|refused| refused.to_status())?;
    let mut response = tonic::Response::new(message);
    response.extensions_mut().insert(Room::new(charge, size));
    Ok(response)
}
