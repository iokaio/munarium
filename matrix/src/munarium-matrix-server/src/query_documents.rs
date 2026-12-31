// SPDX-License-Identifier: Apache-2.0
//! Execute the reviewed sections of one query-document slice.

use crate::state::{AppState, Caller};
use munarium_matrix_core::Refusal;
use munarium_matrix_types::assets::QueryDocumentDoc;
use munarium_matrix_types::contract::EvidenceBlock;
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSliceRequest {
    pub slice: String,
}

async fn load_document(
    state: &AppState,
    tenant: &str,
    name: &str,
) -> Result<QueryDocumentDoc, Refusal> {
    match crate::runtime::load_asset(state, tenant, "QueryDocument", name).await? {
        munarium_matrix_types::Asset::QueryDocument(document) => Ok(*document),
        _ => Err(Refusal::invalid(
            "asset_invalid",
            "stored asset is not a query document",
        )),
    }
}

/// Enqueue one declared slice under the document version resolved at request time.
///
/// A refusal is journaled (1.6.0), on both planes that call this.
pub(crate) async fn enqueue_slice(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    slice: chrono::NaiveDate,
    request_id: Option<String>,
    via: &'static str,
) -> Result<munarium_matrix_types::dto::JobAccepted, Refusal> {
    let result = enqueue_slice_inner(state, caller, name, slice, request_id.clone(), via).await;
    if let Err(r) = &result {
        journal_refusal(state, caller, name, request_id, via, r).await;
    }
    result
}

/// Journal a refused query-document enqueue. Best-effort, like every
/// journal write on a refusal path.
pub(crate) async fn journal_refusal(
    state: &AppState,
    caller: &Caller,
    name: &str,
    request_id: Option<String>,
    via: &str,
    r: &Refusal,
) {
    if let Err(e) = state
        .store
        .journal(
            &caller.tenant,
            caller.stamp(
                munarium_matrix_store::journal::JournalRecord::new(
                    "enqueue_query_document",
                    "refused",
                )
                .asset("QueryDocument", name)
                .request(request_id)
                .via(via)
                .refused(r),
            ),
        )
        .await
    {
        tracing::warn!(error = %e, "could not journal a refused query-document enqueue");
    }
}

async fn enqueue_slice_inner(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    slice: chrono::NaiveDate,
    request_id: Option<String>,
    via: &'static str,
) -> Result<munarium_matrix_types::dto::JobAccepted, Refusal> {
    caller
        .require_rw()
        .map_err(|_| Refusal::policy_denied("query-document execution requires a write role"))?;
    let document = load_document(state, &caller.tenant, name).await?;
    let today = chrono::Utc::now().date_naive();
    if !munarium_matrix_types::validate::is_valid(
        &munarium_matrix_types::validate::validate_query_document(&document),
    ) {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query document declaration is invalid",
        ));
    }
    if !document.spec.slices.dates.contains(&slice) {
        return Err(Refusal::not_covered(
            "slice is not declared by the query document",
        ));
    }
    let pending = state
        .store
        .has_pending_query_document(&caller.tenant, &document.metadata.asset_ref(), slice)
        .await
        .map_err(|e| Refusal::source_unavailable(format!("query-document status: {e}")))?;
    for section in document.spec.sections.iter().filter(|_| !pending) {
        let contract =
            crate::runtime::load_contract(state, &caller.tenant, &section.contract).await?;
        munarium_matrix_workers::query_document::prepare_section(
            &document,
            section,
            &contract,
            &caller.tenant,
            slice,
            today,
        )?;
    }
    let job = state
        .store
        .enqueue_query_document(&caller.tenant, &document.metadata.asset_ref(), slice)
        .await
        .map_err(|e| Refusal::source_unavailable(format!("query-document queue: {e}")))?;
    if let Err(e) = state
        .store
        .journal(
            &caller.tenant,
            caller.stamp(
                munarium_matrix_store::journal::JournalRecord::new("enqueue_query_document", "ok")
                    .asset("QueryDocument", document.metadata.asset_ref())
                    .request(request_id)
                    .via(via),
            ),
        )
        .await
    {
        tracing::warn!(error = %e, "could not journal query-document enqueue");
    }
    Ok(munarium_matrix_types::dto::JobAccepted {
        principal: Some(crate::rest::principal(caller, via)),
        accepted: 1,
        jobs: vec![job],
        detail: format!("queued slice {slice}"),
    })
}

