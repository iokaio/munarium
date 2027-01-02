// SPDX-License-Identifier: Apache-2.0
//! Source identity and the object-store seam.
//!
//! A *source* is a raw document the retrieval tier indexes. Its identity is
//! the **logical path** (the caller-supplied filename), NOT its content hash.
//! That distinction is load-bearing:
//!
//! - Runbook collections bind by `filenamePrefix`, a literal `starts_with`
//!   over the path. Identity therefore has to be the path, or a document
//!   uploaded to two prefixes could only ever bind to one of them.
//! - The same bytes may legitimately live at two paths — a policy document in
//!   both a smoke slice and a production data room — and each must be bound,
//!   rebuilt, and retired on its own schedule.
//!
//! `content_hash` remains as *integrity*: it is verified against any declared
//! sha-256 before commit, recorded on the row, and surfaced in provenance. It
//! is simply no longer the primary key.

use crate::{KernelError, Result};
use async_trait::async_trait;
use sha2::Digest as _;

mod write;
pub use bytes::Bytes;
pub use write::{
    buffered, SourceContent, SourceWrite, SourceWriteError, SourceWriteResult, StagedSource,
    VerifiedWrite,
};

/// Is this a real calendar day, written `YYYY-MM-DD`, in the years 0001 to
/// 9999? The fixed width also makes text order equal to date order.
pub fn is_calendar_date(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
        && !text.starts_with("0000")
        && text.parse::<chrono::NaiveDate>().is_ok()
}

/// The date that a caller states for a document. None was stated is an
/// ordinary answer. No other time may take its place.
pub fn validate_document_date(date: Option<&str>) -> Result<()> {
    match date {
        Some(text) if !is_calendar_date(text) => Err(KernelError::InvalidInput(
            "document_date must be a calendar date written YYYY-MM-DD".into(),
        )),
        _ => Ok(()),
    }
}

/// Deterministic, stable, and derivable client-side without a round trip:
/// `"src-" + sha256("{tenant}/{path}")[..16]`.
pub fn source_id(tenant: &str, path: &str) -> String {
    let digest = sha2::Sha256::digest(format!("{tenant}/{path}").as_bytes());
    format!("src-{}", &hex::encode(digest)[..16])
}

/// A source's address: which tenant, which logical path, and the hash of the
/// bytes that path currently holds.
///
/// Constructing one validates the path, so every caller that reaches the
/// object store has already been through the check.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceKey {
    pub tenant: String,
    pub path: String,
    pub content_hash: String,
}

impl SourceKey {
    pub fn new(tenant: &str, path: &str, content_hash: &str) -> Result<Self> {
        validate_path(path)?;
        if tenant.is_empty() || tenant.contains('/') {
            return Err(KernelError::InvalidInput(format!(
                "tenant '{tenant}' must be non-empty and must not contain '/'"
            )));
        }
        Ok(Self {
            tenant: tenant.to_string(),
            path: path.to_string(),
            content_hash: content_hash.to_string(),
        })
    }

    /// The blob name: `{tenant}/{path}`. The ONE place path composition
    /// happens, so the tenant prefix cannot be escaped from anywhere else.
    pub fn blob_name(&self) -> String {
        format!("{}/{}", self.tenant, self.path)
    }

    pub fn source_id(&self) -> String {
        source_id(&self.tenant, &self.path)
    }
}

/// Maximum bytes returned by a single original-file read.
pub const SOURCE_WINDOW: usize = 64 * 1024;

/// A complete read has both facts. An inconsistent read must fail even if
/// the bytes received so far happen to match a caller's expected digest.
#[derive(Debug, PartialEq, Eq)]
pub enum SourceDigest {
    Complete { bytes_len: u64, sha256: String },
    Incomplete(u64),
}

/// Count and hash without retaining the incoming chunks.
#[derive(Default)]
pub struct SourceHasher {
    bytes_len: u64,
    digest: sha2::Sha256,
}

