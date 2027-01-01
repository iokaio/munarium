// SPDX-License-Identifier: Apache-2.0
//! Provider gateway wiring: per-tenant registry + REST routes + gRPC
//! ProviderService. Every model call is budget-checked and recorded as an
//! invocation-provenance event when the caller names a version (request
//! hash, provider, model, token counts, latency — never keys, never bodies).

use crate::error::{to_status, ApiError};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use munarium_api_types as dto;
use munarium_core::byte_lru::ByteLru;
use munarium_core::provider::{CompletionRequest, EmbeddingRequest, ModelProvider};
use munarium_core::{KernelError, Result};
use munarium_proto::mmp::v1 as pb;
use munarium_providers::{
    build_provider, builtin_tier_model, default_config_doc, default_env_var, parse_provider_config,
    resolve_complete_model, resolve_config_credential, ModelTier, ProviderConfigDoc, RateBudget,
    DEFAULT_PROVIDER_PRIORITY,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use tonic::{Request, Response, Status};

#[cfg(test)]
#[path = "providers_usage_tests.rs"]
pub(crate) mod usage_tests;

#[cfg(test)]
#[path = "providers_diagnostics_tests.rs"]
mod diagnostics_tests;

/// The outbound rule at configuration time (1.6.0, S-22): REST and gRPC apply
/// the same check, so neither plane stores a plain `http://` inference
/// endpoint under `MUNARIUM_OUTBOUND_TLS=required`.
#[cfg(test)]
mod outbound_tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use munarium_proto::mmp::v1::provider_service_server::ProviderService;
    use munarium_providers::outbound::OutboundPolicy;
    use tower::ServiceExt;

    fn yaml(name: &str, endpoint: &str) -> String {
        format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {name}}}\nspec:\n  provider: openai-compatible\n  endpoint: {endpoint}\n  models:\n    embed: [e]\n  inference: {{embedDimensions: 4}}\n  budgets: {{dailyTotalTokens: 1000}}\n"
        )
    }

    async fn state(outbound: OutboundPolicy) -> Arc<AppState> {
        let mut config = usage_tests::test_config(
            None,
            crate::config::AuthMode::Static(vec![(
                "writer".into(),
                "tenant".into(),
                crate::config::StaticRole::Rw,
            )]),
            false,
        );
        config.outbound = outbound;
        AppState::new(config).await.unwrap()
    }

    async fn apply_rest(state: &Arc<AppState>, body: String) -> (u16, String) {
        let response = crate::rest::router(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/v1/providers")
                    .header("authorization", "Bearer writer")
                    .header("content-type", "text/yaml")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn apply_grpc(
        state: &Arc<AppState>,
        body: String,
    ) -> std::result::Result<String, Status> {
        let mut request = Request::new(pb::ApplyProviderConfigRequest { yaml: body });
        request
            .metadata_mut()
            .insert("authorization", "Bearer writer".parse().unwrap());
        ProviderSvc {
            state: state.clone(),
        }
        .apply_provider_config(request)
        .await
        .map(|r| r.into_inner().config_name)
    }

    async fn stored(state: &Arc<AppState>, name: &str) -> bool {
        state
            .providers
            .entries
            .read()
            .await
            .contains_key(&("tenant".to_string(), name.to_string()))
    }

    #[tokio::test]
    async fn a_plain_http_inference_endpoint_is_refused_on_both_planes_when_tls_is_required() {
        let state = state(OutboundPolicy::required()).await;
        let (status, body) =
            apply_rest(&state, yaml("lens-rest", "http://lens.test:8080/v1")).await;
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("https://"), "{body}");
        assert!(!stored(&state, "lens-rest").await, "nothing stored");

        let error = apply_grpc(&state, yaml("lens-grpc", "http://lens.test:8080/v1"))
            .await
            .unwrap_err();
        assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
        assert!(error.message().contains("https://"), "{error}");
        assert!(!stored(&state, "lens-grpc").await, "nothing stored");

        // The same configuration over https:// is accepted on both planes.
        let (status, body) = apply_rest(&state, yaml("lens-rest", "https://lens.test/v1")).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            apply_grpc(&state, yaml("lens-grpc", "https://lens.test/v1"))
                .await
                .unwrap(),
            "lens-grpc"
        );
    }

    #[tokio::test]
    async fn optional_accepts_a_plain_http_inference_endpoint_on_both_planes() {
        let state = state(OutboundPolicy::plaintext_allowed()).await;
        let (status, body) =
            apply_rest(&state, yaml("lens-rest", "http://lens.test:8080/v1")).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            apply_grpc(&state, yaml("lens-grpc", "http://lens.test:8080/v1"))
                .await
                .unwrap(),
            "lens-grpc"
        );
    }
}

/// The registry works without a Server.
#[cfg(test)]
mod registry_tests {
    use super::*;

    #[tokio::test]
    async fn a_change_reaches_another_replica_within_the_refresh_time() {
        let Some((_db, config)) = crate::datastore_jobs::drain_tests::isolated_postgres().await
        else {
            return;
        };
        let pool = sqlx::PgPool::connect(config.database_url.as_deref().unwrap())
            .await
            .unwrap();
        drop(AppState::new(config).await.unwrap());
        let [here, there] = [1, 1].map(|refresh_secs| {
            ProviderRegistry::new(RegistrySettings {
                pool: Some(pool.clone()),
                refresh_secs,
                outbound: munarium_providers::outbound::OutboundPolicy::required(),
                cache_bytes: 0,
            })
        });
        let yaml = |rpm| {
            format!(
                "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: p}}\nspec:\n  provider: ollama\n  endpoint: http://127.0.0.1:1\n  models: {{fast: fixture}}\n  budgets: {{rpm: {rpm}}}\n"
            )
        };
        let permitted = |entry: &ProviderEntry| {
            (0..20)
                .take_while(|_| entry.budget.check(1).is_ok())
                .count()
        };
        here.apply("t", &yaml(4)).await.unwrap();
        let first = there.get("t", "p").await.unwrap();
        assert_eq!(permitted(&first), 4);

        let refresh = std::time::Duration::from_millis(1100);
        tokio::time::sleep(refresh).await;
        let same = there.get("t", "p").await.unwrap();
        assert!(
            Arc::ptr_eq(&first, &same),
            "unchanged text keeps its window"
        );

        here.apply("t", &yaml(8)).await.unwrap();
        tokio::time::sleep(refresh).await;
        let changed = there.get("t", "p").await.unwrap();
        assert_eq!(permitted(&changed), 8);
    }
}

