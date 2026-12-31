// SPDX-License-Identifier: Apache-2.0
//! Shared building blocks for the 1.6.0 console pages (unit S-01).
//!
//! - [`Panel`]: the eight panel states of the page specification, with fixed
//!   words and tones, so the same condition reads the same on every page.
//!   `ok` is the data itself; every other state names what happened in
//!   plain text beside a status pill, so color is never the only cue.
//! - The tier A, B and C action forms and their checks, built on the
//!   review plan ([`super::action_plan`], [`super::plan_ok`]) the existing
//!   revocation and approval reviews use.
//! - [`complete_result`]: the "complete result" panel every action result
//!   ends with, for either CLI (`mmctl` or `mxctl`).
//! - [`timestamp`] and [`timestamp_text`]: the one timestamp format,
//!   `YYYY-MM-DD HH:MM:SS UTC`, with the full stored value in `title`.
//! - [`stacked_table`]: a data table whose cells carry `data-label` when it
//!   has more than four columns, so it becomes stacked records at phone width.
//! - [`stub`]: the "not yet available" page a planned route serves until
//!   the unit that owns it lands.
//!
//! Every value from a store, a request or a remote service passes through
//! `charts::esc`. Inputs documented as trusted HTML are built by callers
//! from escaped parts.

// These helpers are adopted page by page by the later 1.6.0 units (S-04 to
// S-17); until each is used outside tests it would warn as dead code.
#![allow(dead_code)]

use super::{action, action_plan, admin_auth, csrf_field, csrf_ok, pill, plan_ok, AdminCtx, Tone};
use super::{link, render, DOCS_BASE, DOC_LINK_ATTRS};
use crate::charts::{esc, STACK_ABOVE_COLUMNS};
use crate::state::AppState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// timestamps
// ---------------------------------------------------------------------------

/// The console's one timestamp format.
pub(crate) const TIMESTAMP_FORMAT: &str = "%Y-%m-%d %H:%M:%S UTC";

/// `t` in the console format, as plain text.
pub(crate) fn utc_text(t: &DateTime<Utc>) -> String {
    t.format(TIMESTAMP_FORMAT).to_string()
}

/// `t` as a `<time>` element: the console format as its text, and the full
/// value (RFC 3339 with its fractional seconds) in `datetime` and `title`.
pub(crate) fn timestamp(t: &DateTime<Utc>) -> String {
    let full = t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
    format!(
        r#"<time datetime="{0}" title="{0}">{1}</time>"#,
        esc(&full),
        utc_text(t)
    )
}

/// A stored timestamp string in the console format. Accepts RFC 3339 and
/// PostgreSQL's text form (`2026-12-07 10:11:12.345+00`, with or without an
/// offset; no offset is read as UTC). The stored text goes in `title`
/// unchanged. A value that is not a timestamp is shown escaped, as stored,
/// rather than guessed at.
pub(crate) fn timestamp_text(raw: &str) -> String {
    match parse_stored(raw) {
        Some(t) => format!(
            r#"<time datetime="{}" title="{}">{}</time>"#,
            esc(&t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)),
            esc(raw),
            utc_text(&t)
        ),
        None => esc(raw),
    }
}

pub(super) fn parse_stored(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&Utc));
    }
    // PostgreSQL text: a space separator and an offset of `+HH`, `+HHMM`
    // or `+HH:MM`.
    for fmt in ["%Y-%m-%d %H:%M:%S%.f%#z", "%Y-%m-%d %H:%M:%S%.f%:z"] {
        if let Ok(t) = DateTime::parse_from_str(s, fmt) {
            return Some(t.with_timezone(&Utc));
        }
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return Some(t.and_utc());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// panel states
// ---------------------------------------------------------------------------

/// Why a TLS connection failed, from the transport error and never from
/// the peer's text. The words are fixed by the plan's failure behaviour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TlsReason {
    NotTrusted,
    NameMismatch,
    Expired,
    NotYetValid,
    HandshakeFailed,
    /// An `http://` target while `MUNARIUM_OUTBOUND_TLS=required`: no
    /// connection was attempted.
    PlaintextRefused,
}

impl TlsReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            TlsReason::NotTrusted => "certificate not trusted",
            TlsReason::NameMismatch => "certificate name mismatch",
            TlsReason::Expired => "certificate expired",
            TlsReason::NotYetValid => "certificate not yet valid",
            TlsReason::HandshakeFailed => "TLS handshake failed",
            TlsReason::PlaintextRefused => "plaintext refused",
        }
    }

    /// The setting or fact an operator checks next, when there is one.
    fn hint(self) -> Option<&'static str> {
        match self {
            TlsReason::NotTrusted => Some("Check <code>MUNARIUM_CA_BUNDLE_FILE</code>."),
            TlsReason::NameMismatch => {
                Some("The certificate must list the host name this server uses.")
            }
            TlsReason::PlaintextRefused => Some(
                "<code>MUNARIUM_OUTBOUND_TLS</code> is <code>required</code>, so no connection was attempted.",
            ),
            _ => None,
        }
    }
}

