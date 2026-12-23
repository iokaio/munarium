// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeSet;

use chrono::{DateTime, TimeDelta, Utc};
use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentListing,
    DocumentListingWithProvenance, DocumentProvenance, DocumentRef, DocumentSyncPage,
    EnumerationPass, KnownDocumentLookup, LogicalPath, ReadPrincipal, Result,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    api::{
        numeric_id, valid_media, valid_title, Attachment, Content, Kind, ParentId, Slice, Space,
        Status, Version, ADF, MARKDOWN,
    },
    Confluence,
};

const CURSOR_FORMAT: u8 = 6;
// CQL interprets the UTC-looking literal in the searcher's configured zone.
const OVERLAP: TimeDelta = TimeDelta::minutes(24 * 60 + 15);

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    format: u8,
    binding: String,
    space_id: String,
    full_at: Option<DateTime<Utc>>,
    watermark: Option<DateTime<Utc>>,
    pass: Option<Pass>,
}

#[derive(Serialize, Deserialize)]
struct Pass {
    id: uuid::Uuid,
    started: DateTime<Utc>,
    phase: Phase,
    position: PagePosition,
    children: Option<ChildrenPosition>,
    /// Unidentified items or unvisited subtrees prevent deletion comparison.
    #[serde(default)]
    incomplete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Pages,
    Blogs,
    Incremental,
}

#[derive(Default, Serialize, Deserialize)]
struct PagePosition {
    next: Option<String>,
    index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_digest: Option<String>,
}

