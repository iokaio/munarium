// SPDX-License-Identifier: Apache-2.0
//! Sync binary documents with a versioned cursor and explicit denial events.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use chrono::Utc;
use munarium_matrix_core::Refusal;
use munarium_matrix_docsource::{
    principal_digest, AclSupport, ChangeDetection, Cursor, DocCapabilities, DocChange, DocError,
    DocLimits, DocumentProvenance, DocumentRef, DocumentSource, KnownDocument, KnownDocumentLookup,
    LogicalPath, PrincipalKind,
};
use munarium_matrix_server_client::{ServerClient, UploadDocument};
use munarium_matrix_store::{
    document_sources::{
        DocumentDenial, DocumentEnumerationPage, DocumentItemState, DocumentMeter, DocumentPage,
        DocumentSourceKey,
    },
    MatrixStore,
};
use munarium_matrix_types::document_sources::{
    compile_document_glob, DocumentSourceSpec, DocumentUploadTarget, MAX_DOCUMENT_BYTES,
};
use regex::Regex;
use sha2::{Digest, Sha256};

type ClientMap = BTreeMap<String, Box<dyn ServerClient>>;

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSyncOutcome {
    pub meter: DocumentMeter,
    pub pages: u64,
    /// Age of the newest modification observed this run, not cursor or denial lag.
    pub lag_seconds: Option<i64>,
    pub cancelled: bool,
}

