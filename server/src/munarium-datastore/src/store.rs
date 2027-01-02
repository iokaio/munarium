// SPDX-License-Identifier: Apache-2.0
//! `ArtifactStore` — where sealed components live.
//!
//! The trait is deliberately range-capable from the start even though whole-
//! artifact hydration is the v1 serving path (§10.2). A later verified
//! remote-range reader needs `get_component(.., Some(range))`, and adding it
//! afterwards would be a breaking change to every implementation; defining it
//! now costs one unused parameter.
//!
//! The trait is synchronous. This crate is engine-side and CPU-bound —
//! Tantivy, mmap and graph traversal are all synchronous — and Server runs it
//! on a bounded blocking pool. An async trait here would push a runtime choice
//! into a crate that is supposed to be liftable.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::verify::normalize_component_path;
use crate::Error;

/// A byte range, half-open like every other range in Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

/// Where an artifact's components are read from and written to.
///
/// Keys are ALWAYS the artifact-relative component paths from the manifest,
/// normalized. An implementation combines them with a tenant- and
/// scope-constrained prefix it was constructed with; no method takes a bare
/// artifact hash as authority to read or delete, because a content hash is not
/// an authorization boundary.
pub trait ArtifactStore: Send + Sync {
    fn put_component(&self, path: &str, bytes: &[u8]) -> Result<(), Error>;
    fn get_component(&self, path: &str, range: Option<ByteRange>) -> Result<Vec<u8>, Error>;
    /// A whole component for reading. A store whose files never change can map
    /// the file instead of copying it to memory.
    fn open_bytes(&self, path: &str) -> Result<ComponentBytes, Error> {
        self.get_component(path, None).map(ComponentBytes::from)
    }
    fn head_component(&self, path: &str) -> Result<u64, Error>;
    fn exists(&self, path: &str) -> Result<bool, Error>;

    /// Store a component from a reader that yields exactly `len` bytes or
    /// returns an error. Implementations must read through EOF successfully
    /// before committing the component. The default keeps small custom stores usable
    /// without allowing a whole large component into memory.
    fn put_component_from(&self, path: &str, reader: &mut dyn Read, len: u64) -> Result<(), Error> {
        const LIMIT: u64 = 8 * 1024 * 1024;
        if len > LIMIT {
            return Err(Error::Unsupported(
                "this artifact store does not stream large components".into(),
            ));
        }
        let mut bytes = vec![0; len as usize];
        reader.read_exact(&mut bytes)?;
        if reader.read(&mut [0])? != 0 {
            return Err(Error::Integrity(
                "streamed component exceeds its length".into(),
            ));
        }
        self.put_component(path, &bytes)
    }

    /// Read a whole component together with the stored generation of the
    /// object the bytes came from (ClearView ART1/ART2).
    ///
    /// The generation is the store's own object version, an ETag or a
    /// version id, taken from the SAME read that returned the bytes, so it
    /// names exactly the object that was hashed. A store that reports no
    /// stable generation returns `None`, which is what the default does:
    /// the bytes of [`ArtifactStore::get_component`] with no generation.
    /// Callers must treat `None` as "unknown", never as equal to a known
    /// generation. Use [`storage_generation_token`] to form the value.
    fn get_component_with_generation(&self, path: &str) -> Result<StoredComponent, Error> {
        Ok(StoredComponent {
            bytes: self.get_component(path, None)?,
            generation: None,
        })
    }

    /// Remove every file of this artifact, also one that its manifest does
    /// not list, and return their number. Without any file this succeeds.
    /// The caller has made sure that nothing uses the artifact any more.
    fn remove_all(&self) -> Result<u64, Error> {
        Err(Error::Unsupported(
            "this artifact store does not remove artifacts".into(),
        ))
    }
}

/// The bytes of one component, in memory or mapped from a file.
#[derive(Debug)]
pub struct ComponentBytes(Bytes);

