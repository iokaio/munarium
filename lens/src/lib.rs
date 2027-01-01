// SPDX-License-Identifier: Apache-2.0

//! Munarium Lens HTTP service: readiness, model discovery, embeddings and
//! reranking behind per-stage backends. See `docs/reference/endpoint-profile.md`.

use std::future::Future;
use std::io;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

// Startup errors bypass the request queue. A closed diagnostic stream
// must not turn a message into a panic.
macro_rules! startup_line {
    ($($part:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), $($part)*);
    }};
}

mod admission;
mod backend;
mod config;
#[cfg(feature = "gte")]
mod gte;
#[cfg(feature = "gte")]
mod manifest;
mod metrics;
mod output;
mod reference;
mod service_auth;
mod tls;
#[cfg(test)]
mod wire_fixtures;

use admission::Admission;
use backend::{BackendError, EmbeddingBackend, RerankHit, RerankingBackend, ServedIdentity};
pub use config::{Config, ConfigError, Device, Limits, StageArtifacts, StageBackend, TlsFiles};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbedRequest {
    model: String,
    input: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RerankRequest {
    model: String,
    query: String,
    documents: Vec<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Embedding,
    Reranking,
}

#[derive(Serialize)]
struct Problem {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<Stage>,
}

fn problem(status: StatusCode, code: &'static str, stage: Option<Stage>) -> Response {
    (status, Json(Problem { code, stage })).into_response()
}

fn invalid_json(rejection: JsonRejection, stage: Stage) -> Response {
    let (status, code) = match rejection.status() {
        StatusCode::PAYLOAD_TOO_LARGE => (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large"),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => {
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
        }
        _ => (StatusCode::BAD_REQUEST, "invalid_request"),
    };
    problem(status, code, Some(stage))
}

fn overloaded(stage: Stage) -> Response {
    let mut response = problem(StatusCode::SERVICE_UNAVAILABLE, "overloaded", Some(stage));
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    response
}

/// A stage's state after startup. Only `Ready` stages accept work.
enum StageState<B: ?Sized> {
    Disabled,
    /// Configured, but loading or the startup probe failed.
    Failed,
    Ready {
        backend: Arc<B>,
        admission: Admission,
    },
}

impl<B: ?Sized> StageState<B> {
    fn label(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Failed => "failed",
            Self::Ready { .. } => "ready",
        }
    }
}

struct AppState {
    embedding: StageState<dyn EmbeddingBackend>,
    reranking: StageState<dyn RerankingBackend>,
    limits: Limits,
}

/// Content-free startup probe of a loaded embedding backend.
fn probe_embedding(backend: &dyn EmbeddingBackend) -> bool {
    let Some(dimensions) = backend.identity().dimensions else {
        return false;
    };
    let inputs = ["Lens readiness probe".to_owned(), String::new()];
    matches!(backend.embed(&inputs), Ok(vectors) if valid_vectors(&vectors, inputs.len(), dimensions))
}

/// Content-free startup probe of a loaded reranking backend.
fn probe_reranking(backend: &dyn RerankingBackend) -> bool {
    let documents = ["readiness probe".to_owned(), "unrelated".to_owned()];
    matches!(backend.score("readiness probe", &documents), Ok(scores) if valid_scores(&scores, documents.len()))
}

fn valid_vectors(vectors: &[Vec<f32>], count: usize, dimensions: usize) -> bool {
    vectors.len() == count
        && vectors.iter().all(|vector| {
            vector.len() == dimensions && vector.iter().all(|value| value.is_finite())
        })
}

fn valid_scores(scores: &[f32], count: usize) -> bool {
    scores.len() == count && scores.iter().all(|score| score.is_finite())
}

/// Log a content-free load failure category for a stage.
#[cfg(feature = "gte")]
fn load_failed(stage: &str, error: manifest::ArtifactError) {
    startup_line!("Lens {stage} stage did not load: {error}");
}

