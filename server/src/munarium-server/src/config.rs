// SPDX-License-Identifier: Apache-2.0
//! Env-var config surface — the contract in README.md.

use crate::settings::{self, values};
use munarium_retrieval::direct::DirectSpoolLimits;

/// Queued PostgreSQL direct preparation is opt-in on builders.
pub(crate) fn direct_spool_from_env(
    machine: crate::sizing::Builder,
) -> munarium_core::Result<Option<DirectSpoolLimits>> {
    direct_spool_from_lookup(machine, |key| std::env::var(key))
}

pub(crate) fn direct_spool_from_lookup(
    machine: crate::sizing::Builder,
    lookup: impl Fn(&str) -> Result<String, std::env::VarError>,
) -> munarium_core::Result<Option<DirectSpoolLimits>> {
    use munarium_core::KernelError;
    use std::env::VarError;

    match lookup("MUNARIUM_DATASTORE_DIRECT_SPOOL").as_deref() {
        Err(VarError::NotPresent) | Ok("off") => return Ok(None),
        Ok("enabled") => {}
        _ => {
            return Err(KernelError::InvalidInput(
                "MUNARIUM_DATASTORE_DIRECT_SPOOL must be off or enabled".into(),
            ))
        }
    }

    fn number<T: std::str::FromStr>(
        lookup: &impl Fn(&str) -> Result<String, VarError>,
        key: &str,
        default: T,
    ) -> munarium_core::Result<T> {
        match lookup(key) {
            Err(VarError::NotPresent) => Ok(default),
            value => value
                .ok()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| KernelError::InvalidInput(format!("{key} must be an integer"))),
        }
    }

    const MEMORY: &str = "MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES";
    const DISK: &str = "MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES";
    let set = |key| !matches!(lookup(key), Err(VarError::NotPresent));
    let sources = machine.sources(set(MEMORY)).0;
    let mut limits = DirectSpoolLimits::new(
        number(&lookup, "MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES", sources)?,
        number(&lookup, MEMORY, machine.memory().0)?,
        number(
            &lookup,
            DISK,
            munarium_limits::Limit::BuildDisk.default_value(),
        )?,
    )?;
    if !set(DISK) {
        limits = limits.sharing_disk();
    }
    const SEAL_BYTES: &str = "MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES";
    if matches!(lookup(SEAL_BYTES), Err(VarError::NotPresent)) {
        return Ok(Some(limits));
    }
    limits
        .with_seal_bytes(number(&lookup, SEAL_BYTES, 0)?)
        .map(Some)
}

#[derive(Debug, Clone)]
pub struct Config {
    pub http_addr: String,
    /// None = listener disabled (MUNARIUM_GRPC_ADDR=disabled, the ACA fallback).
    pub grpc_addr: Option<String>,
    pub ops_addr: String,
    pub store: StoreKind,
    pub database_url: Option<String>,
    pub auth: AuthMode,
    /// Explicit platform authority profile; legacy remains the compatibility default.
    pub platform: Option<crate::platform_api::PlatformConfig>,
    /// Opt-in operator-only provider diagnostics. Paid probes use applied
    /// tenant configurations with a daily total cap instead of env defaults.
    pub managed_provider_diagnostics: bool,
    pub shutdown_grace_secs: u64,
    pub token_keys: munarium_access::CapabilityKeys,
    /// Legacy HS256 secret. Retain during a mixed-version rollout.
    pub token_secret: Option<Vec<u8>>,
    /// Default TTL for issued tokens, already within `token.ttl_seconds`.
    pub token_ttl_secs: u64,
    /// Require X-Munarium-Uid / munarium-uid on every /v1 request (the uid contract).
    /// false substitutes uid="anonymous" — the migration escape hatch.
    pub require_uid: bool,
    /// Interaction capture: bodies above this many bytes are stored as a
    /// {sha256, bytes_len} summary instead of verbatim JSON.
    pub interaction_body_max: usize,
    /// Check the access_tokens deny-list on every JWT verify (one indexed
    /// lookup). The opt-out applies only to HS256.
    pub token_revocation_check: bool,
    /// Base URL of the Munarium Matrix REST plane. None = the
    /// structured-evidence plane is not configured, and a runbook that
    /// declares data views cannot be verified or served — which the
    /// verifyDataViews step reports as a FAILURE rather than a pass. A
    /// verification step that passes when it verified nothing is the
    /// vacuously-green trap the Postgres conformance tier already fell into.
    pub matrix_base_url: Option<String>,
    pub(crate) matrix_management: crate::matrix_mgmt::Settings,
    /// Where a BROWSER reaches Matrix's own operator
    /// console, for the reciprocal link on `/admin/matrix`. Distinct from
    /// `matrix_base_url` because that one is the service-to-service address —
    /// an internal ingress or a cluster DNS name a person's browser cannot
    /// resolve. Unset, the page falls back to `<matrix_base_url>/admin`, which
    /// is right wherever the two coincide (a single-host deployment), and links nowhere
    /// when neither is set: an `<a>` to nowhere reads as a deployment that
    /// has one.
    pub matrix_admin_url: Option<String>,
    /// The outbound rule (1.6.0, S-22): `MUNARIUM_OUTBOUND_TLS` and
    /// `MUNARIUM_CA_BUNDLE_FILE`. Every Matrix and `openai-compatible` client
    /// is built under it.
    pub outbound: munarium_providers::outbound::OutboundPolicy,
    /// In-flight request ceiling per plane, per instance. At the limit new
    /// requests are refused immediately with 503 `overloaded` +
    /// `Retry-After: 1` (REST) / RESOURCE_EXHAUSTED (gRPC) instead of
    /// queueing into a latency collapse.
    pub max_concurrency: usize,
    /// Request pool per Server, including seals until startup splits the budget.
    /// Sizing also counts the heartbeat, run
    /// leases, Code Mode claims and lookups and audit export connections separately.
    pub db_max_conns: u32,
    /// Idempotency-record retention; the janitor deletes older rows.
    /// 0 disables the janitor (records kept forever).
    pub idempotency_ttl_secs: u64,
    /// How many instances share this database. >1 arms the cluster-mode
    /// config validation and divides the per-process provider rate budgets
    /// so the CLUSTER honors a configured rpm/tpm, not each instance.
    pub replica_count: u32,
    /// Staleness bound for the lazy-loaded shape/provider registries: an
    /// entry loaded longer ago than this is re-read from the table, so a
    /// config applied on another instance converges within the TTL.
    /// 0 = load-once (the single-instance behavior through v0.1.2).
    pub registry_ttl_secs: u64,
    /// Idle-session expiry (2026-08-18, the deferred half of §13 entry 11):
    /// an open session whose last turn (or creation) is older than this is
    /// stamped `expired` by the janitor sweep; further turns answer 409
    /// `session-not-open`. 0 = DISABLED (the default — sessions stay
    /// immortal unless the deployment opts into a policy).
    pub session_idle_ttl_secs: u64,
    /// How often the evidence retention janitor sweeps, in seconds. 0 disables
    /// it — which is the honest default for a deployment that has not decided
    /// its retention policy yet, because a janitor nobody configured deleting
    /// regulated data on a guessed schedule is worse than one that never runs.
    pub evidence_purge_interval_secs: u64,
    /// Per-call output-token budgets (2026-09-02) — the process defaults
    /// every tenant starts from: `MUNARIUM_MAX_TOKENS_*` over the built-ins
    /// (max_tokens_api.rs). A tenant replaces them through
    /// `POST /v1/max-tokens`; a runbook's own `maxTokens` still wins.
    pub max_tokens: munarium_api_types::MaxTokensBudgets,
    /// This instance's identity in logs and interaction rows (debugging N
    /// replicas). Resolution: MUNARIUM_INSTANCE_ID → HOSTNAME → COMPUTERNAME →
    /// a random munarium-<suffix>.
    pub instance_id: String,
    /// Where raw document bytes live.
    pub source_store: SourceStoreConfig,
    /// Optional escalation for documents local extraction cannot read.
    pub doc_intel: DocIntelConfig,
}

/// Where PDF text extraction runs (R3/B4). `Inline` is the default and is
/// exactly v1.4: `pdf-text@1` in process, extractor-set identity
/// `extract@1[docx@1,pdf-text@1]`. `Isolated` runs the same parser in a
/// resource-limited child of this binary under the identity
/// `pdf-text-isolated@1{...}`, so an index built with it is a new index that
/// must be verified and activated like any other. `Isolated` also carries how
/// builds treat the profile's refusals ([`munarium_extract::IsolatedPdfPolicy`]),
/// which is not part of the identity.
///
/// Read by [`pdf_extraction_from_env`] beside `Config::from_env` rather than
/// stored on `Config`, so the many test fixtures that build a `Config`
/// literal keep compiling unchanged and keep the v1.4 default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfExtractionConfig {
    Inline,
    Isolated(
        munarium_extract::IsolatedPdfLimits,
        munarium_extract::IsolatedPdfPolicy,
    ),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    Memory,
    Postgres,
}

/// Where raw document bytes live. `Azure` is the production default; `Pg`
/// keeps `docker compose up` and the test suite running with no Azure
/// account and no Azurite. `S3`/`Gcs`/`File` ride the object_store adapter
/// (munarium-store-objects) — topology is configured here, credentials come
/// from each cloud's ambient chain unless a static override is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceStoreConfig {
    Azure {
        account: String,
        container: String,
        auth: BlobAuthConfig,
        endpoint: Option<String>,
    },
    Pg,
    Mem,
    S3 {
        bucket: String,
        region: String,
        endpoint: Option<String>,
        force_path_style: bool,
        /// Static credentials for off-cloud tooling (MinIO, CI). None = the
        /// ambient AWS chain (env vars, web identity, instance profile).
        access_key_id: Option<String>,
        /// Already resolved through the credential seam — the secret itself.
        secret_access_key: Option<String>,
    },
    Gcs {
        bucket: String,
        /// Service-account key JSON (content, resolved through the
        /// credential seam). None = GOOGLE_APPLICATION_CREDENTIALS or the
        /// metadata server.
        service_account_json: Option<String>,
    },
    File {
        root: String,
    },
}

/// The document-intelligence escalation. `None` is the DEFAULT and is a
/// complete configuration, not a degraded one: every call to a hosted
/// analyzer costs money per page and leaves the cluster, so it is opted into
/// per environment rather than inherited by accident. See
/// docs/guides/document-intelligence.md.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocIntelConfig {
    None,
    Azure {
        endpoint: String,
        auth: DocIntelAuthConfig,
        model: String,
        max_bytes: usize,
        timeout_secs: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocIntelAuthConfig {
    ManagedIdentity { client_id: Option<String> },
    Key { key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobAuthConfig {
    /// No secret exists — the workload identity is the credential.
    ManagedIdentity { client_id: Option<String> },
    /// A container SAS resolved through the CredentialRef seam (env var or
    /// mounted file), for tooling that runs outside Azure.
    Sas { token: String },
}

/// Static-token roles accepted in `MUNARIUM_STATIC_TOKENS` /
/// `MUNARIUM_STATIC_TOKEN_FILE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaticRole {
    Rw,
    Ro,
    Mgmt,
}

impl StaticRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Ro => "ro",
            Self::Mgmt => "mgmt",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "rw" => Some(Self::Rw),
            "ro" => Some(Self::Ro),
            "mgmt" => Some(Self::Mgmt),
            _ => None,
        }
    }
}

impl std::fmt::Display for StaticRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authenticated Server principal role carried by `TenantCtx` and `grpc::Ctx`.
///
/// Static tokens carry `Rw`, `Ro`, or `Mgmt` ([`StaticRole`]). Proxy console
/// sign-on may also grant `View`, which remains distinct from `Ro` and is
/// never accepted in static-token configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerRole {
    Rw,
    Ro,
    Mgmt,
    View,
}

impl ServerRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Ro => "ro",
            Self::Mgmt => "mgmt",
            Self::View => "view",
        }
    }

    pub fn parse_persisted(raw: &str) -> Option<Self> {
        match raw {
            "rw" => Some(Self::Rw),
            "ro" => Some(Self::Ro),
            "mgmt" => Some(Self::Mgmt),
            "view" => Some(Self::View),
            _ => None,
        }
    }
}

