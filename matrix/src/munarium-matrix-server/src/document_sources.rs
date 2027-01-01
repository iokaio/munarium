// SPDX-License-Identifier: Apache-2.0
//! Registration and control-plane operations for the document connector seam.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Duration,
};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use munarium_matrix_core::Refusal;
use munarium_matrix_docsource::{DocError, DocumentSource};
use munarium_matrix_docsource_dropbox::DropboxSource;
use munarium_matrix_docsource_folder::FolderDocumentSource;
use munarium_matrix_docsource_objstore::ObjectDocumentSource;
use munarium_matrix_server_client::{HttpServerClient, ServerClient};
use munarium_matrix_store::{
    document_sources::DocumentSourceKey, journal::JournalRecord, queue::ClaimedJob, MatrixStore,
};
use munarium_matrix_types::{
    document_sources::DocumentConnector,
    dto::{
        DocumentSkipPage, DocumentSourceItemStatus, JobAccepted, PendingDocumentDenials, Problem,
    },
    Asset, DocumentSourceDoc,
};

use crate::{
    rest::{auth, ApiError},
    state::AppState,
};
use munarium_matrix_workers::document_sync::run_document_sync;

mod confluence;
mod confluence_oauth;

#[async_trait::async_trait]
pub trait DocumentConnectorFactory: Send + Sync {
    async fn open(&self, asset: &DocumentSourceDoc) -> Result<Box<dyn DocumentSource>, DocError>;

    async fn open_for_tenant(
        &self,
        asset: &DocumentSourceDoc,
        _tenant: &str,
        _store: &MatrixStore,
    ) -> Result<Box<dyn DocumentSource>, DocError> {
        self.open(asset).await
    }
}

struct ObjectStoreFactory;

#[async_trait::async_trait]
impl DocumentConnectorFactory for ObjectStoreFactory {
    async fn open(&self, asset: &DocumentSourceDoc) -> Result<Box<dyn DocumentSource>, DocError> {
        Ok(Box::new(ObjectDocumentSource::from_asset(asset)?))
    }
}

struct DropboxFactory;

struct FolderFactory;

#[async_trait::async_trait]
impl DocumentConnectorFactory for FolderFactory {
    async fn open(&self, asset: &DocumentSourceDoc) -> Result<Box<dyn DocumentSource>, DocError> {
        let base = std::env::var_os("MUNARIUM_MATRIX_FOLDER_ROOT")
            .filter(|value| !value.is_empty())
            .ok_or(DocError::Unavailable)?;
        Ok(Box::new(FolderDocumentSource::from_asset(
            asset,
            base.into(),
        )?))
    }
}

#[async_trait::async_trait]
impl DocumentConnectorFactory for DropboxFactory {
    async fn open(&self, asset: &DocumentSourceDoc) -> Result<Box<dyn DocumentSource>, DocError> {
        Ok(Box::new(DropboxSource::from_asset(asset)?))
    }
}

/// Resolve a source credential by key with the same environment and file
/// conventions as the rest of Matrix and a redacted error.
pub fn resolve_credential(asset: &DocumentSourceDoc, key: &str) -> Result<String, DocError> {
    let reference = asset
        .spec
        .connection
        .credential_refs
        .get(key)
        .ok_or(DocError::Denied)?;
    crate::config::resolve_secret(reference).map_err(|_| DocError::Denied)
}

#[derive(Default)]
pub struct DocumentConnectorRegistry {
    factories: HashMap<DocumentConnector, Arc<dyn DocumentConnectorFactory>>,
}

impl DocumentConnectorRegistry {
    pub fn builtins() -> Self {
        let mut registry = Self::default();
        // DocumentConnector::Sharepoint — SharePoint Online (Microsoft Graph)
        // DocumentConnector::Onedrive — OneDrive (Microsoft Graph)
        // DocumentConnector::Gdrive — Google Drive
        // DocumentConnector::Box — Box
        registry.register(DocumentConnector::Dropbox, Arc::new(DropboxFactory));
        registry.register(DocumentConnector::Folder, Arc::new(FolderFactory));
        registry.register(
            DocumentConnector::Confluence,
            Arc::new(confluence::ConfluenceFactory),
        );
        registry.register(DocumentConnector::Azblob, Arc::new(ObjectStoreFactory));
        registry.register(DocumentConnector::S3, Arc::new(ObjectStoreFactory));
        registry.register(DocumentConnector::Gcs, Arc::new(ObjectStoreFactory));
        registry
    }

    pub fn register(
        &mut self,
        kind: DocumentConnector,
        factory: Arc<dyn DocumentConnectorFactory>,
    ) -> Option<Arc<dyn DocumentConnectorFactory>> {
        self.factories.insert(kind, factory)
    }

