// SPDX-License-Identifier: Apache-2.0
//! Console access to Matrix. Identity comes from the authenticated console context.
//! Matrix authorizes every operation itself.
#![allow(dead_code)] // The page units adopt these operations in later waves.

pub(crate) mod dto;

use crate::dashboard::{AdminCtx, Secret, SignInKind};
use chrono::{DateTime, Utc};
use dto::*;
use munarium_providers::outbound::{tls_reason, OutboundPolicy, TlsReason};
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

pub(crate) const CONTROL_URL: &str = "MUNARIUM_MATRIX_CONTROL_URL";
pub(crate) const TOKEN_REF: &str = "MUNARIUM_MATRIX_CONSOLE_TOKEN_REF";
const SHARED: &str = "MUNARIUM_CONSOLE_MATRIX_SHARED";
const OPERATOR_TOKEN: &str = "x-munarium-operator-token";
const CONSOLE_SESSION: &str = "x-munarium-console-session";
const EXPECTED_TENANT: &str = "x-munarium-expected-tenant";
const TENANT_GUARD: &str = "expected-tenant";
const CONDITIONAL_DECISIONS: &str = "conditional-decisions";
const DECISION_ID: &str = "x-munarium-decision-id";
const DECISION_REASON: &str = "x-munarium-decision-reason";
const EXPECTED_ASSET_VERSION: &str = "x-munarium-expected-asset-version";
const DECISION_ID_CORRELATION: &str = "decision-id-correlation";
pub(crate) const QUERY_DOCUMENT_RUNS: &str = "query-document-runs";
const QUERY_DOCUMENT_RUN: Operation = Operation::post(
    "/v1/query-documents/{name}/runs",
    Some(QUERY_DOCUMENT_RUNS),
    Plane::Control,
    WRITE,
);
const READ: Duration = Duration::from_secs(5);
const READY: Duration = Duration::from_secs(2);
const READY_BODY: usize = 16 * 1024;
const WRITE: Duration = Duration::from_secs(30);
const LONG_ACTION: Duration = Duration::from_secs(60);
const TTL: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 4 * 1024 * 1024;

#[derive(Default, Clone, Debug)]
pub(crate) struct Settings {
    control_url: Option<Url>,
    token_ref: Option<String>,
    shared_disabled: bool,
}

impl Settings {
    pub(crate) fn from_lookup(
        outbound: &OutboundPolicy,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let get = |key| {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        Ok(Self {
            control_url: get(CONTROL_URL)
                .map(|url| target(outbound, CONTROL_URL, &url))
                .transpose()?,
            token_ref: get(TOKEN_REF),
            shared_disabled: match get(SHARED).as_deref() {
                None | Some("enabled") => false,
                Some("disabled") => true,
                Some(_) => return Err(format!("{SHARED} must be enabled|disabled")),
            },
        })
    }
}

fn target(policy: &OutboundPolicy, setting: &str, value: &str) -> Result<Url, String> {
    policy.check_target(setting, value)?;
    let url = Url::parse(value).map_err(|_| format!("{setting} must be an HTTP(S) URL"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{setting} must omit user information, query and fragment"
        ));
    }
    Ok(url)
}

#[derive(Debug)]
pub(crate) enum Error {
    NotConfigured(&'static str),
    StaleSignIn,
    Refused {
        from_matrix: bool,
        code: String,
        class: Option<String>,
        message: String,
        seen_as: Option<String>,
        request_id: String,
    },
    NotSupported {
        version: String,
        feature: &'static str,
    },
    Unreachable {
        host: String,
        last_good: Option<DateTime<Utc>>,
        tls: Option<TlsReason>,
        request_id: String,
        outcome_unknown: bool,
    },
    Failed {
        request_id: String,
    },
}

pub(crate) type ResultOf<T> = Result<T, Error>;
pub(crate) type Query<'a> = &'a [(&'a str, &'a str)];

pub(crate) struct Client {
    memory: std::sync::Arc<crate::body_budget::Budget>,
    http: reqwest::Client,
    control: Endpoint,
    query: Option<Endpoint>,
    settings: Settings,
}

struct Endpoint {
    url: Url,
    version: tokio::sync::Mutex<Option<(Instant, VersionResponse)>>,
    identities: Mutex<HashMap<IdentityKey, (Instant, WhoAmIResponse)>>,
    last_good: Mutex<Option<DateTime<Utc>>>,
}

impl Endpoint {
    fn new(url: Url) -> Self {
        Self {
            url,
            version: Default::default(),
            identities: Default::default(),
            last_good: Default::default(),
        }
    }

    fn route(&self, path: &str, name: Option<&str>) -> Option<Url> {
        let mut url = self.url.clone();
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty();
        for segment in path.trim_start_matches('/').split('/') {
            let segment = if segment.starts_with('{') {
                name?
            } else {
                segment
            };
            if segment.is_empty() || matches!(segment, "." | "..") {
                return None;
            }
            segments.push(segment);
        }
        drop(segments);
        Some(url)
    }
}

#[derive(Hash, PartialEq, Eq)]
struct IdentityKey {
    session: String,
    tenant: String,
    credential: [u8; 32],
}

struct Credentials<'a> {
    bearer: Secret,
    operator: Option<&'a Secret>,
    session_label: Option<&'a str>,
    expected_tenant: Option<&'a str>,
}

#[derive(Clone, Copy)]
enum Plane {
    Any,
    Control,
    Query,
}

#[derive(Clone, Copy)]
struct Operation {
    path: &'static str,
    feature: Option<&'static str>,
    plane: Plane,
    method: MethodKind,
    timeout: Duration,
}