#[cfg(feature = "gte")]
fn load_gte(config: &Config, embedding: bool, device: Device) -> Option<Arc<gte::Gte>> {
    let (stage, override_artifacts) = if embedding {
        ("embedding", config.embedding_artifacts.as_ref())
    } else {
        ("reranking", config.reranking_artifacts.as_ref())
    };
    let pin = gte::pin(embedding, device);
    let bundled;
    let artifacts = if let Some(artifacts) = override_artifacts {
        artifacts
    } else {
        bundled = StageArtifacts {
            directory: config.bundled_models.as_ref()?.join(pin.0),
            manifest_sha256: manifest::sha256(pin.1),
        };
        &bundled
    };
    if artifacts.manifest_sha256 != manifest::sha256(pin.1) {
        let (device_name, precision) = if device == Device::Cpu {
            ("cpu", "int8")
        } else {
            ("cuda", "f16")
        };
        startup_line!("Lens {stage} stage: {device_name} requires {precision} artifacts");
        return None;
    }
    let model = gte::Gte::load(
        &artifacts.directory,
        &artifacts.manifest_sha256,
        &config.limits,
        config.model_threads,
        embedding,
        device,
    )
    .map_err(|error| load_failed(stage, error))
    .ok()?;
    startup_line!(
        "Lens {stage} precision: {}",
        if device == Device::Cpu { "int8" } else { "f16" }
    );
    Some(Arc::new(model))
}

impl AppState {
    /// Load and probe each configured stage. Model loading reads and hashes
    /// the artifacts, so call this off the async runtime.
    fn from_config(config: &Config) -> Self {
        let limits = config.limits.clone();
        #[cfg(feature = "gte")]
        let selected_device = config.device.resolve(gte::cuda_usable);
        #[cfg(not(feature = "gte"))]
        let selected_device = config.device.resolve(|| false);
        if selected_device.is_none() {
            startup_line!("Lens device selection failed");
            return Self {
                embedding: if config.embedding == StageBackend::Disabled {
                    StageState::Disabled
                } else {
                    StageState::Failed
                },
                reranking: if config.reranking == StageBackend::Disabled {
                    StageState::Disabled
                } else {
                    StageState::Failed
                },
                limits,
            };
        }
        let selected_device = selected_device.expect("selection was checked above");
        startup_line!(
            "Lens selected device: {}",
            match selected_device {
                Device::Cpu => "cpu",
                Device::Cuda => "cuda",
                Device::Auto => unreachable!("automatic device must be resolved"),
            }
        );
        if selected_device == Device::Cuda {
            startup_line!("Lens CUDA provider verified; ONNX Runtime may place graph nodes on CPU");
        }
        #[cfg(feature = "gte")]
        let load_selected_gte = |embedding| load_gte(config, embedding, selected_device);
        let embedding: Option<Arc<dyn EmbeddingBackend>> = match config.embedding {
            StageBackend::Disabled => None,
            StageBackend::Reference => Some(Arc::new(reference::ReferenceEmbedding::new(
                config.reference_dimensions,
            ))),
            #[cfg(feature = "gte")]
            StageBackend::Gte => load_selected_gte(true).map(|x| x as Arc<dyn EmbeddingBackend>),
        };
        let embedding = match (config.embedding, embedding) {
            (StageBackend::Disabled, _) => StageState::Disabled,
            (_, Some(backend)) if probe_embedding(backend.as_ref()) => StageState::Ready {
                admission: Admission::for_stage(&limits, backend.identity().retrieval_model),
                backend,
            },
            _ => StageState::Failed,
        };
        let reranking: Option<Arc<dyn RerankingBackend>> = match config.reranking {
            StageBackend::Disabled => None,
            StageBackend::Reference => Some(Arc::new(reference::ReferenceReranking::new())),
            #[cfg(feature = "gte")]
            StageBackend::Gte => load_selected_gte(false).map(|x| x as Arc<dyn RerankingBackend>),
        };
        let reranking = match (config.reranking, reranking) {
            (StageBackend::Disabled, _) => StageState::Disabled,
            (_, Some(backend)) if probe_reranking(backend.as_ref()) => StageState::Ready {
                admission: Admission::for_stage(&limits, false),
                backend,
            },
            _ => StageState::Failed,
        };
        Self {
            embedding,
            reranking,
            limits,
        }
    }

