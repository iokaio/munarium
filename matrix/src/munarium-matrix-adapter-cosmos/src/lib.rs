// SPDX-License-Identifier: Apache-2.0
//! Azure Cosmos DB for NoSQL materialization over its read-only REST surface.

#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]

mod projection;
mod query;
mod transport;
mod watermark;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use munarium_matrix_adapter::{
    BoundParameters, Capabilities, EffectiveIdentity, ExecutedResult, Limits, PolicyStrategy,
    PostureCheck, ProbeResult, ReadMode, RecordBatch, Result, RolePosture, SchemaFingerprint,
    SourceAdapter, SourceRecord, Watermark,
};
use munarium_matrix_core::checkpoint::{Checkpoint, DeleteSemantics, SyncMode};
use munarium_matrix_core::{Column, ColumnType, Refusal, RenderSpec, Value};
use munarium_matrix_types::assets::{AdapterKind, AuthorizationStrategy, DataSourceDoc};
use munarium_matrix_types::contract::ChangeKind;
use reqwest::header::HeaderValue;
use reqwest::{redirect, Client, Url};
use serde::Deserialize;
use serde_json::value::RawValue;

use projection::{attribute_error, Attribute};
use transport::{Auth, AuthMode, Authorization, Query, Transport};
use watermark::Position;

const QUERY_REFUSAL: &str = "Cosmos DB query execution requires a declared result schema";
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Connection {
    account: Option<String>,
    database: String,
    #[serde(default)]
    auth: AuthMode,
    #[serde(default)]
    query_consistency: QueryConsistency,
    emulator_endpoint: Option<String>,
    partition_key: Option<Vec<serde_json::Value>>,
    columns: Vec<Attribute>,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum QueryConsistency {
    #[default]
    Session,
    Strong,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContainerMetadata {
    id: String,
    partition_key: PartitionDefinition,
}

#[derive(Deserialize)]
struct PartitionDefinition {
    paths: Vec<String>,
}

#[derive(Deserialize)]
struct Documents<'a> {
    #[serde(rename = "Documents", borrow)]
    rows: Vec<HashMap<String, &'a RawValue>>,
}

/// One applied source, pinned to its declared container, scope and projection.
pub struct CosmosAdapter {
    entity: String,
    keys: Vec<String>,
    columns: Vec<Column>,
    partition_arity: Option<usize>,
    query_consistency: QueryConsistency,
    class_binding: Option<ClassBinding>,
    transport: Transport,
}

struct ClassBinding {
    class: String,
    credential_ref: String,
}

impl std::fmt::Debug for CosmosAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CosmosAdapter").finish_non_exhaustive()
    }
}

impl CosmosAdapter {
    /// Open the declared source without contacting Azure. The host process
    /// supplies its regular secret resolver for the explicit emulator mode.
    pub fn from_source<E>(
        source: &DataSourceDoc,
        resolve_secret: impl FnOnce(&str) -> std::result::Result<String, E>,
    ) -> Result<Self> {
        Self::from_source_inner(source, resolve_secret, None)
    }

    /// Open a fresh query client for exactly one declared authorization class.
    /// Azure class credentials resolve to an access token; emulator credentials
    /// resolve to an account key. A missing credential never falls back to the
    /// source-wide identity.
    pub fn from_source_for_class<E>(
        source: &DataSourceDoc,
        class: &str,
        credential_ref: &str,
        resolve_secret: impl FnOnce(&str) -> std::result::Result<String, E>,
    ) -> Result<Self> {
        if source.spec.authorization.classes.len()
            > source.spec.authorization.max_authorization_classes
        {
            return Err(Refusal::too_many_classes(
                source.spec.authorization.classes.len(),
                source.spec.authorization.max_authorization_classes,
            ));
        }
        let mut matches = source
            .spec
            .authorization
            .classes
            .iter()
            .filter(|candidate| candidate.name == class);
        if source.spec.adapter != AdapterKind::Cosmos
            || class.trim().is_empty()
            || credential_ref.trim().is_empty()
            || !matches!(
                source.spec.authorization.strategy,
                AuthorizationStrategy::SourceNative | AuthorizationStrategy::PerClassPrincipals
            )
            || (source.spec.authorization.strategy == AuthorizationStrategy::SourceNative
                && source.spec.authorization.classes.len() != 1)
            || matches
                .next()
                .and_then(|candidate| candidate.credential_ref.as_deref())
                != Some(credential_ref)
            || matches.next().is_some()
        {
            return Err(Refusal::policy_delegation_unavailable(
                "Cosmos DB class credential is not declared by the source",
            ));
        }
        let mut selected = source.clone();
        selected.spec.authorization.strategy = AuthorizationStrategy::SourceNative;
        selected.spec.authorization.classes.clear();
        selected.spec.credential_ref = Some(credential_ref.to_owned());
        Self::from_source_inner(
            &selected,
            resolve_secret,
            Some(ClassBinding {
                class: class.to_owned(),
                credential_ref: credential_ref.to_owned(),
            }),
        )
    }