impl SourceHasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.bytes_len += bytes.len() as u64;
        self.digest.update(bytes);
    }

    pub fn finish(self, total: u64) -> SourceDigest {
        if self.bytes_len != total {
            return SourceDigest::Incomplete(self.bytes_len);
        }
        SourceDigest::Complete {
            bytes_len: total,
            sha256: hex::encode(self.digest.finalize()),
        }
    }
}

/// Compatibility path for stores that only support bounded window reads.
pub async fn digest_windows(
    store: &(impl SourceStore + ?Sized),
    key: &SourceKey,
) -> Result<SourceDigest> {
    let mut hash = SourceHasher::default();
    let mut length = None;
    loop {
        let offset = hash.bytes_len;
        let (total, data) = store.read_window(key, offset).await?;
        if total != *length.get_or_insert(total) {
            return Ok(SourceDigest::Incomplete(total));
        }
        if data.len() as u64 != (total - offset).min(SOURCE_WINDOW as u64) {
            return Ok(SourceDigest::Incomplete(
                offset.saturating_add(data.len() as u64),
            ));
        }
        hash.update(&data);
        if hash.bytes_len == total {
            return Ok(hash.finish(total));
        }
    }
}

/// Maximum size of an expanded PostgreSQL original. Larger originals need
/// an object store even when the upload protocol grows.
pub const POSTGRES_SOURCE_LIMIT: u64 = munarium_limits::Limit::UploadBytes.max();
/// The largest document that an operator can permit.
pub const DOCUMENT_LIMIT: u64 = munarium_limits::Limit::DocumentBytes.max();
// A future upload increase must keep the PostgreSQL ceiling independent.
const _: () = assert!(POSTGRES_SOURCE_LIMIT == 256 * 1024 * 1024);

/// A private sink for original bytes. Nothing it receives may be released
/// until the complete read, digest check and authorization checks succeed.
/// The one exception is the compute worker. It gets earlier windows while the
/// read goes on, checks length and digest itself before it starts a program,
/// and never gets the last window of a table that failed these checks here.
#[async_trait]
pub trait SourceReceiver: Send {
    async fn receive(&mut self, offset: u64, bytes: Vec<u8>) -> Result<()>;
}

#[derive(Debug, thiserror::Error)]
pub enum SourceReadError {
    #[error(transparent)]
    Store(#[from] KernelError),
    #[error("inconsistent source window")]
    Integrity,
    #[error("source reader at capacity")]
    Busy,
    #[error("source staging timed out")]
    StageTimeout,
}

pub type SourceReadResult = std::result::Result<(), SourceReadError>;

/// Check a fixed-size window before passing it to a receiver. Only the empty
/// document has a zero-byte window. Callers must also reject a missing tail.
pub fn check_source_window(
    len: u64,
    next: u64,
    total: u64,
    offset: u64,
    size: usize,
) -> SourceReadResult {
    if len != total
        || next != offset
        || offset > len
        || (offset == len && len != 0)
        || size as u64 != (len - offset).min(SOURCE_WINDOW as u64)
    {
        return Err(SourceReadError::Integrity);
    }
    Ok(())
}

/// Where document bytes actually live.
///
/// Deliberately narrow: bytes in, bytes out, addressed by logical path. The
/// metadata row (`sources`) is somebody else's job, which is what lets the
/// Azure backend, the Postgres fallback, and the in-memory test double be
/// swapped without any of them knowing about the ledger or the index.
#[async_trait]
pub trait SourceStore: Send + Sync {
    /// Write bytes at the key's logical path, overwriting whatever was there.
    /// Returns the backend-resolved URI recorded on the source row.
    async fn put(&self, key: &SourceKey, media_type: &str, bytes: &[u8]) -> Result<String>;

    /// Start a private write. The default collects up to the declared length,
    /// borrows a single complete chunk for put, and publishes only on finish.
    async fn begin_write<'a>(
        &'a self,
        key: &'a SourceKey,
        media_type: &'a str,
        expected: usize,
        limit: usize,
    ) -> SourceWriteResult<Box<dyn SourceWrite<'a> + 'a>> {
        buffered(self, key, media_type, expected, limit)
    }

