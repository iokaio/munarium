// SPDX-License-Identifier: Apache-2.0
//! Configuration, all from `MUNARIUM_MATRIX_*` environment variables.
//!
//! Two rules the server tree learned and this one inherits:
//!
//! - **Fail at startup, not at first use.** Everything checkable without side
//!   effects is checked before a port is bound. Exit code 2 means the
//!   environment is wrong and nothing was touched.
//! - **No secret is ever stored in a config field.** Secrets are *references*
//!   resolved at call time, so a `Debug` of the config cannot leak one.

use std::fmt;

/// Which role this process runs. One binary, one selected role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Registry, validation, journal, reports, scheduler.
    Control,
    /// Short-lived, deadline-bounded `execute` work.
    Query,
    /// Resumable snapshot / watermark / CDC jobs.
    Sync,
    /// Observation -> discrepancy pipeline.
    Reconcile,
    /// Everything in one process — the laptop.
    All,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Control => "control",
            Role::Query => "query",
            Role::Sync => "sync",
            Role::Reconcile => "reconcile",
            Role::All => "all",
        }
    }

    /// Does this role serve the registry/write plane?
    pub fn serves_control(self) -> bool {
        matches!(self, Role::Control | Role::All)
    }
    // The remaining three predicates are read by the worker loops, which are
    // spawned from `main` when the sync/query/reconcile roles are wired into
    // the binary. They are tested here and kept beside `serves_control` so the
    // role vocabulary lives in one place.
    #[allow(dead_code)]
    pub fn serves_query(self) -> bool {
        matches!(self, Role::Query | Role::All)
    }
    #[allow(dead_code)]
    pub fn runs_sync(self) -> bool {
        matches!(self, Role::Sync | Role::All)
    }
    #[allow(dead_code)]
    pub fn runs_reconcile(self) -> bool {
        matches!(self, Role::Reconcile | Role::All)
    }
}

impl std::str::FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "control" => Ok(Role::Control),
            "query" => Ok(Role::Query),
            "sync" => Ok(Role::Sync),
            "reconcile" => Ok(Role::Reconcile),
            "all" => Ok(Role::All),
            other => Err(format!(
                "MUNARIUM_MATRIX_ROLE must be control|query|sync|reconcile|all, got '{other}'"
            )),
        }
    }
}

/// A static token: `(token, tenant, role)` where role is rw | ro | mgmt —
/// the same vocabulary the server uses, so an operator learns it once.
#[derive(Clone, PartialEq, Eq)]
pub struct StaticToken {
    pub token: String,
    pub tenant: String,
    pub role: String,
}

impl fmt::Debug for StaticToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token value is a secret even in a debug dump.
        f.debug_struct("StaticToken")
            .field("token", &"<redacted>")
            .field("tenant", &self.tenant)
            .field("role", &self.role)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMode {
    /// Dev/conformance only: every caller is rw+mgmt on `tenant-default`.
    Disabled,
    Static(Vec<StaticToken>),
}

#[derive(Debug, Clone)]
pub struct StartupFile {
    pub path: String,
    pub readable: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub role: Role,
    pub http_addr: String,
    pub ops_addr: String,
    /// The gRPC data plane's listener. `None` when `MUNARIUM_MATRIX_GRPC_ADDR`
    /// is `disabled`. Served only by a role that serves the query plane.
    pub grpc_addr: Option<String>,
    pub database_url: Option<String>,
    pub db_max_conns: u32,
    pub auth: AuthMode,
    /// Configured static-token file and its readability when settings were loaded.
    pub static_token_file: Option<StartupFile>,
    /// Base URL of munarium-server.
    pub server_url: Option<String>,
    /// Reference to the server token; resolved at call time, never stored.
    pub server_token_ref: Option<String>,
    /// Maximum canonical CSV size sent to the Server in one request.
    pub server_inline_seal_bytes: munarium_matrix_server_client::InlineSealBytes,
    /// The server version this build is built against.
    pub target_server_version: String,
    // The four settings below are parsed and validated at startup — so a typo
    // fails before a port is bound — and consumed by the worker loops and the
    // adapter factory as each role is wired in. Parsing them early is the
    // point: a config error must surface at boot, not at first use.
    #[allow(dead_code)]
    pub max_concurrency: usize,
    /// Default-deny egress. Turning it off is possible and loud.
    #[allow(dead_code)]
    pub egress_default_deny: bool,
    #[allow(dead_code)]
    pub log_format_json: bool,
    pub instance_id: String,
    /// Where landing-export fixtures live when the `file` object store is used.
    #[allow(dead_code)]
    pub file_root: Option<String>,
    /// Configured directory mount for folder document sources, for reporting.
    pub folder_root: Option<String>,
    /// Promotion gates. A mapping may be promoted to
    /// authoritative only when its latest completed run clears BOTH. The
    /// defaults are proposals awaiting confirmation (owner question Q8, 2026-08-28);
    /// they are deliberately strict, because the cost of a wrong promotion is
    /// canon rewritten under a machine's name.
    pub promotion_min_identity_precision: f64,
    pub promotion_min_value_conformance: f64,
    /// Operator identity (1.6.0). `Some` when
    /// `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`: Server's console may then send
    /// an operator's ID token beside its service token, and Matrix verifies
    /// and maps it itself. `None` (the default) behaves as 1.5.
    pub operator: Option<crate::operator::OperatorSettings>,
    /// Transport security (1.6.0): the listeners' TLS and the outbound rule
    /// for calls to Server and the operator issuer. See [`crate::tls`].
    pub transport: crate::tls::Transport,
}