/// Reserved config name engaging the default-provider rule.
pub const DEFAULT_SELECTOR: &str = "default";

pub struct ProviderEntry {
    pub doc: ProviderConfigDoc,
    pub provider: Box<dyn ModelProvider>,
    /// The rpm and tpm window on the memory store. PostgreSQL has its own.
    budget: RateBudget,
}

impl ProviderEntry {
    /// Counts a call against the rpm and tpm limits. On PostgreSQL all
    /// replicas count together, however many there are.
    async fn admit(
        &self,
        pool: Option<&sqlx::PgPool>,
        tenant: &str,
        estimated_tokens: u64,
    ) -> Result<()> {
        let limits = &self.doc.spec.budgets;
        let Some(pool) = pool else {
            return self.budget.check(estimated_tokens);
        };
        if limits.rpm.is_none() && limits.tpm.is_none() {
            return Ok(());
        }
        let mut db = crate::waits::DATABASE
            .checkout(pool)
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
        munarium_store_pg::provider_rate::admit(
            &mut db,
            tenant,
            &self.doc.metadata.name,
            limits.rpm.map(|n| n.max(1)),
            limits.tpm.map(|n| n.max(1)),
            estimated_tokens,
        )
        .await
    }
}

/// What a model call needs: the configurations, the limits it is checked
/// against, the record of its cost and the metrics.
pub struct ProviderCalls {
    /// Absent with the memory store, which counts calls in this process.
    pub(crate) pool: Option<sqlx::PgPool>,
    pub(crate) providers: Arc<ProviderRegistry>,
    pub(crate) max_tokens: Arc<crate::max_tokens_api::MaxTokensRegistry>,
    pub(crate) daily_spend: crate::daily_spend::DailySpend,
    pub(crate) metrics: Arc<crate::metrics::Metrics>,
    pub(crate) fleet: Arc<crate::replica_fleet::FleetIdentity>,
    /// Limits the calls that an MCP tool makes.
    pub(crate) mcp_policy: crate::mcp_generation::GenerationPolicy,
}

/// What the registry needs from the configuration of the process.
pub struct RegistrySettings {
    /// None on the memory store, where a configuration lives in this process.
    pub pool: Option<sqlx::PgPool>,
    /// `MUNARIUM_REGISTRY_TTL_SECS`. 0 reads each tenant once.
    pub refresh_secs: u64,
    /// The rule for endpoints, applied when a configuration is stored.
    pub outbound: munarium_providers::outbound::OutboundPolicy,
    /// The bytes kept are `embedding.cache_bytes`.
    pub cache_bytes: usize,
}

pub struct ProviderRegistry {
    pool: Option<sqlx::PgPool>,
    refresh_secs: u64,
    outbound: munarium_providers::outbound::OutboundPolicy,
    entries: RwLock<HashMap<(String, String), Arc<ProviderEntry>>>,
    /// tenant -> last table load. Entries older than MUNARIUM_REGISTRY_TTL_SECS
    /// are re-read so a config applied on ANOTHER instance converges here
    /// within the TTL (the N-replica staleness fix, 2026-08-17).
    loaded: Mutex<HashMap<String, std::time::Instant>>,
    /// (tenant, name) -> hash of the yaml the current entry was built from.
    /// A TTL reload rebuilds only changed entries.
    yaml_hashes: Mutex<HashMap<(String, String), String>>,
    /// Synthesized env-backed default configs, keyed by provider family.
    defaults: RwLock<HashMap<String, Arc<ProviderEntry>>>,
    /// Embedding cache by request hash — re-index runs are cheap when only
    /// the chunker changed. In-memory demo posture (table-backed documented);
    /// per-process on purpose: it is a pure cache, so N replicas just mean N
    /// cold caches.
    embed_cache: std::sync::Mutex<EmbeddingCache>,
}

type EmbeddingCache = ByteLru<(String, String), Arc<munarium_core::provider::EmbeddingResponse>>;

impl ProviderRegistry {
    pub fn new(settings: RegistrySettings) -> Self {
        Self {
            pool: settings.pool,
            refresh_secs: settings.refresh_secs,
            outbound: settings.outbound,
            entries: Default::default(),
            loaded: Default::default(),
            yaml_hashes: Default::default(),
            defaults: Default::default(),
            embed_cache: std::sync::Mutex::new(ByteLru::new(settings.cache_bytes)),
        }
    }

    pub async fn apply(&self, tenant: &str, yaml: &str) -> Result<String> {
        let doc = parse_provider_config(yaml).map_err(KernelError::InvalidInput)?;
        doc.spec
            .budgets
            .check_tier_ceilings()
            .map_err(KernelError::InvalidInput)?;
        // The outbound rule (1.6.0, S-22): a plain http:// openai-compatible
        // endpoint is refused under MUNARIUM_OUTBOUND_TLS=required.
        munarium_providers::openai_compatible::check_endpoint_policy(&doc.spec, &self.outbound)
            .map_err(KernelError::InvalidInput)?;
        if doc.metadata.name == DEFAULT_SELECTOR {
            return Err(KernelError::InvalidInput(
                "config name 'default' is reserved for the default-provider rule".into(),
            ));
        }
        let name = doc.metadata.name.clone();
        let entry = Arc::new(ProviderEntry {
            budget: RateBudget::new(&doc.spec.budgets),
            provider: build_provider(&doc)?,
            doc,
        });
        self.entries
            .write()
            .await
            .insert((tenant.to_string(), name.clone()), entry);
        // Record the applied yaml's hash so the next TTL reload sees this
        // entry as current instead of rebuilding it.
        self.yaml_hashes.lock().await.insert(
            (tenant.to_string(), name.clone()),
            crate::state::request_hash(yaml.as_bytes()),
        );
        if let Some(pool) = &self.pool {
            sqlx::query(
                "INSERT INTO provider_configs (tenant_id, name, yaml) VALUES ($1, $2, $3)
                 ON CONFLICT (tenant_id, name) DO UPDATE SET yaml = EXCLUDED.yaml,
                     text_changed_at = CASE WHEN provider_configs.yaml = EXCLUDED.yaml
                                            THEN provider_configs.text_changed_at
                                            ELSE now() END",
            )
            .bind(tenant)
            .bind(&name)
            .bind(yaml)
            .execute(pool)
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
        }
        Ok(name)
    }

