// SPDX-License-Identifier: Apache-2.0
//! The console page-test harness (1.6.0 unit S-18).
//!
//! A table of [`Case`]s: each names a console path, the role it is viewed
//! with, the listener transport Server is configured with, the condition
//! of the Matrix and inference stubs it talks to, and what the page must
//! show. [`run_case`] starts the router on the memory store with stub
//! services from `crate::test_support`, renders the page, and
//! [`page_failures`] applies every rule below to it. The harness reports
//! every failure of every case at once.
//!
//! Rules applied to every case:
//!
//! - the status code is the case's;
//! - the structural checks of `html_checks::assert_operable`: no
//!   `<script>`, no inline handler, every input labelled, every POST form
//!   carrying a non-empty CSRF token, one `h1`, focus order;
//! - every class has a rule in `charts::STYLE`;
//! - the page's `data-state` markers are exactly the expected set, and
//!   each is one of [`STATES`];
//! - no secret marker value appears: every secret the harness configures
//!   contains [`SECRET_MARKER`];
//! - every table with more than four columns has a `data-label` on every
//!   cell, so it can stack at phone width;
//! - every same-origin link is a served route, except links under the
//!   sign-in proxy's prefix ([`PROXY_PREFIX`]), which the proxy serves;
//! - a `view` page renders no action form, except the sign-out form
//!   ([`SIGN_OUT`]): signing out is allowed for `view`;
//! - the plaintext banner (`data-banner="plaintext"`) is present exactly
//!   when the listener is plaintext (`MUNARIUM_TLS=disabled`).
//!
//! A page registered in `NAV` without a case fails
//! [`tests::every_nav_page_has_harness_cases`].
//!
//! Some rules depend on work in other 1.6.0 units. Pages not yet built on
//! the shared state renderers declare [`Expect::Unmarked`]; a page whose
//! wide tables predate the `data-label` helper carries a
//! [`Waiver::WideTablesWithoutDataLabel`] naming the unit that removes it.
//! A waiver is a ratchet: once the page passes the rule, the waiver itself
//! is reported as a failure, so it cannot outlive its reason.

mod matrix;

use super::states::PROXY_PREFIX;
use super::{html_checks, NAV, VIEW_ONLY_HEADER};
use crate::charts;
use crate::config::AuthMode;
use crate::state::AppState;
use crate::test_support::certs::RunPki;
use crate::test_support::stubs::{self, Condition, Reply, Stub, Transport};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Arc;
use tower::ServiceExt;

/// The panel states of the page specification, as `data-state` values, and
/// `not-yet-available` for a page whose unit has not landed.
pub(super) const STATES: &[&str] = &[
    "ok",
    "empty",
    "not-configured",
    "not-supported",
    "unreachable",
    "refused",
    "error",
    "stale-sign-in",
    "not-yet-available",
];

/// Every secret the harness configures contains this string. The text is
/// ordinary so that no page has a reason to escape or reformat it.
pub(super) const SECRET_MARKER: &str = "s18secretmarker";
const MGMT_TOKEN: &str = "s18secretmarker-mgmt-token";
const RW_TOKEN: &str = "s18secretmarker-rw-token";
const TOKEN_SECRET: &str = "s18secretmarker-token-signing-secret";
const MATRIX_TOKEN: &str = "s18secretmarker-matrix-token";
const TENANT: &str = "t";

/// The attribute and value that mark the plaintext-listener banner.
pub(super) const BANNER: (&str, &str) = ("data-banner", "plaintext");

/// The sign-out route. A `view` session may sign out, so its POST form is
/// the one form a `view` page may carry.
const SIGN_OUT: &str = "/admin/logout";

/// The `data-state` marker of a page whose unit has not landed (S-01 stubs).
const NOT_YET: &[&str] = &["not-yet-available"];

/// Who views the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    /// A `mgmt` credential.
    Mgmt,
    /// The read-only console role. Until the `view` session role exists
    /// (S-06) this is a `mgmt` credential behind the view-only header,
    /// which renders the same pages without action forms.
    View,
    /// No credential: the sign-in pages.
    SignedOut,
}

/// Server's own listener, as `MUNARIUM_TLS` and
/// `MUNARIUM_CONSOLE_PUBLIC_URL` configure it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Listener {
    /// The 1.6.0 default: Server serves TLS.
    Tls,
    /// `MUNARIUM_TLS=disabled`, no public URL.
    Plaintext,
    /// `MUNARIUM_TLS=disabled` with an `https://` public URL: TLS ends at a
    /// load balancer in front of Server.
    PlaintextBehindHttps,
}

/// A peer service and the state it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Peer {
    /// Its address setting is unset.
    NotConfigured,
    /// A stub reached over this transport, in this condition.
    Stub(Transport, Condition),
}

/// The `data-state` markers a page must carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Expect {
    /// Exactly these distinct markers, no other.
    States(&'static [&'static str]),
    /// A page not yet built on the shared state renderers: no marker at
    /// all. The page's unit replaces this when it adopts them.
    Unmarked,
}

/// A rule a page is excused from until the named unit lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waiver {
    WideTablesWithoutDataLabel { removed_by: &'static str },
}

#[derive(Clone, Copy, Debug)]
enum LoginCase {
    Token,
    WrongToken,
    NonManagement,
    ProxySignedOut,
    ProxyInvalid,
    ProxyExpired,
    ProxyUnmapped,
    BreakGlass,
}

