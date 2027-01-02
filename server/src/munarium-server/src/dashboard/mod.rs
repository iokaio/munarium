// SPDX-License-Identifier: Apache-2.0
//! /admin — the built-in operator console: the monitoring dashboards
//! (2026-08-17) plus the control-plane inventory, viewers, and actions
//! (2026-08-27). Server-rendered HTML + inline SVG (charts.rs), zero
//! JavaScript, no external assets. Mounted on the REST plane OUTSIDE /v1, so
//! the capture middleware counts it in the RED metrics but never records
//! interactions for it (dashboard polling must not spam the audit trail),
//! and it stays outside the OpenAPI contract like /docs.
//!
//! Auth: every page requires the mgmt role. Two credential paths:
//! - `Authorization: Bearer <mgmt token>` (curl, scripts, the demo BFF), or
//! - a cookie set by POST /admin/login (browsers). Which cookie depends on
//!   `MUNARIUM_CONSOLE_SESSIONS` (ClearView U10, crate::console_sessions):
//!   - `legacy` (the v1.4 default): the cookie holds the static mgmt token
//!     itself, documented in docs/security-posture.md; HttpOnly +
//!     SameSite=Strict. Its name and attributes come from the console
//!     cookie posture (crate::console_sessions): `__Host-munarium_admin`
//!     with Secure and Path=/ whenever the console is served over HTTPS (a
//!     TLS listener or an https:// MUNARIUM_CONSOLE_PUBLIC_URL), and
//!     `__munarium_admin` with Path=/admin only on a plaintext path.
//!   - `enabled`: the cookie carries only an opaque, revocable session
//!     handle; the v1.4 cookie is ignored. POST /admin/logout signs out.
//!
//! Actions (the control-plane half) keep the role invariant the security
//! posture states — a leaked mgmt token cannot write the ledger:
//! - management-plane actions (issue / revoke capability tokens) run on the
//!   admin credential itself, exactly like their /v1 twins (mgmt role);
//! - the one rw action — approving a runbook gate, which appends ledger
//!   events when the run names a lineage — takes the rw credential IN THE
//!   FORM, per submission, never stored: the same token `mmctl` or curl
//!   would present. Under MUNARIUM_AUTH_MODE=disabled the pseudo-principal
//!   is already rw and the field may stay empty. Like token revocation it is
//!   reviewed first and confirmed by typing the target (ClearView U4), and
//!   the confirmation takes a heavy REST admission slot (R7, admission.rs).
//!
//! Every state-changing form carries the stateless CSRF synchronizer token
//! (`csrf_token`), and a trusted view-only proxy sends
//! `X-Munarium-Admin-View-Only: 1` to have every action form rendered as a
//! note — how the demo's GET-only passthrough shows these pages without
//! offering a button that would 405 behind it.
//!
//! Data: every number on these pages comes from the api modules' `op_*`
//! functions (SQL stays in those modules) or from live process state
//! (metrics gauges, the registries). Memory-store mode renders an honest
//! "needs the postgres store" note wherever a table is the source; the
//! registries (shapes, providers, chronology rules) render on both stores.

pub(crate) mod approvals;
mod attention;
mod console_actions;
mod console_sessions;
mod direct;
pub(crate) mod evaluations;
#[cfg(test)]
mod html_checks;
mod inference;
pub(crate) mod permissions;
mod reviews;
pub(crate) use inference::InferenceStatusCache;
mod inventory;
mod jobs;
mod matrix;
mod mcp;
mod mcp_tool_sets;
mod monitoring;
pub(crate) use monitoring::tenant_attention;
mod operators;
#[cfg(test)]
mod page_harness;
mod runbooks;
mod settings;
pub(crate) use settings::StartupSettings;
pub(crate) mod states;
pub(crate) mod storage;

use crate::charts;
use crate::state::{AppState, TenantCtx};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use munarium_core::KernelError;
use std::sync::Arc;

use crate::console_audit::{self, Completion, ServerAction, SignInRefusal};
use crate::console_sessions::Use as SessionUse;

/// Sent by a trusted view-only proxy (the demo BFF's GET-only passthrough):
/// action forms render as notes, so a page that cannot POST through the
/// proxy never offers a button that would fail behind it.
pub const VIEW_ONLY_HEADER: &str = "x-munarium-admin-view-only";

/// The authenticated admin request.
#[derive(Clone)]
pub(crate) struct AdminCtx {
    pub tenant: TenantCtx,
    pub view_only: bool,
    /// The CSRF synchronizer token bound to this request's credential.
    pub csrf: String,
    /// The secret the CSRF token and review plans derive from: the form
    /// key of the database for a bearer or v1.4 cookie request, the session's
    /// own secret for a console session. Every replica has both.
    pub binding: String,
    /// The console session this request authenticated with, if any.
    pub session: Option<String>,
    pub(crate) bootstrap: bool,
    /// The replica that rendered the page (U2 header context): replicas can
    /// disagree about process-local state such as gauges.
    pub instance: String,
    /// The store mode this replica runs (U2 header context).
    pub store: &'static str,
    /// Who is signed in, when the sign-in names a person. `None` until
    /// proxy sign-on (1.6.0 unit S-06) resolves one.
    pub operator: Option<Operator>,
    /// The operator's verified sign-in token, held for this request only so
    /// it can be forwarded to Matrix. Never stored, logged or rendered.
    /// `None` until S-06.
    #[allow(dead_code)] // forwarded by the Matrix client (S-08)
    pub operator_token: Option<Secret>,
}

impl AdminCtx {
    /// Whether this request may only read: behind a view-only proxy, or
    /// signed in with the `view` role. Every action form renders as a note
    /// and every action POST is refused ([`states::check_tier_a`]).
    pub(crate) fn read_only(&self) -> bool {
        self.view_only || self.operator.as_ref().is_some_and(|o| o.role.read_only())
    }
}

/// Only named console identities can hold a custom set. A shared
/// management token retains the existing management role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsoleRole {
    Mgmt,
    View,
    Custom(permissions::Permissions),
}

impl ConsoleRole {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ConsoleRole::Mgmt => "mgmt",
            ConsoleRole::View => "view",
            ConsoleRole::Custom(_) => "custom",
        }
    }
}

/// How a console session was signed in (`console_sessions.auth_kind`).
// 1.6.0 foundations (unit S-01): constructed by proxy sign-on (S-06)
// and read by the Matrix client (S-08); remove once they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SignInKind {
    /// A pasted management token; break-glass when the console is in proxy
    /// mode.
    Token,
    /// A verified identity-provider token forwarded by the sign-in proxy.
    Proxy,
    Oidc,
    Bootstrap,
}

impl SignInKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SignInKind::Token => "token",
            SignInKind::Proxy => "proxy",
            SignInKind::Oidc => "oidc",
            SignInKind::Bootstrap => "bootstrap",
        }
    }
}

/// The person behind a console request, as Server resolved them. Holds no
/// credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Operator {
    pub issuer: String,
    pub subject: String,
    /// The name shown on pages and in action records.
    pub display: String,
    pub role: ConsoleRole,
    pub sign_in: SignInKind,
}

/// A credential held in memory for one request. It has no `Display`, its
/// `Debug` prints only that it is redacted, and it is not serializable, so
/// formatting a context or an error that contains one cannot leak it. Read
/// the value with [`Secret::expose`] at the one place it is sent.
// 1.6.0 foundations (unit S-01): constructed by proxy sign-on (S-06)
// and read by the Matrix client (S-08); remove once they are.
#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct Secret(String);

// 1.6.0 foundations (unit S-01): constructed by proxy sign-on (S-06)
// and read by the Matrix client (S-08); remove once they are.
#[allow(dead_code)]
impl Secret {
    pub(crate) fn new(value: String) -> Self {
        Secret(value)
    }

    /// The value, for the request that forwards it.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(redacted)")
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|raw| raw.split(';'))
        .find_map(|part| {
            let (k, v) = part.trim().split_once('=')?;
            (k == name && !v.is_empty()).then(|| v.to_string())
        })
}

/// The v1.4 cookie's token, under the name the cookie posture gives it.
fn cookie_token(state: &AppState, headers: &HeaderMap) -> Option<String> {
    cookie_value(headers, state.console.settings.legacy_cookie_name())
}

/// `X-Munarium-Admin-View-Only` is on for any value except an explicit
/// off (`0`, `false`, `no`), so a proxy that sends `1` and one that sends
/// `true` both get the view-only rendering; the header only ever REMOVES
/// buttons, never grants anything, so a lenient parse is the safe side.
fn view_only_requested(headers: &HeaderMap) -> bool {
    headers
        .get(VIEW_ONLY_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(false)
}

/// The credential this request authenticated with (bearer wins, cookie is
/// the browser path) — the CSRF token is bound to it.
pub(crate) fn admin_credential(state: &AppState, headers: &HeaderMap) -> String {
    crate::rest::bearer(headers)
        .map(String::from)
        .or_else(|| cookie_token(state, headers))
        .unwrap_or_default()
}

/// mgmt-or-bust: bearer wins, cookie is the browser fallback. Failures
/// redirect to the login form (browsers) — curl callers with a bad token get
/// the same redirect and can read the Location header.
///
/// Under `MUNARIUM_CONSOLE_SESSIONS=enabled` the browser fallback is the
/// session cookie only: its handle must resolve to a live session that the
/// replica's current configuration still authorizes (crate::console_sessions).
/// The v1.4 cookie is then ignored. Under `legacy` the session cookie is
/// never read. A bearer header behaves the same in both modes.
async fn admin_auth(state: &AppState, headers: &HeaderMap) -> Result<AdminCtx, Response> {
    admin_auth_as(state, headers, SessionUse::Active).await
}

/// The query a self-reloading page's refresh URL carries ([`refresh_url`]).
const REFRESH_QUERY: &str = "refresh=1";

/// Where a self-reloading page's `<meta http-equiv="refresh">` points: the
/// page itself, marked so the reload is not counted as the operator's use
/// of a console session ([`admin_auth_for_page`]).
pub(crate) fn refresh_url(path: &str) -> String {
    format!("{path}?{REFRESH_QUERY}")
}

/// [`admin_auth`] for a page that may reload itself: a request for the
/// page's [`refresh_url`] checks the console session's liveness like any
/// other, but does not restart its idle clock, so a page left open cannot
/// keep an unattended session alive (ClearView U10 and U12). The marker can
/// only shorten a session, never extend or grant one.
pub(crate) async fn admin_auth_for_page(
    state: &AppState,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<AdminCtx, Response> {
    let using = if query == Some(REFRESH_QUERY) {
        SessionUse::Passive
    } else {
        SessionUse::Active
    };
    admin_auth_as(state, headers, using).await
}

async fn admin_auth_as(
    state: &AppState,
    headers: &HeaderMap,
    using: SessionUse,
) -> Result<AdminCtx, Response> {
    if state.console.proxy.is_some() {
        return PROXY_ADMIN
            .try_with(Clone::clone)
            .map_err(|_| to_login(state, false));
    }
    let store = if state.pg_pool().is_some() {
        "postgres"
    } else {
        "memory"
    };
    let bearer = crate::rest::bearer(headers);
    let settings = &state.console.settings;
    // Sessions apply only when this replica's setting allows them AND the
    // console fleet mode is enabled (LOGIN1). Under the default `legacy`
    // setting nothing is read. A fleet mode that cannot be read authorizes
    // nothing: the console fails closed rather than guess a login.
    let sessions = bearer.is_none()
        && settings.sessions()
        && match crate::replica_fleet::session_epoch(state).await {
            Ok(epoch) => epoch.is_some(),
            Err(e) => {
                tracing::warn!(error = %e, "console fleet mode unreadable; refusing");
                return Err(to_login(state, false));
            }
        };
    if !sessions {
        let token = bearer
            .map(String::from)
            .or_else(|| cookie_token(state, headers));
        let mut bootstrap = false;
        let mut auth = state.authenticate(token.as_deref());
        if let Some(token) = token.as_deref().filter(|_| auth.is_err()) {
            if verify_bootstrap(state, token).await?.is_some() {
                bootstrap = true;
                auth = Ok(crate::console_bootstrap::tenant());
            }
        }
        return match auth {
            Ok(ctx) if ctx.role == crate::config::ServerRole::Mgmt || ctx.disabled_mode => {
                Ok(AdminCtx {
                    csrf: csrf_token(state, headers),
                    binding: state.boot_secret.clone(),
                    session: None,
                    bootstrap,
                    view_only: view_only_requested(headers),
                    tenant: ctx,
                    instance: state.config.instance_id.clone(),
                    store,
                    operator: None,
                    operator_token: None,
                })
            }
            _ => Err(Redirect::to("/admin/login").into_response()),
        };
    }
    let handle = cookie_value(headers, settings.cookie_name());
    let live = match &handle {
        Some(h) => crate::console_sessions::resolve(state, h, using).await,
        None => Ok(None),
    };
    match live {
        Ok(Some(s)) => Ok(AdminCtx {
            csrf: derive_token(&s.binding_secret, &format!("session:{}", s.session_id)),
            binding: s.binding_secret,
            session: Some(s.session_id),
            bootstrap: s.bootstrap,
            view_only: view_only_requested(headers),
            tenant: s.tenant,
            instance: state.config.instance_id.clone(),
            store,
            operator: None,
            operator_token: None,
        }),
        Ok(None) => Err(to_login(state, handle.is_some())),
        Err(e) => {
            // Fail closed: a store that cannot answer authorizes nothing.
            tracing::warn!(error = %e, "console session lookup failed; refusing");
            Err(to_login(state, false))
        }
    }
}

tokio::task_local! {
    static CONSOLE_TRANSPORT: Option<crate::listener_tls::Transport>;
    // The console route layer authenticates proxy-mode requests once, before
    // any action can run. Existing page handlers use that request's result.
    static PROXY_ADMIN: AdminCtx;
}

fn external_origin(transport: Option<&crate::listener_tls::Transport>) -> Option<&str> {
    transport
        .and_then(|t| t.public_url.as_ref())
        .filter(|url| url.https)
        .map(|url| url.origin.as_str())
}

fn console_url(path: &str) -> String {
    CONSOLE_TRANSPORT
        .try_with(|transport| {
            let origin = external_origin(transport.as_ref()).unwrap_or_default();
            format!("{origin}{path}")
        })
        .unwrap_or_else(|_| path.to_owned())
}

fn console_url_at_public_origin(path: &str) -> String {
    CONSOLE_TRANSPORT
        .try_with(|transport| {
            let origin = transport
                .as_ref()
                .and_then(|transport| transport.public_url.as_ref())
                .map_or("", |url| url.origin.as_str());
            format!("{origin}{path}")
        })
        .unwrap_or_else(|_| path.to_owned())
}

fn console_banner() -> String {
    CONSOLE_TRANSPORT
        .try_with(|transport| {
            let Some(transport) = transport.as_ref().filter(|t| !t.listener.serves_tls()) else {
                return String::new();
            };
            let message = if let Some(url) = transport.public_url.as_ref().filter(|url| url.https) {
                format!(
                    "TLS terminated upstream. Browsers reach this console over HTTPS at {}. The connection from the load balancer to Server is plain HTTP (<code>MUNARIUM_TLS=disabled</code>).",
                    charts::esc(&url.origin)
                )
            } else {
                "This console is served without TLS (<code>MUNARIUM_TLS=disabled</code>). Anything between your browser and Server can read this session.".to_owned()
            };
            format!(r#"<div class="notice" data-banner="plaintext">{message}</div>"#)
        })
        .unwrap_or_default()
}

fn local_hsts_host(authority: &str) -> bool {
    authority
        .parse::<axum::http::uri::Authority>()
        .is_ok_and(|authority| {
            let host = authority.host().trim_end_matches('.');
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok()
        })
}

async fn console_response(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::{header, HeaderValue};

    let transport = state.console.transport().cloned();
    let hsts = transport.as_ref().is_some_and(|t| {
        if !t.listener.serves_tls() && !t.public_url.as_ref().is_some_and(|url| url.https) {
            return false;
        }
        // Host can only suppress HSTS on a local name or address literal.
        let authority = t
            .public_url
            .as_ref()
            .and_then(|url| url.origin.split_once("://").map(|(_, authority)| authority))
            .or_else(|| {
                request
                    .headers()
                    .get(header::HOST)
                    .and_then(|value| value.to_str().ok())
                    .or_else(|| {
                        request
                            .uri()
                            .authority()
                            .map(|authority| authority.as_str())
                    })
            });
        !authority.is_some_and(local_hsts_host)
    });
    let mut response = CONSOLE_TRANSPORT.scope(transport, next.run(request)).await;
    if hsts {
        response.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    // Rebase only console redirects, and only paths generated by the router.
    if let Some(origin) = external_origin(state.console.transport()) {
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok());
        let redirect = location.filter(|path| {
            *path == "/admin" || path.starts_with("/admin/") || path.starts_with("/oauth2/")
        });
        if let Some(location) =
            redirect.and_then(|path| HeaderValue::from_str(&format!("{origin}{path}")).ok())
        {
            response.headers_mut().insert(header::LOCATION, location);
        }
    }
    response
}

fn proxy_sign_in_document(status: StatusCode, body: &str) -> Response {
    let banner = console_banner();
    (
        status,
        Html(format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>munarium admin login</title>{}</head><body><main class="login">{banner}<h1>munarium admin</h1>{body}</main></body></html>"#,
            charts::STYLE,
        )),
    ).into_response()
}

fn ended_proxy_sign_in(reentry: &crate::console_sessions::ProxyReentry, page: &str) -> Response {
    use crate::console_sessions::ProxySessionEnd;
    let title = match reentry.end {
        Some(ProxySessionEnd::SignedOut) => "Signed out",
        Some(ProxySessionEnd::Revoked) => "Session revoked",
        None => "Continue sign-in",
    };
    proxy_session_recovery(title, &states::proxy_reentry_href(page, &reentry.nonce))
}

fn proxy_session_recovery(title: &str, sign_in: &str) -> Response {
    let link = charts::esc(sign_in);
    proxy_sign_in_document(
        StatusCode::UNAUTHORIZED,
        &format!(
            r#"<h2>{title}</h2><p><a href="{link}">Sign in again</a> to reload this page.</p>"#
        ),
    )
}

fn reentry_cookie_name(settings: &crate::console_sessions::ConsoleSessionSettings) -> &'static str {
    if settings.secure_cookie {
        "__Host-munarium_reentry"
    } else {
        "__munarium_reentry"
    }
}

fn reentry_cookie(
    settings: &crate::console_sessions::ConsoleSessionSettings,
    nonce: &str,
    max_age: u32,
) -> String {
    let secure = if settings.secure_cookie {
        "; Secure"
    } else {
        ""
    };
    format!(
        "{}={nonce}; Max-Age={max_age}; HttpOnly; SameSite=Lax; Path=/{secure}",
        reentry_cookie_name(settings),
    )
}

async fn proxy_signed_out(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if state
        .console
        .proxy
        .as_ref()
        .is_some_and(|p| p.direct.is_some())
    {
        return direct::protect(proxy_sign_in_document(
            StatusCode::OK,
            r#"<h2>Signed out</h2><p><a href="/admin/login">Sign in again</a></p>"#,
        ));
    }
    let nonce = cookie_value(&headers, reentry_cookie_name(&state.console.settings))
        .filter(|nonce| crate::console_sessions::is_reentry_nonce(nonce));
    let link = nonce.as_deref().map_or_else(
        || states::stale_sign_in_href("/admin"),
        |nonce| states::proxy_reentry_href("/admin", nonce),
    );
    let link = charts::esc(&link);
    let mut response = proxy_sign_in_document(
        StatusCode::OK,
        &format!(r#"<h2>Signed out</h2><p><a href="{link}">Sign in again</a></p>"#),
    );
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.append(
        axum::http::header::VARY,
        axum::http::HeaderValue::from_static("Cookie"),
    );
    response
}

fn proxy_login_page(status: StatusCode, message: &str, page: &str, break_glass: bool) -> Response {
    let recovery = if break_glass {
        format!(
            r#"<p><a href="{}">break-glass token sign-in</a></p>"#,
            charts::esc(&console_url("/admin/login?token=1"))
        )
    } else {
        String::new()
    };
    let start = charts::esc(&console_url(&states::proxy_sign_in_path(page)));
    proxy_sign_in_document(
        status,
        &format!(
            r#"<p>{}</p><p>Sign-in happens at your organization's identity provider. If you are signed in and have no access rule, ask your console administrator to map your identity.</p><p><a href="{start}">sign in through your organization</a></p>{recovery}"#,
            charts::esc(message),
        ),
    )
}

fn proxy_refusal(
    reason: &'static str,
    status: StatusCode,
    message: &str,
    page: &str,
    break_glass: bool,
) -> Response {
    tracing::warn!(reason, "console proxy sign-in refused");
    proxy_login_page(status, message, page, break_glass)
}

async fn finish_signin(state: &AppState, attempt: console_audit::Attempt, outcome: Completion) {
    if attempt.finish(&state.console_audit, outcome).await.is_err() {
        tracing::error!("could not finish console sign-in audit");
    }
}

fn signin_audit_unavailable() -> Response {
    tracing::error!("could not begin console sign-in audit");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Console sign-in audit is unavailable. No change was attempted.",
    )
        .into_response()
}

async fn scoped_signin_refusal(
    state: &AppState,
    tenant: &TenantCtx,
    operator: Option<&Operator>,
    reason: &'static str,
    response: Response,
) -> Response {
    match state
        .console_audit
        .begin(
            tenant,
            None,
            operator.map_or(SignInKind::Token, |op| op.sign_in),
            operator,
            ServerAction::SignInRefused,
        )
        .await
    {
        Ok(attempt) => finish_signin(state, attempt, Completion::Refused(reason)).await,
        Err(_) => return signin_audit_unavailable(),
    }
    response
}

// Inside the proxy layer so that a verified proxy identity is available
// before Form extracts any bytes. Keep the handler's CSRF and role checks.
async fn form_body(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req.method() != axum::http::Method::POST {
        if state.quotas.counting()
            && !matches!(
                req.uri().path(),
                "/" | "/admin/login" | "/admin/health" | "/admin/oidc/callback"
            )
        {
            // An unauthenticated page may display the sign-in form.
            if let Ok(admin) = admin_auth_for_page(&state, req.headers(), req.uri().query()).await {
                if let Err(e) = state.quotas.charge(&admin.tenant.tenant_id, "").await {
                    return e.into_response();
                }
            }
        }
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    let id = if parts.uri.path() == "/admin/login" {
        munarium_limits::Limit::SmallBody
    } else {
        // Use the same refusal audit as the action handler, with only the
        // target in the route. No form-supplied assertion is trusted here.
        let path = parts.uri.path().split('/').collect::<Vec<_>>();
        let action = match path.as_slice() {
            ["", "admin", "mcp", "tool-sets", "confirm"] => Some(ServerAction::McpToolSetAttempt),
            ["", "admin", "tokens", "issue"] => Some(ServerAction::TokenIssue),
            ["", "admin", "evaluations", "new"] => Some(ServerAction::Evaluation(
                crate::evaluations::starter::START,
                None,
            )),
            ["", "admin", "tokens", id, "revoke", "confirm"] => Some(ServerAction::TokenRevoke(id)),
            ["", "admin", "console-sessions", id, "revoke", "confirm"] => {
                Some(ServerAction::SessionRevoke(id))
            }
            ["", "admin", "runs", id, "steps", n, "approve", "confirm"] => {
                n.parse().ok().map(|n| ServerAction::StepApprove(id, n))
            }
            ["", "admin", "inference", _, "check"] => Some(ServerAction::InferenceCheck(None)),
            ["", "admin", "inference", _, "probe"] => Some(ServerAction::InferenceProbe(None)),
            ["", "admin", "collections", id, "actions", "activate-index"] => {
                Some(ServerAction::CollectionIndexActivate(id))
            }
            ["", "admin", "collections", id, "actions", "enroll"] => {
                Some(ServerAction::InferenceEnroll(id))
            }
            ["", "admin", "collections", id, "actions", "rollback"] => {
                Some(ServerAction::InferenceRollback(id))
            }
            _ => None,
        };
        let auth = match action {
            Some(action) => console_actions::action_auth(&state, &parts.headers, action).await,
            None => admin_auth(&state, &parts.headers).await,
        };
        let admin = match auth {
            Ok(admin) => admin,
            Err(r) => return r,
        };
        if parts.uri.path() != "/admin/logout" {
            if let Err(e) = state.quotas.charge(&admin.tenant.tenant_id, "").await {
                return e.into_response();
            }
        }
        munarium_limits::Limit::WorkingBytes
    };
    let declared = match crate::body_budget::declared(&parts.headers, &body) {
        Ok(n) => n,
        Err(e) => return crate::body_budget::response(e),
    };
    let bytes = match crate::body_budget::collect(
        &state.memory,
        body,
        declared,
        id,
        id.max() as usize,
        state.request_idle,
    )
    .await
    {
        Ok(b) => b,
        Err(e) => return crate::body_budget::response(e),
    };
    next.run(axum::extract::Request::from_parts(
        parts,
        axum::body::Body::from(bytes),
    ))
    .await
}

async fn proxy_console(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(proxy) = &state.console.proxy else {
        return next.run(request).await;
    };
    let mut response = authenticate_console_request(&state, proxy, request, next).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn authenticate_console_request(
    state: &AppState,
    proxy: &crate::console_sessions::ProxySignIn,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use crate::{
        console_identity::MappingRefusal,
        console_oidc::Refusal,
        console_sessions::{proxy_reentry, refusal_code, SessionCreation},
    };
    let headers = request.headers();
    let path = request.uri().path();
    let is_login = path == "/admin/login";
    let posting = request.method() == axum::http::Method::POST;
    let reading = matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    let requested_page = request
        .uri()
        .path_and_query()
        .map_or("/admin", |page| page.as_str());
    let page = if is_login || path == "/admin/logout" {
        "/admin"
    } else if posting {
        path.strip_suffix("/confirm").unwrap_or(path)
    } else {
        requested_page
    };
    let refuse = |reason, status, message| {
        if proxy.direct.is_some() {
            return direct::refuse(state, reason);
        }
        proxy_refusal(reason, status, message, page, proxy.token_sign_in)
    };
    let refuse_unscoped = |category, reason, status, message| {
        if proxy.direct.is_some() {
            return direct::refuse(state, reason);
        }
        console_audit::record_unscoped_signin_refusal(&state.metrics, category, reason);
        proxy_login_page(status, message, page, proxy.token_sign_in)
    };
    let using = if reading && request.uri().query() == Some(REFRESH_QUERY) {
        SessionUse::Passive
    } else {
        SessionUse::Active
    };
    let mut values = headers.get_all(&proxy.header).iter();
    let value = values
        .next()
        .filter(|_| proxy.direct.is_none() || proxy.token_sign_in);
    let authorization = proxy.header == axum::http::header::AUTHORIZATION;
    let token = match value {
        Some(value) if values.next().is_none() => value
            .to_str()
            .ok()
            .and_then(|raw| {
                if authorization {
                    raw.strip_prefix("Bearer ")
                } else {
                    Some(raw)
                }
            })
            .filter(|token| !token.is_empty()),
        _ => None,
    };
    if value.is_some() && token.is_none() {
        return refuse_unscoped(
            SignInRefusal::InvalidToken,
            "token_invalid",
            StatusCode::UNAUTHORIZED,
            "The proxy sign-in token is invalid.",
        );
    }
    let bearer = crate::rest::bearer(headers);
    let id_token = token.filter(|token| {
        proxy.direct.is_none() && (!authorization || token.split('.').count() == 3)
    });
    let settings = &state.console.settings;
    let handle = cookie_value(headers, settings.cookie_name());
    if proxy.token_sign_in
        && is_login
        && request.uri().query() == Some("token=1")
        && (reading || (posting && id_token.is_none()))
    {
        return next.run(request).await;
    }
    let store = if state.pg_pool().is_some() {
        "postgres"
    } else {
        "memory"
    };
    let mut new_handle = None;
    let (live, operator, operator_token) = if let Some(token) = id_token {
        let claims = match proxy.verifier.verify(token).await {
            Ok(claims) => claims,
            Err(Refusal::Expired) => {
                console_audit::record_unscoped_signin_refusal(
                    &state.metrics,
                    SignInRefusal::InvalidToken,
                    "token_expired",
                );
                // Return a POST to the review page. A new sign-in must not
                // replay the request that the guard refused.
                let page = if posting { page } else { requested_page };
                return proxy_sign_in_document(
                    StatusCode::UNAUTHORIZED,
                    &states::Panel::StaleSignIn { page }.render(),
                );
            }
            Err(reason) => {
                return refuse_unscoped(
                    SignInRefusal::UnverifiableIdentity,
                    reason.code(),
                    StatusCode::UNAUTHORIZED,
                    "The proxy sign-in token could not be verified.",
                )
            }
        };
        // A verified token that no longer maps to an operator must also
        // withdraw that session's pending approval authority.
        if let Some(handle) = handle.as_deref() {
            if approvals::observe(state, handle, &claims).await.is_err() {
                return refuse(
                    "session_unavailable",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The console session could not be checked.",
                );
            }
        }
        let (tenant, operator) = match crate::sign_in_settings::resolve(state, proxy, &claims).await
        {
            Ok(grant) => grant,
            Err(MappingRefusal::Unavailable) => {
                return refuse(
                    "session_unavailable",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The console session could not be checked.",
                );
            }
            Err(reason) => {
                let category = match reason {
                    MappingRefusal::GroupsOverage => SignInRefusal::GroupOverage,
                    _ => SignInRefusal::UnmappedIdentity,
                };
                return refuse_unscoped(
                    category,
                    reason.code(),
                    StatusCode::FORBIDDEN,
                    "This console has no applicable access rule for your sign-in.",
                );
            }
        };
        if !reading && operator.role == ConsoleRole::View {
            let response = refuse(
                "view_only",
                StatusCode::FORBIDDEN,
                "This console sign-in is read-only.",
            );
            return scoped_signin_refusal(state, &tenant, Some(&operator), "view_only", response)
                .await;
        }
        let live = match handle.as_deref() {
            Some(handle) => {
                crate::console_sessions::resolve_proxy(state, handle, using, &tenant, &operator)
                    .await
            }
            None => Ok(None),
        };
        let mut deliberate_sign_in = false;
        if matches!(live, Ok(None)) {
            match proxy_reentry(state, &tenant, &operator).await {
                Ok(Some(reentry)) if reentry.matches(claims.nonce.as_deref()) => {
                    deliberate_sign_in = true;
                }
                Ok(Some(reentry)) => {
                    let mut response = ended_proxy_sign_in(&reentry, page);
                    if handle.is_some() {
                        append_cookie(&mut response, &settings.clear_cookie());
                    }
                    if reentry.end.is_none() && handle.is_none() && reading {
                        return response;
                    }
                    return scoped_signin_refusal(
                        state,
                        &tenant,
                        Some(&operator),
                        refusal_code(&reentry),
                        response,
                    )
                    .await;
                }
                Ok(None) => {}
                Err(_) => {
                    return refuse(
                        "session_unavailable",
                        StatusCode::SERVICE_UNAVAILABLE,
                        "The console session could not be checked.",
                    );
                }
            }
        }
        let live = match live {
            Ok(Some(live)) => live,
            Ok(None)
                if request.method() == axum::http::Method::GET
                    && (handle.is_none() || deliberate_sign_in) =>
            {
                if using == SessionUse::Passive {
                    let response = refuse(
                        "session_required",
                        StatusCode::UNAUTHORIZED,
                        "Open the console to start a session.",
                    );
                    return scoped_signin_refusal(
                        state,
                        &tenant,
                        Some(&operator),
                        "session_required",
                        response,
                    )
                    .await;
                }
                let session_id = crate::console_sessions::new_session_id();
                let attempt = match state
                    .console_audit
                    .begin(
                        &tenant,
                        Some(&session_id),
                        SignInKind::Proxy,
                        Some(&operator),
                        ServerAction::SignIn,
                    )
                    .await
                {
                    Ok(attempt) => attempt,
                    Err(_) => return signin_audit_unavailable(),
                };
                match crate::console_sessions::create_proxy(
                    state,
                    &tenant,
                    &operator,
                    claims.nonce.as_deref(),
                    session_id,
                )
                .await
                {
                    Ok(SessionCreation::Created(handle)) => {
                        let live = crate::console_sessions::resolve_proxy(
                            state,
                            &handle,
                            SessionUse::Passive,
                            &tenant,
                            &operator,
                        )
                        .await;
                        match live {
                            Ok(Some(live)) => {
                                finish_signin(state, attempt, Completion::Ok).await;
                                new_handle = Some(handle);
                                live
                            }
                            _ => {
                                finish_signin(state, attempt, Completion::Failed).await;
                                return refuse(
                                    "session_unavailable",
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    "The console session could not be started.",
                                );
                            }
                        }
                    }
                    Ok(SessionCreation::Blocked(reentry)) => {
                        let (reason, mut response) = match reentry {
                            Some(reentry) => {
                                (refusal_code(&reentry), ended_proxy_sign_in(&reentry, page))
                            }
                            None => (
                                "session_required",
                                proxy_session_recovery(
                                    "Your sign-in needs refreshing",
                                    &states::stale_sign_in_href(page),
                                ),
                            ),
                        };
                        if handle.is_some() {
                            append_cookie(&mut response, &settings.clear_cookie());
                        }
                        finish_signin(state, attempt, Completion::Refused(reason)).await;
                        return response;
                    }
                    _ => {
                        finish_signin(state, attempt, Completion::Failed).await;
                        return refuse(
                            "session_unavailable",
                            StatusCode::SERVICE_UNAVAILABLE,
                            "The console session could not be started.",
                        );
                    }
                }
            }
            Ok(None) => {
                let response = if handle.is_some() {
                    let mut response = proxy_session_recovery(
                        "Your sign-in needs refreshing",
                        &states::stale_sign_in_href(page),
                    );
                    append_cookie(&mut response, &settings.clear_cookie());
                    response
                } else {
                    refuse(
                        "session_required",
                        StatusCode::UNAUTHORIZED,
                        "Your sign-in needs refreshing.",
                    )
                };
                return scoped_signin_refusal(
                    state,
                    &tenant,
                    Some(&operator),
                    "session_required",
                    response,
                )
                .await;
            }
            Err(_) => {
                let response = refuse(
                    "session_unavailable",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The console session could not be checked.",
                );
                return scoped_signin_refusal(
                    state,
                    &tenant,
                    Some(&operator),
                    "session_unavailable",
                    response,
                )
                .await;
            }
        };
        if let Some(handle) = new_handle.as_deref() {
            if approvals::observe(state, handle, &claims).await.is_err() {
                return refuse(
                    "session_unavailable",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The console session could not be checked.",
                );
            }
        }
        (live, Some(operator), Some(Secret::new(token.to_owned())))
    } else {
        if let (Some(_), Some(handle)) = (&proxy.direct, handle.as_deref()) {
            match crate::console_sessions::resolve_direct(state, proxy, handle, using).await {
                Ok(Some((live, operator))) => {
                    if !reading && operator.role == ConsoleRole::View && path != "/admin/logout" {
                        let response = proxy_sign_in_document(
                            StatusCode::FORBIDDEN,
                            "<p>This console sign-in is read-only.</p>",
                        );
                        return scoped_signin_refusal(
                            state,
                            &live.tenant,
                            Some(&operator),
                            "view_only",
                            response,
                        )
                        .await;
                    }
                    return proxy_session_response(
                        state,
                        request,
                        next,
                        live,
                        Some(operator),
                        None,
                        None,
                    )
                    .await;
                }
                Err("session_unavailable") => {
                    return proxy_sign_in_document(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "<p>The console session could not be checked.</p>",
                    )
                }
                Err(reason) => return direct::refuse(state, reason),
                Ok(None) => {}
            }
        }
        if proxy.token_sign_in {
            if let Some(bearer) = bearer {
                if let Ok(tenant) = state.authenticate(Some(bearer)) {
                    if tenant.role == crate::config::ServerRole::Mgmt && !tenant.disabled_mode {
                        let admin = AdminCtx {
                            csrf: csrf_token(state, headers),
                            binding: state.boot_secret.clone(),
                            session: None,
                            bootstrap: false,
                            view_only: view_only_requested(headers),
                            tenant,
                            instance: state.config.instance_id.clone(),
                            store,
                            operator: None,
                            operator_token: None,
                        };
                        return PROXY_ADMIN.scope(admin, next.run(request)).await;
                    }
                    if !tenant.disabled_mode {
                        let response = refuse(
                            "management_role_required",
                            StatusCode::FORBIDDEN,
                            "A management token is required.",
                        );
                        return scoped_signin_refusal(
                            state,
                            &tenant,
                            None,
                            "management_role_required",
                            response,
                        )
                        .await;
                    }
                }
                return refuse_unscoped(
                    SignInRefusal::InvalidToken,
                    "token_invalid",
                    StatusCode::UNAUTHORIZED,
                    "The management token could not be verified.",
                );
            }
            if let Some(handle) = handle.as_deref() {
                match crate::console_sessions::resolve(state, handle, using).await {
                    Ok(Some(live)) if !live.tenant.disabled_mode => {
                        return proxy_session_response(
                            state, request, next, live, None, None, None,
                        )
                        .await;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        return refuse(
                            "session_unavailable",
                            StatusCode::SERVICE_UNAVAILABLE,
                            "The console session could not be checked.",
                        )
                    }
                }
            }
        }
        if let Some(client) = &proxy.direct {
            return if request.method() == axum::http::Method::GET {
                direct::begin(state, proxy, client, page).await
            } else {
                direct::refuse(state, "session_required")
            };
        }
        let message = if handle.is_some() {
            "Your sign-in needs refreshing."
        } else {
            "Sign in through your organization to open the console."
        };
        return refuse_unscoped(
            SignInRefusal::UnverifiableIdentity,
            "id_token_required",
            StatusCode::UNAUTHORIZED,
            message,
        );
    };
    proxy_session_response(
        state,
        request,
        next,
        live,
        operator,
        operator_token,
        new_handle,
    )
    .await
}

async fn proxy_session_response(
    state: &AppState,
    request: axum::extract::Request,
    next: axum::middleware::Next,
    live: crate::console_sessions::LiveSession,
    operator: Option<Operator>,
    operator_token: Option<Secret>,
    new_handle: Option<String>,
) -> Response {
    let mut operator = operator;
    let mut landing_page = None;
    if let Some(person) = &mut operator {
        // A restricted operator may have no overview grant. Keep the new
        // session cookie and send the browser to its first visible page.
        if matches!(request.uri().path(), "/admin" | "/admin/")
            && request.method() == axum::http::Method::GET
            && !person.role.can_read("/admin")
        {
            landing_page = NAV
                .iter()
                .flat_map(|g| g.pages)
                .find(|p| person.role.can_read(p.href))
                .map(|p| p.href)
                .or_else(|| {
                    (person.role.can_read("/admin/approvals")
                        && state
                            .console
                            .proxy
                            .as_ref()
                            .is_some_and(|proxy| !proxy.mapping.approvals.is_empty()))
                    .then_some("/admin/approvals")
                });
        }
        if landing_page.is_none() && !person.role.authorize(&request) {
            let response = proxy_sign_in_document(
                StatusCode::FORBIDDEN,
                "<p>This console role does not permit this request.</p>",
            );
            return scoped_signin_refusal(
                state,
                &live.tenant,
                Some(person),
                "permission_required",
                response,
            )
            .await;
        }
    }
    let admin = AdminCtx {
        csrf: derive_token(
            &live.binding_secret,
            &format!("session:{}", live.session_id),
        ),
        binding: live.binding_secret,
        session: Some(live.session_id),
        bootstrap: false,
        // The passthrough flag also hides sign-out. Direct viewers may
        // sign out, but read_only() and the route guard still enforce view.
        view_only: view_only_requested(request.headers())
            || operator
                .as_ref()
                .is_some_and(|op| op.sign_in == SignInKind::Proxy && op.role == ConsoleRole::View),
        tenant: live.tenant,
        instance: state.config.instance_id.clone(),
        store: if state.pg_pool().is_some() {
            "postgres"
        } else {
            "memory"
        },
        operator,
        operator_token,
    };
    let settings = &state.console.settings;
    let mut response = if let Some(page) = landing_page {
        Redirect::to(page).into_response()
    } else if request.uri().path() == "/admin/login" {
        Redirect::to("/admin").into_response()
    } else {
        PROXY_ADMIN.scope(admin, next.run(request)).await
    };
    if let Some(handle) = new_handle {
        append_cookie(&mut response, &settings.set_cookie(&handle));
        append_cookie(&mut response, &settings.clear_legacy_cookie());
        append_cookie(&mut response, &reentry_cookie(settings, "", 0));
    }
    response
}

/// The redirect to the login form; `clear` also removes a session cookie
/// that no longer names a live session.
fn to_login(state: &AppState, clear: bool) -> Response {
    let mut resp = Redirect::to("/admin/login").into_response();
    if clear {
        append_cookie(&mut resp, &state.console.settings.clear_cookie());
    }
    resp
}

fn append_cookie(resp: &mut Response, cookie: &str) {
    if let Ok(v) = axum::http::HeaderValue::from_str(cookie) {
        resp.headers_mut().append(axum::http::header::SET_COOKIE, v);
    }
}

/// The rw credential a control-plane action form presents. It must
/// authenticate, carry the rw role, and belong to the admin's own tenant —
/// a valid rw token for ANOTHER tenant is refused, never silently applied
/// across the boundary. Checked before any store access, so the refusal
/// costs nothing and reads the same on every store.
fn rw_credential(state: &AppState, admin: &AdminCtx, token: &str) -> Result<TenantCtx, String> {
    let token = token.trim();
    let ctx = state
        .authenticate((!token.is_empty()).then_some(token))
        .map_err(|e| format!("rw credential: {e}"))?;
    ctx.require_rw().map_err(|e| e.to_string())?;
    if ctx.tenant_id != admin.tenant.tenant_id {
        return Err("rw credential belongs to a different tenant".into());
    }
    Ok(ctx)
}

// ---------------------------------------------------------------------------
// page chrome
// ---------------------------------------------------------------------------

/// One console page: its URL, its nav name (the `active` key handlers pass
/// to `render`), the one-sentence purpose shown under its title, and the
/// documents that explain it (ClearView U11).
pub(crate) struct NavPage {
    pub href: &'static str,
    /// The key handlers pass to `render`; unique across the navigation.
    pub name: &'static str,
    /// The sub-tab's text. Usually the name; a page whose name would repeat
    /// its group (the `matrix` group's "matrix sources") shows a short label.
    pub label: &'static str,
    pub purpose: &'static str,
    /// Paths under `server/docs/`. The console links to the published copy
    /// instead of serving or duplicating the text; `docs_coverage` fails if
    /// any of these files is missing.
    pub docs: &'static [&'static str],
}

/// Where the console's documentation links point. The server serves no
/// guides itself (`/docs` is the OpenAPI page), so links go to the public
/// repository at the running Server's release tag.
pub(crate) const DOCS_BASE: &str = concat!(
    "https://github.com/iokaio/munarium/blob/v",
    env!("CARGO_PKG_VERSION"),
    "/server/docs/"
);
const DOC_LINK_ATTRS: &str = r#" target="_blank" rel="noopener noreferrer""#;

/// The error registry, under `DOCS_BASE`.
pub(crate) const ERRORS_DOC: &str = "api/errors.md";

/// A problem slug, linked to its row in the error registry (ClearView U11).
/// Every slug the server emits has a `#problem-<slug>` anchor there, which
/// `docs_coverage` checks.
pub(crate) fn problem_link(slug: &str) -> String {
    registry_link("problem", slug)
}

/// The problem slug the API returns for `e`, linked to the registry.
pub(crate) fn problem_of(e: &KernelError) -> String {
    problem_link(crate::error::problem_slug(e))
}

/// A build-job failure code, linked to its registry row
/// (`#job-failure-<code>`) when it is one this server defines; a code a newer
/// builder wrote is shown unlinked rather than pointing at a missing anchor.
pub(crate) fn job_failure_link(code: &str) -> String {
    use munarium_store_pg::job_failure::JobFailureCode;
    if JobFailureCode::ALL.iter().any(|c| c.as_str() == code) {
        registry_link("job-failure", code)
    } else {
        format!("<code>{}</code>", charts::esc(code))
    }
}

fn registry_link(kind: &str, key: &str) -> String {
    format!(
        r#"<a href="{}"{DOC_LINK_ATTRS} aria-label="{} in the error registry"><code>{}</code></a>"#,
        charts::esc(&format!("{DOCS_BASE}{ERRORS_DOC}#{kind}-{key}")),
        charts::esc(key),
        charts::esc(key)
    )
}

/// A navigation group: one top-level link (to its first page) and, when the
/// group has more than one page, a row of sub-tabs (ClearView U1). Grouped
/// by operator task; every v1.4 URL is still a destination.
pub(crate) struct NavGroup {
    pub label: &'static str,
    pub pages: &'static [NavPage],
}

const fn nav_page(
    href: &'static str,
    name: &'static str,
    purpose: &'static str,
    docs: &'static [&'static str],
) -> NavPage {
    nav_tab(href, name, name, purpose, docs)
}

/// [`nav_page`] whose sub-tab text differs from its name.
const fn nav_tab(
    href: &'static str,
    name: &'static str,
    label: &'static str,
    purpose: &'static str,
    docs: &'static [&'static str],
) -> NavPage {
    NavPage {
        href,
        name,
        label,
        purpose,
        docs,
    }
}

/// One task on the overview's empty-deployment landing (ClearView U11,
/// after AIRK's task-first landing page).
pub(crate) struct FirstTask {
    pub title: &'static str,
    /// A path under `server/docs/`, optionally with a heading anchor;
    /// `docs_coverage` checks that both exist.
    pub doc: &'static str,
    pub does: &'static str,
}

/// The three first tasks an empty deployment offers instead of tiles
/// reading zero.
pub(crate) const FIRST_TASKS: &[FirstTask] = &[
    FirstTask {
        title: "Create an index",
        doc: "guides/getting-started.md#4-define-a-shape-and-a-runbook",
        does: "define a shape and a runbook, ingest documents, then build, inspect and approve the index.",
    },
    FirstTask {
        title: "Connect an agent",
        doc: "ops/mcp.md",
        does: "issue a capability token and connect an agent through the opt-in MCP endpoint.",
    },
    FirstTask {
        title: "Find missing results",
        doc: "guides/getting-started.md#common-first-run-problems",
        does: "when a runbook validates but retrieves nothing, check upload prefixes, media types, bound collections, run-step results and the approved cutover.",
    },
];

/// The 1.6.0 navigation: eight groups by product and task (unified console
/// plan, "Navigation"). Pages whose units have not landed are served by
/// their module's "not yet available" stub.
pub(crate) const NAV: &[NavGroup] = &[
    NavGroup {
        label: "overview",
        pages: &[
            nav_page(
                "/admin",
                "overview",
                "Whether anything needs attention, and the size of what is deployed.", &["observability.md", "ops/troubleshooting.md"]),
            nav_page(
                "/admin/reviews",
                "review queue",
                "Take an item, record a decision or read the history of a review.", &["guides/review-queue.md"]),
            nav_page(
                "/admin/attention",
                "needs attention",
                "Every condition an operator should act on, across products, each with a link to where to act.", &["ops/troubleshooting.md", "observability.md"]),
        ],
    },
    NavGroup {
        label: "traffic",
        pages: &[
            nav_page(
                "/admin/traffic",
                "traffic",
                "Request rate, errors and latency across the API over a time window.", &["observability.md"]),
            nav_page(
                "/admin/endpoints",
                "endpoints",
                "Request volume, errors and latency for each route.", &["observability.md", "api/rest.md"]),
            nav_page(
                "/admin/usage",
                "usage",
                "API usage over time, grouped by the dimension you choose.", &["observability.md"]),
        ],
    },
    NavGroup {
        label: "retrieval",
        pages: &[
            nav_page(
                "/admin/collections",
                "collections",
                "Collections, their access controls and index versions, and recent bulk uploads.", &["guides/getting-started.md", "guides/loading-corpora.md"]),
            nav_tab(
                "/admin/storage",
                "storage",
                "tiered storage",
                "Where collection data lives across the storage tiers and nodes.", &["guides/datastore.md"]),
            nav_page(
                "/admin/build-jobs",
                "build jobs",
                "Queued index build jobs: their state, recorded progress, transition history and per-version outcomes.", &["guides/datastore.md"]),
            nav_page(
                "/admin/sessions",
                "sessions",
                "Conversation sessions: activity over time and each session turn by turn.", &["guides/getting-started.md", "observability.md"]),
        ],
    },
    NavGroup {
        label: "runbooks",
        pages: &[nav_page(
            "/admin/runbooks",
            "runbooks",
            "Deployed runbooks, shapes and runs, including runs waiting for gate approval.", &["guides/getting-started.md", "ops/mmctl.md"]),
            nav_page(
                "/admin/evaluations",
                "evaluations",
                "Fixed question sets that Server asks and grades: start one, follow it and read its result.", &["guides/console-evaluations.md", "guides/evaluation-cli.md"])],
    },
    NavGroup {
        label: "matrix",
        pages: &[
            nav_tab(
                "/admin/matrix",
                "matrix",
                "status",
                "Whether the structured-evidence plane is reachable, and which evidence layer refuses.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/sources",
                "matrix sources",
                "sources",
                "Matrix data sources: their sync state, checkpoints and recent runs, with probe, introspect and sync.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/document-sources",
                "matrix document sources",
                "document sources",
                "Matrix document sources and query documents: status, skips, denials and sync.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/jobs",
                "matrix jobs",
                "jobs",
                "Matrix jobs that are queued, running, failed or refused, and why.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/journal",
                "matrix journal",
                "journal",
                "Every Matrix operation and refusal, with who caused it and its request id.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/verification",
                "matrix verification",
                "verification",
                "Contracts, metric views and data views, and when each was last verified.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/mappings",
                "matrix mappings",
                "mappings",
                "Matrix mappings, their promotion state and gate history.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/registry",
                "matrix registry",
                "registry",
                "Every applied Matrix asset by kind, its versions and drift from git.", &["guides/console.md"]),
            nav_tab(
                "/admin/matrix/author",
                "matrix author",
                "author",
                "Draft, validate and diff a Matrix asset, then export it to commit or apply it in place.", &["guides/console.md"]),
        ],
    },
    NavGroup {
        label: "inference",
        pages: &[
            nav_tab(
                "/admin/inference",
                "inference endpoints",
                "endpoints",
                "Whether the embedding and reranking endpoints, Lens included, are ready and behaving.", &["guides/inference-endpoints.md", "guides/lens.md"]),
            nav_tab(
                "/admin/inference/bindings",
                "inference bindings",
                "bindings",
                "Which collection uses which inference endpoint, model and dimension, and in what state.", &["guides/inference-endpoints.md"]),
            nav_page(
                "/admin/providers",
                "providers",
                "Configured model providers, whether their credentials resolve, and token spend.", &["guides/managing-key-and-secrets.md", "guides/ollama.md"]),
        ],
    },
    NavGroup {
        label: "access and audit",
        pages: &[
            nav_page(
                "/admin/tokens",
                "tokens",
                "Capability tokens issued to end users: review, issue and revoke them.", &["guides/managing-key-and-secrets.md", "security-posture.md"]),
            nav_tab(
                "/admin/audit",
                "audit",
                "audit trail",
                "Every /v1 request, newest first, attributed to its uid.", &["observability.md", "security-posture.md"]),
            nav_page(
                "/admin/console-actions",
                "console actions",
                "Who did what in the console: each action, its target, outcome and request id.", &["security-posture.md", "observability.md"]),
            nav_tab(
                "/admin/findings",
                "findings",
                "gate findings",
                "Gate findings recorded at write time and by Matrix reconciliation, newest first.", &["observability.md", "api/rest.md"]),
            nav_page(
                "/admin/mcp",
                "mcp",
                "This tenant's MCP activity by tool, its unknown outcomes, and the tokens that can enter MCP.", &["ops/mcp.md", "security-posture.md"]),
            nav_page(
                "/admin/mcp/tool-sets",
                "tool sets",
                "Compiled MCP tool catalog, tenant tool sets, credential preview and file-mode status.", &["ops/mcp.md", "guides/console.md"]),
            nav_page(
                "/admin/console-sessions",
                "console sessions",
                "Signed-in console sessions for this tenant: when each started and was last used, and revoking them.", &["design/console-sessions.md", "security-posture.md"]),
            nav_page(
                "/admin/operators",
                "operators",
                "The console's sign-in mode and identity mapping, and what this console resolved for you.", &["guides/console-proxy-sign-on.md", "design/console-sessions.md", "security-posture.md"]),
        ],
    },
    NavGroup {
        label: "platform",
        pages: &[
            nav_page(
                "/admin/health",
                "health",
                "This instance's readiness, resource use, and live replicas.", &["ops/troubleshooting.md", "observability.md"]),
            nav_page(
                "/admin/settings",
                "settings",
                "What this deployment is configured to do, across Server, Matrix and inference endpoints. Read-only.", &["ops/deployment-runbook.md", "guides/managing-key-and-secrets.md"]),
        ],
    },
];

/// The page registered under nav name `active`, if any.
pub(crate) fn nav_lookup(active: &str) -> Option<(&'static NavGroup, &'static NavPage)> {
    NAV.iter()
        .find_map(|g| g.pages.iter().find(|p| p.name == active).map(|p| (g, p)))
}

/// Eight top-level links, then the active group's sub-tabs. The current page
/// carries `aria-current="page"` (and the `active` class for styling); its
/// group's top-level link carries `active` too. Detail pages (a session, a
/// shape) mark the list page they belong to.
fn nav(active: &str, admin: &AdminCtx, legacy_matrix: bool) -> String {
    let view_only = admin.view_only;
    let current = nav_lookup(active);
    let current_group = current.map(|(g, _)| g.label);
    let groups: String = NAV
        .iter()
        .filter_map(|g| {
            let first = g.pages.iter().find(|p| admin.can_read(p.href))?;
            let in_group = current_group == Some(g.label);
            let attrs = match (
                in_group,
                g.pages.len() == 1 || (legacy_matrix && g.label == "matrix"),
            ) {
                (true, true) => r#" class="active" aria-current="page""#,
                (true, false) => r#" class="active""#,
                _ => "",
            };
            Some(format!(
                r#"<a href="{}"{attrs}>{}</a>"#,
                first.href, g.label
            ))
        })
        .collect();
    // The badge marks any read-only request.
    let badge = if admin.read_only() {
        r#"<span class="badge">view-only</span>"#
    } else {
        ""
    };
    let subnav = match current {
        Some((g, _)) if g.pages.len() > 1 && !(legacy_matrix && g.label == "matrix") => {
            let tabs: String = g
                .pages
                .iter()
                .filter(|p| admin.can_read(p.href))
                .map(|p| {
                    let attrs = if p.name == active {
                        r#" class="active" aria-current="page""#
                    } else {
                        ""
                    };
                    format!(r#"<a href="{}"{attrs}>{}</a>"#, p.href, p.label)
                })
                .collect();
            format!(
                r#"<nav class="subnav" aria-label="{} pages">{tabs}</nav>"#,
                g.label
            )
        }
        _ => String::new(),
    };
    // Sign-out is offered to a console session only: a bearer request has
    // nothing to sign out, and the v1.4 pages stay as they were.
    let signout = match &admin.session {
        Some(_) if !view_only => format!(
            r#"<form class="action" method="post" action="/admin/logout">{}<button type="submit" class="secondary">sign out</button></form>"#,
            csrf_field(admin)
        ),
        _ => String::new(),
    };
    format!(
        r#"<nav aria-label="console"><span class="brand">munarium admin{badge}</span>{groups}{signout}</nav>{subnav}"#
    )
}

/// The header every console page shares (ClearView U2): the title, the
/// page's one-sentence purpose, optional actions (trusted HTML — callers
/// build them with `action`), and the context the numbers below were read
/// in: the credential's tenant, the replica that rendered the page, the
/// store mode, and the time of the read.
fn page_header(admin: &AdminCtx, active: &str, title: &str, actions: &str) -> String {
    let purpose = nav_lookup(active)
        .map(|(_, p)| {
            format!(
                r#"<p class="purpose">{}</p>{}"#,
                charts::esc(p.purpose),
                docs_line(p.docs)
            )
        })
        .unwrap_or_default();
    let actions = if actions.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="actions">{actions}</div>"#)
    };
    // The signed-in operator and role, once a sign-in names one (S-06).
    let operator = admin
        .operator
        .as_ref()
        .map(|o| {
            format!(
                r#" · operator <span class="id" title="{}">{}</span> · role {} · sign-in {}"#,
                charts::esc(&o.subject),
                charts::esc(&o.display),
                o.role.as_str(),
                o.sign_in.as_str()
            )
        })
        .unwrap_or_default();
    format!(
        r#"<header class="pagehead"><div class="headrow"><h1>{}</h1>{actions}</div>{purpose}<p class="context">tenant <code>{}</code>{operator} · instance <code>{}</code> · store {} · read {}</p></header>"#,
        charts::esc(title),
        charts::esc(&admin.tenant.tenant_id),
        charts::esc(&admin.instance),
        admin.store,
        states::utc_text(&chrono::Utc::now()),
    )
}

/// The documentation line under a page's purpose (ClearView U11): each
/// linked document is named by its path under `server/docs/`.
fn docs_line(docs: &[&str]) -> String {
    if docs.is_empty() {
        return String::new();
    }
    let links: Vec<String> = docs
        .iter()
        .map(|d| link(&format!("{DOCS_BASE}{d}"), &format!("docs/{d}")))
        .collect();
    format!(
        r#"<p class="docs">Documentation: {}</p>"#,
        links.join(" · ")
    )
}

fn page(admin: &AdminCtx, active: &str, title: &str, actions: &str, body: &str) -> Html<String> {
    page_with_head(admin, active, title, actions, "", body, false)
}

/// [`page`] with extra trusted `<head>` content, such as the refresh a
/// running job's page carries (ClearView U12).
fn page_with_head(
    admin: &AdminCtx,
    active: &str,
    title: &str,
    actions: &str,
    head: &str,
    body: &str,
    legacy_matrix: bool,
) -> Html<String> {
    let banner = console_banner();
    Html(format!(
        r##"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">{head}<title>{} — munarium admin</title>{}</head><body><a class="skip" href="#main">skip to content</a>{}<main id="main">{banner}{}{body}</main></body></html>"##,
        charts::esc(title),
        charts::STYLE,
        nav(active, admin, legacy_matrix),
        page_header(admin, active, title, actions),
    ))
}

/// A full page for an authenticated admin request.
pub(crate) fn render(admin: &AdminCtx, active: &str, title: &str, body: &str) -> Response {
    page(admin, active, title, "", body).into_response()
}

fn render_legacy_matrix(admin: &AdminCtx, active: &str, title: &str, body: &str) -> Response {
    page_with_head(admin, active, title, "", "", body, true).into_response()
}

/// A full page that reloads itself every `secs` seconds from `path`'s
/// [`refresh_url`], or a plain page when `None`. No script: a
/// `<meta http-equiv="refresh">`, emitted only while there is something to
/// watch (ClearView U12). The handler serves `path` through
/// [`admin_auth_for_page`], so the reloads do not keep a console session
/// from idling out.
pub(crate) fn render_refreshing(
    admin: &AdminCtx,
    active: &str,
    title: &str,
    refresh: Option<(u32, &str)>,
    body: &str,
) -> Response {
    let head = refresh
        .map(|(secs, path)| {
            format!(
                r#"<meta http-equiv="refresh" content="{secs};url={}">"#,
                charts::esc(&refresh_url(path))
            )
        })
        .unwrap_or_default();
    page_with_head(admin, active, title, "", &head, body, false).into_response()
}

/// A full page whose header carries actions (trusted HTML — build them with
/// `action` so a view-only proxy gets the note instead).
pub(crate) fn render_with_actions(
    admin: &AdminCtx,
    active: &str,
    title: &str,
    actions: &str,
    body: &str,
) -> Response {
    page(admin, active, title, actions, body).into_response()
}

/// The honest panel for a page whose ONLY source failed (most commonly: the
/// memory store, no postgres). A missing object answers 404 so scripts and
/// proxies see the truth; everything else stays 200 with the message.
pub(crate) fn error_panel(
    admin: &AdminCtx,
    active: &str,
    title: &str,
    e: &KernelError,
) -> Response {
    let status = match e {
        KernelError::NotFound { .. } => StatusCode::NOT_FOUND,
        _ => StatusCode::OK,
    };
    let body = format!(
        r#"<div class="notice">{} · problem {}</div>"#,
        charts::esc(&e.to_string()),
        problem_of(e)
    );
    (status, page(admin, active, title, "", &body)).into_response()
}

/// The per-section note for a page that still has other sources to show.
/// The "needs the postgres store" framing applies only when that is the
/// reason — a rejected `?window=` is a caller error and says so.
pub(crate) fn store_note(e: &KernelError) -> String {
    let msg = e.to_string();
    let prefix = if msg.contains("postgres") {
        "needs the postgres store: "
    } else {
        ""
    };
    format!(
        r#"<div class="notice">{prefix}{} · problem {}</div>"#,
        charts::esc(&msg),
        problem_of(e)
    )
}

pub(crate) fn notice(admin: &AdminCtx, active: &str, title: &str, msg: &str) -> Response {
    let body = format!(r#"<div class="notice">{}</div>"#, charts::esc(msg));
    render(admin, active, title, &body)
}

pub(crate) fn stale_form(admin: &AdminCtx, active: &str, title: &str) -> Response {
    notice(
        admin,
        active,
        title,
        "stale form (server restarted?) — go back and retry",
    )
}

pub(crate) fn window_of(q: &WindowParam) -> &str {
    q.window.as_deref().unwrap_or("24h")
}

pub(crate) fn window_picker(path: &str, current: &str) -> String {
    let links: String = ["1h", "24h", "7d", "30d"]
        .iter()
        .map(|w| {
            if *w == current {
                format!("<strong>{w}</strong>")
            } else {
                format!(r#"<a href="{path}?window={w}">{w}</a>"#)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    format!(r#"<div class="legend">window: {links}</div>"#)
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct WindowParam {
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub group_by: Option<String>,
}

// ---------------------------------------------------------------------------
// small HTML helpers — every user-derived string passes through esc()
// ---------------------------------------------------------------------------

pub(crate) fn link(href: &str, text: &str) -> String {
    let attrs = if href.starts_with("https://github.com/") {
        DOC_LINK_ATTRS
    } else {
        ""
    };
    format!(
        r#"<a href="{}"{attrs}>{}</a>"#,
        charts::esc(href),
        charts::esc(text)
    )
}

pub(crate) fn opt(s: &Option<String>) -> String {
    s.as_deref()
        .map(charts::esc)
        .unwrap_or_else(|| "—".to_string())
}

pub(crate) fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.to_string()
    }
}

pub(crate) fn pre(text: &str) -> String {
    format!("<pre>{}</pre>", charts::esc(text))
}

pub(crate) fn json_block(v: &serde_json::Value) -> String {
    pre(&serde_json::to_string_pretty(v).unwrap_or_default())
}

/// One path segment, percent-encoded, for an API path the console prints.
pub(crate) fn path_segment(s: &str) -> String {
    inventory::urlencode(s)
}

/// One shell word: bare when it needs no quoting, otherwise single-quoted
/// (POSIX shells, PowerShell and cmd's mmctl all accept the bare form the
/// console's own identifiers use).
pub(crate) fn shell_word(s: &str) -> String {
    let bare = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._:/+=-".contains(c));
    if bare {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The equivalent scripted route of a console detail page (ClearView U7):
/// the API request and, where one exists, the `mmctl` command, as
/// selectable text beside a "complete result" disclosure holding the whole
/// object the API returns. No script: the commands select with one click
/// (`user-select: all`), and the disclosure is a plain `<details>`.
///
/// `api` and `mmctl` are plain text (escaped here). `cli_note` explains a
/// missing CLI command. `value` is the complete result, when the page has
/// one that is not already shown in full.
pub(crate) fn complete_result(
    api: &str,
    mmctl: Option<&str>,
    cli_note: &str,
    value: Option<&serde_json::Value>,
) -> String {
    states::complete_result(api, states::Cli::Mmctl, mmctl, cli_note, value)
}

/// A two-column definition table. Values are TRUSTED HTML — callers escape
/// (or link) them.
pub(crate) fn kv(rows: &[(&str, String)]) -> String {
    let mut out = String::from(r#"<table class="kv">"#);
    for (k, v) in rows {
        out.push_str(&format!("<tr><td>{}</td><td>{v}</td></tr>", charts::esc(k)));
    }
    out.push_str("</table>");
    out
}

/// A data table whose cells are TRUSTED HTML (callers escape), rendered
/// open — unlike `charts::data_table`, which is a chart's collapsed twin.
pub(crate) fn html_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return r#"<div class="empty">none</div>"#.into();
    }
    let mut out = String::from(r#"<table class="data"><tr>"#);
    for h in headers {
        out.push_str(&format!("<th>{}</th>", charts::esc(h)));
    }
    out.push_str("</tr>");
    for row in rows {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{cell}</td>"));
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
    out
}

/// A state with its reserved color, always beside the text label.
pub(crate) fn state_badge(state: &str) -> String {
    format!(
        r#"<span class="swatch" style="background:{}"></span> {}"#,
        charts::state_color(state),
        charts::esc(state)
    )
}

/// Gate-finding severity colors: block → critical, warn → warning, info →
/// series 1 (an informational, not a fault).
pub(crate) fn severity_badge(severity: &str) -> String {
    let color = match severity {
        "block" => "var(--critical)",
        "warn" => "var(--warning)",
        _ => "var(--s1)",
    };
    format!(
        r#"<span class="swatch" style="background:{color}"></span> {}"#,
        charts::esc(severity)
    )
}

/// The tone of a status pill (ClearView U13). Each tone pairs a reserved
/// status color with text that stays legible on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    /// Nothing to report, or a plain fact.
    Neutral,
    Good,
    Warn,
    Bad,
}

/// A pill badge: the state's text label on its status color. The label is
/// always present, so the color is never the only cue.
pub(crate) fn pill(text: &str, tone: Tone) -> String {
    let class = match tone {
        Tone::Neutral => "badge",
        Tone::Good => "badge good",
        Tone::Warn => "badge warn",
        Tone::Bad => "badge bad",
    };
    format!(r#"<span class="{class}">{}</span>"#, charts::esc(text))
}

/// The hidden CSRF field every action form starts with.
pub(crate) fn csrf_field(admin: &AdminCtx) -> String {
    format!(
        r#"<input type="hidden" name="_csrf" value="{}">"#,
        charts::esc(&admin.csrf)
    )
}

/// Either the action form, or — behind a view-only proxy — the note that
/// replaces it.
pub(crate) fn action(admin: &AdminCtx, form: String) -> String {
    if admin
        .operator
        .as_ref()
        .is_some_and(|o| o.role == ConsoleRole::View)
    {
        r#"<span class="viewonly">your console role is view — actions need the mgmt role</span>"#
            .into()
    } else if admin.operator.as_ref().is_some_and(|o| o.role.read_only()) {
        r#"<span class="viewonly">your console role permits reading this page only</span>"#.into()
    } else if admin.view_only {
        r#"<span class="viewonly">view-only passthrough — actions are available on the server's own /admin (mgmt login)</span>"#.into()
    } else {
        form
    }
}

// ---------------------------------------------------------------------------
// CSRF
// ---------------------------------------------------------------------------

/// Stateless synchronizer token: sha256(secret || sha256(secret || cred)),
/// hex. The nested hash blocks length-extension shenanigans without an hmac
/// dependency. Every replica of a database has the same secret, so a form from
/// one replica is accepted by another and after a restart.
fn csrf_token(state: &AppState, headers: &HeaderMap) -> String {
    derive_token(&state.boot_secret, &admin_credential(state, headers))
}

/// `hex(sha256(secret || sha256(secret || ":" || material)))`: the CSRF token
/// over the request's credential (or, for a console session, its id), and
/// the review plan over its fields.
fn derive_token(secret: &str, material: &str) -> String {
    use sha2::Digest as _;
    let inner = sha2::Sha256::digest(format!("{secret}:{material}").as_bytes());
    hex::encode(sha2::Sha256::digest(
        [secret.as_bytes(), &inner[..]].concat(),
    ))
}

fn csrf_ok(admin: &AdminCtx, provided: &str) -> bool {
    ct_eq(&admin.csrf, provided)
}

/// Constant-time comparison over fixed-length hex.
fn ct_eq(expected: &str, provided: &str) -> bool {
    if expected.len() != provided.len() {
        return false;
    }
    expected
        .bytes()
        .zip(provided.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// The review-then-confirm binding for a destructive console action
/// (ClearView U4). The review page embeds this value; the confirmation must
/// return it unchanged. It is bound to:
/// - the operator: `admin.csrf` is derived from the credential the request
///   authenticated with, so another credential computes a different plan;
/// - the tenant the credential belongs to;
/// - the intended action and its target;
/// - the target's current revision (`revision`: a digest of the row the
///   review showed), so a target that changed after review no longer
///   matches;
/// - the request's binding secret (`admin.binding`): the form key of the
///   database for a bearer or v1.4 cookie request, a console session's own
///   secret otherwise, which ends with the session. Either way a review on
///   one replica confirms on another.
///
/// Stateless, like the CSRF token: nothing is stored between review and
/// confirmation. The nested hash is the same construction as `csrf_token`.
pub(crate) fn action_plan(admin: &AdminCtx, action: &str, target: &str, revision: &str) -> String {
    let fields = [
        "plan",
        admin.csrf.as_str(),
        admin.tenant.tenant_id.as_str(),
        action,
        target,
        revision,
    ];
    // Length-prefixed so no field can bleed into its neighbour.
    let mut material = String::new();
    for f in fields {
        material.push_str(&format!("{}:{f};", f.len()));
    }
    derive_token(&admin.binding, &material)
}

/// Whether a submitted plan is the one `action_plan` computes now.
pub(crate) fn plan_ok(
    admin: &AdminCtx,
    action: &str,
    target: &str,
    revision: &str,
    provided: &str,
) -> bool {
    ct_eq(&action_plan(admin, action, target, revision), provided)
}

#[derive(Debug, serde::Deserialize)]
pub struct CsrfOnlyForm {
    #[serde(default)]
    _csrf: String,
}

// ---------------------------------------------------------------------------
// login
// ---------------------------------------------------------------------------

fn token_login_page(state: &AppState, error: Option<&str>, bootstrap_active: bool) -> Html<String> {
    let err = error
        .map(|e| format!(r#"<div class="notice">{}</div>"#, charts::esc(e)))
        .unwrap_or_default();
    let break_glass = state.console.proxy.is_some();
    let (title, path) = if break_glass {
        ("break-glass token sign-in", "/admin/login?token=1")
    } else {
        ("munarium admin", "/admin/login")
    };
    let action = charts::esc(&console_url(path));
    let first_run = if bootstrap_active {
        "<p>A first-run management token was printed to the startup log.</p>"
    } else {
        ""
    };
    let banner = console_banner();
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>munarium admin login</title>{}</head><body>
<form class="login" method="post" action="{action}">
{banner}<h1>{title}</h1>{err}
<label for="token">management token</label>
<input id="token" name="token" type="password" autocomplete="current-password" autofocus>
<button type="submit">sign in</button>
<p>A management token is a credential with the <code>mgmt</code> role for one tenant. Set it in <code>MUNARIUM_STATIC_TOKENS</code> in <code>token:tenant:mgmt</code> form. See the <a href="{DOCS_BASE}guides/getting-started.md"{DOC_LINK_ATTRS}>setup guide</a>.</p>
{first_run}</form></body></html>"#,
        charts::STYLE
    ))
}

async fn login_form(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> Html<String> {
    let active = crate::console_bootstrap::active_hash(&state)
        .await
        .is_ok_and(|hash| hash.is_some());
    token_login_page(&state, None, active)
}

#[derive(serde::Deserialize)]
pub struct LoginForm {
    #[serde(default)]
    token: String,
}

async fn verify_bootstrap(state: &AppState, token: &str) -> Result<Option<String>, Response> {
    crate::console_bootstrap::verify(state, token)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "console bootstrap lookup failed; refusing sign-in");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                token_login_page(
                    state,
                    Some("The first-run sign-in store is unavailable. Try again."),
                    false,
                ),
            )
                .into_response()
        })
}

/// `POST /admin/login`. Under the default `legacy` login this is v1.4: the
/// cookie holds the token. Under `MUNARIUM_CONSOLE_SESSIONS=enabled`, while
/// the console fleet mode is also `enabled` (LOGIN1), it starts a revocable
/// session, sets the cookie to its opaque handle and
/// removes any v1.4 cookie, so the static token no longer sits in the
/// browser. A session handle the browser already carried is signed out
/// first, so the session the new cookie replaces does not stay live,
/// unseen, until it expires. The token check is the same in both modes.
async fn login_submit(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<LoginForm>,
) -> Response {
    let token = form.token.trim();
    let authenticated = state.authenticate(Some(token));
    let proxy_mode = state.console.proxy.is_some();
    let bootstrap_hash = if authenticated.is_err() {
        match verify_bootstrap(&state, token).await {
            Ok(hash) => hash,
            Err(response) => return response,
        }
    } else {
        None
    };
    let bootstrap_active = bootstrap_hash.is_some()
        || crate::console_bootstrap::active_hash(&state)
            .await
            .is_ok_and(|hash| hash.is_some());
    let invalid_proxy_token = || {
        (
            StatusCode::UNAUTHORIZED,
            token_login_page(&state, Some("invalid management token"), false),
        )
            .into_response()
    };
    let tenant = match authenticated {
        Ok(ctx) if ctx.disabled_mode && !proxy_mode => {
            return token_signin(&state, &headers, ctx, token, None).await;
        }
        Ok(ctx) if !ctx.disabled_mode && ctx.role == crate::config::ServerRole::Mgmt => ctx,
        Ok(ctx) if !ctx.disabled_mode => {
            let response = if proxy_mode {
                invalid_proxy_token()
            } else {
                token_login_page(
                    &state,
                    Some("that token is not a management (mgmt) token"),
                    bootstrap_active,
                )
                .into_response()
            };
            return scoped_signin_refusal(&state, &ctx, None, "management_role_required", response)
                .await;
        }
        _ if bootstrap_hash.is_some() => crate::console_bootstrap::tenant(),
        _ => {
            console_audit::record_unscoped_signin_refusal(
                &state.metrics,
                SignInRefusal::InvalidToken,
                "token_invalid",
            );
            return if proxy_mode {
                invalid_proxy_token()
            } else {
                token_login_page(&state, Some("invalid token"), bootstrap_active).into_response()
            };
        }
    };
    let attempt = match state
        .console_audit
        .begin(
            &tenant,
            None,
            if bootstrap_hash.is_some() {
                SignInKind::Bootstrap
            } else {
                SignInKind::Token
            },
            None,
            ServerAction::SignIn,
        )
        .await
    {
        Ok(attempt) => attempt,
        Err(_) => return signin_audit_unavailable(),
    };
    let response = token_signin(&state, &headers, tenant, token, bootstrap_hash.as_deref()).await;
    let outcome = match response.status() {
        StatusCode::SEE_OTHER => Completion::Ok,
        StatusCode::CONFLICT => Completion::Refused("session_mode_changed"),
        _ => Completion::Failed,
    };
    finish_signin(&state, attempt, outcome).await;
    response
}

async fn token_signin(
    state: &AppState,
    headers: &HeaderMap,
    ctx: TenantCtx,
    token: &str,
    bootstrap_hash: Option<&str>,
) -> Response {
    let bootstrap_active = bootstrap_hash.is_some();
    // The login this replica serves now (LOGIN1): sessions only when its
    // setting allows them and the fleet mode is enabled. Read only for a
    // credential that may sign in, and never under the default setting.
    let sessions = if state.console.settings.sessions() {
        match crate::replica_fleet::session_epoch(state).await {
            Ok(epoch) => epoch.is_some(),
            Err(e) => {
                tracing::warn!(error = %e, "console fleet mode unreadable; no sign-in");
                return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        token_login_page(state, Some(
                            "the console login mode could not be read (database unavailable); try again",
                        ), bootstrap_active),
                    )
                        .into_response();
            }
        }
    } else {
        false
    };
    if sessions {
        if let Some(old) = cookie_value(headers, state.console.settings.cookie_name()) {
            // Only a handle this browser holds can be named here, and
            // signing it out only ends a session: it grants nothing.
            if let Err(e) = crate::console_sessions::sign_out(state, &old).await {
                tracing::warn!(error = %e, "the replaced console session could not be signed out");
                return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        token_login_page(state, Some(
                            "the previous console session could not be signed out (session store unavailable), so no new one was started; try again",
                        ), bootstrap_active),
                    )
                        .into_response();
            }
        }
        let created = match bootstrap_hash {
            Some(hash) => crate::console_sessions::create_bootstrap(state, &ctx, hash).await,
            None => crate::console_sessions::create(state, &ctx, token).await,
        };
        match created {
            Ok(None) => (
                StatusCode::CONFLICT,
                token_login_page(
                    state,
                    Some("the console login mode changed while signing in; sign in again"),
                    bootstrap_active,
                ),
            )
                .into_response(),
            Ok(Some(handle)) => {
                let mut resp = Redirect::to("/admin").into_response();
                append_cookie(&mut resp, &state.console.settings.set_cookie(&handle));
                append_cookie(&mut resp, &state.console.settings.clear_legacy_cookie());
                resp
            }
            Err(e) => {
                tracing::warn!(error = %e, "console session could not be created");
                (
                        StatusCode::SERVICE_UNAVAILABLE,
                        token_login_page(state, Some(
                            "the console session could not be started (session store unavailable); try again",
                        ), bootstrap_active),
                    )
                        .into_response()
            }
        }
    } else if state.console.proxy.is_some() {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            token_login_page(
                state,
                Some("break-glass sign-in requires the enabled console fleet mode"),
                false,
            ),
        )
            .into_response()
    } else {
        let cookie = state.console.settings.set_legacy_cookie(token);
        let mut resp = Redirect::to("/admin").into_response();
        resp.headers_mut().insert(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_str(&cookie)
                .unwrap_or(axum::http::HeaderValue::from_static("")),
        );
        resp
    }
}

/// `POST /admin/logout` — sign-out (ClearView U10). CSRF-protected like
/// every console form. A console session is revoked in the shared store, so
/// every replica refuses its handle from the next request, and its cookie is
/// cleared; a v1.4 cookie is just cleared. If the store cannot record the
/// sign-out, the response says so and the session stays as it was.
async fn logout(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<CsrfOnlyForm>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let run = logout_attempt(&state, &headers, &admin, &form._csrf);
    if admin.tenant.disabled_mode {
        run.await.1
    } else {
        console_audit::record_action(&state, &admin, ServerAction::SignOut, run).await
    }
}

async fn logout_attempt(
    state: &AppState,
    headers: &HeaderMap,
    admin: &AdminCtx,
    csrf: &str,
) -> (Completion, Response) {
    if !csrf_ok(admin, csrf) {
        return Completion::Refused("csrf").respond(stale_form(admin, "overview", "Sign out"));
    }
    let direct = state
        .console
        .proxy
        .as_ref()
        .filter(|p| p.direct.is_some() && admin.operator.is_some());
    let location = if direct.is_some() {
        "/".to_owned()
    } else if admin.operator.is_some() {
        states::proxy_sign_out_path(
            state
                .console
                .proxy
                .as_ref()
                .and_then(|proxy| proxy.sign_out_url.as_ref())
                .map(reqwest::Url::as_str),
        )
    } else if state.console.proxy.is_some() {
        "/admin/login?token=1".to_owned()
    } else {
        "/admin/login".to_owned()
    };
    let mut resp = Redirect::to(&location).into_response();
    if admin.session.is_some() {
        let settings = &state.console.settings;
        if let Some(handle) = cookie_value(headers, settings.cookie_name()) {
            match crate::console_sessions::sign_out(state, &handle).await {
                Ok(Some(nonce)) if admin.operator.is_some() && direct.is_none() => {
                    // Carry the challenge across the IdP's logout redirect so
                    // the landing page can start a new authorization in one click.
                    append_cookie(&mut resp, &reentry_cookie(settings, &nonce, 600));
                }
                Ok(_) => {}
                Err(e) => {
                    let mut failed = notice(
                        admin,
                        "overview",
                        "Sign out",
                        &format!("sign-out was not recorded, so the session is still active: {e}"),
                    );
                    *failed.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
                    return Completion::Failed.respond(failed);
                }
            }
        }
        if let Some(auth) = direct {
            if let Some(end) = auth.verifier.end_session().await {
                resp = Redirect::to(end.as_str()).into_response();
            }
        }
        append_cookie(&mut resp, &settings.clear_cookie());
    } else if crate::rest::bearer(headers).is_none() {
        append_cookie(&mut resp, &state.console.settings.clear_legacy_cookie());
    }
    Completion::Ok.respond(resp)
}

/// Merged into the REST router BEFORE with_state — the shared capture
/// middleware then wraps these routes too (metrics only; /admin is not /v1,
/// so interactions are never recorded for dashboard polling).
pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let console = Router::new()
        // monitoring
        .route("/admin", get(monitoring::overview))
        .route("/admin/", get(monitoring::overview))
        .route("/admin/traffic", get(monitoring::traffic))
        .route("/admin/endpoints", get(monitoring::endpoints))
        .route("/admin/usage", get(monitoring::usage))
        .route("/admin/health", get(monitoring::health))
        // control plane: runbooks hub + viewers + the gate action
        .route("/admin/runbooks", get(runbooks::hub))
        .route("/admin/runbooks/{name}", get(runbooks::runbook))
        .route("/admin/shapes/{shape_ref}", get(runbooks::shape))
        .route("/admin/chronology-rules/{name}", get(runbooks::chronology))
        .route("/admin/runs/{run_id}", get(runbooks::run))
        // GET reviews; the v1.4 POST also reviews now (ClearView U4) and
        // only the typed confirmation below approves, under a heavy
        // admission slot (R7).
        .route(
            "/admin/runs/{run_id}/steps/{ordinal}/approve",
            get(runbooks::approve_review_page).post(runbooks::approve),
        )
        .route(
            runbooks::APPROVE_CONFIRM_ROUTE,
            post(runbooks::approve_confirm),
        )
        // control plane: inventory
        .route("/admin/providers", get(inventory::providers))
        .route("/admin/collections", get(inventory::collections))
        .route("/admin/storage", get(storage::storage))
        // ClearView U12: build jobs, read-only, from the R9 progress and
        // event records and the R6 per-version outcomes.
        .route("/admin/build-jobs", get(jobs::list))
        .route("/admin/build-jobs/{job_id}", get(jobs::detail))
        .route("/admin/collections/{id}", get(inventory::collection))
        .route(
            "/admin/collections/{id}/actions/{operation}",
            get(inventory::collection_action_review).post(inventory::collection_action_confirm),
        )
        .route("/admin/sessions", get(inventory::sessions))
        .route("/admin/sessions/{id}", get(inventory::session))
        .route("/admin/tokens", get(inventory::tokens))
        // GET shows the issue form or a review; only a reviewed POST mints.
        .route(
            "/admin/tokens/issue",
            get(inventory::token_issue_page).post(inventory::token_issue),
        )
        // GET reviews; the v1.4 POST also reviews now (ClearView U4) and
        // only the typed confirmation below acts.
        .route(
            "/admin/tokens/{jti}/revoke",
            get(inventory::token_revoke_review).post(inventory::token_revoke),
        )
        .route(
            "/admin/tokens/{jti}/revoke/confirm",
            post(inventory::token_revoke_confirm),
        )
        .route("/admin/audit", get(inventory::audit))
        .route("/admin/findings", get(inventory::findings))
        .route("/admin/console-sessions", get(console_sessions::list))
        // ClearView §9.3: MCP activity, read-only; revocation is the token
        // review above.
        .route("/admin/mcp", get(mcp::page))
        .route(
            mcp::WHOLE_TABLE_READS_PATH,
            get(mcp::whole_table_reads_page),
        )
        .merge(mcp_tool_sets::routes())
        .route(
            "/admin/console-sessions/{session_id}/revoke",
            get(console_sessions::revoke_review_page),
        )
        .route(
            "/admin/console-sessions/{session_id}/revoke/confirm",
            post(console_sessions::revoke_confirm),
        )
        .route("/admin/login", get(login_form).post(login_submit))
        .route("/admin/logout", post(logout))
        // 1.6.0 pages (unit S-01): each module owns its routes, so the unit
        // that implements a page changes only its own module.
        .merge(attention::routes())
        .merge(approvals::routes())
        .merge(reviews::routes())
        .merge(evaluations::routes())
        .merge(matrix::routes())
        .merge(inference::routes())
        .merge(console_actions::routes())
        .merge(operators::routes())
        .merge(settings::routes())
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            form_body,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            proxy_console,
        ));
    let console = if state
        .console
        .proxy
        .as_ref()
        .is_some_and(|p| p.direct.is_some())
    {
        console.route(crate::console_oidc::CALLBACK, get(direct::callback))
    } else {
        console
    };
    // Let the IdP return to the origin without starting another sign-in.
    let console = if state.console.proxy.is_some() {
        console.route("/", get(proxy_signed_out))
    } else {
        console
    };
    console.layer(axum::middleware::from_fn_with_state(
        state,
        console_response,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    mod approval_tests;
    mod direct_tests;
    mod evaluation;
    use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StoreKind};
    use tower::ServiceExt;

    fn test_config(auth: AuthMode) -> Config {
        Config {
            http_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            ops_addr: "127.0.0.1:0".into(),
            store: StoreKind::Memory,
            database_url: None,
            platform: None,
            auth,
            shutdown_grace_secs: 1,
            token_keys: Default::default(),
            token_secret: Some("test-secret-for-the-admin-tests".into()),
            token_ttl_secs: 3600,
            require_uid: false,
            interaction_body_max: 32768,
            token_revocation_check: false,
            matrix_base_url: None,
            matrix_management: Default::default(),
            matrix_admin_url: None,
            outbound: munarium_providers::outbound::OutboundPolicy::required(),
            max_concurrency: 4,
            db_max_conns: 2,
            idempotency_ttl_secs: 86_400,
            replica_count: 1,
            registry_ttl_secs: 15,
            session_idle_ttl_secs: 0,
            evidence_purge_interval_secs: 0,
            managed_provider_diagnostics: false,
            max_tokens: munarium_api_types::MaxTokensBudgets::default(),
            instance_id: "test-instance".into(),
            source_store: SourceStoreConfig::Mem,
            doc_intel: DocIntelConfig::None,
        }
    }

    /// One mgmt token ("m"), one rw token ("w"), and an rw token of ANOTHER
    /// tenant ("w2") — the cross-tenant refusal needs it.
    fn static_auth() -> AuthMode {
        AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            ("w".into(), "t".into(), crate::config::StaticRole::Rw),
            ("w2".into(), "t2".into(), crate::config::StaticRole::Rw),
        ])
    }

    async fn state(auth: AuthMode) -> Arc<AppState> {
        AppState::new(test_config(auth)).await.expect("state")
    }

    #[tokio::test]
    async fn matrix_status_ignores_the_retired_console_url() {
        let mut cfg = test_config(static_auth());
        cfg.matrix_admin_url = Some("https://matrix.example.com/admin/".into());
        let state = AppState::new(cfg).await.expect("state");
        let body = body_string(get(&state, "/admin/matrix", Some("m"), false).await).await;
        assert!(body.contains("data-state=\"not-configured\""), "{body}");
        assert!(!body.contains("matrix.example.com"), "{body}");
    }

    pub(super) async fn body_string(resp: Response) -> String {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub(super) async fn get(
        state: &Arc<AppState>,
        path: &str,
        bearer: Option<&str>,
        view_only: bool,
    ) -> Response {
        let mut req = axum::http::Request::get(path);
        if let Some(b) = bearer {
            req = req.header("authorization", format!("Bearer {b}"));
        }
        if view_only {
            req = req.header(VIEW_ONLY_HEADER, "1");
        }
        crate::rest::router(state.clone())
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn post_form(state: &Arc<AppState>, path: &str, bearer: &str, form: &str) -> Response {
        crate::rest::router(state.clone())
            .oneshot(
                axum::http::Request::post(path)
                    .header("authorization", format!("Bearer {bearer}"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(axum::body::Body::from(form.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn audit_rows(
        state: &AppState,
        tenant: &str,
        action: &str,
    ) -> Vec<crate::console_audit::ConsoleAction> {
        state
            .console_audit
            .list(
                tenant,
                &crate::console_audit::ReportQuery {
                    action: Some(action.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .rows
    }

    #[tokio::test]
    async fn s05_console_action_report_is_tenant_scoped_and_matches_grpc() {
        use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
        let AuthMode::Static(mut tokens) = static_auth() else {
            unreachable!()
        };
        tokens.push((
            "other-mgmt".into(),
            "t2".into(),
            crate::config::StaticRole::Mgmt,
        ));
        let state = state(AuthMode::Static(tokens)).await;
        let path = "/admin/runs/run-secret-marker/steps/3/approve/confirm";
        let form = "_csrf=csrf-secret-marker&plan=plan-secret-marker&confirm=confirm-secret-marker&rw_token=credential-secret-marker";
        let response = post_form(&state, path, "m", form).await;
        let id = response.headers()["x-request-id"]
            .to_str()
            .unwrap()
            .to_owned();
        // A refused authenticated attempt is one row. A bad credential
        // cannot assign its attempt to any tenant.
        post_form(&state, path, "invalid-credential", form).await;
        let rows = audit_rows(&state, "t", "run.step.approve").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, "refused");
        assert_eq!(rows[0].refusal_code.as_deref(), Some("csrf"));
        assert_eq!(rows[0].id.to_string(), id);

        let mutation = "/admin/tokens/issue";
        let response = post_form(&state, mutation, "m", "_csrf=csrf-secret-marker").await;
        assert!(response.headers().contains_key("x-request-id"));
        let rows = audit_rows(&state, "t", "token.issue").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].refusal_code.as_deref(), Some("csrf"));
        let page = get(
            &state,
            "/admin/console-actions?operator=&product=&action=&outcome=&from=&to=",
            Some("m"),
            false,
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        let page = body_string(page).await;
        assert!(page.contains("run.step.approve"));
        assert!(!page.contains("secret-marker"));

        let query = "/v1/reports/console-actions?action=run.step.approve&limit=1";
        let rest = send(
            &state,
            axum::http::Request::get(query)
                .header("authorization", "Bearer m")
                .header("x-munarium-uid", "operator")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(rest.status(), StatusCode::OK);
        let rest = body_string(rest).await;
        assert!(!rest.contains("secret-marker"));
        let rpc = crate::grpc_api::ServerApiSvc::new(state.clone());
        let request = |token: &str| {
            let mut r = tonic::Request::new(pb::ServerApiRequest {
                query_parameters: vec![
                    pb::ServerApiParameter {
                        name: "action".into(),
                        value: "run.step.approve".into(),
                    },
                    pb::ServerApiParameter {
                        name: "limit".into(),
                        value: "1".into(),
                    },
                ],
                ..Default::default()
            });
            r.metadata_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            r.metadata_mut()
                .insert("munarium-uid", "operator".parse().unwrap());
            r
        };
        let grpc = rpc
            .console_actions_report(request("m"))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(grpc.status, 200);
        assert_eq!(grpc.body, rest.into_bytes());
        assert_eq!(
            rpc.console_actions_report(request("w"))
                .await
                .unwrap_err()
                .code(),
            tonic::Code::PermissionDenied
        );
        let other = rpc
            .console_actions_report(request("other-mgmt"))
            .await
            .unwrap()
            .into_inner();
        let other: serde_json::Value = serde_json::from_slice(&other.body).unwrap();
        assert_eq!(other["rows"], serde_json::json!([]));
        let empty =
            body_string(get(&state, "/admin/console-actions", Some("other-mgmt"), false).await)
                .await;
        assert!(!empty.contains("run.step.approve"));
    }

    async fn s05_writer_contract(state: &AppState) {
        use crate::console_audit::{self as audit, Completion, ReportQuery, ServerAction};
        let tenant = TenantCtx {
            tenant_id: format!("s05-audit-{}", uuid::Uuid::new_v4().simple()),
            role: crate::config::ServerRole::Mgmt,
            disabled_mode: false,
        };
        let other = TenantCtx {
            tenant_id: format!("{}-other", tenant.tenant_id),
            ..tenant.clone()
        };
        let operator = Operator {
            issuer: "issuer".into(),
            subject: "operator-subject".into(),
            display: "Operator".into(),
            role: ConsoleRole::Mgmt,
            sign_in: SignInKind::Proxy,
        };
        let first = state
            .console_audit
            .begin(
                &tenant,
                None,
                operator.sign_in,
                Some(&operator),
                ServerAction::SignIn,
            )
            .await
            .unwrap();
        let second = state
            .console_audit
            .begin(
                &tenant,
                None,
                operator.sign_in,
                Some(&operator),
                ServerAction::SignOut,
            )
            .await
            .unwrap();
        state
            .console_audit
            .begin(
                &other,
                None,
                operator.sign_in,
                Some(&operator),
                ServerAction::SignInRefused,
            )
            .await
            .unwrap()
            .finish(&state.console_audit, Completion::Refused("forbidden"))
            .await
            .unwrap();
        first
            .finish(&state.console_audit, Completion::Ok)
            .await
            .unwrap();
        let q = ReportQuery {
            operator: Some("operator-subject".into()),
            product: Some("server".into()),
            limit: Some(1),
            ..Default::default()
        };
        let page = state
            .console_audit
            .list(&tenant.tenant_id, &q)
            .await
            .unwrap();
        assert_eq!(page.rows[0].outcome, "unknown");
        assert_eq!(page.rows[0].action, "sign-out");
        assert_eq!(page.rows[0].subject.as_deref(), Some("operator-subject"));
        let q = ReportQuery {
            cursor: page.next_cursor,
            ..q
        };
        let page = state
            .console_audit
            .list(&tenant.tenant_id, &q)
            .await
            .unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].action, "sign-in");
        assert_eq!(page.rows[0].outcome, "ok");
        assert!(page.next_cursor.is_none());
        let refused = audit_rows(state, &other.tenant_id, "sign-in.refused").await;
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].outcome, "refused");
        second
            .finish(&state.console_audit, Completion::Failed)
            .await
            .unwrap();
        let rows = audit_rows(state, &tenant.tenant_id, "sign-out").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, "failed");

        let apply = state
            .console_audit
            .begin(
                &tenant,
                None,
                operator.sign_in,
                Some(&operator),
                ServerAction::MatrixAuthor {
                    action: audit::MatrixAuthorAction::Apply,
                    target: Some("sample@2"),
                    decision: Some(("decision-42", Some("Approved change"))),
                },
            )
            .await
            .unwrap();
        let apply_id = apply.id();
        apply
            .finish(&state.console_audit, Completion::Ok)
            .await
            .unwrap();
        let report = state
            .console_audit
            .list_matching(&tenant.tenant_id, &ReportQuery::default(), Some(apply_id))
            .await
            .unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].id, apply_id);
        assert_eq!(report.rows[0].product, "matrix");
        assert_eq!(report.rows[0].decision_id.as_deref(), Some("decision-42"));
        assert_eq!(report.rows[0].reason.as_deref(), Some("Approved change"));
        let report = state
            .console_audit
            .list_matching(&other.tenant_id, &ReportQuery::default(), Some(apply_id))
            .await
            .unwrap();
        assert!(report.rows.is_empty());

        let mapping_decision = "d".repeat(256);
        let mapping = state
            .console_audit
            .begin(
                &tenant,
                None,
                operator.sign_in,
                Some(&operator),
                ServerAction::Matrix {
                    action: "matrix.mapping.promote",
                    target: "sample",
                    decision: Some((&mapping_decision, None)),
                },
            )
            .await
            .unwrap();
        let report = state
            .console_audit
            .list_matching(
                &tenant.tenant_id,
                &ReportQuery::default(),
                Some(mapping.id()),
            )
            .await
            .unwrap();
        assert_eq!(
            report.rows[0].decision_id.as_deref(),
            Some(mapping_decision.as_str())
        );
        assert!(report.rows[0].reason.is_none());

        audit::record_unscoped_signin_refusal(
            &state.metrics,
            audit::SignInRefusal::InvalidToken,
            "token_invalid",
        );
        assert_eq!(
            state
                .metrics
                .counter_sum("munarium_console_signin_refused_total", "invalid-token"),
            1
        );
    }

    #[tokio::test]
    async fn s05_console_action_store_on_memory() {
        let state = state(static_auth()).await;
        s05_writer_contract(&state).await;
    }

    async fn s05_postgres_state() -> Option<(Arc<AppState>, String)> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("S-05 PostgreSQL test requires MUNARIUM_TEST_DATABASE_URL");
            return None;
        };
        let tenant = format!("s05-{}", uuid::Uuid::new_v4().simple());
        let mut config = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        config.store = StoreKind::Postgres;
        config.database_url = Some(url);
        let state = AppState::new(config).await.unwrap();
        Some((state, tenant))
    }

    #[tokio::test]
    async fn s05_console_action_store_and_issue_on_postgres() {
        let Some((state, tenant)) = s05_postgres_state().await else {
            return;
        };
        s05_writer_contract(&state).await;

        let path = "/admin/tokens/issue";
        let review = body_string(get(&state, TOKEN_REVIEW, Some("m"), false).await).await;
        let form = |csrf: &str| token_confirmation(&review, csrf);
        post_form(&state, path, "m", &form("invalid-csrf-marker")).await;
        let response = post_form(&state, path, "m", &form(&csrf_for(&state, "m"))).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_string(response).await;
        assert!(body.contains("token minted"), "{body}");
        let rows = audit_rows(&state, &tenant, "token.issue").await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].outcome, "ok");
        let jti = rows[0].target.as_deref().unwrap();
        assert!(jti.starts_with("tok-"));
        let token = crate::reports_api::op_get_token(&state, &tenant, jti)
            .await
            .unwrap();
        assert_eq!(token.issued_by, "admin-console");
        assert_eq!(rows[1].refusal_code.as_deref(), Some("csrf"));
    }

    #[tokio::test]
    async fn s05_console_issue_records_operator_subject_on_postgres() {
        use axum::extract::FromRequest;

        let Some((state, tenant)) = s05_postgres_state().await else {
            return;
        };
        // S-06 resolves the operator during authentication. Supply that
        // context directly and call the same issuance path as the handler.
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            axum::http::HeaderValue::from_static("Bearer m"),
        );
        let mut admin = admin_auth(&state, &headers).await.unwrap();
        admin.operator = Some(Operator {
            issuer: "fixture-issuer".into(),
            subject: "fixture-operator-subject".into(),
            display: "Fixture Operator".into(),
            role: ConsoleRole::Mgmt,
            sign_in: SignInKind::Proxy,
        });
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let claims = URL_SAFE_NO_PAD.encode(
            serde_json::json!({
                "uid": "fixture-recipient", "access_level": 1, "scopes": ["query"], "ttl_secs": 60
            })
            .to_string(),
        );
        let plan = action_plan(
            &admin,
            "token.issue",
            &tenant,
            &crate::state::request_hash(claims.as_bytes()),
        );
        let request = axum::http::Request::post("/admin/tokens/issue")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(format!(
                "_csrf={}&plan={plan}&claims={claims}",
                admin.csrf
            )))
            .unwrap();
        let form = axum::Form::<inventory::IssueForm>::from_request(request, &state).await;
        let response = inventory::token_issue_as(&state, &admin, form).await;
        assert_eq!(response.status(), StatusCode::OK);

        let rows = audit_rows(&state, &tenant, "token.issue").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, "ok");
        let jti = rows[0].target.as_deref().unwrap();
        let token = crate::reports_api::op_get_token(&state, &tenant, jti)
            .await
            .unwrap();
        assert_eq!(token.issued_by, "fixture-operator-subject");
    }

    pub(super) fn csrf_for(state: &AppState, bearer: &str) -> String {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            axum::http::HeaderValue::from_str(&format!("Bearer {bearer}")).unwrap(),
        );
        csrf_token(state, &headers)
    }

    #[tokio::test]
    async fn authoring_pages_are_gone_and_the_nav_says_so() {
        let state = state(static_auth()).await;
        let resp = get(&state, "/admin/health", Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(!body.contains("authoring"), "{body}");
        // Grouped navigation (U1): every group is a top-level link on every
        // page, and each control-plane page is reachable and marked current
        // within its group.
        for group in NAV {
            assert!(
                body.contains(&format!(r#"href="{}""#, group.pages[0].href)),
                "nav lacks group {}: {body}",
                group.label
            );
        }
        for name in ["runbooks", "collections", "tokens", "audit", "findings"] {
            let (_, page) = nav_lookup(name).expect("registered");
            let body = body_string(get(&state, page.href, Some("m"), false).await).await;
            assert!(
                body.contains(&format!(r#"aria-current="page">{}</a>"#, page.label)),
                "nav lacks {name}: {body}"
            );
        }
        let resp = get(&state, "/admin/authoring", Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// The v1.4 console URLs. Bookmarks to any of them must keep working
    /// through the navigation reorganization (COMPAT-T5).
    const V14_PAGES: &[&str] = &[
        "/admin",
        "/admin/traffic",
        "/admin/endpoints",
        "/admin/usage",
        "/admin/providers",
        "/admin/runbooks",
        "/admin/collections",
        "/admin/storage",
        "/admin/sessions",
        "/admin/tokens",
        "/admin/audit",
        "/admin/findings",
        "/admin/matrix",
        "/admin/health",
    ];

    /// Implemented navigation pages added after v1.4.
    const NEW_PAGES: &[&str] = &[
        "/admin/reviews",
        "/admin/evaluations",
        "/admin/console-sessions",
        "/admin/build-jobs",
        "/admin/mcp",
        "/admin/mcp/tool-sets",
        "/admin/console-actions",
        "/admin/matrix/journal",
        "/admin/matrix/verification",
        "/admin/matrix/mappings",
        "/admin/matrix/registry",
    ];

    /// Navigation pages planned for 1.6.0 (unit S-01 registers them; each
    /// serves the "not yet available" panel until its own unit lands).
    const PAGES_1_6: &[&str] = &[
        "/admin/attention",
        "/admin/matrix/sources",
        "/admin/matrix/document-sources",
        "/admin/matrix/jobs",
        "/admin/matrix/author",
        "/admin/inference",
        "/admin/inference/bindings",
        "/admin/operators",
        "/admin/settings",
    ];

    #[tokio::test]
    async fn tool_sets_console_lists_catalog_metadata() {
        let state = state(static_auth()).await;
        let path = "/admin/mcp/tool-sets";
        let response = get(&state, path, Some("m"), false).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = body_string(response).await;
        assert!(body.contains("<h1>Tool sets</h1>"));
        assert!(body.contains(r#"href="/admin/mcp/tool-sets" class="active" aria-current="page""#));
        for tool in crate::mcp_tools::CATALOG {
            let description = charts::esc(tool.description);
            let row = body
                .split("</tr>")
                .find(|row| row.contains(&description))
                .unwrap_or_else(|| panic!("missing catalog row for {}", tool.name));
            assert!(row.contains(tool.name), "{row}");
            let operation = if tool.read_only { "read" } else { "write" };
            assert!(
                row.to_ascii_lowercase().contains(&format!(">{operation}<")),
                "{row}"
            );
            for scope in tool.scopes {
                assert!(row.contains(scope), "{row}");
            }
        }
    }

    #[tokio::test]
    async fn tool_sets_console_reads_file_mode_per_tenant_and_is_read_only() {
        let auth = AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            ("m2".into(), "t2".into(), crate::config::StaticRole::Mgmt),
        ]);
        let file = std::sync::Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                br#"{
                    "version": 1,
                    "sets": [
                        {"tenant": "t", "name": "research", "enabled": false},
                        {"tenant": "t", "name": "support-desk", "version": 3, "enabled": true, "tools": ["get_evidence", "search"]},
                        {"tenant": "t", "name": "archive-ops", "version": 2, "enabled": false, "tools": ["list"]},
                        {"tenant": "t2", "name": "other-desk", "version": 4, "enabled": true, "tools": ["ask"]}
                    ]
                }"#,
            )
            .expect("valid tool sets file"),
        );
        let digest = file.digest().to_string();
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            tool_sets_file: Some(file),
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(auth), settings)
            .await
            .expect("state with tool sets file");

        let path = "/admin/mcp/tool-sets";
        let resp_t = get(&state, path, Some("m"), false).await;
        assert_eq!(resp_t.status(), StatusCode::OK, "{path} for tenant t");
        let body_t = body_string(resp_t).await;
        html_checks::assert_operable(path, &body_t);
        assert!(
            body_t.contains("MUNARIUM_MCP_TOOL_SETS_FILE"),
            "missing file-mode notice: {body_t}"
        );
        assert!(
            body_t.contains(&digest),
            "missing file SHA-256 digest {digest}: {body_t}"
        );

        let research_t = body_t
            .split("</tr>")
            .find(|row| row.contains("<code>research</code>"))
            .unwrap_or_else(|| panic!("missing research row for tenant t: {body_t}"));
        assert!(research_t.contains("/mcp"), "{research_t}");
        assert!(
            research_t.to_ascii_lowercase().contains("disabled"),
            "{research_t}"
        );
        assert!(
            research_t.to_ascii_lowercase().contains("builtin"),
            "{research_t}"
        );

        let support_row = body_t
            .split("</tr>")
            .find(|row| row.contains("<code>support-desk</code>"))
            .unwrap_or_else(|| panic!("missing support-desk row for tenant t: {body_t}"));
        assert!(support_row.contains("/mcp/support-desk"), "{support_row}");
        assert!(support_row.contains("3"), "{support_row}");
        assert!(
            support_row.to_ascii_lowercase().contains("enabled"),
            "{support_row}"
        );
        assert!(
            support_row.to_ascii_lowercase().contains("file"),
            "{support_row}"
        );
        let search_pos = support_row
            .find("search")
            .expect("support-desk lists search");
        let evidence_pos = support_row
            .find("get_evidence")
            .expect("support-desk lists get_evidence");
        assert!(
            search_pos < evidence_pos,
            "tools must be displayed in catalog order: {support_row}"
        );

        let archive_row = body_t
            .split("</tr>")
            .find(|row| row.contains("<code>archive-ops</code>"))
            .unwrap_or_else(|| panic!("missing archive-ops row for tenant t: {body_t}"));
        assert!(archive_row.contains("/mcp/archive-ops"), "{archive_row}");
        assert!(archive_row.contains("2"), "{archive_row}");
        assert!(
            archive_row.to_ascii_lowercase().contains("disabled"),
            "{archive_row}"
        );
        assert!(archive_row.contains("list"), "{archive_row}");

        assert!(
            !body_t.contains("other-desk"),
            "tenant t must not see tenant t2 sets: {body_t}"
        );
        for tag in html_checks::tags(&body_t) {
            if !tag.closing && tag.name == "form" {
                let action = tag.attr("action").unwrap_or_default();
                assert!(
                    action == "/admin/mcp/tool-sets/preview" || action == "/admin/logout",
                    "unexpected write form in file mode: action={action}"
                );
            }
        }

        let resp_t2 = get(&state, path, Some("m2"), false).await;
        assert_eq!(resp_t2.status(), StatusCode::OK, "{path} for tenant t2");
        let body_t2 = body_string(resp_t2).await;
        html_checks::assert_operable(path, &body_t2);
        let research_t2 = body_t2
            .split("</tr>")
            .find(|row| row.contains("<code>research</code>"))
            .unwrap_or_else(|| panic!("missing research row for tenant t2: {body_t2}"));
        assert!(
            research_t2.to_ascii_lowercase().contains("enabled"),
            "{research_t2}"
        );
        let other_row = body_t2
            .split("</tr>")
            .find(|row| row.contains("<code>other-desk</code>"))
            .unwrap_or_else(|| panic!("missing other-desk row for tenant t2: {body_t2}"));
        assert!(other_row.contains("/mcp/other-desk"), "{other_row}");
        assert!(other_row.contains("4"), "{other_row}");
        assert!(other_row.contains("ask"), "{other_row}");
        assert!(
            !body_t2.contains("support-desk") && !body_t2.contains("archive-ops"),
            "tenant t2 must not see tenant t sets: {body_t2}"
        );
    }

    #[cfg(feature = "code-mode")]
    #[tokio::test]
    async fn code_mode_credential_preview_without_worker_hides_compute() {
        check_credential_preview(None).await;
    }

    #[cfg(feature = "code-mode")]
    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "requires isolated PostgreSQL")]
    async fn code_mode_credential_preview_rechecks_switch_and_scopes() {
        let (_db, url) = crate::quota_tests::isolated_database()
            .await
            .expect("MUNARIUM_TEST_DATABASE_URL must be set to run this test");
        check_credential_preview(Some(url)).await;
    }

    #[cfg(feature = "code-mode")]
    async fn check_credential_preview(url: Option<String>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sets.json");
        let write = |on: bool| {
            std::fs::write(&path,serde_json::json!({
            "version":1,"sets":[{"name":"evidence","tenant":"t","enabled":true}],
            "compute_evidence":[{"tenant":"t","enabled":on,"changed_by":"ops","decision_id":"dec"}]
        }).to_string()).unwrap()
        };
        write(true);
        let mut config = test_config(static_auth());
        let with_worker = url.is_some();
        if with_worker {
            config.store = StoreKind::Postgres;
            config.database_url = url;
        }
        let settings = crate::mcp::McpSettings {
            compute: with_worker.then(crate::mcp_compute::test_config),
            ..crate::mcp::McpSettings::from_lookup(|k| match k {
                "MUNARIUM_MCP" | "MUNARIUM_MCP_TOOL_SETS" => Some("enabled".into()),
                "MUNARIUM_MCP_TOOL_SETS_FILE" => Some(path.to_string_lossy().into_owned()),
                _ => None,
            })
            .unwrap()
        };
        let state = AppState::new_with_mcp(config, settings).await.unwrap();
        let csrf = csrf_for(&state, "m");
        for grant in [false, true] {
            let mut scopes = vec!["mcp".into(), "evidence_read".into()];
            if grant {
                scopes.push("evidence_code".into());
            }
            let bearer = munarium_access::issue_with_mcp_sets(
                state.config.token_secret.as_ref().unwrap(),
                "reader",
                "t",
                1,
                Vec::new(),
                scopes,
                None,
                Some(vec!["evidence".into()]),
                3600,
                "tok-reader".into(),
            )
            .unwrap()
            .0;
            for on in [true, false] {
                write(on);
                let form = format!(
                    "_csrf={csrf}&credential={}&protocol_version={}",
                    inventory::urlencode(&bearer),
                    crate::mcp::MODERN
                );
                let preview = post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form).await;
                assert_eq!(preview.status(), StatusCode::OK);
                let html = body_string(preview).await;
                assert!(!html.contains(&bearer));
                let row = html
                    .split("</tr>")
                    .find(|s| s.contains("<code>/mcp/evidence</code>"))
                    .unwrap();
                assert!(row.contains("get_evidence"));
                assert_eq!(row.contains("compute_evidence"), with_worker && grant && on);
            }
        }
        std::fs::write(&path, br#"{"version":1,"sets":[],"compute_evidence":[{"tenant":"t","enabled":true,"changed_by":"file-canary","decision_id":"dec"}]}"#).unwrap();
        let page = body_string(get(&state, "/admin/mcp/tool-sets", Some("m"), false).await).await;
        assert!(page.contains("sets changed since startup"));
        assert!(!page.contains("file-canary"));
    }

    #[tokio::test]
    async fn a3_preview_matches_complete_listing_for_each_revision_and_result_limit() {
        let file = Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                br#"{"version":1,"sets":[{"tenant":"t","name":"support-desk","version":1,"enabled":true,"tools":["search"]}]}"#,
            )
            .unwrap(),
        );
        let mut differences = Vec::new();
        for limit in [crate::mcp::McpSettings::default().result_max_bytes, 128] {
            let settings = crate::mcp::McpSettings {
                enabled: true,
                tool_sets_enabled: true,
                tool_sets_file: Some(file.clone()),
                result_max_bytes: limit,
                ..Default::default()
            };
            let state = AppState::new_with_mcp(test_config(static_auth()), settings)
                .await
                .unwrap();
            let bearer = munarium_access::issue_with_mcp_sets(
                state.config.token_secret.as_ref().unwrap(),
                "library-reader",
                "t",
                1,
                Vec::new(),
                vec!["mcp".into(), "query".into()],
                None,
                Some(vec!["research".into(), "support-desk".into()]),
                3600,
                "tok-library-reader".into(),
            )
            .unwrap()
            .0;
            let csrf = csrf_for(&state, "m");

            for path in ["/mcp", "/mcp/support-desk"] {
                for revision in [crate::mcp::MODERN, crate::mcp::LEGACY] {
                    let modern = revision == crate::mcp::MODERN;
                    let params = if modern {
                        serde_json::json!({
                            "_meta": {
                                "io.modelcontextprotocol/protocolVersion": revision,
                                "io.modelcontextprotocol/clientCapabilities": {}
                            }
                        })
                    } else {
                        serde_json::json!({})
                    };
                    let body = serde_json::json!({
                        "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": params,
                    });
                    let mut request = axum::http::Request::post(path)
                        .header("authorization", format!("Bearer {bearer}"))
                        .header("accept", "application/json")
                        .header("content-type", "application/json")
                        .header("mcp-protocol-version", revision);
                    if modern {
                        request = request.header("mcp-method", "tools/list");
                    }
                    let direct = crate::rest::router(state.clone())
                        .oneshot(
                            request
                                .body(axum::body::Body::from(body.to_string()))
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(direct.status(), StatusCode::OK);
                    let expected: serde_json::Value =
                        serde_json::from_str(&body_string(direct).await).unwrap();
                    if limit == 128 {
                        assert_eq!(expected["error"]["code"], -32600);
                    } else {
                        assert!(expected["result"]["tools"].is_array());
                        assert_eq!(expected["result"]["_meta"].is_object(), modern);
                    }

                    let form = format!(
                        "_csrf={csrf}&credential={}&protocol_version={revision}",
                        inventory::urlencode(&bearer)
                    );
                    let preview =
                        post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form).await;
                    assert_eq!(preview.status(), StatusCode::OK);
                    let preview = body_string(preview).await;
                    let row = preview
                        .split("</tr>")
                        .find(|row| row.contains(&format!("<code>{path}</code>")))
                        .expect("preview has the requested URL");
                    if !row.contains(&json_block(&expected)) {
                        differences.push(format!("{path}, {revision} at {limit} bytes"));
                    }
                    assert!(!preview.contains(&bearer));
                }
            }
        }
        assert!(
            differences.is_empty(),
            "Preview differs from MCP for {}",
            differences.join(", ")
        );
    }

    #[tokio::test]
    async fn a3_preview_preserves_credential_and_grant_decisions_when_inventory_fails() {
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(static_auth()), settings)
            .await
            .unwrap();
        let backend = state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);
        // Seed one enabled operator set so case C can verify independent URL resolution
        // even when tenant inventory listing fails.
        crate::mcp_tool_sets::apply_reviewed_change(
            &state,
            "t",
            &crate::mcp_tool_sets::ReviewedToolSetChange {
                action: crate::mcp_tool_sets::ReviewedToolSetAction::Create,
                name: "support-desk".into(),
                tools: vec!["search".into()],
                expected: crate::mcp_tool_sets::ExpectedToolSetState::Absent,
            },
            "admin-console",
            "DEC-R2-1",
        )
        .await
        .unwrap();
        crate::mcp_tool_sets::apply_reviewed_change(
            &state,
            "t",
            &crate::mcp_tool_sets::ReviewedToolSetChange {
                action: crate::mcp_tool_sets::ReviewedToolSetAction::Enable,
                name: "support-desk".into(),
                tools: Vec::new(),
                expected: crate::mcp_tool_sets::ExpectedToolSetState::Operator {
                    version: 1,
                    enabled: false,
                    retired: false,
                },
            },
            "admin-console",
            "DEC-R2-2",
        )
        .await
        .unwrap();

        let secret = state.config.token_secret.as_ref().unwrap();
        let csrf = csrf_for(&state, "m");
        let no_mcp_tok = munarium_access::issue_with_mcp_sets(
            secret,
            "no-mcp-reader",
            "t",
            1,
            Vec::new(),
            vec!["query".into()],
            None,
            Some(vec!["support-desk".into()]),
            3600,
            "tok-r2-no-mcp".into(),
        )
        .unwrap()
        .0;
        let named_tok = munarium_access::issue_with_mcp_sets(
            secret,
            "desk-reader",
            "t",
            1,
            Vec::new(),
            vec!["mcp".into(), "query".into()],
            None,
            Some(vec!["support-desk".into()]),
            3600,
            "tok-r2-named".into(),
        )
        .unwrap()
        .0;

        // Simulate tenant inventory failure alongside per-set store failure.
        backend.set_fail_snapshot(true);
        backend.set_fail_resolve(true);

        // Case A: credential lacking `mcp` scope still gets its 403 scope-missing row
        // and a separate inventory notice instead of a page-level 500.
        let form_a = format!(
            "_csrf={csrf}&credential={}",
            inventory::urlencode(&no_mcp_tok)
        );
        let resp_a = post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form_a).await;
        assert_eq!(
            resp_a.status(),
            StatusCode::OK,
            "credential refusal preview must not fail with page-level 500 when inventory fails"
        );
        let body_a = body_string(resp_a).await;
        assert!(!body_a.contains(&no_mcp_tok));
        let row_a = body_a
            .split("</tr>")
            .find(|row| row.contains("<code>/mcp</code>"))
            .unwrap_or_else(|| panic!("missing /mcp row on credential refusal: {body_a}"));
        assert!(
            row_a.contains("403") && row_a.contains("scope-missing"),
            "expected 403 scope-missing on /mcp: {row_a}"
        );
        assert!(
            body_a.contains("Tenant tool set inventory unavailable"),
            "expected separate inventory notice in preview page: {body_a}"
        );
        let row_a_named = body_a
            .split("</tr>")
            .find(|row| row.contains("<code>/mcp/support-desk</code>"))
            .expect("claimed named URL appears even when the credential lacks MCP scope");
        assert!(row_a_named.contains("403") && row_a_named.contains("scope-missing"));

        // Case B: valid token granted only `support-desk` still gets 403 mcp-set-not-granted
        // on `/mcp` and 500 storage-error on `/mcp/support-desk`, with separate inventory notice.
        let form_b = format!(
            "_csrf={csrf}&credential={}",
            inventory::urlencode(&named_tok)
        );
        let resp_b = post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form_b).await;
        assert_eq!(
            resp_b.status(),
            StatusCode::OK,
            "grant refusal and known named URLs must still render when inventory fails"
        );
        let body_b = body_string(resp_b).await;
        assert!(!body_b.contains(&named_tok));
        let row_b_default = body_b
            .split("</tr>")
            .find(|row| row.contains("<code>/mcp</code>"))
            .unwrap_or_else(|| panic!("missing /mcp row: {body_b}"));
        assert!(
            row_b_default.contains("403") && row_b_default.contains("mcp-set-not-granted"),
            "expected 403 mcp-set-not-granted on /mcp: {row_b_default}"
        );
        let row_b_named = body_b
            .split("</tr>")
            .find(|row| row.contains("<code>/mcp/support-desk</code>"))
            .unwrap_or_else(|| panic!("missing /mcp/support-desk row: {body_b}"));
        assert!(
            row_b_named.contains("500") && row_b_named.contains("storage-error"),
            "expected 500 storage-error on /mcp/support-desk: {row_b_named}"
        );
        assert!(
            body_b.contains("Tenant tool set inventory unavailable"),
            "expected separate inventory notice in preview page: {body_b}"
        );

        // Case C: when only inventory listing fails while per-set resolution succeeds,
        // `/mcp/support-desk` resolves its complete listing while `/mcp` stays 403.
        backend.set_fail_resolve(false);
        let resp_c = post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form_b).await;
        assert_eq!(resp_c.status(), StatusCode::OK);
        let body_c = body_string(resp_c).await;
        let row_c_named = body_c
            .split("</tr>")
            .find(|row| row.contains("<code>/mcp/support-desk</code>"))
            .unwrap_or_else(|| panic!("missing /mcp/support-desk row: {body_c}"));
        assert!(
            row_c_named.contains("200") && row_c_named.contains("<code>search</code>"),
            "expected resolved listing for /mcp/support-desk when only inventory fails: {row_c_named}"
        );
        assert!(
            body_c.contains("Tenant tool set inventory unavailable"),
            "expected separate inventory notice when inventory fails: {body_c}"
        );
    }

    #[tokio::test]
    async fn a3_absent_tool_removal_preserves_old_version_and_saves_new_version() {
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(static_auth()), settings)
            .await
            .unwrap();
        let backend = state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);
        backend.seed_raw_operator_set(
            "t",
            "legacy-desk",
            3,
            false,
            vec!["search".into(), "older-catalog-choice".into()],
        );

        let review = get(
            &state,
            "/admin/mcp/tool-sets/review?action=edit&name=legacy-desk&tool_search=on",
            Some("m"),
            false,
        )
        .await;
        assert_eq!(review.status(), StatusCode::OK);
        let review_body = body_string(review).await;
        assert!(
            review_body.contains("older-catalog-choice"),
            "{review_body}"
        );
        assert!(review_body.contains("3 -> 4"), "{review_body}");

        let csrf = csrf_for(&state, "m");
        let plan = plan_in(&review_body).expect("review provides a plan");
        let (_, field) = review_body
            .split_once(r#"name="change" value=""#)
            .expect("review provides a change field");
        let (change, _) = field.split_once('"').expect("closing quote");
        let confirm = format!(
            "_csrf={}&plan={}&change={}&confirm=legacy-desk&decision_id=DEC-R3-4&reason=remove+absent+tool",
            inventory::urlencode(&csrf),
            inventory::urlencode(&plan),
            inventory::urlencode(change),
        );
        let saved = post_form(&state, "/admin/mcp/tool-sets/confirm", "m", &confirm).await;
        assert_eq!(saved.status(), StatusCode::SEE_OTHER);

        let history = crate::mcp_tool_sets::load_set_history(&state, "t", "legacy-desk", 10)
            .await
            .unwrap();
        let v3 = history
            .versions
            .iter()
            .find(|v| v.version == 3)
            .expect("immutable v3 preserved");
        let v4 = history
            .versions
            .iter()
            .find(|v| v.version == 4)
            .expect("new v4 saved");
        assert_eq!(v3.tools, vec!["search", "older-catalog-choice"]);
        assert_eq!(v4.tools, vec!["search"]);
    }

    #[tokio::test]
    async fn a3_confirm_refuses_nul_in_confirmation_fields_before_audit_insert() {
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(static_auth()), settings)
            .await
            .unwrap();
        state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);

        let review = get(
            &state,
            "/admin/mcp/tool-sets/review?action=create&name=support-desk&tool_search=on",
            Some("m"),
            false,
        )
        .await;
        assert_eq!(review.status(), StatusCode::OK);
        let review_body = body_string(review).await;
        let csrf = csrf_for(&state, "m");
        let plan = plan_in(&review_body).expect("review provides a plan");
        let (_, field) = review_body
            .split_once(r#"name="change" value=""#)
            .expect("review provides a change field");
        let (change, _) = field.split_once('"').expect("closing quote");

        let base = format!(
            "_csrf={}&plan={}&change={}&confirm=support-desk",
            inventory::urlencode(&csrf),
            inventory::urlencode(&plan),
            inventory::urlencode(change),
        );

        let bad_decision = format!("{base}&decision_id=DEC-1%00bad&reason=clean-note");
        let resp_decision =
            post_form(&state, "/admin/mcp/tool-sets/confirm", "m", &bad_decision).await;
        assert_eq!(
            resp_decision.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "decision_id containing NUL must receive a 422 form refusal"
        );

        let bad_reason = format!("{base}&decision_id=DEC-CLEAN-1&reason=note%00bad");
        let resp_reason = post_form(&state, "/admin/mcp/tool-sets/confirm", "m", &bad_reason).await;
        assert_eq!(
            resp_reason.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "reason containing NUL must receive a 422 form refusal"
        );

        let snapshot = crate::mcp_tool_sets::load_tenant_snapshot(&state, "t")
            .await
            .unwrap();
        assert!(
            snapshot.operator_sets.is_empty(),
            "NUL confirmation refusals must not save the tool set"
        );

        let rows = state
            .console_audit
            .list("t", &crate::console_audit::ReportQuery::default())
            .await
            .unwrap()
            .rows;
        assert_eq!(rows.len(), 2, "both refused confirmations must be audited");
        for row in &rows {
            assert_eq!(row.outcome, "refused");
            assert!(
                !row.target.as_deref().unwrap_or("").contains('\0'),
                "audit target must never contain NUL: {:?}",
                row.target
            );
            assert!(
                !row.decision_id.as_deref().unwrap_or("").contains('\0'),
                "audit decision_id must never contain NUL: {:?}",
                row.decision_id
            );
            assert!(
                !row.reason.as_deref().unwrap_or("").contains('\0'),
                "audit reason must never contain NUL: {:?}",
                row.reason
            );
        }
    }

    #[tokio::test]
    async fn a3_confirm_refusal_audits_gate_unverified_form_metadata() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let auth = AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            ("q".into(), "t".into(), crate::config::StaticRole::Ro),
        ]);
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(auth), settings)
            .await
            .unwrap();
        state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);

        let crafted = crate::mcp_tool_sets::ReviewedToolSetChange {
            action: crate::mcp_tool_sets::ReviewedToolSetAction::Retire,
            name: "support-desk".into(),
            tools: Vec::new(),
            expected: crate::mcp_tool_sets::ExpectedToolSetState::Operator {
                version: 1,
                enabled: false,
                retired: false,
            },
        };
        let encoded_crafted = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&crafted).unwrap());
        let csrf = csrf_for(&state, "m");
        let body_with = |csrf_val: &str, plan_val: &str| {
            format!(
                "_csrf={}&plan={}&change={}&confirm=support-desk&decision_id=DEC-UNVERIFIED&reason=unverified-note",
                inventory::urlencode(csrf_val),
                inventory::urlencode(plan_val),
                inventory::urlencode(&encoded_crafted),
            )
        };

        // 1. Wrong-role static credential (action_auth refusal).
        let resp_role = post_form(
            &state,
            "/admin/mcp/tool-sets/confirm",
            "q",
            &body_with(&csrf, "unverified-plan"),
        )
        .await;
        assert_eq!(resp_role.status(), StatusCode::SEE_OTHER);

        // 2. View-only header refusal.
        let req_view = axum::http::Request::post("/admin/mcp/tool-sets/confirm")
            .header("authorization", "Bearer m")
            .header("content-type", "application/x-www-form-urlencoded")
            .header(VIEW_ONLY_HEADER, "1")
            .body(axum::body::Body::from(body_with(&csrf, "unverified-plan")))
            .unwrap();
        let resp_view = crate::rest::router(state.clone())
            .oneshot(req_view)
            .await
            .unwrap();
        assert_eq!(resp_view.status(), StatusCode::OK);

        // 3. Invalid CSRF refusal.
        let resp_csrf = post_form(
            &state,
            "/admin/mcp/tool-sets/confirm",
            "m",
            &body_with("bad-csrf-token", "unverified-plan"),
        )
        .await;
        assert_eq!(resp_csrf.status(), StatusCode::FORBIDDEN);

        // 4. Invalid / stale plan refusal (valid mgmt + valid CSRF).
        let resp_plan = post_form(
            &state,
            "/admin/mcp/tool-sets/confirm",
            "m",
            &body_with(&csrf, "not-a-signed-plan"),
        )
        .await;
        assert_eq!(resp_plan.status(), StatusCode::CONFLICT);

        let refusals = state
            .console_audit
            .list("t", &crate::console_audit::ReportQuery::default())
            .await
            .unwrap()
            .rows;
        let expected_codes = ["forbidden", "view-only", "csrf", "stale-plan"];
        for code in expected_codes {
            let row = refusals
                .iter()
                .find(|r| r.outcome == "refused" && r.refusal_code.as_deref() == Some(code))
                .unwrap_or_else(|| {
                    panic!("missing refusal audit row for code={code}: {refusals:?}")
                });
            assert!(
                row.action.starts_with("mcp.tool-set.") && row.action != "mcp.tool-set.retire",
                "refusal {code} must record a safe attempt identifier, not caller-supplied action: {}",
                row.action
            );
            assert_eq!(
                row.target, None,
                "refusal {code} must not record unverified target: {:?}",
                row.target
            );
            assert_eq!(
                row.decision_id, None,
                "refusal {code} must not record unverified decision_id: {:?}",
                row.decision_id
            );
            assert_eq!(
                row.reason, None,
                "refusal {code} must not record unverified reason: {:?}",
                row.reason
            );
        }

        // 5. Verified review + confirmation still records full reviewed metadata.
        let review = get(
            &state,
            "/admin/mcp/tool-sets/review?action=create&name=support-desk&tool_search=on",
            Some("m"),
            false,
        )
        .await;
        assert_eq!(review.status(), StatusCode::OK);
        let review_body = body_string(review).await;
        let plan = plan_in(&review_body).expect("review provides a plan");
        let (_, field) = review_body
            .split_once(r#"name="change" value=""#)
            .expect("review provides a change field");
        let (change, _) = field.split_once('"').expect("closing quote");
        let valid = format!(
            "_csrf={}&plan={}&change={}&confirm=support-desk&decision_id=DEC-VERIFIED-1&reason=approved",
            inventory::urlencode(&csrf),
            inventory::urlencode(&plan),
            inventory::urlencode(change),
        );
        let resp_ok = post_form(&state, "/admin/mcp/tool-sets/confirm", "m", &valid).await;
        assert_eq!(resp_ok.status(), StatusCode::SEE_OTHER);

        let created = audit_rows(&state, "t", "mcp.tool-set.create").await;
        assert!(
            created.iter().any(|r| {
                r.outcome == "ok"
                    && r.target.as_deref() == Some("support-desk")
                    && r.decision_id.as_deref() == Some("DEC-VERIFIED-1")
                    && r.reason.as_deref() == Some("approved")
            }),
            "verified save must record reviewed action, target, decision_id and reason: {created:?}"
        );
    }

    #[tokio::test]
    async fn set_policy_credential_preview_lists_only_visible_collections() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("MCP policy preview test NOT RUN. MUNARIUM_TEST_DATABASE_URL is unset.");
            return;
        };
        let tenant = format!("preview-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let store = AppState::new(cfg.clone())
            .await
            .unwrap()
            .store_for(&tenant)
            .await
            .unwrap();
        let shown = store.create_version(None, None).await.unwrap();
        let closed = store.create_version(None, None).await.unwrap();
        // A rule on a branch does not open it while its parent stays closed.
        let inner = store.create_version(Some(&closed), None).await.unwrap();
        std::fs::write(
            &path,
            serde_json::json!({
                "version": 2,
                "collections": [{"tenant": tenant, "collection": "private-archive", "sets": []}],
                "lineages": [
                    {"tenant": tenant, "lineage": shown, "sets": ["research"]},
                    {"tenant": tenant, "lineage": closed, "sets": []},
                    {"tenant": tenant, "lineage": inner, "sets": ["research"]},
                    {"tenant": tenant, "lineage": "misspelled-lineage", "sets": ["research"]},
                    {"tenant": "another", "lineage": "foreign-lineage", "sets": ["research"]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let settings = crate::mcp::McpSettings::from_lookup(|key| match key {
            "MUNARIUM_MCP_SET_POLICY" => Some(path.to_string_lossy().into_owned()),
            "MUNARIUM_MCP" => Some("enabled".into()),
            _ => None,
        })
        .unwrap();
        let state = AppState::new_with_mcp(cfg, settings).await.unwrap();
        state.fleet.set_environment(&tenant);
        crate::replica_fleet::beat(&state).await.unwrap();
        s04_article_shape(&state, &tenant).await;
        for (name, level) in [
            ("public-archive", 0),
            ("private-archive", 0),
            ("higher-archive", 5),
        ] {
            state
                .retrieval_for(&tenant)
                .unwrap()
                .ensure_collection(name, "article@1", level, &[], None)
                .await
                .unwrap();
        }
        let bearer = munarium_access::issue(
            state.config.token_secret.as_ref().unwrap(),
            "reader",
            &tenant,
            0,
            vec![],
            vec!["mcp".into(), "query".into()],
            None,
            3600,
            "fixture".into(),
        )
        .unwrap()
        .0;
        let form = format!(
            "_csrf={}&credential={}&protocol_version=2026-07-28",
            csrf_for(&state, "m"),
            inventory::urlencode(&bearer)
        );
        let response = post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_string(response).await;
        assert!(body.contains("public-archive"));
        assert!(!body.contains("private-archive") && !body.contains("higher-archive"));
        assert!(body.contains(&format!("{shown}, every lineage without a rule")));
        for hidden in [&closed, &inner, "misspelled-lineage", "foreign-lineage"] {
            assert!(!body.contains(hidden), "{hidden}");
        }
    }

    #[tokio::test]
    async fn tool_sets_console_preview_matches_live_mcp_listings_and_isolates_tenants() {
        let auth = AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            ("m2".into(), "t2".into(), crate::config::StaticRole::Mgmt),
        ]);
        let file = std::sync::Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                br#"{
                    "version": 1,
                    "sets": [
                        {"tenant": "t", "name": "support-desk", "version": 2, "enabled": true, "tools": ["get_evidence", "search", "ask"]},
                        {"tenant": "t", "name": "closed-desk", "version": 1, "enabled": false, "tools": ["list"]},
                        {"tenant": "t2", "name": "other-desk", "version": 1, "enabled": true, "tools": ["list"]}
                    ]
                }"#,
            )
            .expect("valid tool sets file"),
        );
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            paid_tools: false,
            tool_sets_file: Some(file),
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(auth), settings)
            .await
            .expect("state with mcp tool sets");
        let secret = state.config.token_secret.as_ref().unwrap();
        let csrf = csrf_for(&state, "m");

        // GET /admin/mcp/tool-sets offers the CSRF-protected POST preview form
        // with a password input to mgmt, and omits it in view-only mode.
        let page = body_string(get(&state, "/admin/mcp/tool-sets", Some("m"), false).await).await;
        html_checks::assert_operable("/admin/mcp/tool-sets", &page);
        let page_tags = html_checks::tags(&page);
        let preview_form_start = page_tags
            .iter()
            .position(|t| {
                !t.closing
                    && t.name == "form"
                    && t.attr("method").map(str::to_ascii_lowercase).as_deref() == Some("post")
                    && t.attr("action") == Some("/admin/mcp/tool-sets/preview")
            })
            .unwrap_or_else(|| panic!("missing POST /admin/mcp/tool-sets/preview form: {page}"));
        let preview_form_end = page_tags[preview_form_start..]
            .iter()
            .position(|t| t.closing && t.name == "form")
            .map(|rel| preview_form_start + rel)
            .expect("closing preview form tag");
        let field_name = page_tags[preview_form_start..preview_form_end]
            .iter()
            .find(|t| !t.closing && t.name == "input" && t.attr("type") == Some("password"))
            .and_then(|t| t.attr("name"))
            .unwrap_or_else(|| panic!("preview form lacks a password input: {page}"))
            .to_string();

        let view_page =
            body_string(get(&state, "/admin/mcp/tool-sets", Some("m"), true).await).await;
        assert!(
            !view_page.contains(r#"action="/admin/mcp/tool-sets/preview""#),
            "view-only page must not render the preview POST form: {view_page}"
        );

        let mint = |tenant: &str, scopes: &[&str], sets: Option<&[&str]>| {
            munarium_access::issue_with_mcp_sets(
                secret,
                "preview-reader",
                tenant,
                1,
                Vec::new(),
                scopes.iter().map(|s| (*s).to_string()).collect(),
                None,
                sets.map(|list| list.iter().map(|s| (*s).to_string()).collect()),
                3600,
                format!("tok-{}", uuid::Uuid::new_v4().simple()),
            )
            .unwrap()
            .0
        };

        // Helper calling live in-process POST /mcp or /mcp/{set} tools/list
        // under both supported protocol revisions.
        let live_list = |path: String, bearer: String| {
            let state = state.clone();
            async move {
                let mut results = Vec::new();
                for (rev, body) in [
                    (
                        crate::mcp::MODERN,
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/list",
                            "params": {
                                "_meta": {
                                    "io.modelcontextprotocol/protocolVersion": crate::mcp::MODERN,
                                    "io.modelcontextprotocol/clientCapabilities": {},
                                }
                            }
                        }),
                    ),
                    (
                        crate::mcp::LEGACY,
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/list",
                            "params": {}
                        }),
                    ),
                ] {
                    let mut req = axum::http::Request::post(&path)
                        .header("authorization", format!("Bearer {bearer}"))
                        .header("content-type", "application/json")
                        .header("accept", "application/json")
                        .header("mcp-protocol-version", rev);
                    if rev == crate::mcp::MODERN {
                        req = req.header("mcp-method", "tools/list");
                    }
                    let resp = crate::rest::router(state.clone())
                        .oneshot(req.body(axum::body::Body::from(body.to_string())).unwrap())
                        .await
                        .unwrap();
                    let status = resp.status().as_u16();
                    let json: serde_json::Value =
                        serde_json::from_str(&body_string(resp).await).unwrap();
                    if status == 200 {
                        let tools: Vec<String> = json["result"]["tools"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|t| t["name"].as_str().unwrap().to_string())
                            .collect();
                        results.push((status, None, tools));
                    } else {
                        let slug = json["type"]
                            .as_str()
                            .and_then(|uri| uri.rsplit('/').next())
                            .map(String::from);
                        results.push((status, slug, Vec::new()));
                    }
                }
                assert_eq!(results[0], results[1], "modern/legacy parity on {path}");
                results.remove(0)
            }
        };

        let run_preview = |bearer: &str| {
            let state = state.clone();
            let form = format!(
                "_csrf={}&{}={}",
                inventory::urlencode(&csrf),
                inventory::urlencode(&field_name),
                inventory::urlencode(bearer)
            );
            async move { post_form(&state, "/admin/mcp/tool-sets/preview", "m", &form).await }
        };

        // Case 1: legacy token with no mcp_sets claim -> /mcp allowed (5 query tools),
        // named sets refused with 403 mcp-set-not-granted.
        let legacy_tok = mint("t", &["mcp", "query"], None);
        let resp = run_preview(&legacy_tok).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            resp.headers()
                .get("referrer-policy")
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        let body = body_string(resp).await;
        html_checks::assert_operable("/admin/mcp/tool-sets/preview", &body);
        assert!(
            !body.contains(&legacy_tok),
            "preview must never echo submitted bearer"
        );
        assert!(!body.contains("other-desk"), "cross-tenant set visible");
        for url in ["/mcp", "/mcp/support-desk", "/mcp/closed-desk"] {
            let (status, slug, tools) = live_list(url.into(), legacy_tok.clone()).await;
            let row = body
                .split("</tr>")
                .find(|r| r.contains(&format!("<code>{url}</code>")))
                .unwrap_or_else(|| panic!("missing preview row for {url}: {body}"));
            assert!(row.contains(&status.to_string()), "{url}: {row}");
            if let Some(slug) = slug {
                assert!(row.contains(&slug), "{url}: expected {slug} in {row}");
            } else {
                let mut prev = 0;
                for name in &tools {
                    let needle = format!("<code>{name}</code>");
                    let pos = row[prev..]
                        .find(&needle)
                        .unwrap_or_else(|| panic!("{url}: missing {name} in {row}"));
                    prev += pos + needle.len();
                }
                for spec in crate::mcp_tools::CATALOG {
                    if !tools.iter().any(|n| n == spec.name) {
                        assert!(
                            !row.contains(&format!("<code>{}</code>", spec.name)),
                            "{url}: unexpected tool {} in {row}",
                            spec.name
                        );
                    }
                }
            }
        }

        // Case 2: explicit mcp_sets list with evidence_read only -> /mcp refused (403),
        // /mcp/support-desk returns only get_evidence, disabled and unknown sets return 404.
        let scoped_tok = mint(
            "t",
            &["mcp", "evidence_read"],
            Some(&["support-desk", "closed-desk", "missing-set"]),
        );
        let resp = run_preview(&scoped_tok).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            !body.contains(&scoped_tok),
            "preview must never echo submitted bearer"
        );
        for url in [
            "/mcp",
            "/mcp/support-desk",
            "/mcp/closed-desk",
            "/mcp/missing-set",
        ] {
            let (status, slug, tools) = live_list(url.into(), scoped_tok.clone()).await;
            let row = body
                .split("</tr>")
                .find(|r| r.contains(&format!("<code>{url}</code>")))
                .unwrap_or_else(|| panic!("missing preview row for {url}: {body}"));
            assert!(row.contains(&status.to_string()), "{url}: {row}");
            if let Some(slug) = slug {
                assert!(row.contains(&slug), "{url}: expected {slug} in {row}");
            } else {
                assert_eq!(tools, vec!["get_evidence".to_string()]);
                assert!(row.contains("<code>get_evidence</code>"), "{row}");
                assert!(!row.contains("<code>search</code>"), "{row}");
                assert!(!row.contains("<code>ask</code>"), "{row}");
            }
        }

        // Case 3: token lacking mcp scope -> 403 scope-missing.
        let no_mcp_tok = mint("t", &["query"], None);
        let (status, slug, _) = live_list("/mcp".into(), no_mcp_tok.clone()).await;
        assert_eq!(status, 403);
        assert_eq!(slug.as_deref(), Some("scope-missing"));
        let resp = run_preview(&no_mcp_tok).await;
        let body = body_string(resp).await;
        assert!(!body.contains(&no_mcp_tok));
        assert!(
            body.contains("403") && body.contains("scope-missing"),
            "{body}"
        );

        // Case 4: cross-tenant token (tenant t2 submitted to tenant t admin) -> refused,
        // no tenant t2 data and no bearer echoed.
        let other_tok = mint("t2", &["mcp", "query"], Some(&["other-desk"]));
        let resp = run_preview(&other_tok).await;
        assert!(
            matches!(
                resp.status(),
                StatusCode::FORBIDDEN | StatusCode::UNPROCESSABLE_ENTITY
            ),
            "cross-tenant preview must be refused, got {}",
            resp.status()
        );
        let body = body_string(resp).await;
        assert!(!body.contains(&other_tok));
        assert!(!body.contains("other-desk"));
    }

    #[cfg(feature = "code-mode")]
    #[tokio::test]
    async fn code_mode_console_reviews_tenant_switch_and_records_each_change() {
        use crate::mcp_compute_switch::{enabled, KEY};
        let auth = AuthMode::Static(vec![(
            "m".into(),
            "t".into(),
            crate::config::StaticRole::Mgmt,
        )]);
        let inactive = AppState::new_with_mcp(
            test_config(auth.clone()),
            crate::mcp::McpSettings {
                compute: Some(crate::mcp_compute::test_config()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let page =
            body_string(get(&inactive, "/admin/mcp/tool-sets", Some("m"), false).await).await;
        assert!(page.contains("probe inactive") && !page.contains("action=compute-on"));
        assert!(!enabled(&inactive, "t").await);
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(auth), settings)
            .await
            .unwrap();
        let backend = state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);
        let csrf = csrf_for(&state, "m");
        let root = "/admin/mcp/tool-sets";
        let get_page = |query: &'static str, readonly| {
            let state = state.clone();
            async move {
                let response = get(&state, &format!("{root}{query}"), Some("m"), readonly).await;
                let status = response.status();
                (status, body_string(response).await)
            }
        };
        let (_, page) = get_page("", false).await;
        for word in [
            "Code Mode switch",
            "not configured",
            "Review turning Code Mode on",
            "/mcp/evidence",
        ] {
            assert!(page.contains(word), "{word}");
        }
        assert!(!get_page("", true).await.1.contains("action=compute-on"));
        for path in [
            "/review?action=enable&name=munarium-compute_evidence",
            "/review?action=create&name=munarium-compute_evidence&tools=search",
            "/review?action=edit&name=research&tools=compute_evidence",
            "/review?action=copy&name=research&source=evidence",
            "/review?action=create&name=research&tools=compute_evidence",
        ] {
            assert!(get_page(path, false).await.0.is_client_error());
        }
        let (_, evidence) = get_page("/review?action=enable&name=evidence", false).await;
        assert!(evidence.contains("Enable evidence") && evidence.contains("POST /mcp/evidence"));
        for (on, query) in [
            (true, "/review?action=compute-on"),
            (false, "/review?action=compute-off"),
        ] {
            let (status, body) = get_page(query, false).await;
            assert_eq!(status, StatusCode::OK);
            html_checks::assert_operable("/admin/mcp/tool-sets/review", &body);
            let plan = plan_in(&body).unwrap();
            let change = body
                .split_once(r#"name="change" value=""#)
                .unwrap()
                .1
                .split_once('"')
                .unwrap()
                .0;
            let confirm = |token: &str, id: &str| {
                let form = format!(
                    "_csrf={token}&plan={plan}&change={}&confirm={KEY}&decision_id={id}",
                    inventory::urlencode(change)
                );
                let state = state.clone();
                async move {
                    post_form(&state, "/admin/mcp/tool-sets/confirm", "m", &form)
                        .await
                        .status()
                }
            };
            assert!(confirm("bad", "dec").await.is_client_error());
            assert!(confirm(&csrf, "").await.is_client_error());
            assert_eq!(enabled(&state, "t").await, !on);
            assert_eq!(confirm(&csrf, "decision-1").await, StatusCode::SEE_OTHER);
            assert_eq!(enabled(&state, "t").await, on);
            assert!(!enabled(&state, "other").await);
            assert_eq!(confirm(&csrf, "stale").await, StatusCode::CONFLICT);
            assert!(get_page("", false).await.1.contains("admin-console"));
        }
        let (_, history) = get_page("/history/munarium-compute_evidence", false).await;
        assert_eq!(history.matches("decision-1").count(), 2);
        assert!(!history.contains("stale"));
        crate::mcp_compute_switch::set_for_test(&state, "t", true).await;
        backend.set_fail_snapshot(true);
        assert!(!enabled(&state, "t").await);
        assert!(get_page("", false).await.1.contains("treated as off"));
    }

    #[tokio::test]
    async fn tool_sets_console_reviews_saves_and_refuses_stale_or_read_only_changes() {
        const ROOT: &str = "/admin/mcp/tool-sets";
        const REVIEW: &str = "/admin/mcp/tool-sets/review";
        const CONFIRM: &str = "/admin/mcp/tool-sets/confirm";

        let auth = AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            (
                "other-m".into(),
                "other".into(),
                crate::config::StaticRole::Mgmt,
            ),
        ]);
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(auth.clone()), settings.clone())
            .await
            .unwrap();
        state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);
        let csrf = csrf_for(&state, "m");
        let review = |query: &'static str| {
            let state = state.clone();
            async move {
                let resp = get(&state, &format!("{REVIEW}?{query}"), Some("m"), false).await;
                let status = resp.status();
                (status, body_string(resp).await)
            }
        };
        let reviewed_fields = |body: &str| {
            let plan = plan_in(body).expect("the review provides a plan");
            let (_, field) = body
                .split_once(r#"name="change" value=""#)
                .expect("reviewed change");
            let (change, _) = field.split_once('"').expect("closed change value");
            format!(
                "_csrf={csrf}&plan={plan}&change={}",
                inventory::urlencode(change)
            )
        };
        let confirm = |fields: String, typed: &'static str, decision: &'static str| {
            let state = state.clone();
            async move {
                post_form(
                    &state,
                    CONFIRM,
                    "m",
                    &format!("{fields}&confirm={typed}&decision_id={decision}"),
                )
                .await
                .status()
            }
        };
        let saved = |status| matches!(status, StatusCode::OK | StatusCode::SEE_OTHER);

        let (status, create) = review("action=create&name=support-desk&tools=search,list").await;
        assert_eq!(status, StatusCode::OK, "valid new set should be reviewable");
        html_checks::assert_operable(REVIEW, &create);
        assert!(create.contains("support-desk") && create.contains("search"));
        let fields = reviewed_fields(&create);
        assert_eq!(
            confirm(fields.clone(), "support-desk", "").await,
            StatusCode::UNPROCESSABLE_ENTITY,
            "a decision ID is required"
        );
        assert_eq!(
            confirm(fields.clone(), "wrong-desk", "decision-create").await,
            StatusCode::UNPROCESSABLE_ENTITY,
            "confirmation must name the reviewed set"
        );
        assert!(saved(
            confirm(fields, "support-desk", "decision-create").await
        ));

        let rows = audit_rows(&state, "t", "mcp.tool-set.create").await;
        assert!(
            rows.iter().any(|row| {
                row.decision_id.as_deref() == Some("decision-create") && row.outcome == "ok"
            }),
            "successful console action records its decision ID"
        );

        let (status, older_edit) = review("action=edit&name=support-desk&tools=ask").await;
        assert_eq!(status, StatusCode::OK);
        let (status, edit) = review("action=edit&name=support-desk&tools=get_evidence").await;
        assert_eq!(status, StatusCode::OK);
        assert!(saved(
            confirm(reviewed_fields(&edit), "support-desk", "decision-edit").await
        ));
        assert_eq!(
            confirm(reviewed_fields(&older_edit), "support-desk", "decision-old").await,
            StatusCode::CONFLICT,
            "a change reviewed against the earlier version requires another review"
        );
        let body = body_string(get(&state, ROOT, Some("m"), false).await).await;
        let current = body
            .split("</tr>")
            .find(|row| row.contains("<code>support-desk</code>"))
            .expect("saved set appears on the tenant page");
        assert!(current.contains("get_evidence"));
        assert!(current.contains(r#"data-label="version">2</td>"#));
        let other = body_string(get(&state, ROOT, Some("other-m"), false).await).await;
        assert!(
            !other.contains("support-desk"),
            "other tenant cannot see the set"
        );

        for (query, typed, decision) in [
            (
                "action=enable&name=support-desk",
                "support-desk",
                "decision-enable",
            ),
            (
                "action=copy&name=research-copy&source=research",
                "research-copy",
                "decision-copy",
            ),
            (
                "action=disable&name=support-desk",
                "support-desk",
                "decision-disable",
            ),
            (
                "action=retire&name=support-desk",
                "support-desk",
                "decision-retire",
            ),
        ] {
            let (status, result) = review(query).await;
            assert_eq!(status, StatusCode::OK, "{query}");
            assert!(
                saved(confirm(reviewed_fields(&result), typed, decision).await),
                "{query}"
            );
        }
        for query in [
            "action=edit&name=research&tools=search",
            "action=retire&name=research",
            "action=create&name=support-desk&tools=search",
        ] {
            let (status, refused) = review(query).await;
            assert!(status.is_client_error(), "{query} should be refused");
            assert!(
                plan_in(&refused).is_none(),
                "{query} produced a confirmation plan"
            );
        }

        let file = crate::mcp_tool_sets::ToolSetsFile::parse(br#"{"version":1}"#).unwrap();
        let file_state = AppState::new_with_mcp(
            test_config(auth),
            crate::mcp::McpSettings {
                tool_sets_file: Some(Arc::new(file)),
                ..settings
            },
        )
        .await
        .unwrap();
        let submitted_form = format!(
            "_csrf={}&plan=other-plan&change=other-change&confirm=research&decision_id=decision-file",
            csrf_for(&file_state, "m")
        );
        let resp = post_form(&file_state, CONFIRM, "m", &submitted_form).await;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "file mode refuses a direct save"
        );
    }

    #[tokio::test]
    async fn tool_sets_console_shows_immutable_history_and_research_disable_parity() {
        const REVIEW: &str = "/admin/mcp/tool-sets/review";
        const CONFIRM: &str = "/admin/mcp/tool-sets/confirm";
        const HISTORY_SUPPORT: &str = "/admin/mcp/tool-sets/history/support-desk";
        const HISTORY_RESEARCH: &str = "/admin/mcp/tool-sets/history/research";

        let auth = AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            (
                "other-m".into(),
                "other".into(),
                crate::config::StaticRole::Mgmt,
            ),
        ]);
        let settings = crate::mcp::McpSettings {
            enabled: true,
            tool_sets_enabled: true,
            ..Default::default()
        };
        let state = AppState::new_with_mcp(test_config(auth), settings)
            .await
            .unwrap();
        state
            .mcp
            .tool_sets_test_backend
            .get_or_init(Default::default);
        let secret = state.config.token_secret.as_ref().unwrap();
        let csrf = csrf_for(&state, "m");

        let apply = |query: &'static str, typed: &'static str, decision: &'static str| {
            let state = state.clone();
            let csrf = csrf.clone();
            async move {
                let rev = get(&state, &format!("{REVIEW}?{query}"), Some("m"), false).await;
                assert_eq!(rev.status(), StatusCode::OK, "review {query}");
                let body = body_string(rev).await;
                let plan = plan_in(&body).expect("plan");
                let (_, rest) = body.split_once(r#"name="change" value=""#).expect("change");
                let (change, _) = rest.split_once('"').expect("change end");
                let form = format!(
                    "_csrf={csrf}&plan={plan}&change={}&confirm={typed}&decision_id={decision}",
                    inventory::urlencode(change)
                );
                let resp = post_form(&state, CONFIRM, "m", &form).await;
                assert!(
                    matches!(resp.status(), StatusCode::OK | StatusCode::SEE_OTHER),
                    "confirm {query}: {}",
                    resp.status()
                );
            }
        };

        apply(
            "action=create&name=support-desk&tools=search,list",
            "support-desk",
            "dec-hist-v1",
        )
        .await;
        apply(
            "action=edit&name=support-desk&tools=get_evidence",
            "support-desk",
            "dec-hist-v2",
        )
        .await;
        apply(
            "action=enable&name=support-desk",
            "support-desk",
            "dec-hist-en",
        )
        .await;
        apply("action=disable&name=research", "research", "dec-res-off").await;

        // Immutable version history for support-desk shows both v1 and v2 and decision IDs.
        let hist = get(&state, HISTORY_SUPPORT, Some("m"), false).await;
        assert_eq!(hist.status(), StatusCode::OK, "{HISTORY_SUPPORT}");
        let hist_body = body_string(hist).await;
        html_checks::assert_operable(HISTORY_SUPPORT, &hist_body);
        assert!(hist_body.contains("support-desk"), "{hist_body}");
        assert!(
            hist_body.contains("list") && hist_body.contains("search"),
            "{hist_body}"
        );
        assert!(hist_body.contains("get_evidence"), "{hist_body}");
        for decision in ["dec-hist-v1", "dec-hist-v2", "dec-hist-en"] {
            assert!(
                hist_body.contains(decision),
                "missing {decision}: {hist_body}"
            );
        }

        // Tenant isolation on history view.
        let other_hist = get(&state, HISTORY_SUPPORT, Some("other-m"), false).await;
        assert_eq!(other_hist.status(), StatusCode::NOT_FOUND);
        let other_body = body_string(other_hist).await;
        assert!(!other_body.contains("dec-hist-v1"));

        // Disabling research returns 404 mcp-set-unavailable at /mcp while
        // enabled support-desk continues serving at /mcp/support-desk, and
        // research history records the decision at version 1.
        let res_hist = get(&state, HISTORY_RESEARCH, Some("m"), false).await;
        assert_eq!(res_hist.status(), StatusCode::OK, "{HISTORY_RESEARCH}");
        let res_hist_body = body_string(res_hist).await;
        html_checks::assert_operable(HISTORY_RESEARCH, &res_hist_body);
        assert!(res_hist_body.contains("dec-res-off"), "{res_hist_body}");

        let tok = munarium_access::issue_with_mcp_sets(
            secret,
            "reader",
            "t",
            1,
            Vec::new(),
            vec!["mcp".into(), "query".into(), "evidence_read".into()],
            None,
            Some(vec!["research".into(), "support-desk".into()]),
            3600,
            format!("tok-{}", uuid::Uuid::new_v4().simple()),
        )
        .unwrap()
        .0;
        let mcp_call = |path: &'static str| {
            let state = state.clone();
            let tok = tok.clone();
            async move {
                crate::rest::router(state)
                    .oneshot(
                        axum::http::Request::post(path)
                            .header("authorization", format!("Bearer {tok}"))
                            .header("content-type", "application/json")
                            .header("accept", "application/json")
                            .header("mcp-protocol-version", crate::mcp::LEGACY)
                            .body(axum::body::Body::from(
                                serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})
                                    .to_string(),
                            ))
                            .unwrap(),
                    )
                    .await
                    .unwrap()
                    .status()
            }
        };
        assert_eq!(mcp_call("/mcp").await, StatusCode::NOT_FOUND);
        assert_eq!(mcp_call("/mcp/support-desk").await, StatusCode::OK);

        // /admin/mcp links to Tool sets and states the tool-sets switch state.
        let mcp_page = body_string(get(&state, "/admin/mcp", Some("m"), false).await).await;
        assert!(
            mcp_page.contains(r#"href="/admin/mcp/tool-sets""#),
            "MCP page should link to Tool sets: {mcp_page}"
        );
        assert!(
            mcp_page.contains("MUNARIUM_MCP_TOOL_SETS"),
            "MCP page should report tool-sets switch state: {mcp_page}"
        );
    }

    /// U2: every page has one `h1`, its purpose line, and the read context
    /// (tenant, instance, store mode, read time).
    #[tokio::test]
    async fn every_page_has_the_shared_header() {
        let state = state(static_auth()).await;
        for group in NAV {
            for page in group.pages {
                let body = body_string(get(&state, page.href, Some("m"), false).await).await;
                assert_eq!(body.matches("<h1>").count(), 1, "{}: {body}", page.href);
                assert!(
                    body.contains(&format!(
                        r#"<p class="purpose">{}</p>"#,
                        charts::esc(page.purpose)
                    )),
                    "{}: {body}",
                    page.href
                );
                // U11: the page links its documentation.
                for doc in page.docs {
                    assert!(
                        body.contains(&format!(
                            r#"href="{DOCS_BASE}{doc}"{DOC_LINK_ATTRS}>docs/{doc}</a>"#
                        )),
                        "{} lacks {doc}: {body}",
                        page.href
                    );
                }
                assert!(
                    body.contains(
                        r#"tenant <code>t</code> · instance <code>test-instance</code> · store memory · read "#
                    ),
                    "{}: {body}",
                    page.href
                );
            }
        }
        // Detail and error pages share the header too.
        let body = body_string(get(&state, "/admin/shapes/nope@9", Some("m"), false).await).await;
        assert_eq!(body.matches("<h1>").count(), 1, "{body}");
        assert!(body.contains(r#"class="context""#), "{body}");
    }

    #[tokio::test]
    async fn every_nav_link_is_a_served_route_and_v14_urls_still_serve() {
        let state = state(static_auth()).await;
        let mut hrefs = Vec::new();
        for group in NAV {
            assert!(!group.pages.is_empty(), "{}", group.label);
            for page in group.pages {
                hrefs.push(page.href);
                let resp = get(&state, page.href, Some("m"), false).await;
                assert_eq!(resp.status(), StatusCode::OK, "{}", page.href);
                let body = body_string(resp).await;
                // Exactly one current page, and it is this one.
                assert_eq!(
                    body.matches(r#"aria-current="page""#).count(),
                    1,
                    "{}: {body}",
                    page.href
                );
                assert!(
                    body.contains(&format!(
                        r#"href="{}" class="active" aria-current="page""#,
                        page.href
                    )),
                    "{}: {body}",
                    page.href
                );
            }
        }
        assert_eq!(
            NAV.iter().map(|g| g.label).collect::<Vec<_>>(),
            [
                "overview",
                "traffic",
                "retrieval",
                "runbooks",
                "matrix",
                "inference",
                "access and audit",
                "platform"
            ],
            "the eight 1.6.0 groups"
        );
        // Every v1.4 page is still in the navigation, and still served.
        for url in V14_PAGES {
            assert!(hrefs.contains(url), "{url} dropped from the nav");
            let resp = get(&state, url, Some("m"), false).await;
            assert_eq!(resp.status(), StatusCode::OK, "{url}");
        }
        // Every other nav page is new since v1.4 and listed here.
        for url in NEW_PAGES.iter().chain(PAGES_1_6) {
            assert!(hrefs.contains(url), "{url} missing from the nav");
            assert!(!V14_PAGES.contains(url));
        }
        assert_eq!(
            hrefs.len(),
            V14_PAGES.len() + NEW_PAGES.len() + PAGES_1_6.len(),
            "nav pages: {hrefs:?}"
        );
        // Names are the keys handlers render under, so each is unique, and
        // a page is registered once.
        let names: std::collections::BTreeSet<_> = NAV
            .iter()
            .flat_map(|g| g.pages.iter().map(|p| p.name))
            .collect();
        assert_eq!(names.len(), hrefs.len(), "duplicate nav name");
        let unique: std::collections::BTreeSet<_> = hrefs.iter().collect();
        assert_eq!(unique.len(), hrefs.len(), "duplicate nav href");
        let resp = get(&state, "/admin/login", None, false).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn view_only_header_replaces_every_action_form() {
        let state = state(static_auth()).await;
        // Without the header the tokens list offers the issue button, and the
        // issue page (its own view since U8) offers the issue form.
        let body = body_string(get(&state, "/admin/tokens", Some("m"), false).await).await;
        assert!(body.contains(r#"href="/admin/tokens/issue""#), "{body}");
        let body = body_string(get(&state, "/admin/tokens/issue", Some("m"), false).await).await;
        assert!(body.contains(r#"action="/admin/tokens/issue""#), "{body}");
        assert!(body.contains(r#"method="get""#));
        assert!(!body.contains(r#"name="_csrf""#));
        let review = body_string(get(&state, TOKEN_REVIEW, Some("m"), false).await).await;
        assert!(review.contains(r#"name="_csrf""#));
        assert!(plan_in(&review).is_some());
        // View-only readers see the notice and the badge.
        for path in ["/admin/tokens", "/admin/tokens/issue", TOKEN_REVIEW] {
            let body = body_string(get(&state, path, Some("m"), true).await).await;
            assert!(body.contains("view-only passthrough"), "{body}");
            assert!(body.contains(r#"<span class="badge">view-only</span>"#));
            assert!(!body.contains(r#"name="_csrf""#), "{body}");
            assert!(!body.contains(r#"href="/admin/tokens/issue""#), "{body}");
            assert!(
                !body.contains("<form class=\"action\" method=\"post\""),
                "{body}"
            );
        }
    }

    const TOKEN_REVIEW: &str = "/admin/tokens/issue?review=1&uid=alice&access_level=1&scope_query=1&compartments=finance%2Clegal&runbook_refs=handbook,ops&ttl_secs=60";

    fn token_confirmation(review: &str, csrf: &str) -> String {
        let plan = plan_in(review).expect("token review plan");
        let (_, rest) = review
            .split_once(r#"name="claims" value=""#)
            .expect("review claims");
        let (claims, _) = rest.split_once('"').unwrap();
        format!("_csrf={csrf}&plan={plan}&claims={claims}")
    }

    #[tokio::test]
    async fn token_issue_form_needs_csrf_then_mints_once() {
        let state = state(static_auth()).await;
        // Wrong synchronizer token: refused as a stale form, nothing minted.
        let resp = post_form(
            &state,
            "/admin/tokens/issue",
            "m",
            "_csrf=deadbeef&uid=alice&access_level=1&scope_query=1",
        )
        .await;
        let body = body_string(resp).await;
        assert!(body.contains("stale form"), "{body}");
        // Right token: the JWT renders exactly once, with its jti.
        let csrf = csrf_for(&state, "m");
        let direct = post_form(
            &state,
            "/admin/tokens/issue",
            "m",
            &format!("_csrf={csrf}&scope_query=1"),
        )
        .await;
        assert_eq!(direct.status(), StatusCode::CONFLICT);
        let review = body_string(get(&state, TOKEN_REVIEW, Some("m"), false).await).await;
        assert!(review.contains("Review capability token"));
        assert!(!review.contains(r#"class="secret""#));
        let form = token_confirmation(&review, &csrf);
        let tampered = post_form(&state, "/admin/tokens/issue", "m", &format!("{form}x")).await;
        assert_eq!(tampered.status(), StatusCode::CONFLICT);
        let resp = post_form(&state, "/admin/tokens/issue", "m", &form).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        let body = body_string(resp).await;
        assert!(body.contains("token minted"), "{body}");
        assert!(body.contains("tok-"), "{body}");
        assert!(body.contains(r#"class="secret""#), "{body}");
    }

    #[tokio::test]
    async fn token_issue_review_preserves_optional_mcp_set_names() {
        let state = state(static_auth()).await;
        let secret = state.config.token_secret.as_ref().unwrap();
        let csrf = csrf_for(&state, "m");
        const REVIEW: &str = "/admin/tokens/issue?review=1&uid=reader&scope_mcp=1&scope_query=1";
        let mut unmet = Vec::new();

        for (label, query, expected) in [
            ("omitted", "", None),
            ("blank", "&mcp_sets=", None),
            (
                "names",
                "&mcp_sets=support-desk%2Cresearch",
                Some(vec!["support-desk".to_string(), "research".to_string()]),
            ),
        ] {
            let response = get(&state, &format!("{REVIEW}{query}"), Some("m"), false).await;
            assert_eq!(response.status(), StatusCode::OK, "{label} review");
            let review = body_string(response).await;
            if review.contains("&quot;mcp_sets&quot;") != expected.is_some() {
                unmet.push(format!(
                    "{label}: the review shows the wrong optional set field"
                ));
            }

            let form = token_confirmation(&review, &csrf);
            let response = post_form(&state, "/admin/tokens/issue", "m", &form).await;
            assert_eq!(response.status(), StatusCode::OK, "{label} issue");
            let body = body_string(response).await;
            let (_, secret_element) = body.split_once(r#"<div class="secret">"#).unwrap();
            let (issued, _) = secret_element.split_once("</div>").unwrap();
            let claims = munarium_access::verify(secret, issued).unwrap();
            if claims.mcp_sets != expected {
                unmet.push(format!("{label}: the issued token carries the wrong sets"));
            }
        }

        let too_many = (0..17)
            .map(|i| format!("set-{i}"))
            .collect::<Vec<_>>()
            .join(",");
        for (label, names) in [
            ("malformed", "Support-desk"),
            ("duplicate", "research,research"),
            ("too many", &too_many),
        ] {
            let response = get(
                &state,
                &format!("{REVIEW}&mcp_sets={names}"),
                Some("m"),
                false,
            )
            .await;
            let status = response.status();
            if status != StatusCode::UNPROCESSABLE_ENTITY
                || plan_in(&body_string(response).await).is_some()
            {
                unmet.push(format!("{label}: review accepts invalid set names"));
            }
        }

        assert!(unmet.is_empty(), "{}", unmet.join("\n"));
    }

    #[tokio::test]
    async fn token_lists_show_named_mcp_sets_and_the_ordinary_default() {
        let state = state(static_auth()).await;
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            axum::http::HeaderValue::from_static("Bearer m"),
        );
        let admin = admin_auth(&state, &headers).await.unwrap();
        let mut unmet = Vec::new();

        for (label, names, expected) in [
            (
                "named",
                Some(vec!["support-desk".to_string(), "review-desk".to_string()]),
                vec!["support-desk", "review-desk"],
            ),
            ("absent", None, vec!["research"]),
            ("empty", Some(Vec::new()), vec!["research"]),
        ] {
            let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
            let row = munarium_api_types::TokenInfoDto {
                jti: "tok-fictional".into(),
                uid: "library-reader".into(),
                access_level: 1,
                compartments: vec![],
                scopes: vec!["mcp".into()],
                runbook_refs: None,
                mcp_sets: names.clone(),
                issued_by: "fixture-operator".into(),
                issued_at: now.to_rfc3339(),
                expires_at: now.to_rfc3339(),
                revoked_at: None,
            };
            let activity_row = munarium_store_pg::access_tokens::McpToken {
                jti: row.jti.clone(),
                uid: row.uid.clone(),
                scopes: row.scopes.clone(),
                runbook_refs: None,
                mcp_sets: names,
                expires_at: now,
            };
            for (path, html) in [
                (
                    "/admin/tokens",
                    inventory::render_token_list(&admin, &[row]),
                ),
                (
                    "/admin/mcp",
                    mcp::render_mcp_tokens(&admin, &[activity_row]),
                ),
            ] {
                if !html.contains(">MCP tool sets</th>") {
                    unmet.push(format!("{path}: missing the MCP tool sets column"));
                }
                for name in expected.iter().copied() {
                    if !html.contains(name) {
                        unmet.push(format!("{path}: {label} claim should show {name}"));
                    }
                }
                if label == "named" && html.contains("research") {
                    unmet.push(format!(
                        "{path}: a named claim should show only its listed sets"
                    ));
                }
                assert!(
                    html.contains("library-reader"),
                    "{path}: ordinary token row"
                );
            }
        }
        assert!(unmet.is_empty(), "{}", unmet.join("\n"));
    }

    const APPROVE_CONFIRM: &str = "/admin/runs/run-x/steps/0/approve/confirm";

    #[tokio::test]
    async fn s15_token_scope_matrix_matches_the_api() {
        let state = state(static_auth()).await;
        let secret = state.config.token_secret.as_ref().unwrap();
        let csrf = csrf_for(&state, "m");
        let page = body_string(get(&state, "/admin/tokens/issue", Some("m"), false).await).await;
        assert!(page.contains(r#"name="scope_ops_read" value="1">"#));
        for scope in munarium_access::KNOWN_SCOPES {
            let review_url = format!(
                "/admin/tokens/issue?review=1&uid=alice&access_level=2&scope_{scope}=1&compartments=finance%2Clegal&runbook_refs=handbook&ttl_secs=60"
            );
            let review = body_string(get(&state, &review_url, Some("m"), false).await).await;
            let form = token_confirmation(&review, &csrf);
            let minted = post_form(&state, "/admin/tokens/issue", "m", &form).await;
            assert_eq!(minted.status(), StatusCode::OK);
            let body = body_string(minted).await;
            let (_, secret_element) = body.split_once(r#"<div class="secret">"#).unwrap();
            let (token, _) = secret_element.split_once("</div>").unwrap();
            let console_claims = munarium_access::verify(secret, token).unwrap();

            let api = crate::rest::router(state.clone()).oneshot(
                axum::http::Request::post("/v1/access-tokens")
                    .header("authorization", "Bearer m")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(serde_json::json!({
                        "uid": "alice", "access_level": 2, "scopes": [scope],
                        "compartments": ["finance", "legal"], "runbook_refs": ["handbook"], "ttl_secs": 60,
                    }).to_string())).unwrap()
            ).await.unwrap();
            assert_eq!(api.status(), StatusCode::OK);
            let issued: munarium_api_types::IssueTokenResponse =
                serde_json::from_str(&body_string(api).await).unwrap();
            let api_claims = munarium_access::verify(secret, &issued.token).unwrap();
            assert_eq!(console_claims.sub, api_claims.sub);
            assert_eq!(console_claims.ten, api_claims.ten);
            assert_eq!(console_claims.lvl, api_claims.lvl);
            assert_eq!(console_claims.cmp, api_claims.cmp);
            assert_eq!(console_claims.rb, api_claims.rb);
            assert_eq!(console_claims.scopes, api_claims.scopes);
            assert_eq!(console_claims.exp - console_claims.iat, 60);
            assert_eq!(console_claims.scopes, [*scope]);
            assert_eq!(body.matches(token).count(), 1);
        }
        for invalid in [
            "scope_mgmt=1&access_level=2",
            "scope_query=1&access_level=2147483648",
            "scope_query=1&access_level=not-an-integer",
        ] {
            let review_url = format!("/admin/tokens/issue?review=1&uid=alice&{invalid}");
            let response = get(&state, &review_url, Some("m"), false).await;
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert!(plan_in(&body_string(response).await).is_none());
        }
    }

    /// The confirmation is where the rw credential is checked, per
    /// submission, before any store access (the mgmt/rw split).
    #[tokio::test]
    async fn approving_a_gate_takes_the_rw_credential_not_the_mgmt_cookie() {
        let state = state(static_auth()).await;
        let csrf = csrf_for(&state, "m");
        // No rw credential in the form: refused before any store access.
        let body = body_string(
            post_form(
                &state,
                APPROVE_CONFIRM,
                "m",
                &format!("_csrf={csrf}&confirm=run-x&rw_token="),
            )
            .await,
        )
        .await;
        assert!(body.contains("rw credential"), "{body}");
        // The mgmt token itself is not rw either.
        let body = body_string(
            post_form(
                &state,
                APPROVE_CONFIRM,
                "m",
                &format!("_csrf={csrf}&confirm=run-x&rw_token=m"),
            )
            .await,
        )
        .await;
        assert!(body.contains("rw required"), "{body}");
        // Another tenant's rw token is refused, never applied across.
        let body = body_string(
            post_form(
                &state,
                APPROVE_CONFIRM,
                "m",
                &format!("_csrf={csrf}&confirm=run-x&rw_token=w2"),
            )
            .await,
        )
        .await;
        assert!(body.contains("different tenant"), "{body}");
        // The right rw token passes the credential gate; on the memory store
        // the run lookup is then what refuses (proving the gate was passed).
        let body = body_string(
            post_form(
                &state,
                APPROVE_CONFIRM,
                "m",
                &format!("_csrf={csrf}&confirm=run-x&rw_token=w"),
            )
            .await,
        )
        .await;
        assert!(body.contains("postgres"), "{body}");
        // And behind the view-only proxy the action is refused outright, on
        // the confirmation and on the v1.4 URL alike.
        for path in [APPROVE_CONFIRM, "/admin/runs/run-x/steps/0/approve"] {
            let body = body_string(
                post_form_view_only(
                    &state,
                    path,
                    "m",
                    &format!("_csrf={csrf}&confirm=run-x&rw_token=w"),
                )
                .await,
            )
            .await;
            assert!(body.contains("view-only"), "{path}: {body}");
        }
    }

    /// U4 for run-step approval, without a store: the review is a read and
    /// offers nothing it cannot back; the v1.4 POST is a review that still
    /// demands CSRF and ignores the rw token it carries; the confirmation
    /// refuses a wrong typed id, a missing CSRF token and a non-mgmt role
    /// before anything else.
    #[tokio::test]
    async fn approval_review_and_refusals_on_the_memory_store() {
        let state = state(static_auth()).await;
        let csrf = csrf_for(&state, "m");
        let review = "/admin/runs/run-x/steps/0/approve";
        let resp = get(&state, review, Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("postgres"), "{body}");
        assert!(plan_in(&body).is_none(), "{body}");
        // The v1.4 POST: CSRF still required, and with it the review — the
        // rw token in a v1.4 form approves nothing and is never echoed.
        let body =
            body_string(post_form(&state, review, "m", "_csrf=deadbeef&rw_token=w").await).await;
        assert!(body.contains("stale form"), "{body}");
        let body =
            body_string(post_form(&state, review, "m", &format!("_csrf={csrf}&rw_token=w")).await)
                .await;
        assert!(body.contains("postgres"), "{body}");
        assert!(!body.contains("rw required") && !body.contains("value=\"w\""));
        // The confirmation: missing CSRF, wrong typed id, wrong role.
        let body =
            body_string(post_form(&state, APPROVE_CONFIRM, "m", "confirm=run-x&rw_token=w").await)
                .await;
        assert!(body.contains("stale form"), "{body}");
        let resp = post_form(
            &state,
            APPROVE_CONFIRM,
            "m",
            &format!("_csrf={csrf}&confirm=run-y&rw_token=w"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "no run to re-review");
        let body = body_string(resp).await;
        assert!(body.contains("postgres"), "{body}");
        let resp = post_form(
            &state,
            APPROVE_CONFIRM,
            "w",
            &format!("_csrf={}&confirm=run-x&rw_token=w", csrf_for(&state, "w")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin/login");
    }

    /// R7: the console approval obtains a heavy admission slot on the REST
    /// plane, like `POST /v1/runs/{run_id}/steps/{ordinal}/approve`, and is
    /// shed with the overloaded notice (503, `Retry-After: 1`) when there is
    /// none — whether the heavy bound or the ordinary pool is full. The
    /// control reserve is never used. Every refusal that precedes admission
    /// (CSRF, typed id, rw credential) costs no slot.
    #[tokio::test]
    async fn console_approval_is_admitted_as_heavy_work() {
        let admission = crate::admission::AdmissionConfig::new(4, 1, 1).unwrap();
        let state = AppState::new_with_admission(test_config(static_auth()), admission)
            .await
            .expect("state");
        let csrf = csrf_for(&state, "m");
        let good = format!("_csrf={csrf}&confirm=run-x&rw_token=w");
        let shed_metric = r#"munarium_admission_shed_total{plane="rest",class="heavy"}"#;
        let admitted_metric =
            r#"munarium_admission_total{plane="rest",class="heavy",slot="ordinary"}"#;
        let metric = |series: &str| -> u64 {
            crate::metrics::render(&state)
                .lines()
                .find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
                .unwrap_or(0)
        };

        // The heavy bound is full: shed, nothing read, nothing approved.
        let heavy = state.admission.rest.heavy.as_ref().unwrap().clone();
        let held = heavy.clone().try_acquire_owned().unwrap();
        let resp = post_form(&state, APPROVE_CONFIRM, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(resp.headers()["retry-after"], "1");
        let body = body_string(resp).await;
        assert!(body.contains("overloaded"), "{body}");
        assert!(body.contains("Nothing was approved"), "{body}");
        assert!(!body.contains("postgres"), "shed before the store: {body}");
        assert_eq!(metric(shed_metric), 1);
        // A refusal before admission takes no slot and sheds nothing.
        let body = body_string(
            post_form(
                &state,
                APPROVE_CONFIRM,
                "m",
                &format!("_csrf={csrf}&confirm=run-x&rw_token=w2"),
            )
            .await,
        )
        .await;
        assert!(body.contains("different tenant"), "{body}");
        assert_eq!(metric(shed_metric), 1);
        drop(held);

        // The ordinary pool is full while the reserve is free: still shed —
        // heavy work never takes the control reserve.
        let n = state.admission.rest.ordinary.available_permits() as u32;
        let ordinary = state
            .admission
            .rest
            .ordinary
            .clone()
            .try_acquire_many_owned(n)
            .unwrap();
        let resp = post_form(&state, APPROVE_CONFIRM, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(state.admission.rest.reserve.available_permits(), 1);
        assert_eq!(heavy.available_permits(), 1, "the shed released its token");
        assert_eq!(metric(shed_metric), 2);
        drop(ordinary);

        // Room everywhere: admitted as heavy (the memory store then refuses
        // the run read), and every permit is returned afterwards.
        let body = body_string(post_form(&state, APPROVE_CONFIRM, "m", &good).await).await;
        assert!(body.contains("postgres"), "{body}");
        assert_eq!(metric(admitted_metric), 1);
        assert_eq!(heavy.available_permits(), 1);
        assert_eq!(state.admission.rest.ordinary.available_permits(), 3);
        // The review pages are reads and are never admitted or shed.
        let held = heavy.clone().try_acquire_owned().unwrap();
        let resp = get(
            &state,
            "/admin/runs/run-x/steps/0/approve",
            Some("m"),
            false,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        drop(held);
        assert_eq!(metric(shed_metric), 2);
    }

    /// Only the listed console route is admitted; anything else is refused
    /// rather than silently admitted, and every listed route is served.
    #[tokio::test]
    async fn console_heavy_routes_are_served_and_unlisted_routes_are_refused() {
        let state = state(static_auth()).await;
        assert!(crate::admission::admit_console(&state, "POST", "/admin/tokens/issue").is_none());
        assert!(
            crate::admission::admit_console(&state, "GET", runbooks::APPROVE_CONFIRM_ROUTE)
                .is_none()
        );
        assert!(
            crate::admission::admit_console(&state, "POST", runbooks::APPROVE_CONFIRM_ROUTE)
                .is_some()
        );
        for (method, template) in crate::admission::CONSOLE_HEAVY {
            let path = template
                .replace("{run_id}", "run-x")
                .replace("{ordinal}", "0");
            let resp = crate::rest::router(state.clone())
                .oneshot(
                    axum::http::Request::builder()
                        .method(*method)
                        .uri(&path)
                        .header("authorization", "Bearer m")
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(axum::body::Body::from("_csrf=x"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "{method} {path} is not served"
            );
            assert!(body_string(resp).await.contains("stale form"));
        }
    }

    // -----------------------------------------------------------------------
    // U4: token revocation is reviewed, then confirmed by typing the jti
    // -----------------------------------------------------------------------

    async fn post_form_view_only(
        state: &Arc<AppState>,
        path: &str,
        bearer: &str,
        form: &str,
    ) -> Response {
        crate::rest::router(state.clone())
            .oneshot(
                axum::http::Request::post(path)
                    .header("authorization", format!("Bearer {bearer}"))
                    .header(VIEW_ONLY_HEADER, "1")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(axum::body::Body::from(form.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    pub(super) fn plan_in(body: &str) -> Option<String> {
        let start = body.find(r#"name="plan" value=""#)? + r#"name="plan" value=""#.len();
        let len = body[start..].find('"')?;
        Some(body[start..start + len].to_string())
    }

    /// Without a store the review cannot load its target, so it offers no
    /// confirmation; every refusal that precedes the store read still
    /// refuses. (The acting path is exercised against PostgreSQL below.)
    #[tokio::test]
    async fn revoke_review_and_refusals_on_the_memory_store() {
        let state = state(static_auth()).await;
        let csrf = csrf_for(&state, "m");
        // The review is a read and offers nothing it cannot back.
        let resp = get(&state, "/admin/tokens/tok-x/revoke", Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("postgres"), "{body}");
        assert!(plan_in(&body).is_none(), "{body}");
        // The v1.4 POST still demands the CSRF token.
        let body = body_string(
            post_form(&state, "/admin/tokens/tok-x/revoke", "m", "_csrf=deadbeef").await,
        )
        .await;
        assert!(body.contains("stale form"), "{body}");
        // The confirmation: missing CSRF, wrong role, view-only.
        let form = "plan=00&confirm=tok-x";
        let body =
            body_string(post_form(&state, "/admin/tokens/tok-x/revoke/confirm", "m", form).await)
                .await;
        assert!(body.contains("stale form"), "{body}");
        let resp = post_form(
            &state,
            "/admin/tokens/tok-x/revoke/confirm",
            "w",
            &format!("_csrf={}&{form}", csrf_for(&state, "w")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin/login");
        let body = body_string(
            post_form_view_only(
                &state,
                "/admin/tokens/tok-x/revoke/confirm",
                "m",
                &format!("_csrf={csrf}&{form}"),
            )
            .await,
        )
        .await;
        assert!(body.contains("view-only passthrough"), "{body}");
        let body = body_string(
            post_form_view_only(
                &state,
                "/admin/tokens/tok-x/revoke",
                "m",
                &format!("_csrf={csrf}"),
            )
            .await,
        )
        .await;
        assert!(body.contains("view-only passthrough"), "{body}");
    }

    async fn revoked_at(state: &AppState, tenant: &str, jti: &str) -> Option<String> {
        crate::reports_api::op_get_token(state, tenant, jti)
            .await
            .expect("token row")
            .revoked_at
    }

    async fn issue(state: &AppState, tenant: &str, uid: &str) -> String {
        state
            .tokens
            .issue(
                "console-test",
                tenant,
                munarium_api_types::IssueTokenRequest {
                    uid: uid.into(),
                    access_level: 1,
                    compartments: vec!["finance".into()],
                    scopes: vec!["query".into()],
                    runbook_refs: None,
                    mcp_sets: None,
                    ttl_secs: Some(600),
                },
            )
            .await
            .expect("issue")
            .jti
    }

    /// The whole U4 contract against PostgreSQL: the preview never revokes;
    /// a wrong identifier, missing or foreign CSRF token, wrong role,
    /// view-only header, another operator's plan, a target changed after
    /// review, or an already-revoked target never acts; the correct
    /// confirmation revokes exactly once; a duplicate is harmless; and the
    /// `/v1` route is unchanged.
    #[tokio::test]
    async fn token_revocation_is_reviewed_then_confirmed_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U4 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u4-{}", uuid::Uuid::new_v4().simple());
        let other = format!("{tenant}-other");
        let mut cfg = test_config(AuthMode::Static(vec![
            ("m".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("m2".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("w".into(), tenant.clone(), crate::config::StaticRole::Rw),
            ("mo".into(), other.clone(), crate::config::StaticRole::Mgmt),
        ]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let csrf = csrf_for(&state, "m");
        let jti = issue(&state, &tenant, "alice").await;
        let review = format!("/admin/tokens/{jti}/revoke");
        let confirm = format!("{review}/confirm");

        // The list links to the review; the review states the target and the
        // consequence and carries a plan. Refreshing it acts on nothing.
        let body = body_string(get(&state, "/admin/tokens", Some("m"), false).await).await;
        assert!(body.contains(&format!(r#"action="{review}""#)), "{body}");
        let resp = get(&state, &review, Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains(&jti) && body.contains("alice"), "{body}");
        assert!(body.contains("NOT enforced at verify time"), "{body}");
        let plan = plan_in(&body).expect("confirmation offered");
        let again = body_string(get(&state, &review, Some("m"), false).await).await;
        assert_eq!(plan_in(&again).as_deref(), Some(plan.as_str()));
        // The v1.4 POST is now a preview too.
        let body =
            body_string(post_form(&state, &review, "m", &format!("_csrf={csrf}")).await).await;
        assert!(plan_in(&body).is_some(), "{body}");
        assert_eq!(revoked_at(&state, &tenant, &jti).await, None);

        let good = format!("_csrf={csrf}&plan={plan}&confirm={jti}");
        // Wrong identifier: the review again, with the refusal.
        let resp = post_form(
            &state,
            &confirm,
            "m",
            &format!("_csrf={csrf}&plan={plan}&confirm=tok-wrong"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body_string(resp).await.contains("does not match"));
        // Missing CSRF, and another credential's CSRF token.
        for form in [
            format!("plan={plan}&confirm={jti}"),
            format!("_csrf={}&plan={plan}&confirm={jti}", csrf_for(&state, "m2")),
        ] {
            let body = body_string(post_form(&state, &confirm, "m", &form).await).await;
            assert!(body.contains("stale form"), "{body}");
        }
        // Wrong role.
        let resp = post_form(&state, &confirm, "w", &good).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin/login");
        // View-only.
        let body = body_string(post_form_view_only(&state, &confirm, "m", &good).await).await;
        assert!(body.contains("view-only passthrough"), "{body}");
        // Another operator presenting this operator's plan, with its own
        // valid CSRF token: the plan is bound to the reviewer.
        let resp = post_form(
            &state,
            &confirm,
            "m2",
            &format!("_csrf={}&plan={plan}&confirm={jti}", csrf_for(&state, "m2")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        // A forged plan.
        let resp = post_form(
            &state,
            &confirm,
            "m",
            &format!("_csrf={csrf}&plan={}&confirm={jti}", "0".repeat(64)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        // Another tenant's operator cannot even see the target.
        let resp = get(&state, &review, Some("mo"), false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let resp = post_form(
            &state,
            &confirm,
            "mo",
            &format!("_csrf={}&plan={plan}&confirm={jti}", csrf_for(&state, "mo")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(revoked_at(&state, &tenant, &jti).await, None);

        // The correct confirmation revokes, once.
        let resp = post_form(&state, &confirm, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin/tokens");
        let first = revoked_at(&state, &tenant, &jti).await.expect("revoked");
        // A duplicate submission (a double click, a refresh of the POST)
        // changes nothing and says so.
        let resp = post_form(&state, &confirm, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert!(body_string(resp).await.contains("already revoked"));
        assert_eq!(revoked_at(&state, &tenant, &jti).await, Some(first));
        // An empty plan offers no confirmation.
        let body = body_string(get(&state, &review, Some("m"), false).await).await;
        assert!(body.contains("nothing to confirm"), "{body}");
        assert!(plan_in(&body).is_none(), "{body}");

        // A target changed between preview and confirmation.
        let changed = issue(&state, &tenant, "bob").await;
        let body = body_string(
            get(
                &state,
                &format!("/admin/tokens/{changed}/revoke"),
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        let plan = plan_in(&body).expect("plan");
        sqlx::query(
            "UPDATE access_tokens SET expires_at = expires_at + interval '1 hour'
              WHERE tenant_id = $1 AND jti = $2",
        )
        .bind(&tenant)
        .bind(&changed)
        .execute(state.pg_pool().expect("pool"))
        .await
        .expect("update");
        let resp = post_form(
            &state,
            &format!("/admin/tokens/{changed}/revoke/confirm"),
            "m",
            &format!("_csrf={csrf}&plan={plan}&confirm={changed}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert!(body_string(resp).await.contains("no longer matches"));
        assert_eq!(revoked_at(&state, &tenant, &changed).await, None);

        // Revoked through /v1 after review: the confirmation does not act,
        // and the /v1 route keeps its v1.4 behaviour (200, idempotent).
        let body = body_string(
            get(
                &state,
                &format!("/admin/tokens/{changed}/revoke"),
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        let plan = plan_in(&body).expect("plan");
        for _ in 0..2 {
            let resp = crate::rest::router(state.clone())
                .oneshot(
                    axum::http::Request::post(format!("/v1/access-tokens/{changed}/revoke"))
                        .header("authorization", "Bearer m")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert!(body_string(resp).await.contains(r#""revoked":true"#));
        }
        let v1_time = revoked_at(&state, &tenant, &changed)
            .await
            .expect("revoked");
        let resp = post_form(
            &state,
            &format!("/admin/tokens/{changed}/revoke/confirm"),
            "m",
            &format!("_csrf={csrf}&plan={plan}&confirm={changed}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(revoked_at(&state, &tenant, &changed).await, Some(v1_time));

        let rows = audit_rows(&state, &tenant, "token.revoke").await;
        assert_eq!(rows.iter().filter(|r| r.outcome == "ok").count(), 1);
        for code in [
            "confirmation-mismatch",
            "csrf",
            "forbidden",
            "view-only",
            "stale-plan",
            "already-revoked",
        ] {
            assert!(
                rows.iter()
                    .any(|row| row.refusal_code.as_deref() == Some(code)),
                "missing refusal {code}"
            );
        }
    }

    const APPROVAL_SHAPE: &str = "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: approval, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n";
    const APPROVAL_BOOK: &str = "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {name: approval, version: 1}\nspec:\n  shape: approval@1\n  steps:\n    - resolveSources: {}\n    - buildIndex: {}\n    - verify: {}\n    - cutover: {approval: required}\n    - retireOld: {keep_versions: 2}\n";

    /// A fresh run of the fictional approval runbook, stopped at step 3.
    async fn awaiting_run(state: &AppState, tenant: &str) -> String {
        let store = state.store_for(tenant).await.expect("store");
        let version = store.create_version(None, None).await.expect("version");
        let (run, status) =
            crate::runbooks_api::op_run_runbook(state, tenant, "approval@1", Some(&version))
                .await
                .expect("run");
        assert_eq!(status, "awaiting_approval");
        run
    }

    async fn step_state(state: &AppState, tenant: &str, run: &str, ordinal: usize) -> String {
        crate::runbooks_api::op_get_run(state, tenant, run)
            .await
            .expect("run")
            .steps[ordinal]
            .state
            .clone()
    }

    /// U4 and R7 for run-step approval against PostgreSQL: the review and the
    /// v1.4 POST never approve; a wrong typed id, a missing or foreign rw
    /// credential, another operator's or a forged plan, another tenant, a
    /// step changed after review, and a full heavy bound never approve; the
    /// correct confirmation approves exactly once; a duplicate, or one
    /// arriving after `/v1` approved the step, changes nothing.
    #[tokio::test]
    async fn run_step_approval_is_reviewed_admitted_then_confirmed_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console approval PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-approve-{}", uuid::Uuid::new_v4().simple());
        let other = format!("{tenant}-other");
        let mut cfg = test_config(AuthMode::Static(vec![
            ("m".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("m2".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("w".into(), tenant.clone(), crate::config::StaticRole::Rw),
            ("mo".into(), other.clone(), crate::config::StaticRole::Mgmt),
            ("wo".into(), other.clone(), crate::config::StaticRole::Rw),
        ]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let admission = crate::admission::AdmissionConfig::new(4, 0, 1).unwrap();
        let state = AppState::new_with_admission(cfg, admission)
            .await
            .expect("state");
        crate::runbooks_api::op_apply_shape(&state, &tenant, APPROVAL_SHAPE, None, None)
            .await
            .expect("shape");
        state
            .retrieval_for(&tenant)
            .expect("retrieval")
            .put_source(
                "",
                "text/plain",
                "approval/notice.txt",
                Some("approval@1"),
                b"A fictional approval notice.",
            )
            .await
            .expect("source");
        crate::runbooks_api::op_apply_runbook(&state, &tenant, APPROVAL_BOOK)
            .await
            .expect("runbook");
        let run = awaiting_run(&state, &tenant).await;
        let csrf = csrf_for(&state, "m");
        let review = format!("/admin/runs/{run}/steps/3/approve");
        let confirm = format!("{review}/confirm");

        // The run page links to the review; the review states the step, what
        // runs next and the consequence, and carries a plan. Refreshing it
        // approves nothing.
        let body =
            body_string(get(&state, &format!("/admin/runs/{run}"), Some("m"), false).await).await;
        assert!(body.contains(&format!(r#"action="{review}""#)), "{body}");
        let body = body_string(get(&state, &review, Some("m"), false).await).await;
        assert!(
            body.contains("cutover") && body.contains("retireOld"),
            "{body}"
        );
        assert!(body.contains("rw</strong> operation"), "{body}");
        let plan = plan_in(&body).expect("confirmation offered");
        let again = body_string(get(&state, &review, Some("m"), false).await).await;
        assert_eq!(plan_in(&again).as_deref(), Some(plan.as_str()));
        // The v1.4 POST, even carrying a valid rw token, is a review.
        let body =
            body_string(post_form(&state, &review, "m", &format!("_csrf={csrf}&rw_token=w")).await)
                .await;
        assert!(plan_in(&body).is_some(), "{body}");
        assert_eq!(
            step_state(&state, &tenant, &run, 3).await,
            "awaiting_approval"
        );

        let good = format!("_csrf={csrf}&plan={plan}&confirm={run}&rw_token=w");
        // Wrong typed id.
        let resp = post_form(
            &state,
            &confirm,
            "m",
            &format!("_csrf={csrf}&plan={plan}&confirm=run-wrong&rw_token=w"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body_string(resp).await.contains("does not match"));
        // No rw credential, the mgmt token as rw, another tenant's rw token.
        for (rw, why) in [
            ("", "rw credential"),
            ("m", "rw required"),
            ("wo", "different tenant"),
        ] {
            let body = body_string(
                post_form(
                    &state,
                    &confirm,
                    "m",
                    &format!("_csrf={csrf}&plan={plan}&confirm={run}&rw_token={rw}"),
                )
                .await,
            )
            .await;
            assert!(body.contains(why), "{rw}: {body}");
        }
        // Wrong role and view-only.
        let resp = post_form(&state, &confirm, "w", &good).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let body = body_string(post_form_view_only(&state, &confirm, "m", &good).await).await;
        assert!(body.contains("view-only passthrough"), "{body}");
        // Another operator presenting this operator's plan, and a forged one.
        let resp = post_form(
            &state,
            &confirm,
            "m2",
            &format!(
                "_csrf={}&plan={plan}&confirm={run}&rw_token=w",
                csrf_for(&state, "m2")
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let resp = post_form(
            &state,
            &confirm,
            "m",
            &format!(
                "_csrf={csrf}&plan={}&confirm={run}&rw_token=w",
                "0".repeat(64)
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        // Another tenant's operator cannot see the run or act on it.
        let resp = get(&state, &review, Some("mo"), false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let resp = post_form(
            &state,
            &confirm,
            "mo",
            &format!(
                "_csrf={}&plan={plan}&confirm={run}&rw_token=wo",
                csrf_for(&state, "mo")
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        // R7: no heavy slot, no approval.
        let heavy = state.admission.rest.heavy.as_ref().unwrap().clone();
        let held = heavy.clone().try_acquire_owned().unwrap();
        let resp = post_form(&state, &confirm, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(resp.headers()["retry-after"], "1");
        drop(held);
        assert_eq!(
            step_state(&state, &tenant, &run, 3).await,
            "awaiting_approval"
        );

        // The correct confirmation approves, once, and the run resumes.
        let resp = post_form(&state, &confirm, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], format!("/admin/runs/{run}"));
        assert_eq!(step_state(&state, &tenant, &run, 3).await, "done");
        let resp = post_form(&state, &confirm, "m", &good).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert!(body_string(resp).await.contains("not awaiting approval"));
        let body = body_string(get(&state, &review, Some("m"), false).await).await;
        assert!(
            body.contains("nothing to confirm") && plan_in(&body).is_none(),
            "{body}"
        );

        // A step changed between review and confirmation.
        let changed = awaiting_run(&state, &tenant).await;
        let review = format!("/admin/runs/{changed}/steps/3/approve");
        let plan = plan_in(&body_string(get(&state, &review, Some("m"), false).await).await)
            .expect("plan");
        sqlx::query(
            "UPDATE runbook_steps SET detail = '{\"note\":\"changed\"}'::jsonb
              WHERE tenant_id = $1 AND run_id = $2 AND ordinal = 3",
        )
        .bind(&tenant)
        .bind(&changed)
        .execute(state.pg_pool().expect("pool"))
        .await
        .expect("update");
        let resp = post_form(
            &state,
            &format!("{review}/confirm"),
            "m",
            &format!("_csrf={csrf}&plan={plan}&confirm={changed}&rw_token=w"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert!(body_string(resp).await.contains("no longer matches"));
        assert_eq!(
            step_state(&state, &tenant, &changed, 3).await,
            "awaiting_approval"
        );

        // Approved through /v1 after review: the confirmation does not act.
        let plan = plan_in(&body_string(get(&state, &review, Some("m"), false).await).await)
            .expect("plan");
        let resp = crate::rest::router(state.clone())
            .oneshot(
                axum::http::Request::post(format!("/v1/runs/{changed}/steps/3/approve"))
                    .header("authorization", "Bearer w")
                    .header("x-munarium-uid", "console-test")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = post_form(
            &state,
            &format!("{review}/confirm"),
            "m",
            &format!("_csrf={csrf}&plan={plan}&confirm={changed}&rw_token=w"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(step_state(&state, &tenant, &changed, 3).await, "done");

        let rows = audit_rows(&state, &tenant, "run.step.approve").await;
        assert_eq!(rows.iter().filter(|r| r.outcome == "ok").count(), 1);
        for code in [
            "confirmation-mismatch",
            "rw-credential",
            "forbidden",
            "view-only",
            "stale-plan",
            "overloaded",
        ] {
            assert!(
                rows.iter()
                    .any(|row| row.refusal_code.as_deref() == Some(code)),
                "missing refusal {code}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // U8: bounded lists
    // -----------------------------------------------------------------------

    #[test]
    fn console_list_bounds_and_cursors() {
        use crate::reports_api::{console_page_limit, keyset_page, parse_keyset};
        use munarium_limits::Limit::{ConsoleAudit, ConsoleBrowse};
        for (limit, asked, rows) in [
            (ConsoleBrowse, None, 50),
            (ConsoleBrowse, Some(""), 50),
            (ConsoleBrowse, Some("x"), 50),
            (ConsoleBrowse, Some("7"), 7),
            (ConsoleBrowse, Some("200"), 200),
            (ConsoleAudit, None, 100),
            (ConsoleAudit, Some("500"), 500),
        ] {
            assert_eq!(console_page_limit(limit, asked), (rows, None), "{asked:?}");
        }
        for (limit, asked, rows) in [
            (ConsoleBrowse, "0", 1),
            (ConsoleBrowse, "-5", 1),
            (ConsoleBrowse, "201", 200),
            (ConsoleAudit, "501", 500),
        ] {
            let (used, message) = console_page_limit(limit, Some(asked));
            assert_eq!(used, rows, "{asked}");
            let message = message.unwrap();
            for part in [limit.definition().name, asked] {
                assert!(message.contains(part), "{message}");
            }
        }
        // Cursors: absent is the first page; malformed is caller error.
        assert!(parse_keyset(None).unwrap().is_none());
        assert!(parse_keyset(Some(" ")).unwrap().is_none());
        for bad in ["2026-01-01", "nope~tok-1", "2026-01-01T00:00:00Z~", "~tok"] {
            assert!(
                matches!(parse_keyset(Some(bad)), Err(KernelError::InvalidInput(_))),
                "{bad}"
            );
        }
        let (ts, key) = parse_keyset(Some("2026-01-01T00:00:00.000123Z~tok-1"))
            .unwrap()
            .unwrap();
        assert_eq!(ts.timestamp_subsec_micros(), 123);
        assert_eq!(key, "tok-1");
        // A full page plus one: trimmed, cursor from the last row kept.
        let rows = (0..4)
            .map(|i| (i, format!("ts{i}"), format!("k{i}")))
            .collect::<Vec<_>>();
        let page = keyset_page(rows.clone(), 3, 9);
        assert_eq!(page.rows, vec![0, 1, 2]);
        assert_eq!(page.total, 9);
        assert_eq!(page.next_before.as_deref(), Some("ts2~k2"));
        // Exactly the limit: no further page, so no cursor.
        let page = keyset_page(rows[..3].to_vec(), 3, 3);
        assert_eq!(page.rows.len(), 3);
        assert!(page.next_before.is_none());
    }

    /// The "older" link of a rendered list page, unescaped, if any.
    fn older_href(body: &str) -> Option<String> {
        let end = body.find(r#"">older →</a>"#)?;
        let start = body[..end].rfind(r#"href=""#)? + r#"href=""#.len();
        Some(body[start..end].replace("&amp;", "&"))
    }

    /// Walk a list from its first page through every "older" link, checking
    /// each page's bound and count, and return each page's row keys in order.
    async fn walk_pages(
        state: &Arc<AppState>,
        first: &str,
        limit: usize,
        total: usize,
        row_key: &dyn Fn(&str) -> Vec<String>,
    ) -> Vec<String> {
        let mut seen = Vec::new();
        let mut next = Some(first.to_string());
        let mut pages = 0;
        while let Some(url) = next {
            pages += 1;
            assert!(pages <= total + 1, "pagination does not terminate");
            let resp = get(state, &url, Some("m"), false).await;
            assert_eq!(resp.status(), StatusCode::OK, "{url}");
            let body = body_string(resp).await;
            let keys = row_key(&body);
            assert!(keys.len() <= limit, "{url}: {} rows", keys.len());
            assert!(
                body.contains(&format!("showing {} of {total}", keys.len())),
                "{url}: {body}"
            );
            if pages > 1 {
                assert!(body.contains("← newest</a>"), "{url}: {body}");
            }
            let shown = keys.len();
            seen.extend(keys);
            next = older_href(&body);
            if next.is_none() {
                assert_eq!(seen.len(), total, "last page {url}");
            } else {
                assert_eq!(shown, limit, "a page before the last is full: {url}");
            }
        }
        seen
    }

    /// Every `<code>…</code>` cell whose text starts with `prefix`.
    fn codes(body: &str, prefix: &str) -> Vec<String> {
        body.split("<code>")
            .skip(1)
            .filter_map(|c| c.split_once("</code>").map(|(v, _)| v.to_string()))
            .filter(|v| v.starts_with(prefix))
            .collect()
    }

    #[tokio::test]
    async fn token_session_and_finding_lists_are_bounded_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U8 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u8-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();

        // Tokens: seven, three sharing one issued_at so the jti tiebreaker
        // is exercised at a page boundary.
        let mut jtis = Vec::new();
        for i in 0..7 {
            jtis.push(issue(&state, &tenant, &format!("user{i}")).await);
        }
        sqlx::query(
            "UPDATE access_tokens SET issued_at = '2026-01-01T00:00:00.5Z'
              WHERE tenant_id = $1 AND jti = ANY($2)",
        )
        .bind(&tenant)
        .bind(&jtis[1..4])
        .execute(&pool)
        .await
        .unwrap();
        let tokens = walk_pages(&state, "/admin/tokens?limit=2", 2, 7, &|b: &str| {
            codes(b, "tok-")
        })
        .await;
        let mut sorted = tokens.clone();
        sorted.sort();
        sorted.dedup();
        let mut expected = jtis.clone();
        expected.sort();
        assert_eq!(sorted, expected, "every token exactly once: {tokens:?}");
        // The uid filter carries through the count and the links.
        let body =
            body_string(get(&state, "/admin/tokens?uid=user3", Some("m"), false).await).await;
        assert!(body.contains("showing 1 of 1"), "{body}");
        // The bound holds without a limit parameter, and a huge one clamps.
        let body = body_string(get(&state, "/admin/tokens", Some("m"), false).await).await;
        assert!(body.contains("showing 7 of 7"), "{body}");
        assert!(older_href(&body).is_none());
        let body =
            body_string(get(&state, "/admin/tokens?limit=99999", Some("m"), false).await).await;
        assert!(body.contains("showing 7 of 7"), "{body}");
        // A malformed cursor is a caller error on the page, never a 500.
        let resp = get(&state, "/admin/tokens?before=garbage", Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(body_string(resp).await.contains("before:"));

        // Sessions: five, two sharing their activity time.
        let mut ids = Vec::new();
        for i in 0..5 {
            let id = format!("ses-u8-{i}");
            let at = if i < 2 {
                "2026-02-01T00:00:00Z".to_string()
            } else {
                format!("2026-02-0{}T00:00:00Z", i + 1)
            };
            sqlx::query(
                "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level, created_at)
                 VALUES ($1, $2, 'u', 'rb@1', 0, $3::timestamptz)",
            )
            .bind(&tenant)
            .bind(&id)
            .bind(&at)
            .execute(&pool)
            .await
            .unwrap();
            ids.push(id);
        }
        let session_rows = |b: &str| -> Vec<String> {
            b.split(r#"<a href="/admin/sessions/"#)
                .skip(1)
                .filter_map(|c| c.split_once('"').map(|(v, _)| v.to_string()))
                .collect()
        };
        let sessions = walk_pages(&state, "/admin/sessions?limit=2", 2, 5, &session_rows).await;
        let mut sorted = sessions.clone();
        sorted.sort();
        assert_eq!(sorted, ids, "every session exactly once: {sessions:?}");
        assert_eq!(sessions[0], "ses-u8-4", "newest first");

        // Findings: six at one recorded_at, two of them identical in every
        // displayed column, so only the tie-count cursor can page them.
        for (i, msg) in ["a", "b", "c", "dup", "dup", "e"].iter().enumerate() {
            sqlx::query(
                "INSERT INTO gate_findings
                   (tenant_id, version_id, seq, rule_id, severity, message, recorded_at)
                 VALUES ($1, 'ver-u8', $2, 'gate.u8', 'warn', $3, '2026-03-01T00:00:00Z')",
            )
            .bind(&tenant)
            .bind(if *msg == "dup" { 9 } else { i as i64 })
            .bind(*msg)
            .execute(&pool)
            .await
            .unwrap();
        }
        let finding_rows = |b: &str| -> Vec<String> {
            b.split("<tr><td>")
                .skip(1)
                .map(|row| {
                    row.split("<td>")
                        .last()
                        .and_then(|c| c.split_once("</td>"))
                        .map(|(v, _)| v.to_string())
                        .unwrap_or_default()
                })
                .collect()
        };
        let mut findings = walk_pages(&state, "/admin/findings?limit=4", 4, 6, &finding_rows).await;
        findings.sort();
        assert_eq!(findings, ["a", "b", "c", "dup", "dup", "e"]);
        // Filters narrow the count, and a page of one walks all six.
        let body =
            body_string(get(&state, "/admin/findings?severity=block", Some("m"), false).await)
                .await;
        assert!(body.contains("showing 0 of 0"), "{body}");
        let mut findings = walk_pages(
            &state,
            "/admin/findings?rule=gate.&severity=warn&limit=1",
            1,
            6,
            &finding_rows,
        )
        .await;
        findings.sort();
        assert_eq!(findings, ["a", "b", "c", "dup", "dup", "e"]);
    }

    const SHAPE: &str = "apiVersion: munarium.ioka.io/v1\nkind: Shape\n\
        metadata: { name: contract-clauses, version: 1 }\n\
        spec:\n  fact:\n    schema:\n      type: object\n      required: [subject]\n\
        \x20 chunking: { max_chars: 512 }\n";

    #[tokio::test]
    async fn shape_viewer_and_runbooks_hub_render_from_the_registry() {
        // Disabled auth: the pseudo-principal is rw AND mgmt, so one router
        // publishes the shape and reads the admin pages.
        let state = state(AuthMode::Disabled).await;
        let resp = crate::rest::router(state.clone())
            .oneshot(
                axum::http::Request::post("/v1/shapes")
                    .header("content-type", "text/yaml")
                    .body(axum::body::Body::from(SHAPE))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{}", body_string(resp).await);

        // The hub lists the shape from the registry and says honestly that
        // the runbook/run tables need postgres.
        let body = body_string(get(&state, "/admin/runbooks", None, false).await).await;
        assert!(body.contains("contract-clauses@1"), "{body}");
        assert!(body.contains("/admin/shapes/contract-clauses@1"), "{body}");
        assert!(body.contains("postgres"), "{body}");

        // The viewer: metadata, the fact schema, chunking, and the yaml —
        // flagged as re-serialized because the memory store keeps no bytes.
        let resp = get(&state, "/admin/shapes/contract-clauses@1", None, false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("contract-clauses"), "{body}");
        assert!(body.contains("&quot;required&quot;"), "{body}");
        assert!(body.contains("512"), "{body}");
        assert!(body.contains("re-serialized"), "{body}");

        // Unknown shape: a real 404, not a 200 with a sad face.
        let resp = get(&state, "/admin/shapes/nope@9", None, false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    // -----------------------------------------------------------------------
    // U3: the attention strip
    // -----------------------------------------------------------------------

    /// On the memory store the table-backed checks cannot be read: they are
    /// listed as unavailable, the strip is not an all-clear, and the
    /// process-state check (datastore admission) is still observed.
    #[tokio::test]
    async fn overview_attention_on_the_memory_store_is_not_an_all_clear() {
        let state = state(static_auth()).await;
        let body = body_string(get(&state, "/admin", Some("m"), false).await).await;
        let strip_at = body.find(r#"<section class="attention""#).expect("strip");
        assert!(
            strip_at < body.find("<h2>control plane</h2>").unwrap(),
            "the strip leads the page"
        );
        assert!(body.contains("/admin/attention"));
        let body = body_string(get(&state, "/admin/attention", Some("m"), false).await).await;
        assert!(body.contains("unavailable</span>"), "{body}");
        for what in [
            "runs awaiting gate approval",
            "blocking gate findings in the last 24 hours",
            "index build jobs failed in the last 24 hours",
            "guarded commands with an unresolved outcome",
        ] {
            assert!(body.contains(&format!(">{what}")), "{what}: {body}");
        }
        // Observed (process state) and zero on this replica: not listed.
        assert!(!body.contains("cannot serve yet"), "{body}");
        assert!(
            !body.contains(r#"<span class="badge good">clear</span>"#),
            "{body}"
        );
    }

    /// Against PostgreSQL: each condition is an observed count for this
    /// tenant, listed with its label and link; rows outside the condition
    /// (a running run, an old finding, a leased attempt, a completed command)
    /// do not count; another tenant sees none of them and reads clear.
    #[tokio::test]
    async fn overview_attention_counts_observed_state_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U3 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u3-{}", uuid::Uuid::new_v4().simple());
        let quiet = format!("{tenant}-quiet");
        let mut cfg = test_config(AuthMode::Static(vec![
            ("m".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("mq".into(), quiet.clone(), crate::config::StaticRole::Mgmt),
        ]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        cfg.token_revocation_check = true;
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();
        for sql in [
            "INSERT INTO runbook_runs (tenant_id, id, runbook_ref, state) VALUES
               ($1, 'run-u3-a', 'rb@1', 'awaiting_approval'),
               ($1, 'run-u3-b', 'rb@1', 'awaiting_approval'),
               ($1, 'run-u3-c', 'rb@1', 'running')",
            "INSERT INTO gate_findings
               (tenant_id, version_id, seq, rule_id, severity, message, recorded_at) VALUES
               ($1, 'ver-u3', 1, 'gate.u3', 'block', 'm', now()),
               ($1, 'ver-u3', 2, 'gate.u3', 'block', 'm', now() - interval '2 days')",
            "INSERT INTO index_build_jobs
               (tenant_id, job_id, kind, scope_kind, scope_id, state, requested_by, updated_at)
             VALUES
               ($1, 'job-u3-a', 'backfill', 'collection', 'col-a', 'failed', 't', now()),
               ($1, 'job-u3-b', 'backfill', 'collection', 'col-b', 'failed', 't',
                now() - interval '3 days'),
               ($1, 'job-u3-c', 'backfill', 'collection', 'col-c', 'pending', 't', now())",
            "INSERT INTO index_build_attempts
               (tenant_id, attempt_id, index_version_id, artifact_plan_sha256, mode, state,
                owner_node_id, lease_expires_at) VALUES
               ($1, 'att-u3-a', 'iv-a', 'p', 'mirror', 'running', 'n',
                now() - interval '1 minute'),
               ($1, 'att-u3-b', 'iv-b', 'p', 'mirror', 'running', 'n',
                now() + interval '1 hour')",
            "INSERT INTO command_receipts
               (tenant_id, key, operation, request_hash, state, response_body, completed_at)
             VALUES
               ($1, 'k1', 'op', 'h', 'unresolved', NULL, NULL),
               ($1, 'k2', 'op', 'h', 'completed', '{}', now())",
        ] {
            sqlx::query(sql)
                .bind(&tenant)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }

        let body = body_string(get(&state, "/admin", Some("m"), false).await).await;
        let command_doc = format!("{DOCS_BASE}ops/command-recovery.md");
        for (n, href, what) in [
            (2, "/admin/runbooks", "runs awaiting gate approval"),
            (
                1,
                "/admin/findings?severity=block",
                "blocking gate findings in the last 24 hours",
            ),
            (
                1,
                "/admin/build-jobs",
                "index build jobs failed in the last 24 hours",
            ),
            (
                1,
                "/admin/storage",
                "index build attempts still marked running after their lease expired",
            ),
            (
                1,
                command_doc.as_str(),
                "guarded commands with an unresolved outcome (in progress, or lost and to be inspected)",
            ),
        ] {
            assert!(
                body.contains(&format!("{n}</span> {}", link(href, what))),
                "{what}: {body}"
            );
        }
        assert!(!body.contains("unavailable</span>"), "{body}");

        // Another tenant sees none of it, and reads clear.
        let body = body_string(get(&state, "/admin", Some("mq"), false).await).await;
        assert!(
            body.contains(r#"<span class="badge good">clear</span>"#),
            "{body}"
        );
        assert!(body.contains("checks read, each zero"), "{body}");
    }

    // -----------------------------------------------------------------------
    // U6: separate facts stay separate
    // -----------------------------------------------------------------------

    /// Against PostgreSQL: the collections list shows status, active index
    /// version, documents, last source bound and inference as separate columns
    /// (F5: six in all), the recent bulk uploads count stored and skipped
    /// files apart (F15), and a collection's page shows serving engine,
    /// residency on this replica and build jobs, read from the tables.
    #[tokio::test]
    async fn collection_facts_render_separately_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U6 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u6-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();
        let col = format!("col-u6-{}", uuid::Uuid::new_v4().simple());
        let bare = format!("{col}-bare");
        let version = format!("iv-u6-{}", uuid::Uuid::new_v4().simple());
        let seeds: [(&str, Vec<&str>); 7] = [
            (
                "INSERT INTO collections (tenant_id, id, name, shape_ref) VALUES
                   ($1, $2, 'served', 's@1'), ($1, $3, 'bare', 's@1')",
                vec![&tenant, &col, &bare],
            ),
            (
                "INSERT INTO index_versions
                   (tenant_id, id, shape_ref, manifest, active, collection_id)
                 VALUES ($1, $2, 's@1', '{}'::jsonb, true, $3)",
                vec![&tenant, &version, &col],
            ),
            (
                "INSERT INTO retrieval_rollout
                   (tenant_id, scope_kind, scope_id, serving, changed_by)
                 VALUES ($1, 'collection', $2, 'datastore', 'test')",
                vec![&tenant, &col],
            ),
            (
                "INSERT INTO index_build_jobs
                   (tenant_id, job_id, kind, scope_kind, scope_id, state, requested_by)
                 VALUES ($1, 'job-u6-a', 'backfill', 'collection', $2, 'pending', 't'),
                        ($1, 'job-u6-b', 'backfill', 'collection', $3, 'succeeded', 't')",
                vec![&tenant, &col, &bare],
            ),
            (
                "INSERT INTO collection_sources (tenant_id, collection_id, source_id, bound_at)
                 VALUES ($1, $2, 'src-a', '2026-12-07 15:37:19.5+00'),
                        ($1, $2, 'src-b', '2026-12-06 09:00:00+00')",
                vec![&tenant, &col],
            ),
            (
                "INSERT INTO collection_inference_bindings
                   (tenant_id, collection_id, revision, state, provider_config,
                    timeout_ms, updated_by)
                 VALUES ($1, $2, 1, 'enrolled', 'p', 1000, 't')",
                vec![&tenant, &col],
            ),
            // F15: two stored, one skipped as already held, one failed.
            (
                "WITH b AS (
                   INSERT INTO bulk_uploads (tenant_id, bulk_id, total, created_by, expires_at)
                   VALUES ($1, 'blk-u6', 4, 't', now() + interval '1 day')
                   RETURNING tenant_id, bulk_id)
                 INSERT INTO bulk_upload_files
                   (tenant_id, bulk_id, filename, sha256, bytes_len, media_type, status)
                 SELECT b.tenant_id, b.bulk_id, f.name, 'h', 1, 'text/plain', f.status
                   FROM b, (VALUES ('a', 'stored'), ('b', 'stored'),
                                   ('c', 'skipped_existing'), ('d', 'failed'))
                        AS f(name, status)",
                vec![&tenant],
            ),
        ];
        for (sql, params) in seeds {
            let mut q = sqlx::query(sql);
            for p in params {
                q = q.bind(p);
            }
            q.execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let body = body_string(get(&state, "/admin/collections", Some("m"), false).await).await;
        assert!(
            body.contains(
                "<tr><th>collection</th><th>status</th><th>active index</th><th>documents</th><th>last source bound</th><th>inference</th></tr>"
            ),
            "{body}"
        );
        for moved in [
            "<th>serving engine</th>",
            "<th>shape</th>",
            "<th>compartments</th>",
        ] {
            assert!(!body.contains(moved), "{moved}: {body}");
        }
        // The served collection: five facts, five cells, then the id
        // unbroken under the name.
        assert!(
            body.contains(&format!(
                r#"<td><span class="badge good">active</span></td><td><span class="badge good">exists</span> <code>{}</code></td><td>2</td><td>2026-12-07 15:37:19 UTC</td><td><span class="badge good">enrolled</span></td>"#,
                charts::esc(&short(&version, 16))
            )),
            "{body}"
        );
        assert!(
            body.contains(&format!(
                r#"<code style="white-space:nowrap">{}</code>"#,
                charts::esc(&col)
            )),
            "{body}"
        );
        // The bare one: active, but no version, nothing bound.
        assert!(
            body.contains(
                r#"<td><span class="badge good">active</span></td><td><span class="badge warn">none</span> searches find nothing until a cutover</td><td>0</td><td><span class="muted">no document bound yet</span></td><td><span class="muted">not bound to an inference endpoint</span></td>"#
            ),
            "{body}"
        );
        assert!(!body.contains("unavailable"), "{body}");
        // F15: declared 4, stored 2, skipped 1, failed 1, pending 0.
        assert!(
            body.contains("<th>files stored</th><th>files skipped (already held)</th>"),
            "{body}"
        );
        assert!(
            body.contains("<td>4</td><td>2</td><td>1</td><td>1</td><td>0</td>"),
            "{body}"
        );

        let body = body_string(
            get(
                &state,
                &format!("/admin/collections/{col}"),
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        assert!(body.contains("<h2>operational state</h2>"), "{body}");
        assert!(
            body.contains(r#"(instance <code>test-instance</code>)"#),
            "{body}"
        );
        assert!(body.contains("0 running · 1 queued"), "{body}");
        assert_classes_styled("/admin/collections/{id}", &body);
        assert_status_cues_have_text("/admin/collections/{id}", &body);
    }

    // -----------------------------------------------------------------------
    // S-04 (1.6.0): the inventory page defects, at page level
    // -----------------------------------------------------------------------

    /// Apply the fictional `article@1` shape the S-04 fixtures' runbooks use.
    async fn s04_article_shape(state: &AppState, tenant: &str) {
        crate::runbooks_api::op_apply_shape(
            state,
            tenant,
            "apiVersion: munarium.ioka.io/v1
kind: Shape
metadata: { name: article, version: 1 }
spec:
  fact:
    schema: { type: object }
",
            None,
            None,
        )
        .await
        .unwrap();
    }

    /// A PostgreSQL-backed console state for one fresh tenant, with a mgmt
    /// token `m`, and a mgmt token `mx` for a second tenant (`<tenant>-other`)
    /// for isolation checks; `None` when no test database is configured.
    async fn s04_pg_state(prefix: &str) -> Option<(Arc<AppState>, String)> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!(
                "console S-04 {prefix} PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset"
            );
            return None;
        };
        let tenant = format!("console-{prefix}-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![
            ("m".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            (
                "mx".into(),
                format!("{tenant}-other"),
                crate::config::StaticRole::Mgmt,
            ),
        ]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        Some((AppState::new(cfg).await.expect("state"), tenant))
    }

    /// F3, against PostgreSQL: a turn records each permitted collection it
    /// skipped and why (migration 0097). The REST transcript, its gRPC twin
    /// and the session page all show the record, and a turn written before
    /// the migration reads as "not recorded", never as "none skipped".
    #[tokio::test]
    async fn a_turn_keeps_its_skipped_collections_on_postgres() {
        let Some((state, tenant)) = s04_pg_state("f3").await else {
            return;
        };
        s04_article_shape(&state, &tenant).await;
        let retrieval = state.retrieval_for(&tenant).unwrap();
        let indexed = retrieval
            .ensure_collection("indexed", "article@1", 0, &[], None)
            .await
            .unwrap();
        let (source, _, _) = retrieval
            .put_source(
                "",
                "text/plain",
                "fixture/orchid.txt",
                None,
                b"Fictional orchid nebula notes.",
            )
            .await
            .unwrap();
        retrieval
            .bind_source(&indexed.id, &source, None)
            .await
            .unwrap();
        retrieval
            .build_collection_index(&indexed.id, 400, 1, true)
            .await
            .unwrap();
        // Permitted, but never indexed: the turn must skip it.
        retrieval
            .ensure_collection("pending", "article@1", 0, &[], None)
            .await
            .unwrap();
        crate::runbooks_api::op_apply_runbook(
            &state,
            &tenant,
            "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: { name: f3-session, version: 1 }\nspec:\n  collections: [{ name: indexed, shape: article@1 }, { name: pending, shape: article@1 }]\n  steps: [{ buildIndex: {} }]\n",
        )
        .await
        .unwrap();
        let access = munarium_access::AccessCtx::unrestricted("analyst", &tenant);
        let session = crate::sessions_api::op_create_session(&state, &access, "f3-session")
            .await
            .unwrap()
            .session_id;
        let request =
            serde_json::from_value(serde_json::json!({"query": "orchid", "complete": false}))
                .unwrap();
        let (turn, _) = crate::sessions_api::op_turn(&state, &access, &session, request, None)
            .await
            .unwrap();
        assert_eq!(turn.skipped, vec!["pending".to_string()]);
        // A turn written by a pre-1.6.0 Server: the column is NULL.
        sqlx::query(
            "INSERT INTO session_turns
               (tenant_id, session_id, ordinal, uid, query, collections_searched,
                hits, envelope)
             VALUES ($1, $2, 2, 'analyst', 'before 1.6.0', '{indexed}', '[]', '[]')",
        )
        .bind(&tenant)
        .bind(&session)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();

        // REST: the recorded turn carries the record; the old one omits it.
        let saved = crate::sessions_api::op_get_session(&state, &tenant, &session)
            .await
            .unwrap();
        assert_eq!(saved.turns.len(), 2);
        let json = serde_json::to_value(&saved).unwrap();
        assert_eq!(
            json["turns"][0]["skipped"],
            serde_json::json!([{"collection": "pending", "reason": "no_active_index"}])
        );
        assert!(json["turns"][1].get("skipped").is_none(), "{json}");
        // gRPC: the same array, and empty for not recorded.
        let pb = crate::grpc_platform::session_to_pb(saved);
        let twin: serde_json::Value = serde_json::from_str(&pb.turns[0].skipped_json).unwrap();
        assert_eq!(twin, json["turns"][0]["skipped"]);
        assert_eq!(pb.turns[1].skipped_json, "");

        // The page names the skipped collection and the reason.
        let body = body_string(
            get(
                &state,
                &format!("/admin/sessions/{session}"),
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        assert!(
            body.contains(r#"<tr><td>collections skipped</td><td>pending <span class="muted">— no active index version, so there was nothing to search (<code>no_active_index</code>)</span></td></tr>"#),
            "{body}"
        );
        assert!(
            body.contains(r#"<tr><td>collections skipped</td><td><span class="muted">not recorded: this turn predates Server 1.6.0</span></td></tr>"#),
            "{body}"
        );
        assert_classes_styled("/admin/sessions/{id}", &body);
        assert_status_cues_have_text("/admin/sessions/{id}", &body);
    }

    /// F3 tenant isolation: a turn's skipped record stays in its tenant on
    /// every read path. Another tenant cannot open the session by id (op,
    /// MCP `get_session`, console page). And when that tenant holds a session
    /// with the SAME id — the key is `(tenant_id, id)` — every read returns
    /// that tenant's own empty transcript, so the turns queries' own tenant
    /// filter is what keeps the record out, not only the session lookup.
    #[tokio::test]
    async fn a_turns_skipped_collections_stay_in_their_tenant_on_postgres() {
        let Some((state, tenant)) = s04_pg_state("f3x").await else {
            return;
        };
        let other = format!("{tenant}-other");
        let pool = state.pg_pool().unwrap();
        let session = format!("ses-{}", uuid::Uuid::new_v4().simple());
        let add_session = |t: String| {
            sqlx::query(
                "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level)
                 VALUES ($1, $2, 'analyst', 'f3x@1', 0)",
            )
            .bind(t)
            .bind(session.clone())
            .execute(pool)
        };
        add_session(tenant.clone()).await.unwrap();
        sqlx::query(
            "INSERT INTO session_turns
               (tenant_id, session_id, ordinal, uid, query, collections_searched,
                hits, envelope, skipped)
             VALUES ($1, $2, 1, 'analyst', 'q', '{indexed}', '[]', '[]',
                     '[{\"collection\": \"pending\", \"reason\": \"no_active_index\"}]')",
        )
        .bind(&tenant)
        .bind(&session)
        .execute(pool)
        .await
        .unwrap();
        let mcp_args = |id: &str| {
            let mut args = serde_json::Map::new();
            args.insert("session_id".into(), serde_json::json!(id));
            args
        };
        let owner = munarium_access::AccessCtx::unrestricted("analyst", &tenant);
        let outsider = munarium_access::AccessCtx::unrestricted("analyst", &other);

        // Positive control: the owning tenant reads the record on each path.
        let own = crate::sessions_api::op_get_session(&state, &tenant, &session)
            .await
            .unwrap();
        assert_eq!(
            own.turns[0].skipped.as_ref().unwrap()[0].collection,
            "pending"
        );
        let own_mcp = crate::mcp_tools::session_projection(&state, &owner, &mcp_args(&session))
            .await
            .unwrap();
        assert!(own_mcp.to_string().contains("no_active_index"), "{own_mcp}");
        let resp = get(
            &state,
            &format!("/admin/sessions/{session}"),
            Some("m"),
            false,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(body_string(resp).await.contains("no_active_index"));

        // Another tenant cannot open the session at all.
        assert!(matches!(
            crate::sessions_api::op_get_session(&state, &other, &session).await,
            Err(KernelError::NotFound { .. })
        ));
        assert!(
            crate::mcp_tools::session_projection(&state, &outsider, &mcp_args(&session))
                .await
                .is_err()
        );
        let resp = get(
            &state,
            &format!("/admin/sessions/{session}"),
            Some("mx"),
            false,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        assert!(!body.contains("pending"), "{body}");
        assert!(!body.contains("no_active_index"), "{body}");

        // Same session id in the other tenant: its own, empty transcript.
        add_session(other.clone()).await.unwrap();
        let theirs = crate::sessions_api::op_get_session(&state, &other, &session)
            .await
            .unwrap();
        assert!(theirs.turns.is_empty(), "{:?}", theirs.turns);
        assert!(crate::grpc_platform::session_to_pb(theirs).turns.is_empty());
        let their_mcp =
            crate::mcp_tools::session_projection(&state, &outsider, &mcp_args(&session))
                .await
                .unwrap();
        assert!(!their_mcp.to_string().contains("pending"), "{their_mcp}");
        let resp = get(
            &state,
            &format!("/admin/sessions/{session}"),
            Some("mx"),
            false,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(!body.contains("pending"), "{body}");
        assert!(!body.contains("no_active_index"), "{body}");
    }

    /// F6, F9, F12 and F13 at page level, against PostgreSQL: the audit
    /// request id wraps, the storage legends keep their emphasis inside the
    /// sentence, an empty build jobs list explains in-process builds, and a
    /// runbook's API line shows `@`.
    #[tokio::test]
    async fn inventory_page_defects_are_fixed_on_postgres() {
        let Some((state, tenant)) = s04_pg_state("s04").await else {
            return;
        };
        s04_article_shape(&state, &tenant).await;
        let pool = state.pg_pool().expect("pool").clone();
        sqlx::query(
            "INSERT INTO interactions
               (tenant_id, id, uid, request_id, plane, method, status, latency_ms)
             VALUES ($1, 'int-s04', 'u', 'req-01a2512720bb78b1b2b60090000000000', 'rest',
                     'GET /v1/collections', 200, 3)",
        )
        .bind(&tenant)
        .execute(&pool)
        .await
        .unwrap();
        crate::runbooks_api::op_apply_runbook(
            &state,
            &tenant,
            "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: { name: handbook-qa, version: 1 }\nspec:\n  collections: [{ name: handbook, shape: article@1 }]\n  steps: [{ buildIndex: {} }]\n",
        )
        .await
        .unwrap();

        // F6
        let body = body_string(get(&state, "/admin/audit", Some("m"), false).await).await;
        assert!(
            body.contains(r#"<code style="overflow-wrap:anywhere">req-01a2512720bb78b1b2b60090000000000</code>"#),
            "{body}"
        );
        // F9
        let body = body_string(get(&state, "/admin/storage", Some("m"), false).await).await;
        assert!(body.contains("<em>as of last verification</em>"), "{body}");
        assert_eq!(
            storage::split_legends(&body),
            Vec::<String>::new(),
            "{body}"
        );
        // F12
        let body = body_string(get(&state, "/admin/build-jobs", Some("m"), false).await).await;
        assert!(
            body.contains("<code>buildIndex</code> step builds in-process"),
            "{body}"
        );
        assert!(body.contains(r#"href="/admin/runbooks#runs""#), "{body}");
        let runbooks = body_string(get(&state, "/admin/runbooks", Some("m"), false).await).await;
        assert!(
            runbooks.contains(r#"<h2 id="runs">runs</h2>"#),
            "{runbooks}"
        );
        // F13
        let body =
            body_string(get(&state, "/admin/runbooks/handbook-qa@1", Some("m"), false).await).await;
        assert!(
            body.contains("<code class=\"cmd\">GET /v1/runbooks/handbook-qa@1</code>"),
            "{body}"
        );
        assert!(!body.contains("handbook-qa%401"), "{body}");
    }

    /// F8 at page level: the providers legend is one block, so its sentence
    /// does not split into columns at the inline `<code>`.
    #[tokio::test]
    async fn the_providers_legend_renders_as_one_block() {
        let state = state(static_auth()).await;
        let body = body_string(get(&state, "/admin/providers", Some("m"), false).await).await;
        assert!(
            body.contains("The reserved config name <code>default</code> resolves"),
            "{body}"
        );
        assert_eq!(
            storage::split_legends(&body),
            Vec::<String>::new(),
            "{body}"
        );
    }

    // -----------------------------------------------------------------------
    // U7: complete result and the equivalent route
    // -----------------------------------------------------------------------

    #[test]
    fn equivalent_commands_are_quoted_and_escaped() {
        assert_eq!(shell_word("run-1a2b"), "run-1a2b");
        assert_eq!(shell_word("contracts@3"), "contracts@3");
        assert_eq!(shell_word("a b"), "'a b'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word("$(rm -rf /)"), "'$(rm -rf /)'");
        assert_eq!(shell_word(""), "''");
        assert_eq!(path_segment("a/b c"), "a%2Fb%20c");

        let html = complete_result(
            "GET /v1/runs/<x>",
            Some("mmctl get run '<x>'"),
            "",
            Some(&serde_json::json!({"run_id": "<x>"})),
        );
        assert!(
            html.contains(r#"<code class="cmd">GET /v1/runs/&lt;x&gt;</code>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<code class="cmd">mmctl get run &#39;&lt;x&gt;&#39;</code>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<details class="complete"><summary>complete result</summary><pre>"#),
            "{html}"
        );
        assert!(
            html.contains("&quot;run_id&quot;: &quot;&lt;x&gt;&quot;"),
            "{html}"
        );
        assert!(!html.contains("<script"), "{html}");
        // No CLI command: the note says so instead of inventing one, and a
        // page whose full result is already shown gets no disclosure.
        let html = complete_result("GET /v1/x", None, "no mmctl command reads this", None);
        assert!(html.contains(r#"<span class="muted">no mmctl command reads this</span>"#));
        assert!(!html.contains("<details"), "{html}");
        assert_classes_styled("complete_result", &html);
    }

    /// Every route and command the console prints exists: the API paths
    /// are in the served OpenAPI contract and the mmctl commands are the
    /// CLI's own usage lines.
    #[test]
    fn printed_routes_and_commands_exist() {
        let paths = crate::openapi::doc().paths.paths;
        for p in [
            "/v1/runs/{run_id}",
            "/v1/runbooks/{name}",
            "/v1/collections/{id}",
            "/v1/sessions/{id}",
            "/v1/chronology-rules/{name}",
        ] {
            assert!(paths.contains_key(p), "{p} is not in the contract");
        }
        let cli = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../munarium-cli/src/main.rs"
        ));
        for usage in [
            "usage: mmctl get run <run-id>",
            "usage: mmctl runbook info <name[@version]>",
        ] {
            assert!(cli.contains(usage), "mmctl no longer has `{usage}`");
        }
    }

    /// Against PostgreSQL: the run, session and collection pages each end
    /// with one equivalent-route section and one complete-result
    /// disclosure holding the object the API returns.
    #[tokio::test]
    async fn detail_pages_offer_the_complete_result_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U7 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u7-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();
        for sql in [
            "INSERT INTO runbook_runs (tenant_id, id, runbook_ref, state)
             VALUES ($1, 'run-u7', 'rb@1', 'awaiting_approval')",
            "INSERT INTO runbook_steps (tenant_id, run_id, ordinal, name, state)
             VALUES ($1, 'run-u7', 0, 'cutover', 'awaiting_approval')",
            "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level)
             VALUES ($1, 'ses-u7', 'u', 'rb@1', 0)",
            "INSERT INTO collections (tenant_id, id, name, shape_ref)
             VALUES ($1, 'col-u7', 'u7', 's@1')",
        ] {
            sqlx::query(sql)
                .bind(&tenant)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        for (path, api, cli, key) in [
            (
                "/admin/runs/run-u7",
                "GET /v1/runs/run-u7",
                Some("mmctl get run run-u7"),
                "&quot;run_id&quot;: &quot;run-u7&quot;",
            ),
            (
                "/admin/sessions/ses-u7",
                "GET /v1/sessions/ses-u7",
                None,
                "&quot;session_id&quot;: &quot;ses-u7&quot;",
            ),
            (
                "/admin/collections/col-u7",
                "GET /v1/collections/col-u7",
                None,
                "&quot;id&quot;: &quot;col-u7&quot;",
            ),
        ] {
            let resp = get(&state, path, Some("m"), false).await;
            assert_eq!(resp.status(), StatusCode::OK, "{path}");
            let body = body_string(resp).await;
            assert_eq!(
                body.matches(r#"<section class="equiv""#).count(),
                1,
                "{path}"
            );
            assert_eq!(
                body.matches(r#"<details class="complete">"#).count(),
                1,
                "{path}"
            );
            assert!(
                body.contains(&format!(r#"<code class="cmd">{api}</code>"#)),
                "{path}: {body}"
            );
            match cli {
                Some(cmd) => assert!(
                    body.contains(&format!(r#"<code class="cmd">{cmd}</code>"#)),
                    "{path}: {body}"
                ),
                None => assert!(body.contains("no mmctl command reads"), "{path}"),
            }
            let disclosure = &body[body.find(r#"<details class="complete">"#).unwrap()..];
            assert!(disclosure.contains(key), "{path}: {disclosure}");
            assert!(!body.contains("<script"), "{path}");
            assert_classes_styled(path, &body);
        }
    }

    // -----------------------------------------------------------------------
    // U14: the pages as pages
    // -----------------------------------------------------------------------

    /// Every page that renders without a database, as an operator and
    /// behind a view-only proxy: one h1, a language, labelled controls,
    /// CSRF on every post form, no script or positive tabindex, and focus
    /// that moves skip link → navigation → content.
    #[tokio::test]
    async fn every_page_is_labelled_and_keyboard_operable() {
        let state = state(static_auth()).await;
        for path in memory_pages() {
            for view_only in [false, true] {
                let resp = get(&state, &path, Some("m"), view_only).await;
                let body = body_string(resp).await;
                html_checks::assert_operable(&path, &body);
                if view_only && path != "/admin/login" {
                    // A view-only proxy is offered no form that posts.
                    assert!(
                        !html_checks::tags(&body)
                            .iter()
                            .any(|t| t.name == "form" && t.attr("method") == Some("post")),
                        "{path}: post form behind view-only"
                    );
                }
            }
        }
    }

    /// The anchors the registry declares (`<a id="…">`).
    fn registry_ids() -> std::collections::BTreeSet<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs")
            .join(ERRORS_DOC);
        let text = std::fs::read_to_string(&path).expect("errors.md");
        text.match_indices("<a id=\"")
            .filter_map(|(i, _)| {
                let rest = &text[i + 7..];
                rest.find('"').map(|end| rest[..end].to_string())
            })
            .collect()
    }

    /// Every registry anchor a page links to.
    fn registry_links(body: &str) -> Vec<String> {
        let needle = format!("{DOCS_BASE}{ERRORS_DOC}#");
        body.match_indices(&needle)
            .filter_map(|(i, _)| {
                let rest = &body[i + needle.len()..];
                rest.find('"').map(|end| rest[..end].to_string())
            })
            .collect()
    }

    /// U11: every problem slug a page shows links to its row in the error
    /// registry, at an anchor the registry has. A whole-page failure (the
    /// missing shape) names `not-found`; a section that needs PostgreSQL
    /// names the slug its API read returns.
    #[tokio::test]
    async fn every_problem_slug_links_to_a_registry_anchor_that_exists() {
        let ids = registry_ids();
        assert!(ids.contains("problem-not-found"), "{ids:?}");
        let state = state(static_auth()).await;
        let mut linked = std::collections::BTreeSet::new();
        for path in memory_pages() {
            for view_only in [false, true] {
                let body = body_string(get(&state, &path, Some("m"), view_only).await).await;
                for anchor in registry_links(&body) {
                    assert!(
                        ids.contains(&anchor),
                        "{path}: #{anchor} is not in errors.md"
                    );
                    linked.insert(anchor);
                }
            }
        }
        let body = body_string(get(&state, "/admin/shapes/nope@9", Some("m"), false).await).await;
        assert!(
            body.contains(&format!(
                r#"· problem <a href="{DOCS_BASE}api/errors.md#problem-not-found"{DOC_LINK_ATTRS} aria-label="not-found in the error registry"><code>not-found</code></a></div>"#
            )),
            "{body}"
        );
        // The memory store's section notes name the API's slug too.
        assert!(linked.contains("problem-invalid-input"), "{linked:?}");
        // A slug the registry lacks would fail the check above.
        assert!(!ids.contains("problem-no-such-slug"));
    }

    /// U11 (empty-deployment landing): on the memory store the
    /// control-plane counts cannot be read, so the overview shows the tiles
    /// with the failed read named, never the empty landing (U5).
    #[tokio::test]
    async fn a_failed_overview_read_never_shows_the_empty_landing() {
        let state = state(static_auth()).await;
        let body = body_string(get(&state, "/admin", Some("m"), false).await).await;
        assert!(!body.contains("Nothing is deployed"), "{body}");
        for t in FIRST_TASKS {
            assert!(!body.contains(t.title), "{body}");
        }
        assert!(body.contains(r#"<div class="tiles">"#), "{body}");
        assert!(body.contains("#problem-invalid-input"), "{body}");
    }

    /// Navigation by role: every console page, list or detail, is served to
    /// the mgmt role only. No credential, a non-mgmt role and an unknown
    /// token all land on the login page; nothing is rendered for them.
    #[tokio::test]
    async fn every_page_refuses_roles_other_than_mgmt() {
        let state = state(static_auth()).await;
        let mut paths: Vec<String> = memory_pages()
            .into_iter()
            .filter(|p| p != "/admin/login")
            .collect();
        paths.extend(
            [
                "/admin/runs/run-x",
                "/admin/sessions/ses-x",
                "/admin/collections/col-x",
                "/admin/runbooks/rb",
                "/admin/chronology-rules/r",
            ]
            .map(String::from),
        );
        for path in &paths {
            for who in [None, Some("w"), Some("w2"), Some("nope")] {
                let resp = get(&state, path, who, false).await;
                assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{path} as {who:?}");
                assert_eq!(resp.headers()["location"], "/admin/login", "{path}");
            }
            let resp = get(&state, path, Some("m"), false).await;
            assert_ne!(resp.status(), StatusCode::SEE_OTHER, "{path} as mgmt");
        }
    }

    /// Against PostgreSQL, the pages that carry the console's actions: the
    /// token list, the revocation review with its typed confirmation, the
    /// issue page and a run awaiting approval. Each passes the same checks,
    /// and the confirmation form is fully labelled, CSRF-bound and leaves a
    /// way back that changes nothing.
    #[tokio::test]
    async fn action_pages_are_labelled_and_keyboard_operable_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U14 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u14-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();
        let jti = issue(&state, &tenant, "alice").await;
        for sql in [
            "INSERT INTO runbook_runs (tenant_id, id, runbook_ref, state)
             VALUES ($1, 'run-u14', 'rb@1', 'awaiting_approval')",
            "INSERT INTO runbook_steps (tenant_id, run_id, ordinal, name, state)
             VALUES ($1, 'run-u14', 0, 'cutover', 'awaiting_approval')",
            "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level)
             VALUES ($1, 'ses-u14', 'u', 'rb@1', 0)",
            "INSERT INTO collections (tenant_id, id, name, shape_ref)
             VALUES ($1, 'col-u14', 'u14', 's@1')",
        ] {
            sqlx::query(sql)
                .bind(&tenant)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let review = format!("/admin/tokens/{jti}/revoke");
        for path in [
            "/admin",
            "/admin/tokens",
            "/admin/tokens/issue",
            review.as_str(),
            "/admin/runs/run-u14",
            "/admin/runs/run-u14/steps/0/approve",
            "/admin/sessions",
            "/admin/sessions/ses-u14",
            "/admin/collections",
            "/admin/collections/col-u14",
            "/admin/findings",
            "/admin/storage",
        ] {
            for view_only in [false, true] {
                let body = body_string(get(&state, path, Some("m"), view_only).await).await;
                html_checks::assert_operable(path, &body);
                assert_classes_styled(path, &body);
                assert_status_cues_have_text(path, &body);
            }
        }

        // The list's revoke control names its target for assistive tech.
        let body = body_string(get(&state, "/admin/tokens", Some("m"), false).await).await;
        assert!(
            body.contains(&format!(r#"aria-label="review revoking token {jti}""#)),
            "{body}"
        );
        // The confirmation: inside one post form, the CSRF token, the plan,
        // a labelled required field for the typed jti and a named danger
        // button; after it, a link back that changes nothing.
        let body = body_string(get(&state, &review, Some("m"), false).await).await;
        assert_confirmation_form(
            &body,
            &[],
            r#"<a href="/admin/tokens">← back to tokens (nothing changes)</a>"#,
        );
        // The run page links each awaiting step to its review (U4), and the
        // review's confirmation names its credential field and the typed id.
        let body = body_string(get(&state, "/admin/runs/run-u14", Some("m"), false).await).await;
        assert!(
            body.contains(r#"aria-label="review approving step 0 of run run-u14""#),
            "{body}"
        );
        let body = body_string(
            get(
                &state,
                "/admin/runs/run-u14/steps/0/approve",
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        assert!(
            body.contains(r#"<label>rw token <input type="password" name="rw_token""#),
            "{body}"
        );
        assert!(body.contains(r#"name="confirm" autocomplete="off" spellcheck="false" required"#));
        assert!(plan_in(&body).is_some(), "{body}");
        assert!(
            body.contains(
                r#"<a href="/admin/runs/run-u14">← back to the run (nothing changes)</a>"#
            ),
            "{body}"
        );
        // The approval's confirmation is the same structure as revocation's,
        // with the per-submission rw credential inside the same form.
        assert_confirmation_form(
            &body,
            &[("rw_token", "password")],
            r#"<a href="/admin/runs/run-u14">← back to the run (nothing changes)</a>"#,
        );
        // Behind the view-only proxy the review is shown and no
        // confirmation is offered.
        let body = body_string(
            get(
                &state,
                "/admin/runs/run-u14/steps/0/approve",
                Some("m"),
                true,
            )
            .await,
        )
        .await;
        assert!(plan_in(&body).is_none(), "{body}");
        assert!(!body.contains(r#"name="rw_token""#), "{body}");
        assert!(body.contains("view-only passthrough"), "{body}");
    }

    /// U11 (empty-deployment landing), on PostgreSQL: a tenant with nothing
    /// deployed gets the three first tasks, each linked to its guide, and no
    /// tiles reading zero; a token alone does not end it, and the first
    /// collection (in any status) brings the tiles back.
    #[tokio::test]
    async fn an_empty_deployment_gets_the_first_tasks_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!(
                "console U11 landing PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset"
            );
            return;
        };
        let tenant = format!("console-empty-{}", uuid::Uuid::new_v4().simple());
        let mut cfg = test_config(AuthMode::Static(vec![(
            "m".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();
        issue(&state, &tenant, "alice").await;

        for view_only in [false, true] {
            let body = body_string(get(&state, "/admin", Some("m"), view_only).await).await;
            assert!(body.contains("Nothing is deployed"), "{body}");
            for t in FIRST_TASKS {
                assert!(
                    body.contains(&format!(
                        r#"<a href="{DOCS_BASE}{}"{DOC_LINK_ATTRS}>{}</a>"#,
                        t.doc, t.title
                    )),
                    "{}: {body}",
                    t.title
                );
            }
            assert!(body.contains("tokens active: 1"), "{body}");
            assert!(!body.contains("runs awaiting approval"), "{body}");
            assert!(!body.contains("block findings"), "{body}");
            html_checks::assert_operable("/admin", &body);
            assert_classes_styled("/admin", &body);
        }

        // A retired collection still makes the deployment non-empty: the
        // tiles return, reading what is there.
        sqlx::query(
            "INSERT INTO collections (tenant_id, id, name, shape_ref, status)
             VALUES ($1, 'col-empty', 'retired-one', 's@1', 'retired')",
        )
        .bind(&tenant)
        .execute(&pool)
        .await
        .expect("collection");
        let body = body_string(get(&state, "/admin", Some("m"), false).await).await;
        assert!(!body.contains("Nothing is deployed"), "{body}");
        assert!(body.contains("runs awaiting approval"), "{body}");
        for t in FIRST_TASKS {
            assert!(!body.contains(t.title), "{body}");
        }
    }

    /// One typed confirmation (U4), checked as a form (U14): inside one post
    /// form with class `action confirm`, the CSRF token and plan as hidden
    /// fields, the `extra` (name, type) fields, a labelled required text
    /// field for the typed identifier and a named danger button; after the
    /// form, `back`, a link that changes nothing.
    fn assert_confirmation_form(body: &str, extra: &[(&str, &str)], back: &str) {
        let tags = html_checks::tags(body);
        let form = tags
            .iter()
            .position(|t| {
                t.name == "form" && !t.closing && t.attr("class") == Some("action confirm")
            })
            .expect("confirmation form");
        let end = tags[form..]
            .iter()
            .position(|t| t.name == "form" && t.closing)
            .unwrap()
            + form;
        let inside = &tags[form..end];
        assert_eq!(tags[form].attr("method"), Some("post"));
        let input = |name: &str| {
            inside
                .iter()
                .find(|t| t.name == "input" && t.attr("name") == Some(name))
        };
        assert_eq!(input("_csrf").and_then(|t| t.attr("type")), Some("hidden"));
        assert_eq!(input("plan").and_then(|t| t.attr("type")), Some("hidden"));
        for (name, kind) in extra {
            assert_eq!(
                input(name).and_then(|t| t.attr("type")),
                Some(*kind),
                "{name} inside the confirmation form"
            );
        }
        let typed = input("confirm").expect("typed field");
        assert!(typed.has("required") && typed.attr("type") == Some("text"));
        assert!(inside.iter().any(|t| t.name == "label" && !t.closing));
        assert!(inside
            .iter()
            .any(|t| t.name == "button" && t.attr("class") == Some("danger")));
        let after = &body[tags[end].at..];
        assert!(after.contains(back), "{after}");
    }

    // -----------------------------------------------------------------------
    // U13: one visual vocabulary
    // -----------------------------------------------------------------------

    /// The pages a structural check renders without a database: every
    /// navigation page, the token issue page, a revocation review, the
    /// whole-table totals, a missing shape (the error panel) and the login form.
    fn memory_pages() -> Vec<String> {
        let mut pages: Vec<String> = NAV
            .iter()
            .flat_map(|g| g.pages.iter().map(|p| p.href.to_string()))
            .collect();
        pages.extend(
            [
                "/admin/tokens/issue",
                "/admin/tokens/tok-x/revoke",
                "/admin/runs/run-x/steps/0/approve",
                mcp::WHOLE_TABLE_READS_PATH,
                "/admin/shapes/nope@9",
                "/admin/login",
            ]
            .map(String::from),
        );
        pages
    }

    /// The text that follows `tag`'s matching `</span>`, up to the next tag.
    fn text_after_span(body: &str, tag: &html_checks::Tag) -> String {
        let close = body[tag.at..].find("</span>").expect("closed span") + tag.at + 7;
        let end = body[close..].find('<').map_or(body.len(), |e| close + e);
        body[close..end].trim().to_string()
    }

    /// The text inside a span, up to its first child tag or its end.
    fn text_inside_span(body: &str, tag: &html_checks::Tag) -> String {
        let open = body[tag.at..].find('>').expect("tag end") + tag.at + 1;
        let end = body[open..].find('<').map_or(body.len(), |e| open + e);
        body[open..end].trim().to_string()
    }

    /// Every status color on a page comes with a text label: a swatch is
    /// followed by its label, and a badge carries its text.
    pub(super) fn assert_status_cues_have_text(path: &str, body: &str) {
        for t in html_checks::tags(body) {
            let Some(class) = t.attr("class") else {
                continue;
            };
            let classes: Vec<&str> = class.split_whitespace().collect();
            if t.closing || t.name != "span" {
                continue;
            }
            if classes.contains(&"swatch") {
                assert!(
                    !text_after_span(body, &t).is_empty(),
                    "{path}: a swatch without a label at byte {}",
                    t.at
                );
            }
            if classes.contains(&"badge") {
                assert!(
                    !text_inside_span(body, &t).is_empty(),
                    "{path}: an empty badge at byte {}",
                    t.at
                );
            }
        }
    }

    pub(super) fn assert_classes_styled(path: &str, body: &str) {
        for class in html_checks::classes(body) {
            assert!(
                html_checks::styled(charts::STYLE, &class),
                "{path}: class {class:?} has no rule in charts::STYLE"
            );
        }
    }

    #[tokio::test]
    async fn every_class_is_styled_and_every_status_color_has_text() {
        let state = state(static_auth()).await;
        for path in memory_pages() {
            let body = body_string(get(&state, &path, Some("m"), false).await).await;
            assert_classes_styled(&path, &body);
            assert_status_cues_have_text(&path, &body);
        }
        // The cue helpers themselves, over every reserved state.
        for (html, label) in [
            (state_badge("done"), "done"),
            (state_badge("failed"), "failed"),
            (state_badge("awaiting_approval"), "awaiting_approval"),
            (state_badge("running"), "running"),
            (severity_badge("block"), "block"),
            (severity_badge("warn"), "warn"),
            (severity_badge("info"), "info"),
            (pill("open", Tone::Neutral), "open"),
            (pill("verified", Tone::Good), "verified"),
            (pill("stale", Tone::Warn), "stale"),
            (pill("failed", Tone::Bad), "failed"),
        ] {
            assert!(html.contains(label), "{html}");
            assert_classes_styled(label, &html);
            assert_status_cues_have_text(label, &html);
        }
        // Hostile labels stay escaped inside a pill.
        assert_eq!(
            pill("<b>", Tone::Bad),
            r#"<span class="badge bad">&lt;b&gt;</span>"#
        );
    }

    /// The status tokens have text-safe variants in both color schemes, and
    /// identifiers share one monospace token.
    #[test]
    fn the_stylesheet_defines_text_tones_and_a_monospace_token() {
        let css = charts::STYLE;
        for token in ["--good-ink:", "--warning-ink:", "--critical-ink:"] {
            assert_eq!(css.matches(token).count(), 2, "{token} in light and dark");
        }
        assert!(css.contains("--mono:"));
        assert!(css.contains("code, .id { font-family: var(--mono)"));
        // No inline width styles remain on the issue form.
        let admin_form = super::inventory::issue_form_for_test();
        assert!(!admin_form.contains("style="), "{admin_form}");
    }

    #[tokio::test]
    async fn health_links_to_settings_and_settings_hides_secrets() {
        let state = state(static_auth()).await;
        let health = body_string(get(&state, "/admin/health", Some("m"), false).await).await;
        assert!(health.contains(r#"href="/admin/settings">Effective configuration and settings"#));
        assert!(!health.contains("MUNARIUM_TOKEN_SECRET"));
        let body = body_string(get(&state, "/admin/settings", Some("m"), false).await).await;
        assert!(body.contains("Static tokens for this tenant by role"));
        assert!(body.contains("test-instance"), "{body}");
        assert!(body.contains(
            "MUNARIUM_TOKEN_SECRET</code></td><td data-label=\"Effective value\">present"
        ));
        assert!(!body.contains("test-secret-for-the-admin-tests"), "{body}");
        // Static tokens never render either.
        assert!(!body.contains(">w2<"), "{body}");
        let repository = DOCS_BASE.strip_suffix("server/docs/").unwrap();
        assert!(body.contains(&format!(
            r#"href="{repository}clients/compatibility.json"{DOC_LINK_ATTRS}"#
        )));
        let inference = body_string(
            get(
                &state,
                "/admin/settings?product=inference",
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        assert!(inference.contains(&format!(
            r#"href="{DOCS_BASE}guides/inference-endpoints.md"{DOC_LINK_ATTRS}>Inference endpoint guide</a>"#
        )));
    }

    // -----------------------------------------------------------------------
    // U10 / LOGIN1: revocable console sessions
    // -----------------------------------------------------------------------

    use crate::console_sessions::{ConsoleSessionSettings, SESSION_COOKIE};

    use crate::console_oidc::tests::Issuer;

    pub(super) const PROXY_TEST_MAPPING: &str = r#"
version: 1
operators:
  - match: {subject: alice}
    tenant: s06-a
    server: mgmt
  - match: {subject: second}
    tenant: s06-a
    server: mgmt
  - match: {subject: observer}
    tenant: s06-a
    server: view
  - match: {oid: other-oid}
    tenant: s06-b
    server: mgmt
    note: Other tenant private rule
"#;

    pub(super) async fn proxy_test_state(
        issuer: &Issuer,
        config: Config,
        mapping: &std::path::Path,
        break_glass: bool,
    ) -> Arc<AppState> {
        let settings = ConsoleSessionSettings::enabled();
        let vars = [
            ("MUNARIUM_CONSOLE_AUTH", "proxy"),
            ("MUNARIUM_CONSOLE_OIDC_ISSUER", issuer.url.as_str()),
            ("MUNARIUM_CONSOLE_OIDC_AUDIENCE", "console-test"),
            (
                "MUNARIUM_CONSOLE_IDENTITY_MAP_FILE",
                mapping.to_str().unwrap(),
            ),
            (
                "MUNARIUM_CONSOLE_TOKEN_SIGN_IN",
                if break_glass { "enabled" } else { "disabled" },
            ),
        ];
        let proxy = crate::config::console_proxy_from_lookup(
            |name| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            },
            &settings,
            &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
        )
        .unwrap()
        .unwrap();
        AppState::new_with_console_proxy(config, settings, proxy)
            .await
            .unwrap()
    }

    pub(super) async fn proxy_request(
        state: &Arc<AppState>,
        path: &str,
        token: Option<&str>,
        handle: Option<&str>,
        form: Option<&str>,
    ) -> Response {
        use axum::{body::Body, http::Request};
        let mut request = Request::builder().uri(path);
        if let Some(handle) = handle {
            request = request.header("cookie", format!("{SESSION_COOKIE}={handle}"));
        }
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if form.is_some() {
            request = request
                .method("POST")
                .header("content-type", "application/x-www-form-urlencoded");
        }
        send(
            state,
            request
                .body(Body::from(form.unwrap_or_default().to_owned()))
                .unwrap(),
        )
        .await
    }

    fn nonce_from_link(body: &str) -> String {
        let encoded = body
            .split_once("&amp;nonce=")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let url =
            reqwest::Url::parse(&format!("https://console.example/?nonce={encoded}")).unwrap();
        url.query_pairs().next().unwrap().1.into_owned()
    }

    pub(super) async fn proxy_memory_sign_in(
        state: &Arc<AppState>,
        issuer: &Issuer,
        path: &str,
        mut claims: serde_json::Value,
    ) -> Response {
        let token = issuer.sign(&claims, "issuer-key");
        let challenge = proxy_request(state, path, Some(&token), None, None).await;
        if challenge.status() == StatusCode::OK {
            return challenge;
        }
        assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
        let body = body_string(challenge).await;
        assert!(body.contains("<h2>Continue sign-in</h2>"));
        claims["nonce"] = serde_json::json!(nonce_from_link(&body));
        let token = issuer.sign(&claims, "issuer-key");
        let response = proxy_request(state, path, Some(&token), None, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        response
    }

    fn selector_grants(tenant: &str) -> String {
        r#"
version: 1
roles:
  - {name: auditor, permissions: [audit.read]}
  - {name: desk, permissions: [tokens.read]}
  - {name: observer, permissions: [traffic.read]}
  - {name: support, permissions: [sessions.read]}
  - {name: platform, permissions: [platform.read]}
operators:
  - {match: {subject: observer}, tenant: example, server: observer}
  - {match: {group: audit}, tenant: example, server: auditor}
  - {match: {role: desk}, tenant: example, server: desk}
  - {match: {oid: staff-1}, tenant: example, server: support}
  - {match: {group: absent}, tenant: example, server: platform}
"#
        .replace("tenant: example", &format!("tenant: {tenant}"))
    }

    #[tokio::test]
    async fn custom_roles_apply_all_selectors_and_check_multi_action_routes() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        let rules = selector_grants("a");
        std::fs::write(&path, &rules).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, false).await;
        let mut claims = issuer.claims("observer");
        claims["oid"] = serde_json::json!("staff-1");
        claims["roles"] = serde_json::json!(["desk"]);
        claims["groups"] = serde_json::json!(["audit"]);
        let token = issuer.sign(&claims, "issuer-key");
        let resp = proxy_memory_sign_in(&state, &issuer, "/admin/audit", claims).await;
        let handle = cookie_set(&resp, SESSION_COOKIE).unwrap();
        for url in ["/admin/tokens", "/admin/traffic", "/admin/sessions"] {
            assert_eq!(
                proxy_request(&state, url, Some(&token), Some(&handle), None)
                    .await
                    .status(),
                StatusCode::OK,
                "{url}"
            );
        }
        std::fs::write(&path,rules.replace("[audit.read]", "[matrix.read, matrix.source.sync, retrieval.read, inference.enroll, review.change]")).unwrap();
        for url in [
            "/admin/reviews/flag-1",
            "/admin/collections/example/actions/rollback",
            "/admin/matrix/actions/promote/sample",
        ] {
            assert_eq!(
                proxy_request(
                    &state,
                    url,
                    Some(&token),
                    Some(&handle),
                    Some("_csrf=stale")
                )
                .await
                .status(),
                StatusCode::FORBIDDEN,
                "{url}"
            );
        }
        assert!(audit_rows(&state, "a", "review.change").await.is_empty());
        assert_eq!(
            audit_rows(&state, "a", "inference.rollback").await[0]
                .refusal_code
                .as_deref(),
            Some("permission_required")
        );
        assert!(audit_rows(&state, "a", "matrix.mapping.promote")
            .await
            .is_empty());
        std::fs::write(
            &path,
            rules
                .replace("group: audit", "group: absent")
                .replace("role: desk", "role: absent")
                .replace("oid: staff-1", "oid: absent")
                .replace("[traffic.read]", "[]"),
        )
        .unwrap();
        assert_eq!(
            proxy_request(&state, "/admin/traffic", Some(&token), Some(&handle), None)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn custom_roles_follow_current_mapping_and_forwarded_groups() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        let rules = r#"
version: 1
roles:
  - name: auditor
    permissions: [audit.read]
  - name: issuer
    permissions: [tokens.read, token.issue]
operators:
  - match: {subject: alice}
    tenant: a
    server: auditor
  - match: {group: issuers}
    tenant: a
    server: issuer
"#;
        std::fs::write(&path, rules).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, false).await;
        let mut claims = issuer.claims("alice");
        let reader = issuer.sign(&claims, "issuer-key");
        claims["groups"] = serde_json::json!(["issuers"]);
        let writer = issuer.sign(&claims, "issuer-key");
        let response = proxy_memory_sign_in(&state, &issuer, "/admin/audit", claims).await;
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        let page = body_string(response).await;
        let home = proxy_request(&state, "/admin", Some(&reader), Some(&handle), None).await;
        assert_eq!(home.status(), StatusCode::SEE_OTHER);
        assert_eq!(home.headers()["location"], "/admin/audit");
        assert!(page.contains("href=\"/admin/tokens\""));
        assert!(!page.contains("href=\"/admin/operators\""));
        for (token, url, expected) in [
            (&writer, "/admin/tokens", StatusCode::OK),
            (&writer, "/admin/settings", StatusCode::FORBIDDEN),
            (&reader, "/admin/tokens", StatusCode::FORBIDDEN),
            (&reader, "/admin/audit", StatusCode::OK),
        ] {
            let response = proxy_request(&state, url, Some(token), Some(&handle), None).await;
            assert_eq!(response.status(), expected, "{url}");
        }
        for (path, status) in [
            ("/admin/audit", StatusCode::OK),
            ("/admin/settings", StatusCode::FORBIDDEN),
        ] {
            let head = axum::http::Request::head(path)
                .header("cookie", format!("{SESSION_COOKIE}={handle}"))
                .header("authorization", format!("Bearer {writer}"))
                .body(axum::body::Body::empty())
                .unwrap();
            assert_eq!(send(&state, head).await.status(), status);
        }
        let request = |form| {
            proxy_request(
                &state,
                "/admin/tokens/issue",
                Some(&writer),
                Some(&handle),
                Some(form),
            )
        };
        let review = body_string(
            proxy_request(&state, TOKEN_REVIEW, Some(&writer), Some(&handle), None).await,
        )
        .await;
        let confirmation = token_confirmation(&review, &csrf_in(&review).unwrap());
        let _ = request("_csrf=stale").await;
        assert_eq!(
            audit_rows(&state, "a", "token.issue").await[0]
                .refusal_code
                .as_deref(),
            Some("csrf")
        );
        std::fs::write(
            &path,
            rules.replace("tokens.read, token.issue", "token.issue"),
        )
        .unwrap();
        assert_eq!(request(&confirmation).await.status(), StatusCode::FORBIDDEN);
        std::fs::write(
            &path,
            rules.replace("tokens.read, token.issue", "tokens.read"),
        )
        .unwrap();
        assert_eq!(request(&confirmation).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            proxy_request(&state, "/admin/tokens", Some(&writer), Some(&handle), None)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(audit_rows(&state, "a", "token.issue").await.len(), 1);
        std::fs::write(&path, rules).unwrap();
        let body = body_string(request(&confirmation).await).await;
        assert!(body.contains("token minted"));
    }

    #[tokio::test]
    async fn custom_roles_follow_built_in_changes_on_the_same_handle() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, false).await;
        let claims = issuer.claims("alice");
        let token = issuer.sign(&claims, "issuer-key");
        let response = proxy_memory_sign_in(&state, &issuer, "/admin/operators", claims).await;
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        std::fs::write(
            &path,
            PROXY_TEST_MAPPING.replace("server: mgmt", "server: view"),
        )
        .unwrap();
        let page = proxy_request(
            &state,
            "/admin/operators",
            Some(&token),
            Some(&handle),
            None,
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        assert!(body_string(page).await.contains("view-only"));
        assert_eq!(
            crate::console_sessions::list(&state, "s06-a")
                .await
                .unwrap()[0]
                .role,
            "view"
        );
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let page = proxy_request(
            &state,
            "/admin/operators",
            Some(&token),
            Some(&handle),
            None,
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        assert!(body_string(page).await.contains("role mgmt"));
        let sessions = crate::console_sessions::list(&state, "s06-a")
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].role, "mgmt");
    }

    #[tokio::test]
    async fn custom_roles_check_the_action_without_the_page() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, "version: 1\nroles:\n  - {name: reviewer, permissions: [reviews.read, review.change]}\noperators:\n  - {match: {subject: alice}, tenant: t, server: reviewer}\n").unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, false).await;
        let claims = serde_json::from_value(issuer.claims("alice")).unwrap();
        let (_, operator) = state
            .console
            .proxy
            .as_ref()
            .unwrap()
            .mapping
            .resolve(&claims, None)
            .await
            .unwrap();
        let admin = ctx_with(Some(operator));
        let mut ran = false;
        let result =
            console_audit::record_action(&state, &admin, ServerAction::TokenIssue, async {
                ran = true;
                Completion::Ok.respond(StatusCode::OK.into_response())
            })
            .await;
        assert_eq!(result.status(), StatusCode::FORBIDDEN);
        assert!(!ran);
        assert_eq!(
            audit_rows(&state, "t", "token.issue").await[0].outcome,
            "refused"
        );
    }

    #[test]
    fn only_reviewers_learn_of_withdrawn_answers() {
        let person = |role| {
            ctx_with(Some(Operator {
                issuer: "issuer".into(),
                subject: "subject".into(),
                display: "Operator".into(),
                role,
                sign_in: SignInKind::Proxy,
            }))
        };
        let custom = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            person(ConsoleRole::named(&names).unwrap())
        };
        let mut view_only = ctx_with(None);
        view_only.view_only = true;
        let mut disabled = ctx_with(None);
        disabled.tenant.disabled_mode = true;
        for (admin, expected) in [
            (ctx_with(None), true),
            (person(ConsoleRole::Mgmt), true),
            (custom(&["reviews.read", "review.change"]), true),
            (person(ConsoleRole::View), false),
            (custom(&["reviews.read"]), false),
            (custom(&["review.change"]), false),
            (custom(&["retrieval.read"]), false),
            (view_only, false),
            (disabled, false),
        ] {
            let role = admin.operator.as_ref().map(|o| o.role);
            assert_eq!(attention::may_review(&admin), expected, "{role:?}");
        }
    }

    #[tokio::test]
    async fn proxy_console_reverifies_sessions_and_refuses_cross_tenant_access() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, true).await;
        let alice_claims = issuer.claims("alice");
        let alice = issuer.sign(&alice_claims, "issuer-key");
        let response =
            proxy_memory_sign_in(&state, &issuer, "/admin/operators", alice_claims.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        let body = body_string(response).await;
        assert!(body.contains("Your identity in Server"));
        let modified = path.metadata().unwrap().modified().unwrap();
        assert!(body.contains(&format!(
            "File last modified {}",
            states::timestamp(&modified.into())
        )));
        assert!(body.contains(&format!("{DOCS_BASE}guides/console-proxy-sign-on.md")));
        assert!(body.contains("<h2>Your identity in Matrix</h2>"));
        assert!(body.contains(r#"data-state="not-configured""#));
        assert!(body.contains("Test operator"));
        assert!(!body.contains("Other tenant private rule"));
        assert!(!body.contains(&alice));
        let response =
            proxy_request(&state, "/admin/settings", Some(&alice), Some(&handle), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let settings = body_string(response).await;
        assert!(settings.contains(&format!(
            r#"MUNARIUM_CONSOLE_OIDC_JWKS_URL</code></td><td data-label="Effective value">{}/keys</td>"#,
            issuer.url,
        )));
        assert!(!settings.contains(&alice));
        let row = crate::console_sessions::list(&state, "s06-a")
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(row.auth_kind, "proxy");
        assert_eq!(row.subject.as_deref(), Some("alice"));
        assert_eq!(row.issuer.as_deref(), Some(issuer.url.as_str()));
        assert_eq!(row.display_name.as_deref(), Some("Test operator"));
        assert!(
            crate::console_sessions::get(&state, "s06-b", &row.session_id)
                .await
                .is_err()
        );
        assert_eq!(
            proxy_request(&state, "/admin/operators", None, Some(&handle), None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let second = issuer.sign(&issuer.claims("second"), "issuer-key");
        let mut other_claims = issuer.claims("external");
        other_claims["oid"] = serde_json::json!("other-oid");
        let other = issuer.sign(&other_claims, "issuer-key");
        for token in [&second, &other] {
            let rejected =
                proxy_request(&state, "/admin/operators", Some(token), Some(&handle), None).await;
            assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(cookie_set(&rejected, SESSION_COOKIE).as_deref(), Some(""));
        }
        let mut refreshed_claims = alice_claims.clone();
        refreshed_claims["name"] = serde_json::json!("Refreshed operator");
        let fresh = issuer.sign(&refreshed_claims, "issuer-key");
        let response = proxy_request(
            &state,
            "/admin/operators",
            Some(&fresh),
            Some(&handle),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(cookie_set(&response, SESSION_COOKIE).is_none());
        assert!(body_string(response).await.contains("Refreshed operator"));

        let response = proxy_request(
            &state,
            "/admin/logout",
            Some(&fresh),
            Some(&handle),
            Some("_csrf=bad"),
        )
        .await;
        assert!(body_string(response).await.contains("stale form"));
        let mut expired_claims = alice_claims;
        expired_claims["exp"] = serde_json::json!(1);
        let expired = issuer.sign(&expired_claims, "issuer-key");
        let response = proxy_request(
            &state,
            "/admin/tokens/issue",
            Some(&expired),
            Some(&handle),
            Some("_csrf=bad"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = body_string(response).await;
        assert!(body.contains(r#"data-state="stale-sign-in""#));
        assert!(body.contains("Your sign-in has expired"));
        assert!(body.contains("/oauth2/start?rd=%2Fadmin%2Ftokens%2Fissue"));
        assert!(!body.contains(&expired));

        std::fs::write(&path, "version: 1").unwrap();
        let response = proxy_request(
            &state,
            "/admin/operators",
            Some(&fresh),
            Some(&handle),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!body_string(response).await.contains("Refreshed operator"));

        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let body = body_string(
            proxy_request(
                &state,
                "/admin/operators",
                Some(&fresh),
                Some(&handle),
                None,
            )
            .await,
        )
        .await;
        let csrf = body
            .split_once("name=\"_csrf\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let logout = proxy_request(
            &state,
            "/admin/logout",
            Some(&fresh),
            Some(&handle),
            Some(&format!("_csrf={csrf}")),
        )
        .await;
        assert_eq!(logout.status(), StatusCode::SEE_OTHER);
        assert_eq!(logout.headers()["location"], "/oauth2/sign_out");
        let response = proxy_request(
            &state,
            "/admin/operators",
            Some(&fresh),
            Some(&handle),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn proxy_console_plain_headers_and_view_posts_grant_nothing() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, false).await;
        let view = issuer.sign(&issuer.claims("observer"), "issuer-key");
        for header in [
            "x-forwarded-user",
            "x-forwarded-email",
            "x-forwarded-preferred-username",
            "x-auth-request-user",
            "x-remote-user",
            "remote-user",
            "x-forwarded-groups",
            "x-forwarded-access-token",
        ] {
            let request = axum::http::Request::get("/admin")
                .header(header, &view)
                .body(axum::body::Body::empty())
                .unwrap();
            let response = send(&state, request).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{header}");
            assert!(set_cookies(&response).is_empty(), "{header}");
        }
        assert!(crate::console_sessions::list(&state, "s06-a")
            .await
            .unwrap()
            .is_empty());
        let response = proxy_memory_sign_in(
            &state,
            &issuer,
            "/admin/operators",
            issuer.claims("observer"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        assert!(!body_string(response).await.contains(r#"method="post""#));
        for path in [
            "/admin/login",
            "/admin/login?token=1",
            "/admin/logout",
            "/admin/tokens/issue",
            "/admin/tokens/id/revoke",
            "/admin/tokens/id/revoke/confirm",
            "/admin/console-sessions/id/revoke/confirm",
            "/admin/runs/id/steps/1/approve",
            "/admin/runs/id/steps/1/approve/confirm",
        ] {
            assert_eq!(
                proxy_request(&state, path, Some(&view), Some(&handle), Some("token=m"))
                    .await
                    .status(),
                StatusCode::FORBIDDEN,
                "{path}",
            );
        }
        assert_eq!(
            proxy_request(&state, "/admin/login?token=1", None, None, Some("token=m"))
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
        );
        let api = proxy_request(&state, "/v1/reports/endpoints", Some(&view), None, None).await;
        assert_eq!(api.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn proxy_console_break_glass_and_redacted_refusals() {
        use tracing::instrument::WithSubscriber;

        // Other tests install their own dispatchers. Check call-site interest
        // and the captured output in an isolated test process.
        const CAPTURE_CHILD: &str = "MUNARIUM_S06_CAPTURE_CHILD";
        if std::env::var_os(CAPTURE_CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CAPTURE_CHILD, "1")
                .args([
                    "--exact",
                    "dashboard::tests::proxy_console_break_glass_and_redacted_refusals",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "isolated console log capture failed"
            );
            return;
        }
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, true).await;
        let response = proxy_request(&state, "/admin/login?token=1", None, None, None).await;
        assert!(body_string(response)
            .await
            .contains("break-glass token sign-in"));
        let response =
            proxy_request(&state, "/admin/login?token=1", None, None, Some("token=m")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        let response = proxy_request(&state, "/admin/operators", None, Some(&handle), None).await;
        assert!(body_string(response)
            .await
            .contains("break-glass management token"));
        assert_eq!(
            proxy_request(&state, "/admin/operators", Some("m"), None, None)
                .await
                .status(),
            StatusCode::OK
        );

        #[derive(Clone, Default)]
        struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = Capture::default();
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let subscriber = tracing::Dispatch::new(subscriber);
        let mut claims = issuer.claims("private-unmapped-subject");
        claims["hasgroups"] = serde_json::json!(true);
        let token = issuer.sign(&claims, "issuer-key");
        let response = proxy_request(&state, "/admin/operators", Some(&token), None, None)
            .with_subscriber(subscriber.clone())
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_string(response).await;
        assert!(!body.contains("private-unmapped-subject"));
        let bad_token = "s06-unverified-form-credential";
        let bad_csrf = "s06-invalid-csrf";
        let refused = proxy_request(
            &state,
            "/admin/login?token=1",
            None,
            None,
            Some(&format!("token={bad_token}")),
        )
        .with_subscriber(subscriber.clone())
        .await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        let refused = proxy_request(
            &state,
            "/admin/logout",
            None,
            Some(&handle),
            Some(&format!("_csrf={bad_csrf}")),
        )
        .with_subscriber(subscriber)
        .await;
        assert!(body_string(refused).await.contains("stale form"));
        let logs = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(logs.contains("groups_overage"));
        assert!(logs.contains("group-overage"));
        assert_eq!(
            state
                .metrics
                .counter_sum("munarium_console_signin_refused_total", "group-overage"),
            1
        );
        assert_eq!(
            state
                .metrics
                .counter_sum("munarium_console_signin_refused_total", "invalid-token"),
            1
        );
        for tenant in ["t", "s06-a", "s06-b"] {
            assert!(audit_rows(&state, tenant, "sign-in.refused")
                .await
                .is_empty());
        }
        let rows = audit_rows(&state, "t", "sign-in").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].auth_kind, "break-glass");
        assert_eq!(rows[0].outcome, "ok");
        let logout = audit_rows(&state, "t", "sign-out").await;
        assert_eq!(logout.len(), 1);
        assert_eq!(logout[0].refusal_code.as_deref(), Some("csrf"));
        let audit_json = serde_json::to_string(&(rows, logout)).unwrap();
        for secret in [
            &token,
            &handle,
            "private-unmapped-subject",
            bad_token,
            bad_csrf,
        ] {
            assert!(!logs.contains(secret));
            assert!(!audit_json.contains(secret));
        }
    }

    #[tokio::test]
    async fn proxy_console_postgres_replicas_and_revocation() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("S-06 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        let tenant = format!("s06-a-{}", uuid::Uuid::new_v4().simple());
        let other = format!("{tenant}-other");
        std::fs::write(
            &path,
            PROXY_TEST_MAPPING
                .replace("s06-a", &tenant)
                .replace("s06-b", &other),
        )
        .unwrap();
        let mut config = test_config(static_auth());
        config.store = StoreKind::Postgres;
        config.database_url = Some(url);
        let first = proxy_test_state(&issuer, config.clone(), &path, true).await;
        let second = proxy_test_state(&issuer, config, &path, true).await;
        let fleet = test_fleet();
        for state in [&first, &second] {
            state.fleet.set_environment(&fleet);
        }
        sqlx::query(
            "INSERT INTO console_fleet_mode (environment_id, mode, epoch, changed_by)
             VALUES ($1, 'enabled', 0, 'test')",
        )
        .bind(&fleet)
        .execute(first.pg_pool().unwrap())
        .await
        .unwrap();
        let mut original_claims = issuer.claims("alice");
        original_claims["iat"] = serde_json::json!(chrono::Utc::now().timestamp() - 60);
        let token = issuer.sign(&original_claims, "issuer-key");
        let response = proxy_request(&first, "/admin/operators", Some(&token), None, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        let record: (String, String, String, String) = sqlx::query_as(
            "SELECT session_id, auth_kind, subject, credential_digest FROM console_sessions
             WHERE handle_digest = $1",
        )
        .bind(crate::console_sessions::handle_digest(&handle))
        .fetch_one(second.pg_pool().unwrap())
        .await
        .unwrap();
        assert_eq!((&*record.1, &*record.2, &*record.3), ("proxy", "alice", ""));
        let page = proxy_request(
            &second,
            "/admin/operators",
            Some(&token),
            Some(&handle),
            None,
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        let body = body_string(page).await;
        let csrf = body
            .split_once("name=\"_csrf\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        assert!(crate::console_sessions::list(&second, &other)
            .await
            .unwrap()
            .is_empty());
        assert!(
            !crate::console_sessions::revoke_if_unrevoked(&second, &other, &record.0)
                .await
                .unwrap()
        );
        let logout = proxy_request(
            &second,
            "/admin/logout",
            Some(&token),
            Some(&handle),
            Some(&format!("_csrf={csrf}")),
        )
        .await;
        assert_eq!(logout.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            proxy_request(
                &first,
                "/admin/operators",
                Some(&token),
                Some(&handle),
                None
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        let report = second
            .console_audit
            .list(&tenant, &Default::default())
            .await
            .unwrap();
        assert_eq!(report.rows.len(), 3);
        let json = serde_json::to_value(&report.rows).unwrap();
        assert_eq!(json[0]["action"], "sign-in.refused");
        assert_eq!(json[0]["outcome"], "refused");
        assert_eq!(json[0]["refusal_code"], "signed_out");
        for (index, action) in [(1, "sign-out"), (2, "sign-in")] {
            assert_eq!(json[index]["action"], action);
            assert_eq!(json[index]["outcome"], "ok");
            assert_eq!(json[index]["session_id"], record.0);
        }
        for row in &report.rows {
            assert_eq!(row.auth_kind, "proxy");
            assert_eq!(row.subject.as_deref(), Some("alice"));
            assert_eq!(row.display_name.as_deref(), Some("Test operator"));
        }
        assert_eq!(json[0]["issuer"], issuer.url);
        let encoded = json.to_string();
        for secret in [&token, &handle, csrf] {
            assert!(!encoded.contains(secret));
        }
        assert!(second
            .console_audit
            .list(&other, &Default::default())
            .await
            .unwrap()
            .rows
            .is_empty());

        let replacement =
            assert_proxy_reentry_after_end(&first, &issuer, &handle, "Signed out").await;
        let session = crate::console_sessions::list(&second, &tenant)
            .await
            .unwrap()
            .into_iter()
            .find(|session| session.live)
            .unwrap();
        assert!(
            crate::console_sessions::revoke_if_unrevoked(&first, &tenant, &session.session_id)
                .await
                .unwrap()
        );
        let recovered =
            assert_proxy_reentry_after_end(&second, &issuer, &replacement, "Session revoked").await;
        assert_proxy_ordinary_expiry(&first, &issuer, &tenant, &recovered).await;

        // The same issuer and subject under a different mapping do not
        // inherit the first tenant's re-entry requirement.
        std::fs::write(&path, PROXY_TEST_MAPPING.replace("s06-a", &other)).unwrap();
        let page = proxy_request(&first, "/admin", Some(&token), None, None).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(
            crate::console_sessions::list(&second, &other)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    async fn assert_proxy_reentry_after_end(
        state: &Arc<AppState>,
        issuer: &Issuer,
        ended_handle: &str,
        heading: &str,
    ) -> String {
        // A refresh may issue a token newer than the session end, without
        // participating in the new authorization request.
        let now = chrono::Utc::now().timestamp();
        let mut claims = issuer.claims("alice");
        claims["iat"] = serde_json::json!(now + 5);
        let refreshed = issuer.sign(&claims, "issuer-key");
        let mut body = String::new();
        for handle in [Some(ended_handle), None] {
            let response = proxy_request(state, "/admin/", Some(&refreshed), handle, None).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            body = body_string(response).await;
            assert!(body.contains(&format!("<h2>{heading}</h2>")));
            assert!(body.contains("/oauth2/start?rd=%2Fadmin&amp;nonce="));
        }

        // An arbitrary signed nonce, and a challenge reflected in a cookie
        // or query instead of in the verified token, prove no new sign-in.
        let nonce = nonce_from_link(&body);
        claims["nonce"] = serde_json::json!("unrelated-nonce");
        let wrong_nonce = issuer.sign(&claims, "issuer-key");
        let response = proxy_request(
            state,
            &format!("/admin?nonce={nonce}"),
            Some(&wrong_nonce),
            None,
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // A deliberate authorization returns the challenge in its signed ID
        // token. Backdate both timestamps even more than the Entra fixture.
        claims["nonce"] = serde_json::json!(nonce);
        claims["iat"] = serde_json::json!(now - 600);
        claims["nbf"] = serde_json::json!(now - 600);
        let deliberate = issuer.sign(&claims, "issuer-key");
        let (first, second) = tokio::join!(
            proxy_request(state, "/admin", Some(&deliberate), Some(ended_handle), None),
            proxy_request(state, "/admin", Some(&deliberate), Some(ended_handle), None),
        );
        let (response, refused) = if first.status() == StatusCode::OK {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        assert!(set_cookies(&refused).contains(&state.console.settings.clear_cookie()));
        let replacement = cookie_set(&response, SESSION_COOKIE).unwrap();
        assert!(set_cookies(&response)
            .iter()
            .any(|cookie| cookie.starts_with("__munarium_reentry=; Max-Age=0;")));

        let replay = proxy_request(state, "/admin", Some(&deliberate), None, None).await;
        assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
        assert!(body_string(replay)
            .await
            .contains("Your sign-in needs refreshing"));
        let active =
            proxy_request(state, "/admin", Some(&refreshed), Some(&replacement), None).await;
        assert_eq!(active.status(), StatusCode::OK);
        replacement
    }

    async fn assert_proxy_ordinary_expiry(
        state: &Arc<AppState>,
        issuer: &Issuer,
        tenant: &str,
        handle: &str,
    ) {
        if let Some(pool) = state.pg_pool() {
            let expired = sqlx::query(
                "UPDATE console_sessions SET last_seen_at = now() - interval '1 day'
                  WHERE tenant_id = $1 AND handle_digest = $2",
            )
            .bind(tenant)
            .bind(crate::console_sessions::handle_digest(handle))
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(expired.rows_affected(), 1);
        } else {
            state
                .console
                .advance_clock(crate::console_sessions::DEFAULT_IDLE_SECS as i64 + 1);
        }
        let ordinary = issuer.sign(&issuer.claims("alice"), "issuer-key");
        let response = proxy_request(state, "/admin", Some(&ordinary), Some(handle), None).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = body_string(response).await;
        assert!(body.contains("<h2>Your sign-in needs refreshing</h2>"));
        assert!(!body.contains("&amp;nonce="));
        assert_eq!(
            audit_rows(state, tenant, "sign-in.refused").await[0]
                .refusal_code
                .as_deref(),
            Some("session_required")
        );
        let fresh = proxy_request(state, "/admin", Some(&ordinary), None, None).await;
        assert_eq!(fresh.status(), StatusCode::OK);
        assert!(cookie_set(&fresh, SESSION_COOKIE).is_some());
    }

    #[tokio::test]
    async fn proxy_console_memory_ends_require_deliberate_authorization() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, true).await;
        let opened = proxy_memory_sign_in(&state, &issuer, "/admin", issuer.claims("alice")).await;
        assert_eq!(opened.status(), StatusCode::OK);
        let handle = cookie_set(&opened, SESSION_COOKIE).unwrap();
        let session = crate::console_sessions::list(&state, "s06-a")
            .await
            .unwrap()
            .remove(0);
        assert!(!crate::console_sessions::revoke_if_unrevoked(
            &state,
            "s06-b",
            &session.session_id
        )
        .await
        .unwrap());
        assert!(
            crate::console_sessions::revoke_if_unrevoked(&state, "s06-a", &session.session_id)
                .await
                .unwrap()
        );
        let replacement =
            assert_proxy_reentry_after_end(&state, &issuer, &handle, "Session revoked").await;
        assert!(crate::console_sessions::sign_out(&state, &replacement)
            .await
            .unwrap()
            .is_some());
        let recovered =
            assert_proxy_reentry_after_end(&state, &issuer, &replacement, "Signed out").await;
        assert_proxy_ordinary_expiry(&state, &issuer, "s06-a", &recovered).await;
        let restarted = proxy_test_state(&issuer, test_config(static_auth()), &path, true).await;
        let refreshed = issuer.sign(&issuer.claims("alice"), "issuer-key");
        let page = proxy_request(&restarted, "/admin", Some(&refreshed), None, None).await;
        assert_eq!(page.status(), StatusCode::UNAUTHORIZED);
        assert!(body_string(page)
            .await
            .contains("<h2>Continue sign-in</h2>"));
    }

    async fn sessions_state(auth: AuthMode, settings: ConsoleSessionSettings) -> Arc<AppState> {
        AppState::new_with_console(test_config(auth), settings)
            .await
            .expect("state")
    }

    async fn send(state: &Arc<AppState>, req: axum::http::Request<axum::body::Body>) -> Response {
        crate::rest::router(state.clone())
            .oneshot(req)
            .await
            .unwrap()
    }

    async fn login(state: &Arc<AppState>, token: &str) -> Response {
        send(
            state,
            axum::http::Request::post("/admin/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from(format!("token={token}")))
                .unwrap(),
        )
        .await
    }

    fn set_cookies(resp: &Response) -> Vec<String> {
        resp.headers()
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
    }

    /// The value a response sets for cookie `name`, if any.
    pub(super) fn cookie_set(resp: &Response, name: &str) -> Option<String> {
        set_cookies(resp).iter().find_map(|c| {
            let v = c.strip_prefix(&format!("{name}="))?;
            Some(v.split(';').next().unwrap_or_default().to_string())
        })
    }

    /// Signs in through `state` and returns the session handle.
    async fn sign_in(state: &Arc<AppState>, token: &str) -> String {
        let resp = login(state, token).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin");
        let handle = cookie_set(&resp, SESSION_COOKIE).expect("session cookie");
        assert!(crate::console_sessions::well_formed(&handle), "{handle}");
        handle
    }

    async fn get_with_cookie(state: &Arc<AppState>, path: &str, cookie: &str) -> Response {
        send(
            state,
            axum::http::Request::get(path)
                .header("cookie", cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn post_with_cookie(
        state: &Arc<AppState>,
        path: &str,
        cookie: &str,
        form: &str,
    ) -> Response {
        send(
            state,
            axum::http::Request::post(path)
                .header("cookie", cookie)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from(form.to_string()))
                .unwrap(),
        )
        .await
    }

    fn session_cookie(handle: &str) -> String {
        format!("{SESSION_COOKIE}={handle}")
    }

    /// Whether `handle` opens the console on `state`.
    async fn admitted(state: &Arc<AppState>, handle: &str) -> bool {
        let resp = get_with_cookie(state, "/admin", &session_cookie(handle)).await;
        match resp.status() {
            StatusCode::OK => true,
            StatusCode::SEE_OTHER => {
                assert_eq!(resp.headers()["location"], "/admin/login");
                false
            }
            other => panic!("unexpected {other}"),
        }
    }

    fn csrf_in(body: &str) -> Option<String> {
        let start = body.find(r#"name="_csrf" value=""#)? + r#"name="_csrf" value=""#.len();
        let len = body[start..].find('"')?;
        Some(body[start..start + len].to_string())
    }

    /// A page rendered for `handle`, with its CSRF token.
    async fn page_csrf(state: &Arc<AppState>, path: &str, handle: &str) -> (String, String) {
        let body = body_string(get_with_cookie(state, path, &session_cookie(handle)).await).await;
        let csrf = csrf_in(&body).unwrap_or_else(|| panic!("no csrf on {path}: {body}"));
        (body, csrf)
    }

    /// The default is the v1.4 login, unchanged: the cookie holds the token,
    /// a session cookie is never read, no sign-out is offered, and the
    /// sessions page says the replica uses the v1.4 login.
    #[tokio::test]
    async fn the_v1_4_login_stays_the_default() {
        // On a plaintext path (MUNARIUM_TLS=disabled, no public URL); over
        // HTTPS the same cookie is __Host- and Secure (tests/listener_tls.rs).
        let state = sessions_state(static_auth(), ConsoleSessionSettings::default()).await;
        assert!(!state.console.settings.sessions());
        let resp = login(&state, "m").await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            set_cookies(&resp),
            vec!["__munarium_admin=m; HttpOnly; SameSite=Strict; Path=/admin".to_string()]
        );
        let resp = get_with_cookie(&state, "/admin", "__munarium_admin=m").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(!body.contains("/admin/logout"), "{body}");
        // Non-mgmt and unknown tokens are refused as in v1.4.
        let body = body_string(login(&state, "w").await).await;
        assert!(body.contains("not a management (mgmt) token"), "{body}");
        let body = body_string(login(&state, "nope").await).await;
        assert!(body.contains("invalid token"), "{body}");
        // A session handle means nothing to a legacy replica.
        let fake = format!("mcs1_{}", "a".repeat(64));
        assert!(!admitted(&state, &fake).await);
        let body =
            body_string(get(&state, "/admin/console-sessions", Some("m"), false).await).await;
        assert!(body.contains("MUNARIUM_CONSOLE_SESSIONS=legacy"), "{body}");
        assert!(body.contains(r#"<div class="empty">none</div>"#), "{body}");
        // The v1.4 cookie can still be cleared through the new sign-out
        // route, which keeps its CSRF check.
        let csrf = csrf_for(&state, "m");
        let resp = post_with_cookie(
            &state,
            "/admin/logout",
            "__munarium_admin=m",
            &format!("_csrf={}", "0".repeat(64)),
        )
        .await;
        assert!(body_string(resp).await.contains("stale form"));
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "__munarium_admin=m".parse().unwrap());
        let cookie_csrf = csrf_token(&state, &headers);
        assert_eq!(cookie_csrf, csrf, "the v1.4 token binds to the credential");
        let resp = post_with_cookie(
            &state,
            "/admin/logout",
            "__munarium_admin=m",
            &format!("_csrf={csrf}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert!(set_cookies(&resp)[0].starts_with("__munarium_admin=; Max-Age=0;"));
    }

    /// The v1.4 cookie is emitted with the attributes S-23's cookie posture
    /// gives it (`set_legacy_cookie`), from configuration: headers claiming
    /// another scheme change nothing at the login route.
    #[tokio::test]
    async fn the_v1_4_cookie_ignores_forwarded_headers() {
        let state = state(static_auth()).await;
        let settings = &state.console.settings;
        let expected = settings.set_legacy_cookie("m");
        assert!(
            expected.starts_with(&format!(
                "{}=m; HttpOnly; SameSite=Strict",
                settings.legacy_cookie_name()
            )),
            "{expected}"
        );
        use crate::test_support::{FORWARDED_HTTP, FORWARDED_HTTPS};

        let forwarded = [&[][..], FORWARDED_HTTP, FORWARDED_HTTPS];
        for headers in forwarded {
            let mut req = axum::http::Request::post("/admin/login")
                .header("content-type", "application/x-www-form-urlencoded");
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            let resp = send(&state, req.body(axum::body::Body::from("token=m")).unwrap()).await;
            assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{headers:?}");
            assert_eq!(set_cookies(&resp), vec![expected.clone()], "{headers:?}");
        }
    }

    #[tokio::test]
    async fn s07_console_transport_ignores_forwarded_schemes() {
        const HSTS: &str = "strict-transport-security";
        use crate::test_support::{FORWARDED_HTTP, FORWARDED_HTTPS};

        for (tls, public_url, banner, spoofed) in [
            (false, None, Some("served without TLS"), FORWARDED_HTTPS),
            (true, None, None, FORWARDED_HTTP),
            (
                false,
                Some("https://public.example:8443"),
                Some("TLS terminated upstream"),
                FORWARDED_HTTP,
            ),
        ] {
            let lookup = |name: &str| match name {
                "MUNARIUM_TLS" => Some(if tls { "enabled" } else { "disabled" }.into()),
                "MUNARIUM_TLS_CERT_FILE" | "MUNARIUM_TLS_KEY_FILE" if tls => {
                    Some("unused.pem".into())
                }
                "MUNARIUM_CONSOLE_PUBLIC_URL" => public_url.map(str::to_owned),
                _ => None,
            };
            let state = sessions_state(
                static_auth(),
                ConsoleSessionSettings::from_lookup(lookup).unwrap(),
            )
            .await;
            state
                .console
                .configure_deployment(
                    crate::listener_tls::Transport::from_lookup(lookup).unwrap(),
                    false,
                )
                .unwrap();
            let secure = tls || public_url.is_some();
            for headers in [&[][..], spoofed] {
                for (path, bearer, expected, page) in [
                    ("/admin/login", false, StatusCode::OK, true),
                    ("/admin", true, StatusCode::OK, true),
                    ("/admin/shapes/nope@9", true, StatusCode::NOT_FOUND, true),
                    ("/admin", false, StatusCode::SEE_OTHER, false),
                    ("/healthz", false, StatusCode::OK, false),
                ] {
                    let mut request =
                        axum::http::Request::get(path).header("host", "backend.example");
                    for (key, value) in headers {
                        request = request.header(*key, *value);
                    }
                    if bearer {
                        request = request.header("authorization", "Bearer m");
                    }
                    let response =
                        send(&state, request.body(axum::body::Body::empty()).unwrap()).await;
                    assert_eq!(response.status(), expected, "{path}");
                    if secure && path.starts_with("/admin") {
                        assert_eq!(response.headers()[HSTS], "max-age=31536000", "{path}");
                    } else {
                        assert!(!response.headers().contains_key(HSTS), "{path}");
                    }
                    if response.status() == StatusCode::SEE_OTHER {
                        assert_eq!(
                            response.headers()["location"].to_str().unwrap(),
                            format!("{}/admin/login", public_url.unwrap_or_default())
                        );
                    }
                    if page {
                        let body = body_string(response).await;
                        assert_eq!(
                            body.contains("data-banner=\"plaintext\""),
                            banner.is_some(),
                            "{path}"
                        );
                        if let Some(message) = banner {
                            assert!(body.contains(message), "{path}");
                        }
                        if path == "/admin/login" {
                            assert!(body.contains(&format!(
                                "action=\"{}/admin/login\"",
                                public_url.unwrap_or_default()
                            )));
                        }
                    }
                }
                let mut request = axum::http::Request::post("/admin/login")
                    .header("host", "backend.example")
                    .header("content-type", "application/x-www-form-urlencoded");
                for (key, value) in headers {
                    request = request.header(*key, *value);
                }
                let response = send(
                    &state,
                    request.body(axum::body::Body::from("token=m")).unwrap(),
                )
                .await;
                assert_eq!(response.status(), StatusCode::SEE_OTHER);
                let cookies = set_cookies(&response);
                assert_eq!(cookies.len(), 1);
                assert_eq!(cookies[0].contains("; Secure"), secure);
                assert_eq!(cookies[0].starts_with("__Host-"), secure);
                assert_eq!(response.headers().contains_key(HSTS), secure);
            }
            for host in ["localhost:8080", "127.0.0.1:8080", "[::1]:8080"] {
                let response = send(
                    &state,
                    axum::http::Request::get("/admin/login")
                        .header("host", host)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await;
                assert_eq!(
                    response.headers().contains_key(HSTS),
                    public_url.is_some(),
                    "{host}"
                );
            }
        }
    }

    #[tokio::test]
    async fn s07_proxy_links_keep_configured_public_origin() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let state = proxy_test_state(&issuer, test_config(static_auth()), &path, true).await;
        state
            .console
            .configure_deployment(
                crate::listener_tls::Transport::from_lookup(|name| match name {
                    "MUNARIUM_TLS" => Some("disabled".into()),
                    "MUNARIUM_CONSOLE_PUBLIC_URL" => Some("https://console.example".into()),
                    _ => None,
                })
                .unwrap(),
                false,
            )
            .unwrap();
        let (header, value) = crate::test_support::FORWARDED_HTTP[0];
        let response = send(
            &state,
            axum::http::Request::get("/admin/operators")
                .header(header, value)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers()["strict-transport-security"],
            "max-age=31536000"
        );
        let body = body_string(response).await;
        assert!(body.contains("TLS terminated upstream"));
        assert!(body.contains("https://console.example/oauth2/start?rd=%2Fadmin%2Foperators"));
        assert!(body.contains("https://console.example/admin/login?token=1"));
    }

    #[tokio::test]
    async fn s07_expired_proxy_token_renders_the_shared_state() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let mapping = dir.path().join("operators.yaml");
        std::fs::write(&mapping, PROXY_TEST_MAPPING).unwrap();
        let mut claims = issuer.claims("alice");
        claims["exp"] = serde_json::json!(1);
        let expired = issuer.sign(&claims, "issuer-key");

        for public_url in [
            None,
            Some("https://console.example:8443"),
            Some("http://console.example:8080"),
        ] {
            let state = proxy_test_state(&issuer, test_config(static_auth()), &mapping, true).await;
            state
                .console
                .configure_deployment(
                    crate::listener_tls::Transport::from_lookup(|key| match key {
                        "MUNARIUM_TLS" => Some("disabled".into()),
                        "MUNARIUM_CONSOLE_PUBLIC_URL" => public_url.map(str::to_owned),
                        _ => None,
                    })
                    .unwrap(),
                    false,
                )
                .unwrap();

            let cases = NAV
                .iter()
                .flat_map(|group| group.pages.iter())
                .map(|page| (page.href, page.href))
                .chain([
                    ("/admin/login", "/admin/login"),
                    ("/admin?range=24h", "/admin?range=24h"),
                    ("/admin/?refresh=1", "/admin"),
                    (
                        "/admin/shapes/example%401?tab=rules",
                        "/admin/shapes/example%401?tab=rules",
                    ),
                    ("/admin/shapes/%2E%2E", "/admin"),
                    ("/admin/shapes/%2F%2Funtrusted.example", "/admin"),
                    ("/admin/matrix?next=//untrusted.example", "/admin"),
                ]);
            for (request_page, return_page) in cases {
                let (header, value) = crate::test_support::FORWARDED_HTTPS[0];
                let response = send(
                    &state,
                    axum::http::Request::get(request_page)
                        .header("authorization", format!("Bearer {expired}"))
                        .header("host", "untrusted.example")
                        .header("x-forwarded-host", "untrusted.example")
                        .header(header, value)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await;

                assert_eq!(
                    response.status(),
                    StatusCode::UNAUTHORIZED,
                    "{request_page}"
                );
                assert_eq!(response.headers()["cache-control"], "no-store");
                assert!(set_cookies(&response).is_empty());
                let body = body_string(response).await;
                assert_eq!(
                    page_harness::state_markers(&body),
                    ["stale-sign-in".to_owned()].into()
                );
                assert!(
                    body.contains(r#"class="badge warn">stale sign-in"#),
                    "{request_page}"
                );
                let link = format!(
                    r#"href="{}/oauth2/start?rd={}">Sign in again</a>"#,
                    public_url.unwrap_or_default(),
                    path_segment(return_page)
                );
                assert!(body.contains(&link), "{request_page}: expected {link}");
                assert!(!body.contains("untrusted.example") && !body.contains(&expired));
            }
        }
    }

    #[tokio::test]
    async fn s07_an_open_console_warns_only_on_non_loopback() {
        for (addr, auth, expected) in [
            ("127.0.0.1:8080", AuthMode::Disabled, false),
            ("[::1]:8080", AuthMode::Disabled, false),
            ("localhost:8080", AuthMode::Disabled, false),
            ("LOCALHOST:8080", AuthMode::Disabled, false),
            ("localhost.example:8080", AuthMode::Disabled, true),
            ("0.0.0.0:8080", AuthMode::Disabled, true),
            ("0.0.0.0:8080", static_auth(), false),
        ] {
            let mut config = test_config(auth);
            config.http_addr = addr.into();
            assert_eq!(config.console_auth_exposed(), expected, "{addr}");
            let state = AppState::new(config).await.unwrap();
            let body = body_string(get(&state, "/admin", Some("m"), false).await).await;
            assert_eq!(
                body.contains("Authentication disabled on a non-loopback listener"),
                expected,
                "{addr}"
            );
        }
    }

    #[test]
    fn s07_token_sign_in_cannot_be_disabled_without_proxy() {
        let outcome = crate::config::console_proxy_from_lookup(
            |key| (key == "MUNARIUM_CONSOLE_TOKEN_SIGN_IN").then(|| "disabled".into()),
            &ConsoleSessionSettings::default(),
            &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
        );
        assert!(outcome.unwrap_err().contains("requires proxy mode"));
    }

    #[test]
    fn proxy_sign_out_url_fails_startup_unless_it_is_a_safe_https_url() {
        let setting = "MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL";
        for url in [
            "not a URL",
            "/logout",
            "http://idp.example/logout",
            "https:///logout",
            "https://user@idp.example/logout",
            "https://idp.example/logout#fragment",
        ] {
            let result = crate::config::console_proxy_from_lookup(
                |key| (key == setting).then(|| url.to_owned()),
                &ConsoleSessionSettings::enabled(),
                &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
            );
            assert!(result.unwrap_err().starts_with(setting), "{url}");
        }
    }

    #[tokio::test]
    async fn proxy_sign_out_carries_the_configured_provider_logout_url() {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let url =
            "https://idp.example/logout?post_logout_redirect_uri=https%3A%2F%2Fconsole.example%2F";
        let settings = ConsoleSessionSettings::enabled();
        let proxy = crate::config::console_proxy_from_lookup(
            |key| match key {
                "MUNARIUM_CONSOLE_AUTH" => Some("proxy".into()),
                "MUNARIUM_CONSOLE_OIDC_ISSUER" => Some(issuer.url.clone()),
                "MUNARIUM_CONSOLE_OIDC_AUDIENCE" => Some("console-test".into()),
                "MUNARIUM_CONSOLE_IDENTITY_MAP_FILE" => Some(path.to_str().unwrap().into()),
                "MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL" => Some(url.into()),
                _ => None,
            },
            &settings,
            &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
        )
        .unwrap()
        .unwrap();
        let state = AppState::new_with_console_proxy(test_config(static_auth()), settings, proxy)
            .await
            .unwrap();
        let token = issuer.sign(&issuer.claims("alice"), "issuer-key");
        let response =
            proxy_memory_sign_in(&state, &issuer, "/admin/operators", issuer.claims("alice")).await;
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        let body = body_string(response).await;
        let csrf = body
            .split_once("name=\"_csrf\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let response = proxy_request(
            &state,
            "/admin/logout",
            Some(&token),
            Some(&handle),
            Some(&format!("_csrf={csrf}")),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let redirect = reqwest::Url::parse(&format!(
            "https://console.example{}",
            response.headers()["location"].to_str().unwrap()
        ))
        .unwrap();
        assert_eq!(redirect.path(), "/oauth2/sign_out");
        let mut query = redirect.query_pairs();
        let (key, value) = query.next().unwrap();
        assert_eq!(key, "rd");
        assert_eq!(value, url);
        assert!(query.next().is_none());

        let cookie_name = reentry_cookie_name(&state.console.settings);
        let nonce = cookie_set(&response, cookie_name).unwrap();
        for (value, valid) in [
            (nonce.as_str(), true),
            ("mcs-INVALID", false),
            ("mcs-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", false),
        ] {
            let landing = send(
                &state,
                axum::http::Request::get("/")
                    .header("cookie", format!("{cookie_name}={value}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(landing.status(), StatusCode::OK);
            assert_eq!(landing.headers()["cache-control"], "no-store");
            assert_eq!(landing.headers()["vary"], "Cookie");
            assert!(cookie_set(&landing, SESSION_COOKIE).is_none());
            let body = body_string(landing).await;
            assert!(body.contains("<h2>Signed out</h2>"));
            assert!(body.contains("/oauth2/start?rd=%2Fadmin"));
            assert_eq!(body.contains("&amp;nonce="), valid);
        }

        let rejected = proxy_request(
            &state,
            "/admin/login",
            Some(&token),
            Some("refused-handle"),
            None,
        )
        .await;
        assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
        assert!(set_cookies(&rejected)
            .iter()
            .any(|cookie| cookie.contains("Max-Age=0")));
        assert!(body_string(rejected)
            .await
            .contains("/oauth2/start?rd=%2Fadmin&amp;nonce="));
    }

    #[tokio::test]
    async fn s07_bootstrap_lifecycle_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("S-07 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        // Bootstrap is once per database. Isolate its singleton from the
        // shared test database and drop only the database this test makes.
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let name = format!("s07_bootstrap_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&pool)
            .await
            .unwrap();
        let mut url = reqwest::Url::parse(&url).unwrap();
        url.set_path(&name);
        let result = tokio::spawn(check_bootstrap_lifecycle(url.to_string())).await;
        sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .execute(&pool)
            .await
            .unwrap();
        result.unwrap();
    }

    async fn check_bootstrap_upgrade(url: &str) {
        use sqlx::migrate::Migrator;

        let pool = sqlx::PgPool::connect(url).await.unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../munarium-store-pg/migrations");
        let all = Migrator::new(path.as_path()).await.unwrap();
        let mut before = Migrator::new(path.as_path()).await.unwrap();
        before
            .migrations
            .to_mut()
            .retain(|migration| migration.version < 98);
        before.run(&pool).await.unwrap();

        sqlx::raw_sql(
            "INSERT INTO console_sessions
                (handle_digest, session_id, tenant_id, role, credential_digest, binding_secret,
                 created_by, idle_secs, expires_at, auth_kind, issuer, subject, display_name)
             VALUES
                ('test-token-digest', 'cs-upgrade-token', 's07-upgrade', 'mgmt', 'digest', 'binding',
                 'test', 60, now() + interval '1 day', 'token', NULL, NULL, NULL),
                ('test-proxy-digest', 'cs-upgrade-proxy', 's07-upgrade', 'view', '', 'binding',
                 'test', 60, now() + interval '1 day', 'proxy', 'issuer', 'subject', 'Operator');
             INSERT INTO console_actions
                (tenant_id, id, at, instance_id, auth_kind, issuer, subject, display_name,
                 product, action, outcome)
             SELECT tenant_id, gen_random_uuid(), now(), 'test', auth_kind, issuer, subject,
                    display_name, 'server', 'sign-in', 'ok'
             FROM console_sessions WHERE tenant_id = 's07-upgrade';",
        )
        .execute(&pool)
        .await
        .unwrap();

        let snapshot = |upgraded: bool| {
            let pool = &pool;
            async move {
                let suffix = if upgraded {
                    " - 'bootstrap' - 'approval_inputs'"
                } else {
                    ""
                };
                let sessions: Vec<serde_json::Value> = sqlx::query_scalar(&format!(
                    "SELECT to_jsonb(s){suffix} FROM console_sessions s ORDER BY session_id"
                ))
                .fetch_all(pool)
                .await
                .unwrap();
                let suffix = if upgraded {
                    " - 'token_sign_in_kind' - 'decision_id' - 'reason'"
                } else {
                    ""
                };
                let actions: Vec<serde_json::Value> = sqlx::query_scalar(&format!(
                    "SELECT to_jsonb(a){suffix} FROM console_actions a ORDER BY id"
                ))
                .fetch_all(pool)
                .await
                .unwrap();
                let constraints: Vec<(i64, String)> = sqlx::query_as(
                    "SELECT oid::bigint, pg_get_constraintdef(oid) FROM pg_constraint
                     WHERE conname IN ('console_sessions_identity_check', 'console_actions_auth_kind_check')
                     ORDER BY conname",
                ).fetch_all(pool).await.unwrap();
                (sessions, actions, constraints)
            }
        };
        let original = snapshot(false).await;
        assert_eq!(original.2.len(), 2);
        all.run(&pool).await.unwrap();
        assert_eq!(snapshot(true).await, original);
        for (table, column) in [
            ("console_sessions", "bootstrap"),
            ("console_sessions", "approval_inputs"),
            ("console_actions", "token_sign_in_kind"),
            ("console_actions", "decision_id"),
            ("console_actions", "reason"),
        ] {
            let count: i64 = sqlx::query_scalar(&format!(
                "SELECT count(*) FROM {table} WHERE {column} IS NOT NULL"
            ))
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 0, "legacy rows have no {column} marker");
        }
    }

    async fn check_bootstrap_lifecycle(url: String) {
        use crate::{console_bootstrap, listener_tls::Transport};
        check_bootstrap_upgrade(&url).await;
        let config = |auth| {
            let mut config =
                crate::providers_api::usage_tests::test_config(Some(url.clone()), auth, false);
            config.token_secret = Some(b"s07-local-data-plane-signing-secret".to_vec());
            config
        };
        let transport = || {
            Transport::from_lookup(|key| (key == "MUNARIUM_TLS").then(|| "disabled".into()))
                .unwrap()
        };
        let a = AppState::new_with_console(
            config(AuthMode::Static(vec![])),
            ConsoleSessionSettings::enabled(),
        )
        .await
        .unwrap();
        let b = AppState::new_with_console(
            config(AuthMode::Static(vec![])),
            ConsoleSessionSettings::enabled(),
        )
        .await
        .unwrap();
        let off = AppState::new(config(AuthMode::Static(vec![])))
            .await
            .unwrap();
        off.console
            .configure_deployment(transport(), false)
            .unwrap();
        assert!(console_bootstrap::initialize(&off).await.unwrap().is_none());
        let other = AppState::new(config(AuthMode::Static(vec![(
            "other".into(),
            "other-tenant".into(),
            crate::config::StaticRole::Mgmt,
        )])))
        .await
        .unwrap();
        other
            .console
            .configure_deployment(transport(), true)
            .unwrap();
        assert!(console_bootstrap::initialize(&other)
            .await
            .unwrap()
            .is_none());
        a.console.configure_deployment(transport(), true).unwrap();
        b.console.configure_deployment(transport(), true).unwrap();
        sqlx::query(
            "INSERT INTO console_fleet_mode (environment_id, mode, epoch, changed_by)
             VALUES ($1, 'enabled', 0, 'test')
             ON CONFLICT (environment_id) DO UPDATE SET mode = 'enabled'",
        )
        .bind(a.fleet.environment())
        .execute(a.pg_pool().unwrap())
        .await
        .unwrap();
        let (first, second) = tokio::join!(
            console_bootstrap::initialize(&a),
            console_bootstrap::initialize(&b)
        );
        let tokens: Vec<_> = [first.unwrap(), second.unwrap()]
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(tokens.len(), 1);
        let token = &tokens[0];
        let pool = a.pg_pool().unwrap();
        let (tenant, hash, seconds): (String, String, i64) = sqlx::query_as(
            "SELECT tenant_id, token_hash, extract(epoch FROM expires_at - issued_at)::bigint FROM console_bootstrap"
        ).fetch_one(pool).await.unwrap();
        assert_eq!(tenant, munarium_store_pg::DEFAULT_TENANT);
        assert_eq!(hash.len(), 64);
        assert_ne!(&hash, token);
        assert_eq!(seconds, 86_400);
        assert!(
            a.authenticate(Some(token)).is_err(),
            "the API accepts static credentials only"
        );
        assert!(body_string(get(&a, "/admin/login", None, false).await)
            .await
            .contains("A first-run management token was printed"));
        let handle = sign_in(&a, token).await;
        assert!(admitted(&b, &handle).await);
        let body = body_string(get_with_cookie(&b, "/admin", &session_cookie(&handle)).await).await;
        assert!(body.contains("Bootstrap token still in use"));
        let body = body_string(
            get_with_cookie(&b, "/admin/console-sessions", &session_cookie(&handle)).await,
        )
        .await;
        assert!(body.contains("data-label=\"sign-in kind\">bootstrap"));
        assert_eq!(
            audit_rows(&a, &tenant, "sign-in").await[0].auth_kind,
            "bootstrap"
        );
        assert!(audit_rows(&a, "other-tenant", "sign-in").await.is_empty());
        let stored_session: (String, Option<bool>) = sqlx::query_as(
            "SELECT auth_kind, bootstrap FROM console_sessions WHERE tenant_id = $1",
        )
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(stored_session, ("token".into(), Some(true)));
        let stored_action: (String, Option<String>) = sqlx::query_as(
            "SELECT auth_kind, token_sign_in_kind FROM console_actions
             WHERE tenant_id = $1 AND action = 'sign-in'",
        )
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(stored_action, ("token".into(), Some("bootstrap".into())));
        let legacy = crate::console_sessions::list(&a, "s07-upgrade")
            .await
            .unwrap();
        let mut kinds: Vec<_> = legacy.iter().map(|row| row.auth_kind.as_str()).collect();
        kinds.sort_unstable();
        assert_eq!(kinds, ["proxy", "token"]);
        let legacy_audit = audit_rows(&a, "s07-upgrade", "sign-in").await;
        let mut kinds: Vec<_> = legacy_audit
            .iter()
            .map(|row| row.auth_kind.as_str())
            .collect();
        kinds.sort_unstable();
        assert_eq!(kinds, ["proxy", "token"]);

        assert!(console_bootstrap::initialize(&other)
            .await
            .unwrap()
            .is_none());
        assert!(admitted(&b, &handle).await);

        let legacy = AppState::new(config(AuthMode::Static(vec![])))
            .await
            .unwrap();
        legacy
            .console
            .configure_deployment(transport(), true)
            .unwrap();
        let legacy_signin = login(&legacy, token).await;
        assert_eq!(legacy_signin.status(), StatusCode::SEE_OTHER);
        let cookie = set_cookies(&legacy_signin)[0]
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        assert_eq!(
            get_with_cookie(&legacy, "/admin", &cookie).await.status(),
            StatusCode::OK
        );
        sqlx::query("ALTER TABLE console_bootstrap RENAME TO unavailable_bootstrap")
            .execute(pool)
            .await
            .unwrap();
        for response in [
            login(&b, token).await,
            get_with_cookie(&legacy, "/admin", &cookie).await,
            get(&legacy, "/admin", Some(token), false).await,
        ] {
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert!(set_cookies(&response).is_empty());
            let body = body_string(response).await;
            assert!(body.contains("The first-run sign-in store is unavailable"));
            assert!(!body.contains("invalid token") && !body.contains(token));
        }
        sqlx::query("ALTER TABLE unavailable_bootstrap RENAME TO console_bootstrap")
            .execute(pool)
            .await
            .unwrap();

        // Expiry stops old cookies and new logins and leaves the issuance record in place.
        sqlx::query("UPDATE console_bootstrap SET expires_at = issued_at")
            .execute(pool)
            .await
            .unwrap();
        assert!(!admitted(&b, &handle).await);
        assert_eq!(
            get_with_cookie(&legacy, "/admin", &cookie).await.status(),
            StatusCode::SEE_OTHER
        );
        assert!(cookie_set(&login(&b, token).await, SESSION_COOKIE).is_none());
        assert!(console_bootstrap::initialize(&a).await.unwrap().is_none());

        // Recreate the pre-expiry condition in this disposable database to
        // exercise early retirement across replicas independently of expiry.
        sqlx::query("UPDATE console_bootstrap SET expires_at = issued_at + interval '24 hours'")
            .execute(pool)
            .await
            .unwrap();
        let recovered = AppState::new(config(AuthMode::Static(vec![(
            "replacement".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )])))
        .await
        .unwrap();
        recovered
            .console
            .configure_deployment(transport(), false)
            .unwrap();
        assert!(console_bootstrap::initialize(&recovered)
            .await
            .unwrap()
            .is_none());
        assert!(!admitted(&b, &handle).await);
        assert!(console_bootstrap::initialize(&b).await.unwrap().is_none());
        assert!(!body_string(get(&b, "/admin/login", None, false).await)
            .await
            .contains("A first-run management token was printed"));
        sqlx::query("UPDATE console_bootstrap SET expires_at = issued_at + interval '24 hours'")
            .execute(pool)
            .await
            .unwrap();
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, PROXY_TEST_MAPPING).unwrap();
        let proxy = proxy_test_state(&issuer, config(AuthMode::Static(vec![])), &path, true).await;
        proxy
            .console
            .configure_deployment(transport(), true)
            .unwrap();
        assert!(console_bootstrap::initialize(&proxy)
            .await
            .unwrap()
            .is_none());
        assert!(!admitted(&b, &handle).await);
        let sessions_config = config(AuthMode::Static(vec![(
            "replacement".into(),
            tenant,
            crate::config::StaticRole::Mgmt,
        )]));
        let state = AppState::new_with_console(sessions_config, ConsoleSessionSettings::enabled())
            .await
            .unwrap();
        sqlx::query("ALTER TABLE console_fleet_mode RENAME TO unavailable_console_fleet")
            .execute(pool)
            .await
            .unwrap();
        let failed = login(&state, "replacement").await;
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(set_cookies(&failed).is_empty());
        assert!(body_string(failed)
            .await
            .contains("the console login mode could not be read"));
    }

    /// Enabled: the cookie carries only an opaque handle and the v1.4
    /// cookie is removed and ignored; bearer callers are unaffected; the
    /// session's CSRF token protects actions; sign-out ends the session.
    #[tokio::test]
    async fn session_login_issues_an_opaque_handle_and_signs_out() {
        let state = sessions_state(static_auth(), ConsoleSessionSettings::enabled()).await;
        let resp = login(&state, "m").await;
        let cookies = set_cookies(&resp);
        assert_eq!(cookies.len(), 2, "{cookies:?}");
        assert!(
            cookies[0].starts_with("__munarium_console=mcs1_"),
            "{cookies:?}"
        );
        assert!(cookies[0].ends_with("; HttpOnly; SameSite=Strict; Path=/admin"));
        assert!(
            cookies[1].starts_with("__munarium_admin=; Max-Age=0;"),
            "{cookies:?}"
        );
        let handle = cookie_set(&resp, SESSION_COOKIE).unwrap();
        assert_ne!(handle, "m");
        // The roles the v1.4 login refuses are still refused.
        assert!(cookie_set(&login(&state, "w").await, SESSION_COOKIE).is_none());
        assert!(cookie_set(&login(&state, "nope").await, SESSION_COOKIE).is_none());

        assert!(admitted(&state, &handle).await);
        // The v1.4 cookie is ignored once sessions are on.
        let resp = get_with_cookie(&state, "/admin", "__munarium_admin=m").await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        // Bearer callers (scripts, the view-only proxy) are unchanged.
        let resp = get(&state, "/admin/settings", Some("m"), false).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("Console fleet mode"), "{body}");
        assert!(
            body.contains("sessions (opaque handle; idle 1800 s"),
            "{body}"
        );
        assert!(!body.contains("/admin/logout"), "bearer: {body}");

        // The session's pages offer sign-out and pass the U14 checks.
        let (body, csrf) = page_csrf(&state, TOKEN_REVIEW, &handle).await;
        assert!(body.contains(r#"action="/admin/logout""#), "{body}");
        for path in ["/admin", "/admin/tokens/issue", "/admin/console-sessions"] {
            let body =
                body_string(get_with_cookie(&state, path, &session_cookie(&handle)).await).await;
            html_checks::assert_operable(path, &body);
            assert_classes_styled(path, &body);
            assert_status_cues_have_text(path, &body);
        }
        assert_ne!(
            csrf,
            csrf_for(&state, "m"),
            "bound to the session, not the token"
        );
        // A CSRF-protected action with the session's token, and without it.
        let resp = post_with_cookie(
            &state,
            "/admin/tokens/issue",
            &session_cookie(&handle),
            &token_confirmation(&body, &csrf_for(&state, "m")),
        )
        .await;
        assert!(body_string(resp).await.contains("stale form"));
        let resp = post_with_cookie(
            &state,
            "/admin/tokens/issue",
            &session_cookie(&handle),
            &token_confirmation(&body, &csrf),
        )
        .await;
        assert!(body_string(resp).await.contains("token minted"));

        // Sign-out needs the CSRF token, then ends the session and clears
        // the cookie.
        let resp =
            post_with_cookie(&state, "/admin/logout", &session_cookie(&handle), "_csrf=x").await;
        assert!(body_string(resp).await.contains("stale form"));
        assert!(admitted(&state, &handle).await);
        let resp = post_with_cookie(
            &state,
            "/admin/logout",
            &session_cookie(&handle),
            &format!("_csrf={csrf}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin/login");
        assert!(set_cookies(&resp)[0].starts_with("__munarium_console=; Max-Age=0;"));
        let resp = get_with_cookie(&state, "/admin", &session_cookie(&handle)).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert!(
            set_cookies(&resp)[0].starts_with("__munarium_console=; Max-Age=0;"),
            "a dead handle's cookie is cleared"
        );
        // A form rendered for the ended session is dead too.
        let resp = post_with_cookie(
            &state,
            "/admin/tokens/issue",
            &session_cookie(&handle),
            &token_confirmation(&body, &csrf),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    }

    /// With `MUNARIUM_CONSOLE_COOKIE_SECURE=true` the cookie satisfies the
    /// `__Host-` prefix, and only that cookie name is read.
    #[tokio::test]
    async fn the_secure_cookie_uses_the_host_prefix() {
        let settings = ConsoleSessionSettings {
            secure_cookie: true,
            ..ConsoleSessionSettings::enabled()
        };
        let state = sessions_state(static_auth(), settings).await;
        let resp = login(&state, "m").await;
        let handle = cookie_set(&resp, crate::console_sessions::SECURE_SESSION_COOKIE).unwrap();
        assert!(set_cookies(&resp)[0].ends_with("; HttpOnly; SameSite=Strict; Secure; Path=/"));
        let resp = get_with_cookie(
            &state,
            "/admin",
            &format!("__Host-munarium_console={handle}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            !admitted(&state, &handle).await,
            "the plain name is not read"
        );
    }

    /// Forged, tampered and malformed handles open nothing, and neither does
    /// a static token presented as a handle.
    #[tokio::test]
    async fn forged_and_tampered_handles_are_refused() {
        let state = sessions_state(static_auth(), ConsoleSessionSettings::enabled()).await;
        let handle = sign_in(&state, "m").await;
        assert!(admitted(&state, &handle).await);
        let last = handle.chars().last().unwrap();
        let flipped = format!(
            "{}{}",
            &handle[..handle.len() - 1],
            if last == '0' { '1' } else { '0' }
        );
        for bad in [
            flipped,
            format!("mcs1_{}", "0".repeat(64)),
            handle[..handle.len() - 1].to_string(),
            handle.to_uppercase(),
            "m".to_string(),
            crate::console_sessions::handle_digest(&handle),
        ] {
            assert!(!admitted(&state, &bad).await, "{bad}");
        }
        assert!(
            admitted(&state, &handle).await,
            "the real handle still works"
        );
    }

    /// Idle and absolute expiry on the memory store (an injected clock).
    #[tokio::test]
    async fn idle_and_absolute_expiry_on_the_memory_store() {
        let settings = ConsoleSessionSettings {
            idle_secs: 600,
            max_secs: 3600,
            ..ConsoleSessionSettings::enabled()
        };
        let state = sessions_state(static_auth(), settings).await;
        // Idle: each request restarts the idle clock; a gap ends it.
        let idle = sign_in(&state, "m").await;
        state.console.advance_clock(599);
        assert!(admitted(&state, &idle).await);
        state.console.advance_clock(599);
        assert!(admitted(&state, &idle).await);
        state.console.advance_clock(600);
        assert!(!admitted(&state, &idle).await);
        // Absolute: busy all the way, still ends at the lifetime.
        let busy = sign_in(&state, "m").await;
        for _ in 0..7 {
            state.console.advance_clock(500);
            assert!(admitted(&state, &busy).await);
        }
        state.console.advance_clock(100);
        assert!(!admitted(&state, &busy).await, "3600 s after sign-in");
        // The list shows both as expired, not live.
        let body =
            body_string(get(&state, "/admin/console-sessions", Some("m"), false).await).await;
        assert_eq!(body.matches(">expired</span>").count(), 2, "{body}");
    }

    /// The MCP page is tenant-scoped, so it shows no process-wide counter:
    /// those sum every tenant's MCP traffic on this replica. They are on the
    /// replica-scoped health page, labelled as covering all tenants.
    #[tokio::test]
    async fn replica_wide_mcp_counters_are_on_the_health_page_only() {
        let state = state(static_auth()).await;
        // Another tenant's traffic, as the process counters record it.
        state.metrics.inc_by(
            "munarium_mcp_audit_refusals_total",
            crate::metrics::labels(&[("reason", "store-error")]),
            7_301,
        );
        state.metrics.inc_by(
            "munarium_mcp_requests_total",
            crate::metrics::labels(&[("method", "tools/call"), ("outcome", "shed")]),
            7_302,
        );
        state
            .metrics
            .inc_by("munarium_interactions_dropped_total", String::new(), 7_303);
        let mcp = body_string(get(&state, "/admin/mcp", Some("m"), false).await).await;
        for leaked in [
            "7301",
            "7302",
            "7303",
            "audit admission refusals",
            "load shed at MCP entry",
        ] {
            assert!(!mcp.contains(leaked), "{leaked}: {mcp}");
        }
        assert!(mcp.contains(r#"href="/admin/health""#), "{mcp}");
        let health = body_string(get(&state, "/admin/health", Some("m"), false).await).await;
        assert!(health.contains("this replica, all tenants"), "{health}");
        for shown in ["7301", "7302", "7303"] {
            assert!(health.contains(shown), "{shown}: {health}");
        }
        for path in ["/admin/mcp", "/admin/health"] {
            let body = body_string(get(&state, path, Some("m"), false).await).await;
            html_checks::assert_operable(path, &body);
        }
    }

    /// The totals read a tenant's whole access history, so the MCP page links
    /// to them and never loads them, nor asks the browser to load them early.
    /// Its card shows no number and no store notice: nothing was read, and a
    /// zero would look like a measurement.
    #[tokio::test]
    async fn the_mcp_page_links_to_the_whole_table_totals_without_loading_them() {
        let state = state(static_auth()).await;
        for view_only in [false, true] {
            let resp = get(&state, "/admin/mcp", Some("m"), view_only).await;
            assert_eq!(resp.status(), StatusCode::OK);
            // A `Link` response header can ask the browser to load a page too.
            assert!(
                !resp.headers().contains_key(axum::http::header::LINK),
                "{:?}",
                resp.headers()
            );
            let body = body_string(resp).await;
            // The link below is the only place the page names the address.
            assert_eq!(body.matches("whole-table-reads").count(), 1, "{body}");
            for hint in ["prefetch", "preload", "prerender"] {
                assert!(!body.to_ascii_lowercase().contains(hint), "{hint}: {body}");
            }
            let (_, rest) = body
                .split_once("<h2>Whole-table evidence reads</h2>")
                .unwrap_or_else(|| panic!("the page has no whole-table card: {body}"));
            let card = rest.split(r#"<div class="card">"#).next().unwrap();
            assert!(
                card.contains(
                    r#"<a href="/admin/mcp/whole-table-reads">Load exact whole-table evidence read totals</a>"#
                ),
                "no link to the totals: {card}"
            );
            assert!(card.contains("not loaded on this page"), "{card}");
            assert!(
                !card.contains(r#"class="notice""#),
                "the totals ran: {card}"
            );
            assert!(
                !card.contains("<td>") && !card.contains(|c: char| c.is_ascii_digit()),
                "a number that was not read: {card}"
            );
        }
    }

    /// Without a readable store the separate whole-table totals page shows the
    /// whole-table card with the store notice and a return link. It shows no
    /// number, because a zero would read as a measurement.
    #[tokio::test]
    async fn the_mcp_page_shows_the_whole_table_card_and_no_number_without_a_store() {
        let state = state(static_auth()).await;
        for view_only in [false, true] {
            let resp = get(&state, mcp::WHOLE_TABLE_READS_PATH, Some("m"), view_only).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let body = body_string(resp).await;
            html_checks::assert_operable(mcp::WHOLE_TABLE_READS_PATH, &body);
            assert!(
                body.contains("<h1>MCP whole-table evidence reads</h1>"),
                "{body}"
            );
            assert!(
                body.contains(r#"<a href="/admin/mcp">Back to MCP</a>"#),
                "{body}"
            );
            let (_, rest) = body
                .split_once("<h2>Whole-table evidence reads</h2>")
                .unwrap_or_else(|| panic!("the page has no whole-table card: {body}"));
            let card = rest.split(r#"<div class="card">"#).next().unwrap();
            assert!(card.contains("needs the postgres store"), "{card}");
            assert!(!card.contains("<td>"), "a number without a store: {card}");
            assert!(
                !card.contains("<p>0</p>") && !card.contains("no recorded MCP call"),
                "a zero without a store: {card}"
            );
        }
    }

    /// The separate whole-table totals route is covered by the page harness
    /// (management and view roles) and by the memory-store structural and
    /// role-refusal inventory.
    #[test]
    fn whole_table_reads_route_is_in_page_harness_and_memory_pages() {
        let cases = page_harness::cases();
        for role in [page_harness::Role::Mgmt, page_harness::Role::View] {
            assert!(
                cases
                    .iter()
                    .any(|c| c.path == mcp::WHOLE_TABLE_READS_PATH && c.role == role),
                "missing page_harness case for {} in role {role:?}",
                mcp::WHOLE_TABLE_READS_PATH,
            );
        }
        assert!(
            memory_pages()
                .iter()
                .any(|p| p == mcp::WHOLE_TABLE_READS_PATH),
            "missing {} from memory_pages()",
            mcp::WHOLE_TABLE_READS_PATH,
        );
    }

    /// A self-reloading page's refresh (the build-job page's meta refresh)
    /// checks the session but does not restart its idle clock, so a page
    /// left open cannot keep an unattended session alive. The operator's own
    /// request for the same page still does.
    #[tokio::test]
    async fn a_page_refresh_does_not_keep_an_idle_session_alive() {
        let settings = ConsoleSessionSettings {
            idle_secs: 600,
            max_secs: 3600,
            ..ConsoleSessionSettings::enabled()
        };
        let state = sessions_state(static_auth(), settings).await;
        let page = "/admin/build-jobs/bjob-refresh";
        let refresh = refresh_url(page);
        assert_eq!(refresh, "/admin/build-jobs/bjob-refresh?refresh=1");

        let idle = sign_in(&state, "m").await;
        for _ in 0..2 {
            state.console.advance_clock(250);
            // Still live, so the refresh is served (the memory store has no
            // build jobs, so the page is the honest unavailable panel).
            let resp = get_with_cookie(&state, &refresh, &session_cookie(&idle)).await;
            assert_eq!(resp.status(), StatusCode::OK, "within the idle limit");
        }
        state.console.advance_clock(250);
        // 750 s since the last operator request, with only refreshes in
        // between: the session has idled out, and a refresh is refused too.
        assert!(!admitted(&state, &idle).await, "refreshes kept it alive");
        let resp = get_with_cookie(&state, &refresh, &session_cookie(&idle)).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);

        // The operator opening the same page is activity.
        let active = sign_in(&state, "m").await;
        state.console.advance_clock(500);
        let resp = get_with_cookie(&state, page, &session_cookie(&active)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        state.console.advance_clock(500);
        assert!(admitted(&state, &active).await);
    }

    /// Signing in again from a browser that holds a session signs the
    /// replaced session out, so it does not stay live and unseen until it
    /// expires. A cookie that names no live session does not stop a login.
    #[tokio::test]
    async fn signing_in_again_signs_out_the_replaced_session() {
        let state = sessions_state(static_auth(), ConsoleSessionSettings::enabled()).await;
        let first = sign_in(&state, "m").await;
        assert!(admitted(&state, &first).await);
        let relogin = |cookie: String| {
            let state = state.clone();
            async move {
                send(
                    &state,
                    axum::http::Request::post("/admin/login")
                        .header("cookie", cookie)
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(axum::body::Body::from("token=m"))
                        .unwrap(),
                )
                .await
            }
        };
        let resp = relogin(session_cookie(&first)).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let second = cookie_set(&resp, SESSION_COOKIE).expect("a new session");
        assert_ne!(second, first);
        assert!(!admitted(&state, &first).await, "the replaced session");
        assert!(admitted(&state, &second).await);
        let body =
            body_string(get(&state, "/admin/console-sessions", Some("m"), false).await).await;
        assert_eq!(body.matches(">signed out</span>").count(), 1, "{body}");
        assert_eq!(body.matches(">live</span>").count(), 1, "{body}");

        // A malformed or already ended handle does not stop the login.
        for stale in ["not-a-handle".to_string(), first.clone()] {
            let resp = relogin(session_cookie(&stale)).await;
            assert_eq!(resp.status(), StatusCode::SEE_OTHER);
            assert!(cookie_set(&resp, SESSION_COOKIE).is_some());
        }
        // A failed login signs nothing out.
        let resp = send(
            &state,
            axum::http::Request::post("/admin/login")
                .header("cookie", session_cookie(&second))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from("token=nope"))
                .unwrap(),
        )
        .await;
        assert!(body_string(resp).await.contains("invalid token"));
        assert!(admitted(&state, &second).await);
    }

    /// Console revocation behind review and typed confirmation (U4), on the
    /// memory store: another session is ended, refusals act on nothing, and
    /// a duplicate changes nothing. Another tenant cannot see the session.
    #[tokio::test]
    async fn session_revocation_is_reviewed_then_confirmed() {
        let auth = AuthMode::Static(vec![
            ("m".into(), "t".into(), crate::config::StaticRole::Mgmt),
            ("m2".into(), "t".into(), crate::config::StaticRole::Mgmt),
            ("mo".into(), "t2".into(), crate::config::StaticRole::Mgmt),
        ]);
        let state = sessions_state(auth, ConsoleSessionSettings::enabled()).await;
        let mine = sign_in(&state, "m").await;
        state.console.advance_clock(1);
        let theirs = sign_in(&state, "m2").await;
        let records = crate::console_sessions::list(&state, "t").await.unwrap();
        assert_eq!(records.len(), 2);
        let target = records
            .iter()
            .find(|r| r.created_at == records.iter().map(|r| r.created_at).max().unwrap())
            .unwrap()
            .session_id
            .clone();
        let (body, csrf) = page_csrf(&state, "/admin/console-sessions", &mine).await;
        assert!(body.contains(">this session</span>"), "{body}");
        assert!(
            body.contains(&format!(
                r#"aria-label="review revoking console session {target}""#
            )),
            "{body}"
        );
        let review = format!("/admin/console-sessions/{target}/revoke");
        let confirm = format!("{review}/confirm");
        let body =
            body_string(get_with_cookie(&state, &review, &session_cookie(&mine)).await).await;
        html_checks::assert_operable(&review, &body);
        assert_classes_styled(&review, &body);
        let plan = plan_in(&body).expect("plan");
        // The review is a read.
        assert!(admitted(&state, &theirs).await);
        let cookie = session_cookie(&mine);
        // Wrong typed id, missing CSRF, forged plan, view-only.
        let resp = post_with_cookie(
            &state,
            &confirm,
            &cookie,
            &format!("_csrf={csrf}&plan={plan}&confirm=cs-x"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let resp = post_with_cookie(
            &state,
            &confirm,
            &cookie,
            &format!("plan={plan}&confirm={target}"),
        )
        .await;
        assert!(body_string(resp).await.contains("stale form"));
        let resp = post_with_cookie(
            &state,
            &confirm,
            &cookie,
            &format!("_csrf={csrf}&plan={}&confirm={target}", "0".repeat(64)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let resp = send(
            &state,
            axum::http::Request::post(&confirm)
                .header("cookie", &cookie)
                .header(VIEW_ONLY_HEADER, "1")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(axum::body::Body::from(format!(
                    "_csrf={csrf}&plan={plan}&confirm={target}"
                )))
                .unwrap(),
        )
        .await;
        assert!(body_string(resp).await.contains("view-only passthrough"));
        // The plan is bound to the reviewing operator: the bearer's own
        // CSRF token and the session's plan do not match.
        let resp = post_form(
            &state,
            &confirm,
            "m",
            &format!(
                "_csrf={}&plan={plan}&confirm={target}",
                csrf_for(&state, "m")
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        // Another tenant sees nothing.
        let resp = get(&state, &review, Some("mo"), false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body =
            body_string(get(&state, "/admin/console-sessions", Some("mo"), false).await).await;
        assert!(!body.contains(&target), "{body}");
        assert!(admitted(&state, &theirs).await);

        let good = format!("_csrf={csrf}&plan={plan}&confirm={target}");
        let resp = post_with_cookie(&state, &confirm, &cookie, &good).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()["location"], "/admin/console-sessions");
        assert!(!admitted(&state, &theirs).await);
        assert!(admitted(&state, &mine).await);
        let resp = post_with_cookie(&state, &confirm, &cookie, &good).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert!(body_string(resp).await.contains("already ended"));
        let body = body_string(get_with_cookie(&state, &review, &cookie).await).await;
        assert!(
            body.contains("nothing to confirm") && plan_in(&body).is_none(),
            "{body}"
        );
        let body =
            body_string(get_with_cookie(&state, "/admin/console-sessions", &cookie).await).await;
        assert!(body.contains(">revoked</span>"), "{body}");

        let rows = audit_rows(&state, "t", "console-session.revoke").await;
        assert_eq!(rows.iter().filter(|r| r.outcome == "ok").count(), 1);
        for code in [
            "confirmation-mismatch",
            "csrf",
            "view-only",
            "stale-plan",
            "already-revoked",
        ] {
            assert!(
                rows.iter()
                    .any(|row| row.refusal_code.as_deref() == Some(code)),
                "missing refusal {code}"
            );
        }
    }

    // -- PostgreSQL: two replicas over one database -------------------------

    /// A fresh deployment environment, so a test's fleet mode and
    /// heartbeats are its own in the shared test database.
    fn test_fleet() -> String {
        format!("test-fleet-{}", uuid::Uuid::new_v4().simple())
    }

    /// A replica in deployment environment `fleet`, whose console fleet mode
    /// is left as it is (no row: legacy).
    async fn pg_replica_in(
        url: &str,
        fleet: &str,
        tokens: Vec<(String, String, crate::config::StaticRole)>,
        settings: ConsoleSessionSettings,
    ) -> Arc<AppState> {
        let mut cfg = test_config(AuthMode::Static(tokens));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url.to_string());
        let state = AppState::new_with_console(cfg, settings)
            .await
            .expect("state");
        state.fleet.set_environment(fleet);
        state
    }

    /// A replica in deployment environment `fleet`, whose console fleet mode
    /// is set to `enabled` (at its current epoch) if it is not already:
    /// the state after a completed cutover.
    async fn pg_replica(
        url: &str,
        fleet: &str,
        tokens: Vec<(String, String, crate::config::StaticRole)>,
        settings: ConsoleSessionSettings,
    ) -> Arc<AppState> {
        let state = pg_replica_in(url, fleet, tokens, settings).await;
        sqlx::query(
            "INSERT INTO console_fleet_mode (environment_id, mode, epoch, changed_by)
             VALUES ($1, 'enabled', 0, 'test')
             ON CONFLICT (environment_id) DO UPDATE SET mode = 'enabled'",
        )
        .bind(fleet)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
        state
    }

    async fn session_id_of(state: &AppState, tenant: &str, before: &[String]) -> String {
        crate::console_sessions::list(state, tenant)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.session_id)
            .find(|id| !before.contains(id))
            .expect("new session")
    }

    async fn session_ids(state: &AppState, tenant: &str) -> Vec<String> {
        crate::console_sessions::list(state, tenant)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.session_id)
            .collect()
    }

    /// LOGIN1-T2 in one process: two replicas (two `AppState`s, two pools)
    /// over one database. A session signed in on one replica works on the
    /// other, including a CSRF-protected action and a U4 review confirmed
    /// across replicas; sign-out and revocation on either are honoured by
    /// both; idle and absolute expiry hold on both, with the stricter
    /// replica setting winning; forged and tampered handles fail; another
    /// tenant sees nothing; and a rotated credential ends its sessions.
    #[tokio::test]
    async fn console_sessions_are_shared_and_revocable_across_replicas_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console sessions PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let fleet = test_fleet();
        let tenant = format!("console-u10-{}", uuid::Uuid::new_v4().simple());
        let other = format!("{tenant}-other");
        let tok =
            |t: &str, ten: &str, r: crate::config::StaticRole| (t.to_string(), ten.to_string(), r);
        let m = format!("m-{tenant}");
        let m2 = format!("m2-{tenant}");
        let mo = format!("mo-{tenant}");
        let tokens = vec![
            tok(&m, &tenant, crate::config::StaticRole::Mgmt),
            tok(&m2, &tenant, crate::config::StaticRole::Mgmt),
            tok(&mo, &other, crate::config::StaticRole::Mgmt),
        ];
        let enabled = ConsoleSessionSettings::enabled();
        let a = pg_replica(&url, &fleet, tokens.clone(), enabled).await;
        let b = pg_replica(&url, &fleet, tokens.clone(), enabled).await;
        assert_ne!(
            a.fleet.replica_id, b.fleet.replica_id,
            "two independent replicas"
        );

        // Signed in on A, used on B.
        let h = sign_in(&a, &m).await;
        assert!(admitted(&b, &h).await);
        let (review, csrf) = page_csrf(&a, TOKEN_REVIEW, &h).await;
        let resp = post_with_cookie(
            &b,
            "/admin/tokens/issue",
            &session_cookie(&h),
            &token_confirmation(&review, &csrf),
        )
        .await;
        let body = body_string(resp).await;
        assert!(
            body.contains("token minted"),
            "CSRF across replicas: {body}"
        );
        // A U4 review rendered on A confirms on B.
        let jti = issue(&a, &tenant, "bob").await;
        let review = format!("/admin/tokens/{jti}/revoke");
        let body = body_string(get_with_cookie(&a, &review, &session_cookie(&h)).await).await;
        let plan = plan_in(&body).expect("plan");
        let resp = post_with_cookie(
            &b,
            &format!("{review}/confirm"),
            &session_cookie(&h),
            &format!("_csrf={csrf}&plan={plan}&confirm={jti}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER, "plan across replicas");
        assert!(revoked_at(&a, &tenant, &jti).await.is_some());

        // Sign-out on A is refused on B.
        let resp = post_with_cookie(
            &a,
            "/admin/logout",
            &session_cookie(&h),
            &format!("_csrf={csrf}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert!(!admitted(&b, &h).await);
        assert!(!admitted(&a, &h).await);
        let reason: Option<String> = sqlx::query_scalar(
            "SELECT revoked_reason FROM console_sessions WHERE tenant_id = $1 AND revoked_at IS NOT NULL",
        )
        .bind(&tenant)
        .fetch_one(a.pg_pool().unwrap())
        .await
        .unwrap();
        assert_eq!(reason.as_deref(), Some("sign-out"));

        // Revocation on B is refused on A; the revoking session is unharmed.
        let before = session_ids(&a, &tenant).await;
        let victim = sign_in(&a, &m2).await;
        let victim_id = session_id_of(&a, &tenant, &before).await;
        let operator = sign_in(&b, &m).await;
        assert!(admitted(&a, &victim).await && admitted(&b, &operator).await);
        let review = format!("/admin/console-sessions/{victim_id}/revoke");
        let (body, csrf) = page_csrf(&b, &review, &operator).await;
        let plan = plan_in(&body).expect("plan");
        // Another tenant cannot see or revoke it.
        assert_eq!(
            get(&a, &review, Some(&mo), false).await.status(),
            StatusCode::NOT_FOUND
        );
        let resp = post_with_cookie(
            &b,
            &format!("{review}/confirm"),
            &session_cookie(&operator),
            &format!("_csrf={csrf}&plan={plan}&confirm={victim_id}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert!(!admitted(&a, &victim).await);
        assert!(!admitted(&b, &victim).await);
        assert!(admitted(&a, &operator).await);

        // Forged and tampered handles.
        let mut tampered = operator.clone();
        let flip = if tampered.ends_with('0') { "1" } else { "0" };
        tampered.replace_range(tampered.len() - 1.., flip);
        for bad in [tampered, format!("mcs1_{}", "f".repeat(64)), m.clone()] {
            assert!(!admitted(&a, &bad).await, "{bad}");
            assert!(!admitted(&b, &bad).await, "{bad}");
        }

        let pool = a.pg_pool().unwrap().clone();
        let age = |column: &'static str, secs: i64, handle: String| {
            let pool = pool.clone();
            async move {
                sqlx::query(&format!(
                    "UPDATE console_sessions SET {column} = {column} - make_interval(secs => $1::double precision)
                      WHERE handle_digest = $2"
                ))
                .bind(secs as f64)
                .bind(crate::console_sessions::handle_digest(&handle))
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        // Idle expiry, on both replicas.
        let idle = sign_in(&a, &m).await;
        age("last_seen_at", 1_790, idle.clone()).await;
        assert!(admitted(&b, &idle).await, "within the idle bound");
        age("last_seen_at", 1_801, idle.clone()).await;
        assert!(!admitted(&b, &idle).await);
        assert!(!admitted(&a, &idle).await);
        // Recorded absolute expiry, on both replicas, even when busy.
        let busy = sign_in(&b, &m).await;
        age("expires_at", 28_801, busy.clone()).await;
        assert!(!admitted(&a, &busy).await);
        assert!(!admitted(&b, &busy).await);
        // The stricter replica setting wins: a replica with a 600 s idle
        // bound and 900 s lifetime refuses what the default replicas accept.
        let strict = pg_replica(
            &url,
            &fleet,
            tokens.clone(),
            ConsoleSessionSettings {
                idle_secs: 600,
                max_secs: 900,
                ..enabled
            },
        )
        .await;
        let s1 = sign_in(&a, &m).await;
        age("last_seen_at", 700, s1.clone()).await;
        assert!(!admitted(&strict, &s1).await, "stricter idle");
        assert!(admitted(&a, &s1).await);
        let s2 = sign_in(&a, &m).await;
        age("created_at", 1_000, s2.clone()).await;
        assert!(!admitted(&strict, &s2).await, "stricter lifetime");
        assert!(admitted(&a, &s2).await);

        // Bound to the credential: a replica whose configuration no longer
        // has the token refuses its sessions; one that moved it to another
        // tenant or role does too.
        let rotated = pg_replica(
            &url,
            &fleet,
            vec![tok(&m2, &tenant, crate::config::StaticRole::Mgmt)],
            enabled,
        )
        .await;
        assert!(!admitted(&rotated, &s1).await);
        let moved = pg_replica(
            &url,
            &fleet,
            vec![tok(&m, &other, crate::config::StaticRole::Mgmt)],
            enabled,
        )
        .await;
        assert!(!admitted(&moved, &s1).await);
        let demoted = pg_replica(
            &url,
            &fleet,
            vec![tok(&m, &tenant, crate::config::StaticRole::Rw)],
            enabled,
        )
        .await;
        assert!(!admitted(&demoted, &s1).await);
        assert!(admitted(&a, &s1).await);

        // The handle is stored only as its digest.
        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM console_sessions WHERE handle_digest = $1 OR handle_digest = $2",
        )
        .bind(&s1)
        .bind(crate::console_sessions::handle_digest(&s1))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, 1);
        let leaked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM console_sessions
              WHERE tenant_id = $1 AND (credential_digest = $2 OR binding_secret LIKE '%' || $2 || '%')",
        )
        .bind(&tenant)
        .bind(&m)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leaked, 0, "the token is never stored");
    }

    /// The default login with two replicas and no session table in use: a
    /// review from one replica is confirmed on the other, for the browser
    /// cookie and for a bearer, and also after a replica has restarted.
    #[tokio::test]
    async fn default_login_forms_work_on_every_replica_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console forms PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let fleet = test_fleet();
        let tenant = format!("console-forms-{}", uuid::Uuid::new_v4().simple());
        let m = format!("m-{tenant}");
        let other = format!("m2-{tenant}");
        let role = crate::config::StaticRole::Mgmt;
        let tokens = vec![
            (m.clone(), tenant.clone(), role),
            (other.clone(), tenant.clone(), role),
        ];
        let replica = || {
            pg_replica_in(
                &url,
                &fleet,
                tokens.clone(),
                ConsoleSessionSettings::default(),
            )
        };
        let (a, b) = (replica().await, replica().await);

        let cookie = format!("__munarium_admin={m}");
        let review = body_string(get_with_cookie(&a, TOKEN_REVIEW, &cookie).await).await;
        let form = token_confirmation(&review, &csrf_in(&review).expect("csrf"));
        let issue_path = "/admin/tokens/issue";
        // The form stays bound to the credential that it was rendered for.
        let foreign = format!("__munarium_admin={other}");
        let body = body_string(post_with_cookie(&b, issue_path, &foreign, &form).await).await;
        assert!(!body.contains("token minted"), "{body}");
        let body = body_string(post_with_cookie(&b, issue_path, &cookie, &form).await).await;
        assert!(body.contains("token minted"), "cookie: {body}");

        let jti = issue(&a, &tenant, "bob").await;
        let review = format!("/admin/tokens/{jti}/revoke");
        let body = body_string(get(&a, &review, Some(&m), false).await).await;
        let (csrf, plan) = (csrf_in(&body).expect("csrf"), plan_in(&body).expect("plan"));
        drop((a, b));
        let restarted = replica().await;
        let resp = post_form(
            &restarted,
            &format!("{review}/confirm"),
            &m,
            &format!("_csrf={csrf}&plan={plan}&confirm={jti}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER, "bearer");
        assert!(revoked_at(&restarted, &tenant, &jti).await.is_some());
    }

    /// LOGIN1 with the feature off and after it was on: the v1.4 login works
    /// beside the table; a legacy replica ignores live handles (rollback),
    /// can still list and revoke them, and the documented fleet-wide
    /// rollback revocation keeps a re-enabled fleet from honouring them.
    /// Rows a week past expiry are pruned at the next sign-in.
    #[tokio::test]
    async fn the_v1_4_login_and_rollback_work_beside_sessions_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console rollback PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let fleet = test_fleet();
        let tenant = format!("console-login1-{}", uuid::Uuid::new_v4().simple());
        let m = format!("m-{tenant}");
        let tokens = vec![(m.clone(), tenant.clone(), crate::config::StaticRole::Mgmt)];
        let enabled = pg_replica(
            &url,
            &fleet,
            tokens.clone(),
            ConsoleSessionSettings::enabled(),
        )
        .await;
        let legacy = pg_replica(
            &url,
            &fleet,
            tokens.clone(),
            ConsoleSessionSettings::default(),
        )
        .await;

        // Off: the v1.4 login, cookie and all.
        let resp = login(&legacy, &m).await;
        assert_eq!(
            set_cookies(&resp),
            vec![format!(
                "__munarium_admin={m}; HttpOnly; SameSite=Strict; Path=/admin"
            )]
        );
        let v14 = format!("__munarium_admin={m}");
        assert_eq!(
            get_with_cookie(&legacy, "/admin", &v14).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            session_ids(&legacy, &tenant).await.len(),
            0,
            "no row for a v1.4 login"
        );
        // The enabled replica does not honour the v1.4 cookie.
        assert_eq!(
            get_with_cookie(&enabled, "/admin", &v14).await.status(),
            StatusCode::SEE_OTHER
        );

        // On, then switched off: the legacy replica ignores live handles.
        let first = sign_in(&enabled, &m).await;
        let second = sign_in(&enabled, &m).await;
        assert!(admitted(&enabled, &first).await);
        assert!(!admitted(&legacy, &first).await);
        assert_eq!(
            get_with_cookie(&legacy, "/admin", &v14).await.status(),
            StatusCode::OK
        );
        // The legacy replica lists them and can revoke one (per tenant).
        let ids = session_ids(&legacy, &tenant).await;
        assert_eq!(ids.len(), 2);
        let body =
            body_string(get(&legacy, "/admin/console-sessions", Some(&m), false).await).await;
        assert!(ids.iter().all(|id| body.contains(id.as_str())), "{body}");
        assert_eq!(body.matches(">live</span>").count(), 2, "{body}");
        let first_id = crate::console_sessions::list(&legacy, &tenant)
            .await
            .unwrap()
            .into_iter()
            .last()
            .unwrap()
            .session_id;
        let review = format!("/admin/console-sessions/{first_id}/revoke");
        let plan = plan_in(&body_string(get(&legacy, &review, Some(&m), false).await).await)
            .expect("plan");
        let resp = post_form(
            &legacy,
            &format!("{review}/confirm"),
            &m,
            &format!(
                "_csrf={}&plan={plan}&confirm={first_id}",
                csrf_for(&legacy, &m)
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        // Switched on again: the revoked handle stays dead; an unrevoked one
        // would be honoured again, which is why rollback ends with the
        // fleet-wide revocation (docs/design/console-sessions.md#rollback).
        let again = pg_replica(
            &url,
            &fleet,
            tokens.clone(),
            ConsoleSessionSettings::enabled(),
        )
        .await;
        assert!(!admitted(&again, &first).await);
        assert!(admitted(&again, &second).await);
        sqlx::query(
            "UPDATE console_sessions SET revoked_at = now(), revoked_reason = 'revoked'
              WHERE revoked_at IS NULL AND tenant_id = $1",
        )
        .bind(&tenant)
        .execute(again.pg_pool().unwrap())
        .await
        .unwrap();
        assert!(!admitted(&again, &second).await);

        // Pruning: a row more than seven days past its expiry is deleted at
        // the next sign-in; a recent one is kept.
        sqlx::query(
            "UPDATE console_sessions SET expires_at = now() - interval '8 days',
                    created_at = now() - interval '9 days'
              WHERE tenant_id = $1 AND session_id = $2",
        )
        .bind(&tenant)
        .bind(&first_id)
        .execute(again.pg_pool().unwrap())
        .await
        .unwrap();
        let _ = sign_in(&again, &m).await;
        let ids = session_ids(&again, &tenant).await;
        assert!(!ids.contains(&first_id), "pruned");
        assert_eq!(ids.len(), 2);
    }

    /// A legacy (rolled-back) replica labels each session by the lifetimes
    /// recorded at sign-in, not by the defaults: a session signed in under
    /// longer configured values, which a re-enabled fleet would honour, is
    /// listed as live so the operator is prompted to revoke it.
    #[tokio::test]
    async fn a_legacy_replica_lists_sessions_by_their_recorded_lifetimes_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!(
                "console legacy liveness PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset"
            );
            return;
        };
        let fleet = test_fleet();
        let tenant = format!("console-legacy-live-{}", uuid::Uuid::new_v4().simple());
        let m = format!("m-{tenant}");
        let tokens = vec![(m.clone(), tenant.clone(), crate::config::StaticRole::Mgmt)];
        let long = ConsoleSessionSettings {
            idle_secs: 7_200,
            max_secs: 86_400,
            ..ConsoleSessionSettings::enabled()
        };
        let enabled = pg_replica(&url, &fleet, tokens.clone(), long).await;
        let legacy = pg_replica(
            &url,
            &fleet,
            tokens.clone(),
            ConsoleSessionSettings::default(),
        )
        .await;
        let handle = sign_in(&enabled, &m).await;
        let age = |interval: &'static str| {
            let pool = enabled.pg_pool().unwrap().clone();
            let tenant = tenant.clone();
            async move {
                sqlx::query(&format!(
                    "UPDATE console_sessions SET last_seen_at = now() - interval '{interval}',
                            created_at = now() - interval '{interval}'
                      WHERE tenant_id = $1"
                ))
                .bind(&tenant)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        // An hour without a request: past the default idle (1800 s), within
        // the recorded one (7200 s) and the recorded absolute expiry.
        age("1 hour").await;
        let rows = crate::console_sessions::list(&legacy, &tenant)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].live, "{rows:?}");
        let body =
            body_string(get(&legacy, "/admin/console-sessions", Some(&m), false).await).await;
        assert_eq!(body.matches(">live</span>").count(), 1, "{body}");
        assert!(body.contains("recorded idle and absolute expiry"), "{body}");
        // ...and an enabled replica with those settings does honour it.
        assert!(admitted(&enabled, &handle).await);
        // Past the recorded idle it is expired everywhere.
        age("3 hours").await;
        let rows = crate::console_sessions::list(&legacy, &tenant)
            .await
            .unwrap();
        assert!(!rows[0].live, "{rows:?}");
        assert!(!admitted(&enabled, &handle).await);
    }

    /// A replica configured with `count` replicas in deployment environment
    /// `fleet`, with no fleet mode written (the default).
    async fn fleet_replica(
        url: &str,
        fleet: &str,
        tokens: Vec<(String, String, crate::config::StaticRole)>,
        settings: ConsoleSessionSettings,
        count: u32,
    ) -> Arc<AppState> {
        let mut cfg = test_config(AuthMode::Static(tokens));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url.to_string());
        cfg.source_store = SourceStoreConfig::Pg;
        cfg.replica_count = count;
        let state = AppState::new_with_console(cfg, settings)
            .await
            .expect("state");
        state.fleet.set_environment(fleet);
        state
    }

    /// LOGIN1 automated cutover and rollback, through the console: with no
    /// action the v1.4 login is served even where the setting allows
    /// sessions; `console-fleet enable` is refused while a live replica
    /// cannot serve sessions and succeeds once all can; a replica whose
    /// setting is legacy keeps the v1.4 login under an enabled fleet (the
    /// per-replica upper bound); switching back to legacy restores the v1.4
    /// login everywhere at once; and after re-enabling, every handle from the
    /// earlier epoch is refused on every replica while new sign-ins work.
    #[tokio::test]
    async fn the_fleet_mode_gates_sessions_and_a_new_epoch_refuses_old_handles_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console fleet PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let fleet = test_fleet();
        let tenant = format!("console-fleet-{}", uuid::Uuid::new_v4().simple());
        let m = format!("m-{tenant}");
        let tokens = vec![(m.clone(), tenant.clone(), crate::config::StaticRole::Mgmt)];
        let enabled = ConsoleSessionSettings::enabled();
        let a = fleet_replica(&url, &fleet, tokens.clone(), enabled, 2).await;
        let b = fleet_replica(&url, &fleet, tokens.clone(), enabled, 2).await;
        let legacy = fleet_replica(
            &url,
            &fleet,
            tokens.clone(),
            ConsoleSessionSettings::default(),
            2,
        )
        .await;
        let pool = a.pg_pool().unwrap().clone();
        let v14_cookie = vec![format!(
            "__munarium_admin={m}; HttpOnly; SameSite=Strict; Path=/admin"
        )];
        let v14 = format!("__munarium_admin={m}");

        // No action: the v1.4 login, exactly, although the setting allows
        // sessions. No session row is written.
        assert_eq!(set_cookies(&login(&a, &m).await), v14_cookie);
        assert_eq!(
            get_with_cookie(&a, "/admin", &v14).await.status(),
            StatusCode::OK
        );
        assert!(session_ids(&a, &tenant).await.is_empty());

        // The preflight: the legacy-configured replica is live and lacks the
        // capability, so enabling is refused and nothing changes.
        for r in [&a, &b, &legacy] {
            crate::replica_fleet::beat(r).await.unwrap();
        }
        let refused = crate::replica_fleet::enable(&pool, &fleet, 2, "op")
            .await
            .unwrap();
        assert!(
            matches!(
                refused,
                crate::replica_fleet::Change::Refused {
                    refusal: crate::replica_fleet::Refusal::ReplicaLacksConsoleSessions,
                    ..
                }
            ),
            "{refused:?}"
        );
        assert_eq!(set_cookies(&login(&a, &m).await), v14_cookie);
        // The legacy replica stops: all capable, two live as expected.
        crate::replica_fleet::sign_off(&legacy).await;
        assert!(matches!(
            crate::replica_fleet::enable(&pool, &fleet, 2, "op")
                .await
                .unwrap(),
            crate::replica_fleet::Change::Changed(_)
        ));

        // Enabled: sessions across replicas, the v1.4 cookie ignored.
        let first = sign_in(&a, &m).await;
        assert!(admitted(&b, &first).await);
        assert_eq!(
            get_with_cookie(&a, "/admin", &v14).await.status(),
            StatusCode::SEE_OTHER
        );
        // The upper bound: a replica whose setting is legacy keeps the v1.4
        // login and ignores handles, whatever the fleet mode.
        assert_eq!(set_cookies(&login(&legacy, &m).await), v14_cookie);
        assert!(!admitted(&legacy, &first).await);

        // Rolled back in one action: every replica serves the v1.4 login
        // from its next request, without a restart.
        assert!(matches!(
            crate::replica_fleet::disable(&pool, &fleet, "op")
                .await
                .unwrap(),
            crate::replica_fleet::Change::Changed(_)
        ));
        assert!(!admitted(&a, &first).await);
        assert!(!admitted(&b, &first).await);
        assert_eq!(set_cookies(&login(&b, &m).await), v14_cookie);
        assert_eq!(
            get_with_cookie(&b, "/admin", &v14).await.status(),
            StatusCode::OK
        );
        // The row is still unrevoked, but it is shown as ended by the
        // rollback, not live.
        let rows = crate::console_sessions::list(&a, &tenant).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].revoked_at.is_none());
        assert!(!rows[0].live && rows[0].superseded, "{rows:?}");
        let body = body_string(get(&a, "/admin/console-sessions", Some(&m), false).await).await;
        assert!(body.contains("ended by fleet rollback"), "{body}");
        assert!(body.contains("fleet mode is legacy at epoch 1"), "{body}");

        // Enabled again: the old handle is refused everywhere; a new sign-in
        // works on both replicas.
        crate::replica_fleet::beat(&a).await.unwrap();
        crate::replica_fleet::beat(&b).await.unwrap();
        match crate::replica_fleet::enable(&pool, &fleet, 2, "op")
            .await
            .unwrap()
        {
            crate::replica_fleet::Change::Changed(f) => assert_eq!(f.epoch, 1),
            other => panic!("{other:?}"),
        }
        assert!(!admitted(&a, &first).await);
        assert!(!admitted(&b, &first).await);
        let second = sign_in(&b, &m).await;
        assert!(admitted(&a, &second).await);
        let epoch: Option<i64> =
            sqlx::query_scalar("SELECT fleet_epoch FROM console_sessions WHERE handle_digest = $1")
                .bind(crate::console_sessions::handle_digest(&second))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(epoch, Some(1));
        let rows = crate::console_sessions::list(&a, &tenant).await.unwrap();
        assert_eq!(rows.iter().filter(|r| r.live).count(), 1);
        assert_eq!(rows.iter().filter(|r| r.superseded).count(), 1);
        // A row from before migration 0087 (no epoch) is never honoured.
        sqlx::query(
            "UPDATE console_sessions SET fleet_epoch = NULL, fleet_environment = NULL
              WHERE handle_digest = $1",
        )
        .bind(crate::console_sessions::handle_digest(&second))
        .execute(&pool)
        .await
        .unwrap();
        assert!(!admitted(&a, &second).await);
    }

    // -----------------------------------------------------------------------
    // U12: build-job progress from recorded events
    // -----------------------------------------------------------------------

    /// Against PostgreSQL: the job list and two job pages read the recorded
    /// rows. A running direct build shows its labelled progress with the
    /// total unknown and refreshes; a v1.4-claimed job whose oldest event was
    /// pruned says "older history pruned" and "history unavailable" and does
    /// not refresh. Another tenant's job is not found, and a malformed id
    /// reads nothing. Every page passes the U13/U14 checks. The seeded rows
    /// are never claimable: terminal, or running under an infinite lease.
    #[tokio::test]
    async fn build_job_pages_show_recorded_progress_and_history_on_postgres() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("console U12 PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("console-u12-{}", uuid::Uuid::new_v4().simple());
        let other = format!("{tenant}-other");
        let mut cfg = test_config(AuthMode::Static(vec![
            ("m".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("mo".into(), other.clone(), crate::config::StaticRole::Mgmt),
        ]));
        cfg.store = StoreKind::Postgres;
        cfg.database_url = Some(url);
        let state = AppState::new(cfg).await.expect("state");
        let pool = state.pg_pool().expect("pool").clone();
        for sql in [
            // A running direct build under a fenced claim, 2 sources done,
            // total not yet known.
            "INSERT INTO index_build_jobs
               (tenant_id, job_id, kind, scope_kind, scope_id, state, claimed_by,
                claimed_at, attempts, requested_by)
             VALUES ($1, 'bjob-u12-run', 'direct', 'collection', 'col-u12', 'running',
                     'builder-a', 'infinity', 1, 'api:rw')",
            "INSERT INTO index_build_job_runs (tenant_id, job_id, job_generation, node_id)
             VALUES ($1, 'bjob-u12-run', 1, 'builder-a')",
            "UPDATE index_build_jobs
                SET progress_phase = 'extracting', progress_units_done = 2,
                    progress_advanced_at = now()
              WHERE tenant_id = $1 AND job_id = 'bjob-u12-run'",
            // A job a v1.4 builder claimed and finished: no run record.
            "INSERT INTO index_build_jobs
               (tenant_id, job_id, kind, scope_kind, scope_id, state, requested_by)
             VALUES ($1, 'bjob-u12-v14', 'backfill', 'collection', 'col-u12', 'pending',
                     'api:rw')",
            "UPDATE index_build_jobs
                SET state = 'running', claimed_by = 'builder-v14', claimed_at = 'infinity',
                    attempts = 1
              WHERE tenant_id = $1 AND job_id = 'bjob-u12-v14'",
            "UPDATE index_build_jobs SET state = 'succeeded'
              WHERE tenant_id = $1 AND job_id = 'bjob-u12-v14'",
            // Retention pruned its oldest event.
            "DELETE FROM index_build_job_events
              WHERE tenant_id = $1 AND job_id = 'bjob-u12-v14' AND job_event_seq = 1",
        ] {
            sqlx::query(sql)
                .bind(&tenant)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }

        let list = body_string(get(&state, "/admin/build-jobs", Some("m"), false).await).await;
        assert!(
            list.contains(r#"href="/admin/build-jobs/bjob-u12-run""#),
            "{list}"
        );
        assert!(
            list.contains(r#"href="/admin/build-jobs/bjob-u12-v14""#),
            "{list}"
        );
        assert!(list.contains("mmctl datastore jobs list"), "{list}");

        let run =
            body_string(get(&state, "/admin/build-jobs/bjob-u12-run", Some("m"), false).await)
                .await;
        assert!(
            run.contains(
                r#"<meta http-equiv="refresh" content="5;url=/admin/build-jobs/bjob-u12-run?refresh=1">"#
            ),
            "{run}"
        );
        // The reload target serves the same page.
        let reloaded = body_string(
            get(
                &state,
                "/admin/build-jobs/bjob-u12-run?refresh=1",
                Some("m"),
                false,
            )
            .await,
        )
        .await;
        assert!(reloaded.contains("2 sources done"), "{reloaded}");
        assert!(run.contains("2 sources done"), "{run}");
        assert!(run.contains("total unknown"), "{run}");
        assert!(run.contains(">extracting</span>"), "{run}");
        assert!(!run.contains("history unavailable"), "{run}");
        assert!(!run.contains("older history pruned"), "{run}");
        assert!(
            run.contains("none: this job touched no index version"),
            "{run}"
        );
        assert!(
            run.contains("mmctl datastore jobs get bjob-u12-run"),
            "{run}"
        );

        let v14 =
            body_string(get(&state, "/admin/build-jobs/bjob-u12-v14", Some("m"), false).await)
                .await;
        assert!(!v14.contains("http-equiv"), "{v14}");
        assert!(v14.contains("older history pruned"), "{v14}");
        assert!(v14.contains("Events before #2 are no longer kept"), "{v14}");
        assert!(v14.contains("history unavailable"), "{v14}");
        assert!(!v14.contains("touched no index version"), "{v14}");
        assert!(v14.contains("no count recorded"), "{v14}");

        for path in [
            "/admin/build-jobs",
            "/admin/build-jobs/bjob-u12-run",
            "/admin/build-jobs/bjob-u12-v14",
        ] {
            for view_only in [false, true] {
                let body = body_string(get(&state, path, Some("m"), view_only).await).await;
                html_checks::assert_operable(path, &body);
                assert_classes_styled(path, &body);
                assert_status_cues_have_text(path, &body);
            }
        }

        // Tenant isolation: the other tenant neither lists nor reads it.
        let list = body_string(get(&state, "/admin/build-jobs", Some("mo"), false).await).await;
        assert!(!list.contains("bjob-u12"), "{list}");
        let resp = get(&state, "/admin/build-jobs/bjob-u12-run", Some("mo"), false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        assert!(!body.contains("builder-a"), "{body}");

        // A version ID may exist in several tenants. Show only the local
        // count, without exposing source IDs or the operator's pool.
        for (owner, deferred) in [
            (&tenant, serde_json::json!(["hidden-a", "hidden-b"])),
            (&other, serde_json::json!(["other-a"])),
        ] {
            sqlx::query(
                "INSERT INTO index_versions (tenant_id,id,shape_ref,manifest)
                 VALUES ($1,'version-u12','para',jsonb_build_object('deferred_sources',$2::jsonb))",
            )
            .bind(owner)
            .bind(deferred)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO index_version_job_commits
                (tenant_id,index_version_id,job_id,job_generation)
             VALUES ($1,'version-u12','bjob-u12-run',1)",
        )
        .bind(&tenant)
        .execute(&pool)
        .await
        .unwrap();
        let path = "/admin/build-jobs/bjob-u12-run";
        let skipped = body_string(get(&state, path, Some("m"), false).await).await;
        assert!(skipped.contains("2 deferred documents"), "{skipped}");
        assert!(
            skipped.contains("rebuild, verify and activate"),
            "{skipped}"
        );
        for private in [
            "hidden-a",
            "hidden-b",
            "other-a",
            "1 deferred document",
            "pool=",
        ] {
            assert!(!skipped.contains(private), "{skipped}");
        }
        assert_eq!(
            get(&state, path, Some("mo"), false).await.status(),
            StatusCode::NOT_FOUND
        );
        for (manifest, expected) in [
            (
                serde_json::json!({"deferred_sources": false}),
                "deferred count unavailable",
            ),
            (serde_json::json!({}), "0 deferred documents"),
        ] {
            sqlx::query(
                "UPDATE index_versions SET manifest=$2 WHERE tenant_id=$1 AND id='version-u12'",
            )
            .bind(&tenant)
            .bind(manifest)
            .execute(&pool)
            .await
            .unwrap();
            let html = body_string(get(&state, path, Some("m"), false).await).await;
            assert!(html.contains(expected), "{html}");
        }

        // A malformed id is refused before any read.
        let resp = get(&state, "/admin/build-jobs/a%20b", Some("m"), false).await;
        let body = body_string(resp).await;
        assert!(body.contains(r#"class="notice""#), "{body}");
        assert!(!body.contains("<h2>progress</h2>"), "{body}");

        sqlx::query(
            "UPDATE index_build_jobs SET state = 'cancelled'
              WHERE tenant_id = $1 AND state = 'running'",
        )
        .bind(&tenant)
        .execute(&pool)
        .await
        .unwrap();
    }

    // -----------------------------------------------------------------------
    // 1.6.0 unit S-01: foundations
    // -----------------------------------------------------------------------

    /// Each 1.6.0 page is served under its registered chrome and refuses
    /// callers without the management role.
    #[tokio::test]
    async fn planned_pages_serve_their_current_state_and_require_management_access() {
        let state = state(static_auth()).await;
        for href in PAGES_1_6 {
            // Inference left the placeholder state in S-14; its page cases
            // run in the harness and its PostgreSQL fixtures.
            if href.starts_with("/admin/inference") {
                continue;
            }
            let resp = get(&state, href, Some("m"), false).await;
            assert_eq!(resp.status(), StatusCode::OK, "{href}");
            let body = body_string(resp).await;
            if *href == "/admin/operators" {
                assert!(body.contains("<h2>Token sign-in</h2>"), "{href}: {body}");
            } else if *href == "/admin/settings" {
                assert!(body.contains("<h2>Transport</h2>"), "{href}");
            }
            let marker = match *href {
                "/admin/operators"
                | "/admin/settings"
                | "/admin/matrix/sources"
                | "/admin/matrix/document-sources"
                | "/admin/matrix/jobs"
                | "/admin/matrix/author" => "not-configured",
                _ => "not-yet-available",
            };
            if *href == "/admin/attention" {
                assert!(body.contains(r#"id="attention-h""#), "{href}: {body}");
            } else {
                assert!(
                    body.contains(&format!(r#"data-state="{marker}""#)),
                    "{href}: {body}"
                );
                assert_eq!(body.matches("data-state=").count(), 1, "{href}");
            }
            assert!(!body.contains("<script"), "{href}");
            html_checks::assert_operable(href, &body);
            assert_classes_styled(href, &body);
            assert_status_cues_have_text(href, &body);
            for who in [None, Some("w"), Some("nope")] {
                let resp = get(&state, href, who, false).await;
                assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{href} as {who:?}");
            }
        }
        let body = body_string(get(&state, "/admin/matrix", Some("m"), false).await).await;
        assert!(!body.contains("not-yet-available"), "{body}");
        // The group's first tab is the status page, labelled as such.
        assert!(
            body.contains(
                r#"<a href="/admin/matrix" class="active" aria-current="page">status</a>"#
            ),
            "{body}"
        );
        assert!(
            body.contains(r#"<a href="/admin/matrix/author">author</a>"#),
            "{body}"
        );
        // Providers moved to the inference group.
        let body = body_string(get(&state, "/admin/providers", Some("m"), false).await).await;
        assert!(
            body.contains(r#"<nav class="subnav" aria-label="inference pages">"#),
            "{body}"
        );
    }

    fn ctx_with(operator: Option<Operator>) -> AdminCtx {
        AdminCtx {
            tenant: TenantCtx {
                tenant_id: "t".into(),
                role: crate::config::ServerRole::Mgmt,
                disabled_mode: false,
            },
            view_only: false,
            csrf: "c".into(),
            binding: "b".into(),
            session: Some("s".into()),
            bootstrap: false,
            instance: "i".into(),
            store: "memory",
            operator,
            operator_token: Some(Secret::new("eyJ.secret-id-token.sig".into())),
        }
    }

    /// The operator token never prints: not through `Debug` on the token or
    /// on anything that holds it, and not on a page.
    #[test]
    fn the_operator_token_never_prints() {
        let secret = Secret::new("eyJ.secret-id-token.sig".into());
        assert_eq!(secret.expose(), "eyJ.secret-id-token.sig");
        assert_eq!(format!("{secret:?}"), "Secret(redacted)");
        assert_eq!(
            format!("{:?}", Some(secret.clone())),
            "Some(Secret(redacted))"
        );
        // No `Display` impl: the autoref probe picks the fallback.
        struct Probe<T>(std::marker::PhantomData<T>);
        trait NotDisplay {
            const DISPLAY: bool = false;
        }
        impl<T> NotDisplay for Probe<T> {}
        #[allow(dead_code)]
        impl<T: std::fmt::Display> Probe<T> {
            const DISPLAY: bool = true;
        }
        const { assert!(Probe::<String>::DISPLAY, "the probe detects Display") };
        const {
            assert!(
                !Probe::<Secret>::DISPLAY,
                "Secret must not implement Display"
            )
        };
        let admin = ctx_with(None);
        let page = page(&admin, "overview", "x", "", "").0;
        assert!(!page.contains("secret-id-token"), "{page}");
    }

    /// The header names the signed-in operator, escaped, when there is one,
    /// and the `view` role reads only.
    #[test]
    fn the_header_names_the_operator_and_view_reads_only() {
        let none = ctx_with(None);
        assert!(!none.read_only());
        let html = page_header(&none, "overview", "Overview", "");
        assert!(
            html.contains("tenant <code>t</code> · instance <code>i</code>"),
            "{html}"
        );
        let mut op = Operator {
            issuer: "https://issuer.example".into(),
            subject: "sub-1".into(),
            display: "Ada <L>".into(),
            role: ConsoleRole::Mgmt,
            sign_in: SignInKind::Proxy,
        };
        let html = page_header(&ctx_with(Some(op.clone())), "overview", "Overview", "");
        assert!(
            html.contains(r#"tenant <code>t</code> · operator <span class="id" title="sub-1">Ada &lt;L&gt;</span> · role mgmt · sign-in proxy · instance"#),
            "{html}"
        );
        assert!(!ctx_with(Some(op.clone())).read_only());
        op.role = ConsoleRole::View;
        let view = ctx_with(Some(op));
        assert!(view.read_only());
        assert_eq!(
            action(&view, "<form></form>".into()),
            r#"<span class="viewonly">your console role is view — actions need the mgmt role</span>"#
        );
        let nav = nav("overview", &view, false);
        assert!(
            nav.contains(r#"<span class="badge">view-only</span>"#),
            "{nav}"
        );
        assert!(nav.contains(r#"action="/admin/logout""#), "{nav}");
    }
}