#[derive(Clone, Copy)]
enum MethodKind {
    Get,
    Post,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixPlaneRole {
    Control,
    Query,
    All,
}

impl MatrixPlaneRole {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "control" => Some(Self::Control),
            "query" => Some(Self::Query),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    fn serves(self, plane: Plane) -> bool {
        match plane {
            Plane::Any => true,
            Plane::Control => matches!(self, Self::Control | Self::All),
            Plane::Query => matches!(self, Self::Query | Self::All),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ActionRole {
    Rw,
    Mgmt,
}

impl ActionRole {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Mgmt => "mgmt",
        }
    }

    pub(crate) fn granted_in(self, roles: &[String]) -> bool {
        let required = match self {
            Self::Rw => crate::config::StaticRole::Rw,
            Self::Mgmt => crate::config::StaticRole::Mgmt,
        };
        roles
            .iter()
            .any(|granted| crate::config::StaticRole::parse(granted) == Some(required))
    }
}

impl Operation {
    const fn get(path: &'static str, feature: Option<&'static str>, plane: Plane) -> Self {
        Self {
            path,
            feature,
            plane,
            method: MethodKind::Get,
            timeout: READ,
        }
    }

    const fn post(
        path: &'static str,
        feature: Option<&'static str>,
        plane: Plane,
        timeout: Duration,
    ) -> Self {
        Self {
            path,
            feature,
            plane,
            method: MethodKind::Post,
            timeout,
        }
    }

    fn check(self, version: &VersionResponse) -> ResultOf<()> {
        let missing = |feature| Error::NotSupported {
            version: version.version.clone(),
            feature,
        };
        let capabilities = version
            .capabilities
            .as_ref()
            .ok_or_else(|| missing("unified console"))?;
        let serves_plane = match self.plane {
            Plane::Any => true,
            plane => MatrixPlaneRole::parse(&version.role).is_some_and(|role| role.serves(plane)),
        };
        if !serves_plane {
            return Err(missing(match self.plane {
                Plane::Control => "control role",
                _ => "query role",
            }));
        }
        if let Some(feature) = self.feature {
            if !capabilities.iter().any(|item| item == feature) {
                return Err(missing(feature));
            }
        }
        Ok(())
    }
}

const VERSION: Operation = Operation::get("/version", None, Plane::Any);
const WHOAMI: Operation = Operation::get("/v1/whoami", Some("operator-identity"), Plane::Any);

enum Body {
    Empty,
    Yaml(String),
    Json(serde_json::Value),
}

struct Call<'a> {
    operation: Operation,
    name: Option<&'a str>,
    query: Query<'a>,
    body: Body,
    asset_review: Option<AssetApplyReview<'a>>,
}

impl<'a> Call<'a> {
    fn new(operation: Operation) -> Self {
        Self {
            operation,
            name: None,
            query: &[],
            body: Body::Empty,
            asset_review: None,
        }
    }
}

struct Received {
    status: StatusCode,
    body: bytes::Bytes,
}

fn failure(id: &str) -> Error {
    Error::Failed {
        request_id: id.to_owned(),
    }
}

fn refused(id: &str, code: &str, message: &str) -> Error {
    Error::Refused {
        from_matrix: false,
        code: code.to_owned(),
        class: None,
        message: message.to_owned(),
        seen_as: None,
        request_id: id.to_owned(),
    }
}

impl Client {
    /// Connection details for the control-plane console pages.
    pub(crate) fn control_is_plaintext(&self) -> bool {
        self.control.url.scheme() == "http"
    }

    pub(crate) fn control_last_good(&self) -> Option<DateTime<Utc>> {
        *self
            .control
            .last_good
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn from_config(
        config: &crate::config::Config,
        memory: std::sync::Arc<crate::body_budget::Budget>,
    ) -> Result<Option<Self>, String> {
        Self::new(
            memory,
            config.matrix_management.clone(),
            config.matrix_base_url.as_deref(),
            &config.outbound,
        )
    }

    fn new(
        memory: std::sync::Arc<crate::body_budget::Budget>,
        settings: Settings,
        base: Option<&str>,
        policy: &OutboundPolicy,
    ) -> Result<Option<Self>, String> {
        let base = base
            .map(|url| target(policy, "MUNARIUM_MATRIX_BASE_URL", url))
            .transpose()?;
        let Some(control) = settings.control_url.clone().or_else(|| base.clone()) else {
            return Ok(None);
        };
        let query = base.filter(|url| url != &control).map(Endpoint::new);
        let http = policy
            .client_builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| "could not build the Matrix management client".to_owned())?;
        Ok(Some(Self {
            memory,
            http,
            control: Endpoint::new(control),
            query,
            settings,
        }))
    }

    fn endpoint(&self, plane: Plane) -> &Endpoint {
        match plane {
            Plane::Query => self.query.as_ref().unwrap_or(&self.control),
            _ => &self.control,
        }
    }

    fn check_local(admin: &AdminCtx, write: bool, id: &str) -> ResultOf<()> {
        if admin
            .operator
            .as_ref()
            .is_some_and(|o| o.sign_in == SignInKind::Oidc)
        {
            return Err(refused(id,"console-direct-oidc","Matrix requires a forwarded operator token. Direct OIDC sign-in does not retain one."));
        }
        if write && admin.read_only() {
            return Err(refused(
                id,
                "console-read-only",
                "This console session can only read.",
            ));
        }
        if admin
            .operator
            .as_ref()
            .is_some_and(|person| person.sign_in == SignInKind::Proxy)
            && admin.operator_token.is_none()
        {
            return Err(Error::StaleSignIn);
        }
        Ok(())
    }

