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

mod attention;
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
    ProxySessionRevoked,
    ProxySessionEnded,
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
            Self::ProxySessionRevoked => "<h2>Session revoked</h2>",
            Self::ProxySessionEnded => "<h2>Signed out</h2>",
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
    matrix_registry_data: bool,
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
            matrix_registry_data: false,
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
    const fn matrix_registry_data(mut self) -> Self {
        self.matrix_registry_data = true;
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
/// the providers configuration table (`inventory.rs`).
const PROVIDERS_TABLES: &[Waiver] = &[Waiver::WideTablesWithoutDataLabel { removed_by: "S-14" }];

/// Every case. Page units add their pages' cases here: one per state the
/// page can be in, and a `view` case.
pub(super) fn cases() -> Vec<Case> {
    let mut cases = vec![
        // overview
        Case::page("/admin").expect(&["not-configured"]),
        Case::page("/admin").view().expect(&["not-configured"]),
        Case::page("/admin")
            .matrix(Transport::Tls, Condition::Healthy)
            .expect(&["not-configured"]),
        Case::page("/admin")
            .matrix(Transport::Tls, Condition::Unavailable)
            .expect(&["not-configured"]),
        Case::page("/admin")
            .matrix(Transport::NameMismatch, Condition::Healthy)
            .expect(&["not-configured"]),
        Case::page("/admin/reviews").expect(&["empty"]),
        Case::page("/admin/evaluations").expect(&[]),
        Case::page("/admin/evaluations/new").expect(&[]),
        Case::page("/admin/evaluations/new?runbook=a@1").view().expect(&[]),
        Case::page("/admin/reviews?kind=finding").expect(&["ok"]),
        Case::page("/admin/reviews?kind=finding")
            .view()
            .expect(&["ok"]),
        Case::page("/admin/reviews/finding-1").expect(&["ok"]),
        Case::page("/admin/reviews/finding-1")
            .view()
            .expect(&["ok"]),
        Case::page("/admin/reviews/missing").status(404),
        Case::page("/admin/attention"),
        Case::page("/admin/attention").view(),
        Case::page("/admin/attention").matrix(Transport::Tls, Condition::Healthy),
        Case::page("/admin/attention").matrix(Transport::Tls, Condition::Refusing),
        Case::page("/admin/attention").matrix(Transport::Tls, Condition::OldVersion),
        Case::page("/admin/attention").matrix(Transport::UntrustedCertificate, Condition::Healthy),
        Case::page("/admin/attention")
            .listener(Listener::PlaintextBehindHttps)
            .matrix(Transport::Plaintext, Condition::Healthy),
        // traffic
        Case::page("/admin/traffic"),
        Case::page("/admin/endpoints"),
        Case::page("/admin/usage"),
        // retrieval
        Case::page("/admin/collections"),
        Case::page("/admin/collections/col-x/actions/activate-index?version=idx-x")
            .status(400)
            .expect(&["refused"]),
        Case::page("/admin/collections/col-x/actions/enroll")
            .status(400)
            .expect(&["refused"]),
        Case::page("/admin/collections/col-x/actions/rollback")
            .status(400)
            .expect(&["refused"]),
        Case::page("/admin/storage"),
        Case::page("/admin/build-jobs"),
        Case::page("/admin/sessions"),
        // runbooks
        Case::page("/admin/runbooks"),
        Case::page("/admin/shapes/nope@9").status(404),
        // access and audit
        Case::page("/admin/tokens"),
        Case::page("/admin/tokens/issue"),
        Case::page("/admin/tokens/issue?review=1&uid=operator-recipient&scope_query=1&scope_evidence_read=1"),
        Case::page("/admin/tokens/issue?review=1&uid=operator-recipient&scope_mgmt=1").status(422),
        Case::page("/admin/tokens/issue?review=1&uid=operator-recipient&scope_query=1").view(),
        Case::page("/admin/tokens/tok-x/revoke"),
        Case::page("/admin/runs/run-x/steps/0/approve"),
        Case::page("/admin/audit"),
        Case::page("/admin/audit?errors=1"),
        Case::page("/admin/findings"),
        Case::page("/admin/mcp"),
        Case::page("/admin/mcp/whole-table-reads"),
        Case::page("/admin/mcp/whole-table-reads").view(),
        Case::page("/admin/mcp/tool-sets").expect(&["ok"]),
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
        Case::page("/admin/health"),
        Case::page("/admin/settings?product=limits").expect(&["ok"]),
        Case::page("/admin/settings?product=limits").view().expect(&["ok"]),
        Case::page("/admin/settings").expect(&["not-configured"]),
        Case::page("/admin/settings?product=matrix").expect(&["not-configured"]),
        Case::page("/admin/settings?product=matrix")
            .matrix(Tls, Healthy)
            .expect(&["ok"]),
        Case::page("/admin/settings?product=matrix")
            .matrix(Tls, OldVersion)
            .expect(&["not-supported"]),
        Case::page("/admin/settings?product=matrix")
            .matrix(Tls, Refusing)
            .expect(&["refused"]),
        Case::page("/admin/settings?product=matrix")
            .matrix(Tls, Faulting)
            .expect(&["error"]),
        Case::page("/admin/settings?product=matrix")
            .matrix(Tls, Unavailable)
            .expect(&["unreachable"]),
        Case::page("/admin/settings?product=matrix")
            .matrix(UntrustedCertificate, Healthy)
            .expect(&["unreachable"]),
        Case::page("/admin/settings?product=inference").expect(&["not-configured"]),
        Case::page("/admin/settings?product=inference")
            .view()
            .expect(&["not-configured"]),
        // inference
        Case::page("/admin/inference").expect(&["not-configured"]),
        Case::page("/admin/inference/bindings").expect(&["not-configured"]),
        Case::page("/admin/inference/fixture").expect(&["not-configured"]),
        // matrix
        Case::page("/admin/matrix/author").expect(&["not-configured"]),
        Case::page("/admin/matrix/author/apply"),
        Case::page("/admin/matrix/author")
            .matrix(Tls, Healthy)
            .expect(&["ok"]),
        Case::page("/admin/matrix/author")
            .matrix(Tls, Healthy)
            .matrix_empty()
            .expect(&["empty"]),
        Case::page("/admin/matrix/author")
            .matrix(Tls, Faulting)
            .expect(&["error"]),
        Case::page("/admin/matrix/author")
            .matrix(Tls, OldVersion)
            .expect(&["not-supported"]),
        Case::page("/admin/matrix/author")
            .matrix(Tls, Refusing)
            .expect(&["refused"]),
        Case::page("/admin/matrix/author")
            .matrix(Tls, Unavailable)
            .expect(&["unreachable"]),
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
        Case::page("/admin/operators")
            .login(LoginCase::ProxySessionRevoked)
            .status(401)
            .listener(Listener::PlaintextBehindHttps),
        Case::page("/admin")
            .login(LoginCase::ProxySessionEnded)
            .status(401),
        Case::page("/admin/login?token=1").login(LoginCase::BreakGlass),
        Case::page("/admin")
            .listener(Listener::Plaintext)
            .expect(&["not-configured"]),
        Case::page("/admin")
            .listener(Listener::PlaintextBehindHttps)
            .expect(&["not-configured"]),
    ];
    cases.extend(matrix_cases());
    let mut cases = with_view_cases(cases);
    use Condition::*;
    use Transport::*;
    for &path in MATRIX_REGISTRY_PAGES {
        let case = Case::page(path);
        let empty = match path {
            "/admin/matrix/mappings/sample" => case.matrix(Tls, Healthy).expect(&["ok", "empty"]),
            "/admin/matrix/registry/contracts/sample" => {
                case.matrix(Tls, Healthy).status(404).expect(&["error"])
            }
            _ => case.matrix(Tls, Healthy).expect(&["empty"]),
        };
        cases.extend([
            case.expect(&["not-configured"]),
            case.matrix(Tls, OldVersion).expect(&["not-supported"]),
            case.matrix(Tls, Refusing).expect(&["refused"]),
            case.matrix(Tls, Faulting).expect(&["error"]),
            case.matrix(UntrustedCertificate, Healthy)
                .expect(&["unreachable"]),
            empty,
            case.matrix(Tls, Healthy)
                .matrix_registry_data()
                .expect(&["ok"]),
            case.matrix(Tls, Healthy)
                .matrix_registry_data()
                .view()
                .expect(&["ok"]),
        ]);
    }
    cases.push(
        Case::page("/admin/matrix/journal?refusals=invalid")
            .status(400)
            .expect(&["error"]),
    );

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

const MATRIX_REGISTRY_PAGES: &[&str] = &[
    "/admin/matrix/journal",
    "/admin/matrix/verification",
    "/admin/matrix/mappings",
    "/admin/matrix/mappings/sample",
    "/admin/matrix/registry",
    "/admin/matrix/registry/contracts/sample",
];

fn is_matrix_registry(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    MATRIX_REGISTRY_PAGES.contains(&path)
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
        (
            MGMT_TOKEN.into(),
            TENANT.into(),
            crate::config::StaticRole::Mgmt,
        ),
        (
            RW_TOKEN.into(),
            TENANT.into(),
            crate::config::StaticRole::Rw,
        ),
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
        let operations = is_matrix_operations(case.path);
        let registry = is_matrix_registry(case.path);
        let settings = case.path.starts_with("/admin/settings");
        let author = case.path.starts_with("/admin/matrix/author");
        let attention = matches!(case.path, "/admin" | "/admin/attention");
        if operations
            || registry
            || settings
            || author
            || attention
            || case.path == "/admin/operators"
        {
            let token = self::matrix::configure(&mut config, pki, stub)?;
            self::matrix::replies(
                stub,
                condition,
                case.matrix_empty,
                operations || attention,
                None,
            );
            if author && matches!(condition, Condition::Healthy | Condition::Faulting) {
                self::matrix::author_fixtures(stub, case.matrix_empty);
                if condition == Condition::Faulting {
                    stub.set(
                        "GET",
                        "/v1/datasources",
                        Reply::Json(500, serde_json::json!({})),
                    );
                }
            }
            if registry && condition == Condition::Healthy {
                registry_fixtures(stub, case.matrix_registry_data);
            }
            if settings && condition == Condition::Healthy {
                stub.set(
                    "GET", "/v1/config/effective", Reply::Json(200, serde_json::json!({
                        "settings": [
                            {"name": "TLS", "class": "deploy", "value": "disabled", "source": "environment"},
                            {"name": "OUTBOUND_TLS", "class": "deploy", "value": "optional", "source": "environment"},
                            {"name": "TLS_CERT_FILE", "class": "file", "value": "/matrix/cert.pem", "source": "environment", "detail": "present"},
                            {"name": "TLS_KEY_FILE", "class": "file", "value": "/matrix/key.pem", "source": "environment", "detail": "absent"},
                            {"name": "CA_BUNDLE_FILE", "class": "file", "value": "/matrix/ca.pem", "source": "environment", "detail": SECRET_MARKER},
                            {"name": "DATABASE_URL", "class": "secret", "value": SECRET_MARKER, "source": "environment", "default": SECRET_MARKER}
                        ],
                        "secret_references": [], "ambient_credentials": [], "warnings": []
                    })),
                );
            }
            if attention && condition == Condition::Healthy {
                let (listener, outbound) = if stub.transport() == Transport::Plaintext {
                    ("disabled", "optional")
                } else {
                    ("enabled", "required")
                };
                stub.set("GET", "/v1/config/effective", Reply::Json(200, serde_json::json!({
                    "settings": [
                        {"name": "TLS", "class": "deploy", "value": listener, "source": "environment"},
                        {"name": "OUTBOUND_TLS", "class": "deploy", "value": outbound, "source": "environment"}
                    ],
                    "secret_references": [], "ambient_credentials": [], "warnings": []
                })));
                stub.set_query(
                    "GET",
                    "/v1/document-denials",
                    "after=denial-1",
                    Reply::Json(200, serde_json::json!({"events": []})),
                );
            }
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
                | LoginCase::ProxySessionRevoked
                | LoginCase::ProxySessionEnded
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
    if case.path.starts_with("/admin/reviews") && case.path.contains("finding") {
        let store = state.store_for(TENANT).await.map_err(|e| e.to_string())?;
        let version = store
            .create_version(None, None)
            .await
            .map_err(|e| e.to_string())?;
        store
            .record_findings(
                &version,
                0,
                &[munarium_core::types::GateFinding {
                    rule_id: "gate.test".into(),
                    severity: munarium_core::types::Severity::Warn,
                    message: "review <sample>".into(),
                    scope_path: None,
                    detail: None,
                }],
            )
            .await
            .map_err(|e| e.to_string())?;
    }
    let request = match case.login {
        Some(kind @ (LoginCase::ProxySessionRevoked | LoginCase::ProxySessionEnded)) => {
            use crate::console_sessions::{self, SessionCreation};
            let issuer = issuer.as_ref().unwrap();
            let claims = issuer.claims("alice");
            let token = issuer.sign(&claims, "issuer-key");
            let proxy = state.console.proxy.as_ref().unwrap();
            let claims = proxy.verifier.verify(&token).await.unwrap();
            let (tenant, operator) = proxy.mapping.resolve(&claims, None).await.unwrap();
            let id = console_sessions::new_session_id();
            let reentry = console_sessions::proxy_reentry(&state, &tenant, &operator)
                .await
                .unwrap()
                .unwrap();
            let SessionCreation::Created(handle) = console_sessions::create_proxy(
                &state,
                &tenant,
                &operator,
                Some(&reentry.nonce),
                id.clone(),
            )
            .await
            .unwrap() else {
                panic!("could not seed proxy session");
            };
            if matches!(kind, LoginCase::ProxySessionEnded) {
                assert!(console_sessions::sign_out(&state, &handle)
                    .await
                    .unwrap()
                    .is_some());
            } else {
                assert!(
                    console_sessions::revoke_if_unrevoked(&state, &tenant.tenant_id, &id)
                        .await
                        .unwrap()
                );
            }
            Request::get(case.path)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        }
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

const REQUEST_ID: &str = "11111111-1111-4111-8111-111111111111";
const MATRIX_TIME: &str = "2026-12-08T12:00:00Z";

fn registry_fixtures(stub: &Stub, populated: bool) {
    use serde_json::json;
    let set = |path: &str, body| stub.set("GET", path, Reply::Json(200, body));
    for (path, kind) in [
        ("datasources", "DataSource"),
        ("document-sources", "DocumentSource"),
        ("contracts", "QueryContract"),
        ("query-documents", "QueryDocument"),
        ("metricviews", "MetricView"),
        ("dataviews", "DataView"),
        ("mappings", "ClaimMapping"),
    ] {
        let mut assets = Vec::new();
        if populated {
            assets.push(json!({"asset_ref":"sample@2","name":"sample","version":2,"kind":kind,"created_at":MATRIX_TIME}));
        }
        if populated {
            assets.push(json!({"asset_ref":"sample@1","name":"sample","version":1,"kind":kind,"created_at":MATRIX_TIME}));
        }
        set(&format!("/v1/{path}"), json!({"assets":assets}));
    }
    stub.set(
        "GET",
        "/v1/mappings/sample",
        Reply::Yaml("mode: shadow\n".into()),
    );
    stub.set(
        "GET",
        "/v1/contracts/sample@2",
        Reply::Yaml("text: <em>new</em>\n".into()),
    );
    stub.set(
        "GET",
        "/v1/contracts/sample@1",
        Reply::Yaml("text: previous\n".into()),
    );
    let drift = if populated {
        vec![json!({"asset_ref":"sample@2","applied_at":MATRIX_TIME})]
    } else {
        vec![]
    };
    set("/v1/reports/drift", json!({"assets":drift}));
    let verification = if populated {
        vec![json!({
            "kind":"QueryContract", "name":"sample", "fingerprint":"0123456789abcdef0123456789abcdef",
            "passed":2,"failed":0,"verified_at":MATRIX_TIME
        })]
    } else {
        vec![]
    };
    set(
        "/v1/reports/verifications",
        json!({"verifications":verification}),
    );
    let mut journal = json!({"entries":[]});
    if populated {
        journal = json!({"entries":[{
            "id":"jrn-11111111111111111111111111111111", "kind":"apply", "tenant":TENANT,
            "asset_ref":"sample@2", "request_id":REQUEST_ID, "actor_display":"<em>operator</em>",
            "via":"server-console", "outcome":"refused", "refusal_code":"fixture", "duration_ms":41,
            "created_at":MATRIX_TIME
        }],"next_before":"42.jrn-11111111111111111111111111111111"});
    }
    set("/v1/journal", journal);
    set(
        "/v1/mappings/sample/promotion",
        json!({
            "mapping":"sample","mode":"shadow","promoted":false,"authority_scopes":0
        }),
    );
    let runs = if populated {
        vec![json!({
            "run_id":"run-1","state":"ok","observations":12,"ambiguous":0,"nonconforming":0,
            "identity_precision":1.0,"value_conformance":1.0,"identity_margin":0.05,"value_margin":0.01,"would_pass":true
        })]
    } else {
        vec![]
    };
    set(
        "/v1/mappings/sample/gate-history",
        json!({
            "mapping":"sample","min_identity_precision":0.95,"min_value_conformance":0.99,
            "runs":runs,"passing":usize::from(populated)
        }),
    );
    let first_jobs = if populated {
        json!({"jobs":[mapping_job("unrelated-job", "another-mapping")],"next_cursor":"42.unrelated-job"})
    } else {
        json!({"jobs":[]})
    };
    stub.set(
        "GET",
        "/v1/jobs",
        Reply::problem(400, "unexpected_query", "Unexpected mapping jobs query"),
    );
    stub.set_query(
        "GET",
        "/v1/jobs",
        "queue=reconcile&kind=mapping&limit=50",
        Reply::Json(200, first_jobs),
    );
    stub.set_query(
        "GET",
        "/v1/jobs",
        "queue=reconcile&kind=mapping&limit=50&cursor=42.unrelated-job",
        Reply::Json(200, json!({"jobs":[mapping_job("job-1", "sample")]})),
    );
    set(
        "/v1/config/effective",
        json!({"settings":[
            {"name":"PROMOTION_MIN_IDENTITY_PRECISION","value":"0.95","source":"default","class":"deploy"},
            {"name":"PROMOTION_MIN_VALUE_CONFORMANCE","value":"0.99","source":"default","class":"deploy"}
        ],"secret_references":[],"ambient_credentials":[],"warnings":[]}),
    );
}

fn mapping_job(id: &str, target: &str) -> serde_json::Value {
    serde_json::json!({
        "id":id, "queue":"reconcile","kind":"mapping","target":target,"entity":"example",
        "state":"refused","attempts":1,"error_code":"fixture","created_at":MATRIX_TIME,
        "updated_at":MATRIX_TIME,"scheduled_at":MATRIX_TIME,"age_seconds":15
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
        if matches!(
            login,
            LoginCase::ProxySessionRevoked | LoginCase::ProxySessionEnded
        ) {
            let transport = listener_transport(case.listener);
            let origin = transport
                .public_url
                .as_ref()
                .map_or("", |url| url.origin.as_str());
            let href = format!(
                "{origin}/oauth2/start?rd={}&amp;nonce=",
                super::path_segment(case.path)
            );
            if !body.contains(&format!(r#"href="{href}"#))
                || !body.contains(r#"">Sign in again</a>"#)
            {
                out.push(format!("{label}: missing same-origin recovery link {href}"));
            }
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

    #[tokio::test]
    async fn review_requires_write_access_and_fresh_confirmation() {
        let path = "/admin/reviews/finding-1";
        let page = run_case(&Case::page(path), &RunPki::generate())
            .await
            .unwrap();
        let state = page.state;
        let csrf = super::super::tests::csrf_for(&state, MGMT_TOKEN);
        let post = |body: String, view_only: bool| {
            let state = state.clone();
            async move {
                let mut req = Request::post(path)
                    .header("authorization", format!("Bearer {MGMT_TOKEN}"))
                    .header("content-type", "application/x-www-form-urlencoded");
                if view_only {
                    req = req.header(VIEW_ONLY_HEADER, "1");
                }
                render_request(&state, req.body(Body::from(body)).unwrap()).await
            }
        };
        let body = format!("_csrf={csrf}&name=lee&action=assign&head=0&key=assign&reason=check");
        assert_eq!(post(body.clone(), true).await.0, 403);
        assert_eq!(post(body.replace(&csrf, "wrong"), false).await.0, 403);
        let (status, preview) = post(body.clone(), false).await;
        assert_eq!(status, 200);
        let plan = super::super::tests::plan_in(&preview).unwrap();
        let confirm = format!("{body}&plan={plan}&confirm=finding-1");
        assert_eq!(
            post(confirm.replace("finding-1", "wrong"), false).await.0,
            422
        );
        assert_eq!(
            post(confirm.replace("reason=check", "reason=changed"), false)
                .await
                .0,
            409
        );
        assert_eq!(post(confirm.clone(), false).await.0, 200);
        assert_eq!(post(confirm, false).await.0, 409);
        let (status, view) = fetch(&state, path, Role::View).await;
        assert_eq!(status, 200);
        assert!(view.contains("lee"));
        assert!(!view.contains("name=\"action\""));
    }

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

    #[tokio::test]
    async fn settings_limits_is_a_read_only_report() {
        let pki = RunPki::generate();
        let path = "/admin/settings?product=limits";
        let page = run_case(&Case::page(path), &pki).await.unwrap();
        for role in [Role::View, Role::Mgmt] {
            let (status, body) = fetch(&page.state, path, role).await;
            assert_eq!(status, 200);
            assert!(body.contains("Refusals"));
            for id in munarium_limits::Limit::ALL {
                assert!(body.contains(id.definition().name), "missing {id:?}");
            }
        }
        let (status, body) = fetch(&page.state, path, Role::SignedOut).await;
        assert_eq!(status, 303);
        assert!(!body.contains("request.bytes"));
    }

    #[tokio::test]
    async fn settings_shows_only_matrix_reported_file_states_and_marks_opt_outs() {
        let pki = RunPki::generate();
        let healthy =
            Case::page("/admin/settings?product=matrix").matrix(Transport::Tls, Condition::Healthy);
        let page = run_case(&healthy, &pki).await.unwrap();
        assert_eq!(page.status, 200);
        assert!(page.body.contains("/matrix/cert.pem</code> · present"));
        assert!(page.body.contains("/matrix/key.pem</code> · absent"));
        assert!(page
            .body
            .contains("/matrix/ca.pem</code> · not reported by Matrix"));
        assert_eq!(
            page.body.matches("plain HTTP, by explicit setting").count(),
            2
        );
        assert!(!page.body.contains(SECRET_MARKER));
        let stub = page.matrix.as_ref().unwrap();
        assert!(stub.saw_value(MATRIX_TOKEN));
        stub.set(
            "GET",
            "/v1/whoami",
            Reply::Json(
                200,
                serde_json::json!({
                    "tenant": "other-tenant",
                    "roles": ["mgmt"],
                    "operator": false,
                    "actor": "other-operator",
                    "via": "server-console-shared",
                    "auth_disabled": false
                }),
            ),
        );
        let (_, body) = fetch(&page.state, healthy.path, Role::Mgmt).await;
        assert!(body.contains("operator_tenant_mismatch"));
        assert!(!body.contains("/matrix/cert.pem"));
        assert_eq!(
            stub.seen()
                .iter()
                .filter(|request| request.path == "/v1/config/effective")
                .count(),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL via MUNARIUM_TEST_DATABASE_URL"]
    async fn settings_postgres_harness_keeps_records_tenant_scoped() {
        let database_url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("test database URL");
        let tenant = format!("s16-{}", uuid::Uuid::new_v4());
        let other_tenant = format!("{tenant}-other");
        let config = crate::providers_api::usage_tests::test_config(
            Some(database_url),
            AuthMode::Static(vec![(
                MGMT_TOKEN.into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            )]),
            false,
        );
        let state = AppState::new(config).await.unwrap();
        state.inference.set_enabled(true);
        let pool = state.pg_pool().unwrap();
        let activate = "INSERT INTO command_recovery_policies (tenant_id) VALUES ($1)";
        sqlx::query(activate)
            .bind(&other_tenant)
            .execute(pool)
            .await
            .unwrap();
        let path = "/admin/settings?product=inference";
        let (status, body) = fetch(&state, path, Role::Mgmt).await;
        assert!(page_failures(&Case::page(path).expect(&["empty"]), status, &body).is_empty());
        let (status, body) = fetch(&state, "/admin/settings", Role::SignedOut).await;
        assert_eq!(status, 303);
        assert!(!body.contains("Stored records"));

        let pki = RunPki::generate();
        let endpoint = stubs::inference(&pki, Transport::Plaintext, Condition::Healthy).await;
        endpoint.set(
            "GET",
            "/readyz",
            Reply::Json(200, stubs::ready_report("1.6.0-test")),
        );
        for (owner, name) in [
            (&tenant, "your-endpoint"),
            (&other_tenant, "other-endpoint"),
        ] {
            let yaml = format!(
                "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {name}}}\nspec:\n  provider: openai-compatible\n  endpoint: {}\n  models:\n    embed: [stub-embed]\n  inference: {{embedDimensions: 768, allowTestBackend: true}}\n  budgets: {{dailyTotalTokens: 5000}}\n",
                endpoint.url()
            );
            state
                .providers
                .apply(owner, &yaml)
                .await
                .expect("fixture provider must be accepted");
        }
        let (status, body) = fetch(&state, "/admin/settings", Role::Mgmt).await;
        let failures = page_failures(&Case::page("/admin/settings"), status, &body);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(!body.contains("Could not read this set of stored records"));
        assert!(body.contains("your-endpoint"));
        assert!(!body.contains("other-endpoint"));
        assert!(body.contains("{&quot;enabled&quot;:false}"));
        sqlx::query(activate)
            .bind(&tenant)
            .execute(pool)
            .await
            .unwrap();
        let (_, body) = fetch(&state, "/admin/settings", Role::Mgmt).await;
        assert!(body.contains("{&quot;enabled&quot;:true}"));

        let (status, body) = fetch(&state, path, Role::Mgmt).await;
        let healthy = Case::page(path).expect(&["ok"]);
        let failures = page_failures(&healthy, status, &body);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        for visible in [
            "your-endpoint",
            "plain HTTP, by explicit setting",
            "1.6.0-test",
            "fixture-backend",
            "fixture-digest",
            "exceeds the disclosed",
        ] {
            assert!(body.contains(visible), "missing {visible}");
        }
        assert!(!body.contains("other-endpoint"));
        assert!(body.contains(r#"<td>transport</td><td>plain HTTP <strong class="notice">plain HTTP, by explicit setting"#));
        assert_eq!(
            endpoint
                .seen()
                .iter()
                .filter(|r| r.path == "/readyz")
                .count(),
            1
        );

        let before = endpoint.seen().len();
        let (status, body) = fetch(&state, path, Role::View).await;
        assert!(page_failures(&healthy.view(), status, &body).is_empty());
        assert!(body.contains("Live readiness and version need the mgmt role"));
        assert_eq!(endpoint.seen().len(), before);

        for (reply, outcome) in [
            (
                Reply::problem(404, "not_found", "No readiness route"),
                "not-supported",
            ),
            (
                Reply::problem(401, "unauthorized", SECRET_MARKER),
                "refused",
            ),
            (Reply::problem(503, "unavailable", SECRET_MARKER), "error"),
        ] {
            endpoint.set("GET", "/readyz", reply);
            let (status, body) = fetch(&state, path, Role::Mgmt).await;
            assert_eq!(status, 200);
            assert_eq!(
                state_markers(&body),
                BTreeSet::from(["ok".into(), outcome.into()])
            );
            assert!(!body.contains(SECRET_MARKER));
        }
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
            let case = Case::page("/admin")
                .listener(listener)
                .expect(&["not-configured"]);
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

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL via MUNARIUM_TEST_DATABASE_URL"]
    async fn s15_collection_actions_review_and_confirm_against_postgres() {
        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("test database URL");
        let tenant = format!("s15-{}", uuid::Uuid::new_v4());
        let other = format!("{tenant}-other");
        let id = format!("col-{}", uuid::Uuid::new_v4().simple());
        let config = crate::providers_api::usage_tests::test_config(
            Some(url),
            AuthMode::Static(vec![
                (
                    MGMT_TOKEN.into(),
                    tenant.clone(),
                    crate::config::StaticRole::Mgmt,
                ),
                (
                    RW_TOKEN.into(),
                    tenant.clone(),
                    crate::config::StaticRole::Rw,
                ),
                (
                    "s15-other-rw".into(),
                    other.clone(),
                    crate::config::StaticRole::Rw,
                ),
                (
                    "s15-other-mgmt".into(),
                    other.clone(),
                    crate::config::StaticRole::Mgmt,
                ),
            ]),
            false,
        );
        let state = AppState::new(config).await.unwrap();
        let pool = state.pg_pool().unwrap();
        state.inference.set_enabled(true);
        sqlx::query("INSERT INTO collections (tenant_id, id, name, shape_ref) VALUES ($1, $2, 'fixture', 'fixture@1')")
            .bind(&tenant).bind(&id).execute(pool).await.unwrap();
        for version in ["s15-v1", "s15-v2"] {
            sqlx::query(
                "INSERT INTO index_versions (tenant_id, id, collection_id, shape_ref, manifest)
                 VALUES ($1, $2, $3, 'fixture@1', '{}')",
            )
            .bind(&tenant)
            .bind(version)
            .bind(&id)
            .execute(pool)
            .await
            .unwrap();
        }
        let page = format!("/admin/collections/{id}");
        let (status, unbound) = fetch(&state, &page, Role::Mgmt).await;
        assert_eq!(status, 200);
        let failures = page_failures(
            &Case::page("/admin/collections/id").expect(&["empty"]),
            status,
            &unbound,
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(unbound.contains("Not bound to an inference endpoint"));
        assert!(unbound.contains("mmctl inference bind"));
        assert!(unbound.contains("rw credential required"));

        let activate = format!("{page}/actions/activate-index");
        let activate_review = format!("{activate}?version=s15-v1");
        let (status, review) = fetch(&state, &activate_review, Role::Mgmt).await;
        assert_eq!(status, 200);
        let failures = page_failures(
            &Case::page("/admin/collections/id/actions/activate-index"),
            status,
            &review,
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(review.contains("no active index"));
        assert!(review.contains("indexed documents"));
        assert!(review.contains(r#"name="rw_token" autocomplete="off" required"#));
        let passthrough =
            super::super::tests::get(&state, &activate_review, Some(MGMT_TOKEN), true).await;
        assert!(!super::super::tests::body_string(passthrough)
            .await
            .contains(r#"name="rw_token""#));
        assert_eq!(
            super::super::tests::get(&state, &activate_review, Some("s15-other-mgmt"), false)
                .await
                .status(),
            StatusCode::NOT_FOUND,
        );
        let csrf = super::super::tests::csrf_for(&state, MGMT_TOKEN);
        let post_as = |path: String, body: String, bearer: &'static str, view_only: bool| {
            let state = state.clone();
            async move {
                let mut req = Request::post(path)
                    .header("authorization", format!("Bearer {bearer}"))
                    .header("content-type", "application/x-www-form-urlencoded");
                if view_only {
                    req = req.header(super::super::VIEW_ONLY_HEADER, "1");
                }
                render_request(&state, req.body(Body::from(body)).unwrap()).await
            }
        };
        let post = |path: String, body: String| post_as(path, body, MGMT_TOKEN, false);
        let plan = super::super::tests::plan_in(&review).unwrap();
        let activation = |target: &str, credential: &str, version: &str| {
            format!(
                "_csrf={csrf}&plan={plan}&confirm={target}&version={version}&rw_token={credential}"
            )
        };
        for credential in ["", MGMT_TOKEN, "s15-other-rw", "s15-invalid-rw"] {
            let (status, body) =
                post(activate.clone(), activation(&id, credential, "s15-v1")).await;
            assert_eq!(status, 403);
            assert!(!body.contains("s15-other-rw"));
            assert!(!body.contains("s15-invalid-rw"));
        }
        assert_eq!(
            post(activate.clone(), activation("wrong", RW_TOKEN, "s15-v1"))
                .await
                .0,
            422
        );
        assert_eq!(
            post_as(
                activate.clone(),
                activation(&id, RW_TOKEN, "s15-v1"),
                MGMT_TOKEN,
                true
            )
            .await
            .0,
            403
        );
        assert_eq!(
            post(activate.clone(), activation(&id, RW_TOKEN, "s15-v2"))
                .await
                .0,
            409
        );
        for (token, expected_status) in [(MGMT_TOKEN, 403), (RW_TOKEN, 200)] {
            let req = Request::post(format!("/v1/collections/{id}/activate-index"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"index_version_id":"s15-v2"}"#))
                .unwrap();
            let (status, _) = render_request(&state, req).await;
            assert_eq!(status, expected_status);
        }
        assert_eq!(
            post(activate.clone(), activation(&id, RW_TOKEN, "s15-v1"))
                .await
                .0,
            409
        );
        let (_, review) = fetch(&state, &activate_review, Role::Mgmt).await;
        assert!(review.contains("s15-v2"));
        let current_plan = super::super::tests::plan_in(&review).unwrap();
        let confirm = format!(
            "_csrf={csrf}&plan={current_plan}&confirm={id}&version=s15-v1&rw_token={RW_TOKEN}"
        );
        let (status, activated) = post(activate.clone(), confirm.clone()).await;
        assert_eq!(status, 200);
        assert!(activated.contains("Activate index completed."));
        assert!(activated.contains("mmctl datastore activate"));
        assert!(!activated.contains(RW_TOKEN));
        assert_eq!(post(activate, confirm).await.0, 409);
        let pointer = state
            .retrieval_for(&tenant)
            .unwrap()
            .active_collection_index(&id)
            .await
            .unwrap();
        assert_eq!(pointer.as_deref(), Some("s15-v1"));

        let provider = "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {name: s15-endpoint}\nspec:\n  provider: openai-compatible\n  endpoint: https://127.0.0.1:9\n  models: {rerank: [s15-model]}\n  budgets: {dailyTotalTokens: 5000}\n";
        state.providers.apply(&tenant, provider).await.unwrap();
        sqlx::query(
            "INSERT INTO collection_inference_bindings
              (tenant_id, collection_id, revision, state, provider_config, rerank, timeout_ms, prior_index_id, updated_by)
             VALUES ($1, $2, 1, 'bound', 's15-endpoint', '{\"model\":\"s15-model\"}', 1000, 's15-v2', 'fixture')",
        ).bind(&tenant).bind(&id).execute(pool).await.unwrap();
        let enroll = format!("{page}/actions/enroll");
        let rollback = format!("{page}/actions/rollback");
        let form = |target: &str, review: &str| {
            let plan = super::super::tests::plan_in(review).unwrap();
            format!("_csrf={csrf}&plan={plan}&confirm={target}")
        };
        let (status, unprobed) = fetch(&state, &enroll, Role::Mgmt).await;
        assert_eq!(status, 200);
        assert!(unprobed.contains("no probe for the current endpoint configuration"));
        let (status, refusal) = post(enroll.clone(), form(&id, &unprobed)).await;
        assert_eq!(status, 409);
        assert!(refusal.contains("inference-not-qualified"));
        let endpoint = crate::inference::load_config(pool, &tenant, "s15-endpoint")
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        sqlx::query(
            "INSERT INTO inference_probes
              (tenant_id, probe_id, provider_config, config_hash, endpoint_fingerprint, passed, checks, probed_by, probed_at)
             VALUES ($1, 's15-probe', 's15-endpoint', $2, 'fixture', true, '{}', 'fixture', clock_timestamp())",
        ).bind(&tenant).bind(&endpoint.hash).execute(pool).await.unwrap();
        assert_eq!(post(enroll.clone(), form(&id, &unprobed)).await.0, 409);

        let (status, review) = fetch(&state, &enroll, Role::Mgmt).await;
        let failures = page_failures(
            &Case::page("/admin/collections/id/actions/enroll"),
            status,
            &review,
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(review.contains("passed at"));
        assert_eq!(
            post_as(enroll.clone(), form(&id, &review), MGMT_TOKEN, true)
                .await
                .0,
            403
        );
        assert_eq!(
            super::super::tests::get(&state, &enroll, Some("s15-other-mgmt"), false)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(post(enroll.clone(), form("wrong", &review)).await.0, 422);
        assert_eq!(post(enroll.clone(), form(&id, &review)).await.0, 200);
        assert_eq!(post(enroll, form(&id, &review)).await.0, 409);

        state.inference.set_enabled(false);
        let (status, review) = fetch(&state, &rollback, Role::Mgmt).await;
        let failures = page_failures(
            &Case::page("/admin/collections/id/actions/rollback"),
            status,
            &review,
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert_eq!(
            post_as(rollback.clone(), form(&id, &review), MGMT_TOKEN, true)
                .await
                .0,
            403
        );
        assert_eq!(
            super::super::tests::get(&state, &rollback, Some("s15-other-mgmt"), false)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(post(rollback.clone(), form("wrong", &review)).await.0, 422);
        assert_eq!(post(rollback.clone(), form(&id, &review)).await.0, 200);
        assert_eq!(post(rollback, form(&id, &review)).await.0, 409);
        let binding = crate::inference::describe(&state.inference_for(&tenant).unwrap(), &id)
            .await
            .unwrap();
        assert_eq!(binding.state, "rolled_back");
        assert_eq!(binding.revision, 3);
        assert_eq!(binding.active_index_id.as_deref(), Some("s15-v2"));
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT action, outcome FROM console_actions WHERE tenant_id=$1 AND target=$2",
        )
        .bind(&tenant)
        .bind(&id)
        .fetch_all(pool)
        .await
        .unwrap();
        for key in [
            "collection.index.activate",
            "inference.enroll",
            "inference.rollback",
        ] {
            assert_eq!(
                rows.iter()
                    .filter(|(action, outcome)| action == key && outcome == "ok")
                    .count(),
                1
            );
        }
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
        let waived = good_case().waive(PROVIDERS_TABLES);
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

#[tokio::test]
async fn s10_registry_lists_seven_kinds_and_escapes_applied_yaml() {
    let pki = RunPki::generate();
    let case = Case::page("/admin/matrix/registry")
        .matrix(Transport::Tls, Condition::Healthy)
        .matrix_registry_data()
        .expect(&["ok"]);
    let rendered = run_case(&case, &pki).await.unwrap();
    let peers = rendered.matrix.as_ref().unwrap().seen();
    for kind in [
        "datasources",
        "document-sources",
        "contracts",
        "query-documents",
        "metricviews",
        "dataviews",
        "mappings",
    ] {
        assert!(
            peers.iter().any(|seen| seen.path == format!("/v1/{kind}")
                && seen.query.as_deref() == Some("all_versions=true")),
            "{kind}"
        );
        assert!(rendered
            .body
            .contains(&format!("/admin/matrix/registry/{kind}/sample%402")));
    }
    assert_eq!(
        rendered
            .body
            .matches("Matrix did not report the kind")
            .count(),
        7
    );
    let (status, body) = fetch(
        &rendered.state,
        "/admin/matrix/registry/contracts/sample",
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("&lt;em&gt;new&lt;/em&gt;"));
    assert!(body.contains(concat!(
        "<pre><code>@@ -1,1 +1,1 @@\n",
        "-text: previous\n",
        "+text: &lt;em&gt;new&lt;/em&gt;\n",
        "</code></pre>",
    )));
    let (status, body) = fetch(
        &rendered.state,
        "/admin/matrix/registry/contracts/foreign",
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 404);
    assert!(!body.contains("&lt;em&gt;new&lt;/em&gt;"));
}

#[tokio::test]
async fn s10_mapping_jobs_page_by_queue_and_match_the_target() {
    let pki = RunPki::generate();
    let case = Case::page("/admin/matrix/mappings/sample")
        .matrix(Transport::Tls, Condition::Healthy)
        .matrix_registry_data();
    let rendered = run_case(&case, &pki).await.unwrap();
    assert!(rendered.body.contains(">job-1</td>"));
    assert!(!rendered.body.contains("unrelated-job"));
    let stub = rendered.matrix.as_ref().unwrap();
    let base_query = "queue=reconcile&kind=mapping&limit=50";
    let observed = stub.seen();
    let requests = observed
        .iter()
        .filter(|r| r.path == "/v1/jobs")
        .map(|r| r.query.as_deref().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        requests,
        [
            base_query,
            "queue=reconcile&kind=mapping&limit=50&cursor=42.unrelated-job"
        ]
    );

    for (query, cursor) in [
        (base_query, "42.more"),
        (
            "queue=reconcile&kind=mapping&limit=50&cursor=42.more",
            "41.more",
        ),
        (
            "queue=reconcile&kind=mapping&limit=50&cursor=41.more",
            "40.more",
        ),
    ] {
        stub.set_query(
            "GET",
            "/v1/jobs",
            query,
            Reply::Json(
                200,
                serde_json::json!({
                    "jobs":[mapping_job("unrelated-job", "another-mapping")], "next_cursor":cursor
                }),
            ),
        );
    }
    let (_, body) = fetch(&rendered.state, case.path, Role::Mgmt).await;
    let requests_after = stub.seen().iter().filter(|r| r.path == "/v1/jobs").count();
    assert_eq!(requests_after - requests.len(), 3);
    assert!(body.contains("No jobs for this mapping in the queue pages checked."));
    assert!(body.contains("Older jobs may exist."));
    assert!(!body.contains("unrelated-job"));
}

#[tokio::test]
async fn s10_journal_carries_filters_and_replays_the_cursor() {
    let pki = RunPki::generate();
    let case = Case::page("/admin/matrix/journal?kind=apply&source=example&asset=sample%402&refusals=true&from=2026-12-08T00%3A00%3A00Z&to=2026-12-09T00%3A00%3A00Z&request_id=11111111-1111-4111-8111-111111111111")
        .matrix(Transport::Tls, Condition::Healthy).matrix_registry_data().expect(&["ok"]);
    let rendered = run_case(&case, &pki).await.unwrap();
    assert!(rendered.body.contains("&lt;em&gt;operator&lt;/em&gt;"));
    assert!(rendered.body.contains("41 ms"));
    assert!(rendered
        .body
        .contains(&format!("/admin/console-actions?request_id={REQUEST_ID}")));
    let older = local_links(&rendered.body)
        .into_iter()
        .find(|href| href.starts_with("/admin/matrix/journal?cursor="))
        .unwrap();
    let stub = rendered.matrix.as_ref().unwrap();
    stub.set(
        "GET",
        "/v1/journal",
        Reply::Json(
            200,
            serde_json::json!({"entries":[{
                "id":"jrn-22222222222222222222222222222222", "tenant":TENANT, "kind":"apply",
                "asset_ref":"sample@2", "request_id":REQUEST_ID, "actor_display":"Older operator",
                "outcome":"refused", "created_at":MATRIX_TIME
            }]}),
        ),
    );
    let (status, older_body) = fetch(&rendered.state, &older, Role::Mgmt).await;
    assert_eq!(status, 200);
    assert!(older_body.contains("Older operator"));
    assert!(!older_body.contains("older journal entries"));
    assert!(!older_body.contains("41 ms"));
    let seen = stub.seen();
    let reads: Vec<_> = seen.iter().filter(|r| r.path == "/v1/journal").collect();
    assert_eq!(reads.len(), 2);
    for read in &reads {
        let query = read.query.as_deref().unwrap();
        for term in [
            "kind=apply",
            "source=example",
            "asset=sample%402",
            "refusals=true",
            "from=2026-12-08T00%3A00%3A00Z",
            "to=2026-12-09T00%3A00%3A00Z",
            "request_id=11111111-1111-4111-8111-111111111111",
        ] {
            assert!(
                query.split('&').any(|part| part == term),
                "missing {term} in {query}"
            );
        }
    }
    assert!(!reads[0].query.as_deref().unwrap().contains("cursor="));
    assert!(reads[1]
        .query
        .as_deref()
        .unwrap()
        .contains("cursor=42.jrn-11111111111111111111111111111111"));
    stub.set("GET", "/v1/journal", Reply::Json(200, serde_json::json!({"entries":[{
        "id":"foreign-journal", "tenant":"other-tenant", "kind":"apply", "outcome":"ok", "created_at":MATRIX_TIME
    }]})));
    let (_, body) = fetch(&rendered.state, "/admin/matrix/journal", Role::Mgmt).await;
    assert!(body.contains("operator_tenant_mismatch"));
    assert!(!body.contains("foreign-journal"));
}