impl From<StaticRole> for ServerRole {
    fn from(role: StaticRole) -> Self {
        match role {
            StaticRole::Rw => Self::Rw,
            StaticRole::Ro => Self::Ro,
            StaticRole::Mgmt => Self::Mgmt,
        }
    }
}

impl std::fmt::Display for ServerRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum AuthMode {
    Disabled,
    /// token -> (tenant, role)
    Static(Vec<(String, String, StaticRole)>),
}

/// The outbound rule and the Matrix data-plane address it governs (S-22).
/// With `MUNARIUM_OUTBOUND_TLS=required`, an `http://` `MUNARIUM_MATRIX_BASE_URL`
/// is a configuration error that names both settings; a CA bundle that is set
/// but missing, unreadable or empty is one too.
pub(crate) fn console_proxy_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
    sessions: &crate::console_sessions::ConsoleSessionSettings,
    outbound: &munarium_providers::outbound::OutboundPolicy,
) -> Result<Option<crate::console_sessions::ProxySignIn>, String> {
    use crate::{
        console_identity::IdentityMap, console_oidc::Verifier, console_sessions::ProxySignIn,
    };
    let get = |key: &str| {
        lookup(key)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let mode = get("MUNARIUM_CONSOLE_AUTH").unwrap_or_else(|| "token".into());
    let direct = match mode.as_str() {
        "token" | "proxy" => false,
        "oidc" => true,
        _ => return Err("MUNARIUM_CONSOLE_AUTH must be token, proxy or oidc".into()),
    };
    let proxy = mode != "token";
    let required = |key: &str| get(key).ok_or_else(|| format!("{key} is required in {mode} mode"));
    let secret_ref = get("MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF");
    if !direct && secret_ref.is_some() {
        return Err(
            "MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF requires MUNARIUM_CONSOLE_AUTH=oidc".into(),
        );
    }
    let client = if direct {
        if !sessions.sessions() {
            return Err("oidc sign-on requires MUNARIUM_CONSOLE_SESSIONS=enabled".into());
        }
        for key in [
            "MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL",
            "MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER",
        ] {
            if get(key).is_some() {
                return Err(format!(
                    "{key} is only for proxy sign-on, remove it in oidc mode"
                ));
            }
        }
        if get("MUNARIUM_CONSOLE_BOOTSTRAP").as_deref() == Some("enabled") {
            return Err("MUNARIUM_CONSOLE_BOOTSTRAP=enabled requires token sign-in".into());
        }
        let public =
            crate::listener_tls::PublicUrl::parse(&required("MUNARIUM_CONSOLE_PUBLIC_URL")?)?;
        if !public.https
            && !reqwest::Url::parse(&public.origin)
                .is_ok_and(|url| crate::console_oidc::loopback(&url))
        {
            return Err(
                "MUNARIUM_CONSOLE_PUBLIC_URL must use HTTPS except on loopback in oidc mode".into(),
            );
        }
        let secret = secret_ref
            .as_deref()
            .map(|reference| {
                resolve_secret(reference)
                    .map(crate::dashboard::Secret::new)
                    .map_err(|_| "MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF is missing or empty")
            })
            .transpose()?;
        Some(crate::console_oidc::Direct {
            redirect_uri: format!("{}{}", public.origin, crate::console_oidc::CALLBACK),
            secret,
            secret_ref,
        })
    } else {
        None
    };
    let sign_out_url = get("MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL")
        .map(|value| {
            reqwest::Url::parse(&value)
                .ok()
                .filter(|url| {
                    value.split_once("://").is_some_and(|(scheme, rest)| {
                        scheme.eq_ignore_ascii_case("https") && !rest.starts_with('/')
                    })
                        && url.scheme() == "https"
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none()
                        && !value.contains('\\')
                        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
                })
                .ok_or("MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL must be an HTTPS URL without credentials or a fragment")
        })
        .transpose()?;
    let token_sign_in = match (proxy, get("MUNARIUM_CONSOLE_TOKEN_SIGN_IN").as_deref()) {
        (_, None) => !direct,
        (true, Some("enabled")) => true,
        (true, Some("disabled")) => false,
        _ => return Err(
            "MUNARIUM_CONSOLE_TOKEN_SIGN_IN must be enabled or disabled and requires proxy mode or oidc mode"
                .into(),
        ),
    };
    if !proxy {
        return Ok(None);
    }
    if !sessions.sessions() {
        return Err("proxy sign-on requires MUNARIUM_CONSOLE_SESSIONS=enabled".into());
    }
    let header =
        get("MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER").unwrap_or_else(|| "authorization".into());
    let header: axum::http::HeaderName = header
        .parse()
        .map_err(|_| "invalid MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER")?;
    if matches!(
        header.as_str(),
        "x-forwarded-user"
            | "x-forwarded-email"
            | "x-forwarded-preferred-username"
            | "x-forwarded-groups"
            | "x-forwarded-access-token"
            | "x-auth-request-user"
            | "x-remote-user"
            | "remote-user"
            | "cookie"
    ) {
        return Err("MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER must name an ID-token header".into());
    }
    let mut verifier = Verifier::new(
        required("MUNARIUM_CONSOLE_OIDC_ISSUER")?,
        required("MUNARIUM_CONSOLE_OIDC_AUDIENCE")?,
        get("MUNARIUM_CONSOLE_OIDC_JWKS_URL"),
        outbound,
    )?;
    if direct {
        verifier.enable_direct()?;
    }
    let mapping = IdentityMap::open(required("MUNARIUM_CONSOLE_IDENTITY_MAP_FILE")?.into())?;
    Ok(Some(ProxySignIn {
        direct: client,
        verifier,
        mapping,
        header,
        token_sign_in,
        sign_out_url,
    }))
}

fn outbound_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(munarium_providers::outbound::OutboundPolicy, Option<String>), String> {
    let outbound = munarium_providers::outbound::OutboundPolicy::from_lookup(&lookup)?;
    let matrix_base_url = lookup("MUNARIUM_MATRIX_BASE_URL").filter(|v| !v.trim().is_empty());
    if let Some(url) = &matrix_base_url {
        outbound.check_target("MUNARIUM_MATRIX_BASE_URL", url)?;
    }
    Ok((outbound, matrix_base_url))
}

impl Config {
    pub(crate) fn console_bootstrap_enabled(&self) -> Result<bool, &'static str> {
        crate::console_bootstrap::enabled(
            std::env::var("MUNARIUM_CONSOLE_BOOTSTRAP").ok().as_deref(),
            &self.store,
            &self.auth,
        )
    }

    pub(crate) fn console_auth_exposed(&self) -> bool {
        let loopback = self
            .http_addr
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|addr| addr.ip().is_loopback())
            || self.http_addr.rsplit_once(':').is_some_and(|(host, port)| {
                host.eq_ignore_ascii_case("localhost") && port.parse::<u16>().is_ok()
            });
        matches!(self.auth, AuthMode::Disabled) && !loopback
    }

    pub fn from_env() -> Result<Self, String> {
        crate::metadata_filter::limits()?;
        crate::recovery_window::seconds()?;
        let store = match settings::STORE.text().as_str() {
            "postgres" => StoreKind::Postgres,
            "memory" => StoreKind::Memory,
            other => {
                return Err(format!(
                    "MUNARIUM_STORE must be postgres|memory, got '{other}'"
                ))
            }
        };
        let database_url = std::env::var("MUNARIUM_DATABASE_URL").ok();
        if store == StoreKind::Postgres && database_url.is_none() {
            return Err("MUNARIUM_STORE=postgres requires MUNARIUM_DATABASE_URL".into());
        }
        let grpc_addr = match settings::GRPC_ADDR.text() {
            s if s == "disabled" => None,
            s => Some(s),
        };
        let auth = match settings::AUTH_MODE.text().as_str() {
            "disabled" => AuthMode::Disabled,
            "static" => {
                let raw = match std::env::var("MUNARIUM_STATIC_TOKENS") {
                    Ok(v) => v,
                    Err(_) => match std::env::var("MUNARIUM_STATIC_TOKEN_FILE") {
                        Ok(path) => std::fs::read_to_string(&path)
                            .map_err(|e| format!("MUNARIUM_STATIC_TOKEN_FILE {path}: {e}"))?,
                        Err(_) if std::env::var("MUNARIUM_CONSOLE_BOOTSTRAP").as_deref() == Ok("enabled") => String::new(),
                        // Its only caller shows a certificate.
                        Err(_) if std::env::var("MUNARIUM_SERVER_ROLE").as_deref() == Ok("search") => String::new(),
                        Err(_) => {
                            return Err(
                                "MUNARIUM_AUTH_MODE=static requires MUNARIUM_STATIC_TOKENS or _FILE \
                                 (token:tenant:role,...); use MUNARIUM_AUTH_MODE=disabled to opt out"
                                    .into(),
                            )
                        }
                    },
                };
                let mut tokens = Vec::new();
                for (index, entry) in raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .enumerate()
                {
                    let parts: Vec<&str> = entry.split(':').collect();
                    if parts.len() != 3 {
                        return Err(format!(
                            "bad static token entry #{} (token:tenant:role)",
                            index + 1
                        ));
                    }
                    // The platform surface extends the role vocabulary: mgmt is the API-management
                    // layer's role (token issuance, reports, admin) — distinct
                    // from rw so a management credential cannot write the ledger.
                    let role = StaticRole::parse(parts[2]).ok_or_else(|| {
                        format!("bad static token role in entry #{} (rw|ro|mgmt)", index + 1)
                    })?;
                    tokens.push((parts[0].into(), parts[1].into(), role));
                }
                AuthMode::Static(tokens)
            }
            other => return Err(format!("MUNARIUM_AUTH_MODE must be static|disabled (oidc arrives with the deploy hardening), got '{other}'")),
        };
        let token_secret = match std::env::var("MUNARIUM_TOKEN_SECRET") {
            Ok(v) => Some(v.into_bytes()),
            Err(_) => match std::env::var("MUNARIUM_TOKEN_SECRET_FILE") {
                Ok(path) => Some(
                    std::fs::read_to_string(&path)
                        .map_err(|e| format!("MUNARIUM_TOKEN_SECRET_FILE {path}: {e}"))?
                        .trim()
                        .as_bytes()
                        .to_vec(),
                ),
                Err(_) => None,
            },
        };
        if let Some(secret) = &token_secret {
            if secret.len() < 32 {
                return Err(
                    "MUNARIUM_TOKEN_SECRET must be at least 32 bytes (HS256 key material)".into(),
                );
            }
        }
        let token_keys = match std::env::var("MUNARIUM_TOKEN_ED25519") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => std::env::var_os("MUNARIUM_TOKEN_ED25519_FILE")
                .map(|path| {
                    std::fs::read_to_string(path)
                        .map_err(|_| "cannot read MUNARIUM_TOKEN_ED25519_FILE")
                })
                .transpose()?,
            Err(_) => return Err("invalid MUNARIUM_TOKEN_ED25519".into()),
        }
        .map(|value| {
            munarium_access::CapabilityKeys::parse(&value)
                .map_err(|_| "invalid MUNARIUM_TOKEN_ED25519 key bundle")
        })
        .transpose()?
        .unwrap_or_default();
        let require_uid = values::REQUIRE_UID.read()?;
        let (outbound, matrix_base_url) = outbound_from_lookup(|k| std::env::var(k).ok())?;
        let matrix_management =
            crate::matrix_mgmt::Settings::from_lookup(&outbound, |key| std::env::var(key).ok())?;
        let matrix_admin_url = std::env::var("MUNARIUM_MATRIX_ADMIN_URL")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let token_revocation_check = values::TOKEN_REVOCATION_CHECK.read()?;
        let source_store = source_store_from_env(store)?;
        let doc_intel = doc_intel_from_env()?;
        let config = Self {
            http_addr: settings::HTTP_ADDR.text(),
            grpc_addr,
            ops_addr: settings::OPS_ADDR.text(),
            store,
            database_url,
            auth,
            platform: crate::platform_api::PlatformConfig::from_env()?,
            managed_provider_diagnostics: values::MANAGED_PROVIDER_DIAGNOSTICS.read()?,
            shutdown_grace_secs: values::SHUTDOWN_GRACE_SECS.read()?,
            token_keys,
            token_secret,
            token_ttl_secs: token_ttl_in_use(values::TOKEN_TTL_SECS.read()?),
            require_uid,
            interaction_body_max: values::INTERACTION_BODY_MAX.read()?,
            token_revocation_check,
            matrix_base_url,
            matrix_management,
            matrix_admin_url,
            outbound,
            max_concurrency: parse_max_concurrency()?,
            db_max_conns: parse_db_max_conns()?,
            idempotency_ttl_secs: values::IDEMPOTENCY_TTL_SECS.read()?,
            replica_count: parse_replica_count()?,
            registry_ttl_secs: values::REGISTRY_TTL_SECS.read()?,
            evidence_purge_interval_secs: values::EVIDENCE_PURGE_INTERVAL_SECS.read()?,
            session_idle_ttl_secs: values::SESSION_IDLE_TTL_SECS.read()?,
            max_tokens: crate::max_tokens_api::from_env()?,
            instance_id: resolve_instance_id(),
            source_store,
            doc_intel,
        };
        // Cluster-mode validation (fail closed, like everything else here):
        // more than one instance on a per-process store cannot work — the
        // instances would each hold a private world and agree on nothing.
        if config.replica_count > 1 {
            if matches!(config.store, StoreKind::Memory) {
                return Err(
                    "MUNARIUM_REPLICA_COUNT > 1 requires MUNARIUM_STORE=postgres (the memory \
                     store is per-process; a cluster of memory stores shares nothing)"
                        .into(),
                );
            }
            if matches!(config.source_store, SourceStoreConfig::Mem) {
                return Err("MUNARIUM_REPLICA_COUNT > 1 requires a shared source store \
                     (MUNARIUM_SOURCE_STORE=mem is per-process; use pg|az|s3|gcs, or file \
                     on a shared mount)"
                    .into());
            }
            if matches!(config.source_store, SourceStoreConfig::File { .. }) {
                tracing::warn!(
                    "MUNARIUM_REPLICA_COUNT > 1 with MUNARIUM_SOURCE_STORE=file: every \
                     instance must see the same MUNARIUM_FILE_ROOT (shared mount), or \
                     documents will silently exist on only one instance"
                );
            }
        }
        Ok(config)
    }
}

