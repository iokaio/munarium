// SPDX-License-Identifier: Apache-2.0
//! Shared application state and authentication.

use crate::config::{AuthMode, Config, Role};
use munarium_matrix_store::journal::JournalRecord;
use munarium_matrix_store::MatrixStore;
use munarium_matrix_types::dto::Problem;
use std::collections::BTreeSet;
use std::sync::Arc;

/// The authenticated caller.
///
/// A static-token caller has one role and no subject. An operator caller
/// (1.6.0, [`crate::operator`]) carries the set of Matrix roles its mapping
/// granted and the verified identity the journal records. The service token
/// that came with an operator token grants nothing of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub tenant: String,
    /// Each of rw | ro | mgmt. One element for a static token.
    pub roles: BTreeSet<String>,
    pub disabled_mode: bool,
    /// Present only when an operator token verified and mapped.
    pub operator: Option<OperatorIdentity>,
    /// The Server console session a shared-credential call names
    /// (`X-Munarium-Console-Session`). Unverified, and recorded as such.
    pub console_session: Option<String>,
    /// Optional audit label supplied with this request.
    pub(crate) decision_id: Option<String>,
}

/// Who an operator token says the person is, after verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorIdentity {
    pub issuer: String,
    pub subject: String,
    /// The display claim (`name`, then `preferred_username`, then `email`).
    pub display: Option<String>,
}

/// The `via` a journal row gets when Server acts for a verified operator.
pub const VIA_SERVER_CONSOLE: &str = "server-console";
/// The `via` for Server's console in shared-credential (token sign-in) mode.
pub const VIA_SERVER_CONSOLE_SHARED: &str = "server-console-shared";

impl Caller {
    /// A static-token caller: one role, no subject.
    pub fn new(tenant: impl Into<String>, role: impl Into<String>) -> Self {
        Self {
            tenant: tenant.into(),
            roles: BTreeSet::from([role.into()]),
            disabled_mode: false,
            operator: None,
            console_session: None,
            decision_id: None,
        }
    }

    pub(crate) fn with_decision_id(mut self, decision_id: Option<String>) -> Self {
        self.decision_id = decision_id;
        self
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.roles.contains(role)
    }

    /// The roles as one label, `mgmt+rw`, for messages and the shared actor.
    pub fn role_label(&self) -> String {
        self.roles.iter().cloned().collect::<Vec<_>>().join("+")
    }

    /// The verified subject, when the caller is an operator.
    pub fn subject(&self) -> Option<&str> {
        self.operator.as_ref().map(|o| o.subject.as_str())
    }

    /// The journal's `actor` for this caller.
    ///
    /// An operator is `<issuer>#<subject>`: an OIDC issuer has no fragment,
    /// so `#` cannot be ambiguous. A shared-credential console call is
    /// `shared:<tenant>:<roles>`, which says plainly that nobody was
    /// verified. Anything else is `<tenant>:<roles>`, the form promote has
    /// always used.
    pub fn actor(&self) -> String {
        if let Some(op) = &self.operator {
            format!("{}#{}", op.issuer, op.subject)
        } else if self.console_session.is_some() {
            format!("shared:{}:{}", self.tenant, self.role_label())
        } else {
            format!("{}:{}", self.tenant, self.role_label())
        }
    }

    /// Put this caller on a journal row.
    ///
    /// Every journal write made for a caller goes through here, so the row
    /// names who caused it. For an operator or a shared console call the
    /// actor and `via` come from the authenticated channel and replace
    /// anything the call site set: `via` is an audit field, and the plane is
    /// decided by how the caller authenticated, not by the route. A static
    /// caller keeps an actor the call site chose (promote's recorded actor)
    /// and its `via`.
    pub fn stamp(&self, mut rec: JournalRecord) -> JournalRecord {
        // A route with a decision in its body sets that field on the record.
        if rec.decision_id.is_none() {
            rec.decision_id = self.decision_id.clone();
        }
        if let Some(op) = &self.operator {
            rec.actor(Some(self.actor()))
                .actor_display(op.display.clone())
                .via(VIA_SERVER_CONSOLE)
        } else if let Some(session) = &self.console_session {
            rec.actor(Some(self.actor()))
                .via(VIA_SERVER_CONSOLE_SHARED)
                .console_session(Some(session.clone()))
        } else if rec.actor.is_none() {
            let actor = self.actor();
            rec.actor(Some(actor))
        } else {
            rec
        }
    }