    pub async fn get(&self, tenant: &str, name: &str) -> Result<Arc<ProviderEntry>> {
        self.ensure_loaded(tenant).await?;
        self.entries
            .read()
            .await
            .get(&(tenant.to_string(), name.to_string()))
            .cloned()
            .ok_or_else(|| KernelError::NotFound {
                kind: "provider-config",
                id: name.to_string(),
            })
    }

    /// Resolve a provider entry. The reserved name `default` (optionally with
    /// a provider-family override) engages the default rule: anthropic first,
    /// openai second, openrouter third — the first family with a usable
    /// credential wins. Within a family, tenant-applied configs take
    /// precedence over the synthesized env-backed default.
    pub async fn resolve(
        &self,
        tenant: &str,
        name: &str,
        provider_hint: Option<&str>,
    ) -> Result<Arc<ProviderEntry>> {
        if name != DEFAULT_SELECTOR {
            if provider_hint.is_some() {
                return Err(KernelError::InvalidInput(
                    "the provider field requires the reserved 'default' config name".into(),
                ));
            }
            return self.get(tenant, name).await;
        }
        if let Some(family) = provider_hint {
            return self
                .family_entry(tenant, family)
                .await?
                .ok_or_else(|| {
                    if family == "ollama" {
                        return KernelError::Provider("no usable applied Ollama config for this tenant".into());
                    }
                    KernelError::Provider(format!(
                        "no usable credential for provider '{family}' (no applied config; env var '{}' not set)",
                        default_env_var(family).unwrap_or("?")
                    ))
                });
        }
        for family in DEFAULT_PROVIDER_PRIORITY {
            if let Some(entry) = self.family_entry(tenant, family).await? {
                return Ok(entry);
            }
        }
        Err(KernelError::Provider(
            "no default provider credential configured (checked MUNARIUM_SECRET_ANTHROPIC, \
             MUNARIUM_SECRET_OPENAI, MUNARIUM_SECRET_OPENROUTER and applied configs)"
                .into(),
        ))
    }

