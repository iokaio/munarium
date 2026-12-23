// SPDX-License-Identifier: Apache-2.0
//! Scripted HTTP fixtures and the connector conformance runner. The fixture
//! supplies vendor-specific responses, while the runner owns the assertions.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{HeaderMap, Method, Request, Response, StatusCode},
    Router,
};
use reqwest::Url;

use crate::{
    principal_digest, AclSupport, ChangeDetection, ChangePage, Cursor, DocChange, DocError,
    DocLimits, DocumentListing, DocumentRef, DocumentSource, KnownDocument, KnownDocumentLookup,
    LogicalPath, Result, MAX_CURSOR_BYTES,
};

pub struct ScriptedResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Body,
}

impl ScriptedResponse {
    pub fn new(status: StatusCode, body: impl Into<Body>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: body.into(),
        }
    }

    pub fn json(value: serde_json::Value) -> Self {
        let mut response = Self::new(StatusCode::OK, value.to_string());
        response
            .headers
            .insert("content-type", "application/json".parse().unwrap());
        response
    }
}

#[derive(Clone)]
pub struct RecordedRequest {
    pub method: Method,
    pub path_and_query: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub received_at: tokio::time::Instant,
}

impl fmt::Debug for RecordedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordedRequest")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Script {
    responses: VecDeque<ScriptedResponse>,
    requests: Vec<RecordedRequest>,
}

/// Binds only an ephemeral numeric loopback port. Automatically aborts its
/// task when dropped. Unexpected calls are recorded and receive HTTP 500.
pub struct FakeHttp {
    pub base_url: Url,
    script: Arc<Mutex<Script>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeHttp {
    pub async fn start(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        let script = Arc::new(Mutex::new(Script {
            responses: responses.into_iter().collect(),
            ..Script::default()
        }));
        let router = Router::new().fallback(handle).with_state(script.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            base_url,
            script,
            task,
        }
    }

    pub fn push(&self, response: ScriptedResponse) {
        self.script.lock().unwrap().responses.push_back(response);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.script.lock().unwrap().requests.clone()
    }

    pub fn remaining(&self) -> usize {
        self.script.lock().unwrap().responses.len()
    }
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(State(state): State<Arc<Mutex<Script>>>, request: Request<Body>) -> Response<Body> {
    let received_at = tokio::time::Instant::now();
    let (parts, body) = request.into_parts();
    let body = match to_bytes(body, 16 * 1024 * 1024).await {
        Ok(body) => body.to_vec(),
        Err(_) => return Response::builder().status(413).body(Body::empty()).unwrap(),
    };
    let mut state = state.lock().unwrap();
    state.requests.push(RecordedRequest {
        method: parts.method,
        path_and_query: parts.uri.to_string(),
        headers: parts.headers,
        body,
        received_at,
    });
    let reply = state
        .responses
        .pop_front()
        .unwrap_or_else(|| ScriptedResponse::new(StatusCode::INTERNAL_SERVER_ERROR, ""));
    let mut response = Response::new(reply.body);
    *response.status_mut() = reply.status;
    *response.headers_mut() = reply.headers;
    response
}

/// The fixture scripts one independent scenario per call. Keep the fake
/// alive in the fixture while the runner holds (or reopens) a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Three or more pages in one sync run. Each has at least one distinct upsert.
    Pagination,
    /// A page fails after some metadata was seen. Reopen from the persisted
    /// cursor and return the full, ordered page on the next attempt.
    MidPageFailure,
    /// Final 429 with a documented Retry-After of three seconds.
    Throttled,
    /// Expire the initial token. The first list succeeds with its replacement.
    /// The second list is rejected twice, surfacing Denied.
    TokenRefresh,
    /// Start with `old/report.txt` and rename it to `new/report.txt`. A
    /// stable-ID source reports a move. A key-based source serves the same
    /// bytes under a new ID and reports removal followed by addition, or
    /// completes a fresh enumeration containing only the new key.
    Rename,
    /// An upsert followed by a fetch of a different version.
    VersionRace,
    /// Two pages upserting the same ID with different bytes and versions.
    Replacement,
    /// Two pages, upsert followed by delete when supported. With
    /// worker-managed enumeration, the second page completes a fresh pass
    /// that omits the original item.
    Deletion,
    /// Two pages, upsert followed by a strictly smaller read ACL when supported.
    AclRemoval,
    /// Upsert a valid item. The runner spoofs the item's scope before fetch.
    WrongScope,
    /// The first listed item exceeds the runner's fetch byte limit.
    Oversize,
    /// No changes and at least one UnsupportedMedia skip.
    UnsupportedMedia,
    /// No changes and at least one Invalid skip or a typed Invalid refusal.
    InvalidPath,
    /// The configured route attempts to use a host outside allowHosts.
    WrongHost,
    /// Refuse a request whose URL, token or error body contains the marker.
    Redaction,
}

#[async_trait]
pub trait ConnectorFixture: Send {
    /// Start the vendor-shaped fixture and open its source.
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource>;