impl LoginCase {
    fn message(self) -> &'static str {
        match self {
            Self::Token => "token:tenant:mgmt",
            Self::WrongToken => "invalid token",
            Self::NonManagement => "not a management (mgmt) token",
            Self::ProxySignedOut => "sign in through your organization",
            Self::ProxyInvalid => "could not be verified",
            Self::ProxyExpired => "Your sign-in has expired",
            Self::ProxyUnmapped => "has no applicable access rule",
            Self::BreakGlass => "break-glass token sign-in",
        }
    }
}

/// One page, viewed one way, in one condition.
#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub path: &'static str,
    pub role: Role,
    pub listener: Listener,
    pub matrix: Peer,
    pub inference: Peer,
    pub status: u16,
    pub expect: Expect,
    matrix_empty: bool,
    pub waivers: &'static [Waiver],
    login: Option<LoginCase>,
}

impl Case {
    /// The defaults: `mgmt`, a TLS listener, no peers configured, 200, and
    /// no state marker.
    pub(super) const fn page(path: &'static str) -> Self {
        Case {
            path,
            role: Role::Mgmt,
            listener: Listener::Tls,
            matrix: Peer::NotConfigured,
            inference: Peer::NotConfigured,
            status: 200,
            expect: Expect::Unmarked,
            matrix_empty: false,
            waivers: &[],
            login: None,
        }
    }
    const fn login(mut self, login: LoginCase) -> Self {
        self.login = Some(login);
        self.role(Role::SignedOut)
    }

    pub(super) const fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }
    pub(super) const fn view(self) -> Self {
        self.role(Role::View)
    }
    pub(super) const fn listener(mut self, listener: Listener) -> Self {
        self.listener = listener;
        self
    }
    pub(super) const fn matrix(mut self, transport: Transport, condition: Condition) -> Self {
        self.matrix = Peer::Stub(transport, condition);
        self
    }
    pub(super) const fn inference(mut self, transport: Transport, condition: Condition) -> Self {
        self.inference = Peer::Stub(transport, condition);
        self
    }
    pub(super) const fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }
    pub(super) const fn expect(mut self, states: &'static [&'static str]) -> Self {
        self.expect = Expect::States(states);
        self
    }
    pub(super) const fn waive(mut self, waivers: &'static [Waiver]) -> Self {
        self.waivers = waivers;
        self
    }
    const fn matrix_empty(mut self) -> Self {
        self.matrix_empty = true;
        self
    }
    fn waived(&self, w: fn(&Waiver) -> bool) -> bool {
        self.waivers.iter().any(w)
    }
    fn label(&self) -> String {
        format!(
            "{} [{:?}, listener {:?}, matrix {:?}, inference {:?}, login {:?}]",
            self.path, self.role, self.listener, self.matrix, self.inference, self.login
        )
    }
}

/// Tables of more than four columns that predate the `data-label` helper:
/// the providers configuration table (`inventory.rs`), which the inference
/// pages replace, and the live-replica table on health (`monitoring.rs`),
/// which the settings unit reworks.
const PROVIDERS_TABLES: &[Waiver] = &[Waiver::WideTablesWithoutDataLabel { removed_by: "S-14" }];
const HEALTH_TABLES: &[Waiver] = &[Waiver::WideTablesWithoutDataLabel { removed_by: "S-16" }];