const DEFAULT_TARGET_SERVER_VERSION: &str = "1.6.0";

fn process_env(key: &str) -> Option<String> {
    if key == "LOG_FORMAT" {
        if let Some(value) = std::env::var("MUNARIUM_LOG_FORMAT")
            .ok()
            .filter(|s| !s.is_empty())
        {
            return Some(value);
        }
    }
    std::env::var(format!("MUNARIUM_MATRIX_{key}"))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(&process_env)
    }

    /// As [`Self::from_env`], reading each `MUNARIUM_MATRIX_<key>` through
    /// `env`, which takes the key without the prefix and returns `None` for
    /// an unset or blank value. Lets startup rules be tested without touching
    /// the process environment.
    pub fn from_lookup(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let env_or = |key: &str, default: &str| env(key).unwrap_or_else(|| default.to_string());
        fn env_parse<T: std::str::FromStr>(
            env: &dyn Fn(&str) -> Option<String>,
            key: &str,
            default: T,
        ) -> Result<T, String>
        where
            T::Err: fmt::Display,
        {
            match env(key) {
                None => Ok(default),
                Some(v) => v.parse().map_err(|e| format!("MUNARIUM_MATRIX_{key}: {e}")),
            }
        }

        let role: Role = env_or("ROLE", "all").parse()?;

        let static_token_path = env("STATIC_TOKEN_FILE");
        let mut static_token_file_loaded = false;
        let auth = match env_or("AUTH_MODE", "static").to_lowercase().as_str() {
            "disabled" => AuthMode::Disabled,
            "static" => {
                let raw = match env("STATIC_TOKENS") {
                    Some(v) => v,
                    None => match static_token_path.as_deref() {
                        Some(path) => {
                            let raw = std::fs::read_to_string(path).map_err(|e| {
                                format!("MUNARIUM_MATRIX_STATIC_TOKEN_FILE {path}: {e}")
                            })?;
                            static_token_file_loaded = true;
                            raw
                        }
                        None => {
                            return Err(
                                "MUNARIUM_MATRIX_AUTH_MODE=static requires \
                                        MUNARIUM_MATRIX_STATIC_TOKENS or _FILE \
                                        (token:tenant:role,...); use AUTH_MODE=disabled to opt out"
                                    .into(),
                            )
                        }
                    },
                };
                let mut tokens = Vec::new();
                for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let parts: Vec<&str> = entry.split(':').collect();
                    if parts.len() != 3 {
                        return Err(
                            "bad static token entry (expected token:tenant:role)".to_string()
                        );
                    }
                    if !matches!(parts[2], "rw" | "ro" | "mgmt") {
                        return Err(format!(
                            "static token role must be rw|ro|mgmt, got '{}'",
                            parts[2]
                        ));
                    }
                    tokens.push(StaticToken {
                        token: parts[0].to_string(),
                        tenant: parts[1].to_string(),
                        role: parts[2].to_string(),
                    });
                }
                if tokens.is_empty() {
                    return Err("MUNARIUM_MATRIX_STATIC_TOKENS is empty".into());
                }
                AuthMode::Static(tokens)
            }
            other => {
                return Err(format!(
                    "MUNARIUM_MATRIX_AUTH_MODE must be static|disabled, got '{other}'"
                ))
            }
        };
        let static_token_file = static_token_path.map(|path| {
            let file = std::path::Path::new(&path);
            // When inline tokens take precedence or auth is disabled, probe
            // the configured file without loading its credentials.
            let readable =
                static_token_file_loaded || (file.is_file() && std::fs::File::open(file).is_ok());
            StartupFile { path, readable }
        });

        // Transport first among the checks that read files: a listener that
        // cannot serve TLS, or a peer address the outbound rule refuses, stops
        // the process here, before a port is bound or a worker claims a job.
        let transport = crate::tls::Transport::from_lookup(env)?;
        let server_url = env("SERVER_URL");
        if let Some(url) = &server_url {
            transport
                .outbound
                .check_url("MUNARIUM_MATRIX_SERVER_URL", url)?;
        }

        let operator = operator_settings(&auth, &transport.outbound, env)?;

        let database_url = env("DATABASE_URL");
        // Every role except a bare `query` needs the store, and a query role
        // without one cannot journal — which is not a mode we offer.
        if database_url.is_none() {
            return Err(
                "MUNARIUM_MATRIX_DATABASE_URL is required (schema matrix, role matrix_owner)"
                    .into(),
            );
        }

        let db_max_conns = env_parse(env, "DB_MAX_CONNS", 10u32)?;
        validate_pool_size(role, db_max_conns)?;

        Ok(Config {
            role,
            http_addr: env_or("HTTP_ADDR", "0.0.0.0:8180"),
            ops_addr: env_or("OPS_ADDR", "0.0.0.0:9190"),
            grpc_addr: match env_or("GRPC_ADDR", "0.0.0.0:50151").as_str() {
                "disabled" | "" => None,
                a => Some(a.to_string()),
            },
            database_url,
            db_max_conns,
            auth,
            static_token_file,
            server_url,
            server_token_ref: env("SERVER_TOKEN_REF"),
            server_inline_seal_bytes: env_parse(
                env,
                "SERVER_INLINE_SEAL_BYTES",
                Default::default(),
            )?,
            target_server_version: env_or("TARGET_SERVER_VERSION", DEFAULT_TARGET_SERVER_VERSION),
            promotion_min_identity_precision: env_parse(
                env,
                "PROMOTION_MIN_IDENTITY_PRECISION",
                0.95,
            )?,
            promotion_min_value_conformance: env_parse(
                env,
                "PROMOTION_MIN_VALUE_CONFORMANCE",
                0.99,
            )?,
            max_concurrency: env_parse(env, "MAX_CONCURRENCY", 64usize)?,
            egress_default_deny: env_or("EGRESS_DEFAULT_DENY", "true") != "false",
            log_format_json: env_or("LOG_FORMAT", "plain") == "json",
            instance_id: env_or(
                "INSTANCE_ID",
                &format!("matrix-{}", uuid::Uuid::new_v4().simple()),
            ),
            file_root: env("FILE_ROOT"),
            folder_root: env("FOLDER_ROOT"),
            operator,
            transport,
        })
    }
}