/// Cancellation is observed before reads, between reads and before starting
/// external publication. Once publication starts, record the resulting
/// positive changes. A cancelled enumeration completion retains its input
/// cursor and leaves pending deletions for a later, completed traversal.
pub async fn run_document_sync(
    store: &MatrixStore,
    key: &DocumentSourceKey,
    source: &dyn DocumentSource,
    spec: &DocumentSourceSpec,
    clients: &ClientMap,
    cancel: &AtomicBool,
) -> Result<DocumentSyncOutcome, Refusal> {
    let mut outcome = DocumentSyncOutcome::default();
    let policy = ScopePolicy::new(spec)?;
    let caps = source.capabilities();
    if source.kind() != spec.connector.as_str() || !caps.version_pinning {
        return Err(Refusal::not_covered(
            "document connector cannot provide a version-pinned read",
        ));
    }
    if caps.acl_support == AclSupport::None
        && (!spec.acl_mapping.is_empty()
            || !spec
                .source_class
                .as_ref()
                .is_some_and(|class| spec.server_targets.contains_key(class)))
    {
        return Err(Refusal::invalid(
            "invalid_asset",
            "document sources without ACL support require a configured sourceClass",
        ));
    }
    if caps.acl_support != AclSupport::None
        && (spec.source_class.is_some() || spec.acl_mapping.is_empty())
    {
        return Err(Refusal::invalid(
            "invalid_asset",
            "document sources with ACL support require a non-empty aclMapping and no sourceClass",
        ));
    }
    // Bound aggregate staging memory as well as each object.
    let limits = DocLimits {
        max_items: (MAX_DOCUMENT_BYTES / spec.max_bytes).clamp(1, 64) as usize,
        max_bytes: spec.max_bytes,
        timeout: Duration::from_secs(30),
    };

    // A pass can end normally only on a terminal page, which ends this run.
    // Once this run opens a pass, it cannot supersede any further pass.
    let mut opened_pass = false;
    loop {
        if cancelled(cancel) {
            outcome.cancelled = true;
            break;
        }
        let Some(mut tx) = store
            .begin_document_sync_page(key)
            .await
            .map_err(store_refusal)?
        else {
            return Err(Refusal::source_stale(
                "the queued document source asset was superseded",
            ));
        };
        if cancelled(cancel) {
            outcome.cancelled = true;
            break;
        }
        if !tx.bind_scope(&spec.scope.id).await.map_err(store_refusal)? {
            return Err(DocError::OutOfScope.to_refusal());
        }
        if source.kind() == "folder" {
            tx.use_pending_cursor();
        }
        let cursor = tx
            .cursor()
            .map(Cursor::try_new)
            .transpose()
            .map_err(DocError::to_refusal)?;
        let listed = tokio::time::timeout(
            limits.timeout,
            source.list_sync_page(cursor.as_ref(), limits, &mut StoredKnownDocuments(&mut tx)),
        )
        .await
        .map_err(|_| DocError::Unavailable.to_refusal())?
        .map_err(DocError::to_refusal)?;
        listed
            .validate(cursor.as_ref(), limits.max_items)
            .map_err(DocError::to_refusal)?;
        if let Some(pass) = &listed.listing.listing.enumeration {
            if caps.change_detection == ChangeDetection::None {
                return Err(DocError::Invalid.to_refusal());
            }
            if pass.scope != spec.scope.id {
                return Err(DocError::OutOfScope.to_refusal());
            }
            if pass.first {
                let superseded = listed.superseded_pass_id();
                if tx.enumeration_id() != superseded || (opened_pass && superseded.is_some()) {
                    return Err(DocError::Invalid.to_refusal());
                }
                tx.start_enumeration(pass.id.clone())
                    .map_err(store_refusal)?;
                opened_pass = true;
            } else if tx.enumeration_id() != Some(pass.id.as_str()) {
                return Err(DocError::Invalid.to_refusal());
            }
        } else if tx.enumeration_id().is_some() {
            return Err(DocError::Invalid.to_refusal());
        }
        if listed
            .skip_retirements()
            .values()
            .any(|scope| scope != &spec.scope.id)
        {
            return Err(DocError::OutOfScope.to_refusal());
        }
        let retiring_skips: BTreeSet<_> = listed.skip_retirements().keys().copied().collect();
        let mut listed = listed.listing;
        let mut enumeration = listed.listing.enumeration;
        let mut page = listed.listing.page;
        if !page.more && enumeration.as_ref().is_some_and(|pass| !pass.complete) {
            tx.close_incomplete_enumeration();
        }
        if caps.change_detection == ChangeDetection::FeedWithDeletions && page.next_cursor.is_none()
        {
            return Err(DocError::Invalid.to_refusal());
        }
        let mut plan = PagePlan::default();
        let mut skipped_ids = Vec::new();
        for (index, change) in page.changes.into_iter().enumerate() {
            if source.kind() == "folder" {
                let id = match &change {
                    DocChange::Upsert { item }
                    | DocChange::Moved { item, .. }
                    | DocChange::AccessChanged { item } => &item.id,
                    DocChange::Delete { id, .. } => id,
                };
                tx.clear_skip(id).await.map_err(store_refusal)?;
            }
            let provenance = listed.provenance.remove(&index);
            plan.observe(&mut tx, change, provenance, spec, &policy, caps)
                .await?;
        }
        for (index, skip) in page.skipped.into_iter().enumerate() {
            match skip.reason {
                reason
                    if matches!(
                        reason,
                        DocError::UnsupportedMedia
                            | DocError::TooLarge
                            | DocError::Invalid
                            | DocError::Empty
                            | DocError::Temporary
                    ) || (source.kind() == "folder"
                        && matches!(
                            reason,
                            DocError::Unavailable | DocError::VersionChanged | DocError::OutOfScope
                        )) =>
                {
                    plan.meter.items += 1;
                    plan.skip(skip.reason.reason());
                    if source.kind() == "folder" {
                        let id = skip
                            .id
                            .as_deref()
                            .ok_or_else(|| DocError::Invalid.to_refusal())?;
                        tx.record_skip(id, skip.reason.reason())
                            .await
                            .map_err(store_refusal)?;
                    }
                    if retiring_skips.contains(&index) {
                        let id = skip
                            .id
                            .as_deref()
                            .expect("retirement has a validated item ID");
                        plan.retire_verified_skip(&mut tx, id).await?;
                    }
                    if enumeration.is_some() {
                        skipped_ids.extend(skip.id);
                    }
                }
                reason => return Err(reason.to_refusal()),
            }
        }
        let seen = if let Some(pass) = &enumeration {
            let unchanged: BTreeSet<_> = pass.seen.iter().map(String::as_str).collect();
            let ids: Vec<_> = unchanged.iter().copied().collect();
            if ids.len() != pass.seen.len()
                || ids.iter().any(|id| plan.items.contains_key(*id))
                || skipped_ids.iter().any(|id| unchanged.contains(id.as_str()))
                || tx.count_present(&ids).await.map_err(store_refusal)? != ids.len() as i64
            {
                return Err(DocError::Invalid.to_refusal());
            }
            plan.meter.items += ids.len() as u64;
            plan.meter.unchanged += ids.len() as u64;
            plan.items
                .keys()
                .chain(&skipped_ids)
                .chain(&pass.seen)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let mut uploads = BTreeMap::<String, Vec<UploadDocument>>::new();
        let mut folder_fetch_failed = false;
        for (
            id,
            PlannedFetch {
                item,
                class,
                provenance,
            },
        ) in plan.fetches
        {
            if cancelled(cancel) {
                outcome.cancelled = true;
                return Ok(outcome.with_lag());
            }
            let fetched = tokio::time::timeout(limits.timeout, source.fetch(&item, limits))
                .await
                .unwrap_or(Err(DocError::Unavailable))
                .and_then(|fetched| {
                    fetched.validate(&item, limits.max_bytes)?;
                    Ok(fetched)
                });
            let fetched = match fetched {
                Ok(fetched) => fetched,
                Err(error) if source.kind() == "folder" => {
                    // Keep the previously committed item, record the failed
                    // read, and prohibit a deletion sweep for this pass.
                    folder_fetch_failed = true;
                    plan.items.remove(&id);
                    plan.denials.retain(|denial| denial.item_id != id);
                    *plan.meter.skips.entry(error.reason()).or_default() += 1;
                    tx.record_skip(&id, error.reason())
                        .await
                        .map_err(store_refusal)?;
                    continue;
                }
                Err(error @ (DocError::TooLarge | DocError::UnsupportedMedia)) => {
                    *plan.meter.skips.entry(error.reason()).or_default() += 1;
                    continue;
                }
                Err(error) => return Err(error.to_refusal()),
            };
            let state = plan.items.get_mut(&id).expect("planned items have state");
            let target = spec
                .server_targets
                .get(&class)
                .ok_or_else(|| DocError::Invalid.to_refusal())?;
            let path = server_path(key, target, &id, state.generation, &item.path)?;
            plan.meter.bytes += fetched.bytes.len() as u64;
            let document = UploadDocument {
                path,
                bytes: fetched.bytes,
                media_type: fetched.media_type,
                metadata: vec![
                    ("matrix_source_item_id".into(), id),
                    ("matrix_source_path".into(), item.path.into()),
                ],
            };
            let hash = document.content_hash();
            let already_synced = state.content_hash.as_ref() == Some(&hash)
                && state.server_path.as_ref() == Some(&document.path)
                && state.mapped_class.as_ref() == Some(&class);
            if provenance.is_some() || !already_synced {
                state.provenance = provenance.map(|value| {
                    serde_json::to_value(value).expect("document provenance serializes")
                });
            }
            state.content_hash = Some(hash);
            state.mapped_class = Some(class.clone());
            state.server_path = Some(document.path.clone());
            if already_synced {
                plan.meter.unchanged += 1;
            } else {
                uploads.entry(class).or_default().push(document);
            }
        }

        if folder_fetch_failed {
            if page.more {
                page.next_cursor = Some(
                    source
                        .incomplete_cursor(
                            page.next_cursor
                                .as_ref()
                                .ok_or_else(|| DocError::Invalid.to_refusal())?,
                        )
                        .map_err(DocError::to_refusal)?,
                );
            } else {
                let pass = enumeration
                    .as_mut()
                    .ok_or_else(|| DocError::Invalid.to_refusal())?;
                pass.complete = false;
                tx.close_incomplete_enumeration();
            }
        }

        if cancelled(cancel) {
            outcome.cancelled = true;
            break;
        }
        // Check all target wiring before the first external effect.
        if uploads.keys().any(|class| !clients.contains_key(class)) {
            return Err(Refusal::policy_delegation_unavailable(
                "missing document upload principal",
            ));
        }
        for (class, documents) in uploads {
            let target = &spec.server_targets[&class];
            let result = clients[&class]
                .bulk_upload(&target.label, &documents)
                .await
                .map_err(|error| {
                    use munarium_matrix_server_client::ServerError::Problem;
                    match error {
                        Problem {
                            status: 401 | 403, ..
                        } => Refusal::policy_denied("Server refused the document upload"),
                        _ => Refusal::seal_failed("Server could not verify the document upload"),
                    }
                })?;
            if result.failed != 0
                || result.stored.saturating_add(result.skipped_existing) != documents.len() as u64
            {
                return Err(Refusal::seal_failed(
                    "Server did not complete the document upload",
                ));
            }
        }

        if outcome.pages == 0 && caps.acl_support == AclSupport::None {
            if let Some(class) = spec.source_class.as_deref() {
                tx.retire_superseded_classes(class)
                    .await
                    .map_err(store_refusal)?;
            }
        }
        let commit = tx
            .commit_listing(
                page.next_cursor.as_ref().map(Cursor::as_str),
                &plan.items,
                &plan.denials,
                &plan.meter,
                enumeration.as_ref().map(|pass| DocumentEnumerationPage {
                    seen: &seen,
                    complete: pass.complete,
                }),
                cancel,
            )
            .await
            .map_err(store_refusal)?;
        if commit.cancelled {
            outcome.cancelled = true;
            break;
        }
        outcome.pages += 1;
        outcome.meter.items += plan.meter.items + commit.deletions;
        outcome.meter.bytes += plan.meter.bytes;
        outcome.meter.unchanged += plan.meter.unchanged;
        for (reason, count) in plan.meter.skips {
            *outcome.meter.skips.entry(reason).or_default() += count;
        }
        outcome.meter.latest_modified_at = outcome
            .meter
            .latest_modified_at
            .max(plan.meter.latest_modified_at);
        if !page.more {
            break;
        }
    }
    Ok(outcome.with_lag())
}

struct StoredKnownDocuments<'a>(&'a mut DocumentPage);

