// SPDX-License-Identifier: Apache-2.0
//! # munarium-client
//!
//! Official Rust client for munarium-server: one plane interface, two transports
//! (REST + gRPC), typed errors keyed on the problem-slug registry, and the
//! head-conflict write loop built in.
//!
//! ```no_run
//! # async fn demo() -> munarium_client::Result<()> {
//! use munarium_client::{MunariumClient, MunariumClientOptions};
//!
//! let client = MunariumClient::rest(MunariumClientOptions::new("http://127.0.0.1:8080")
//!     .token("devtoken"))?;
//! let v = client.commands.create_version(Default::default(), None).await?;
//! let head = client.query.head(&v.version_id).await?;
//! # Ok(()) }
//! ```
//!
//! ## The invariants this client encodes
//! 1. **Disputed ≠ error.** A gate-blocked claim comes back as SUCCESS with
//!    `claim.status == disputed` + findings (see [`planes::ClaimOutcome`]).
//! 2. **Head conflicts are normal.** [`MunariumClient::propose_claim_with_retry`]
//!    re-reads, rebuilds, retries with a fresh idempotency key per attempt.
//! 3. **One pin bounds everything.** `as_of_seq` threads through every query.
//! 4. **Every retrieval answer carries a ProvenanceEnvelope** — required,
//!    non-optional on [`munarium_api_types::SearchResponse`].
//! 5. **Append-only.** There are no update/delete methods; corrections name
//!    `supersedes_id` explicitly.
//! 6. **Idempotency keys** are auto-generated per command call and
//!    caller-overridable.

pub mod error;
pub mod models_generated;
pub mod planes;
mod response;
#[cfg(any(feature = "rest", feature = "grpc"))]
pub mod server_api;

#[cfg(feature = "grpc")]
pub mod grpc;
#[cfg(feature = "rest")]
pub mod rest;
#[cfg(feature = "rest")]
pub(crate) mod sse;

pub(crate) mod retry;

#[cfg(test)]
mod wire_compat;

#[cfg(all(test, feature = "rest"))]
mod evidence_table_tests;

#[cfg(all(test, feature = "rest", feature = "grpc"))]
mod tls_tests;

#[cfg(all(test, feature = "rest", feature = "grpc"))]
mod wire_failure_tests;

pub use error::{MunariumError, Result};
pub use planes::{
    chunks_from_bytes, chunks_from_vec, put_source_bytes, AuditQuery, AuthoringPlane, ChunkSource,
    ClaimOutcome, CommandsPlane, ContextQuery, CoveredTurnStream, CoveredTurnStreamEvent,
    EvidencePlane, EvidenceRowsQuery, FactsQuery, FindingsQuery, IdemKey, IngestPlane, MetaPlane,
    ProvidersPlane, QueryPlane, ReportsPlane, RetrievalPlane, RunbooksPlane, ServerVersionInfo,
    SessionsPlane, SourceMeta, TokenListQuery, TokensPlane, TurnStream, TurnStreamEvent,
    UsageQuery, ValidateOptions, BULK_MAX_FILES_PER_CHUNK,
};

/// Re-exported wire models — the server's own JSON-casing truth.
pub use munarium_api_types as dto;

use std::sync::Arc;
use std::time::Duration;

/// The server version this client tracks (lockstep with the repo workspace).
pub const TARGET_SERVER_VERSION: &str = "1.6.0";

