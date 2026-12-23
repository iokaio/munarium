// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{
    api::{Route, VendorRecord},
    qualified_id, DropboxSource,
};

const MAX_ACL_PAGES: usize = 64;

#[derive(Deserialize)]
struct Tag {
    #[serde(rename = ".tag")]
    tag: String,
}

#[derive(Deserialize)]
struct Membership<T> {
    #[serde(flatten)]
    member: T,
    access_type: Tag,
    #[serde(default)]
    is_inherited: bool,
}

#[derive(Deserialize)]
struct UserMember {
    user: User,
}

#[derive(Deserialize)]
struct User {
    account_id: String,
}

#[derive(Deserialize)]
struct GroupMember {
    group: Group,
}

#[derive(Deserialize)]
struct Group {
    group_id: String,
}

#[derive(Deserialize)]
struct Members {
    users: Vec<VendorRecord<Membership<UserMember>>>,
    groups: Vec<VendorRecord<Membership<GroupMember>>>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct Links {
    links: Vec<VendorRecord<Link>>,
    has_more: bool,
}

#[derive(Deserialize)]
struct Link {
    #[serde(rename = ".tag")]
    _kind: LinkKind,
    url: String,
    expires: Option<DateTime<Utc>>,
    link_permissions: LinkPermissions,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LinkKind {
    File,
    Folder,
}

#[derive(Deserialize)]
struct LinkPermissions {
    resolved_visibility: Option<Tag>,
    effective_audience: Option<Tag>,
    require_password: Option<bool>,
}

impl Link {
    fn principal(self) -> Result<Option<ReadPrincipal>> {
        let permissions = self.link_permissions;
        if self.url.is_empty() {
            return Err(DocError::Invalid);
        }
        let effective = permissions
            .effective_audience
            .map(|tag| match tag.tag.as_str() {
                "public" => Ok(Some("public")),
                "team" => Ok(Some("team")),
                "public_logged_in_only" => Ok(Some("signed_in")),
                "no_one" | "password" | "members" => Ok(None),
                _ => Err(DocError::Invalid),
            })
            .transpose()?;
        let resolved = permissions
            .resolved_visibility
            .map(|tag| match tag.tag.as_str() {
                "public" => Ok(Some("public")),
                "team_only" => Ok(Some("team")),
                "password" | "team_and_password" | "shared_folder_only" | "no_one" | "only_you" => {
                    Ok(None)
                }
                _ => Err(DocError::Invalid),
            })
            .transpose()?;
        if permissions.require_password == Some(true)
            || self.expires.is_some_and(|expires| expires <= Utc::now())
        {
            return Ok(None);
        }
        if matches!((effective, resolved), (Some(a), Some(b)) if a != b) {
            return Err(DocError::Invalid);
        }
        let Some(audience) = effective.or(resolved).ok_or(DocError::Invalid)? else {
            return Ok(None);
        };
        // The API returns a bearer URL, not a separate ID for the share. Hash
        // the URL and retain the audience in the ID without retaining the URL.
        let digest = hex::encode(Sha256::digest(self.url.as_bytes()));
        Ok(Some(ReadPrincipal {
            kind: PrincipalKind::Link,
            id: format!("dropbox:{audience}:{digest}"),
        }))
    }
}

impl DropboxSource {
    pub(crate) async fn read_acl(
        &self,
        path: &str,
        shared_folder: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        match self.verified_acl(path, shared_folder, deadline).await {
            Err(DocError::Invalid) => Ok(Vec::new()),
            result => result,
        }
    }

