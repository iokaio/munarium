// SPDX-License-Identifier: Apache-2.0
//! Stateful worker coverage. Run with the URL of a disposable Matrix database.

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use chrono::Utc;
use munarium_matrix_docsource::{
    principal_digest, AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocChange,
    DocLimits, DocPosture, DocumentListing, DocumentListingWithProvenance, DocumentProvenance,
    DocumentRef, DocumentSource, DocumentSyncPage, EnumerationPass, FetchedDocument, KnownDocument,
    KnownDocumentLookup, LogicalPath, PrincipalKind, ReadPrincipal, Result, MAX_CURSOR_BYTES,
    MAX_PROVENANCE_FIELDS,
};
use munarium_matrix_server_client::{MockServer, ServerClient, ServerError};
use munarium_matrix_store::{
    document_sources::{DocumentEnumerationPage, DocumentMeter, DocumentSourceKey},
    new_id,
    query_documents::StagedQueryDocument,
    session, BudgetOutcome, MatrixStore,
};
use munarium_matrix_types::{parse_asset, Asset};
use munarium_matrix_workers::document_sync::run_document_sync;

const ASSET: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: manuals, version: 1}
spec:
  connector: box
  connection: {settings: {baseUrl: "https://example.com"}}
  egress: {allowHosts: [example.com]}
  scope: {id: "example-tenant/site-1", pathPrefix: manuals, mediaTypes: [text/plain]}
  maxBytes: 1024
  serverTargets:
    readers: {label: manuals, pathPrefix: uploads/readers, principal: loader, credentialRef: env:MANUAL_INGEST}
  aclMapping: { "group:reader-group": readers }
  unmapped: skip
"#;

type PathLookupResult = Result<Option<(String, KnownDocument)>>;

struct Source {
    kind: &'static str,
    acl_support: AclSupport,
    pages: BTreeMap<String, DocumentListing>,
    change_detection: ChangeDetection,
    expected_known: Vec<(&'static str, Option<KnownDocument>)>,
    expected_visits: Vec<(&'static str, bool)>,
    expected_paths: Vec<(&'static str, PathLookupResult)>,
    expected_descendants: Vec<(&'static str, bool)>,
    provenance: BTreeMap<usize, DocumentProvenance>,
    supersedes: BTreeMap<&'static str, &'static str>,
    unavailable_at: Option<&'static str>,
    skip_retirements: Vec<(usize, String)>,
    cancel_on_fetch: Option<(String, Arc<AtomicBool>)>,
}

impl Source {
    fn interrupted_at(mut self, cursor: &'static str) -> Self {
        self.unavailable_at = Some(cursor);
        self
    }
}

#[async_trait::async_trait]
impl DocumentSource for Source {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn connector_version(&self) -> &'static str {
        "test"
    }
    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: self.change_detection,
            acl_support: self.acl_support,
            native_export: false,
            version_pinning: true,
        }
    }
    async fn probe(&self) -> Result<DocPosture> {
        unreachable!("sync never uses a probe as proof of item access")
    }
    async fn list_changes(&self, cursor: Option<&Cursor>, _: DocLimits) -> Result<ChangePage> {
        Ok(self.pages[cursor.map_or("", Cursor::as_str)].page.clone())
    }
    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        _: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        for (id, expected) in &self.expected_known {
            assert_eq!(known.lookup(id).await?, *expected, "known state for {id}");
        }
        for (path, expected) in &self.expected_paths {
            assert_eq!(
                known.lookup_path(&LogicalPath::new(*path)?).await,
                *expected
            );
        }
        for (prefix, expected) in &self.expected_descendants {
            assert_eq!(
                known
                    .has_present_descendants(&LogicalPath::new(*prefix)?)
                    .await?,
                *expected,
                "{prefix}"
            );
        }
        let cursor = cursor.map_or("", Cursor::as_str);
        if self.unavailable_at == Some(cursor) {
            return Err(munarium_matrix_docsource::DocError::Unavailable);
        }
        for (id, expected) in &self.expected_visits {
            assert_eq!(
                known.visited_in_active_pass(id).await?,
                *expected,
                "active pass visit for {id} at cursor {cursor}"
            );
        }
        Ok(self.pages[cursor].clone())
    }
    async fn list_page_with_provenance(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListingWithProvenance> {
        Ok(DocumentListingWithProvenance {
            listing: self.list_page(cursor, limits, known).await?,
            provenance: self.provenance.clone(),
        })
    }
    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        let listed = self
            .list_page_with_provenance(cursor, limits, known)
            .await?;
        let page = DocumentSyncPage::from(listed);
        let mut page = match self.supersedes.get(cursor.map_or("", Cursor::as_str)) {
            Some(&id) => page.superseding(id),
            None => page,
        };
        for (index, scope) in &self.skip_retirements {
            page = page.retiring_skip(*index, scope.clone());
        }
        Ok(page)
    }
    async fn fetch(&self, item: &DocumentRef, _: DocLimits) -> Result<FetchedDocument> {
        if let Some((id, flag)) = &self.cancel_on_fetch {
            if id == &item.id {
                flag.store(true, Ordering::Release);
            }
        }
        Ok(FetchedDocument {
            media_type: item.fetch_media_type().into(),
            version: item.version.clone(),
            bytes: format!("content for {} {}", item.id, item.version).into_bytes(),
        })
    }
}

fn item(id: &str, mapped: bool) -> DocumentRef {
    DocumentRef {
        id: id.into(),
        scope: "example-tenant/site-1".into(),
        path: LogicalPath::new(format!("manuals/{id}.txt")).unwrap(),
        version: "version-1".into(),
        size: None,
        media_type: "text/plain".into(),
        modified_at: Utc::now(),
        export_media_type: None,
        read_principals: if mapped {
            vec![ReadPrincipal {
                kind: PrincipalKind::Group,
                id: "reader-group".into(),
            }]
        } else {
            vec![ReadPrincipal {
                kind: PrincipalKind::User,
                id: "unknown-reader".into(),
            }]
        },
    }
}

fn page(changes: Vec<DocChange>, next: &str, more: bool) -> ChangePage {
    ChangePage {
        changes,
        next_cursor: Some(Cursor::new(next)),
        skipped: Vec::new(),
        more,
    }
}

fn setup(pages: &[(&str, ChangePage)]) -> Source {
    listings(
        &pages
            .iter()
            .map(|(cursor, page)| (*cursor, page.clone().into()))
            .collect::<Vec<_>>(),
        ChangeDetection::FeedWithDeletions,
    )
}

fn listings(pages: &[(&str, DocumentListing)], change_detection: ChangeDetection) -> Source {
    Source {
        kind: "box",
        acl_support: AclSupport::PerItem,
        pages: pages
            .iter()
            .map(|(cursor, page)| (cursor.to_string(), page.clone()))
            .collect(),
        change_detection,
        expected_known: Vec::new(),
        expected_visits: Vec::new(),
        expected_paths: Vec::new(),
        expected_descendants: Vec::new(),
        provenance: BTreeMap::new(),
        supersedes: BTreeMap::new(),
        unavailable_at: None,
        skip_retirements: Vec::new(),
        cancel_on_fetch: None,
    }
}

fn scan(
    id: &str,
    scope: &str,
    first: bool,
    complete: bool,
    listing: ChangePage,
    seen: &[&str],
) -> DocumentListing {
    DocumentListing {
        page: listing,
        enumeration: Some(EnumerationPass {
            id: id.into(),
            scope: scope.into(),
            first,
            complete,
            seen: seen.iter().map(ToString::to_string).collect(),
        }),
    }
}

fn full(pages: &[(&str, DocumentListing)]) -> Source {
    listings(pages, ChangeDetection::FullEnumeration)
}

async fn store() -> MatrixStore {
    static MIGRATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL")
        .expect("opt in by setting MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL for an owned disposable database");
    let store = MatrixStore::connect(&url, 2)
        .await
        .expect("test database is reachable");
    let _migration = MIGRATION_LOCK.lock().await;
    store
        .migrate()
        .await
        .expect("document-source migrations apply");
    store
}

