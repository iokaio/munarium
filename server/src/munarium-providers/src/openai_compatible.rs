// SPDX-License-Identifier: Apache-2.0
//! The `openai-compatible` provider kind: a self-hosted inference endpoint
//! for embeddings and reranking (ClearView IR-1).
//!
//! The wire protocol is the Munarium Lens endpoint profile, which any server
//! implementing the same two routes can also pass:
//!
//! | Operation | Request | Successful reply |
//! |---|---|---|
//! | `GET  {base}/v1/models` | none | `{"data": [{"id": "<served model>"}, ...]}` |
//! | `POST {base}/v1/embeddings` | `{"model", "input": [text, ...]}` | `{"data": [{"index", "embedding": [..]}], "model"?, "usage"?}` |
//! | `POST {base}/v1/rerank` | `{"model", "query", "documents": [text, ...]}` | `{"results": [{"index", "relevance_score"}], "model"?, "usage"?}` |
//!
//! Choices this module makes where the Lens profile is still open (recorded
//! in `docs/guides/inference-endpoints.md` for Lens to align with):
//!
//! - **Base URL.** The configured endpoint is resolved once. A path ending in
//!   `/v1` is used as is; otherwise `/v1` is appended. The prefix is never
//!   applied twice, and a private path prefix (`https://host/lens`) is kept.
//! - **Discovery.** `GET /v1/models`, OpenAI list shape; only `data[].id` is
//!   read.
//! - **Authentication.** Optional `Authorization: Bearer <credential>` from
//!   `credentialRef`. Redirects are never followed.
//! - **Deadline.** Each request carries `x-munarium-deadline-ms`, the
//!   milliseconds left in the caller's single deadline, and Server stops
//!   waiting at that deadline.
//! - **Instructions.** Server applies query and passage instructions as text
//!   prefixes before sending; the request carries only `model` and `input`.
//! - **Usage.** `usage.prompt_tokens`, else `usage.total_tokens`; absent usage
//!   stays unknown.
//! - **Model identity.** A reply's `model`, when present, must equal the
//!   requested model.
//! - **Errors.** Status plus an optional JSON `code` member (Lens sends
//!   `{"code": "...", "stage": "..."}`). Only a fixed set of codes is
//!   recognized; a body is never logged, relayed or stored.

use super::*;
use munarium_core::inference::{
    validate_embeddings, validate_rerank_scores, EmbedCall, EmbedReply, FailureKind,
    InferenceEndpoint, InferenceFailure, RerankCall, RerankReply, Usage,
};
use serde_json::{json, Value};

/// The provider kind name.
pub const KIND: &str = "openai-compatible";

/// Defaults for the optional `spec.inference` block.
pub const DEFAULT_MAX_BATCH: usize = 32;
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_ATTEMPTS: u32 = 2;
/// A reply larger than this is refused unread (an embedding batch of 32 at
/// 1,024 dimensions is well under 1 MiB of JSON).
pub const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;

/// `spec.inference`: the endpoint's declared bounds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InferenceProfile {
    /// The embedding dimension the served embed model returns. Required when
    /// `models.embed` is set; the probe verifies it.
    #[serde(
        rename = "embedDimensions",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub embed_dimensions: Option<usize>,
    /// Inputs per embedding request (default 32).
    #[serde(rename = "maxBatch", default, skip_serializing_if = "Option::is_none")]
    pub max_batch: Option<usize>,
    /// Serialized request bytes (default 65,536). A larger request is a
    /// refusal for that request, never split or truncated mid-input.
    #[serde(
        rename = "maxRequestBytes",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_request_bytes: Option<usize>,
    /// Physical attempts per call within one deadline (default 2, at most 3).
    #[serde(
        rename = "maxAttempts",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_attempts: Option<u32>,
    /// Accept models the endpoint reports as `"retrieval_model": false` (the
    /// Lens reference backend, test doubles). Off by default: a production
    /// probe rejects them.
    #[serde(
        rename = "allowTestBackend",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub allow_test_backend: bool,
    /// Where the endpoint's pool runs work and for which tenants (ClearView
    /// SC2). Omitted keeps the Phase 6 behavior: no placement check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<Placement>,
}

/// Where an endpoint runs work, and for whom (ClearView SC2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlacementMode {
    /// A pool approved for this configuration's tenant alone.
    Dedicated,
    /// A pool that several tenants' work may reach.
    Shared,
}

impl PlacementMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dedicated => "dedicated",
            Self::Shared => "shared",
        }
    }
}

/// `spec.inference.placement` (ClearView SC2): the pool's
/// placement as the configuring tenant approved it. Omitted keeps the
/// Phase 6 behavior: the endpoint is not checked for placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// `dedicated` or `shared`.
    pub mode: PlacementMode,
    /// `shared` only, and then required: every tenant whose work the pool
    /// may receive, the configuring tenant included. A tenant not listed is
    /// not covered, and nothing of its work is sent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tenants: Vec<String>,
    /// The pool's processing rules as attribute and value (for example
    /// `location`, `retention`, `isolation`). Required for `shared`. A
    /// binding's required rule matches only an identical declared value.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub processing: std::collections::BTreeMap<String, String>,
}

