// SPDX-License-Identifier: Apache-2.0
//! A read-only document source confined to an operator-selected folder.

#![forbid(unsafe_code)]

mod source;
pub use source::FolderDocumentSource;

use std::{
    io::Read,
    path::{Component, Path},
};

#[cfg(unix)]
use cap_fs_ext::OpenOptionsSyncExt;
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use munarium_matrix_docsource::{DocError, Result};
use sha2::{Digest, Sha256};

/// A pinned directory capability. Paths below it cannot escape through links.
pub struct FolderRoot {
    directory: Dir,
}

fn relative(path: &str) -> Result<&Path> {
    let value = Path::new(path);
    if path.is_empty()
        || path.contains(['\\', '\0', ':'])
        || value
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(DocError::OutOfScope);
    }
    Ok(value)
}

/// Ignore hidden and editor/synchronization artifacts at every depth.
fn temporary(path: &str) -> bool {
    path.split('/').any(|part| {
        let lower = part.to_ascii_lowercase();
        part.starts_with('.')
            || part.starts_with("~$")
            || lower.ends_with(".tmp")
            || matches!(lower.as_str(), "desktop.ini" | "thumbs.db")
            || lower.ends_with(".partial")
            || lower.ends_with(".part")
            || lower.ends_with(".crdownload")
    })
}

/// Classify entries without opening them. Empty files are not treated as proof
/// of a cloud placeholder: a genuinely empty file receives the same outcome.
pub fn skip_reason(entry: &FolderEntry, max_bytes: u64) -> Option<DocError> {
    if temporary(&entry.path) {
        return Some(DocError::Temporary);
    }
    match entry.size {
        None => Some(DocError::OutOfScope),
        Some(0) => Some(DocError::Empty),
        Some(size) if size > max_bytes => Some(DocError::TooLarge),
        Some(_) if media_type(&entry.path).is_none() => Some(DocError::UnsupportedMedia),
        Some(_) => None,
    }
}

/// Only formats handled by the Server extraction pipeline are admitted.
pub fn media_type(path: &str) -> Option<&'static str> {
    match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "md" | "markdown" => Some("text/markdown"),
        "txt" => Some("text/plain"),
        "json" => Some("application/json"),
        "jsonl" | "ndjson" => Some("application/x-ndjson"),
        "yaml" | "yml" => Some("application/yaml"),
        "xml" => Some("application/xml"),
        "pdf" => Some("application/pdf"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "csv" => Some("text/csv"),
        "html" | "htm" => Some("text/html"),
        _ => None,
    }
}

/// Stable logical scope bound to the asset, relative folder and source class.
/// The operator's absolute mount path is never included in the identifier.
pub fn scope_id(asset: &str, source: &str, class: &str) -> Result<String> {
    relative(source)?;
    if asset.is_empty()
        || class.is_empty()
        || asset.chars().any(char::is_control)
        || class.chars().any(char::is_control)
    {
        return Err(DocError::Invalid);
    }
    let mut hash = Sha256::new();
    hash.update(b"matrix-document-folder-scope@1\0");
    for value in [asset, source, class] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    Ok(format!("folder:{}", hex::encode(hash.finalize())))
}

