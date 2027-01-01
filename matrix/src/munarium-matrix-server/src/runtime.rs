// SPDX-License-Identifier: Apache-2.0
//! Turning registered assets into live connections.
//!
//! Everything below this module is pure or unit-testable; everything above it
//! is HTTP. This is the seam where a `DataSource` document — YAML that someone
//! applied — becomes an open pool against a real database, and it is the one
//! place that decides what a stored asset is *allowed* to do.
//!
//! Three rules live here because they must hold on every path that reaches a
//! source, and putting them in the handlers would mean re-deciding them per
//! route:
//!
//! 1. **Egress is default-deny at open time, not only at validate time.** An
//!    asset applied before a host was removed from the allowlist must not keep
//!    working. The check is re-run against the *current* document every time a
//!    connection is opened.
//! 2. **Secrets resolve at call time and are never stored.** A `credentialRef`
//!    is a name; it becomes a value here, is handed to the adapter, and is
//!    never journaled, logged or returned.
//! 3. **An adapter that cannot honour the asset refuses instead of degrading.**
//!    An unconfigured landing root, a missing credential, an adapter with no
//!    live path — each is a typed refusal naming what is missing.

use crate::{config::AuthMode, state::AppState};
use munarium_matrix_adapter::SourceAdapter;
use munarium_matrix_adapter_dynamodb::{DynamoAdapter, DynamoConfig};
use munarium_matrix_core::Refusal;
use munarium_matrix_server_client::{HttpServerClient, ServerClient};
use munarium_matrix_types::assets::{AdapterKind, DataSourceDoc};
use munarium_matrix_types::{Asset, QueryContractDoc};
use std::sync::Arc;
use std::time::Duration;

/// Read one registered asset and parse it, or say precisely which of the two
/// failed. "Not found" and "stored but unparseable" are different operator
/// problems and must not collapse into one message.
pub async fn load_asset(
    state: &AppState,
    tenant: &str,
    kind: &str,
    name: &str,
) -> Result<Asset, Refusal> {
    let stored = state
        .store
        .get_asset(tenant, kind, name)
        .await
        .map_err(|e| match e {
            munarium_matrix_store::StoreError::NotFound { .. } => {
                Refusal::not_covered(format!("no {kind} named '{name}' is registered"))
            }
            other => Refusal::source_unavailable(format!("registry read failed: {other}")),
        })?;
    stored.parse().map_err(|e| {
        Refusal::invalid(
            "registry_corrupt",
            format!(
                "{kind} '{name}' is stored but does not parse ({e}). It was applied by a \
                 different version of this schema; re-apply it."
            ),
        )
    })
}

pub async fn load_data_source(
    state: &AppState,
    tenant: &str,
    name: &str,
) -> Result<DataSourceDoc, Refusal> {
    match load_asset(state, tenant, "DataSource", name).await? {
        Asset::DataSource(d) => Ok(*d),
        other => Err(Refusal::invalid(
            "wrong_kind",
            format!("'{name}' is a {}, not a DataSource", other.kind()),
        )),
    }
}

pub async fn load_contract(
    state: &AppState,
    tenant: &str,
    name: &str,
) -> Result<QueryContractDoc, Refusal> {
    match load_asset(state, tenant, "QueryContract", name).await? {
        Asset::QueryContract(d) => Ok(*d),
        other => Err(Refusal::invalid(
            "wrong_kind",
            format!("'{name}' is a {}, not a QueryContract", other.kind()),
        )),
    }
}

/// Either semantic asset by name: a `kind` hint from the route,
/// or — over gRPC and the contracts route, where the intent's `kind` alone
/// says "semantic" — a metric view first, then a data view.
pub async fn load_semantic_view(
    state: &AppState,
    tenant: &str,
    name: &str,
    hint: Option<&str>,
) -> Result<SemanticViewDoc, Refusal> {
    let kinds: &[&str] = match hint {
        Some("DataView") => &["DataView"],
        Some("MetricView") => &["MetricView"],
        _ => &["MetricView", "DataView"],
    };
    let mut last = None;
    for kind in kinds {
        match load_asset(state, tenant, kind, name).await {
            Ok(Asset::MetricView(d)) => return Ok(SemanticViewDoc::Metric(*d)),
            Ok(Asset::DataView(d)) => return Ok(SemanticViewDoc::Native(*d)),
            Ok(other) => {
                return Err(Refusal::invalid(
                    "wrong_kind",
                    format!("'{name}' is a {}, not a semantic view", other.kind()),
                ))
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| Refusal::not_covered(format!("no semantic view named '{name}'"))))
}

/// An owned semantic asset; `as_view()` borrows it for the workers.
pub enum SemanticViewDoc {
    Metric(munarium_matrix_types::MetricViewDoc),
    Native(munarium_matrix_types::DataViewDoc),
}

impl SemanticViewDoc {
    pub fn as_view(&self) -> munarium_matrix_workers::SemanticView<'_> {
        match self {
            SemanticViewDoc::Metric(d) => munarium_matrix_workers::SemanticView::Metric(d),
            SemanticViewDoc::Native(d) => munarium_matrix_workers::SemanticView::Native(d),
        }
    }
}

