// SPDX-License-Identifier: Apache-2.0
//! Restart-bound values and file readability captured as the Server starts.

use super::{opt_out, row, Rows, NOT_SET};
use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StoreKind};
use crate::console_sessions::{ConsoleSessionSettings, ProxySignIn};
use crate::inference::InferenceSettings;
use crate::listener_tls::{ListenerTls, Transport};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) struct StartupSettings {
    groups: BTreeMap<&'static str, Rows>,
}

#[derive(Clone, Copy)]
enum Display {
    Value,
    Url,
    File,
    Directory,
    Secret,
    Reference,
}

use Display::{Directory, File, Reference, Secret, Url, Value};

type Inventory = &'static [(
    &'static str,
    &'static [(&'static str, &'static str, Display)],
)];

// The literal names are an allowlist. Never enumerate or display raw environment variables.
const INVENTORY: Inventory = &[
    (
        "Store",
        &[
            ("STORE", "memory", Value),
            ("DATABASE_URL", NOT_SET, Secret),
            ("DB_MAX_CONNS", "10", Value),
        ],
    ),
    (
        "Listeners",
        &[
            ("HTTP_ADDR", "0.0.0.0:8080", Value),
            ("GRPC_ADDR", "0.0.0.0:50051", Value),
            ("OPS_ADDR", "0.0.0.0:9090 (HTTP only)", Value),
            ("SHUTDOWN_GRACE_SECS", "20", Value),
        ],
    ),
    (
        "Transport",
        &[
            ("TLS", "enabled", Value),
            ("TLS_CERT_FILE", NOT_SET, File),
            ("TLS_KEY_FILE", NOT_SET, File),
            ("OUTBOUND_TLS", "required", Value),
            ("CA_BUNDLE_FILE", NOT_SET, File),
        ],
    ),
    (
        "Authentication",
        &[
            ("AUTH_MODE", "static", Value),
            ("REQUIRE_UID", "true", Value),
            ("TOKEN_TTL_SECS", "3600", Value),
            ("TOKEN_REVOCATION_CHECK", "false", Value),
            ("STATIC_TOKENS", NOT_SET, Secret),
            ("STATIC_TOKEN_FILE", NOT_SET, File),
            ("TOKEN_SECRET", NOT_SET, Secret),
            ("TOKEN_SECRET_FILE", NOT_SET, File),
        ],
    ),
    (
        "Console",
        &[
            ("CONSOLE_SESSIONS", "legacy", Value),
            ("CONSOLE_SESSION_IDLE_SECS", "1800", Value),
            ("CONSOLE_SESSION_MAX_SECS", "28800", Value),
            ("CONSOLE_COOKIE_SECURE", "true", Value),
            ("CONSOLE_PUBLIC_URL", NOT_SET, Url),
            ("CONSOLE_AUTH", "token", Value),
            ("CONSOLE_OIDC_ISSUER", NOT_SET, Url),
            ("CONSOLE_OIDC_AUDIENCE", NOT_SET, Value),
            ("CONSOLE_OIDC_JWKS_URL", NOT_SET, Url),
            ("CONSOLE_PROXY_TOKEN_HEADER", "authorization", Value),
            ("CONSOLE_IDENTITY_MAP_FILE", NOT_SET, File),
            (
                "CONSOLE_TOKEN_SIGN_IN",
                "enabled in token mode; disabled in proxy mode",
                Value,
            ),
            ("CONSOLE_MATRIX_SHARED", "enabled", Value),
        ],
    ),
    (
        "Matrix connection",
        &[
            ("MATRIX_BASE_URL", NOT_SET, Url),
            ("MATRIX_CONTROL_URL", "uses the base URL", Url),
            ("MATRIX_TOKEN", NOT_SET, Secret),
            ("MATRIX_CONSOLE_TOKEN_REF", NOT_SET, Secret),
        ],
    ),
    (
        "Limits",
        &[
            ("MAX_CONCURRENCY", "512", Value),
            ("CONTROL_RESERVE", "0", Value),
            ("HEAVY_CONCURRENCY", "0", Value),
            ("INTERACTION_BODY_MAX", "32768", Value),
            ("IDEMPOTENCY_TTL_SECS", "86400", Value),
            ("REGISTRY_TTL_SECS", "15", Value),
            ("SESSION_IDLE_TTL_SECS", "0", Value),
            ("EVIDENCE_PURGE_INTERVAL_SECS", "0", Value),
        ],
    ),
    (
        "Token budgets",
        &[
            ("MAX_TOKENS_TURN_COMPLETION", "2048", Value),
            ("MAX_TOKENS_QUERY_EXPANSION", "256", Value),
            ("MAX_TOKENS_COMPLETE_DEFAULT", "1024", Value),
            ("MAX_TOKENS_HEALTHAI_PROBE", "512", Value),
            ("MAX_TOKENS_HIERARCHY_CLASSIFIER", "32", Value),
            ("MAX_TOKENS_HIERARCHY_INTENT", "480", Value),
            ("MAX_TOKENS_RUNBOOK_ADVISORY", "2048", Value),
            ("MAX_TOKENS_AUTHORING_ASSIST", "8192", Value),
        ],
    ),
    (
        "Fleet",
        &[
            ("INSTANCE_ID", "host name or generated ID", Value),
            ("REPLICA_COUNT", "1", Value),
            ("DEPLOYMENT_PLANE", "rest", Value),
            ("DEPLOYMENT_REVISION", "local", Value),
            ("DEPLOYMENT_ENVIRONMENT_ID", "local", Value),
        ],
    ),
    (
        "Source store",
        &[
            ("SOURCE_STORE", "mem on memory; az on PostgreSQL", Value),
            ("AZURE_STORAGE_ACCOUNT", NOT_SET, Value),
            ("AZURE_BLOB_CONTAINER", "sources", Value),
            ("BLOB_AUTH", "managed_identity", Value),
            ("BLOB_SAS_REF", NOT_SET, Reference),
            ("AZURE_CLIENT_ID", NOT_SET, Value),
            ("AZURE_BLOB_ENDPOINT", NOT_SET, Url),
            ("S3_BUCKET", NOT_SET, Value),
            (
                "S3_REGION",
                "AWS environment or us-east-1 with a custom endpoint",
                Value,
            ),
            ("S3_ENDPOINT", NOT_SET, Url),
            ("S3_FORCE_PATH_STYLE", "true with a custom endpoint", Value),
            ("S3_ACCESS_KEY_ID", NOT_SET, Secret),
            ("S3_SECRET_KEY_REF", NOT_SET, Reference),
            ("GCS_BUCKET", NOT_SET, Value),
            ("GCS_CREDENTIALS_REF", NOT_SET, Reference),
            ("FILE_ROOT", NOT_SET, Directory),
        ],
    ),
    (
        "Document intelligence",
        &[
            ("DOCINTEL", "none", Value),
            ("DOCINTEL_ENDPOINT", NOT_SET, Url),
            ("DOCINTEL_AUTH", "managed_identity", Value),
            ("DOCINTEL_KEY_REF", NOT_SET, Reference),
            ("DOCINTEL_MODEL", "prebuilt-read", Value),
            ("DOCINTEL_MAX_BYTES", "104857600", Value),
            ("DOCINTEL_TIMEOUT_SECS", "180", Value),
        ],
    ),
    (
        "PDF extraction",
        &[
            ("PDF_EXTRACTION", "inline", Value),
            ("PDF_EXTRACTION_MEMORY_MIB", "512", Value),
            ("PDF_EXTRACTION_CPU_SECS", "30", Value),
            ("PDF_EXTRACTION_TIMEOUT_SECS", "60", Value),
            ("PDF_EXTRACTION_MAX_OUTPUT_MIB", "64", Value),
            ("PDF_EXTRACTION_CONCURRENCY", "2", Value),
            ("PDF_EXTRACTION_QUEUE_SECS", "120", Value),
            ("PDF_EXTRACTION_ESCALATE_OVER_BUDGET", "false", Value),
            ("PDF_EXTRACTION_DEFERRED", "skip", Value),
        ],
    ),
    (
        "Indexing and datastore",
        &[
            ("INDEX_RECIPE", "legacy", Value),
            ("RETRIEVAL_MODE", "postgres", Value),
            ("DATASTORE_DIRECT_SPOOL", "off", Value),
            ("DATASTORE_DIRECT_SPOOL_SOURCES", "2", Value),
            ("DATASTORE_DIRECT_PREPARATION_BYTES", "268435456", Value),
            ("DATASTORE_DIRECT_SPOOL_BYTES", "8589934592", Value),
            ("DATASTORE_DIRECT_SEAL_BYTES", NOT_SET, Value),
            ("DATASTORE_BUILDER", "disabled", Value),
            ("DATASTORE_BUILDER_POLL_MS", "5000", Value),
            ("DATASTORE_JOB_SCHEDULING", "fifo", Value),
            (
                "DATASTORE_JOB_EVENTS_PER_TENANT",
                "database retention policy",
                Value,
            ),
            ("DATASTORE_JOB_LEASE_SECS", "600", Value),
            ("DATASTORE_ARTIFACT_STORE", "file", Value),
            ("DATASTORE_ARTIFACT_ROOT", NOT_SET, Directory),
            ("DATASTORE_ARTIFACT_CONTAINER", "indexes", Value),
            ("DATASTORE_ARTIFACT_PREFIX", "v1", Value),
            ("DATASTORE_LOCAL_ROOT", NOT_SET, Directory),
            ("DATASTORE_STAGING_ROOT", NOT_SET, Directory),
            ("DATASTORE_QUERY_TIMEOUT_MS", "5000", Value),
            ("DATASTORE_PIN_HORIZON", NOT_SET, Value),
            ("DATASTORE_ALLOW_SHORT_PIN_HORIZON", "false", Value),
            ("DATASTORE_RETIRED_RETENTION", NOT_SET, Value),
            ("DATASTORE_RECONCILE_INTERVAL_SECS", "60", Value),
            ("DATASTORE_L1_HIGH_WATERMARK", "8589934592", Value),
            ("DATASTORE_L1_LOW_WATERMARK", "6442450944", Value),
            ("DATASTORE_SHADOW_SAMPLE_RATE", "0", Value),
            ("DATASTORE_SHADOW_MAX_CONCURRENT", "2", Value),
            ("DATASTORE_L0_OPEN_SHARDS", "8", Value),
            ("DATASTORE_ROLLOUT_REFRESH_MS", "15000", Value),
            ("DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS", "120000", Value),
            ("DATASTORE_VECTOR_APPROX_THRESHOLD", NOT_SET, Value),
            ("ARTIFACT_DAMAGE_MODE", NOT_SET, Value),
            ("ARTIFACT_DAMAGE_REPLICAS", NOT_SET, Value),
            ("ARTIFACT_DAMAGE_SINGLE_INTERVAL_SECS", NOT_SET, Value),
            ("ARTIFACT_VERIFIER_KEY_FILE", NOT_SET, File),
        ],
    ),
    (
        "Inference and providers",
        &[
            ("INFERENCE", "disabled", Value),
            ("INFERENCE_CONCURRENCY", "8", Value),
            ("MANAGED_PROVIDER_DIAGNOSTICS", "false", Value),
            ("SECRET_ANTHROPIC", NOT_SET, Secret),
            ("SECRET_OPENAI", NOT_SET, Secret),
            ("SECRET_OPENROUTER", NOT_SET, Secret),
        ],
    ),
    (
        "MCP",
        &[
            ("MCP", "disabled", Value),
            ("MCP_ALLOWED_ORIGINS", NOT_SET, Value),
            ("MCP_MAX_CONCURRENCY", "0", Value),
            ("MCP_PAID_TOOLS", "disabled", Value),
            ("MCP_EXECUTION", "enabled", Value),
            ("MCP_RESULT_MAX_BYTES", "262144", Value),
            ("MCP_INPUT_MAX_BYTES", "1048576", Value),
            ("MCP_AUDIT_DEADLINE_MS", "2000", Value),
            ("MCP_CALL_DEADLINE_SECS", "300", Value),
            ("MCP_KEY_MAX_VALIDITY_SECS", "86400", Value),
            ("MCP_GENERATION_POLICY", NOT_SET, File),
        ],
    ),
    (
        "Platform and logging",
        &[
            ("AUTHORITY_PROFILE", "legacy", Value),
            ("PLATFORM_CONFIG_FILE", NOT_SET, File),
            ("LOG", "info", Value),
            ("LOG_FORMAT", "pretty", Value),
        ],
    ),
];

