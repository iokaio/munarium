// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeSet;

use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;

use crate::{
    api::{numeric_id, Content, Kind, ParentId, Space, Status},
    Confluence,
};

#[derive(Deserialize)]
struct SpacePermission {
    principal: Option<SpacePrincipal>,
    operation: Option<Operation>,
}

#[derive(Deserialize)]
struct SpacePrincipal {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    key: Option<String>,
    target_type: Option<String>,
}

#[derive(Deserialize)]
struct Restriction {
    state: RestrictionState,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum RestrictionState {
    Open,
    EditRestricted,
    ViewRestricted,
}

#[derive(Deserialize)]
struct Permission {
    operation: Option<String>,
    principal: Option<ContentPrincipal>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContentPrincipal {
    principal_type: Option<String>,
    principal_id: Option<String>,
}

#[derive(Deserialize)]
struct Ancestor {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Ancestors {
    results: Vec<Ancestor>,
}

impl Confluence {
    pub(crate) async fn space_grants(&self, space: &Space) -> Result<Vec<ReadPrincipal>> {
        let path = format!("api/v2/spaces/{}/permissions", space.id);
        let entries: Vec<SpacePermission> =
            match self.all_permissions(&path, &[("limit", "100")]).await {
                Ok(entries) => entries,
                Err(DocError::Denied) => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
        let mut grants = Vec::new();
        for entry in entries {
            let (Some(operation), Some(subject)) = (entry.operation, entry.principal) else {
                continue;
            };
            // The schema gives use/page as an example without establishing
            // that it grants read access across the space.
            if matches!(
                (operation.key.as_deref(), operation.target_type.as_deref()),
                (Some("read"), Some("space"))
            ) {
                if let Some(principal) = principal(subject.kind.as_deref(), subject.id) {
                    grants.push(principal);
                }
            }
        }
        normalize(&mut grants);
        Ok(grants)
    }

    pub(crate) async fn item_grants(
        &self,
        kind: Kind,
        item: &Content,
        space_grants: &[ReadPrincipal],
    ) -> Result<Vec<ReadPrincipal>> {
        if item.status != Status::Current {
            return Ok(Vec::new());
        }
        match self.effective_grants(kind, item, space_grants).await {
            // A permission denial is incomplete coverage. Withdraw any old grants.
            Err(DocError::Denied) => Ok(Vec::new()),
            result => result,
        }
    }

    async fn effective_grants(
        &self,
        kind: Kind,
        item: &Content,
        space_grants: &[ReadPrincipal],
    ) -> Result<Vec<ReadPrincipal>> {
        let mut grants = space_grants.to_vec();
        self.restrict(&mut grants, kind.collection(), &item.id)
            .await?;
        if kind != Kind::Page {
            return Ok(grants);
        }
        let parent = match &item.parent_id {
            ParentId::Unknown => return Ok(Vec::new()),
            ParentId::Root => return Ok(grants),
            ParentId::Item(parent) => parent,
        };
        let mut child_id = item.id.clone();
        let mut child_collection = "pages";
        let mut seen = BTreeSet::from([child_id.clone()]);
        let mut first = true;
        loop {
            let path = format!("api/v2/{child_collection}/{child_id}/ancestors");
            let Ancestors { results } = self.permission_detail(&path, &[("limit", "100")]).await?;
            if first && !results.last().is_some_and(|last| last.id == *parent) {
                return Ok(Vec::new());
            }
            first = false;
            for ancestor in &results {
                if !numeric_id(&ancestor.id) || !seen.insert(ancestor.id.clone()) {
                    return Err(DocError::Invalid);
                }
                let Some(collection) = ancestor_collection(&ancestor.kind) else {
                    return Ok(Vec::new());
                };
                self.restrict(&mut grants, collection, &ancestor.id).await?;
            }
            if results.len() < 100 {
                return Ok(grants);
            }
            let highest = &results[0];
            child_collection = ancestor_collection(&highest.kind).ok_or(DocError::Invalid)?;
            child_id.clone_from(&highest.id);
        }
    }

    async fn restrict(
        &self,
        grants: &mut Vec<ReadPrincipal>,
        collection: &str,
        id: &str,
    ) -> Result<()> {
        let prefix = format!("api/v2/{collection}/{id}");
        let restriction: Restriction = self
            .permission_detail(&format!("{prefix}/restriction-state"), &[])
            .await?;
        if !matches!(restriction.state, RestrictionState::ViewRestricted) {
            return Ok(());
        }
        // An update grant includes read in VIEW_RESTRICTED. Filtering to the
        // read operation would drop editors because each principal has one row.
        let entries: Vec<Permission> = self
            .all_permissions(&format!("{prefix}/permissions"), &[("limit", "100")])
            .await?;
        let mut allowed = Vec::new();
        for entry in entries {
            if matches!(entry.operation.as_deref(), Some("read" | "update")) {
                if let Some(principal) = entry.principal.and_then(|subject| {
                    principal(subject.principal_type.as_deref(), subject.principal_id)
                }) {
                    allowed.push(principal);
                }
            }
        }
        grants.retain(|grant| allowed.contains(grant));
        Ok(())
    }
}

fn ancestor_collection(kind: &str) -> Option<&'static str> {
    match kind {
        "page" => Some("pages"),
        "folder" => Some("folders"),
        "whiteboard" => Some("whiteboards"),
        "database" => Some("databases"),
        _ => None,
    }
}

fn principal(kind: Option<&str>, id: Option<String>) -> Option<ReadPrincipal> {
    let kind = match kind? {
        "user" => PrincipalKind::User,
        "group" => PrincipalKind::Group,
        // The documented assignment APIs provide no usable sharing-link ID.
        _ => return None,
    };
    let id = id?;
    if id.is_empty()
        || id.len() > 256
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
    {
        return None;
    }
    Some(ReadPrincipal { kind, id })
}

fn normalize(principals: &mut Vec<ReadPrincipal>) {
    principals
        .sort_by(|left, right| (left.kind as u8, &left.id).cmp(&(right.kind as u8, &right.id)));
    principals.dedup();
}
