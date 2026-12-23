// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;
use uuid::Uuid;

use crate::{fingerprint, hashes::FileHashes};

#[derive(Deserialize)]
pub(crate) struct Collection<T> {
    pub(crate) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(crate) next: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    pub(crate) delta: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Drive {
    pub(crate) id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriveItem {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) size: Option<u64>,
    pub(crate) last_modified_date_time: Option<DateTime<Utc>>,
    pub(crate) parent_reference: Option<Parent>,
    #[serde(rename = "eTag")]
    pub(crate) etag: Option<String>,
    #[serde(rename = "cTag")]
    pub(crate) ctag: Option<String>,
    pub(crate) file: Option<File>,
    pub(crate) folder: Option<serde::de::IgnoredAny>,
    pub(crate) root: Option<serde::de::IgnoredAny>,
    pub(crate) deleted: Option<serde::de::IgnoredAny>,
    pub(crate) remote_item: Option<serde::de::IgnoredAny>,
    pub(crate) package: Option<serde::de::IgnoredAny>,
}

impl DriveItem {
    pub(crate) fn check_drive(&self, drive: &str) -> Result<()> {
        match self
            .parent_reference
            .as_ref()
            .and_then(|parent| parent.drive_id.as_deref())
        {
            Some(id) if id == drive => Ok(()),
            // The drive's root has no parent and is addressed by a route
            // already scoped to the drive.
            None if self.root.is_some() && self.folder.is_some() => Ok(()),
            _ => Err(DocError::OutOfScope),
        }
    }

    pub(crate) fn version(&self) -> Result<&str> {
        self.etag
            .as_deref()
            .or(self.ctag.as_deref())
            .filter(|tag| !tag.is_empty())
            .ok_or(DocError::VersionChanged)
    }

    pub(crate) fn media(&self) -> Result<&str> {
        if self.remote_item.is_some() || self.package.is_some() || self.folder.is_some() {
            return Err(DocError::UnsupportedMedia);
        }
        self.file
            .as_ref()
            .and_then(|file| file.mime_type.as_deref())
            .filter(|media| valid_media_type(media))
            .ok_or(DocError::UnsupportedMedia)
    }

    pub(crate) fn hashes(&self) -> Option<&FileHashes> {
        self.file.as_ref().and_then(|file| file.hashes.as_ref())
    }