/// Connection + behavior options, shared by both transports.
#[derive(Debug, Clone)]
pub struct MunariumClientOptions {
    /// REST base URL (`http://host:8080`) or gRPC endpoint (`http://host:50051`).
    pub endpoint: String,
    /// Bearer token — a static token, or a capability JWT for the data plane;
    /// None only works against `MUNARIUM_AUTH_MODE=disabled`.
    pub token: Option<String>,
    /// The acting end-user id (uid contract). Sent as `X-Munarium-Uid` (REST)
    /// / `munarium-uid` metadata (gRPC) on every request. Required by servers
    /// running `MUNARIUM_REQUIRE_UID=true` (the default); when the bearer is a
    /// capability JWT it must equal the token's `sub`.
    pub uid: Option<String>,
    pub connect_timeout: Duration,
    /// Per-request deadline (streaming ingest is exempt).
    pub request_timeout: Duration,
    /// Extra attempts for READS on transport errors / overload (default 2).
    /// Commands re-send the SAME idempotency key, and only when the request
    /// provably never reached the server (a connect-phase failure) or the
    /// server shed it before executing — the server records an idempotency
    /// key AFTER a command completes, so re-sending a possibly-delivered
    /// command could execute it twice. On gRPC a transport failure is never
    /// provably undelivered (a failed lazy reconnect and a broken
    /// established stream both surface as UNAVAILABLE), so only the typed
    /// pre-execution shed (`overloaded`) re-sends there.
    pub read_retries: u32,
}

impl MunariumClientOptions {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            token: None,
            uid: None,
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            read_retries: 2,
        }
    }

    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Set the acting end-user id (the uid contract).
    pub fn uid(mut self, uid: impl Into<String>) -> Self {
        self.uid = Some(uid.into());
        self
    }

    pub fn request_timeout(mut self, d: Duration) -> Self {
        self.request_timeout = d;
        self
    }

    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = d;
        self
    }

    pub fn read_retries(mut self, n: u32) -> Self {
        self.read_retries = n;
        self
    }

    /// Add PEM trust anchors for HTTPS on REST and gRPC.
    #[cfg(any(feature = "rest", feature = "grpc"))]
    pub fn with_ca_bundle_file(
        self,
        path: impl Into<std::path::PathBuf>,
    ) -> ClientConnectionOptions {
        ClientConnectionOptions {
            options: self,
            ca_bundle_file: Some(path.into()),
        }
    }
}

/// Connection options with an optional PEM CA bundle for SDK-owned transports.
#[cfg(any(feature = "rest", feature = "grpc"))]
#[derive(Debug, Clone)]
pub struct ClientConnectionOptions {
    options: MunariumClientOptions,
    ca_bundle_file: Option<std::path::PathBuf>,
}

#[cfg(any(feature = "rest", feature = "grpc"))]
impl From<MunariumClientOptions> for ClientConnectionOptions {
    fn from(options: MunariumClientOptions) -> Self {
        Self {
            options,
            ca_bundle_file: None,
        }
    }
}

