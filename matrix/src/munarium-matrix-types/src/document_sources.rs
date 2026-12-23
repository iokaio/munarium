// SPDX-License-Identifier: Apache-2.0
//! Asset grammar for read-only binary document sources.

use std::collections::BTreeMap;
use std::fmt;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::assets::Metadata;

pub mod confluence;

pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocumentConnector {
    Sharepoint,
    Onedrive,
    Gdrive,
    Box,
    Dropbox,
    Confluence,
    Azblob,
    S3,
    Gcs,
    Folder,
}

impl DocumentConnector {
    pub(crate) fn requires_source_class(self) -> bool {
        matches!(self, Self::Azblob | Self::S3 | Self::Gcs | Self::Folder)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sharepoint => "sharepoint",
            Self::Onedrive => "onedrive",
            Self::Gdrive => "gdrive",
            Self::Box => "box",
            Self::Dropbox => "dropbox",
            Self::Confluence => "confluence",
            Self::Azblob => "azblob",
            Self::S3 => "s3",
            Self::Gcs => "gcs",
            Self::Folder => "folder",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentSourceDoc {
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    pub spec: DocumentSourceSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentSourceSpec {
    pub connector: DocumentConnector,
    pub connection: DocumentConnection,
    pub egress: DocumentEgress,
    pub scope: DocumentScope,
    pub max_bytes: u64,
    /// The per-class Server destination. Path prefixes are required because
    /// the bulk session label is operational metadata, not a binding.
    pub server_targets: BTreeMap<String, DocumentUploadTarget>,
    /// Operator-selected Server class for a connector that has no ACL support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_class: Option<String>,
    /// Keys are stable source identities prefixed with `user:` or `group:`.
    #[serde(default)]
    pub acl_mapping: BTreeMap<String, String>,
    pub unmapped: UnmappedPrincipal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentEgress {
    pub allow_hosts: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentConnection {
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub credential_refs: BTreeMap<String, String>,
}

impl fmt::Debug for DocumentConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DocumentConnection").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentScope {
    /// Independently verified vendor namespace, including tenant/site/account.
    pub id: String,
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    pub media_types: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentUploadTarget {
    pub label: String,
    pub path_prefix: String,
    pub principal: String,
    pub credential_ref: String,
}

impl fmt::Debug for DocumentUploadTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DocumentUploadTarget")
            .field("label", &self.label)
            .field("path_prefix", &self.path_prefix)
            .field("principal", &self.principal)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnmappedPrincipal {
    Skip,
}

/// Compile the asset's case-sensitive path globs. A segment `**` matches
/// zero or more segments. Other segments support `*` and `?`.
pub fn compile_document_glob(pattern: &str) -> Option<Regex> {
    if pattern.len() > 1024 || pattern.contains(['\\', '\0', '[', ']', '{', '}']) {
        return None;
    }
    let mut compiled = String::from(r"\A");
    let mut segments = pattern.split('/').peekable();
    while let Some(segment) = segments.next() {
        match segment {
            "" | "." | ".." => return None,
            "**" if segments.peek().is_none() => compiled.push_str("(?s:.*)"),
            "**" => compiled.push_str("(?:[^/]+/)*"),
            other => {
                if other.contains("**") {
                    return None;
                }
                for character in other.chars() {
                    match character {
                        '*' => compiled.push_str("[^/]*"),
                        '?' => compiled.push_str("[^/]"),
                        literal => compiled.push_str(&regex::escape(&literal.to_string())),
                    }
                }
                if segments.peek().is_some() {
                    compiled.push('/');
                }
            }
        }
    }
    compiled.push_str(r"\z");
    Regex::new(&compiled).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_asset, Asset};

    const SOURCE: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: manuals, version: 1}
spec:
  connector: onedrive
  connection:
    settings: {baseUrl: "https://example.com"}
    credentialRefs: {clientSecret: env:DOCSRC_SECRET}
  egress: {allowHosts: [example.com]}
  scope:
    id: example-tenant/example-site
    include: ["**/*.pdf"]
    exclude: ["drafts/**"]
    mediaTypes: [application/pdf]
  maxBytes: 1000
  serverTargets:
    readers: {label: manuals, pathPrefix: ingest/readers, principal: docs-loader, credentialRef: env:DOCSRC_INGEST}
  aclMapping: {"group:example-readers": readers}
  unmapped: skip
"#;

    #[test]
    fn accepts_the_connector_grammar_and_scoped_patterns() {
        for connector in [
            "sharepoint",
            "onedrive",
            "gdrive",
            "box",
            "dropbox",
            "confluence",
            "azblob",
            "s3",
            "gcs",
        ] {
            let mut yaml = SOURCE.replace("onedrive", connector);
            if connector == "confluence" {
                yaml = yaml
                    .replace("baseUrl: \"https://example.com\"", "authMode: apiToken, hostname: example.atlassian.net, spaceKey: DOCS, identity: docs-reader")
                    .replace("clientSecret: env:DOCSRC_SECRET", "email: DOCSRC_EMAIL, token: DOCSRC_TOKEN")
                    .replace("allowHosts: [example.com]", "allowHosts: [example.atlassian.net]");
            }
            if matches!(connector, "azblob" | "s3" | "gcs") {
                yaml = yaml.replace(
                    "aclMapping: {\"group:example-readers\": readers}",
                    "sourceClass: readers",
                );
            }
            let parsed = parse_asset(&yaml).unwrap();
            assert!(parsed.validate().is_empty());
            let Asset::DocumentSource(source) = parsed else {
                unreachable!()
            };
            assert_eq!(source.spec.connector.as_str(), connector);
            let includes = compile_document_glob(&source.spec.scope.include[0]).unwrap();
            let excludes = compile_document_glob(&source.spec.scope.exclude[0]).unwrap();
            assert!(includes.is_match("report.pdf") && includes.is_match("a/b/report.pdf"));
            assert!(!includes.is_match("report.txt"));
            assert!(excludes.is_match("drafts/a/b/report.pdf"));
            assert!(!excludes.is_match("draftship/report.pdf"));
        }
    }

    #[test]
    fn validates_operator_class_bindings() {
        let yaml = SOURCE.replace("onedrive", "s3");
        for invalid in [
            yaml.clone(),
            yaml.replace("unmapped: skip", "sourceClass: readers\n  unmapped: skip"),
            yaml.replace(
                "aclMapping: {\"group:example-readers\": readers}",
                "sourceClass: unknown",
            ),
        ] {
            assert!(parse_asset(&invalid)
                .unwrap()
                .validate()
                .iter()
                .any(|finding| { finding.code == "document-source.source-class" }));
        }
    }

    #[test]
    fn folder_requires_a_confined_relative_path_and_source_class() {
        let yaml = SOURCE
            .replace("connector: onedrive", "connector: folder")
            .replace(
                "settings: {baseUrl: \"https://example.com\"}",
                "settings: {path: documents}",
            )
            .replace(
                "credentialRefs: {clientSecret: env:DOCSRC_SECRET}",
                "credentialRefs: {}",
            )
            .replace("allowHosts: [example.com]", "allowHosts: []")
            .replace(
                "aclMapping: {\"group:example-readers\": readers}",
                "sourceClass: readers",
            );
        assert!(parse_asset(&yaml).unwrap().validate().is_empty());
        for path in ["../outside", "/absolute", "C:/outside", "a/../b"] {
            let invalid = yaml.replace("path: documents", &format!("path: '{path}'"));
            assert!(parse_asset(&invalid)
                .unwrap()
                .validate()
                .iter()
                .any(|f| f.code == "document-source.folder"));
        }
        let no_class = yaml.replace("sourceClass: readers", "sourceClass: unknown");
        assert!(parse_asset(&no_class)
            .unwrap()
            .validate()
            .iter()
            .any(|f| f.code == "document-source.source-class"));
    }

    #[test]
    fn acl_connectors_require_a_mapping_and_refuse_source_class() {
        const MAPPING: &str = "  aclMapping: {\"group:example-readers\": readers}\n";
        for connector in [
            "sharepoint",
            "onedrive",
            "gdrive",
            "box",
            "dropbox",
            "confluence",
        ] {
            let yaml = SOURCE.replace("onedrive", connector);
            for (replacement, expected) in [
                ("  sourceClass: readers\n", "document-source.source-class"),
                ("", "document-source.acl-mapping"),
                ("  aclMapping: {}\n", "document-source.acl-mapping"),
            ] {
                let asset = parse_asset(&yaml.replace(MAPPING, replacement)).unwrap();
                let findings = asset.validate();
                assert!(
                    findings.iter().any(|finding| {
                        finding.code == expected && finding.message.contains(connector)
                    }),
                    "{findings:?}"
                );
            }
        }
    }

    #[test]
    fn rejects_bad_scope_media_limits_targets_and_credentials() {
        for (original, replacement, code) in [
            ("maxBytes: 1000", "maxBytes: 0", "document-source.max-bytes"),
            ("example-tenant/example-site", "''", "document-source.scope"),
            ("**/*.pdf", "a/../b", "document-source.glob"),
            (
                "application/pdf",
                "'application/*'",
                "document-source.media-types",
            ),
            (
                "allowHosts: [example.com]",
                "allowHosts: []",
                "document-source.egress",
            ),
            (
                "group:example-readers",
                "link:example-readers",
                "document-source.acl-mapping",
            ),
            (
                "ingest/readers",
                "evidence/readers",
                "document-source.targets",
            ),
            (
                "env:DOCSRC_SECRET",
                "'env:NAME=fictional-secret-marker'",
                "document-source.credential-ref",
            ),
            (
                "baseUrl: \"https://example.com\"",
                "password: fictional-secret-marker",
                "document-source.connection",
            ),
        ] {
            let result = parse_asset(&SOURCE.replace(original, replacement)).unwrap();
            let findings = result.validate();
            assert!(
                findings.iter().any(|finding| finding.code == code),
                "{findings:?}"
            );
            assert!(!format!("{result:?} {findings:?}").contains("fictional-secret-marker"));
        }
    }

    #[test]
    fn rejects_unmapped_fallbacks_and_unimplemented_kinds_without_echoing_values() {
        for (original, replacement) in [
            ("unmapped: skip", "unmapped: fictional-secret-marker"),
            ("connector: onedrive", "connector: notion"),
        ] {
            let err = parse_asset(&SOURCE.replace(original, replacement)).unwrap_err();
            assert!(!format!("{err:?} {err}").contains("fictional-secret-marker"));
        }
    }
}