    /// Commands need rw. `mgmt` deliberately does NOT pass: the management
    /// role reads and administers; it does not apply assets. Same split the
    /// server draws, for the same reason — a leaked mgmt token must not be
    /// able to change what the system does. An operator's role set is
    /// checked the same way, so `[mgmt]` alone still cannot write.
    pub fn require_rw(&self) -> Result<(), Problem> {
        if self.has_role("rw") || self.disabled_mode {
            Ok(())
        } else {
            Err(Problem::new(
                "forbidden",
                403,
                "forbidden",
                format!(
                    "role '{}' cannot execute commands (rw required)",
                    self.role_label()
                ),
            ))
        }
    }

    pub fn require_mgmt(&self) -> Result<(), Problem> {
        if self.has_role("mgmt") || self.disabled_mode {
            Ok(())
        } else {
            Err(Problem::new(
                "forbidden",
                403,
                "forbidden",
                format!(
                    "role '{}' cannot use the management plane (mgmt required)",
                    self.role_label()
                ),
            ))
        }
    }
}

pub struct AppState {
    pub config: Config,
    pub store: MatrixStore,
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// The server version observed at startup, and what it means. Reported on
    /// `/version` so an operator can see the lockstep answer without reading
    /// logs.
    pub server_version: Option<String>,
    pub server_compatibility: crate::compat::Compatibility,
    /// Set the moment a stop signal arrives, so `/readyz` reports draining and
    /// load balancers stop routing before in-flight work finishes.
    pub draining: std::sync::atomic::AtomicBool,
    pub metrics: Arc<crate::metrics::Metrics>,
    /// Adapters this build carries beyond the ones core links directly.
    ///
    /// Empty in a stock core build. Munarium Matrix Enterprise, and any
    /// out-of-tree host implementing the public `SourceAdapter` interface,
    /// fills it at start-up through [`AppState::with_adapters`]; a kind nobody
    /// registered is refused by name rather than mis-served.
    pub adapters: Arc<crate::adapters::AdapterRegistry>,
    pub document_connectors: Arc<crate::document_sources::DocumentConnectorRegistry>,
    /// The operator-token verifier, present when
    /// `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`. Its key refresh is started by
    /// the binary, not here, so building a state never spawns a task.
    pub operator: Option<Arc<crate::operator::OperatorVerifier>>,
}

impl AppState {
    /// A state with no server contacted. Used by tests and by any role that
    /// runs without a configured server URL.
    #[allow(dead_code)]
    pub fn new(config: Config, store: MatrixStore) -> Arc<Self> {
        Self::with_server_version(config, store, None)
    }

    pub fn with_server_version(
        config: Config,
        store: MatrixStore,
        server_version: Option<String>,
    ) -> Arc<Self> {
        Self::with_adapters(
            config,
            store,
            server_version,
            Arc::new(crate::adapters::AdapterRegistry::new()),
        )
    }

    /// The full constructor, and the one an out-of-tree binary uses.
    ///
    /// Munarium Matrix Enterprise builds its registry, registers the
    /// analytics-platform adapters, and calls this. Nothing else about the
    /// runtime differs between that build and a stock one, which is what keeps
    /// the two honest about each other.
    pub fn with_adapters(
        config: Config,
        store: MatrixStore,
        server_version: Option<String>,
        adapters: Arc<crate::adapters::AdapterRegistry>,
    ) -> Arc<Self> {
        Self::with_registries(
            config,
            store,
            server_version,
            adapters,
            Arc::new(crate::document_sources::DocumentConnectorRegistry::builtins()),
        )
    }

    pub fn with_registries(
        config: Config,
        store: MatrixStore,
        server_version: Option<String>,
        adapters: Arc<crate::adapters::AdapterRegistry>,
        document_connectors: Arc<crate::document_sources::DocumentConnectorRegistry>,
    ) -> Arc<Self> {
        let server_compatibility =
            crate::compat::compare(&config.target_server_version, server_version.as_deref());
        let operator = config.operator.as_ref().map(|settings| {
            Arc::new(crate::operator::OperatorVerifier::new(
                settings.clone(),
                Arc::new(crate::operator::HttpKeySource::new(settings)),
            ))
        });
        Arc::new(Self {
            config,
            store,
            started_at: chrono::Utc::now(),
            server_version,
            server_compatibility,
            draining: std::sync::atomic::AtomicBool::new(false),
            metrics: Arc::new(crate::metrics::Metrics::default()),
            adapters,
            document_connectors,
            operator,
        })
    }