    /// The best usable entry for one provider family, or None when no
    /// credential resolves. Deterministic: applied configs sorted by name,
    /// then the env-backed default.
    async fn family_entry(&self, tenant: &str, family: &str) -> Result<Option<Arc<ProviderEntry>>> {
        if family != "ollama" && default_env_var(family).is_none() {
            return Err(KernelError::InvalidInput(format!(
                "unsupported provider '{family}' (anthropic|openai|openrouter|ollama)"
            )));
        }
        self.ensure_loaded(tenant).await?;
        let mut candidates: Vec<Arc<ProviderEntry>> = self
            .entries
            .read()
            .await
            .iter()
            .filter(|((t, _), e)| t == tenant && e.doc.spec.provider == family)
            .map(|(_, e)| e.clone())
            .collect();
        candidates.sort_by(|a, b| a.doc.metadata.name.cmp(&b.doc.metadata.name));
        for c in candidates {
            if resolve_config_credential(&c.doc.spec).is_ok() {
                return Ok(Some(c));
            }
        }
        if let Some(entry) = self.default_entry(family).await {
            if resolve_config_credential(&entry.doc.spec).is_ok() {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    async fn default_entry(&self, family: &str) -> Option<Arc<ProviderEntry>> {
        if let Some(e) = self.defaults.read().await.get(family) {
            return Some(e.clone());
        }
        let doc = default_config_doc(family)?;
        let entry = Arc::new(ProviderEntry {
            budget: RateBudget::new(&doc.spec.budgets),
            provider: build_provider(&doc).ok()?,
            doc,
        });
        self.defaults
            .write()
            .await
            .insert(family.to_string(), entry.clone());
        Some(entry)
    }

    async fn ensure_loaded(&self, tenant: &str) -> Result<()> {
        let ttl = self.refresh_secs;
        {
            let loaded = self.loaded.lock().await;
            if let Some(at) = loaded.get(tenant) {
                if ttl == 0 || at.elapsed().as_secs() < ttl {
                    return Ok(());
                }
            }
        }
        if let Some(pool) = &self.pool {
            let rows: Vec<(String,)> =
                sqlx::query_as("SELECT yaml FROM provider_configs WHERE tenant_id = $1")
                    .bind(tenant)
                    .fetch_all(pool)
                    .await
                    .map_err(|e| KernelError::Storage(e.to_string()))?;
            for (yaml,) in rows {
                let hash = crate::state::request_hash(yaml.as_bytes());
                let parsed = parse_provider_config(&yaml);
                if let Err(e) = &parsed {
                    tracing::warn!(tenant, "stored provider config is not loaded: {e}");
                }
                if let Ok(doc) = parsed {
                    let key = (tenant.to_string(), doc.metadata.name.clone());
                    if self.yaml_hashes.lock().await.get(&key) == Some(&hash) {
                        continue; // unchanged, keep the entry
                    }
                    if let Err(e) = doc.spec.budgets.check_tier_ceilings() {
                        tracing::warn!(
                            tenant,
                            config = %doc.metadata.name,
                            "stored provider config: {e}. It acts as the largest ceiling"
                        );
                    }
                    let entry = Arc::new(ProviderEntry {
                        budget: RateBudget::new(&doc.spec.budgets),
                        provider: build_provider(&doc)?,
                        doc,
                    });
                    self.entries.write().await.insert(key.clone(), entry);
                    self.yaml_hashes.lock().await.insert(key, hash);
                }
            }
        }
        self.loaded
            .lock()
            .await
            .insert(tenant.to_string(), std::time::Instant::now());
        Ok(())
    }

    /// All applied configs for a tenant, name-sorted. Free — no provider
    /// calls; used by the read-only introspection plane.
    pub async fn list(&self, tenant: &str) -> Result<Vec<Arc<ProviderEntry>>> {
        self.ensure_loaded(tenant).await?;
        let mut entries: Vec<Arc<ProviderEntry>> = self
            .entries
            .read()
            .await
            .iter()
            .filter(|((t, _), _)| t == tenant)
            .map(|(_, e)| e.clone())
            .collect();
        entries.sort_by(|a, b| a.doc.metadata.name.cmp(&b.doc.metadata.name));
        Ok(entries)
    }

    // One map operation at a time, so a recovered lock is never half updated.
    fn embeddings(&self) -> std::sync::MutexGuard<'_, EmbeddingCache> {
        self.embed_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Embedding responses kept now, and the bytes charged for them.
    pub(crate) fn cached_embeddings(&self) -> (usize, usize) {
        let cache = self.embeddings();
        (cache.len(), cache.bytes())
    }

    pub fn cached_embedding(
        &self,
        tenant: &str,
        hash: &str,
    ) -> Option<munarium_core::provider::EmbeddingResponse> {
        let key = (tenant.to_string(), hash.to_string());
        let found = self.embeddings().get(&key).cloned();
        found.map(|response| (*response).clone())
    }

    pub fn cache_embedding(
        &self,
        tenant: &str,
        hash: &str,
        resp: &munarium_core::provider::EmbeddingResponse,
    ) {
        let key = (tenant.to_string(), hash.to_string());
        let size = tenant.len()
            + hash.len()
            + resp.request_hash.len()
            + resp
                .vectors
                .iter()
                .map(|v| std::mem::size_of_val(v) + std::mem::size_of_val(v.as_slice()))
                .sum::<usize>();
        let response = Arc::new(resp.clone());
        self.embeddings().insert(key, response, size);
    }
}

/// Records the invocation-provenance event when a version is named.
async fn record_invocation(
    store: &dyn munarium_core::storage::StorageBackend,
    version_id: &str,
    provider: &str,
    model: &str,
    request_hash: &str,
    input_tokens: u64,
    output_tokens: u64,
    latency_ms: u128,
    cache_hit: bool,
) -> Result<Option<String>> {
    let mut claim = munarium_core::storage::NewClaim::fact(
        "invocation",
        &request_hash[..16.min(request_hash.len())],
        &format!("{provider}/{model}"),
    );
    claim.evidence = Some(serde_json::json!({
        "request_hash": request_hash,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "latency_ms": latency_ms as u64,
        "cache_hit": cache_hit,
    }));
    Ok(Some(store.append_claim(version_id, claim, None).await?.id))
}

// ---------------------------------------------------------------------------
// operations shared by both planes
// ---------------------------------------------------------------------------

/// Complete + (when a version is named) record invocation provenance. The one
/// implementation behind REST `/v1/providers/{name}/complete` and gRPC
/// `ProviderService/Complete` — provenance can never exist on one plane only.
pub async fn op_complete(
    calls: &ProviderCalls,
    tenant: &str,
    store: &dyn munarium_core::storage::StorageBackend,
    name: &str,
    req: dto::CompleteRequest,
) -> Result<dto::CompleteResponse> {
    complete_with_schema(calls, tenant, store, name, req, None).await
}

pub(crate) async fn op_complete_structured(
    calls: &ProviderCalls,
    tenant: &str,
    store: &dyn munarium_core::storage::StorageBackend,
    name: &str,
    req: dto::CompleteRequest,
    schema: serde_json::Value,
) -> Result<dto::CompleteResponse> {
    complete_with_schema(calls, tenant, store, name, req, Some(schema)).await
}

async fn complete_with_schema(
    calls: &ProviderCalls,
    tenant: &str,
    store: &dyn munarium_core::storage::StorageBackend,
    name: &str,
    req: dto::CompleteRequest,
    schema: Option<serde_json::Value>,
) -> Result<dto::CompleteResponse> {
    complete_guarded(calls, tenant, store, name, req, schema, false).await
}

async fn complete_guarded(
    calls: &ProviderCalls,
    tenant: &str,
    store: &dyn munarium_core::storage::StorageBackend,
    name: &str,
    req: dto::CompleteRequest,
    schema: Option<serde_json::Value>,
    require_daily_total: bool,
) -> Result<dto::CompleteResponse> {
    let tier = req
        .tier
        .as_deref()
        .map(ModelTier::parse)
        .transpose()
        .map_err(KernelError::InvalidInput)?;
    let entry = calls
        .providers
        .resolve(tenant, name, req.provider.as_deref())
        .await?;
    crate::inference::refuse_ungoverned(&entry.doc)?;
    // Bind managed-probe policy to the exact resolved entry that will dispatch,
    // even if a configuration was replaced after the diagnostics inventory read.
    if require_daily_total && entry.doc.spec.budgets.daily_total_tokens.is_none() {
        return Err(KernelError::InvalidInput(
            "managed probes require dailyTotalTokens".into(),
        ));
    }
    // Resolve the lineage BEFORE spending a provider call: a bad version_id
    // must not bill the caller and then throw the completion away.
    if let Some(version_id) = req.version_id.as_deref() {
        store.head(version_id).await?;
    }
    let prompt = req.prompt.unwrap_or_default();
    // The request's own ceiling, else the tenant's `complete_default`
    // (`/v1/max-tokens`; built-in 1,024 since 2026-09-02, 512 before).
    let max_tokens = match req.max_tokens {
        Some(t) => t,
        None => calls.max_tokens.effective(tenant).await?.complete_default,
    };
    let model = resolve_complete_model(&entry.doc.spec, req.model, tier)?;
    if schema.is_some() {
        entry.doc.spec.structured_output.require_native(&model)?;
    }
    let mut input = CompletionRequest {
        model: model.clone(),
        system: req.system,
        prompt,
        max_tokens: crate::limit_notice::adjust(
            munarium_limits::Limit::CompleteRequestTokens,
            max_tokens.into(),
        ) as u32,
        temperature: req.temperature,
        tools: None,
    };
    if entry.doc.spec.provider == "anthropic" {
        entry
            .doc
            .spec
            .anthropic
            .clone()
            .unwrap_or_default()
            .prepare(&mut input)?;
    }
    // Recheck the effective route and every retry before rate or spend reservations.
    crate::model_context::Window::for_model(&entry.doc.spec, &input.model, input.max_tokens)
        .check(
            input.system.as_deref().unwrap_or_default(),
            &input.prompt,
            schema.as_ref(),
        )?;
    let estimate =
        munarium_core::provider::CompletionEstimate::for_request(&input, schema.as_ref())?;
    let estimated_units = estimate.total()?;
    entry
        .admit(calls.pool.as_ref(), tenant, estimated_units)
        .await?;
    // ClearView A8/A9: under an MCP tool dispatch, every physical attempt of
    // this completion is reserved against the MCP allowances by the attempt
    // observer, sized by this bound. Native traffic computes nothing here.
    // An error here comes before the reservation, which would stay held.
    let mcp_bound = match crate::mcp_generation::current() {
        Some(_) => Some(crate::mcp_generation::bound_for(
            &calls.mcp_policy,
            &input,
            schema.as_ref(),
        )?),
        None => None,
    };
    // Daily token cap (spending caps, 2026-09-01): reserve BEFORE the
    // provider call at the same estimate the rpm/tpm bucket consumes, settle
    // to the provider's actual counts after (`crate::daily_spend`). The
    // reserve runs after the rpm/tpm check so a rate-limit refusal never
    // burns cap.
    let reserved = calls
        .daily_spend
        .reserve(tenant, &entry.doc, tier, estimate)
        .await?;
    let started = std::time::Instant::now();
    let (result, admitted) = crate::money_api::capture(
        calls,
        tenant,
        &entry,
        &model,
        estimated_units,
        mcp_bound,
        async {
            match schema {
                Some(schema) => {
                    entry
                        .provider
                        .complete_structured_detailed(input, schema)
                        .await
                }
                None => entry.provider.complete_detailed(input).await,
            }
        },
    )
    .await;
    if admitted {
        reserved.settle(&result).await;
    } else {
        reserved.release().await;
    }
    let family = entry.doc.spec.provider.as_str();
    calls.metrics.inc(
        "munarium_provider_calls_total",
        crate::metrics::labels(&[
            ("provider", family),
            ("model", &model),
            ("kind", "complete"),
            ("outcome", if result.is_ok() { "ok" } else { "error" }),
        ]),
    );
    calls.metrics.observe(
        "munarium_provider_call_duration_seconds",
        crate::metrics::labels(&[("provider", family), ("kind", "complete")]),
        started.elapsed().as_secs_f64(),
    );
    let out = result?.response;
    calls.metrics.inc_by(
        "munarium_provider_tokens_total",
        crate::metrics::labels(&[
            ("provider", family),
            ("model", &model),
            ("direction", "input"),
        ]),
        out.input_tokens,
    );
    calls.metrics.inc_by(
        "munarium_provider_tokens_total",
        crate::metrics::labels(&[
            ("provider", family),
            ("model", &model),
            ("direction", "output"),
        ]),
        out.output_tokens,
    );
    let mut invocation_event_id = None;
    if let Some(version_id) = req.version_id.as_deref() {
        invocation_event_id = record_invocation(
            store,
            version_id,
            &entry.doc.spec.provider,
            &model,
            &out.request_hash,
            out.input_tokens,
            out.output_tokens,
            started.elapsed().as_millis(),
            false,
        )
        .await?;
    }
    Ok(dto::CompleteResponse {
        text: out.text,
        stop_reason: out.stop_reason,
        input_tokens: out.input_tokens,
        output_tokens: out.output_tokens,
        provider: entry.doc.spec.provider.clone(),
        model,
        invocation_event_id,
    })
}

/// Embed (request-hash cached) + optional invocation provenance. Shared by
/// both planes.
pub async fn op_embed(
    calls: &ProviderCalls,
    tenant: &str,
    store: &dyn munarium_core::storage::StorageBackend,
    name: &str,
    req: dto::EmbedRequest,
) -> Result<dto::EmbedResponse> {
    let entry = calls
        .providers
        .resolve(tenant, name, req.provider.as_deref())
        .await?;
    // Before the cache too: an inference endpoint's vectors are never served
    // or produced here.
    crate::inference::refuse_ungoverned(&entry.doc)?;
    if let Some(version_id) = req.version_id.as_deref() {
        store.head(version_id).await?;
    }
    let inputs = req.inputs;
    if inputs.is_empty() {
        return Err(KernelError::InvalidInput("inputs is required".into()));
    }
    let model = req
        .model
        .or_else(|| entry.doc.spec.models.embed.first().cloned())
        .ok_or(KernelError::InvalidInput(
            "no embed model given or configured".into(),
        ))?;
    // Account for the effective serialized embedding request, including model
    // and framing. A nonempty cache miss must never reserve zero by rounding.
    let encoded = serde_json::to_vec(&EmbeddingRequest {
        model: model.clone(),
        inputs: inputs.clone(),
    })
    .map_err(|_| KernelError::InvalidInput("embedding request cannot be encoded".into()))?;
    let est = (encoded.len() as u64).div_ceil(4).saturating_add(32);
    // Preserve the existing rate-window and cache ordering; the new estimate
    // is for physical-attempt spending admission only.
    let rate_est = inputs
        .iter()
        .fold(0u64, |n, i| n.saturating_add((i.len() / 4) as u64));
    entry.admit(calls.pool.as_ref(), tenant, rate_est).await?;

    let pre_hash = munarium_providers::request_hash(&serde_json::json!({
        "embed": entry.doc.spec.endpoint, "provider": entry.doc.spec.provider,
        "model": model, "inputs": inputs,
    }));
    let started = std::time::Instant::now();
    let (out, cache_hit) = match calls.providers.cached_embedding(tenant, &pre_hash) {
        Some(hit) => (hit, true),
        None => {
            let result = crate::money_api::capture(
                calls,
                tenant,
                &entry,
                &model,
                est,
                None,
                entry.provider.embed(EmbeddingRequest {
                    model: model.clone(),
                    inputs,
                }),
            )
            .await
            .0;
            // Cache hits are free and never counted; only real provider
            // calls reach the metrics.
            let family = entry.doc.spec.provider.as_str();
            calls.metrics.inc(
                "munarium_provider_calls_total",
                crate::metrics::labels(&[
                    ("provider", family),
                    ("model", &model),
                    ("kind", "embed"),
                    ("outcome", if result.is_ok() { "ok" } else { "error" }),
                ]),
            );
            calls.metrics.observe(
                "munarium_provider_call_duration_seconds",
                crate::metrics::labels(&[("provider", family), ("kind", "embed")]),
                started.elapsed().as_secs_f64(),
            );
            let fresh = result?;
            calls.providers.cache_embedding(tenant, &pre_hash, &fresh);
            (fresh, false)
        }
    };
    let mut invocation_event_id = None;
    if let Some(version_id) = req.version_id.as_deref() {
        invocation_event_id = record_invocation(
            store,
            version_id,
            &entry.doc.spec.provider,
            &model,
            &pre_hash,
            0,
            0,
            started.elapsed().as_millis(),
            cache_hit,
        )
        .await?;
    }
    Ok(dto::EmbedResponse {
        vectors: out.vectors,
        dimensions: out.dimensions as u64,
        cache_hit,
        provider: entry.doc.spec.provider.clone(),
        model,
        invocation_event_id,
    })
}

/// Live probe of the built-in default models: one small completion per
/// provider family × tier (9 checks). Providers with no configured credential
/// are reported skipped; overall health requires every configured provider's
/// probes to pass and at least one credential present. Uses the server-level
/// env-backed default configs only — never tenant configs, never budgets.
pub async fn op_healthai(probe_max_tokens: u32) -> dto::HealthAiResponse {
    let mut handles = Vec::new();
    for family in DEFAULT_PROVIDER_PRIORITY {
        for tier in ModelTier::ALL {
            let model = builtin_tier_model(family, tier)
                .unwrap_or_default()
                .to_string();
            handles.push(tokio::spawn(async move {
                let mut check = dto::HealthAiCheck {
                    provider: family.to_string(),
                    tier: tier.as_str().to_string(),
                    model: model.clone(),
                    ok: false,
                    skipped: false,
                    latency_ms: None,
                    detail: String::new(),
                };
                // Every priority family has a built-in config and credential
                // variable; one that did not would report a failed check
                // rather than panic its probe task (P15/R32).
                let (Some(doc), Some(_env)) = (default_config_doc(family), default_env_var(family))
                else {
                    check.detail = format!("no built-in configuration for provider '{family}'");
                    return check;
                };
                if resolve_config_credential(&doc.spec).is_err() {
                    check.skipped = true;
                    check.detail = "provider credential unavailable".into();
                    return check;
                }
                let provider = match build_provider(&doc) {
                    Ok(provider) => provider,
                    Err(error) => {
                        check.detail = error.to_string();
                        return check;
                    }
                };
                let started = std::time::Instant::now();
                let result = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    provider.complete(CompletionRequest {
                        model,
                        system: None,
                        prompt: "Reply with the single word OK.".into(),
                        // Generous: reasoning models spend hidden reasoning
                        // tokens from the completion budget before any text.
                        // The caller's `healthai_probe` budget
                        // (`/v1/max-tokens`; built-in 512 since 2026-09-02,
                        // 256 before).
                        max_tokens: probe_max_tokens,
                        temperature: None,
                        tools: None,
                    }),
                )
                .await;
                check.latency_ms = Some(started.elapsed().as_millis() as u64);
                match result {
                    Ok(Ok(resp)) => {
                        if resp.text.trim().is_empty() {
                            check.detail =
                                format!("empty completion (stop_reason '{}')", resp.stop_reason);
                        } else {
                            check.ok = true;
                            check.detail = format!("ok (stop_reason '{}')", resp.stop_reason);
                        }
                    }
                    Ok(Err(e)) => {
                        check.detail = e.to_string().chars().take(300).collect();
                    }
                    Err(_) => {
                        check.detail = "timed out after 30s".into();
                    }
                }
                check
            }));
        }
    }
    let mut checks = Vec::new();
    for h in handles {
        match h.await {
            Ok(c) => checks.push(c),
            Err(e) => checks.push(dto::HealthAiCheck {
                provider: "unknown".into(),
                tier: "unknown".into(),
                model: String::new(),
                ok: false,
                skipped: false,
                latency_ms: None,
                detail: format!("probe task failed: {e}"),
            }),
        }
    }
    let probed: Vec<&dto::HealthAiCheck> = checks.iter().filter(|c| !c.skipped).collect();
    let healthy = !probed.is_empty() && probed.iter().all(|c| c.ok);
    dto::HealthAiResponse { healthy, checks }
}

/// Provider health, shared by both planes.
pub async fn op_provider_health(
    providers: &ProviderRegistry,
    tenant: &str,
    name: &str,
) -> Result<dto::ProviderHealthResponse> {
    let entry = providers.get(tenant, name).await?;
    crate::inference::refuse_ungoverned(&entry.doc)?;
    let health = entry.provider.health().await?;
    Ok(dto::ProviderHealthResponse {
        healthy: health.healthy,
        provider: entry.doc.spec.provider.clone(),
        endpoint_fingerprint: health.endpoint_fingerprint,
        detail: health.detail,
    })
}

/// Paid diagnostics under the opted-in operator policy use the same gateway
/// and caps as tenant work. No synthesized environment default can bypass it.
async fn managed_healthai(
    calls: &ProviderCalls,
    tenant: &str,
    store: &dyn munarium_core::storage::StorageBackend,
    probe: u32,
) -> Result<dto::HealthAiResponse> {
    let mut checks = Vec::new();
    for entry in calls.providers.list(tenant).await? {
        for tier in ModelTier::ALL {
            let Ok(model) = resolve_complete_model(&entry.doc.spec, None, Some(tier)) else {
                continue;
            };
            let mut check = dto::HealthAiCheck {
                provider: entry.doc.spec.provider.clone(),
                tier: tier.as_str().into(),
                model,
                ok: false,
                skipped: false,
                latency_ms: None,
                detail: String::new(),
            };
            let name = &entry.doc.metadata.name;
            if entry.doc.spec.budgets.daily_total_tokens.is_none() {
                check.skipped = true;
                check.detail =
                    format!("config '{name}': dailyTotalTokens is required for a paid probe");
            } else if resolve_config_credential(&entry.doc.spec).is_err() {
                check.skipped = true;
                check.detail = format!("config '{name}': credential unavailable");
            } else {
                let start = std::time::Instant::now();
                let result = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    complete_guarded(
                        calls,
                        tenant,
                        store,
                        name,
                        dto::CompleteRequest {
                            model: None,
                            provider: None,
                            tier: Some(tier.as_str().into()),
                            system: None,
                            prompt: Some("Reply with the single word OK.".into()),
                            max_tokens: Some(probe),
                            temperature: None,
                            version_id: None,
                        },
                        None,
                        true,
                    ),
                )
                .await;
                check.latency_ms = Some(start.elapsed().as_millis() as u64);
                let detail = match result {
                    Ok(Ok(response)) if !response.text.trim().is_empty() => {
                        check.ok = true;
                        check.provider = response.provider;
                        check.model = response.model;
                        "ok"
                    }
                    Ok(Ok(_)) => "empty completion",
                    Ok(Err(KernelError::RateLimited(_))) => {
                        "admission or provider rate limit reached"
                    }
                    Ok(Err(_)) => "provider probe failed",
                    Err(_) => "timed out after 30s",
                };
                check.detail = format!("config '{name}': {detail}");
            }
            checks.push(check);
        }
    }
    let healthy =
        checks.iter().any(|c| !c.skipped) && checks.iter().filter(|c| !c.skipped).all(|c| c.ok);
    Ok(dto::HealthAiResponse { healthy, checks })
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type ApiResult<T> = std::result::Result<T, ApiError>;

async fn rest_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> ApiResult<(
    crate::state::TenantCtx,
    Arc<dyn munarium_core::storage::StorageBackend>,
)> {
    crate::rest::auth(state, headers).await
}

/// Resolve one config's tier models without any provider call.
fn tier_models(
    spec: &munarium_providers::ProviderSpec,
) -> (Option<String>, Option<String>, Option<String>) {
    let fast = resolve_complete_model(spec, None, Some(ModelTier::Fast)).ok();
    let capable = resolve_complete_model(spec, None, Some(ModelTier::Capable)).ok();
    let frontier = resolve_complete_model(spec, None, Some(ModelTier::Frontier)).ok();
    (fast, capable, frontier)
}

/// GET /v1/providers — free introspection: every applied config plus the
/// synthesized env-backed defaults, each with the concrete model its
/// fast/capable tiers resolve to. Zero provider calls, zero tokens; the
/// disclosure counterpart to /healthai's paid probe. credentialRef is never
/// echoed — only whether it currently resolves.
#[utoipa::path(get, path = "/v1/providers",
    responses((status = 200, body = dto::ProviderListResponse)), tag = "providers")]