#[cfg(any(feature = "rest", feature = "grpc"))]
impl ClientConnectionOptions {
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.options = self.options.token(token);
        self
    }

    pub fn uid(mut self, uid: impl Into<String>) -> Self {
        self.options = self.options.uid(uid);
        self
    }

    pub fn request_timeout(mut self, timeout: Duration) -> Self {
        self.options = self.options.request_timeout(timeout);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.options = self.options.connect_timeout(timeout);
        self
    }

    pub fn read_retries(mut self, retries: u32) -> Self {
        self.options = self.options.read_retries(retries);
        self
    }

    fn normalize(mut self) -> Result<Self> {
        self.options.endpoint = normalize_endpoint(&self.options.endpoint).map_err(|detail| {
            MunariumError::InvalidInput {
                detail: detail.into(),
            }
        })?;
        Ok(self)
    }

    fn read_ca_bundle(&self) -> Result<Option<Vec<u8>>> {
        let Some(path) = self
            .ca_bundle_file
            .as_ref()
            .filter(|_| self.options.endpoint.starts_with("https://"))
        else {
            return Ok(None);
        };
        let pem = std::fs::read(path).map_err(|error| MunariumError::InvalidInput {
            detail: format!("could not read CA bundle: {error}"),
        })?;
        let mut roots = rustls::RootCertStore::empty();
        for certificate in rustls_pemfile::certs(&mut pem.as_slice()) {
            let certificate = certificate.map_err(|error| MunariumError::InvalidInput {
                detail: format!("invalid CA bundle: {error}"),
            })?;
            roots
                .add(certificate)
                .map_err(|error| MunariumError::InvalidInput {
                    detail: format!("invalid CA bundle: {error}"),
                })?;
        }
        if roots.is_empty() {
            return Err(MunariumError::InvalidInput {
                detail: "CA bundle contains no certificates".into(),
            });
        }
        Ok(Some(pem))
    }

    #[cfg(feature = "rest")]
    fn rest_roots(&self) -> Result<Vec<reqwest::Certificate>> {
        let Some(pem) = self.read_ca_bundle()? else {
            return Ok(Vec::new());
        };
        reqwest::Certificate::from_pem_bundle(&pem).map_err(|error| MunariumError::InvalidInput {
            detail: format!("invalid CA bundle: {error}"),
        })
    }

    #[cfg(feature = "rest")]
    fn rest_builder(&self, roots: &[reqwest::Certificate]) -> reqwest::ClientBuilder {
        let builder = reqwest::Client::builder()
            .connect_timeout(self.options.connect_timeout)
            .redirect(reqwest::redirect::Policy::none());
        roots
            .iter()
            .cloned()
            .fold(builder, reqwest::ClientBuilder::add_root_certificate)
    }

    #[cfg(feature = "grpc")]
    fn grpc_endpoint(&self) -> Result<tonic::transport::Endpoint> {
        let transport = |error: tonic::transport::Error| MunariumError::Transport {
            detail: error.to_string(),
            may_have_reached_server: false,
        };
        let endpoint = tonic::transport::Channel::from_shared(self.options.endpoint.clone())
            .map_err(|error| MunariumError::InvalidInput {
                detail: format!("bad gRPC endpoint: {error}"),
            })?
            .connect_timeout(self.options.connect_timeout);
        if !self.options.endpoint.starts_with("https://") {
            return Ok(endpoint);
        }
        let mut tls = tonic::transport::ClientTlsConfig::new()
            .with_native_roots()
            .with_webpki_roots();
        if let Some(pem) = self.read_ca_bundle()? {
            tls = tls.ca_certificate(tonic::transport::Certificate::from_pem(pem));
        }
        endpoint.tls_config(tls).map_err(transport)
    }
}

#[cfg(any(feature = "rest", feature = "grpc"))]
fn normalize_endpoint(raw: &str) -> std::result::Result<String, &'static str> {
    let (scheme, address) = raw.split_once("://").unwrap_or(("https", raw));
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "https" | "http")
        || address.is_empty()
        || address.starts_with('/')
    {
        return Err("endpoint must use http or https and include a host");
    }
    Ok(format!("{scheme}://{address}"))
}

/// Options for the head-conflict write loop.
#[derive(Debug, Clone)]
pub struct WriteLoopOptions {
    /// Max attempts including the first (default 3).
    pub max_attempts: u32,
}

impl Default for WriteLoopOptions {
    fn default() -> Self {
        Self { max_attempts: 3 }
    }
}

/// The facade: eleven plane sub-clients over one connection + auth config.
pub struct MunariumClient {
    pub commands: Arc<dyn CommandsPlane>,
    pub query: Arc<dyn QueryPlane>,
    pub ingest: Arc<dyn IngestPlane>,
    pub retrieval: Arc<dyn RetrievalPlane>,
    pub runbooks: Arc<dyn RunbooksPlane>,
    pub providers: Arc<dyn ProvidersPlane>,
    /// Multiturn sessions + the streaming turn plane.
    pub sessions: Arc<dyn SessionsPlane>,
    /// Capability-token mint/audit/revoke (mgmt role).
    pub tokens: Arc<dyn TokensPlane>,
    /// Management reports (mgmt role; REST-only).
    pub reports: Arc<dyn ReportsPlane>,
    /// Guided runbook authoring (REST-only).
    pub authoring: Arc<dyn AuthoringPlane>,
    /// Sealed evidence READS (REST-only). Resolve an
    /// `[evidence/<id>#<row>]` citation to what an answer was computed from.
    /// Sealing is not here on purpose — see [`planes::EvidencePlane`].
    pub evidence: Arc<dyn EvidencePlane>,
    meta: Arc<dyn MetaPlane>,
}

