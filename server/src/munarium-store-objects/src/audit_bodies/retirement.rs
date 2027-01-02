// SPDX-License-Identifier: Apache-2.0
//! The destination counter is independent of PostgreSQL backups. A restored
//! or uncertain counter stops deletion without affecting body reads or writes.

use super::{
    poll_fn, timeout, AuditBodies, Error, Path, PutMode, PutOptions, Result, UpdateVersion, Uuid,
};
use object_store::ObjectStoreExt as _;

const COUNTER: &str = "audit-sweep-v1";
const SIZE: u64 = 24;

pub struct Sweep<'a> {
    bodies: &'a AuditBodies,
    number: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub deleted: usize,
    pub bytes: u64,
}

impl AuditBodies {
    fn marker(&self, n: u64) -> Vec<u8> {
        [self.installation.as_bytes().as_slice(), &n.to_be_bytes()].concat()
    }

    /// Only for explicit destination provisioning. Never recreate on restart.
    pub async fn initialize_counter(&self) -> Result<()> {
        timeout(
            self.settings.upload_timeout,
            self.write_counter(0, PutMode::Create),
        )
        .await
        .map_err(|_| Error::SweepStopped)?
    }

    async fn write_counter(&self, n: u64, mode: PutMode) -> Result<()> {
        self.store
            .put_opts(
                &Path::from(COUNTER),
                self.marker(n).into(),
                PutOptions {
                    mode,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| Error::SweepStopped)?;
        self.check_counter(n).await?;
        Ok(())
    }

    /// Observe only this installation's marker during explicit recovery.
    pub async fn counter(&self) -> Result<u64> {
        let (bytes, _) = timeout(
            self.settings.read_timeout,
            self.fetch(&Path::from(COUNTER), 0..SIZE, SIZE),
        )
        .await
        .map_err(|_| Error::SweepStopped)??;
        if bytes.get(..16) != Some(self.installation.as_bytes().as_slice()) {
            return Err(Error::SweepStopped);
        }
        Ok(u64::from_be_bytes(
            bytes[16..].try_into().map_err(|_| Error::SweepStopped)?,
        ))
    }

    async fn check_counter(&self, expected: u64) -> Result<UpdateVersion> {
        let (bytes, version) = self
            .fetch(&Path::from(COUNTER), 0..SIZE, SIZE)
            .await
            .map_err(|_| Error::SweepStopped)?;
        if bytes != self.marker(expected) || (version.version.is_none() && version.e_tag.is_none())
        {
            return Err(Error::SweepStopped);
        }
        Ok(version)
    }

    /// Called under the database sweep lock. Unsupported conditional writes,
    /// missing markers and ambiguous commits all require operator review.
    /// Commit the returned number in PostgreSQL before using the sweep.
    pub async fn begin_sweep(&self, expected: u64) -> Result<Sweep<'_>> {
        timeout(self.settings.upload_timeout, async {
            let number = expected.checked_add(1).ok_or(Error::SweepStopped)?;
            let prior = self.check_counter(expected).await?;
            self.write_counter(number, PutMode::Update(prior)).await?;
            Ok(Sweep {
                bodies: self,
                number,
            })
        })
        .await
        .map_err(|_| Error::SweepStopped)?
    }
}

impl Sweep<'_> {
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The database owner checks retirement and recovery time before each
    /// page, then records progress. Always restart at the prefix root so a
    /// late arrival behind a previous key cannot be missed. Check again after
    /// the upload deadline, even if a page reports zero.
    pub async fn delete_page(
        &self,
        database_counter: u64,
        range: Uuid,
        limit: usize,
    ) -> Result<Page> {
        if self.number != database_counter || limit == 0 {
            return Err(Error::SweepStopped);
        }
        let prefix = self.bodies.prefix(range)?;
        timeout(self.bodies.settings.upload_timeout, async {
            self.bodies.check_counter(self.number).await?;
            let mut stream = self.bodies.store.list(Some(&prefix));
            let mut page = Page {
                deleted: 0,
                bytes: 0,
            };
            while page.deleted < limit {
                let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await else {
                    break;
                };
                let meta = item.map_err(|_| Error::Unavailable)?;
                object_id(&prefix, &meta.location)?;
                page.bytes = page.bytes.checked_add(meta.size).ok_or(Error::Mismatch)?;
                self.bodies
                    .store
                    .delete(&meta.location)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                page.deleted += 1;
            }
            Ok(page)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

fn object_id(prefix: &Path, key: &Path) -> Result<Uuid> {
    // Never delete an unexpected key even if the backend listed it.
    let Some(tail) = key
        .as_ref()
        .strip_prefix(prefix.as_ref())
        .and_then(|s| s.strip_prefix('/'))
    else {
        return Err(Error::Mismatch);
    };
    let (tenant, id) = tail.split_once('/').ok_or(Error::Mismatch)?;
    let uuid = Uuid::parse_str(id).map_err(|_| Error::Mismatch)?;
    if tenant.len() != 64
        || !tenant
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || uuid.is_nil()
        || uuid.to_string() != id
    {
        return Err(Error::Mismatch);
    }

    Ok(uuid)
}

impl AuditBodies {
    /// Operator inventory only. Visit one object at a time. The callback can
    /// stop the scan by returning an error.
    pub async fn visit_range(
        &self,
        range: Uuid,
        mut visit: impl FnMut(Uuid, u64) -> Result<()>,
    ) -> Result<()> {
        self.visit_pages(range, |page| {
            std::future::ready(page.into_iter().try_for_each(|(id, size)| visit(id, size)))
        })
        .await
    }

    /// Keep the operator inventory bounded even for a whole hour at peak load.
    pub async fn visit_pages<F: std::future::Future<Output = Result<()>>>(
        &self,
        range: Uuid,
        mut visit: impl FnMut(Vec<(Uuid, u64)>) -> F,
    ) -> Result<()> {
        let mut page = Vec::new();
        let prefix = self.prefix(range)?;
        let mut stream = self.store.list(Some(&prefix));
        while let Some(item) = timeout(
            self.settings.read_timeout,
            poll_fn(|cx| stream.as_mut().poll_next(cx)),
        )
        .await
        .map_err(|_| Error::Unavailable)?
        {
            let meta = item.map_err(|_| Error::Unavailable)?;
            page.push((object_id(&prefix, &meta.location)?, meta.size));
            if page.len() == 512 {
                visit(std::mem::take(&mut page)).await?;
            }
        }
        if !page.is_empty() {
            visit(page).await?;
        }
        Ok(())
    }
}
