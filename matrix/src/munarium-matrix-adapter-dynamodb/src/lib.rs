// SPDX-License-Identifier: Apache-2.0
//! A read-only DynamoDB table adapter for the public SourceAdapter seam.

#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]

mod metadata;
mod partiql_execute;
pub mod partiql_pagination;
mod scan;
mod transport;
mod value;

pub use value::{partiql_parameter, Attribute, AttributeKind};

use async_trait::async_trait;
use munarium_matrix_adapter::{
    BoundParameters, Capabilities, ColumnShape, EffectiveIdentity, ExecutedResult, Limits,
    PostureCheck, ProbeResult, ReadMode, RecordBatch, Result, RolePosture, SchemaFingerprint,
    SourceAdapter, TableShape,
};
use munarium_matrix_core::{
    checkpoint::{Checkpoint, SyncMode},
    Refusal,
};
use munarium_matrix_types::{
    assets::{AdapterKind, AuthorizationStrategy, DataSourceDoc, EgressSpec, RoleRequirements},
    validate::{is_error, validate_data_source},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use transport::{Operation, Transport};

/// One declared table, read by one IAM identity. The host owns asset validation
/// and must bind the same key/projection to the Mode A renderer.
#[derive(Clone)]
pub struct DynamoConfig {
    pub source_id: String,
    pub region: String,
    pub table: String,
    pub key: Vec<String>,
    pub projection: Vec<Attribute>,
    pub consistent_read: bool,
    pub fips: bool,
    /// Optional loopback-only DynamoDB Local endpoint.
    pub emulator_endpoint: Option<String>,
    pub watermark_lookback_seconds: u32,
    pub allow_max_observed_watermark: bool,
    /// 1 for a sequential scan, 2 through 16 for parallel segments.
    pub segments: u8,
    pub egress: EgressSpec,
    pub role: RoleRequirements,
}

impl std::fmt::Debug for DynamoConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DynamoConfig")
            .field("source_id", &self.source_id)
            .field("region", &self.region)
            .field("table", &self.table)
            .field("emulator_configured", &self.emulator_endpoint.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Connection {
    region: String,
    attributes: Vec<Attribute>,
    #[serde(default)]
    consistent_read: bool,
    #[serde(default)]
    fips: bool,
    emulator_endpoint: Option<String>,
    watermark_lookback_seconds: Option<u32>,
    #[serde(default)]
    allow_max_observed_watermark: bool,
    segments: Option<u8>,
}

impl DynamoConfig {
    pub fn from_data_source(doc: &DataSourceDoc) -> Result<Self> {
        let spec = &doc.spec;
        if spec.adapter != AdapterKind::Dynamodb || validate_data_source(doc).iter().any(is_error) {
            return Err(Refusal::not_covered(
                "invalid DynamoDB DataSource declaration",
            ));
        }
        if spec.credential_ref.is_some()
            || spec.authorization.strategy != AuthorizationStrategy::SourceNative
            || spec.authorization.classes.len() > 1
            || spec
                .authorization
                .classes
                .iter()
                .any(|class| class.credential_ref.is_some())
        {
            return Err(Refusal::policy_delegation_unavailable(
                "DynamoDB uses one ambient AWS identity and at most one class without a class credential",
            ));
        }
        Self::decode_data_source(doc)
    }

    /// Read a source declaration for Mode B under one explicitly named class.
    /// The class must carry the same credential reference selected by the caller.
    pub fn from_data_source_for_class(
        doc: &DataSourceDoc,
        class: &str,
        credential_ref: &str,
    ) -> Result<Self> {
        let spec = &doc.spec;
        if spec.adapter != AdapterKind::Dynamodb || validate_data_source(doc).iter().any(is_error) {
            return Err(Refusal::not_covered(
                "invalid DynamoDB DataSource declaration",
            ));
        }
        let mut matching = spec
            .authorization
            .classes
            .iter()
            .filter(|candidate| candidate.name == class);
        let selected = matching.next();
        if class.trim().is_empty()
            || credential_ref.trim().is_empty()
            || !matches!(
                spec.authorization.strategy,
                AuthorizationStrategy::PerClassPrincipals | AuthorizationStrategy::SourceNative
            )
            || selected.and_then(|candidate| candidate.credential_ref.as_deref())
                != Some(credential_ref)
            || matching.next().is_some()
        {
            return Err(Refusal::policy_delegation_unavailable(
                "DynamoDB class credential is not declared by the source",
            ));
        }
        Self::decode_data_source(doc)
    }

    fn decode_data_source(doc: &DataSourceDoc) -> Result<Self> {
        let spec = &doc.spec;
        let sync = spec.sync.as_ref().ok_or_else(|| {
            Refusal::not_covered("DynamoDB needs a snapshot or watermark sync declaration")
        })?;
        let connection: Connection = serde_json::from_value(serde_json::Value::Object(
            spec.connection.clone(),
        ))
        .map_err(|_| {
            Refusal::not_covered("invalid DynamoDB connection settings or typed attributes")
        })?;
        if connection
            .attributes
            .iter()
            .map(|attribute| &attribute.column.name)
            .ne(&sync.projection)
        {
            return Err(Refusal::not_covered(
                "DynamoDB connection.attributes must follow the exact order of sync.projection",
            ));
        }
        Ok(Self {
            source_id: doc.metadata.name.clone(),
            region: connection.region,
            table: sync.entity.table.clone(),
            key: sync.entity.key.clone(),
            projection: connection.attributes,
            consistent_read: connection.consistent_read,
            fips: connection.fips,
            emulator_endpoint: connection.emulator_endpoint,
            watermark_lookback_seconds: connection.watermark_lookback_seconds.unwrap_or(300),
            allow_max_observed_watermark: connection.allow_max_observed_watermark,
            segments: connection.segments.unwrap_or(1),
            egress: spec.egress.clone(),
            role: spec.role.must_be.clone(),
        })
    }
}

pub struct DynamoAdapter {
    config: DynamoConfig,
    transport: Arc<Transport>,
    class_binding: Option<ClassBinding>,
    fingerprint: SchemaFingerprint,
    table: Arc<Mutex<Option<Arc<Table>>>>,
    projection_expression: String,
}

struct ClassBinding {
    class: String,
    credential_ref: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Description {
    table: Option<Table>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Table {
    table_name: Option<String>,
    table_arn: Option<String>,
    table_status: Option<String>,
    table_id: Option<String>,
    creation_date_time: Option<serde_json::Number>,
    #[serde(default)]
    key_schema: Vec<KeyAttribute>,
    #[serde(default)]
    attribute_definitions: Vec<AttributeDefinition>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct KeyAttribute {
    attribute_name: String,
    key_type: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct AttributeDefinition {
    attribute_name: String,
    attribute_type: String,
}

impl DynamoAdapter {
    pub fn new(config: DynamoConfig) -> Result<Self> {
        let transport = if let Some(endpoint) = &config.emulator_endpoint {
            if config.fips {
                return Err(Refusal::not_covered(
                    "DynamoDB Local cannot use the AWS FIPS endpoint",
                ));
            }
            Transport::emulator(&config.region, endpoint, &config.egress)?
        } else {
            Transport::aws(&config.region, config.fips, &config.egress)?
        };
        Self::with_transport(config, transport)
    }

    /// Open an isolated Mode B client for one class and its resolved secret.
    /// The secret is JSON containing `accessKeyId`, `secretAccessKey`, and an
    /// optional `sessionToken`. The JSON document is not retained or logged;
    /// the client holds the parsed credentials for its lifetime.
    /// The host must resolve the selected class's reference and build the
    /// configuration with [`DynamoConfig::from_data_source_for_class`].
    pub fn new_for_class(
        config: DynamoConfig,
        class: &str,
        credential_ref: &str,
        resolved_secret: &str,
    ) -> Result<Self> {
        if class.trim().is_empty() || credential_ref.trim().is_empty() {
            return Err(Refusal::policy_delegation_unavailable(
                "DynamoDB class execution requires a class and credential reference",
            ));
        }
        let transport = Transport::for_class(
            &config.region,
            config.fips,
            config.emulator_endpoint.as_deref(),
            &config.egress,
            resolved_secret,
        )?;
        let mut adapter = Self::with_transport(config, transport)?;
        adapter.class_binding = Some(ClassBinding {
            class: class.into(),
            credential_ref: credential_ref.into(),
        });
        Ok(adapter)
    }

    fn with_transport(mut config: DynamoConfig, transport: Transport) -> Result<Self> {
        if config.source_id.is_empty()
            || table_name(&config.table, &config.region).is_none()
            || !(1..=16).contains(&config.segments)
            || config.projection.is_empty()
            || !(1..=2).contains(&config.key.len())
        {
            return Err(Refusal::not_covered(
                "invalid DynamoDB table, projection, key, or segment declaration",
            ));
        }
        let projection_expression = (0..config.projection.len())
            .map(|index| format!("#p{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        if projection_expression.len() > 4096 {
            return Err(Refusal::not_covered(
                "DynamoDB ProjectionExpression exceeds 4 KB",
            ));
        }
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for attr in &config.projection {
            if !attr.valid() || !names.insert(&attr.column.name) || !ids.insert(&attr.column.id) {
                return Err(Refusal::not_covered(format!(
                    "invalid or repeated DynamoDB projection attribute '{}'",
                    attr.column.name
                )));
            }
        }
        if config.key.iter().collect::<BTreeSet<_>>().len() != config.key.len()
            || config.key.iter().any(|key| {
                !config.projection.iter().any(|attr| {
                    attr.column.name == *key
                        && !attr.column.nullable
                        && matches!(
                            attr.kind,
                            AttributeKind::S | AttributeKind::N | AttributeKind::B
                        )
                })
            })
        {
            return Err(Refusal::result_not_identifiable(
                "declare every DynamoDB key attribute as a distinct, non-null S, N, or B projection",
            ));
        }
        for attribute in &mut config.projection {
            attribute.column.key = config.key.contains(&attribute.column.name);
        }
        let shape = TableShape {
            name: config.table.clone(),
            row_security_enabled: false,
            columns: config
                .projection
                .iter()
                .map(|attr| ColumnShape {
                    name: attr.column.name.clone(),
                    source_type: attr.kind.tag().into(),
                    logical_type: Some(attr.column.ty),
                    nullable: attr.column.nullable,
                })
                .collect(),
        };
        // Include all the declared types, scale, key order and projection
        // order, including properties that ColumnShape alone cannot express.
        let declaration = serde_json::to_vec(&(&config.table, &config.key, &config.projection))
            .map_err(|_| Refusal::not_covered("cannot encode the declared DynamoDB projection"))?;
        let fingerprint = SchemaFingerprint {
            fingerprint: format!("sha256:{}", hex::encode(Sha256::digest(declaration))),
            tables: vec![shape],
        };
        Ok(Self {
            config,
            transport: Arc::new(transport),
            class_binding: None,
            fingerprint,
            table: Arc::new(Mutex::new(None)),
            projection_expression,
        })
    }

    fn posture(&self) -> RolePosture {
        let role = &self.config.role;
        let iam_detail = "DescribeTable cannot verify the effective IAM permissions. Provision a table-scoped Scan and DescribeTable role.";
        RolePosture {
            principal: self.transport.principal().into(),
            checks: vec![
                PostureCheck::new("read_only", role.read_only, false).with_detail(iam_detail),
                PostureCheck::new("not_owner", role.not_owner, false).with_detail(iam_detail),
                PostureCheck::new(
                    "subject_to_row_security",
                    role.subject_to_row_security,
                    false,
                )
                .with_detail("DynamoDB Scan cannot prove row-level authorization."),
            ],
        }
    }

    fn require_posture(&self) -> Result<RolePosture> {
        let posture = self.posture();
        if posture.ok() {
            Ok(posture)
        } else {
            Err(Refusal::policy_denied(
                "DynamoDB Scan cannot prove the required IAM or row-security posture",
            ))
        }
    }

    async fn describe(&self) -> Result<Arc<Table>> {
        let mut cached = self.table.lock().await;
        if let Some(table) = cached.as_ref() {
            return Ok(table.clone());
        }
        let table = Arc::new(self.fetch_table().await?);
        *cached = Some(table.clone());
        Ok(table)
    }

    async fn fetch_table(&self) -> Result<Table> {
        let credentials = self.transport.credentials().await?;
        let (description, _) = self
            .transport
            .call::<Description>(
                Operation::Describe,
                &serde_json::json!({"TableName": self.config.table}),
                &credentials,
                512 * 1024,
            )
            .await?;
        let table = description.table.ok_or_else(|| {
            Refusal::result_not_identifiable("DynamoDB DescribeTable omitted the table description")
        })?;
        let mut keys = table.key_schema.iter().collect::<Vec<_>>();
        keys.sort_by_key(|item| item.key_type.as_str());
        if !matches!(table.table_status.as_deref(), Some("ACTIVE" | "UPDATING")) {
            return Err(Refusal::not_covered(format!(
                "DynamoDB table '{}' must be ACTIVE or UPDATING",
                self.config.table
            )));
        }
        if (self.config.table.starts_with("arn:")
            && table
                .table_arn
                .as_ref()
                .is_some_and(|arn| arn != &self.config.table))
            || table.table_name.as_ref().is_some_and(|name| {
                Some(name.as_str()) != table_name(&self.config.table, &self.config.region)
            })
            || keys.len() != self.config.key.len()
            || !keys
                .iter()
                .zip(&self.config.key)
                .zip(["HASH", "RANGE"])
                .all(|((actual, expected), kind)| {
                    actual.attribute_name == *expected && actual.key_type == kind
                })
        {
            return Err(Refusal::result_not_identifiable(
                "the declared DynamoDB key must match DescribeTable in partition/sort order",
            ));
        }
        for key in &self.config.key {
            let attribute = self
                .config
                .projection
                .iter()
                .find(|attr| attr.column.name == *key)
                .expect("validated key projection");
            if !table.attribute_definitions.iter().any(|definition| {
                definition.attribute_name == *key
                    && definition.attribute_type == attribute.kind.tag()
            }) {
                return Err(Refusal::schema_drift(format!(
                    "DynamoDB key attribute '{key}' differs from the declared type"
                )));
            }
        }
        Ok(table)
    }
}

fn table_name<'a>(table: &'a str, region: &str) -> Option<&'a str> {
    let name = if table.starts_with("arn:") {
        let mut fields = table.splitn(6, ':');
        let partition = if region.starts_with("cn-") {
            "aws-cn"
        } else if region.starts_with("us-gov-") {
            "aws-us-gov"
        } else {
            "aws"
        };
        if fields.next()? != "arn"
            || fields.next()? != partition
            || fields.next()? != "dynamodb"
            || fields.next()? != region
        {
            return None;
        }
        let account = fields.next()?;
        if account.len() != 12 || !account.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        fields.next()?.strip_prefix("table/")?
    } else {
        table
    };
    ((3..=255).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)))
    .then_some(name)
}

#[async_trait]
impl SourceAdapter for DynamoAdapter {
    fn kind(&self) -> &'static str {
        "dynamodb"
    }

    fn adapter_version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            sync_modes: vec![SyncMode::Snapshot, SyncMode::Watermark],
            policy_strategies: vec![],
            query_contracts: true,
            dialect: Some("dynamodb-partiql".into()),
            ..Capabilities::minimal("sealed_result")
        }
    }

    async fn probe(&self) -> Result<ProbeResult> {
        let started = Instant::now();
        self.introspect().await?;
        Ok(ProbeResult {
            reachable: true,
            latency_ms: Some(started.elapsed().as_millis() as u64),
            detail: None,
        })
    }

    async fn introspect(&self) -> Result<(RolePosture, SchemaFingerprint)> {
        let posture = self.require_posture()?;
        tokio::time::timeout(Duration::from_secs(15), self.describe())
            .await
            .map_err(|_| Refusal::deadline_exceeded("DynamoDB DescribeTable timed out"))??;
        Ok((posture, self.fingerprint.clone()))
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
        self.require_posture()?;
        if self.class_binding.is_some() || identity.credential_ref.is_some() {
            return Err(Refusal::policy_delegation_unavailable(
                "DynamoDB Scan requires its source-native identity",
            ));
        }
        if entity != self.config.table
            || projection.iter().map(String::as_str).ne(self
                .config
                .projection
                .iter()
                .map(|attr| attr.column.name.as_str()))
        {
            return Err(Refusal::not_covered(
                "DynamoDB Scan requires the configured table and its exact declared projection",
            ));
        }
        if limits.max_rows == 0 || limits.max_bytes == 0 || limits.timeout_ms == 0 {
            return Err(Refusal::not_covered(
                "DynamoDB Scan needs positive batch limits",
            ));
        }
        tokio::time::timeout(
            Duration::from_millis(limits.timeout_ms),
            self.scan(checkpoint, read, limits),
        )
        .await
        .map_err(|_| Refusal::deadline_exceeded("DynamoDB Scan exceeded the batch deadline"))?
    }

    async fn execute(
        &self,
        _: &str,
        _: &BoundParameters,
        _: &EffectiveIdentity,
        _: Limits,
    ) -> Result<ExecutedResult> {
        Err(Refusal::not_covered(
            "DynamoDB PartiQL execution requires a declared result schema",
        ))
    }

    async fn execute_with_schema(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        identity: &EffectiveIdentity,
        limits: Limits,
        schema: &munarium_matrix_core::ResultSchema,
    ) -> Result<ExecutedResult> {
        self.require_posture()?;
        match (&self.class_binding, &identity.credential_ref) {
            (None, None) => {}
            (Some(binding), Some(reference))
                if identity.class.as_deref() == Some(binding.class.as_str())
                    && reference == &binding.credential_ref => {}
            _ => {
                return Err(Refusal::policy_delegation_unavailable(
                    "DynamoDB query identity does not match its class-bound client",
                ));
            }
        }
        tokio::time::timeout(
            Duration::from_millis(limits.timeout_ms),
            self.execute_partiql(statement, parameters, limits, schema),
        )
        .await
        .map_err(|_| Refusal::deadline_exceeded("DynamoDB query exceeded its deadline"))?
    }
}

#[cfg(test)]
mod tests;