pub(crate) async fn enqueue_http(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(name): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<RunSliceRequest>,
) -> Result<axum::Json<munarium_matrix_types::dto::JobAccepted>, crate::rest::ApiError> {
    let caller = crate::rest::auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("enqueue_query_document", rid.clone(), "api")
        .asset("QueryDocument", &name);
    crate::rest::checked(&state, &caller, caller.require_rw(), rec).await?;
    let slice = match chrono::NaiveDate::parse_from_str(&request.slice, "%Y-%m-%d") {
        Ok(slice) if slice.to_string() == request.slice => slice,
        Ok(_) | Err(_) => {
            let r = Refusal::invalid("asset_invalid", "slice must be an ISO date, YYYY-MM-DD");
            journal_refusal(&state, &caller, &name, rid, "api", &r).await;
            return Err(r.into());
        }
    };
    Ok(axum::Json(
        enqueue_slice(&state, &caller, &name, slice, rid, "api").await?,
    ))
}

pub use munarium_matrix_types::dto::QueryDocumentSlices as SliceList;

pub(crate) async fn list_slices(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
) -> Result<SliceList, Refusal> {
    let document = load_document(state, &caller.tenant, name).await?;
    let slices = state
        .store
        .list_query_document_slices(
            &caller.tenant,
            &document.metadata.asset_ref(),
            &document.spec.slices.dates,
        )
        .await
        .map_err(|e| Refusal::source_unavailable(format!("query-document status: {e}")))?;
    Ok(SliceList { slices })
}

pub(crate) async fn list_slices_http(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(name): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> Result<axum::Json<SliceList>, crate::rest::ApiError> {
    let caller = crate::rest::auth(&state, &headers).await?;
    Ok(axum::Json(list_slices(&state, &caller, &name).await?))
}

/// The contract and its sealed result are kept together for rendering. A
/// section can be sealed without the document being published; a refusal in
/// any later section prevents the caller from publishing the whole document.
pub struct ExecutedSection {
    pub name: String,
    pub contract: munarium_matrix_types::QueryContractDoc,
    pub intent: munarium_matrix_types::contract::QueryIntent,
    pub traced: munarium_matrix_workers::query::Traced,
}

/// Resolve and validate all pinned contracts before executing any section.
/// The result is suitable for publication only if every section succeeds.
pub async fn execute_slice(
    state: &Arc<AppState>,
    caller: &Caller,
    document: &QueryDocumentDoc,
    slice: chrono::NaiveDate,
) -> Result<Vec<ExecutedSection>, Refusal> {
    caller
        .require_rw()
        .map_err(|_| Refusal::policy_denied("query-document execution requires a write role"))?;
    let run_date = chrono::Utc::now().date_naive();
    let mut prepared = Vec::with_capacity(document.spec.sections.len());
    for section in &document.spec.sections {
        let contract =
            crate::runtime::load_contract(state, &caller.tenant, &section.contract).await?;
        let intent = munarium_matrix_workers::query_document::prepare_section(
            document,
            section,
            &contract,
            &caller.tenant,
            slice,
            run_date,
        )?;
        prepared.push((section, contract, intent));
    }
    if prepared.is_empty() {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query document has no sections",
        ));
    }
    let mut executed = Vec::with_capacity(prepared.len());
    for (section, contract, intent) in prepared {
        let traced = crate::execute::execute_document_section(
            state,
            caller,
            &section.contract,
            &intent,
            &document.spec.authorization_class,
            section,
            slice < run_date,
        )
        .await?;
        match &traced.block {
            EvidenceBlock::CompleteTable {
                evidence_id,
                manifest,
                truncated,
                ..
            } if !evidence_id.is_empty()
                && !truncated
                && !manifest.completeness.truncated
                && manifest.completeness.rows_excluded.unwrap_or(0) == 0
                && !traced.result.truncated
                && manifest.logical_result_hash
                    == munarium_matrix_core::logical_result_hash(&traced.result) => {}
            EvidenceBlock::CompleteTable {
                truncated,
                manifest,
                ..
            } if *truncated
                || manifest.completeness.truncated
                || manifest.completeness.rows_excluded.unwrap_or(0) > 0
                || traced.result.truncated =>
            {
                return Err(Refusal::result_truncated(
                    "query-document section is incomplete; no document was published",
                ));
            }
            _ => {
                return Err(Refusal::seal_failed(
                    "query-document section did not return matching sealed table evidence",
                ))
            }
        }
        executed.push(ExecutedSection {
            name: section.name.clone(),
            contract,
            intent,
            traced,
        });
    }
    Ok(executed)
}

/// Whether the publication created the document or reused its first capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationOutcome {
    pub path: String,
    pub already_published: bool,
}