    /// Rebuild the connector from the same configured source and fake state,
    /// with no connector state carried from the previous instance.
    async fn reopen(&mut self) -> Box<dyn DocumentSource>;

    /// Assert protocol behavior for the completed scenario using the fake's
    /// recorded calls, e.g. actual refreshed authorization, request count,
    /// Retry-After wait, tenant boundary and supported conditional headers.
    fn verify_requests(&self, scenario: Scenario);

    fn redaction_marker(&self) -> &str;
}

fn upsert(change: &DocChange) -> &DocumentRef {
    match change {
        DocChange::Upsert { item } => item,
        other => panic!("expected an upsert, got {other:?}"),
    }
}

#[derive(Default)]
struct KnownItems {
    items: BTreeMap<String, (String, KnownDocument)>,
    active: Option<ActivePass>,
    opened_pass: bool,
}

struct ActivePass {
    id: String,
    scope: String,
    seen: BTreeSet<String>,
}

#[async_trait]
impl KnownDocumentLookup for KnownItems {
    async fn lookup(&mut self, item_id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.items.get(item_id).map(|(_, item)| item.clone()))
    }

    async fn visited_in_active_pass(&mut self, item_id: &str) -> Result<bool> {
        Ok(self.active.as_ref().is_some_and(|pass| {
            pass.seen.contains(item_id)
                && self
                    .items
                    .get(item_id)
                    .is_some_and(|(scope, _)| *scope == pass.scope)
        }))
    }

    async fn lookup_path(&mut self, path: &LogicalPath) -> Result<Option<(String, KnownDocument)>> {
        let mut matches = self
            .items
            .iter()
            .filter(|(_, (_, item))| &item.path == path);
        let found = matches
            .next()
            .map(|(id, (_, item))| (id.clone(), item.clone()));
        if matches.next().is_some() {
            return Err(DocError::Invalid);
        }
        Ok(found)
    }

    async fn has_present_descendants(&mut self, prefix: &LogicalPath) -> Result<bool> {
        Ok(self.items.values().any(|(_, item)| {
            item.path
                .as_str()
                .strip_prefix(prefix.as_str())
                .is_some_and(|tail| tail.starts_with('/'))
        }))
    }
}

impl KnownItems {
    async fn list(
        &mut self,
        source: &dyn DocumentSource,
        cursor: Option<&Cursor>,
        limits: DocLimits,
    ) -> Result<DocumentListing> {
        let result = self.list_in_run(source, cursor, limits).await;
        if !result.as_ref().is_ok_and(|listing| listing.page.more) {
            self.opened_pass = false;
        }
        result
    }

    async fn list_in_run(
        &mut self,
        source: &dyn DocumentSource,
        cursor: Option<&Cursor>,
        limits: DocLimits,
    ) -> Result<DocumentListing> {
        let listed = source.list_sync_page(cursor, limits, self).await?;
        listed.validate(cursor, limits.max_items)?;
        let superseded = listed.superseded_pass_id();
        if self.opened_pass && superseded.is_some() {
            return Err(DocError::Invalid);
        }
        let listing = &listed.listing.listing;
        match (&listing.enumeration, &self.active) {
            (Some(pass), active)
                if pass.first
                    && active.as_ref().map(|active| active.id.as_str()) == superseded
                    && active
                        .as_ref()
                        .is_none_or(|active| active.scope == pass.scope) =>
            {
                self.active = Some(ActivePass {
                    id: pass.id.clone(),
                    scope: pass.scope.clone(),
                    seen: BTreeSet::new(),
                });
                self.opened_pass = true;
            }
            (Some(pass), Some(active))
                if !pass.first && pass.id == active.id && pass.scope == active.scope => {}
            (None, None) => {}
            _ => return Err(DocError::Invalid),
        }
        for change in &listing.page.changes {
            match change {
                DocChange::Upsert { item }
                | DocChange::Moved { item, .. }
                | DocChange::AccessChanged { item } => {
                    if let Some(active) = &mut self.active {
                        if item.scope == active.scope {
                            active.seen.insert(item.id.clone());
                        }
                    }
                    self.items.insert(
                        item.id.clone(),
                        (
                            item.scope.clone(),
                            KnownDocument {
                                path: item.path.clone(),
                                version: item.version.clone(),
                                principal_digest: Some(principal_digest(&item.read_principals)),
                            },
                        ),
                    );
                }
                DocChange::Delete { id, .. } => {
                    self.items.remove(id);
                }
            }
        }
        for (index, scope) in listed.skip_retirements() {
            let id = listing.page.skipped[*index]
                .id
                .as_ref()
                .expect("validated retirement ID");
            if let Some((known_scope, item)) = self.items.get_mut(id) {
                if known_scope == scope {
                    item.principal_digest = None;
                }
            }
        }
        if let (Some(pass), Some(active)) = (&listing.enumeration, self.active.as_mut()) {
            active.seen.extend(pass.seen.iter().cloned());
            active.seen.extend(
                listing
                    .page
                    .skipped
                    .iter()
                    .filter_map(|skip| skip.id.clone()),
            );
            if pass.complete {
                self.items
                    .retain(|id, (scope, _)| *scope != pass.scope || active.seen.contains(id));
            }
            if !listing.page.more {
                self.active = None;
            }
        }
        Ok(listed.listing.listing)
    }
}

