// SPDX-License-Identifier: Apache-2.0
//! Filesystem landing through the Mode A worker and a recording Server peer.

use async_trait::async_trait;
use munarium_matrix_adapter::{EffectiveIdentity, Limits, PolicyStrategy, SourceAdapter};
use munarium_matrix_adapter_landing::LandingAdapter;
use munarium_matrix_core::checkpoint::{Checkpoint, DriftPolicy, SyncMode};
use munarium_matrix_core::RENDER_VERSION;
use munarium_matrix_server_client::{
    FindingRequest, LedgerFact, MockServer, ProposeClaimRequest, ProposeOutcome, Result,
    ServerClient, ServerError, UploadDocument, UploadOutcome,
};
use munarium_matrix_types::contract::{ArtifactKind, EvidenceManifest};
use munarium_matrix_types::{parse_asset, Asset, DataSourceDoc};
use munarium_matrix_workers::{resolve_classes, run_sync, ResolvedClass, SyncOutcome, SyncRequest};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const TENANT: &str = "evaluation-orchard";

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/clearview/landing")
}

fn source(name: &str) -> DataSourceDoc {
    let yaml = std::fs::read_to_string(fixture_root().join(format!("{name}.source.yaml"))).unwrap();
    let asset = parse_asset(&yaml).expect("valid landing source asset");
    assert!(munarium_matrix_types::is_valid(&asset.validate()));
    let Asset::DataSource(source) = asset else {
        panic!("fixture must be a DataSource");
    };
    *source
}

fn export(source: &DataSourceDoc, directory: &str) -> LandingAdapter {
    assert!(
        !source.spec.connection.contains_key("prefix"),
        "the filesystem fixture uses a per-export root"
    );
    LandingAdapter::new_file(
        &source.metadata.name,
        fixture_root().join(directory),
        "manifest.json",
    )
}

fn request<'a>(source: &'a DataSourceDoc, class: &'a ResolvedClass) -> SyncRequest<'a> {
    let sync = source.spec.sync.as_ref().unwrap();
    SyncRequest {
        tenant: TENANT,
        source_id: &source.metadata.name,
        source_version: source.metadata.version,
        entity: &sync.entity.table,
        projection: &sync.projection,
        key_columns: &sync.entity.key,
        mode: sync.mode,
        watermark: sync.watermark.as_ref(),
        class,
        checkpoint: Checkpoint::start(&source.metadata.name, &sync.entity.table, RENDER_VERSION),
        limits: Limits {
            max_rows: 100,
            max_bytes: 1 << 20,
            timeout_ms: 5000,
        },
        drift_policy: DriftPolicy::Refuse,
        known_fingerprint: None,
        retention_days: None,
    }
}

#[derive(Default)]
struct RecordingServer {
    peer: MockServer,
    uploads: Mutex<Vec<(String, Vec<UploadDocument>)>>,
    fail_one_document: AtomicBool,
}

impl RecordingServer {
    async fn count(&self, outcome: &SyncOutcome, expected: u64) -> EvidenceManifest {
        let id = outcome.count_evidence_id.as_deref().expect("count sealed");
        let manifest = self.get_evidence(id).await.unwrap();
        let bytes = self.peer.evidence_bytes(id).expect("sealed count bytes");
        assert_eq!(bytes, format!("\"count\"\n\"{expected}\"\n").as_bytes());
        assert_eq!(manifest.kind, ArtifactKind::Count);
        assert_eq!(
            manifest.artifact_hash,
            munarium_matrix_core::artifact_hash(&bytes)
        );
        assert_eq!(manifest.tenant, TENANT);
        manifest
    }

    fn assert_no_writes(&self) {
        assert!(self.uploads.lock().unwrap().is_empty());
        assert_eq!(self.peer.evidence_count(), 0);
    }
}

#[async_trait]
impl ServerClient for RecordingServer {
    async fn server_version(&self) -> Result<String> {
        unreachable!("sync does not check the Server version")
    }

    async fn seal_evidence(
        &self,
        manifest: &EvidenceManifest,
        bytes: &[u8],
        key: Option<&str>,
    ) -> Result<String> {
        self.peer.seal_evidence(manifest, bytes, key).await
    }

    async fn get_evidence(&self, id: &str) -> Result<EvidenceManifest> {
        // These are producer checks. Reader checks below use explicit class clearances.
        self.peer.as_reader(2, &["reserve"]).get_evidence(id).await
    }