#[async_trait::async_trait]
impl KnownDocumentLookup for StoredKnownDocuments<'_> {
    async fn lookup(&mut self, item_id: &str) -> Result<Option<KnownDocument>, DocError> {
        self.0
            .item(item_id)
            .await
            .map_err(|_| DocError::Unavailable)?
            .filter(|item| item.present)
            .map(|item| {
                Ok(KnownDocument {
                    path: LogicalPath::new(item.path)?,
                    version: item.version,
                    principal_digest: item.principal_digest,
                })
            })
            .transpose()
    }

    async fn folder_metadata(
        &mut self,
        item_id: &str,
    ) -> Result<Option<(u64, chrono::DateTime<Utc>)>, DocError> {
        let Some(item) = self
            .0
            .item(item_id)
            .await
            .map_err(|_| DocError::Unavailable)?
        else {
            return Ok(None);
        };
        if !item.present || item.server_path.is_none() || item.content_hash.is_none() {
            return Ok(None);
        }
        let Some(provenance) = item
            .provenance
            .and_then(|value| serde_json::from_value::<DocumentProvenance>(value).ok())
        else {
            return Ok(None);
        };
        if provenance.source_item_id != item_id
            || provenance.source_version != item.version
            || provenance.exporter_version != "folder@1"
            || provenance.attributes.get("source_kind").map(String::as_str) != Some("folder")
        {
            return Ok(None);
        }
        let metadata = provenance
            .attributes
            .get("size")
            .and_then(|size| size.parse().ok())
            .zip(provenance.attributes.get("mtime").and_then(|mtime| {
                chrono::DateTime::parse_from_rfc3339(mtime)
                    .ok()
                    .map(|value| value.with_timezone(&Utc))
            }));
        Ok(metadata)
    }

    async fn visited_in_active_pass(&mut self, item_id: &str) -> Result<bool, DocError> {
        self.0
            .visited_in_active_pass(item_id)
            .await
            .map_err(|_| DocError::Unavailable)
    }

    async fn lookup_path(
        &mut self,
        path: &LogicalPath,
    ) -> Result<Option<(String, KnownDocument)>, DocError> {
        let found =
            self.0
                .present_item_by_path(path.as_str())
                .await
                .map_err(|error| match error {
                    munarium_matrix_store::StoreError::Conflict(_) => DocError::Invalid,
                    _ => DocError::Unavailable,
                })?;
        Ok(found.map(|(id, version, principal_digest)| {
            (
                id,
                KnownDocument {
                    path: path.clone(),
                    version,
                    principal_digest,
                },
            )
        }))
    }

    async fn has_present_descendants(&mut self, prefix: &LogicalPath) -> Result<bool, DocError> {
        self.0
            .has_present_descendants(prefix.as_str())
            .await
            .map_err(|_| DocError::Unavailable)
    }
}

