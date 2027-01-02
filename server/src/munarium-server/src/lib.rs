// SPDX-License-Identifier: Apache-2.0
//! munarium-server — three listeners, one service layer, graceful shutdown.
//!   :8080  REST + /docs + /openapi.json + health (HTTPS: h2 + http/1.1;
//!          plain h1 + h2c only with MUNARIUM_TLS=disabled)
//!   :50051 direct gRPC (tonic + health + reflection), TLS like REST;
//!          MUNARIUM_GRPC_ADDR=disabled to turn off
//!   :9090  ops: /healthz, /readyz (real store probe), /metrics (Prometheus text);
//!          always plain HTTP (no credential, no tenant data)
//!
//! `munarium-server openapi` prints the OpenAPI document (CI drift check).
//! `munarium-server settings-reference [path]` prints or writes the generated
//! settings reference (`docs_coverage` drift check).
//! `munarium-server tls-init` generates a certificate set (`tls_init.rs`).

// Production code returns typed errors instead of panicking; tests are exempt.
// The policy, its two exemptions and the per-site record are in
// server/docs/panic-boundaries.md (P15/R32).
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]
// KernelError carries gate-finding vectors by design (policy rejections are the
// payload, not an anomaly), and step/invocation recorders take one argument
// per recorded dimension — both clippy defaults trade away the wrong thing here.
#![allow(clippy::result_large_err, clippy::too_many_arguments)]

mod admission;
#[cfg(test)]
mod admission_tests;
mod answers_api;
#[cfg(test)]
mod application_tests;
mod applications;
mod artifact_damage;
#[cfg(test)]
mod artifact_damage_tests;
mod audit;
mod audit_export;
mod authoring_api;
mod body_access;
mod body_budget;
mod budget_api;
mod capabilities;
#[cfg(test)]
mod capability_tests;
mod capability_tokens;
mod certified;
#[cfg(test)]
mod certified_tests;
mod charts;
mod chronology_api;
mod claim_parts;
mod cleanup;
mod collections_api;
mod command_recovery;
mod config;
mod console_audit;
mod console_bootstrap;
mod console_identity;
mod console_oidc;
mod console_sessions;
#[cfg(test)]
mod crash_recovery;
mod curation;
mod daily_spend;
mod dashboard;
mod datastore_builds;
mod datastore_jobs;
mod datastore_serving;
#[cfg(test)]
mod docs_coverage;
mod document_adoption;
mod document_capacity;
#[cfg(test)]
mod document_date_tests;
mod error;
mod evaluations;
mod evidence_api;
mod evidence_hierarchy;
mod evidence_providers;
mod evidence_reads;
mod evidence_routes;
mod evidence_tables;
#[cfg(test)]
mod gate_reads_tests;
mod governance_api;
#[cfg(test)]
mod governance_baseline;
#[cfg(test)]
mod governance_policy_tests;
mod grpc;
mod grpc_api;
mod grpc_body;
mod grpc_data;
mod grpc_platform;
mod idempotency;
mod index_removal;
mod inference;
#[cfg(test)]
mod inference_tests;
mod ingest_api;
mod interactions;
#[cfg(test)]
mod json_persistence_tests;
mod lifecycle;
mod limit_notice;
#[cfg(test)]
mod limits_inventory;
#[cfg(test)]
mod limits_table_tests;
#[cfg(test)]
mod limits_tests;
mod listener_tls;
mod matrix_mgmt;
mod max_tokens_api;
mod mcp;
#[cfg(feature = "code-mode")]
mod mcp_compute;
#[cfg(feature = "code-mode")]
mod mcp_compute_switch;
mod mcp_generation;
mod mcp_operator;
mod mcp_set_policy;
mod mcp_store;
mod mcp_tool_sets;
mod mcp_tools;
mod memory_plan;
mod metadata_filter;
mod metrics;
mod middleware;
mod migrate;
mod model_context;
mod models;
mod money_api;
mod multi_collection;
mod object_check;
mod openapi;
mod ops;
mod original_api;
mod original_move;
#[cfg(test)]
mod original_tests;
#[cfg(test)]
mod panic_policy;
mod platform_activation;
mod platform_api;
mod platform_identity;
mod platform_records;
mod platform_tls;
mod postgres_only;
mod providers_api;
mod query_api;
#[cfg(test)]
mod quota_tests;
mod quotas;
mod recovery_epoch;
mod recovery_window;
mod replica_fleet;
mod report_page;
mod reports_api;
mod request_decisions;
#[cfg(test)]
mod request_decisions_tests;
mod rest;
mod rest_socket;
mod runbooks_api;
mod scale_diagnostics;
mod search_servers;
mod search_v12;
mod service;
mod session_holds_api;
mod session_ranges;
mod sessions_api;
mod settings;
mod shadow_plane;
mod sign_in_settings;
mod sizing;
mod source_retention_api;
mod state;
mod statement_support;
mod storage_api;
mod supervision;
mod table_work;
#[cfg(test)]
mod telemetry_profile;
#[cfg(test)]
mod test_support;
mod textdiff;
mod tls_init;
mod tokens_api;
#[cfg(test)]
mod v12_tests;
mod validation_cache;
mod verification;
mod vocabulary_api;
mod waits;
#[cfg(test)]
mod wire_compat_tests;

