// SPDX-License-Identifier: Apache-2.0
//! Read-only tenant records and the inference tab.

use super::{esc, states, Panel, INFERENCE};
use crate::dashboard::{inference as console_inference, link, AdminCtx, DOCS_BASE};
use crate::inference::{inference_status_for_config, LoadedConfig};
use crate::state::AppState;
use chrono::{DateTime, Utc};
use std::{collections::BTreeMap, fmt::Write as _, sync::Arc};

struct RecordType {
    title: &'static str,
    read: &'static str,
    write: &'static str,
    cli: Option<&'static str>,
}

// Explicit projections leave credentials, provider YAML, and audit payloads
// in their owning stores. Each query uses the session tenant as its only bind.
const RECORDS: &[RecordType] = &[
    RecordType {
        title: "Collection inference bindings",
        read: "SELECT collection_id, jsonb_build_object('provider', provider_config, 'state', state, 'revision', revision, 'embedding', embedding, 'rerank', rerank, 'timeout_ms', timeout_ms), updated_at FROM collection_inference_bindings WHERE tenant_id = $1 ORDER BY collection_id",
        write: "PUT /v1/collections/{id}/inference",
        cli: None,
    },
    RecordType {
        title: "Active index versions",
        read: "SELECT id, jsonb_build_object('collection', collection_id, 'shape', shape_ref), activated_at FROM index_versions WHERE tenant_id = $1 AND active ORDER BY id",
        write: "POST /v1/collections/{id}/activate-index",
        cli: None,
    },
    RecordType {
        title: "Token budget overrides",
        read: "SELECT 'Tenant token budgets'::text, budgets, updated_at FROM max_tokens_budgets WHERE tenant_id = $1",
        write: "POST /v1/max-tokens",
        cli: None,
    },
    RecordType {
        title: "Vocabulary settings",
        read: "SELECT 'Tenant vocabulary settings'::text, settings || jsonb_build_object('revision', revision), NULL::timestamptz FROM vocabulary_settings WHERE tenant_id = $1",
        write: "PUT /v1.2/vocabulary-settings",
        cli: None,
    },
    RecordType {
        title: "Collection governance",
        read: "SELECT DISTINCT ON (collection_id) collection_id, jsonb_build_object('revision', revision, 'policy', policy), recorded_at FROM collection_governance WHERE tenant_id = $1 ORDER BY collection_id, revision DESC",
        write: "PUT /v1.2/collections/{id}/governance",
        cli: None,
    },
    RecordType {
        title: "Monetary prices",
        read: "SELECT id, snapshot, NULL::timestamptz FROM monetary_prices WHERE tenant_id = $1 ORDER BY id",
        write: "POST /v1/monetary/prices",
        cli: None,
    },
    RecordType {
        title: "Command recovery policy",
        // Migration 0039 stores activation as row presence. There is no boolean
        // column, and a tenant without an activation row uses legacy mode.
        read: "SELECT 'Command recovery'::text, jsonb_build_object('enabled', count(*) > 0), max(activated_at) FROM command_recovery_policies WHERE tenant_id = $1",
        write: "POST /v1/command-recovery",
        cli: None,
    },
    RecordType {
        title: "Source retention",
        read: "SELECT source_id, jsonb_build_object('denied', denied, 'hold', hold, 'cleanup_state', cleanup_state), updated_at FROM source_retention WHERE tenant_id = $1 ORDER BY source_id",
        write: "POST /v1/source-retention",
        cli: None,
    },
    RecordType {
        title: "Capability tokens",
        read: "SELECT jti, jsonb_build_object('scopes', scopes, 'expires_at', expires_at, 'revoked_at', revoked_at), COALESCE(revoked_at, issued_at) FROM access_tokens WHERE tenant_id = $1 ORDER BY issued_at DESC, jti",
        write: "POST /v1/access-tokens",
        cli: Some("mmctl token issue <uid> <level> <scopes,csv>"),
    },
];

type StoredRow = (String, Option<serde_json::Value>, Option<DateTime<Utc>>);

fn read_error(message: &str) -> String {
    Panel::Error {
        message,
        request_id: &uuid::Uuid::now_v7().to_string(),
    }
    .render()
}