impl DocumentSyncOutcome {
    fn with_lag(mut self) -> Self {
        self.lag_seconds = self
            .meter
            .latest_modified_at
            .map(|at| (Utc::now() - at).num_seconds().max(0));
        self
    }
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Acquire)
}

fn store_refusal(_: munarium_matrix_store::StoreError) -> Refusal {
    Refusal::source_unavailable("could not load or commit the document sync checkpoint")
}

fn server_path(
    key: &DocumentSourceKey,
    target: &DocumentUploadTarget,
    id: &str,
    generation: i64,
    path: &LogicalPath,
) -> Result<String, Refusal> {
    // The base identifier is deliberately independent of the vendor's path.
    // A new grant after denial uses a new generation because Server denial
    // applies permanently to the old path.
    let encoded =
        serde_json::to_vec(&(&key.tenant, &key.asset_ref, id)).expect("strings serialize");
    let digest = hex::encode(Sha256::digest(encoded));
    let namespace = format!("{}/{digest}/{generation}", target.path_prefix);
    LogicalPath::new(format!("{namespace}/{}", path.as_str()))
        // The validated source path can itself use the entire Server path
        // limit. Keep it in item state when the upload needs a short suffix.
        .or_else(|_| LogicalPath::new(format!("{namespace}/document")))
        .map(Into::into)
        .map_err(DocError::to_refusal)
}