pub async fn list_providers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::ProviderListResponse>> {
    let (ctx, _store) = rest_auth(&state, &headers).await?;
    Ok(Json(dto::ProviderListResponse {
        providers: op_list_providers(&state.providers, &ctx.tenant_id).await?,
    }))
}

/// Free operator disclosure. Aliases are explicitly configured labels, never
/// credential fingerprints or names inferred from the environment/filesystem.
#[utoipa::path(get, path = "/v1/providers/{name}/diagnostics",
    params(("name" = String, Path, description = "applied provider config name")),
    responses((status = 200, body = dto::ProviderDiagnosticsResponse)), tag = "providers")]
pub async fn provider_diagnostics(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::ProviderDiagnosticsResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let entry = state.providers.get(&ctx.tenant_id, &name).await?;
    Ok(Json(dto::ProviderDiagnosticsResponse {
        config_name: entry.doc.metadata.name.clone(),
        provider: entry.doc.spec.provider.clone(),
        credential_alias: entry.doc.spec.credential_alias.clone(),
        credential_source: match entry.doc.spec.credential_ref {
            Some(munarium_providers::CredentialRef::Env { .. }) => "env",
            Some(munarium_providers::CredentialRef::File { .. }) => "file",
            None => "none",
        }
        .into(),
        credential_ok: resolve_config_credential(&entry.doc.spec).is_ok(),
    }))
}