    fn credentials<'a>(
        &self,
        admin: &'a AdminCtx,
        role: Option<ActionRole>,
        typed: Option<&'a Secret>,
        id: &str,
    ) -> ResultOf<Credentials<'a>> {
        let proxy = admin
            .operator
            .as_ref()
            .is_some_and(|person| matches!(person.sign_in, SignInKind::Proxy | SignInKind::Oidc));
        let service = || {
            let reference = self
                .settings
                .token_ref
                .as_deref()
                .ok_or(Error::NotConfigured(TOKEN_REF))?;
            crate::config::resolve_secret(reference)
                .map(Secret::new)
                .map_err(|_| Error::NotConfigured(TOKEN_REF))
        };
        if proxy {
            let operator = admin.operator_token.as_ref().ok_or(Error::StaleSignIn)?;
            return Ok(Credentials {
                bearer: service()?,
                operator: Some(operator),
                session_label: None,
                expected_tenant: None,
            });
        }
        let bearer = if let Some(role) = role {
            if self.settings.shared_disabled {
                return Err(refused(
                    id,
                    "matrix-shared-disabled",
                    "Shared Matrix actions are disabled.",
                ));
            }
            typed
                .filter(|secret| !secret.expose().trim().is_empty())
                .cloned()
                .ok_or_else(|| {
                    refused(
                        id,
                        "matrix-write-token-required",
                        &format!("Enter a Matrix {} token for this action.", role.as_str()),
                    )
                })?
        } else {
            service()?
        };
        Ok(Credentials {
            bearer,
            operator: None,
            session_label: Some(admin.session.as_deref().unwrap_or("legacy")),
            expected_tenant: role.map(|_| admin.tenant.tenant_id.as_str()),
        })
    }

    /// Whether this client's management reads use the plaintext opt-out.
    pub(crate) fn control_uses_plaintext(&self) -> bool {
        self.control.url.scheme() == "http"
    }

    pub(crate) fn action_uses_plaintext(&self, verify: bool) -> bool {
        let plane = if verify { Plane::Query } else { Plane::Control };
        self.endpoint(plane).url.scheme() == "http"
    }

    pub(crate) async fn action_availability(
        &self,
        admin: &AdminCtx,
        id: &str,
        verify: bool,
    ) -> ResultOf<Option<WhoAmIResponse>> {
        Self::check_local(admin, true, id)?;
        let plane = if verify { Plane::Query } else { Plane::Control };
        let endpoint = self.endpoint(plane);
        let version = self.discover(endpoint, id).await?;
        Operation::post("", None, plane, WRITE).check(&version)?;
        WHOAMI.check(&version)?;
        if admin.operator_token.is_some() {
            let creds = self.credentials(admin, None, None, id)?;
            return self
                .identity(endpoint, admin, &creds, id, true)
                .await
                .map(Some);
        }
        if self.settings.shared_disabled {
            return Err(refused(
                id,
                "matrix-shared-disabled",
                "Shared Matrix actions are disabled.",
            ));
        }
        Operation::post("", Some(TENANT_GUARD), plane, WRITE).check(&version)?;
        Ok(None)
    }

    pub(crate) async fn conditional_decisions(&self, id: &str) -> ResultOf<()> {
        let version = self.discover(&self.control, id).await?;
        Operation::post("", Some(CONDITIONAL_DECISIONS), Plane::Control, WRITE).check(&version)
    }

    pub(crate) async fn decision_id_correlation(&self, id: &str) -> ResultOf<()> {
        let version = self.discover(&self.control, id).await?;
        Operation::post("", Some(DECISION_ID_CORRELATION), Plane::Control, WRITE).check(&version)
    }

    pub(crate) async fn query_document_run_available(&self, id: &str) -> ResultOf<()> {
        QUERY_DOCUMENT_RUN.check(&self.discover(&self.control, id).await?)
    }

    /// Discovery is public. A 1.5.x response is useful to callers of this
    /// method, even though it cannot authorize further calls.
    pub(crate) async fn version(&self, id: &str) -> ResultOf<VersionResponse> {
        self.discover(&self.control, id).await
    }

    pub(crate) async fn control_page_context(
        &self,
    ) -> (Option<String>, Option<DateTime<Utc>>, bool) {
        let version = self
            .control
            .version
            .lock()
            .await
            .as_ref()
            .map(|(_, v)| v.version.clone());
        let last_good = *self
            .control
            .last_good
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (version, last_good, self.control.url.scheme() == "http")
    }

    async fn discover(&self, endpoint: &Endpoint, id: &str) -> ResultOf<VersionResponse> {
        let mut cache = endpoint.version.lock().await;
        if let Some((_, version)) = cache.as_ref().filter(|(at, _)| at.elapsed() < TTL) {
            return Ok(version.clone());
        }
        let response = self
            .send(endpoint, Call::new(VERSION), id, None, false)
            .await?;
        let version: VersionResponse = self.json(response, id, None)?;
        *cache = Some((Instant::now(), version.clone()));
        Ok(version)
    }

    pub(crate) async fn overview_version(&self, id: &str) -> ResultOf<VersionResponse> {
        tokio::time::timeout(Duration::from_secs(2), self.version(id))
            .await
            .unwrap_or_else(|_| Err(self.unreachable(&self.control, id, None, false)))
    }

    pub(crate) async fn readiness(&self, id: &str) -> ResultOf<ReadyResponse> {
        let endpoint = &self.control;
        let operation = Operation::get("/readyz", None, Plane::Any);
        operation.check(&self.discover(endpoint, id).await?)?;
        let response = self
            .send(endpoint, Call::new(operation), id, None, false)
            .await?;
        self.json(response, id, None)
    }

    /// Readiness of the control and the query address for the operations read.
    /// `/readyz` needs no credential and no version discovery. The read stays
    /// apart from session traffic, so it cannot open or close the circuit.
    pub(crate) async fn plane_readiness(
        &self,
        serves_queries: bool,
    ) -> (&'static str, &'static str) {
        let query = async {
            match &self.query {
                Some(endpoint) => Some(self.ready_state(endpoint).await),
                None => None,
            }
        };
        let (control, query) = tokio::join!(self.ready_state(&self.control), query);
        let query = if serves_queries {
            query.unwrap_or(control)
        } else {
            "not_configured"
        };
        (control, query)
    }

    async fn ready_state(&self, endpoint: &Endpoint) -> &'static str {
        let read = async {
            let url = endpoint.route("/readyz", None)?;
            let request = self.http.get(url.clone()).timeout(READY);
            let response = munarium_providers::request_context::outgoing(request, None)
                .send()
                .await
                .ok()?;
            let status = response.status();
            if response.url() != &url {
                return None;
            }
            let body = crate::body_budget::remote(&self.memory, response, READY_BODY)
                .await
                .ok()?;
            let ready: ReadyResponse = serde_json::from_slice(&body).ok()?;
            match (status, ready.ok) {
                (StatusCode::OK, true) => Some("ready"),
                // Matrix answers 503 with `ok: false` while it drains or
                // cannot use its store. Any other reply proves neither state.
                (StatusCode::SERVICE_UNAVAILABLE, false) => Some("not_ready"),
                _ => None,
            }
        };
        tokio::time::timeout(READY, read)
            .await
            .ok()
            .flatten()
            .unwrap_or("unknown")
    }

    pub(crate) async fn whoami(&self, admin: &AdminCtx, id: &str) -> ResultOf<WhoAmIResponse> {
        Self::check_local(admin, false, id)?;
        let endpoint = &self.control;
        WHOAMI.check(&self.discover(endpoint, id).await?)?;
        let credentials = self.credentials(admin, None, None, id)?;
        self.identity(endpoint, admin, &credentials, id, true).await
    }

    async fn identity(
        &self,
        endpoint: &Endpoint,
        admin: &AdminCtx,
        credentials: &Credentials<'_>,
        id: &str,
        cacheable: bool,
    ) -> ResultOf<WhoAmIResponse> {
        let key = admin.session.as_ref().filter(|_| cacheable).map(|session| {
            let bearer = Sha256::digest(credentials.bearer.expose().as_bytes());
            let operator =
                Sha256::digest(credentials.operator.map_or("", Secret::expose).as_bytes());
            let mut hash = Sha256::new();
            hash.update(bearer);
            hash.update(operator);
            IdentityKey {
                session: session.clone(),
                tenant: admin.tenant.tenant_id.clone(),
                credential: hash.finalize().into(),
            }
        });
        if let Some(identity) = key.as_ref().and_then(|key| {
            endpoint
                .identities
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(key)
                .filter(|(at, _)| at.elapsed() < TTL)
                .map(|(_, identity)| identity.clone())
        }) {
            return Self::check_identity(identity, admin, credentials, id);
        }
        let response = self
            .send(endpoint, Call::new(WHOAMI), id, Some(credentials), false)
            .await?;
        let identity =
            Self::check_identity(self.json(response, id, None)?, admin, credentials, id)?;
        if let Some(key) = key {
            let mut cache = endpoint
                .identities
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.retain(|_, (at, _)| at.elapsed() < TTL);
            if cache.len() < 1024 {
                cache.insert(key, (Instant::now(), identity.clone()));
            }
        }
        Ok(identity)
    }

    fn check_identity(
        identity: WhoAmIResponse,
        admin: &AdminCtx,
        credentials: &Credentials<'_>,
        id: &str,
    ) -> ResultOf<WhoAmIResponse> {
        if identity.tenant != admin.tenant.tenant_id {
            return Err(refused(
                id,
                "operator_tenant_mismatch",
                "Server and Matrix resolved different tenants.",
            ));
        }
        let identity_matches = if credentials.operator.is_some() {
            admin.operator.as_ref().is_some_and(|person| {
                identity.operator
                    && identity.issuer.as_deref() == Some(person.issuer.as_str())
                    && identity.subject.as_deref() == Some(person.subject.as_str())
            })
        } else {
            !identity.operator
        };
        if (identity.auth_disabled && !admin.tenant.disabled_mode) || !identity_matches {
            return Err(refused(
                id,
                "matrix_identity_mismatch",
                "Matrix did not verify the expected identity.",
            ));
        }
        Ok(identity)
    }

    async fn perform(
        &self,
        call: Call<'_>,
        admin: &AdminCtx,
        id: &str,
        role: Option<ActionRole>,
        typed: Option<&Secret>,
    ) -> ResultOf<(Received, Option<WhoAmIResponse>)> {
        let write = role.is_some();
        Self::check_local(admin, write, id)?;
        let endpoint = self.endpoint(call.operation.plane);
        let version = self.discover(endpoint, id).await?;
        if let Err(error) = call
            .operation
            .check(&version)
            .and_then(|()| WHOAMI.check(&version))
            .and_then(|()| {
                if call.asset_review.is_some() {
                    check_reviewed_asset_apply(&version)
                } else {
                    Ok(())
                }
            })
        {
            if write && version.capabilities.is_some() {
                return Err(refused(
                    id,
                    "matrix_capability_missing",
                    "This Matrix does not advertise support for the action.",
                ));
            }
            return Err(error);
        }
        let creds = self.credentials(admin, role, typed, id)?;
        // Matrix checks the page tenant and action role on the only request
        // carrying the typed bearer. Proxy identity still uses whoami.
        if creds.expected_tenant.is_some() {
            Operation::post("", Some(TENANT_GUARD), call.operation.plane, WRITE)
                .check(&version)
                .map_err(|_| {
                    refused(id, "matrix_capability_missing",
                    "This Matrix does not advertise the tenant check required for shared actions.")
                })?;
            let response = self.send(endpoint, call, id, Some(&creds), true).await?;
            return Ok((response, None));
        }
        let identity = self.identity(endpoint, admin, &creds, id, true).await?;
        if let Some(role) = role.filter(|role| !role.granted_in(&identity.roles)) {
            return Err(refused(
                id,
                "forbidden",
                &format!(
                    "This Matrix credential does not grant the {} role.",
                    role.as_str()
                ),
            ));
        }
        let response = self.send(endpoint, call, id, Some(&creds), write).await?;
        Ok((response, Some(identity)))
    }

    fn unreachable(
        &self,
        endpoint: &Endpoint,
        id: &str,
        tls: Option<TlsReason>,
        outcome_unknown: bool,
    ) -> Error {
        Error::Unreachable {
            host: endpoint.url.host_str().unwrap_or_default().to_owned(),
            last_good: *endpoint
                .last_good
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            tls,
            request_id: id.to_owned(),
            outcome_unknown,
        }
    }

    async fn send(
        &self,
        endpoint: &Endpoint,
        call: Call<'_>,
        id: &str,
        credentials: Option<&Credentials<'_>>,
        write: bool,
    ) -> ResultOf<Received> {
        let url = endpoint
            .route(call.operation.path, call.name)
            .ok_or_else(|| failure(id))?;
        let is_post = matches!(call.operation.method, MethodKind::Post);
        let method = if is_post { Method::POST } else { Method::GET };
        let mut request = self
            .http
            .request(method, url)
            .timeout(call.operation.timeout)
            .query(call.query);
        if let Some(review) = call.asset_review {
            request = request
                .header(DECISION_ID, review.decision_id)
                .header(DECISION_REASON, review.reason)
                .header(
                    EXPECTED_ASSET_VERSION,
                    review
                        .latest
                        .map_or_else(|| "absent".to_owned(), |version| version.to_string()),
                );
        }
        if let Some(credentials) = credentials {
            let sensitive = |value: &str| {
                let mut header = HeaderValue::from_str(value).map_err(|_| failure(id))?;
                header.set_sensitive(true);
                Ok(header)
            };
            request = request.header(
                AUTHORIZATION,
                sensitive(&format!("Bearer {}", credentials.bearer.expose()))?,
            );
            if let Some(operator) = credentials.operator {
                request = request.header(OPERATOR_TOKEN, sensitive(operator.expose())?);
            }
            if let Some(session) = credentials.session_label {
                request = request.header(CONSOLE_SESSION, session);
            }
            if let Some(tenant) = credentials.expected_tenant {
                request = request.header(EXPECTED_TENANT, tenant);
            }
        }
        request = match call.body {
            Body::Empty => request,
            Body::Yaml(yaml) => request.header("content-type", "text/yaml").body(yaml),
            Body::Json(value) => request.json(&value),
        };
        let request = munarium_providers::request_context::outgoing(request, Some(id));
        let response = request.send().await.map_err(|error| {
            if error.is_builder() {
                return failure(id);
            }
            self.unreachable(
                endpoint,
                id,
                tls_reason(&error),
                write && !error.is_connect(),
            )
        })?;
        let status = response.status();
        if (write && status.is_server_error())
            || matches!(
                status,
                StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            )
        {
            return Err(self.unreachable(endpoint, id, None, write));
        }
        let body = crate::body_budget::remote(&self.memory, response, MAX_BODY)
            .await
            .map_err(|error| match error {
                // A transport failure after response headers still occurred after send.
                Some(_) if write => self.unreachable(endpoint, id, None, true),
                None if write && status.is_success() => self.unreachable(endpoint, id, None, true),
                Some(error) if error.is_timeout() => self.unreachable(endpoint, id, None, false),
                _ => failure(id),
            })?;
        if status.is_success() {
            *endpoint
                .last_good
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Utc::now());
        }
        Ok(Received { status, body })
    }

    fn json<T: DeserializeOwned>(
        &self,
        received: Received,
        id: &str,
        identity: Option<&WhoAmIResponse>,
    ) -> ResultOf<T> {
        serde_json::from_slice(&Self::success(received, id, identity)?).map_err(|_| failure(id))
    }

    fn success(
        received: Received,
        id: &str,
        identity: Option<&WhoAmIResponse>,
    ) -> ResultOf<bytes::Bytes> {
        if received.status.is_success() {
            return Ok(received.body);
        }
        if received.status.is_client_error() {
            let problem = serde_json::from_slice::<Problem>(&received.body).ok();
            let refusal = problem
                .as_ref()
                .and_then(|problem| problem.refusal.as_ref());
            let auth_refusal = matches!(
                received.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            );
            let slug = problem
                .as_ref()
                .and_then(|problem| {
                    problem
                        .problem_type
                        .strip_prefix("https://munarium.ioka.io/problems/matrix/")
                })
                .filter(|slug| !slug.is_empty());
            if refusal.is_some() || auth_refusal || slug.is_some() {
                return Err(Error::Refused {
                    from_matrix: true,
                    code: refusal
                        .map(|r| r.code.as_str())
                        .or(slug)
                        .unwrap_or(if received.status == StatusCode::UNAUTHORIZED {
                            "unauthorized"
                        } else {
                            "forbidden"
                        })
                        .to_owned(),
                    class: refusal.map(|r| r.class.clone()),
                    message: refusal
                        .map(|r| r.message.as_str())
                        .or_else(|| problem.as_ref().map(|p| p.detail.as_str()))
                        .unwrap_or("Matrix refused this credential.")
                        .to_owned(),
                    seen_as: identity
                        .map(|caller| format!("{} ({})", caller.actor, caller.roles.join(", "))),
                    request_id: id.to_owned(),
                });
            }
        }
        Err(failure(id))
    }

    async fn read<T: DeserializeOwned>(
        &self,
        call: Call<'_>,
        admin: &AdminCtx,
        id: &str,
    ) -> ResultOf<T> {
        let (response, identity) = self.perform(call, admin, id, None, None).await?;
        self.json(response, id, identity.as_ref())
    }

    async fn action<T: DeserializeOwned>(
        &self,
        call: Call<'_>,
        admin: &AdminCtx,
        id: &str,
        role: ActionRole,
        token: Option<&Secret>,
    ) -> ResultOf<T> {
        let (mut response, identity) = self.perform(call, admin, id, Some(role), token).await?;
        if let Some(token) = token.filter(|_| identity.is_none()) {
            // A remote diagnostic can contain input text. Keep the typed
            // bearer out of both decoded results and refusal fields.
            if let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(&response.body) {
                redact_echo(&mut body, token.expose());
                response.body = serde_json::to_vec(&body).map_err(|_| failure(id))?.into();
            }
        }
        self.json(response, id, identity.as_ref())
    }
}

