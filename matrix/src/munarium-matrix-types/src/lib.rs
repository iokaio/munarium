// SPDX-License-Identifier: Apache-2.0
//! `munarium-matrix-types` — the asset grammar, the vendored contract types,
//! and the REST DTOs. Pure serde; no I/O, no runtime.
//!
//! The split matters: [`assets`] is **strict** (`deny_unknown_fields`, because
//! a typo in a security key must fail) and [`contract`] is **tolerant** (an
//! unknown field from a newer peer is ignored, because that is what keeps a
//! minor contract bump additive).

#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]

pub mod assets;
pub mod contract;
pub mod document_sources;
pub mod dto;
pub mod validate;

pub use assets::{
    ClaimMappingDoc, DataSourceDoc, DataViewDoc, Metadata, MetricViewDoc, QueryContractDoc,
    QueryDocumentDoc, API_VERSION,
};
pub use contract::{
    ArtifactKind, EvidenceBlock, EvidenceManifest, ObservationBatch, QueryIntent, TypedValueDto,
};
pub use document_sources::DocumentSourceDoc;
pub use validate::{is_valid, Finding};

/// Any of the three asset kinds, sniffed by parsing rather than by grepping
/// the text for `kind:`. (The server's authoring work learned this the hard
/// way: substring sniffing misrouted a runbook that merely *mentioned*
/// `kind: Shape` in a comment.)
#[derive(Debug, Clone, PartialEq)]
pub enum Asset {
    DataSource(Box<DataSourceDoc>),
    DocumentSource(Box<DocumentSourceDoc>),
    QueryContract(Box<QueryContractDoc>),
    QueryDocument(Box<QueryDocumentDoc>),
    ClaimMapping(Box<ClaimMappingDoc>),
    MetricView(Box<MetricViewDoc>),
    DataView(Box<DataViewDoc>),
}

