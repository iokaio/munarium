// SPDX-License-Identifier: Apache-2.0
//! Read-only Dropbox API v2 document source.

#![forbid(unsafe_code)]

use std::{fmt, path::PathBuf, sync::atomic::AtomicBool};

use async_trait::async_trait;
use munarium_matrix_docsource::{
    AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocError, DocLimits,
    DocPosture, DocumentListing, DocumentRef, DocumentSource, DocumentSyncPage, FetchedDocument,
    KnownDocument, KnownDocumentLookup, LogicalPath, Result,
};
use munarium_matrix_types::{document_sources::DocumentConnector, DocumentSourceDoc};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

mod acl;
mod api;
mod changes;
mod content;
mod position;
#[cfg(test)]
mod tests;

use api::{Api, Endpoints, Route, PROBE_TIMEOUT};

/// A reference to credential material in the Matrix process environment or
/// in an operator-provisioned local file. The value is resolved on refresh.
#[derive(Clone)]
pub enum SecretRef {
    Env(String),
    File(PathBuf),
    #[cfg(test)]
    Fixture(String),
}

impl fmt::Debug for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretRef([redacted])")
    }
}

impl SecretRef {
    pub fn parse(reference: &str) -> Result<Self> {
        let reference = reference.trim();
        if let Some(path) = reference.strip_prefix("file:") {
            if path.is_empty() || path.contains(['\0', '\n', '\r', '=', '?', '#']) {
                return Err(DocError::Invalid);
            }
            return Ok(Self::File(path.into()));
        }

        let explicit_env = reference.strip_prefix("env:");
        let name = explicit_env.unwrap_or(reference);
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || name.starts_with("eyJ")
            || name.starts_with("sk-")
        {
            return Err(DocError::Invalid);
        }
        let variable = match explicit_env {
            Some(name) => name.to_owned(),
            None => format!(
                "MUNARIUM_MATRIX_SECRET_{}",
                name.to_ascii_uppercase().replace('-', "_")
            ),
        };
        Ok(Self::Env(variable))
    }

    async fn resolve(&self) -> Result<String> {
        match self {
            Self::Env(name) => std::env::var(name).ok(),
            Self::File(path) => tokio::fs::read_to_string(path)
                .await
                .ok()
                .map(|s| s.trim().to_owned()),
            #[cfg(test)]
            Self::Fixture(value) => Some(value.clone()),
        }
        .filter(|value| !value.is_empty())
        .ok_or(DocError::Denied)
    }
}

#[derive(Clone, Debug)]
pub struct DropboxCredentials {
    pub app_key: SecretRef,
    pub app_secret: SecretRef,
    pub refresh_token: SecretRef,
}

#[derive(Clone, Debug)]
pub enum DropboxRoot {
    /// The selected account's expected home namespace ID.
    Home(String),
    /// The selected account's expected root namespace ID (including a team space).
    Root(String),
    /// An explicit accessible namespace ID, for example a team-folder namespace.
    Namespace(String),
}

impl DropboxRoot {
    fn binding(&self) -> (&'static str, &str) {
        match self {
            Self::Home(id) => ("home", id),
            Self::Root(id) => ("root", id),
            Self::Namespace(id) => ("namespace_id", id),
        }
    }
}

#[derive(Clone, Debug)]
pub enum DropboxSelection {
    User(String),
    Admin(String),
}