pub(crate) fn extraction_reuse_from_env() -> Result<bool, String> {
    extraction_reuse_from(|key| std::env::var(key))
}

fn extraction_reuse_from(
    lookup: impl FnOnce(&str) -> Result<String, std::env::VarError>,
) -> Result<bool, String> {
    match lookup("MUNARIUM_INDEX_RECIPE").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("legacy") => Ok(false),
        Ok(munarium_retrieval::REUSE_RECIPE_VERSION) => Ok(true),
        _ => Err("MUNARIUM_INDEX_RECIPE must be legacy or reuse@1".into()),
    }
}

#[cfg(test)]
mod extraction_reuse_tests {
    use super::*;

    #[test]
    fn index_recipe_enrollment_requires_explicit_reuse_version() {
        let lookup = |value: Option<&str>| {
            extraction_reuse_from(|key| {
                assert_eq!(key, "MUNARIUM_INDEX_RECIPE");
                value
                    .map(str::to_owned)
                    .ok_or(std::env::VarError::NotPresent)
            })
        };
        assert_eq!(lookup(None), Ok(false));
        assert_eq!(lookup(Some("legacy")), Ok(false));
        assert_eq!(lookup(Some("reuse@1")), Ok(true));
        assert_eq!(
            lookup(Some("reuse@2")),
            Err("MUNARIUM_INDEX_RECIPE must be legacy or reuse@1".into())
        );
    }
}

/// `MUNARIUM_SOURCE_STORE` = az | pg | mem | s3 | gcs | file.
///
/// Defaults to `pg` under the memory ledger (nothing to serve bytes from
/// otherwise) and `az` under Postgres — production posture without making
/// every local `docker compose up` reach for Azure, which the compose file
/// overrides to `pg` explicitly.
pub(crate) fn source_store_from_env(store: StoreKind) -> Result<SourceStoreConfig, String> {
    let default = match store {
        StoreKind::Postgres => "az",
        StoreKind::Memory => "mem",
    };
    match settings::SOURCE_STORE.text_or(default).as_str() {
        "pg" => Ok(SourceStoreConfig::Pg),
        "mem" => Ok(SourceStoreConfig::Mem),
        "az" => {
            // Fail closed, exactly like MUNARIUM_DATABASE_URL under
            // MUNARIUM_STORE=postgres: a missing account must not degrade to a
            // silent local-bytes fallback nobody notices until a restart.
            // 'az' is usually the DEFAULT under MUNARIUM_STORE=postgres rather
            // than something the operator typed, so the error must explain
            // both how they got here and the way out — a bare
            // "az requires an account" reads as nonsense on a laptop.
            let account = std::env::var("MUNARIUM_AZURE_STORAGE_ACCOUNT").map_err(|_| {
                "source store is 'az' (the default under MUNARIUM_STORE=postgres): set                  MUNARIUM_AZURE_STORAGE_ACCOUNT, or set MUNARIUM_SOURCE_STORE=pg to keep                  document bytes in Postgres (local/CI posture)"
                    .to_string()
            })?;
            let container = settings::AZURE_BLOB_CONTAINER.text();
            let auth = match settings::BLOB_AUTH.text().as_str() {
                "managed_identity" => BlobAuthConfig::ManagedIdentity {
                    client_id: std::env::var("MUNARIUM_AZURE_CLIENT_ID").ok(),
                },
                "sas" => {
                    let reference = std::env::var("MUNARIUM_BLOB_SAS_REF").map_err(|_| {
                        "MUNARIUM_BLOB_AUTH=sas requires MUNARIUM_BLOB_SAS_REF".to_string()
                    })?;
                    BlobAuthConfig::Sas {
                        token: resolve_secret(&reference)?,
                    }
                }
                other => {
                    return Err(format!(
                        "MUNARIUM_BLOB_AUTH must be managed_identity|sas, got '{other}'"
                    ))
                }
            };
            Ok(SourceStoreConfig::Azure {
                account,
                container,
                auth,
                endpoint: std::env::var("MUNARIUM_AZURE_BLOB_ENDPOINT").ok(),
            })
        }
        "s3" => {
            let bucket = std::env::var("MUNARIUM_S3_BUCKET").map_err(|_| {
                "source store is 's3': set MUNARIUM_S3_BUCKET, or set                  MUNARIUM_SOURCE_STORE=pg to keep document bytes in Postgres                  (local/CI posture)"
                    .to_string()
            })?;
            let endpoint = std::env::var("MUNARIUM_S3_ENDPOINT").ok();
            // SigV4 needs a region even when an S3-compatible endpoint will
            // ignore it; against real AWS a missing region is a config bug,
            // so only the endpoint case gets the conventional placeholder.
            let region = std::env::var("MUNARIUM_S3_REGION")
                .or_else(|_| std::env::var("AWS_REGION"))
                .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
                .or_else(|_| {
                    if endpoint.is_some() {
                        Ok("us-east-1".to_string())
                    } else {
                        Err(
                            "MUNARIUM_SOURCE_STORE=s3 needs a region: set MUNARIUM_S3_REGION                              (or AWS_REGION); S3-compatible endpoints may skip it because                              MUNARIUM_S3_ENDPOINT implies one"
                                .to_string(),
                        )
                    }
                })?;
            // MinIO and most S3-compatibles require bucket-in-path
            // addressing; AWS prefers virtual-hosted. Default follows the
            // endpoint, override for the exceptions (e.g. R2 works either way).
            let force_path_style = match std::env::var("MUNARIUM_S3_FORCE_PATH_STYLE") {
                Ok(v) => match v.as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    other => {
                        return Err(format!(
                            "MUNARIUM_S3_FORCE_PATH_STYLE must be true|false, got '{other}'"
                        ))
                    }
                },
                Err(_) => endpoint.is_some(),
            };
            // Half a static credential is a misconfiguration, not a signal
            // to fall back to the ambient chain — that fallback would sign
            // with whatever identity the host happens to have.
            let access_key_id = std::env::var("MUNARIUM_S3_ACCESS_KEY_ID").ok();
            let secret_ref = std::env::var("MUNARIUM_S3_SECRET_KEY_REF").ok();
            let (access_key_id, secret_access_key) = match (access_key_id, secret_ref) {
                (Some(id), Some(reference)) => (Some(id), Some(resolve_secret(&reference)?)),
                (None, None) => (None, None),
                (Some(_), None) => {
                    return Err(
                        "MUNARIUM_S3_ACCESS_KEY_ID is set without MUNARIUM_S3_SECRET_KEY_REF                          — static credentials need both, or neither for the ambient                          AWS chain"
                            .to_string(),
                    )
                }
                (None, Some(_)) => {
                    return Err(
                        "MUNARIUM_S3_SECRET_KEY_REF is set without MUNARIUM_S3_ACCESS_KEY_ID                          — static credentials need both, or neither for the ambient                          AWS chain"
                            .to_string(),
                    )
                }
            };
            Ok(SourceStoreConfig::S3 {
                bucket,
                region,
                endpoint,
                force_path_style,
                access_key_id,
                secret_access_key,
            })
        }
        "gcs" => {
            let bucket = std::env::var("MUNARIUM_GCS_BUCKET").map_err(|_| {
                "source store is 'gcs': set MUNARIUM_GCS_BUCKET, or set                  MUNARIUM_SOURCE_STORE=pg to keep document bytes in Postgres                  (local/CI posture)"
                    .to_string()
            })?;
            let service_account_json = match std::env::var("MUNARIUM_GCS_CREDENTIALS_REF") {
                Ok(reference) => Some(resolve_secret(&reference)?),
                Err(_) => None, // ambient: GOOGLE_APPLICATION_CREDENTIALS / metadata server
            };
            Ok(SourceStoreConfig::Gcs {
                bucket,
                service_account_json,
            })
        }
        "file" => {
            // No default directory on purpose: a silent /tmp fallback is
            // precisely the local-bytes surprise the az arm refuses above.
            let root = std::env::var("MUNARIUM_FILE_ROOT").map_err(|_| {
                "MUNARIUM_SOURCE_STORE=file requires MUNARIUM_FILE_ROOT (the directory                  document bytes live under)"
                    .to_string()
            })?;
            Ok(SourceStoreConfig::File { root })
        }
        other => Err(format!(
            "MUNARIUM_SOURCE_STORE must be az|pg|mem|s3|gcs|file, got '{other}'"
        )),
    }
}

/// `MUNARIUM_DOCINTEL` = none | azure. **Default: none.**
///
/// Off by default on purpose. A document-intelligence provider is a paid,
/// network-egressing dependency, and a system that quietly acquires one
/// because a default said so is a system that surprises somebody with a bill
/// or a data-residency problem. Environments that want it say so — dev and
/// std both do, in their Terraform.
fn doc_intel_from_env() -> Result<DocIntelConfig, String> {
    match settings::DOCINTEL.text().as_str() {
        "none" | "off" | "" => Ok(DocIntelConfig::None),
        "azure" => {
            // Fail closed: enabling the escalation and silently getting
            // nothing would look exactly like "this corpus has no text".
            let endpoint = std::env::var("MUNARIUM_DOCINTEL_ENDPOINT").map_err(|_| {
                "MUNARIUM_DOCINTEL=azure requires MUNARIUM_DOCINTEL_ENDPOINT".to_string()
            })?;
            let auth = match settings::DOCINTEL_AUTH.text().as_str() {
                "managed_identity" => DocIntelAuthConfig::ManagedIdentity {
                    client_id: std::env::var("MUNARIUM_AZURE_CLIENT_ID").ok(),
                },
                "key" => {
                    let reference = std::env::var("MUNARIUM_DOCINTEL_KEY_REF").map_err(|_| {
                        "MUNARIUM_DOCINTEL_AUTH=key requires MUNARIUM_DOCINTEL_KEY_REF".to_string()
                    })?;
                    DocIntelAuthConfig::Key {
                        key: resolve_secret(&reference)?,
                    }
                }
                other => {
                    return Err(format!(
                        "MUNARIUM_DOCINTEL_AUTH must be managed_identity|key, got '{other}'"
                    ))
                }
            };
            Ok(DocIntelConfig::Azure {
                endpoint,
                auth,
                model: settings::DOCINTEL_MODEL.text(),
                max_bytes: values::DOCINTEL_MAX_BYTES.read()?,
                timeout_secs: values::DOCINTEL_TIMEOUT_SECS.read()?,
            })
        }
        other => Err(format!(
            "MUNARIUM_DOCINTEL must be none|azure, got '{other}'.              Other providers plug in here — see docs/guides/document-intelligence.md"
        )),
    }
}