    fn from_source_inner<E>(
        source: &DataSourceDoc,
        resolve_secret: impl FnOnce(&str) -> std::result::Result<String, E>,
        class_binding: Option<ClassBinding>,
    ) -> Result<Self> {
        let spec = &source.spec;
        let sync = spec.sync.as_ref().ok_or_else(|| {
            Refusal::not_covered("Cosmos DB requires a sync declaration for Mode A")
        })?;
        if spec.authorization.strategy != AuthorizationStrategy::SourceNative
            || spec.authorization.classes.len() > 1
            || spec
                .authorization
                .classes
                .iter()
                .any(|class| class.credential_ref.is_some())
            || spec.role.must_be.subject_to_row_security
        {
            return Err(Refusal::policy_delegation_unavailable(
                "Cosmos DB uses one deployment identity and at most one class without a class credential; row security is unavailable",
            ));
        }
        if spec.snapshot.is_some() {
            return Err(Refusal::not_covered(
                "Cosmos DB query pages do not share a snapshot marker",
            ));
        }
        if !matches!(sync.deletes, None | Some(DeleteSemantics::Unsupported)) {
            return Err(Refusal::not_covered("Cosmos DB cannot detect deletions"));
        }
        if sync.cdc.is_some() {
            return Err(Refusal::not_covered(
                "Cosmos DB does not read a change feed",
            ));
        }
        if !matches!(sync.mode, SyncMode::Snapshot | SyncMode::Watermark) {
            return Err(Refusal::not_covered(
                "Cosmos DB supports snapshot and watermark only",
            ));
        }
        validate_watermark(
            ReadMode::new(sync.mode, sync.watermark.as_ref()),
            &sync.projection,
        )?;
        let connection: Connection =
            serde_json::from_value(serde_json::Value::Object(spec.connection.clone()))
                .map_err(|_| Refusal::not_covered("invalid Cosmos DB connection declaration"))?;
        if !transport::resource_id(&connection.database)
            || !transport::resource_id(&sync.entity.table)
        {
            return Err(Refusal::not_covered(
                "Cosmos DB requires simple database and container IDs",
            ));
        }

        let mut origin = source_origin(&connection, spec.egress.allow_private_ranges)?;
        transport::allow_host(&spec.egress.allow_hosts, &origin)?;
        let mut key = None;
        match (connection.auth, spec.credential_ref.as_deref()) {
            (AuthMode::EmulatorKey, Some(reference)) => {
                key = Some(resolve_secret(reference).map_err(|_| {
                    Refusal::invalid(
                        "credential_unresolved",
                        "could not resolve the Cosmos DB emulator key",
                    )
                })?);
            }
            (AuthMode::EmulatorKey, None) => {
                return Err(Refusal::invalid(
                    "missing_credential",
                    "the Cosmos DB emulator needs a credentialRef",
                ));
            }
            (_, Some(reference)) if class_binding.is_some() => {
                key = Some(resolve_secret(reference).map_err(|_| {
                    Refusal::invalid(
                        "credential_unresolved",
                        "could not resolve the Cosmos DB class credential",
                    )
                })?);
            }
            (_, Some(_)) => {
                return Err(Refusal::not_covered(
                    "Cosmos DB Entra modes use deployment identity without credentialRef",
                ));
            }
            (_, None) => {}
        }
        let auth = if class_binding.is_some() && !matches!(connection.auth, AuthMode::EmulatorKey) {
            Auth::class_token(key.as_deref().expect("class credential was resolved"))?
        } else {
            Auth::new(connection.auth, &spec.egress.allow_hosts, key.as_deref())?
        };
        let container_link = format!("dbs/{}/colls/{}", connection.database, sync.entity.table);
        origin.set_path(&format!("/{container_link}/"));

        let mut columns = connection
            .columns
            .into_iter()
            .map(Attribute::into_column)
            .collect::<Result<Vec<_>>>()?;
        if columns.is_empty()
            || !columns.iter().map(|c| &c.name).eq(&sync.projection)
            || sync.projection.iter().collect::<HashSet<_>>().len() != columns.len()
        {
            return Err(Refusal::not_covered(
                "Cosmos DB connection.columns must type each sync.projection attribute exactly once and in order",
            ));
        }
        let id = columns.iter().find(|c| c.name == "id");
        if !id.is_some_and(|c| c.ty == ColumnType::String && !c.nullable) {
            return Err(attribute_error(
                "id",
                "must be projected as a non-null string",
            ));
        }
        let keys = &sync.entity.key;
        if !keys.iter().any(|key| key == "id")
            || keys.iter().collect::<HashSet<_>>().len() != keys.len()
        {
            return Err(attribute_error("id", "must occur once in the entity key"));
        }
        for name in keys {
            let column = columns
                .iter_mut()
                .find(|c| &c.name == name)
                .ok_or_else(|| attribute_error(name, "must be projected for the entity key"))?;
            if column.nullable || column.ty == ColumnType::Float64 {
                return Err(attribute_error(
                    name,
                    "needs a non-null, exact type for the entity key",
                ));
            }
            column.key = true;
        }
        let partition_arity = connection.partition_key.as_ref().map(Vec::len);
        let partition_key = connection.partition_key.map(partition_header).transpose()?;
        munarium_matrix_adapter::install_crypto_provider();
        let mut client = Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .connect_timeout(PROBE_TIMEOUT);
        if !spec.egress.allow_private_ranges {
            client = client.dns_resolver(std::sync::Arc::new(transport::PublicDns));
        }
        if matches!(&auth, Auth::ManagedIdentity { endpoint, .. } if endpoint.host_str() == Some("localhost"))
        {
            client = client.resolve_to_addrs(
                "localhost",
                &[
                    std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                    std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
                ],
            );
        }
        let client = client.build().map_err(|_| {
            Refusal::source_unavailable("could not initialize Cosmos DB HTTP transport")
        })?;

        Ok(Self {
            entity: sync.entity.table.clone(),
            keys: keys.clone(),
            columns,
            partition_arity,
            query_consistency: connection.query_consistency,
            class_binding,
            transport: Transport {
                client,
                auth,
                container: origin,
                container_link,
                partition_key,
            },
        })
    }

