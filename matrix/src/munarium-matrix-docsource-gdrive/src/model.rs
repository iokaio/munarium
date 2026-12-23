// SPDX-License-Identifier: Apache-2.0

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use md5::Md5;
use munarium_matrix_docsource::{DocError, DocSkip, PrincipalKind, ReadPrincipal, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const FOLDER: &str = "application/vnd.google-apps.folder";
pub(crate) const FILE_FIELDS: &str =
    "id,name,mimeType,parents,driveId,trashed,version,headRevisionId,md5Checksum,sha256Checksum,size,modifiedTime,inheritedPermissionsDisabled,capabilities(canDownload,canListChildren)";
pub(crate) const PERMISSION_FIELDS: &str =
    "nextPageToken,permissions(id,type,role,emailAddress,allowFileDiscovery,domain,deleted,view,expirationTime,pendingOwner,permissionDetails(inherited,inheritedFrom,permissionType,role))";
pub(crate) const EXPORT_LIMIT: u64 = 10 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct About {
    pub user: Option<User>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct User {
    pub permission_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartPage {
    pub start_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilePage {
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub incomplete_search: bool,
    #[serde(default)]
    pub files: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeedPage {
    pub next_page_token: Option<String>,
    pub new_start_page_token: Option<String>,
    #[serde(default)]
    pub changes: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    #[serde(default)]
    pub change_type: String,
    pub file_id: Option<String>,
    pub drive_id: Option<String>,
    #[serde(default)]
    pub removed: bool,
    pub file: Option<File>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct File {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    pub parents: Option<Vec<String>>,
    pub drive_id: Option<String>,
    #[serde(default)]
    pub trashed: bool,
    pub version: Option<String>,
    pub head_revision_id: Option<String>,
    pub md5_checksum: Option<String>,
    pub sha256_checksum: Option<String>,
    pub size: Option<String>,
    pub modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub inherited_permissions_disabled: bool,
    pub capabilities: Option<Capabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Capabilities {
    pub can_download: Option<bool>,
    pub can_list_children: Option<bool>,
}

impl File {
    pub fn version(&self) -> Result<String> {
        let revision = self
            .head_revision_id
            .as_deref()
            .map(|id| check_opaque_id(id).map(|()| URL_SAFE_NO_PAD.encode(id)))
            .transpose()?;
        if !self.mime_type.starts_with("application/vnd.google-apps.") {
            let (algorithm, digest) = self.digest()?;
            return Ok(format!(
                "blob:{}:{algorithm}:{}",
                revision.as_deref().unwrap_or_default(),
                digest.to_ascii_lowercase()
            ));
        }
        let version = self
            .version
            .as_ref()
            .filter(|s| s.parse::<u64>().is_ok())
            .ok_or(DocError::Invalid)?;
        if let Some(revision) = revision {
            return Ok(format!("{version}:{revision}"));
        }
        Ok(version.clone())
    }

    pub fn size(&self) -> Result<Option<u64>> {
        self.size
            .as_ref()
            .map(|s| s.parse().map_err(|_| DocError::Invalid))
            .transpose()
    }

    pub fn download_denied(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|caps| caps.can_download == Some(false))
    }

    pub fn listing_denied(&self) -> bool {
        match self
            .capabilities
            .as_ref()
            .and_then(|caps| caps.can_list_children)
        {
            Some(can_list) => !can_list,
            None => self.inherited_permissions_disabled,
        }
    }

    fn digest(&self) -> Result<(&'static str, &str)> {
        let (algorithm, digest, length) = match (&self.sha256_checksum, &self.md5_checksum) {
            (Some(digest), _) => ("sha256", digest.as_str(), 64),
            (None, Some(digest)) => ("md5", digest.as_str(), 32),
            _ => return Err(DocError::VersionChanged),
        };
        if digest.len() != length || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(DocError::VersionChanged);
        }
        Ok((algorithm, digest))
    }

    pub fn check_digest(&self, bytes: &[u8]) -> Result<()> {
        let (algorithm, expected) = self.digest()?;
        let observed = if algorithm == "sha256" {
            hex::encode(Sha256::digest(bytes))
        } else {
            hex::encode(Md5::digest(bytes))
        };
        if expected.eq_ignore_ascii_case(&observed) {
            Ok(())
        } else {
            Err(DocError::VersionChanged)
        }
    }
}

pub(crate) fn export_type(media: &str) -> Result<Option<&'static str>> {
    let target = match media {
        "application/vnd.google-apps.document" => {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        }
        "application/vnd.google-apps.spreadsheet" => {
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        }
        "application/vnd.google-apps.presentation" => {
            "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        }
        native if native.starts_with("application/vnd.google-apps.") => {
            return Err(DocError::UnsupportedMedia)
        }
        binary if binary.contains('/') => return Ok(None),
        _ => return Err(DocError::Invalid),
    };
    Ok(Some(target))
}

pub(crate) fn check_id(id: &str) -> Result<()> {
    if matches!(id, "." | "..") {
        return Err(DocError::Invalid);
    }
    check_opaque_id(id)
}

pub(crate) fn check_opaque_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 1024 || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(DocError::Invalid);
    }
    Ok(())
}

pub(crate) fn decode_row<T: DeserializeOwned>(
    row: Value,
    id_field: &str,
) -> std::result::Result<T, DocSkip> {
    let id = row
        .get(id_field)
        .and_then(Value::as_str)
        .filter(|id| check_id(id).is_ok())
        .map(str::to_owned);
    serde_json::from_value(row).map_err(|_| DocSkip {
        id,
        reason: DocError::Invalid,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionPage {
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub permissions: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Permission {
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    role: String,
    email_address: Option<String>,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    pending_owner: bool,
    allow_file_discovery: Option<bool>,
    domain: Option<String>,
    view: Option<String>,
    expiration_time: Option<DateTime<Utc>>,
    #[serde(default)]
    permission_details: Vec<PermissionDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionDetail {
    permission_type: Option<PermissionType>,
    #[serde(default)]
    role: String,
    #[serde(default)]
    inherited: bool,
    inherited_from: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum PermissionType {
    File,
    Member,
}

fn read_role(role: &str) -> bool {
    matches!(
        role,
        "owner" | "organizer" | "fileOrganizer" | "writer" | "commenter" | "reader"
    )
}

impl Permission {
    pub fn principal(self, now: DateTime<Utc>, shared: bool) -> Result<Option<ReadPrincipal>> {
        if self.deleted || self.view.is_some() || self.expiration_time.is_some_and(|end| end <= now)
        {
            return Ok(None);
        }
        if !read_role(&self.role)
            || (shared && self.role == "owner")
            || (self.pending_owner && (shared || self.kind != "user" || self.role == "owner"))
        {
            return Err(DocError::Invalid);
        }
        if !self.permission_details.is_empty() {
            let mut effective_read = false;
            for detail in &self.permission_details {
                if detail.inherited {
                    if let Some(parent) = &detail.inherited_from {
                        check_opaque_id(parent)?;
                    }
                }
                // A member detail describes a shared-drive grant, which is
                // effective only on an item returned from that drive.
                if matches!(detail.permission_type, Some(PermissionType::Member)) && !shared {
                    return Err(DocError::Invalid);
                }
                effective_read |= read_role(&detail.role)
                    && !((self.pending_owner || shared) && detail.role == "owner");
            }
            if !effective_read {
                return Err(DocError::Invalid);
            }
        }
        let (kind, id) = match self.kind.as_str() {
            kind @ ("user" | "group") => {
                let id = match self.email_address {
                    Some(email) if !email.is_empty() => {
                        check_opaque_id(&email)?;
                        if !email.split_once('@').is_some_and(|(user, domain)| {
                            !user.is_empty() && !domain.is_empty() && !domain.contains('@')
                        }) {
                            return Err(DocError::Invalid);
                        }
                        email.to_ascii_lowercase()
                    }
                    _ => {
                        check_opaque_id(&self.id)?;
                        self.id
                    }
                };
                let kind = if kind == "user" {
                    PrincipalKind::User
                } else {
                    PrincipalKind::Group
                };
                (kind, id)
            }
            "anyone" => {
                check_opaque_id(&self.id)?;
                if self.allow_file_discovery == Some(true) {
                    (PrincipalKind::Anyone, self.id)
                } else {
                    (PrincipalKind::Link, format!("anyone:{}", self.id))
                }
            }
            "domain" if self.allow_file_discovery != Some(true) => {
                let domain = self
                    .domain
                    .filter(|domain| {
                        !domain.is_empty()
                            && domain.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')
                            })
                    })
                    .ok_or(DocError::Invalid)?;
                (
                    PrincipalKind::Link,
                    format!("domain:{}", domain.to_ascii_lowercase()),
                )
            }
            // The foundation has no principal kind for a discoverable domain grant.
            "domain" => return Err(DocError::UnsupportedMedia),
            _ => return Err(DocError::Invalid),
        };
        Ok(Some(ReadPrincipal { kind, id }))
    }
}
