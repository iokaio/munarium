// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{advance_marker, scan::MarkerPage, valid_id, BoxSource};

#[derive(Deserialize)]
pub(crate) struct SharedLink {
    url: Option<String>,
    effective_access: Option<String>,
    effective_permission: Option<String>,
    is_password_enabled: Option<bool>,
    unshared_at: Option<DateTime<Utc>>,
    one_time_passcode: Option<SharedLinkOtp>,
}

#[derive(Deserialize)]
struct SharedLinkOtp {
    mode: Option<String>,
}

impl SharedLink {
    pub(crate) fn principal(&self) -> Option<ReadPrincipal> {
        let url = self.url.as_deref()?;
        let access = match self.effective_access.as_deref()? {
            "open" => "open",
            "company" => "company",
            "collaborators" => "collaborators",
            _ => return None,
        };
        if url.is_empty()
            || self.is_password_enabled != Some(false)
            || self
                .one_time_passcode
                .as_ref()
                .and_then(|otp| otp.mode.as_deref())
                .is_some_and(|mode| mode != "none")
            || self.unshared_at.is_some_and(|time| time <= Utc::now())
            || !matches!(
                self.effective_permission.as_deref(),
                Some("can_download" | "can_edit")
            )
        {
            return None;
        }
        // Box exposes no separate link ID. The URL conveys access and
        // must not enter a principal, cursor, diagnostic or redirect.
        let link_id = hex::encode(Sha256::digest(url.as_bytes()));
        Some(ReadPrincipal {
            kind: PrincipalKind::Link,
            id: format!("box:{access}:{link_id}"),
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct Grantee {
    id: Option<String>,
    login: Option<String>,
    is_active: Option<bool>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl Grantee {
    pub(crate) fn principal(self) -> Option<ReadPrincipal> {
        if self.is_active == Some(false) {
            return None;
        }
        let (kind, id) = match self.kind.as_deref()? {
            "user" => (
                PrincipalKind::User,
                self.login
                    .filter(|login| !login.is_empty() && !login.chars().any(char::is_whitespace))?,
            ),
            "group" => (PrincipalKind::Group, self.id.filter(|id| valid_id(id))?),
            _ => return None,
        };
        Some(ReadPrincipal { kind, id })
    }
}

#[derive(Deserialize)]
struct Collaboration {
    accessible_by: Option<Grantee>,
    item: Option<CollaborationItem>,
    role: Option<String>,
    status: Option<String>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct CollaborationItem {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Collaboration {
    fn principal(self, kind: &str, id: &str) -> Option<ReadPrincipal> {
        if self.status.as_deref() != Some("accepted")
            || self.expires_at.is_some_and(|time| time <= Utc::now())
            || !matches!(
                self.role.as_deref(),
                Some("owner" | "co-owner" | "editor" | "viewer" | "viewer uploader")
            )
        {
            return None;
        }
        // Attribute a grant to its origin. Inherited grants are collected
        // by separately reading the in-scope parent folders.
        if !self
            .item
            .is_some_and(|item| item.kind == kind && item.id == id)
        {
            return None;
        }
        self.accessible_by?.principal()
    }
}

impl BoxSource {
    pub(crate) async fn collaborators(
        &self,
        kind: &str,
        id: &str,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        // Box's folder zero is the authenticated user's virtual root.
        if kind == "folder" && id == "0" {
            return Ok(Vec::new());
        }
        // Request the grantee resource, including login and active status
        // for Box's User (Collaborations) representation.
        let fields = "item,accessible_by,role,status,expires_at";
        let path = format!("{kind}s/{id}/collaborations");
        let mut marker: Option<String> = None;
        let mut seen = BTreeSet::new();
        let mut grants = Vec::new();
        loop {
            // These endpoints expose marker pagination without a usemarker
            // query parameter in the reference and generated SDKs.
            let mut query = vec![("fields", fields), ("limit", "1000")];
            if let Some(marker) = &marker {
                query.push(("marker", marker));
            }
            let page: MarkerPage<Value> = self.json(&path, &query, deadline).await?;
            let (entries, next_marker) = page.into_parts()?;
            grants.extend(entries.into_iter().filter_map(|entry| {
                serde_json::from_value::<Collaboration>(entry)
                    .ok()?
                    .principal(kind, id)
            }));
            marker = advance_marker(&mut seen, next_marker)?;
            if marker.is_none() {
                return Ok(grants);
            }
        }
    }
}

pub(crate) fn normalize(grants: &mut Vec<ReadPrincipal>) {
    grants.sort_unstable_by(|a, b| principal_key(a).cmp(&principal_key(b)));
    grants.dedup();
}

fn principal_key(principal: &ReadPrincipal) -> (u8, &str) {
    let kind = match principal.kind {
        PrincipalKind::User => 0,
        PrincipalKind::Group => 1,
        PrincipalKind::Link => 2,
        PrincipalKind::Anyone => 3,
    };
    (kind, &principal.id)
}