/// A version names file bytes, independent of path and timestamp.
pub fn content_version(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// Match the same case-sensitive path patterns used by the document worker.
pub fn selected(path: &str, includes: &[String], excludes: &[String]) -> Result<bool> {
    relative(path)?;
    let matches = |patterns: &[String]| -> Result<bool> {
        let mut matched = false;
        for pattern in patterns {
            let glob = munarium_matrix_types::document_sources::compile_document_glob(pattern)
                .ok_or(DocError::Invalid)?;
            matched |= glob.is_match(path);
        }
        Ok(matched)
    };
    Ok((includes.is_empty() || matches(includes)?) && !matches(excludes)?)
}

impl FolderRoot {
    /// Pin the configured base and open the source path relative to it.
    pub fn open(base: &Path, source: &str) -> Result<Self> {
        let base = std::fs::canonicalize(base).map_err(|_| DocError::Unavailable)?;
        let root =
            Dir::open_ambient_dir(&base, ambient_authority()).map_err(|_| DocError::Unavailable)?;
        let directory = root
            .open_dir(relative(source)?)
            .map_err(|_| DocError::OutOfScope)?;
        Ok(Self { directory })
    }

    /// Check an item without following its final link.
    pub fn is_regular(&self, path: &str) -> Result<bool> {
        let metadata = self
            .directory
            .symlink_metadata(relative(path)?)
            .map_err(|_| DocError::Unavailable)?;
        Ok(metadata.is_file())
    }

    /// List a bounded, deterministic view without following symlinks.
    pub fn snapshot(&self) -> Result<Vec<FolderEntry>> {
        fn failed(path: String, reason: DocError, out: &mut Vec<FolderEntry>) {
            out.push(FolderEntry {
                path,
                size: None,
                modified: None,
                failure: Some(reason),
            });
        }
        fn walk(dir: &Dir, prefix: &str, depth: usize, out: &mut Vec<FolderEntry>) -> Result<()> {
            if depth > 64 {
                return Err(DocError::TooLarge);
            }
            for entry in dir.entries().map_err(|_| DocError::Unavailable)? {
                if out.len() >= 100_000 {
                    return Err(DocError::TooLarge);
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        failed(
                            format!("{prefix}/__unreadable_entry_{}", out.len())
                                .trim_start_matches('/')
                                .to_owned(),
                            DocError::Unavailable,
                            out,
                        );
                        continue;
                    }
                };
                let raw_name = entry.file_name();
                let name = match raw_name.clone().into_string() {
                    Ok(name) => name,
                    Err(_) => {
                        let name = format!(
                            "__invalid_name_{}",
                            hex::encode(Sha256::digest(raw_name.as_encoded_bytes()))
                        );
                        let path = if prefix.is_empty() {
                            name
                        } else {
                            format!("{prefix}/{name}")
                        };
                        failed(path, DocError::Invalid, out);
                        continue;
                    }
                };
                let path = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                if relative(&path).is_err()
                    || munarium_matrix_docsource::LogicalPath::new(&path).is_err()
                    || path.chars().any(char::is_control)
                    || path.len() > 256
                {
                    let name = format!(
                        "__invalid_name_{}",
                        hex::encode(Sha256::digest(path.as_bytes()))
                    );
                    failed(name, DocError::Invalid, out);
                    continue;
                }
                let kind = match entry.file_type() {
                    Ok(kind) => kind,
                    Err(_) => {
                        failed(path, DocError::Unavailable, out);
                        continue;
                    }
                };
                if temporary(&path) || kind.is_symlink() {
                    out.push(FolderEntry {
                        path,
                        size: None,
                        modified: None,
                        failure: None,
                    });
                } else if kind.is_dir() {
                    let child = match entry.open_dir() {
                        Ok(child) => child,
                        Err(_) => {
                            failed(path, DocError::Unavailable, out);
                            continue;
                        }
                    };
                    match walk(&child, &path, depth + 1, out) {
                        Ok(()) => {}
                        Err(DocError::Unavailable) => failed(path, DocError::Unavailable, out),
                        Err(reason) => return Err(reason),
                    }
                } else if kind.is_file() {
                    let meta = match entry.metadata() {
                        Ok(meta) => meta,
                        Err(_) => {
                            failed(path, DocError::Unavailable, out);
                            continue;
                        }
                    };
                    let modified = match meta.modified() {
                        Ok(modified) => modified.into_std(),
                        Err(_) => {
                            failed(path, DocError::Unavailable, out);
                            continue;
                        }
                    };
                    if modified.duration_since(std::time::UNIX_EPOCH).is_err() {
                        failed(path, DocError::Invalid, out);
                        continue;
                    }
                    out.push(FolderEntry {
                        path,
                        size: Some(meta.len()),
                        modified: Some(modified),
                        failure: None,
                    });
                } else {
                    out.push(FolderEntry {
                        path,
                        size: None,
                        modified: None,
                        failure: None,
                    });
                }
            }
            Ok(())
        }
        let mut entries = Vec::new();
        walk(&self.directory, "", 0, &mut entries)?;
        entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    /// Read a regular file through the pinned capability and detect changes.
    pub fn read_bounded(&self, path: &str, limit: u64) -> Result<Vec<u8>> {
        let checked_path = relative(path)?;
        if temporary(path) {
            return Err(DocError::Temporary);
        }
        let path = checked_path;
        let before = self
            .directory
            .symlink_metadata(path)
            .map_err(|_| DocError::Unavailable)?;
        if !before.is_file() {
            return Err(DocError::OutOfScope);
        }
        if before.len() == 0 {
            return Err(DocError::Empty);
        }
        if before.len() > limit {
            return Err(DocError::TooLarge);
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        options.nonblock(true);
        let mut file = self
            .directory
            .open_with(path, &options)
            .map_err(|_| DocError::Unavailable)?;
        let opened = file.metadata().map_err(|_| DocError::Unavailable)?;
        let modified = before.modified().map_err(|_| DocError::Unavailable)?;
        if !opened.is_file()
            || opened.len() != before.len()
            || opened.modified().map_err(|_| DocError::Unavailable)? != modified
        {
            return Err(DocError::VersionChanged);
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| DocError::Unavailable)?;
        let after = file.metadata().map_err(|_| DocError::Unavailable)?;
        if bytes.len() as u64 > limit {
            return Err(DocError::TooLarge);
        }
        if bytes.len() as u64 != opened.len()
            || after.len() != opened.len()
            || after.modified().map_err(|_| DocError::Unavailable)? != modified
        {
            return Err(DocError::VersionChanged);
        }
        Ok(bytes)
    }
}

/// An entry's relative name and cheap metadata; missing fields mean a skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub path: String,
    pub size: Option<u64>,
    pub modified: Option<std::time::SystemTime>,
    /// An entry-level failure which leaves the scan incomplete.
    pub failure: Option<DocError>,
}

/// Bind a paged traversal to the names and metadata observed at its start.
pub fn snapshot_fingerprint(entries: &[FolderEntry]) -> Result<String> {
    let mut sorted = entries.to_vec();
    sorted.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let mut hash = Sha256::new();
    hash.update(b"matrix-folder-snapshot@1\0");
    let mut previous: Option<&str> = None;
    for entry in &sorted {
        relative(&entry.path)?;
        if previous == Some(entry.path.as_str()) {
            return Err(DocError::Invalid);
        }
        previous = Some(&entry.path);
        hash.update((entry.path.len() as u64).to_be_bytes());
        hash.update(entry.path.as_bytes());
        if let Some(reason) = entry.failure {
            hash.update(reason.reason().as_bytes());
        }
        match (entry.size, entry.modified) {
            (Some(size), Some(modified)) => {
                let time = modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| DocError::Invalid)?;
                hash.update([1]);
                hash.update(size.to_be_bytes());
                hash.update(time.as_secs().to_be_bytes());
                hash.update(time.subsec_nanos().to_be_bytes());
            }
            (None, None) => hash.update([0]),
            _ => return Err(DocError::Invalid),
        }
    }
    Ok(hex::encode(hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_files_and_download_artifacts_have_distinct_skip_reasons() {
        let entry = |path: &str, size| FolderEntry {
            path: path.into(),
            size: Some(size),
            modified: Some(std::time::UNIX_EPOCH),
            failure: None,
        };
        assert_eq!(
            skip_reason(&entry("empty.md", 0), 100),
            Some(DocError::Empty)
        );
        assert_eq!(
            skip_reason(&entry("report.md.part", 0), 100),
            Some(DocError::Temporary)
        );
        assert_eq!(
            skip_reason(&entry("large.pdf", 101), 100),
            Some(DocError::TooLarge)
        );
        assert_eq!(
            skip_reason(&entry("notes.bin", 1), 100),
            Some(DocError::UnsupportedMedia)
        );
        assert_eq!(skip_reason(&entry("notes.md", 1), 100), None);
    }

    #[test]
    fn empty_and_partial_files_are_not_opened_for_content() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("source")).unwrap();
        std::fs::write(temp.path().join("source/empty.md"), []).unwrap();
        std::fs::write(temp.path().join("source/waiting.md.part"), b"partial").unwrap();
        let root = FolderRoot::open(temp.path(), "source").unwrap();
        assert_eq!(root.read_bounded("empty.md", 100), Err(DocError::Empty));
        assert_eq!(
            root.read_bounded("waiting.md.part", 100),
            Err(DocError::Temporary)
        );
    }

    #[test]
    fn traversal_and_absolute_names_are_rejected() {
        for value in [
            "../secret",
            "/absolute",
            "x/../secret",
            "C:/secret",
            "a\\b",
            "",
            "a//b",
            "a/./b",
        ] {
            assert_eq!(relative(value), Err(DocError::OutOfScope), "{value:?}");
        }
        assert!(relative("folder/report.md").is_ok());
    }

    #[test]
    fn skips_hidden_and_temporary_files_at_any_depth() {
        for name in [
            ".DS_Store",
            "dir/.private/file.txt",
            "~$draft.docx",
            "dir/.~lock.a#",
            "a.TMP",
            "desktop.ini",
            "Thumbs.db",
            "file.pdf.partial",
            "x.crdownload",
        ] {
            assert!(temporary(name), "{name}");
        }
        assert!(!temporary("reports/final.pdf"));
    }

    #[test]
    fn only_known_extraction_types_are_selected() {
        assert_eq!(media_type("report.PDF"), Some("application/pdf"));
        assert_eq!(media_type("docs/report.md"), Some("text/markdown"));
        assert_eq!(media_type("report.json"), Some("application/json"));
        assert_eq!(media_type("report.jsonl"), Some("application/x-ndjson"));
        assert_eq!(media_type("report.yaml"), Some("application/yaml"));
        assert_eq!(
            media_type("draft.docx"),
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        );
        assert_eq!(media_type("script.exe"), None);
        assert_eq!(media_type("no-extension"), None);
    }

    #[test]
    fn scope_changes_with_asset_folder_and_class() {
        assert_eq!(
            scope_id("docs", "files", "readers").unwrap(),
            "folder:5a2ec5ed1bffc0b3297c0966c7583a85c403ea14472797273f176e044014ded5"
        );
        let first = scope_id("asset", "documents", "readers").unwrap();
        assert_eq!(first, scope_id("asset", "documents", "readers").unwrap());
        assert_ne!(first, scope_id("other", "documents", "readers").unwrap());
        assert_ne!(first, scope_id("asset", "other", "readers").unwrap());
        assert_ne!(first, scope_id("asset", "documents", "restricted").unwrap());
        assert!(scope_id("asset", "../outside", "readers").is_err());
    }

    #[test]
    fn content_version_is_a_sha256_of_bytes() {
        assert_eq!(
            content_version(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(content_version(b"abc"), content_version(b"abd"));
    }

    #[test]
    fn includes_and_excludes_are_recursive_and_fail_closed() {
        let include = vec!["**/*.pdf".to_owned()];
        let exclude = vec!["drafts/**".to_owned()];
        assert!(selected("report.pdf", &include, &exclude).unwrap());
        assert!(selected("nested/report.pdf", &include, &exclude).unwrap());
        assert!(!selected("drafts/report.pdf", &include, &exclude).unwrap());
        assert!(!selected("nested/report.txt", &include, &exclude).unwrap());
        assert_eq!(
            selected("report.pdf", &["../*".into()], &[]),
            Err(DocError::Invalid)
        );
    }

    #[test]
    fn reads_under_root_and_enforces_size_limit() {
        let base = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("source")).unwrap();
        std::fs::write(base.path().join("source").join("doc.txt"), b"fictional").unwrap();
        let root = FolderRoot::open(base.path(), "source").unwrap();
        assert_eq!(root.read_bounded("doc.txt", 16).unwrap(), b"fictional");
        assert_eq!(root.read_bounded("doc.txt", 2), Err(DocError::TooLarge));
        assert_eq!(
            root.read_bounded("../doc.txt", 16),
            Err(DocError::OutOfScope)
        );
    }

    #[cfg(unix)]
    #[test]
    fn character_devices_are_refused_without_opening_them() {
        let root = FolderRoot::open(std::path::Path::new("/"), "dev").unwrap();
        assert!(!root.is_regular("null").unwrap());
        assert_eq!(root.read_bounded("null", 1024), Err(DocError::OutOfScope));
    }

    #[cfg(unix)]
    #[test]
    fn named_pipes_are_refused_without_opening_them() {
        let base = tempfile::tempdir().unwrap();
        let source = base.path().join("source");
        std::fs::create_dir(&source).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(source.join("pipe.txt"))
            .status()
            .unwrap()
            .success());
        let root = FolderRoot::open(base.path(), "source").unwrap();
        assert!(!root.is_regular("pipe.txt").unwrap());
        assert_eq!(
            root.read_bounded("pipe.txt", 1024),
            Err(DocError::OutOfScope)
        );
    }

    #[test]
    fn snapshot_is_recursive_and_sorted() {
        let base = tempfile::tempdir().unwrap();
        let source = base.path().join("source");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("z.txt"), b"z").unwrap();
        std::fs::write(source.join("nested").join("a.txt"), b"a").unwrap();
        std::fs::write(source.join(".temporary"), b"ignored").unwrap();
        let root = FolderRoot::open(base.path(), "source").unwrap();
        let entries = root.snapshot().unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|item| item.path.as_str())
                .collect::<Vec<_>>(),
            [".temporary", "nested/a.txt", "z.txt"]
        );
        assert_eq!(entries[0].size, None);
        assert_eq!(entries[1].size, Some(1));
        let fingerprint = snapshot_fingerprint(&entries).unwrap();
        let mut reordered = entries.clone();
        reordered.reverse();
        assert_eq!(fingerprint, snapshot_fingerprint(&reordered).unwrap());
        reordered[0].size = Some(20);
        assert_ne!(fingerprint, snapshot_fingerprint(&reordered).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn source_symlink_cannot_escape_base() {
        use std::os::unix::fs::symlink;
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), base.path().join("escape")).unwrap();
        assert!(matches!(
            FolderRoot::open(base.path(), "escape"),
            Err(DocError::OutOfScope)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn source_junction_cannot_escape_base() {
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(base.path().join("escape"))
            .arg(outside.path())
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "junction creation failed");
        assert!(matches!(
            FolderRoot::open(base.path(), "escape"),
            Err(DocError::OutOfScope)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn nested_junction_cannot_reach_outside_source() {
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("source")).unwrap();
        std::fs::write(outside.path().join("report.txt"), b"fictional").unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(base.path().join("source").join("escape"))
            .arg(outside.path())
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "junction creation failed");
        let root = FolderRoot::open(base.path(), "source").unwrap();
        assert!(root.is_regular("escape/report.txt").is_err());
    }
}