/// The one head-conflict loop both write helpers expand to. `actual == 0`
/// in a conflict means the transport carried no structured seqs (stripped
/// details) — re-read the head instead of trusting the sentinel.
macro_rules! head_retry_loop {
    ($self:expr, $version_id:expr, $opts:expr, |$head:ident| $send:expr) => {{
        let mut $head = $self.query.head($version_id).await?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            match $send.await {
                Ok(resp) => return Ok(resp),
                Err(MunariumError::HeadConflict { actual, .. }) if attempt < $opts.max_attempts => {
                    retry::jitter_sleep(attempt).await;
                    $head = if actual > 0 {
                        actual
                    } else {
                        $self.query.head($version_id).await?
                    };
                }
                Err(e) => return Err(e),
            }
        }
    }};
}

impl MunariumClient {
    /// REST transport (`:8080` in the demo posture; `:443` behind gateways).
    #[cfg(feature = "rest")]
    pub fn rest(options: impl Into<ClientConnectionOptions>) -> Result<Self> {
        let t = Arc::new(rest::RestTransport::new(options)?);
        Ok(Self {
            commands: t.clone(),
            query: t.clone(),
            ingest: t.clone(),
            retrieval: t.clone(),
            runbooks: t.clone(),
            providers: t.clone(),
            sessions: t.clone(),
            tokens: t.clone(),
            reports: t.clone(),
            authoring: t.clone(),
            evidence: t.clone(),
            meta: t,
        })
    }

    /// Direct gRPC transport (`:50051`, or `:443` via the gateway plane).
    /// Plaintext is used exactly when the endpoint scheme is `http://`.
    #[cfg(feature = "grpc")]
    pub async fn grpc(options: impl Into<ClientConnectionOptions>) -> Result<Self> {
        let t = Arc::new(grpc::GrpcTransport::connect(options).await?);
        Ok(Self {
            commands: t.clone(),
            query: t.clone(),
            ingest: t.clone(),
            retrieval: t.clone(),
            runbooks: t.clone(),
            providers: t.clone(),
            sessions: t.clone(),
            tokens: t.clone(),
            reports: t.clone(),
            authoring: t.clone(),
            evidence: t.clone(),
            meta: t,
        })
    }

    /// The head-conflict write loop (invariant #2): read head → build the
    /// request via `build(head)` with `expected_head = Some(head)` → propose
    /// with a FRESH idempotency key → on `HeadConflict` back off (jittered
    /// 50–500 ms) and rebuild against the actual head. Never retries other
    /// errors.
    pub async fn propose_claim_with_retry<F>(
        &self,
        version_id: &str,
        mut build: F,
        opts: WriteLoopOptions,
    ) -> Result<dto::ProposeClaimResponse>
    where
        F: FnMut(u64) -> dto::ProposeClaimRequest + Send,
    {
        head_retry_loop!(self, version_id, opts, |head| {
            let mut req = build(head);
            req.expected_head = Some(head);
            self.commands.propose_claim(version_id, req, None)
        })
    }

    /// GET /version — the served name + version (REST transport only;
    /// gRPC clients get the typed `Unsupported`). Compare against
    /// [`TARGET_SERVER_VERSION`] to catch a stale deploy early.
    pub async fn server_version(&self) -> Result<planes::ServerVersionInfo> {
        self.meta.server_version().await
    }

    /// Generalized `expected_head` loop for batched writes.
    pub async fn append_events_with_retry<F>(
        &self,
        version_id: &str,
        mut build: F,
        opts: WriteLoopOptions,
    ) -> Result<dto::AppendEventsResponse>
    where
        F: FnMut(u64) -> dto::AppendEventsRequest + Send,
    {
        head_retry_loop!(self, version_id, opts, |head| {
            let mut req = build(head);
            req.expected_head = Some(head);
            self.commands.append_events(version_id, req, None)
        })
    }
}

#[cfg(any(feature = "rest", feature = "grpc"))]
pub(crate) fn new_idem_key() -> String {
    uuid::Uuid::new_v4().to_string()
}