/// Most attributes one placement declares or requires.
pub const MAX_PLACEMENT_ATTRIBUTES: usize = 16;
/// Most tenants one shared placement covers.
pub const MAX_PLACEMENT_TENANTS: usize = 256;

/// The syntax of a processing attribute name and value, shared with the
/// binding's requirement so the two compare exactly.
pub fn validate_processing(
    processing: &std::collections::BTreeMap<String, String>,
) -> std::result::Result<(), String> {
    if processing.len() > MAX_PLACEMENT_ATTRIBUTES {
        return Err(format!(
            "placement.processing has at most {MAX_PLACEMENT_ATTRIBUTES} attributes"
        ));
    }
    for (k, v) in processing {
        let key_ok = (1..=64).contains(&k.len())
            && k.starts_with(|c: char| c.is_ascii_lowercase())
            && k.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-.".contains(c));
        if !key_ok {
            return Err(
                "placement.processing attribute names are 1-64 lowercase letters, digits, '_', '-' or '.', starting with a letter"
                    .into(),
            );
        }
        if v.is_empty() || v.len() > 200 || v.trim() != v || v.chars().any(char::is_control) {
            return Err(
                "placement.processing values are 1-200 characters without control characters or surrounding space"
                    .into(),
            );
        }
    }
    Ok(())
}

fn validate_placement(p: &Placement) -> std::result::Result<(), String> {
    validate_processing(&p.processing)?;
    match p.mode {
        PlacementMode::Dedicated => {
            if !p.tenants.is_empty() {
                return Err(
                    "a dedicated placement serves its own tenant only; list tenants on a shared placement"
                        .into(),
                );
            }
        }
        PlacementMode::Shared => {
            if p.tenants.is_empty() {
                return Err("a shared placement lists every tenant it covers".into());
            }
            if p.processing.is_empty() {
                return Err("a shared placement declares its processing rules".into());
            }
        }
    }
    if p.tenants.len() > MAX_PLACEMENT_TENANTS {
        return Err(format!(
            "a shared placement covers at most {MAX_PLACEMENT_TENANTS} tenants"
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for t in &p.tenants {
        if t.is_empty() || t.len() > 200 || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("placement tenants are 1-200 characters without whitespace".into());
        }
        if !seen.insert(t.as_str()) {
            return Err("placement tenants are listed once each".into());
        }
    }
    Ok(())
}

impl InferenceProfile {
    pub fn max_batch(&self) -> usize {
        self.max_batch.unwrap_or(DEFAULT_MAX_BATCH)
    }
    pub fn max_request_bytes(&self) -> usize {
        self.max_request_bytes.unwrap_or(DEFAULT_MAX_REQUEST_BYTES)
    }
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS)
    }
}

/// Validate an `openai-compatible` configuration. Called from
/// [`parse_provider_config`].
pub(crate) fn validate(spec: &ProviderSpec) -> std::result::Result<(), String> {
    validate_endpoint(spec.endpoint.as_deref())?;
    if !spec.models.complete.is_empty()
        || spec.models.fast.is_some()
        || spec.models.capable.is_some()
        || spec.models.frontier.is_some()
    {
        return Err(
            "openai-compatible serves embed and rerank models only; list completion models on an openai configuration"
                .into(),
        );
    }
    if spec.models.embed.is_empty() && spec.models.rerank.is_empty() {
        return Err("openai-compatible requires models.embed or models.rerank".into());
    }
    // Every inference attempt reserves against this cap; without it the work
    // would run unmetered (ClearView I2).
    if spec.budgets.daily_total_tokens.is_none() {
        return Err(
            "openai-compatible requires budgets.dailyTotalTokens: the tenant budget that pays for its inference"
                .into(),
        );
    }
    let valid_name =
        |m: &String| !m.is_empty() && m.len() <= 200 && !m.chars().any(char::is_whitespace);
    if !spec
        .models
        .embed
        .iter()
        .chain(&spec.models.rerank)
        .all(valid_name)
    {
        return Err("model names must be 1-200 characters without whitespace".into());
    }
    let profile = spec.inference.clone().unwrap_or_default();
    match profile.embed_dimensions {
        None if !spec.models.embed.is_empty() => {
            return Err("inference.embedDimensions is required with models.embed".into())
        }
        Some(0) => return Err("inference.embedDimensions must be positive".into()),
        Some(d) if d > 16_000 => return Err("inference.embedDimensions is too large".into()),
        _ => {}
    }
    if !(1..=256).contains(&profile.max_batch()) {
        return Err("inference.maxBatch must be 1-256".into());
    }
    if !(1024..=16 * 1024 * 1024).contains(&profile.max_request_bytes()) {
        return Err("inference.maxRequestBytes must be 1 KiB to 16 MiB".into());
    }
    if !(1..=3).contains(&profile.max_attempts()) {
        return Err("inference.maxAttempts must be 1-3".into());
    }
    if let Some(p) = &profile.placement {
        validate_placement(p).map_err(|e| format!("inference.placement: {e}"))?;
    }
    Ok(())
}