struct ScopePolicy {
    include: Vec<Regex>,
    exclude: Vec<Regex>,
}

impl ScopePolicy {
    fn new(spec: &DocumentSourceSpec) -> Result<Self, Refusal> {
        if !(1..=MAX_DOCUMENT_BYTES).contains(&spec.max_bytes) {
            return Err(DocError::Invalid.to_refusal());
        }
        let compile = |patterns: &[String]| {
            patterns
                .iter()
                .map(|pattern| {
                    compile_document_glob(pattern).ok_or_else(|| DocError::Invalid.to_refusal())
                })
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(Self {
            include: compile(&spec.scope.include)?,
            exclude: compile(&spec.scope.exclude)?,
        })
    }

    fn includes(&self, path: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|glob| glob.is_match(path)))
            && !self.exclude.iter().any(|glob| glob.is_match(path))
    }
}

fn mapped_class<'a>(
    spec: &'a DocumentSourceSpec,
    item: &DocumentRef,
    acl: AclSupport,
) -> Option<&'a str> {
    if acl == AclSupport::None {
        return spec.source_class.as_deref();
    }
    let mut class = None;
    for principal in &item.read_principals {
        let kind = match principal.kind {
            PrincipalKind::User => "user",
            PrincipalKind::Group => "group",
            PrincipalKind::Anyone | PrincipalKind::Link => return None,
        };
        let name = spec.acl_mapping.get(&format!("{kind}:{}", principal.id))?;
        if class.is_some_and(|previous| previous != name) {
            return None;
        }
        class = Some(name.as_str());
    }
    class
}

#[derive(Default)]
struct PagePlan {
    items: BTreeMap<String, DocumentItemState>,
    fetches: BTreeMap<String, PlannedFetch>,
    denials: Vec<DocumentDenial>,
    meter: DocumentMeter,
}

struct PlannedFetch {
    item: DocumentRef,
    class: String,
    provenance: Option<DocumentProvenance>,
}

impl PagePlan {
    fn skip(&mut self, reason: &'static str) {
        *self.meter.skips.entry(reason).or_default() += 1;
    }

    async fn retire_verified_skip(
        &mut self,
        tx: &mut DocumentPage,
        id: &str,
    ) -> Result<(), Refusal> {
        self.fetches.remove(id);
        let previous = match self.items.remove(id) {
            Some(item) => Some(item),
            None => tx.item(id).await.map_err(store_refusal)?,
        };
        if let Some(mut state) = previous {
            self.retire(id, Some(&mut state), "acl_removed")?;
            state.principal_digest = None;
            self.items.insert(id.into(), state);
        }
        Ok(())
    }