#[derive(Debug)]
enum Bytes {
    Held(Vec<u8>),
    #[cfg(unix)]
    Mapped(memmap2::Mmap),
}

impl From<Vec<u8>> for ComponentBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Bytes::Held(bytes))
    }
}

impl Default for ComponentBytes {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl std::ops::Deref for ComponentBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.0 {
            Bytes::Held(bytes) => bytes,
            #[cfg(unix)]
            Bytes::Mapped(map) => map,
        }
    }
}

impl ComponentBytes {
    /// The system reads a mapped file when it is used and can drop it again.
    pub fn is_mapped(&self) -> bool {
        !matches!(self.0, Bytes::Held(_))
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        match &self.0 {
            Bytes::Held(bytes) => bytes.len(),
            #[cfg(unix)]
            Bytes::Mapped(_) => 0,
        }
    }

    /// Advice only: read single pages, not long stretches.
    pub(crate) fn expect_random_reads(&self) {
        #[cfg(unix)]
        if let Bytes::Mapped(map) = &self.0 {
            let _ = map.advise(memmap2::Advice::Random);
        }
    }
}

/// A whole component and the stored generation it was read at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredComponent {
    pub bytes: Vec<u8>,
    /// See [`ArtifactStore::get_component_with_generation`].
    pub generation: Option<String>,
}

/// The longest generation token [`storage_generation_token`] returns. The
/// damage ledger accepts at most 128 bytes.
pub const STORAGE_GENERATION_MAX: usize = 128;

/// Form a bounded, comparable generation token from what a store reported.
///
/// A version id is preferred over an ETag: where a store reports one it
/// identifies the stored object exactly. The token is prefixed with its kind
/// (`version:` or `etag:`), so a version id never compares equal to an ETag
/// that happens to have the same text. A value that is empty after trimming
/// is absent. A value too long for the ledger, or one carrying control
/// characters, is replaced by `sha256:` and the hex digest of the reported
/// text, which still compares equal exactly when the reported values do.
pub fn storage_generation_token(version: Option<&str>, e_tag: Option<&str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    fn pick(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|v| !v.is_empty())
    }
    let (kind, raw) = match (pick(version), pick(e_tag)) {
        (Some(v), _) => ("version", v),
        (None, Some(e)) => ("etag", e),
        (None, None) => return None,
    };
    let token = format!("{kind}:{raw}");
    if token.len() <= STORAGE_GENERATION_MAX && !token.chars().any(char::is_control) {
        Some(token)
    } else {
        Some(format!(
            "sha256:{}",
            hex::encode(Sha256::digest(token.as_bytes()))
        ))
    }
}

/// The local-filesystem store, behind the `artifact-file` feature.
///
/// Cloud object stores are supplied by a thin adapter or by Server using a
/// generic client, which keeps Azure/AWS/GCP credential policy out of this
/// crate entirely.
#[derive(Debug, Clone)]
pub struct LocalFileStore {
    root: PathBuf,
    #[cfg_attr(not(unix), expect(dead_code, reason = "only Unix maps files"))]
    mapped: bool,
}