const EXCLUDED: &[(&str, &str)] = &[
    (
        "MATRIX_ADMIN_URL",
        "Legacy Matrix console link; removed with the standalone console.",
    ),
    (
        "CONSOLE_BOOTSTRAP",
        "Bootstrap sign-in is delivered by S-07.",
    ),
];

impl StartupSettings {
    pub(crate) fn capture(
        cfg: &Config,
        console: &ConsoleSessionSettings,
        proxy: Option<&ProxySignIn>,
        inference: &InferenceSettings,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let get = |key: &str| lookup(&format!("MUNARIUM_{key}"));
        let mut effective: BTreeMap<&str, String> = BTreeMap::new();
        macro_rules! config_values {
            ($($name:literal => $value:expr),+ $(,)?) => {
                $(effective.insert($name, $value.to_string());)+
            };
        }
        config_values! {
            "STORE" => match cfg.store { StoreKind::Memory => "memory", StoreKind::Postgres => "postgres" },
            "DB_MAX_CONNS" => cfg.db_max_conns,
            "HTTP_ADDR" => &cfg.http_addr,
            "GRPC_ADDR" => cfg.grpc_addr.as_deref().unwrap_or("disabled"),
            "OPS_ADDR" => format!("{} (HTTP only)", cfg.ops_addr),
            "SHUTDOWN_GRACE_SECS" => cfg.shutdown_grace_secs,
            "AUTH_MODE" => match cfg.auth { AuthMode::Static(_) => "static", AuthMode::Disabled => "disabled" },
            "REQUIRE_UID" => cfg.require_uid,
            "TOKEN_TTL_SECS" => cfg.token_ttl_secs,
            "TOKEN_REVOCATION_CHECK" => cfg.token_revocation_check,
            "CONSOLE_SESSIONS" => if console.sessions() { "enabled" } else { "legacy" },
            "CONSOLE_SESSION_IDLE_SECS" => console.idle_secs,
            "CONSOLE_SESSION_MAX_SECS" => console.max_secs,
            "CONSOLE_AUTH" => if proxy.is_some() { "proxy" } else { "token" },
            "CONSOLE_TOKEN_SIGN_IN" => if proxy.is_none_or(|proxy| proxy.token_sign_in) { "enabled" } else { "disabled" },
            "OUTBOUND_TLS" => cfg.outbound.tls().as_str(),
            "MAX_CONCURRENCY" => cfg.max_concurrency,
            "INTERACTION_BODY_MAX" => cfg.interaction_body_max,
            "IDEMPOTENCY_TTL_SECS" => cfg.idempotency_ttl_secs,
            "REGISTRY_TTL_SECS" => cfg.registry_ttl_secs,
            "SESSION_IDLE_TTL_SECS" => cfg.session_idle_ttl_secs,
            "EVIDENCE_PURGE_INTERVAL_SECS" => cfg.evidence_purge_interval_secs,
            "INSTANCE_ID" => &cfg.instance_id,
            "REPLICA_COUNT" => cfg.replica_count,
            "SOURCE_STORE" => match cfg.source_store {
                SourceStoreConfig::Azure { .. } => "az", SourceStoreConfig::Pg => "pg",
                SourceStoreConfig::Mem => "mem", SourceStoreConfig::S3 { .. } => "s3",
                SourceStoreConfig::Gcs { .. } => "gcs", SourceStoreConfig::File { .. } => "file",
            },
            "DOCINTEL" => match cfg.doc_intel { DocIntelConfig::None => "none", DocIntelConfig::Azure { .. } => "azure" },
            "INFERENCE" => if inference.enabled { "enabled" } else { "disabled" },
            "INFERENCE_CONCURRENCY" => inference.concurrency,
            "MANAGED_PROVIDER_DIAGNOSTICS" => cfg.managed_provider_diagnostics,
            "MAX_TOKENS_TURN_COMPLETION" => cfg.max_tokens.turn_completion,
            "MAX_TOKENS_QUERY_EXPANSION" => cfg.max_tokens.query_expansion,
            "MAX_TOKENS_COMPLETE_DEFAULT" => cfg.max_tokens.complete_default,
            "MAX_TOKENS_HEALTHAI_PROBE" => cfg.max_tokens.healthai_probe,
            "MAX_TOKENS_HIERARCHY_CLASSIFIER" => cfg.max_tokens.hierarchy_classifier,
            "MAX_TOKENS_HIERARCHY_INTENT" => cfg.max_tokens.hierarchy_intent,
            "MAX_TOKENS_RUNBOOK_ADVISORY" => cfg.max_tokens.runbook_advisory,
            "MAX_TOKENS_AUTHORING_ASSIST" => cfg.max_tokens.authoring_assist,
        }
        if let SourceStoreConfig::S3 {
            region,
            force_path_style,
            ..
        } = &cfg.source_store
        {
            config_values! {
                "S3_REGION" => region,
                "S3_FORCE_PATH_STYLE" => force_path_style,
            }
        }
        if let Some(proxy) = proxy {
            config_values! {
                "CONSOLE_OIDC_ISSUER" => &proxy.verifier.issuer,
                "CONSOLE_OIDC_AUDIENCE" => &proxy.verifier.audience,
                "CONSOLE_PROXY_TOKEN_HEADER" => proxy.header.as_str(),
            }
        }
        if let Some(address) = &cfg.matrix_base_url {
            effective.insert("MATRIX_BASE_URL", address.clone());
        }
        let mut files = BTreeMap::new();
        let transport = Transport::from_lookup(&lookup).ok();
        let public_url = transport.as_ref().and_then(|t| t.public_url.as_ref());
        if let Some(url) = public_url {
            effective.insert("CONSOLE_PUBLIC_URL", url.origin.clone());
        }
        let secure_path = crate::listener_tls::browser_path_secure(&lookup).unwrap_or(false);
        effective.insert(
            "CONSOLE_COOKIE_SECURE",
            if secure_path {
                "always on".into()
            } else {
                console.secure_cookie.to_string()
            },
        );
        let platform = cfg.platform.as_ref();
        if let Some(profile) = platform {
            files.insert("TLS_CERT_FILE", profile.certificate_file.as_path());
            files.insert("TLS_KEY_FILE", profile.private_key_file.as_path());
        } else if let Some(Transport {
            listener:
                ListenerTls::Enabled {
                    cert_file,
                    key_file,
                },
            ..
        }) = &transport
        {
            files.insert("TLS_CERT_FILE", cert_file.as_path());
            files.insert("TLS_KEY_FILE", key_file.as_path());
        }
        if let Some(bundle) = cfg.outbound.bundle_path() {
            files.insert("CA_BUNDLE_FILE", bundle);
        }

        let mut groups = BTreeMap::new();
        for (group, entries) in INVENTORY {
            let mut rows = Vec::new();
            for &(name, default, class) in *entries {
                let input = get(name);
                let raw = input.as_deref().map(str::trim).filter(|v| !v.is_empty());
                let from_profile =
                    platform.is_some() && matches!(name, "TLS" | "TLS_CERT_FILE" | "TLS_KEY_FILE");
                let source = if from_profile {
                    "set by the platform profile"
                } else if name == "CONSOLE_COOKIE_SECURE" && secure_path {
                    "transport policy"
                } else if raw.is_some() {
                    "environment"
                } else {
                    "default"
                };
                let plaintext = match name {
                    "TLS" if platform.is_none() && raw == Some("disabled") => {
                        Some(if public_url.is_some_and(|url| url.https) {
                            "plain HTTP, TLS terminated upstream"
                        } else {
                            "plain HTTP, by explicit setting"
                        })
                    }
                    "OUTBOUND_TLS" if cfg.outbound.allows_plaintext() => {
                        Some("plain HTTP, by explicit setting")
                    }
                    _ => None,
                };
                let actual = effective.get(name).map(String::as_str).or(raw);
                let mut value = match class {
                    Value => super::esc(actual.unwrap_or(default)),
                    Url => actual.map_or_else(
                        || super::esc(default),
                        |url| {
                            super::esc(&public_address(
                                url,
                                matches!(name, "CONSOLE_OIDC_ISSUER" | "CONSOLE_OIDC_JWKS_URL"),
                            ))
                        },
                    ),
                    File | Directory => file_value(
                        files.get(name).copied().or_else(|| raw.map(Path::new)),
                        matches!(class, Directory),
                    ),
                    Secret => presence(match name {
                        "DATABASE_URL" => cfg.database_url.is_some(),
                        "TOKEN_SECRET" => cfg.token_secret.is_some(),
                        _ => raw.is_some(),
                    })
                    .into(),
                    Reference => reference(raw, &lookup),
                };
                if let Some(message) = plaintext {
                    value.push_str(&opt_out(message));
                    if name == "TLS" {
                        if let Some(url) = public_url.filter(|url| url.https) {
                            value.push_str(&format!(" <code>{}</code>", super::esc(&url.origin)));
                        }
                    }
                }
                rows.push(row(&format!("MUNARIUM_{name}"), value, default, source));
            }
            if let ("Transport", Some(profile)) = (*group, platform) {
                rows.push(row(
                    "Platform client CA file",
                    file_value(Some(&profile.client_ca_file), false),
                    NOT_SET,
                    "set by the platform profile",
                ));
            }
            groups.insert(*group, rows);
        }
        Self { groups }
    }