/// The free provider introspection shared by `GET /v1/providers` and the
/// /admin providers page (2026-08-27): applied configs first, then the
/// env-backed family defaults; no provider call, no key material.
pub async fn op_list_providers(
    registry: &ProviderRegistry,
    tenant: &str,
) -> Result<Vec<dto::ProviderModelsDto>> {
    let mut providers = Vec::new();
    for entry in registry.list(tenant).await? {
        let (fast, capable, frontier) = tier_models(&entry.doc.spec);
        providers.push(dto::ProviderModelsDto {
            name: entry.doc.metadata.name.clone(),
            provider: entry.doc.spec.provider.clone(),
            source: "applied".into(),
            credential_ok: resolve_config_credential(&entry.doc.spec).is_ok(),
            fast,
            capable,
            frontier,
        });
    }
    for family in DEFAULT_PROVIDER_PRIORITY {
        if let Some(doc) = default_config_doc(family) {
            let (fast, capable, frontier) = tier_models(&doc.spec);
            providers.push(dto::ProviderModelsDto {
                name: doc.metadata.name.clone(),
                provider: family.to_string(),
                source: "default".into(),
                credential_ok: resolve_config_credential(&doc.spec).is_ok(),
                fast,
                capable,
                frontier,
            });
        }
    }
    Ok(providers)
}