/// `MUNARIUM_PDF_EXTRACTION` = inline | isolated. **Default: inline.**
///
/// `inline` keeps v1.4 PDF extraction and its index identity. `isolated`
/// uses the child worker for PDFs and enables `exact@1` workbook extraction
/// on 64-bit Linux. The shared worker uses the `MUNARIUM_PDF_EXTRACTION_*`
/// settings below. The defaults are documented in
/// server/docs/design/pdf-isolation-measurements.md. The bounds and the two
/// build policies apply only under `isolated` (maintainer decision,
/// 20 November 2026).
///
/// - `MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET` = true | false.
///   **Default: false**: an over-budget document is not escalated to paid
///   document intelligence, and the refusal is logged.
/// - `MUNARIUM_PDF_EXTRACTION_DEFERRED` = skip | fail. **Default: skip**: a
///   build leaves deferred documents out and logs how many; `fail` fails the
///   build instead.
pub fn pdf_extraction_from_env() -> Result<PdfExtractionConfig, String> {
    pdf_extraction_from(|key| std::env::var(key).ok())
}

/// The parser behind [`pdf_extraction_from_env`], over any lookup, so tests
/// never mutate the process environment other tests read.
fn pdf_extraction_from(
    var: impl Fn(&str) -> Option<String>,
) -> Result<PdfExtractionConfig, String> {
    pdf_extraction_for(var, true, usize::MAX, u64::MAX)
}

pub(crate) fn pdf_extraction_for(
    var: impl Fn(&str) -> Option<String>,
    larger: bool,
    cpus: usize,
    pool: u64,
) -> Result<PdfExtractionConfig, String> {
    use munarium_extract::IsolatedPdfLimits as Limits;
    if !larger {
        return pdf_with_defaults(var, Limits::LEGACY_PROFILE, false, cpus, pool);
    }
    let proposed = proposed_pdf_extraction(&var, cpus, pool)?;
    if let PdfExtractionConfig::Isolated(limits, _) = proposed {
        let defaults = limits.defaults_for_pool(pool);
        if defaults != limits {
            // Reapply every explicit setting and size slots for the limits
            // that will actually run on this process.
            return pdf_with_defaults(var, defaults, true, cpus, pool);
        }
    }
    Ok(proposed)
}

/// Adoption must still check the larger reservation before accepting it.
pub(crate) fn proposed_pdf_extraction(
    var: impl Fn(&str) -> Option<String>,
    cpus: usize,
    pool: u64,
) -> Result<PdfExtractionConfig, String> {
    pdf_with_defaults(
        var,
        munarium_extract::IsolatedPdfLimits::DEFAULT_PROFILE,
        true,
        cpus,
        pool,
    )
}

fn pdf_with_defaults(
    var: impl Fn(&str) -> Option<String>,
    d: munarium_extract::IsolatedPdfLimits,
    auto_slots: bool,
    cpus: usize,
    pool: u64,
) -> Result<PdfExtractionConfig, String> {
    const MIB: u64 = 1024 * 1024;
    let number = |key: &str, default: u64| -> Result<u64, String> {
        match var(key) {
            None => Ok(default),
            Some(v) => v.parse().map_err(|e| format!("{key}: {e}")),
        }
    };
    let mebibytes = |key: &str, default: u64| -> Result<u64, String> {
        number(key, default / MIB)?
            .checked_mul(MIB)
            .ok_or_else(|| format!("{key} is too large"))
    };
    match var("MUNARIUM_PDF_EXTRACTION")
        .as_deref()
        .unwrap_or("inline")
    {
        "inline" | "" => Ok(PdfExtractionConfig::Inline),
        "isolated" => {
            let mut limits = munarium_extract::IsolatedPdfLimits {
                memory_bytes: mebibytes("MUNARIUM_PDF_EXTRACTION_MEMORY_MIB", d.memory_bytes)?,
                cpu_seconds: number("MUNARIUM_PDF_EXTRACTION_CPU_SECS", d.cpu_seconds)?,
                wall_clock: std::time::Duration::from_secs(number(
                    "MUNARIUM_PDF_EXTRACTION_TIMEOUT_SECS",
                    d.wall_clock.as_secs(),
                )?),
                max_output_bytes: usize::try_from(mebibytes(
                    "MUNARIUM_PDF_EXTRACTION_MAX_OUTPUT_MIB",
                    d.max_output_bytes as u64,
                )?)
                .map_err(|_| "MUNARIUM_PDF_EXTRACTION_MAX_OUTPUT_MIB is too large".to_string())?,
                max_concurrent: usize::try_from(number(
                    "MUNARIUM_PDF_EXTRACTION_CONCURRENCY",
                    d.max_concurrent as u64,
                )?)
                .map_err(|_| "MUNARIUM_PDF_EXTRACTION_CONCURRENCY is too large".to_string())?,
                queue_wait: std::time::Duration::from_secs(number(
                    "MUNARIUM_PDF_EXTRACTION_QUEUE_SECS",
                    d.queue_wait.as_secs(),
                )?),
            };
            if auto_slots && var("MUNARIUM_PDF_EXTRACTION_CONCURRENCY").is_none() {
                limits.max_concurrent = limits.worker_count(cpus, pool);
            }
            limits
                .validate()
                .map_err(|e| format!("MUNARIUM_PDF_EXTRACTION=isolated: {e}"))?;
            let escalate_over_budget = match var("MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET")
                .as_deref()
                .unwrap_or("false")
            {
                "true" | "1" => true,
                "false" | "0" | "" => false,
                other => {
                    return Err(format!(
                        "MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET must be true|false, got '{other}'"
                    ))
                }
            };
            let deferred = match var("MUNARIUM_PDF_EXTRACTION_DEFERRED")
                .as_deref()
                .unwrap_or("skip")
            {
                "skip" | "" => munarium_extract::DeferredPolicy::Skip,
                "fail" => munarium_extract::DeferredPolicy::Fail,
                other => {
                    return Err(format!(
                        "MUNARIUM_PDF_EXTRACTION_DEFERRED must be skip|fail, got '{other}'"
                    ))
                }
            };
            Ok(PdfExtractionConfig::Isolated(
                limits,
                munarium_extract::IsolatedPdfPolicy {
                    escalate_over_budget,
                    deferred,
                },
            ))
        }
        other => Err(format!(
            "MUNARIUM_PDF_EXTRACTION must be inline|isolated, got '{other}'"
        )),
    }
}

/// The same two-variant credential seam the BYOK provider keys use: an env
/// var name (Key Vault references surface as env on ACA) or a file path
/// (Secrets Store CSI mount on AKS). `file:` prefix selects the latter.
pub(crate) fn resolve_secret(reference: &str) -> Result<String, String> {
    let value = match reference.strip_prefix("file:") {
        Some(path) => {
            std::fs::read_to_string(path).map_err(|e| format!("credential file '{path}': {e}"))?
        }
        None => std::env::var(reference)
            .map_err(|_| format!("credential env var '{reference}' is not set"))?,
    };
    let value = value.trim().to_string();
    if value.is_empty() {
        return Err(format!("credential '{reference}' is empty"));
    }
    Ok(value)
}

/// MUNARIUM_DB_MAX_CONNS: sqlx pool size. The floor is 2, not 1 — the append
/// path takes a pool connection for `locked_head`'s FOR UPDATE transaction
/// while other work holds connections; a pool of 1 deadlocks writers
/// against anything else (the store-pg lib.rs locked_head note).
fn parse_db_max_conns() -> Result<u32, String> {
    let n: u32 =
        values::DB_MAX_CONNS.read_or(munarium_limits::Limit::DatabaseConnections.default_text())?;
    check_db_max_conns(n)?;
    Ok(n)
}

pub(crate) fn check_db_max_conns(n: u32) -> Result<(), String> {
    munarium_limits::Limit::DatabaseConnections.check(n.into()).map_err(|e|
        format!("MUNARIUM_DB_MAX_CONNS must be >= 2 (a pool of 1 deadlocks the append path's FOR UPDATE transaction against any concurrent work): {e}"))
}

/// A default outside the limit still starts Server, which issues tokens with
/// the nearest permitted lifetime, as earlier releases did.
fn token_ttl_in_use(asked: u64) -> u64 {
    let limit = munarium_limits::Limit::TokenTtl;
    let used = asked.clamp(limit.definition().minimum, limit.max());
    if used != asked {
        tracing::warn!(
            "MUNARIUM_TOKEN_TTL_SECS is {asked}, outside {} ({} to {}). Server uses {used}. \
             Server {} refuses to start with such a value",
            limit.definition().name,
            limit.definition().minimum,
            limit.max(),
            munarium_limits::REFUSED_FROM
        );
    }
    used
}

/// MUNARIUM_REPLICA_COUNT: how many instances share the database. 0 is a
/// config error (a cluster of zero serves nobody); 1 is the default
/// single-instance posture.
fn parse_replica_count() -> Result<u32, String> {
    let n: u32 = values::REPLICA_COUNT.read()?;
    if n == 0 {
        return Err("MUNARIUM_REPLICA_COUNT must be >= 1".into());
    }
    Ok(n)
}

/// The instance's identity for logs and interaction rows. Kubernetes and
/// compose set HOSTNAME; Windows dev boxes have COMPUTERNAME; the random
/// fallback keeps ids distinct when neither exists.
fn resolve_instance_id() -> String {
    ["MUNARIUM_INSTANCE_ID", "HOSTNAME", "COMPUTERNAME"]
        .iter()
        .find_map(|k| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| {
            let suffix = uuid::Uuid::now_v7().simple().to_string();
            format!("munarium-{}", &suffix[suffix.len() - 12..])
        })
}

/// MUNARIUM_MAX_CONCURRENCY: in-flight ceiling per plane per instance. 0 is a
/// config error, not "unlimited" — it would refuse every request, and a
/// server that starts only to shed everything is a half-started process.
fn parse_max_concurrency() -> Result<usize, String> {
    let n: usize =
        values::MAX_CONCURRENCY.read_or(munarium_limits::Limit::PlaneRequests.default_text())?;
    munarium_limits::Limit::PlaneRequests
        .check(n as u64)
        .map_err(|e| {
            format!("MUNARIUM_MAX_CONCURRENCY must be >= 1 (0 would refuse every request): {e}")
        })?;
    Ok(n)
}

#[cfg(test)]
pub(crate) fn env_test_lock() -> std::sync::MutexGuard<'static, ()> {
    // ONE lock for every test that mutates process env, across all the test
    // modules in this file — per-module locks let two modules' clear()
    // helpers race each other (found live 2026-08-17: a cluster-mode test
    // read a var another module's clear() had just removed).
    static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod token_ttl_tests {
    #[test]
    fn the_default_token_lifetime_stays_within_its_limit() {
        let most = munarium_access::MAX_TTL_SECS;
        assert_eq!(munarium_limits::Limit::TokenTtl.max(), most);
        for (asked, used) in [
            (0, 1),
            (1, 1),
            (3_600, 3_600),
            (most, most),
            (most + 1, most),
            (u64::MAX, most),
        ] {
            assert_eq!(super::token_ttl_in_use(asked), used, "{asked}");
        }
    }
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        super::env_test_lock()
    }

    #[test]
    fn defaults_to_512() {
        let _g = lock();
        std::env::remove_var("MUNARIUM_MAX_CONCURRENCY");
        assert_eq!(parse_max_concurrency().unwrap(), 512);
    }

    #[test]
    fn zero_and_junk_fail_closed() {
        let _g = lock();
        std::env::set_var("MUNARIUM_MAX_CONCURRENCY", "0");
        let err = parse_max_concurrency().expect_err("0 must be rejected");
        assert!(err.contains("MUNARIUM_MAX_CONCURRENCY"), "{err}");
        std::env::set_var("MUNARIUM_MAX_CONCURRENCY", "many");
        assert!(parse_max_concurrency().is_err());
        std::env::remove_var("MUNARIUM_MAX_CONCURRENCY");
    }
}