    pub(super) fn html(&self, cfg: &Config, tenant: &str) -> String {
        let mut html = String::new();
        for (group, _) in INVENTORY {
            let rows = &self.groups[group];
            html.push_str(&format!(
                "<h2>{}</h2>{}",
                super::esc(group),
                super::table(rows)
            ));
            if *group == "Authentication" {
                if let AuthMode::Static(tokens) = &cfg.auth {
                    let count = |role| {
                        tokens
                            .iter()
                            .filter(|(_, id, r)| id == tenant && r == role)
                            .count()
                    };
                    html.push_str(&format!(
                        "<p>Static tokens for this tenant by role: {} mgmt, {} rw, {} ro.</p>",
                        count("mgmt"),
                        count("rw"),
                        count("ro")
                    ));
                }
            }
        }
        html.push_str("<h2>Settings outside this page</h2><dl>");
        for (name, why) in EXCLUDED {
            html.push_str(&format!(
                "<dt><code>MUNARIUM_{name}</code></dt><dd>{why}</dd>"
            ));
        }
        html.push_str("</dl>");
        html
    }
}

pub(super) fn presence(present: bool) -> &'static str {
    if present {
        "present"
    } else {
        "absent"
    }
}

fn file_value(path: Option<&Path>, directory: bool) -> String {
    let Some(path) = path else {
        return "absent".into();
    };
    // A directory can open as a File on Unix. Check the kind as well as
    // readability, and never read any bytes to build this view.
    let present = if directory {
        std::fs::read_dir(path).is_ok()
    } else {
        path.is_file() && std::fs::File::open(path).is_ok()
    };
    format!(
        "<code>{}</code> · {}",
        super::esc(&path.to_string_lossy()),
        presence(present)
    )
}