fn redact_echo(value: &mut serde_json::Value, token: &str) {
    use serde_json::Value;
    match value {
        Value::String(text) if text.contains(token) => {
            *text = text.replace(token, "[redacted]");
        }
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| redact_echo(value, token)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|value| redact_echo(value, token)),
        _ => {}
    }
}

/// Matrix registry kinds. Each name and version is a single URL segment.
#[derive(Clone, Copy)]
pub(crate) enum AssetKind {
    DataSource,
    DocumentSource,
    Contract,
    QueryDocument,
    MetricView,
    DataView,
    Mapping,
}

#[derive(Clone, Copy)]
pub(crate) enum VerificationKind {
    Contract,
    MetricView,
    DataView,
}

#[derive(Default)]
pub(crate) struct JournalFilters<'a> {
    pub kind: Option<&'a str>,
    pub source: Option<&'a str>,
    pub asset: Option<&'a str>,
    pub refusals: bool,
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub cursor: Option<&'a str>,
}

macro_rules! reads {
    ($($name:ident: $path:literal => $ty:ident, $feature:expr, $named:tt;)*) => {
        $(
            reads!(@method $name, $path, $ty, $feature, $named);
        )*
    };
    (@method $name:ident, $path:literal, $ty:ident, $feature:expr, named) => {
        pub(crate) async fn $name(&self, admin: &AdminCtx, id: &str, name: &str, query: Query<'_>) -> ResultOf<$ty> {
            self.read(Call { name: Some(name), query, ..Call::new(Operation::get($path, $feature, Plane::Control)) }, admin, id).await
        }
    };
    (@method $name:ident, $path:literal, $ty:ident, $feature:expr, list) => {
        pub(crate) async fn $name(&self, admin: &AdminCtx, id: &str, query: Query<'_>) -> ResultOf<$ty> {
            self.read(Call { query, ..Call::new(Operation::get($path, $feature, Plane::Control)) }, admin, id).await
        }
    };
}

