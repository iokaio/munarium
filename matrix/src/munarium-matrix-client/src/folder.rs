// SPDX-License-Identifier: Apache-2.0
//! Typed folder-source authoring for Matrix's asset endpoint.

use sha2::{Digest, Sha256};

use crate::{ClientError, Result};

/// Default per-file limit used by the other Matrix client builders.
pub const DEFAULT_FOLDER_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Formats recognized by the folder connector; Server must also support them.
pub const DEFAULT_FOLDER_MEDIA_TYPES: &[&str] = &[
    "text/plain",
    "text/markdown",
    "text/html",
    "text/csv",
    "application/json",
    "application/x-ndjson",
    "application/yaml",
    "application/xml",
    "application/pdf",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
];

/// Ingest target bound to a Server-configured authorization class.
/// Server owns the class's access level, compartments and tenant.
#[derive(Debug, Clone)]
pub struct FolderTarget {
    pub label: String,
    pub path_prefix: String,
    pub principal: String,
    pub credential_ref: String,
}

/// A folder asset, suitable for create or update via `Client::apply`.
#[derive(Debug, Clone)]
pub struct FolderSource {
    pub name: String,
    pub version: u32,
    pub path: String,
    pub source_class: String,
    pub target: FolderTarget,
    pub max_bytes: u64,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub media_types: Vec<String>,
}

/// Derive the service scope without including an absolute host path.
pub fn scope_id(name: &str, path: &str, source_class: &str) -> Result<String> {
    if name.is_empty()
        || source_class.is_empty()
        || name
            .chars()
            .chain(source_class.chars())
            .any(char::is_control)
        || path.is_empty()
        || path.contains(['\\', '\0', ':'])
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(ClientError::Malformed(
            "invalid folder source name, path or class".into(),
        ));
    }
    let mut hash = Sha256::new();
    hash.update(b"matrix-document-folder-scope@1\0");
    for value in [name, path, source_class] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    Ok(format!("folder:{}", hex::encode(hash.finalize())))
}

impl FolderSource {
    /// Create an asset with the same defaults as the other Matrix clients.
    pub fn new(
        name: impl Into<String>,
        version: u32,
        path: impl Into<String>,
        source_class: impl Into<String>,
        target: FolderTarget,
    ) -> Self {
        Self {
            name: name.into(),
            version,
            path: path.into(),
            source_class: source_class.into(),
            target,
            max_bytes: DEFAULT_FOLDER_MAX_BYTES,
            include: Vec::new(),
            exclude: Vec::new(),
            media_types: DEFAULT_FOLDER_MEDIA_TYPES
                .iter()
                .map(|media| (*media).to_owned())
                .collect(),
        }
    }

    /// Return JSON accepted by Matrix's YAML asset endpoint.
    pub fn to_json(&self) -> Result<String> {
        if self.version == 0
            || !(1..=munarium_matrix_types::document_sources::MAX_DOCUMENT_BYTES)
                .contains(&self.max_bytes)
        {
            return Err(ClientError::Malformed(
                "folder version or maximum size is out of range".into(),
            ));
        }
        let scope = scope_id(&self.name, &self.path, &self.source_class)?;
        let value = serde_json::json!({
            "apiVersion": "munarium.ioka.io/v1", "kind": "DocumentSource",
            "metadata": {"name": self.name, "version": self.version},
            "spec": {
                "connector": "folder", "connection": {"settings": {"path": self.path}},
                "egress": {"allowHosts": []},
                "scope": {"id": scope, "include": self.include, "exclude": self.exclude, "mediaTypes": self.media_types},
                "maxBytes": self.max_bytes,
                "serverTargets": {(&self.source_class): {
                    "label": self.target.label, "pathPrefix": self.target.path_prefix,
                    "principal": self.target.principal, "credentialRef": self.target.credential_ref
                }},
                "sourceClass": self.source_class, "unmapped": "skip"
            }
        });
        Ok(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_asset_parses_and_scope_matches_the_service() {
        assert_eq!(
            scope_id("docs", "files", "readers").unwrap(),
            "folder:5a2ec5ed1bffc0b3297c0966c7583a85c403ea14472797273f176e044014ded5"
        );
        assert!(scope_id("docs", "../outside", "readers").is_err());
        let source = FolderSource {
            name: "docs".into(),
            version: 2,
            path: "files".into(),
            source_class: "readers".into(),
            target: FolderTarget {
                label: "fictional".into(),
                path_prefix: "uploads/readers".into(),
                principal: "loader".into(),
                credential_ref: "env:INGEST".into(),
            },
            max_bytes: 4096,
            include: vec!["**/*.txt".into()],
            exclude: vec!["private/**".into()],
            media_types: vec!["text/plain".into()],
        };
        let parsed = munarium_matrix_types::parse_asset(&source.to_json().unwrap()).unwrap();
        assert!(parsed.validate().is_empty(), "{:?}", parsed.validate());
    }

    #[test]
    fn defaults_and_size_limits_match_the_service() {
        let target = FolderTarget {
            label: "fictional".into(),
            path_prefix: "uploads/readers".into(),
            principal: "loader".into(),
            credential_ref: "env:INGEST".into(),
        };
        let mut source = FolderSource::new("docs", 1, "files", "readers", target);
        assert_eq!(source.max_bytes, 8 * 1024 * 1024);
        assert_eq!(source.media_types.len(), 10);
        assert!(source.to_json().is_ok());
        source.max_bytes = 0;
        assert!(source.to_json().is_err());
        source.max_bytes = munarium_matrix_types::document_sources::MAX_DOCUMENT_BYTES + 1;
        assert!(source.to_json().is_err());
    }
}