pub(super) fn public_address(value: &str, show_path: bool) -> String {
    reqwest::Url::parse(value)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| {
            let origin = url.origin().ascii_serialization();
            if show_path && url.path() != "/" {
                format!("{origin}{}", url.path())
            } else {
                origin
            }
        })
        .unwrap_or_else(|| "address unavailable".into())
}

fn reference(raw: Option<&str>, lookup: &impl Fn(&str) -> Option<String>) -> String {
    let Some(value) = raw else {
        return "absent".into();
    };
    let name = value;
    if !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        if lookup(name).is_some_and(|v| !v.trim().is_empty()) {
            return format!("<code>{}</code> · present", super::esc(name));
        }
        return "absent · reference did not resolve".into();
    }
    if let Some(path) = value.strip_prefix("file:") {
        return file_value(Some(Path::new(path)), false);
    }
    "present · reference unavailable".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, fs};

    fn config() -> Config {
        crate::providers_api::usage_tests::test_config(None, AuthMode::Disabled, false)
    }

    fn capture(config: &Config, lookup: impl Fn(&str) -> Option<String>) -> StartupSettings {
        StartupSettings::capture(
            config,
            &ConsoleSessionSettings::default(),
            None,
            &InferenceSettings::default(),
            lookup,
        )
    }

    #[test]
    fn startup_inventory_covers_config_reader_names() {
        let mut listed = BTreeSet::new();
        for (_, entries) in INVENTORY {
            for (name, _, _) in *entries {
                assert!(listed.insert(*name), "duplicate setting {name}");
            }
        }
        for (name, reason) in EXCLUDED {
            assert!(!reason.is_empty());
            assert!(
                listed.insert(*name),
                "displayed setting {name} also excluded"
            );
        }
        let readers = [
            include_str!("../../config.rs"),
            include_str!("../../console_sessions.rs"),
            include_str!("../../listener_tls.rs"),
            include_str!("../../matrix_mgmt.rs"),
            include_str!("../../max_tokens_api.rs"),
            include_str!("../../mcp.rs"),
            include_str!("../../platform_api.rs"),
            include_str!("../../admission.rs"),
            include_str!("../../datastore_jobs.rs"),
            include_str!("../../datastore_builds.rs"),
            include_str!("../../datastore_serving.rs"),
            include_str!("../../shadow_plane.rs"),
            include_str!("../../evidence_hierarchy.rs"),
            include_str!("../../inference.rs"),
            include_str!("../../replica_fleet.rs"),
            include_str!("../../../../munarium-providers/src/outbound.rs"),
        ];
        let missing: BTreeSet<_> = readers
            .iter()
            .flat_map(|reader| reader.split("\n#[cfg(test)]").next().unwrap().lines())
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split('"').skip(1).step_by(2))
            .filter_map(|literal| literal.strip_prefix("MUNARIUM_"))
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            })
            .filter(|name| !listed.contains(name))
            .collect();
        assert!(
            missing.is_empty(),
            "unaccounted configuration names: {missing:?}"
        );
    }

    #[test]
    fn secret_inputs_and_startup_files_are_rendered_without_contents() {
        const MARKER: &str = "s16marker-credential-DO-NOT-RENDER";
        let directory = tempfile::tempdir().unwrap();
        let mut input = BTreeMap::new();
        for (_, entries) in INVENTORY {
            for &(name, _, display) in *entries {
                match display {
                    Secret | Reference => {
                        input.insert(format!("MUNARIUM_{name}"), MARKER.to_owned());
                    }
                    File => {
                        let path = directory.path().join(format!("{name}.pem"));
                        fs::write(&path, MARKER).unwrap();
                        input.insert(
                            format!("MUNARIUM_{name}"),
                            path.to_string_lossy().into_owned(),
                        );
                    }
                    _ => {}
                }
            }
        }
        let mut config = config();
        config.database_url = Some(format!("postgres://user:{MARKER}@database.invalid/db"));
        config.token_secret = Some(MARKER.as_bytes().into());
        config.auth = AuthMode::Static(vec![
            (MARKER.into(), "tenant-a".into(), "mgmt".into()),
            (MARKER.into(), "tenant-b".into(), "rw".into()),
        ]);
        let snapshot = capture(&config, |name| input.get(name).cloned());
        drop(directory);
        let html = snapshot.html(&config, "tenant-a");
        for &name in &[
            "TLS_CERT_FILE",
            "TLS_KEY_FILE",
            "CA_BUNDLE_FILE",
            "STATIC_TOKEN_FILE",
            "TOKEN_SECRET_FILE",
        ] {
            assert!(html.contains(&format!("{name}.pem</code> · present")));
        }
        assert!(!html.contains("s16marker"));
        assert!(!html.contains("tenant-b"));
        assert!(html.contains("1 mgmt, 0 rw, 0 ro"));
    }

    #[test]
    fn absent_files_and_both_plaintext_opt_outs_are_marked() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing-ca.pem");
        let mut config = config();
        config.outbound = munarium_providers::outbound::OutboundPolicy::plaintext_allowed();
        let html = capture(&config, |name| match name {
            "MUNARIUM_TLS" => Some("disabled".into()),
            "MUNARIUM_CONSOLE_PUBLIC_URL" => Some("https://operator.invalid".into()),
            "MUNARIUM_CA_BUNDLE_FILE" => Some(path.to_string_lossy().into_owned()),
            _ => None,
        })
        .html(&config, "tenant-a");
        assert!(html.contains("plain HTTP, TLS terminated upstream"));
        assert!(html.contains("https://operator.invalid"));
        assert!(html.contains("plain HTTP, by explicit setting"));
        assert!(html.contains("missing-ca.pem</code> · absent"));
        assert!(html.contains("always on"));
    }

    #[test]
    fn changing_secret_length_has_no_effect_on_the_snapshot() {
        let config = config();
        let render = |secret: &str| {
            capture(&config, |name| {
                matches!(
                    name,
                    "MUNARIUM_SECRET_ANTHROPIC"
                        | "MUNARIUM_SECRET_OPENAI"
                        | "MUNARIUM_SECRET_OPENROUTER"
                        | "MUNARIUM_STATIC_TOKENS"
                        | "MUNARIUM_S3_ACCESS_KEY_ID"
                        | "MUNARIUM_MATRIX_TOKEN"
                        | "MUNARIUM_MATRIX_CONSOLE_TOKEN_REF"
                )
                .then(|| secret.to_owned())
            })
            .html(&config, "tenant-a")
        };
        assert_eq!(
            render("short-test-secret"),
            render("longer-different-test-secret")
        );
    }
}