#[cfg(test)]
mod source_store_tests {
    use super::*;

    /// Serialize: these tests mutate process-wide env.
    fn lock() -> std::sync::MutexGuard<'static, ()> {
        super::env_test_lock()
    }

    fn clear() {
        for k in [
            "MUNARIUM_SOURCE_STORE",
            "MUNARIUM_AZURE_STORAGE_ACCOUNT",
            "MUNARIUM_AZURE_BLOB_CONTAINER",
            "MUNARIUM_BLOB_AUTH",
            "MUNARIUM_BLOB_SAS_REF",
            "MUNARIUM_AZURE_CLIENT_ID",
            "MUNARIUM_AZURE_BLOB_ENDPOINT",
            "MUNARIUM_S3_BUCKET",
            "MUNARIUM_S3_REGION",
            "MUNARIUM_S3_ENDPOINT",
            "MUNARIUM_S3_FORCE_PATH_STYLE",
            "MUNARIUM_S3_ACCESS_KEY_ID",
            "MUNARIUM_S3_SECRET_KEY_REF",
            "MUNARIUM_GCS_BUCKET",
            "MUNARIUM_GCS_CREDENTIALS_REF",
            "MUNARIUM_FILE_ROOT",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "MUNARIUM_STORE",
            "MUNARIUM_DATABASE_URL",
            "MUNARIUM_AUTH_MODE",
            "MUNARIUM_STATIC_TOKENS",
            "MUNARIUM_REPLICA_COUNT",
            "MUNARIUM_DB_MAX_CONNS",
        ] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn az_without_an_account_fails_closed() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "az");
        // Must NOT silently degrade to local bytes: a missing account is a
        // startup error, exactly like MUNARIUM_DATABASE_URL under postgres.
        let err = source_store_from_env(StoreKind::Postgres).expect_err("must fail closed");
        assert!(err.contains("MUNARIUM_AZURE_STORAGE_ACCOUNT"), "{err}");
        // The default chose 'az', not the operator — the message must say so
        // and must name the pg escape hatch, or a laptop/CI launch reads it
        // as nonsense.
        assert!(
            err.contains("default under MUNARIUM_STORE=postgres"),
            "{err}"
        );
        assert!(err.contains("MUNARIUM_SOURCE_STORE=pg"), "{err}");
        clear();
    }

    #[test]
    fn az_defaults_to_managed_identity_and_the_sources_container() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "az");
        std::env::set_var("MUNARIUM_AZURE_STORAGE_ACCOUNT", "stexampledev01");
        match source_store_from_env(StoreKind::Postgres).expect("config") {
            SourceStoreConfig::Azure {
                account,
                container,
                auth,
                ..
            } => {
                assert_eq!(account, "stexampledev01");
                assert_eq!(container, "sources");
                assert_eq!(auth, BlobAuthConfig::ManagedIdentity { client_id: None });
            }
            other => panic!("expected Azure, got {other:?}"),
        }
        clear();
    }

    #[test]
    fn sas_resolves_through_the_credential_seam() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "az");
        std::env::set_var("MUNARIUM_AZURE_STORAGE_ACCOUNT", "stexampleci01");
        std::env::set_var("MUNARIUM_BLOB_AUTH", "sas");
        // Referenced by NAME, never inlined — same contract as the BYOK keys.
        std::env::set_var("MUNARIUM_BLOB_SAS_REF", "TEST_SAS_VALUE");
        std::env::set_var("TEST_SAS_VALUE", "sv=2021&sig=abc");
        match source_store_from_env(StoreKind::Postgres).expect("config") {
            SourceStoreConfig::Azure { auth, .. } => assert_eq!(
                auth,
                BlobAuthConfig::Sas {
                    token: "sv=2021&sig=abc".into()
                }
            ),
            other => panic!("expected Azure, got {other:?}"),
        }
        // A named-but-unset reference must fail rather than run unauthenticated.
        std::env::remove_var("TEST_SAS_VALUE");
        assert!(source_store_from_env(StoreKind::Postgres).is_err());
        std::env::remove_var("TEST_SAS_VALUE");
        clear();
    }

    #[test]
    fn defaults_keep_offline_modes_working() {
        let _g = lock();
        clear();
        // Memory ledger has no pool to hold blobs.
        assert_eq!(
            source_store_from_env(StoreKind::Memory).expect("mem"),
            SourceStoreConfig::Mem
        );
        // The dev compose profile pins pg explicitly.
        std::env::set_var("MUNARIUM_SOURCE_STORE", "pg");
        assert_eq!(
            source_store_from_env(StoreKind::Postgres).expect("pg"),
            SourceStoreConfig::Pg
        );
        std::env::set_var("MUNARIUM_SOURCE_STORE", "nope");
        // The refusal must teach the full vocabulary.
        let err = source_store_from_env(StoreKind::Postgres).expect_err("unknown value");
        assert!(err.contains("az|pg|mem|s3|gcs|file"), "{err}");
        clear();
    }

    #[test]
    fn s3_without_bucket_fails_closed() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "s3");
        let err = source_store_from_env(StoreKind::Postgres).expect_err("must fail closed");
        assert!(err.contains("MUNARIUM_S3_BUCKET"), "{err}");
        assert!(err.contains("MUNARIUM_SOURCE_STORE=pg"), "{err}");
        clear();
    }

    #[test]
    fn s3_without_region_or_endpoint_fails_closed() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "s3");
        std::env::set_var("MUNARIUM_S3_BUCKET", "sources");
        let err = source_store_from_env(StoreKind::Postgres).expect_err("no region");
        assert!(err.contains("MUNARIUM_S3_REGION"), "{err}");
        clear();
    }

    #[test]
    fn s3_endpoint_defaults_path_style_and_region() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "s3");
        std::env::set_var("MUNARIUM_S3_BUCKET", "sources");
        std::env::set_var("MUNARIUM_S3_ENDPOINT", "http://127.0.0.1:9000");
        match source_store_from_env(StoreKind::Postgres).expect("config") {
            SourceStoreConfig::S3 {
                bucket,
                region,
                endpoint,
                force_path_style,
                access_key_id,
                secret_access_key,
            } => {
                assert_eq!(bucket, "sources");
                // MinIO/R2 ignore the region; the signer still needs one.
                assert_eq!(region, "us-east-1");
                assert_eq!(endpoint.as_deref(), Some("http://127.0.0.1:9000"));
                assert!(force_path_style, "endpoint implies path-style");
                assert_eq!(access_key_id, None);
                assert_eq!(secret_access_key, None);
            }
            other => panic!("expected S3, got {other:?}"),
        }
        // Against real AWS the ambient region is honored.
        std::env::remove_var("MUNARIUM_S3_ENDPOINT");
        std::env::set_var("AWS_REGION", "eu-west-1");
        match source_store_from_env(StoreKind::Postgres).expect("config") {
            SourceStoreConfig::S3 {
                region,
                force_path_style,
                ..
            } => {
                assert_eq!(region, "eu-west-1");
                assert!(!force_path_style, "no endpoint means virtual-hosted");
            }
            other => panic!("expected S3, got {other:?}"),
        }
        clear();
    }

    #[test]
    fn s3_half_a_static_credential_is_refused() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "s3");
        std::env::set_var("MUNARIUM_S3_BUCKET", "sources");
        std::env::set_var("MUNARIUM_S3_REGION", "us-east-1");
        std::env::set_var("MUNARIUM_S3_ACCESS_KEY_ID", "minioadmin");
        // An id without a secret must not silently fall back to the ambient
        // chain — that would sign as whoever the host happens to be.
        let err = source_store_from_env(StoreKind::Postgres).expect_err("half credential");
        assert!(err.contains("MUNARIUM_S3_SECRET_KEY_REF"), "{err}");
        std::env::remove_var("MUNARIUM_S3_ACCESS_KEY_ID");
        std::env::set_var("MUNARIUM_S3_SECRET_KEY_REF", "SOME_REF");
        let err = source_store_from_env(StoreKind::Postgres).expect_err("half credential");
        assert!(err.contains("MUNARIUM_S3_ACCESS_KEY_ID"), "{err}");
        clear();
    }

    #[test]
    fn s3_secret_resolves_through_the_credential_seam() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "s3");
        std::env::set_var("MUNARIUM_S3_BUCKET", "sources");
        std::env::set_var("MUNARIUM_S3_REGION", "us-east-1");
        std::env::set_var("MUNARIUM_S3_ACCESS_KEY_ID", "minioadmin");
        // Referenced by NAME, never inlined — same contract as the SAS.
        std::env::set_var("MUNARIUM_S3_SECRET_KEY_REF", "TEST_S3_SECRET");
        std::env::set_var("TEST_S3_SECRET", "minio-secret");
        match source_store_from_env(StoreKind::Postgres).expect("config") {
            SourceStoreConfig::S3 {
                access_key_id,
                secret_access_key,
                ..
            } => {
                assert_eq!(access_key_id.as_deref(), Some("minioadmin"));
                assert_eq!(secret_access_key.as_deref(), Some("minio-secret"));
            }
            other => panic!("expected S3, got {other:?}"),
        }
        // A named-but-unset reference must fail rather than run unauthenticated.
        std::env::remove_var("TEST_S3_SECRET");
        assert!(source_store_from_env(StoreKind::Postgres).is_err());
        clear();
    }

    #[test]
    fn gcs_without_bucket_fails_closed() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "gcs");
        let err = source_store_from_env(StoreKind::Postgres).expect_err("must fail closed");
        assert!(err.contains("MUNARIUM_GCS_BUCKET"), "{err}");
        assert!(err.contains("MUNARIUM_SOURCE_STORE=pg"), "{err}");
        // With a bucket, ambient credentials are a complete configuration.
        std::env::set_var("MUNARIUM_GCS_BUCKET", "munarium-sources");
        assert_eq!(
            source_store_from_env(StoreKind::Postgres).expect("config"),
            SourceStoreConfig::Gcs {
                bucket: "munarium-sources".into(),
                service_account_json: None,
            }
        );
        clear();
    }

    #[test]
    fn file_without_root_fails_closed() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_SOURCE_STORE", "file");
        // No default directory: a silent /tmp fallback is the exact failure
        // mode the az arm's fail-closed comment warns about.
        let err = source_store_from_env(StoreKind::Postgres).expect_err("must fail closed");
        assert!(err.contains("MUNARIUM_FILE_ROOT"), "{err}");
        std::env::set_var("MUNARIUM_FILE_ROOT", "/var/lib/munarium/sources");
        assert_eq!(
            source_store_from_env(StoreKind::Postgres).expect("config"),
            SourceStoreConfig::File {
                root: "/var/lib/munarium/sources".into(),
            }
        );
        clear();
    }
}

#[cfg(test)]
mod pdf_extraction_tests {
    use super::*;
    use std::collections::HashMap;