impl DropboxSelection {
    fn member_id(&self) -> &str {
        match self {
            Self::User(id) | Self::Admin(id) => id,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DropboxConfig {
    pub credentials: DropboxCredentials,
    pub account_id: String,
    /// Required for a Dropbox Business account, including a user-linked app.
    pub team_id: Option<String>,
    /// Set only with a team-linked app. The ID is a Dropbox team member ID.
    pub selection: Option<DropboxSelection>,
    pub root: DropboxRoot,
    /// Absolute folder path relative to the root, or empty for the entire root.
    pub folder_path: String,
    pub allow_hosts: Vec<String>,
}

impl DropboxConfig {
    pub fn from_asset(asset: &DocumentSourceDoc) -> Result<Self> {
        let spec = &asset.spec;
        if spec.connector != DocumentConnector::Dropbox || spec.source_class.is_some() {
            return Err(DocError::Invalid);
        }
        let settings = &spec.connection.settings;
        let credentials = &spec.connection.credential_refs;
        if settings.keys().any(|key| {
            !matches!(
                key.as_str(),
                "accountId"
                    | "teamId"
                    | "selectUser"
                    | "selectAdmin"
                    | "rootMode"
                    | "namespaceId"
                    | "folderPath"
            )
        }) || credentials
            .keys()
            .any(|key| !matches!(key.as_str(), "appKey" | "appSecret" | "refreshToken"))
        {
            return Err(DocError::Invalid);
        }
        let required = |key| settings.get(key).cloned().ok_or(DocError::Invalid);
        let secret = |key| {
            let reference = credentials.get(key).ok_or(DocError::Denied)?;
            SecretRef::parse(reference)
        };
        let namespace = required("namespaceId")?;
        let root = match required("rootMode")?.as_str() {
            "home" => DropboxRoot::Home(namespace),
            "root" => DropboxRoot::Root(namespace),
            "namespace_id" => DropboxRoot::Namespace(namespace),
            _ => return Err(DocError::Invalid),
        };
        let selection = match (settings.get("selectUser"), settings.get("selectAdmin")) {
            (Some(id), None) => Some(DropboxSelection::User(id.clone())),
            (None, Some(id)) => Some(DropboxSelection::Admin(id.clone())),
            (None, None) => None,
            (Some(_), Some(_)) => return Err(DocError::Invalid),
        };
        Ok(Self {
            credentials: DropboxCredentials {
                app_key: secret("appKey")?,
                app_secret: secret("appSecret")?,
                refresh_token: secret("refreshToken")?,
            },
            account_id: required("accountId")?,
            team_id: settings.get("teamId").cloned(),
            selection,
            root,
            folder_path: settings.get("folderPath").cloned().unwrap_or_default(),
            allow_hosts: spec.egress.allow_hosts.clone(),
        })
    }
}

pub struct DropboxSource {
    api: Api,
    folder_path: String,
    scope: String,
    account_id: String,
    pass_opened: AtomicBool,
}

impl fmt::Debug for DropboxSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropboxSource").finish_non_exhaustive()
    }
}

impl DropboxSource {
    pub fn from_asset(asset: &DocumentSourceDoc) -> Result<Self> {
        let source = Self::new(DropboxConfig::from_asset(asset)?)?;
        if source.scope_id() != asset.spec.scope.id {
            return Err(DocError::OutOfScope);
        }
        Ok(source)
    }

    pub fn new(config: DropboxConfig) -> Result<Self> {
        Self::with_endpoints(
            config,
            Endpoints {
                rpc: "https://api.dropboxapi.com/"
                    .parse()
                    .map_err(|_| DocError::Invalid)?,
                content: "https://content.dropboxapi.com/"
                    .parse()
                    .map_err(|_| DocError::Invalid)?,
            },
        )
    }

    /// Identifier for the configured scope. Probe verifies it against Dropbox
    /// before the source is used.
    pub fn scope_id(&self) -> &str {
        &self.scope
    }