use config::Config;
use munarium_proto::mmp::v1 as pb;
use state::AppState;
use std::sync::Arc;

/// Runs the Server or a command selected by the process arguments.
///
/// Call once from the binary after dispatching the isolated PDF child.
/// This owns the Tokio runtime and logging. Commands and startup failures
/// can terminate the process with their own exit status.
pub fn run() {
    // Certificate generation (1.6.0). It runs before the configuration is
    // read, so it needs no other setting, no runtime and no logging.
    if std::env::args().nth(1).as_deref() == Some(tls_init::SUBCOMMAND) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(tls_init::run(&rest));
    }

    // What `#[tokio::main]` built, with a startup error instead of a panic.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| startup_failure(format!("tokio runtime: {e}")));
    runtime.block_on(serve());
}

/// Omits raw key/value and line fields from SQLx PostgreSQL option warnings so
/// connection-string parameters and pgpass lines never appear in startup logs.
struct SqlxOptionLogFormat<F>(F);

impl<S, N, F> tracing_subscriber::fmt::FormatEvent<S, N> for SqlxOptionLogFormat<F>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
    F: tracing_subscriber::fmt::FormatEvent<S, N>,
{
    fn format_event(
        &self,
        ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let meta = event.metadata();
        let fields = meta.fields();
        let fixed_message = match meta.target() {
            "sqlx_postgres::options::parse"
                if fields.field("key").is_some() && fields.field("value").is_some() =>
            {
                Some("ignoring unrecognized connect parameter")
            }
            "sqlx_postgres::options::pgpass" if fields.field("line").is_some() => {
                Some("Malformed line in pgpass file")
            }
            _ => None,
        };
        if let Some((text, message_field)) = fixed_message.zip(fields.field("message")) {
            let display = tracing::field::display(text);
            let values = [(&message_field, Some(&display as &dyn tracing::Value))];
            let value_set = fields.value_set(&values);
            let sanitized = tracing::Event::new(meta, &value_set);
            return self.0.format_event(ctx, writer, &sanitized);
        }
        self.0.format_event(ctx, writer, event)
    }
}

/// Subcommands that run once against the configuration and bind no
/// listener: they read no certificate and need no plaintext opt-out.
const ONE_SHOT_SUBCOMMANDS: [&str; 5] = [
    "artifact-damage",
    "console-fleet",
    "platform-enroll",
    "replicas",
    "sign-in-settings",
];

async fn serve() {
    if std::env::args().nth(1).as_deref() == Some("openapi") {
        match serde_json::to_string_pretty(&openapi::doc()) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("openapi error: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().nth(1).as_deref() == Some("settings-reference") {
        let markdown = settings::render_reference();
        match std::env::args_os().nth(2) {
            Some(path) => {
                if let Err(e) = std::fs::write(&path, markdown.as_bytes()) {
                    eprintln!("settings-reference error: {e}");
                    std::process::exit(1);
                }
            }
            None => print!("{markdown}"),
        }
        return;
    }

    // It needs only the PostgreSQL settings. It starts the log itself, because
    // `--check` prints a clean JSON stream.
    if std::env::args().nth(1).as_deref() == Some("migrate") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        logging::output::exit(migrate::run(&args).await);
    }

    if std::env::args().nth(1).as_deref() == Some("audit-bodies") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(interactions::bodies::command(&args).await);
    }
    if std::env::args().nth(1).as_deref() == Some("originals") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        std::process::exit(original_move::run(&args).await);
    }

    // The operator needs the database settings and a clean JSON stream.
    if std::env::args().nth(1).as_deref() == Some("document-defaults") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(document_adoption::run(&args).await);
    }

    // The isolated recovery command needs only the PostgreSQL settings.
    // Keep its machine-readable output separate from service startup logs.
    if std::env::args().nth(1).as_deref() == Some("recovery-epoch") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(recovery_epoch::run(&args).await);
    }

    // Read only, with a report of its own, so it needs no service startup.
    if std::env::args().nth(1).as_deref() == Some("object-check") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(object_check::run(&args).await);
    }

    // Read only, like object-check.
    if std::env::args().nth(1).as_deref() == Some("erased-index-files") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(index_removal::erased::run(&args).await);
    }

    if let Some(name) = std::env::args().nth(1) {
        if !ONE_SHOT_SUBCOMMANDS.contains(&name.as_str()) {
            eprintln!("Unknown command. Start without arguments or use tls-init, openapi, settings-reference, migrate, audit-bodies, originals, document-defaults, recovery-epoch, object-check, erased-index-files, {}.", ONE_SHOT_SUBCOMMANDS.join(", "));
            std::process::exit(2);
        }
    }

    init_logging();
    let _drain = logging::output::Drain;
    let (mut config, listeners) = configure();
    if run_command(&config).await {
        return;
    }
    let export = audit_export::Export::load(
        &config.outbound,
        config.store == config::StoreKind::Postgres,
    )
    .await
    .unwrap_or_else(|message| {
        eprintln!("config error: {message}");
        logging::output::exit(2)
    });
    let connections = export.as_ref().map_or(0, audit_export::Export::connections);
    let sizing = sizing::Sizing::resolve(&mut config, connections)
        .await
        .unwrap_or_else(|message| {
            eprintln!("config error: {message}");
            logging::output::exit(2)
        });
    let (grpc_socket, admission) = Listeners::validate(&config);
    let state = AppState::new_with_admission(config, admission)
        .await
        .unwrap_or_else(|e| startup_failure(e));
    let _ = state.sizing.set(sizing);
    match listeners.run(&state, grpc_socket, export).await {
        Ok(false) => {}
        Ok(true) => logging::output::exit(1),
        Err(e) => startup_failure(e),
    }
}