fn validate_endpoint(endpoint: Option<&str>) -> std::result::Result<(), String> {
    let endpoint = endpoint.ok_or("openai-compatible requires an explicit endpoint")?;
    let url =
        reqwest::Url::parse(endpoint).map_err(|_| "invalid openai-compatible endpoint URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "openai-compatible endpoint must be an HTTP(S) base URL without credentials, query, or fragment"
                .into(),
        );
    }
    Ok(())
}

/// The outbound rule for an `openai-compatible` endpoint (1.6.0, S-22): with
/// `MUNARIUM_OUTBOUND_TLS=required`, a plain `http://` endpoint is refused.
/// `POST /v1/providers` calls this before it stores a configuration; the
/// governed client applies the same rule again when it is built, so a
/// configuration stored before the upgrade is refused before any connection.
/// Other provider kinds pass: the rule does not reach them in 1.6.0.
pub fn check_endpoint_policy(
    spec: &ProviderSpec,
    policy: &crate::outbound::OutboundPolicy,
) -> std::result::Result<(), String> {
    if spec.provider != KIND {
        return Ok(());
    }
    match spec.endpoint.as_deref() {
        Some(endpoint) => policy
            .refuse_plaintext("the openai-compatible endpoint", endpoint)
            .map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// Resolve the configured endpoint to the `/v1` base, once.
///
/// `http://h:8787` and `http://h:8787/v1` both become `http://h:8787/v1`;
/// `https://h/lens` becomes `https://h/lens/v1`. Trailing slashes are
/// ignored. Never `/v1/v1`.
pub fn compose_base(endpoint: &str) -> std::result::Result<String, String> {
    validate_endpoint(Some(endpoint))?;
    let trimmed = endpoint.trim_end_matches('/');
    Ok(if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    })
}

/// The endpoint fingerprint recorded with probes and semantic identities:
/// 16 hex digits of the resolved base. Never the address itself.
pub fn endpoint_fingerprint(base: &str) -> String {
    hex::encode(&sha2::Sha256::digest(base.as_bytes())[..8])
}

/// One physical attempt. Only the metering loop may schedule another one.
/// The retry time belongs to this reply, never to the shared HTTP client.
#[derive(Debug)]
pub struct AttemptFailure {
    pub failure: InferenceFailure,
    retry_at: Option<Instant>,
}

impl From<InferenceFailure> for AttemptFailure {
    fn from(failure: InferenceFailure) -> Self {
        Self {
            failure,
            retry_at: failure.retryable().then(Instant::now),
        }
    }
}

impl AttemptFailure {
    /// A retry must leave time for the next request.
    pub fn retry_before(&self, deadline: Instant) -> Option<Instant> {
        self.retry_at.filter(|at| *at < deadline)
    }

    fn refused(failure: InferenceFailure, headers: &reqwest::header::HeaderMap) -> Self {
        if failure.reason != "overloaded" {
            return failure.into();
        }
        Self {
            failure,
            retry_at: retry_after(headers, Instant::now(), std::time::SystemTime::now()),
        }
    }
}

fn retry_after(
    headers: &reqwest::header::HeaderMap,
    now: Instant,
    wall_time: std::time::SystemTime,
) -> Option<Instant> {
    let mut values = headers.get_all(reqwest::header::RETRY_AFTER).iter();
    let Some(value) = values.next() else {
        return Some(now);
    };
    if values.next().is_some() {
        return None;
    }
    let value = value.to_str().ok()?.trim();
    let delay = if value.bytes().all(|b| b.is_ascii_digit()) {
        Duration::from_secs(value.parse().ok()?)
    } else {
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(wall_time)
            .unwrap_or_default()
    };
    now.checked_add(delay)
}

/// The HTTP client for one `openai-compatible` configuration.
#[derive(Clone)]
pub struct OpenAiCompatibleEndpoint {
    http: reqwest::Client,
    base: String,
    credential: Option<CredentialRef>,
    max_request_bytes: usize,
}

impl OpenAiCompatibleEndpoint {
    /// The governed client, built by the outbound builder under `policy`.
    /// With `required`, a plain `http://` endpoint is refused here, before
    /// any connection, and the client is HTTPS-only.
    pub fn new(spec: &ProviderSpec, policy: &crate::outbound::OutboundPolicy) -> Result<Self> {
        if spec.provider != KIND {
            return Err(KernelError::InvalidInput(
                "OpenAiCompatibleEndpoint requires provider: openai-compatible".into(),
            ));
        }
        validate(spec).map_err(KernelError::InvalidInput)?;
        let base = compose_base(spec.endpoint.as_deref().unwrap_or_default())
            .map_err(KernelError::InvalidInput)?;
        check_endpoint_policy(spec, policy).map_err(KernelError::InvalidInput)?;
        let http = policy
            .client_builder()
            .connect_timeout(PROVIDER_CONNECT_TIMEOUT)
            .timeout(PROVIDER_REQUEST_TIMEOUT)
            // A redirect could carry the bearer credential elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| KernelError::Provider("inference HTTP client unavailable".into()))?;
        Ok(Self {
            http,
            base,
            credential: spec.credential_ref.clone(),
            max_request_bytes: spec
                .inference
                .clone()
                .unwrap_or_default()
                .max_request_bytes(),
        })
    }

    pub fn fingerprint(&self) -> String {
        endpoint_fingerprint(&self.base)
    }

    fn credential(&self) -> std::result::Result<Option<String>, InferenceFailure> {
        match &self.credential {
            None => Ok(None),
            Some(c) => resolve_credential(c).map(Some).map_err(|_| {
                InferenceFailure::new(FailureKind::Unconfigured, "credential_unavailable")
            }),
        }
    }

    fn remaining(deadline: Instant) -> std::result::Result<Duration, InferenceFailure> {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(InferenceFailure::new(
                FailureKind::DeadlineExceeded,
                "deadline",
            ))
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        deadline: Instant,
    ) -> std::result::Result<Value, AttemptFailure> {
        let remaining = Self::remaining(deadline)?;
        let mut request = request
            .timeout(remaining)
            .header("x-munarium-deadline-ms", remaining.as_millis().to_string());
        if let Some(key) = self.credential()? {
            request = request.bearer_auth(key);
        }
        let request = crate::request_context::outgoing(request, None);
        let mut response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                InferenceFailure::new(FailureKind::DeadlineExceeded, "timeout")
            } else if let Some(reason) = crate::outbound::tls_reason(&e) {
                // Never retried over plaintext; the reason comes from the
                // rustls error, not from the peer's text.
                InferenceFailure::new(FailureKind::Unavailable, reason.code())
            } else {
                InferenceFailure::new(FailureKind::Unavailable, "transport")
            }
        })?;
        let status = response.status();
        let mut body = Vec::new();
        if response
            .content_length()
            .is_some_and(|n| n as usize > MAX_REPLY_BYTES)
        {
            return Err(InferenceFailure::invalid("reply_too_large").into());
        }
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > MAX_REPLY_BYTES {
                        return Err(InferenceFailure::invalid("reply_too_large").into());
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) if e.is_timeout() => {
                    return Err(
                        InferenceFailure::new(FailureKind::DeadlineExceeded, "timeout").into(),
                    )
                }
                Err(_) => {
                    return Err(InferenceFailure::new(FailureKind::Unavailable, "transport").into())
                }
            }
        }
        if !status.is_success() {
            let code = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v.get("code").and_then(Value::as_str).map(str::to_owned));
            let failure = classify_refusal(status.as_u16(), code.as_deref());
            return Err(AttemptFailure::refused(failure, response.headers()));
        }
        serde_json::from_slice(&body)
            .map_err(|_| InferenceFailure::invalid("malformed_json").into())
    }

    fn url(&self, op: &str) -> String {
        format!("{}/{op}", self.base)
    }

    fn json_body(&self, body: &Value) -> std::result::Result<Vec<u8>, InferenceFailure> {
        let bytes = serde_json::to_vec(body)
            .map_err(|_| InferenceFailure::invalid("unencodable_request"))?;
        if bytes.len() > self.max_request_bytes {
            return Err(InferenceFailure::new(
                FailureKind::InputTooLarge,
                "request_bytes",
            ));
        }
        Ok(bytes)
    }

    fn post(&self, op: &str, bytes: Vec<u8>) -> reqwest::RequestBuilder {
        self.http
            .post(self.url(op))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes)
    }

    /// The models the endpoint lists as ready (Lens lists only ready
    /// stages). Only `id` is required; the Lens members are read when present.
    pub async fn models(
        &self,
        deadline: Instant,
    ) -> std::result::Result<Vec<DiscoveredModel>, InferenceFailure> {
        let value = self
            .send(self.http.get(self.url("models")), deadline)
            .await
            .map_err(|error| error.failure)?;
        let data = value
            .get("data")
            .and_then(Value::as_array)
            .ok_or(InferenceFailure::invalid("missing_data"))?;
        data.iter()
            .map(|m| {
                Ok(DiscoveredModel {
                    id: m
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or(InferenceFailure::invalid("missing_model_id"))?,
                    stage: m.get("stage").and_then(Value::as_str).map(str::to_owned),
                    retrieval_model: m.get("retrieval_model").and_then(Value::as_bool),
                    dimensions: m.get("dimensions").and_then(Value::as_u64),
                })
            })
            .collect()
    }

    /// The request size an embedding call would send, for admission
    /// estimates. Mirrors what [`InferenceEndpoint::embed`] serializes.
    pub fn embed_request_bytes(model: &str, inputs: &[String]) -> usize {
        serde_json::to_vec(&json!({"model": model, "input": inputs}))
            .map(|b| b.len())
            .unwrap_or(usize::MAX)
    }

    /// As [`Self::embed_request_bytes`], for a rerank call.
    pub fn rerank_request_bytes(model: &str, query: &str, documents: &[String]) -> usize {
        serde_json::to_vec(&json!({"model": model, "query": query, "documents": documents}))
            .map(|b| b.len())
            .unwrap_or(usize::MAX)
    }
}