#[cfg(test)]
#[tokio::test]
async fn document_defaults_console_only_shows_choices_and_restarts() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let mut state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        crate::config::AuthMode::Disabled,
    )
    .await;
    for (capacity, expected) in [
        (
            1_u64 << 30,
            "512 MiB memory, 30 CPU seconds, 60 seconds elapsed, 64 MiB output",
        ),
        (
            3_u64 << 30,
            "2048 MiB memory, 300 CPU seconds, 600 seconds elapsed, 256 MiB output",
        ),
    ] {
        let profile = crate::config::pdf_extraction_for(
            |key| (key == "MUNARIUM_PDF_EXTRACTION").then(|| "isolated".to_string()),
            true,
            4,
            capacity,
        )
        .unwrap();
        std::sync::Arc::get_mut(&mut state)
            .unwrap()
            .extraction
            .pdf_extraction = profile;
        let html = document_defaults(state.pg_pool().unwrap(), &state).await;
        assert!(html.contains(expected), "{html}");
    }
    let env = format!("adoption-{}", uuid::Uuid::new_v4());
    state.fleet.set_environment(&env);
    crate::replica_fleet::beat(&state).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let html = document_defaults(pool, &state).await;
    assert!(html.contains("larger_cache") && html.contains("larger_workers"));
    for switch in ["larger_cache", "larger_workers"] {
        let command = format!(
            "munarium-server document-defaults preview --switch {switch} --expected-replicas {}",
            state.config.replica_count
        );
        assert!(html.contains(&command), "{html}");
    }
    for absent in [
        "<form",
        "accept",
        "collections",
        "documents",
        "paid",
        "bytes",
        "Restart these replicas",
    ] {
        assert!(!html.contains(absent), "{html}");
    }
    sqlx::query(
        "UPDATE server_replica_heartbeats SET running_larger_workers=NOT running_larger_workers
                  WHERE environment_id=$1 AND replica_id=$2",
    )
    .bind(&env)
    .bind(&state.fleet.replica_id)
    .execute(pool)
    .await
    .unwrap();
    let html = document_defaults(pool, &state).await;
    assert!(html.contains("Restart these replicas") && html.contains(&state.fleet.replica_id));
}

// The tenant session has no authority to inspect deployment-wide counts.
async fn document_defaults(pool: &sqlx::PgPool, state: &AppState) -> String {
    let environment = state.fleet.environment();
    let read = munarium_store_pg::document_defaults::adoption::status(pool, &environment);
    let Ok(Ok((cache, workers, restart, unknown))) =
        tokio::time::timeout(crate::replica_fleet::READ_TIMEOUT, read).await
    else {
        return read_error("Could not read document defaults.");
    };
    let mut html = format!(
        "<h3>Document defaults</h3><p>Stored for the deployment: <code>larger_cache</code> {cache}, \
         <code>larger_workers</code> {workers}. This process runs with cache {}, workers {}.</p>",
        state.extraction.larger_cache, state.extraction.larger_workers
    );
    if let crate::config::PdfExtractionConfig::Isolated(limits, _) = state.extraction.pdf_extraction
    {
        let _ = write!(
            html,
            "<p>Isolated worker limits on this process: {} MiB memory, {} CPU seconds, {} seconds elapsed, {} MiB output. Worker slots: {}.</p>",
            limits.memory_bytes / 1_048_576,
            limits.cpu_seconds,
            limits.wall_clock.as_secs(),
            limits.max_output_bytes / 1_048_576,
            limits.max_concurrent,
        );
    }
    if (cache, workers)
        != (
            state.extraction.larger_cache,
            state.extraction.larger_workers,
        )
    {
        html.push_str("<p>This process needs a restart.</p>");
    }
    if !restart.is_empty() {
        let _ = write!(
            html,
            "<p>Restart these replicas: {}.</p>",
            esc(&restart.join(", "))
        );
    }
    if !unknown.is_empty() {
        let _ = write!(
            html,
            "<p>Running settings unknown for {}.</p>",
            esc(&unknown.join(", "))
        );
    }
    html.push_str("<p>The database operator can preview each change separately.</p>");
    for switch in ["larger_cache", "larger_workers"] {
        let _ = write!(
            html,
            "<p><code>munarium-server document-defaults preview --switch {switch} --expected-replicas {}</code></p>",
            state.config.replica_count
        );
    }
    html
}