    async fn check_partition_scope(&self, auth: &Authorization) -> Result<()> {
        let paths = self.partition_paths(auth).await?;
        if let Some(arity) = self.partition_arity {
            if arity != paths.len() {
                return Err(Refusal::not_covered(
                    "Cosmos DB partitionKey must supply every component of one logical partition",
                ));
            }
        } else {
            for path in paths {
                let field = path.strip_prefix('/').filter(|field| attribute_name(field));
                if !field.is_some_and(|field| self.keys.iter().any(|key| key == field)) {
                    return Err(Refusal::not_covered(
                        "cross-partition Cosmos DB reads require each top-level partition key attribute in sync.entity.key",
                    ));
                }
            }
        }
        Ok(())
    }

    async fn partition_paths(&self, auth: &Authorization) -> Result<Vec<String>> {
        let bytes = self.transport.metadata(auth).await?;
        let metadata: ContainerMetadata = serde_json::from_slice(&bytes).map_err(|_| {
            Refusal::source_unavailable("Cosmos DB returned malformed container metadata")
        })?;
        let paths = metadata.partition_key.paths;
        if metadata.id != self.entity || paths.is_empty() || paths.len() > 3 {
            return Err(Refusal::not_covered(
                "Cosmos DB container or partition definition is unsupported",
            ));
        }
        Ok(paths)
    }