    fn factory(&self, kind: DocumentConnector) -> Result<&dyn DocumentConnectorFactory, Refusal> {
        self.factories.get(&kind).map(Arc::as_ref).ok_or_else(|| {
            Refusal::new(
                munarium_matrix_core::RefusalClass::NotCovered,
                "adapter_not_available",
                format!(
                    "this build carries no '{}' document connector",
                    kind.as_str()
                ),
            )
        })
    }
}

async fn load_asset(
    state: &AppState,
    tenant: &str,
    name: &str,
) -> Result<DocumentSourceDoc, ApiError> {
    let asset = state
        .store
        .get_asset(tenant, "DocumentSource", name)
        .await?;
    match asset.parse() {
        Ok(Asset::DocumentSource(doc)) => Ok(*doc),
        _ => Err(DocError::Invalid.to_refusal().into()),
    }
}

pub(crate) async fn enqueue(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<JobAccepted>), ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("enqueue_document_sync", rid.clone(), "api").source(&name);
    crate::rest::checked(&state, &caller, caller.require_rw(), rec.clone()).await?;
    let result = enqueue_inner(&state, &caller, &name, rid).await;
    crate::rest::journal_on_error(&state, &caller, rec, result).await
}

async fn enqueue_inner(
    state: &Arc<AppState>,
    caller: &crate::state::Caller,
    name: &str,
    request_id: Option<String>,
) -> Result<(StatusCode, Json<JobAccepted>), ApiError> {
    let asset = load_asset(state, &caller.tenant, name).await?;
    state.document_connectors.factory(asset.spec.connector)?;
    let asset_ref = asset.metadata.asset_ref();
    let job = state
        .store
        .enqueue_document_sync(&caller.tenant, &asset_ref)
        .await?;
    state
        .store
        .journal(
            &caller.tenant,
            caller.stamp(
                JournalRecord::new("enqueue_document_sync", "ok")
                    .source(&asset_ref)
                    .request(request_id)
                    .via("api"),
            ),
        )
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(JobAccepted {
            principal: Some(crate::rest::principal(caller, crate::rest::VIA_API)),
            accepted: 1,
            jobs: vec![job],
            detail: format!("queued document source {asset_ref}"),
        }),
    ))
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResetPassResponse {
    pub(crate) asset_ref: String,
    pub(crate) reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = munarium_matrix_types::dto::WhoAmIResponse, required = false)]
    pub(crate) principal: Option<munarium_matrix_types::dto::WhoAmIResponse>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocumentPassStatus {
    pub(crate) asset_ref: String,
    #[schema(required = true)]
    pub(crate) enumeration_id: Option<String>,
}

pub(crate) async fn pass_status(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Json<DocumentPassStatus>, ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("read_document_pass", rid, "api").source(&name);
    crate::rest::checked(&state, &caller, caller.require_mgmt(), rec).await?;
    let asset = load_asset(&state, &caller.tenant, &name).await?;
    let key = DocumentSourceKey {
        tenant: caller.tenant,
        asset_ref: asset.metadata.asset_ref(),
    };
    let enumeration_id = state.store.document_pass_id(&key).await?;
    Ok(Json(DocumentPassStatus {
        asset_ref: key.asset_ref,
        enumeration_id,
    }))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResetPassQuery {
    expected_asset_ref: Option<String>,
    expected_enumeration_id: Option<String>,
}

pub(crate) async fn reset_pass(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Query(review): Query<ResetPassQuery>,
    headers: HeaderMap,
) -> Result<Json<ResetPassResponse>, ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("reset_document_pass", rid.clone(), "api").source(&name);
    crate::rest::checked(&state, &caller, caller.require_mgmt(), rec.clone()).await?;
    let result = reset_pass_inner(&state, &caller, &name, rid, review).await;
    crate::rest::journal_on_error(&state, &caller, rec, result).await
}