impl LocalFileStore {
    /// Root the store at a directory. The directory is created if absent.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, Error> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            mapped: false,
        })
    }

    /// The files of an artifact that nobody changes or shortens while it is
    /// open, such as a directory of the L1 cache. Its passages and full
    /// vectors stay in the files. Removing the files is allowed: the system
    /// frees them when the artifact is closed.
    ///
    /// Windows cannot remove a mapped file, so there this is [`Self::new`].
    pub fn mapped(root: impl Into<PathBuf>) -> Result<Self, Error> {
        Ok(Self {
            mapped: cfg!(unix),
            ..Self::new(root)?
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Open a normalized, artifact-relative component for streaming reads.
    pub fn open_component(&self, path: &str) -> Result<fs::File, Error> {
        Ok(fs::File::open(self.resolve(path)?)?)
    }

    /// Resolve a component path under the root.
    ///
    /// Normalization is re-applied here rather than trusted from the caller.
    /// This is the last point before a real filesystem operation, and a check
    /// that only runs at parse time is a check an alternative code path can
    /// skip.
    fn resolve(&self, path: &str) -> Result<PathBuf, Error> {
        let norm = normalize_component_path(path)?;
        Ok(self.root.join(norm))
    }
}

impl ArtifactStore for LocalFileStore {
    fn put_component(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        let target = self.resolve(path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, bytes)?;
        Ok(())
    }

    #[cfg(feature = "lexical-tantivy")]
    fn put_component_from(&self, path: &str, reader: &mut dyn Read, len: u64) -> Result<(), Error> {
        let target = self.resolve(path)?;
        let parent = target
            .parent()
            .ok_or_else(|| Error::Path("artifact component has no parent".into()))?;
        fs::create_dir_all(parent)?;
        // tempfile persists through Win32. Give it extended-length absolute
        // paths so a tenant/version/artifact prefix can exceed MAX_PATH.
        #[cfg(windows)]
        let (parent, target) = {
            let parent = fs::canonicalize(parent)?;
            let name = target
                .file_name()
                .ok_or_else(|| Error::Path("artifact component has no filename".into()))?;
            let target = parent.join(name);
            (parent, target)
        };
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        if std::io::copy(&mut reader.take(len.saturating_add(1)), &mut temp)? != len {
            return Err(Error::Integrity("streamed component length changed".into()));
        }
        temp.persist(target).map_err(|e| e.error)?;
        Ok(())
    }

    fn get_component(&self, path: &str, range: Option<ByteRange>) -> Result<Vec<u8>, Error> {
        let target = self.resolve(path)?;
        match range {
            None => Ok(fs::read(&target)?),
            Some(r) => {
                if r.end < r.start {
                    return Err(Error::Invalid(format!(
                        "inverted range {}..{} for {path:?}",
                        r.start, r.end
                    )));
                }
                use std::io::{Seek, SeekFrom};
                let mut f = fs::File::open(&target)?;
                f.seek(SeekFrom::Start(r.start))?;
                let mut buf = vec![0u8; (r.end - r.start) as usize];
                f.read_exact(&mut buf)?;
                Ok(buf)
            }
        }
    }

    fn open_bytes(&self, path: &str) -> Result<ComponentBytes, Error> {
        #[cfg(unix)]
        if self.mapped {
            let file = fs::File::open(self.resolve(path)?)?;
            // SAFETY: nobody changes or shortens the file while it is mapped.
            // That is the condition of `LocalFileStore::mapped`.
            let map = unsafe { memmap2::Mmap::map(&file)? };
            return Ok(ComponentBytes(Bytes::Mapped(map)));
        }
        self.get_component(path, None).map(ComponentBytes::from)
    }

    fn head_component(&self, path: &str) -> Result<u64, Error> {
        Ok(fs::metadata(self.resolve(path)?)?.len())
    }

    fn exists(&self, path: &str) -> Result<bool, Error> {
        Ok(self.resolve(path)?.exists())
    }

    fn remove_all(&self) -> Result<u64, Error> {
        fn files(directory: &Path) -> std::io::Result<u64> {
            let mut found = 0;
            for entry in fs::read_dir(directory)? {
                let entry = entry?;
                found += match entry.file_type()?.is_dir() {
                    true => files(&entry.path())?,
                    false => 1,
                };
            }
            Ok(found)
        }
        let removed = files(&self.root).and_then(|found| {
            fs::remove_dir_all(&self.root)?;
            Ok(found)
        });
        match removed {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            removed => Ok(removed?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artifact_goes_with_all_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = |id: &str| LocalFileStore::new(dir.path().join(id)).unwrap();
        let (gone, other) = (store("art-1"), store("art-10"));
        for s in [&gone, &other] {
            s.put_component("manifest.json", b"{}").unwrap();
            s.put_component("records/chunks.bin", b"hello").unwrap();
        }
        assert_eq!(gone.remove_all().unwrap(), 2);
        assert_eq!(gone.remove_all().unwrap(), 0);
        assert!(!dir.path().join("art-1").exists());
        assert!(other.exists("records/chunks.bin").unwrap());
    }

    #[test]
    fn round_trips_a_component() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path()).unwrap();
        store.put_component("records/chunks.bin", b"hello").unwrap();
        assert!(store.exists("records/chunks.bin").unwrap());
        assert_eq!(store.head_component("records/chunks.bin").unwrap(), 5);
        assert_eq!(
            store.get_component("records/chunks.bin", None).unwrap(),
            b"hello"
        );
    }

    #[cfg(all(windows, feature = "lexical-tantivy"))]
    #[test]
    fn streaming_handles_long_artifact_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("a".repeat(110)).join("b".repeat(110));
        let store = LocalFileStore::new(root).unwrap();
        let path = "records/chunks.bin";
        assert!(store.root().join(path).as_os_str().len() > 260);
        store
            .put_component_from(path, &mut b"verified bytes".as_slice(), 14)
            .unwrap();
        assert_eq!(store.get_component(path, None).unwrap(), b"verified bytes");
    }

    #[test]
    fn reads_a_range() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path()).unwrap();
        store.put_component("a.bin", b"0123456789").unwrap();
        let got = store
            .get_component("a.bin", Some(ByteRange { start: 2, end: 5 }))
            .unwrap();
        assert_eq!(got, b"234");
    }

    /// A local directory reports no stable generation: a whole read carries
    /// none, which is the trait's default and the pre-ClearView behavior.
    #[test]
    fn the_local_store_reports_no_generation() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path()).unwrap();
        store.put_component("a.bin", b"abc").unwrap();
        let got = store.get_component_with_generation("a.bin").unwrap();
        assert_eq!(got.bytes, b"abc");
        assert_eq!(got.generation, None);
    }

    #[test]
    fn generation_tokens_are_kinded_bounded_and_prefer_the_version() {
        assert_eq!(storage_generation_token(None, None), None);
        assert_eq!(storage_generation_token(Some("  "), Some("")), None);
        assert_eq!(
            storage_generation_token(None, Some("\"0x8D\"")).as_deref(),
            Some("etag:\"0x8D\"")
        );
        assert_eq!(
            storage_generation_token(Some("v7"), Some("\"e\"")).as_deref(),
            Some("version:v7")
        );
        // The same text as a version and as an ETag is two generations.
        assert_ne!(
            storage_generation_token(Some("x"), None),
            storage_generation_token(None, Some("x"))
        );
        let long = "z".repeat(400);
        let a = storage_generation_token(Some(&long), None).unwrap();
        assert!(
            a.starts_with("sha256:") && a.len() <= STORAGE_GENERATION_MAX,
            "{a}"
        );
        assert_eq!(Some(a), storage_generation_token(Some(&long), None));
        let control = storage_generation_token(None, Some("a\nb")).unwrap();
        assert!(control.starts_with("sha256:"), "{control}");
        assert_ne!(
            storage_generation_token(Some(&long), None),
            storage_generation_token(Some(&"y".repeat(400)), None)
        );
    }

    /// The store re-normalizes rather than trusting its caller: this is the
    /// last check before a real filesystem write, and a traversal that only
    /// the parser catches is one an alternative path can skip.
    #[test]
    fn refuses_traversal_even_though_the_caller_should_have_checked() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path()).unwrap();
        for bad in ["../escape.bin", "/etc/passwd", "a/../../b"] {
            assert!(
                store.put_component(bad, b"x").is_err(),
                "{bad} should be refused"
            );
            assert!(store.get_component(bad, None).is_err());
        }
    }
}