/// Every case. Page units add their pages' cases here: one per state the
/// page can be in, and a `view` case.
pub(super) fn cases() -> Vec<Case> {
    let mut cases = vec![
        // overview
        Case::page("/admin"),
        Case::page("/admin/attention").expect(NOT_YET),
        // traffic
        Case::page("/admin/traffic"),
        Case::page("/admin/endpoints"),
        Case::page("/admin/usage"),
        // retrieval
        Case::page("/admin/collections"),
        Case::page("/admin/storage"),
        Case::page("/admin/build-jobs"),
        Case::page("/admin/sessions"),
        // runbooks
        Case::page("/admin/runbooks"),
        Case::page("/admin/shapes/nope@9").status(404),
        // access and audit
        Case::page("/admin/tokens"),
        Case::page("/admin/tokens/issue"),
        Case::page("/admin/tokens/tok-x/revoke"),
        Case::page("/admin/runs/run-x/steps/0/approve"),
        Case::page("/admin/audit"),
        Case::page("/admin/findings"),
        Case::page("/admin/mcp"),
        Case::page("/admin/console-sessions"),
        Case::page("/admin/console-actions").expect(&["empty"]),
        Case::page("/admin/console-actions?from=bad")
            .status(400)
            .expect(&["error"]),
        Case::page("/admin/operators").expect(&["not-configured"]),
        Case::page("/admin/operators")
            .matrix(Transport::Tls, Condition::Healthy)
            .expect(&["ok"]),
        Case::page("/admin/operators")
            .matrix(Transport::Tls, Condition::Refusing)
            .expect(&["refused"]),
        // platform
        Case::page("/admin/providers").waive(PROVIDERS_TABLES),
        Case::page("/admin/health").waive(HEALTH_TABLES),
        Case::page("/admin/settings").expect(NOT_YET),
        // inference
        Case::page("/admin/inference").expect(&["not-configured"]),
        Case::page("/admin/inference/bindings").expect(&["not-configured"]),
        Case::page("/admin/inference/fixture").expect(&["not-configured"]),
        // matrix
        Case::page("/admin/matrix/journal").expect(NOT_YET),
        Case::page("/admin/matrix/verification").expect(NOT_YET),
        Case::page("/admin/matrix/mappings").expect(NOT_YET),
        Case::page("/admin/matrix/registry").expect(NOT_YET),
        Case::page("/admin/matrix/author").expect(NOT_YET),
        Case::page("/admin/providers")
            .inference(Transport::Tls, Condition::Healthy)
            .waive(PROVIDERS_TABLES),
        // sign-in
        Case::page("/admin/login").login(LoginCase::Token),
        Case::page("/admin/login")
            .login(LoginCase::Token)
            .listener(Listener::Plaintext),
        Case::page("/admin/login")
            .login(LoginCase::Token)
            .listener(Listener::PlaintextBehindHttps),
        Case::page("/admin/login").login(LoginCase::WrongToken),
        Case::page("/admin/login").login(LoginCase::NonManagement),
        Case::page("/admin/login")
            .login(LoginCase::ProxySignedOut)
            .status(401),
        Case::page("/admin/login")
            .login(LoginCase::ProxyInvalid)
            .status(401),
        Case::page("/admin/login")
            .login(LoginCase::ProxyExpired)
            .status(401)
            .expect(&["stale-sign-in"]),
        Case::page("/admin/login")
            .login(LoginCase::ProxyUnmapped)
            .status(403),
        Case::page("/admin/login?token=1").login(LoginCase::BreakGlass),
        Case::page("/admin").listener(Listener::Plaintext),
        Case::page("/admin").listener(Listener::PlaintextBehindHttps),
    ];
    cases.extend(matrix_cases());
    let mut cases = with_view_cases(cases);
    cases.extend([
        Case::page("/admin/tokens/issue").view(),
        Case::page("/admin/tokens/tok-x/revoke").view(),
    ]);
    cases
}

const MATRIX_PAGES: &[&str] = &[
    "/admin/matrix",
    "/admin/matrix/sources",
    "/admin/matrix/sources/orders",
    "/admin/matrix/document-sources?query_document=summary",
    "/admin/matrix/document-sources/invoices?item=sample-1",
    "/admin/matrix/jobs",
    "/admin/matrix/jobs/job-queued",
];

fn is_matrix_operations(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    path == "/admin/matrix"
        || ["sources", "document-sources", "jobs"].iter().any(|&name| {
            path.strip_prefix("/admin/matrix/").is_some_and(|suffix| {
                suffix == name
                    || suffix
                        .strip_prefix(name)
                        .is_some_and(|tail| tail.starts_with('/'))
            })
        })
}

fn matrix_cases() -> Vec<Case> {
    use Condition::*;
    use Transport::*;
    let mut cases = vec![Case::page("/admin/matrix/document-sources").expect(&["not-configured"])];
    for &path in MATRIX_PAGES {
        let status = path == "/admin/matrix";
        let case = Case::page(path);
        let healthy = case.matrix(Tls, Healthy).expect(if status {
            &["ok", "error"]
        } else if path.ends_with("/job-queued") {
            &["ok", "empty"]
        } else {
            &["ok"]
        });
        let empty = case.matrix(Tls, Healthy).matrix_empty().expect(if status {
            &["ok", "empty", "error"]
        } else if path.contains("/sources/orders")
            || path.contains("/document-sources/invoices")
            || path.ends_with("/job-queued")
        {
            &["ok", "empty"]
        } else {
            &["empty"]
        });
        let unreachable: &[&str] = if status {
            &["unreachable", "error"]
        } else {
            &["unreachable"]
        };
        cases.extend([
            case.expect(&["not-configured"]),
            healthy,
            healthy.view(),
            empty,
            case.matrix(Tls, OldVersion).expect(if status {
                &["ok", "not-supported"]
            } else {
                &["not-supported"]
            }),
            case.matrix(Tls, Refusing).expect(if status {
                &["ok", "refused", "error"]
            } else {
                &["refused"]
            }),
            case.matrix(Tls, Faulting)
                .expect(if status { &["ok", "error"] } else { &["error"] }),
            case.matrix(Tls, Unavailable).expect(unreachable),
            case.matrix(UntrustedCertificate, Healthy)
                .expect(unreachable),
        ]);
    }
    cases.extend(
        [NameMismatch, Expired, NotYetValid, PlaintextBehindHttps].map(|transport| {
            Case::page("/admin/matrix")
                .matrix(transport, Healthy)
                .expect(&["unreachable", "error"])
        }),
    );
    cases
}

/// Adds a `view` case for every NAV page that has a `mgmt` case. A NAV page
/// with no case of its own gets none, so the coverage test still finds it.
fn with_view_cases(mut cases: Vec<Case>) -> Vec<Case> {
    let view: Vec<Case> = NAV
        .iter()
        .flat_map(|g| g.pages.iter())
        .filter_map(|p| {
            cases
                .iter()
                .find(|c| c.path == p.href && c.role == Role::Mgmt)
                .map(|c| c.view())
        })
        .collect();
    cases.extend(view);
    cases
}