    fn identities(&self) -> Vec<(Stage, &ServedIdentity)> {
        let mut found = Vec::new();
        if let StageState::Ready { backend, .. } = &self.embedding {
            found.push((Stage::Embedding, backend.identity()));
        }
        if let StageState::Ready { backend, .. } = &self.reranking {
            found.push((Stage::Reranking, backend.identity()));
        }
        found
    }
}

fn hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Serialize)]
struct StageLimits {
    max_body_bytes: usize,
    max_items: usize,
    max_input_tokens: usize,
    max_batch_tokens: usize,
}

#[derive(Serialize)]
struct StageReport<'a> {
    stage: Stage,
    model: &'a str,
    backend: &'static str,
    retrieval_model: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
    manifest_sha256: Option<String>,
    limits: StageLimits,
}

#[derive(Serialize)]
struct Readiness<'a> {
    status: &'static str,
    version: &'static str,
    stages: Vec<StageReport<'a>>,
}

async fn ready(Loaded(state): Loaded) -> Response {
    let failed = matches!(state.embedding, StageState::Failed)
        || matches!(state.reranking, StageState::Failed);
    let identities = state.identities();
    if failed || identities.is_empty() {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "backend_not_ready", None);
    }
    let limits = &state.limits;
    let stages = identities
        .into_iter()
        .map(|(stage, identity)| StageReport {
            stage,
            model: &identity.model,
            backend: identity.backend,
            retrieval_model: identity.retrieval_model,
            dimensions: identity.dimensions,
            manifest_sha256: identity.manifest_sha256.as_ref().map(hex),
            limits: StageLimits {
                max_body_bytes: limits.max_body_bytes,
                max_items: limits.max_items,
                max_input_tokens: limits.max_input_tokens,
                max_batch_tokens: limits.max_batch_tokens,
            },
        })
        .collect();
    Json(Readiness {
        status: "ready",
        version: env!("CARGO_PKG_VERSION"),
        stages,
    })
    .into_response()
}

#[derive(Serialize)]
struct ModelCard<'a> {
    id: &'a str,
    object: &'static str,
    owned_by: &'static str,
    stage: Stage,
    backend: &'static str,
    retrieval_model: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Serialize)]
struct ModelList<'a> {
    object: &'static str,
    data: Vec<ModelCard<'a>>,
}

async fn models(Loaded(state): Loaded) -> Response {
    let data = state
        .identities()
        .into_iter()
        .map(|(stage, identity)| ModelCard {
            id: &identity.model,
            object: "model",
            owned_by: "munarium-lens",
            stage,
            backend: identity.backend,
            retrieval_model: identity.retrieval_model,
            dimensions: identity.dimensions,
        })
        .collect();
    Json(ModelList {
        object: "list",
        data,
    })
    .into_response()
}

#[derive(Serialize)]
struct Usage {
    prompt_tokens: usize,
    total_tokens: usize,
}

impl Usage {
    fn tokens(count: usize) -> Self {
        Self {
            prompt_tokens: count,
            total_tokens: count,
        }
    }
}

#[derive(Serialize)]
struct EmbeddingRow {
    object: &'static str,
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Serialize)]
struct EmbeddingResponse<'a> {
    object: &'static str,
    model: &'a str,
    data: Vec<EmbeddingRow>,
    usage: Usage,
}

#[derive(Serialize)]
struct RerankResponse<'a> {
    model: &'a str,
    results: Vec<RerankHit>,
    usage: Usage,
}

/// A content-free refusal before its stage is attached.
type Refusal = (StatusCode, &'static str);

const INFERENCE_FAILED: Refusal = (StatusCode::INTERNAL_SERVER_ERROR, "inference_failed");

fn refuse((status, code): Refusal, stage: Stage) -> Response {
    problem(status, code, Some(stage))
}

/// Check token bounds over per-item counts. Returns the total on success.
fn check_tokens(counts: &[usize], limits: &Limits) -> Result<usize, Refusal> {
    if counts.iter().any(|&count| count > limits.max_input_tokens) {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "input_too_long"));
    }
    let total = counts.iter().sum::<usize>();
    if total > limits.max_batch_tokens {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "batch_too_large"));
    }
    Ok(total)
}