/// One `GET /v1/models` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub id: String,
    /// `embedding` | `reranking`, when the endpoint says (Lens does).
    pub stage: Option<String>,
    /// `false` marks a test backend that is not a retrieval model.
    pub retrieval_model: Option<bool>,
    /// The embedding dimension, when the endpoint says.
    pub dimensions: Option<u64>,
}

/// Check that a configured model is listed for a stage and fit to serve it.
/// Members the endpoint omits are not held against it; members it reports
/// must agree with the configuration.
pub fn check_discovery(
    models: &[DiscoveredModel],
    model: &str,
    stage: &str,
    dimensions: Option<usize>,
    allow_test_backend: bool,
) -> std::result::Result<(), &'static str> {
    let entry = models
        .iter()
        .find(|m| m.id == model)
        .ok_or("model_not_listed")?;
    if entry.stage.as_deref().is_some_and(|s| s != stage) {
        return Err("stage_mismatch");
    }
    if entry.retrieval_model == Some(false) && !allow_test_backend {
        return Err("not_a_retrieval_model");
    }
    if let (Some(listed), Some(declared)) = (entry.dimensions, dimensions) {
        if listed != declared as u64 {
            return Err("dimension_mismatch");
        }
    }
    Ok(())
}

fn check_model(value: &Value, requested: &str) -> std::result::Result<(), InferenceFailure> {
    match value.get("model") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(m)) if m == requested => Ok(()),
        Some(_) => Err(InferenceFailure::invalid("model_mismatch")),
    }
}