mod correlation;
mod logging;

fn init_logging() {
    if let Err(message) = correlation::configure() {
        eprintln!("config error: {message}");
        std::process::exit(2);
    }
    logging::init();
    settings::warn_unknown();
}

fn configure() -> (Config, Listeners) {
    // Listener TLS (1.6.0): validated first, and the certificate and key
    // opened and checked, before anything binds. TLS is the default; a missing file is a
    // configuration error, never a plaintext listener in its place. The
    // one-shot subcommands below bind no listener, so they need neither a
    // certificate nor the plaintext opt-out.
    let one_shot = std::env::args()
        .nth(1)
        .is_some_and(|a| ONE_SHOT_SUBCOMMANDS.contains(&a.as_str()));
    let role = search_servers::Role::from_env().unwrap_or_else(|e| {
        eprintln!("config error: {e}");
        logging::output::exit(2);
    });
    let for_requests = !matches!(role, search_servers::Role::Search(_));
    let (transport, listener_tls) = if one_shot || !for_requests {
        (None, None)
    } else {
        let transport = match listener_tls::Transport::from_env() {
            Ok(t) => t,
            Err(e) => {
                eprintln!("config error: {e}");
                logging::output::exit(2);
            }
        };
        let loaded = match transport.load() {
            Ok(t) => t,
            Err(e) => {
                eprintln!("config error: {e}");
                logging::output::exit(2);
            }
        };
        (Some(transport), loaded)
    };
    let serves_tls = transport.as_ref().is_some_and(|t| t.listener.serves_tls());
    let config = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            logging::output::exit(2);
        }
    };
    let shutdown_delay = match settings::values::SHUTDOWN_DELAY_SECS.read() {
        Ok(seconds) => std::time::Duration::from_secs(seconds),
        Err(e) => {
            eprintln!("config error: {e}");
            logging::output::exit(2);
        }
    };
    let bootstrap = if transport.is_some() {
        config
            .console_bootstrap_enabled()
            .unwrap_or_else(|e| startup_failure(e))
    } else {
        false
    };
    if config.console_auth_exposed() && transport.is_some() {
        tracing::warn!(
            "MUNARIUM_AUTH_MODE=disabled on a non-loopback MUNARIUM_HTTP_ADDR: anyone who can reach the console can use it"
        );
    }
    match transport.as_ref().map(|t| (&t.listener, &t.public_url)) {
        Some((listener_tls::ListenerTls::Disabled, Some(url))) if url.https => tracing::warn!(
            public_url = %url.origin,
            "MUNARIUM_TLS=disabled: the REST and gRPC listeners serve plain HTTP; \
             TLS is terminated upstream at MUNARIUM_CONSOLE_PUBLIC_URL"
        ),
        Some((listener_tls::ListenerTls::Disabled, _)) => tracing::warn!(
            "MUNARIUM_TLS=disabled: the REST listener (API, MCP, console) and the direct \
             gRPC listener serve plain HTTP, readable by anything on the network path"
        ),
        _ => {}
    }
    // Validated with the rest of the configuration, before anything binds;
    // AppState reads it again when it builds the extractor registry.
    if let Err(e) = config::pdf_extraction_from_env() {
        eprintln!("config error: {e}");
        logging::output::exit(2);
    }
    // The console login (ClearView U10). `legacy` is the v1.4 default; the
    // switch is an explicit operator decision (docs/design/console-sessions.md).
    match console_sessions::ConsoleSessionSettings::from_env() {
        Ok(s) => {
            if s.sessions() {
                tracing::info!(
                    idle_secs = s.idle_secs,
                    max_secs = s.max_secs,
                    secure_cookie = s.secure_cookie,
                    "console sessions enabled (MUNARIUM_CONSOLE_SESSIONS=enabled)"
                );
            }
            // The posture covers every login, the v1.4 cookie included.
            if s.secure_cookie
                && console_sessions::cookie_secure_setting_is_false(|k| std::env::var(k).ok())
            {
                tracing::warn!(
                    "MUNARIUM_CONSOLE_COOKIE_SECURE=false is overridden: the console is served \
                     over HTTPS (a TLS listener or an https:// MUNARIUM_CONSOLE_PUBLIC_URL), so \
                     its cookie is always Secure"
                );
            }
        }
        Err(e) => {
            eprintln!("config error: {e}");
            logging::output::exit(2);
        }
    }
    // The MCP endpoint (ClearView A1-A9). Off unless MUNARIUM_MCP=enabled;
    // every MCP setting is validated either way, and an enabled endpoint is
    // checked against the rest of the configuration before anything binds.
    match mcp::McpSettings::from_env().and_then(|s| s.check_compatible(&config).map(|_| s)) {
        Ok(s) if s.enabled => tracing::info!(
            paid_tools = s.paid_tools,
            execution = ?s.execution,
            policies = s.generation.len(),
            "MCP endpoint enabled (MUNARIUM_MCP=enabled): POST /mcp on the REST listener"
        ),
        Ok(_) => {}
        Err(e) => {
            eprintln!("config error: {e}");
            logging::output::exit(2);
        }
    }
    tracing::info!(?config.store, http = %config.http_addr, grpc = ?config.grpc_addr, instance = %config.instance_id, role = role.as_str(), "starting");

    (
        config,
        Listeners {
            transport,
            bootstrap,
            listener_tls,
            serves_tls,
            shutdown_delay,
        },
    )
}