    fn parse(vars: &[(&str, &str)]) -> Result<PdfExtractionConfig, String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        pdf_extraction_from(|k| vars.get(k).cloned())
    }

    #[test]
    fn the_default_is_v14_inline_extraction() {
        assert_eq!(parse(&[]).expect("default"), PdfExtractionConfig::Inline);
        // The bounds and policies are ignored unless the profile is selected.
        for key in [
            "MUNARIUM_PDF_EXTRACTION_MEMORY_MIB",
            "MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET",
            "MUNARIUM_PDF_EXTRACTION_DEFERRED",
        ] {
            assert_eq!(
                parse(&[(key, "not a value")]).expect("inline"),
                PdfExtractionConfig::Inline
            );
        }
        assert_eq!(
            parse(&[("MUNARIUM_PDF_EXTRACTION", "inline")]).expect("inline"),
            PdfExtractionConfig::Inline
        );
    }

    #[test]
    fn upgrades_keep_worker_identity_until_adoption() {
        use munarium_extract::IsolatedPdfLimits;
        let profile = |larger, cpus, pool, override_slots: Option<&str>| {
            let PdfExtractionConfig::Isolated(profile, _) = pdf_extraction_for(
                |key| match key {
                    "MUNARIUM_PDF_EXTRACTION" => Some("isolated".into()),
                    "MUNARIUM_PDF_EXTRACTION_CONCURRENCY" => override_slots.map(String::from),
                    _ => None,
                },
                larger,
                cpus,
                pool,
            )
            .unwrap() else {
                panic!("worker disabled")
            };
            profile
        };
        let old = profile(false, 32, u64::MAX, None);
        assert_eq!(old, IsolatedPdfLimits::LEGACY_PROFILE);
        assert_eq!(
            (
                old.memory_bytes,
                old.cpu_seconds,
                old.wall_clock.as_secs(),
                old.max_output_bytes,
                old.max_concurrent
            ),
            (536870912, 30, 60, 67108864, 2)
        );
        assert_ne!(old.identity(), profile(true, 32, u64::MAX, None).identity());
        assert_eq!(profile(true, 32, u64::MAX, None).max_concurrent, 16);
        assert_eq!(profile(true, 3, u64::MAX, None).max_concurrent, 3);
        assert_eq!(
            profile(true, 32, 6 * 1024 * 1024 * 1024, None).max_concurrent,
            2
        );
        assert_eq!(
            profile(true, 32, 1024 * 1024 * 1024, None).max_concurrent,
            1
        );
        for larger in [false, true] {
            assert_eq!(profile(larger, 1, 1024, Some("64")).max_concurrent, 64);
        }
    }

    #[test]
    fn isolated_identity_tracks_the_pool_without_replacing_explicit_limits() {
        use munarium_extract::IsolatedPdfLimits as Limits;
        let full = Limits::DEFAULT_PROFILE
            .reservation(munarium_limits::Limit::UploadBytes.default_value() as usize)
            as u64;
        let profile = |pool, overrides: &[(&str, &str)]| {
            let PdfExtractionConfig::Isolated(limits, _) = pdf_extraction_for(
                |key| match key {
                    "MUNARIUM_PDF_EXTRACTION" => Some("isolated".into()),
                    _ => overrides
                        .iter()
                        .find(|(k, _)| key == *k)
                        .map(|(_, v)| v.to_string()),
                },
                true,
                4,
                pool,
            )
            .unwrap() else {
                panic!("worker disabled")
            };
            limits
        };
        assert_eq!(
            profile(full - 1, &[]).identity(),
            Limits::LEGACY_PROFILE.identity()
        );
        assert_eq!(
            profile(full, &[]).identity(),
            Limits::DEFAULT_PROFILE.identity()
        );
        assert_eq!(profile(2 << 30, &[]).max_concurrent, 2);
        let PdfExtractionConfig::Isolated(proposed, _) = proposed_pdf_extraction(
            |key| (key == "MUNARIUM_PDF_EXTRACTION").then(|| "isolated".to_owned()),
            4,
            1 << 30,
        )
        .unwrap() else {
            panic!("worker disabled")
        };
        assert_eq!(proposed.identity(), Limits::DEFAULT_PROFILE.identity());
        let explicit = profile(
            1 << 30,
            &[
                ("MUNARIUM_PDF_EXTRACTION_MEMORY_MIB", "2048"),
                ("MUNARIUM_PDF_EXTRACTION_CPU_SECS", "47"),
                ("MUNARIUM_PDF_EXTRACTION_TIMEOUT_SECS", "98"),
                ("MUNARIUM_PDF_EXTRACTION_MAX_OUTPUT_MIB", "80"),
                ("MUNARIUM_PDF_EXTRACTION_CONCURRENCY", "3"),
            ],
        );
        assert_eq!(explicit.memory_bytes, 2 << 30);
        assert_eq!(explicit.cpu_seconds, 47);
        assert_eq!(explicit.wall_clock.as_secs(), 98);
        assert_eq!(explicit.max_output_bytes, 80 << 20);
        assert_eq!(explicit.max_concurrent, 3);
    }

    #[test]
    fn isolated_uses_the_document_defaults_and_reads_overrides() {
        assert_eq!(
            parse(&[("MUNARIUM_PDF_EXTRACTION", "isolated")]).expect("isolated"),
            PdfExtractionConfig::Isolated(
                munarium_extract::IsolatedPdfLimits::DEFAULT_PROFILE,
                munarium_extract::IsolatedPdfPolicy::default()
            )
        );
        let PdfExtractionConfig::Isolated(l, _) = parse(&[
            ("MUNARIUM_PDF_EXTRACTION", "isolated"),
            ("MUNARIUM_PDF_EXTRACTION_MEMORY_MIB", "256"),
            ("MUNARIUM_PDF_EXTRACTION_CPU_SECS", "5"),
            ("MUNARIUM_PDF_EXTRACTION_TIMEOUT_SECS", "12"),
            ("MUNARIUM_PDF_EXTRACTION_MAX_OUTPUT_MIB", "8"),
            ("MUNARIUM_PDF_EXTRACTION_CONCURRENCY", "1"),
            ("MUNARIUM_PDF_EXTRACTION_QUEUE_SECS", "0"),
        ])
        .expect("isolated") else {
            panic!("isolated expected");
        };
        assert_eq!(l.memory_bytes, 256 * 1024 * 1024);
        assert_eq!(l.cpu_seconds, 5);
        assert_eq!(l.wall_clock, std::time::Duration::from_secs(12));
        assert_eq!(l.max_output_bytes, 8 * 1024 * 1024);
        assert_eq!(l.max_concurrent, 1);
        assert_eq!(l.queue_wait, std::time::Duration::ZERO);
    }

    /// Maintainer decision (20 November 2026): no over-budget escalation and
    /// skipped deferred documents unless configured otherwise.
    #[test]
    fn isolated_policies_default_to_no_escalation_and_skip() {
        let policy = |vars: &[(&str, &str)]| {
            let mut all = vec![("MUNARIUM_PDF_EXTRACTION", "isolated")];
            all.extend_from_slice(vars);
            match parse(&all).expect("isolated") {
                PdfExtractionConfig::Isolated(_, p) => p,
                other => panic!("isolated expected, got {other:?}"),
            }
        };
        let default = policy(&[]);
        assert!(!default.escalate_over_budget);
        assert_eq!(default.deferred, munarium_extract::DeferredPolicy::Skip);
        let set = policy(&[
            ("MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET", "true"),
            ("MUNARIUM_PDF_EXTRACTION_DEFERRED", "fail"),
        ]);
        assert!(set.escalate_over_budget);
        assert_eq!(set.deferred, munarium_extract::DeferredPolicy::Fail);
        let explicit = policy(&[
            ("MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET", "false"),
            ("MUNARIUM_PDF_EXTRACTION_DEFERRED", "skip"),
        ]);
        assert_eq!(explicit, default);
        for (key, bad) in [
            ("MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET", "yes"),
            ("MUNARIUM_PDF_EXTRACTION_DEFERRED", "retry"),
        ] {
            let err = parse(&[("MUNARIUM_PDF_EXTRACTION", "isolated"), (key, bad)])
                .expect_err("invalid policy");
            assert!(err.contains(key), "{err}");
        }
    }

    #[test]
    fn invalid_settings_fail_closed() {
        assert!(parse(&[("MUNARIUM_PDF_EXTRACTION", "sandbox")]).is_err());
        let err = parse(&[
            ("MUNARIUM_PDF_EXTRACTION", "isolated"),
            ("MUNARIUM_PDF_EXTRACTION_CPU_SECS", "0"),
        ])
        .expect_err("zero CPU");
        assert!(err.contains("CPU"), "{err}");
        assert!(parse(&[
            ("MUNARIUM_PDF_EXTRACTION", "isolated"),
            ("MUNARIUM_PDF_EXTRACTION_CONCURRENCY", "0"),
        ])
        .is_err());
        assert!(parse(&[
            ("MUNARIUM_PDF_EXTRACTION", "isolated"),
            ("MUNARIUM_PDF_EXTRACTION_MEMORY_MIB", "lots"),
        ])
        .is_err());
        assert!(parse(&[
            ("MUNARIUM_PDF_EXTRACTION", "isolated"),
            ("MUNARIUM_PDF_EXTRACTION_MEMORY_MIB", "18446744073709551615"),
        ])
        .is_err());
    }
}

#[cfg(test)]
mod doc_intel_tests {
    use super::*;

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        super::env_test_lock()
    }

    fn clear() {
        for k in [
            "MUNARIUM_DOCINTEL",
            "MUNARIUM_DOCINTEL_ENDPOINT",
            "MUNARIUM_DOCINTEL_AUTH",
            "MUNARIUM_DOCINTEL_KEY_REF",
            "MUNARIUM_DOCINTEL_MODEL",
            "MUNARIUM_DOCINTEL_MAX_BYTES",
            "MUNARIUM_DOCINTEL_TIMEOUT_SECS",
        ] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn the_default_is_off() {
        let _g = lock();
        clear();
        // A paid, network-egressing dependency must never be acquired by
        // default. This is the assertion that keeps that true.
        assert_eq!(doc_intel_from_env().expect("default"), DocIntelConfig::None);
        clear();
    }

    #[test]
    fn azure_without_an_endpoint_fails_closed() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_DOCINTEL", "azure");
        // Enabling it and silently getting nothing would look exactly like
        // "this corpus has no text" — the failure mode hardest to notice.
        let err = doc_intel_from_env().expect_err("must fail closed");
        assert!(err.contains("MUNARIUM_DOCINTEL_ENDPOINT"), "{err}");
        clear();
    }

    #[test]
    fn azure_defaults_to_managed_identity_and_the_read_model() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_DOCINTEL", "azure");
        std::env::set_var("MUNARIUM_DOCINTEL_ENDPOINT", "https://di.example.net");
        match doc_intel_from_env().expect("config") {
            DocIntelConfig::Azure {
                endpoint,
                auth,
                model,
                timeout_secs,
                ..
            } => {
                assert_eq!(endpoint, "https://di.example.net");
                assert_eq!(model, "prebuilt-read");
                assert_eq!(timeout_secs, 180);
                assert_eq!(
                    auth,
                    DocIntelAuthConfig::ManagedIdentity { client_id: None }
                );
            }
            other => panic!("expected Azure, got {other:?}"),
        }
        clear();
    }

    #[test]
    fn the_key_path_resolves_through_the_credential_seam() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_DOCINTEL", "azure");
        std::env::set_var("MUNARIUM_DOCINTEL_ENDPOINT", "https://di.example.net");
        std::env::set_var("MUNARIUM_DOCINTEL_AUTH", "key");
        std::env::set_var("MUNARIUM_DOCINTEL_KEY_REF", "TEST_DI_KEY");
        std::env::set_var("TEST_DI_KEY", "abc123");
        match doc_intel_from_env().expect("config") {
            DocIntelConfig::Azure { auth, .. } => assert_eq!(
                auth,
                DocIntelAuthConfig::Key {
                    key: "abc123".into()
                }
            ),
            other => panic!("expected Azure, got {other:?}"),
        }
        // A named-but-unset reference must fail rather than run unauthenticated.
        std::env::remove_var("TEST_DI_KEY");
        assert!(doc_intel_from_env().is_err());
        clear();
    }

    #[test]
    fn an_unknown_provider_points_at_the_extension_guide() {
        let _g = lock();
        clear();
        std::env::set_var("MUNARIUM_DOCINTEL", "textract");
        let err = doc_intel_from_env().expect_err("unknown");
        assert!(err.contains("document-intelligence.md"), "{err}");
        clear();
    }

    // ---- cluster-mode validation (MUNARIUM_REPLICA_COUNT > 1) ----------------
    // These exercise the full Config::from_env under the shared env lock.
    // This module's clear() covers only docintel vars, so the cluster vars
    // get their own explicit sweep at start AND end (a leaked MUNARIUM_STORE
    // made the sibling test flaky — found live 2026-08-17).

    fn clear_cluster_vars() {
        for k in [
            "MUNARIUM_STORE",
            "MUNARIUM_DATABASE_URL",
            "MUNARIUM_SOURCE_STORE",
            "MUNARIUM_AUTH_MODE",
            "MUNARIUM_STATIC_TOKENS",
            "MUNARIUM_REPLICA_COUNT",
            "MUNARIUM_DB_MAX_CONNS",
        ] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn cluster_mode_rejects_the_memory_store() {
        let _g = lock();
        clear_cluster_vars();
        std::env::set_var("MUNARIUM_AUTH_MODE", "disabled");
        std::env::set_var("MUNARIUM_REPLICA_COUNT", "2");
        let err = Config::from_env().expect_err("memory store must be rejected");
        assert!(err.contains("MUNARIUM_STORE=postgres"), "{err}");
        clear_cluster_vars();
    }

    #[test]
    fn cluster_mode_rejects_the_mem_source_store_and_accepts_pg() {
        let _g = lock();
        clear_cluster_vars();
        std::env::set_var("MUNARIUM_AUTH_MODE", "disabled");
        std::env::set_var("MUNARIUM_REPLICA_COUNT", "2");
        std::env::set_var("MUNARIUM_STORE", "postgres");
        std::env::set_var("MUNARIUM_DATABASE_URL", "postgres://x/y");
        std::env::set_var("MUNARIUM_SOURCE_STORE", "mem");
        let err = Config::from_env().expect_err("mem source store must be rejected");
        assert!(err.contains("shared source store"), "{err}");
        std::env::set_var("MUNARIUM_SOURCE_STORE", "pg");
        let cfg = Config::from_env().expect("postgres+pg is a valid cluster config");
        assert_eq!(cfg.replica_count, 2);
        assert!(!cfg.instance_id.is_empty());
        clear_cluster_vars();
    }

    #[test]
    fn pool_and_replica_floors_fail_closed() {
        let _g = lock();
        clear_cluster_vars();
        std::env::set_var("MUNARIUM_DB_MAX_CONNS", "1");
        let err = parse_db_max_conns().expect_err("pool of 1 must be rejected");
        assert!(err.contains("deadlocks"), "{err}");
        std::env::set_var("MUNARIUM_DB_MAX_CONNS", "10");
        assert_eq!(parse_db_max_conns().unwrap(), 10);
        std::env::set_var("MUNARIUM_REPLICA_COUNT", "0");
        assert!(parse_replica_count().is_err());
        clear_cluster_vars();
    }
}