    fn row_key(&self, cells: &[Value]) -> Result<String> {
        let key_values = self
            .keys
            .iter()
            .map(|key| {
                let index = self
                    .columns
                    .iter()
                    .position(|c| &c.name == key)
                    .expect("constructor validated key projection");
                cells[index]
                    .canonical_text()
                    .filter(|value| key != "id" || !value.is_empty())
                    .ok_or_else(|| attribute_error(key, "cannot identify the record"))
            })
            .collect::<Result<Vec<_>>>()?;
        let spec = RenderSpec {
            entity: "",
            prefix: "",
            columns: &self.columns,
            key_columns: &self.keys,
            authorization_class: "",
            snapshot_marker: None,
        };
        let path = munarium_matrix_core::record_path(&spec, &key_values);
        Ok(path
            .strip_prefix("//")
            .and_then(|key| key.strip_suffix(".md"))
            .expect("record_path with empty source and entity")
            .to_string())
    }

    async fn read_window(
        &self,
        checkpoint: &Checkpoint,
        watermark: Option<Watermark<'_>>,
        limits: Limits,
    ) -> Result<RecordBatch> {
        let mut position = watermark
            .map(|watermark| {
                Position::new(
                    watermark,
                    &self.columns,
                    checkpoint,
                    self.partition_arity.is_some(),
                )
            })
            .transpose()?;
        let ordered = position.as_ref().is_some_and(Position::is_ordered);
        let fields = self
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| format!("{} AS p{index}", field_expr(&column.name)))
            .collect::<Vec<_>>()
            .join(", ");
        let mut query = Query {
            query: format!("SELECT {fields} FROM c"),
            parameters: vec![],
            composite_index: None,
            consistency: None,
            optimistic_direct: false,
        };
        if let Some(position) = &position {
            position.apply(&mut query);
        }
        let auth = self
            .transport
            .auth
            .authorize(&self.transport.client)
            .await?;
        self.check_partition_scope(&auth).await?;

        let mut records = Vec::new();
        let mut keys = HashSet::new();
        let mut continuations = HashSet::new();
        let mut remaining_bytes = limits.max_bytes;
        let mut continuation = None;
        let mut session = None;
        let mut high = None;
        // Only a composite-ordered partition query can publish a prefix.
        // An unordered window must be exhausted before advancing its watermark.
        let mut excluded = 0;
        'pages: loop {
            let remaining_rows = limits.max_rows - records.len() as u64;
            let page = self
                .transport
                .page(
                    &auth,
                    &query,
                    remaining_rows.clamp(1, 1000),
                    continuation.as_ref(),
                    session.as_ref(),
                    remaining_bytes,
                )
                .await?;
            remaining_bytes -= page.bytes.len() as u64;
            let documents: Documents<'_> = serde_json::from_slice(&page.bytes).map_err(|_| {
                Refusal::source_unavailable("Cosmos DB returned a malformed query page")
            })?;
            if !ordered && documents.rows.len() as u64 > remaining_rows {
                return Err(Refusal::result_too_large(
                    "Cosmos DB query window exceeds maxRows; checkpoint has not advanced",
                ));
            }
            for document in documents.rows {
                let cells = self
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(index, column)| {
                        projection::decode(document.get(&format!("p{index}")).copied(), column)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let row_key = self.row_key(&cells)?;
                if !keys.insert(row_key.clone()) {
                    return Err(Refusal::partial_result(
                        "Cosmos DB returned a repeated record identity across the query window",
                    ));
                }
                let pair = position.as_mut().map(|p| p.observe(&cells)).transpose()?;
                if records.len() as u64 == limits.max_rows {
                    // Check one extra position, including duplicates at the
                    // cutoff, without advancing the checkpoint past it.
                    if position
                        .as_ref()
                        .is_some_and(|p| p.repeats_anchor(high.as_ref()))
                    {
                        return Err(Refusal::result_too_large(
                            "Cosmos DB maxRows must fit the inclusive boundary and a new position",
                        ));
                    }
                    excluded = 1;
                    break 'pages;
                }
                if let Some(pair) = pair
                    .filter(|pair| ordered || high.as_ref().is_none_or(|current| pair > current))
                {
                    high = Some(pair);
                }
                records.push(SourceRecord {
                    cells,
                    row_key,
                    event_position: None,
                    change_kind: ChangeKind::Snapshot,
                });
            }
            let Some(next) = page.continuation else {
                // Only exhaustion completes the window. A row cutoff leaves
                // the previous complete measurement in place.
                munarium_matrix_adapter::source_metrics::COSMOS
                    .pass(Some(limits.max_bytes - remaining_bytes));
                break;
            };
            if !continuations.insert(next.clone()) {
                return Err(Refusal::partial_result(
                    "Cosmos DB repeated a continuation token",
                ));
            }
            continuation = Some(next);
            session = page.session.or(session);
        }

        let next_checkpoint = high.map(|(watermark, tie_break)| Checkpoint {
            watermark: Some(watermark.text()),
            tie_break: tie_break.map(|p| p.text()),
            event_position: None,
            ..checkpoint.clone()
        });
        Ok(RecordBatch {
            records,
            columns: self.columns.clone(),
            next_checkpoint,
            excluded,
            snapshot_marker: None,
        })
    }
}