fn usage(value: &Value) -> Usage {
    let usage = value.get("usage");
    Usage {
        input_tokens: usage
            .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("total_tokens")))
            .and_then(Value::as_u64),
    }
}

/// Map a refused request to a typed, content-free failure. Only fixed codes
/// are recognized; anything else is classified by status alone.
pub fn classify_refusal(status: u16, code: Option<&str>) -> InferenceFailure {
    use FailureKind::*;
    // A credential refusal must never become a retry because of another code.
    if code == Some("service_auth_required") {
        return InferenceFailure::new(Unavailable, "service_auth_required");
    }
    if matches!(status, 401 | 403) {
        return InferenceFailure::new(Unavailable, "unauthorized");
    }
    let by_code = code.and_then(|c| {
        Some(match c {
            "inference_unavailable" => InferenceFailure::new(Unavailable, "inference_unavailable"),
            "backend_not_ready" => InferenceFailure::new(Unavailable, "not_ready"),
            "overloaded" => InferenceFailure::new(Unavailable, "overloaded"),
            "deadline_exceeded" => InferenceFailure::new(DeadlineExceeded, "endpoint_deadline"),
            "body_too_large" | "input_too_long" | "too_many_items" => {
                InferenceFailure::new(InputTooLarge, "endpoint_limit")
            }
            "model_not_found" | "unknown_model" | "unknown_profile" => {
                InferenceFailure::new(Unconfigured, "unknown_model")
            }
            "batch_too_large" => InferenceFailure::new(InputTooLarge, "endpoint_limit"),
            "inference_failed" => InferenceFailure::new(Unavailable, "inference_failed"),
            "unauthorized" | "forbidden" => InferenceFailure::new(Unavailable, "unauthorized"),
            "invalid_request" | "unsupported_media_type" => {
                InferenceFailure::new(Unavailable, "rejected_request")
            }
            _ => return None,
        })
    });
    by_code.unwrap_or(match status {
        404 => InferenceFailure::new(Unconfigured, "route_not_found"),
        413 => InferenceFailure::new(InputTooLarge, "endpoint_limit"),
        429 => InferenceFailure::new(Unavailable, "status_429"),
        502 => InferenceFailure::new(Unavailable, "status_502"),
        503 => InferenceFailure::new(Unavailable, "status_503"),
        504 => InferenceFailure::new(DeadlineExceeded, "status_504"),
        400..=499 => InferenceFailure::new(Unavailable, "rejected_request"),
        _ => InferenceFailure::new(Unavailable, "status_5xx"),
    })
}