#[cfg(test)]
mod direct_spool_tests {
    use super::*;

    const MODE: &str = "MUNARIUM_DATASTORE_DIRECT_SPOOL";
    const SOURCES: &str = "MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES";
    const PREPARATION: &str = "MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES";
    const QUOTA: &str = "MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES";
    const SEAL: &str = "MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES";

    const GIB: u64 = 1 << 30;

    fn lookup(settings: &[(&str, &str)]) -> munarium_core::Result<Option<DirectSpoolLimits>> {
        on((1, GIB / 2), settings)
    }

    fn on(
        (processors, memory): (u32, u64),
        settings: &[(&str, &str)],
    ) -> munarium_core::Result<Option<DirectSpoolLimits>> {
        let machine = crate::sizing::Builder { processors, memory };
        direct_spool_from_lookup(machine, |key| {
            settings
                .iter()
                .find_map(|&(k, v)| (k == key).then(|| v.to_owned()))
                .ok_or(std::env::VarError::NotPresent)
        })
    }

    #[test]
    fn defaults_off_and_explicit_enablement_has_default_limits() {
        assert_eq!(lookup(&[]).unwrap(), None);
        assert_eq!(lookup(&[(MODE, "off"), (SOURCES, "unused")]).unwrap(), None);
        assert_eq!(
            lookup(&[(MODE, "enabled")]).unwrap(),
            Some(
                DirectSpoolLimits::new(2, 256 * 1024 * 1024, 8 * GIB)
                    .unwrap()
                    .sharing_disk()
            )
        );
        assert!(lookup(&[(MODE, "automatic")])
            .unwrap_err()
            .to_string()
            .contains(MODE));
    }

    /// The machine decides only what the deployer left open. A source keeps
    /// at least the room it always had, so each document still fits.
    #[test]
    fn build_defaults_follow_the_machine() {
        let bounds = |machine, settings: &[(&str, &str)]| {
            let all = [&[(MODE, "enabled")], settings].concat();
            on(machine, &all).unwrap().unwrap().bounds()
        };
        let small = (1, GIB / 8);
        let large = (16, 8 * GIB);
        assert_eq!(bounds(small, &[]), (1, 128 << 20, 8 * GIB));
        assert_eq!(bounds(large, &[]), (8, 1 << 30, 8 * GIB));
        assert_eq!(bounds((4, 8 * GIB), &[]), (4, 1 << 30, 8 * GIB));
        let memory = [(PREPARATION, "536870912")];
        assert_eq!(bounds(large, &memory), (2, 512 << 20, 8 * GIB));
        let sources = [(SOURCES, "3"), (QUOTA, "7")];
        assert_eq!(bounds(large, &sources), (3, 1 << 30, 7));
    }

    #[test]
    fn enabled_spool_refuses_non_integers_and_out_of_range_limits() {
        for key in [SOURCES, PREPARATION, QUOTA, SEAL] {
            let err = lookup(&[(MODE, "enabled"), (key, "1.5")]).unwrap_err();
            assert!(err.to_string().contains(key));
        }
        for (key, value) in [
            (SOURCES, "0"),
            (SOURCES, "33"),
            (PREPARATION, "8191"),
            (PREPARATION, "1073741825"),
            (QUOTA, "0"),
            (SEAL, "0"),
        ] {
            assert!(
                lookup(&[(MODE, "enabled"), (key, value)]).is_err(),
                "{key}={value}"
            );
        }
        let minimum = lookup(&[
            (MODE, "enabled"),
            (SOURCES, "1"),
            (PREPARATION, "4096"),
            (QUOTA, "1"),
        ])
        .unwrap();
        assert_eq!(minimum, Some(DirectSpoolLimits::new(1, 4096, 1).unwrap()));
    }

    #[test]
    fn bounded_seal_requires_the_preparation_spool_and_a_positive_cap() {
        assert_eq!(lookup(&[(SEAL, "1000000")]).unwrap(), None);
        assert_eq!(
            lookup(&[(MODE, "enabled"), (SEAL, "1000000")]).unwrap(),
            Some(
                DirectSpoolLimits::new(2, 256 * 1024 * 1024, 8 * GIB)
                    .unwrap()
                    .sharing_disk()
                    .with_seal_bytes(1_000_000)
                    .unwrap()
            ),
        );
    }
}

#[cfg(test)]
mod outbound_tests {
    use super::outbound_from_lookup;

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// With no new setting, an https:// Matrix is accepted as in 1.5.3.
    #[test]
    fn an_https_matrix_url_needs_no_new_setting() {
        let (policy, url) = outbound_from_lookup(lookup(&[(
            "MUNARIUM_MATRIX_BASE_URL",
            "https://matrix:8180",
        )]))
        .unwrap();
        assert!(!policy.allows_plaintext());
        assert_eq!(url.as_deref(), Some("https://matrix:8180"));
        let (_, url) = outbound_from_lookup(lookup(&[])).unwrap();
        assert!(url.is_none());
    }

    /// The startup refusal: `Config::from_env` returns it and `main` exits
    /// with status 2. The message names the setting and the opt-out.
    #[test]
    fn a_plain_http_matrix_url_stops_startup_unless_optional() {
        let err = outbound_from_lookup(lookup(&[(
            "MUNARIUM_MATRIX_BASE_URL",
            "http://matrix:8180",
        )]))
        .unwrap_err();
        assert!(err.contains("MUNARIUM_MATRIX_BASE_URL"), "{err}");
        assert!(err.contains("MUNARIUM_OUTBOUND_TLS=optional"), "{err}");

        let (policy, url) = outbound_from_lookup(lookup(&[
            ("MUNARIUM_MATRIX_BASE_URL", "http://matrix:8180"),
            ("MUNARIUM_OUTBOUND_TLS", "optional"),
        ]))
        .unwrap();
        assert!(policy.allows_plaintext());
        assert_eq!(url.as_deref(), Some("http://matrix:8180"));
    }

    #[test]
    fn a_missing_bundle_or_unknown_value_stops_startup() {
        let err = outbound_from_lookup(lookup(&[(
            "MUNARIUM_CA_BUNDLE_FILE",
            "/nonexistent/s22/ca-bundle.pem",
        )]))
        .unwrap_err();
        assert!(err.contains("MUNARIUM_CA_BUNDLE_FILE"), "{err}");
        let err =
            outbound_from_lookup(lookup(&[("MUNARIUM_OUTBOUND_TLS", "disabled")])).unwrap_err();
        assert!(err.contains("MUNARIUM_OUTBOUND_TLS"), "{err}");
    }
}

#[cfg(test)]
mod role_and_core_parsing_pin_tests {
    use super::*;
    use crate::state::{Principal, TenantCtx};

    #[test]
    fn role_enums_preserve_accepted_spellings_and_access_rules() {
        assert_eq!(StaticRole::parse("rw"), Some(StaticRole::Rw));
        assert_eq!(StaticRole::parse("ro"), Some(StaticRole::Ro));
        assert_eq!(StaticRole::parse("mgmt"), Some(StaticRole::Mgmt));
        for bad in ["", "RW", " rw", "rw ", "view", "admin"] {
            assert_eq!(StaticRole::parse(bad), None, "{bad:?}");
        }

        assert_eq!(ServerRole::parse_persisted("rw"), Some(ServerRole::Rw));
        assert_eq!(ServerRole::parse_persisted("ro"), Some(ServerRole::Ro));
        assert_eq!(ServerRole::parse_persisted("mgmt"), Some(ServerRole::Mgmt));
        assert_eq!(ServerRole::parse_persisted("view"), Some(ServerRole::View));
        for bad in ["", "VIEW", "MGMT", "admin"] {
            assert_eq!(ServerRole::parse_persisted(bad), None, "{bad:?}");
        }

        let ctx = |role, disabled_mode| TenantCtx {
            tenant_id: "t".into(),
            role,
            disabled_mode,
        };
        assert!(ctx(ServerRole::Rw, false).require_rw().is_ok());
        assert!(ctx(ServerRole::Rw, false).require_mgmt().is_err());
        assert!(ctx(ServerRole::Rw, true).require_mgmt().is_ok());

        assert!(ctx(ServerRole::Ro, false).require_rw().is_err());
        assert!(ctx(ServerRole::Ro, false).require_mgmt().is_err());

        assert!(ctx(ServerRole::Mgmt, false).require_rw().is_err());
        assert!(ctx(ServerRole::Mgmt, false).require_mgmt().is_ok());

        // Proxy View stays distinct from Ro and is refused on both control and data planes.
        let view = ctx(ServerRole::View, false);
        assert!(view.require_rw().is_err());
        assert!(view.require_mgmt().is_err());
        let view_err = Principal::Static(view).access_ctx("u").unwrap_err();
        assert!(view_err.to_string().contains("role 'view'"), "{view_err}");

        let ro_access = Principal::Static(ctx(ServerRole::Ro, false))
            .access_ctx("u")
            .unwrap();
        assert_eq!(ro_access.scopes, vec![munarium_access::SCOPE_QUERY]);
        assert!(Principal::Static(ctx(ServerRole::Mgmt, false))
            .access_ctx("u")
            .is_err());
    }