    pub(crate) fn check_download_tag(&self, header: &str) -> Result<()> {
        let tags = [self.etag.as_deref(), self.ctag.as_deref()];
        if tags
            .into_iter()
            .flatten()
            .any(|tag| unquote_tag(tag) == unquote_tag(header))
        {
            return Ok(());
        }
        let Some(actual) = SharePointTag::parse(header) else {
            return Ok(());
        };
        for expected in tags.into_iter().flatten().filter_map(SharePointTag::parse) {
            if (actual.item, actual.content) == (expected.item, expected.content)
                && actual.revision != expected.revision
            {
                return Err(DocError::VersionChanged);
            }
        }
        Ok(())
    }
}

struct SharePointTag {
    item: Uuid,
    content: bool,
    revision: u64,
}

impl SharePointTag {
    fn parse(tag: &str) -> Option<Self> {
        let tag = unquote_tag(tag);
        let (id, revision) = tag.split_once(',')?;
        let content_id = id.strip_prefix("c:").or_else(|| id.strip_prefix("C:"));
        Some(Self {
            item: Uuid::parse_str(content_id.unwrap_or(id)).ok()?,
            content: content_id.is_some(),
            revision: revision.parse().ok()?,
        })
    }
}

fn unquote_tag(tag: &str) -> &str {
    tag.trim().trim_matches('"')
}

fn valid_media_type(media: &str) -> bool {
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&ch))
    };
    media
        .split_once('/')
        .is_some_and(|(major, minor)| valid(major) && valid(minor))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Parent {
    pub(crate) id: Option<String>,
    pub(crate) drive_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct File {
    pub(crate) mime_type: Option<String>,
    hashes: Option<FileHashes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Permission {
    id: String,
    #[serde(default)]
    roles: Vec<String>,
    expiration_date_time: Option<DateTime<Utc>>,
    link: Option<SharingLink>,
    granted_to_v2: Option<IdentitySet>,
    granted_to_identities_v2: Option<Vec<IdentitySet>>,
    granted_to: Option<IdentitySet>,
    granted_to_identities: Option<Vec<IdentitySet>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharingLink {
    scope: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    prevents_download: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentitySet {
    user: Option<Identity>,
    group: Option<Identity>,
    share_point_group: Option<Identity>,
    site_user: Option<Identity>,
    site_group: Option<Identity>,
}

#[derive(Deserialize)]
struct Identity {
    id: Option<String>,
}

impl Permission {
    pub(crate) fn add_principals(
        self,
        drive: &str,
        item: &str,
        now: DateTime<Utc>,
        principals: &mut BTreeMap<(u8, String), ReadPrincipal>,
    ) -> Result<()> {
        if !self
            .roles
            .iter()
            .any(|role| matches!(role.as_str(), "read" | "write" | "owner"))
            || self
                .expiration_date_time
                .is_some_and(|expiry| expiry.timestamp() != -62135596800 && expiry <= now)
        {
            return Ok(());
        }
        let mut add = |kind, rank, id: String| {
            principals.insert((rank, id.clone()), ReadPrincipal { kind, id });
        };
        if let Some(link) = self.link {
            let scope = link.scope.as_deref();
            let kind = link.kind.as_deref();
            if scope == Some("existingAccess")
                || kind == Some("embed")
                || link.prevents_download == Some(true)
                || self.id.is_empty()
                || self.id.len() > 1024
                || self.id.chars().any(char::is_control)
            {
                return Ok(());
            }
            let classification = match (scope, kind) {
                (Some(scope @ ("anonymous" | "organization" | "users")), Some("view" | "edit")) => {
                    scope
                }
                // An observable placeholder only. This namespace cannot
                // authorize a read, even if the provider supplied recipients.
                _ => "unclassified",
            };
            let id = if matches!(classification, "users" | "unclassified") {
                let recipients: BTreeSet<_> = self
                    .granted_to_identities_v2
                    .or(self.granted_to_identities)
                    .into_iter()
                    .flatten()
                    .flat_map(|identity| identity.members(drive))
                    .collect();
                if classification == "unclassified" {
                    format!(
                        "unclassified:{drive}:{item}:{}",
                        fingerprint(&(&self.id, recipients))?
                    )
                } else {
                    format!(
                        "users:{drive}:{item}:{}:{}",
                        fingerprint(&recipients)?,
                        self.id
                    )
                }
            } else {
                format!("{classification}:{drive}:{item}:{}", self.id)
            };
            add(PrincipalKind::Link, 2, id);
            return Ok(());
        }
        for identity in self.granted_to_v2.or(self.granted_to).into_iter().chain(
            self.granted_to_identities_v2
                .or(self.granted_to_identities)
                .into_iter()
                .flatten(),
        ) {
            for (rank, id) in identity.members(drive) {
                add(
                    if rank == 0 {
                        PrincipalKind::User
                    } else {
                        PrincipalKind::Group
                    },
                    rank,
                    id,
                );
            }
        }
        Ok(())
    }
}

impl IdentitySet {
    fn members(self, drive: &str) -> impl Iterator<Item = (u8, String)> {
        let user = identity_id(self.user)
            .or_else(|| identity_id(self.site_user).map(|id| format!("site-user:{drive}:{id}")));
        let group = identity_id(self.group)
            .or_else(|| identity_id(self.share_point_group))
            .or_else(|| identity_id(self.site_group).map(|id| format!("site-group:{drive}:{id}")));
        user.into_iter()
            .map(|id| (0, id))
            .chain(group.into_iter().map(|id| (1, id)))
    }
}

fn identity_id(identity: Option<Identity>) -> Option<String> {
    identity
        .and_then(|identity| identity.id)
        .filter(|id| super::valid_id(id))
}