macro_rules! actions {
    ($($action:ident: $path:literal => $ty:ident, $feature:expr, $duration:ident, $role:ident;)*) => {
        $(
            pub(crate) async fn $action(&self, admin: &AdminCtx, id: &str, name: &str, token: Option<&Secret>) -> ResultOf<$ty> {
                self.action(
                    Call { name: Some(name), ..Call::new(Operation::post($path, $feature, Plane::Control, $duration)) },
                    admin, id, ActionRole::$role, token
                ).await
            }
        )*
    };
}

impl Client {
    reads! {
        queues: "/v1/reports/queues" => QueueReport, Some("reports"), list;
        activity: "/v1/reports/activity" => ActivityReport, Some("reports"), list;
        refusals: "/v1/reports/refusals" => RefusalReport, Some("reports"), list;
        budgets: "/v1/reports/budgets" => BudgetReport, Some("reports"), list;
        sync_runs: "/v1/reports/sync-runs" => SyncRunsReport, Some("reports"), list;
        checkpoints: "/v1/reports/checkpoints" => CheckpointsReport, Some("reports"), list;
        verifications: "/v1/reports/verifications" => VerificationsReport, Some("reports"), list;
        drift: "/v1/reports/drift" => DriftReport, Some("reports"), list;
        jobs: "/v1/jobs" => JobListResponse, Some("jobs"), list;
        job: "/v1/jobs/{id}" => JobRow, Some("jobs"), named;
        effective_config: "/v1/config/effective" => EffectiveConfigResponse, Some("config-effective"), list;
        document_status: "/v1/document-sources/{name}/status" => DocumentSourceItemStatus, None, named;
        document_pass: "/v1/document-sources/{name}/pass" => DocumentPassStatus, Some(CONDITIONAL_DECISIONS), named;
        document_skips: "/v1/document-sources/{name}/skips" => DocumentSkipPage, None, named;
        document_denials: "/v1/document-denials" => PendingDocumentDenials, None, list;
        query_document_slices: "/v1/query-documents/{name}/slices" => QueryDocumentSlices, None, named;
        promotion: "/v1/mappings/{name}/promotion" => PromotionStatus, None, named;
        gate_history: "/v1/mappings/{name}/gate-history" => GateHistory, None, named;
    }