fn assert_cursor_bound() {
    let at_limit = "é".repeat(MAX_CURSOR_BYTES / 2);
    let oversized = Cursor::new(format!("{at_limit}x"));
    assert!(Cursor::try_new(at_limit).is_ok());
    let mut page = ChangePage {
        changes: Vec::new(),
        skipped: Vec::new(),
        next_cursor: Some(oversized.clone()),
        more: false,
    };
    assert_eq!(page.validate(None, 1), Err(DocError::TooLarge));
    page.next_cursor = None;
    assert_eq!(page.validate(Some(&oversized), 1), Err(DocError::TooLarge));
}

async fn assert_rename(source: &dyn DocumentSource, known: &mut KnownItems, limits: DocLimits) {
    let first = known.list(source, None, limits).await.unwrap().page;
    let initial = upsert(&first.changes[0]);
    let old = LogicalPath::new("old/report.txt").unwrap();
    let new = LogicalPath::new("new/report.txt").unwrap();
    assert_eq!(initial.path, old);
    let cursor = first.next_cursor.expect("fixture needs a rename position");
    if source.stable_identity_across_renames() {
        let listing = known.list(source, Some(&cursor), limits).await.unwrap();
        let Some(DocChange::Moved { item, old_path }) = listing.page.changes.first() else {
            panic!("a stable-ID rename must surface as Moved");
        };
        assert_eq!(item.path, new);
        assert_eq!(
            (&item.id, &item.scope, old_path),
            (&initial.id, &initial.scope, &initial.path)
        );
        return;
    }

    assert_ne!(
        source.capabilities().change_detection,
        ChangeDetection::None
    );
    let before = source.fetch(initial, limits).await.unwrap();
    before.validate(initial, limits.max_bytes).unwrap();
    let changes = key_rename_changes(source, known, limits, cursor, initial).await;
    let [DocChange::Delete { id, scope }, DocChange::Upsert { item }] = changes.as_slice() else {
        panic!("a key-based rename must remove the old key before adding the new key");
    };
    assert_eq!((id, scope), (&initial.id, &initial.scope));
    assert_ne!(item.id, initial.id);
    assert_eq!(item.scope, initial.scope);
    assert_eq!(item.path, new);
    let after = source.fetch(item, limits).await.unwrap();
    after.validate(item, limits.max_bytes).unwrap();
    assert!(
        before.bytes == after.bytes,
        "key-based rename changed the bytes"
    );
}

async fn key_rename_changes(
    source: &dyn DocumentSource,
    known: &mut KnownItems,
    limits: DocLimits,
    mut cursor: Cursor,
    initial: &DocumentRef,
) -> Vec<DocChange> {
    let mut pass_id = None;
    let mut changes = Vec::new();
    for _ in 0..64 {
        let listing = known.list(source, Some(&cursor), limits).await.unwrap();
        let page = listing.page;
        if let Some(pass) = listing.enumeration {
            assert_eq!(pass.scope, initial.scope);
            if let Some(id) = &pass_id {
                assert!(!pass.first && pass.id == *id);
            } else {
                assert!(
                    pass.first && changes.is_empty(),
                    "rename needs a fresh pass"
                );
                pass_id = Some(pass.id);
            }
            assert!(
                !pass.seen.contains(&initial.id),
                "the old key is still present"
            );
            assert!(!page
                .skipped
                .iter()
                .any(|skip| skip.id.as_ref() == Some(&initial.id)));
            changes.extend(page.changes);
            if pass.complete {
                // The worker infers the removal when the fresh pass
                // completes without observing the old key.
                changes.insert(
                    0,
                    DocChange::Delete {
                        id: initial.id.clone(),
                        scope: initial.scope.clone(),
                    },
                );
                return changes;
            }
            assert!(page.more, "rename enumeration ended before a complete pass");
        } else {
            assert!(pass_id.is_none(), "rename pass metadata is missing");
            changes.extend(page.changes);
            if !page.more
                && changes
                    .iter()
                    .any(|event| matches!(event, DocChange::Upsert { .. }))
            {
                return changes;
            }
        }
        cursor = page
            .next_cursor
            .expect("rename ended before removing and adding its keys");
    }
    panic!("key-based rename did not complete within 64 pages");
}

