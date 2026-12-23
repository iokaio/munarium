// SPDX-License-Identifier: Apache-2.0

use std::sync::atomic::AtomicBool;

use munarium_matrix_server_client::{MockServer, ServerClient};
use munarium_matrix_store::{document_sources::DocumentSourceKey, new_id, MatrixStore};
use munarium_matrix_types::{parse_asset, Asset};
use munarium_matrix_workers::document_sync::run_document_sync;

use super::*;

fn asset(kind: Kind) -> DocumentSourceDoc {
    let settings = match kind {
        Kind::AzBlob => serde_json::json!({"account": "matrixfixture", "container": BUCKET}),
        Kind::S3 => serde_json::json!({"bucket": BUCKET, "region": "us-east-1"}),
        Kind::Gcs => serde_json::json!({"bucket": BUCKET}),
    };
    let doc = serde_json::json!({
        "apiVersion": "munarium.ioka.io/v1",
        "kind": "DocumentSource",
        "metadata": {"name": "object-fixture", "version": 1},
        "spec": {
            "connector": kind.name(),
            "connection": {"settings": settings},
            "egress": {"allowHosts": ["127.0.0.1"]},
            "scope": {"id": "initial", "pathPrefix": "exports", "mediaTypes": ["text/plain", OCTET_STREAM]},
            "maxBytes": 1024,
            "serverTargets": {
                "curated": {"label": "incoming", "pathPrefix": "ingest/curated", "principal": "fixture-curated", "credentialRef": "env:FIXTURE_CURATED"},
                "decoy": {"label": "alternate", "pathPrefix": "ingest/decoy", "principal": "fixture-decoy", "credentialRef": "env:FIXTURE_DECOY"}
            },
            "sourceClass": "curated",
            "unmapped": "skip"
        }
    });
    serde_json::from_value(doc).unwrap()
}

#[test]
fn asset_constructor_checks_the_class_and_scope() {
    let mut asset = asset(Kind::Gcs);
    let derived = Config::from_asset(&asset).unwrap().scope_id().unwrap();
    assert_eq!(
        ObjectDocumentSource::from_asset(&asset).err(),
        Some(DocError::OutOfScope)
    );
    asset.spec.scope.id = derived.clone();
    let source = ObjectDocumentSource::from_asset(&asset).unwrap();
    assert_eq!(source.authorization_class(), "curated");
    assert_eq!(source.prefix, "exports/");
    assert!(source.path_base.is_empty());
    asset
        .spec
        .connection
        .credential_refs
        .insert("serviceAccountTypo".into(), "env:FIXTURE".into());
    assert_eq!(
        ObjectDocumentSource::from_asset(&asset).err(),
        Some(DocError::Invalid)
    );
    asset.spec.connection.credential_refs.clear();
    asset.spec.source_class = Some("decoy".into());
    assert_ne!(
        Config::from_asset(&asset).unwrap().scope_id().unwrap(),
        derived
    );
    assert_eq!(
        ObjectDocumentSource::from_asset(&asset).err(),
        Some(DocError::OutOfScope)
    );
    asset.spec.source_class = Some("unknown".into());
    assert_eq!(
        ObjectDocumentSource::from_asset(&asset).err(),
        Some(DocError::Invalid)
    );
    asset.spec.source_class = None;
    assert_eq!(
        ObjectDocumentSource::from_asset(&asset).err(),
        Some(DocError::Invalid)
    );
}

#[test]
fn asset_constructor_rejects_unknown_connector_settings() {
    for (kind, key) in [
        (Kind::AzBlob, "region"),
        (Kind::S3, "endpoint"),
        (Kind::Gcs, "audince"),
    ] {
        let mut asset = asset(kind);
        assert!(Config::from_asset(&asset).is_ok());
        asset
            .spec
            .connection
            .settings
            .insert(key.into(), "example.com".into());
        assert_eq!(
            Config::from_asset(&asset).err(),
            Some(DocError::Invalid),
            "{key}"
        );
    }
}

#[test]
fn direct_constructor_rejects_the_reserved_evidence_prefix() {
    for prefix in ["evidence", "evidence/"] {
        let mut config = Config::from_asset(&asset(Kind::Gcs)).unwrap();
        config.prefix = prefix.into();
        assert_eq!(
            ObjectDocumentSource::new(config).err(),
            Some(DocError::Invalid),
            "{prefix}"
        );
    }
}

