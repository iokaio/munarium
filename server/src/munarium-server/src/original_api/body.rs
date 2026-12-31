// SPDX-License-Identifier: Apache-2.0
//! Verify the exact stored revision before releasing any part of it. Keep
//! only the requested interval in an anonymous file, owned by the response.
use super::{damaged, unavailable, ApiError};
use munarium_core::sources::{SourceKey, SourceStore, SOURCE_WINDOW};
use sha2::{Digest, Sha256};
use std::{
    io,
    ops::Range,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncSeekExt, AsyncWriteExt, ReadBuf},
};

pub(super) struct Verified {
    file: File,
    remaining: u64,
    sent: Sha256,
    pub digest: String,
}

impl Verified {
    pub async fn open(
        store: &dyn SourceStore,
        key: &SourceKey,
        len: u64,
        part: Range<u64>,
    ) -> Result<Self, ApiError> {
        let mut file = File::from_std(tempfile::tempfile().map_err(|_| unavailable())?);
        let mut full = Sha256::new();
        let mut selected = Sha256::new();
        let mut offset = 0;
        loop {
            let (total, bytes) = store
                .read_window(key, offset)
                .await
                .map_err(super::read_error)?;
            if total != len || bytes.len() as u64 != (len - offset).min(SOURCE_WINDOW as u64) {
                return Err(damaged());
            }
            full.update(&bytes);
            let next = offset + bytes.len() as u64;
            let start = part.start.max(offset);
            let end = part.end.min(next);
            if start < end {
                let selection = &bytes[(start - offset) as usize..(end - offset) as usize];
                selected.update(selection);
                file.write_all(selection).await.map_err(|_| unavailable())?;
            }
            if next == len {
                break;
            }
            offset = next;
        }
        if hex::encode(full.finalize()) != key.content_hash {
            return Err(damaged());
        }
        file.flush().await.map_err(|_| unavailable())?;
        file.rewind().await.map_err(|_| unavailable())?;
        Ok(Self {
            file,
            remaining: part.end - part.start,
            sent: Sha256::new(),
            digest: hex::encode(selected.finalize()),
        })
    }
}

// No producer task or queue. Dropping a partially consumed stream closes
// the file. Withhold the last fragment on a short or changed staging read.
impl tokio_stream::Stream for Verified {
    type Item = io::Result<bytes::Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        let mut bytes = vec![0; self.remaining.min(SOURCE_WINDOW as u64) as usize];
        let mut buf = ReadBuf::new(&mut bytes);
        let result = std::task::ready!(Pin::new(&mut self.file).poll_read(cx, &mut buf));
        let n = buf.filled().len();
        if result.is_err() || n == 0 {
            self.remaining = 0;
            return Poll::Ready(Some(Err(io::Error::other("original read interrupted"))));
        }
        bytes.truncate(n);
        self.remaining -= n as u64;
        self.sent.update(&bytes);
        if self.remaining == 0 && hex::encode(self.sent.clone().finalize()) != self.digest {
            return Poll::Ready(Some(Err(io::Error::other("original digest mismatch"))));
        }
        Poll::Ready(Some(Ok(bytes.into())))
    }
}

pub(super) fn select(value: &str, len: u64) -> Option<Range<u64>> {
    let (unit, bounds) = value.split_once('=')?;
    if len == 0 || !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (a, b) = bounds.split_once('-')?;
    let number = |n: &str| {
        n.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| n.parse::<u64>().ok())
            .flatten()
    };
    let (start, end) = if a.is_empty() {
        (len.saturating_sub(number(b)?), len)
    } else {
        (
            number(a)?,
            if b.is_empty() {
                len
            } else {
                number(b)?.saturating_add(1).min(len)
            },
        )
    };
    (start < end).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::StreamExt;

    #[tokio::test]
    async fn a_short_or_changed_staged_file_never_completes() {
        for bytes in [b"ab".as_slice(), b"abd"] {
            let mut file = File::from_std(tempfile::tempfile().unwrap());
            file.write_all(bytes).await.unwrap();
            file.flush().await.unwrap();
            file.rewind().await.unwrap();
            let mut body = Verified {
                file,
                remaining: 3,
                sent: Sha256::new(),
                digest: hex::encode(Sha256::digest(b"abc")),
            };
            let mut delivered = 0;
            loop {
                match body.next().await {
                    Some(Ok(chunk)) => delivered += chunk.len(),
                    Some(Err(_)) => break,
                    None => panic!("damaged file appeared complete"),
                }
            }
            assert!(delivered < 3);
            assert!(body.next().await.is_none());
        }
    }
}