async fn run_command(config: &Config) -> bool {
    if std::env::args().nth(1).as_deref() == Some("artifact-damage") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        logging::output::exit(artifact_damage::run(config, &args).await);
    }

    if std::env::args().nth(1).as_deref() == Some("console-fleet") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        logging::output::exit(replica_fleet::run(config, &args).await);
    }

    if std::env::args().nth(1).as_deref() == Some("replicas") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        logging::output::exit(replica_fleet::operator::run(config, &args).await);
    }

    if std::env::args().nth(1).as_deref() == Some("sign-in-settings") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        logging::output::exit(sign_in_settings::run(config, &args).await);
    }

    if std::env::args().nth(1).as_deref() == Some("platform-enroll") {
        let settings = config.platform.as_ref().unwrap_or_else(|| {
            startup_failure("platform-enroll requires platform-v1 configuration")
        });
        let pg = if config.store == config::StoreKind::Postgres {
            let url = settings::direct_database_url()
                .or(config.database_url.clone())
                .unwrap_or_else(|| startup_failure("platform enrollment requires a database"));
            Some(
                migrate::current_store(&url)
                    .await
                    .unwrap_or_else(|e| startup_failure(format!("platform enrollment: {e}"))),
            )
        } else {
            None
        };
        if let Err(e) = platform_api::initialize_checkpoints(settings, pg.as_ref()).await {
            startup_failure(e);
        }
        println!("Platform enrollment checkpoints created; no governing artifact activated.");
        return true;
    }

    false
}

type Planes = tokio::task::JoinSet<supervision::PlaneExit>;

struct Listeners {
    transport: Option<listener_tls::Transport>,
    bootstrap: bool,
    listener_tls: Option<listener_tls::LoadedTls>,
    serves_tls: bool,
    shutdown_delay: std::time::Duration,
}

impl Listeners {
    fn validate(config: &Config) -> (Option<std::net::SocketAddr>, admission::AdmissionConfig) {
        // Validate the gRPC address BEFORE any listener binds: a bad
        // MUNARIUM_GRPC_ADDR used to panic only after the REST plane was already
        // up and logged as listening — a half-started process.
        let grpc_socket = match config.grpc_addr.as_deref() {
            Some(addr) => match addr.parse() {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("config error: MUNARIUM_GRPC_ADDR '{addr}' does not parse: {e}");
                    logging::output::exit(2);
                }
            },
            None => None,
        };