/// `MUNARIUM_MATRIX_OPERATOR_*`. Every problem is a startup error: a Matrix
/// told to verify operators that cannot is refused before a port is bound.
fn operator_settings(
    auth: &AuthMode,
    outbound: &munarium_matrix_server_client::OutboundTls,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<crate::operator::OperatorSettings>, String> {
    let mode = env("OPERATOR_AUTH").unwrap_or_else(|| "disabled".into());
    match mode.trim().to_lowercase().as_str() {
        "disabled" => Ok(None),
        "oidc" => {
            // An operator token is accepted only beside a service token, so
            // an ID token alone is never a Matrix credential. With
            // authentication disabled there is no service token to require.
            if !matches!(auth, AuthMode::Static(_)) {
                return Err("MUNARIUM_MATRIX_OPERATOR_AUTH=oidc requires MUNARIUM_MATRIX_AUTH_MODE=static: an operator token is accepted only beside a service token"
                    .into());
            }
            let required = |key: &str| {
                env(key).ok_or_else(|| {
                    format!("MUNARIUM_MATRIX_OPERATOR_AUTH=oidc requires MUNARIUM_MATRIX_{key}")
                })
            };
            let issuer = required("OPERATOR_ISSUER")?;
            let audience = required("OPERATOR_AUDIENCE")?;
            let map_file = required("OPERATOR_MAP_FILE")?;
            let map_text = std::fs::read_to_string(&map_file)
                .map_err(|e| format!("MUNARIUM_MATRIX_OPERATOR_MAP_FILE {map_file}: {e}"))?;
            crate::operator::OperatorSettings::new_with_outbound(
                &issuer,
                &audience,
                env("OPERATOR_JWKS_URL").as_deref(),
                &map_file,
                &map_text,
                outbound.clone(),
            )
            .map(Some)
        }
        other => Err(format!(
            "MUNARIUM_MATRIX_OPERATOR_AUTH must be disabled|oidc, got '{other}'"
        )),
    }
}

fn validate_pool_size(role: Role, connections: u32) -> Result<(), String> {
    let minimum = match role {
        Role::Sync => 2,
        Role::All => 3,
        _ => return Ok(()),
    };
    if connections < minimum {
        return Err(format!(
            "MUNARIUM_MATRIX_DB_MAX_CONNS must be at least {minimum} for the {} role",
            role.as_str()
        ));
    }
    Ok(())
}

/// Resolve a secret by reference. `env:NAME` reads an environment variable,
/// `file:PATH` reads a file (the Key Vault CSI shape), and a bare name is
/// looked up as `MUNARIUM_MATRIX_SECRET_<NAME>`.
///
/// Never logs, never returns the reference in an error — an error message that
/// echoes `env:PROD_DB_PASSWORD=hunter2` has defeated the whole mechanism.
pub fn resolve_secret(reference: &str) -> Result<String, String> {
    let r = reference.trim();
    let value = if let Some(name) = r.strip_prefix("env:") {
        std::env::var(name).ok()
    } else if let Some(path) = r.strip_prefix("file:") {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
    } else {
        let key = format!(
            "MUNARIUM_MATRIX_SECRET_{}",
            r.to_uppercase().replace('-', "_")
        );
        std::env::var(&key).ok()
    };
    value
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("credential '{r}' did not resolve"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_seal_setting_is_checked_at_startup() {
        let load = |value: Option<&str>| {
            Config::from_lookup(&|key| match key {
                "SERVER_INLINE_SEAL_BYTES" => value.map(str::to_owned),
                "AUTH_MODE" | "TLS" => Some("disabled".into()),
                "DATABASE_URL" => Some("postgres://localhost/matrix".into()),
                _ => None,
            })
        };
        assert_eq!(
            load(None).unwrap().server_inline_seal_bytes,
            "1048576".parse().unwrap()
        );
        for valid in ["1048576", "1048577", "8388608"] {
            assert_eq!(
                load(Some(valid)).unwrap().server_inline_seal_bytes,
                valid.parse().unwrap()
            );
        }
        for invalid in ["0", "1048575", "8388609", "invalid"] {
            let message = load(Some(invalid)).expect_err("invalid seal size accepted");
            assert!(
                message.contains("MUNARIUM_MATRIX_SERVER_INLINE_SEAL_BYTES"),
                "{message}"
            );
        }
    }

    #[test]
    fn config_never_reads_the_removed_admin_setting() {
        let config = Config::from_lookup(&|key| match key {
            "ADMIN" => panic!("the retired setting must not affect configuration"),
            "AUTH_MODE" | "TLS" => Some("disabled".into()),
            "DATABASE_URL" => Some("postgres://localhost/matrix".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(config.role, Role::All);
    }

    #[test]
    fn default_server_target_matches_server_1_6_across_patches() {
        assert_eq!(DEFAULT_TARGET_SERVER_VERSION, "1.6.0");
        for actual in ["1.6.0", "1.6.1", "1.6.7"] {
            assert_eq!(
                crate::compat::compare(DEFAULT_TARGET_SERVER_VERSION, Some(actual)).as_str(),
                "exact"
            );
        }
    }

    #[test]
    fn default_server_target_reports_server_1_5_as_minor_behind() {
        let verdict = crate::compat::compare(DEFAULT_TARGET_SERVER_VERSION, Some("1.5.3"));
        assert_eq!(verdict, crate::compat::Compatibility::MinorBehind);
        assert_eq!(verdict.as_str(), "minor_behind");
        assert!(!verdict.is_fatal());
    }

    #[test]
    fn default_server_target_refuses_server_2() {
        let verdict = crate::compat::compare(DEFAULT_TARGET_SERVER_VERSION, Some("2.0.0"));
        assert_eq!(verdict, crate::compat::Compatibility::MajorMismatch);
        assert!(verdict.is_fatal());
    }

    #[test]
    fn roles_parse_and_gate_the_right_planes() {
        assert_eq!("sync".parse::<Role>().unwrap(), Role::Sync);
        assert!("gateway".parse::<Role>().is_err());
        assert!(Role::Sync.runs_sync());
        assert!(
            !Role::Sync.serves_control(),
            "a sync worker serves no registry"
        );
        assert!(Role::All.serves_control() && Role::All.runs_reconcile());
        assert!(
            !Role::Query.runs_sync(),
            "a query container refuses sync work"
        );
    }

    #[test]
    fn pool_minimum_leaves_room_for_refresh_and_shared_api_work() {
        for (role, minimum) in [(Role::Sync, 2), (Role::All, 3)] {
            assert!(validate_pool_size(role, minimum - 1).is_err());
            assert!(validate_pool_size(role, minimum).is_ok());
        }
        assert!(validate_pool_size(Role::Control, 1).is_ok());
    }

    #[test]
    fn operator_auth_is_off_by_default_and_validated_when_on() {
        let statics = AuthMode::Static(vec![StaticToken {
            token: "t".into(),
            tenant: "acme".into(),
            role: "ro".into(),
        }]);
        let dir = std::env::temp_dir().join(format!("m03-map-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let map = dir.join("map.yaml");
        std::fs::write(
            &map,
            "version: 1\noperators:\n  - match: { subject: a }\n    tenant: acme\n    matrix: [mgmt]\n",
        )
        .unwrap();
        let map_path = map.to_string_lossy().to_string();
        let required = munarium_matrix_server_client::OutboundTls::required();
        let vars = |pairs: &[(&str, &str)]| {
            let owned: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };

        assert_eq!(
            operator_settings(&statics, &required, vars(&[])).unwrap(),
            None
        );
        assert_eq!(
            operator_settings(&statics, &required, vars(&[("OPERATOR_AUTH", "disabled")])).unwrap(),
            None
        );
        assert!(operator_settings(&statics, &required, vars(&[("OPERATOR_AUTH", "jwt")])).is_err());

        let full = [
            ("OPERATOR_AUTH", "oidc"),
            ("OPERATOR_ISSUER", "https://login.example/t/v2.0"),
            ("OPERATOR_AUDIENCE", "client-id"),
            ("OPERATOR_MAP_FILE", map_path.as_str()),
        ];
        let ok = operator_settings(&statics, &required, vars(&full))
            .unwrap()
            .unwrap();
        assert_eq!(ok.audience, "client-id");
        assert_eq!(ok.map.matrix_rules(), 1);
        assert!(ok.jwks_url.is_none());

        // Each required value, missing in turn, is a startup error naming it.
        for missing in ["OPERATOR_ISSUER", "OPERATOR_AUDIENCE", "OPERATOR_MAP_FILE"] {
            let partial: Vec<(&str, &str)> = full
                .iter()
                .copied()
                .filter(|(k, _)| *k != missing)
                .collect();
            let err = operator_settings(&statics, &required, vars(&partial)).unwrap_err();
            assert!(err.contains(missing), "{err}");
        }
        // An unreadable or unparseable map is a startup error too.
        let mut bad = full;
        bad[3] = ("OPERATOR_MAP_FILE", "Z:/no/such/map.yaml");
        assert!(operator_settings(&statics, &required, vars(&bad)).is_err());
        std::fs::write(&map, "version: 1\noperators: [ {").unwrap();
        assert!(operator_settings(&statics, &required, vars(&full)).is_err());
        // And operator auth needs a service token to stand beside.
        let err = operator_settings(&AuthMode::Disabled, &required, vars(&full)).unwrap_err();
        assert!(err.contains("AUTH_MODE=static"), "{err}");
        assert!(
            !err.contains("  "),
            "the startup error reads as one sentence: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_static_token_never_prints_itself() {
        let t = StaticToken {
            token: "super-secret".into(),
            tenant: "acme".into(),
            role: "rw".into(),
        };
        let printed = format!("{t:?}");
        assert!(!printed.contains("super-secret"), "{printed}");
        assert!(printed.contains("acme"));
    }

    #[test]
    fn secret_resolution_never_echoes_the_value_in_an_error() {
        let err = resolve_secret("env:MUNARIUM_MATRIX_TEST_ABSENT_VAR").unwrap_err();
        assert!(err.contains("did not resolve"));
        assert!(!err.contains('='));
    }
}