/// The sync role runs only pinned assets from jobs enqueued by an authorized
/// control-plane caller. The date is checked again at execution time.
pub(crate) async fn run_job(
    state: &Arc<AppState>,
    job: &munarium_matrix_store::queue::ClaimedJob,
) -> Result<(), Refusal> {
    let asset =
        crate::runtime::load_asset(state, &job.tenant_id, "QueryDocument", &job.target).await?;
    let munarium_matrix_types::Asset::QueryDocument(document) = asset else {
        return Err(Refusal::invalid(
            "asset_invalid",
            "sync job does not name a query document",
        ));
    };
    if document.metadata.asset_ref() != job.target {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query-document job must pin the asset version",
        ));
    }
    let slice = chrono::NaiveDate::parse_from_str(&job.entity, "%Y-%m-%d").map_err(|_| {
        Refusal::invalid("asset_invalid", "query-document job has an invalid slice")
    })?;
    let caller = Caller::new(job.tenant_id.clone(), "rw");
    publish_slice(state, &caller, &document, slice).await?;
    Ok(())
}

/// Execute, stage the original bytes durably, then upload under a row lock.
/// A changed result is refused and a same-result replay never rewrites bytes.
pub async fn publish_slice(
    state: &Arc<AppState>,
    caller: &Caller,
    document: &QueryDocumentDoc,
    slice: chrono::NaiveDate,
) -> Result<PublicationOutcome, Refusal> {
    caller
        .require_rw()
        .map_err(|_| Refusal::policy_denied("query-document execution requires a write role"))?;
    if !munarium_matrix_types::validate::is_valid(
        &munarium_matrix_types::validate::validate_query_document(document),
    ) {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query document declaration is invalid",
        ));
    }
    if !document.spec.slices.dates.contains(&slice) {
        return Err(Refusal::not_covered(
            "slice is not declared by the query document",
        ));
    }
    let server = crate::runtime::open_server_client(state)?;
    if let Some(lock) = state
        .store
        .lock_pending_query_document(&caller.tenant, &document.metadata.asset_ref(), slice)
        .await
        .map_err(|e| {
            Refusal::source_unavailable(format!("query-document publication store: {e}"))
        })?
    {
        return publish_locked(server.as_ref(), lock, &document.metadata.name).await;
    }
    let executed = execute_slice(state, caller, document, slice).await?;
    let proposed = render_staged(document, &caller.tenant, slice, &executed)?;
    publish_staged(
        &state.store,
        server.as_ref(),
        &proposed,
        &document.metadata.name,
    )
    .await
}

async fn publish_staged(
    store: &munarium_matrix_store::MatrixStore,
    server: &dyn munarium_matrix_server_client::ServerClient,
    proposed: &munarium_matrix_store::query_documents::StagedQueryDocument,
    name: &str,
) -> Result<PublicationOutcome, Refusal> {
    let lock = store.reserve_query_document(proposed).await.map_err(|e| match e {
        munarium_matrix_store::StoreError::Conflict(_) => Refusal::invalid("query_document_slice_changed", "this slice path already has a different reserved result; choose a new document name"),
        other => Refusal::source_unavailable(format!("query-document publication store: {other}")),
    })?;
    publish_locked(server, lock, name).await
}

async fn publish_locked(
    server: &dyn munarium_matrix_server_client::ServerClient,
    lock: munarium_matrix_store::query_documents::LockedQueryDocument,
    name: &str,
) -> Result<PublicationOutcome, Refusal> {
    let path = lock.document.path.clone();
    if lock.document.published {
        return Ok(PublicationOutcome {
            path,
            already_published: true,
        });
    }
    let metadata: Vec<(String, String)> = serde_json::from_value(lock.document.metadata.clone())
        .map_err(|_| Refusal::source_unavailable("stored query-document metadata is invalid"))?;
    let upload = munarium_matrix_server_client::UploadDocument {
        path: path.clone(),
        bytes: lock.document.body.clone(),
        media_type: "text/markdown".into(),
        metadata,
    };
    let outcome = server
        .bulk_upload(&format!("query-document-{name}"), &[upload])
        .await
        .map_err(|e| e.to_refusal())?;
    if outcome.failed != 0 || outcome.stored.checked_add(outcome.skipped_existing) != Some(1) {
        return Err(Refusal::partial_result(
            "query-document upload did not confirm exactly one document",
        ));
    }
    lock.mark_published().await.map_err(|e| {
        Refusal::source_unavailable(format!("query-document publication store: {e}"))
    })?;
    Ok(PublicationOutcome {
        path,
        already_published: false,
    })
}

