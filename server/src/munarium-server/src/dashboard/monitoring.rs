// SPDX-License-Identifier: Apache-2.0
//! The monitoring pages (2026-08-17): overview, traffic, endpoints, usage,
//! health. The overview also carries the control-plane inventory tiles
//! (2026-08-27) so the first page an operator sees answers "what is
//! deployed here" beside "how is it doing".

use super::{
    admin_auth, error_panel, kv, pill, render, store_note, window_of, window_picker, Tone,
    WindowParam,
};
use crate::charts::{self, Series};
use crate::reports_api;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use std::sync::Arc;

/// One count shown in an overview tile (ClearView U5).
///
/// A failed read is shown as `unavailable` with its reason in a notice
/// below the tiles, never as 0. A successful read of nothing is still 0.
struct TileCount {
    value: String,
    sub: String,
    note: String,
    /// The read succeeded (so `value` is a count, possibly 0).
    ok: bool,
}

fn tile_count<E: std::fmt::Display>(what: &str, read: Result<usize, E>, sub: &str) -> TileCount {
    match read {
        Ok(n) => TileCount {
            value: n.to_string(),
            sub: sub.to_string(),
            note: String::new(),
            ok: true,
        },
        Err(e) => TileCount {
            value: "unavailable".to_string(),
            sub: "read failed; see the notice below".to_string(),
            note: format!(
                r#"<div class="notice">{} unavailable: {}</div>"#,
                charts::esc(what),
                charts::esc(&e.to_string())
            ),
            ok: false,
        },
    }
}

/// An empty deployment, for the overview's task-first landing (ClearView
/// U11): every read succeeded, and the tenant has no runbook and no
/// collection in any status, no open session, no run awaiting approval or
/// running, and no block finding in 24 hours. Tokens, shapes and providers
/// are configuration, not content, and do not count. A failed read is never
/// empty: it shows the tiles with `unavailable` (U5).
pub(super) fn is_empty_deployment(
    counts: &munarium_core::Result<reports_api::ControlPlaneCounts>,
    other_reads_ok: bool,
) -> bool {
    other_reads_ok
        && counts.as_ref().is_ok_and(|c| {
            c.runbooks_total == 0
                && c.collections_total == 0
                && c.sessions_open == 0
                && c.runs_awaiting_approval == 0
                && c.runs_running == 0
                && c.findings_block_24h == 0
        })
}

/// The landing shown in place of the inventory tiles when the deployment is
/// empty: the three first tasks, each linked to its guide, and the
/// configuration that does exist, so no count is hidden.
pub(super) fn first_tasks(tokens: i64, shapes: &str, providers: &str) -> String {
    let tasks: String = super::FIRST_TASKS
        .iter()
        .map(|t| {
            format!(
                "<li>{} · {}</li>",
                super::link(&format!("{}{}", super::DOCS_BASE, t.doc), t.title),
                charts::esc(t.does)
            )
        })
        .collect();
    format!(
        r#"<div class="card"><p><strong>Nothing is deployed for this tenant yet:</strong> no runbook, collection, session, run or recent block finding. Start with one of these tasks; each link opens its guide.</p><ul>{tasks}</ul><p class="muted">Already configured: <a href="/admin/tokens">tokens active: {}</a> · <a href="/admin/runbooks">shapes: {}</a> · <a href="/admin/providers">providers: {}</a>.</p></div>"#,
        charts::esc(&tokens.to_string()),
        charts::esc(shapes),
        charts::esc(providers),
    )
}

/// One condition the overview's attention strip checks (ClearView U3):
/// what the count counts, where the detail lives, how serious a non-zero
/// count is, and the observed count — or why it could not be read.
pub(super) struct Check {
    // Only tenant checks explicitly tagged with a fixed key can appear on MCP.
    // Console labels, links and error text can contain arbitrary data.
    tenant_key: Option<&'static str>,
    pub what: String,
    pub href: String,
    pub tone: Tone,
    pub observed: Result<i64, String>,
}

impl Check {
    fn for_tenant(mut self, key: &'static str) -> Self {
        self.tenant_key = Some(key);
        self
    }

    pub(super) fn new(
        what: impl Into<String>,
        href: &str,
        tone: Tone,
        observed: Result<i64, String>,
    ) -> Self {
        Check {
            tenant_key: None,
            what: what.into(),
            href: href.to_string(),
            tone,
            observed,
        }
    }
}