/// Build the same validated configuration used by the real listener.
fn listener_transport(listener: Listener) -> crate::listener_tls::Transport {
    crate::listener_tls::Transport::from_lookup(|name| match (listener, name) {
        (Listener::Tls, "MUNARIUM_TLS_CERT_FILE" | "MUNARIUM_TLS_KEY_FILE") => {
            Some("unused.pem".into())
        }
        (Listener::Plaintext | Listener::PlaintextBehindHttps, "MUNARIUM_TLS") => {
            Some("disabled".into())
        }
        (Listener::PlaintextBehindHttps, "MUNARIUM_CONSOLE_PUBLIC_URL") => {
            Some("https://console.example".into())
        }
        _ => None,
    })
    .unwrap()
}

fn auth() -> AuthMode {
    AuthMode::Static(vec![
        (MGMT_TOKEN.into(), TENANT.into(), "mgmt".into()),
        (RW_TOKEN.into(), TENANT.into(), "rw".into()),
    ])
}

/// What a case rendered, with the stubs it ran against still alive.
pub(super) struct Rendered {
    pub state: Arc<AppState>,
    pub status: u16,
    pub body: String,
    pub matrix: Option<Stub>,
    pub inference: Option<Stub>,
    _matrix_token_file: Option<tempfile::NamedTempFile>,
}

async fn start(pki: &RunPki, peer: Peer, matrix: bool) -> Option<Stub> {
    match peer {
        Peer::NotConfigured => None,
        Peer::Stub(t, c) if matrix => Some(stubs::matrix(pki, t, c).await),
        Peer::Stub(t, c) => Some(stubs::inference(pki, t, c).await),
    }
}

fn request(path: &str, role: Role) -> Request<Body> {
    let mut req = Request::get(path);
    if role != Role::SignedOut {
        req = req.header("authorization", format!("Bearer {MGMT_TOKEN}"));
    }
    if role == Role::View {
        req = req.header(VIEW_ONLY_HEADER, "1");
    }
    req.body(Body::empty()).unwrap()
}

async fn fetch(state: &Arc<AppState>, path: &str, role: Role) -> (u16, String) {
    render_request(state, request(path, role)).await
}

async fn render_request(state: &Arc<AppState>, request: Request<Body>) -> (u16, String) {
    let resp = crate::rest::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Start the stubs and the router for `case`, and render its page.
pub(super) async fn run_case(case: &Case, pki: &RunPki) -> Result<Rendered, String> {
    let matrix = start(pki, case.matrix, true).await;
    // The inference stub runs for the case; the pages that read inference
    // endpoints (S-13, S-14) register it as a provider in their cases.
    let inference = start(pki, case.inference, false).await;
    let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
    config.token_secret = Some(TOKEN_SECRET.into());
    config.instance_id = "s18-harness".into();
    config.matrix_base_url = matrix.as_ref().map(Stub::url);
    let matrix_token_file = if let (Some(stub), Peer::Stub(_, condition)) = (&matrix, case.matrix) {
        if is_matrix_operations(case.path) || case.path == "/admin/operators" {
            let token = self::matrix::configure(&mut config, pki, stub)?;
            self::matrix::replies(
                stub,
                condition,
                case.matrix_empty,
                is_matrix_operations(case.path),
                None,
            );
            Some(token)
        } else {
            None
        }
    } else {
        None
    };
    let proxy_case = matches!(
        case.login,
        Some(
            LoginCase::ProxySignedOut
                | LoginCase::ProxyInvalid
                | LoginCase::ProxyExpired
                | LoginCase::ProxyUnmapped
                | LoginCase::BreakGlass
        )
    );
    let issuer = if proxy_case {
        Some(crate::console_oidc::tests::Issuer::start().await)
    } else {
        None
    };
    let mapping = tempfile::tempdir().unwrap();
    let state = if let Some(issuer) = &issuer {
        let path = mapping.path().join("operators.yaml");
        std::fs::write(&path, super::tests::PROXY_TEST_MAPPING).unwrap();
        super::tests::proxy_test_state(issuer, config, &path, true).await
    } else {
        AppState::new(config)
            .await
            .map_err(|e| format!("{}: state: {e}", case.label()))?
    };
    state
        .console
        .configure_deployment(listener_transport(case.listener), false)
        .unwrap();
    let request = match case.login {
        Some(kind @ (LoginCase::WrongToken | LoginCase::NonManagement)) => {
            let token = match kind {
                LoginCase::NonManagement => RW_TOKEN,
                _ => "invalid-token",
            };
            Request::post(case.path)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(format!("token={token}")))
                .unwrap()
        }
        Some(
            kind @ (LoginCase::ProxyInvalid | LoginCase::ProxyExpired | LoginCase::ProxyUnmapped),
        ) => {
            let issuer = issuer.as_ref().unwrap();
            let mut claims = issuer.claims("unmapped");
            if matches!(kind, LoginCase::ProxyExpired) {
                claims["exp"] = serde_json::json!(1);
            }
            let token = issuer.sign(
                &claims,
                if matches!(kind, LoginCase::ProxyInvalid) {
                    "missing-key"
                } else {
                    "issuer-key"
                },
            );
            Request::get(case.path)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        }
        _ => request(case.path, case.role),
    };
    let (status, body) = render_request(&state, request).await;
    Ok(Rendered {
        state,
        status,
        body,
        matrix,
        inference,
        _matrix_token_file: matrix_token_file,
    })
}