#[tokio::test]
async fn asset_path_prefix_is_preserved_and_fetch_refuses_its_sibling() {
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        listing(kind, &[("report.txt", v, 3)], None),
        object(kind, v, 3, "abc"),
    ])
    .await;
    let source = source(kind, &fake);
    let mut asset = asset(kind);
    asset.spec.scope.id = source.scope.clone();
    let source = source.bind_asset(&asset).unwrap();
    let listing = source
        .list_page(None, LIMITS, &mut KnownItems::default())
        .await
        .unwrap();
    let item = upsert(&listing.page);
    assert_eq!(item.id, "exports/report.txt");
    assert_eq!(item.path.as_str(), "exports/report.txt");
    let mut forged = item.clone();
    forged.id = "exports-other/report.txt".into();
    forged.path = LogicalPath::new(&forged.id).unwrap();
    assert_eq!(
        source.fetch(&forged, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(source.fetch(item, LIMITS).await.unwrap().bytes, b"abc");
}

#[tokio::test]
async fn asset_listing_skips_overlong_paths_with_their_full_key() {
    let at_limit = "a".repeat(1024 - PREFIX.len());
    let too_long = format!("{at_limit}a");
    for kind in KINDS {
        let v = tag(kind, 1);
        let fake =
            FakeHttp::start([listing(kind, &[(&too_long, v, 3), (&at_limit, v, 3)], None)]).await;
        let source = source(kind, &fake);
        let mut asset = asset(kind);
        asset.spec.scope.id = source.scope.clone();
        let listing = source
            .bind_asset(&asset)
            .unwrap()
            .list_page(None, LIMITS, &mut KnownItems::default())
            .await
            .unwrap();
        assert!(listing.enumeration.unwrap().complete);
        assert_eq!(upsert(&listing.page).id, format!("{PREFIX}{at_limit}"));
        assert_eq!(
            listing.page.skipped,
            [DocSkip {
                id: Some(format!("{PREFIX}{too_long}")),
                reason: DocError::Invalid,
            }]
        );
        assert_eq!(fake.requests().len(), 1);
    }
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn all_object_stores_upload_only_to_the_configured_source_class() {
    let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL")
        .expect("set the test database URL to a disposable owned database");
    let store = MatrixStore::connect(&url, 2).await.unwrap();
    store.migrate().await.unwrap();
    for kind in KINDS {
        let v = tag(kind, 1);
        let fake = FakeHttp::start([
            listing(kind, &[("report.txt", v, 3)], None),
            object(kind, v, 3, "abc"),
        ])
        .await;
        let source = source(kind, &fake);
        let mut asset = asset(kind);
        asset.spec.scope.id = source.scope.clone();
        let source = source.bind_asset(&asset).unwrap();
        let text = serde_json::to_string(&asset).unwrap();
        let parsed = parse_asset(&text).unwrap();
        assert!(parsed.validate().is_empty(), "{:?}", parsed.validate());
        let Asset::DocumentSource(parsed_doc) = &parsed else {
            unreachable!()
        };
        let key = DocumentSourceKey {
            tenant: new_id("objstore-class-test"),
            asset_ref: parsed_doc.metadata.asset_ref(),
        };
        store
            .apply_asset(&key.tenant, &parsed, &text)
            .await
            .unwrap();
        let curated = MockServer::new();
        let decoy = MockServer::new();
        let clients = BTreeMap::<String, Box<dyn ServerClient>>::from([
            (
                "curated".into(),
                Box::new(curated.clone()) as Box<dyn ServerClient>,
            ),
            (
                "decoy".into(),
                Box::new(decoy.clone()) as Box<dyn ServerClient>,
            ),
        ]);
        run_document_sync(
            &store,
            &key,
            &source,
            &parsed_doc.spec,
            &clients,
            &AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert_eq!(curated.document_count(), 1, "{}", kind.name());
        assert_eq!(decoy.document_count(), 0, "{}", kind.name());
        let state = store
            .begin_document_page(&key)
            .await
            .unwrap()
            .item("exports/report.txt")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.mapped_class.as_deref(), Some("curated"));
        assert!(state.server_path.unwrap().starts_with("ingest/curated/"));
        assert_eq!(fake.remaining(), 0);
    }
}