/// One panel, in exactly one state (pages.md, "States").
#[derive(Clone, Debug)]
pub(crate) enum Panel<'a> {
    /// The data read, as trusted HTML.
    Ok(String),
    /// The read succeeded with nothing to show: what would appear here, and
    /// what creates it. Never the bare word "none".
    Empty { appears: &'a str, creates: &'a str },
    /// A feature that is off or whose setting is unset. Not an error.
    NotConfigured {
        feature: &'a str,
        setting: &'a str,
        /// A path under `server/docs/`.
        guide: &'a str,
    },
    /// The remote service lacks the capability.
    NotSupported {
        service: &'a str,
        version: &'a str,
        capability: &'a str,
    },
    /// No answer in time, or the TLS handshake failed.
    Unreachable {
        service: &'a str,
        /// Host only: never credentials, a path or a query.
        host: &'a str,
        last_good: Option<DateTime<Utc>>,
        /// Where "reload" points: the page itself.
        reload: &'a str,
        tls: Option<TlsReason>,
    },
    /// The service answered with a refusal.
    Refused {
        service: &'a str,
        code: &'a str,
        message: &'a str,
        /// Who the service saw, as it reported.
        seen_as: Option<&'a str>,
        request_id: &'a str,
        /// The code's row in the service's error registry, when known
        /// (integration.md, "How Matrix refusals surface").
        registry: Option<&'a str>,
    },
    /// The read failed in Server, or the service reported a fault. The
    /// message is short and operator-facing: no store or type text.
    Error {
        message: &'a str,
        request_id: &'a str,
    },
    /// The operator's sign-in token expired (proxy mode).
    StaleSignIn {
        /// The console page to come back to.
        page: &'a str,
    },
}

impl Panel<'_> {
    /// The panel's `data-state` marker: the state's name, hyphenated. The
    /// page-test harness asserts the expected marker and no other, and
    /// nothing else in a page carries `data-state`.
    pub(crate) fn marker(&self) -> &'static str {
        match self {
            Panel::Ok(_) => "ok",
            Panel::Empty { .. } => "empty",
            Panel::NotConfigured { .. } => "not-configured",
            Panel::NotSupported { .. } => "not-supported",
            Panel::Unreachable { .. } => "unreachable",
            Panel::Refused { .. } => "refused",
            Panel::Error { .. } => "error",
            Panel::StaleSignIn { .. } => "stale-sign-in",
        }
    }

    /// The state's fixed words, shown in its pill.
    pub(crate) fn state(&self) -> &'static str {
        match self {
            Panel::Ok(_) => "ok",
            Panel::Empty { .. } => "empty",
            Panel::NotConfigured { .. } => "not configured",
            Panel::NotSupported { .. } => "not supported",
            Panel::Unreachable { .. } => "unreachable",
            Panel::Refused { .. } => "refused",
            Panel::Error { .. } => "error",
            Panel::StaleSignIn { .. } => "stale sign-in",
        }
    }

    /// The pill tone: grey for the two states that are not faults, amber
    /// for the two that a retry or a new sign-in may clear, red for a
    /// refusal or an error.
    pub(crate) fn tone(&self) -> Tone {
        match self {
            Panel::Ok(_) => Tone::Good,
            Panel::Empty { .. } | Panel::NotConfigured { .. } | Panel::NotSupported { .. } => {
                Tone::Neutral
            }
            Panel::Unreachable { .. } | Panel::StaleSignIn { .. } => Tone::Warn,
            Panel::Refused { .. } | Panel::Error { .. } => Tone::Bad,
        }
    }

    pub(crate) fn render(&self) -> String {
        let state = self.state();
        let marker = self.marker();
        // Amber states use the notice box (its warning edge); grey states a
        // plain card, so they never read as a fault; a refusal a card with a
        // red outline, and an error a red card (pages.md, "States").
        let boxed = |class: &str, body: String| {
            format!(
                r#"<div class="{class}" data-state="{marker}">{} {body}</div>"#,
                pill(state, self.tone())
            )
        };
        match self {
            Panel::Ok(html) => format!(r#"<div data-state="ok">{html}</div>"#),
            Panel::Empty { appears, creates } => {
                debug_assert!(
                    !appears.trim().is_empty() && !appears.trim().eq_ignore_ascii_case("none")
                );
                format!(
                    r#"<div class="empty" data-state="empty">{} {}</div>"#,
                    esc(appears),
                    esc(creates)
                )
            }
            Panel::NotConfigured {
                feature,
                setting,
                guide,
            } => boxed(
                "card",
                format!(
                    "{} is not configured: <code>{}</code> is not set. See {}.",
                    esc(feature),
                    esc(setting),
                    link(&format!("{DOCS_BASE}{guide}"), &format!("docs/{guide}"))
                ),
            ),
            Panel::NotSupported {
                service,
                version,
                capability,
            } => boxed(
                "card",
                format!(
                    "{} {} does not support {}.",
                    esc(service),
                    esc(version),
                    esc(capability)
                ),
            ),
            Panel::Unreachable {
                service,
                host,
                last_good,
                reload,
                tls,
            } => {
                let what = match tls {
                    Some(r) => format!("{} is unreachable: {}.", esc(service), r.as_str()),
                    None => format!("{} did not answer.", esc(service)),
                };
                let hint = tls
                    .and_then(TlsReason::hint)
                    .map(|h| format!(" {h}"))
                    .unwrap_or_default();
                let last = match last_good {
                    Some(t) => timestamp(t),
                    None => "never".into(),
                };
                boxed(
                    "notice",
                    format!(
                        r#"{what}{hint} Host <code>{}</code> · last good answer {last} · <a href="{}">reload</a>"#,
                        esc(host),
                        esc(reload)
                    ),
                )
            }
            Panel::Refused {
                service,
                code,
                message,
                seen_as,
                request_id,
                registry,
            } => {
                let seen = seen_as
                    .map(|s| format!(" · seen as <code>{}</code>", esc(s)))
                    .unwrap_or_default();
                let code = match registry {
                    Some(href) => {
                        format!(
                            r#"<code><a href="{}"{DOC_LINK_ATTRS}>{}</a></code>"#,
                            esc(href),
                            esc(code)
                        )
                    }
                    None => format!("<code>{}</code>", esc(code)),
                };
                boxed(
                    "card refused",
                    format!(
                        r#"{} refused this: {code}. {}{seen} · request id <code>{}</code>"#,
                        esc(service),
                        esc(message),
                        esc(request_id)
                    ),
                )
            }
            Panel::Error {
                message,
                request_id,
            } => boxed(
                "card error",
                format!(
                    "{} · request id <code>{}</code>",
                    esc(message),
                    esc(request_id)
                ),
            ),
            Panel::StaleSignIn { page } => boxed(
                "notice",
                format!(
                    r#"Your sign-in has expired. <a href="{}">Sign in again</a> to reload this page."#,
                    esc(&stale_sign_in_href(page))
                ),
            ),
        }
    }
}