/// The distinct `data-state` values on a page.
pub(super) fn state_markers(body: &str) -> BTreeSet<String> {
    html_checks::tags(body)
        .iter()
        .filter(|t| !t.closing)
        .filter_map(|t| t.attr("data-state").map(String::from))
        .collect()
}

/// Tables with more than four columns that have a `<td>` without a
/// `data-label`, as the byte offsets of their `<table>` tags.
pub(super) fn wide_tables_without_labels(body: &str) -> Vec<usize> {
    let tags = html_checks::tags(body);
    let mut bad = Vec::new();
    let mut i = 0;
    while i < tags.len() {
        let t = &tags[i];
        if t.closing || t.name != "table" {
            i += 1;
            continue;
        }
        let end = tags[i + 1..]
            .iter()
            .position(|t| t.closing && t.name == "table")
            .map_or(tags.len(), |p| i + 1 + p);
        let inner = &tags[i + 1..end];
        // Columns: the cells of the first row.
        let first_row_end = inner
            .iter()
            .position(|t| t.closing && t.name == "tr")
            .unwrap_or(inner.len());
        let columns = inner[..first_row_end]
            .iter()
            .filter(|t| !t.closing && (t.name == "th" || t.name == "td"))
            .count();
        let unlabelled = inner
            .iter()
            .any(|t| !t.closing && t.name == "td" && t.attr("data-label").is_none());
        if columns > 4 && unlabelled {
            bad.push(t.at);
        }
        i = end + 1;
    }
    bad
}

/// Forms a `view` page must not have: any POST form, and any GET form that
/// leads somewhere other than the page itself (an action's review page).
/// A filter form that reloads the same page is reading, not acting. The
/// sign-out POST to exactly [`SIGN_OUT`] is allowed: `view` may sign out.
fn action_forms(path: &str, body: &str) -> Vec<String> {
    let own = path.split('?').next().unwrap_or(path);
    html_checks::tags(body)
        .iter()
        .filter(|t| !t.closing && t.name == "form")
        .filter(|t| {
            let method = t.attr("method").unwrap_or("get").to_ascii_lowercase();
            let action = t.attr("action");
            let sign_out = method == "post" && action == Some(SIGN_OUT);
            !sign_out && (method != "get" || action.is_some_and(|a| a != own))
        })
        .map(|t| t.attr("action").unwrap_or("").to_string())
        .collect()
}

fn banners(body: &str) -> usize {
    html_checks::tags(body)
        .iter()
        .filter(|t| !t.closing && t.attr(BANNER.0) == Some(BANNER.1))
        .count()
}

/// Same-origin link targets: `<a href>` values starting with one `/`,
/// without their fragment.
pub(super) fn local_links(body: &str) -> BTreeSet<String> {
    html_checks::tags(body)
        .iter()
        .filter(|t| !t.closing && t.name == "a")
        .filter_map(|t| t.attr("href"))
        .filter(|h| h.starts_with('/') && !h.starts_with("//"))
        .map(|h| charts_unescape(h.split('#').next().unwrap_or(h)))
        .filter(|h| !h.is_empty())
        .collect()
}

/// The same-origin links the harness follows: every local link except
/// those under [`PROXY_PREFIX`], which the sign-in proxy in front of
/// Server serves and Server's router never does.
pub(super) fn followed_links(body: &str) -> BTreeSet<String> {
    local_links(body)
        .into_iter()
        .filter(|l| !l.starts_with(PROXY_PREFIX))
        .collect()
}

/// Attribute values are written through `charts::esc`; a link is requested
/// as the browser would, unescaped.
fn charts_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Whether a response says the route exists: anything but 405, and a 404
/// only when it is a rendered console page (a handler's "no such item"),
/// not the router's empty miss.
pub(super) fn is_served(status: u16, body: &str) -> bool {
    status != StatusCode::METHOD_NOT_ALLOWED.as_u16()
        && (status != StatusCode::NOT_FOUND.as_u16() || body.contains("<html"))
}