impl PagePosition {
    // An offset is safe only while the vendor page retains the same ordered
    // identities. Store a fixed-size page digest, with no inventory in the cursor.
    fn confirm(&mut self, rows: &[Value]) -> bool {
        let mut digest = Sha256::new();
        for row in rows {
            let item = row.get("content").unwrap_or(row);
            for field in ["id", "type"] {
                let value = item.get(field).and_then(Value::as_str).unwrap_or_default();
                digest.update(value.len().to_le_bytes());
                digest.update(value);
            }
        }
        let digest = hex::encode(digest.finalize());
        match &self.page_digest {
            Some(previous) => *previous == digest,
            None => {
                self.page_digest = Some(digest);
                true
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ChildrenPosition {
    parent_id: String,
    page: PagePosition,
    exhausted: bool,
}

#[derive(Deserialize)]
struct SearchHit {
    content: SearchContent,
}

#[derive(Deserialize)]
struct SearchContent {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    status: Status,
}

impl Confluence {
    fn read_checkpoint(&self, cursor: &Cursor) -> Result<Checkpoint> {
        cursor.validate()?;
        let checkpoint: Checkpoint =
            serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if checkpoint.binding != self.binding {
            return Err(DocError::OutOfScope);
        }
        if !(3..=CURSOR_FORMAT).contains(&checkpoint.format) {
            return Err(DocError::OutOfScope);
        }
        Ok(checkpoint)
    }

    pub(crate) async fn scan(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let stored = cursor
            .map(|cursor| self.read_checkpoint(cursor))
            .transpose()?;
        let space = self.resolve_space().await?;
        let mut state = stored.unwrap_or_else(|| Checkpoint {
            format: CURSOR_FORMAT,
            binding: self.binding.clone(),
            space_id: space.id.clone(),
            full_at: None,
            watermark: None,
            pass: None,
        });
        if state.space_id != space.id {
            return Err(DocError::OutOfScope);
        }
        let active_pass = state
            .pass
            .as_ref()
            .filter(|pass| pass.phase != Phase::Incremental)
            .map(|pass| pass.id);
        if state.format != CURSOR_FORMAT {
            // Older cursors could leave attachment listings unvisited without
            // marking the pass incomplete. Start a fresh visit epoch.
            state.format = CURSOR_FORMAT;
            state.pass = None;
            state.full_at = None;
            state.watermark = None;
        }
        let scope = self.scope(&space.id);
        if space.status.is_deleted()? {
            state.pass = None;
            state.full_at = None;
            state.watermark = None;
            // The space's verified status excludes all its items. Supersede a
            // partially applied traversal so its earlier visits do not count.
            let enumeration = EnumerationPass {
                id: uuid::Uuid::now_v7().to_string(),
                scope: scope.clone(),
                first: true,
                complete: true,
                seen: Vec::new(),
            };
            return Output::new(known, scope, max_items, true).finish(
                state,
                cursor,
                Some(enumeration),
                active_pass,
            );
        }
        let grants = self.space_grants(&space).await?;
        let first = state.pass.is_none();
        let mut pass = state.pass.take().unwrap_or_else(|| {
            let now = Utc::now();
            let full = self.full_scan_interval.is_zero()
                || state.full_at.is_none_or(|at| {
                    (now - at)
                        .to_std()
                        .is_ok_and(|age| age >= self.full_scan_interval)
                });
            Pass {
                id: uuid::Uuid::now_v7(),
                started: now,
                phase: if full {
                    Phase::Pages
                } else {
                    Phase::Incremental
                },
                position: PagePosition::default(),
                children: None,
                incomplete: false,
            }
        });
        let full = pass.phase != Phase::Incremental;
        let mut output = Output::new(known, scope, max_items, full);
        let (more, stable) = 'pages: loop {
            let page = self
                .parent_page(&space, &pass, state.watermark, max_items)
                .await?;
            if !pass.position.confirm(&page.rows)
                || pass.position.index > page.rows.len()
                || (pass.children.is_some() && pass.position.index == page.rows.len())
            {
                break (false, false);
            }
            let count = page.rows.len();
            for row in page.rows.into_iter().skip(pass.position.index) {
                if output.full() {
                    break;
                }
                let item = self.observation(&space, pass.phase, row).await?;
                if pass.children.is_some() && !matches!(&item, Listing::Parent(..)) {
                    break 'pages (false, false);
                }
                match item {
                    Listing::Parent(kind, content) => {
                        if !self
                            .list_parent(&mut output, &grants, &mut pass.children, kind, &content)
                            .await?
                        {
                            break 'pages (false, false);
                        }
                        if pass.children.is_some() {
                            break;
                        }
                    }
                    Listing::Attachment(attachment) => {
                        output
                            .emit(
                                self.incremental_attachment(
                                    &space,
                                    &output.scope,
                                    attachment,
                                    &grants,
                                )
                                .await?,
                            )
                            .await?;
                    }
                    Listing::Skip(skip) => output.skip_parent(skip).await?,
                }
                pass.position.index += 1;
            }
            if pass.position.index < count {
                break (true, true);
            }
            if let Some(next) = page.next {
                pass.position = PagePosition {
                    next: Some(next),
                    ..PagePosition::default()
                };
                break (true, true);
            }
            if pass.phase == Phase::Pages {
                pass.phase = Phase::Blogs;
                pass.position = PagePosition::default();
                if output.full() {
                    break (true, true);
                }
                continue;
            }
            break (false, true);
        };
        pass.incomplete |= output.incomplete;
        let enumeration = full.then(|| EnumerationPass {
            id: pass.id.to_string(),
            scope: output.scope.clone(),
            first,
            complete: !more && stable && !pass.incomplete,
            seen: std::mem::take(&mut output.seen),
        });
        if more {
            state.pass = Some(pass);
        } else {
            if full {
                state.full_at = (stable && !pass.incomplete).then_some(pass.started);
            }
            if stable {
                state.watermark = Some(pass.started);
            }
        }
        output.finish(state, cursor, enumeration, active_pass)
    }

    async fn parent_page(
        &self,
        space: &Space,
        pass: &Pass,
        watermark: Option<DateTime<Utc>>,
        max_items: usize,
    ) -> Result<Slice<Value>> {
        let next = pass.position.next.as_deref();
        if pass.phase == Phase::Incremental {
            let limit = max_items.clamp(1, 10).to_string();
            let from = watermark
                .and_then(|at| at.checked_sub_signed(OVERLAP))
                .ok_or(DocError::Invalid)?;
            let cql = format!("space = \"{}\" AND type IN (page, blogpost, attachment) AND lastmodified >= \"{}\" ORDER BY lastmodified ASC", space.key, from.format("%Y-%m-%d %H:%M"));
            return self
                .slice(
                    "rest/api/search",
                    &[
                        ("cql", &cql),
                        (
                            "cqlcontext",
                            r#"{"contentStatuses":["current","archived"]}"#,
                        ),
                        ("limit", &limit),
                    ],
                    next,
                )
                .await;
        }
        let limit = max_items.clamp(1, 100).to_string();
        let query = [
            ("space-id", space.id.as_str()),
            ("sort", "modified-date"),
            ("limit", limit.as_str()),
            ("status", "current"),
        ];
        let resource = if pass.phase == Phase::Pages {
            "api/v2/pages"
        } else {
            "api/v2/blogposts"
        };
        self.slice(resource, &query, next).await
    }

    async fn observation(&self, space: &Space, phase: Phase, row: Value) -> Result<Listing> {
        if phase != Phase::Incremental {
            let kind = if phase == Phase::Pages {
                Kind::Page
            } else {
                Kind::Blog
            };
            return match record(kind, row) {
                Ok(item) => Ok(Listing::Parent(kind, item)),
                Err(skip) => Ok(Listing::Skip(skip)),
            };
        }
        let Ok(hit) = serde_json::from_value::<SearchHit>(row) else {
            return Ok(Listing::Skip(invalid(None)));
        };
        let Ok(kind) = Kind::from_cql(&hit.content.kind) else {
            return Ok(Listing::Skip(invalid(None)));
        };
        if !valid_id(kind, &hit.content.id) {
            return Ok(Listing::Skip(invalid(None)));
        }
        if hit.content.status.is_deleted().is_err() {
            return Ok(Listing::Skip(invalid(Some(
                kind.document_id(&hit.content.id),
            ))));
        }
        if kind == Kind::Attachment {
            return match self.attachment(&hit.content.id, &[]).await {
                Ok(attachment) if attachment.is_custom_content() => Ok(Listing::Skip(DocSkip {
                    id: Some(kind.document_id(&hit.content.id)),
                    reason: DocError::UnsupportedMedia,
                })),
                Ok(attachment) => match attachment.parent() {
                    Ok(_) => Ok(Listing::Attachment(attachment)),
                    Err(DocError::Invalid) => Ok(Listing::Skip(invalid(Some(
                        kind.document_id(&hit.content.id),
                    )))),
                    Err(error) => Err(error),
                },
                Err(DocError::Invalid) => Ok(Listing::Skip(invalid(Some(
                    kind.document_id(&hit.content.id),
                )))),
                Err(error) => Err(error),
            };
        }
        let item = match self
            .content(kind, &hit.content.id, searchable_statuses(kind))
            .await
        {
            Ok(item) => item,
            Err(DocError::Invalid) => {
                return Ok(Listing::Skip(invalid(Some(
                    kind.document_id(&hit.content.id),
                ))))
            }
            Err(error) => return Err(error),
        };
        item.check(space, Some(&hit.content.id))?;
        Ok(Listing::Parent(kind, item))
    }

    async fn incremental_attachment(
        &self,
        space: &Space,
        scope: &str,
        attachment: Attachment,
        grants: &[ReadPrincipal],
    ) -> Result<Observed> {
        let (kind, id) = attachment.parent()?;
        let parent = match self.content(kind, id, searchable_statuses(kind)).await {
            Ok(parent) => parent,
            Err(DocError::Invalid) => {
                return Ok(Observed::Skip(invalid(Some(
                    Kind::Attachment.document_id(&attachment.id),
                ))))
            }
            Err(error) => return Err(error),
        };
        parent.check(space, Some(id))?;
        let principals = self.item_grants(kind, &parent, grants).await?;
        attachment_item(scope, &parent, attachment, principals)
    }

    async fn list_parent(
        &self,
        output: &mut Output<'_>,
        space_grants: &[ReadPrincipal],
        children: &mut Option<ChildrenPosition>,
        kind: Kind,
        item: &Content,
    ) -> Result<bool> {
        // The caller has resolved the space for this page. Verify every result
        // before requesting its restrictions or any of its child resources.
        if self.scope(&item.space_id) != output.scope || !numeric_id(&item.id) {
            return Err(DocError::OutOfScope);
        }
        if children
            .as_ref()
            .is_some_and(|position| position.parent_id != item.id)
        {
            return Ok(false);
        }
        let deleted = item.status.is_deleted();
        if deleted.is_err() || matches!(&item.parent_id, ParentId::Item(id) if !numeric_id(id)) {
            children.take();
            output
                .skip_parent(invalid(Some(kind.document_id(&item.id))))
                .await?;
            return Ok(true);
        }
        if deleted? {
            children.take();
            output
                .emit(Observed::Delete(kind.document_id(&item.id)))
                .await?;
            return Ok(true);
        }
        let position = children.get_or_insert_with(|| ChildrenPosition {
            parent_id: item.id.clone(),
            page: PagePosition::default(),
            exhausted: false,
        });
        let grants = self.item_grants(kind, item, space_grants).await?;
        if !position.exhausted
            && !self
                .list_child_page(output, kind, item, &grants, position)
                .await?
        {
            return Ok(false);
        }
        if output.full() || !position.exhausted {
            return Ok(true);
        }
        children.take();
        output
            .emit(parent_item(&output.scope, kind, item, grants))
            .await?;
        Ok(true)
    }

    async fn list_child_page(
        &self,
        output: &mut Output<'_>,
        kind: Kind,
        parent: &Content,
        grants: &[ReadPrincipal],
        position: &mut ChildrenPosition,
    ) -> Result<bool> {
        let path = format!("api/v2/{}/{}/attachments", kind.collection(), parent.id);
        let limit = output.max_items.clamp(1, 100).to_string();
        let mut query = vec![
            ("status", "current"),
            ("sort", "modified-date"),
            ("limit", limit.as_str()),
        ];
        if !output.full_scan {
            query.extend([("status", "archived"), ("status", "trashed")]);
        }
        let page: Slice<Value> = self
            .slice(&path, &query, position.page.next.as_deref())
            .await?;
        let count = page.rows.len();
        if !position.page.confirm(&page.rows) || position.page.index > count {
            return Ok(false);
        }
        for row in page.rows.into_iter().skip(position.page.index) {
            if output.full() {
                break;
            }
            position.page.index += 1;
            let attachment: Attachment = match record(Kind::Attachment, row) {
                Ok(row) => row,
                Err(skip) => {
                    output.emit(Observed::Skip(skip)).await?;
                    continue;
                }
            };
            let (parent_kind, parent_id) = match attachment.parent() {
                Ok(parent) => parent,
                Err(DocError::Invalid) => {
                    output
                        .emit(Observed::Skip(invalid(Some(
                            Kind::Attachment.document_id(&attachment.id),
                        ))))
                        .await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if parent_kind != kind || parent_id != parent.id {
                return Err(DocError::OutOfScope);
            }
            output
                .emit(attachment_item(
                    &output.scope,
                    parent,
                    attachment,
                    grants.to_vec(),
                )?)
                .await?;
        }
        if position.page.index == count {
            position.exhausted = page.next.is_none();
            position.page = PagePosition {
                next: page.next,
                ..PagePosition::default()
            };
        }
        Ok(true)
    }
}

fn searchable_statuses(kind: Kind) -> &'static [(&'static str, &'static str)] {
    if kind == Kind::Page {
        &[
            ("status", "current"),
            ("status", "archived"),
            ("status", "trashed"),
            ("status", "deleted"),
        ]
    } else {
        &[
            ("status", "current"),
            ("status", "trashed"),
            ("status", "deleted"),
        ]
    }
}

enum Listing {
    Parent(Kind, Content),
    Attachment(Attachment),
    Skip(DocSkip),
}

enum Observed {
    Present(DocumentRef),
    Delete(String),
    Skip(DocSkip),
    Retire(DocSkip),
}

fn record<T: DeserializeOwned>(kind: Kind, row: Value) -> std::result::Result<T, DocSkip> {
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| valid_id(kind, id))
        .map(|id| kind.document_id(id));
    if id.is_none() {
        return Err(invalid(None));
    }
    serde_json::from_value(row).map_err(|_| invalid(id))
}

fn valid_id(kind: Kind, id: &str) -> bool {
    numeric_id(if kind == Kind::Attachment {
        id.strip_prefix("att").unwrap_or(id)
    } else {
        id
    })
}

fn invalid(id: Option<String>) -> DocSkip {
    DocSkip {
        id,
        reason: DocError::Invalid,
    }
}

fn segment(title: &str) -> String {
    title
        .replace('%', "%25")
        .replace('/', "%2F")
        .replace('\\', "%5C")
        .replace(':', "%3A")
}

fn parent_item(scope: &str, kind: Kind, parent: &Content, grants: Vec<ReadPrincipal>) -> Observed {
    let id = kind.document_id(&parent.id);
    let Some(title) = parent.title.as_deref() else {
        return Observed::Skip(invalid(Some(id)));
    };
    let Ok(path) = valid_title(title).and_then(|()| {
        LogicalPath::new(format!(
            "{}/{}/{}.md",
            kind.collection(),
            parent.id,
            segment(title)
        ))
    }) else {
        return Observed::Retire(invalid(Some(id)));
    };
    let Some((version, modified_at)) = parent.version.as_ref().and_then(Version::listing) else {
        return Observed::Skip(invalid(Some(id)));
    };
    Observed::Present(DocumentRef {
        id,
        scope: scope.to_owned(),
        path,
        version,
        size: None,
        media_type: ADF.into(),
        modified_at,
        read_principals: grants,
        export_media_type: Some(MARKDOWN.into()),
    })
}

fn attachment_item(
    scope: &str,
    parent: &Content,
    item: Attachment,
    grants: Vec<ReadPrincipal>,
) -> Result<Observed> {
    let attachment_id = item.numeric_id()?;
    let (kind, _) = item.parent()?;
    let id = Kind::Attachment.document_id(attachment_id);
    let (Ok(parent_deleted), Ok(item_deleted)) =
        (parent.status.is_deleted(), item.status.is_deleted())
    else {
        return Ok(Observed::Skip(invalid(Some(id))));
    };
    if parent_deleted || item_deleted {
        return Ok(Observed::Delete(id));
    }
    let Some(media_type) = item.media_type.as_deref() else {
        return Ok(Observed::Skip(DocSkip {
            id: Some(id),
            reason: DocError::UnsupportedMedia,
        }));
    };
    if !valid_media(media_type) {
        return Ok(Observed::Retire(DocSkip {
            id: Some(id),
            reason: DocError::UnsupportedMedia,
        }));
    }
    let (Some(parent_title), Some(title)) = (parent.title.as_deref(), item.title.as_deref()) else {
        return Ok(Observed::Skip(invalid(Some(id))));
    };
    let path = valid_title(parent_title)
        .and_then(|()| valid_title(title))
        .and_then(|()| {
            if title.contains(['/', '\\', ':']) {
                return Err(DocError::Invalid);
            }
            LogicalPath::new(format!(
                "{}/{}/attachments/{attachment_id}/{}/{}",
                kind.collection(),
                parent.id,
                segment(parent_title),
                segment(title),
            ))
        });
    let Ok(path) = path else {
        return Ok(Observed::Retire(invalid(Some(id))));
    };
    let Some((version, modified_at)) = item.version.as_ref().and_then(Version::listing) else {
        return Ok(Observed::Skip(invalid(Some(id))));
    };
    Ok(Observed::Present(DocumentRef {
        id,
        scope: scope.to_owned(),
        path,
        version,
        size: item.file_size,
        media_type: media_type.to_owned(),
        modified_at,
        read_principals: grants,
        export_media_type: None,
    }))
}

struct Output<'a> {
    known: &'a mut dyn KnownDocumentLookup,
    scope: String,
    max_items: usize,
    full_scan: bool,
    incomplete: bool,
    changes: Vec<DocChange>,
    skipped: Vec<DocSkip>,
    retirements: Vec<usize>,
    seen: Vec<String>,
    visited: BTreeSet<String>,
}

impl<'a> Output<'a> {
    fn new(
        known: &'a mut dyn KnownDocumentLookup,
        scope: String,
        max_items: usize,
        full_scan: bool,
    ) -> Self {
        Self {
            known,
            scope,
            max_items,
            full_scan,
            incomplete: false,
            changes: Vec::new(),
            skipped: Vec::new(),
            retirements: Vec::new(),
            seen: Vec::new(),
            visited: BTreeSet::new(),
        }
    }

    fn full(&self) -> bool {
        self.changes.len() + self.skipped.len() + self.seen.len() >= self.max_items
    }

    async fn skip_parent(&mut self, skip: DocSkip) -> Result<()> {
        // A known parent ID marks only that document, not its unvisited attachments.
        self.incomplete |= self.full_scan;
        self.emit(Observed::Skip(skip)).await
    }

    async fn emit(&mut self, observed: Observed) -> Result<()> {
        let retire = matches!(observed, Observed::Retire(_));
        let event = match observed {
            Observed::Present(item) => {
                if self.full_scan && !self.visited.insert(item.id.clone()) {
                    return Ok(());
                }
                let digest = principal_digest(&item.read_principals);
                if let Some(previous) = self.known.lookup(&item.id).await? {
                    if previous.path != item.path {
                        self.changes.push(DocChange::Moved {
                            item,
                            old_path: previous.path,
                        });
                        return Ok(());
                    }
                    if let Some(previous_digest) = previous.principal_digest {
                        if previous_digest != digest {
                            self.changes.push(DocChange::AccessChanged { item });
                            return Ok(());
                        }
                        if previous.version == item.version {
                            if self.full_scan {
                                self.seen.push(item.id);
                            }
                            return Ok(());
                        }
                    }
                }
                DocChange::Upsert { item }
            }
            Observed::Delete(_) if self.full_scan => return Ok(()),
            Observed::Delete(id) => DocChange::Delete {
                id,
                scope: self.scope.clone(),
            },
            Observed::Skip(skip) | Observed::Retire(skip) => {
                if self.full_scan {
                    let Some(id) = &skip.id else {
                        // A skip without an identity cannot act as a visit mark.
                        self.incomplete = true;
                        return Ok(());
                    };
                    if !self.visited.insert(id.clone()) {
                        return Ok(());
                    }
                }
                // Incremental scans retire stale uploads as soon as they verify an item is invalid.
                if retire {
                    self.retirements.push(self.skipped.len());
                }
                self.skipped.push(skip);
                return Ok(());
            }
        };
        self.changes.push(event);
        Ok(())
    }

    fn finish(
        self,
        state: Checkpoint,
        previous: Option<&Cursor>,
        enumeration: Option<EnumerationPass>,
        active_pass: Option<uuid::Uuid>,
    ) -> Result<DocumentSyncPage> {
        let checkpoint = serde_json::to_string(&state).map_err(|_| DocError::Invalid)?;
        let page = ChangePage {
            changes: self.changes,
            skipped: self.skipped,
            next_cursor: Some(Cursor::try_new(checkpoint)?),
            more: state.pass.is_some(),
        };
        let provenance = page
            .changes
            .iter()
            .enumerate()
            .filter_map(|(index, change)| {
                let item = match change {
                    DocChange::Upsert { item }
                    | DocChange::Moved { item, .. }
                    | DocChange::AccessChanged { item } => item,
                    DocChange::Delete { .. } => return None,
                };
                Some((
                    index,
                    DocumentProvenance {
                        source_item_id: item.id.clone(),
                        source_version: item.version.clone(),
                        source_media_type: item.media_type.clone(),
                        export_media_type: item.export_media_type.clone()?,
                        exporter_version: "confluence-adf-markdown@1".into(),
                        attributes: Default::default(),
                    },
                ))
            })
            .collect();
        let superseded =
            active_pass.filter(|_| enumeration.as_ref().is_some_and(|pass| pass.first));
        let mut result = DocumentSyncPage::from(DocumentListingWithProvenance {
            listing: DocumentListing { page, enumeration },
            provenance,
        });
        if let Some(id) = superseded {
            result = result.superseding(id.to_string());
        }
        for index in self.retirements {
            result = result.retiring_skip(index, self.scope.as_str());
        }
        result.validate(previous, self.max_items)?;
        Ok(result)
    }
}