#[async_trait]
impl InferenceEndpoint for OpenAiCompatibleEndpoint {
    async fn embed(
        &self,
        call: EmbedCall<'_>,
    ) -> std::result::Result<EmbedReply, InferenceFailure> {
        self.embed_attempt(call)
            .await
            .map_err(|error| error.failure)
    }

    async fn rerank(
        &self,
        call: RerankCall<'_>,
    ) -> std::result::Result<RerankReply, InferenceFailure> {
        self.rerank_attempt(call)
            .await
            .map_err(|error| error.failure)
    }
}

impl OpenAiCompatibleEndpoint {
    /// One embedding request, with retry timing for the metering loop.
    pub async fn embed_attempt(
        &self,
        call: EmbedCall<'_>,
    ) -> std::result::Result<EmbedReply, AttemptFailure> {
        let body = self.json_body(&json!({"model": call.model, "input": call.inputs}))?;
        let value = self
            .send(self.post("embeddings", body), call.deadline)
            .await?;
        check_model(&value, call.model)?;
        let data = value
            .get("data")
            .and_then(Value::as_array)
            .ok_or(InferenceFailure::invalid("missing_data"))?;
        let mut rows = Vec::with_capacity(data.len());
        for row in data {
            let index = row
                .get("index")
                .and_then(Value::as_i64)
                .ok_or(InferenceFailure::invalid("missing_index"))?;
            let values = row
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or(InferenceFailure::invalid("missing_embedding"))?
                .iter()
                .map(|v| v.as_f64().ok_or(InferenceFailure::invalid("nonfinite")))
                .collect::<std::result::Result<Vec<f64>, _>>()?;
            rows.push((index, values));
        }
        Ok(EmbedReply {
            vectors: validate_embeddings(rows, call.inputs.len(), call.dimensions)?,
            usage: usage(&value),
        })
    }

    /// One reranking request, with retry timing for the metering loop.
    pub async fn rerank_attempt(
        &self,
        call: RerankCall<'_>,
    ) -> std::result::Result<RerankReply, AttemptFailure> {
        let body = self.json_body(
            &json!({"model": call.model, "query": call.query, "documents": call.documents}),
        )?;
        let value = self.send(self.post("rerank", body), call.deadline).await?;
        check_model(&value, call.model)?;
        let results = value
            .get("results")
            .and_then(Value::as_array)
            .ok_or(InferenceFailure::invalid("missing_results"))?;
        let mut scored = Vec::with_capacity(results.len());
        for r in results {
            let index = r
                .get("index")
                .and_then(Value::as_i64)
                .ok_or(InferenceFailure::invalid("missing_index"))?;
            let score = r
                .get("relevance_score")
                .and_then(Value::as_f64)
                .ok_or(InferenceFailure::invalid("nonfinite"))?;
            scored.push((index, score));
        }
        // Ignore any returned text. Both consumers use only validated numeric results.
        let (order, scores) = validate_rerank_scores(scored, call.documents.len())?;
        Ok(RerankReply {
            order,
            scores,
            usage: usage(&value),
        })
    }
}

/// The `ModelProvider` face of an `openai-compatible` configuration.
///
/// An inference endpoint is reachable only through the governed inference
/// path (the deployment switch, SC2 placement, a current probe and the daily
/// cap; `munarium-server`'s `inference` module). The generic provider
/// operations therefore send nothing for this kind: complete, embed and
/// health all refuse without any network call. The server refuses them
/// first with a typed problem; this is the second line.
pub struct OpenAiCompatibleProvider;

/// The refusal for a generic provider operation on this kind.
pub const GOVERNED_ONLY: &str = "an openai-compatible configuration is an inference endpoint, reachable only through the governed inference routes (POST /v1/providers/{name}/inference-probe and collection inference bindings)";

impl OpenAiCompatibleProvider {
    pub fn new(spec: &ProviderSpec) -> Result<Self> {
        // Validate the configuration exactly as the governed client does, so
        // a configuration either side accepts is one both accept. The
        // outbound scheme rule is a transport rule: it is applied when a
        // configuration is stored and when the governed client is built, and
        // this face sends nothing.
        validate(spec).map_err(KernelError::InvalidInput)?;
        compose_base(spec.endpoint.as_deref().unwrap_or_default())
            .map_err(KernelError::InvalidInput)?;
        Ok(Self)
    }
}