/// Every rule of the module documentation except links, which need the
/// router. Returns one line per failure.
pub(super) fn page_failures(case: &Case, status: u16, body: &str) -> Vec<String> {
    let label = case.label();
    let mut out = Vec::new();
    if status != case.status {
        out.push(format!(
            "{label}: status {status}, expected {}",
            case.status
        ));
    }
    let transport = listener_transport(case.listener);
    let origin = super::external_origin(Some(&transport));
    if let Err(e) = std::panic::catch_unwind(|| {
        html_checks::assert_operable_with_origin(case.path, body, origin)
    }) {
        let msg = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        out.push(format!("{label}: structure: {msg}"));
    }
    for class in html_checks::classes(body) {
        if !html_checks::styled(charts::STYLE, &class) {
            out.push(format!(
                "{label}: class {class:?} has no rule in charts::STYLE"
            ));
        }
    }
    let markers = state_markers(body);
    for m in &markers {
        if !STATES.contains(&m.as_str()) {
            out.push(format!("{label}: unknown state marker {m:?}"));
        }
    }
    let expected: BTreeSet<String> = match case.expect {
        Expect::States(s) => s.iter().map(|s| s.to_string()).collect(),
        Expect::Unmarked => BTreeSet::new(),
    };
    if markers != expected {
        out.push(format!(
            "{label}: state markers {markers:?}, expected {expected:?}"
        ));
    }
    if body.contains(SECRET_MARKER) {
        out.push(format!("{label}: a secret marker value is on the page"));
    }
    let unlabelled = wide_tables_without_labels(body);
    let waived = case.waived(|w| matches!(w, Waiver::WideTablesWithoutDataLabel { .. }));
    match (unlabelled.is_empty(), waived) {
        (false, false) => {
            for at in unlabelled {
                let head: String = body[at..].chars().take(160).collect();
                out.push(format!(
                    "{label}: a table of more than four columns without data-label cells: {head}"
                ));
            }
        }
        (true, true) => out.push(format!(
            "{label}: the wide-table waiver is no longer needed; remove it"
        )),
        _ => {}
    }
    if case.role == Role::View {
        let forms = action_forms(case.path, body);
        if !forms.is_empty() {
            out.push(format!("{label}: view renders action forms {forms:?}"));
        }
    }
    if let Some(login) = case.login {
        if !body.contains(login.message()) {
            out.push(format!("{label}: missing login copy {:?}", login.message()));
        }
    }
    let banner_copy = match case.listener {
        Listener::Tls => None,
        Listener::Plaintext => Some("This console is served without TLS"),
        Listener::PlaintextBehindHttps => Some("TLS terminated upstream"),
    };
    if let Some(copy) = banner_copy {
        if !body.contains(copy) {
            out.push(format!("{label}: missing banner copy {copy:?}"));
        }
    }
    let want_banner = usize::from(case.listener != Listener::Tls);
    let got_banner = banners(body);
    if got_banner != want_banner {
        out.push(format!(
            "{label}: {got_banner} plaintext banners, expected {want_banner}"
        ));
    }
    out
}

/// NAV pages that no case renders.
pub(super) fn uncovered<'a>(
    nav: impl IntoIterator<Item = &'a str>,
    cases: &[Case],
) -> Vec<&'a str> {
    nav.into_iter()
        .filter(|href| !cases.iter().any(|c| c.path == *href))
        .collect()
}

/// The same-origin links on a rendered page that its own case's router
/// does not serve. Each case is checked against the state it rendered in,
/// so a link that exists only under that case's configuration (a peer
/// configured, a stub running) is judged there. A signed-out page's links
/// are followed with a `mgmt` credential, as the operator would after
/// signing in.
pub(super) async fn link_failures(case: &Case, rendered: &Rendered) -> Vec<String> {
    let role = match case.role {
        Role::SignedOut => Role::Mgmt,
        r => r,
    };
    let mut out = Vec::new();
    for link in followed_links(&rendered.body) {
        let (status, body) = fetch(&rendered.state, &link, role).await;
        if !is_served(status, &body) {
            out.push(format!(
                "{}: link {link} is not a served route ({status})",
                case.label()
            ));
        }
    }
    out
}