#[utoipa::path(post, path = "/v1/providers",
    request_body(content = String, content_type = "text/yaml",
        description = "kind: ProviderConfig — credentialRef only, never key material"),
    responses((status = 200, body = dto::ApplyProviderConfigResponse)), tag = "providers")]
pub async fn apply_provider(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    yaml: String,
) -> ApiResult<Json<dto::ApplyProviderConfigResponse>> {
    let (ctx, _store) = rest_auth(&state, &headers).await?;
    ctx.require_rw()?;
    let name = state.providers.apply(&ctx.tenant_id, &yaml).await?;
    Ok(Json(dto::ApplyProviderConfigResponse { config_name: name }))
}

#[utoipa::path(get, path = "/v1/providers/{name}/health",
    params(("name" = String, Path, description = "provider config name")),
    responses((status = 200, body = dto::ProviderHealthResponse)), tag = "providers")]
pub async fn provider_health(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::ProviderHealthResponse>> {
    let (ctx, _store) = rest_auth(&state, &headers).await?;
    if state.config.managed_provider_diagnostics {
        ctx.require_mgmt()?;
    }
    Ok(Json(
        op_provider_health(&state.providers, &ctx.tenant_id, &name).await?,
    ))
}

#[utoipa::path(post, path = "/v1/providers/{name}/complete",
    params(("name" = String, Path, description = "provider config name")),
    request_body = dto::CompleteRequest,
    responses((status = 200, body = dto::CompleteResponse)), tag = "providers")]
pub async fn provider_complete(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::CompleteRequest>,
) -> ApiResult<Json<dto::CompleteResponse>> {
    let (ctx, store) = rest_auth(&state, &headers).await?;
    ctx.require_rw()?;
    Ok(Json(
        op_complete(
            &state.provider_calls,
            &ctx.tenant_id,
            store.as_ref(),
            &name,
            req,
        )
        .await?,
    ))
}