    async fn observe(
        &mut self,
        tx: &mut DocumentPage,
        change: DocChange,
        provenance: Option<DocumentProvenance>,
        spec: &DocumentSourceSpec,
        policy: &ScopePolicy,
        caps: DocCapabilities,
    ) -> Result<(), Refusal> {
        self.meter.items += 1;
        let (id, scope, item) = match change {
            DocChange::Delete { id, scope } => {
                if caps.change_detection == ChangeDetection::None {
                    return Err(DocError::Invalid.to_refusal());
                }
                (id, scope, None)
            }
            DocChange::Upsert { item }
            | DocChange::Moved { item, .. }
            | DocChange::AccessChanged { item } => {
                (item.id.clone(), item.scope.clone(), Some(item))
            }
        };
        if id.is_empty() || scope != spec.scope.id {
            return Err(DocError::OutOfScope.to_refusal());
        }
        let mut previous = match self.items.remove(&id) {
            Some(item) => Some(item),
            None => tx.item(&id).await.map_err(store_refusal)?,
        };
        self.fetches.remove(&id);
        let Some(item) = item else {
            self.retire(&id, previous.as_mut(), "deleted")?;
            if let Some(mut state) = previous {
                state.present = false;
                state.principal_digest = None;
                self.items.insert(id, state);
            }
            return Ok(());
        };
        if item.version.is_empty() {
            return Err(DocError::Invalid.to_refusal());
        }
        self.meter.latest_modified_at = self.meter.latest_modified_at.max(Some(item.modified_at));
        let class = mapped_class(spec, &item, caps.acl_support);
        let path = item.path.as_str();
        if let Some(prefix) = spec.scope.path_prefix.as_deref() {
            if path != prefix
                && !path
                    .strip_prefix(prefix)
                    .is_some_and(|tail| tail.starts_with('/'))
            {
                return Err(DocError::OutOfScope.to_refusal());
            }
        }
        if let Some(state) = previous.as_mut() {
            self.retire_changed_upload(&id, state, path, class)?;
        }
        let mut state = previous.unwrap_or(DocumentItemState {
            path: String::new(),
            version: String::new(),
            content_hash: None,
            mapped_class: None,
            server_path: None,
            generation: 0,
            principal_digest: None,
            present: true,
            provenance: None,
        });
        state.path = item.path.as_str().to_owned();
        state.version.clone_from(&item.version);
        state.principal_digest = Some(principal_digest(&item.read_principals));
        state.present = true;
        self.items.insert(id.clone(), state);
        if !policy.includes(path) {
            self.skip("excluded_path");
        } else if !spec
            .scope
            .media_types
            .iter()
            .any(|media| media == item.fetch_media_type())
        {
            self.skip("unsupported_media");
        } else if item.export_media_type.is_none()
            && item.size.is_some_and(|size| size > spec.max_bytes)
        {
            self.skip("too_large");
        } else if let Some(class) = class {
            self.fetches.insert(
                id,
                PlannedFetch {
                    item,
                    class: class.into(),
                    provenance,
                },
            );
        } else {
            self.skip("unmapped");
        }
        Ok(())
    }

    fn retire_changed_upload(
        &mut self,
        id: &str,
        state: &mut DocumentItemState,
        path: &str,
        class: Option<&str>,
    ) -> Result<(), Refusal> {
        if state
            .mapped_class
            .as_deref()
            .is_some_and(|old| Some(old) != class)
        {
            self.retire(id, Some(state), "acl_removed")?;
        } else if state.path != path {
            self.retire(id, Some(state), "moved")?;
        }
        Ok(())
    }