/// Map a blocking task outcome to a result or a content-free refusal.
fn finish<T>(
    outcome: Result<Result<T, BackendError>, tokio::task::JoinError>,
) -> Result<T, Refusal> {
    match outcome {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(BackendError::Unavailable)) => {
            Err((StatusCode::SERVICE_UNAVAILABLE, "inference_unavailable"))
        }
        Err(_) => Err(INFERENCE_FAILED),
    }
}

async fn embed(
    Loaded(state): Loaded,
    request: Result<Json<EmbedRequest>, JsonRejection>,
) -> Response {
    let stage = Stage::Embedding;
    let Json(request) = match request {
        Ok(request) => request,
        Err(rejection) => return invalid_json(rejection, stage),
    };
    if request.model.trim().is_empty() || request.input.is_empty() {
        return problem(StatusCode::BAD_REQUEST, "invalid_request", Some(stage));
    }
    let StageState::Ready { backend, admission } = &state.embedding else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference_unavailable",
            Some(stage),
        );
    };
    let identity = backend.identity();
    if request.model != identity.model {
        return problem(StatusCode::NOT_FOUND, "model_not_found", Some(stage));
    }
    if request.input.len() > state.limits.max_items {
        return problem(StatusCode::PAYLOAD_TOO_LARGE, "too_many_items", Some(stage));
    }
    let count = request.input.len();
    let tokenizer = Arc::clone(backend);
    let limits = state.limits.clone();
    let (request, prepared) = match admission
        .prepare(count, move || {
            let result = tokenizer.prepare_inputs(&request.input, &limits);
            (request, result)
        })
        .await
    {
        Ok((request, Ok(prepared))) => (request, prepared),
        Ok((_, Err(refusal))) => return refuse(refusal, stage),
        Err((_, "overloaded")) => return overloaded(stage),
        Err(refusal) => return refuse(refusal, stage),
    };
    let total = prepared.total;
    let Ok(permit) = admission.admit_for(count).await else {
        return overloaded(stage);
    };
    let metrics = Arc::clone(&admission.metrics);
    let worker = Arc::clone(backend);
    let limit = state.limits.max_call_tokens;
    // Only this handler owns the strong reference. A detached blocking
    // task can finish its current model call and skip subsequent groups.
    let live = Arc::new(());
    let caller = Arc::downgrade(&live);
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        metrics.execute(count, total, || {
            worker.embed_request(&request.input, prepared, &caller, &metrics, limit)
        })
    })
    .await;
    let vectors = match finish(outcome) {
        Ok(vectors) => vectors,
        Err(refusal) => return refuse(refusal, stage),
    };
    let Some(dimensions) = identity.dimensions else {
        return refuse(INFERENCE_FAILED, stage);
    };
    if !valid_vectors(&vectors, count, dimensions) {
        return refuse(INFERENCE_FAILED, stage);
    }
    Json(EmbeddingResponse {
        object: "list",
        model: &identity.model,
        data: vectors
            .into_iter()
            .enumerate()
            .map(|(index, embedding)| EmbeddingRow {
                object: "embedding",
                index,
                embedding,
            })
            .collect(),
        usage: Usage::tokens(total),
    })
    .into_response()
}