    async fn verified_acl(
        &self,
        path: &str,
        shared_folder: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        let mut pages_left = MAX_ACL_PAGES;
        let folder = if let Some(shared_folder) = shared_folder {
            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            let mut args = json!({"shared_folder_id": shared_folder});
            if !parent.is_empty() {
                args["path"] = json!(parent);
            }
            let Some(members) = self
                .members(
                    Route::FolderMembers,
                    Route::FolderMembersContinue,
                    args,
                    deadline,
                    &mut pages_left,
                )
                .await?
            else {
                // A direct-only file response cannot prove that an unreadable
                // parent folder has no inherited grants.
                return Ok(Vec::new());
            };
            Some(members)
        } else {
            None
        };
        let Some(file) = self
            .members(
                Route::FileMembers,
                Route::FileMembersContinue,
                json!({"file": path, "include_inherited": true}),
                deadline,
                &mut pages_left,
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        if file.iter().any(|(key, (_, inherited))| {
            *inherited
                && folder
                    .as_ref()
                    .is_none_or(|folder| !folder.contains_key(key))
        }) {
            // Withholding only the unverified principal could make the
            // remaining grants map to a single upload class.
            return Ok(Vec::new());
        }
        // Folder membership can include users without effective file access,
        // so it may corroborate inheritance but cannot widen the file ACL.
        let mut principals: BTreeMap<_, _> = file
            .into_iter()
            .map(|(key, (principal, _))| (key, principal))
            .collect();
        let args = json!({"path": path, "direct_only": false});
        take_acl_page(&mut pages_left)?;
        let mut links = self
            .api
            .rpc::<Links>(Route::Links, args.clone(), deadline)
            .await;
        if links
            .as_ref()
            .is_err_and(|error| error.is_conflict("reset", None))
        {
            take_acl_page(&mut pages_left)?;
            links = self.api.rpc(Route::Links, args, deadline).await;
        }
        let links = match links {
            Ok(links) if !links.has_more => links.links,
            // Dropbox cursors are only issued to unscoped link listing. A
            // partial result cannot prove the file's ACL.
            Ok(_) => return Ok(Vec::new()),
            Err(error)
                if error.is_conflict("permission_denied", None)
                    || error.is_conflict("path", Some("not_found"))
                    || error.is_conflict("reset", None) =>
            {
                return Ok(Vec::new())
            }
            Err(error) => return Err(error.into()),
        };
        for link in links {
            if let Some(principal) = link.item().ok_or(DocError::Invalid)?.principal()? {
                principals.insert((2, principal.id.clone()), principal);
            }
        }
        Ok(principals.into_values().collect())
    }

    async fn members(
        &self,
        mut route: Route,
        next: Route,
        mut args: Value,
        deadline: Instant,
        pages_left: &mut usize,
    ) -> Result<Option<Memberships>> {
        let mut seen = BTreeSet::new();
        let mut members = BTreeMap::new();
        loop {
            take_acl_page(pages_left)?;
            let page: Members = match self.api.rpc(route, args, deadline).await {
                Ok(page) => page,
                Err(error)
                    if matches!(route, Route::FileMembers | Route::FileMembersContinue)
                        && (error.is_conflict("access_error", Some("inside_public_folder"))
                            || error.is_conflict("access_error", Some("inside_osx_package"))) =>
                {
                    return Ok(Some(BTreeMap::new()))
                }
                Err(error)
                    if error.is_conflict("access_error", Some("no_permission"))
                        || error.is_conflict("access_error", Some("invalid_file"))
                        || error.is_conflict("not_a_member", None)
                        || error.is_conflict("unmounted", None)
                        || error.is_conflict("access_error", Some("not_a_member"))
                        || error.is_conflict("access_error", Some("unmounted")) =>
                {
                    return Ok(None)
                }
                Err(error) => return Err(error.into()),
            };
            for membership in page.users {
                let membership = membership.item().ok_or(DocError::Invalid)?;
                let id = membership.member.user.account_id;
                if !qualified_id(&id, "dbid:") {
                    return Err(DocError::Invalid);
                }
                if can_read(&membership.access_type)? {
                    insert_member(
                        &mut members,
                        0,
                        PrincipalKind::User,
                        id,
                        membership.is_inherited,
                    );
                }
            }
            for membership in page.groups {
                let membership = membership.item().ok_or(DocError::Invalid)?;
                let id = membership.member.group.group_id;
                if !qualified_id(&id, "g:") {
                    return Err(DocError::Invalid);
                }
                if can_read(&membership.access_type)? {
                    insert_member(
                        &mut members,
                        1,
                        PrincipalKind::Group,
                        id,
                        membership.is_inherited,
                    );
                }
            }
            if page.cursor.is_none() {
                return Ok(Some(members));
            }
            args = continuation(page.cursor, &mut seen)?;
            route = next;
        }
    }
}

type Memberships = BTreeMap<(u8, String), (ReadPrincipal, bool)>;

fn insert_member(
    members: &mut Memberships,
    order: u8,
    kind: PrincipalKind,
    id: String,
    inherited: bool,
) {
    members
        .entry((order, id.clone()))
        .and_modify(|(_, old)| *old |= inherited)
        .or_insert((ReadPrincipal { kind, id }, inherited));
}

fn can_read(level: &Tag) -> Result<bool> {
    match level.tag.as_str() {
        "owner" | "editor" | "viewer" | "viewer_no_comment" => Ok(true),
        "traverse" | "no_access" => Ok(false),
        _ => Err(DocError::Invalid),
    }
}

fn take_acl_page(pages_left: &mut usize) -> Result<()> {
    *pages_left = pages_left.checked_sub(1).ok_or(DocError::Invalid)?;
    Ok(())
}

fn continuation(cursor: Option<String>, seen: &mut BTreeSet<[u8; 32]>) -> Result<Value> {
    let cursor = cursor
        .filter(|cursor| {
            !cursor.is_empty() && seen.insert(Sha256::digest(cursor.as_bytes()).into())
        })
        .ok_or(DocError::Invalid)?;
    Ok(json!({"cursor": cursor}))
}