    /// The most bytes of a write of this length that the store wants at once.
    /// A store that returns less than `len` keeps them outside memory until
    /// `finish`. Its caller passes pieces of this size, except for the last,
    /// and never needs the whole value.
    fn write_piece(&self, len: usize) -> usize {
        len
    }

    /// The size of the largest original that this store takes.
    fn largest(&self) -> u64 {
        POSTGRES_SOURCE_LIMIT
    }

    async fn get(&self, key: &SourceKey) -> Result<Vec<u8>>;

    /// Measure the actual stored revision, independently of the key's hash.
    async fn digest(&self, key: &SourceKey) -> Result<SourceDigest> {
        digest_windows(self, key).await
    }

    /// Stage a complete original with bounded, ordered chunks. Single-read
    /// backends can override this fallback without changing range semantics.
    async fn read_to(
        &self,
        key: &SourceKey,
        len: u64,
        sink: &mut dyn SourceReceiver,
    ) -> SourceReadResult {
        let mut offset = 0;
        loop {
            let (total, bytes) = self.read_window(key, offset).await?;
            check_source_window(len, offset, total, offset, bytes.len())?;
            let next = offset + bytes.len() as u64;
            sink.receive(offset, bytes).await?;
            if next == len {
                return Ok(());
            }
            offset = next;
        }
    }

    /// Report the full stored length and copy at most SOURCE_WINDOW bytes
    /// starting at offset. An empty slice at EOF still verifies existence.
    /// Never fall back to an unbounded get for an external implementation.
    async fn read_window(&self, _key: &SourceKey, _offset: u64) -> Result<(u64, Vec<u8>)> {
        Err(KernelError::Storage(
            "bounded source reads unavailable".into(),
        ))
    }

    /// Read a complete object while bounding the buffer. Implementations that
    /// only provide unbounded reads must refuse bounded preparation.
    async fn get_bounded(&self, _key: &SourceKey, _max_bytes: usize) -> Result<Vec<u8>> {
        Err(KernelError::Storage(
            "this source store does not support bounded reads".into(),
        ))
    }

    async fn exists(&self, key: &SourceKey) -> Result<bool>;

    /// Idempotent: deleting an absent blob is Ok.
    async fn delete(&self, key: &SourceKey) -> Result<()>;

    /// `az` | `pg` | `mem` — recorded on the source row so an operator can
    /// tell where a document's bytes went without guessing.
    fn backend_id(&self) -> &'static str;

    /// Credential-free location identifier for fencing writes across a store move.
    fn store_identity(&self) -> &str {
        self.backend_id()
    }
}

/// Refuse a DOCUMENT path under the reserved evidence keyspace.
///
/// Sealed artifacts share this object store, so a document at `evidence/...`
/// could collide with an artifact's blob — and, worse, could tempt a reader
/// into inferring authorization from a path. Authorization comes from the
/// evidence row, never from where the bytes sit; reserving the prefix is what
/// keeps that true rather than merely intended.
///
/// Deliberately NOT folded into [`validate_path`]: the evidence writer builds
/// legitimate `SourceKey`s under this prefix, and a check it had to bypass
/// would be a back door in the one place a back door is least affordable.
/// This is a separate predicate that only the document ingress calls.
pub fn refuse_reserved_document_path(path: &str) -> Result<()> {
    if path.starts_with(crate::evidence::EVIDENCE_PATH_PREFIX) {
        return Err(KernelError::InvalidInput(format!(
            "source path '{path}' is under the reserved '{}' prefix; that keyspace belongs \
             to sealed evidence artifacts and cannot hold documents",
            crate::evidence::EVIDENCE_PATH_PREFIX
        )));
    }
    Ok(())
}