#[async_trait]
impl SourceAdapter for CosmosAdapter {
    fn kind(&self) -> &'static str {
        "cosmos"
    }

    fn adapter_version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            sync_modes: vec![SyncMode::Snapshot, SyncMode::Watermark],
            policy_strategies: vec![PolicyStrategy::SourceNative],
            query_contracts: true,
            dialect: Some("cosmos".into()),
            ..Capabilities::minimal("sealed_result")
        }
    }

    async fn probe(&self) -> Result<ProbeResult> {
        let started = Instant::now();
        let result = tokio::time::timeout(PROBE_TIMEOUT, async {
            let auth = self
                .transport
                .auth
                .authorize(&self.transport.client)
                .await?;
            self.check_partition_scope(&auth).await
        })
        .await
        .map_err(|_| timeout())?;
        Ok(ProbeResult {
            reachable: result.is_ok(),
            latency_ms: Some(started.elapsed().as_millis() as u64),
            detail: result.err().map(|r| r.message),
        })
    }

    async fn introspect(&self) -> Result<(RolePosture, SchemaFingerprint)> {
        tokio::time::timeout(PROBE_TIMEOUT, async {
            let auth = self
                .transport
                .auth
                .authorize(&self.transport.client)
                .await?;
            self.check_partition_scope(&auth).await
        })
        .await
        .map_err(|_| timeout())??;
        let posture = RolePosture {
            principal: "cosmos-deployment-identity".into(),
            checks: vec![PostureCheck::new("container_metadata_readable", true, true)
                .with_detail("data-plane read access is observed; role assignments and row ACLs are not inspected")],
        };
        Ok((
            posture,
            projection::fingerprint(&self.entity, &self.columns),
        ))
    }

    async fn read_batch(
        &self,
        entity: &str,
        projection: &[String],
        checkpoint: &Checkpoint,
        read: ReadMode<'_>,
        identity: &EffectiveIdentity,
        limits: Limits,
    ) -> Result<RecordBatch> {
        self.capabilities().require_sync(read.mode)?;
        if entity != self.entity
            || checkpoint.entity != self.entity
            || !self.columns.iter().map(|c| &c.name).eq(projection)
        {
            return Err(Refusal::not_covered(
                "read is outside the declared Cosmos DB entity or projection",
            ));
        }
        if self.class_binding.is_some() || identity.credential_ref.is_some() {
            return Err(Refusal::policy_delegation_unavailable(
                "Cosmos DB sync requires its source-native identity",
            ));
        }
        let watermark = validate_watermark(read, projection)?;
        if checkpoint.event_position.is_some() || (watermark.is_none() && !checkpoint.is_start()) {
            return Err(Refusal::not_covered(
                "Cosmos DB cannot resume this checkpoint",
            ));
        }
        if limits.max_rows == 0 || limits.max_bytes == 0 {
            return Err(Refusal::result_too_large(
                "Cosmos DB read requires positive row and byte budgets",
            ));
        }
        tokio::time::timeout(
            Duration::from_millis(limits.timeout_ms),
            self.read_window(checkpoint, watermark, limits),
        )
        .await
        .map_err(|_| timeout())?
    }

    async fn execute(
        &self,
        _statement: &str,
        _parameters: &BoundParameters,
        _identity: &EffectiveIdentity,
        _limits: Limits,
    ) -> Result<ExecutedResult> {
        Err(Refusal::not_covered(QUERY_REFUSAL))
    }

    async fn execute_with_schema(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        identity: &EffectiveIdentity,
        limits: Limits,
        schema: &munarium_matrix_core::ResultSchema,
    ) -> Result<ExecutedResult> {
        match (
            &self.class_binding,
            identity.class.as_deref(),
            identity.credential_ref.as_deref(),
        ) {
            (Some(binding), Some(class), Some(reference))
                if class == binding.class && reference == binding.credential_ref => {}
            _ => {
                return Err(Refusal::policy_delegation_unavailable(
                    "Cosmos DB query identity does not match its class-bound client",
                ))
            }
        }
        tokio::time::timeout(
            Duration::from_millis(limits.timeout_ms),
            self.execute_query(statement, parameters, limits, schema),
        )
        .await
        .map_err(|_| timeout())?
    }
}