        // Admission by work class (R7/B3). Validated with the other settings,
        // before any listener binds: a reserve that leaves no ordinary slot is a
        // config error, not a server that sheds everything.
        let admission = match admission::AdmissionConfig::from_env(config.max_concurrency) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("config error: {e}");
                logging::output::exit(2);
            }
        };
        if admission != admission::AdmissionConfig::legacy(config.max_concurrency) {
            tracing::info!(
                ceiling = admission.ceiling,
                control_reserve = admission.control_reserve,
                heavy_limit = admission.heavy_limit,
                "admission by work class enabled (per plane)"
            );
        }

        (grpc_socket, admission)
    }

    async fn run(
        &self,
        state: &Arc<AppState>,
        grpc_socket: Option<std::net::SocketAddr>,
        export: Option<audit_export::Export>,
    ) -> Result<bool, String> {
        let mut tasks = Planes::new();
        match self.start(state, &mut tasks, grpc_socket, export).await {
            Ok(shutdown) => Ok(drain(state, tasks, shutdown).await),
            Err(error) => {
                // A required listener failed after earlier starts. Do not
                // spend the normal serving grace period on a failed boot.
                // Without a listener nothing was served, so a start that is
                // tried again and again does not hold back other replicas.
                let served = !tasks.is_empty();
                state.workers.stopped().await;
                tasks.shutdown().await;
                if !served {
                    replica_fleet::sign_off(state).await;
                }
                Err(error)
            }
        }
    }

    async fn start(
        &self,
        state: &Arc<AppState>,
        tasks: &mut Planes,
        grpc_socket: Option<std::net::SocketAddr>,
        export: Option<audit_export::Export>,
    ) -> Result<Shutdown, String> {
        let config = &state.config;
        let searches = match state.server_role() {
            search_servers::Role::Search(listener) => Some(listener),
            _ => None,
        };
        if searches.is_none() {
            quotas::startup(state).await.map_err(|e| e.to_string())?;
        }
        if let Some(transport) = self.transport.as_ref() {
            state
                .console
                .configure_deployment(transport.clone(), self.bootstrap)?;
            // Before the first-run token is issued and before anything binds.
            sign_in_settings::startup(state)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(token) = console_bootstrap::initialize(state)
                .await
                .map_err(|e| e.to_string())?
            {
                eprintln!("First-run console management token (valid for 24 hours): {token}");
            }
        }

        // One signal listener for the whole process, installed before any
        // listener binds: a platform that cannot deliver SIGTERM (or the Windows
        // equivalent) is a startup failure, not a panic inside a serving task.
        let mut shutdown = Shutdown::install(&state.workers)
            .map_err(|e| format!("shutdown signal handler: {e}"))?;
        shutdown.delay = self.shutdown_delay;

        let mut grpc_server = tonic::transport::Server::builder();
        if let Some(settings) = &config.platform {
            let tls = platform_tls::grpc_tls(settings)
                .map_err(|_| "invalid platform gRPC TLS configuration")?;
            grpc_server = grpc_server
                .tls_config(tls)
                .map_err(|_| "invalid platform gRPC TLS configuration")?;
        } else if let Some(tls) = &self.listener_tls {
            grpc_server = grpc_server
                .tls_config(tls.grpc())
                .map_err(|e| format!("gRPC TLS configuration: {e}"))?;
        }
        // A search Server answers no person and no application. Quotas,
        // sign-in, runs and exports are not its task.
        if searches.is_none() {
            if let Some(pool) = state.pg_pool() {
                state
                    .workers
                    .start(vocabulary_api::worker(Arc::downgrade(state), pool.clone()));
                audit_export::spawn_cleanup(&state.workers, pool);
                let gates = settings::values::GATE_READS.read()?;
                let indexes = gates != munarium_store_pg::gate_reads::GateReads::Full;
                let direct = settings::direct_database_url()
                    .map(|url| {
                        url.parse()
                            .map_err(|_| "invalid MUNARIUM_DATABASE_DIRECT_URL")
                    })
                    .transpose()?;
                state.workers.start(check_claim_values(
                    pool.clone(),
                    direct.clone(),
                    claim_parts::Division::into(settings::values::CLAIM_PARTS.read()?),
                    indexes,
                ));
                session_ranges::before_serving(pool, direct.as_ref()).await;
                let width = settings::values::SESSION_TURN_RANGE.read()?;
                let days = cleanup::retention_days(settings::SESSION_RETENTION_DAYS)
                    .map_err(|e| e.to_string())?;
                state
                    .workers
                    .start(session_ranges::keep(pool.clone(), direct, width, days));
            }
            if let Some(export) = export {
                export.start(state)?;
            }
            runbooks_api::runs::start_renewals(state);
            runbooks_api::runs::start_continuations(state);
            evaluations::begin(state)?;
            // The replica heartbeat (ClearView SCALE-3 and LOGIN1): `quotas::startup`
            // wrote the first one before it read what is required of this process.
            // A later failure is never fatal.
            replica_fleet::spawn_heartbeat(state);
        }

        // Drain visibility: the moment a shutdown signal fires, both planes'
        // /readyz flip to 503 "draining" so load balancers stop routing here.
        // The listeners stay open for MUNARIUM_SHUTDOWN_DELAY_SECS, then
        // in-flight requests finish under the grace window.
        state.workers.start({
            let draining = state.draining.clone();
            let shutdown = shutdown.clone();
            async move {
                shutdown.wait().await;
                draining.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });

        if let Some(listener) = searches {
            let parts = state
                .datastore_parts()
                .ok_or("a search Server needs its local indexes")?;
            let stopping = shutdown.clone();
            let stop = move || stopping.clone().closing();
            let (addr, server) =
                search_servers::listen(state, listener, parts.held(), config.max_concurrency, stop)
                    .await?;
            tracing::info!(%addr, "search plane listening");
            tasks.spawn(async move { ("search", server.await.map_err(|e| e.to_string())) });
            Self::ops(state, tasks, &shutdown).await;
            return Ok(shutdown);
        }
        self.rest(state, tasks, &shutdown).await?;
        if let Some(socket) = grpc_socket {
            self.grpc(state, tasks, &shutdown, socket, grpc_server)
                .await?;
        }
        Self::ops(state, tasks, &shutdown).await;
        Ok(shutdown)
    }

    async fn rest(
        &self,
        state: &Arc<AppState>,
        tasks: &mut Planes,
        shutdown: &Shutdown,
    ) -> Result<(), String> {
        let app = rest_socket::served(rest::router(state.clone()));
        let addr = state.config.http_addr.clone();
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => return Err(format!("bind {addr}: {e}")),
        };
        let shutdown = shutdown.clone();
        if let Some(settings) = state.config.platform.clone() {
            let listener = platform_tls::MtlsListener::new(listener, settings)
                .map_err(|_| "invalid platform REST TLS configuration")?;
            tracing::info!(%addr, "REST plane listening");
            tasks.spawn(async move {
                let result = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<platform_tls::PeerInfo>(),
                )
                .with_graceful_shutdown(shutdown.closing())
                .await;
                ("REST", result.map_err(|e| e.to_string()))
            });
        } else if let Some(tls) = &self.listener_tls {
            let listener = tls.listener(listener);
            tracing::info!(%addr, tls = true, "REST plane listening");
            tasks.spawn(async move {
                let result = axum::serve(listener, app)
                    .with_graceful_shutdown(shutdown.closing())
                    .await;
                ("REST", result.map_err(|e| e.to_string()))
            });
        } else {
            tracing::info!(%addr, tls = false, "REST plane listening");
            tasks.spawn(async move {
                let result = axum::serve(rest_socket::RestListener(listener), app)
                    .with_graceful_shutdown(shutdown.closing())
                    .await;
                ("REST", result.map_err(|e| e.to_string()))
            });
        }
        Ok(())
    }

    async fn grpc(
        &self,
        state: &Arc<AppState>,
        tasks: &mut Planes,
        shutdown: &Shutdown,
        socket: std::net::SocketAddr,
        grpc_server: tonic::transport::Server,
    ) -> Result<(), String> {
        let (mut health_reporter, health_service) = tonic_health::server::health_reporter();
        health_reporter
            .set_serving::<pb::command_service_server::CommandServiceServer<grpc::CommandSvc>>()
            .await;
        let reflection = match tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(munarium_proto::FILE_DESCRIPTOR_SET)
            .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET)
            .build_v1()
        {
            Ok(r) => r,
            Err(e) => return Err(format!("gRPC reflection service: {e}")),
        };
        let command = pb::command_service_server::CommandServiceServer::new(grpc::CommandSvc {
            state: state.clone(),
        });
        let query = pb::query_service_server::QueryServiceServer::new(grpc::QuerySvc {
            state: state.clone(),
        });
        // Source chunks are whole-document slices; tonic's 4 MiB default
        // would reject a large chunk mid-upload.
        let ingest = pb::ingest_service_server::IngestServiceServer::new(grpc_data::IngestSvc {
            state: state.clone(),
        })
        .max_decoding_message_size(rest::MAX_SOURCE_BYTES);
        let retrieval =
            pb::retrieval_service_server::RetrievalServiceServer::new(grpc_data::RetrievalSvc {
                state: state.clone(),
            });
        let runbook =
            pb::runbook_service_server::RunbookServiceServer::new(grpc_data::RunbookSvc {
                state: state.clone(),
            });
        let provider =
            pb::provider_service_server::ProviderServiceServer::new(providers_api::ProviderSvc {
                state: state.clone(),
            });
        // platform twins (2026-08-18): the session data plane and the served
        // half of AdminService (access tokens; tenant RPCs answer
        // UNIMPLEMENTED — see proto/mmp/v1/admin.proto).
        let session =
            pb::session_service_server::SessionServiceServer::new(grpc_platform::SessionSvc {
                state: state.clone(),
            });
        let admin = pb::admin_service_server::AdminServiceServer::new(grpc_platform::AdminSvc {
            state: state.clone(),
        });
        let api = pb::server_api_service_server::ServerApiServiceServer::new(
            grpc_api::ServerApiSvc::new(state.clone()),
        )
        // Keep the full REST payload ceiling; protobuf framing and request
        // parameters have a separate small allowance.
        .max_decoding_message_size(rest::MAX_SOURCE_BYTES + 65536)
        .max_encoding_message_size(rest::MAX_SOURCE_BYTES + 65536);
        // Bind INLINE, before the spawn and before "listening" is logged —
        // the same fail-loudly shape as the REST plane. Until 2026-08-17 the
        // bind happened inside the spawned task after the log line, so an
        // occupied port produced a half-started process that answered REST
        // health checks under a false gRPC "listening" line (dev-guide §13
        // entry 4, closed).
        let listener = match tokio::net::TcpListener::bind(socket).await {
            Ok(l) => l,
            Err(e) => return Err(format!("bind gRPC {socket}: {e}")),
        };
        tracing::info!(
            addr = %socket,
            tls = self.serves_tls,
            "direct gRPC plane listening"
        );
        let capture_layer = middleware::GrpcCaptureLayer {
            state: state.clone(),
        };
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            let result = grpc_server
                .layer(capture_layer)
                .add_service(health_service)
                .add_service(reflection)
                .add_service(command)
                .add_service(query)
                .add_service(ingest)
                .add_service(retrieval)
                .add_service(runbook)
                .add_service(provider)
                .add_service(session)
                .add_service(admin)
                .add_service(api)
                .serve_with_incoming_shutdown(
                    tokio_stream::wrappers::TcpListenerStream::new(listener),
                    shutdown.closing(),
                )
                .await;
            ("gRPC", result.map_err(|e| e.to_string()))
        });
        Ok(())
    }

    async fn ops(state: &Arc<AppState>, tasks: &mut Planes, shutdown: &Shutdown) {
        let addr = state.config.ops_addr.clone();
        let app = ops::router(state.clone());
        if let Ok(listener) = tokio::net::TcpListener::bind(&addr).await {
            tracing::info!(%addr, "ops listening");
            let shutdown = shutdown.clone();
            tasks.spawn(async move {
                let result = axum::serve(listener, app)
                    .with_graceful_shutdown(shutdown.closing())
                    .await;
                ("ops", result.map_err(|e| e.to_string()))
            });
        } else {
            tracing::warn!(%addr, "ops port unavailable; continuing without it");
        }
    }
}