impl Asset {
    pub fn kind(&self) -> &'static str {
        match self {
            Asset::DataSource(_) => "DataSource",
            Asset::DocumentSource(_) => "DocumentSource",
            Asset::QueryContract(_) => "QueryContract",
            Asset::QueryDocument(_) => "QueryDocument",
            Asset::ClaimMapping(_) => "ClaimMapping",
            Asset::MetricView(_) => "MetricView",
            Asset::DataView(_) => "DataView",
        }
    }

    pub fn metadata(&self) -> &Metadata {
        match self {
            Asset::DataSource(d) => &d.metadata,
            Asset::DocumentSource(d) => &d.metadata,
            Asset::QueryContract(d) => &d.metadata,
            Asset::QueryDocument(d) => &d.metadata,
            Asset::ClaimMapping(d) => &d.metadata,
            Asset::MetricView(d) => &d.metadata,
            Asset::DataView(d) => &d.metadata,
        }
    }

    pub fn asset_ref(&self) -> String {
        self.metadata().asset_ref()
    }

    pub fn validate(&self) -> Vec<Finding> {
        match self {
            Asset::DataSource(d) => validate::validate_data_source(d),
            Asset::DocumentSource(d) => validate::validate_document_source(d),
            Asset::QueryContract(d) => validate::validate_query_contract(d),
            Asset::QueryDocument(d) => validate::validate_query_document(d),
            Asset::ClaimMapping(d) => validate::validate_claim_mapping(d),
            Asset::MetricView(d) => validate::validate_metric_view(d),
            Asset::DataView(d) => validate::validate_data_view(d),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("not valid YAML: {0}")]
    Yaml(#[from] serde_saphyr::Error),
    #[error("missing `kind`")]
    NoKind,
    #[error("unknown kind '{0}' (expected DataSource, DocumentSource, QueryContract, QueryDocument, ClaimMapping, MetricView or DataView)")]
    UnknownKind(String),
    #[error("DocumentSource did not parse")]
    DocumentSource,
    #[error("{kind} did not parse: {source}")]
    Typed {
        kind: String,
        #[source]
        source: serde_saphyr::Error,
    },
}

/// The one YAML entry point, configured as the Server tree's: merge keys
/// (`<<`) stay ordinary keys, as they were under serde_yaml 0.9, and errors
/// are plain one-line diagnostics without a source snippet.
fn from_yaml<T: serde::de::DeserializeOwned>(yaml: &str) -> Result<T, serde_saphyr::Error> {
    serde_saphyr::from_str_with_options(
        yaml,
        serde_saphyr::options! {
            merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
            with_snippet: false,
        },
    )
}

/// Parse one asset document, dispatching on its declared `kind`.
pub fn parse_asset(yaml: &str) -> Result<Asset, ParseError> {
    // One cheap pass to read the discriminator, then a typed parse. The cheap
    // pass is a real YAML parse, not a substring search.
    let probe: serde_json::Value = from_yaml(yaml)?;
    let kind = probe
        .get("kind")
        .and_then(|k| k.as_str())
        .ok_or(ParseError::NoKind)?
        .to_string();
    let typed = |e: serde_saphyr::Error| ParseError::Typed {
        kind: kind.clone(),
        source: e,
    };
    match kind.as_str() {
        "DataSource" => Ok(Asset::DataSource(Box::new(from_yaml(yaml).map_err(typed)?))),
        "DocumentSource" => Ok(Asset::DocumentSource(Box::new(
            from_yaml(yaml).map_err(|_| ParseError::DocumentSource)?,
        ))),
        "QueryContract" => Ok(Asset::QueryContract(Box::new(
            from_yaml(yaml).map_err(typed)?,
        ))),
        "QueryDocument" => Ok(Asset::QueryDocument(Box::new(
            from_yaml(yaml).map_err(typed)?,
        ))),
        "ClaimMapping" => Ok(Asset::ClaimMapping(Box::new(
            from_yaml(yaml).map_err(typed)?,
        ))),
        "MetricView" => Ok(Asset::MetricView(Box::new(from_yaml(yaml).map_err(typed)?))),
        "DataView" => Ok(Asset::DataView(Box::new(from_yaml(yaml).map_err(typed)?))),
        other => Err(ParseError::UnknownKind(other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// serde_yaml 0.9 treated `<<` as an ordinary key; the serde-saphyr
    /// configuration must keep that, or an asset's meaning changes silently.
    #[test]
    fn merge_keys_stay_ordinary_keys() {
        let v: serde_json::Value = from_yaml("a: &x { b: 1 }\nc:\n  <<: *x\n").unwrap();
        assert_eq!(v["c"], serde_json::json!({ "<<": { "b": 1 } }));
    }

    /// Diagnostics stay one plain line, without a source snippet.
    #[test]
    fn yaml_errors_are_single_line() {
        let err = parse_asset("kind: [unclosed").unwrap_err();
        assert!(matches!(err, ParseError::Yaml(_)), "{err:?}");
        assert!(!err.to_string().contains('\n'), "{err}");
    }

    const DATASOURCE: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: DataSource
metadata: { name: crm, version: 1 }
spec:
  adapter: postgres
  connection: { host: crm.internal.example.com, database: crm, sslmode: verify-full }
  credentialRef: matrix-crm
  egress: { allowHosts: [crm.internal.example.com] }
  role:
    mustBe: { readOnly: true, subjectToRowSecurity: true, notOwner: true }
  authorization:
    strategy: source_native
  limits: { maxRows: 10000, maxBytes: 8388608, statementTimeoutMs: 8000 }
  sync:
    mode: watermark
    watermark: { column: updated_at, inclusive: false, tieBreak: id }
    entity: { table: opportunities, key: [id] }
    projection: [id, name, stage, amount, region, updated_at]
"#;

    const CONTRACT: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: QueryContract
metadata: { name: open-pipeline-by-region, version: 2 }
spec:
  source: crm
  parameters:
    as_of: { type: date, required: true }
  statementByDialect:
    postgres: { inline: "SELECT region, SUM(amount) AS pipeline_amount FROM opportunities GROUP BY region" }
  reads:
    tables: [opportunities]
    columns: [region, amount]
  result:
    columns:
      region: { type: string, key: true }
      pipeline_amount: { type: decimal, scale: 2, unit: USD, additivity: additive }
    columnOrder: [region, pipeline_amount]
    orderBy: [region]
    derivations:
      total_pipeline: { op: sum, over: pipeline_amount }
  verifiedQuestions:
    - question: "pipeline by region as of 2026-06-30?"
      parameters: { as_of: "2026-06-30" }
      expect: { rows: 4 }
"#;

    const MAPPING: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: ClaimMapping
metadata: { name: captable-holdings, version: 1 }
spec:
  source: captable
  mode: shadow
  entity:
    table: holdings
    key: [holder_id, company_id]
    subjectTemplate: "shareholder.{holder_id}"
    scopeTemplate: "company.{company_id}.captable"
  properties:
    shares_outstanding: { column: shares, type: decimal, scale: 0 }
  temporal:
    validTime: { column: effective_date }
  changes:
    shares_outstanding: { onUpdate: update, onBackdated: requires_review }
"#;

    #[test]
    fn contract_history_is_optional_and_dialect_neutral() {
        let yaml = CONTRACT.replace(
            "  source: crm\n",
            "  source: crm\n  history: { preservesHistory: true, effectiveTimeFields: { opportunities: effective_at } }\n",
        );
        let Asset::QueryContract(contract) = parse_asset(&yaml).unwrap() else {
            panic!("expected query contract")
        };
        let history = contract.spec.history.unwrap();
        assert!(history.preserves_history);
        assert_eq!(
            history
                .effective_time_fields
                .get("opportunities")
                .map(String::as_str),
            Some("effective_at")
        );
        let bad = yaml.replace("preservesHistory", "preserveHistory");
        assert!(parse_asset(&bad).is_err());
        let old_field = yaml.replace(
            "effectiveTimeFields: { opportunities: effective_at }",
            "effectiveTimeField: effective_at",
        );
        assert!(parse_asset(&old_field).is_err());
        let native = CONTRACT.replace(
            "  source: crm\n",
            "  source: crm\n  history: { preservesHistory: true }\n",
        );
        let Asset::QueryContract(contract) = parse_asset(&native).unwrap() else {
            panic!("expected query contract")
        };
        assert!(contract
            .spec
            .history
            .unwrap()
            .effective_time_fields
            .is_empty());
        let Asset::QueryContract(contract) = parse_asset(CONTRACT).unwrap() else {
            panic!("expected query contract")
        };
        assert!(contract.spec.history.is_none());
    }

    #[test]
    fn the_three_kinds_parse_and_validate() {
        for (yaml, kind) in [
            (DATASOURCE, "DataSource"),
            (CONTRACT, "QueryContract"),
            (MAPPING, "ClaimMapping"),
        ] {
            let a = parse_asset(yaml).unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert_eq!(a.kind(), kind);
            let findings = a.validate();
            let errors: Vec<_> = findings.iter().filter(|f| validate::is_error(f)).collect();
            assert!(errors.is_empty(), "{kind} findings: {errors:?}");
        }
    }

    #[test]
    fn cosmos_reads_only_declared_source_properties() {
        let cosmos = CONTRACT.replace(
            "postgres: { inline: \"SELECT region, SUM(amount) AS pipeline_amount FROM opportunities GROUP BY region\" }",
            "cosmos: { inline: \"SELECT c.region, SUM(c.amount) AS pipeline_amount FROM opportunities c WHERE c.region = 'west' GROUP BY c.region\" }",
        );
        let valid = parse_asset(&cosmos).unwrap();
        let findings = valid.validate();
        assert!(!findings.iter().any(validate::is_error), "{findings:?}");

        // A result alias and a parameter name are not declarations to read
        // identically named source properties.
        for name in ["pipeline_amount", "as_of", "Region"] {
            let changed = cosmos.replace("SUM(c.amount)", &format!("SUM(c.{name})"));
            let findings = parse_asset(&changed).unwrap().validate();
            assert!(
                findings
                    .iter()
                    .any(|f| f.code == "contract.statement-not-compilable"),
                "{name}: {findings:?}"
            );
        }
    }

    #[test]
    fn dynamodb_contract_validation_checks_the_reviewed_statement() {
        let Asset::QueryContract(mut doc) = parse_asset(CONTRACT).unwrap() else {
            panic!("query contract fixture");
        };
        let statement = doc.spec.statement_by_dialect.remove("postgres").unwrap();
        doc.spec
            .statement_by_dialect
            .insert("dynamodb-partiql".into(), statement);
        doc.spec
            .statement_by_dialect
            .get_mut("dynamodb-partiql")
            .unwrap()
            .inline = Some("SELECT region FROM opportunities WHERE region = :as_of".into());
        let findings = validate::validate_query_contract(&doc);
        assert!(
            !findings
                .iter()
                .any(|f| f.code == "contract.statement-not-compilable"),
            "{findings:?}"
        );
        doc.spec.policy.denied_columns.push("region".into());
        let findings = validate::validate_query_contract(&doc);
        assert!(findings
            .iter()
            .any(|f| f.code == "contract.statement-not-compilable"));
        doc.spec.policy.denied_columns.clear();
        doc.spec.reads.tables.clear();
        let findings = validate::validate_query_contract(&doc);
        assert!(findings
            .iter()
            .any(|f| f.code == "contract.statement-not-compilable"));
    }

    #[test]
    fn kind_is_read_by_parsing_not_by_grepping() {
        // A description that MENTIONS another kind must not reroute the parse.
        let yaml = CONTRACT.replace(
            "  source: crm",
            "  source: crm\n  description: \"kind: DataSource is a different asset\"",
        );
        let a = parse_asset(&yaml).expect("parses");
        assert_eq!(a.kind(), "QueryContract");
    }

    #[test]
    fn an_unknown_field_is_an_error_not_a_shrug() {
        // The exact failure mode this rule exists for: a typo in a security key.
        let yaml = DATASOURCE.replace("subjectToRowSecurity", "subjectToRowSecurty");
        let err = parse_asset(&yaml).expect_err("must not parse");
        let msg = err.to_string();
        assert!(msg.contains("DataSource"), "{msg}");
    }

    #[test]
    fn asset_refs_are_name_at_version() {
        assert_eq!(
            parse_asset(CONTRACT).unwrap().asset_ref(),
            "open-pipeline-by-region@2"
        );
    }

    #[test]
    fn an_unknown_kind_is_named_in_the_error() {
        let err = parse_asset("kind: Runbook\napiVersion: x\n").expect_err("must fail");
        assert!(err.to_string().contains("Runbook"));
    }
}
