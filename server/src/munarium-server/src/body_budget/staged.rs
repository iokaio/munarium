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
                _reservation: memory,
            }))
        })
        .await?
    }
}
