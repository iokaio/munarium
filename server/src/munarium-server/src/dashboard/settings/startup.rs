// SPDX-License-Identifier: Apache-2.0
//! Restart-bound values and file readability captured as the Server starts.

use super::{opt_out, row, Rows, NOT_SET};
use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StaticRole, StoreKind};
use crate::console_sessions::{ConsoleSessionSettings, ProxySignIn};
use crate::inference::InferenceSettings;
use crate::listener_tls::{ListenerTls, Transport};
use crate::settings::{console_groups, Display, CONSOLE_EXCLUSIONS};
use std::collections::BTreeMap;
use std::path::Path;
use Display::{Directory, File, Reference, Secret, Url, Value};

pub(crate) struct StartupSettings {
    groups: BTreeMap<&'static str, Rows>,
}

impl StartupSettings {
    pub(crate) fn capture(
        cfg: &Config,
        console: &ConsoleSessionSettings,
        proxy: Option<&ProxySignIn>,
        inference: &InferenceSettings,
        index_build_metrics: bool,
        pdf_extraction: crate::config::PdfExtractionConfig,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut effective: BTreeMap<&str, String> = BTreeMap::new();
        macro_rules! config_values {
            ($($name:literal => $value:expr),+ $(,)?) => {
                $(effective.insert($name, $value.to_string());)+
            };
        }
        config_values! {
            "STORE" => match cfg.store { StoreKind::Memory => "memory", StoreKind::Postgres => "postgres" },
            "DB_MAX_CONNS" => cfg.db_max_conns,
            "PG_INDEX_BUILD_METRICS" => index_build_metrics,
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
            "CONSOLE_AUTH" => match proxy {Some(p) if p.direct.is_some()=>"oidc",Some(_)=>"proxy",None=>"token"},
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
        if let crate::config::PdfExtractionConfig::Isolated(limits, _) = pdf_extraction {
            config_values! {
                "PDF_EXTRACTION_MEMORY_MIB"=>limits.memory_bytes/1_048_576,
                "PDF_EXTRACTION_CPU_SECS"=>limits.cpu_seconds,
                "PDF_EXTRACTION_TIMEOUT_SECS"=>limits.wall_clock.as_secs(),
                "PDF_EXTRACTION_MAX_OUTPUT_MIB"=>limits.max_output_bytes/1_048_576,
                "PDF_EXTRACTION_CONCURRENCY"=>limits.max_concurrent,
            }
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
            if proxy.direct.is_some() {
                effective.insert("CONSOLE_PROXY_TOKEN_HEADER", "unused".to_string());
            }
            if let Some(url) = &proxy.sign_out_url {
                effective.insert("CONSOLE_PROXY_SIGN_OUT_URL", url.as_str().to_owned());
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
        for (group, entries) in console_groups() {
            let mut rows = Vec::new();
            for spec in entries {
                let name = spec.key;
                let default = spec.console_default;
                let class = spec.display;
                let input = lookup(spec.name);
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
                rows.push(row(
                    spec.name,
                    value,
                    default,
                    source,
                    spec.restart_required,
                ));
            }
            if let ("Transport", Some(profile)) = (group, platform) {
                rows.push(row(
                    "Platform client CA file",
                    file_value(Some(&profile.client_ca_file), false),
                    NOT_SET,
                    "set by the platform profile",
                    true,
                ));
            }
            groups.insert(group, rows);
        }
        Self { groups }
    }

    pub(super) fn html(&self, cfg: &Config, tenant: &str, proxy: Option<&ProxySignIn>) -> String {
        let mut html = String::new();
        let jwks = proxy.and_then(|proxy| proxy.verifier.jwks_url());
        for (group, entries) in console_groups() {
            let mut rows = std::borrow::Cow::Borrowed(self.groups[group].as_slice());
            if let Some((url, source)) = &jwks {
                if let Some(index) = entries
                    .iter()
                    .position(|spec| spec.key == "CONSOLE_OIDC_JWKS_URL")
                {
                    let spec = entries[index];
                    rows.to_mut()[index] = row(
                        spec.name,
                        super::esc(&public_address(url.as_str(), true)),
                        spec.console_default,
                        source,
                        spec.restart_required,
                    );
                }
            }
            html.push_str(&format!(
                "<h2>{}</h2>{}",
                super::esc(group),
                super::table(&rows)
            ));
            if group == "Authentication" {
                if let AuthMode::Static(tokens) = &cfg.auth {
                    let count = |role: StaticRole| {
                        tokens
                            .iter()
                            .filter(|(_, id, r)| id == tenant && *r == role)
                            .count()
                    };
                    html.push_str(&format!(
                        "<p>Static tokens for this tenant by role: {} mgmt, {} rw, {} ro.</p>",
                        count(StaticRole::Mgmt),
                        count(StaticRole::Rw),
                        count(StaticRole::Ro)
                    ));
                }
            }
        }
        html.push_str("<h2>Settings outside this page</h2><dl>");
        for (spec, why) in CONSOLE_EXCLUSIONS {
            html.push_str(&format!(
                "<dt><code>{}</code></dt><dd>{}</dd>",
                super::esc(spec.name),
                super::esc(why),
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
mod inventory_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn config() -> Config {
        crate::providers_api::usage_tests::test_config(None, AuthMode::Disabled, false)
    }

    fn capture(config: &Config, lookup: impl Fn(&str) -> Option<String>) -> StartupSettings {
        StartupSettings::capture(
            config,
            &ConsoleSessionSettings::default(),
            None,
            &InferenceSettings::default(),
            false,
            crate::config::PdfExtractionConfig::Inline,
            lookup,
        )
    }

    #[test]
    fn reports_the_active_index_build_metrics_switch() {
        let cfg = config();
        let snapshot = StartupSettings::capture(
            &cfg,
            &ConsoleSessionSettings::default(),
            None,
            &InferenceSettings::default(),
            true,
            crate::config::PdfExtractionConfig::Inline,
            |name| (name == "MUNARIUM_PG_INDEX_BUILD_METRICS").then(|| "true".to_owned()),
        );
        assert!(snapshot.html(&cfg, "tenant-a", None).contains(
            r#"MUNARIUM_PG_INDEX_BUILD_METRICS</code></td><td data-label="Effective value">true</td>"#
        ));
    }

    #[test]
    fn secret_inputs_and_startup_files_are_rendered_without_contents() {
        const MARKER: &str = "s16marker-credential-DO-NOT-RENDER";
        let directory = tempfile::tempdir().unwrap();
        let mut input = BTreeMap::new();
        for (_, entries) in console_groups() {
            for spec in entries {
                let name = spec.key;
                let display = spec.display;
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
        input.insert(
            "MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL".into(),
            format!("https://identity.invalid/{MARKER}?hint={MARKER}"),
        );
        let mut config = config();
        config.database_url = Some(format!("postgres://user:{MARKER}@database.invalid/db"));
        config.token_secret = Some(MARKER.as_bytes().into());
        config.auth = AuthMode::Static(vec![
            (MARKER.into(), "tenant-a".into(), StaticRole::Mgmt),
            (MARKER.into(), "tenant-b".into(), StaticRole::Rw),
        ]);
        let snapshot = capture(&config, |name| input.get(name).cloned());
        drop(directory);
        let html = snapshot.html(&config, "tenant-a", None);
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
        assert!(html.contains("https://identity.invalid"));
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
        .html(&config, "tenant-a", None);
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
            .html(&config, "tenant-a", None)
        };
        assert_eq!(
            render("short-test-secret"),
            render("longer-different-test-secret")
        );
    }
}