    struct EnvSnapshot(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvSnapshot {
        fn capture(keys: &[&'static str]) -> Self {
            let saved = keys.iter().map(|&k| (k, std::env::var_os(k))).collect();
            for &k in keys {
                std::env::remove_var(k);
            }
            Self(saved)
        }
    }

    impl Drop for EnvSnapshot {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    const CORE_PIN_KEYS: &[&str] = &[
        "MUNARIUM_STORE",
        "MUNARIUM_DATABASE_URL",
        "MUNARIUM_HTTP_ADDR",
        "MUNARIUM_GRPC_ADDR",
        "MUNARIUM_OPS_ADDR",
        "MUNARIUM_AUTH_MODE",
        "MUNARIUM_STATIC_TOKENS",
        "MUNARIUM_STATIC_TOKEN_FILE",
        "MUNARIUM_CONSOLE_BOOTSTRAP",
        "MUNARIUM_TOKEN_ED25519",
        "MUNARIUM_TOKEN_ED25519_FILE",
        "MUNARIUM_TOKEN_SECRET",
        "MUNARIUM_TOKEN_SECRET_FILE",
        "MUNARIUM_REQUIRE_UID",
        "MUNARIUM_TOKEN_REVOCATION_CHECK",
        "MUNARIUM_MANAGED_PROVIDER_DIAGNOSTICS",
        "MUNARIUM_SHUTDOWN_GRACE_SECS",
        "MUNARIUM_TOKEN_TTL_SECS",
        "MUNARIUM_INTERACTION_BODY_MAX",
        "MUNARIUM_MAX_CONCURRENCY",
        "MUNARIUM_DB_MAX_CONNS",
        "MUNARIUM_IDEMPOTENCY_TTL_SECS",
        "MUNARIUM_REPLICA_COUNT",
        "MUNARIUM_REGISTRY_TTL_SECS",
        "MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS",
        "MUNARIUM_SESSION_IDLE_TTL_SECS",
        "MUNARIUM_SOURCE_STORE",
        "MUNARIUM_DOCINTEL",
        "MUNARIUM_OUTBOUND_TLS",
        "MUNARIUM_CA_BUNDLE_FILE",
        "MUNARIUM_MATRIX_BASE_URL",
        "MUNARIUM_MATRIX_CONTROL_URL",
        "MUNARIUM_MATRIX_CONSOLE_TOKEN_REF",
        "MUNARIUM_CONSOLE_MATRIX_SHARED",
        "MUNARIUM_MATRIX_ADMIN_URL",
        "MUNARIUM_INSTANCE_ID",
        "MUNARIUM_MAX_TOKENS_TURN_COMPLETION",
        "MUNARIUM_MAX_TOKENS_QUERY_EXPANSION",
        "MUNARIUM_MAX_TOKENS_COMPLETE_DEFAULT",
        "MUNARIUM_MAX_TOKENS_HEALTHAI_PROBE",
        "MUNARIUM_MAX_TOKENS_HIERARCHY_CLASSIFIER",
        "MUNARIUM_MAX_TOKENS_HIERARCHY_INTENT",
        "MUNARIUM_MAX_TOKENS_RUNBOOK_ADVISORY",
        "MUNARIUM_MAX_TOKENS_AUTHORING_ASSIST",
        "MUNARIUM_AUTHORITY_PROFILE",
        "MUNARIUM_PLATFORM_CONFIG_FILE",
    ];

    /// Pin original absent, empty, and malformed parsing for core `Config::from_env`
    /// settings before migrating them to the typed settings registry.
    #[test]
    fn core_config_pins_absent_empty_and_malformed_parsing() {
        let _g = super::env_test_lock();
        let _snap = EnvSnapshot::capture(CORE_PIN_KEYS);

        // Baseline: absent MUNARIUM_STORE defaults to memory, AUTH_MODE defaults to static
        // (and fails when static tokens are absent).
        let err = Config::from_env().unwrap_err();
        assert!(err.contains("MUNARIUM_AUTH_MODE=static"), "{err}");

        // With auth disabled, absent settings take their documented code defaults.
        std::env::set_var("MUNARIUM_AUTH_MODE", "disabled");
        let cfg = Config::from_env().expect("defaults with disabled auth");
        assert_eq!(cfg.store, StoreKind::Memory);
        assert_eq!(cfg.http_addr, "0.0.0.0:8080");
        assert_eq!(cfg.grpc_addr.as_deref(), Some("0.0.0.0:50051"));
        assert_eq!(cfg.ops_addr, "0.0.0.0:9090");
        assert_eq!(cfg.shutdown_grace_secs, 20);
        assert_eq!(cfg.token_ttl_secs, 3600);
        assert!(cfg.require_uid);
        assert_eq!(cfg.interaction_body_max, 32768);
        assert!(cfg.token_revocation_check);
        assert!(!cfg.managed_provider_diagnostics);
        assert_eq!(cfg.max_concurrency, 512);
        assert_eq!(cfg.db_max_conns, 10);
        assert_eq!(cfg.idempotency_ttl_secs, 86400);
        assert_eq!(cfg.replica_count, 1);
        assert_eq!(cfg.registry_ttl_secs, 15);
        assert_eq!(cfg.evidence_purge_interval_secs, 0);
        assert_eq!(cfg.session_idle_ttl_secs, 0);
        assert_eq!(cfg.matrix_base_url, None);
        assert_eq!(cfg.matrix_admin_url, None);

        // GRPC_ADDR="disabled" turns off gRPC; empty string stays Some("").
        std::env::set_var("MUNARIUM_GRPC_ADDR", "disabled");
        assert_eq!(Config::from_env().unwrap().grpc_addr, None);
        std::env::set_var("MUNARIUM_GRPC_ADDR", "");
        assert_eq!(Config::from_env().unwrap().grpc_addr.as_deref(), Some(""));
        std::env::remove_var("MUNARIUM_GRPC_ADDR");

        // MATRIX_ADMIN_URL trims empty/whitespace to None.
        std::env::set_var("MUNARIUM_MATRIX_ADMIN_URL", "   ");
        assert_eq!(Config::from_env().unwrap().matrix_admin_url, None);
        std::env::remove_var("MUNARIUM_MATRIX_ADMIN_URL");

        // Boolean flags accept true/1/false/0 and reject empty and malformed values.
        for key in [
            "MUNARIUM_REQUIRE_UID",
            "MUNARIUM_TOKEN_REVOCATION_CHECK",
            "MUNARIUM_MANAGED_PROVIDER_DIAGNOSTICS",
        ] {
            for ok in ["true", "1", "false", "0"] {
                std::env::set_var(key, ok);
                assert!(Config::from_env().is_ok(), "{key}={ok}");
            }
            for bad in ["", "yes", "TRUE"] {
                std::env::set_var(key, bad);
                let err = Config::from_env().unwrap_err();
                assert!(err.contains(key), "{key}={bad:?}: {err}");
            }
            std::env::remove_var(key);
        }

        // Numeric settings reject empty and non-numeric strings.
        for key in [
            "MUNARIUM_SHUTDOWN_GRACE_SECS",
            "MUNARIUM_TOKEN_TTL_SECS",
            "MUNARIUM_INTERACTION_BODY_MAX",
            "MUNARIUM_MAX_CONCURRENCY",
            "MUNARIUM_DB_MAX_CONNS",
            "MUNARIUM_IDEMPOTENCY_TTL_SECS",
            "MUNARIUM_REPLICA_COUNT",
            "MUNARIUM_REGISTRY_TTL_SECS",
            "MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS",
            "MUNARIUM_SESSION_IDLE_TTL_SECS",
        ] {
            for bad in ["", "not-a-number", "-1"] {
                std::env::set_var(key, bad);
                let err = Config::from_env().unwrap_err();
                assert!(err.contains(key), "{key}={bad:?}: {err}");
            }
            std::env::remove_var(key);
        }

        // MUNARIUM_STORE rejects empty and unknown values; postgres requires DATABASE_URL.
        for bad in ["", "sqlite"] {
            std::env::set_var("MUNARIUM_STORE", bad);
            let err = Config::from_env().unwrap_err();
            assert!(err.contains("MUNARIUM_STORE"), "{bad:?}: {err}");
        }
        std::env::set_var("MUNARIUM_STORE", "postgres");
        assert!(Config::from_env()
            .unwrap_err()
            .contains("MUNARIUM_DATABASE_URL"));
        // Empty DATABASE_URL is Some("") (passes presence check in Config::from_env).
        std::env::set_var("MUNARIUM_DATABASE_URL", "");
        std::env::set_var("MUNARIUM_SOURCE_STORE", "pg");
        assert_eq!(
            Config::from_env().unwrap().database_url.as_deref(),
            Some("")
        );
        std::env::remove_var("MUNARIUM_DATABASE_URL");
        std::env::remove_var("MUNARIUM_SOURCE_STORE");
        std::env::remove_var("MUNARIUM_STORE");

        // MUNARIUM_AUTH_MODE rejects empty and unknown values.
        for bad in ["", "oidc"] {
            std::env::set_var("MUNARIUM_AUTH_MODE", bad);
            let err = Config::from_env().unwrap_err();
            assert!(err.contains("MUNARIUM_AUTH_MODE"), "{bad:?}: {err}");
        }
        std::env::set_var("MUNARIUM_AUTH_MODE", "disabled");

        // MUNARIUM_TOKEN_SECRET empty fails the 32-byte floor.
        std::env::set_var("MUNARIUM_TOKEN_SECRET", "");
        assert!(Config::from_env()
            .unwrap_err()
            .contains("MUNARIUM_TOKEN_SECRET must be at least 32 bytes"));
        std::env::remove_var("MUNARIUM_TOKEN_SECRET");

        // MUNARIUM_DOCINTEL accepts empty string as DocIntelConfig::None.
        std::env::set_var("MUNARIUM_DOCINTEL", "");
        assert_eq!(Config::from_env().unwrap().doc_intel, DocIntelConfig::None);
        std::env::remove_var("MUNARIUM_DOCINTEL");
    }

    #[test]
    fn listener_and_adapter_inputs_keep_their_existing_parsing() {
        let _lock = super::env_test_lock();
        let _core = EnvSnapshot::capture(CORE_PIN_KEYS);
        let _adapters = EnvSnapshot::capture(&[
            "MUNARIUM_AZURE_STORAGE_ACCOUNT",
            "MUNARIUM_AZURE_BLOB_CONTAINER",
            "MUNARIUM_AZURE_CLIENT_ID",
            "MUNARIUM_AZURE_BLOB_ENDPOINT",
            "MUNARIUM_BLOB_AUTH",
            "MUNARIUM_DOCINTEL_ENDPOINT",
            "MUNARIUM_DOCINTEL_AUTH",
            "MUNARIUM_DOCINTEL_MODEL",
            "MUNARIUM_DOCINTEL_MAX_BYTES",
            "MUNARIUM_DOCINTEL_TIMEOUT_SECS",
        ]);

        std::env::set_var("MUNARIUM_AUTH_MODE", "disabled");
        for value in ["", " invalid input "] {
            std::env::set_var("MUNARIUM_HTTP_ADDR", value);
            std::env::set_var("MUNARIUM_GRPC_ADDR", value);
            std::env::set_var("MUNARIUM_OPS_ADDR", value);
            let config = Config::from_env().unwrap();
            assert_eq!(config.http_addr, value);
            assert_eq!(config.grpc_addr.as_deref(), Some(value));
            assert_eq!(config.ops_addr, value);
        }

        assert_eq!(
            source_store_from_env(StoreKind::Memory).unwrap(),
            SourceStoreConfig::Mem
        );
        for value in ["", "unknown"] {
            std::env::set_var("MUNARIUM_SOURCE_STORE", value);
            assert!(source_store_from_env(StoreKind::Memory).is_err());
        }
        std::env::set_var("MUNARIUM_SOURCE_STORE", "az");
        std::env::set_var("MUNARIUM_AZURE_STORAGE_ACCOUNT", "example");
        let container = || match source_store_from_env(StoreKind::Memory).unwrap() {
            SourceStoreConfig::Azure { container, .. } => container,
            other => panic!("expected Azure sources: {other:?}"),
        };
        assert_eq!(container(), "sources");
        for value in ["", " invalid input "] {
            std::env::set_var("MUNARIUM_AZURE_BLOB_CONTAINER", value);
            assert_eq!(container(), value);
            std::env::set_var("MUNARIUM_BLOB_AUTH", value);
            let err = source_store_from_env(StoreKind::Memory).unwrap_err();
            assert!(err.contains("MUNARIUM_BLOB_AUTH"));
            std::env::remove_var("MUNARIUM_BLOB_AUTH");
        }

        std::env::set_var("MUNARIUM_DOCINTEL", "azure");
        std::env::set_var("MUNARIUM_DOCINTEL_ENDPOINT", "https://docs.example.invalid");
        let options = || match doc_intel_from_env().unwrap() {
            DocIntelConfig::Azure {
                model,
                max_bytes,
                timeout_secs,
                ..
            } => (model, max_bytes, timeout_secs),
            other => panic!("expected Azure document intelligence: {other:?}"),
        };
        assert_eq!(options(), ("prebuilt-read".to_owned(), 104857600, 180));
        for value in ["", " invalid input "] {
            std::env::set_var("MUNARIUM_DOCINTEL_MODEL", value);
            assert_eq!(options().0, value);
            for key in [
                "MUNARIUM_DOCINTEL_AUTH",
                "MUNARIUM_DOCINTEL_MAX_BYTES",
                "MUNARIUM_DOCINTEL_TIMEOUT_SECS",
            ] {
                std::env::set_var(key, value);
                let err = doc_intel_from_env().unwrap_err();
                assert!(err.contains(key));
                std::env::remove_var(key);
            }
        }
    }
}