#[async_trait]
impl ModelProvider for OpenAiCompatibleProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenaiCompatible
    }

    async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse> {
        Err(KernelError::InvalidInput(GOVERNED_ONLY.into()))
    }

    async fn embed(&self, _req: EmbeddingRequest) -> Result<EmbeddingResponse> {
        Err(KernelError::InvalidInput(GOVERNED_ONLY.into()))
    }

    async fn health(&self) -> Result<ProviderHealth> {
        Err(KernelError::InvalidInput(GOVERNED_ONLY.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_v1_prefix_is_applied_exactly_once() {
        for (input, base) in [
            ("http://127.0.0.1:8787", "http://127.0.0.1:8787/v1"),
            ("http://127.0.0.1:8787/", "http://127.0.0.1:8787/v1"),
            ("http://127.0.0.1:8787/v1", "http://127.0.0.1:8787/v1"),
            ("http://127.0.0.1:8787/v1/", "http://127.0.0.1:8787/v1"),
            (
                "https://gateway.example/lens",
                "https://gateway.example/lens/v1",
            ),
            (
                "https://gateway.example/lens/v1",
                "https://gateway.example/lens/v1",
            ),
        ] {
            assert_eq!(compose_base(input).unwrap(), base, "{input}");
        }
        for bad in [
            "ftp://h",
            "http://user:pw@h",
            "http://h/?q=1",
            "http://h/#f",
            "not a url",
        ] {
            assert!(compose_base(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn retry_after_accepts_one_delay_or_http_date_within_the_deadline() {
        use reqwest::header::{HeaderMap, RETRY_AFTER};
        let now = Instant::now();
        let wall = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        let second = Duration::from_secs(1);
        let at = |values: &[&str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(RETRY_AFTER, value.parse().unwrap());
            }
            retry_after(&headers, now, wall)
        };
        assert_eq!(at(&[]), Some(now));
        assert_eq!(at(&["0"]), Some(now));
        assert_eq!(at(&["1"]), Some(now + second));
        assert_eq!(at(&["Sun, 06 Nov 1994 08:49:38 GMT"]), Some(now + second));
        assert_eq!(at(&["Sun, 06 Nov 1994 08:49:36 GMT"]), Some(now));
        assert_eq!(at(&["1", "1"]), None);
        for bad in [
            "",
            "-1",
            "+1",
            "0.5",
            "1, 2",
            "18446744073709551616",
            "later",
        ] {
            assert_eq!(at(&[bad]), None, "{bad}");
        }
        let error = AttemptFailure {
            failure: classify_refusal(503, Some("overloaded")),
            retry_at: at(&["1"]),
        };
        assert_eq!(error.retry_before(now + second), None);
        assert_eq!(error.retry_before(now + 2 * second), Some(now + second));
    }

    #[test]
    fn service_auth_refusal_is_distinct_and_never_retried() {
        let auth = classify_refusal(401, Some("service_auth_required"));
        assert_eq!(auth.reason, "service_auth_required");
        assert!(!auth.retryable());
        for status in [401, 403] {
            for code in [None, Some("other"), Some("overloaded")] {
                let refused = classify_refusal(status, code);
                assert_eq!(refused.reason, "unauthorized");
                assert!(!refused.retryable());
            }
        }
    }

    #[test]
    fn refusals_are_classified_from_fixed_codes_and_status() {
        let c = |s, code| classify_refusal(s, code);
        let unavailable = c(503, Some("inference_unavailable"));
        assert_eq!(unavailable.reason, "inference_unavailable");
        assert!(!unavailable.retryable());
        assert!(c(503, None).retryable());
        assert!(c(503, Some("other")).retryable());
        assert_eq!(
            c(413, Some("body_too_large")).kind,
            FailureKind::InputTooLarge
        );
        assert!(!c(413, None).retryable());
        assert_eq!(c(400, Some("invalid_request")).reason, "rejected_request");
        assert!(!c(400, Some("invalid_request")).retryable());
        // An unrecognized code is never echoed; the status decides.
        assert_eq!(c(503, Some("secret text")).reason, "status_503");
        assert_eq!(c(504, None).kind, FailureKind::DeadlineExceeded);
        assert_eq!(c(401, None).reason, "unauthorized");
        // The LENS-1 refusal codes.
        assert_eq!(
            c(404, Some("model_not_found")).kind,
            FailureKind::Unconfigured
        );
        assert_eq!(
            c(413, Some("batch_too_large")).kind,
            FailureKind::InputTooLarge
        );
        assert_eq!(
            c(413, Some("input_too_long")).kind,
            FailureKind::InputTooLarge
        );
        assert!(c(503, Some("overloaded")).retryable());
        assert!(!c(500, Some("inference_failed")).retryable());
    }

    #[test]
    fn discovery_rejects_test_backends_unless_allowed() {
        let models = vec![
            DiscoveredModel {
                id: "lens-reference/embedding-v1-1024d".into(),
                stage: Some("embedding".into()),
                retrieval_model: Some(false),
                dimensions: Some(1024),
            },
            DiscoveredModel {
                id: "plain".into(),
                stage: None,
                retrieval_model: None,
                dimensions: None,
            },
        ];
        let m = "lens-reference/embedding-v1-1024d";
        assert_eq!(
            check_discovery(&models, m, "embedding", Some(1024), false),
            Err("not_a_retrieval_model")
        );
        assert_eq!(
            check_discovery(&models, m, "embedding", Some(1024), true),
            Ok(())
        );
        assert_eq!(
            check_discovery(&models, m, "embedding", Some(768), true),
            Err("dimension_mismatch")
        );
        assert_eq!(
            check_discovery(&models, m, "reranking", None, true),
            Err("stage_mismatch")
        );
        assert_eq!(
            check_discovery(&models, "absent", "embedding", None, true),
            Err("model_not_listed")
        );
        assert_eq!(
            check_discovery(&models, "plain", "reranking", None, false),
            Ok(())
        );
    }

    /// ClearView SC2: the placement declaration parses, round-trips and is
    /// validated; omission keeps the Phase 6 profile unchanged.
    #[test]
    fn placement_declarations_are_validated() {
        let doc = |placement: &str| {
            crate::parse_provider_config(&format!(
                "apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {{name: lens}}
spec:
  provider: openai-compatible
  endpoint: http://lens.invalid/v1
  models:
    rerank: [r]
  budgets: {{dailyTotalTokens: 100000}}
  inference:
    maxBatch: 8
{placement}"
            ))
        };
        let legacy = doc("").unwrap();
        assert_eq!(legacy.spec.inference.unwrap().placement, None);
        let dedicated = doc("    placement: {mode: dedicated}
")
        .unwrap();
        let p = dedicated.spec.inference.unwrap().placement.unwrap();
        assert_eq!((p.mode, p.tenants.len()), (PlacementMode::Dedicated, 0));
        let shared = doc("    placement:
      mode: shared
      tenants: [t-a, t-b]
      processing: {location: eu-west, retention: none}
")
        .unwrap();
        let p = shared.spec.inference.unwrap().placement.unwrap();
        assert_eq!(p.mode, PlacementMode::Shared);
        assert_eq!(p.tenants, vec!["t-a".to_string(), "t-b".to_string()]);
        assert_eq!(p.processing["location"], "eu-west");
        for bad in [
            "    placement: {mode: pooled}
",
            "    placement: {mode: shared, processing: {location: eu}}
",
            "    placement: {mode: shared, tenants: [t-a]}
",
            "    placement: {mode: shared, tenants: [t-a, t-a], processing: {location: eu}}
",
            "    placement: {mode: shared, tenants: [\"t a\"], processing: {location: eu}}
",
            "    placement: {mode: dedicated, tenants: [t-a]}
",
            "    placement: {mode: dedicated, processing: {Location: eu}}
",
            "    placement: {mode: dedicated, processing: {location: \" eu\"}}
",
            "    placement: {mode: dedicated, region: eu}
",
        ] {
            assert!(doc(bad).is_err(), "{bad}");
        }
    }

    const LENS_YAML: &str = "apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {name: lens}
spec:
  provider: openai-compatible
  endpoint: ENDPOINT
  models:
    embed: [e]
  inference: {embedDimensions: 4}
  budgets: {dailyTotalTokens: 1000}
";

    /// Finding: an inference configuration without a daily cap would run
    /// every attempt as Unlimited. Applying one is refused.
    #[test]
    fn the_daily_total_cap_is_required() {
        let yaml = LENS_YAML.replace("ENDPOINT", "http://lens.invalid/v1");
        assert!(crate::parse_provider_config(&yaml).is_ok());
        let uncapped = yaml.replace(
            "  budgets: {dailyTotalTokens: 1000}
",
            "",
        );
        let err = crate::parse_provider_config(&uncapped).unwrap_err();
        assert!(err.contains("dailyTotalTokens"), "{err}");
        let tier_only = yaml.replace(
            "budgets: {dailyTotalTokens: 1000}",
            "budgets: {rpm: 10, dailyTokens: {fast: 10}}",
        );
        assert!(crate::parse_provider_config(&tier_only).is_err());
    }

    /// Finding: the generic provider operations must never reach an
    /// inference endpoint. Embed, health and complete refuse with zero
    /// connections to a listening endpoint.
    #[tokio::test]
    async fn generic_operations_send_nothing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = accepted.clone();
        let server = tokio::spawn(async move {
            while let Ok((_socket, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let yaml = LENS_YAML.replace("ENDPOINT", &format!("http://{addr}/v1"));
        let doc = crate::parse_provider_config(&yaml).unwrap();
        let provider = crate::build_provider(&doc).unwrap();
        let embed = provider
            .embed(EmbeddingRequest {
                model: "e".into(),
                inputs: vec!["tenant text".into()],
            })
            .await;
        assert!(
            matches!(&embed, Err(KernelError::InvalidInput(m)) if m == GOVERNED_ONLY),
            "{embed:?}"
        );
        let health = provider.health().await;
        assert!(health.is_err(), "health must not probe the endpoint");
        let complete = provider
            .complete(CompletionRequest {
                model: "e".into(),
                system: None,
                prompt: "p".into(),
                max_tokens: 1,
                temperature: None,
                tools: None,
            })
            .await;
        assert!(complete.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            accepted.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no connection to the inference endpoint"
        );
        server.abort();
    }
}