async fn reset_pass_inner(
    state: &Arc<AppState>,
    caller: &crate::state::Caller,
    name: &str,
    request_id: Option<String>,
    review: ResetPassQuery,
) -> Result<Json<ResetPassResponse>, ApiError> {
    let asset = load_asset(state, &caller.tenant, name).await?;
    let key = DocumentSourceKey {
        tenant: caller.tenant.clone(),
        asset_ref: asset.metadata.asset_ref(),
    };
    let reset = match (review.expected_asset_ref, review.expected_enumeration_id) {
        (None, None) => state.store.reset_document_pass(&key).await?,
        (Some(reference), Some(id)) if reference == key.asset_ref => {
            if !state.store.reset_reviewed_pass(&key, Some(&id)).await? {
                return Err(crate::rest::stale_review().into());
            }
            true
        }
        _ => return Err(crate::rest::stale_review().into()),
    };
    if reset || caller.decision_id.is_some() {
        state
            .store
            .journal(
                &caller.tenant,
                caller.stamp(
                    JournalRecord::new("reset_document_pass", "ok")
                        .source(&key.asset_ref)
                        .request(request_id)
                        .via("api"),
                ),
            )
            .await?;
    }
    Ok(Json(ResetPassResponse {
        asset_ref: key.asset_ref,
        reset,
        principal: Some(crate::rest::principal(caller, "api")),
    }))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ItemStatusQuery {
    item_id: String,
}

pub(crate) async fn item_status(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Query(query): Query<ItemStatusQuery>,
    headers: HeaderMap,
) -> Result<Json<DocumentSourceItemStatus>, ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("read_document_status", rid, "api").source(&name);
    crate::rest::checked(&state, &caller, caller.require_mgmt(), rec).await?;
    let asset = load_asset(&state, &caller.tenant, &name).await?;
    let key = DocumentSourceKey {
        tenant: caller.tenant,
        asset_ref: asset.metadata.asset_ref(),
    };
    let item = state
        .store
        .document_source_item_status(&key, &asset.spec.scope.id, &query.item_id)
        .await?
        .ok_or_else(|| Problem::new("not-found", 404, "not found", "document upload not found"))?;
    Ok(Json(item))
}

#[derive(serde::Deserialize)]
pub(crate) struct SkipQuery {
    after: Option<String>,
    limit: Option<u16>,
}

/// List observed skip diagnostics for the current source version.
pub(crate) async fn list_skips(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Query(query): Query<SkipQuery>,
    headers: HeaderMap,
) -> Result<Json<DocumentSkipPage>, ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("read_document_skips", rid, "api").source(&name);
    crate::rest::checked(&state, &caller, caller.require_mgmt(), rec).await?;
    let asset = load_asset(&state, &caller.tenant, &name).await?;
    let key = DocumentSourceKey {
        tenant: caller.tenant,
        asset_ref: asset.metadata.asset_ref(),
    };
    let limit = query.limit.unwrap_or(100).clamp(1, 100) as usize;
    let mut items = state
        .store
        .list_document_skips(
            &key,
            query.after.as_deref().unwrap_or_default(),
            (limit + 1) as i64,
        )
        .await?;
    let next = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|item| item.item_id.clone())
    } else {
        None
    };
    Ok(Json(DocumentSkipPage { items, next }))
}

pub(crate) async fn run_job(state: &AppState, job: &ClaimedJob) -> Result<(), Refusal> {
    let asset = load_asset(state, &job.tenant_id, &job.target)
        .await
        .map_err(|_| Refusal::source_unavailable("could not read the document source asset"))?;
    let current = load_asset(state, &job.tenant_id, &asset.metadata.name)
        .await
        .map_err(|_| {
            Refusal::source_unavailable("could not read the current document source asset")
        })?;
    if current.metadata != asset.metadata {
        return Err(Refusal::source_stale(
            "the queued document source asset was superseded",
        ));
    }
    let source = state
        .document_connectors
        .factory(asset.spec.connector)?
        .open_for_tenant(&asset, &job.tenant_id, &state.store)
        .await
        .map_err(DocError::to_refusal)?;
    let mut clients = BTreeMap::<String, Box<dyn ServerClient>>::new();
    if !asset.spec.server_targets.is_empty() {
        let url = state
            .config
            .server_url
            .as_deref()
            .ok_or_else(|| Refusal::source_unavailable("the Server URL is unset"))?;
        for (class, target) in &asset.spec.server_targets {
            let token = crate::config::resolve_secret(&target.credential_ref).map_err(|_| {
                Refusal::policy_denied("the Server ingest credential could not be resolved")
            })?;
            let client = HttpServerClient::new_http1(
                url,
                &token,
                Duration::from_secs(30),
                &state.config.transport.outbound,
            )
            .map_err(|_| Refusal::source_unavailable("could not build the Server ingest client"))?
            .with_uid(&target.principal);
            clients.insert(class.clone(), Box::new(client));
        }
    }
    let key = DocumentSourceKey {
        tenant: job.tenant_id.clone(),
        asset_ref: asset.metadata.asset_ref(),
    };
    let outcome = run_document_sync(
        &state.store,
        &key,
        source.as_ref(),
        &asset.spec,
        &clients,
        &state.draining,
    )
    .await?;
    if outcome.cancelled || outcome.pages == 0 {
        state.metrics.document_pass(None, None);
    } else {
        state
            .metrics
            .document_pass(Some(outcome.meter.bytes), outcome.lag_seconds);
    }
    let status = if outcome.cancelled { "cancelled" } else { "ok" };
    let mut record = JournalRecord::new("document_sync", status)
        .source(&key.asset_ref)
        .via("scheduler")
        .rows(outcome.meter.items as usize)
        .bytes(outcome.meter.bytes as usize);
    record.payload = Some(serde_json::to_value(&outcome).expect("meter serializes"));
    state
        .store
        .journal(&job.tenant_id, record)
        .await
        .map_err(|_| Refusal::source_unavailable("could not record document sync outcome"))?;
    // Preserve the queue's established terminal state vocabulary. The
    // document_sync journal outcome records when shutdown stopped a run.
    Ok(())
}