#[utoipa::path(post, path = "/v1/providers/{name}/embed",
    params(("name" = String, Path, description = "provider config name")),
    request_body = dto::EmbedRequest,
    responses((status = 200, body = dto::EmbedResponse)), tag = "providers")]
pub async fn provider_embed(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::EmbedRequest>,
) -> ApiResult<Json<dto::EmbedResponse>> {
    let (ctx, store) = rest_auth(&state, &headers).await?;
    ctx.require_rw()?;
    Ok(Json(
        op_embed(
            &state.provider_calls,
            &ctx.tenant_id,
            store.as_ref(),
            &name,
            req,
        )
        .await?,
    ))
}

/// GET /healthai — live probe of all nine built-in default models (three
/// provider families × three tiers). Authenticated (any role): each call spends
/// real provider tokens, so it must not be drive-by reachable like /healthz.
#[utoipa::path(get, path = "/healthai",
    responses((status = 200, body = dto::HealthAiResponse)), tag = "providers")]
pub async fn healthai(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::HealthAiResponse>> {
    let (ctx, store) = rest_auth(&state, &headers).await?;
    if state.config.managed_provider_diagnostics {
        ctx.require_mgmt()?;
    }
    let probe = state
        .max_tokens
        .effective(&ctx.tenant_id)
        .await?
        .healthai_probe;
    Ok(Json(if state.config.managed_provider_diagnostics {
        managed_healthai(&state.provider_calls, &ctx.tenant_id, store.as_ref(), probe).await?
    } else {
        op_healthai(probe).await
    }))
}

// ---------------------------------------------------------------------------
// gRPC ProviderService
// ---------------------------------------------------------------------------

pub struct ProviderSvc {
    pub state: Arc<AppState>,
}

#[tonic::async_trait]
impl pb::provider_service_server::ProviderService for ProviderSvc {
    async fn apply_provider_config(
        &self,
        req: Request<pb::ApplyProviderConfigRequest>,
    ) -> std::result::Result<Response<pb::ApplyProviderConfigResponse>, Status> {
        let ctx = crate::grpc::authenticate(&self.state, &req).await?;
        ctx.require_rw_pub()?;
        let inner = req.into_inner();
        let name = self
            .state
            .providers
            .apply(&ctx.tenant_id, &inner.yaml)
            .await
            .map_err(|e| to_status(&e))?;
        Ok(Response::new(pb::ApplyProviderConfigResponse {
            config_name: name,
        }))
    }

    async fn provider_health(
        &self,
        req: Request<pb::ProviderHealthRequest>,
    ) -> std::result::Result<Response<pb::ProviderHealthResponse>, Status> {
        let ctx = crate::grpc::authenticate(&self.state, &req).await?;
        if self.state.config.managed_provider_diagnostics {
            crate::grpc_platform::mgmt_principal(&self.state, req.metadata())?;
        }
        let inner = req.into_inner();
        let health = op_provider_health(&self.state.providers, &ctx.tenant_id, &inner.config_name)
            .await
            .map_err(|e| to_status(&e))?;
        Ok(Response::new(pb::ProviderHealthResponse {
            healthy: health.healthy,
            provider: health.provider,
            endpoint_fingerprint: health.endpoint_fingerprint,
            detail: health.detail,
        }))
    }

    async fn complete(
        &self,
        req: Request<pb::CompleteRequest>,
    ) -> std::result::Result<Response<pb::CompleteResponse>, Status> {
        let ctx = crate::grpc::authenticate(&self.state, &req).await?;
        ctx.require_rw_pub()?;
        let inner = req.into_inner();
        if !inner.tools_json.is_empty() {
            let hint = crate::grpc::none_if_empty(&inner.provider);
            let entry = self
                .state
                .providers
                .resolve(&ctx.tenant_id, &inner.config_name, hint.as_deref())
                .await
                .map_err(|e| to_status(&e))?;
            if entry.doc.spec.provider == "ollama" {
                return Err(Status::invalid_argument(
                    "Ollama tool requests are not supported by the completion contract",
                ));
            }
        }
        let out = op_complete(
            &self.state.provider_calls,
            &ctx.tenant_id,
            ctx.store.as_ref(),
            &inner.config_name,
            dto::CompleteRequest {
                model: crate::grpc::none_if_empty(&inner.model),
                provider: crate::grpc::none_if_empty(&inner.provider),
                tier: crate::grpc::none_if_empty(&inner.tier),
                system: crate::grpc::none_if_empty(&inner.system),
                prompt: Some(inner.prompt),
                max_tokens: if inner.max_tokens == 0 {
                    None
                } else {
                    Some(inner.max_tokens)
                },
                temperature: if inner.temperature != 0.0 {
                    Some(inner.temperature)
                } else {
                    None
                },
                version_id: crate::grpc::none_if_empty(&inner.version_id),
            },
        )
        .await
        .map_err(|e| to_status(&e))?;
        Ok(Response::new(pb::CompleteResponse {
            text: out.text,
            stop_reason: out.stop_reason,
            input_tokens: out.input_tokens,
            output_tokens: out.output_tokens,
            provider: out.provider,
            model: out.model,
            invocation_event_id: out.invocation_event_id.unwrap_or_default(),
        }))
    }

    async fn embed(
        &self,
        req: Request<pb::EmbedRequest>,
    ) -> std::result::Result<Response<pb::EmbedResponse>, Status> {
        let ctx = crate::grpc::authenticate(&self.state, &req).await?;
        ctx.require_rw_pub()?;
        let inner = req.into_inner();
        let out = op_embed(
            &self.state.provider_calls,
            &ctx.tenant_id,
            ctx.store.as_ref(),
            &inner.config_name,
            dto::EmbedRequest {
                model: crate::grpc::none_if_empty(&inner.model),
                provider: crate::grpc::none_if_empty(&inner.provider),
                inputs: inner.inputs,
                version_id: crate::grpc::none_if_empty(&inner.version_id),
            },
        )
        .await
        .map_err(|e| to_status(&e))?;
        Ok(Response::new(pb::EmbedResponse {
            vectors: out
                .vectors
                .into_iter()
                .map(|v| pb::embed_response::Vector { values: v })
                .collect(),
            dimensions: out.dimensions as u32,
            cache_hit: out.cache_hit,
            provider: out.provider,
            model: out.model,
            invocation_event_id: out.invocation_event_id.unwrap_or_default(),
        }))
    }
}