/// Reject anything that could escape the tenant prefix or produce an
/// ambiguous blob name. `filename` is entirely caller-supplied — the server
/// never rewrites it — so this is a security boundary, not tidiness.
pub fn validate_path(path: &str) -> Result<()> {
    let bad = |detail: &str| {
        Err(KernelError::InvalidInput(format!(
            "source path '{path}' is invalid: {detail}"
        )))
    };
    if path.is_empty() {
        return bad("empty");
    }
    if path.len() > 1024 {
        return bad("longer than 1024 bytes");
    }
    if path.starts_with('/') {
        return bad("absolute paths are not allowed");
    }
    if path.contains('\\') {
        return bad("backslashes are not allowed; use '/' separators");
    }
    if path.contains('\0') {
        return bad("contains a NUL byte");
    }
    // Windows drive-letter absolute paths ("C:/docs/x.md").
    if path.len() >= 2 && path.as_bytes()[1] == b':' {
        return bad("drive-qualified paths are not allowed");
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return bad("contains an empty path segment");
        }
        if segment == "." || segment == ".." {
            return bad("contains a '.' or '..' segment");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_id_is_deterministic_and_path_scoped() {
        assert_eq!(source_id("demo", "a/b.md"), source_id("demo", "a/b.md"));
        // The whole point: same bytes at two paths are two sources.
        assert_ne!(source_id("demo", "a/b.md"), source_id("demo", "c/b.md"));
        // And tenants never collide.
        assert_ne!(source_id("demo", "a/b.md"), source_id("other", "a/b.md"));
        assert!(source_id("demo", "a/b.md").starts_with("src-"));
        assert_eq!(source_id("demo", "a/b.md").len(), 20);
    }

    #[test]
    fn the_evidence_keyspace_is_refused_for_documents() {
        // The collision this prevents: a document whose path is an artifact's
        // blob name. Authorization is never inferred from a path, but a
        // COLLISION would still let one overwrite the other.
        let err = refuse_reserved_document_path("evidence/ev-abc").expect_err("must refuse");
        assert!(format!("{err}").contains("reserved"), "{err}");
        assert!(refuse_reserved_document_path("evidence/nested/x.md").is_err());

        // Ordinary paths are untouched, including ones that merely MENTION
        // evidence — the rule is a prefix, not a substring.
        refuse_reserved_document_path("northgate/evidence-summary.md").expect("ok");
        refuse_reserved_document_path("evidencelike/x.md").expect("ok");
        refuse_reserved_document_path("a/b/evidence/c.md").expect("ok");
    }

    #[test]
    fn blob_name_is_tenant_prefixed() {
        let key = SourceKey::new("demo", "northgate/03_finance/x.md", "abc").expect("valid");
        assert_eq!(key.blob_name(), "demo/northgate/03_finance/x.md");
    }

    #[test]
    fn traversal_and_absolute_paths_are_rejected() {
        for bad in [
            "../evil.md",
            "a/../../evil.md",
            "/etc/passwd",
            "C:/windows/x.md",
            "a\\b.md",
            "a//b.md",
            "./a.md",
            "",
        ] {
            assert!(
                SourceKey::new("demo", bad, "h").is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn ordinary_paths_are_accepted() {
        for good in [
            "x.md",
            "northgate/03_finance/audited-fy2023.md",
            "rev/newspapers/sn83030214-1776-07-04.txt",
            "a.b/c-d_e/f.g.h",
        ] {
            assert!(
                SourceKey::new("demo", good, "h").is_ok(),
                "expected acceptance for {good:?}"
            );
        }
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn reject_inconsistent_windows_before_staging() {
        let w = SOURCE_WINDOW as u64;
        assert!(check_source_window(0, 0, 0, 0, 0).is_ok());
        assert!(check_source_window(w + 1, 0, w + 1, 0, SOURCE_WINDOW).is_ok());
        assert!(check_source_window(w + 1, w, w + 1, w, 1).is_ok());
        for (next, total, at, size) in [
            (0, w, 0, SOURCE_WINDOW),
            (0, w + 1, 1, SOURCE_WINDOW),
            (0, w + 1, 0, SOURCE_WINDOW - 1),
            (0, w + 1, 0, SOURCE_WINDOW + 1),
            (w, w + 1, w, 0),
            (w, w + 1, w, 2),
            (w, w + 1, 0, 1),
            (w + 1, w + 1, w + 1, 0),
            (w + 2, w + 1, w + 2, 1),
        ] {
            assert!(matches!(
                check_source_window(w + 1, next, total, at, size),
                Err(SourceReadError::Integrity)
            ));
        }
    }
}