/// Run every case; return every failure.
pub(super) async fn run_all(cases: &[Case]) -> Vec<String> {
    let pki = RunPki::generate();
    let mut failures = Vec::new();
    for case in cases {
        let rendered = match run_case(case, &pki).await {
            Ok(r) => r,
            Err(e) => {
                failures.push(e);
                continue;
            }
        };
        failures.extend(page_failures(case, rendered.status, &rendered.body));
        failures.extend(link_failures(case, &rendered).await);
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every page in every listed state passes every rule.
    #[tokio::test]
    async fn every_case_passes_every_rule() {
        let failures = run_all(&cases()).await;
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn operators_shows_matrix_identity_or_the_pinned_refusal_registry() {
        let pki = RunPki::generate();
        let operators = Case::page("/admin/operators");
        let healthy = operators.matrix(Transport::Tls, Condition::Healthy);
        let page = run_case(&healthy, &pki).await.unwrap();
        assert_eq!(state_markers(&page.body), BTreeSet::from(["ok".into()]));
        assert!(page.body.contains("matrix-harness-operator"));
        assert!(page.body.contains("<h2>Token sign-in</h2>"));
        assert!(page.matrix.unwrap().saw_value(MATRIX_TOKEN));

        let refused = operators.matrix(Transport::Tls, Condition::Refusing);
        let page = run_case(&refused, &pki).await.unwrap();
        assert_eq!(
            state_markers(&page.body),
            BTreeSet::from(["refused".into()])
        );
        let revision = munarium_core::matrix_pin::PUBLISHER_REVISION;
        assert!(page.body.contains(&format!(
            "https://github.com/iokaio/munarium-matrix/blob/{revision}/docs/errors.md"
        )));
        assert!(page.body.contains("Matrix refused this"));
        assert!(page.body.contains("<h2>Token sign-in</h2>"));
    }

    /// A page registered in `NAV` without harness cases fails.
    #[test]
    fn every_nav_page_has_harness_cases() {
        let nav: Vec<&str> = NAV
            .iter()
            .flat_map(|g| g.pages.iter().map(|p| p.href))
            .collect();
        let missing = uncovered(nav, &cases());
        assert!(
            missing.is_empty(),
            "NAV pages without page-harness cases: {missing:?}"
        );
        // The check itself: a page added to the navigation and not to the
        // table is reported.
        let with_new = ["/admin", "/admin/new-page"];
        assert_eq!(uncovered(with_new, &cases()), ["/admin/new-page"]);
        // Generated `view` cases never cover a NAV page that has no case
        // of its own.
        let without_mcp: Vec<Case> = cases()
            .into_iter()
            .filter(|c| c.path != "/admin/mcp")
            .collect();
        let regenerated = with_view_cases(
            without_mcp
                .into_iter()
                .filter(|c| c.role != Role::View)
                .collect(),
        );
        assert!(uncovered(["/admin/mcp"], &regenerated) == ["/admin/mcp"]);
    }

    /// The router's miss and a 405 are not served; a handler's rendered
    /// 404 is.
    #[tokio::test]
    async fn served_links_are_told_from_router_misses() {
        let pki = RunPki::generate();
        let r = run_case(&Case::page("/admin"), &pki).await.unwrap();
        let (status, body) = fetch(&r.state, "/admin/no-such-page", Role::Mgmt).await;
        assert!(!is_served(status, &body), "{status} {body}");
        let (status, body) = fetch(&r.state, "/admin/shapes/nope@9", Role::Mgmt).await;
        assert_eq!(status, 404);
        assert!(is_served(status, &body));
        let (status, body) = fetch(&r.state, "/admin/logout", Role::Mgmt).await;
        assert!(
            !is_served(status, &body),
            "GET on a POST-only route: {status}"
        );
        assert!(is_served(200, "<html>"));
    }

    /// Links are judged against the case's own state: the same rendered
    /// page passes or fails by whether that case's router serves the link.
    #[tokio::test]
    async fn links_are_checked_against_the_cases_own_state() {
        let pki = RunPki::generate();
        let case = Case::page("/admin");
        let mut r = run_case(&case, &pki).await.unwrap();
        r.body = r##"<html><body><a href="/admin/health">h</a></body></html>"##.into();
        assert!(link_failures(&case, &r).await.is_empty());
        r.body = r##"<html><body><a href="/admin/no-such-page">x</a></body></html>"##.into();
        let failures = link_failures(&case, &r).await;
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains("/admin/no-such-page"), "{failures:?}");
        // A signed-out page's links are followed as an operator.
        let login = Case::page("/admin/login").role(Role::SignedOut);
        r.body = r##"<html><body><a href="/admin/health">h</a></body></html>"##.into();
        assert!(link_failures(&login, &r).await.is_empty());
    }

    #[tokio::test]
    async fn plaintext_cases_render_the_configured_banner() {
        let pki = RunPki::generate();
        for listener in [Listener::Plaintext, Listener::PlaintextBehindHttps] {
            let case = Case::page("/admin").listener(listener);
            let rendered = run_case(&case, &pki).await.unwrap();
            assert!(page_failures(&case, rendered.status, &rendered.body).is_empty());
        }
    }

    #[tokio::test]
    async fn cases_start_the_stubs_they_name() {
        let pki = RunPki::generate();
        let case = Case::page("/admin/matrix")
            .matrix(Transport::NameMismatch, Condition::Refusing)
            .inference(Transport::Tls, Condition::Healthy);
        let r = run_case(&case, &pki).await.unwrap();
        let m = r.matrix.as_ref().expect("matrix stub");
        assert_eq!(m.transport(), Transport::NameMismatch);
        assert_eq!(
            r.state.config.matrix_base_url.as_deref(),
            Some(m.url().as_str())
        );
        assert!(r.inference.is_some());
        let r = run_case(&Case::page("/admin/matrix"), &pki).await.unwrap();
        assert!(r.matrix.is_none() && r.state.config.matrix_base_url.is_none());
    }

    const GOOD: &str = r##"<!doctype html><html lang="en"><head><title>t</title></head><body><a class="skip" href="#main">skip to content</a><nav aria-label="console"><a href="/admin">overview</a></nav><main id="main"><h1>T</h1><div class="card" data-state="empty"><p>No jobs yet.</p></div><table><tr><th>a</th><th>b</th><th>c</th><th>d</th><th>e</th></tr><tr><td data-label="a">1</td><td data-label="b">2</td><td data-label="c">3</td><td data-label="d">4</td><td data-label="e">5</td></tr></table><form class="action" method="post" action="/x"><input type="hidden" name="_csrf" value="c"><label>uid <input type="text" name="uid"></label><button type="submit">go</button></form></main></body></html>"##;

    fn good_case() -> Case {
        Case::page("/admin/x").expect(&["empty"])
    }

    /// Each rule refuses its violation, so a check that stopped looking
    /// fails here.
    #[test]
    fn each_rule_refuses_its_violation() {
        assert_eq!(page_failures(&good_case(), 200, GOOD), Vec::<String>::new());
        let tls = good_case();
        let view = good_case().view();
        let plaintext = good_case().listener(Listener::Plaintext);
        let banner = GOOD.replace(
            "<main id=\"main\">",
            r#"<main id="main"><div class="notice" data-banner="plaintext">This console is served without TLS</div>"#,
        );
        let waived = good_case().waive(HEALTH_TABLES);
        let cases: Vec<(&str, Case, u16, String)> = vec![
            ("status", tls, 500, GOOD.into()),
            (
                "script",
                tls,
                200,
                GOOD.replace("</main>", "<script>x()</script></main>"),
            ),
            (
                "unlabelled input",
                tls,
                200,
                GOOD.replace(
                    r#"<label>uid <input type="text" name="uid"></label>"#,
                    r#"<input type="text" name="uid">"#,
                ),
            ),
            (
                "missing csrf",
                tls,
                200,
                GOOD.replace(r#"<input type="hidden" name="_csrf" value="c">"#, ""),
            ),
            (
                "unstyled class",
                tls,
                200,
                GOOD.replace(r#"class="card""#, r#"class="card s18-unstyled""#),
            ),
            (
                "missing state",
                tls,
                200,
                GOOD.replace(r#" data-state="empty""#, ""),
            ),
            (
                "other state",
                tls,
                200,
                GOOD.replace(r#"data-state="empty""#, r#"data-state="error""#),
            ),
            (
                "extra state",
                tls,
                200,
                GOOD.replace("<table>", r#"<p data-state="refused">x</p><table>"#),
            ),
            (
                "unknown state",
                tls,
                200,
                GOOD.replace(r#"data-state="empty""#, r#"data-state="drifted""#),
            ),
            ("secret", tls, 200, GOOD.replace("No jobs yet.", MGMT_TOKEN)),
            (
                "wide table",
                tls,
                200,
                GOOD.replace(r#" data-label="c""#, ""),
            ),
            ("needless waiver", waived, 200, GOOD.into()),
            ("view with a post form", view, 200, GOOD.into()),
            ("banner missing", plaintext, 200, GOOD.into()),
            ("banner on tls", tls, 200, banner.clone()),
        ];
        for (rule, case, status, html) in cases {
            let failures = page_failures(&case, status, &html);
            assert!(!failures.is_empty(), "{rule} was not refused");
        }
        // And the passing counterparts of the conditional rules.
        assert!(page_failures(&plaintext, 200, &banner).is_empty());
        let narrow = GOOD
            .replace("<th>e</th>", "")
            .replace(r#"<td data-label="e">5</td>"#, "");
        assert!(page_failures(&tls, 200, &narrow.replace(" data-label=\"c\"", "")).is_empty());
        let filter = GOOD.replace(
            r#"<form class="action" method="post" action="/x"><input type="hidden" name="_csrf" value="c">"#,
            r#"<form class="action" method="get" action="/admin/x">"#,
        );
        assert!(
            page_failures(&view, 200, &filter).is_empty(),
            "a filter form is reading"
        );
        let review = filter.replace(r#"action="/admin/x""#, r#"action="/admin/x/1/revoke""#);
        assert!(
            !page_failures(&view, 200, &review).is_empty(),
            "a review form is acting"
        );
    }

    /// Only links under the proxy prefix are exempt from the served-route
    /// check; a look-alike path is still followed.
    #[tokio::test]
    async fn only_proxy_links_skip_the_served_route_check() {
        let body = format!(
            r##"<html><body><a href="{PROXY_PREFIX}start?rd=%2Fadmin">s</a><a href="/oauth2x/start">x</a><a href="/oauth2">y</a><a href="/admin/oauth2/start">z</a></body></html>"##
        );
        let followed: Vec<String> = followed_links(&body).into_iter().collect();
        assert_eq!(
            followed,
            ["/admin/oauth2/start", "/oauth2", "/oauth2x/start"]
        );
        // The stale sign-in link the state panel renders is under the prefix.
        assert!(super::super::states::stale_sign_in_href("/admin").starts_with(PROXY_PREFIX));
        // And end to end: the proxy link passes, the look-alikes fail.
        let pki = RunPki::generate();
        let case = Case::page("/admin");
        let mut r = run_case(&case, &pki).await.unwrap();
        r.body = body;
        let failures = link_failures(&case, &r).await;
        assert_eq!(failures.len(), 3, "{failures:?}");
        for link in ["/admin/oauth2/start", "/oauth2", "/oauth2x/start"] {
            let named = format!("link {link} is not a served route");
            assert!(failures.iter().any(|f| f.contains(&named)), "{failures:?}");
        }
        assert!(
            !failures
                .iter()
                .any(|f| f.contains(&format!("link {PROXY_PREFIX}"))),
            "{failures:?}"
        );
    }

    /// A `view` page may carry the sign-out form, and only that one.
    #[test]
    fn view_may_sign_out_and_nothing_else() {
        let view = good_case().view();
        let logout = |action: &str, method: &str| {
            GOOD.replace(
                r#"<form class="action" method="post" action="/x">"#,
                &format!(r#"<form class="action" method="{method}" action="{action}">"#),
            )
        };
        assert!(
            page_failures(&view, 200, &logout(SIGN_OUT, "post")).is_empty(),
            "signing out is allowed for view"
        );
        for (action, method) in [
            ("/admin/logout/x", "post"),
            ("/admin/logoutx", "post"),
            ("/admin/logout?next=/admin/tokens", "post"),
            ("/admin/tokens/issue", "post"),
        ] {
            assert!(
                !page_failures(&view, 200, &logout(action, method)).is_empty(),
                "{method} {action} is an action form"
            );
        }
    }

    #[test]
    fn local_links_are_same_origin_and_unescaped() {
        let body = r##"<html><body><a href="/admin/a?x=1&amp;y=2#top">a</a><a href="https://example.com/">b</a><a href="//evil/">c</a><a href="#main">d</a></body></html>"##;
        let links: Vec<String> = local_links(body).into_iter().collect();
        assert_eq!(links, ["/admin/a?x=1&y=2"]);
    }
}