#[derive(serde::Deserialize)]
pub(crate) struct DenialQuery {
    after: Option<String>,
    limit: Option<u16>,
}

pub(crate) async fn list_denials(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DenialQuery>,
    headers: HeaderMap,
) -> Result<Json<PendingDocumentDenials>, ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("read_document_denials", rid, "api");
    crate::rest::checked(&state, &caller, caller.require_mgmt(), rec).await?;
    let limit = query.limit.unwrap_or(100).clamp(1, 100) as usize;
    let mut events = state
        .store
        .list_document_denials(
            &caller.tenant,
            query.after.as_deref().unwrap_or_default(),
            (limit + 1) as i64,
        )
        .await?;
    let next = if events.len() > limit {
        events.truncate(limit);
        events.last().map(|event| event.id.clone())
    } else {
        None
    };
    Ok(Json(PendingDocumentDenials { events, next }))
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct AcknowledgeResponse {
    pub(crate) acknowledged: bool,
    pub(crate) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = munarium_matrix_types::dto::WhoAmIResponse, required = false)]
    pub(crate) principal: Option<munarium_matrix_types::dto::WhoAmIResponse>,
}

pub(crate) async fn acknowledge_denial(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<AcknowledgeResponse>, ApiError> {
    let caller = auth(&state, &headers).await?;
    let rid = crate::rest::request_id(&headers);
    let rec = crate::rest::op_record("ack_document_denial", rid.clone(), "api").untyped_ref(&id);
    crate::rest::checked(&state, &caller, caller.require_mgmt(), rec.clone()).await?;
    let result = acknowledge_inner(&state, &caller, id, rid).await;
    crate::rest::journal_on_error(&state, &caller, rec, result).await
}

async fn acknowledge_inner(
    state: &Arc<AppState>,
    caller: &crate::state::Caller,
    id: String,
    request_id: Option<String>,
) -> Result<Json<AcknowledgeResponse>, ApiError> {
    if !id
        .strip_prefix("ddn-")
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
    {
        return Err(
            Problem::new("not-found", 404, "not found", "document denial not found").into(),
        );
    }
    state
        .store
        .acknowledge_document_denial(&caller.tenant, &id)
        .await?;
    state
        .store
        .journal(
            &caller.tenant,
            caller.stamp(
                JournalRecord::new("ack_document_denial", "ok")
                    .untyped_ref(&id)
                    .request(request_id)
                    .via("api"),
            ),
        )
        .await?;
    Ok(Json(AcknowledgeResponse {
        id,
        acknowledged: true,
        principal: Some(crate::rest::principal(caller, "api")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_register_dropbox() {
        assert!(DocumentConnectorRegistry::builtins()
            .factory(DocumentConnector::Dropbox)
            .is_ok());
    }

    #[test]
    fn builtins_register_folder() {
        assert!(DocumentConnectorRegistry::builtins()
            .factory(DocumentConnector::Folder)
            .is_ok());
    }

    #[test]
    fn a_stock_build_refuses_every_unregistered_connector_by_name() {
        let registry = DocumentConnectorRegistry::default();
        for kind in [
            DocumentConnector::Sharepoint,
            DocumentConnector::Onedrive,
            DocumentConnector::Gdrive,
            DocumentConnector::Box,
            DocumentConnector::Dropbox,
            DocumentConnector::Confluence,
            DocumentConnector::Azblob,
            DocumentConnector::S3,
            DocumentConnector::Gcs,
            DocumentConnector::Folder,
        ] {
            let refusal = registry
                .factory(kind)
                .err()
                .expect("test needs an unregistered connector");
            assert_eq!(refusal.code, "adapter_not_available");
            assert!(refusal.message.contains(kind.as_str()));
        }
    }
    #[test]
    fn builtins_register_all_three_object_stores() {
        let registry = DocumentConnectorRegistry::builtins();
        for kind in [
            DocumentConnector::Azblob,
            DocumentConnector::S3,
            DocumentConnector::Gcs,
        ] {
            assert!(registry.factory(kind).is_ok(), "{}", kind.as_str());
        }
    }
}
