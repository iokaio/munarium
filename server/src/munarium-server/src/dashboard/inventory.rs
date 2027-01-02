// SPDX-License-Identifier: Apache-2.0
//! The control-plane inventory pages (2026-08-27): providers, collections
//! (+ bulk uploads), sessions (+ turn-by-turn detail), capability tokens
//! (list / issue / revoke — the management-plane actions), the audit trail,
//! and the persisted gate findings. Reads and writes share the operations
//! used by the REST API.

use super::states::{self, FormRefusal, Review};
use super::{
    action, admin_auth, complete_result, csrf_field, csrf_ok, error_panel, html_table, json_block,
    kv, link, notice, opt, pill, pre, render, render_with_actions, severity_badge, short,
    stale_form, store_note, window_of, CsrfOnlyForm, Tone,
};
use crate::charts::{self, esc};
use crate::collections_api::{op_collection_indexes, INDEX_VERSIONS_SHOWN};
use crate::console_audit::{self, Completion, ServerAction};
use crate::error::ApiError;
use crate::reports_api;
use crate::state::AppState;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use munarium_api_types as dto;
use munarium_core::{types::Severity, KernelError};
use munarium_limits::Limit;
use munarium_store_pg::reports;
use std::collections::HashMap;
use std::sync::Arc;

fn list_or_dash(items: &[String]) -> String {
    if items.is_empty() {
        "—".into()
    } else {
        esc(&items.join(", "))
    }
}

/// A console list URL with its query parameters percent-encoded; empty
/// values are left out. The result is a URL, not HTML — callers escape it.
fn list_href(path: &str, params: &[(&str, Option<&str>)]) -> String {
    let qs: Vec<String> = params
        .iter()
        .filter_map(|(k, v)| {
            v.filter(|v| !v.is_empty())
                .map(|v| format!("{k}={}", urlencode(v)))
        })
        .collect();
    if qs.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", qs.join("&"))
    }
}