pub(super) async fn server(state: &AppState, tenant: &str) -> String {
    let mut html = String::from("<h2>Stored records</h2><h3>Console fleet mode</h3>");
    let fleet = match crate::replica_fleet::console_fleet(state).await {
        Some(Ok(fleet)) => super::super::kv(&[
            ("Mode", esc(fleet.mode.as_str())),
            ("Epoch", fleet.epoch.to_string()),
            (
                "Changed",
                fleet
                    .changed_at
                    .as_ref()
                    .map(states::timestamp)
                    .unwrap_or_else(|| "Default mode".into()),
            ),
        ]),
        Some(Err(_)) => read_error("Could not read the console fleet mode."),
        None => format!(
            "<p>{}</p>",
            esc(&crate::replica_fleet::describe_console_login(state).await)
        ),
    };
    html.push_str(&fleet);
    html.push_str("<p>Change the fleet mode with <code>munarium-server console-fleet</code>.</p>");
    html.push_str(&providers(state, tenant).await);
    let Some(pool) = state.pg_pool() else {
        html.push_str(
            &Panel::NotConfigured {
                feature: "Stored settings",
                setting: "MUNARIUM_STORE=postgres",
                guide: "ops/troubleshooting.md",
            }
            .render(),
        );
        return html;
    };
    html.push_str(&document_defaults(pool, state).await);
    for record in RECORDS {
        let _ = write!(
            html,
            "<h3>{}</h3><p>API <code>{}</code>",
            esc(record.title),
            esc(record.write)
        );
        if let Some(cli) = record.cli {
            let _ = write!(html, " · <code>{}</code>", esc(cli));
        }
        html.push_str("</p>");
        match sqlx::query_as::<_, StoredRow>(record.read)
            .bind(tenant)
            .fetch_all(pool)
            .await
        {
            Ok(records) => {
                let rows = records
                    .iter()
                    .map(|(name, value, changed)| {
                        vec![
                            esc(name),
                            value.as_ref().map_or_else(|| "—".into(), code_json),
                            changed
                                .as_ref()
                                .map_or_else(|| "Unrecorded".into(), states::timestamp),
                        ]
                    })
                    .collect::<Vec<_>>();
                html.push_str(&states::stacked_table(
                    &["Record", "Current settings", "Changed"],
                    &rows,
                    "No stored records for this tenant.",
                ));
            }
            Err(_) => html.push_str(&read_error("Could not read this set of stored records.")),
        }
    }
    html
}

async fn providers(state: &AppState, tenant: &str) -> String {
    let mut html = String::from("<h3>Provider configurations</h3><p>API <code>POST /v1/providers</code> · <code>mmctl apply -f &lt;provider.yaml&gt;</code></p>");
    let Ok(configs) = crate::providers_api::op_list_providers(&state.providers, tenant).await
    else {
        html.push_str(&read_error("Could not read provider configurations."));
        return html;
    };
    let changed = match state.pg_pool() {
        Some(pool) => {
            let dates = sqlx::query_as::<_, (String, DateTime<Utc>)>(
                "SELECT name, text_changed_at FROM provider_configs WHERE tenant_id = $1",
            )
            .bind(tenant)
            .fetch_all(pool)
            .await;
            match dates {
                Ok(dates) => dates.into_iter().collect::<BTreeMap<_, _>>(),
                Err(_) => {
                    html.push_str(&read_error(
                        "Provider configuration timestamps are unavailable.",
                    ));
                    BTreeMap::new()
                }
            }
        }
        None => BTreeMap::new(),
    };
    let rows = configs
        .into_iter()
        .filter(|config| config.source == "applied")
        .map(|config| {
            let tier = |model: Option<String>| model.as_deref().map_or_else(|| "—".into(), esc);
            vec![
                esc(&config.name),
                esc(&config.provider),
                if config.credential_ok {
                    "available or unnecessary"
                } else {
                    "absent"
                }
                .into(),
                tier(config.fast),
                tier(config.capable),
                tier(config.frontier),
                changed
                    .get(&config.name)
                    .map_or_else(|| "Unrecorded".into(), states::timestamp),
            ]
        })
        .collect::<Vec<_>>();
    html.push_str(&states::stacked_table(
        &[
            "Provider",
            "Kind",
            "Credential",
            "Fast",
            "Capable",
            "Frontier",
            "Changed",
        ],
        &rows,
        "No applied provider configurations for this tenant.",
    ));
    html
}