    actions! {
        probe: "/v1/datasources/{name}/probe" => ProbeResponse, None, LONG_ACTION, Rw;
        sync: "/v1/datasources/{name}/sync" => JobAccepted, None, WRITE, Rw;
        document_sync: "/v1/document-sources/{name}/sync" => JobAccepted, None, WRITE, Rw;
        acknowledge_denial: "/v1/document-denials/{id}/acknowledge" => AcknowledgeResponse, None, WRITE, Mgmt;
        mapping_run: "/v1/mappings/{name}/run" => JobAccepted, None, WRITE, Rw;
    }

    pub(crate) async fn reset_pass(
        &self,
        admin: &AdminCtx,
        id: &str,
        name: &str,
        expected: Option<&DocumentPassStatus>,
        token: Option<&Secret>,
    ) -> ResultOf<ResetPassResponse> {
        let mut query = Vec::new();
        if let Some(pass) = expected {
            query.push(("expectedAssetRef", pass.asset_ref.as_str()));
            if let Some(enumeration) = &pass.enumeration_id {
                query.push(("expectedEnumerationId", enumeration.as_str()));
            }
        }
        self.action(
            Call {
                name: Some(name),
                query: &query,
                ..Call::new(Operation::post(
                    "/v1/document-sources/{name}/reset-pass",
                    expected.map(|_| CONDITIONAL_DECISIONS),
                    Plane::Control,
                    WRITE,
                ))
            },
            admin,
            id,
            ActionRole::Mgmt,
            token,
        )
        .await
    }