/// The bound under every paginated list (ClearView U8): how many rows this
/// page shows of how many match, a link back to the newest page when this
/// is not it, and an "older" link when more rows exist. The lists count up to
/// [`reports::COUNTED`] only.
fn pager(shown: usize, total: i64, newest: Option<String>, older: Option<String>) -> String {
    let total = if total > reports::COUNTED {
        "more than 10,000".to_string()
    } else {
        total.to_string()
    };
    let newest = newest
        .map(|h| format!(r#" · <a href="{}">← newest</a>"#, esc(&h)))
        .unwrap_or_default();
    let older = older
        .map(|h| format!(r#" · <a href="{}">older →</a>"#, esc(&h)))
        .unwrap_or_default();
    format!(
        r#"<p class="legend pager">showing {shown} of {total}, newest first{newest}{older}</p>"#
    )
}

// ---------------------------------------------------------------------------
// providers
// ---------------------------------------------------------------------------

/// The providers legend (F8): one sentence-level block. Its text is wrapped
/// in a single `<span>` because `.legend` is a flex row, which split the
/// 1.5.3 legend into columns at the inline `<code>`.
const PROVIDERS_LEGEND: &str = r#"<div class="legend"><span>source: applied = a tenant ProviderConfig (POST /v1/providers); default = synthesized from the family's MUNARIUM_SECRET_* env var. The reserved config name <code>default</code> resolves anthropic → openai → openrouter, first usable credential wins. Ollama uses an applied config with an explicit endpoint and model; credential readiness also includes local endpoints that need no key.</span></div>"#;

fn spend_totals(row: &munarium_api_types::CostRow) -> (String, String) {
    (
        row.input_tokens_exact
            .clone()
            .unwrap_or_else(|| row.input_tokens.to_string()),
        row.output_tokens_exact
            .clone()
            .unwrap_or_else(|| row.output_tokens.to_string()),
    )
}

pub(super) async fn providers(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.as_str();
    // Applied configs + env-backed defaults: free introspection, zero
    // provider calls, credentialRef never echoed — only whether it resolves.
    let configs = match crate::providers_api::op_list_providers(&state.providers, tenant).await {
        Ok(list) => html_table(
            &[
                "config",
                "family",
                "source",
                "credential",
                "fast tier",
                "capable tier",
                "frontier tier",
            ],
            &list
                .iter()
                .map(|p| {
                    vec![
                        if p.provider == munarium_providers::openai_compatible::KIND {
                            super::inference::endpoint_link(&p.name)
                        } else {
                            format!("<code>{}</code>", esc(&p.name))
                        },
                        esc(&p.provider),
                        esc(&p.source),
                        if p.credential_ok {
                            r#"<span class="swatch" style="background:var(--good)"></span> resolves"#.into()
                        } else {
                            r#"<span class="swatch" style="background:var(--critical)"></span> missing"#.into()
                        },
                        opt(&p.fast),
                        opt(&p.capable),
                        opt(&p.frontier),
                    ]
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => store_note(&e),
    };
    let spend = match reports_api::op_cost(&state, tenant, None, None).await {
        Ok(rows) => {
            let bars = charts::hbar_rows(
                &rows
                    .iter()
                    .map(|r| {
                        let (input, output) = spend_totals(r);
                        (
                            format!("{}/{}", r.provider, r.model),
                            // Only the bar width is approximate. Keep its label exact.
                            (input.parse::<f64>().unwrap_or_default()
                                + output.parse::<f64>().unwrap_or_default())
                            .min(f64::MAX),
                            format!("in {input} / out {output}"),
                        )
                    })
                    .collect::<Vec<_>>(),
            );
            let table = charts::data_table(
                &[
                    "provider",
                    "model",
                    "turns",
                    "overridden",
                    "in tokens",
                    "out tokens",
                ],
                &rows
                    .iter()
                    .map(|r| {
                        let (input, output) = spend_totals(r);
                        vec![
                            r.provider.clone(),
                            r.model.clone(),
                            r.turns.to_string(),
                            r.overridden_turns.to_string(),
                            input,
                            output,
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            format!("{bars}{table}")
        }
        Err(e) => store_note(&e),
    };
    let body = format!(
        r#"<h2>configured providers</h2><div class="card">{configs}</div>
{PROVIDERS_LEGEND}
<h2>completion token spend by provider/model (all time)</h2><div class="card">{spend}</div>
<div class="notice">Token facts only — dollar pricing lives upstream. Live provider probes are <a href="/healthai">/healthai</a> (legacy mode probes cloud defaults; managed diagnostics mode probes capped tenant configs with management access. Named provider health checks do not request completions).</div>"#
    );
    render(&admin, "providers", "Providers", &body)
}

// ---------------------------------------------------------------------------
// collections
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// collection facts (ClearView U6)
// ---------------------------------------------------------------------------

/// The independent operational facts of one collection, each rendered on
/// its own (ClearView U6). One badge cannot carry them: an active
/// collection can have no active index version, an active version can be
/// served by either engine, the serving artifact can be resident on one
/// replica and not another, and a build can run in any of those states.
pub(super) struct CollectionFacts {
    /// Whether the collection itself is active or retired.
    pub status: String,
    /// Whether an active index version exists, and which.
    pub active_index: String,
    /// Which engine the rollout selector routes this collection to.
    pub engine: String,
    /// Whether the active version's serving artifact is in this replica's
    /// local cache.
    pub residency: String,
    /// Build jobs for the collection, running and queued, each labeled.
    pub builds: String,
    /// When a source was last bound to the collection.
    pub last_bound: String,
    /// The inference binding's state, or that there is none.
    pub inference: String,
}

/// Whether this replica's local (L1) cache holds an artifact. Process state,
/// read without I/O; `Err` says why this replica does not track residency.
fn resident_here(
    state: &AppState,
    tenant: &str,
    version: &str,
    artifact: &str,
) -> Result<bool, String> {
    let Some(parts) = state.datastore_parts() else {
        return Err(format!(
            "not tracked: this replica runs {} mode with no datastore cache",
            state.retrieval_mode_str()
        ));
    };
    Ok(parts
        .cache
        .resident(&munarium_datastore::ArtifactCacheKey::new(
            crate::datastore_builds::tenant_path_hash(tenant),
            version,
            artifact,
        ))
        .is_some())
}

fn unavailable(reason: &str) -> String {
    format!(
        r#"{} <span class="muted">{}</span>"#,
        pill("unavailable", Tone::Neutral),
        esc(reason)
    )
}

/// Render the facts. `ops` is the table-backed read (or why it failed);
/// `resident` answers residency for (version, artifact) on this replica.
pub(super) fn collection_facts(
    c: &dto::CollectionDto,
    ops: Result<&reports_api::CollectionOps, &str>,
    resident: &dyn Fn(&str, &str) -> Result<bool, String>,
) -> CollectionFacts {
    let status = pill(
        &c.status,
        if c.status == "active" {
            Tone::Good
        } else {
            Tone::Warn
        },
    );
    let active_index = match (&c.active_index, &ops) {
        (Some(_), Ok(o)) if o.active_version.is_none() => format!(
            "{} named, but no active version row exists",
            pill("missing", Tone::Bad)
        ),
        (Some(id), _) => format!(
            r#"{} <code>{}</code>"#,
            pill("exists", Tone::Good),
            esc(&short(id, 16))
        ),
        (None, _) => format!(
            "{} searches find nothing until a cutover",
            pill("none", Tone::Warn)
        ),
    };
    let (engine, residency, builds, last_bound, inference) = match ops {
        Err(reason) => (
            unavailable(reason),
            unavailable(reason),
            unavailable(reason),
            unavailable(reason),
            unavailable(reason),
        ),
        Ok(o) => {
            let datastore = o.serving_engine.as_deref() == Some("datastore");
            let engine = match &o.serving_engine {
                None => format!(
                    r#"{} <span class="muted">default: no rollout row</span>"#,
                    pill("postgres", Tone::Neutral)
                ),
                Some(e) => pill(e, Tone::Neutral),
            };
            let residency = match (&o.active_version, &o.serving_artifact) {
                (None, _) => r#"<span class="muted">no active version</span>"#.to_string(),
                (Some(_), None) => {
                    r#"<span class="muted">no serving artifact bound</span>"#.to_string()
                }
                (Some(v), Some(a)) => match resident(v, a) {
                    Ok(true) => pill("resident", Tone::Good),
                    Ok(false) => pill(
                        "not resident",
                        if datastore { Tone::Warn } else { Tone::Neutral },
                    ),
                    Err(why) => format!(r#"<span class="muted">{}</span>"#, esc(&why)),
                },
            };
            let builds = format!(
                "{} running · {} queued",
                if o.builds_running > 0 {
                    pill(&o.builds_running.to_string(), Tone::Warn)
                } else {
                    "0".to_string()
                },
                o.builds_pending
            );
            let last_bound = match &o.last_bound_at {
                Some(at) => esc(at),
                None => r#"<span class="muted">no document bound yet</span>"#.to_string(),
            };
            let inference = match o.inference_state.as_deref() {
                None => {
                    r#"<span class="muted">not bound to an inference endpoint</span>"#.to_string()
                }
                Some(s) => pill(
                    s,
                    match s {
                        "enrolled" => Tone::Good,
                        "rolled_back" => Tone::Warn,
                        _ => Tone::Neutral,
                    },
                ),
            };
            (engine, residency, builds, last_bound, inference)
        }
    };
    CollectionFacts {
        status,
        active_index,
        engine,
        residency,
        builds,
        last_bound,
        inference,
    }
}

/// One row of the collections list (F5): six columns, so that none wraps
/// at 1440 px. Shape, access level, compartments, serving engine,
/// residency, build jobs and creation time are on the collection's page.
/// The id sits under the name and never breaks mid-token.
fn collection_row(c: &dto::CollectionDto, f: CollectionFacts) -> Vec<String> {
    vec![
        format!(
            r#"{}<br><code style="white-space:nowrap">{}</code>"#,
            link(&format!("/admin/collections/{}", c.id), &c.name),
            esc(&c.id)
        ),
        f.status,
        f.active_index,
        c.source_count.to_string(),
        f.last_bound,
        f.inference,
    ]
}

const COLLECTION_HEADERS: &[&str] = &[
    "collection",
    "status",
    "active index",
    "documents",
    "last source bound",
    "inference",
];

pub(super) async fn collections(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.as_str();
    let ops = reports_api::op_collection_ops(&state, tenant, None)
        .await
        .map_err(|e| e.to_string());
    let resident = |v: &str, a: &str| resident_here(&state, tenant, v, a);
    let table = match crate::collections_api::op_list_collections(&state, tenant).await {
        Ok(list) => {
            let rows: Vec<Vec<String>> = list
                .iter()
                .map(|c| {
                    let o = match &ops {
                        Ok(all) => all
                            .iter()
                            .find(|o| o.collection_id == c.id)
                            .ok_or("no operational row for this collection"),
                        Err(e) => Err(e.as_str()),
                    };
                    collection_row(c, collection_facts(c, o, &resident))
                })
                .collect();
            let note = match &ops {
                Err(e) if !rows.is_empty() => format!(
                    r#"<div class="notice">last source bound and inference unavailable: {}</div>"#,
                    esc(e)
                ),
                _ => String::new(),
            };
            format!("{}{note}", html_table(COLLECTION_HEADERS, &rows))
        }
        Err(e) => store_note(&e),
    };
    let bulk = match crate::ingest_api::op_recent_bulk_uploads(&state, tenant, 20).await {
        Ok(rows) => html_table(
            &[
                "bulk session",
                "label",
                "status",
                "files declared",
                "files stored",
                "files skipped (already held)",
                "files failed",
                "files pending",
                "opened by",
                "opened",
                "expires",
                "completed",
            ],
            &rows
                .iter()
                .map(|b| {
                    vec![
                        format!("<code>{}</code>", esc(&b.bulk_id)),
                        opt(&b.label),
                        esc(&b.status),
                        b.total.to_string(),
                        b.stored.to_string(),
                        b.skipped.to_string(),
                        b.failed.to_string(),
                        b.pending.to_string(),
                        esc(&b.created_by),
                        esc(&b.created_at),
                        esc(&b.expires_at),
                        opt(&b.completed_at),
                    ]
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => store_note(&e),
    };
    let body = format!(
        r#"<h2>collections</h2><div class="card">{table}</div>
<div class="legend"><span>documents = sources bound to the collection; last source bound = when one was last bound. Open a collection for its shape, access level, compartments, serving engine, whether its serving artifact is in this replica's cache, and its build jobs. Physical index data is never deleted by any API — retirement is soft.</span></div>
<h2>recent bulk upload sessions</h2><div class="card">{bulk}</div>"#
    );
    render(&admin, "collections", "Collections", &body)
}

pub(super) async fn collection(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.as_str();
    let c = match crate::collections_api::op_get_collection(&state, tenant, &id).await {
        Ok(c) => c,
        Err(e) => return error_panel(&admin, "collections", "Collection", &e),
    };
    let collection_path = collection_path(&c.id);
    let indexes = match op_collection_indexes(&state, tenant, &c.id, None).await {
        Ok(rows) => newest(rows.len(), INDEX_VERSIONS_SHOWN, "index versions") + &states::stacked_table(
            &[
                "index version",
                "active",
                "watermark seq",
                "built",
                "manifest",
                "activation",
            ],
            &rows
                .iter()
                .map(|r| {
                    vec![
                        format!("<code>{}</code>", esc(&r.id)),
                        if r.active {
                            r#"<span class="swatch" style="background:var(--good)"></span> active"#
                                .into()
                        } else {
                            "—".into()
                        },
                        r.watermark_seq.to_string(),
                        states::timestamp_text(&r.built_at),
                        format!(
                            "<details><summary>manifest</summary>{}</details>",
                            json_block(&r.manifest)
                        ),
                        if r.active || admin.read_only() {
                            "—".into()
                        } else {
                            link(
                                &list_href(
                                    &CollectionAction::ActivateIndex.path(&collection_path),
                                    &[("version", Some(&r.id))],
                                ),
                                "review activation (rw credential required)",
                            )
                        },
                    ]
                })
                .collect::<Vec<_>>(),
            "No built index versions. Run an index build to create a version.",
        ),
        Err(e) => store_note(&e),
    };
    let runbooks = match crate::runbooks_api::op_list_runbooks(&state, tenant, true).await {
        Ok(list) => {
            let refs: Vec<String> = list
                .iter()
                .filter(|r| r.collections.iter().any(|rc| rc.name == c.name))
                .map(|r| {
                    link(
                        &format!("/admin/runbooks/{}", r.runbook_ref),
                        &r.runbook_ref,
                    )
                })
                .collect();
            if refs.is_empty() {
                "<div class=\"empty\">no runbook declares this collection</div>".into()
            } else {
                refs.join(" · ")
            }
        }
        Err(e) => store_note(&e),
    };
    let ops = reports_api::op_collection_ops(&state, tenant, Some(&c.id))
        .await
        .map_err(|e| e.to_string());
    let facts = collection_facts(
        &c,
        match &ops {
            Ok(rows) => rows.first().ok_or("no operational row for this collection"),
            Err(e) => Err(e.as_str()),
        },
        &|v: &str, a: &str| resident_here(&state, tenant, v, a),
    );
    let inference = collection_inference_panel(&state, &admin, &c.id, &collection_path).await;
    let activate_help = format!(
        "<p>A built index can be activated with a same-tenant <code>rw</code> credential. Use <code>POST /v1/collections/{}/activate-index</code> or <code>mmctl datastore activate {} &lt;version&gt; &lt;expected-active|--no-active&gt;</code>.</p>",
        super::path_segment(&c.id), esc(&c.id),
    );
    let body = format!(
        r#"<div class="card">{}</div>
<h2>operational state</h2><div class="card">{}</div>
<h2>index versions</h2><div class="card">{indexes}{activate_help}</div>
<h2>inference binding</h2>{inference}
<h2>runbooks reaching this collection</h2><div class="card">{runbooks}</div>
{}"#,
        kv(&[
            ("collection", format!("<code>{}</code>", esc(&c.id))),
            ("name", esc(&c.name)),
            (
                "shape",
                link(&format!("/admin/shapes/{}", c.shape_ref), &c.shape_ref)
            ),
            ("access level", c.access_level.to_string()),
            ("compartments", list_or_dash(&c.compartments)),
            ("description", opt(&c.description)),
            ("bound sources", c.source_count.to_string()),
            ("created", esc(&c.created_at)),
        ]),
        kv(&[
            ("collection status", facts.status),
            ("active index version", facts.active_index),
            ("serving engine", facts.engine),
            (
                "serving artifact on this replica",
                format!(
                    r#"{} <span class="muted">(instance <code>{}</code>)</span>"#,
                    facts.residency,
                    esc(&admin.instance)
                ),
            ),
            ("build jobs", facts.builds),
        ]),
        complete_result(
            &format!("GET /v1/collections/{}", super::path_segment(&c.id)),
            None,
            "no mmctl command reads a collection; use the API request",
            serde_json::to_value(&c).ok().as_ref(),
        ),
    );
    render(
        &admin,
        "collections",
        &format!("Collection {}", c.name),
        &body,
    )
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum CollectionAction {
    ActivateIndex,
    Enroll,
    Rollback,
}

impl CollectionAction {
    fn segment(self) -> &'static str {
        match self {
            Self::ActivateIndex => "activate-index",
            Self::Enroll => "enroll",
            Self::Rollback => "rollback",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::ActivateIndex => "collection.index.activate",
            Self::Enroll => "inference.enroll",
            Self::Rollback => "inference.rollback",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ActivateIndex => "Activate index",
            Self::Enroll => "Enroll in inference",
            Self::Rollback => "Roll back inference",
        }
    }

    fn audit(self, id: &str) -> ServerAction<'_> {
        match self {
            Self::ActivateIndex => ServerAction::CollectionIndexActivate(id),
            Self::Enroll => ServerAction::InferenceEnroll(id),
            Self::Rollback => ServerAction::InferenceRollback(id),
        }
    }

    fn path(self, collection: &str) -> String {
        format!("{collection}/actions/{}", self.segment())
    }

    fn api(self, id: &str) -> String {
        let namespace = if matches!(self, Self::ActivateIndex) {
            ""
        } else {
            "/inference"
        };
        format!(
            "POST /v1/collections/{}{namespace}/{}",
            super::path_segment(id),
            self.segment()
        )
    }

    fn cli(self, id: &str, request: &CollectionRequest) -> String {
        match request {
            CollectionRequest::Activate(r) => format!(
                "mmctl datastore activate {id} {} {}",
                r.index_version_id,
                r.expected_active.as_deref().unwrap_or("--no-active"),
            ),
            CollectionRequest::Inference(revision) => {
                format!("mmctl inference {} {id} {revision}", self.segment())
            }
        }
    }
}

fn collection_path(id: &str) -> String {
    format!("/admin/collections/{}", super::path_segment(id))
}

fn binding_summary(binding: &dto::inference::CollectionInferenceDto) -> String {
    let stages = binding
        .stages
        .iter()
        .map(|stage| format!("{}: {} ({})", stage.stage, stage.model, stage.state))
        .collect::<Vec<_>>();
    kv(&[
        ("binding state", esc(&binding.state)),
        ("endpoint", opt(&binding.provider_config)),
        ("revision", binding.revision.to_string()),
        ("stages", list_or_dash(&stages)),
        ("active index", opt(&binding.active_index_id)),
        ("semantic index", opt(&binding.semantic_index_id)),
        ("prior index", opt(&binding.prior_index_id)),
    ])
}

async fn collection_inference_panel(
    state: &AppState,
    admin: &super::AdminCtx,
    id: &str,
    collection_path: &str,
) -> String {
    if state.pg_pool().is_none() {
        return r#"<div class="card" data-state="not-configured">Inference bindings require the PostgreSQL store.</div>"#.into();
    }
    let binding = match state.inference_for(&admin.tenant.tenant_id) {
        Ok(scope) => crate::inference::describe(&scope, id).await,
        Err(e) => Err(e),
    };
    match binding {
        Ok(binding) if binding.state == "unbound" => format!(
            r#"<div class="card" data-state="empty">Not bound to an inference endpoint. Use <code>PUT /v1/collections/{id}/inference</code> or <code>mmctl inference bind {id} binding.json</code>.</div>"#,
            id = super::path_segment(id),
        ),
        Ok(binding) => {
            let operation = if binding.state == "enrolled" {
                CollectionAction::Rollback
            } else {
                CollectionAction::Enroll
            };
            let review = action(
                admin,
                link(&operation.path(collection_path), operation.label()),
            );
            format!(
                r#"<div class="card">{}{review}</div>"#,
                binding_summary(&binding)
            )
        }
        Err(e) => format!(
            r#"<div class="card" data-state="error">Could not read the inference binding. {}</div>"#,
            super::problem_of(&e),
        ),
    }
}

enum CollectionRequest {
    Activate(dto::CollectionIndexActivateRequest),
    Inference(u64),
}

impl CollectionRequest {
    fn json(&self) -> serde_json::Value {
        match self {
            Self::Activate(r) => serde_json::json!(r),
            Self::Inference(revision) => serde_json::json!({"expected_revision": revision}),
        }
    }
}

#[derive(Default, serde::Deserialize)]
pub(super) struct CollectionReviewQuery {
    #[serde(default)]
    version: String,
}

#[derive(serde::Deserialize)]
pub(super) struct CollectionConfirmForm {
    #[serde(default)]
    _csrf: String,
    #[serde(default)]
    plan: String,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    version: String,
    // Deliberately no Debug implementation or rendered value.
    #[serde(default)]
    rw_token: String,
}

async fn collection_action_plan(
    state: &AppState,
    tenant: &str,
    id: &str,
    operation: CollectionAction,
    version: &str,
) -> munarium_core::Result<(CollectionRequest, String)> {
    let collection = crate::collections_api::op_get_collection(state, tenant, id).await?;
    if collection.id != id {
        return Err(KernelError::NotFound {
            kind: "collection",
            id: id.into(),
        });
    }
    if matches!(operation, CollectionAction::ActivateIndex) {
        let versions = op_collection_indexes(state, tenant, id, Some(version)).await?;
        let selected = versions
            .iter()
            .find(|row| row.id == version)
            .ok_or_else(|| KernelError::NotFound {
                kind: "index-version",
                id: version.into(),
            })?;
        let active = state
            .retrieval_for(tenant)?
            .active_collection_index(id)
            .await?;
        if active.as_deref() == Some(version) {
            return Err(KernelError::InvalidInput(
                "This index is already active.".into(),
            ));
        }
        let pool = crate::runbooks_api::pool(state)?;
        let documents =
            munarium_store_pg::collections::indexed_documents(pool, tenant, id, version).await?;
        let details = kv(&[
            ("collection", esc(id)),
            (
                "current active index",
                active
                    .as_deref()
                    .map_or_else(|| "no active index".into(), esc),
            ),
            ("index to activate", esc(version)),
            ("built", states::timestamp_text(&selected.built_at)),
            ("indexed documents", documents.to_string()),
        ]);
        return Ok((
            CollectionRequest::Activate(dto::CollectionIndexActivateRequest {
                index_version_id: version.into(),
                expected_active: active,
            }),
            details,
        ));
    }
    let binding = crate::inference::describe(&state.inference_for(tenant)?, id).await?;
    let Some(provider) = &binding.provider_config else {
        return Err(KernelError::InvalidInput(
            "This collection has no inference binding.".into(),
        ));
    };
    if (binding.state == "enrolled") != matches!(operation, CollectionAction::Rollback) {
        return Err(KernelError::InvalidInput(
            "The binding is no longer in the state required for this action.".into(),
        ));
    }
    let probe = crate::inference::current_probe_summary(&state.inference, tenant, provider).await?;
    let probe = match probe {
        Some((at, true)) => format!("passed at {}", states::timestamp(&at)),
        Some((at, false)) => format!("failed at {}", states::timestamp(&at)),
        None => "no probe for the current endpoint configuration".into(),
    };
    Ok((
        CollectionRequest::Inference(binding.revision),
        format!(
            "{}{}",
            binding_summary(&binding),
            kv(&[("current conformance probe", probe)])
        ),
    ))
}

fn collection_action_error(
    admin: &super::AdminCtx,
    operation: CollectionAction,
    path: &str,
    error: &KernelError,
    result: &str,
) -> Response {
    let (status, problem) = crate::error::to_problem(error);
    let (state, message) = if status.is_client_error() {
        (
            "refused",
            problem
                .detail
                .as_deref()
                .unwrap_or("The action was refused."),
        )
    } else if status == StatusCode::SERVICE_UNAVAILABLE {
        (
            "unreachable",
            "The action service is unavailable. Check the console action log.",
        )
    } else {
        (
            "error",
            "The server could not complete this request. Check the console action log.",
        )
    };
    let body = format!(
        r#"<div class="notice" data-state="{state}">{} {}</div><p>{}</p>{result}"#,
        esc(message),
        super::problem_of(error),
        link(path, "back to collection"),
    );
    (
        status,
        render(admin, "collections", operation.label(), &body),
    )
        .into_response()
}

fn collection_failure(error: &KernelError) -> Completion {
    let (status, _) = crate::error::to_problem(error);
    let problem = crate::error::problem_slug(error);
    if status.is_client_error() {
        Completion::Refused(problem)
    } else if status == StatusCode::SERVICE_UNAVAILABLE {
        Completion::Unreachable(problem)
    } else {
        Completion::Failed
    }
}

pub(super) async fn collection_action_review(
    State(state): State<Arc<AppState>>,
    Path((id, operation)): Path<(String, CollectionAction)>,
    Query(query): Query<CollectionReviewQuery>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let path = collection_path(&id);
    let (request, details) = match collection_action_plan(
        &state,
        &admin.tenant.tenant_id,
        &id,
        operation,
        &query.version,
    )
    .await
    {
        Ok(plan) => plan,
        Err(e) => return collection_action_error(&admin, operation, &path, &e, ""),
    };
    let fields = match &request {
        CollectionRequest::Activate(r) => format!(
            r#"<input type="hidden" name="version" value="{}"><label>same-tenant rw credential <input type="password" name="rw_token" autocomplete="off" required></label>"#,
            esc(&r.index_version_id),
        ),
        CollectionRequest::Inference(_) => String::new(),
    };
    let help = if matches!(operation, CollectionAction::ActivateIndex) {
        "<p>Activation requires a separate same-tenant rw credential for this request.</p>"
    } else {
        ""
    };
    let review = states::tier_c_review(
        &admin,
        &Review {
            action: operation.key(),
            target: &id,
            revision: &collection_review_revision(&request, &details),
            confirm_path: &operation.path(&path),
            button: operation.label(),
            back: (&path, "back to collection"),
            fields: &fields,
        },
        "the collection id",
    );
    render(
        &admin,
        "collections",
        operation.label(),
        &format!(r#"<div class="card">{details}</div>{help}{review}"#,),
    )
}

fn collection_review_revision(request: &CollectionRequest, details: &str) -> String {
    crate::state::request_hash(
        serde_json::json!([request.json(), details])
            .to_string()
            .as_bytes(),
    )
}

pub(super) async fn collection_action_confirm(
    State(state): State<Arc<AppState>>,
    Path((id, operation)): Path<(String, CollectionAction)>,
    headers: HeaderMap,
    form: Result<Form<CollectionConfirmForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let audit = operation.audit(&id);
    let admin = match super::console_actions::action_auth(&state, &headers, audit).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    console_audit::record_action(&state, &admin, audit, async {
        let path = collection_path(&id);
        let refuse = |refusal| {
            let code = match refusal {
                FormRefusal::ReadOnly => "view-only",
                FormRefusal::Csrf => "csrf",
                FormRefusal::TypedMismatch => "confirmation-mismatch",
                FormRefusal::StalePlan => "stale-plan",
            };
            Completion::Refused(code).respond(states::refusal_page(
                &admin,
                "collections",
                operation.label(),
                refusal,
                (&path, "back to collection"),
            ))
        };
        let Form(form) = match form {
            Ok(form) => form,
            Err(_) => {
                return Completion::Refused("invalid-form").respond(
                    (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Invalid action confirmation.",
                    )
                        .into_response(),
                )
            }
        };
        if let Err(refusal) = states::check_tier_a(&admin, &form._csrf) {
            return refuse(refusal);
        }
        if form.confirm.trim() != id {
            return refuse(FormRefusal::TypedMismatch);
        }
        let tenant = &admin.tenant.tenant_id;
        let rw = if matches!(operation, CollectionAction::ActivateIndex) {
            if form.rw_token.trim().is_empty() {
                return rw_activation_refusal(
                    &admin,
                    "A separate same-tenant rw credential is required.",
                );
            }
            match super::rw_credential(&state, &admin, &form.rw_token) {
                Ok(rw) => Some(rw),
                Err(_) => {
                    return rw_activation_refusal(
                        &admin,
                        "The credential must have the rw role and belong to this tenant.",
                    )
                }
            }
        } else {
            None
        };
        let (request, details) =
            match collection_action_plan(&state, tenant, &id, operation, &form.version).await {
                Ok(plan) => plan,
                Err(KernelError::InvalidInput(_)) => return refuse(FormRefusal::StalePlan),
                Err(e) => {
                    return collection_failure(&e)
                        .respond(collection_action_error(&admin, operation, &path, &e, ""))
                }
            };
        let payload = request.json();
        if let Err(refusal) = states::check_tier_c(
            &admin,
            &form._csrf,
            operation.key(),
            &id,
            &collection_review_revision(&request, &details),
            &form.plan,
            &form.confirm,
        ) {
            return refuse(refusal);
        }
        let actor = admin
            .operator
            .as_ref()
            .map_or("admin-console", |o| o.subject.as_str());
        let result = match (&request, rw) {
            (CollectionRequest::Activate(req), Some(rw)) => {
                match crate::datastore_builds::op_activate_collection_index(&state, &rw, &id, req)
                    .await
                {
                    Ok(result) if !result.activated && !result.waits => {
                        return refuse(FormRefusal::StalePlan)
                    }
                    result => result.map(|result| serde_json::json!(result)),
                }
            }
            (CollectionRequest::Inference(revision), _) => {
                let change = match state.inference_for(tenant) {
                    Ok(scope) if matches!(operation, CollectionAction::Enroll) => {
                        crate::inference::op_enroll(&scope, actor, &id, *revision).await
                    }
                    Ok(scope) => crate::inference::op_rollback(&scope, actor, &id, *revision).await,
                    Err(e) => Err(e),
                };
                change.map(|result| serde_json::json!(result))
            }
            _ => {
                return rw_activation_refusal(
                    &admin,
                    "A separate same-tenant rw credential is required.",
                )
            }
        };
        let api = format!("{} {}", operation.api(&id), payload);
        let cli = operation.cli(&id, &request);
        match result {
            Ok(value) => Completion::Ok.respond(render(
                &admin,
                "collections",
                operation.label(),
                &format!(
                    r#"<p data-state="ok">{} completed.</p><p>{}</p>{}"#,
                    operation.label(),
                    link(&path, "back to collection"),
                    complete_result(&api, Some(&cli), "", Some(&value)),
                ),
            )),
            Err(KernelError::HeadConflict { .. }) => refuse(FormRefusal::StalePlan),
            Err(e) => collection_failure(&e).respond(collection_action_error(
                &admin,
                operation,
                &path,
                &e,
                &complete_result(&api, Some(&cli), "", None),
            )),
        }
    })
    .await
}

fn rw_activation_refusal(admin: &super::AdminCtx, message: &str) -> (Completion, Response) {
    Completion::Refused("rw-credential").respond(
        (
            StatusCode::FORBIDDEN,
            notice(admin, "collections", "Activate index", message),
        )
            .into_response(),
    )
}

// ---------------------------------------------------------------------------
// sessions
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct SessionsParams {
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    state: Option<String>,
    /// Keyset cursor from a previous page's "older" link (U8).
    #[serde(default)]
    before: Option<String>,
    /// Page size; text so `limit=` cannot 422.
    #[serde(default)]
    limit: Option<String>,
}

pub(super) async fn sessions(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SessionsParams>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.as_str();
    let window_param = super::WindowParam {
        window: q.window.clone(),
        group_by: None,
    };
    let window = window_of(&window_param);
    let state_filter = q.state.as_deref().filter(|s| !s.is_empty() && *s != "all");
    let chart = match reports_api::op_sessions_report(&state, tenant, window).await {
        Ok(report) => {
            let labels: Vec<String> = report.buckets.iter().map(|b| b.bucket.clone()).collect();
            let chart = charts::line_chart(
                &labels,
                report.bucket_seconds,
                &[
                    charts::Series {
                        name: "turns",
                        color: "var(--s1)",
                        points: report
                            .buckets
                            .iter()
                            .map(|b| Some(b.turns as f64))
                            .collect(),
                    },
                    charts::Series {
                        name: "sessions opened",
                        color: "var(--s2)",
                        points: report
                            .buckets
                            .iter()
                            .map(|b| Some(b.sessions_opened as f64))
                            .collect(),
                    },
                    charts::Series {
                        name: "active uids",
                        color: "var(--s3)",
                        points: report
                            .buckets
                            .iter()
                            .map(|b| Some(b.active_uids as f64))
                            .collect(),
                    },
                ],
            );
            let table = charts::data_table(
                &["bucket", "sessions opened", "turns", "active uids"],
                &report
                    .buckets
                    .iter()
                    .map(|b| {
                        vec![
                            b.bucket.clone(),
                            b.sessions_opened.to_string(),
                            b.turns.to_string(),
                            b.active_uids.to_string(),
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            format!(
                "{}<div class=\"card\">{chart}{table}</div>",
                super::window_picker("/admin/sessions", window)
            )
        }
        Err(e) => store_note(&e),
    };
    // `window` is caller input: it reaches the report as a validated enum
    // but reaches THIS markup verbatim, so it is escaped like any other
    // user-derived string.
    let window_attr = esc(window);
    let picker: String = ["all", "open", "closed", "expired"]
        .iter()
        .map(|s| {
            if *s == state_filter.unwrap_or("all") {
                format!("<strong>{s}</strong>")
            } else {
                format!(r#"<a href="/admin/sessions?state={s}&amp;window={window_attr}">{s}</a>"#)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let (limit, adjusted) = page_size(Limit::ConsoleBrowse, q.limit.as_deref());
    let limit_s = limit.to_string();
    let href = |before: Option<&str>| {
        list_href(
            "/admin/sessions",
            &[
                ("state", state_filter),
                ("window", Some(window)),
                ("limit", Some(limit_s.as_str())),
                ("before", before),
            ],
        )
    };
    let table = match crate::sessions_api::op_sessions_page(
        &state,
        tenant,
        state_filter,
        q.before.as_deref(),
        limit,
    )
    .await
    {
        Ok(page) => {
            let table = html_table(
                &[
                    "session",
                    "uid",
                    "runbook",
                    "state",
                    "level",
                    "compartments",
                    "turns",
                    "created",
                    "last turn",
                ],
                &page
                    .rows
                    .iter()
                    .map(|s| {
                        vec![
                            link(&format!("/admin/sessions/{}", s.id), &s.id),
                            esc(&s.uid),
                            link(
                                &format!("/admin/runbooks/{}", s.runbook_ref),
                                &s.runbook_ref,
                            ),
                            esc(&s.state),
                            s.access_level.to_string(),
                            list_or_dash(&s.compartments),
                            s.turns.to_string(),
                            esc(&s.created_at),
                            opt(&s.last_turn_at),
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            let newest = q.before.as_ref().map(|_| href(None));
            let older = page.next_before.as_deref().map(|nb| href(Some(nb)));
            format!(
                "{table}{}",
                pager(page.rows.len(), page.total, newest, older)
            )
        }
        Err(e) => store_note(&e),
    };
    let body = format!(
        r#"<h2>session activity</h2>{chart}
<h2>recent sessions</h2>{adjusted}<div class="legend">state: {picker}</div><div class="card">{table}</div>"#
    );
    render(&admin, "sessions", "Sessions", &body)
}

/// What a turn skipped and why (F3), from the recorded turn. A turn
/// recorded before Server 1.6.0 has no record, which is said rather than
/// shown as "none skipped".
fn skipped_cell(skipped: Option<&[dto::SkippedCollectionDto]>) -> String {
    match skipped {
        None => r#"<span class="muted">not recorded: this turn predates Server 1.6.0</span>"#
            .to_string(),
        Some([]) => r#"<span class="muted">no permitted collection was skipped</span>"#.to_string(),
        Some(list) => list
            .iter()
            .map(|c| {
                let why = match c.reason.as_str() {
                    crate::sessions_api::SKIPPED_NO_ACTIVE_INDEX => {
                        "no active index version, so there was nothing to search"
                    }
                    _ => "skipped",
                };
                format!(
                    r#"{} <span class="muted">— {} (<code>{}</code>)</span>"#,
                    esc(&c.collection),
                    why,
                    esc(&c.reason)
                )
            })
            .collect::<Vec<_>>()
            .join("<br>"),
    }
}

pub(super) async fn session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let s = match crate::sessions_api::op_get_session(&state, &admin.tenant.tenant_id, &id).await {
        Ok(s) => s,
        Err(e) => return error_panel(&admin, "sessions", "Session", &e),
    };
    let mut turns = String::new();
    for t in &s.turns {
        let hits = t.hits.as_array().map(|a| a.len()).unwrap_or(0);
        let completion = match &t.completion {
            Some(c) => {
                let mut rows: Vec<(&str, String)> = Vec::new();
                let mut answer = String::new();
                if let Some(obj) = c.as_object() {
                    for (k, v) in obj {
                        if k == "text" {
                            answer = v
                                .as_str()
                                .map(String::from)
                                .unwrap_or_else(|| v.to_string());
                            continue;
                        }
                        let shown = match v {
                            serde_json::Value::String(s) => esc(s),
                            other => esc(&other.to_string()),
                        };
                        rows.push((k.as_str(), shown));
                    }
                } else {
                    rows.push(("completion", esc(&c.to_string())));
                }
                let answer_html = if answer.is_empty() {
                    String::new()
                } else {
                    format!(
                        "<details open><summary>answer</summary>{}</details>",
                        pre(&answer)
                    )
                };
                format!("{}{answer_html}", kv(&rows))
            }
            None => "<div class=\"empty\">retrieval-only turn (no completion)</div>".into(),
        };
        turns.push_str(&format!(
            r#"<h3>turn {} <span class="legend">({})</span></h3><div class="card">{}<details><summary>{hits} hits</summary>{}</details><h4>completion</h4>{completion}</div>"#,
            t.ordinal,
            esc(&t.created_at),
            kv(&[
                ("query", esc(&t.query)),
                ("collections searched", list_or_dash(&t.collections_searched)),
                ("collections skipped", skipped_cell(t.skipped.as_deref())),
            ]),
            json_block(&t.hits),
        ));
    }
    if turns.is_empty() {
        turns = "<div class=\"empty\">no turns yet</div>".into();
    }
    let body = format!(
        r#"<div class="card">{}</div><h2>turns</h2>{turns}{}"#,
        kv(&[
            ("session", format!("<code>{}</code>", esc(&s.session_id))),
            ("uid", esc(&s.uid)),
            (
                "runbook (pinned)",
                link(
                    &format!("/admin/runbooks/{}", s.runbook_ref),
                    &s.runbook_ref
                )
            ),
            ("state", esc(&s.state)),
            ("access level (snapshot)", s.access_level.to_string()),
            ("compartments (snapshot)", list_or_dash(&s.compartments)),
            ("created", esc(&s.created_at)),
            ("turns", s.turns.len().to_string()),
        ]),
        complete_result(
            &format!("GET /v1/sessions/{}", super::path_segment(&s.session_id)),
            None,
            "no mmctl command reads a session; use the API request",
            serde_json::to_value(&s).ok().as_ref(),
        ),
    );
    render(
        &admin,
        "sessions",
        &format!("Session {}", s.session_id),
        &body,
    )
}

// ---------------------------------------------------------------------------
// tokens — the management-plane actions
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct TokensParams {
    #[serde(default)]
    uid: Option<String>,
    /// Present = include expired and revoked tokens.
    #[serde(default)]
    all: Option<String>,
    /// Keyset cursor from a previous page's "older" link (U8).
    #[serde(default)]
    before: Option<String>,
    /// Page size; text so `limit=` cannot 422.
    #[serde(default)]
    limit: Option<String>,
}

fn issue_form(admin: &super::AdminCtx) -> String {
    let scopes = munarium_access::KNOWN_SCOPES.iter().map(|scope| {
        let checked = if *scope == munarium_access::SCOPE_QUERY { " checked" } else { "" };
        format!(r#"<label class="check"><input type="checkbox" name="scope_{scope}" value="1"{checked}> {scope}</label>"#)
    }).collect::<String>();
    action(
        admin,
        format!(
            r#"<form class="action stack" method="get" action="/admin/tokens/issue">
<input type="hidden" name="review" value="1">
<label>uid <input type="text" name="uid" required placeholder="alice"></label>
<label>access level <input type="number" name="access_level" value="0" min="0"></label>
<label>compartments <input type="text" name="compartments" placeholder="finance,legal"></label>
<fieldset><legend>scopes</legend>
{scopes}
<p>For an operations assistant, clear query and choose mcp and ops_read. Enter the named holder’s uid, a short lifetime and operator as the tool set. This grants read-only operational summaries for this tenant.</p>
<p>For an auditor, clear query and choose audit_read. Enter the named auditor’s uid, clearance and lifetime. For MCP also select mcp and enter audit as the tool set. Add evidence_read only for sealed evidence reads.</p>
</fieldset>
<label>runbooks <input type="text" name="runbook_refs" placeholder="name allowlist, comma-separated"></label>
<label>MCP tool sets <input type="text" name="mcp_sets" placeholder="optional set names, comma-separated (blank = research only)"></label>
<label>ttl (seconds) <input type="number" name="ttl_secs" min="1" placeholder="default"></label>
<button type="submit">review claims</button></form>"#,
        ),
    )
}

/// The issue form as an operator sees it, for the stylesheet test.
#[cfg(test)]
pub(super) fn issue_form_for_test() -> String {
    let admin = super::AdminCtx {
        tenant: crate::state::TenantCtx {
            tenant_id: "t".into(),
            role: crate::config::ServerRole::Mgmt,
            disabled_mode: false,
        },
        view_only: false,
        csrf: "c".into(),
        binding: "b".into(),
        session: None,
        bootstrap: false,
        instance: "i".into(),
        store: "memory",
        operator: None,
        operator_token: None,
    };
    issue_form(&admin)
}

pub(super) fn render_token_list(admin: &super::AdminCtx, tokens: &[dto::TokenInfoDto]) -> String {
    let rows = tokens.iter().map(|t| {
        let revoke = if t.revoked_at.is_none() && admin.custom_action_allowed("token.revoke") {
            action(
                admin,
                format!(
                    r#"<form class="action" method="get" action="{}/revoke"><button type="submit" class="danger" aria-label="review revoking token {}">revoke…</button></form>"#,
                    esc(&token_path(&t.jti)),
                    esc(&t.jti),
                ),
            )
        } else {
            "—".into()
        };
        vec![
            format!("<code>{}</code>", esc(&t.jti)),
            esc(&t.uid),
            t.access_level.to_string(),
            list_or_dash(&t.compartments),
            list_or_dash(&t.scopes),
            t.runbook_refs.as_ref().map(|refs| list_or_dash(refs)).unwrap_or_else(|| "any".into()),
            super::mcp_tool_sets::format_token_mcp_sets(t.mcp_sets.as_deref()),
            esc(&t.issued_by),
            esc(&t.issued_at),
            esc(&t.expires_at),
            opt(&t.revoked_at),
            revoke,
        ]
    }).collect::<Vec<_>>();
    html_table(
        &[
            "jti",
            "uid",
            "level",
            "compartments",
            "scopes",
            "runbooks",
            "MCP tool sets",
            "issued by",
            "issued",
            "expires",
            "revoked",
            "action",
        ],
        &rows,
    )
}

pub(super) async fn tokens(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TokensParams>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.as_str();
    let uid = q.uid.as_deref().filter(|u| !u.is_empty());
    let active_only = q.all.is_none();
    let (limit, adjusted) = page_size(Limit::ConsoleBrowse, q.limit.as_deref());
    let limit_s = limit.to_string();
    let href = |before: Option<&str>| {
        list_href(
            "/admin/tokens",
            &[
                ("uid", uid),
                ("all", (!active_only).then_some("1")),
                ("limit", Some(limit_s.as_str())),
                ("before", before),
            ],
        )
    };
    let list = match reports_api::op_tokens_page(
        &state,
        tenant,
        uid,
        active_only,
        q.before.as_deref(),
        limit,
    )
    .await
    {
        Ok(page) => {
            let table = render_token_list(&admin, &page.rows);
            let newest = q.before.as_ref().map(|_| href(None));
            let older = page.next_before.as_deref().map(|nb| href(Some(nb)));
            format!(
                "{table}{}",
                pager(page.rows.len(), page.total, newest, older)
            )
        }
        Err(e) => store_note(&e),
    };
    let filter = format!(
        r#"<form class="action" method="get" action="/admin/tokens"><label>uid <input type="text" name="uid" value="{}"></label><label><input type="checkbox" name="all" value="1"{}> include expired + revoked</label><button type="submit">filter</button></form>"#,
        esc(uid.unwrap_or_default()),
        if active_only { "" } else { " checked" }
    );
    let enforcement = if state.config.token_revocation_check {
        "Revocation is enforced at verify time (MUNARIUM_TOKEN_REVOCATION_CHECK=true)."
    } else {
        "Revocation is recorded but NOT enforced at verify time (MUNARIUM_TOKEN_REVOCATION_CHECK is off): a revoked token keeps working until it expires."
    };
    // One task per view (U8): the list is the page; issuing is its own page.
    let issue = if admin.custom_action_allowed("token.issue") {
        action(
            &admin,
            r#"<a class="button" href="/admin/tokens/issue">issue a token</a>"#.into(),
        )
    } else {
        String::new()
    };
    let body = format!(
        r#"<h2>issued tokens</h2>{adjusted}<div class="legend">{filter}</div><div class="card">{list}</div>
<div class="notice">{enforcement}</div>"#
    );
    render_with_actions(&admin, "tokens", "Tokens", &issue, &body)
}

/// `GET /admin/tokens/issue` — the issue form on its own page (U8).
pub(super) async fn token_issue_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if query.contains_key("review") && !admin.read_only() {
        let response = match token_review_request(&state, &query) {
            Ok(request) => {
                let claims = serde_json::json!(request);
                let serialized = URL_SAFE_NO_PAD.encode(claims.to_string());
                let fields = format!(
                    r#"<input type="hidden" name="claims" value="{}">"#,
                    esc(&serialized),
                );
                let review = states::tier_b_review(
                    &admin,
                    &Review {
                        action: TOKEN_ISSUE_ACTION,
                        target: &admin.tenant.tenant_id,
                        revision: &token_issue_revision(&serialized),
                        confirm_path: "/admin/tokens/issue",
                        button: "issue token",
                        back: ("/admin/tokens/issue", "edit claims"),
                        fields: &fields,
                    },
                );
                render(
                    &admin,
                    "tokens",
                    "Review capability token",
                    &format!(
                        r#"<div class="card"><p>Tenant <code>{}</code>. The runbook allowlist is unrestricted when omitted. Omitted MCP tool sets default to <code>research</code> only; a non-empty list is the complete set grant. The lifetime starts at issuance.</p>{}</div>{review}"#,
                        esc(&admin.tenant.tenant_id),
                        json_block(&claims),
                    ),
                )
            }
            Err(message) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                render(
                    &admin,
                    "tokens",
                    "Issue a capability token",
                    &format!(
                        r#"<div class="notice">{}</div><div class="card">{}</div>"#,
                        esc(&message),
                        issue_form(&admin),
                    ),
                ),
            )
                .into_response(),
        };
        return private_token_page(response);
    }
    let body = format!(
        r#"<div class="card">{}</div>
<div class="legend">Minted for the API-management layer's end user: least-privilege claims, short ttl, audited by jti — the token material shows once and is never stored.</div>
<p><a href="/admin/tokens">← back to tokens</a></p>"#,
        issue_form(&admin)
    );
    render(&admin, "tokens", "Issue a capability token", &body)
}

const TOKEN_ISSUE_ACTION: &str = "token.issue";

pub(super) fn private_token_page(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::REFERRER_POLICY,
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

fn token_issue_revision(claims: &str) -> String {
    crate::state::request_hash(claims.as_bytes())
}

#[derive(Default, serde::Deserialize)]
pub struct IssueForm {
    #[serde(default)]
    _csrf: String,
    #[serde(default)]
    plan: String,
    #[serde(default)]
    claims: String,
}

fn token_review_request(
    state: &AppState,
    query: &HashMap<String, String>,
) -> Result<dto::IssueTokenRequest, String> {
    let field = |key| query.get(key).map_or("", |value| value.trim());
    let uid = field("uid");
    if uid.is_empty() {
        return Err("Enter the token recipient's uid.".into());
    }
    let access_level = match field("access_level") {
        "" => 0,
        value => value
            .parse()
            .map_err(|_| "Enter a valid integer access level.".to_string())?,
    };
    let ttl_secs = match field("ttl_secs") {
        "" => state.config.token_ttl_secs,
        value => value
            .parse()
            .map_err(|_| "Enter a valid token lifetime in seconds.".to_string())?,
    };
    Limit::TokenTtl.check(ttl_secs)?;
    let scopes = munarium_access::KNOWN_SCOPES
        .iter()
        .filter(|scope| query.contains_key(&format!("scope_{scope}")))
        .map(|scope| (*scope).to_string())
        .collect::<Vec<_>>();
    if scopes.is_empty()
        || query.keys().any(|key| {
            key.strip_prefix("scope_")
                .is_some_and(|scope| !munarium_access::KNOWN_SCOPES.contains(&scope))
        })
    {
        return Err("Select at least one supported scope.".into());
    }
    let runbook_refs = csv(field("runbook_refs"));
    let mcp_sets = munarium_access::validate_mcp_sets_claim(Some(csv(field("mcp_sets"))))
        .map_err(|err| err.to_string())?;
    Ok(dto::IssueTokenRequest {
        uid: uid.into(),
        access_level,
        compartments: csv(field("compartments")),
        scopes,
        runbook_refs: (!runbook_refs.is_empty()).then_some(runbook_refs),
        mcp_sets,
        ttl_secs: Some(ttl_secs),
    })
}

fn csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

/// Says that a list is at its length, so older rows may be missing.
pub(super) fn newest(shown: usize, most: i64, what: &str) -> String {
    if (shown as i64) < most {
        return String::new();
    }
    format!(r#"<p class="muted">The newest {most} {what} are shown.</p>"#)
}

/// The rows that a list page shows, and a message if the address asked for a
/// number outside the limit.
fn page_size(limit: Limit, asked: Option<&str>) -> (i64, String) {
    let (rows, message) = reports_api::console_page_limit(limit, asked);
    let message = message.map_or_else(String::new, |text| {
        format!(r#"<div class="notice">{}</div>"#, esc(&text))
    });
    (rows, message)
}

pub(super) async fn token_issue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    form: Result<Form<IssueForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let action = ServerAction::TokenIssue;
    let admin = match super::console_actions::action_auth(&state, &headers, action).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    token_issue_as(&state, &admin, form).await
}

pub(super) async fn token_issue_as(
    state: &AppState,
    admin: &super::AdminCtx,
    form: Result<Form<IssueForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let response = console_audit::record_action(
        state,
        admin,
        ServerAction::TokenIssue,
        issue_token(state, admin, form),
    )
    .await;
    private_token_page(response)
}

async fn issue_token(
    state: &AppState,
    admin: &super::AdminCtx,
    form: Result<Form<IssueForm>, axum::extract::rejection::FormRejection>,
) -> (Completion, Response) {
    if admin.read_only() {
        return super::console_actions::view_refusal(
            admin,
            "tokens",
            "Tokens",
            "view-only passthrough — issue tokens on the server's own /admin",
        );
    }
    let Form(form) = match form {
        Ok(form) => form,
        Err(error) => return Completion::Refused("invalid-form").respond(error.into_response()),
    };
    if !csrf_ok(admin, &form._csrf) {
        return Completion::Refused("csrf").respond(stale_form(admin, "tokens", "Tokens"));
    }
    if !super::plan_ok(
        admin,
        TOKEN_ISSUE_ACTION,
        &admin.tenant.tenant_id,
        &token_issue_revision(&form.claims),
        &form.plan,
    ) {
        return Completion::Refused("stale-plan").respond(states::refusal_page(
            admin,
            "tokens",
            "Issue a capability token",
            FormRefusal::StalePlan,
            ("/admin/tokens/issue", "review claims"),
        ));
    }
    let req: dto::IssueTokenRequest = match URL_SAFE_NO_PAD
        .decode(&form.claims)
        .ok()
        .and_then(|claims| serde_json::from_slice(&claims).ok())
    {
        Some(req) => req,
        None => {
            return Completion::Refused("invalid-form").respond(
                (StatusCode::UNPROCESSABLE_ENTITY, "Invalid token claims.").into_response(),
            )
        }
    };
    let api = format!("POST /v1/access-tokens {}", serde_json::json!(req));
    let result = complete_result(
        &api,
        Some("mmctl token issue --request claims.json"),
        "",
        None,
    );
    let issued_by = admin
        .operator
        .as_ref()
        .map_or("admin-console", |operator| operator.subject.as_str());
    match state
        .tokens
        .issue(issued_by, &admin.tenant.tenant_id, req)
        .await
    {
        Ok(resp) => {
            let body = format!(
                r#"<div class="notice">token minted — copy it now; it is shown once and never stored (the audit keeps only the jti and claims).</div>
<div class="card">{}</div>
<p><a href="/admin/tokens">← back to tokens</a></p>{result}"#,
                kv(&[
                    ("jti", format!("<code>{}</code>", esc(&resp.jti))),
                    ("expires", esc(&resp.expires_at)),
                    (
                        "token",
                        format!(r#"<div class="secret">{}</div>"#, esc(&resp.token))
                    ),
                ])
            );
            Completion::Issued(resp.jti).respond(render(admin, "tokens", "Token minted", &body))
        }
        Err(e) => {
            let (status, _) = crate::error::to_problem(&e);
            let problem = super::problem_of(&e);
            Completion::from_error(&e).respond((status, render(admin, "tokens", "Issue a capability token",
                &format!(r#"<div class="notice">Could not issue the token. {problem}</div><p>{}</p>{result}"#,
                    link("/admin/tokens/issue", "review claims")),
            )).into_response())
        }
    }
}

// ---------------------------------------------------------------------------
// token revocation: review, then typed confirmation (ClearView U4)
// ---------------------------------------------------------------------------

/// The action name the revocation plan is bound to.
const REVOKE_ACTION: &str = "token.revoke";

/// A digest of the token row the review showed — the "current revision" a
/// confirmation is bound to. Tokens are immutable apart from `revoked_at`,
/// but every field is included so any change at all reads as stale.
fn token_revision(t: &dto::TokenInfoDto) -> String {
    use sha2::Digest as _;
    let v = match &t.mcp_sets {
        None => serde_json::json!([
            t.jti,
            t.uid,
            t.access_level,
            t.compartments,
            t.scopes,
            t.runbook_refs,
            t.issued_by,
            t.issued_at,
            t.expires_at,
            t.revoked_at,
        ]),
        Some(sets) => serde_json::json!([
            t.jti,
            t.uid,
            t.access_level,
            t.compartments,
            t.scopes,
            t.runbook_refs,
            t.issued_by,
            t.issued_at,
            t.expires_at,
            t.revoked_at,
            sets,
        ]),
    };
    hex::encode(sha2::Sha256::digest(v.to_string().as_bytes()))
}

fn revocation_consequence(state: &AppState) -> &'static str {
    if state.config.token_revocation_check {
        "Revocation is enforced at verify time (MUNARIUM_TOKEN_REVOCATION_CHECK=true): every request that presents this token is refused from the moment it is revoked."
    } else {
        "Revocation is recorded but NOT enforced at verify time (MUNARIUM_TOKEN_REVOCATION_CHECK is off): a revoked token keeps working until it expires."
    }
}

fn token_path(jti: &str) -> String {
    format!("/admin/tokens/{}", urlencode(jti))
}

/// The review page: what will change, the consequence, and — only when
/// there is something to revoke — the typed-confirmation form carrying the
/// plan. `problem` is a refusal from a previous confirmation attempt.
fn revoke_review(
    state: &AppState,
    admin: &super::AdminCtx,
    t: &dto::TokenInfoDto,
    problem: Option<&str>,
) -> String {
    let problem = problem
        .map(|p| format!(r#"<div class="notice">{}</div>"#, esc(p)))
        .unwrap_or_default();
    let details = kv(&[
        ("jti", format!("<code>{}</code>", esc(&t.jti))),
        ("uid", esc(&t.uid)),
        ("access level", t.access_level.to_string()),
        ("compartments", list_or_dash(&t.compartments)),
        ("scopes", list_or_dash(&t.scopes)),
        (
            "runbooks",
            t.runbook_refs
                .as_ref()
                .map(|r| list_or_dash(r))
                .unwrap_or_else(|| "any".into()),
        ),
        (
            "MCP tool sets",
            super::mcp_tool_sets::format_token_mcp_sets(t.mcp_sets.as_deref()),
        ),
        ("issued by", esc(&t.issued_by)),
        ("issued", esc(&t.issued_at)),
        ("expires", esc(&t.expires_at)),
        ("revoked", opt(&t.revoked_at)),
    ]);
    let confirm = match &t.revoked_at {
        // An empty plan: nothing would change, so nothing is offered.
        Some(at) => format!(
            r#"<div class="notice">This token was already revoked at {}. There is nothing to confirm.</div>"#,
            esc(at)
        ),
        None => action(
            admin,
            format!(
                r#"<form class="action confirm" method="post" action="{}/revoke/confirm">{}<input type="hidden" name="plan" value="{}">
<label>type the token's jti to confirm <input type="text" name="confirm" autocomplete="off" spellcheck="false" required></label>
<button type="submit" class="danger">revoke this token</button></form>"#,
                esc(&token_path(&t.jti)),
                csrf_field(admin),
                esc(&super::action_plan(
                    admin,
                    REVOKE_ACTION,
                    &t.jti,
                    &token_revision(t)
                )),
            ),
        ),
    };
    format!(
        r#"{problem}<div class="card">{details}</div>
<div class="notice">Revoking adds this jti to the deny-list. {}</div>
{confirm}
<p><a href="/admin/tokens">← back to tokens (nothing changes)</a></p>"#,
        revocation_consequence(state)
    )
}

fn review_title(jti: &str) -> String {
    format!("Revoke token {}", short(jti, 24))
}

async fn render_review(
    state: &AppState,
    admin: &super::AdminCtx,
    jti: &str,
    status: StatusCode,
    problem: Option<&str>,
) -> Response {
    match reports_api::op_get_token(state, &admin.tenant.tenant_id, jti).await {
        Ok(t) => (
            status,
            render(
                admin,
                "tokens",
                &review_title(jti),
                &revoke_review(state, admin, &t, problem),
            ),
        )
            .into_response(),
        Err(e) => error_panel(admin, "tokens", &review_title(jti), &e),
    }
}

/// `GET /admin/tokens/{jti}/revoke` — the review. Reads only.
pub(super) async fn token_revoke_review(
    State(state): State<Arc<AppState>>,
    Path(jti): Path<String>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    render_review(&state, &admin, &jti, StatusCode::OK, None).await
}

/// `POST /admin/tokens/{jti}/revoke` — the v1.4 action URL. It now returns
/// the review instead of revoking, so a bookmarked or mis-clicked button
/// cannot revoke without the typed confirmation. It keeps the v1.4 checks:
/// view-only refusal and the CSRF token.
pub(super) async fn token_revoke(
    State(state): State<Arc<AppState>>,
    Path(jti): Path<String>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if admin.read_only() {
        return notice(
            &admin,
            "tokens",
            "Tokens",
            "view-only passthrough — revoke on the server's own /admin",
        );
    }
    if !csrf_ok(&admin, &form._csrf) {
        return stale_form(&admin, "tokens", "Tokens");
    }
    render_review(&state, &admin, &jti, StatusCode::OK, None).await
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct ConfirmForm {
    #[serde(default)]
    _csrf: String,
    #[serde(default)]
    plan: String,
    /// The identifier the operator typed.
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/tokens/{jti}/revoke/confirm` — the only console route that
/// revokes. Every check is repeated here, at submission: the mgmt role
/// (`admin_auth`), view-only refusal, the CSRF token, the typed identifier,
/// the target's existence and state, and the plan's binding to this
/// operator, tenant, action, target and revision. The write itself is
/// conditional on the token still being unrevoked, so a duplicate or racing
/// confirmation acts at most once.
pub(super) async fn token_revoke_confirm(
    State(state): State<Arc<AppState>>,
    Path(jti): Path<String>,
    headers: HeaderMap,
    form: Result<Form<ConfirmForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let action = ServerAction::TokenRevoke(&jti);
    let admin = match super::console_actions::action_auth(&state, &headers, action).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    console_audit::record_action(&state, &admin, action, async {
    if admin.read_only() {
        return super::console_actions::view_refusal(
            &admin,
            "tokens",
            "Tokens",
            "view-only passthrough — revoke on the server's own /admin",
        );
    }
    let Form(form) = match form {
        Ok(form) => form,
        Err(error) => return Completion::Refused("invalid-form").respond(error.into_response()),
    };
    if !csrf_ok(&admin, &form._csrf) {
        return Completion::Refused("csrf").respond(stale_form(&admin, "tokens", "Tokens"));
    }
    if form.confirm.trim() != jti {
        return Completion::Refused("confirmation-mismatch").respond(render_review(
            &state,
            &admin,
            &jti,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("The identifier you typed does not match this token's jti. Nothing was revoked."),
        )
        .await);
    }
    let title = review_title(&jti);
    let t = match reports_api::op_get_token(&state, &admin.tenant.tenant_id, &jti).await {
        Ok(t) => t,
        Err(e) => return Completion::from_error(&e).respond(error_panel(&admin, "tokens", &title, &e)),
    };
    let conflict = |msg: String| {
        (
            StatusCode::CONFLICT,
            render(
                &admin,
                "tokens",
                &title,
                &format!(
                    r#"<div class="notice">{}</div><p><a href="{}/revoke">review the token again</a> · <a href="/admin/tokens">back to tokens</a></p>"#,
                    esc(&msg),
                    esc(&token_path(&jti))
                ),
            ),
        )
            .into_response()
    };
    if let Some(at) = &t.revoked_at {
        return Completion::Refused("already-revoked").respond(conflict(format!(
            "This token was already revoked at {at}. Nothing changed."
        )));
    }
    if !super::plan_ok(&admin, REVOKE_ACTION, &jti, &token_revision(&t), &form.plan) {
        return Completion::Refused("stale-plan").respond(conflict(
            "This confirmation no longer matches the token, operator or server it was reviewed against (the token changed, another credential is submitting it, or the server restarted). Nothing was revoked; review it again."
                .into(),
        ));
    }
    match reports_api::op_revoke_token_if_unrevoked(&state, &admin.tenant.tenant_id, &jti).await {
        Ok(true) => Completion::Ok.respond(Redirect::to("/admin/tokens").into_response()),
        Ok(false) => {
            Completion::Refused("already-revoked").respond(conflict("This token was revoked by another request first. Nothing changed.".into()))
        }
        Err(e) => Completion::from_error(&e).respond(notice(&admin, "tokens", "Tokens", &e.to_string())),
    }
    }).await
}

// ---------------------------------------------------------------------------
// audit
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct AuditParams {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    runbook: Option<String>,
    #[serde(default)]
    before: Option<String>,
    /// Text for the same reason as the token form: `limit=` must not 422.
    #[serde(default)]
    limit: Option<String>,
    errors: Option<String>,
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
}

pub(super) async fn audit(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuditParams>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (limit, adjusted) = page_size(Limit::ConsoleAudit, q.limit.as_deref());
    let filter = reports_api::AuditFilter {
        uid: non_empty(&q.uid),
        session_id: non_empty(&q.session),
        runbook: non_empty(&q.runbook),
        from: None,
        to: None,
        limit: Some(limit),
        bodies: false,
        before: non_empty(&q.before),
        errors_only: q.errors.as_deref() == Some("1"),
    };
    let error_filter = if filter.errors_only { " checked" } else { "" };
    let form = format!(
        r#"<p>See <a href="/admin/console-actions">console actions</a> for operator actions and the <a href="/admin/matrix/journal">Matrix journal</a> for Matrix operations.</p><form class="action" method="get" action="/admin/audit"><label>uid <input type="text" name="uid" value="{}"></label><label>session <input type="text" name="session" value="{}"></label><label>runbook <input type="text" name="runbook" value="{}"></label><label><input type="checkbox" name="errors" value="1"{error_filter}> Failed requests only</label><button type="submit">filter</button></form>"#,
        esc(filter.uid.as_deref().unwrap_or_default()),
        esc(filter.session_id.as_deref().unwrap_or_default()),
        esc(filter.runbook.as_deref().unwrap_or_default()),
    );
    let mut coverage = String::new();
    let (table, older) = match reports_api::op_audit(&state, &admin.tenant.tenant_id, &filter).await
    {
        Ok(page) => {
            if let (Some(pool), Some(oldest), Some(newest)) =
                (state.pg_pool(), page.entries.last(), page.entries.first())
            {
                match munarium_store_pg::audit_refusals::uncertainty(
                    pool,
                    &oldest.created_at,
                    &newest.created_at,
                )
                .await
                {
                    Ok(report) => {
                        for (start, end) in report.gaps {
                            coverage.push_str(&format!(r#"<p class="notice">Audit refusal counts may be incomplete from {} to {}.</p>"#, start.to_rfc3339(),end.to_rfc3339()));
                        }
                        if report.remaining > 0 {
                            coverage.push_str(&format!(
                                "<p>Additional intervals on this page: {}.</p>",
                                report.remaining
                            ));
                        }
                    }
                    Err(_) => {
                        coverage.push_str("<p>Audit refusal count coverage is unavailable.</p>")
                    }
                }
            }
            let table = html_table(
                &[
                    "created",
                    "plane",
                    "method",
                    "status",
                    "ms",
                    "uid",
                    "session",
                    "runbook",
                    "request id",
                    "token",
                ],
                &page
                    .entries
                    .iter()
                    .map(|e| {
                        let status_html = match e.status {
                            Some(s) if s >= 500 => format!(
                                r#"<span class="swatch" style="background:var(--critical)"></span> {s}"#
                            ),
                            Some(s) if s >= 400 => format!(
                                r#"<span class="swatch" style="background:var(--serious)"></span> {s}"#
                            ),
                            Some(s) => s.to_string(),
                            None => "outcome unknown".into(),
                        };
                        vec![
                            esc(&e.created_at),
                            esc(&e.plane),
                            esc(&e.method),
                            status_html,
                            e.latency_ms.map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
                            esc(&e.uid),
                            e.session_id
                                .as_deref()
                                .map(|s| link(&format!("/admin/sessions/{s}"), s))
                                .unwrap_or_else(|| "—".into()),
                            e.runbook_ref
                                .as_deref()
                                .map(|r| link(&format!("/admin/runbooks/{r}"), r))
                                .unwrap_or_else(|| "—".into()),
                            e.request_id
                                .as_deref()
                                .map(request_id_cell)
                                .unwrap_or_else(|| "—".into()),
                            e.token_jti
                                .as_deref()
                                .map(|j| format!("<code>{}</code>", esc(&short(j, 14))))
                                .unwrap_or_else(|| "—".into()),
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            let older = page
                .next_before
                .as_deref()
                .map(|nb| {
                    let mut href = format!("/admin/audit?before={}&limit={limit}", urlencode(nb));
                    if filter.errors_only {
                        href.push_str("&errors=1");
                    }
                    for (k, v) in [
                        ("uid", &filter.uid),
                        ("session", &filter.session_id),
                        ("runbook", &filter.runbook),
                    ] {
                        if let Some(v) = v {
                            href.push_str(&format!("&{k}={}", urlencode(v)));
                        }
                    }
                    format!(r#"<p><a href="{}">older →</a></p>"#, esc(&href))
                })
                .unwrap_or_default();
            (table, older)
        }
        Err(ApiError::Mesh(e)) => (store_note(&e), String::new()),
        Err(ApiError::Custom(e)) => {
            let note = format!(r#"<div class="notice">{}</div>"#, esc(&e.detail));
            (note, String::new())
        }
    };
    let body = format!(
        r#"{adjusted}{coverage}<div class="legend">{form}</div><div class="card">{table}{older}</div>
<div class="notice">Every /v1 request is one row (uid-attributed; bodies capped and never shown here — <code>GET /v1/reports/audit?bodies=true</code> has them). Dashboard reads are not captured. One <code>x-munarium-request-id</code> ties a failing response, its log span, and its row together.</div>"#
    );
    render(&admin, "audit", "Audit trail", &body)
}

/// An audit row's request id (F6). A request id is one long token with no
/// break opportunity, so without `overflow-wrap:anywhere` it sets the
/// column's minimum width and the table runs past the card at 1440 px.
/// `anywhere`, unlike `break-word`, also lowers that minimum width.
fn request_id_cell(id: &str) -> String {
    format!(r#"<code style="overflow-wrap:anywhere">{}</code>"#, esc(id))
}

/// Minimal percent-encoding for query values and path segments we build
/// ourselves.
pub(super) fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// findings
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct FindingsParams {
    #[serde(default)]
    severity: Option<String>,
    /// Rule-id prefix: `gate.` (kernel gates) or `matrix.` (connector
    /// findings). Anything else is ignored, not queried.
    #[serde(default)]
    rule: Option<String>,
    /// Keyset cursor from a previous page's "older" link (U8).
    #[serde(default)]
    before: Option<String>,
    /// Page size; text so `limit=` cannot 422.
    #[serde(default)]
    limit: Option<String>,
}

pub(super) async fn findings(
    State(state): State<Arc<AppState>>,
    Query(q): Query<FindingsParams>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    // Closed vocabulary on purpose: the picker links are the only values this
    // page ever queries with, so a crafted value cannot reach the SQL.
    let kind = match q.severity.as_deref() {
        Some("info") => Some(Severity::Info),
        Some("warn") => Some(Severity::Warn),
        Some("block") => Some(Severity::Block),
        _ => None,
    };
    let severity = q.severity.as_deref().filter(|_| kind.is_some());
    let family = match q.rule.as_deref() {
        Some("gate.") => Some(reports::RuleFamily::Gate),
        Some("matrix.") => Some(reports::RuleFamily::Matrix),
        _ => None,
    };
    let rule = q.rule.as_deref().filter(|_| family.is_some());
    let rule_qs = rule.map(|r| format!("&rule={r}")).unwrap_or_default();
    let picker: String = ["all", "block", "warn", "info"]
        .iter()
        .map(|s| {
            if *s == severity.unwrap_or("all") {
                format!("<strong>{s}</strong>")
            } else {
                format!(r#"<a href="/admin/findings?severity={s}{rule_qs}">{s}</a>"#)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let sev_qs = severity
        .map(|s| format!("severity={s}&"))
        .unwrap_or_default();
    let rule_picker: String = [("all", ""), ("gate.", "gate."), ("matrix.", "matrix.")]
        .iter()
        .map(|(label, value)| {
            if rule.unwrap_or("") == *value {
                format!("<strong>{label}</strong>")
            } else if value.is_empty() {
                format!(r#"<a href="/admin/findings?{sev_qs}">{label}</a>"#)
            } else {
                format!(r#"<a href="/admin/findings?{sev_qs}rule={value}">{label}</a>"#)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let (limit, adjusted) = page_size(Limit::ConsoleBrowse, q.limit.as_deref());
    let limit_s = limit.to_string();
    let href = |before: Option<&str>| {
        list_href(
            "/admin/findings",
            &[
                ("severity", severity),
                ("rule", rule),
                ("limit", Some(limit_s.as_str())),
                ("before", before),
            ],
        )
    };
    let table = match reports_api::op_findings_page(
        &state,
        &admin.tenant.tenant_id,
        kind,
        family,
        q.before.as_deref(),
        limit,
    )
    .await
    {
        Ok(page) => {
            let table = html_table(
                &[
                    "recorded", "severity", "rule", "version", "seq", "scope", "message",
                ],
                &page
                    .rows
                    .iter()
                    .map(|f| {
                        vec![
                            esc(&f.recorded_at),
                            severity_badge(&f.severity),
                            format!("<code>{}</code>", esc(&f.rule_id)),
                            format!("<code>{}</code>", esc(&f.version_id)),
                            f.seq.to_string(),
                            opt(&f.scope_path),
                            esc(&f.message),
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            let newest = q.before.as_ref().map(|_| href(None));
            let older = page.next_before.as_deref().map(|nb| href(Some(nb)));
            format!(
                "{table}{}",
                pager(page.rows.len(), page.total, newest, older)
            )
        }
        Err(e) => store_note(&e),
    };
    let body = format!(
        r#"{adjusted}<div class="legend">severity: {picker} &nbsp;·&nbsp; rule: {rule_picker}</div><div class="card">{table}</div>
<div class="notice">Persisted findings across every lineage, newest first, one bounded page at a time. A <strong>block</strong> is a refused write; a <strong>warn</strong> disputed a claim without refusing it. <code>gate.</code> findings come from the kernel gates at write time; <code>matrix.</code> findings are filed by Munarium Matrix's reconciliation (warn/info only — they never block). Per-version detail: <code>GET /v1/versions/{{id}}/findings?rule_prefix=</code>.</div>"#
    );
    render(&admin, "findings", "Gate findings", &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_beyond_the_counted_rows_says_more_than() {
        let shown = |total| pager(50, total, None, None);
        assert!(shown(reports::COUNTED).contains("showing 50 of 10000,"));
        assert!(shown(reports::COUNTED + 1).contains("showing 50 of more than 10,000,"));
    }

    fn collection(status: &str, active: Option<&str>) -> dto::CollectionDto {
        dto::CollectionDto {
            id: "col-1".into(),
            name: "contracts".into(),
            shape_ref: "s@1".into(),
            access_level: 0,
            compartments: Vec::new(),
            status: status.into(),
            description: None,
            created_at: "2026-01-01".into(),
            source_count: 3,
            active_index: active.map(String::from),
        }
    }

    fn ops(
        version: Option<&str>,
        engine: Option<&str>,
        artifact: Option<&str>,
    ) -> reports_api::CollectionOps {
        reports_api::CollectionOps {
            collection_id: "col-1".into(),
            active_version: version.map(String::from),
            serving_engine: engine.map(String::from),
            serving_artifact: artifact.map(String::from),
            builds_running: 1,
            builds_pending: 2,
            last_bound_at: None,
            inference_state: None,
        }
    }

    fn never(_: &str, _: &str) -> Result<bool, String> {
        panic!("residency must not be asked without a serving artifact")
    }

    /// U6: every fact is its own value. Active with no index version, an
    /// engine from the selector (or the PostgreSQL default), residency on
    /// this replica, and labeled build counts never merge into one badge.
    #[test]
    fn collection_facts_keep_each_fact_separate() {
        // Active, no index version yet, PostgreSQL by default, a build.
        let o = ops(None, None, None);
        let f = collection_facts(&collection("active", None), Ok(&o), &never);
        assert_eq!(f.status, r#"<span class="badge good">active</span>"#);
        assert!(
            f.active_index.contains(">none</span>"),
            "{}",
            f.active_index
        );
        assert!(f.engine.contains(">postgres</span>"), "{}", f.engine);
        assert!(f.engine.contains("no rollout row"), "{}", f.engine);
        assert!(f.residency.contains("no active version"), "{}", f.residency);
        assert_eq!(
            f.builds,
            r#"<span class="badge warn">1</span> running · 2 queued"#
        );

        // Retired, yet its active version exists and the datastore serves
        // it, resident here: four facts, four values.
        let o = ops(Some("iv-1"), Some("datastore"), Some("art-1"));
        let here = |v: &str, a: &str| Ok(v == "iv-1" && a == "art-1");
        let f = collection_facts(&collection("retired", Some("iv-1")), Ok(&o), &here);
        assert_eq!(f.status, r#"<span class="badge warn">retired</span>"#);
        assert!(f.active_index.contains(">exists</span> <code>iv-1</code>"));
        assert_eq!(f.engine, r#"<span class="badge">datastore</span>"#);
        assert_eq!(f.residency, r#"<span class="badge good">resident</span>"#);
        // Not resident on a datastore-served scope is a warning; on a
        // PostgreSQL-served one it is a plain fact.
        let away = |_: &str, _: &str| Ok(false);
        let f = collection_facts(&collection("active", Some("iv-1")), Ok(&o), &away);
        assert_eq!(
            f.residency,
            r#"<span class="badge warn">not resident</span>"#
        );
        let o = ops(Some("iv-1"), Some("postgres"), Some("art-1"));
        let f = collection_facts(&collection("active", Some("iv-1")), Ok(&o), &away);
        assert_eq!(f.residency, r#"<span class="badge">not resident</span>"#);
        // A replica that does not track residency says so.
        let untracked = |_: &str, _: &str| Err("not tracked: postgres mode".to_string());
        let f = collection_facts(&collection("active", Some("iv-1")), Ok(&o), &untracked);
        assert!(
            f.residency.contains("not tracked: postgres mode"),
            "{}",
            f.residency
        );
        // Bound to nothing.
        let o = ops(Some("iv-1"), None, None);
        let f = collection_facts(&collection("active", Some("iv-1")), Ok(&o), &never);
        assert!(f.residency.contains("no serving artifact bound"));
        // The collection names a version no row backs.
        let o = ops(None, None, None);
        let f = collection_facts(&collection("active", Some("iv-9")), Ok(&o), &never);
        assert!(
            f.active_index.contains(">missing</span>"),
            "{}",
            f.active_index
        );
    }

    /// A failed operational read is unavailable in every derived column —
    /// never "postgres", "0 running" or "none".
    #[test]
    fn a_failed_operational_read_is_unavailable_not_a_default() {
        let f = collection_facts(
            &collection("active", Some("iv-1")),
            Err("needs the postgres store <x>"),
            &never,
        );
        for v in [
            &f.engine,
            &f.residency,
            &f.builds,
            &f.last_bound,
            &f.inference,
        ] {
            assert!(v.contains(">unavailable</span>"), "{v}");
            assert!(v.contains("needs the postgres store &lt;x&gt;"), "{v}");
            assert!(
                !v.contains("postgres</span>") && !v.contains("0 running"),
                "{v}"
            );
        }
        // The DTO-backed facts are still shown.
        assert!(f.active_index.contains(">exists</span>"));
    }

    /// F5: the collections list has six columns, one per header, and the
    /// collection id cannot break mid-token.
    #[test]
    fn the_collections_list_has_six_columns_and_unbroken_ids() {
        assert_eq!(
            COLLECTION_HEADERS,
            &[
                "collection",
                "status",
                "active index",
                "documents",
                "last source bound",
                "inference"
            ]
        );
        let mut o = ops(Some("iv-1"), None, None);
        o.last_bound_at = Some("2026-12-07 15:37:19 UTC".into());
        o.inference_state = Some("enrolled".into());
        let c = collection("active", Some("iv-1"));
        let row = collection_row(&c, collection_facts(&c, Ok(&o), &never));
        assert_eq!(row.len(), COLLECTION_HEADERS.len());
        assert_eq!(
            row[0],
            r#"<a href="/admin/collections/col-1">contracts</a><br><code style="white-space:nowrap">col-1</code>"#
        );
        assert_eq!(row[3], "3");
        assert_eq!(row[4], "2026-12-07 15:37:19 UTC");
        assert_eq!(row[5], r#"<span class="badge good">enrolled</span>"#);

        // Nothing bound: says so, rather than an empty cell or "none".
        let o = ops(None, None, None);
        let c = collection("active", None);
        let row = collection_row(&c, collection_facts(&c, Ok(&o), &never));
        assert!(row[4].contains("no document bound yet"), "{}", row[4]);
        assert!(
            row[5].contains("not bound to an inference endpoint"),
            "{}",
            row[5]
        );
        // A rolled-back binding is a warning, not a plain fact.
        let mut o = ops(None, None, None);
        o.inference_state = Some("rolled_back".into());
        let f = collection_facts(&c, Ok(&o), &never);
        assert_eq!(
            f.inference,
            r#"<span class="badge warn">rolled_back</span>"#
        );
    }

    /// F6: the audit request id may wrap anywhere, so it cannot push the
    /// table past its card; it is still escaped.
    #[test]
    fn the_audit_request_id_wraps_inside_its_cell() {
        assert_eq!(
            request_id_cell("req-01a25<1>"),
            r#"<code style="overflow-wrap:anywhere">req-01a25&lt;1&gt;</code>"#
        );
    }

    /// F8: the providers legend is one flex item, so its sentence is not
    /// split into columns at the inline `<code>`.
    #[test]
    fn the_providers_legend_is_one_block() {
        assert!(PROVIDERS_LEGEND.contains("<code>default</code>"));
        assert_eq!(
            super::super::storage::split_legends(PROVIDERS_LEGEND),
            Vec::<String>::new()
        );
    }

    /// F3: each recorded state of a turn's skipped list reads differently:
    /// not recorded, none skipped, and each skipped collection with its
    /// reason. Names are escaped; an unknown reason is still shown.
    #[test]
    fn a_turns_skipped_collections_render_with_their_reasons() {
        assert!(skipped_cell(None).contains("not recorded"));
        assert!(skipped_cell(Some(&[])).contains("no permitted collection was skipped"));
        let list = [
            dto::SkippedCollectionDto {
                collection: "a<b".into(),
                reason: "no_active_index".into(),
            },
            dto::SkippedCollectionDto {
                collection: "c".into(),
                reason: "later_reason".into(),
            },
        ];
        assert_eq!(
            skipped_cell(Some(&list)),
            r#"a&lt;b <span class="muted">— no active index version, so there was nothing to search (<code>no_active_index</code>)</span><br>c <span class="muted">— skipped (<code>later_reason</code>)</span>"#
        );
    }
}