fn validate_watermark<'a>(
    read: ReadMode<'a>,
    projection: &[String],
) -> Result<Option<Watermark<'a>>> {
    munarium_matrix_core::checkpoint::validate_sync(read.mode, read.watermark)
        .map_err(|error| Refusal::not_covered(error.to_string()))?;
    let watermark = Watermark::resolve(read.mode, read.watermark)?;
    if let Some(watermark) = &watermark {
        watermark.require_projected(projection)?;
    }
    Ok(watermark)
}

fn timeout() -> Refusal {
    Refusal::deadline_exceeded("Cosmos DB read did not finish within its deadline")
}

fn source_origin(connection: &Connection, allow_private: bool) -> Result<Url> {
    match (connection.auth, &connection.account, &connection.emulator_endpoint) {
        (AuthMode::EmulatorKey, None, Some(endpoint)) => {
            let url = Url::parse(endpoint)
                .map_err(|_| Refusal::not_covered("invalid Cosmos DB emulator endpoint"))?;
            let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
            if !allow_private || !loopback || url.scheme() != "http" || url.path() != "/"
                || url.query().is_some() || url.fragment().is_some()
                || !url.username().is_empty() || url.password().is_some()
            {
                return Err(Refusal::not_covered(
                    "Cosmos DB emulator requires a loopback HTTP origin and egress.allowPrivateRanges",
                ));
            }
            Ok(url)
        }
        (AuthMode::ManagedIdentity | AuthMode::WorkloadIdentity, Some(account), None)
            if munarium_matrix_types::validate::is_cosmos_account_name(account) =>
        {
            Url::parse(&format!("https://{account}.documents.azure.com/"))
                .map_err(|_| Refusal::not_covered("invalid Azure Cosmos DB account name"))
        }
        _ => Err(Refusal::not_covered(
            "Cosmos DB needs an Azure account for Entra auth or an explicit local emulator endpoint for emulator_key auth",
        )),
    }
}

fn partition_header(values: Vec<serde_json::Value>) -> Result<HeaderValue> {
    if !(1..=3).contains(&values.len())
        || values
            .iter()
            .any(|value| value.is_object() || value.is_array())
    {
        return Err(Refusal::not_covered(
            "Cosmos DB partitionKey must be an array of one to three JSON scalar values",
        ));
    }
    let json = serde_json::Value::Array(values).to_string();
    let mut ascii = String::with_capacity(json.len());
    for character in json.chars() {
        if character.is_ascii() {
            ascii.push(character);
        } else {
            use std::fmt::Write as _;
            for unit in character.encode_utf16(&mut [0; 2]) {
                write!(ascii, "\\u{unit:04x}").expect("write to String");
            }
        }
    }
    let mut value = HeaderValue::from_str(&ascii)
        .map_err(|_| Refusal::not_covered("invalid Cosmos DB partition key header"))?;
    value.set_sensitive(true);
    Ok(value)
}

fn attribute_name(field: &str) -> bool {
    !field.is_empty()
        && field.len() <= 255
        && field
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn field_expr(field: &str) -> String {
    // Names have passed the simple identifier grammar in the projection.
    format!("c[\"{field}\"]")
}