/// Panics at the first failing invariant. Use it in each connector crate's
/// async tests, in addition to tests of vendor-specific requests and responses.
pub async fn assert_conformance(fixture: &mut impl ConnectorFixture) {
    assert_cursor_bound();
    let limits = DocLimits {
        max_items: 32,
        max_bytes: 1024 * 1024,
        timeout: Duration::from_secs(10),
    };
    use Scenario::*;

    for scenario in [
        Pagination,
        MidPageFailure,
        Throttled,
        TokenRefresh,
        Rename,
        VersionRace,
        Replacement,
        Deletion,
        AclRemoval,
        WrongScope,
        Oversize,
        UnsupportedMedia,
        InvalidPath,
        WrongHost,
        Redaction,
    ] {
        let source = fixture.start(scenario).await;
        let mut known = KnownItems::default();
        match scenario {
            Pagination => {
                let mut ids = BTreeSet::new();
                let mut pages = 0;
                let mut cursor: Option<Cursor> = None;
                loop {
                    let page = known
                        .list(source.as_ref(), cursor.as_ref(), limits)
                        .await
                        .unwrap_or_else(|error| {
                            panic!("pagination page {} was refused: {error:?}", pages + 1)
                        })
                        .page;
                    assert!(!page.changes.is_empty());
                    for change in &page.changes {
                        assert!(ids.insert(upsert(change).id.clone()));
                    }
                    pages += 1;
                    assert!(pages < 64, "pagination did not terminate");
                    if !page.more {
                        break;
                    }
                    cursor = page.next_cursor;
                }
                assert!(pages >= 3);
            }
            MidPageFailure => {
                let first = known
                    .list(source.as_ref(), None, limits)
                    .await
                    .unwrap()
                    .page;
                let cursor = first
                    .next_cursor
                    .expect("first page must have a resume cursor");
                let persisted = serde_json::to_vec(&cursor).unwrap();
                assert!(matches!(
                    known.list(source.as_ref(), Some(&cursor), limits).await,
                    Err(DocError::Unavailable)
                ));
                drop(source);
                let source = fixture.reopen().await;
                let cursor = serde_json::from_slice(&persisted).unwrap();
                let second = known
                    .list(source.as_ref(), Some(&cursor), limits)
                    .await
                    .unwrap()
                    .page;
                assert!(!second.changes.is_empty());
                second.validate(Some(&cursor), limits.max_items).unwrap();
            }
            Throttled => assert_eq!(
                known.list(source.as_ref(), None, limits).await,
                Err(DocError::Throttled {
                    retry_after: Duration::from_secs(3)
                })
            ),
            TokenRefresh => {
                let first = known
                    .list(source.as_ref(), None, limits)
                    .await
                    .unwrap()
                    .page;
                assert_eq!(
                    known
                        .list(source.as_ref(), first.next_cursor.as_ref(), limits)
                        .await,
                    Err(DocError::Denied)
                );
            }
            Rename => assert_rename(source.as_ref(), &mut known, limits).await,
            Replacement | Deletion | AclRemoval => {
                let first = known.list(source.as_ref(), None, limits).await.unwrap();
                let initial = upsert(&first.page.changes[0]);
                let first_bytes = if scenario == Replacement {
                    let fetched = source.fetch(initial, limits).await.unwrap();
                    fetched.validate(initial, limits.max_bytes).unwrap();
                    Some(fetched.bytes)
                } else {
                    None
                };
                let cursor = first
                    .page
                    .next_cursor
                    .as_ref()
                    .expect("fixture needs two positions");
                let listing = known
                    .list(source.as_ref(), Some(cursor), limits)
                    .await
                    .unwrap();
                let second = listing.page;
                match scenario {
                    Replacement => {
                        let new = upsert(&second.changes[0]);
                        assert_eq!((&initial.id, &initial.scope), (&new.id, &new.scope));
                        assert_ne!(initial.version, new.version);
                        let fetched = source.fetch(new, limits).await.unwrap();
                        fetched.validate(new, limits.max_bytes).unwrap();
                        assert_ne!(first_bytes.unwrap(), fetched.bytes);
                    }
                    Deletion if source.capabilities().change_detection == ChangeDetection::None => {
                        assert!(!second
                            .changes
                            .iter()
                            .any(|e| matches!(e, DocChange::Delete { .. })));
                    }
                    Deletion => {
                        if let Some(pass) = listing.enumeration {
                            assert!(pass.first && pass.complete);
                            assert_eq!(pass.scope, initial.scope);
                            assert!(!pass.seen.contains(&initial.id));
                            assert!(!second
                                .skipped
                                .iter()
                                .any(|skip| skip.id.as_ref() == Some(&initial.id)));
                            assert!(!second.changes.iter().any(|change| match change {
                                DocChange::Upsert { item }
                                | DocChange::Moved { item, .. }
                                | DocChange::AccessChanged { item } => item.id == initial.id,
                                DocChange::Delete { .. } => true,
                            }));
                        } else {
                            assert!(second.changes.contains(&DocChange::Delete {
                                id: initial.id.clone(),
                                scope: initial.scope.clone(),
                            }));
                        }
                    }
                    AclRemoval if source.capabilities().acl_support == AclSupport::None => {
                        assert!(initial.read_principals.is_empty());
                        assert!(!second
                            .changes
                            .iter()
                            .any(|e| matches!(e, DocChange::AccessChanged { .. })));
                    }
                    AclRemoval => {
                        let DocChange::AccessChanged { item } = &second.changes[0] else {
                            panic!("ACL removal must surface as AccessChanged");
                        };
                        assert_eq!((&initial.id, &initial.scope), (&item.id, &item.scope));
                        assert!(item.read_principals.len() < initial.read_principals.len());
                        assert!(item
                            .read_principals
                            .iter()
                            .all(|p| initial.read_principals.contains(p)));
                    }
                    _ => unreachable!(),
                }
            }
            VersionRace | WrongScope | Oversize => {
                let page = known
                    .list(source.as_ref(), None, limits)
                    .await
                    .unwrap()
                    .page;
                let mut item = upsert(&page.changes[0]).clone();
                let mut limits = limits;
                let expected = match scenario {
                    VersionRace => DocError::VersionChanged,
                    WrongScope => {
                        item.scope.push_str("-other-tenant");
                        DocError::OutOfScope
                    }
                    Oversize => {
                        limits.max_bytes = 1;
                        DocError::TooLarge
                    }
                    _ => unreachable!(),
                };
                assert_eq!(source.fetch(&item, limits).await, Err(expected));
            }
            UnsupportedMedia | InvalidPath => {
                let reason = if scenario == UnsupportedMedia {
                    DocError::UnsupportedMedia
                } else {
                    DocError::Invalid
                };
                match known.list(source.as_ref(), None, limits).await {
                    Err(DocError::Invalid) if scenario == InvalidPath => {}
                    result => {
                        let page = result.unwrap().page;
                        assert!(page.changes.is_empty());
                        assert!(page.skipped.iter().any(|skip| skip.reason == reason));
                    }
                }
            }
            WrongHost => assert_eq!(
                known.list(source.as_ref(), None, limits).await,
                Err(DocError::OutOfScope)
            ),
            Redaction => {
                let error = known.list(source.as_ref(), None, limits).await.unwrap_err();
                let marker = fixture.redaction_marker();
                assert!(!marker.is_empty());
                assert!(!format!("{error} {error:?} {:?}", error.to_refusal()).contains(marker));
            }
        }
        fixture.verify_requests(scenario);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocCapabilities, DocPosture, EnumerationPass, FetchedDocument};

    #[derive(Clone)]
    struct RenameSource {
        stable: bool,
        pages: Vec<DocumentListing>,
        supersedes: BTreeMap<usize, &'static str>,
        different_bytes: bool,
        change_detection: ChangeDetection,
    }

    #[async_trait]
    impl DocumentSource for RenameSource {
        fn kind(&self) -> &'static str {
            "fixture"
        }

        fn connector_version(&self) -> &'static str {
            "1"
        }

        fn capabilities(&self) -> DocCapabilities {
            DocCapabilities {
                change_detection: self.change_detection,
                acl_support: AclSupport::None,
                native_export: false,
                version_pinning: true,
            }
        }

        fn stable_identity_across_renames(&self) -> bool {
            self.stable
        }

        async fn probe(&self) -> Result<DocPosture> {
            unreachable!()
        }

        async fn list_changes(&self, cursor: Option<&Cursor>, _: DocLimits) -> Result<ChangePage> {
            Ok(self.scripted_page(cursor).page)
        }

        async fn list_page(
            &self,
            cursor: Option<&Cursor>,
            _: DocLimits,
            _: &mut dyn KnownDocumentLookup,
        ) -> Result<DocumentListing> {
            Ok(self.scripted_page(cursor))
        }

        async fn list_sync_page(
            &self,
            cursor: Option<&Cursor>,
            _: DocLimits,
            _: &mut dyn KnownDocumentLookup,
        ) -> Result<crate::DocumentSyncPage> {
            let index = cursor.map_or(0, |cursor| cursor.as_str().parse::<usize>().unwrap());
            let page = crate::DocumentSyncPage::from(self.pages[index].clone());
            Ok(match self.supersedes.get(&index) {
                Some(&id) => page.superseding(id),
                None => page,
            })
        }

        async fn fetch(&self, item: &DocumentRef, _: DocLimits) -> Result<FetchedDocument> {
            let bytes = if self.different_bytes && item.path.as_str() == "new/report.txt" {
                b"other"
            } else {
                b"bytes"
            };
            Ok(FetchedDocument {
                bytes: bytes.to_vec(),
                media_type: item.media_type.clone(),
                version: item.version.clone(),
            })
        }
    }

    impl RenameSource {
        fn scripted_page(&self, cursor: Option<&Cursor>) -> DocumentListing {
            let index = cursor.map_or(0, |cursor| cursor.as_str().parse::<usize>().unwrap());
            self.pages[index].clone()
        }
    }

    fn reference(id: &str, path: &str) -> DocumentRef {
        DocumentRef {
            id: id.into(),
            scope: "fixture-scope".into(),
            path: LogicalPath::new(path).unwrap(),
            version: "v1".into(),
            size: Some(5),
            media_type: "text/plain".into(),
            modified_at: chrono::DateTime::UNIX_EPOCH,
            read_principals: vec![],
            export_media_type: None,
        }
    }

    fn rename_page(changes: Vec<DocChange>, next: usize, more: bool) -> DocumentListing {
        ChangePage {
            changes,
            skipped: vec![],
            next_cursor: Some(Cursor::new(next.to_string())),
            more,
        }
        .into()
    }

    fn feed_rename() -> RenameSource {
        let old = reference("old/report.txt", "old/report.txt");
        let new = reference("new/report.txt", "new/report.txt");
        let removed = DocChange::Delete {
            id: old.id.clone(),
            scope: old.scope.clone(),
        };
        RenameSource {
            stable: false,
            pages: vec![
                rename_page(vec![DocChange::Upsert { item: old }], 1, false),
                rename_page(vec![removed], 2, true),
                rename_page(vec![DocChange::Upsert { item: new }], 3, false),
            ],
            supersedes: BTreeMap::new(),
            different_bytes: false,
            change_detection: ChangeDetection::FeedWithDeletions,
        }
    }

    async fn check_rename(source: &RenameSource) -> KnownItems {
        let limits = DocLimits {
            max_items: 32,
            max_bytes: 1024,
            timeout: Duration::from_secs(1),
        };
        let mut known = KnownItems::default();
        assert_rename(source, &mut known, limits).await;
        known
    }

    #[tokio::test]
    async fn stable_rename_preserves_id() {
        let mut source = feed_rename();
        source.stable = true;
        source.pages[1] = rename_page(
            vec![DocChange::Moved {
                item: reference("old/report.txt", "new/report.txt"),
                old_path: LogicalPath::new("old/report.txt").unwrap(),
            }],
            2,
            false,
        );
        source.pages.truncate(2);
        check_rename(&source).await;
    }

    #[tokio::test]
    #[should_panic(expected = "a stable-ID rename must surface as Moved")]
    async fn stable_rename_rejects_removal_and_addition() {
        let mut source = feed_rename();
        source.stable = true;
        check_rename(&source).await;
    }

    #[tokio::test]
    async fn key_rename_removes_and_adds_across_pages() {
        check_rename(&feed_rename()).await;
    }

    #[tokio::test]
    async fn visit_lookup_tracks_committed_pages_in_the_active_pass() {
        let limits = DocLimits {
            max_items: 32,
            max_bytes: 1024,
            timeout: Duration::from_secs(1),
        };
        let mut source = feed_rename();
        let upsert = |id| DocChange::Upsert {
            item: reference(id, "report.txt"),
        };
        let mut foreign = reference("foreign", "report.txt");
        foreign.scope = "other-scope".into();
        source.pages[0] = rename_page(
            vec![
                upsert("seen"),
                upsert("old"),
                DocChange::Upsert { item: foreign },
            ],
            1,
            false,
        );
        source.pages[1] = rename_page(vec![upsert("new")], 2, true);
        source.pages[1]
            .page
            .skipped
            .extend(["unknown", "foreign"].map(|id| crate::DocSkip {
                id: Some(id.into()),
                reason: DocError::UnsupportedMedia,
            }));
        source.pages[1].enumeration = Some(EnumerationPass {
            id: "refresh".into(),
            scope: "fixture-scope".into(),
            first: true,
            complete: false,
            seen: vec!["seen".into()],
        });
        source.pages[2] = rename_page(vec![], 3, false);
        source.pages[2].enumeration = Some(EnumerationPass {
            id: "refresh".into(),
            scope: "fixture-scope".into(),
            first: false,
            complete: true,
            seen: vec![],
        });

        let mut known = KnownItems::default();
        let seed = known.list(&source, None, limits).await.unwrap();
        assert!(!known.visited_in_active_pass("seen").await.unwrap());
        let first = known
            .list(&source, seed.page.next_cursor.as_ref(), limits)
            .await
            .unwrap();
        for id in ["seen", "new"] {
            assert!(known.visited_in_active_pass(id).await.unwrap(), "{id}");
        }
        for id in ["old", "unknown", "foreign"] {
            assert!(!known.visited_in_active_pass(id).await.unwrap(), "{id}");
        }
        known
            .list(&source, first.page.next_cursor.as_ref(), limits)
            .await
            .unwrap();
        assert!(known.lookup("new").await.unwrap().is_some());
        assert!(!known.visited_in_active_pass("new").await.unwrap());
    }

    struct PaginationFixture(RenameSource);

    #[async_trait]
    impl ConnectorFixture for PaginationFixture {
        async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
            assert_eq!(
                scenario,
                Scenario::Pagination,
                "only Pagination is scripted"
            );
            self.reopen().await
        }

        async fn reopen(&mut self) -> Box<dyn DocumentSource> {
            Box::new(self.0.clone())
        }

        fn verify_requests(&self, _: Scenario) {}

        fn redaction_marker(&self) -> &str {
            unreachable!()
        }
    }

    #[tokio::test]
    #[should_panic(expected = "pagination page 2 was refused: Invalid")]
    async fn pagination_conformance_refuses_supersession_on_page_two() {
        let mut source = feed_rename();
        source.pages = ["original", "replacement", "replacement"]
            .into_iter()
            .enumerate()
            .map(|(index, pass)| {
                let path = format!("report-{index}.txt");
                let changes = vec![DocChange::Upsert {
                    item: reference(&path, &path),
                }];
                let mut page = rename_page(changes, index + 1, index < 2);
                page.enumeration = Some(EnumerationPass {
                    id: pass.into(),
                    scope: "fixture-scope".into(),
                    first: index < 2,
                    complete: index == 2,
                    seen: vec![],
                });
                page
            })
            .collect();
        source.supersedes.insert(1, "original");
        assert_conformance(&mut PaginationFixture(source)).await;
    }

    #[tokio::test]
    async fn known_items_refuse_chained_and_ping_pong_supersessions() {
        let limits = DocLimits {
            max_items: 32,
            max_bytes: 1024,
            timeout: Duration::from_secs(1),
        };
        for (prior_pass, replacement) in
            [(None, "next"), (Some("old"), "next"), (Some("old"), "old")]
        {
            let mut source = feed_rename();
            source.pages = ["current", replacement]
                .into_iter()
                .enumerate()
                .map(|(index, id)| {
                    let mut page = rename_page(vec![], index + 1, index == 0);
                    page.enumeration = Some(EnumerationPass {
                        id: id.into(),
                        scope: "fixture-scope".into(),
                        first: true,
                        complete: index == 1,
                        seen: vec![],
                    });
                    page
                })
                .collect();
            source.supersedes.insert(1, "current");
            if let Some(id) = prior_pass {
                source.supersedes.insert(0, id);
            }
            let mut known = KnownItems {
                active: prior_pass.map(|id| ActivePass {
                    id: id.into(),
                    scope: "fixture-scope".into(),
                    seen: BTreeSet::new(),
                }),
                ..KnownItems::default()
            };
            let first = known.list(&source, None, limits).await.unwrap();
            let cursor = first.page.next_cursor.as_ref();
            assert_eq!(
                known.list(&source, cursor, limits).await,
                Err(DocError::Invalid)
            );
            assert_eq!(known.active.as_ref().unwrap().id, "current");
            assert!(known.list(&source, cursor, limits).await.is_ok());
        }
    }

    #[tokio::test]
    async fn known_items_refuse_supersession_after_a_continuation_page() {
        let limits = DocLimits {
            max_items: 32,
            max_bytes: 1024,
            timeout: Duration::from_secs(1),
        };
        let mut source = feed_rename();
        source.pages = [("current", true), ("current", false), ("replacement", true)]
            .into_iter()
            .enumerate()
            .map(|(index, (id, first))| {
                let more = index < 2;
                let mut page = rename_page(vec![], index + 1, more);
                page.enumeration = Some(EnumerationPass {
                    id: id.into(),
                    scope: "fixture-scope".into(),
                    first,
                    complete: !more,
                    seen: vec![],
                });
                page
            })
            .collect();
        source.supersedes.insert(2, "current");

        let mut known = KnownItems::default();
        let opening = known.list(&source, None, limits).await.unwrap();
        let continuation = known
            .list(&source, opening.page.next_cursor.as_ref(), limits)
            .await
            .unwrap();
        assert_eq!(
            known
                .list(&source, continuation.page.next_cursor.as_ref(), limits)
                .await,
            Err(DocError::Invalid)
        );
    }

    #[tokio::test]
    async fn key_rename_detects_removal_from_completed_enumeration() {
        let mut source = feed_rename();
        source.pages[1].page.changes.clear();
        for (index, page) in source.pages.iter_mut().enumerate() {
            page.enumeration = Some(EnumerationPass {
                id: if index == 0 { "initial" } else { "renamed" }.into(),
                scope: "fixture-scope".into(),
                first: index <= 1,
                complete: index != 1,
                seen: vec![],
            });
        }
        for change_detection in [
            ChangeDetection::FeedWithDeletions,
            ChangeDetection::FullEnumeration,
        ] {
            source.change_detection = change_detection;
            let mut known = check_rename(&source).await;
            assert!(known.lookup("old/report.txt").await.unwrap().is_none());
            assert!(known.lookup("new/report.txt").await.unwrap().is_some());
            let old = LogicalPath::new("old/report.txt").unwrap();
            let new = LogicalPath::new("new/report.txt").unwrap();
            assert!(known.lookup_path(&old).await.unwrap().is_none());
            assert_eq!(
                known.lookup_path(&new).await.unwrap().unwrap().0,
                "new/report.txt"
            );
            let old_dir = LogicalPath::new("old").unwrap();
            let new_dir = LogicalPath::new("new").unwrap();
            assert!(!known.has_present_descendants(&old_dir).await.unwrap());
            assert!(known.has_present_descendants(&new_dir).await.unwrap());
        }
    }

    #[tokio::test]
    #[should_panic(expected = "rename enumeration ended before a complete pass")]
    async fn key_rename_rejects_incomplete_enumeration() {
        let mut source = feed_rename();
        source.pages[1] = source.pages.pop().unwrap();
        source.pages[1].enumeration = Some(EnumerationPass {
            id: "partial".into(),
            scope: "fixture-scope".into(),
            first: true,
            complete: false,
            seen: vec![],
        });
        check_rename(&source).await;
    }

    #[tokio::test]
    #[should_panic(
        expected = "a key-based rename must remove the old key before adding the new key"
    )]
    async fn key_rename_rejects_addition_before_removal() {
        let mut source = feed_rename();
        let added = source.pages.pop().unwrap().page.changes.pop().unwrap();
        source.pages[1].page.changes.insert(0, added);
        source.pages[1].page.more = false;
        check_rename(&source).await;
    }

    #[tokio::test]
    #[should_panic(
        expected = "a key-based rename must remove the old key before adding the new key"
    )]
    async fn key_rename_rejects_a_move() {
        let mut source = feed_rename();
        source.pages[1].page.changes.insert(
            0,
            DocChange::Moved {
                item: reference("old/report.txt", "new/report.txt"),
                old_path: LogicalPath::new("old/report.txt").unwrap(),
            },
        );
        check_rename(&source).await;
    }

    #[tokio::test]
    #[should_panic(expected = "key-based rename changed the bytes")]
    async fn key_rename_rejects_different_bytes() {
        let mut source = feed_rename();
        source.different_bytes = true;
        check_rename(&source).await;
    }

    #[test]
    fn oversized_cursors_are_refused_in_both_directions() {
        assert_cursor_bound();
    }
}