async fn rerank(
    Loaded(state): Loaded,
    request: Result<Json<RerankRequest>, JsonRejection>,
) -> Response {
    let stage = Stage::Reranking;
    let Json(request) = match request {
        Ok(request) => request,
        Err(rejection) => return invalid_json(rejection, stage),
    };
    if request.model.trim().is_empty() || request.query.is_empty() || request.documents.is_empty() {
        return problem(StatusCode::BAD_REQUEST, "invalid_request", Some(stage));
    }
    let StageState::Ready { backend, admission } = &state.reranking else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference_unavailable",
            Some(stage),
        );
    };
    let identity = backend.identity();
    if request.model != identity.model {
        return problem(StatusCode::NOT_FOUND, "model_not_found", Some(stage));
    }
    if request.documents.len() > state.limits.max_items {
        return problem(StatusCode::PAYLOAD_TOO_LARGE, "too_many_items", Some(stage));
    }
    let count = request.documents.len();
    let tokenizer = Arc::clone(backend);
    let limits = state.limits.clone();
    let (request, prepared) = match admission
        .prepare(count, move || {
            let result = tokenizer.prepare_pairs(&request.query, &request.documents, &limits);
            (request, result)
        })
        .await
    {
        Ok((request, Ok(prepared))) => (request, prepared),
        Ok((_, Err(refusal))) => return refuse(refusal, stage),
        Err((_, "overloaded")) => return overloaded(stage),
        Err(refusal) => return refuse(refusal, stage),
    };
    let total = prepared.total;
    let Ok(permit) = admission.admit_for(count).await else {
        return overloaded(stage);
    };
    let metrics = Arc::clone(&admission.metrics);
    let worker = Arc::clone(backend);
    let limit = state.limits.max_call_tokens;
    // Only this handler owns the strong reference. A detached blocking
    // task can finish its current model call and skip subsequent groups.
    let live = Arc::new(());
    let caller = Arc::downgrade(&live);
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        metrics.execute(count, total, || {
            worker.score_request(
                &request.query,
                &request.documents,
                prepared,
                &caller,
                &metrics,
                limit,
            )
        })
    })
    .await;
    let scores = match finish(outcome) {
        Ok(scores) => scores,
        Err(refusal) => return refuse(refusal, stage),
    };
    if !valid_scores(&scores, count) {
        return refuse(INFERENCE_FAILED, stage);
    }
    Json(RerankResponse {
        model: &identity.model,
        results: backend::rank(&scores),
        usage: Usage::tokens(total),
    })
    .into_response()
}