    fn retire(
        &mut self,
        id: &str,
        state: Option<&mut DocumentItemState>,
        reason: &'static str,
    ) -> Result<(), Refusal> {
        if let Some(state) = state {
            if state.server_path.is_some() {
                state.generation = state
                    .generation
                    .checked_add(1)
                    .ok_or_else(|| DocError::Invalid.to_refusal())?;
                self.denials.push(DocumentDenial {
                    item_id: id.into(),
                    reason,
                    mapped_class: state.mapped_class.take(),
                    server_path: state.server_path.take(),
                });
            }
            state.mapped_class = None;
            state.content_hash = None;
            state.provenance = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_matrix_docsource::ReadPrincipal;

    fn access_fixture() -> (DocumentSourceSpec, DocumentRef) {
        let spec = serde_json::from_value(serde_json::json!({
            "connector": "box",
            "connection": {},
            "egress": {"allowHosts": ["example.com"]},
            "scope": {"id": "example-scope", "mediaTypes": ["text/plain"]},
            "maxBytes": 1024,
            "serverTargets": {},
            "aclMapping": {"user:reader": "readers", "user:editor": "editors"},
            "unmapped": "skip"
        }))
        .unwrap();
        let item = DocumentRef {
            id: "a".into(),
            scope: "example-scope".into(),
            path: LogicalPath::new("manuals/a.txt").unwrap(),
            version: "v1".into(),
            size: None,
            media_type: "text/plain".into(),
            modified_at: chrono::DateTime::UNIX_EPOCH,
            read_principals: vec![ReadPrincipal {
                kind: PrincipalKind::User,
                id: "reader".into(),
            }],
            export_media_type: None,
        };
        (spec, item)
    }

    fn uploaded(item: &DocumentRef, class: &str) -> DocumentItemState {
        DocumentItemState {
            path: item.path.as_str().into(),
            version: item.version.clone(),
            content_hash: Some("test-hash".into()),
            mapped_class: Some(class.into()),
            server_path: Some("uploads/a.txt".into()),
            generation: 0,
            principal_digest: None,
            present: true,
            provenance: None,
        }
    }

    #[test]
    fn link_and_anyone_never_inherit_a_mapped_users_authorization() {
        let (spec, mut item) = access_fixture();
        assert_eq!(
            mapped_class(&spec, &item, AclSupport::PerItem),
            Some("readers")
        );
        for kind in [PrincipalKind::Link, PrincipalKind::Anyone] {
            let grant = ReadPrincipal {
                kind,
                id: "reader".into(),
            };
            item.read_principals.push(grant.clone());
            assert_eq!(mapped_class(&spec, &item, AclSupport::PerItem), None);
            item.read_principals = vec![grant];
            assert_eq!(mapped_class(&spec, &item, AclSupport::PerItem), None);
            item.read_principals[0].kind = PrincipalKind::User;
        }
    }

    #[test]
    fn moving_or_changing_the_read_class_retires_the_uploaded_path() {
        for (path, kind, principal, reason) in [
            (
                "manuals/a.txt",
                PrincipalKind::Link,
                "reader",
                "acl_removed",
            ),
            ("manuals/new.txt", PrincipalKind::User, "reader", "moved"),
            (
                "manuals/a.txt",
                PrincipalKind::User,
                "editor",
                "acl_removed",
            ),
        ] {
            let (spec, mut item) = access_fixture();
            let mut state = uploaded(
                &item,
                mapped_class(&spec, &item, AclSupport::PerItem).unwrap(),
            );
            item.read_principals = vec![ReadPrincipal {
                kind,
                id: principal.into(),
            }];
            let class = mapped_class(&spec, &item, AclSupport::PerItem);
            let mut plan = PagePlan::default();
            plan.retire_changed_upload(&item.id, &mut state, path, class)
                .unwrap();
            assert_eq!(plan.denials.len(), 1);
            let denial = &plan.denials[0];
            assert_eq!(denial.reason, reason);
            assert_eq!(denial.mapped_class.as_deref(), Some("readers"));
            assert_eq!(denial.server_path.as_deref(), Some("uploads/a.txt"));
            assert_eq!(state.generation, 1);
            assert!(state.server_path.is_none());
        }
    }

    #[test]
    fn retiring_requires_an_upload_and_consumes_its_path_once() {
        let (_, item) = access_fixture();
        let mut state = uploaded(&item, "readers");
        let mut plan = PagePlan::default();
        plan.retire(&item.id, None, "deleted").unwrap();
        plan.retire(&item.id, Some(&mut state), "deleted").unwrap();
        plan.retire(&item.id, Some(&mut state), "deleted").unwrap();
        assert_eq!(plan.denials.len(), 1);
        assert_eq!(
            plan.denials[0].server_path.as_deref(),
            Some("uploads/a.txt")
        );
        assert_eq!(state.generation, 1);
    }

    #[test]
    fn long_source_paths_keep_a_stable_locator_in_the_class_namespace() {
        let key = DocumentSourceKey {
            tenant: "test-tenant".into(),
            asset_ref: "manuals@1".into(),
        };
        let target = DocumentUploadTarget {
            label: "manuals".into(),
            path_prefix: "uploads/readers".into(),
            principal: "ingest-reader".into(),
            credential_ref: "env:DOCSRC_INGEST".into(),
        };
        let path = LogicalPath::new("x".repeat(1024)).unwrap();
        let first = server_path(&key, &target, "example-item", 0, &path).unwrap();
        assert!(first.starts_with("uploads/readers/"));
        assert!(first.ends_with("/0/document"));
        assert_eq!(
            first,
            server_path(&key, &target, "example-item", 0, &path).unwrap()
        );
        assert_ne!(
            first,
            server_path(&key, &target, "example-item", 1, &path).unwrap()
        );
    }
}