    async fn bulk_upload(
        &self,
        label: &str,
        documents: &[UploadDocument],
    ) -> Result<UploadOutcome> {
        self.uploads
            .lock()
            .unwrap()
            .push((label.into(), documents.to_vec()));
        if self.fail_one_document.swap(false, Ordering::SeqCst) {
            let (last, accepted) = documents.split_last().expect("nonempty upload");
            assert!(last.path.ends_with("/102.md"));
            let mut result = self.peer.bulk_upload(label, accepted).await?;
            result.failed = 1;
            return Ok(result);
        }
        self.peer.bulk_upload(label, documents).await
    }

    async fn slice_facts(&self, _: &str, _: Option<u64>) -> Result<Vec<LedgerFact>> {
        unreachable!("sync does not read the ledger")
    }

    async fn head_seq(&self, _: &str) -> Result<u64> {
        unreachable!("sync does not read the ledger")
    }

    async fn file_finding(&self, _: &FindingRequest) -> Result<String> {
        unreachable!("sync does not file ledger findings")
    }

    async fn propose_claim(&self, _: &ProposeClaimRequest, _: &str) -> Result<ProposeOutcome> {
        unreachable!("sync does not propose ledger claims")
    }
}

fn only_class(source: &DataSourceDoc) -> ResolvedClass {
    let classes = resolve_classes(&source.spec.authorization).unwrap();
    let [class]: [ResolvedClass; 1] = classes.try_into().expect("one class per export");
    class
}