    pub(crate) async fn run_query_document(
        &self,
        admin: &AdminCtx,
        id: &str,
        name: &str,
        slice: chrono::NaiveDate,
        token: Option<&Secret>,
    ) -> ResultOf<JobAccepted> {
        self.action(
            Call {
                name: Some(name),
                body: json_body(
                    &RunSliceRequest {
                        slice: slice.to_string(),
                    },
                    id,
                )?,
                ..Call::new(QUERY_DOCUMENT_RUN)
            },
            admin,
            id,
            ActionRole::Rw,
            token,
        )
        .await
    }

    pub(crate) async fn journal(
        &self,
        admin: &AdminCtx,
        id: &str,
        filters: &JournalFilters<'_>,
    ) -> ResultOf<JournalListResponse> {
        let extended = [
            ("asset", filters.asset),
            ("from", filters.from),
            ("to", filters.to),
            ("request_id", filters.request_id),
            ("cursor", filters.cursor),
        ];
        let feature = if extended.iter().any(|(_, value)| value.is_some()) {
            Some("journal-filters")
        } else {
            filters.refusals.then_some("journal-refusals")
        };
        let query: Vec<_> = [
            ("kind", filters.kind),
            ("source", filters.source),
            ("refusals", filters.refusals.then_some("true")),
        ]
        .into_iter()
        .chain(extended)
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect();
        let result: JournalListResponse = self
            .read(
                Call {
                    query: &query,
                    ..Call::new(Operation::get("/v1/journal", feature, Plane::Control))
                },
                admin,
                id,
            )
            .await?;
        if result
            .entries
            .iter()
            .any(|entry| entry.tenant != admin.tenant.tenant_id)
        {
            return Err(refused(
                id,
                "operator_tenant_mismatch",
                "Matrix returned a journal entry from a different tenant.",
            ));
        }
        if let Some(request_id) = filters.request_id {
            if result
                .entries
                .iter()
                .any(|row| row.request_id.as_deref() != Some(request_id))
            {
                return Err(failure(id));
            }
        }
        Ok(result)
    }

    pub(crate) async fn assets(
        &self,
        admin: &AdminCtx,
        id: &str,
        kind: AssetKind,
        all_versions: bool,
    ) -> ResultOf<AssetListResponse> {
        let (list, _) = kind.paths();
        let query = [("all_versions", if all_versions { "true" } else { "false" })];
        self.read(
            Call {
                query: &query,
                ..Call::new(Operation::get(list, None, Plane::Control))
            },
            admin,
            id,
        )
        .await
    }

    pub(crate) async fn asset_yaml(
        &self,
        admin: &AdminCtx,
        id: &str,
        kind: AssetKind,
        name: &str,
    ) -> ResultOf<String> {
        let (_, detail) = kind.paths();
        let call = Call {
            name: Some(name),
            ..Call::new(Operation::get(detail, None, Plane::Control))
        };
        let (response, identity) = self.perform(call, admin, id, None, None).await?;
        String::from_utf8(Self::success(response, id, identity.as_ref())?.to_vec())
            .map_err(|_| failure(id))
    }