    fn with_endpoints(mut config: DropboxConfig, endpoints: Endpoints) -> Result<Self> {
        if config.folder_path == "/" {
            config.folder_path.clear();
        }
        if !config.folder_path.is_empty() {
            validate_absolute_path(&config.folder_path)?;
        }
        let folder_path = config.folder_path.to_lowercase();
        let (root_mode, namespace) = config.root.binding();
        if !qualified_id(&config.account_id, "dbid:")
            || config
                .team_id
                .as_ref()
                .is_some_and(|id| !qualified_id(id, "dbtid:"))
            || config.selection.as_ref().is_some_and(|selection| {
                config.team_id.is_none() || !qualified_id(selection.member_id(), "dbmid:")
            })
            || namespace.is_empty()
            || !namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
        {
            return Err(DocError::Invalid);
        }
        let selection = config.selection.as_ref().map(|selection| match selection {
            DropboxSelection::User(id) => ("user", id),
            DropboxSelection::Admin(id) => ("admin", id),
        });
        let binding = json!([
            config.account_id,
            config.team_id,
            selection,
            root_mode,
            namespace,
            folder_path,
            endpoints.rpc.origin().ascii_serialization(),
            endpoints.content.origin().ascii_serialization()
        ]);
        let scope = format!(
            "dropbox:{}",
            hex::encode(Sha256::digest(binding.to_string().as_bytes()))
        );
        let account_id = config.account_id.clone();
        let api = Api::new(config, endpoints)?;
        Ok(Self {
            api,
            folder_path,
            scope,
            account_id,
            pass_opened: AtomicBool::new(false),
        })
    }

    fn logical_path(&self, path: &str) -> Result<LogicalPath> {
        validate_absolute_path(path)?;
        let relative = path
            .strip_prefix(&self.folder_path)
            .and_then(|path| path.strip_prefix('/'))
            .ok_or(DocError::OutOfScope)?;
        LogicalPath::new(relative)
    }

    fn full_path(&self, path: &LogicalPath) -> Result<String> {
        let full = format!("{}/{}", self.folder_path, path.as_str());
        validate_absolute_path(&full)?;
        Ok(full)
    }
}

fn validate_absolute_path(path: &str) -> Result<()> {
    let relative = path.strip_prefix('/').ok_or(DocError::Invalid)?;
    if relative.contains('\\')
        || relative.chars().any(char::is_control)
        || relative
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(DocError::Invalid);
    }
    Ok(())
}

fn qualified_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn file_id(value: &str) -> bool {
    value
        .strip_prefix("id:")
        .is_some_and(|id| !id.is_empty() && !id.chars().any(char::is_control))
}

#[async_trait]
impl DocumentSource for DropboxSource {
    fn kind(&self) -> &'static str {
        "dropbox"
    }

    fn connector_version(&self) -> &'static str {
        "1"
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FeedWithDeletions,
            acl_support: AclSupport::Inherited,
            native_export: true,
            version_pinning: true,
        }
    }

    async fn probe(&self) -> Result<DocPosture> {
        let deadline = Instant::now() + PROBE_TIMEOUT;
        // Exercise the configured Path-Root as well as authentication.
        let _: changes::Listing = tokio::time::timeout_at(
            deadline,
            self.api.rpc(
                Route::List,
                json!({"path": self.folder_path, "limit": 1}),
                deadline,
            ),
        )
        .await
        .map_err(|_| DocError::Unavailable)??;
        Ok(DocPosture {
            identity: self.account_id.clone(),
            granted_scopes: self.api.scopes.clone(),
            read_only_proven: true,
            warning: None,
        })
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        Ok(self
            .list_page(cursor, limits, &mut NoKnownDocuments)
            .await?
            .page)
    }

    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        Ok(self
            .list_sync_page(cursor, limits, known)
            .await?
            .listing
            .listing)
    }

    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        let deadline = Instant::now()
            .checked_add(limits.timeout)
            .ok_or(DocError::Invalid)?;
        tokio::time::timeout_at(
            deadline,
            self.list_work(cursor, limits.max_items, known, deadline),
        )
        .await
        .map_err(|_| DocError::Unavailable)?
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        let deadline = Instant::now()
            .checked_add(limits.timeout)
            .ok_or(DocError::Invalid)?;
        tokio::time::timeout_at(deadline, self.content(item, limits.max_bytes, deadline))
            .await
            .map_err(|_| DocError::Unavailable)?
    }
}

struct NoKnownDocuments;

#[async_trait]
impl KnownDocumentLookup for NoKnownDocuments {
    async fn lookup(&mut self, _: &str) -> Result<Option<KnownDocument>> {
        Ok(None)
    }
}
