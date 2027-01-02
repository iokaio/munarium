// SPDX-License-Identifier: Apache-2.0
//! Private temporary files shared by original downloads and raw evidence PUTs.
use super::{HeldBytes, Reservation};
use bytes::Bytes;
use std::{
    fs::File,
    io::{self, Read, Seek},
};
use tokio::task::spawn_blocking;

// Fields drop in order. In-flight blocking operations own the file and its
// reservation together, even if the requesting future is cancelled.
pub(crate) struct Staged {
    pub(crate) file: File,
    _disk: Reservation,
}

struct Piece {
    bytes: Vec<u8>,
    _memory: std::sync::Arc<Reservation>,
}
impl AsRef<[u8]> for Piece {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Staged {
    pub(crate) async fn new(disk: Reservation) -> io::Result<Self> {
        spawn_blocking(move || {
            Ok(Self {
                file: tempfile::tempfile()?,
                _disk: disk,
            })
        })
        .await?
    }

    pub(crate) async fn update(
        mut self,
        action: impl FnOnce(&mut File) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        spawn_blocking(move || {
            action(&mut self.file)?;
            Ok(self)
        })
        .await?
    }

    /// Reserve space for content whose length was not declared.
    pub(crate) fn grow(&mut self, len: usize) -> Result<(), super::CustomError> {
        self._disk.grow_to(len)
    }

    /// Read the next bytes. A cancelled read keeps the file and the charge for
    /// the piece until its blocking task ends.
    pub(crate) async fn read_piece(
        mut self,
        len: usize,
        memory: std::sync::Arc<Reservation>,
    ) -> io::Result<(Self, Bytes)> {
        spawn_blocking(move || {
            let mut bytes = vec![0; len];
            self.file.read_exact(&mut bytes)?;
            Ok((
                self,
                Bytes::from_owner(Piece {
                    bytes,
                    _memory: memory,
                }),
            ))
        })
        .await?
    }

    /// Charge the publication buffer through its last clone. The anonymous
    /// file closes and returns the disk space when this read finishes.
    pub(crate) async fn into_bytes(mut self, len: usize, memory: Reservation) -> io::Result<Bytes> {
        spawn_blocking(move || {
            self.file.rewind()?;
            if self.file.metadata()?.len() != len as u64 {
                return Err(io::Error::other("staged upload length changed"));
            }
            let mut data = vec![0; len];
            self.file.read_exact(&mut data)?;
            Ok(Bytes::from_owner(HeldBytes {
                bytes: data.into(),
                _reservation: memory.into(),
            }))
        })
        .await?
    }
}

// The download pool has no builders. Use its existing half-share accounting
// so one guard releases both charges when the anonymous file closes.
#[cfg(feature = "code-mode")]
impl super::Budget {
    pub(crate) fn reserve_compute(self: &std::sync::Arc<Self>, bytes: u64) -> Option<Reservation> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut usage = self.usage();
        let total = usage.bytes + u128::from(bytes);
        if bytes > self.build_limit() - usage.builds || total > u128::from(self.limit) {
            self.refusals
                .store(self.refusals.load(Relaxed).saturating_add(1), Relaxed);
            return None;
        }
        usage.builds += bytes;
        usage.bytes = total;
        self.build_bytes.store(usage.builds, Relaxed);
        self.publish(total);
        Some(Reservation {
            pool: self.clone(),
            held: bytes,
            build: bytes,
        })
    }
}
