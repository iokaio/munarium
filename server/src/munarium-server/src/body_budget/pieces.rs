// SPDX-License-Identifier: Apache-2.0
//! Replies that are kept in pieces, so that a large one never needs a second
//! block of its size, and the JSON of replies whose largest size is not known.
use super::{Budget, HeldBytes, Reservation, Room, SMALL};
use crate::error::{ApiError, CustomError};
use axum::{
    body::Body,
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use bytes::{Buf, Bytes};
use serde::Serialize;
use std::{collections::VecDeque, io, pin::Pin, sync::Arc, task};

/// The step in which a reply of unknown size reserves its memory.
const PIECE: usize = 1 << 20;

/// The bytes of one finished reply.
#[derive(Default)]
pub struct Pieces {
    pieces: VecDeque<Bytes>,
    len: usize,
}

impl Pieces {
    pub fn push(&mut self, bytes: Bytes) {
        if !bytes.is_empty() {
            self.len += bytes.len();
            self.pieces.push_back(bytes);
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.pieces.iter().map(|piece| piece.as_ref())
    }

    /// Keep the charge until the last piece has been delivered.
    pub(super) fn held_by(mut self, charge: Reservation) -> Self {
        if self.len > SMALL {
            let charge = Arc::new(charge);
            for piece in &mut self.pieces {
                *piece = Bytes::from_owner(HeldBytes {
                    bytes: std::mem::take(piece),
                    _reservation: charge.clone(),
                });
            }
        }
        self
    }

    pub fn into_body(mut self) -> Body {
        match self.pieces.len() {
            0 | 1 => self.pieces.pop_front().unwrap_or_default().into(),
            _ => Body::new(self),
        }
    }
}

impl http_body::Body for Pieces {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut task::Context<'_>,
    ) -> task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let next = self.pieces.pop_front();
        self.len -= next.as_ref().map_or(0, Bytes::remaining);
        task::Poll::Ready(next.map(|bytes| Ok(http_body::Frame::data(bytes))))
    }

    fn is_end_stream(&self) -> bool {
        self.pieces.is_empty()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.len as u64)
    }
}

/// Writes JSON and reserves each step before it takes the memory for it, beside
/// the rows that the JSON is made from. They are about as large if `rows` does
/// not say more.
struct Writer<'a> {
    reply: Pieces,
    piece: Vec<u8>,
    charge: Reservation,
    rows: usize,
    smaller: &'a str,
    refused: Option<CustomError>,
}

impl Writer<'_> {
    fn next_piece(&mut self) -> Result<(), CustomError> {
        let full = std::mem::take(&mut self.piece);
        self.reply.push(full.into());
        let size = self.reply.len().saturating_add(PIECE);
        self.charge
            .grow_or_never(size.max(self.rows).saturating_add(size), self.smaller)?;
        // The first piece grew as needed, because most replies are far smaller.
        self.piece.reserve_exact(PIECE);
        Ok(())
    }
}

impl io::Write for Writer<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.piece.len() == PIECE {
            if let Err(refused) = self.next_piece() {
                self.refused = Some(refused);
                return Err(io::ErrorKind::OutOfMemory.into());
            }
        }
        let count = data.len().min(PIECE - self.piece.len());
        self.piece.extend_from_slice(&data[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Budget {
    /// The JSON reply of a read whose largest size is not known. A full pool
    /// refuses it at any step, so only work that changed nothing may use it.
    pub fn json(
        self: &Arc<Self>,
        value: &impl Serialize,
        smaller: &str,
    ) -> Result<Response, ApiError> {
        json(self.reply(0), 0, value, smaller)
    }
}

/// `charge` already holds `rows` bytes for the rows of `value`.
pub(super) fn json(
    charge: Reservation,
    rows: usize,
    value: &impl Serialize,
    smaller: &str,
) -> Result<Response, ApiError> {
    let mut writer = Writer {
        reply: Pieces::default(),
        piece: Vec::new(),
        charge,
        rows,
        smaller,
        refused: None,
    };
    if let Err(error) = serde_json::to_writer(&mut writer, value) {
        return Err(match writer.refused {
            Some(refused) => refused.into(),
            None => munarium_core::KernelError::Storage(error.to_string()).into(),
        });
    }
    // Only the bytes of the last piece stay counted, not its whole step.
    writer.piece.shrink_to_fit();
    let mut reply = writer.reply;
    reply.push(writer.piece.into());
    let room = Room::new(writer.charge, reply.len());
    let mut response = reply.into_body().into_response();
    let json = HeaderValue::from_static("application/json");
    response.headers_mut().insert(header::CONTENT_TYPE, json);
    response.extensions_mut().insert(room);
    Ok(response)
}