/// The limit for a silent transaction, as a new connection reports it.
async fn idle_limit(url: &str) -> String {
    let store = MatrixStore::connect(url, 1).await.unwrap();
    sqlx::query_scalar("SHOW idle_in_transaction_session_timeout")
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn a_silent_client_loses_its_locks_but_waiting_work_keeps_them() {
    let store = store().await;
    let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL").unwrap();
    assert_eq!(idle_limit(&url).await, "1min");
    // A shorter limit of the operator stays. A longer one does not.
    for (own, expected) in [(2_000, "2s"), (600_000, "1min")] {
        let mark = if url.contains('?') { '&' } else { '?' };
        let own = format!("{url}{mark}options=-c%20idle_in_transaction_session_timeout%3D{own}");
        assert_eq!(idle_limit(&own).await, expected);
    }

    // The same with one second instead of 60.
    let limited = session::pool_options(std::time::Duration::from_secs(1))
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let tenant = new_id("silent-test");
    let mut silent = limited.begin().await.unwrap();
    // The lock of `reserve_budget`.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || '/' || $2, 0))")
        .bind(&tenant)
        .bind("ledger")
        .execute(&mut *silent)
        .await
        .unwrap();
    let granted = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        store.reserve_budget(&tenant, "ledger", 1, Some(10)),
    )
    .await
    .expect("a silent client must not keep the budget of a source")
    .unwrap();
    assert!(matches!(granted, BudgetOutcome::Granted(_)));
    assert!(sqlx::query("SELECT 1").execute(&mut *silent).await.is_err());
    drop(silent);

    // A page may wait longer for its source, and a query document for Server.
    let key = DocumentSourceKey {
        tenant: tenant.clone(),
        asset_ref: "manuals@1".into(),
    };
    let limited = MatrixStore::from_pool(limited);
    let mut page = limited
        .begin_document_sync_page(&key)
        .await
        .unwrap()
        .unwrap();
    let document = limited
        .reserve_query_document(&StagedQueryDocument {
            path: format!("{tenant}/report.md"),
            tenant,
            document_ref: "report@1".into(),
            slice: Utc::now().date_naive(),
            fingerprint: "fixture".into(),
            body: b"fixture".to_vec(),
            metadata: serde_json::json!([]),
            published: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    page.record_skip("empty.md", "empty").await.unwrap();
    document.mark_published().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn document_skip_diagnostics_are_transactional_and_tenant_scoped() {
    let store = store().await;
    let key = DocumentSourceKey {
        tenant: new_id("skip-test"),
        asset_ref: "manuals@1".into(),
    };
    let mut page = store.begin_document_page(&key).await.unwrap();
    assert!(page.bind_scope("test-scope").await.unwrap());
    page.start_enumeration("first".into()).unwrap();
    page.record_skip("empty.md", "empty").await.unwrap();
    page.commit_listing(
        None,
        &BTreeMap::new(),
        &[],
        &DocumentMeter::default(),
        Some(DocumentEnumerationPage {
            seen: &[],
            complete: true,
        }),
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    let skips = store.list_document_skips(&key, "", 10).await.unwrap();
    assert_eq!(skips.len(), 1);
    assert_eq!(
        (&skips[0].item_id[..], &skips[0].reason[..]),
        ("empty.md", "empty")
    );
    let other = DocumentSourceKey {
        tenant: new_id("other-tenant"),
        asset_ref: key.asset_ref.clone(),
    };
    assert!(store
        .list_document_skips(&other, "", 10)
        .await
        .unwrap()
        .is_empty());

    // A rolled-back page cannot expose new skips or clear old ones.
    let mut page = store.begin_document_page(&key).await.unwrap();
    page.clear_skip("empty.md").await.unwrap();
    page.record_skip("partial.pdf", "temporary").await.unwrap();
    drop(page);
    let skips = store.list_document_skips(&key, "", 10).await.unwrap();
    assert_eq!(skips.len(), 1);
    assert_eq!(skips[0].item_id, "empty.md");

    // The sweep occurs only after a complete later enumeration.
    let mut page = store.begin_document_page(&key).await.unwrap();
    page.start_enumeration("second".into()).unwrap();
    page.commit_listing(
        None,
        &BTreeMap::new(),
        &[],
        &DocumentMeter::default(),
        Some(DocumentEnumerationPage {
            seen: &[],
            complete: true,
        }),
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    assert!(store
        .list_document_skips(&key, "", 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn folder_skips_are_visible_and_removed_only_after_a_completed_scan() {
    use munarium_matrix_docsource::{DocError, DocSkip};
    use munarium_matrix_types::document_sources::DocumentConnector;

    let store = store().await;
    let key = key();
    let mut spec = spec().spec;
    spec.connector = DocumentConnector::Folder;
    spec.source_class = Some("readers".into());
    spec.acl_mapping.clear();
    let scope = spec.scope.id.clone();
    let mut initial_page = page(vec![], "next", false);
    initial_page.skipped.push(DocSkip {
        id: Some("empty.md".into()),
        reason: DocError::Empty,
    });
    let mut source = full(&[("", scan("initial", &scope, true, true, initial_page, &[]))]);
    source.kind = "folder";
    source.acl_support = AclSupport::None;
    let server = MockServer::new();
    let clients = client(&server);
    let outcome = run_document_sync(
        &store,
        &key,
        &source,
        &spec,
        &clients,
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    assert_eq!(outcome.meter.skips.get("empty"), Some(&1));
    let skips = store.list_document_skips(&key, "", 10).await.unwrap();
    assert_eq!(skips.len(), 1);
    assert_eq!(
        (&skips[0].item_id[..], &skips[0].reason[..]),
        ("empty.md", "empty")
    );

    let mut incomplete = full(&[(
        "next",
        scan(
            "next-pass",
            &scope,
            true,
            false,
            page(vec![], "retry", false),
            &[],
        ),
    )]);
    incomplete.kind = "folder";
    incomplete.acl_support = AclSupport::None;
    run_document_sync(
        &store,
        &key,
        &incomplete,
        &spec,
        &clients,
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    assert_eq!(
        store.list_document_skips(&key, "", 10).await.unwrap().len(),
        1
    );

    let mut complete = full(&[(
        "next",
        scan(
            "final",
            &scope,
            true,
            true,
            page(vec![], "done", false),
            &[],
        ),
    )]);
    complete.kind = "folder";
    complete.acl_support = AclSupport::None;
    run_document_sync(
        &store,
        &key,
        &complete,
        &spec,
        &clients,
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    assert!(store
        .list_document_skips(&key, "", 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn folder_scan_keeps_its_committed_cursor_until_a_complete_pass() {
    use munarium_matrix_types::document_sources::DocumentConnector;
    let store = store().await;
    let key = key();
    let mut spec = spec().spec;
    spec.connector = DocumentConnector::Folder;
    spec.source_class = Some("readers".into());
    spec.acl_mapping.clear();
    let scope = spec.scope.id.clone();
    let pages = [
        (
            "",
            scan(
                "pass",
                &scope,
                true,
                false,
                page(vec![], "inflight", true),
                &[],
            ),
        ),
        (
            "inflight",
            scan(
                "pass",
                &scope,
                false,
                true,
                page(vec![], "committed", false),
                &[],
            ),
        ),
    ];
    let mut source = full(&pages).interrupted_at("inflight");
    source.kind = "folder";
    source.acl_support = AclSupport::None;
    let server = MockServer::new();
    let clients = client(&server);
    assert!(run_document_sync(
        &store,
        &key,
        &source,
        &spec,
        &clients,
        &AtomicBool::new(false)
    )
    .await
    .is_err());
    let positions: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT cursor, pending_cursor FROM matrix.document_source_cursors WHERE tenant_id = $1 AND asset_ref = $2",
    ).bind(&key.tenant).bind(&key.asset_ref).fetch_one(store.pool()).await.unwrap();
    assert_eq!(positions, (None, Some("inflight".into())));

    source.unavailable_at = None;
    run_document_sync(
        &store,
        &key,
        &source,
        &spec,
        &clients,
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    let positions: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT cursor, pending_cursor FROM matrix.document_source_cursors WHERE tenant_id = $1 AND asset_ref = $2",
    ).bind(&key.tenant).bind(&key.asset_ref).fetch_one(store.pool()).await.unwrap();
    assert_eq!(positions, (Some("committed".into()), None));
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn real_folder_source_rescans_edits_additions_and_deletions() {
    use munarium_matrix_docsource_folder::{scope_id, FolderDocumentSource};

    struct FailOneFetch<'a>(&'a FolderDocumentSource);
    #[async_trait::async_trait]
    impl DocumentSource for FailOneFetch<'_> {
        fn kind(&self) -> &'static str {
            self.0.kind()
        }
        fn connector_version(&self) -> &'static str {
            self.0.connector_version()
        }
        fn capabilities(&self) -> DocCapabilities {
            self.0.capabilities()
        }
        fn incomplete_cursor(&self, cursor: &Cursor) -> Result<Cursor> {
            self.0.incomplete_cursor(cursor)
        }
        async fn probe(&self) -> Result<DocPosture> {
            self.0.probe().await
        }
        async fn list_changes(
            &self,
            cursor: Option<&Cursor>,
            limits: DocLimits,
        ) -> Result<ChangePage> {
            self.0.list_changes(cursor, limits).await
        }
        async fn list_sync_page(
            &self,
            cursor: Option<&Cursor>,
            limits: DocLimits,
            known: &mut dyn KnownDocumentLookup,
        ) -> Result<DocumentSyncPage> {
            self.0.list_sync_page(cursor, limits, known).await
        }
        async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
            if item.id == "a.txt" {
                return Err(munarium_matrix_docsource::DocError::VersionChanged);
            }
            self.0.fetch(item, limits).await
        }
    }

    let store = store().await;
    let key = key();
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join("documents");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), b"Fictional first edition").unwrap();
    std::fs::write(folder.join("empty.txt"), []).unwrap();
    let scope = scope_id("manuals", "documents", "readers").unwrap();
    let yaml = format!(
        r#"
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {{name: manuals, version: 1}}
spec:
  connector: folder
  connection: {{settings: {{path: documents}}}}
  egress: {{allowHosts: []}}
  scope: {{id: "{scope}", mediaTypes: [text/plain]}}
  maxBytes: 1024
  serverTargets:
    readers: {{label: manuals, pathPrefix: uploads/readers, principal: loader, credentialRef: env:MANUAL_INGEST}}
  sourceClass: readers
  unmapped: skip
"#
    );
    let asset = parse_asset(&yaml).unwrap();
    assert!(asset.validate().is_empty(), "{:?}", asset.validate());
    store.apply_asset(&key.tenant, &asset, &yaml).await.unwrap();
    let Asset::DocumentSource(doc) = asset else {
        panic!("document source expected")
    };
    let source = FolderDocumentSource::from_asset(&doc, directory.path().to_owned()).unwrap();
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    run_document_sync(&store, &key, &source, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    let mut page = store.begin_document_page(&key).await.unwrap();
    let first = page.item("a.txt").await.unwrap().unwrap();
    assert!(first.present);
    assert!(first.version.starts_with("sha256:"));
    drop(page);
    assert_eq!(
        store.list_document_skips(&key, "", 10).await.unwrap()[0].reason,
        "empty"
    );
    assert_eq!(server.document_count(), 1);

    let unchanged = run_document_sync(&store, &key, &source, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(unchanged.meter.unchanged, 1);
    assert_eq!(server.document_count(), 1);

    std::fs::write(folder.join("a.txt"), b"Fictional revised edition").unwrap();
    std::fs::write(folder.join("b.txt"), b"Fictional addition").unwrap();
    let partial = run_document_sync(
        &store,
        &key,
        &FailOneFetch(&source),
        &doc.spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(partial.meter.skips.get("version_changed"), Some(&1));
    let mut page = store.begin_document_page(&key).await.unwrap();
    assert_eq!(
        page.item("a.txt").await.unwrap().unwrap().version,
        first.version
    );
    assert!(page.item("b.txt").await.unwrap().unwrap().present);
    drop(page);
    assert!(store
        .list_document_skips(&key, "", 10)
        .await
        .unwrap()
        .iter()
        .any(|skip| skip.item_id == "a.txt" && skip.reason == "version_changed"));
    run_document_sync(&store, &key, &source, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    let mut page = store.begin_document_page(&key).await.unwrap();
    let revised = page.item("a.txt").await.unwrap().unwrap();
    assert_ne!(revised.version, first.version);
    assert!(page.item("b.txt").await.unwrap().unwrap().present);
    drop(page);
    assert_eq!(server.document_count(), 2);

    // A cloud client can temporarily expose a download under a partial name.
    // Its prior published path must not be inferred deleted by this scan.
    std::fs::rename(folder.join("b.txt"), folder.join("b.txt.part")).unwrap();
    run_document_sync(&store, &key, &source, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    let mut page = store.begin_document_page(&key).await.unwrap();
    assert!(page.item("b.txt").await.unwrap().unwrap().present);
    drop(page);
    let skips = store.list_document_skips(&key, "", 10).await.unwrap();
    assert!(skips
        .iter()
        .any(|skip| skip.item_id == "b.txt.part" && skip.reason == "temporary"));
    assert!(!store
        .list_document_denials(&key.tenant, "", 100)
        .await
        .unwrap()
        .iter()
        .any(|event| event.item_id == "b.txt"));
    std::fs::rename(folder.join("b.txt.part"), folder.join("b.txt")).unwrap();

    std::fs::remove_file(folder.join("a.txt")).unwrap();
    run_document_sync(&store, &key, &source, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    let mut page = store.begin_document_page(&key).await.unwrap();
    assert!(!page.item("a.txt").await.unwrap().unwrap().present);
    drop(page);
    let denials = store
        .list_document_denials(&key.tenant, "", 100)
        .await
        .unwrap();
    assert!(denials
        .iter()
        .any(|event| event.item_id == "a.txt" && event.reason == "deleted"));
    std::fs::rename(folder.join("b.txt"), folder.join("renamed.txt")).unwrap();
    // Reopen the connector to exercise durable state rather than process memory.
    let reopened = FolderDocumentSource::from_asset(&doc, directory.path().to_owned()).unwrap();
    run_document_sync(&store, &key, &reopened, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    let mut page = store.begin_document_page(&key).await.unwrap();
    assert!(!page.item("b.txt").await.unwrap().unwrap().present);
    assert!(page.item("renamed.txt").await.unwrap().unwrap().present);
    drop(page);
    let denials = store
        .list_document_denials(&key.tenant, "", 100)
        .await
        .unwrap();
    assert!(denials
        .iter()
        .any(|event| event.item_id == "b.txt" && event.reason == "deleted"));
    let before = server.document_count();
    run_document_sync(&store, &key, &reopened, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(server.document_count(), before);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn folder_polls_are_durable_and_do_not_duplicate_pending_jobs() {
    let store = store().await;
    let tenant = new_id("folder-poll-test");
    let yaml = ASSET
        .replace("connector: box", "connector: folder")
        .replace(
            "settings: {baseUrl: \"https://example.com\"}",
            "settings: {path: documents}",
        )
        .replace("allowHosts: [example.com]", "allowHosts: []")
        .replace(", pathPrefix: manuals", "")
        .replace(
            "aclMapping: { \"group:reader-group\": readers }",
            "sourceClass: readers",
        );
    let asset = parse_asset(&yaml).unwrap();
    assert!(asset.validate().is_empty(), "{:?}", asset.validate());
    store.apply_asset(&tenant, &asset, &yaml).await.unwrap();
    assert!(store.enqueue_due_folder_poll(60).await.unwrap());
    let first = store
        .enqueue_document_sync(&tenant, "manuals@1")
        .await
        .unwrap();
    let second = store
        .enqueue_document_sync(&tenant, "manuals@1")
        .await
        .unwrap();
    assert_eq!(first, second);
    let (count,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM matrix.sync_jobs WHERE tenant_id = $1 AND is_document",
    )
    .bind(&tenant)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);
    store
        .finish_sync_job(&first, "done", None, None)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE matrix.folder_poll_schedules SET next_poll_at = now() WHERE tenant_id = $1",
    )
    .bind(&tenant)
    .execute(store.pool())
    .await
    .unwrap();
    assert!(store.enqueue_due_folder_poll(60).await.unwrap());
    let next = store
        .enqueue_document_sync(&tenant, "manuals@1")
        .await
        .unwrap();
    assert_ne!(first, next);
    let next_yaml = yaml.replace("name: manuals, version: 1", "name: manuals, version: 2");
    let next_asset = parse_asset(&next_yaml).unwrap();
    store
        .apply_asset(&tenant, &next_asset, &next_yaml)
        .await
        .unwrap();
    let (version,): (i32,) = sqlx::query_as("SELECT asset_version FROM matrix.folder_poll_schedules WHERE tenant_id = $1 AND source_name = 'manuals'")
        .bind(&tenant).fetch_one(store.pool()).await.unwrap();
    assert_eq!(version, 2);
    let newer_yaml = ASSET.replace("name: manuals, version: 1", "name: manuals, version: 5");
    store
        .apply_asset(&tenant, &parse_asset(&newer_yaml).unwrap(), &newer_yaml)
        .await
        .unwrap();
    let old_yaml = yaml.replace("name: manuals, version: 1", "name: manuals, version: 4");
    store
        .apply_asset(&tenant, &parse_asset(&old_yaml).unwrap(), &old_yaml)
        .await
        .unwrap();
    let (count,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM matrix.folder_poll_schedules WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(
        count, 0,
        "an older folder asset must not resurrect a schedule"
    );
}

fn spec() -> Box<munarium_matrix_types::DocumentSourceDoc> {
    let parsed = parse_asset(ASSET).unwrap();
    assert!(parsed.validate().is_empty(), "{:?}", parsed.validate());
    let Asset::DocumentSource(doc) = parsed else {
        unreachable!()
    };
    doc
}

fn key() -> DocumentSourceKey {
    DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        asset_ref: "manuals@1".into(),
    }
}

fn client(server: &MockServer) -> BTreeMap<String, Box<dyn ServerClient>> {
    BTreeMap::from([(
        "readers".into(),
        Box::new(server.clone()) as Box<dyn ServerClient>,
    )])
}

async fn cursor(store: &MatrixStore, key: &DocumentSourceKey) -> Option<String> {
    store
        .begin_document_page(key)
        .await
        .unwrap()
        .cursor()
        .map(str::to_owned)
}

fn derived_fixture() -> (DocumentRef, DocumentProvenance) {
    let item = DocumentRef {
        path: LogicalPath::new("manuals/derived.md").unwrap(),
        media_type: "text/html".into(),
        export_media_type: Some("text/markdown".into()),
        ..item("derived", true)
    };
    let provenance = DocumentProvenance {
        source_item_id: item.id.clone(),
        source_version: item.version.clone(),
        source_media_type: item.media_type.clone(),
        export_media_type: item.fetch_media_type().into(),
        exporter_version: "fixture-exporter-1".into(),
        attributes: BTreeMap::from([("representation".into(), "storage".into())]),
    };
    (item, provenance)
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn derived_provenance_round_trips_in_the_committed_uploads_tenant() {
    let store = store().await;
    let key = key();
    let neighbor = DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        ..key.clone()
    };
    let mut spec = spec().spec;
    spec.scope.media_types = vec!["text/markdown".into()];
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let (item, provenance) = derived_fixture();
    let change = DocChange::Upsert { item: item.clone() };
    let mut listing = setup(&[("", page(vec![change.clone()], "saved", false))]);
    run_document_sync(&store, &neighbor, &listing, &spec, &clients, &cancel)
        .await
        .unwrap();
    listing.provenance.insert(0, provenance.clone());
    run_document_sync(&store, &key, &listing, &spec, &clients, &cancel)
        .await
        .unwrap();

    let scope = spec.scope.id.as_str();
    let read_status = |partition| store.document_source_item_status(partition, scope, &item.id);
    let status = read_status(&key).await.unwrap().unwrap();
    assert_eq!(status.asset_ref, key.asset_ref);
    assert_eq!(status.item_id, item.id);
    assert_eq!(
        serde_json::from_value::<DocumentProvenance>(status.provenance.unwrap()).unwrap(),
        provenance
    );
    let other = read_status(&neighbor).await.unwrap().unwrap();
    assert_ne!(other.server_path, status.server_path);
    assert!(other.provenance.is_none());
    assert!(store
        .document_source_item_status(&key, "another-scope", &item.id)
        .await
        .unwrap()
        .is_none());
    let another_version = DocumentSourceKey {
        asset_ref: "manuals@2".into(),
        ..key.clone()
    };
    assert!(read_status(&another_version).await.unwrap().is_none());

    let mut refreshed = provenance;
    refreshed.exporter_version = "fixture-exporter-2".into();
    let mut replay = setup(&[("saved", page(vec![change], "after-replay", false))]);
    replay.provenance.insert(0, refreshed.clone());
    let outcome = run_document_sync(&store, &key, &replay, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(outcome.meter.unchanged, 1);
    assert_eq!(
        read_status(&key).await.unwrap().unwrap().provenance,
        Some(serde_json::to_value(refreshed).unwrap())
    );

    let deletion = setup(&[(
        "after-replay",
        page(
            vec![DocChange::Delete {
                id: item.id.clone(),
                scope: spec.scope.id.clone(),
            }],
            "deleted",
            false,
        ),
    )]);
    run_document_sync(&store, &key, &deletion, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert!(read_status(&key).await.unwrap().is_none());
    assert!(read_status(&neighbor).await.unwrap().is_some());
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn oversized_provenance_cannot_publish_or_advance_the_cursor() {
    let store = store().await;
    let key = key();
    let mut spec = spec().spec;
    spec.scope.media_types = vec!["text/markdown".into()];
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let (item, mut provenance) = derived_fixture();
    provenance.attributes = (0..=MAX_PROVENANCE_FIELDS)
        .map(|index| (format!("fixture-{index}"), "value".into()))
        .collect();
    let mut listing = setup(&[(
        "",
        page(vec![DocChange::Upsert { item }], "not-committed", false),
    )]);
    listing.provenance.insert(0, provenance);
    let refused = run_document_sync(&store, &key, &listing, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "result_too_large");
    assert_eq!(cursor(&store, &key).await, None);
    assert_eq!(server.document_count(), 0);
}

fn class_assets() -> [(String, Asset); 2] {
    let original = ASSET.replace("connector: box", "connector: s3").replace(
        "aclMapping: { \"group:reader-group\": readers }",
        "sourceClass: readers",
    );
    let newer = original
        .replace("version: 1", "version: 2")
        .replace("readers", "editors")
        .replace("env:MANUAL_INGEST", "env:EDITOR_INGEST");
    [original, newer].map(|yaml| {
        let asset = parse_asset(&yaml).unwrap();
        assert!(asset.validate().is_empty());
        (yaml, asset)
    })
}

fn object_feed(pages: &[(&str, ChangePage)]) -> Source {
    let mut source = setup(pages);
    source.kind = "s3";
    source.acl_support = AclSupport::None;
    source
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn source_class_uploads_and_class_changes_retire_only_the_tenants_old_upload() {
    let store = store().await;
    let key = key();
    let neighbor = DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        ..key.clone()
    };
    let [(original, asset), (newer, replacement)] = class_assets();
    let Asset::DocumentSource(doc) = &asset else {
        unreachable!()
    };
    let Asset::DocumentSource(revised) = &replacement else {
        unreachable!()
    };
    let readers = MockServer::new();
    let editors = MockServer::new();
    let mut clients = client(&readers);
    clients.insert("editors".into(), Box::new(editors.clone()));
    let cancel = AtomicBool::new(false);
    let mut reference = item("key", true);
    reference.read_principals.clear();
    let source = object_feed(&[
        (
            "",
            page(vec![DocChange::Upsert { item: reference }], "saved", false),
        ),
        ("saved", page(vec![], "saved", false)),
    ]);

    for partition in [&key, &neighbor] {
        store
            .apply_asset(&partition.tenant, &asset, &original)
            .await
            .unwrap();
        run_document_sync(&store, partition, &source, &doc.spec, &clients, &cancel)
            .await
            .unwrap();
    }
    assert_eq!(readers.document_count(), 2);
    let original_path = store
        .begin_document_page(&key)
        .await
        .unwrap()
        .item("key")
        .await
        .unwrap()
        .unwrap()
        .server_path
        .unwrap();
    for _ in 0..2 {
        store
            .apply_asset(&key.tenant, &replacement, &newer)
            .await
            .unwrap();
    }
    let stale = run_document_sync(&store, &key, &source, &doc.spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(stale.code, "source_stale");
    let next = DocumentSourceKey {
        tenant: key.tenant.clone(),
        asset_ref: revised.metadata.asset_ref(),
    };
    for _ in 0..2 {
        run_document_sync(&store, &next, &source, &revised.spec, &clients, &cancel)
            .await
            .unwrap();
    }
    let denials = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].reason, "acl_removed");
    assert_eq!(denials[0].mapped_class.as_deref(), Some("readers"));
    assert_eq!(
        denials[0].server_path.as_deref(),
        Some(original_path.as_str())
    );
    assert!(store
        .list_document_denials(&neighbor.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());
    assert!(store
        .begin_document_page(&neighbor)
        .await
        .unwrap()
        .item("key")
        .await
        .unwrap()
        .unwrap()
        .server_path
        .is_some());

    assert_eq!(editors.document_count(), 1);
    let moved = store
        .begin_document_page(&next)
        .await
        .unwrap()
        .item("key")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.mapped_class.as_deref(), Some("editors"));
    assert_ne!(moved.server_path.as_deref(), Some(original_path.as_str()));
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn class_change_retirement_retries_after_the_first_checkpoint_fails() {
    let store = store().await;
    let key = key();
    let [(original, asset), (newer, replacement)] = class_assets();
    let (Asset::DocumentSource(doc), Asset::DocumentSource(revised)) = (&asset, &replacement)
    else {
        unreachable!()
    };
    let readers = MockServer::new();
    let editors = MockServer::new();
    let mut clients = client(&readers);
    clients.insert("editors".into(), Box::new(editors.clone()));
    let cancel = AtomicBool::new(false);
    let mut reference = item("key", true);
    reference.read_principals.clear();
    let report = DocChange::Upsert { item: reference };
    let listing = object_feed(&[("", page(vec![report.clone()], "saved", false))]);
    store
        .apply_asset(&key.tenant, &asset, &original)
        .await
        .unwrap();
    run_document_sync(&store, &key, &listing, &doc.spec, &clients, &cancel)
        .await
        .unwrap();
    let old_path = store
        .begin_document_page(&key)
        .await
        .unwrap()
        .item("key")
        .await
        .unwrap()
        .unwrap()
        .server_path
        .unwrap();

    store
        .apply_asset(&key.tenant, &replacement, &newer)
        .await
        .unwrap();
    let next = DocumentSourceKey {
        tenant: key.tenant.clone(),
        asset_ref: revised.metadata.asset_ref(),
    };
    // PostgreSQL rejects NUL in the cursor's text column. This fails after
    // the Server upload and the transactional retirement have been attempted.
    let failing = object_feed(&[("", page(vec![report], "cannot\0store", false))]);
    let error = run_document_sync(&store, &next, &failing, &revised.spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, "source_unavailable");
    assert_eq!(editors.document_count(), 1);
    assert_eq!(cursor(&store, &next).await, None);
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());
    let still_uploaded = store
        .begin_document_page(&key)
        .await
        .unwrap()
        .item("key")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        still_uploaded.server_path.as_deref(),
        Some(old_path.as_str())
    );

    run_document_sync(&store, &next, &listing, &revised.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(cursor(&store, &next).await.as_deref(), Some("saved"));
    assert_eq!(editors.document_count(), 1);
    let denials = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].reason, "acl_removed");
    assert_eq!(denials[0].server_path.as_deref(), Some(old_path.as_str()));
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn source_class_is_required_without_acls_and_never_fills_an_empty_acl() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let mut no_mapping = spec.clone();
    no_mapping.acl_mapping.clear();
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let mut source = setup(&[]);
    source.acl_support = AclSupport::None;
    let missing = run_document_sync(&store, &key, &source, &no_mapping, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(missing.code, "invalid_asset");
    assert_eq!(cursor(&store, &key).await, None);

    let source = setup(&[]);
    let mut source_class = spec.clone();
    source_class.source_class = Some("readers".into());
    let mut acl_free = setup(&[]);
    acl_free.acl_support = AclSupport::None;
    let conflict = run_document_sync(&store, &key, &acl_free, &source_class, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(conflict.code, "invalid_asset");
    assert_eq!(cursor(&store, &key).await, None);
    for invalid in [&no_mapping, &source_class] {
        let refusal = run_document_sync(&store, &key, &source, invalid, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "invalid_asset");
        assert_eq!(cursor(&store, &key).await, None);
    }
    let mut reference = item("missing-acl", true);
    reference.read_principals.clear();
    let source = setup(&[(
        "",
        page(vec![DocChange::Upsert { item: reference }], "passed", false),
    )]);
    let result = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(result.meter.skips.get("unmapped"), Some(&1));
    assert_eq!(server.document_count(), 0);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn path_lookup_only_resolves_present_items_in_the_bound_partition() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let mut other_scope = spec.clone();
    other_scope.scope.id = "example-tenant/site-2".into();
    let other_asset = DocumentSourceKey {
        tenant: key.tenant.clone(),
        asset_ref: "other-manuals@1".into(),
    };
    let other_tenant = DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        asset_ref: key.asset_ref.clone(),
    };
    let clients = client(&MockServer::new());
    let cancel = AtomicBool::new(false);
    let path = "manuals/shared.txt";
    for (partition, config, id) in [
        (&key, &spec, "selected-id"),
        (&other_asset, &other_scope, "other-scope-id"),
        (&other_tenant, &spec, "other-tenant-id"),
    ] {
        let mut reference = item(id, true);
        reference.scope.clone_from(&config.scope.id);
        reference.path = LogicalPath::new(path).unwrap();
        let opening = setup(&[(
            "",
            page(vec![DocChange::Upsert { item: reference }], "listed", false),
        )]);
        run_document_sync(&store, partition, &opening, config, &clients, &cancel)
            .await
            .unwrap();
    }

    let refused = run_document_sync(&store, &key, &setup(&[]), &other_scope, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "policy_denied");

    let mut deletion = setup(&[(
        "listed",
        page(
            vec![DocChange::Delete {
                id: "selected-id".into(),
                scope: spec.scope.id.clone(),
            }],
            "deleted",
            false,
        ),
    )]);
    let reference = item("selected-id", true);
    deletion.expected_paths = vec![
        (
            path,
            Ok(Some((
                reference.id,
                KnownDocument {
                    path: LogicalPath::new(path).unwrap(),
                    version: reference.version,
                    principal_digest: Some(principal_digest(&reference.read_principals)),
                },
            ))),
        ),
        ("manuals/Shared.txt", Ok(None)),
    ];
    run_document_sync(&store, &key, &deletion, &spec, &clients, &cancel)
        .await
        .unwrap();

    let mut after = setup(&[("deleted", page(vec![], "after-delete", false))]);
    after.expected_paths = vec![(path, Ok(None))];
    run_document_sync(&store, &key, &after, &spec, &clients, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn path_lookup_refuses_ambiguous_present_items() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let clients = client(&MockServer::new());
    let cancel = AtomicBool::new(false);
    let path = "manuals/shared.txt";
    let changes = ["first", "second"].map(|id| DocChange::Upsert {
        item: DocumentRef {
            path: LogicalPath::new(path).unwrap(),
            ..item(id, true)
        },
    });
    let mut source = setup(&[("", page(changes.into(), "listed", false))]);
    run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    source = setup(&[("listed", page(vec![], "after-lookup", false))]);
    source.expected_paths = vec![(path, Err(munarium_matrix_docsource::DocError::Invalid))];
    run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn folder_tombstones_find_only_present_descendants_at_a_segment_boundary() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let clients = client(&MockServer::new());
    let cancel = AtomicBool::new(false);
    let opening = |scope: &str, entries: &[(&str, &str)]| {
        let changes = entries
            .iter()
            .map(|(id, path)| DocChange::Upsert {
                item: DocumentRef {
                    path: LogicalPath::new(*path).unwrap(),
                    scope: scope.into(),
                    ..item(id, true)
                },
            })
            .collect();
        setup(&[("", page(changes, "listed", false))])
    };
    let other_tenant = DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        ..key.clone()
    };
    let other_asset = DocumentSourceKey {
        asset_ref: "other-manuals@1".into(),
        ..key.clone()
    };
    let mut other_scope = spec.clone();
    other_scope.scope.id = "example-tenant/site-2".into();
    for (partition, config, entries) in [
        (
            &key,
            &spec,
            &[
                ("self", "manuals/a"),
                ("child", "manuals/a/nested/report.txt"),
                ("sibling", "manuals/ab/report.txt"),
            ][..],
        ),
        (
            &other_tenant,
            &spec,
            &[("other-tenant", "manuals/a/tenant.txt")][..],
        ),
        (
            &other_asset,
            &other_scope,
            &[("other-scope", "manuals/a/scope.txt")][..],
        ),
    ] {
        let source = opening(&config.scope.id, entries);
        run_document_sync(&store, partition, &source, config, &clients, &cancel)
            .await
            .unwrap();
    }
    let mut deletion = setup(&[(
        "listed",
        page(
            vec![DocChange::Delete {
                id: "child".into(),
                scope: spec.scope.id.clone(),
            }],
            "deleted",
            false,
        ),
    )]);
    deletion.expected_descendants = vec![("manuals/a", true), ("manuals/a/nested", true)];
    run_document_sync(&store, &key, &deletion, &spec, &clients, &cancel)
        .await
        .unwrap();

    let mut after = setup(&[("deleted", page(vec![], "checked", false))]);
    after.expected_descendants = vec![
        ("manuals/a", false),
        ("manuals/a/nested", false),
        ("manuals/ab", true),
    ];
    run_document_sync(&store, &key, &after, &spec, &clients, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn upload_failure_preserves_cursor_and_replayed_page_is_idempotent() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let source = setup(&[(
        "",
        page(
            vec![DocChange::Upsert {
                item: item("a", true),
            }],
            "next",
            false,
        ),
    )]);

    *server.fail_next.lock().unwrap() =
        Some(ServerError::Transport("fixture-secret-marker".into()));
    let error = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains("fixture-secret-marker"));
    assert_eq!(cursor(&store, &key).await, None);
    assert_eq!(server.document_count(), 0);

    run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("next"));
    assert_eq!(server.document_count(), 1);

    let replay = setup(&[(
        "next",
        page(
            vec![DocChange::Upsert {
                item: item("a", true),
            }],
            "after-replay",
            false,
        ),
    )]);
    let result = run_document_sync(&store, &key, &replay, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(result.meter.unchanged, 1);
    assert!(result.meter.skips.is_empty());
    assert_eq!(server.document_count(), 1);
}

fn initial_enumeration(scope: &str, ids: &[&str]) -> Source {
    let changes = ids
        .iter()
        .map(|id| DocChange::Upsert {
            item: DocumentRef {
                scope: scope.into(),
                ..item(id, true)
            },
        })
        .collect();
    full(&[(
        "",
        scan(
            "initial",
            scope,
            true,
            true,
            page(changes, "refresh", false),
            &[],
        ),
    )])
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn an_active_pass_cannot_restart_without_an_operator_reset() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let scope = &spec.scope.id;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    run_document_sync(
        &store,
        &key,
        &initial_enumeration(scope, &["keep", "gone"]),
        &spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap();
    let opening = full(&[(
        "refresh",
        scan(
            "refresh",
            scope,
            true,
            false,
            page(vec![], "resume", true),
            &["keep"],
        ),
    )])
    .interrupted_at("resume");
    let interrupted = run_document_sync(&store, &key, &opening, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(interrupted.code, "source_unavailable");
    let restarted = full(&[(
        "resume",
        scan(
            "wrong-pass",
            scope,
            true,
            true,
            page(vec![], "done", false),
            &[],
        ),
    )]);
    let refusal = run_document_sync(&store, &key, &restarted, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "invalid_asset");
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("resume"));
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());

    let visit = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT seen_epoch FROM matrix.document_source_items
         WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = 'keep'",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .fetch_one(store.pool())
    };
    let old_visit = visit().await.unwrap();
    let neighbor = DocumentSourceKey {
        tenant: "other-tenant".into(),
        ..key.clone()
    };
    assert!(!store.reset_document_pass(&neighbor).await.unwrap());
    assert!(store.reset_document_pass(&key).await.unwrap());
    assert!(!store.reset_document_pass(&key).await.unwrap());
    assert_eq!(cursor(&store, &key).await, None);
    assert_eq!(visit().await.unwrap(), old_visit);

    let fresh = full(&[(
        "",
        scan(
            "fresh",
            scope,
            true,
            true,
            page(vec![], "done", false),
            &["keep"],
        ),
    )]);
    run_document_sync(&store, &key, &fresh, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert!(visit().await.unwrap() > old_visit);
    assert!(!store.reset_document_pass(&key).await.unwrap());
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("done"));
    let denials = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].item_id, "gone");
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn refuses_supersession_of_a_pass_started_in_this_run() {
    check_supersession_limit(None, "next").await;
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn refuses_chained_supersession_within_one_run() {
    check_supersession_limit(Some("old"), "next").await;
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn refuses_ping_pong_supersession_within_one_run() {
    check_supersession_limit(Some("old"), "old").await;
}

async fn check_supersession_limit(prior_pass: Option<&'static str>, replacement: &str) {
    let store = store().await;
    let spec = spec().spec;
    let scope = &spec.scope.id;
    let clients = client(&MockServer::new());
    let cancel = AtomicBool::new(false);
    let key = key();
    run_document_sync(
        &store,
        &key,
        &initial_enumeration(scope, &["keep"]),
        &spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap();
    if let Some(id) = prior_pass {
        let seed = full(&[(
            "refresh",
            scan(id, scope, true, false, page(vec![], "old-next", true), &[]),
        )])
        .interrupted_at("old-next");
        let interrupted = run_document_sync(&store, &key, &seed, &spec, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(interrupted.code, "source_unavailable");
    }
    let start = if prior_pass.is_some() {
        "old-next"
    } else {
        "refresh"
    };
    let mut source = full(&[
        (
            start,
            scan(
                "current",
                scope,
                true,
                false,
                page(vec![], "current-next", true),
                &["keep"],
            ),
        ),
        (
            "current-next",
            scan(
                replacement,
                scope,
                true,
                true,
                page(vec![], "bad", false),
                &[],
            ),
        ),
    ]);
    source.supersedes.insert("current-next", "current");
    if let Some(id) = prior_pass {
        source.supersedes.insert(start, id);
    }
    let refusal = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .expect_err("supersession of a pass opened in this run must be refused");
    assert_eq!(refusal.code, "invalid_asset");
    let stored = store.begin_document_page(&key).await.unwrap();
    assert_eq!(stored.cursor(), Some("current-next"));
    assert_eq!(stored.enumeration_id(), Some("current"));
    drop(stored);
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());

    // A later invocation can recover the same unfinished pass.
    run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("bad"));
    assert_eq!(
        store
            .list_document_denials(&key.tenant, "", 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn closed_or_superseded_passes_preserve_visits_without_authorizing_deletions() {
    let store = store().await;
    let spec = spec().spec;
    let scope = &spec.scope.id;
    let clients = client(&MockServer::new());
    let cancel = AtomicBool::new(false);
    for supersedes in [None, Some("old")] {
        let key = key();
        run_document_sync(
            &store,
            &key,
            &initial_enumeration(scope, &["keep", "previous-only", "missing"]),
            &spec,
            &clients,
            &cancel,
        )
        .await
        .unwrap();
        let old = full(&[(
            "refresh",
            scan(
                "old",
                scope,
                true,
                false,
                page(vec![], "old-next", supersedes.is_some()),
                &["previous-only"],
            ),
        )])
        .interrupted_at("old-next");
        let result = run_document_sync(&store, &key, &old, &spec, &clients, &cancel).await;
        if supersedes.is_some() {
            assert_eq!(result.unwrap_err().code, "source_unavailable");
        } else {
            result.unwrap();
        }
        let completed_cursor = cursor(&store, &key).await;
        assert_eq!(completed_cursor.as_deref(), Some("old-next"));
        let mut stored = store.begin_document_page(&key).await.unwrap();
        assert_eq!(stored.enumeration_id(), supersedes);
        assert_eq!(
            stored
                .visited_in_active_pass("previous-only")
                .await
                .unwrap(),
            supersedes.is_some()
        );
        drop(stored);
        let visit: i64 = sqlx::query_scalar(
            "SELECT seen_epoch FROM matrix.document_source_items
             WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = 'previous-only'",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(visit, 2);

        let opening = scan(
            "new",
            scope,
            true,
            false,
            page(vec![], "new-next", true),
            &["keep"],
        );
        let mut replacement = full(&[("old-next", opening.clone())]).interrupted_at("new-next");
        replacement.supersedes = supersedes.into_iter().map(|id| ("old-next", id)).collect();
        let interrupted = run_document_sync(&store, &key, &replacement, &spec, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(interrupted.code, "source_unavailable");
        let mut stored = store.begin_document_page(&key).await.unwrap();
        assert!(stored.visited_in_active_pass("keep").await.unwrap());
        assert!(!stored
            .visited_in_active_pass("previous-only")
            .await
            .unwrap());
        drop(stored);
        let mut stale = full(&[("new-next", opening)]);
        stale.supersedes = supersedes.into_iter().map(|id| ("new-next", id)).collect();
        let replay = run_document_sync(&store, &key, &stale, &spec, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(replay.code, "invalid_asset");
        assert_eq!(cursor(&store, &key).await.as_deref(), Some("new-next"));
        assert!(store
            .list_document_denials(&key.tenant, "", 10)
            .await
            .unwrap()
            .is_empty());

        let complete = full(&[
            (
                "new-next",
                scan("new", scope, false, true, page(vec![], "ready", false), &[]),
            ),
            (
                "ready",
                scan(
                    "recheck",
                    scope,
                    true,
                    true,
                    page(vec![], "done", false),
                    &["keep"],
                ),
            ),
        ]);
        for _ in 0..2 {
            run_document_sync(&store, &key, &complete, &spec, &clients, &cancel)
                .await
                .unwrap();
        }
        let events = store
            .list_document_denials(&key.tenant, "", 10)
            .await
            .unwrap();
        assert!(events.iter().all(|event| event.reason == "deleted"));
        let mut removed: Vec<_> = events.iter().map(|event| event.item_id.as_str()).collect();
        removed.sort_unstable();
        assert_eq!(removed, ["missing", "previous-only"]);
    }
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn a_feed_can_baseline_report_deletes_and_rebaseline_after_expiry() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let scope = &spec.scope.id;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let initial_items = ["delta-delete", "missed-delete", "keep"].map(|id| DocChange::Upsert {
        item: item(id, true),
    });
    let phases = [
        (
            "",
            scan(
                "baseline",
                scope,
                true,
                true,
                page(initial_items.into(), "feed-start", false),
                &[],
            ),
            "feed-start",
            &[][..],
        ),
        (
            "feed-start",
            page(
                vec![DocChange::Delete {
                    id: "delta-delete".into(),
                    scope: scope.clone(),
                }],
                "expired-feed",
                false,
            )
            .into(),
            "expired-feed",
            &["delta-delete"][..],
        ),
        // The connector replaces the expired feed position with an opening
        // page of a new pass and a durable cursor for resuming it.
        (
            "expired-feed",
            scan(
                "rebaseline",
                scope,
                true,
                false,
                page(Vec::new(), "rebaseline-resume", true),
                &["keep"],
            ),
            "rebaseline-resume",
            &["delta-delete"][..],
        ),
        (
            "rebaseline-resume",
            scan(
                "rebaseline",
                scope,
                false,
                true,
                page(Vec::new(), "feed-recovered", false),
                &[],
            ),
            "feed-recovered",
            &["delta-delete", "missed-delete"][..],
        ),
        (
            "feed-recovered",
            page(
                vec![DocChange::Delete {
                    id: "keep".into(),
                    scope: scope.clone(),
                }],
                "feed-current",
                false,
            )
            .into(),
            "feed-current",
            &["delta-delete", "keep", "missed-delete"][..],
        ),
    ];
    for (input, listing, next, deleted) in phases {
        let interrupted = listing.page.more;
        let mut source = listings(&[(input, listing)], ChangeDetection::FeedWithDeletions);
        if interrupted {
            source = source.interrupted_at(next);
        }
        let outcome = run_document_sync(&store, &key, &source, &spec, &clients, &cancel).await;
        if interrupted {
            assert_eq!(outcome.unwrap_err().code, "source_unavailable");
        } else {
            outcome.unwrap();
        }
        assert_eq!(cursor(&store, &key).await.as_deref(), Some(next));
        let events = store
            .list_document_denials(&key.tenant, "", 10)
            .await
            .unwrap();
        let mut ids: Vec<_> = events.iter().map(|event| event.item_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, deleted, "denials at {next}");
        assert!(events.iter().all(|event| event.reason == "deleted"));
        assert_eq!(server.document_count(), 3);
    }
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn a_verified_invalid_skip_retires_the_upload_and_keeps_the_item_seen() {
    use munarium_matrix_docsource::{DocError, DocSkip};

    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let scope = &spec.scope.id;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let initial = initial_enumeration(scope, &["verified", "ordinary"]);
    run_document_sync(&store, &key, &initial, &spec, &clients, &cancel)
        .await
        .unwrap();
    let original = store
        .document_source_item_status(&key, scope, "verified")
        .await
        .unwrap()
        .unwrap()
        .server_path;
    let scan_skips = |pass_id, next| {
        scan(
            pass_id,
            scope,
            true,
            true,
            ChangePage {
                skipped: ["verified", "ordinary"]
                    .map(|id| DocSkip {
                        id: Some(id.into()),
                        reason: DocError::Invalid,
                    })
                    .into(),
                ..page(vec![], next, false)
            },
            &[],
        )
    };
    let mut source = full(&[
        ("refresh", scan_skips("first", "checked")),
        ("checked", scan_skips("replay", "done")),
    ]);
    source.skip_retirements = vec![(0, "wrong-tenant/other-site".into())];
    let error = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, "policy_denied");
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("refresh"));

    source.skip_retirements = vec![(0, scope.clone())];
    for _ in 0..2 {
        let outcome = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
            .await
            .unwrap();
        assert_eq!(outcome.meter.skips.get("invalid"), Some(&2));
    }
    let events = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].item_id, "verified");
    assert_eq!(events[0].reason, "acl_removed");
    assert_eq!(events[0].server_path.as_deref(), Some(original.as_str()));
    let item = store
        .begin_document_page(&key)
        .await
        .unwrap()
        .item("verified")
        .await
        .unwrap()
        .unwrap();
    assert!(item.present);
    assert!(item.server_path.is_none());
    assert!(item.principal_digest.is_none());
    assert!(store
        .document_source_item_status(&key, scope, "ordinary")
        .await
        .unwrap()
        .is_some());
    assert_eq!(server.document_count(), 2);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn a_feed_pass_refuses_explicit_deletes_or_a_missing_feed_position() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let scope = &spec.scope.id;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    run_document_sync(
        &store,
        &key,
        &setup(&[(
            "",
            page(
                vec![DocChange::Upsert {
                    item: item("keep", true),
                }],
                "feed",
                false,
            ),
        )]),
        &spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap();

    let explicit_delete = page(
        vec![DocChange::Delete {
            id: "keep".into(),
            scope: scope.clone(),
        }],
        "new-feed",
        false,
    );
    let missing_cursor = ChangePage {
        next_cursor: None,
        ..page(Vec::new(), "unused", false)
    };
    for invalid in [explicit_delete, missing_cursor] {
        let source = listings(
            &[("feed", scan("bad-pass", scope, true, true, invalid, &[]))],
            ChangeDetection::FeedWithDeletions,
        );
        let error = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid_asset");
        assert_eq!(cursor(&store, &key).await.as_deref(), Some("feed"));
        assert!(store
            .list_document_denials(&key.tenant, "", 10)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn a_completed_pass_uses_committed_observations_and_omits_items_only_in_its_scope() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let scope = &spec.scope.id;
    let mut neighboring_spec = spec.clone();
    neighboring_spec.scope.id = "example-tenant/site-2".into();
    let neighboring_asset = DocumentSourceKey {
        tenant: key.tenant.clone(),
        asset_ref: "neighbor@1".into(),
    };
    let neighboring_tenant = DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        asset_ref: key.asset_ref.clone(),
    };
    for (partition, spec, ids) in [
        (&key, &spec, &["keep", "gone"][..]),
        (&neighboring_asset, &neighboring_spec, &["neighbor"][..]),
        (&neighboring_tenant, &spec, &["tenant-only"][..]),
    ] {
        run_document_sync(
            &store,
            partition,
            &initial_enumeration(&spec.scope.id, ids),
            spec,
            &clients,
            &cancel,
        )
        .await
        .unwrap();
    }

    // Stamp the same epoch in the other partitions to test the lookup's
    // tenant and asset predicates as well as its epoch predicate.
    for (partition, id) in [
        (&neighboring_asset, "neighbor"),
        (&neighboring_tenant, "tenant-only"),
    ] {
        let mut other = store.begin_document_page(partition).await.unwrap();
        other.start_enumeration("refresh".into()).unwrap();
        other
            .commit_listing(
                Some("resume"),
                &BTreeMap::new(),
                &[],
                &DocumentMeter::default(),
                Some(DocumentEnumerationPage {
                    seen: &[id.into()],
                    complete: false,
                }),
                &cancel,
            )
            .await
            .unwrap();
    }

    let wrong_scope = run_document_sync(
        &store,
        &key,
        &full(&[]),
        &neighboring_spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap_err();
    assert_eq!(wrong_scope.code, "policy_denied");

    let mut first = full(&[(
        "refresh",
        scan(
            "refresh",
            scope,
            true,
            false,
            page(Vec::new(), "resume", true),
            &["keep"],
        ),
    )])
    .interrupted_at("resume");
    let kept = item("keep", true);
    first.expected_known = vec![
        (
            "keep",
            Some(KnownDocument {
                version: kept.version,
                path: kept.path,
                principal_digest: Some(principal_digest(&kept.read_principals)),
            }),
        ),
        ("neighbor", None),
        ("tenant-only", None),
    ];
    first.expected_visits = vec![("keep", false)];
    let interrupted = run_document_sync(&store, &key, &first, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(interrupted.code, "source_unavailable");
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("resume"));
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());

    let mut resumed = full(&[(
        "resume",
        scan(
            "refresh",
            scope,
            false,
            true,
            page(Vec::new(), "later", false),
            &[],
        ),
    )]);
    resumed.expected_visits = vec![
        ("keep", true),
        ("gone", false),
        ("neighbor", false),
        ("tenant-only", false),
        ("unknown", false),
    ];
    run_document_sync(&store, &key, &resumed, &spec, &clients, &cancel)
        .await
        .unwrap();
    let events = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        (&*events[0].item_id, &*events[0].reason),
        ("gone", "deleted")
    );
    assert_eq!(events[0].mapped_class.as_deref(), Some("readers"));
    assert!(events[0].server_path.is_some());
    assert!(store
        .list_document_denials(&neighboring_tenant.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());

    let mut later = full(&[(
        "later",
        scan(
            "later",
            scope,
            true,
            true,
            page(Vec::new(), "done", false),
            &["keep"],
        ),
    )]);
    later.expected_known.push(("gone", None));
    later.expected_visits = vec![("keep", false), ("gone", false)];
    run_document_sync(&store, &key, &later, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(
        store
            .list_document_denials(&key.tenant, "", 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(server.document_count(), 4);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn a_partial_enumeration_and_an_orphaned_completion_do_not_delete_items() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let clients = client(&MockServer::new());
    let cancel = AtomicBool::new(false);
    let scope = &spec.scope.id;
    run_document_sync(
        &store,
        &key,
        &initial_enumeration(scope, &["untouched"]),
        &spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap();
    let partial = full(&[(
        "refresh",
        scan(
            "partial",
            scope,
            true,
            false,
            page(Vec::new(), "next", false),
            &[],
        ),
    )]);
    run_document_sync(&store, &key, &partial, &spec, &clients, &cancel)
        .await
        .unwrap();
    let orphan = full(&[(
        "next",
        scan(
            "partial",
            scope,
            false,
            true,
            page(Vec::new(), "lost", false),
            &[],
        ),
    )]);
    let error = run_document_sync(&store, &key, &orphan, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid_asset");
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("next"));
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn cancelling_the_terminal_enumeration_page_does_not_infer_deletions() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = Arc::new(AtomicBool::new(false));
    let scope = &spec.scope.id;
    run_document_sync(
        &store,
        &key,
        &initial_enumeration(scope, &["absent"]),
        &spec,
        &clients,
        &cancel,
    )
    .await
    .unwrap();
    let mut source = full(&[
        (
            "refresh",
            scan(
                "refresh",
                scope,
                true,
                false,
                page(Vec::new(), "next", true),
                &[],
            ),
        ),
        (
            "next",
            scan(
                "refresh",
                scope,
                false,
                true,
                page(
                    vec![DocChange::Upsert {
                        item: item("replacement", true),
                    }],
                    "after",
                    false,
                ),
                &[],
            ),
        ),
    ]);
    source.cancel_on_fetch = Some(("replacement".into(), cancel.clone()));
    let outcome = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.pages, 1);
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("next"));
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(server.document_count(), 1);

    // The same pass must also preserve its cursor if cancellation is
    // already visible at the completion step after publication.
    let totals = || {
        sqlx::query_as::<_, (i64, i64, String)>(
            "SELECT items, bytes, skips::text FROM matrix.document_source_cursors
         WHERE tenant_id = $1 AND asset_ref = $2",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .fetch_one(store.pool())
    };
    let before = totals().await.unwrap();
    let commit = store
        .begin_document_page(&key)
        .await
        .unwrap()
        .commit_listing(
            Some("after"),
            &BTreeMap::new(),
            &[],
            &DocumentMeter {
                items: 1,
                bytes: 8,
                skips: BTreeMap::from([("unmapped", 1)]),
                ..DocumentMeter::default()
            },
            Some(DocumentEnumerationPage {
                seen: &["absent".into()],
                complete: true,
            }),
            &cancel,
        )
        .await
        .unwrap();
    assert!(commit.cancelled);
    assert_eq!(commit.deletions, 0);
    assert_eq!(totals().await.unwrap(), before);
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("next"));
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());

    // A visit on the cancelled terminal page cannot keep an item alive
    // when replay of that page no longer returns it.
    cancel.store(false, Ordering::Release);
    let mut retry = full(&[(
        "next",
        scan(
            "refresh",
            scope,
            false,
            true,
            page(Vec::new(), "after", false),
            &[],
        ),
    )]);
    retry.expected_visits = vec![("absent", false), ("replacement", false)];
    run_document_sync(&store, &key, &retry, &spec, &clients, &cancel)
        .await
        .unwrap();
    let events = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].item_id, "absent");
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn oversized_cursors_refuse_before_fetch_or_resume() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let oversized = "x".repeat(MAX_CURSOR_BYTES + 1);
    let outgoing = setup(&[(
        "",
        page(
            vec![DocChange::Upsert {
                item: item("a", true),
            }],
            &oversized,
            false,
        ),
    )]);
    let error = run_document_sync(&store, &key, &outgoing, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, "result_too_large");
    assert_eq!(cursor(&store, &key).await, None);
    assert_eq!(server.document_count(), 0);

    // Simulate a checkpoint written by the old, unbounded interface.
    store
        .begin_document_page(&key)
        .await
        .unwrap()
        .commit(Some(&oversized), &BTreeMap::new(), &[], &Default::default())
        .await
        .unwrap();
    let must_not_list = setup(&[]);
    let error = run_document_sync(&store, &key, &must_not_list, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, "result_too_large");
    assert_eq!(
        cursor(&store, &key).await.as_deref(),
        Some(oversized.as_str())
    );
    assert_eq!(server.document_count(), 0);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn deletion_and_acl_removal_queue_denial_without_deleting_or_falling_back() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let source = setup(&[
        (
            "",
            page(
                vec![
                    DocChange::Upsert {
                        item: item("revoked", true),
                    },
                    DocChange::Upsert {
                        item: item("deleted", true),
                    },
                ],
                "acl",
                true,
            ),
        ),
        (
            "acl",
            page(
                vec![
                    DocChange::AccessChanged {
                        item: item("revoked", false),
                    },
                    DocChange::Delete {
                        id: "deleted".into(),
                        scope: spec.scope.id.clone(),
                    },
                    DocChange::Upsert {
                        item: item("unmapped", false),
                    },
                ],
                "next",
                false,
            ),
        ),
    ]);
    let result = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(result.meter.skips["unmapped"], 2);
    assert_eq!(server.document_count(), 2);
    let events = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].reason, "acl_removed");
    assert_eq!(events[1].reason, "deleted");
    assert!(events.iter().all(
        |event| event.server_path.is_some() && event.mapped_class.as_deref() == Some("readers")
    ));
    assert!(store
        .acknowledge_document_denial("another-tenant", &events[0].id)
        .await
        .is_err());
    store
        .acknowledge_document_denial(&key.tenant, &events[0].id)
        .await
        .unwrap();
    store
        .acknowledge_document_denial(&key.tenant, &events[0].id)
        .await
        .unwrap();
    let remaining = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, events[1].id);

    let replay = setup(&[(
        "next",
        page(
            ["deleted", "unmapped", "unknown"]
                .map(|id| DocChange::Delete {
                    id: id.into(),
                    scope: spec.scope.id.clone(),
                })
                .into(),
            "after-replay",
            false,
        ),
    )]);
    run_document_sync(&store, &key, &replay, &spec, &clients, &cancel)
        .await
        .unwrap();
    let remaining = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, events[1].id);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn tenant_site_and_path_mixups_refuse_the_page_before_any_upload() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    for (scope, path) in [
        ("wrong-tenant/site-1", "manuals/b.txt"),
        ("example-tenant/wrong-site", "manuals/b.txt"),
        ("example-tenant/site-1", "manuals-other/b.txt"),
    ] {
        let mut bad = item("b", true);
        bad.scope = scope.into();
        bad.path = LogicalPath::new(path).unwrap();
        let source = setup(&[(
            "",
            page(
                vec![
                    DocChange::Upsert {
                        item: item("a", true),
                    },
                    DocChange::Upsert { item: bad },
                ],
                "next",
                false,
            ),
        )]);
        let refusal = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "policy_denied");
        assert_eq!(cursor(&store, &key).await, None);
        assert_eq!(server.document_count(), 0);
    }
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn cancellation_during_fetch_leaves_the_last_committed_page_and_no_partial_ingest() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut source = setup(&[
        (
            "",
            page(
                vec![DocChange::Upsert {
                    item: item("a", true),
                }],
                "page-two",
                true,
            ),
        ),
        (
            "page-two",
            page(
                vec![
                    DocChange::Upsert {
                        item: item("b", true),
                    },
                    DocChange::Upsert {
                        item: item("c", true),
                    },
                ],
                "next",
                false,
            ),
        ),
    ]);
    source.cancel_on_fetch = Some(("c".into(), cancel.clone()));
    let outcome = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.pages, 1);
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("page-two"));
    assert_eq!(server.document_count(), 1);
}