    pub(crate) async fn verify(
        &self,
        admin: &AdminCtx,
        id: &str,
        kind: VerificationKind,
        name: &str,
        token: Option<&Secret>,
    ) -> ResultOf<VerifyResponse> {
        let path = match kind {
            VerificationKind::Contract => "/v1/contracts/{name}/verify",
            VerificationKind::MetricView => "/v1/metricviews/{name}/verify",
            VerificationKind::DataView => "/v1/dataviews/{name}/verify",
        };
        self.action(
            Call {
                name: Some(name),
                ..Call::new(Operation::post(path, None, Plane::Query, WRITE))
            },
            admin,
            id,
            ActionRole::Rw,
            token,
        )
        .await
    }

    pub(crate) async fn introspect(
        &self,
        admin: &AdminCtx,
        id: &str,
        name: &str,
        seed: bool,
        token: Option<&Secret>,
    ) -> ResultOf<IntrospectResponse> {
        let feature = seed.then_some("author-seed");
        let query: Query<'_> = if seed { &[("draft", "contract")] } else { &[] };
        self.action(
            Call {
                name: Some(name),
                query,
                ..Call::new(Operation::post(
                    "/v1/datasources/{name}/introspect",
                    feature,
                    Plane::Control,
                    LONG_ACTION,
                ))
            },
            admin,
            id,
            ActionRole::Rw,
            token,
        )
        .await
    }

    pub(crate) async fn validate(
        &self,
        admin: &AdminCtx,
        id: &str,
        draft: String,
    ) -> ResultOf<ValidateResponse> {
        let call = Call {
            body: draft_body(draft, id)?,
            ..Call::new(Operation::post(
                "/v1/assets/validate",
                None,
                Plane::Control,
                WRITE,
            ))
        };
        self.read(call, admin, id).await
    }

    pub(crate) async fn apply(
        &self,
        admin: &AdminCtx,
        id: &str,
        draft: String,
        review: AssetApplyReview<'_>,
        token: Option<&Secret>,
    ) -> ResultOf<ApplyResponse> {
        let call = Call {
            asset_review: Some(review),
            body: draft_body(draft, id)?,
            ..Call::new(Operation::post("/v1/assets", None, Plane::Control, WRITE))
        };
        self.action(call, admin, id, ActionRole::Rw, token).await
    }

    pub(crate) async fn promote(
        &self,
        admin: &AdminCtx,
        id: &str,
        name: &str,
        request: &PromoteRequest,
        token: Option<&Secret>,
    ) -> ResultOf<PromotionStatus> {
        let call = Call {
            name: Some(name),
            body: json_body(request, id)?,
            ..Call::new(Operation::post(
                "/v1/mappings/{name}/promote",
                None,
                Plane::Control,
                WRITE,
            ))
        };
        self.action(call, admin, id, ActionRole::Rw, token).await
    }

    pub(crate) async fn demote(
        &self,
        admin: &AdminCtx,
        id: &str,
        name: &str,
        request: &DecisionRequest,
        token: Option<&Secret>,
    ) -> ResultOf<PromotionStatus> {
        let call = Call {
            name: Some(name),
            body: json_body(request, id)?,
            ..Call::new(Operation::post(
                "/v1/mappings/{name}/demote",
                None,
                Plane::Control,
                WRITE,
            ))
        };
        self.action(call, admin, id, ActionRole::Rw, token).await
    }

    pub(crate) async fn rollback(
        &self,
        admin: &AdminCtx,
        id: &str,
        name: &str,
        request: &DecisionRequest,
        token: Option<&Secret>,
    ) -> ResultOf<RollbackResponse> {
        let call = Call {
            name: Some(name),
            body: json_body(request, id)?,
            ..Call::new(Operation::post(
                "/v1/mappings/{name}/rollback",
                None,
                Plane::Control,
                WRITE,
            ))
        };
        self.action(call, admin, id, ActionRole::Rw, token).await
    }
}

pub(crate) struct AssetApplyReview<'a> {
    pub decision_id: &'a str,
    pub reason: &'a str,
    pub latest: Option<u32>,
}

/// A reviewed apply needs both an enforced precondition and a separate
/// decision ID in the Matrix journal.
pub(crate) fn check_reviewed_asset_apply(version: &VersionResponse) -> ResultOf<()> {
    let advertised = version.capabilities.as_deref().unwrap_or_default();
    for feature in [CONDITIONAL_DECISIONS, DECISION_ID_CORRELATION] {
        if !advertised.iter().any(|capability| capability == feature) {
            return Err(Error::NotSupported {
                feature,
                version: version.version.clone(),
            });
        }
    }
    Ok(())
}

impl AssetKind {
    const fn paths(self) -> (&'static str, &'static str) {
        match self {
            Self::DataSource => ("/v1/datasources", "/v1/datasources/{name}"),
            Self::DocumentSource => ("/v1/document-sources", "/v1/document-sources/{name}"),
            Self::Contract => ("/v1/contracts", "/v1/contracts/{name}"),
            Self::QueryDocument => ("/v1/query-documents", "/v1/query-documents/{name}"),
            Self::MetricView => ("/v1/metricviews", "/v1/metricviews/{name}"),
            Self::DataView => ("/v1/dataviews", "/v1/dataviews/{name}"),
            Self::Mapping => ("/v1/mappings", "/v1/mappings/{name}"),
        }
    }
}

fn draft_body(yaml: String, id: &str) -> ResultOf<Body> {
    if yaml.len() > 256 * 1024 {
        return Err(refused(
            id,
            "matrix-draft-too-large",
            "The draft exceeds 256 KiB.",
        ));
    }
    Ok(Body::Yaml(yaml))
}

fn json_body(value: &impl serde::Serialize, id: &str) -> ResultOf<Body> {
    serde_json::to_value(value)
        .map(Body::Json)
        .map_err(|_| failure(id))
}

#[cfg(test)]
mod tests;