/// The attention strip: only the abnormal, each with its count and a link
/// to its page. A check whose read failed is listed as unavailable — never
/// as zero, and never folded into "nothing needs attention".
pub(super) fn attention_strip(checks: &[Check], preview: bool) -> String {
    let mut needs = Vec::new();
    let mut unavailable = Vec::new();
    for c in checks {
        match &c.observed {
            Ok(n) if *n > 0 => needs.push(format!(
                "<li>{} {}</li>",
                pill(&n.to_string(), c.tone),
                super::link(&c.href, &c.what)
            )),
            Ok(_) => {}
            Err(reason) => unavailable.push(format!(
                r#"<li>{} {}: {}</li>"#,
                pill("unavailable", Tone::Neutral),
                super::link(&c.href, &c.what),
                charts::esc(reason)
            )),
        }
    }
    let read = checks.len() - unavailable.len();
    let summary = match (needs.is_empty(), unavailable.is_empty()) {
        (true, true) => format!(
            r#"<p>{} Nothing observed needs attention: {read} of {} checks read, each zero.</p>"#,
            pill("clear", Tone::Good),
            checks.len()
        ),
        (true, false) => format!(
            r#"<p>Nothing observed needs attention, but {} of {} checks could not be read, so this is not an all-clear.</p>"#,
            unavailable.len(),
            checks.len()
        ),
        (false, _) => String::new(),
    };
    let list = |items: &[String]| {
        if items.is_empty() {
            String::new()
        } else {
            format!("<ul>{}</ul>", items.concat())
        }
    };
    let more = if preview {
        let count = needs.len() + unavailable.len();
        needs.truncate(5);
        unavailable.truncate(5 - needs.len());
        format!(r#"<p><a href="/admin/attention">All attention items ({count})</a></p>"#)
    } else {
        String::new()
    };
    format!(
        r#"<section class="attention" aria-labelledby="attention-h"><h2 id="attention-h">needs attention</h2>{summary}{}{}{more}</section>"#,
        list(&needs),
        list(&unavailable)
    )
}

/// The checks the overview runs, in the order the strip lists them.
pub(super) async fn attention_checks(
    state: &AppState,
    tenant: &str,
    counts: &munarium_core::Result<reports_api::ControlPlaneCounts>,
    providers: &munarium_core::Result<Vec<munarium_api_types::ProviderModelsDto>>,
) -> Vec<Check> {
    let err = |e: &munarium_core::KernelError| e.to_string();
    let attention = reports_api::op_attention_counts(state, tenant).await;
    let table =
        |f: fn(&reports_api::AttentionCounts) -> i64| attention.as_ref().map(f).map_err(err);
    // Process state: whether THIS replica admits datastore traffic. Read
    // without I/O, so it is always observed.
    let readiness = state.datastore_readiness();
    let unserved = if readiness.admits() {
        0
    } else {
        readiness.blocking().len().max(1) as i64
    };
    let mut checks = vec![
        Check::new(
            "runs awaiting gate approval",
            "/admin/runbooks",
            Tone::Warn,
            counts
                .as_ref()
                .map(|c| c.runs_awaiting_approval)
                .map_err(err),
        ).for_tenant("runs_awaiting_approval"),
        Check::new(
            "blocking gate findings in the last 24 hours",
            "/admin/findings?severity=block",
            Tone::Bad,
            counts.as_ref().map(|c| c.findings_block_24h).map_err(err),
        ).for_tenant("blocking_findings_24h"),
        Check::new(
            "datastore scopes this replica cannot serve yet (it is not admitting datastore traffic)",
            "/admin/storage",
            Tone::Bad,
            Ok(unserved),
        ),
        Check::new(
            "applied provider configs whose credential does not resolve",
            "/admin/providers",
            Tone::Warn,
            providers
                .as_ref()
                .map(|list| {
                    list.iter()
                        .filter(|p| p.source == "applied" && !p.credential_ok)
                        .count() as i64
                })
                .map_err(err),
        ).for_tenant("unresolved_credentials"),
        Check::new(
            "index build jobs failed in the last 24 hours",
            "/admin/build-jobs",
            Tone::Bad,
            table(|a| a.build_jobs_failed_24h),
        ).for_tenant("failed_builds_24h"),
        Check::new(
            "index build attempts still marked running after their lease expired",
            "/admin/storage",
            Tone::Warn,
            table(|a| a.build_attempts_lapsed),
        ).for_tenant("lapsed_build_attempts"),
        Check::new(
            "guarded commands with an unresolved outcome (in progress, or lost and to be inspected)",
            &format!("{}ops/command-recovery.md", super::DOCS_BASE),
            Tone::Warn,
            table(|a| a.commands_unresolved),
        ).for_tenant("unresolved_commands"),
    ];
    if state.config.console_auth_exposed() {
        checks.push(Check::new(
            "Authentication disabled on a non-loopback listener",
            &format!("{}guides/getting-started.md", super::DOCS_BASE),
            Tone::Warn,
            Ok(1),
        ));
    }
    if tenant == munarium_store_pg::DEFAULT_TENANT && state.console.bootstrap_enabled() {
        checks.push(Check::new(
            "Bootstrap token still in use",
            &format!("{}guides/console-proxy-sign-on.md", super::DOCS_BASE),
            Tone::Warn,
            crate::console_bootstrap::active_hash(state)
                .await
                .map(|hash| i64::from(hash.is_some()))
                .map_err(|e| err(&e)),
        ));
    }
    if let Some(proxy) = &state.console.proxy {
        checks.push(Check::new(
            "operator identity mapping reload failed on this replica",
            "/admin/operators",
            Tone::Warn,
            Ok(i64::from(proxy.mapping.reload_failed().await)),
        ));
    }
    if let Some(undecided) = crate::sign_in_settings::undecided(state).await {
        checks.push(Check::new(
            "sign-in settings of this replica that two people have not approved",
            "/admin/approvals",
            Tone::Warn,
            undecided.map_err(|e| err(&e)),
        ));
    }
    checks
}

/// Counts from the same checks as Needs attention, without console identities,
/// deployment settings, links, or source errors.
pub(crate) async fn tenant_attention(
    state: &AppState,
    tenant: &str,
) -> Vec<(&'static str, Option<i64>)> {
    let (counts, providers) = tokio::join!(
        reports_api::op_control_plane_counts(state, tenant),
        crate::providers_api::op_list_providers(&state.providers, tenant)
    );
    attention_checks(state, tenant, &counts, &providers)
        .await
        .into_iter()
        .filter_map(|c| Some((c.tenant_key?, c.observed.ok())))
        .collect()
}

/// A stat tile that links to the page holding the detail.
fn tile_link(href: &str, label: &str, value: &str, sub: &str) -> String {
    format!(
        r#"<a class="tilelink" href="{}">{}</a>"#,
        charts::esc(href),
        charts::tile(label, value, sub)
    )
}

pub(super) async fn overview(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.as_str();

    // Control-plane inventory: the registries render on both stores; the
    // table-backed counts degrade to a note on the memory store.
    let local = async {
        let (shapes, providers, counts, traffic, sessions) = tokio::join!(
            crate::runbooks_api::op_list_shapes(&state, tenant),
            crate::providers_api::op_list_providers(&state.providers, tenant),
            reports_api::op_control_plane_counts(&state, tenant),
            reports_api::op_timeseries(&state, tenant, "24h", None),
            reports_api::op_sessions_report(&state, tenant, "24h"),
        );
        let checks = attention_checks(&state, tenant, &counts, &providers).await;
        (shapes, providers, counts, traffic, sessions, checks)
    };
    let ((shapes, provider_list, counts, traffic, sessions, mut checks), products, server_tile) = tokio::join!(
        local,
        super::attention::products(&state, &admin),
        super::attention::server_tile(&state),
    );
    let shapes = tile_count("shapes", shapes.map(|s| s.len()), "published");
    let providers = tile_count(
        "providers",
        provider_list.as_ref().map(|p| p.len()),
        "applied + defaults",
    );
    let read_notes = format!("{}{}", shapes.note, providers.note);
    let (product_tiles, product_checks) = products;
    checks.extend(product_checks);
    let attention = attention_strip(&checks, true);
    let products = format!(
        r#"<h2>products</h2><div class="tiles product-tiles">{server_tile}{product_tiles}</div>"#
    );
    let empty = is_empty_deployment(&counts, shapes.ok && providers.ok);
    let inventory = match counts {
        Ok(c) if empty => first_tasks(c.tokens_active, &shapes.value, &providers.value),
        Ok(c) => format!(
            r#"<div class="tiles">{}{}{}{}{}{}{}{}</div>{read_notes}"#,
            tile_link(
                "/admin/runbooks",
                "runbooks",
                &c.runbooks_active.to_string(),
                &format!("active of {} hosted", c.runbooks_total)
            ),
            tile_link("/admin/runbooks", "shapes", &shapes.value, &shapes.sub),
            tile_link(
                "/admin/collections",
                "collections",
                &c.collections_active.to_string(),
                "active"
            ),
            tile_link(
                "/admin/runbooks",
                "runs awaiting approval",
                &c.runs_awaiting_approval.to_string(),
                &format!("{} running", c.runs_running)
            ),
            tile_link(
                "/admin/sessions?state=open",
                "sessions open",
                &c.sessions_open.to_string(),
                ""
            ),
            tile_link(
                "/admin/tokens",
                "tokens active",
                &c.tokens_active.to_string(),
                "unexpired, unrevoked"
            ),
            tile_link(
                "/admin/providers",
                "providers",
                &providers.value,
                &providers.sub
            ),
            tile_link(
                "/admin/findings?severity=block",
                "block findings · 24h",
                &c.findings_block_24h.to_string(),
                "gate rejections"
            ),
        ),
        Err(e) => format!(
            r#"<div class="tiles">{}{}</div>{read_notes}{}"#,
            tile_link("/admin/runbooks", "shapes", &shapes.value, &shapes.sub),
            tile_link(
                "/admin/providers",
                "providers",
                &providers.value,
                &providers.sub
            ),
            store_note(&e)
        ),
    };

    let ts = match traffic {
        Ok(t) => t,
        Err(e) => {
            let body = format!(
                "{attention}{products}<h2>control plane</h2>{inventory}<h2>traffic</h2>{}",
                store_note(&e)
            );
            return render(&admin, "overview", "Overview", &body);
        }
    };
    let requests: i64 = ts.buckets.iter().map(|b| b.requests).sum();
    let errors: i64 = ts.buckets.iter().map(|b| b.errors_4xx + b.errors_5xx).sum();
    let err_rate = if requests > 0 {
        format!("{:.2}%", errors as f64 * 100.0 / requests as f64)
    } else {
        "–".into()
    };
    let p95 = ts
        .buckets
        .iter()
        .filter_map(|b| b.p95_latency_ms)
        .fold(0.0_f64, f64::max);
    let sessions = tile_count(
        "sessions opened",
        sessions.map(|s| {
            s.buckets
                .iter()
                .map(|b| b.sessions_opened.max(0) as usize)
                .sum::<usize>()
        }),
        "",
    );
    let depth = state
        .interactions_tx
        .max_capacity()
        .saturating_sub(state.interactions_tx.capacity());

    let labels: Vec<String> = ts.buckets.iter().map(|b| b.bucket.clone()).collect();
    let spark = charts::line_chart(
        &labels,
        ts.bucket_seconds,
        &[Series {
            name: "requests",
            color: "var(--s1)",
            points: ts.buckets.iter().map(|b| Some(b.requests as f64)).collect(),
        }],
    );
    let lat = charts::line_chart(
        &labels,
        ts.bucket_seconds,
        &[
            Series {
                name: "p50 ms",
                color: "var(--s1)",
                points: ts.buckets.iter().map(|b| b.p50_latency_ms).collect(),
            },
            Series {
                name: "p95 ms",
                color: "var(--s2)",
                points: ts.buckets.iter().map(|b| b.p95_latency_ms).collect(),
            },
        ],
    );
    let approvals = if admin
        .operator
        .as_ref()
        .is_some_and(|op| op.role.can_read("/admin/approvals"))
        && state
            .console
            .proxy
            .as_ref()
            .is_some_and(|p| !p.mapping.approvals.is_empty())
    {
        r#"<p><a href="/admin/approvals">Two-person approval</a></p>"#
    } else {
        ""
    };
    let body = format!(
        r#"{attention}{products}{approvals}<h2>control plane</h2>{inventory}
<h2>traffic · 24h</h2><div class="tiles">{}{}{}{}{}</div>{}
<h2>requests (24h)</h2><div class="card">{spark}</div>
<h2>latency (24h)</h2><div class="card">{lat}</div>"#,
        charts::tile("requests · 24h", &requests.to_string(), "all planes"),
        tile_link(
            "/admin/audit?errors=1",
            "error rate · 24h",
            &err_rate,
            "status ≥ 400"
        ),
        charts::tile("worst p95 · 24h", &format!("{p95:.0} ms"), "per bucket"),
        charts::tile("sessions opened · 24h", &sessions.value, &sessions.sub),
        charts::tile(
            "audit queue depth",
            &depth.to_string(),
            "this instance; drops on saturation"
        ),
        sessions.note,
    );
    render(&admin, "overview", "Overview", &body)
}

pub(super) async fn traffic(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WindowParam>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let window = window_of(&q);
    let ts = match reports_api::op_timeseries(&state, &admin.tenant.tenant_id, window, None).await {
        Ok(t) => t,
        Err(e) => return error_panel(&admin, "traffic", "Traffic", &e),
    };
    let labels: Vec<String> = ts.buckets.iter().map(|b| b.bucket.clone()).collect();
    let req_chart = charts::line_chart(
        &labels,
        ts.bucket_seconds,
        &[Series {
            name: "requests",
            color: "var(--s1)",
            points: ts.buckets.iter().map(|b| Some(b.requests as f64)).collect(),
        }],
    );
    // Errors are STATES, not series: the reserved status colors, with the
    // legend carrying the labels.
    let err_chart = charts::stacked_bars(
        &labels,
        ts.bucket_seconds,
        &[
            Series {
                name: "4xx",
                color: "var(--serious)",
                points: ts
                    .buckets
                    .iter()
                    .map(|b| Some(b.errors_4xx as f64))
                    .collect(),
            },
            Series {
                name: "5xx",
                color: "var(--critical)",
                points: ts
                    .buckets
                    .iter()
                    .map(|b| Some(b.errors_5xx as f64))
                    .collect(),
            },
        ],
    );
    let lat_chart = charts::line_chart(
        &labels,
        ts.bucket_seconds,
        &[
            Series {
                name: "p50 ms",
                color: "var(--s1)",
                points: ts.buckets.iter().map(|b| b.p50_latency_ms).collect(),
            },
            Series {
                name: "p95 ms",
                color: "var(--s2)",
                points: ts.buckets.iter().map(|b| b.p95_latency_ms).collect(),
            },
        ],
    );
    let table = charts::data_table(
        &["bucket", "requests", "4xx", "5xx", "p50 ms", "p95 ms"],
        &ts.buckets
            .iter()
            .map(|b| {
                vec![
                    b.bucket.clone(),
                    b.requests.to_string(),
                    b.errors_4xx.to_string(),
                    b.errors_5xx.to_string(),
                    b.p50_latency_ms.map_or("–".into(), |v| format!("{v:.0}")),
                    b.p95_latency_ms.map_or("–".into(), |v| format!("{v:.0}")),
                ]
            })
            .collect::<Vec<_>>(),
    );
    let body = format!(
        "{}<h2>requests</h2><div class=\"card\">{req_chart}</div>\
         <h2>errors</h2><div class=\"card\">{err_chart}</div>\
         <h2>latency</h2><div class=\"card\">{lat_chart}{table}</div>",
        window_picker("/admin/traffic", window)
    );
    render(&admin, "traffic", "Traffic", &body)
}

pub(super) async fn endpoints(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WindowParam>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let window = window_of(&q);
    let report = match reports_api::op_endpoints(&state, &admin.tenant.tenant_id, window, 20).await
    {
        Ok(t) => t,
        Err(e) => return error_panel(&admin, "endpoints", "Endpoints", &e),
    };
    let body = format!(
        "{}{}",
        window_picker("/admin/endpoints", window),
        endpoints_body(&report)
    );
    render(&admin, "endpoints", "Endpoints", &body)
}

/// The endpoints report body. Each row is a route template such as
/// `GET /v1/sessions/{id}` (F2), or the literal request line for rows
/// recorded before migration 0095, gRPC paths and unmatched requests.
fn endpoints_body(report: &munarium_api_types::EndpointsResponse) -> String {
    if report.rows.is_empty() {
        return r#"<div class="card"><div class="empty">no requests in this window</div></div>"#
            .into();
    }
    let volume = charts::hbar_rows(
        &report
            .rows
            .iter()
            .map(|r| {
                (
                    r.method.clone(),
                    r.requests as f64,
                    format!(
                        "{}, {:.1}% err",
                        if r.requests == 1 {
                            "request"
                        } else {
                            "requests"
                        },
                        r.error_rate * 100.0
                    ),
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut slow = report.rows.clone();
    slow.sort_by(|a, b| {
        b.p95_latency_ms
            .unwrap_or(0.0)
            .total_cmp(&a.p95_latency_ms.unwrap_or(0.0))
    });
    let slow_rows = charts::hbar_rows(
        &slow
            .iter()
            .take(10)
            .map(|r| {
                (
                    r.method.clone(),
                    r.p95_latency_ms.unwrap_or(0.0),
                    "ms p95".to_string(),
                )
            })
            .collect::<Vec<_>>(),
    );
    let table = charts::data_table(
        &["route", "requests", "error rate", "avg ms", "p95 ms"],
        &report
            .rows
            .iter()
            .map(|r| {
                vec![
                    r.method.clone(),
                    r.requests.to_string(),
                    format!("{:.2}%", r.error_rate * 100.0),
                    r.avg_latency_ms.map_or("–".into(), |v| format!("{v:.0}")),
                    r.p95_latency_ms.map_or("–".into(), |v| format!("{v:.0}")),
                ]
            })
            .collect::<Vec<_>>(),
    );
    format!(
        "<h2>top endpoints by volume</h2><div class=\"card\">{volume}</div>\
         <h2>slowest by p95</h2><div class=\"card\">{slow_rows}{table}</div>"
    )
}

pub(super) async fn usage(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WindowParam>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let group_by = q.group_by.as_deref().unwrap_or("uid");
    let rows =
        match reports_api::op_usage(&state, &admin.tenant.tenant_id, group_by, None, None).await {
            Ok(t) => t,
            Err(e) => return error_panel(&admin, "usage", "Usage", &e),
        };
    let picker: String = ["uid", "session", "runbook", "collection"]
        .iter()
        .map(|g| {
            if *g == group_by {
                format!("<strong>{g}</strong>")
            } else {
                format!(r#"<a href="/admin/usage?group_by={g}">{g}</a>"#)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let body = format!(
        r#"<div class="legend">group by: {picker}</div><h2>interactions (all time)</h2><div class="card">{}</div>"#,
        usage_card(&rows)
    );
    render(&admin, "usage", "Usage", &body)
}

/// The usage card. Every count names its unit, interactions or turns, so a
/// bar's number never stands alone.
fn usage_card(rows: &[munarium_api_types::UsageRow]) -> String {
    if rows.is_empty() {
        return r#"<div class="empty">no interactions recorded yet; each API request this tenant makes is counted here</div>"#
            .into();
    }
    let unit = |n: i64, one: &'static str, many: &'static str| if n == 1 { one } else { many };
    let bars = charts::hbar_rows(
        &rows
            .iter()
            .take(25)
            .map(|r| {
                // The bar draws the interaction count; the caption names it.
                (
                    r.key.clone(),
                    r.interactions as f64,
                    format!(
                        "{}, {} {}",
                        unit(r.interactions, "interaction", "interactions"),
                        r.turns,
                        unit(r.turns, "turn", "turns")
                    ),
                )
            })
            .collect::<Vec<_>>(),
    );
    let table = charts::data_table(
        &[
            "key",
            "interactions",
            "turns",
            "in tokens",
            "out tokens",
            "avg ms",
        ],
        &rows
            .iter()
            .map(|r| {
                vec![
                    r.key.clone(),
                    r.interactions.to_string(),
                    r.turns.to_string(),
                    r.completion_input_tokens_exact
                        .clone()
                        .unwrap_or_else(|| r.completion_input_tokens.to_string()),
                    r.completion_output_tokens_exact
                        .clone()
                        .unwrap_or_else(|| r.completion_output_tokens.to_string()),
                    r.avg_latency_ms.map_or("–".into(), |v| format!("{v:.0}")),
                ]
            })
            .collect::<Vec<_>>(),
    );
    format!("{bars}{table}")
}

pub(super) async fn health(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let ready = state.store_ready().await;
    let (pool_size, pool_idle) = state
        .pg_pool()
        .map(|p| (p.size().to_string(), p.num_idle().to_string()))
        .unwrap_or_else(|| ("–".into(), "–".into()));
    let depth = state
        .interactions_tx
        .max_capacity()
        .saturating_sub(state.interactions_tx.capacity());
    let store = match state.pg_pool() {
        Some(_) => "postgres",
        None => "memory",
    };
    // Process counters: this replica, every tenant. They belong here and not
    // on the tenant-scoped MCP page, which must not show other tenants'
    // activity volumes.
    let counter = |metric: &str, needle: &str| {
        charts::esc(&state.metrics.counter_sum(metric, needle).to_string())
    };
    let coverage = if state.pg_pool().is_none() {
        "memory store"
    } else if crate::interactions::ranges::short(&state.metrics) {
        "warning, fewer than two days prepared"
    } else {
        "at least two days prepared"
    };
    let mcp = kv(&[
        ("audit ranges", coverage.into()),
        (
            "oldest overdue audit range ends",
            match state
                .metrics
                .audit_overdue
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                0 => "none".into(),
                t => chrono::DateTime::from_timestamp(t as i64, 0)
                    .map_or_else(|| "unavailable".into(), |v| v.to_rfc3339()),
            },
        ),
        (
            "audit admission refusals",
            counter("munarium_mcp_audit_refusals_total", ""),
        ),
        (
            "load shed at MCP entry",
            counter("munarium_mcp_requests_total", "shed"),
        ),
        (
            "native interaction records dropped",
            counter("munarium_interactions_dropped_total", ""),
        ),
    ]);
    let scale = crate::scale_diagnostics::health_section(
        &crate::scale_diagnostics::op_scale_report(&state, &admin.tenant.tenant_id).await,
    );
    let body = format!(
        r#"<div class="tiles">{}{}{}{}{}{}</div>
{scale}
{export}
<h2>MCP and interaction records (this replica, all tenants, since start)</h2><div class="card">{mcp}</div>
<p><a href="/admin/settings">Effective configuration and settings</a></p>
<div class="notice">Process state only — never calls the paid <a href="/healthai">/healthai</a> probe.
Scrape target: <code>GET /metrics</code> on the ops plane (:9090).</div>"#,
        charts::tile("version", env!("CARGO_PKG_VERSION"), "munarium-server"),
        charts::tile("store", store, if ready { "ready" } else { "NOT READY" }),
        charts::tile("pool connections", &pool_size, "sqlx"),
        charts::tile("pool idle", &pool_idle, ""),
        charts::tile("audit queue depth", &depth.to_string(), "of 1024"),
        concurrency_tile(state.config.max_concurrency),
        export = state.metrics.export.health(),
    );
    render(&admin, "health", "Health", &body)
}

/// The concurrency ceiling tile. Its caption names the setting, which is
/// one long token: `<wbr>` break points let it wrap inside a narrow tile
/// instead of overflowing the card (F7).
fn concurrency_tile(max_concurrency: usize) -> String {
    format!(
        r#"<div class="tile"><div class="label">concurrency ceiling</div><div class="value">{max_concurrency}</div><div class="sub">per plane, MUNARIUM_<wbr>MAX_<wbr>CONCURRENCY</div></div>"#
    )
}

#[cfg(test)]
mod tests {
    //! ClearView U5 against the Phase 1 console fixture's failed-read cases.
    use super::*;
    use munarium_core::KernelError;

    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/clearview-phase1/v14-console.json"
    ));

    #[test]
    fn a_failed_read_is_unavailable_and_an_empty_read_is_zero() {
        let fixture: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        let cases = fixture["failed_reads"]["cases"].as_array().unwrap();
        let mut checked = 0;
        for c in cases {
            match c["v15"].as_str().unwrap() {
                "unavailable" => {
                    let got = tile_count(
                        c["tile"].as_str().unwrap(),
                        Err(KernelError::Storage("pool timed out <x>".into())),
                        "sub",
                    );
                    assert_eq!(got.value, "unavailable", "{}", c["case"]);
                    assert_ne!(got.value, c["expected_v14_value"].as_str().unwrap());
                    assert!(got.note.contains("unavailable"), "{}", got.note);
                    assert!(
                        got.note.contains("pool timed out &lt;x&gt;"),
                        "{}",
                        got.note
                    );
                    checked += 1;
                }
                v if v.starts_with("0 ") => {
                    let got = tile_count("shapes", Ok::<_, KernelError>(0), "published");
                    assert_eq!((got.value.as_str(), got.note.as_str()), ("0", ""));
                    assert_eq!(got.sub, "published");
                    checked += 1;
                }
                _ => {}
            }
        }
        assert_eq!(checked, 4, "fixture lost failed-read cases");
    }

    /// U11: the landing is shown only when every read succeeded and every
    /// content count is zero; tokens, shapes and providers do not count.
    #[test]
    fn only_a_fully_read_empty_deployment_gets_the_landing() {
        use reports_api::ControlPlaneCounts;
        let zero = ControlPlaneCounts {
            tokens_active: 3,
            ..Default::default()
        };
        assert!(is_empty_deployment(&Ok(zero), true));
        assert!(
            !is_empty_deployment(&Ok(zero), false),
            "a failed shapes/providers read"
        );
        assert!(!is_empty_deployment(
            &Err(KernelError::Storage("down".into())),
            true
        ));
        let nonzero: [fn(&mut ControlPlaneCounts); 6] = [
            |c| c.runbooks_total = 1,
            |c| c.collections_total = 1,
            |c| c.sessions_open = 1,
            |c| c.runs_awaiting_approval = 1,
            |c| c.runs_running = 1,
            |c| c.findings_block_24h = 1,
        ];
        for set in nonzero {
            let mut c = zero;
            set(&mut c);
            assert!(!is_empty_deployment(&Ok(c), true), "{c:?}");
        }
        let html = first_tasks(3, "0", "2");
        for t in super::super::FIRST_TASKS {
            assert!(
                html.contains(&format!(
                    r#"<a href="{}{}"{}>{}</a>"#,
                    super::super::DOCS_BASE,
                    t.doc,
                    super::super::DOC_LINK_ATTRS,
                    t.title
                )),
                "{html}"
            );
        }
        assert!(html.contains("tokens active: 3"), "{html}");
        assert!(html.contains("providers: 2"), "{html}");
    }

    fn check(what: &'static str, observed: Result<i64, String>) -> Check {
        Check::new(what, "/admin/x?a=1&b=2", Tone::Warn, observed)
    }

    /// U3: zero is not listed, a count is listed with its label and link,
    /// and a failed read is unavailable: never 0, never an all-clear.
    #[test]
    fn the_attention_strip_lists_only_the_abnormal_and_never_hides_a_failed_read() {
        let clear = attention_strip(
            &[check("runs waiting", Ok(0)), check("findings", Ok(0))],
            false,
        );
        assert!(
            clear.contains("Nothing observed needs attention: 2 of 2 checks read"),
            "{clear}"
        );
        assert!(
            clear.contains(r#"<span class="badge good">clear</span>"#),
            "{clear}"
        );
        assert!(!clear.contains("<li>"), "{clear}");

        let needs = attention_strip(
            &[check("runs waiting", Ok(3)), check("findings", Ok(0))],
            false,
        );
        assert!(
            needs.contains(
                r#"<li><span class="badge warn">3</span> <a href="/admin/x?a=1&amp;b=2">runs waiting</a></li>"#
            ),
            "{needs}"
        );
        assert!(
            !needs.contains("findings"),
            "a zero is not abnormal: {needs}"
        );
        assert!(!needs.contains("Nothing observed"), "{needs}");

        let failed = attention_strip(
            &[
                check("runs waiting", Ok(0)),
                check("findings", Err("needs the postgres store <x>".into())),
            ],
            false,
        );
        assert!(
            failed.contains(">findings</a>: needs the postgres store &lt;x&gt;"),
            "{failed}"
        );
        assert!(
            failed.contains("1 of 2 checks could not be read, so this is not an all-clear"),
            "{failed}"
        );
        assert!(!failed.contains("badge good"), "{failed}");
        assert!(
            !failed.contains(">0<"),
            "a failed read never reads as zero: {failed}"
        );
    }

    /// S-03 (F2): the endpoints page labels its rows as routes and shows the
    /// template once; an empty window says so instead of drawing nothing.
    #[test]
    fn endpoints_rows_are_routes_and_an_empty_window_says_so() {
        let row = |method: &str, requests: i64| munarium_api_types::EndpointRow {
            method: method.into(),
            requests,
            error_rate: 0.5,
            avg_latency_ms: Some(12.0),
            p95_latency_ms: Some(40.0),
        };
        let html = endpoints_body(&munarium_api_types::EndpointsResponse {
            next_cursor: None,
            window: "24h".into(),
            rows: vec![
                row("GET /v1/sessions/{id}", 2),
                row("GET /v1/sessions/ses-old", 1),
            ],
        });
        assert!(html.contains("<th>route</th>"), "{html}");
        assert!(!html.contains("<th>method</th>"), "{html}");
        assert!(html.contains("GET /v1/sessions/{id}"), "{html}");
        assert!(html.contains("requests, 50.0% err"), "{html}");
        // One request is singular, as on the usage page.
        assert!(html.contains("request, 50.0% err"), "{html}");
        assert!(!html.contains("1 requests"), "{html}");

        let empty = endpoints_body(&munarium_api_types::EndpointsResponse {
            next_cursor: None,
            window: "1h".into(),
            rows: vec![],
        });
        assert!(empty.contains("no requests in this window"), "{empty}");
        assert!(!empty.contains("<table"), "{empty}");
    }

    /// S-03: every usage count names its unit.
    #[test]
    fn usage_counts_name_their_units() {
        let row = |key: &str, interactions: i64, turns: i64| munarium_api_types::UsageRow {
            certified_answers: None,
            key: key.into(),
            interactions,
            turns,
            completion_input_tokens: 0,
            completion_input_tokens_exact: None,
            completion_output_tokens: 0,
            completion_output_tokens_exact: None,
            avg_latency_ms: None,
        };
        let html = usage_card(&[row("alice", 7, 3), row("bob", 1, 1)]);
        assert!(html.contains("interactions, 3 turns"), "{html}");
        assert!(html.contains("interaction, 1 turn<"), "{html}");
        let empty = usage_card(&[]);
        assert!(empty.contains("no interactions recorded yet"), "{empty}");
    }

    /// S-03 (F7): the concurrency caption can break inside its one long
    /// setting name, so it stays inside a narrow tile.
    #[test]
    fn the_concurrency_caption_can_wrap_inside_its_tile() {
        let html = concurrency_tile(64);
        assert!(html.contains(r#"<div class="value">64</div>"#), "{html}");
        assert!(
            html.contains("MUNARIUM_<wbr>MAX_<wbr>CONCURRENCY"),
            "the setting name needs break points: {html}"
        );
        assert!(!html.contains("MUNARIUM_MAX_CONCURRENCY"), "{html}");
    }
}