    /// Seconds this process has been up — the one thing `/version` can report
    /// that a restart makes obvious.
    pub fn uptime_seconds(&self) -> i64 {
        (chrono::Utc::now() - self.started_at).num_seconds()
    }

    pub fn role(&self) -> Role {
        self.config.role
    }

    /// Resolve a bearer token. Constant-time comparison so a token cannot be
    /// recovered a byte at a time from response timing.
    pub fn authenticate(&self, bearer: Option<&str>) -> Result<Caller, Problem> {
        match &self.config.auth {
            AuthMode::Disabled => Ok(Caller {
                disabled_mode: true,
                ..Caller::new("tenant-default", "rw")
            }),
            AuthMode::Static(tokens) => {
                let token = bearer.ok_or_else(|| {
                    Problem::new(
                        "unauthenticated",
                        401,
                        "unauthenticated",
                        "missing bearer token",
                    )
                })?;
                tokens
                    .iter()
                    .find(|t| constant_time_eq(&t.token, token))
                    .map(|t| Caller::new(t.tenant.clone(), t.role.clone()))
                    .ok_or_else(|| {
                        Problem::new("unauthenticated", 401, "unauthenticated", "invalid token")
                    })
            }
        }
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StaticToken;

    fn config(auth: AuthMode) -> Config {
        Config {
            role: Role::All,
            http_addr: "127.0.0.1:0".into(),
            ops_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            database_url: Some("postgres://x".into()),
            db_max_conns: 2,
            auth,
            server_url: None,
            server_token_ref: None,
            server_inline_seal_bytes: Default::default(),
            target_server_version: "0.3.0".into(),
            max_concurrency: 8,
            egress_default_deny: true,
            log_format_json: false,
            instance_id: "test".into(),
            file_root: None,
            folder_root: None,
            static_token_file: None,
            promotion_min_identity_precision: 0.95,
            promotion_min_value_conformance: 0.99,
            operator: None,
            transport: crate::tls::Transport::plaintext(),
        }
    }

    fn state(auth: AuthMode) -> Arc<AppState> {
        AppState::new(config(auth), MatrixStore::disconnected_for_tests())
    }

    #[tokio::test]
    async fn cosmos_dispatches_directly_with_an_empty_extension_registry() {
        use munarium_matrix_types::{assets::AdapterKind, parse_asset, Asset};

        let yaml = include_str!("../../../fixtures/assets/valid/cosmos.yaml");
        let Asset::DataSource(mut source) = parse_asset(yaml).unwrap() else {
            panic!("Cosmos fixture must parse as a data source");
        };
        assert_eq!(source.spec.adapter, AdapterKind::Cosmos);
        assert_eq!(source.spec.adapter.as_str(), "cosmos");

        let stock = AppState::new(
            config(AuthMode::Disabled),
            MatrixStore::disconnected_for_tests(),
        );
        assert!(stock.adapters.is_empty());
        let adapter = crate::runtime::open_adapter(&stock, &source).await.unwrap();
        assert_eq!(adapter.kind(), "cosmos");

        source.spec.adapter = AdapterKind::Databricks;
        let Err(refusal) = crate::runtime::open_adapter(&stock, &source).await else {
            panic!("an unregistered extension kind must be refused");
        };
        assert_eq!(refusal.code, "adapter_not_available");
        assert!(refusal.message.contains("'databricks'"));
    }

    // A runtime is needed even for a LAZY pool: sqlx spawns its pool
    // maintenance task at construction.
    #[tokio::test]
    async fn a_wrong_token_is_unauthenticated_and_a_missing_one_too() {
        let s = state(AuthMode::Static(vec![StaticToken {
            token: "good".into(),
            tenant: "acme".into(),
            role: "rw".into(),
        }]));
        assert_eq!(s.authenticate(Some("good")).unwrap().tenant, "acme");
        assert_eq!(s.authenticate(Some("bad")).unwrap_err().status, 401);
        assert_eq!(s.authenticate(None).unwrap_err().status, 401);
    }

    #[test]
    fn mgmt_cannot_write_and_rw_cannot_administer() {
        let rw = Caller::new("a", "rw");
        let mgmt = Caller::new("a", "mgmt");
        let ro = Caller::new("a", "ro");

        assert!(rw.require_rw().is_ok());
        assert!(
            mgmt.require_rw().is_err(),
            "a leaked mgmt token must not apply assets"
        );
        assert!(ro.require_rw().is_err());

        assert!(mgmt.require_mgmt().is_ok());
        assert!(rw.require_mgmt().is_err());
    }

    #[test]
    fn an_operators_role_set_is_checked_like_a_single_role() {
        let operator = |roles: &[&str]| Caller {
            roles: roles.iter().map(|r| r.to_string()).collect(),
            operator: Some(OperatorIdentity {
                issuer: "https://issuer.test".into(),
                subject: "op".into(),
                display: None,
            }),
            ..Caller::new("a", "ro")
        };
        let observer = operator(&["mgmt"]);
        assert!(observer.require_mgmt().is_ok());
        assert!(
            observer.require_rw().is_err(),
            "an operator mapped to mgmt alone must not write"
        );
        let actor = operator(&["mgmt", "rw"]);
        assert!(actor.require_mgmt().is_ok() && actor.require_rw().is_ok());
        assert_eq!(actor.role_label(), "mgmt+rw");
        assert!(operator(&[]).require_mgmt().is_err());
    }

    #[test]
    fn a_journal_row_names_the_caller_and_the_plane_it_authenticated_on() {
        let base = || JournalRecord::new("apply", "ok").via("api");

        // A static caller: its credential, and the call site's plane.
        let rec = Caller::new("acme", "rw").stamp(base());
        assert_eq!(rec.actor.as_deref(), Some("acme:rw"));
        assert_eq!(rec.via.as_deref(), Some("api"));
        assert!(rec.actor_display.is_none() && rec.console_session.is_none());
        assert!(rec.decision_id.is_none());
        let rec = Caller::new("acme", "rw")
            .with_decision_id(Some("header-decision".into()))
            .stamp(
                base()
                    .request(Some("request".into()))
                    .decision("body-decision", None),
            );
        assert_eq!(rec.request_id.as_deref(), Some("request"));
        assert_eq!(rec.decision_id.as_deref(), Some("body-decision"));
        // ... and an actor the call site chose (promote's) is kept.
        let rec = Caller::new("acme", "rw").stamp(base().actor(Some("named".into())));
        assert_eq!(rec.actor.as_deref(), Some("named"));

        // An operator: the verified identity, whatever the call site set.
        let op = Caller {
            roles: BTreeSet::from(["mgmt".to_string(), "rw".to_string()]),
            operator: Some(OperatorIdentity {
                issuer: "https://issuer.test/v2.0".into(),
                subject: "sub-1".into(),
                display: Some("Ada".into()),
            }),
            ..Caller::new("acme", "ro")
        };
        let rec = op.stamp(base().actor(Some("someone-else".into())));
        assert_eq!(rec.actor.as_deref(), Some("https://issuer.test/v2.0#sub-1"));
        assert_eq!(rec.actor_display.as_deref(), Some("Ada"));
        assert_eq!(rec.via.as_deref(), Some(VIA_SERVER_CONSOLE));

        // A shared-credential console call: labelled, with its session.
        let shared = Caller {
            console_session: Some("mcs1_x".into()),
            ..Caller::new("acme", "rw")
        };
        let rec = shared.stamp(base());
        assert_eq!(rec.actor.as_deref(), Some("shared:acme:rw"));
        assert_eq!(rec.via.as_deref(), Some(VIA_SERVER_CONSOLE_SHARED));
        assert_eq!(rec.console_session.as_deref(), Some("mcs1_x"));
    }

    #[tokio::test]
    async fn disabled_auth_passes_every_gate_and_says_so() {
        let s = state(AuthMode::Disabled);
        let c = s.authenticate(None).unwrap();
        assert!(c.disabled_mode);
        assert!(c.require_rw().is_ok() && c.require_mgmt().is_ok());
    }
}