fn render_staged(
    document: &QueryDocumentDoc,
    tenant: &str,
    slice: chrono::NaiveDate,
    executed: &[ExecutedSection],
) -> Result<munarium_matrix_store::query_documents::StagedQueryDocument, Refusal> {
    use munarium_matrix_core::query_document::{render_query_document, QueryDocumentSection};
    let mut details = Vec::with_capacity(executed.len());
    for section in executed {
        let EvidenceBlock::CompleteTable {
            evidence_id,
            manifest,
            derivations,
            ..
        } = &section.traced.block
        else {
            return Err(Refusal::seal_failed(
                "expected table evidence for query-document section",
            ));
        };
        let parameters = section
            .intent
            .parameters
            .iter()
            .map(|(name, value)| serde_json::to_string(value).map(|value| (name.clone(), value)))
            .collect::<Result<std::collections::BTreeMap<_, _>, _>>()
            .map_err(|_| {
                Refusal::invalid("asset_invalid", "cannot encode query-document parameters")
            })?;
        let snapshot = serde_json::to_string(&manifest.snapshot_vector)
            .map_err(|_| Refusal::seal_failed("cannot encode snapshot vector"))?;
        details.push((parameters, snapshot, evidence_id, manifest, derivations));
    }
    let sections: Vec<_> = executed
        .iter()
        .zip(&details)
        .map(
            |(section, (parameters, snapshot, evidence_id, manifest, derivations))| {
                QueryDocumentSection {
                    title: &section.name,
                    description: section.contract.spec.description.as_deref().unwrap_or(""),
                    parameters,
                    result: &section.traced.result,
                    complete: !manifest.completeness.truncated
                        && manifest.completeness.rows_excluded.unwrap_or(0) == 0,
                    derivations,
                    evidence_id,
                    snapshot,
                    captured_at: manifest.execution.ended_at,
                }
            },
        )
        .collect();
    let rendered = render_query_document(
        &document.spec.output_prefix,
        &document.metadata.name,
        slice,
        &sections,
    )
    .map_err(|e| {
        Refusal::invalid(
            "asset_invalid",
            format!("query-document rendering refused: {e}"),
        )
    })?;
    // Exclude evidence IDs, execution times and snapshots: a repeated logical
    // answer reuses the first capture, including its original evidence.
    let identity: Vec<_> = executed.iter().map(|section| serde_json::json!({
        "name": section.name,
        "contract": section.contract.metadata.asset_ref(),
        "parameters": section.intent.parameters,
        "logical_result_hash": munarium_matrix_core::logical_result_hash(&section.traced.result),
    })).collect();
    let document_ref = document.metadata.asset_ref();
    let fingerprint_input = serde_json::to_vec(&(document_ref.as_str(), slice, &identity))
        .map_err(|_| Refusal::invalid("asset_invalid", "cannot encode query-document identity"))?;
    let fingerprint = format!("sha256:{}", hex::encode(Sha256::digest(fingerprint_input)));
    let metadata = serde_json::json!([
        ["doctype", "query-document"],
        ["document", document_ref.as_str()],
        [
            "render_version",
            munarium_matrix_core::query_document::QUERY_DOCUMENT_RENDER_VERSION
        ]
    ]);
    Ok(
        munarium_matrix_store::query_documents::StagedQueryDocument {
            tenant: tenant.into(),
            path: rendered.path,
            document_ref,
            slice,
            fingerprint,
            body: rendered.body.into_bytes(),
            metadata,
            published: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_matrix_store::query_documents::StagedQueryDocument;

    #[derive(Default)]
    struct EvidenceAndIngest {
        evidence: Vec<String>,
        uploads: Vec<(String, String)>,
        fail_upload: bool,
    }

    #[tokio::test]
    #[ignore = "needs the disposable T0 PostgreSQL fixture"]
    async fn joined_query_documents_publish_separate_slices() {
        use crate::config::{AuthMode, Config, Role};
        use axum::{
            extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router,
        };
        use munarium_matrix_types::Asset;

        let store_url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
            .expect("set a disposable T0 database URL");
        let tail = store_url.split_once('@').expect("fixture database URL").1;
        let reader_url = format!("postgres://matrix_reader:matrix-reader-dev@{tail}");
        let admin_url = format!("postgres://matrix:matrix-dev@{tail}");
        let admin = sqlx::PgPool::connect(&admin_url).await.unwrap();
        let store = munarium_matrix_store::MatrixStore::connect(&store_url, 4)
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let account = (uuid::Uuid::new_v4().as_u128() % 100_000_000_000u128) as i64 + 1;
        let today = chrono::Utc::now().date_naive();
        let yesterday = today.pred_opt().unwrap();
        let first_sql = include_str!("../../../fixtures/query-documents/first-slice.sql")
            .replace(
                "VALUES (1, 'west', '2026-09-01')",
                &format!("VALUES ({account}, 'west', '{yesterday}')"),
            )
            .replace("VALUES (1, 1,", &format!("VALUES ({account}, {account},"))
            .replace("2026-09-30", &yesterday.to_string());
        sqlx::raw_sql(&first_sql).execute(&admin).await.unwrap();

        let fake = Arc::new(std::sync::Mutex::new(EvidenceAndIngest::default()));
        let router = Router::new()
            .route(
                "/v1/evidence",
                post(
                    |State(fake): State<Arc<std::sync::Mutex<EvidenceAndIngest>>>,
                     Json(request): Json<serde_json::Value>| async move {
                        assert!(request["manifest"]["logical_result_hash"].is_string());
                        let mut fake = fake.lock().unwrap();
                        let id = format!("ev-fixture-{}", fake.evidence.len() + 1);
                        fake.evidence.push(id.clone());
                        Json(serde_json::json!({"evidence_id": id}))
                    },
                ),
            )
            .route(
                "/v1/ingest/bulk",
                post(|Json(request): Json<serde_json::Value>| async move {
                    let path = request["files"][0]["filename"].as_str().unwrap();
                    Json(serde_json::json!({"bulk_id":"fixture", "needed":[path]}))
                }),
            )
            .route(
                "/v1/ingest/bulk/fixture/chunk",
                post(
                    |State(fake): State<Arc<std::sync::Mutex<EvidenceAndIngest>>>,
                     Json(request): Json<serde_json::Value>| async move {
                        let mut fake = fake.lock().unwrap();
                        if std::mem::take(&mut fake.fail_upload) {
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({"error":"fixture"})),
                            )
                                .into_response();
                        }
                        let path = request["files"][0]["filename"].as_str().unwrap().to_owned();
                        let bytes = request["files"][0]["content_base64"]
                            .as_str()
                            .unwrap()
                            .to_owned();
                        fake.uploads.push((path, bytes));
                        Json(serde_json::json!({"stored":1,"skipped_existing":0,"failed":0}))
                            .into_response()
                    },
                ),
            )
            .route(
                "/v1/ingest/bulk/fixture/complete",
                post(|| async {
                    Json(serde_json::json!({"status":"completed","stored":1,"skipped_existing":0}))
                }),
            )
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url = format!("http://{}", listener.local_addr().unwrap());
        let fake_task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        std::env::set_var("MATRIX_QUERY_DOCUMENT_TEST_READER", &reader_url);
        let source_yaml = include_str!("../../../fixtures/query-documents/source.yaml");
        let document_yaml = include_str!("../../../fixtures/query-documents/document.yaml")
            .replace(
                "fictional-pipeline",
                &format!("fictional-pipeline-{account}"),
            )
            .replace("2026-09-30", &yesterday.to_string())
            .replace("2026-10-31", &today.to_string())
            .replace("value: \"1\"", &format!("value: \"{account}\""));
        let tenant = format!("query-doc-e2e-{account}");
        let assets = [
            source_yaml,
            include_str!("../../../fixtures/query-documents/joined-contract.yaml"),
            include_str!("../../../fixtures/query-documents/events-contract.yaml"),
            document_yaml.as_str(),
        ];
        for yaml in assets {
            let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
            let findings = asset.validate();
            assert!(munarium_matrix_types::is_valid(&findings), "{findings:?}");
            store.apply_asset(&tenant, &asset, yaml).await.unwrap();
        }
        let Asset::QueryDocument(document) =
            munarium_matrix_types::parse_asset(&document_yaml).unwrap()
        else {
            panic!("query document")
        };
        let config = Config {
            role: Role::All,
            http_addr: "127.0.0.1:0".into(),
            ops_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            database_url: None,
            db_max_conns: 4,
            auth: AuthMode::Disabled,
            server_url: Some(server_url),
            server_token_ref: None,
            server_inline_seal_bytes: Default::default(),
            target_server_version: "1.5.2".into(),
            max_concurrency: 4,
            egress_default_deny: true,
            log_format_json: false,
            instance_id: "fixture".into(),
            file_root: None,
            folder_root: None,
            static_token_file: None,
            promotion_min_identity_precision: 0.95,
            promotion_min_value_conformance: 0.99,
            operator: None,
            transport: crate::tls::Transport::plaintext(),
        };
        let state = AppState::new(config, store.clone());
        let caller = Caller::new(tenant.clone(), "rw");
        // A historical document is refused before any section executes if
        // even one pinned contract lacks the required history declaration.
        let current_only_yaml =
            include_str!("../../../fixtures/query-documents/events-contract.yaml")
                .replace("\r\n", "\n")
                .replace("query-document-events", "query-document-current-events")
                .replace(
                    "  history: { preservesHistory: true, effectiveTimeFields: { query_document_events: effective_on } }\n",
                    "",
                );
        let current_only = munarium_matrix_types::parse_asset(&current_only_yaml).unwrap();
        assert!(munarium_matrix_types::is_valid(&current_only.validate()));
        store
            .apply_asset(&tenant, &current_only, &current_only_yaml)
            .await
            .unwrap();
        let uncovered_yaml = document_yaml
            .replace("fictional-pipeline", "fictional-uncovered")
            .replace("query-document-events@1", "query-document-current-events@1");
        let Asset::QueryDocument(uncovered) =
            munarium_matrix_types::parse_asset(&uncovered_yaml).unwrap()
        else {
            panic!("query document")
        };
        assert_eq!(
            execute_slice(&state, &caller, &uncovered, yesterday)
                .await
                .err()
                .unwrap()
                .code,
            "query_document_history_required"
        );
        assert!(fake.lock().unwrap().evidence.is_empty());

        // Invalid bindings and historical fields are refused before the first
        // section can seal evidence or upload any document.
        let mut literal = uncovered.clone();
        literal.spec.sections[1].parameters.insert(
            "as_of".into(),
            serde_json::from_value(serde_json::json!({"type":"date", "value":"2020-01-01"}))
                .unwrap(),
        );
        assert_eq!(
            publish_slice(&state, &caller, &literal, today)
                .await
                .unwrap_err()
                .code,
            "query_document_history_required"
        );
        let mut unbound = uncovered.clone();
        unbound.spec.sections[1].parameters.remove("as_of");
        assert_eq!(
            publish_slice(&state, &caller, &unbound, today)
                .await
                .unwrap_err()
                .code,
            "query_document_history_required"
        );
        let mut historical_unbound = document.clone();
        historical_unbound.spec.sections[1]
            .parameters
            .remove("as_of");
        assert_eq!(
            publish_slice(&state, &caller, &historical_unbound, yesterday)
                .await
                .unwrap_err()
                .code,
            "query_document_history_required"
        );
        for (name, history) in [
            (
                "query-document-no-field",
                "  history: { preservesHistory: true }\n",
            ),
            (
                "query-document-projected-field",
                "  history: { preservesHistory: true, effectiveTimeFields: { query_document_events: amount } }\n",
            ),
        ] {
            let yaml = include_str!("../../../fixtures/query-documents/events-contract.yaml")
                .replace("\r\n", "\n")
                .replace("query-document-events", name)
                .replace(
                    "  history: { preservesHistory: true, effectiveTimeFields: { query_document_events: effective_on } }\n",
                    history,
                );
            let asset = munarium_matrix_types::parse_asset(&yaml).unwrap();
            assert!(munarium_matrix_types::is_valid(&asset.validate()));
            store.apply_asset(&tenant, &asset, &yaml).await.unwrap();
            let mut invalid = document.clone();
            invalid.spec.sections[1].contract = format!("{name}@1");
            assert_eq!(
                publish_slice(&state, &caller, &invalid, yesterday)
                    .await
                    .unwrap_err()
                    .code,
                "query_document_history_required",
                "{name}"
            );
        }
        {
            let fake = fake.lock().unwrap();
            assert!(fake.evidence.is_empty());
            assert!(fake.uploads.is_empty());
        }

        fake.lock().unwrap().fail_upload = true;
        assert!(publish_slice(&state, &caller, &document, yesterday)
            .await
            .is_err());
        assert_eq!(fake.lock().unwrap().evidence.len(), 2);
        sqlx::query("INSERT INTO crm.query_document_events (event_id, account_id, effective_on, amount, private_note) VALUES ($1,$2,$3,30,'hidden-fixture')")
            .bind(account + 3).bind(account).bind(yesterday).execute(&admin).await.unwrap();
        let first = publish_slice(&state, &caller, &document, yesterday)
            .await
            .unwrap();
        assert_eq!(
            fake.lock().unwrap().evidence.len(),
            2,
            "resume must not execute sources again"
        );
        sqlx::query("DELETE FROM crm.query_document_events WHERE event_id = $1")
            .bind(account + 3)
            .execute(&admin)
            .await
            .unwrap();
        let second_sql = include_str!("../../../fixtures/query-documents/second-slice.sql")
            .replace(
                "VALUES (2, 1,",
                &format!("VALUES ({}, {account},", account + 1),
            )
            .replace("2026-10-31", &today.to_string());
        sqlx::raw_sql(&second_sql).execute(&admin).await.unwrap();
        let second = publish_slice(&state, &caller, &document, today)
            .await
            .unwrap();
        assert_ne!(first.path, second.path);
        let first_row = store
            .lock_query_document(&tenant, &first.path)
            .await
            .unwrap();
        let first_body = String::from_utf8(first_row.document.body.clone()).unwrap();
        assert!(first_row.document.published);
        assert!(first_body.contains("ev-fixture-1") && first_body.contains("ev-fixture-2"));
        assert!(
            first_body.contains("| 10 |")
                && !first_body.contains("| 20 |")
                && !first_body.contains("| 30 |")
                && !first_body.contains("hidden-fixture")
        );
        drop(first_row);
        let second_row = store
            .lock_query_document(&tenant, &second.path)
            .await
            .unwrap();
        let second_body = String::from_utf8(second_row.document.body.clone()).unwrap();
        assert!(second_body.contains("ev-fixture-3") && second_body.contains("ev-fixture-4"));
        assert!(
            second_body.contains("| 10 |")
                && second_body.contains("| 20 |")
                && !second_body.contains("hidden-fixture")
        );
        drop(second_row);
        assert!(
            publish_slice(&state, &caller, &document, yesterday)
                .await
                .unwrap()
                .already_published
        );
        sqlx::query("INSERT INTO crm.query_document_events (event_id, account_id, effective_on, amount, private_note) VALUES ($1,$2,$3,30,'hidden-fixture')")
            .bind(account + 2).bind(account).bind(today).execute(&admin).await.unwrap();
        assert_eq!(
            publish_slice(&state, &caller, &document, today)
                .await
                .unwrap_err()
                .code,
            "query_document_slice_changed"
        );
        {
            let fake_data = fake.lock().unwrap();
            assert_eq!(fake_data.uploads.len(), 2);
            assert_eq!(fake_data.evidence.len(), 8);
            assert_eq!(fake_data.uploads[0].0, first.path);
            assert_eq!(
                fake_data.uploads[0].1,
                munarium_matrix_core::Value::Bytes(first_body.into_bytes())
                    .canonical_text()
                    .unwrap()
            );
            assert_eq!(fake_data.uploads[1].0, second.path);
            assert_eq!(
                fake_data.uploads[1].1,
                munarium_matrix_core::Value::Bytes(second_body.into_bytes())
                    .canonical_text()
                    .unwrap()
            );
        }
        sqlx::query("DELETE FROM matrix.query_document_publications WHERE tenant_id = $1")
            .bind(&tenant)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM matrix.assets WHERE tenant_id = $1")
            .bind(&tenant)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM crm.query_document_events WHERE account_id = $1")
            .bind(account)
            .execute(&admin)
            .await
            .unwrap();
        sqlx::query("DELETE FROM crm.query_document_accounts WHERE account_id = $1")
            .bind(account)
            .execute(&admin)
            .await
            .unwrap();
        std::env::remove_var("MATRIX_QUERY_DOCUMENT_TEST_READER");
        fake_task.abort();
    }

    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn reservations_replay_original_bytes_and_refuse_changed_results() {
        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
            .expect("set a disposable test database URL");
        let store = munarium_matrix_store::MatrixStore::connect(&url, 4)
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let tenant = format!("query-doc-test-{}", uuid::Uuid::new_v4());
        let server = munarium_matrix_server_client::MockServer::new();
        let mut staged = StagedQueryDocument {
            tenant: tenant.clone(),
            path: "reports/test/2026-09-30.md".into(),
            document_ref: "test@1".into(),
            slice: chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap(),
            fingerprint: "sha256:first".into(),
            body: b"original evidence and timestamp".to_vec(),
            metadata: serde_json::json!([["class", "sales"]]),
            published: false,
        };
        *server.fail_next.lock().unwrap() = Some(
            munarium_matrix_server_client::ServerError::Transport("fixture failure".into()),
        );
        assert!(publish_staged(&store, &server, &staged, "test")
            .await
            .is_err());
        let first = store
            .lock_query_document(&tenant, &staged.path)
            .await
            .unwrap();
        assert!(!first.document.published);
        assert_eq!(first.document.body, staged.body);
        drop(first);
        // A changed result cannot replace even an unconfirmed reservation.
        let mut changed = staged.clone();
        changed.fingerprint = "sha256:changed-before-confirmation".into();
        changed.body = b"changed result".to_vec();
        assert_eq!(
            publish_staged(&store, &server, &changed, "test")
                .await
                .unwrap_err()
                .code,
            "query_document_slice_changed"
        );
        // Server accepted the original bytes, but Matrix did not record the
        // response. A retry must send those same bytes and complete the row.
        munarium_matrix_server_client::ServerClient::bulk_upload(
            &server,
            "test",
            &[munarium_matrix_server_client::UploadDocument {
                path: staged.path.clone(),
                bytes: staged.body.clone(),
                media_type: "text/markdown".into(),
                metadata: vec![("class".into(), "sales".into())],
            }],
        )
        .await
        .unwrap();
        staged.body = b"a different capture timestamp".to_vec();
        let (a, b) = tokio::join!(
            publish_staged(&store, &server, &staged, "test"),
            publish_staged(&store, &server, &staged, "test")
        );
        let outcomes = [a.unwrap().already_published, b.unwrap().already_published];
        assert!(outcomes.contains(&true) && outcomes.contains(&false));
        let persisted = store
            .lock_query_document(&tenant, &staged.path)
            .await
            .unwrap();
        assert!(persisted.document.published);
        assert_eq!(persisted.document.body, b"original evidence and timestamp");
        drop(persisted);
        let mut other_tenant = staged.clone();
        other_tenant.tenant = format!("{tenant}-other");
        assert_eq!(
            publish_staged(&store, &server, &other_tenant, "test")
                .await
                .unwrap_err()
                .code,
            "query_document_slice_changed"
        );
        staged.fingerprint = "sha256:changed".into();
        assert_eq!(
            publish_staged(&store, &server, &staged, "test")
                .await
                .unwrap_err()
                .code,
            "query_document_slice_changed"
        );
        staged.path = "reports/test/2026-10-31.md".into();
        staged.slice = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        assert!(
            !publish_staged(&store, &server, &staged, "test")
                .await
                .unwrap()
                .already_published
        );
        let (job_a, job_b) = tokio::join!(
            store.enqueue_query_document(&tenant, "test@1", staged.slice),
            store.enqueue_query_document(&tenant, "test@1", staged.slice)
        );
        let job_id = job_a.unwrap();
        assert_eq!(job_id, job_b.unwrap(), "active jobs must be deduplicated");
        let statuses = store
            .list_query_document_slices(&tenant, "test@1", &[staged.slice])
            .await
            .unwrap();
        assert_eq!(statuses[0].state, "queued");
        assert!(statuses[0].published);
        assert_eq!(statuses[0].job_id.as_deref(), Some(job_id.as_str()));
        sqlx::query("UPDATE matrix.sync_jobs SET state = 'running', attempts = 2 WHERE id = $1")
            .bind(&job_id)
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(
            store
                .enqueue_query_document(&tenant, "test@1", staged.slice)
                .await
                .unwrap(),
            job_id
        );
        let mut job = munarium_matrix_store::queue::ClaimedJob {
            id: job_id.clone(),
            tenant_id: tenant.clone(),
            target: "test@1".into(),
            entity: staged.slice.to_string(),
            attempts: 1,
            is_document: false,
            is_query_document: true,
        };
        assert!(!store.finish_query_document_job(&job, None).await.unwrap());
        job.attempts = 2;
        let refusal = Refusal::invalid("query_document_slice_changed", "fixture changed");
        assert!(store
            .finish_query_document_job(&job, Some(&refusal))
            .await
            .unwrap());
        let statuses = store
            .list_query_document_slices(&tenant, "test@1", &[staged.slice])
            .await
            .unwrap();
        assert_eq!(statuses[0].state, "failed");
        assert!(statuses[0].published);
        assert_eq!(
            statuses[0].refusal.as_ref().unwrap()["code"],
            "query_document_slice_changed"
        );
        let next_job = store
            .enqueue_query_document(&tenant, "test@1", staged.slice)
            .await
            .unwrap();
        assert_ne!(next_job, job_id);
        sqlx::query("DELETE FROM matrix.sync_jobs WHERE id = $1 OR id = $2")
            .bind(&job_id)
            .bind(&next_job)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM matrix.query_document_publications WHERE tenant_id = $1")
            .bind(&tenant)
            .execute(store.pool())
            .await
            .unwrap();
    }
}