fn code_json(value: &serde_json::Value) -> String {
    format!("<code>{}</code>", esc(&value.to_string()))
}

pub(super) async fn inference(state: &Arc<AppState>, admin: &AdminCtx) -> String {
    let mut html = format!(
        r#"<h2>Inference endpoints</h2><p><a href="/admin/inference">Inference console</a> · {}</p>"#,
        link(
            &format!("{DOCS_BASE}guides/inference-endpoints.md"),
            "Inference endpoint guide"
        )
    );
    if !state.inference.enabled() {
        html.push_str(r#"<p class="notice"><code>MUNARIUM_INFERENCE</code> is disabled.</p>"#);
    }
    let Some(pool) = state.pg_pool() else {
        html.push_str(
            &Panel::NotConfigured {
                feature: "Stored inference endpoints",
                setting: "MUNARIUM_STORE=postgres",
                guide: "guides/inference-endpoints.md",
            }
            .render(),
        );
        return html;
    };
    let tenant = &admin.tenant.tenant_id;
    let configs: Vec<(String, DateTime<Utc>)> = match sqlx::query_as(
        "SELECT yaml, text_changed_at FROM provider_configs WHERE tenant_id = $1 ORDER BY name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => {
            html.push_str(&read_error("Could not read stored inference endpoints."));
            return html;
        }
    };
    let mut invalid = false;
    let configs = configs
        .into_iter()
        .filter_map(
            |(yaml, changed)| match LoadedConfig::parse(&yaml, changed) {
                Ok(config) => Some(config),
                Err("config_kind") => None,
                Err(_) => {
                    invalid = true;
                    None
                }
            },
        )
        .collect::<Vec<_>>();
    if invalid {
        html.push_str(&read_error("A stored provider configuration is invalid."));
    }
    if configs.is_empty() {
        if !invalid {
            html.push_str(
                &Panel::Empty {
                    appears: "Endpoint settings",
                    creates: "Apply an openai-compatible provider configuration.",
                }
                .render(),
            );
        }
        return html;
    }
    let can_check = !admin.read_only();
    // Each check uses the inference runtime's existing trust policy and
    // admission limit. Bound in-flight work and the total page wait.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    for batch in configs.chunks(8) {
        let mut checks = tokio::task::JoinSet::new();
        if can_check && tokio::time::Instant::now() < deadline {
            for config in batch {
                let state = Arc::clone(state);
                let config = config.clone();
                let tenant = tenant.clone();
                checks.spawn(munarium_providers::request_context::inherit(async move {
                    let result = tokio::time::timeout_at(
                        deadline,
                        inference_status_for_config(&state.inference, &tenant, &config),
                    )
                    .await;
                    (config.doc.metadata.name, result)
                }));
            }
        }
        let mut results = BTreeMap::new();
        while let Some(completed) = checks.join_next().await {
            if let Ok((name, result)) = completed {
                results.insert(name, result);
            }
        }
        for config in batch {
            let name = &config.doc.metadata.name;
            let _ = write!(
                html,
                "<section><h3>{}</h3><p>Stored configuration changed {}</p>",
                console_inference::endpoint_link(name),
                states::timestamp(&config.text_changed_at)
            );
            html.push_str(&console_inference::endpoint_config(config, true));
            let live = if can_check {
                match results.remove(name) {
                    Some(Ok(Ok(status))) => console_inference::settings_readiness(
                        state, tenant, config, &status, INFERENCE,
                    ),
                    Some(Ok(Err(_))) => read_error("Could not check this endpoint."),
                    _ => read_error("The settings page reached its readiness check deadline."),
                }
            } else {
                "<p>Live readiness and version need the mgmt role.</p>".into()
            };
            html.push_str(&live);
            html.push_str("</section>");
        }
    }
    html
}