/// Re-check egress against the document as it stands NOW.
///
/// Validation already refuses an empty allowlist at apply time. This is the
/// second gate, and it is the one that matters operationally: assets are
/// long-lived, allowlists change, and a connection opened tomorrow must be
/// judged by tomorrow's document.
fn check_egress(
    doc: &DataSourceDoc,
    host: Option<&str>,
    default_deny: bool,
) -> Result<(), Refusal> {
    let allow = &doc.spec.egress.allow_hosts;
    if allow.is_empty() {
        if default_deny {
            return Err(Refusal::policy_denied(format!(
                "source '{}' has an empty egress allowlist and egress is default-deny; \
                 nothing is reachable until a host is listed",
                doc.metadata.name
            )));
        }
        return Ok(());
    }
    match host {
        Some(h) if !allow.iter().any(|a| a == h) => Err(Refusal::policy_denied(format!(
            "host '{h}' is not in source '{}' egress allowlist {allow:?}",
            doc.metadata.name
        ))),
        _ => Ok(()),
    }
}

fn connection_str(doc: &DataSourceDoc, key: &str) -> Option<String> {
    doc.spec
        .connection
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn require_dynamodb_tenant(auth: &AuthMode) -> Result<(), Refusal> {
    if matches!(auth, AuthMode::Static(tokens) if tokens.first().is_some_and(|first|
        tokens.iter().any(|token| token.tenant != first.tenant)))
    {
        return Err(Refusal::policy_delegation_unavailable(
            "DynamoDB ambient credentials require a single Matrix tenant",
        ));
    }
    Ok(())
}

/// Open an adapter for a registered source.
///
/// The returned adapter owns its own pool. Callers are expected to open one per
/// unit of work and drop it — a per-source pool cache is a later concern and
/// would need invalidation on every re-apply to stay correct, which is exactly
/// the kind of thing that is wrong for a year before anyone notices.
pub async fn open_adapter(
    state: &AppState,
    doc: &DataSourceDoc,
) -> Result<Box<dyn SourceAdapter>, Refusal> {
    match doc.spec.adapter {
        AdapterKind::Postgres => {
            let host = connection_str(doc, "host");
            check_egress(doc, host.as_deref(), state.config.egress_default_deny)?;

            let reference = doc.spec.credential_ref.as_deref().ok_or_else(|| {
                Refusal::invalid(
                    "missing_credential",
                    format!(
                        "source '{}' is a postgres source with no credentialRef; \
                         there is no ambient credential to fall back to, by design",
                        doc.metadata.name
                    ),
                )
            })?;
            // The one moment a secret exists as a value. It goes straight into
            // the adapter and is never returned, logged or journaled.
            let url = crate::config::resolve_secret(reference).map_err(|e| {
                Refusal::invalid(
                    "credential_unresolved",
                    format!(
                        "credentialRef '{reference}' for source '{}' did not resolve: {e}",
                        doc.metadata.name
                    ),
                )
            })?;
            let schema = connection_str(doc, "schema").unwrap_or_else(|| "public".into());
            let adapter = munarium_matrix_adapter_postgres::PostgresAdapter::connect(
                &doc.metadata.name,
                &url,
                &schema,
                state.config.db_max_conns.min(4),
            )
            .await?;
            // A slot or publication the operator named (2026-08-30); absent,
            // the `munarium_matrix_<source>` convention stands.
            let adapter = match doc.spec.sync.as_ref().and_then(|s| s.cdc.as_ref()) {
                Some(cdc) => {
                    adapter.with_cdc_objects(cdc.slot.as_deref(), cdc.publication.as_deref())
                }
                None => adapter,
            };
            Ok(Box::new(adapter))
        }

        AdapterKind::Mysql => {
            let host = connection_str(doc, "host");
            check_egress(doc, host.as_deref(), state.config.egress_default_deny)?;

            let reference = doc.spec.credential_ref.as_deref().ok_or_else(|| {
                Refusal::invalid(
                    "missing_credential",
                    format!(
                        "source '{}' is a mysql source with no credentialRef; \
                         there is no ambient credential to fall back to, by design",
                        doc.metadata.name
                    ),
                )
            })?;
            // The one moment a secret exists as a value. It goes straight into
            // the adapter and is never returned, logged or journaled.
            let url = crate::config::resolve_secret(reference).map_err(|e| {
                Refusal::invalid(
                    "credential_unresolved",
                    format!(
                        "credentialRef '{reference}' for source '{}' did not resolve: {e}",
                        doc.metadata.name
                    ),
                )
            })?;
            let schema = connection_str(doc, "schema").unwrap_or_else(|| "public".into());
            let adapter = munarium_matrix_adapter_mysql::MySqlAdapter::connect(
                &doc.metadata.name,
                &url,
                &schema,
                state.config.db_max_conns.min(4),
            )
            .await?;
            Ok(Box::new(adapter))
        }

        AdapterKind::Sqlserver => {
            // The credential is a whole ADO.NET connection string, which
            // carries the host as well as the password — so the host is ALSO
            // declared in `connection`, and validation refuses a sqlserver
            // source without one. A secret cannot be read at validation time,
            // and an egress allowlist checked against nothing is not a check.
            let host = connection_str(doc, "host");
            check_egress(doc, host.as_deref(), state.config.egress_default_deny)?;

            let reference = doc.spec.credential_ref.as_deref().ok_or_else(|| {
                Refusal::invalid(
                    "missing_credential",
                    format!(
                        "source '{}' is a sqlserver source with no credentialRef; \
                         there is no ambient credential to fall back to, by design",
                        doc.metadata.name
                    ),
                )
            })?;
            // The one moment a secret exists as a value. It goes straight into
            // the adapter and is never returned, logged or journaled.
            let connection_string = crate::config::resolve_secret(reference).map_err(|e| {
                Refusal::invalid(
                    "credential_unresolved",
                    format!(
                        "credentialRef '{reference}' for source '{}' did not resolve: {e}",
                        doc.metadata.name
                    ),
                )
            })?;
            // `dbo` is SQL Server's default schema, as `public` is Postgres's.
            let schema = connection_str(doc, "schema").unwrap_or_else(|| "dbo".into());
            let adapter = munarium_matrix_adapter_sqlserver::SqlServerAdapter::connect(
                &doc.metadata.name,
                &connection_string,
                &schema,
                state.config.db_max_conns.min(4),
            )
            .await?;
            Ok(Box::new(adapter))
        }

        AdapterKind::Landing => {
            // `store: file` (the default) reads under MUNARIUM_MATRIX_FILE_ROOT;
            // `store: az` reads a blob container with the process's ambient
            // identity (2026-08-30). The manifest path is relative to the
            // prefix either way; `prefix` is a folder, and for the file store
            // it is folded into the manifest path as before.
            let store_kind = connection_str(doc, "store").unwrap_or_else(|| "file".into());
            match store_kind.as_str() {
                "az" | "azure" => {
                    let account = connection_str(doc, "account").ok_or_else(|| {
                        Refusal::invalid(
                            "not_covered",
                            "an `az` landing source names `connection.account`",
                        )
                    })?;
                    let container = connection_str(doc, "container").ok_or_else(|| {
                        Refusal::invalid(
                            "not_covered",
                            "an `az` landing source names `connection.container`",
                        )
                    })?;
                    // The blob endpoint IS the egress host, and it is checked
                    // like any other: a container in an account the allowlist
                    // does not name is not readable, whatever the identity
                    // could do.
                    let host = format!("{account}.blob.core.windows.net");
                    check_egress(doc, Some(&host), state.config.egress_default_deny)?;
                    let prefix = connection_str(doc, "prefix").unwrap_or_default();
                    let manifest =
                        connection_str(doc, "manifest").unwrap_or_else(|| "manifest.json".into());
                    Ok(Box::new(
                        munarium_matrix_adapter_landing::LandingAdapter::new_azure(
                            &doc.metadata.name,
                            &account,
                            &container,
                            &prefix,
                            &manifest,
                        )?,
                    ))
                }
                "file" => {
                    check_egress(doc, connection_str(doc, "host").as_deref(), false)?;
                    let root = state.config.file_root.as_deref().ok_or_else(|| {
                        Refusal::invalid(
                            "landing_root_unset",
                            "MUNARIUM_MATRIX_FILE_ROOT is unset, so a landing source has no base \
                             directory. Set it to the mount holding the export.",
                        )
                    })?;
                    let manifest = connection_str(doc, "manifest")
                        .or_else(|| {
                            connection_str(doc, "prefix").map(|p| format!("{p}manifest.json"))
                        })
                        .unwrap_or_else(|| "manifest.json".into());
                    Ok(Box::new(
                        munarium_matrix_adapter_landing::LandingAdapter::new_file(
                            &doc.metadata.name,
                            root,
                            &manifest,
                        ),
                    ))
                }
                other => Err(Refusal::invalid(
                    "not_covered",
                    format!(
                        "landing store '{other}' is not one this build reads; `file` and `az` are"
                    ),
                )),
            }
        }
        AdapterKind::Cosmos => Ok(Box::new(
            munarium_matrix_adapter_cosmos::CosmosAdapter::from_source(
                doc,
                crate::config::resolve_secret,
            )?,
        )),
        AdapterKind::Dynamodb => {
            require_dynamodb_tenant(&state.config.auth)?;
            Ok(Box::new(DynamoAdapter::new(
                DynamoConfig::from_data_source(doc)?,
            )?))
        }
        // Every other kind: whatever this build registered, else a refusal that
        // names what would serve it. The Enterprise adapters are not in this
        // repository; they reach the runtime through `adapters::AdapterRegistry`
        // rather than through a patch to this function.
        kind => match state.adapters.get(kind) {
            Some(factory) => factory.open(state, doc).await,
            None => Err(Refusal::adapter_not_available(kind.as_str())),
        },
    }
}

/// Build a client for the munarium-server.
///
/// A role that seals evidence cannot run without one, and discovering that at
/// the moment of the first seal — after the source has been read and the work
/// paid for — is the wrong time. Callers open this FIRST.
pub fn open_server_client(state: &AppState) -> Result<Box<dyn ServerClient>, Refusal> {
    let url = state.config.server_url.as_deref().ok_or_else(|| {
        Refusal::source_unavailable(
            "MUNARIUM_MATRIX_SERVER_URL is unset. Sealing evidence needs a server; a role \
             that seals cannot run without one.",
        )
    })?;
    let token = match state.config.server_token_ref.as_deref() {
        Some(reference) => crate::config::resolve_secret(reference).map_err(|e| {
            Refusal::invalid(
                "credential_unresolved",
                format!("MUNARIUM_MATRIX_SERVER_TOKEN_REF '{reference}' did not resolve: {e}"),
            )
        })?,
        None => String::new(),
    };
    let client = HttpServerClient::new_http1(
        url,
        &token,
        Duration::from_secs(30),
        &state.config.transport.outbound,
    )
    .map_err(|e| Refusal::source_unavailable(format!("could not build a server client: {e}")))?;
    Ok(Box::new(client.with_inline_seal_bytes(
        state.config.server_inline_seal_bytes,
    )))
}

/// Everything a unit of work needs, opened together so a missing piece fails
/// before any source is touched.
pub struct Wiring {
    pub adapter: Box<dyn SourceAdapter>,
    pub server: Box<dyn ServerClient>,
    pub source: DataSourceDoc,
}

pub async fn wire_for_class(
    state: &Arc<AppState>,
    source: DataSourceDoc,
    class: &munarium_matrix_workers::ResolvedClass,
) -> Result<Wiring, Refusal> {
    let server = open_server_client(state)?;
    let adapter = open_adapter_for_class(state, &source, class).await?;
    Ok(Wiring {
        adapter,
        server,
        source,
    })
}

async fn open_adapter_for_class(
    state: &AppState,
    source: &DataSourceDoc,
    class: &munarium_matrix_workers::ResolvedClass,
) -> Result<Box<dyn SourceAdapter>, Refusal> {
    if source.spec.adapter == AdapterKind::Cosmos {
        return Ok(Box::new(open_cosmos_for_class(
            source,
            class,
            crate::config::resolve_secret,
        )?));
    }
    if source.spec.adapter == AdapterKind::Dynamodb {
        if let Some(reference) = class.credential_ref.as_deref() {
            require_dynamodb_tenant(&state.config.auth)?;
            let config = DynamoConfig::from_data_source_for_class(source, &class.name, reference)?;
            let secret = crate::config::resolve_secret(reference).map_err(|_| {
                Refusal::invalid(
                    "credential_unresolved",
                    "DynamoDB class credential could not be resolved",
                )
            })?;
            return Ok(Box::new(DynamoAdapter::new_for_class(
                config,
                &class.name,
                reference,
                &secret,
            )?));
        }
    }
    let connection_source = source_for_class(source, class)?;
    open_adapter(state, &connection_source).await
}

fn open_cosmos_for_class<E>(
    source: &DataSourceDoc,
    class: &munarium_matrix_workers::ResolvedClass,
    resolve_secret: impl FnOnce(&str) -> std::result::Result<String, E>,
) -> Result<munarium_matrix_adapter_cosmos::CosmosAdapter, Refusal> {
    let reference = class.credential_ref.as_deref().ok_or_else(|| {
        Refusal::policy_delegation_unavailable("Cosmos DB query class has no credential")
    })?;
    munarium_matrix_adapter_cosmos::CosmosAdapter::from_source_for_class(
        source,
        &class.name,
        reference,
        resolve_secret,
    )
}

/// Check this before scheduling and again when opening the adapter. An export
/// mount belongs to the process and cannot select a class-specific identity.
pub(crate) fn check_landing_principal(
    source: &DataSourceDoc,
    class: &munarium_matrix_workers::ResolvedClass,
) -> Result<(), Refusal> {
    if source.spec.adapter == AdapterKind::Landing && class.credential_ref.is_some() {
        return Err(Refusal::policy_delegation_unavailable(
            "the landing adapter cannot bind a class-specific credential for sync",
        ));
    }
    Ok(())
}

fn source_for_class(
    source: &DataSourceDoc,
    class: &munarium_matrix_workers::ResolvedClass,
) -> Result<DataSourceDoc, Refusal> {
    check_landing_principal(source, class)?;
    let mut connection_source = source.clone();
    if let Some(reference) = &class.credential_ref {
        match source.spec.adapter {
            AdapterKind::Postgres | AdapterKind::Mysql | AdapterKind::Sqlserver => {
                connection_source.spec.credential_ref = Some(reference.clone());
            }
            _ => {
                return Err(Refusal::policy_delegation_unavailable(
                    "this adapter cannot bind a class-specific credential",
                ))
            }
        }
    } else if matches!(
        source.spec.authorization.strategy,
        munarium_matrix_types::assets::AuthorizationStrategy::PerClassPrincipals
    ) {
        return Err(Refusal::policy_delegation_unavailable(
            "class has no principal to read under",
        ));
    }
    Ok(connection_source)
}

/// The planner surface a source declares, if any.
///
/// Read out of `spec.connection`, which is adapter-owned by design: Genie is a
/// Databricks surface, and putting it in the shared `DataSourceSpec` would ask
/// every other adapter to carry a field it can never use — and would move the
/// cross-tree contract for a vendor feature.
///
/// A malformed block returns `None` rather than an error here. The asset's own
/// validation already refused it at apply time, so reaching this with one
/// means somebody wrote to the registry underneath us; answering "no planner"
/// is the fail-closed reading.
pub fn planner_spec(
    source: &DataSourceDoc,
) -> Option<munarium_matrix_adapter::planner::PlannerSpec> {
    let raw = source.spec.connection.get("genie")?;
    serde_json::from_value(raw.clone()).ok()
}

pub async fn wire(
    state: &Arc<AppState>,
    tenant: &str,
    source_name: &str,
) -> Result<Wiring, Refusal> {
    let source = load_data_source(state, tenant, source_name).await?;
    wire_source(state, source).await
}

pub async fn wire_source(state: &Arc<AppState>, source: DataSourceDoc) -> Result<Wiring, Refusal> {
    // Server first: it is the cheap check, and failing it after opening a
    // source pool would mean paying for a connection we cannot use.
    let server = open_server_client(state)?;
    let adapter = open_adapter(state, &source).await?;
    Ok(Wiring {
        adapter,
        server,
        source,
    })
}

pub fn require_unclassified_source(source: &DataSourceDoc) -> Result<(), Refusal> {
    let classes = munarium_matrix_workers::resolve_classes(&source.spec.authorization)?;
    if classes.iter().any(|class| class.credential_ref.is_some()) {
        return Err(Refusal::policy_delegation_unavailable(
            "this operation cannot select a class-specific credential",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_credentials_are_selected_for_each_sql_adapter() {
        let class = munarium_matrix_workers::ResolvedClass {
            name: "fixture".into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: Some("env:CLASS_FIXTURE".into()),
        };
        for adapter in [
            AdapterKind::Postgres,
            AdapterKind::Mysql,
            AdapterKind::Sqlserver,
        ] {
            let mut source = doc(&["db.example.com"]);
            source.spec.adapter = adapter;
            let selected = source_for_class(&source, &class).unwrap();
            assert_eq!(
                selected.spec.credential_ref.as_deref(),
                Some("env:CLASS_FIXTURE"),
                "{adapter:?}"
            );
            assert_eq!(source.spec.credential_ref.as_deref(), Some("matrix-crm"));
        }
    }

    #[test]
    fn cosmos_query_clients_resolve_only_the_selected_class_credential() {
        use munarium_matrix_types::assets::{AuthorizationClassSpec, AuthorizationStrategy};
        use munarium_matrix_workers::ResolvedClass;
        let Asset::DataSource(source) = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/assets/valid/cosmos.yaml"
        ))
        .unwrap() else {
            panic!("expected Cosmos source")
        };
        let mut source = *source;
        source.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
        source.spec.authorization.max_authorization_classes = 2;
        source.spec.credential_ref = Some("fixture:source-wide".into());
        source.spec.authorization.classes = [("alpha", "fixture:alpha"), ("beta", "fixture:beta")]
            .into_iter()
            .map(|(name, reference)| AuthorizationClassSpec {
                name: name.into(),
                access_level: 0,
                compartments: vec![],
                credential_ref: Some(reference.into()),
            })
            .collect();
        for (name, reference) in [("alpha", "fixture:alpha"), ("beta", "fixture:beta")] {
            let class = ResolvedClass {
                name: name.into(),
                access_level: 0,
                compartments: vec![],
                credential_ref: Some(reference.into()),
            };
            open_cosmos_for_class(&source, &class, |selected| {
                assert_eq!(selected, reference);
                Ok::<_, ()>(format!("fictional-token-{name}"))
            })
            .unwrap();
        }
        // Every class-bound client construction resolves the current token.
        // The execution paths call this constructor for each wiring operation.
        let same_class = ResolvedClass {
            name: "alpha".into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: Some("fixture:alpha".into()),
        };
        let mut resolutions = 0;
        for _ in 0..2 {
            open_cosmos_for_class(&source, &same_class, |reference| {
                assert_eq!(reference, "fixture:alpha");
                resolutions += 1;
                Ok::<_, ()>(format!("fictional-token-{resolutions}"))
            })
            .unwrap();
        }
        assert_eq!(resolutions, 2);
        let missing = ResolvedClass {
            name: "alpha".into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: None,
        };
        let refusal = open_cosmos_for_class(&source, &missing, |_| -> Result<String, ()> {
            panic!("must not fall back")
        })
        .unwrap_err();
        assert_eq!(refusal.code, "policy_delegation_unavailable");
        let unresolved = ResolvedClass {
            credential_ref: Some("fixture:alpha".into()),
            ..missing
        };
        let refusal =
            open_cosmos_for_class(&source, &unresolved, |_| -> Result<String, ()> { Err(()) })
                .unwrap_err();
        assert_eq!(refusal.code, "credential_unresolved");
    }

    #[test]
    fn sql_credential_override_refuses_non_sql_adapters() {
        let class = munarium_matrix_workers::ResolvedClass {
            name: "fixture".into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: Some("env:CLASS_FIXTURE".into()),
        };
        for adapter in [
            AdapterKind::Landing,
            AdapterKind::Cosmos,
            AdapterKind::Dynamodb,
            AdapterKind::Databricks,
            AdapterKind::Snowflake,
            AdapterKind::Bigquery,
            AdapterKind::Cube,
            AdapterKind::Dbt,
        ] {
            let mut source = doc(&["db.example.com"]);
            source.spec.adapter = adapter;
            assert_eq!(
                source_for_class(&source, &class).unwrap_err().code,
                "policy_delegation_unavailable",
                "{adapter:?}"
            );
        }
    }

    #[test]
    fn class_credential_is_required_for_per_class_strategy() {
        let mut source = doc(&["db.example.com"]);
        let class = munarium_matrix_workers::ResolvedClass {
            name: "fixture".into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: None,
        };
        let selected = source_for_class(&source, &class).unwrap();
        assert_eq!(selected.spec.credential_ref, source.spec.credential_ref);
        source.spec.authorization.strategy =
            munarium_matrix_types::assets::AuthorizationStrategy::PerClassPrincipals;
        assert_eq!(
            source_for_class(&source, &class).unwrap_err().code,
            "policy_delegation_unavailable"
        );
    }

    #[test]
    fn unclassified_execution_requires_a_source_native_identity() {
        let mut source = doc(&["db.example.com"]);
        assert!(require_unclassified_source(&source).is_ok());
        source.spec.authorization.classes.push(
            munarium_matrix_types::assets::AuthorizationClassSpec {
                name: "fixture".into(),
                access_level: 0,
                compartments: vec![],
                credential_ref: Some("env:CLASS_FIXTURE".into()),
            },
        );
        assert_eq!(
            require_unclassified_source(&source).unwrap_err().code,
            "policy_delegation_unavailable"
        );
        source.spec.authorization.strategy =
            munarium_matrix_types::assets::AuthorizationStrategy::PerClassPrincipals;
        assert_eq!(
            require_unclassified_source(&source).unwrap_err().code,
            "policy_delegation_unavailable"
        );
    }

    #[tokio::test]
    async fn dynamodb_runtime_resolves_each_declared_class_and_fails_closed() {
        use crate::config::{Config, Role};
        use munarium_matrix_adapter::{BoundParameters, EffectiveIdentity, Limits};
        use munarium_matrix_types::assets::{AuthorizationClassSpec, AuthorizationStrategy};
        use munarium_matrix_workers::ResolvedClass;

        let config = Config {
            role: Role::All,
            http_addr: "127.0.0.1:0".into(),
            ops_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            database_url: None,
            db_max_conns: 2,
            auth: AuthMode::Disabled,
            server_url: None,
            server_token_ref: None,
            server_inline_seal_bytes: Default::default(),
            target_server_version: "1.5.2".into(),
            max_concurrency: 2,
            egress_default_deny: true,
            log_format_json: false,
            instance_id: "fixture".into(),
            file_root: None,
            folder_root: None,
            static_token_file: None,
            promotion_min_identity_precision: 0.95,
            promotion_min_value_conformance: 0.99,
            operator: None,
            transport: crate::tls::Transport::plaintext(),
        };
        let state = AppState::new(
            config,
            munarium_matrix_store::MatrixStore::disconnected_for_tests(),
        );
        let Asset::DataSource(mut source) = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/dynamodb-query-document/source.yaml"
        ))
        .unwrap() else {
            panic!("fixture must be a DataSource")
        };
        source.spec.connection.remove("emulatorEndpoint");
        source.spec.egress.allow_hosts = vec!["dynamodb.us-east-1.amazonaws.com".into()];
        source.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
        let classes = [
            ("a", "MATRIX_DYNAMO_RUNTIME_CLASS_A"),
            ("b", "MATRIX_DYNAMO_RUNTIME_CLASS_B"),
            ("missing", "MATRIX_DYNAMO_RUNTIME_CLASS_MISSING"),
        ];
        source.spec.authorization.classes = classes
            .iter()
            .map(|(name, key)| AuthorizationClassSpec {
                name: (*name).into(),
                access_level: 0,
                compartments: vec![],
                credential_ref: Some(format!("env:{key}")),
            })
            .collect();
        for (name, key) in &classes[..2] {
            std::env::set_var(
                key,
                format!(
                    r#"{{"accessKeyId":"Fixture{name}","secretAccessKey":"fixture-secret-{name}"}}"#
                ),
            );
        }
        let class = |index: usize| ResolvedClass {
            name: classes[index].0.into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: Some(format!("env:{}", classes[index].1)),
        };
        let a = class(0);
        let b = class(1);
        let a_client = open_adapter_for_class(&state, &source, &a).await.unwrap();
        let b_client = open_adapter_for_class(&state, &source, &b).await.unwrap();
        let identity_b = EffectiveIdentity {
            class: Some(b.name.clone()),
            credential_ref: b.credential_ref.clone(),
            principal: "fixture".into(),
        };
        let error = a_client
            .execute_with_schema(
                "",
                &BoundParameters::default(),
                &identity_b,
                Limits {
                    max_rows: 1,
                    max_bytes: 1,
                    timeout_ms: 1,
                },
                &munarium_matrix_core::ResultSchema {
                    columns: vec![],
                    row_id_rule: munarium_matrix_core::RowIdRule::Keys,
                    order_by: vec![],
                },
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "policy_delegation_unavailable");
        drop(b_client);
        let missing = match open_adapter_for_class(&state, &source, &class(2)).await {
            Ok(_) => panic!("missing credential must be refused"),
            Err(error) => error,
        };
        assert_eq!(missing.code, "credential_unresolved");
        for (_, key) in &classes[..2] {
            std::env::remove_var(key);
        }
    }

    #[tokio::test]
    #[ignore = "needs the disposable T0 PostgreSQL fixture"]
    async fn class_connections_use_their_own_postgres_principals() {
        use crate::config::{Config, Role};
        use munarium_matrix_adapter::{BoundParameters, EffectiveIdentity, Limits};
        use munarium_matrix_workers::ResolvedClass;
        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
        let tail = url.split_once('@').unwrap().1;
        std::env::set_var(
            "MATRIX_CLASS_FIXTURE_A",
            format!("postgres://matrix_reader:matrix-reader-dev@{tail}"),
        );
        std::env::set_var(
            "MATRIX_CLASS_FIXTURE_B",
            format!("postgres://matrix_bad_reader:matrix-bad-reader-dev@{tail}"),
        );
        let config = Config {
            role: Role::All,
            http_addr: "127.0.0.1:0".into(),
            ops_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            database_url: None,
            db_max_conns: 2,
            auth: AuthMode::Disabled,
            server_url: None,
            server_token_ref: None,
            server_inline_seal_bytes: Default::default(),
            target_server_version: "1.5.2".into(),
            max_concurrency: 2,
            egress_default_deny: true,
            log_format_json: false,
            instance_id: "fixture".into(),
            file_root: None,
            folder_root: None,
            static_token_file: None,
            promotion_min_identity_precision: 0.95,
            promotion_min_value_conformance: 0.99,
            operator: None,
            transport: crate::tls::Transport::plaintext(),
        };
        let state = AppState::new(
            config,
            munarium_matrix_store::MatrixStore::disconnected_for_tests(),
        );
        let mut source = doc(&["db.example.com"]);
        source.spec.credential_ref = Some("env:MATRIX_CLASS_FIXTURE_B".into());
        let class = |name: &str, reference: &str| ResolvedClass {
            name: name.into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: Some(reference.into()),
        };
        let a = class("a", "env:MATRIX_CLASS_FIXTURE_A");
        let b = class("b", "env:MATRIX_CLASS_FIXTURE_B");
        let identity = EffectiveIdentity {
            class: None,
            credential_ref: None,
            principal: "fixture".into(),
        };
        let limits = Limits {
            max_rows: 100,
            max_bytes: 100_000,
            timeout_ms: 5_000,
        };
        let query = "SELECT id FROM crm.opportunities ORDER BY id";
        let a_adapter = open_adapter_for_class(&state, &source, &a).await.unwrap();
        let b_adapter = open_adapter_for_class(&state, &source, &b).await.unwrap();
        let a_rows = a_adapter
            .execute(query, &BoundParameters::default(), &identity, limits)
            .await
            .unwrap()
            .result
            .rows;
        let b_rows = b_adapter
            .execute(query, &BoundParameters::default(), &identity, limits)
            .await
            .unwrap()
            .result
            .rows;
        assert_eq!(a_rows.len(), 4);
        assert_eq!(b_rows.len(), 8);
        let missing = class("missing", "env:MATRIX_CLASS_FIXTURE_DOES_NOT_EXIST");
        let refusal = match open_adapter_for_class(&state, &source, &missing).await {
            Ok(_) => panic!("an unresolved credential must be refused"),
            Err(refusal) => refusal,
        };
        assert_eq!(refusal.code, "credential_unresolved");
    }

    fn doc(hosts: &[&str]) -> DataSourceDoc {
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: DataSource\n\
             metadata: {{ name: crm, version: 1 }}\n\
             spec:\n  adapter: postgres\n  connection: {{ host: db.example.com }}\n\
             \x20 credentialRef: matrix-crm\n  egress: {{ allowHosts: [{}] }}\n\
             \x20 authorization: {{ strategy: source_native }}\n",
            hosts.join(", ")
        );
        match munarium_matrix_types::parse_asset(&yaml).expect("fixture parses") {
            Asset::DataSource(d) => *d,
            _ => unreachable!(),
        }
    }

    #[test]
    fn an_allowed_host_passes_and_a_different_one_is_denied() {
        let d = doc(&["db.example.com"]);
        assert!(check_egress(&d, Some("db.example.com"), true).is_ok());
        let err = check_egress(&d, Some("evil.example.com"), true).expect_err("must deny");
        assert_eq!(err.class, munarium_matrix_core::RefusalClass::Denied);
    }

    #[test]
    fn an_empty_allowlist_denies_under_default_deny() {
        // The operational case this exists for: the asset was applied when the
        // list had an entry, and the entry was later removed. Open time, not
        // apply time, is what decides.
        let d = doc(&[]);
        let err = check_egress(&d, Some("db.example.com"), true).expect_err("must deny");
        assert!(err.message.contains("default-deny"), "{}", err.message);
        assert!(
            check_egress(&d, Some("db.example.com"), false).is_ok(),
            "with default-deny off an empty list is 'unset', not 'nothing'"
        );
    }

    #[test]
    fn a_host_is_not_checked_when_the_adapter_has_no_host_to_check() {
        // A file-backed landing source reaches no network host. Denying it for
        // having no host would be a check misfiring on its own absence.
        let d = doc(&["blob.core.windows.net"]);
        assert!(check_egress(&d, None, true).is_ok());
    }

    #[test]
    fn connection_values_are_read_as_strings_or_absent_never_coerced() {
        let d = doc(&["db.example.com"]);
        assert_eq!(
            connection_str(&d, "host").as_deref(),
            Some("db.example.com")
        );
        assert_eq!(connection_str(&d, "nosuchkey"), None);
    }

    #[test]
    fn dynamodb_refuses_to_share_ambient_credentials_across_tenants() {
        let token = |tenant: &str| crate::config::StaticToken {
            tenant: tenant.into(),
            role: "rw".into(),
            token: "fictional".into(),
        };
        assert!(require_dynamodb_tenant(&AuthMode::Disabled).is_ok());
        assert!(require_dynamodb_tenant(&AuthMode::Static(vec![token("a"), token("a")])).is_ok());
        let err =
            require_dynamodb_tenant(&AuthMode::Static(vec![token("a"), token("b")])).unwrap_err();
        assert_eq!(err.code, "policy_delegation_unavailable");
    }

    fn databricks_doc(genie: &str) -> DataSourceDoc {
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: DataSource\n\
             metadata: {{ name: dbx, version: 1 }}\n\
             spec:\n  adapter: databricks\n\
             \x20 connection:\n    host: adb-1.2.azuredatabricks.net\n\
             \x20   warehouseId: abc123\n    catalog: main\n    schema: crm\n\
             \x20   auth: personal_access_token\n{genie}\
             \x20 credentialRef: matrix-dbx\n\
             \x20 egress: {{ allowHosts: [adb-1.2.azuredatabricks.net] }}\n\
             \x20 authorization: {{ strategy: source_native }}\n"
        );
        match munarium_matrix_types::parse_asset(&yaml).expect("fixture parses") {
            Asset::DataSource(d) => *d,
            _ => unreachable!(),
        }
    }

    /// The asset's `genie:` block is read as a planner spec.
    ///
    /// The pin this exists for: the planner route and the adapter builder must
    /// read the SAME asset block. A builder that hard-set this to `None` once
    /// meant the route parsed a spec, spent nothing, and asked an adapter that
    /// had never been told it had a planner -- so the route could not succeed
    /// on any deployment, and no registered scenario said so.
    #[test]
    fn the_assets_genie_block_is_read_as_a_planner_spec() {
        let with = databricks_doc("    genie:\n      spaceId: sp-1\n      trustedAssets: [ta-9]\n");
        let spec = planner_spec(&with).expect("the declared planner surface is read");
        assert_eq!(spec.space_id, "sp-1");
        assert_eq!(spec.trusted_assets, vec!["ta-9".to_string()]);

        assert!(
            planner_spec(&databricks_doc("")).is_none(),
            "no block means no planner, not a default"
        );
    }
}