#[tokio::test]
async fn replay_keeps_documents_and_sealed_count() {
    let source = source("public");
    let class = only_class(&source);
    let mut req = request(&source, &class);
    let adapter = export(&source, "public-v1");
    let server = RecordingServer::default();

    let first = run_sync(&adapter, &server, &req).await.unwrap();
    assert_eq!((first.documents_uploaded, first.documents_skipped), (2, 0));
    let manifest = server.count(&first, 2).await;
    assert_eq!(
        manifest.snapshot_vector[0].marker.as_deref(),
        Some("public-v1")
    );
    assert_eq!(manifest.snapshot_vector[0].replay_level, "sealed_result");
    assert_eq!(manifest.completeness.rows_covered, Some(2));

    let replay = run_sync(&adapter, &server, &req).await.unwrap();
    assert_eq!(
        (replay.documents_uploaded, replay.documents_skipped),
        (0, 2)
    );
    assert_eq!(replay.count_evidence_id, first.count_evidence_id);
    assert_eq!(server.count(&replay, 2).await, manifest);

    req.checkpoint = first.next_checkpoint.unwrap();
    let resumed = run_sync(&adapter, &server, &req).await.unwrap();
    assert!(resumed.up_to_date);
    assert!(resumed.count_evidence_id.is_none());
    assert_eq!(server.peer.document_count(), 2);
    assert_eq!(server.peer.evidence_count(), 1);
    assert_eq!(server.uploads.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn partial_upload_retries_without_sealing_early() {
    let source = source("public");
    let class = only_class(&source);
    let req = request(&source, &class);
    let adapter = export(&source, "public-v1");
    let server = RecordingServer::default();
    server.fail_one_document.store(true, Ordering::SeqCst);

    let err = run_sync(&adapter, &server, &req).await.unwrap_err();
    assert_eq!(err.code, "partial_result");
    assert_eq!(server.peer.evidence_count(), 0);
    assert_eq!(server.peer.document_count(), 1);

    let retry = run_sync(&adapter, &server, &req).await.unwrap();
    assert_eq!((retry.documents_uploaded, retry.documents_skipped), (1, 1));
    assert_eq!(
        retry
            .next_checkpoint
            .as_ref()
            .unwrap()
            .event_position
            .as_deref(),
        Some("public-v1")
    );
    assert_eq!(
        server.count(&retry, 2).await.completeness.rows_covered,
        Some(2)
    );
}

#[tokio::test]
async fn checkpoint_tracks_the_next_manifest() {
    let source = source("public");
    let class = only_class(&source);
    let mut req = request(&source, &class);
    let server = RecordingServer::default();
    let prior = run_sync(&export(&source, "public-v1"), &server, &req)
        .await
        .unwrap();
    req.checkpoint = prior.next_checkpoint.clone().unwrap();
    req.known_fingerprint = req.checkpoint.schema_fingerprint.clone();
    assert_eq!(req.checkpoint.event_position.as_deref(), Some("public-v1"));
    assert!(req.known_fingerprint.is_some());

    let next_export = export(&source, "public-v2");
    let next = run_sync(&next_export, &server, &req).await.unwrap();
    assert_eq!((next.documents_uploaded, next.documents_skipped), (2, 1));
    assert_eq!(next.documents_deleted, 0);
    assert_ne!(next.count_evidence_id, prior.count_evidence_id);
    let after = server.count(&next, 3).await;
    let before = server.count(&prior, 2).await;
    assert_eq!(
        after.snapshot_vector[0].marker.as_deref(),
        Some("public-v2")
    );
    assert_eq!(
        before.snapshot_vector[0].marker.as_deref(),
        Some("public-v1")
    );
    let cp = next.next_checkpoint.unwrap();
    assert_eq!(cp.event_position.as_deref(), Some("public-v2"));
    assert_eq!(cp.schema_fingerprint, req.known_fingerprint);
    assert!(cp.watermark.is_none());

    req.checkpoint = cp;
    let resumed = run_sync(&next_export, &server, &req).await.unwrap();
    assert!(resumed.up_to_date);
    assert_eq!(server.uploads.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn renamed_source_has_a_new_document_namespace() {
    let mut source = source("public");
    let class = only_class(&source);
    let server = RecordingServer::default();
    let original = run_sync(
        &export(&source, "public-v1"),
        &server,
        &request(&source, &class),
    )
    .await
    .unwrap();
    source.metadata.name = "renamed-public".into();
    let renamed = run_sync(
        &export(&source, "public-v1"),
        &server,
        &request(&source, &class),
    )
    .await
    .unwrap();

    assert_eq!(
        original.next_checkpoint.unwrap().source_id,
        "allotments-public"
    );
    assert_eq!(renamed.next_checkpoint.unwrap().source_id, "renamed-public");
    assert_eq!(
        (renamed.documents_uploaded, renamed.documents_skipped),
        (2, 0)
    );
    let uploads = server.uploads.lock().unwrap();
    assert_eq!(uploads[0].0, "allotments-public-allotments-public");
    assert_eq!(uploads[1].0, "renamed-public-allotments-public");
    for (before, after) in uploads[0].1.iter().zip(&uploads[1].1) {
        assert_eq!(before.bytes, after.bytes);
        let relative = before.path.strip_prefix("allotments-public/").unwrap();
        assert_eq!(after.path.strip_prefix("renamed-public/"), Some(relative));
    }
    assert_eq!(server.peer.document_count(), 4);
}

struct StagedExport(PathBuf);

impl StagedExport {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "matrix-clearview-landing-{}-{id}",
            std::process::id(),
        ));
        std::fs::create_dir(&path).unwrap();
        let export = Self(path);
        for name in ["manifest.json", "rows.csv"] {
            std::fs::copy(
                fixture_root().join("public-v1").join(name),
                export.0.join(name),
            )
            .unwrap();
        }
        export
    }

    fn replace(&self, name: &str, old: &str, new: &str) {
        let path = self.0.join(name);
        let original = std::fs::read_to_string(&path).unwrap();
        assert!(original.contains(old));
        std::fs::write(path, original.replace(old, new)).unwrap();
    }

    fn adapter(&self, source: &DataSourceDoc) -> LandingAdapter {
        LandingAdapter::new_file(&source.metadata.name, &self.0, "manifest.json")
    }
}

impl Drop for StagedExport {
    fn drop(&mut self) {
        for name in ["manifest.json", "rows.csv"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[tokio::test]
async fn manifest_hash_drift_refuses_before_upload() {
    let source = source("public");
    let class = only_class(&source);
    let staged = StagedExport::new();
    staged.replace("rows.csv", "12.50", "12.51");
    let server = RecordingServer::default();
    let err = run_sync(&staged.adapter(&source), &server, &request(&source, &class))
        .await
        .unwrap_err();
    assert_eq!(err.code, "schema_drift");
    assert!(err.message.contains("declared sha256"));
    server.assert_no_writes();
}

#[tokio::test]
async fn manifest_type_drift_refuses_before_upload() {
    let source = source("public");
    let class = only_class(&source);
    let mut req = request(&source, &class);
    let staged = StagedExport::new();
    let adapter = staged.adapter(&source);
    req.known_fingerprint = Some(adapter.introspect().await.unwrap().1.fingerprint);
    staged.replace("manifest.json", "\"decimal\", \"scale\": 2", "\"int64\"");
    let server = RecordingServer::default();

    let err = run_sync(&adapter, &server, &req).await.unwrap_err();
    assert_eq!(err.code, "schema_drift");
    assert!(err.message.contains("changed since the last run"));

    req.known_fingerprint = None;
    let err = run_sync(&adapter, &server, &req).await.unwrap_err();
    assert_eq!(err.code, "schema_drift");
    assert!(err.message.contains("'amount'") && err.message.contains("not an int64"));
    server.assert_no_writes();
}

#[tokio::test]
async fn row_limit_is_disclosed_in_sealed_coverage() {
    let source = source("public");
    let class = only_class(&source);
    let mut req = request(&source, &class);
    req.limits.max_rows = 1;
    let server = RecordingServer::default();
    let limited = run_sync(&export(&source, "public-v1"), &server, &req)
        .await
        .unwrap();
    assert_eq!((limited.records_rendered, limited.records_excluded), (1, 1));
    assert_eq!(server.peer.document_count(), 1);
    let coverage = server.count(&limited, 1).await.completeness;
    assert_eq!(coverage.declared_max_rows, Some(1));
    assert_eq!(coverage.rows_covered, Some(1));
    assert_eq!(coverage.rows_excluded, Some(1));
    assert!(coverage.exclusion_reason.unwrap().contains("maxRows"));
}

#[tokio::test]
async fn declared_projection_bounds_rendered_records() {
    let source = source("public");
    let class = only_class(&source);
    let server = RecordingServer::default();
    run_sync(
        &export(&source, "public-v1"),
        &server,
        &request(&source, &class),
    )
    .await
    .unwrap();

    let uploads = server.uploads.lock().unwrap();
    let docs = &uploads[0].1;
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0].path, "allotments-public/allotments/101.md");
    assert_eq!(
        docs[0].bytes,
        b"# allotments 101\n\n| field | value |\n| --- | --- |\n| id | 101 |\n| title | Orchid allotment |\n| amount | 12.50 |\n",
    );
    for doc in docs {
        let body = std::str::from_utf8(&doc.bytes).unwrap();
        assert!(!body.contains("internal_note") && !body.contains("producer-only"));
    }
}

#[tokio::test]
async fn unavailable_capabilities_refuse() {
    let source = source("public");
    let class = only_class(&source);
    let mut req = request(&source, &class);
    let adapter = export(&source, "public-v1");
    let server = RecordingServer::default();
    let capabilities = adapter.capabilities();
    assert!(!capabilities.query_contracts);
    assert!(capabilities
        .require_policy(PolicyStrategy::PerClassPrincipals)
        .is_ok());
    let err = capabilities
        .require_policy(PolicyStrategy::SourceNative)
        .unwrap_err();
    assert_eq!(err.code, "policy_delegation_unavailable");

    for mode in [SyncMode::Watermark, SyncMode::Cdf, SyncMode::Cdc] {
        req.mode = mode;
        let err = run_sync(&adapter, &server, &req).await.unwrap_err();
        assert_eq!(err.code, "not_covered");
        assert!(err.message.contains(&format!("{mode:?}")));
    }
    let identity = EffectiveIdentity {
        class: Some(class.name.clone()),
        credential_ref: class.credential_ref.clone(),
        principal: class.credential_ref.clone().unwrap(),
    };
    let err = adapter
        .execute(
            "SELECT id FROM allotments",
            &Default::default(),
            &identity,
            req.limits,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_covered");
    server.assert_no_writes();
}

#[tokio::test]
async fn separate_exports_bind_separate_class_principals() {
    let public = source("public");
    let restricted = source("restricted");
    let public_class = only_class(&public);
    let restricted_class = only_class(&restricted);
    let mut missing_principal = restricted.spec.authorization.clone();
    missing_principal.classes[0].credential_ref = None;
    assert_eq!(
        resolve_classes(&missing_principal).unwrap_err().code,
        "policy_delegation_unavailable"
    );
    let server = RecordingServer::default();
    let a = run_sync(
        &export(&public, "public-v1"),
        &server,
        &request(&public, &public_class),
    )
    .await
    .unwrap();
    let b = run_sync(
        &export(&restricted, "restricted-v1"),
        &server,
        &request(&restricted, &restricted_class),
    )
    .await
    .unwrap();
    let a_manifest = server.count(&a, 2).await;
    let b_manifest = server.count(&b, 1).await;
    assert_eq!(a_manifest.authorization_class, public_class.as_core());
    assert_eq!(b_manifest.authorization_class, restricted_class.as_core());
    assert_eq!(
        a_manifest.execution.effective_principal.as_deref(),
        Some("fixture-public-reader")
    );
    assert_eq!(
        b_manifest.execution.effective_principal.as_deref(),
        Some("fixture-reserve-reader")
    );

    let public_reader = server.peer.as_reader(0, &[]);
    public_reader
        .get_evidence(a.count_evidence_id.as_deref().unwrap())
        .await
        .unwrap();
    let restricted_id = b.count_evidence_id.as_deref().unwrap();
    for reader in [
        public_reader,
        server.peer.as_reader(1, &["reserve"]),
        server.peer.as_reader(2, &[]),
    ] {
        let denied = reader.get_evidence(restricted_id).await.unwrap_err();
        assert!(matches!(denied, ServerError::Problem { status: 403, .. }));
    }
    let authorized = server
        .peer
        .as_reader(2, &["reserve"])
        .get_evidence(restricted_id)
        .await
        .unwrap();
    assert_eq!(authorized, b_manifest);

    let uploads = server.uploads.lock().unwrap();
    assert_eq!(uploads[0].0, "allotments-public-allotments-public");
    assert_eq!(uploads[1].0, "allotments-restricted-allotments-reserve");
    assert_eq!(uploads[0].1.len(), 2);
    assert_eq!(uploads[1].1.len(), 1);
    assert_eq!(
        uploads[1].1[0].path,
        "allotments-restricted/allotments/901.md"
    );
    for doc in &uploads[0].1 {
        assert!(doc.path.starts_with("allotments-public/"));
        assert!(doc.metadata.contains(&("class".into(), "public".into())));
        assert!(!std::str::from_utf8(&doc.bytes).unwrap().contains("Juniper"));
    }
    assert!(uploads[1].1[0]
        .metadata
        .contains(&("class".into(), "reserve".into())));
}

#[tokio::test]
async fn mode_c_shadows_then_rolls_back_a_promoted_claim() {
    use munarium_matrix_workers::{
        observe, reconcile_with, rollback, ObserveContext, ProposalLedger, ProposalRecord,
        ReconcileOptions, RollbackRequest,
    };

    #[derive(Default)]
    struct FixtureProposals(Mutex<Vec<ProposalRecord>>);

    #[async_trait]
    impl ProposalLedger for FixtureProposals {
        async fn seen(
            &self,
            tenant: &str,
            key: &str,
        ) -> std::result::Result<Option<String>, munarium_matrix_core::Refusal> {
            assert_eq!(tenant, TENANT);
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|record| record.idempotency_key == key)
                .map(|record| record.claim_id.clone()))
        }

        async fn record(
            &self,
            tenant: &str,
            record: &ProposalRecord,
        ) -> std::result::Result<(), munarium_matrix_core::Refusal> {
            assert_eq!(tenant, TENANT);
            self.0.lock().unwrap().push(record.clone());
            Ok(())
        }
    }

    let asset = parse_asset(include_str!("../../fixtures/clearview/mode-c-mapping.yaml")).unwrap();
    assert!(munarium_matrix_types::is_valid(&asset.validate()));
    let Asset::ClaimMapping(mapping) = asset else {
        panic!("expected a claim mapping")
    };
    let source = source("public");
    let class = only_class(&source);
    let req = request(&source, &class);
    let identity = EffectiveIdentity {
        class: Some(class.name.clone()),
        credential_ref: class.credential_ref.clone(),
        principal: class.credential_ref.clone().unwrap(),
    };
    let ctx = ObserveContext {
        tenant: TENANT,
        source_id: req.source_id,
        batch_id: "clearview-shadow",
        run_id: None,
        limits: req.limits,
        identity: &identity,
    };
    let adapter = export(&source, "public-v2");
    let (batch, stats, _) = observe(&adapter, &mapping, &req.checkpoint, &ctx)
        .await
        .unwrap();
    assert!(stats.complete);
    assert_eq!(batch.observations.len(), 3);

    let seed: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../fixtures/clearview/mode-c-ledger-seed.json"
    ))
    .unwrap();
    let initial: Vec<_> = seed
        .iter()
        .enumerate()
        .map(|(i, row)| LedgerFact {
            claim_id: Some(format!("seed-{}", i + 1)),
            subject: row["subject"].as_str().unwrap().into(),
            key: row["key"].as_str().unwrap().into(),
            value: row["value"].as_str().unwrap().into(),
            seq: (i + 1) as u64,
            status: Some("accepted".into()),
            provenance: Some("document".into()),
            origin_kind: None,
        })
        .collect();
    let server = MockServer::new();
    let version = "fixture-ledger";
    server.seed_facts(version, initial.clone());
    let out = reconcile_with(
        &server,
        &mapping,
        version,
        &batch,
        &serde_json::to_vec(&batch).unwrap(),
        &ReconcileOptions {
            tenant: TENANT,
            promoted: false,
            source_id: req.source_id,
            proposals: None,
            source_complete: stats.complete,
        },
    )
    .await
    .unwrap();

    assert_eq!(
        (
            out.agreements,
            out.discrepancies,
            out.findings_filed,
            out.proposals
        ),
        (1, 2, 2, 0)
    );
    assert!(out.canon_untouched);
    assert_eq!(server.all_facts(version), initial);
    assert!(server.proposed_claims().is_empty());
    let id = out.batch_evidence_id.expect("observation evidence");
    let evidence = server.get_evidence(&id).await.unwrap();
    assert_eq!(evidence.kind, ArtifactKind::Observations);
    assert_eq!(evidence.source.source_id, req.source_id);
    assert!(server
        .filed_findings()
        .iter()
        .any(|finding| finding.detail["subject"] == "allotment.102"
            && finding.detail["source"]["value"] == "28.10"
            && finding.detail["ledger"]["value"] == "27.05"
            && finding.detail["source"]["evidence_id"] == id));

    let asset = parse_asset(include_str!(
        "../../fixtures/clearview/mode-c-authoritative-mapping.yaml"
    ))
    .unwrap();
    assert!(munarium_matrix_types::is_valid(&asset.validate()));
    let Asset::ClaimMapping(authoritative) = asset else {
        panic!("expected a claim mapping")
    };
    let promoted_ctx = ObserveContext {
        batch_id: "clearview-promoted",
        ..ctx
    };
    let (batch, stats, _) = observe(&adapter, &authoritative, &req.checkpoint, &promoted_ctx)
        .await
        .unwrap();
    let bytes = serde_json::to_vec(&batch).unwrap();
    let proposals = FixtureProposals::default();
    let mut options = ReconcileOptions {
        tenant: TENANT,
        promoted: false,
        source_id: req.source_id,
        proposals: Some(&proposals),
        source_complete: stats.complete,
    };
    let before_promotion =
        reconcile_with(&server, &authoritative, version, &batch, &bytes, &options)
            .await
            .unwrap();
    assert_eq!(before_promotion.proposals, 0);
    assert_eq!(server.all_facts(version), initial);

    options.promoted = true;
    let after_promotion =
        reconcile_with(&server, &authoritative, version, &batch, &bytes, &options)
            .await
            .unwrap();
    assert_eq!(
        (
            after_promotion.proposals,
            after_promotion.withheld_out_of_scope
        ),
        (1, 1)
    );
    let recorded = proposals.0.lock().unwrap().clone();
    let [proposal] = recorded.as_slice() else {
        panic!("expected one recorded proposal")
    };
    assert_eq!(proposal.subject, "allotment.102");
    assert_eq!(proposal.value, "28.10");
    assert_eq!(proposal.status, "accepted");
    assert_eq!(proposal.supersedes_id.as_deref(), Some("seed-2"));
    let writes = server.proposed_claims();
    assert_eq!(writes[0].origin.kind, "connector");
    assert_eq!(
        writes[0].origin.evidence_id,
        after_promotion.batch_evidence_id
    );

    let mapping_ref = authoritative.metadata.asset_ref();
    let restored = rollback(
        &server,
        &RollbackRequest {
            tenant: TENANT,
            source_id: req.source_id,
            mapping_ref: &mapping_ref,
            decision_id: "fixture-rollback",
            proposals: &recorded,
            ledger: &proposals,
        },
    )
    .await
    .unwrap();
    assert_eq!(restored.superseded, 1);
    let writes = server.proposed_claims();
    assert_eq!(writes[1].origin.kind, "rollback");
    assert_eq!(
        writes[1].supersedes_id.as_deref(),
        Some(proposal.claim_id.as_str())
    );
    assert_eq!(writes[1].value, "27.05");
    let history = server.all_facts(version);
    assert_eq!(history.len(), 4);
    assert_eq!(history[..2], initial);
    let current = server.slice_facts(version, None).await.unwrap();
    assert_eq!(current.len(), 2);
    assert!(current
        .iter()
        .any(|fact| fact.subject == "allotment.102" && fact.value == "27.05"));
}