async fn require_service_bearer(
    State(bearer): State<service_auth::Bearer>,
    request: Request,
    next: Next,
) -> Response {
    if bearer.admits(request.headers()) {
        return next.run(request).await;
    }
    let mut response = problem(StatusCode::UNAUTHORIZED, "service_auth_required", None);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

mod correlation;

type Loading = tokio::sync::watch::Receiver<Option<Arc<AppState>>>;

/// Existing routes wait for the startup probes, as they did before serving
/// during load. A scrape only observes the current state.
struct Loaded(Arc<AppState>);

impl axum::extract::FromRequestParts<Loading> for Loaded {
    type Rejection = StatusCode;

    async fn from_request_parts(
        _: &mut axum::http::request::Parts,
        loading: &Loading,
    ) -> Result<Self, Self::Rejection> {
        let mut rx = loading.clone();
        let state = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(Self(state.as_ref().expect("loaded state").clone()))
    }
}

#[cfg(test)]
fn router(state: Arc<AppState>, bearer: Option<service_auth::Bearer>, trust: bool) -> Router {
    let limit = state.limits.max_body_bytes;
    loading_router(
        tokio::sync::watch::channel(Some(state)).1,
        limit,
        bearer,
        trust,
    )
}

fn loading_router(
    loading: Loading,
    body_limit: usize,
    bearer: Option<service_auth::Bearer>,
    trust: bool,
) -> Router {
    let service = Router::new()
        .route("/metrics", get(metrics::scrape))
        .route("/readyz", get(ready))
        .route("/v1/models", get(models))
        .route("/v1/embeddings", post(embed))
        .route("/v1/rerank", post(rerank))
        .layer(DefaultBodyLimit::max(body_limit));
    let service = match bearer {
        Some(bearer) => service.route_layer(middleware::from_fn_with_state(
            bearer,
            require_service_bearer,
        )),
        None => service,
    };
    service
        .route(
            "/healthz",
            get(|_: Loaded| async { StatusCode::NO_CONTENT }),
        )
        .layer(middleware::from_fn_with_state(trust, correlation::http))
        .with_state(loading)
}

/// Serve the scaffold configuration: loopback only, both stages disabled.
pub async fn serve(
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    serve_with(listener, &Config::default(), shutdown).await
}

/// The listener's transport, loaded from the configuration before the
/// process binds its port.
pub struct Transport {
    kind: TransportKind,
    trust_inbound: bool,
}

enum TransportKind {
    /// `LENS_TLS=disabled`: plain HTTP, opted into explicitly.
    Plain,
    Tls(tokio_rustls::TlsAcceptor),
}

impl Transport {
    /// Read and check the certificate and key named by `config.tls`. A file
    /// that is missing, unreadable or not PEM, or a key that does not match
    /// the certificate, is an error that names the setting. With `tls` unset
    /// the listener serves plain HTTP.
    pub fn load(config: &Config) -> io::Result<Self> {
        Ok(Self {
            trust_inbound: correlation::trust_inbound()?,
            kind: match &config.tls {
                None => TransportKind::Plain,
                Some(files) => TransportKind::Tls(tls::acceptor(files)?),
            },
        })
    }
}

/// Load the transport and serve metrics while probing stages. Serve until
/// `shutdown` completes. See [`serve_with_transport`].
pub async fn serve_with(
    listener: TcpListener,
    config: &Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let transport = Transport::load(config)?;
    serve_with_transport(listener, config, transport, shutdown).await
}

/// Serve metrics while loading and probing the configured stages, then serve all routes until
/// `shutdown` completes. Accepted requests finish before this returns. The
/// listener must be on loopback unless a service bearer or the development
/// override is configured. Its address takes precedence over `config.listen`.
/// A TLS listener answers only TLS: plain HTTP fails the handshake.
pub async fn serve_with_transport(
    listener: TcpListener,
    config: &Config,
    transport: Transport,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let address = listener.local_addr()?;
    let bearer = config
        .service_bearer_file
        .as_deref()
        .map(service_auth::Bearer::read)
        .transpose()?;
    if !address.ip().is_loopback() && bearer.is_none() && !config.allow_unauthenticated_non_loopback
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a non-loopback listener requires LENS_SERVICE_BEARER_FILE or LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1",
        ));
    }
    match &transport.kind {
        TransportKind::Plain => {
            startup_line!(
                "Lens warning: TLS is disabled (LENS_TLS=disabled); the listener serves plain HTTP"
            );
            startup_line!("Lens listening on {address} over plain HTTP");
        }
        TransportKind::Tls(_) => startup_line!("Lens listening on {address} over TLS"),
    }
    let owned = config.clone();
    let (publish, loading) = tokio::sync::watch::channel(None);
    let _drain = output::Drain;
    let app = loading_router(
        loading,
        config.limits.max_body_bytes,
        bearer,
        transport.trust_inbound,
    );
    let load = async move {
        let state = tokio::task::spawn_blocking(move || AppState::from_config(&owned))
            .await
            .map_err(io::Error::other)?;
        let state = Arc::new(state);
        for (stage, state) in [
            ("embedding", state.embedding.label()),
            ("reranking", state.reranking.label()),
        ] {
            startup_line!("Lens {stage} stage: {state}");
        }
        for (_, identity) in state.identities() {
            if !identity.retrieval_model {
                startup_line!(
                    "Lens serves {} from the {} backend, which is not a retrieval model",
                    identity.model,
                    identity.backend
                );
            }
        }
        publish.send_replace(Some(state));
        Ok::<_, io::Error>(())
    };
    let serve = async move {
        match transport.kind {
            TransportKind::Plain => {
                axum::serve(listener, app)
                    .with_graceful_shutdown(shutdown)
                    .await
            }
            TransportKind::Tls(acceptor) => {
                axum::serve(tls::TlsListener::new(listener, acceptor)?, app)
                    .with_graceful_shutdown(shutdown)
                    .await
            }
        }
    };
    tokio::try_join!(load, serve)?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod test_http;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::time::Duration;

    struct Faulty {
        identity: ServedIdentity,
        rows: usize,
        value: f32,
    }

    impl EmbeddingBackend for Faulty {
        fn identity(&self) -> &ServedIdentity {
            &self.identity
        }
        fn count_tokens(&self, _: &str) -> usize {
            1
        }
        fn embed(&self, _: &[String]) -> Result<Vec<Vec<f32>>, BackendError> {
            Ok(vec![vec![self.value; 2]; self.rows])
        }
    }

    impl RerankingBackend for Faulty {
        fn identity(&self) -> &ServedIdentity {
            &self.identity
        }
        fn count_pair_tokens(&self, _: &str, _: &str) -> usize {
            1
        }
        fn score(&self, _: &str, _: &[String]) -> Result<Vec<f32>, BackendError> {
            if self.rows == usize::MAX {
                return Err(BackendError::Unavailable);
            }
            Ok(vec![self.value; self.rows])
        }
    }

    fn faulty(rows: usize, value: f32, max_in_flight: usize) -> Arc<AppState> {
        let backend = Arc::new(Faulty {
            identity: ServedIdentity {
                model: "fixture-model".to_owned(),
                backend: "test",
                retrieval_model: false,
                dimensions: Some(2),
                manifest_sha256: Some([0xab; 32]),
            },
            rows,
            value,
        });
        let admission = || Admission::new(max_in_flight, 0, Duration::from_millis(10));
        Arc::new(AppState {
            embedding: StageState::Ready {
                backend: backend.clone(),
                admission: admission(),
            },
            reranking: StageState::Ready {
                backend,
                admission: admission(),
            },
            limits: Limits::default(),
        })
    }

    async fn parts(response: Response) -> (StatusCode, Option<String>, String) {
        let status = response.status();
        let retry = response
            .headers()
            .get(header::RETRY_AFTER)
            .map(|value| value.to_str().unwrap().to_owned());
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, retry, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn scrape_does_not_wait_for_loading_or_a_free_slot() {
        let (publish, loading) = tokio::sync::watch::channel(None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = loading_router(loading, 1024, None, false);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let scrape = || async {
            tokio::time::timeout(
                Duration::from_secs(2),
                crate::test_http::request(address, "GET", "/metrics", None),
            )
            .await
            .unwrap()
        };
        let reply = scrape().await;
        assert_eq!(reply.status, 200);
        assert!(!reply.body.contains("stage="));
        let mut state = faulty(2, 0.5, 1);
        let StageState::Ready { admission, .. } = &mut Arc::get_mut(&mut state).unwrap().embedding
        else {
            unreachable!()
        };
        *admission = Admission::new(1, 1, Duration::from_millis(20));
        let held = admission.admit().await.unwrap();
        publish.send(Some(state)).unwrap();
        let reply = scrape().await;
        assert_eq!(reply.status, 200);
        assert!(
            reply
                .body
                .contains("munarium_lens_admission_requests_total{stage=\"embedding\"} 1\n")
        );
        let value = |body: &str, suffix: &str| -> f64 {
            let key = format!("munarium_lens_{suffix}{{stage=\"embedding\"}} ");
            body.lines()
                .find_map(|line| line.strip_prefix(&key))
                .unwrap()
                .parse()
                .unwrap()
        };
        assert_eq!(value(&reply.body, "admission_wait_seconds_total"), 0.0);
        let submit = || {
            crate::test_http::request(
                address,
                "POST",
                "/v1/embeddings",
                Some(r#"{"model":"fixture-model","input":["first","second"]}"#),
            )
        };
        let expired = submit().await;
        assert_eq!(expired.status, 503);
        assert!(expired.body.contains("overloaded"));
        let after = scrape().await.body;
        let wait = value(&after, "admission_wait_seconds_total");
        assert!(wait > 0.0);
        assert_eq!(value(&after, "admission_waits_total"), 1.0);
        assert_eq!(value(&after, "admission_expired_total"), 1.0);
        for counter in [
            "execution_items_total",
            "execution_tokens_total",
            "execution_batches_total",
            "execution_seconds_total",
        ] {
            assert_eq!(value(&after, counter), 0.0);
        }
        drop(held);
        assert_eq!(submit().await.status, 200);
        let free = scrape().await.body;
        assert_eq!(value(&free, "admission_wait_seconds_total"), wait);
        assert_eq!(value(&free, "admission_waits_total"), 1.0);
        assert_eq!(value(&free, "admission_requests_total"), 3.0);
        assert_eq!(value(&free, "execution_batches_total"), 1.0);
        server.abort();
    }

    fn embed_request() -> Result<Json<EmbedRequest>, JsonRejection> {
        Ok(Json(EmbedRequest {
            model: "fixture-model".to_owned(),
            input: vec!["synthetic".to_owned(), "inputs".to_owned()],
        }))
    }

    fn rerank_request() -> Result<Json<RerankRequest>, JsonRejection> {
        Ok(Json(RerankRequest {
            model: "fixture-model".to_owned(),
            query: "synthetic".to_owned(),
            documents: vec!["a".to_owned(), "b".to_owned()],
        }))
    }

    #[tokio::test]
    async fn refuses_backend_output_with_wrong_count_or_nonfinite_values() {
        for state in [faulty(1, 0.5, 1), faulty(2, f32::NAN, 1)] {
            let (status, _, body) =
                parts(embed(Loaded(state.clone()), embed_request()).await).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body, r#"{"code":"inference_failed","stage":"embedding"}"#);
            let (status, _, body) = parts(rerank(Loaded(state), rerank_request()).await).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body, r#"{"code":"inference_failed","stage":"reranking"}"#);
        }
        let (status, _, body) =
            parts(embed(Loaded(faulty(2, 0.5, 1)), embed_request()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(r#""index":1"#));
    }

    #[tokio::test]
    async fn maps_backend_unavailability_to_a_typed_refusal() {
        let state = faulty(usize::MAX, 0.5, 1);
        let (status, _, body) = parts(rerank(Loaded(state), rerank_request()).await).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body,
            r#"{"code":"inference_unavailable","stage":"reranking"}"#
        );
    }

    #[tokio::test]
    async fn refuses_overload_before_dispatch_with_retry_guidance() {
        let state = faulty(2, 0.5, 1);
        let StageState::Ready { admission, .. } = &state.embedding else {
            unreachable!();
        };
        let held = admission.admit().await.unwrap();
        let (status, retry, body) =
            parts(embed(Loaded(state.clone()), embed_request()).await).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_deref(), Some("1"));
        assert_eq!(body, r#"{"code":"overloaded","stage":"embedding"}"#);
        // The reranking stage has its own capacity.
        let (status, _, _) = parts(rerank(Loaded(state.clone()), rerank_request()).await).await;
        assert_eq!(status, StatusCode::OK);
        drop(held);
        let (status, _, _) = parts(embed(Loaded(state), embed_request()).await).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn reports_a_manifest_digest_when_the_backend_has_one() {
        let (status, _, body) = parts(ready(Loaded(faulty(2, 0.5, 1))).await).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&format!(r#""manifest_sha256":"{}""#, "ab".repeat(32))));
    }

    #[tokio::test]
    async fn cuda_request_fails_readiness_without_cpu_fallback() {
        let config = Config {
            device: Device::Cuda,
            embedding: StageBackend::Reference,
            ..Config::default()
        };
        let state = Arc::new(AppState::from_config(&config));
        assert!(matches!(state.embedding, StageState::Failed));
        let (status, _, body) = parts(ready(Loaded(state)).await).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!body.contains("cuda"));
    }

    #[cfg(feature = "gte")]
    #[tokio::test]
    async fn gte_without_artifacts_fails_readiness_on_cpu() {
        for device in [Device::Auto, Device::Cpu] {
            let config = Config {
                device,
                embedding: StageBackend::Gte,
                ..Config::default()
            };
            let state = Arc::new(AppState::from_config(&config));
            assert!(matches!(state.embedding, StageState::Failed));
            let (status, _, _) = parts(ready(Loaded(state)).await).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        }
    }

    #[test]
    fn startup_probes_reject_invalid_backends() {
        let state = faulty(1, 0.5, 1);
        let StageState::Ready { backend, .. } = &state.embedding else {
            unreachable!();
        };
        assert!(!probe_embedding(backend.as_ref()));
        let nan = faulty(2, f32::INFINITY, 1);
        let StageState::Ready { backend, .. } = &nan.reranking else {
            unreachable!();
        };
        assert!(!probe_reranking(backend.as_ref()));
        let good = faulty(2, 0.5, 1);
        let StageState::Ready { backend, .. } = &good.embedding else {
            unreachable!();
        };
        assert!(probe_embedding(backend.as_ref()));
    }
}
