// SPDX-License-Identifier: Apache-2.0
//! Schema-aware execution of reviewed Cosmos query contracts.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::Utc;
use munarium_matrix_adapter::{BoundParameters, ExecutedResult, Limits, Result};
use munarium_matrix_core::{
    AuthorizationClass, Column, ColumnType, Refusal, ResultSchema, Row, TypedResult, Value,
};
use serde::{de::MapAccess, Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::transport::{Parameter, Query};
use crate::{projection, CosmosAdapter, QueryConsistency};

#[derive(Deserialize)]
struct QueryDocuments {
    #[serde(rename = "Documents")]
    rows: Vec<QueryDocument>,
}

struct QueryDocument(HashMap<String, Box<RawValue>>);

impl<'de> Deserialize<'de> for QueryDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = QueryDocument;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a result object with unique properties")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                let mut values = HashMap::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if values.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate result property"));
                    }
                }
                Ok(QueryDocument(values))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

impl CosmosAdapter {
    pub(crate) async fn execute_query(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        limits: Limits,
        schema: &ResultSchema,
    ) -> Result<ExecutedResult> {
        if limits.max_rows == 0 || limits.max_bytes == 0 {
            return Err(Refusal::result_too_large(
                "Cosmos DB query needs positive row and byte limits",
            ));
        }
        schema
            .validate()
            .map_err(|e| Refusal::not_covered(e.to_string()))?;
        for column in &schema.columns {
            match column.ty {
                ColumnType::Bool | ColumnType::Int64 | ColumnType::Float64 | ColumnType::String => {
                }
                ColumnType::Decimal if column.scale.is_some_and(|s| s <= 28) => {}
                ColumnType::Date | ColumnType::TimestampTz | ColumnType::TimestampNaive => {}
                _ => {
                    return Err(Refusal::not_covered(
                        "Cosmos result contains an unsupported declared type or decimal scale",
                    ))
                }
            }
        }
        let names: Vec<String> = parameters.index.keys().cloned().collect();
        let columns: Vec<String> = self.columns.iter().map(|c| c.name.clone()).collect();
        munarium_matrix_core::compile::cosmos::validate_bound(
            statement,
            &self.entity,
            &columns,
            &names,
        )?;
        let bound = names
            .iter()
            .map(|name| {
                let value = parameters
                    .get(name)
                    .ok_or_else(|| Refusal::not_covered("Cosmos parameter has no bound value"))?;
                Ok(Parameter {
                    name: format!("@{name}"),
                    value: parameter_value(value)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut query = Query {
            query: statement.into(),
            parameters: bound,
            composite_index: None,
            consistency: Some(match self.query_consistency {
                QueryConsistency::Session => "Session",
                QueryConsistency::Strong => "Strong",
            }),
            optimistic_direct: false,
        };
        let started_at = Utc::now();
        let auth = self
            .transport
            .auth
            .authorize(&self.transport.client)
            .await?;
        let paths = self.partition_paths(&auth).await?;
        if self
            .partition_arity
            .is_some_and(|arity| arity != paths.len())
        {
            return Err(Refusal::not_covered(
                "Cosmos DB partitionKey must supply every component of one logical partition",
            ));
        }
        let partition_columns: Vec<String> = paths
            .iter()
            .filter_map(|path| {
                path.strip_prefix('/')
                    .filter(|field| crate::attribute_name(field))
                    .map(str::to_owned)
            })
            .collect();
        let complete_definition = partition_columns.len() == paths.len();
        let aggregate = munarium_matrix_core::compile::cosmos::validate_bound_partition(
            statement,
            &self.entity,
            &columns,
            &names,
            if complete_definition {
                &partition_columns
            } else {
                &[]
            },
            self.partition_arity.is_some(),
        )?;
        // The SDK's single-partition direct-execution path falls back when the
        // backend returns continuation state. Matrix refuses instead.
        // https://github.com/Azure/azure-cosmos-dotnet-v3/blob/1f45816c77c17b65e5750fe450be7f52d6bccf73/Microsoft.Azure.Cosmos/src/Query/Core/Pipeline/OptimisticDirectExecution/OptimisticDirectExecutionQueryPipelineStage.cs
        query.optimistic_direct = aggregate;
        let mut rows = Vec::new();
        let mut remaining_bytes = limits.max_bytes;
        let mut continuation = None;
        let mut session = None;
        let mut continuations = HashSet::new();
        loop {
            let remaining_rows = limits.max_rows.saturating_sub(rows.len() as u64);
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
            if self.query_consistency == QueryConsistency::Session && page.session.is_none() {
                return Err(Refusal::partial_result(
                    "Cosmos DB did not return a session token for the query page",
                ));
            }
            if aggregate && (page.continuation.is_some() || page.requires_distribution) {
                return Err(Refusal::result_truncated(
                    "Cosmos aggregate requires additional query execution",
                ));
            }
            remaining_bytes -= page.bytes.len() as u64;
            let docs: QueryDocuments = serde_json::from_slice(&page.bytes).map_err(|_| {
                Refusal::source_unavailable("Cosmos DB returned a malformed query page")
            })?;
            if docs.rows.len() as u64 > remaining_rows {
                return Err(Refusal::result_too_large("Cosmos DB query exceeds maxRows"));
            }
            for QueryDocument(document) in docs.rows {
                if document.len() != schema.columns.len()
                    || document
                        .keys()
                        .any(|name| !schema.columns.iter().any(|column| &column.name == name))
                {
                    return Err(Refusal::schema_drift(
                        "Cosmos DB query returned a different result projection",
                    ));
                }
                let cells = schema
                    .columns
                    .iter()
                    .map(|column| {
                        decode_result(document.get(&column.name).map(Box::as_ref), column)
                    })
                    .collect::<Result<Vec<_>>>()?;
                rows.push(Row::new(cells));
            }
            let Some(next) = page.continuation else {
                break;
            };
            if !continuations.insert(next.clone()) {
                return Err(Refusal::partial_result(
                    "Cosmos DB repeated a continuation token",
                ));
            }
            continuation = Some(next);
            if self.query_consistency == QueryConsistency::Session {
                session = page.session.or(session);
            }
        }
        Ok(ExecutedResult {
            result: TypedResult {
                schema: schema.clone(),
                rows,
                truncated: false,
                denied_columns: vec![],
                authorization_class: AuthorizationClass::default(),
            },
            snapshot_marker: None,
            isolation: Some(
                match self.query_consistency {
                    QueryConsistency::Session => "session requested; session token carried across pages only; no cross-request read-your-writes; no snapshot isolation",
                    QueryConsistency::Strong => "strong consistency requested; no snapshot isolation",
                }
                .into(),
            ),
            engine: Some("Azure Cosmos DB for NoSQL".into()),
            statement_id: None,
            started_at,
            ended_at: Utc::now(),
        })
    }
}

fn parameter_value(value: &Value) -> Result<serde_json::Value> {
    Ok(match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(v) => (*v).into(),
        Value::Int64(v) if v.unsigned_abs() < (1 << 53) => (*v).into(),
        Value::Float64(v) => serde_json::Number::from_f64(*v)
            .ok_or_else(|| Refusal::not_covered("Cosmos parameter must be finite"))?
            .into(),
        Value::Decimal { value, .. } => {
            let number = serde_json::Number::from_str(&value.to_string()).map_err(|_| {
                Refusal::not_covered("Cosmos decimal parameter is outside JSON numeric range")
            })?;
            let text = number.to_string();
            let roundtrip = rust_decimal::Decimal::from_str(&text)
                .or_else(|_| rust_decimal::Decimal::from_scientific(&text))
                .map_err(|_| {
                    Refusal::not_covered("Cosmos decimal parameter is outside exact range")
                })?;
            if roundtrip != *value {
                return Err(Refusal::not_covered(
                    "Cosmos decimal parameter cannot be represented without loss",
                ));
            }
            number.into()
        }
        Value::String(v) => v.clone().into(),
        Value::Date(_) | Value::TimestampTz(_) | Value::TimestampNaive(_) | Value::Uuid(_) => {
            value.canonical_text().expect("non-null typed value").into()
        }
        _ => {
            return Err(Refusal::not_covered(
                "Cosmos parameter type is not supported",
            ))
        }
    })
}

fn decode_result(raw: Option<&RawValue>, column: &Column) -> Result<Value> {
    if matches!(
        column.ty,
        ColumnType::Date | ColumnType::TimestampTz | ColumnType::TimestampNaive
    ) {
        let raw = raw.ok_or_else(|| {
            Refusal::schema_drift(format!("Cosmos result '{}' is missing", column.name))
        })?;
        if raw.get() == "null" && column.nullable {
            return Ok(Value::Null);
        }
        let text: String = serde_json::from_str(raw.get()).map_err(|_| {
            Refusal::schema_drift(format!("Cosmos result '{}' is not a string", column.name))
        })?;
        let bad = || {
            Refusal::schema_drift(format!(
                "Cosmos result '{}' has an invalid temporal value",
                column.name
            ))
        };
        return match column.ty {
            ColumnType::Date => chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d")
                .map(Value::Date)
                .map_err(|_| bad()),
            ColumnType::TimestampTz => chrono::DateTime::parse_from_rfc3339(&text)
                .map(|v| Value::TimestampTz(v.with_timezone(&Utc)))
                .map_err(|_| bad()),
            ColumnType::TimestampNaive => {
                chrono::NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f")
                    .map(Value::TimestampNaive)
                    .map_err(|_| bad())
            }
            _ => unreachable!(),
        };
    }
    projection::decode(raw, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_parameters_refuse_loss_or_non_finite_values() {
        assert_eq!(parameter_value(&Value::Int64(42)).unwrap(), 42);
        assert!(parameter_value(&Value::Int64(1 << 53)).is_err());
        assert!(parameter_value(&Value::Float64(f64::NAN)).is_err());
        let exact = rust_decimal::Decimal::from_str("0.125").unwrap();
        assert_eq!(
            parameter_value(&Value::Decimal {
                value: exact,
                scale: 3
            })
            .unwrap(),
            serde_json::json!(0.125)
        );
        let precise = rust_decimal::Decimal::from_str("0.1234567890123456789012345678").unwrap();
        assert!(parameter_value(&Value::Decimal {
            value: precise,
            scale: 28
        })
        .is_err());
    }
}