/// Lets reads of a part of the facts be fast, divides the claims, and with
/// `indexes` also makes the checks of an append fast, once for each database. It
/// looks again every ten minutes, and logs only what has changed.
async fn check_claim_values(
    pool: sqlx::PgPool,
    direct: Option<sqlx::postgres::PgConnectOptions>,
    mut division: claim_parts::Division,
    indexes: bool,
) {
    use munarium_store_pg::{
        claim_values::{prepare, Check},
        gate_reads,
    };
    const GUIDE: &str = "server/docs/guides/server-1.7.md#check-that-stored-claims-can-be-read";
    let mut before = None;
    let mut built_before = None;
    loop {
        let found = prepare(&pool, direct.as_ref())
            .await
            .map_err(|error| error.to_string());
        let done = found == Ok(Check::Done);
        metrics::CLAIMS_CHECKED.store(done, std::sync::atomic::Ordering::Relaxed);
        let mut soon = found == Ok(Check::Elsewhere);
        if before.as_ref() != Some(&found) {
            match &found {
                Ok(Check::Done) => tracing::info!(
                    "stored claims are checked; fact reads with a limit or a scope read only their part"
                ),
                Ok(Check::Elsewhere) => {}
                Ok(Check::Replaced) => tracing::warn!(
                    "a newer Server has changed the values of claims; fact reads of this Server read the whole version"
                ),
                Ok(Check::NotAllowed) => tracing::warn!(
                    guide = GUIDE,
                    "the database role may not change the table claims; its owner must add the constraint claims_readable_1, until then fact reads read the whole version"
                ),
                Err(error) => tracing::warn!(
                    %error,
                    guide = GUIDE,
                    "stored claims are not checked; fact reads read the whole version"
                ),
            }
            before = Some(found);
        }
        if done {
            soon |= division.look(&pool, direct.as_ref()).await;
        }
        // This can take hours on large tables.
        if indexes {
            let built = gate_reads::prepare(&pool, direct.as_ref())
                .await
                .map_err(|e| e.to_string());
            soon |= built == Ok(false);
            if built_before.as_ref() != Some(&built) {
                match &built {
                    Ok(true) => tracing::info!("the indexes for append checks by key are ready"),
                    Ok(false) => tracing::info!(
                        "the indexes for append checks by key are not ready yet; this or another Server goes on with them"
                    ),
                    Err(error) => tracing::warn!(
                        %error,
                        guide = "server/docs/api/rest.md#append-checks-on-large-versions",
                        "the indexes for append checks by key are missing; each append reads all claims"
                    ),
                }
                built_before = Some(built);
            }
        }
        let wait = if soon { 30 } else { 600 };
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
}

async fn drain(state: &Arc<AppState>, tasks: Planes, shutdown: Shutdown) -> bool {
    let grace = std::time::Duration::from_secs(state.config.shutdown_grace_secs);
    // SCALE-2: the builder loop, where enabled, stops claiming on the same
    // signal and finishes or releases its claim within the same grace window,
    // while the planes drain. A builder still working at the deadline is
    // aborted and its claim lapses as after a crash.
    let builder = {
        let shutdown = shutdown.clone();
        async move {
            if datastore_jobs::has_builder(state) {
                shutdown.wait().await;
                datastore_jobs::drain_builder(state, grace).await;
            }
        }
    };
    let listeners = async {
        let failed = supervision::supervise(tasks, shutdown, &state.draining, grace).await;
        if state.pg_pool().is_some() {
            state.interactions_tx.flush().await;
        }
        failed
    };
    let (failed, ()) = tokio::join!(listeners, builder);
    state.workers.stopped().await;
    // A plane that failed or ran past the grace period may have left a request
    // behind. Its heartbeat then expires and the replica stays unconfirmed.
    if !failed {
        replica_fleet::sign_off(state).await;
    }
    failed
}

/// Report a startup failure the way `AppState::new` failures already are: one
/// `startup error:` line on stderr and exit status 1, with no panic backtrace.
/// Configuration errors keep exit status 2 (P15/R32).
fn startup_failure(message: impl std::fmt::Display) -> ! {
    eprintln!("startup error: {message}");
    logging::output::exit(1);
}

/// Resolve on ANY shutdown request the platform can send. Until 2026-08-17
/// this awaited only ctrl_c (SIGINT) — Kubernetes and Container Apps send
/// SIGTERM, so the graceful drain (MUNARIUM_SHUTDOWN_GRACE_SECS) never fired
/// under an orchestrator and every rolling restart was a hard kill. The
/// Windows arm keeps the dev loop honest with the same select shape.
///
/// The handler is installed ONCE, by `install`, and fanned out to every plane
/// through a watch channel. Each plane used to install its own, and an
/// installation failure was an `expect` inside a serving task (P15/R32).
#[derive(Clone)]
struct Shutdown {
    receiver: tokio::sync::watch::Receiver<bool>,
    sender: tokio::sync::watch::Sender<bool>,
    /// Fired when the listeners stop accepting.
    closing: tokio::sync::watch::Sender<bool>,
    /// Time from a platform signal to `closing`.
    delay: std::time::Duration,
}

impl Shutdown {
    fn install(workers: &lifecycle::Workers) -> std::io::Result<Self> {
        let (fired, rx) = tokio::sync::watch::channel(false);
        let sender = fired.clone();
        #[cfg(unix)]
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        #[cfg(windows)]
        let mut shut = tokio::signal::windows::ctrl_shutdown()?;
        workers.start(async move {
            #[cfg(unix)]
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            #[cfg(windows)]
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = shut.recv() => {}
            }
            let _ = fired.send(true);
        });
        Ok(Self {
            receiver: rx,
            sender,
            closing: Default::default(),
            delay: std::time::Duration::ZERO,
        })
    }

    /// Requests shutdown and closes the listeners, without a delay.
    fn request(&self) {
        self.sender.send_replace(true);
        self.closing.send_replace(true);
    }

    /// Resolves once a platform signal or the serving supervisor requests shutdown.
    async fn wait(mut self) {
        let _ = self.receiver.wait_for(|fired| *fired).await;
    }

    /// Resolves once the listeners must stop accepting: after a platform
    /// signal and its delay, or at once when a plane failed.
    async fn closing(self) {
        let _ = self.closing.subscribe().wait_for(|closed| *closed).await;
    }
}