/// The path prefix the sign-in proxy (oauth2-proxy) serves in front of
/// Server in proxy mode. Server never routes it, so the page harness does
/// not follow links under it. Fixed for now; S-07 may make it configurable.
pub(crate) const PROXY_PREFIX: &str = "/oauth2/";

/// The proxy's sign-in start, returning to a console page. Retain the
/// query for valid paths and fall back to the overview for ambiguous ones.
pub(super) fn proxy_sign_in_path(page: &str) -> String {
    let target = local_console_page(page);
    format!("{PROXY_PREFIX}start?rd={}", super::path_segment(&target))
}

pub(super) fn local_console_page(page: &str) -> String {
    // A deliberate sign-in must return to an interactive request, even
    // when an unattended page's passive refresh displayed the link.
    let page = match page.split_once('?') {
        Some((path, super::REFRESH_QUERY)) => path,
        _ => page,
    };
    let path = page.split('?').next().unwrap_or(page);
    let local = (path == "/admin" || path.starts_with("/admin/"))
        && !page.contains(['#', '\\'])
        && !page.contains("//")
        && !page.chars().any(char::is_control)
        // A proxy or browser may normalize dot segments. Reject a changed
        // path and encoded separators or escapes that could change it later.
        && reqwest::Url::parse(&format!("https://console.invalid{path}"))
            .is_ok_and(|url| url.path() == path)
        && path.match_indices('%').all(|(at, _)| {
            path.get(at + 1..at + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .is_some_and(|byte| {
                    !byte.is_ascii_control() && !b"/\\%?#".contains(&byte)
                })
        });
    let target = if local { page } else { "/admin" };
    match target.strip_prefix("/admin/") {
        Some(rest) if rest.is_empty() || rest.starts_with('?') => format!("/admin{rest}"),
        _ => target.to_owned(),
    }
}

pub(crate) fn stale_sign_in_href(page: &str) -> String {
    super::console_url_at_public_origin(&proxy_sign_in_path(page))
}

pub(super) fn proxy_sign_out_path(target: Option<&str>) -> String {
    match target {
        Some(target) => format!("{PROXY_PREFIX}sign_out?rd={}", super::path_segment(target)),
        None => format!("{PROXY_PREFIX}sign_out"),
    }
}

pub(super) fn proxy_reentry_href(page: &str, nonce: &str) -> String {
    super::console_url_at_public_origin(&format!(
        "{}&nonce={}",
        proxy_sign_in_path(page),
        super::path_segment(nonce)
    ))
}

/// The panel a planned page shows until the unit that owns it lands.
pub(crate) fn not_yet_available(page: &str, interim: Option<(&str, &str)>) -> String {
    let meanwhile = interim
        .map(|(href, text)| format!(r#" Meanwhile: <a href="{}">{}</a>."#, esc(href), esc(text)))
        .unwrap_or_default();
    format!(
        r#"<div class="card" data-state="not-yet-available">{} The {} page is part of the 1.6.0 console and is not available in this build.{meanwhile}</div>"#,
        pill("not yet available", Tone::Neutral),
        esc(page)
    )
}

/// A planned page's handler body: authenticate as every page does, then
/// render the "not yet available" panel under the page's registered chrome.
pub(crate) async fn stub(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    active: &str,
    title: &str,
    interim: Option<(&str, &str)>,
) -> Response {
    let admin = match admin_auth(state, headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    render(&admin, active, title, &not_yet_available(title, interim))
}

// ---------------------------------------------------------------------------
// tables
// ---------------------------------------------------------------------------

/// A data table whose cells are TRUSTED HTML (callers escape). A table of
/// more than [`STACK_ABOVE_COLUMNS`] columns (pages.md, "Phone width")
/// labels each cell with its column name in `data-label`, so the
/// phone-width rule can stack the row into a record; a narrower table fits
/// and carries no labels, as in `charts::data_table`. An empty table
/// renders `empty`, which should be a [`Panel::Empty`].
pub(crate) fn stacked_table(headers: &[&str], rows: &[Vec<String>], empty: &str) -> String {
    if rows.is_empty() {
        return empty.to_string();
    }
    let stack = headers.len() > STACK_ABOVE_COLUMNS;
    let mut out = String::from(r#"<table class="data"><tr>"#);
    for h in headers {
        out.push_str(&format!("<th>{}</th>", esc(h)));
    }
    out.push_str("</tr>");
    for row in rows {
        debug_assert_eq!(row.len(), headers.len(), "one cell per column");
        out.push_str("<tr>");
        for (i, cell) in row.iter().enumerate() {
            match headers.get(i).filter(|_| stack) {
                Some(label) => {
                    out.push_str(&format!(r#"<td data-label="{}">{cell}</td>"#, esc(label)))
                }
                None => out.push_str(&format!("<td>{cell}</td>")),
            }
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
    out
}

// ---------------------------------------------------------------------------
// the complete result
// ---------------------------------------------------------------------------

/// The command-line tool a result's equivalent command runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cli {
    Mmctl,
    Mxctl,
}

impl Cli {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Cli::Mmctl => "mmctl",
            Cli::Mxctl => "mxctl",
        }
    }
}

/// The "complete result" panel: the equivalent API request, the CLI
/// command (or `cli_note` saying why there is none), and the whole object
/// the API returns in a `<details>`. `api` and `cmd` are plain text.
pub(crate) fn complete_result(
    api: &str,
    cli: Cli,
    cmd: Option<&str>,
    cli_note: &str,
    value: Option<&serde_json::Value>,
) -> String {
    let command = match cmd {
        Some(c) => format!(r#"<code class="cmd">{}</code>"#, esc(c)),
        None => format!(r#"<span class="muted">{}</span>"#, esc(cli_note)),
    };
    let details = value
        .map(|v| {
            format!(
                r#"<details class="complete"><summary>complete result</summary>{}</details>"#,
                super::json_block(v)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<section class="equiv" aria-label="equivalent API request and command"><h2>complete result</h2><dl><dt>API</dt><dd><code class="cmd">{}</code></dd><dt>{}</dt><dd>{command}</dd></dl>{details}</section>"#,
        esc(api),
        cli.as_str()
    )
}

// ---------------------------------------------------------------------------
// action tiers
// ---------------------------------------------------------------------------

/// Why a submitted action form was refused. Nothing was done in any case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FormRefusal {
    /// The request may read but not act: a view-only proxy, or the `view`
    /// role.
    ReadOnly,
    /// The CSRF token is missing or does not match this credential.
    Csrf,
    /// The typed value does not match the reviewed target (422).
    TypedMismatch,
    /// The review plan no longer matches the operator, target, its revision
    /// or this server (409).
    StalePlan,
}

impl FormRefusal {
    pub(crate) fn status(self) -> StatusCode {
        match self {
            FormRefusal::ReadOnly | FormRefusal::Csrf => StatusCode::FORBIDDEN,
            FormRefusal::TypedMismatch => StatusCode::UNPROCESSABLE_ENTITY,
            FormRefusal::StalePlan => StatusCode::CONFLICT,
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            FormRefusal::ReadOnly => {
                "This sign-in can view the console but not act. Nothing was done."
            }
            FormRefusal::Csrf => {
                "This form is stale or was not sent by this console (the server restarted, or you signed in again). Nothing was done; go back and retry."
            }
            FormRefusal::TypedMismatch => {
                "The value you typed does not match the target under review. Nothing was done."
            }
            FormRefusal::StalePlan => {
                "This confirmation no longer matches what was reviewed (the target changed, another credential is submitting it, or the server restarted). Nothing was done; review it again."
            }
        }
    }
}

/// The refusal as a page: the message, a link back, and the refusal's
/// status code.
pub(crate) fn refusal_page(
    admin: &AdminCtx,
    active: &str,
    title: &str,
    refusal: FormRefusal,
    back: (&str, &str),
) -> Response {
    let body = format!(
        r#"<div class="notice" data-refusal="{}">{}</div><p><a href="{}">{}</a></p>"#,
        refusal.status().as_u16(),
        esc(refusal.message()),
        esc(back.0),
        esc(back.1)
    );
    (refusal.status(), render(admin, active, title, &body)).into_response()
}

/// A tier A action: one CSRF-protected POST, for reads that happen to be
/// POSTs and checks that change nothing durable. `hidden` are extra hidden
/// fields; `aria_label` names the target for assistive technology.
pub(crate) fn tier_a_form(
    admin: &AdminCtx,
    path: &str,
    button: &str,
    aria_label: &str,
    hidden: &[(&str, &str)],
) -> String {
    let fields: String = hidden
        .iter()
        .map(|(k, v)| {
            format!(
                r#"<input type="hidden" name="{}" value="{}">"#,
                esc(k),
                esc(v)
            )
        })
        .collect();
    action(
        admin,
        format!(
            r#"<form class="action" method="post" action="{}">{}{fields}<button type="submit" aria-label="{}">{}</button></form>"#,
            esc(path),
            csrf_field(admin),
            esc(aria_label),
            esc(button)
        ),
    )
}

/// A tier B or C review's confirmation form.
pub(crate) struct Review<'a> {
    /// The action key from the action catalogue, such as `token.revoke`.
    pub action: &'a str,
    /// The target the plan binds, and, for tier C, the value to type.
    pub target: &'a str,
    /// A digest of the target as the review showed it.
    pub revision: &'a str,
    /// Where the confirmation posts.
    pub confirm_path: &'a str,
    pub button: &'a str,
    /// The link back that changes nothing.
    pub back: (&'a str, &'a str),
    /// Extra labelled controls inside the form (trusted HTML), such as the
    /// per-action `rw` token, a decision id or a reason.
    pub fields: &'a str,
}

/// Tier B: the confirmation for work that is safe to repeat. A CSRF token
/// and the review plan, no typing.
pub(crate) fn tier_b_review(admin: &AdminCtx, r: &Review<'_>) -> String {
    review_form(admin, r, None)
}

/// Tier C: the confirmation for changing authority, served state or
/// history. Tier B plus the target typed by hand; `noun` names it in the
/// label ("type the token's jti to confirm").
pub(crate) fn tier_c_review(admin: &AdminCtx, r: &Review<'_>, noun: &str) -> String {
    review_form(admin, r, Some(noun))
}

fn review_form(admin: &AdminCtx, r: &Review<'_>, typed: Option<&str>) -> String {
    let back = format!(
        r#"<p><a href="{}">{}</a></p>"#,
        esc(r.back.0),
        esc(r.back.1)
    );
    let plan = action_plan(admin, r.action, r.target, r.revision);
    let (typed_field, button_class) = match typed {
        Some(noun) => (
            format!(
                r#"<label>type {} <code>{}</code> to confirm <input type="text" name="confirm" autocomplete="off" spellcheck="false" required></label>"#,
                esc(noun),
                esc(r.target)
            ),
            "danger",
        ),
        None => (String::new(), "primary"),
    };
    let button_attr = if button_class == "danger" {
        r#" class="danger""#
    } else {
        ""
    };
    let form = format!(
        r#"<form class="action confirm" method="post" action="{}">{}<input type="hidden" name="plan" value="{}">{}{typed_field}<button type="submit"{button_attr}>{}</button></form>"#,
        esc(r.confirm_path),
        csrf_field(admin),
        esc(&plan),
        r.fields,
        esc(r.button)
    );
    format!("{}{back}", action(admin, form))
}

/// Whether this request may act at all, and its CSRF token matches.
fn may_act(admin: &AdminCtx, csrf: &str) -> Result<(), FormRefusal> {
    if admin.read_only() {
        return Err(FormRefusal::ReadOnly);
    }
    if !csrf_ok(admin, csrf) {
        return Err(FormRefusal::Csrf);
    }
    Ok(())
}

/// The checks a tier A POST passes before it does anything.
pub(crate) fn check_tier_a(admin: &AdminCtx, csrf: &str) -> Result<(), FormRefusal> {
    may_act(admin, csrf)
}

/// The checks a tier B confirmation passes: tier A, then the plan for this
/// action, target and revision.
pub(crate) fn check_tier_b(
    admin: &AdminCtx,
    csrf: &str,
    action: &str,
    target: &str,
    revision: &str,
    plan: &str,
) -> Result<(), FormRefusal> {
    may_act(admin, csrf)?;
    if !plan_ok(admin, action, target, revision, plan) {
        return Err(FormRefusal::StalePlan);
    }
    Ok(())
}

/// The checks a tier C confirmation passes: tier A, the typed value equal
/// to the target, then the plan. The typed value is checked first so a
/// typing slip reads as one (422), not as a stale review.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_tier_c(
    admin: &AdminCtx,
    csrf: &str,
    action: &str,
    target: &str,
    revision: &str,
    plan: &str,
    typed: &str,
) -> Result<(), FormRefusal> {
    may_act(admin, csrf)?;
    if typed.trim() != target {
        return Err(FormRefusal::TypedMismatch);
    }
    if !plan_ok(admin, action, target, revision, plan) {
        return Err(FormRefusal::StalePlan);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{ConsoleRole, Operator, SignInKind};
    use super::*;
    use crate::state::TenantCtx;

    fn admin() -> AdminCtx {
        AdminCtx {
            tenant: TenantCtx {
                tenant_id: "t".into(),
                role: crate::config::ServerRole::Mgmt,
                disabled_mode: false,
            },
            view_only: false,
            csrf: "c".repeat(64),
            binding: "b".into(),
            session: None,
            bootstrap: false,
            instance: "i".into(),
            store: "memory",
            operator: None,
            operator_token: None,
        }
    }

    fn page(body: &str) -> String {
        format!(
            r#"<!doctype html><html lang="en"><head><title>t</title></head><body><main id="main"><h1>t</h1>{body}</main></body></html>"#
        )
    }

    #[test]
    fn timestamps_have_one_format_and_keep_the_stored_value() {
        let t = DateTime::parse_from_rfc3339("2026-12-07T10:11:12.345678Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(utc_text(&t), "2026-12-07 10:11:12 UTC");
        assert_eq!(
            timestamp(&t),
            r#"<time datetime="2026-12-07T10:11:12.345678Z" title="2026-12-07T10:11:12.345678Z">2026-12-07 10:11:12 UTC</time>"#
        );
        for (raw, shown) in [
            ("2026-12-07T10:11:12Z", "2026-12-07 10:11:12 UTC"),
            ("2026-12-07T12:11:12+02:00", "2026-12-07 10:11:12 UTC"),
            ("2026-12-07 10:11:12.5+00", "2026-12-07 10:11:12 UTC"),
            ("2026-12-07 11:11:12+01:00", "2026-12-07 10:11:12 UTC"),
            ("2026-12-07 10:11:12", "2026-12-07 10:11:12 UTC"),
        ] {
            let html = timestamp_text(raw);
            assert!(html.contains(&format!(">{shown}</time>")), "{raw}: {html}");
            assert!(html.contains(&format!(r#"title="{raw}""#)), "{raw}: {html}");
        }
        // Not a timestamp: shown as stored, escaped, never guessed.
        assert_eq!(timestamp_text("<soon>"), "&lt;soon&gt;");
    }

    #[test]
    fn each_state_has_its_words_tone_and_escaping() {
        let t = DateTime::parse_from_rfc3339("2026-12-07T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let cases: Vec<(Panel<'_>, &str, &str)> = vec![
            (
                Panel::Empty {
                    appears: "Matrix jobs appear here.",
                    creates: "Starting a <sync> creates one.",
                },
                r#"<div class="empty" data-state="empty">Matrix jobs appear here. Starting a &lt;sync&gt; creates one.</div>"#,
                "",
            ),
            (
                Panel::NotConfigured {
                    feature: "Matrix",
                    setting: "MUNARIUM_MATRIX_BASE_URL",
                    guide: "guides/evidence-hierarchy.md",
                },
                r#"<span class="badge">not configured</span> Matrix is not configured: <code>MUNARIUM_MATRIX_BASE_URL</code> is not set."#,
                "badge",
            ),
            (
                Panel::NotSupported {
                    service: "Matrix",
                    version: "1.5.2",
                    capability: "the job list",
                },
                "Matrix 1.5.2 does not support the job list.",
                "badge",
            ),
            (
                Panel::Unreachable {
                    service: "Matrix",
                    host: "matrix.internal",
                    last_good: Some(t),
                    reload: "/admin/matrix",
                    tls: Some(TlsReason::NotTrusted),
                },
                "Matrix is unreachable: certificate not trusted. Check <code>MUNARIUM_CA_BUNDLE_FILE</code>. Host <code>matrix.internal</code> · last good answer <time",
                "badge warn",
            ),
            (
                Panel::Unreachable {
                    service: "Lens",
                    host: "lens",
                    last_good: None,
                    reload: "/admin/inference",
                    tls: None,
                },
                "Lens did not answer. Host <code>lens</code> · last good answer never",
                "badge warn",
            ),
            (
                Panel::Refused {
                    service: "Matrix",
                    code: "role_insufficient",
                    message: "needs <rw>",
                    seen_as: Some("alice (mgmt)"),
                    request_id: "req-1",
                    registry: None,
                },
                "Matrix refused this: <code>role_insufficient</code>. needs &lt;rw&gt; · seen as <code>alice (mgmt)</code> · request id <code>req-1</code>",
                "badge bad",
            ),
            (
                Panel::Refused {
                    service: "Matrix",
                    code: "role_insufficient",
                    message: "needs rw",
                    seen_as: None,
                    request_id: "req-3",
                    registry: Some("https://example.test/errors.md#role_insufficient&x"),
                },
                r#"Matrix refused this: <code><a href="https://example.test/errors.md#role_insufficient&amp;x" target="_blank" rel="noopener noreferrer">role_insufficient</a></code>. needs rw · request id <code>req-3</code>"#,
                "badge bad",
            ),
            (
                Panel::Error {
                    message: "Matrix reported an error",
                    request_id: "req-2",
                },
                "Matrix reported an error · request id <code>req-2</code>",
                "badge bad",
            ),
            (
                Panel::StaleSignIn {
                    page: "/admin/matrix/jobs",
                },
                r#"<a href="/oauth2/start?rd=%2Fadmin%2Fmatrix%2Fjobs">Sign in again</a>"#,
                "badge warn",
            ),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for (panel, expect, badge) in &cases {
            let html = panel.render();
            assert!(html.contains(expect), "{}: {html}", panel.state());
            assert!(
                html.contains(&format!(r#"data-state="{}""#, panel.marker())),
                "{html}"
            );
            assert_eq!(html.matches("data-state=").count(), 1, "{html}");
            if !badge.is_empty() {
                assert!(
                    html.contains(&format!(
                        r#"<span class="{badge}">{}</span>"#,
                        panel.state()
                    )),
                    "{html}"
                );
            }
            assert!(!html.contains(">none<"), "{html}");
            super::super::tests::assert_classes_styled(panel.state(), &html);
            super::super::tests::assert_status_cues_have_text(panel.state(), &html);
            super::super::html_checks::assert_operable(panel.state(), &page(&html));
            seen.insert(panel.state());
        }
        // A refusal has a red outline and an error is red; the grey states
        // stay plain cards.
        for (panel, _, _) in &cases {
            let class = match panel {
                Panel::Refused { .. } => "card refused",
                Panel::Error { .. } => "card error",
                Panel::Empty { .. } => "empty",
                Panel::Unreachable { .. } | Panel::StaleSignIn { .. } => "notice",
                _ => "card",
            };
            assert!(
                panel
                    .render()
                    .starts_with(&format!(r#"<div class="{class}" data-state="#)),
                "{}",
                panel.state()
            );
        }
        assert_eq!(
            Panel::Ok("<p>x</p>".into()).render(),
            r#"<div data-state="ok"><p>x</p></div>"#
        );
        seen.insert("ok");
        assert_eq!(seen.len(), 8, "every state is covered: {seen:?}");
        // A NotConfigured panel links its guide under the docs base.
        let html = cases[1].0.render();
        assert!(
            html.contains(&format!(
                r#"<a href="{DOCS_BASE}guides/evidence-hierarchy.md"{DOC_LINK_ATTRS}>docs/guides/evidence-hierarchy.md</a>"#
            )),
            "{html}"
        );
    }

    #[test]
    fn tls_reasons_use_the_fixed_words() {
        let words: Vec<&str> = [
            TlsReason::NotTrusted,
            TlsReason::NameMismatch,
            TlsReason::Expired,
            TlsReason::NotYetValid,
            TlsReason::HandshakeFailed,
            TlsReason::PlaintextRefused,
        ]
        .iter()
        .map(|r| r.as_str())
        .collect();
        assert_eq!(
            words,
            [
                "certificate not trusted",
                "certificate name mismatch",
                "certificate expired",
                "certificate not yet valid",
                "TLS handshake failed",
                "plaintext refused"
            ]
        );
    }

    #[test]
    fn the_stale_sign_in_link_only_returns_to_the_console() {
        assert_eq!(stale_sign_in_href("/admin"), "/oauth2/start?rd=%2Fadmin");
        assert_eq!(
            stale_sign_in_href("/admin/matrix?x=1"),
            "/oauth2/start?rd=%2Fadmin%2Fmatrix%3Fx%3D1"
        );
        assert_eq!(
            stale_sign_in_href("/admin/runbooks/example%401?tab=steps"),
            "/oauth2/start?rd=%2Fadmin%2Frunbooks%2Fexample%25401%3Ftab%3Dsteps"
        );
        // The overview keeps its query too.
        assert_eq!(
            stale_sign_in_href("/admin?range=24h"),
            "/oauth2/start?rd=%2Fadmin%3Frange%3D24h"
        );
        for hostile in [
            "https://evil.example/",
            "//evil.example/admin",
            "/admin//evil.example",
            "/admin?next=//evil.example",
            "/admin/../healthz",
            "/admin/%2e%2E/healthz",
            "/admin/one/./two",
            "/admin/%2f%2fevil.example",
            "/admin/%5cevil.example",
            "/admin/%252e%252e/healthz",
            "/admin/%00",
            "/admin/%ZZ",
            "/admin#outside",
            "/admin?x=\\evil",
            "/admin?x=\r\nSet-Cookie:a",
            "/administrator?x=1",
            "/admin.evil?x=1",
            "/admin/\\evil",
            "/administrator",
            "/admin/\nx",
            "",
        ] {
            assert_eq!(
                stale_sign_in_href(hostile),
                "/oauth2/start?rd=%2Fadmin",
                "{hostile:?}"
            );
        }
    }

    #[test]
    fn wide_tables_label_every_cell_and_none_say_none() {
        let empty = Panel::Empty {
            appears: "Console actions appear here.",
            creates: "Any console action creates one.",
        }
        .render();
        assert_eq!(stacked_table(&["a"], &[], &empty), empty);
        // Four columns fit at phone width: no labels.
        let html = stacked_table(
            &["when", "who <x>", "c", "d"],
            &[vec![
                "1".into(),
                "<code>a</code>".into(),
                "3".into(),
                "4".into(),
            ]],
            &empty,
        );
        assert_eq!(
            html,
            r#"<table class="data"><tr><th>when</th><th>who &lt;x&gt;</th><th>c</th><th>d</th></tr><tr><td>1</td><td><code>a</code></td><td>3</td><td>4</td></tr></table>"#
        );
        // Five stack: every cell is labelled, escaped.
        let html = stacked_table(
            &["when", "who <x>", "c", "d", "e"],
            &[vec![
                "1".into(),
                "<code>a</code>".into(),
                "3".into(),
                "4".into(),
                "5".into(),
            ]],
            &empty,
        );
        assert_eq!(
            html,
            r#"<table class="data"><tr><th>when</th><th>who &lt;x&gt;</th><th>c</th><th>d</th><th>e</th></tr><tr><td data-label="when">1</td><td data-label="who &lt;x&gt;"><code>a</code></td><td data-label="c">3</td><td data-label="d">4</td><td data-label="e">5</td></tr></table>"#
        );
    }

    #[tokio::test]
    async fn a_refusal_page_has_its_status_marker_and_way_back() {
        use axum::body::to_bytes;
        for (refusal, status) in [
            (FormRefusal::ReadOnly, 403),
            (FormRefusal::Csrf, 403),
            (FormRefusal::TypedMismatch, 422),
            (FormRefusal::StalePlan, 409),
        ] {
            let resp = refusal_page(
                &admin(),
                "tokens",
                "revoke a token",
                refusal,
                ("/admin/tokens?a=1&b=2", "back to <tokens>"),
            );
            assert_eq!(resp.status().as_u16(), status, "{refusal:?}");
            let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            let html = String::from_utf8(body.to_vec()).unwrap();
            assert!(
                html.contains(&format!(
                    r#"<div class="notice" data-refusal="{status}">{}</div>"#,
                    esc(refusal.message())
                )),
                "{refusal:?}: {html}"
            );
            assert_eq!(html.matches("data-refusal=").count(), 1, "{html}");
            assert!(
                html.contains(r#"<a href="/admin/tokens?a=1&amp;b=2">back to &lt;tokens&gt;</a>"#),
                "{html}"
            );
            assert!(
                refusal.message().contains("Nothing was done"),
                "{refusal:?}"
            );
            let label = format!("{refusal:?}");
            super::super::tests::assert_classes_styled(&label, &html);
            super::super::html_checks::assert_operable(&label, &html);
        }
    }

    #[test]
    fn complete_result_names_either_cli() {
        let html = complete_result(
            "GET /v1/jobs",
            Cli::Mxctl,
            Some("mxctl jobs list"),
            "",
            Some(&serde_json::json!({"a": "<b>"})),
        );
        assert!(html.contains("<dt>mxctl</dt><dd><code class=\"cmd\">mxctl jobs list</code></dd>"));
        assert!(html.contains("&lt;b&gt;"), "{html}");
        let html = complete_result("GET /v1/x", Cli::Mmctl, None, "no <cli>", None);
        assert!(html.contains(r#"<dt>mmctl</dt><dd><span class="muted">no &lt;cli&gt;</span>"#));
        assert!(!html.contains("<details"));
        super::super::tests::assert_classes_styled("complete", &html);
    }

    #[test]
    fn tier_a_posts_once_with_csrf_and_is_hidden_when_read_only() {
        let a = admin();
        let html = tier_a_form(
            &a,
            "/admin/x/check",
            "check",
            "check x",
            &[("name", "x\"y")],
        );
        super::super::html_checks::assert_operable("tier a", &page(&html));
        assert!(html.contains(r#"name="_csrf""#));
        assert!(
            html.contains(r#"<input type="hidden" name="name" value="x&quot;y">"#),
            "{html}"
        );
        assert_eq!(check_tier_a(&a, &a.csrf), Ok(()));
        // Refusal paths: missing, wrong, and the read-only request.
        assert_eq!(check_tier_a(&a, ""), Err(FormRefusal::Csrf));
        assert_eq!(check_tier_a(&a, &"d".repeat(64)), Err(FormRefusal::Csrf));
        let mut ro = admin();
        ro.view_only = true;
        assert!(!tier_a_form(&ro, "/admin/x", "check", "check x", &[]).contains("<form"));
        assert_eq!(check_tier_a(&ro, &ro.csrf), Err(FormRefusal::ReadOnly));
        let mut view = admin();
        view.operator = Some(Operator {
            issuer: "https://issuer.example".into(),
            subject: "sub".into(),
            display: "Viewer".into(),
            role: ConsoleRole::View,
            sign_in: SignInKind::Proxy,
        });
        assert!(view.read_only());
        assert!(!tier_a_form(&view, "/admin/x", "check", "check x", &[]).contains("<form"));
        assert_eq!(check_tier_a(&view, &view.csrf), Err(FormRefusal::ReadOnly));
    }

    fn review<'a>(fields: &'a str) -> Review<'a> {
        Review {
            action: "matrix.mapping.promote",
            target: "orders",
            revision: "r1",
            confirm_path: "/admin/matrix/mappings/orders/promote/confirm",
            button: "promote",
            back: ("/admin/matrix/mappings/orders", "← back (nothing changes)"),
            fields,
        }
    }

    fn plan_of(html: &str) -> String {
        let tags = super::super::html_checks::tags(html);
        tags.iter()
            .find(|t| t.name == "input" && t.attr("name") == Some("plan"))
            .and_then(|t| t.attr("value"))
            .expect("plan")
            .to_string()
    }

    #[test]
    fn tier_b_binds_the_plan_and_refuses_a_wrong_one() {
        let a = admin();
        let r = review("");
        let html = tier_b_review(&a, &r);
        super::super::html_checks::assert_operable("tier b", &page(&html));
        assert!(!html.contains(r#"name="confirm""#), "tier B types nothing");
        assert!(html
            .contains(r#"<a href="/admin/matrix/mappings/orders">← back (nothing changes)</a>"#));
        let plan = plan_of(&html);
        let ok = |csrf: &str, target: &str, rev: &str, plan: &str| {
            check_tier_b(&a, csrf, r.action, target, rev, plan)
        };
        assert_eq!(ok(&a.csrf, "orders", "r1", &plan), Ok(()));
        assert_eq!(ok("", "orders", "r1", &plan), Err(FormRefusal::Csrf));
        // Wrong plan: another target, a changed revision, another action,
        // or a forged value.
        assert_eq!(
            ok(&a.csrf, "other", "r1", &plan),
            Err(FormRefusal::StalePlan)
        );
        assert_eq!(
            ok(&a.csrf, "orders", "r2", &plan),
            Err(FormRefusal::StalePlan)
        );
        assert_eq!(
            ok(&a.csrf, "orders", "r1", "00"),
            Err(FormRefusal::StalePlan)
        );
        assert_eq!(
            check_tier_b(&a, &a.csrf, "matrix.mapping.demote", "orders", "r1", &plan),
            Err(FormRefusal::StalePlan)
        );
        // Another tenant computes another plan.
        let mut other = admin();
        other.tenant.tenant_id = "t2".into();
        assert_eq!(
            check_tier_b(&other, &other.csrf, r.action, "orders", "r1", &plan),
            Err(FormRefusal::StalePlan)
        );
        assert_eq!(FormRefusal::StalePlan.status(), StatusCode::CONFLICT);
        assert_eq!(FormRefusal::Csrf.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn tier_c_needs_the_typed_target() {
        let a = admin();
        let fields =
            r#"<label>decision id <input type="text" name="decision_id" required></label>"#;
        let r = review(fields);
        let html = tier_c_review(&a, &r, "the mapping name");
        super::super::html_checks::assert_operable("tier c", &page(&html));
        assert!(html.contains(r#"<label>type the mapping name <code>orders</code> to confirm <input type="text" name="confirm" autocomplete="off" spellcheck="false" required></label>"#), "{html}");
        assert!(html.contains(r#"<button type="submit" class="danger">promote</button>"#));
        assert!(html.contains(fields));
        let plan = plan_of(&html);
        let check = |csrf: &str, plan: &str, typed: &str| {
            check_tier_c(&a, csrf, r.action, r.target, r.revision, plan, typed)
        };
        assert_eq!(check(&a.csrf, &plan, " orders "), Ok(()));
        assert_eq!(check("", &plan, "orders"), Err(FormRefusal::Csrf));
        assert_eq!(
            check(&a.csrf, &plan, "order"),
            Err(FormRefusal::TypedMismatch)
        );
        assert_eq!(check(&a.csrf, &plan, ""), Err(FormRefusal::TypedMismatch));
        assert_eq!(check(&a.csrf, "ff", "orders"), Err(FormRefusal::StalePlan));
        assert_eq!(
            FormRefusal::TypedMismatch.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        // Read-only: no form, and a submitted one is refused.
        let mut ro = admin();
        ro.view_only = true;
        let html = tier_c_review(&ro, &r, "the mapping name");
        assert!(!html.contains("<form"), "{html}");
        assert!(html.contains("view-only passthrough"));
        assert_eq!(
            check_tier_c(&ro, &ro.csrf, r.action, r.target, r.revision, &plan, "orders"),
            Err(FormRefusal::ReadOnly)
        );
    }
}
