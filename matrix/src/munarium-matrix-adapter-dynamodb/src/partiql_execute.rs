// SPDX-License-Identifier: Apache-2.0
//! DynamoDB PartiQL execution, bounded per evaluated item and response byte.

use std::collections::BTreeSet;

use crate::{partiql_pagination::Pagination, transport::Operation, value::Item, DynamoAdapter};
use munarium_matrix_adapter::{BoundParameters, ExecutedResult, Limits, Result};
use munarium_matrix_core::{AuthorizationClass, Refusal, ResultSchema, Row, TypedResult};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Page {
    items: Vec<Item>,
    next_token: Option<String>,
    last_evaluated_key: Option<Item>,
}

impl DynamoAdapter {
    /// Check the compiled form against the configured source again before I/O.
    fn check_partiql(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        schema: &ResultSchema,
    ) -> Result<()> {
        let attributes = self
            .config
            .projection
            .iter()
            .map(|a| a.column.name.clone())
            .collect::<BTreeSet<_>>();
        let mut named = String::new();
        let mut names = BTreeSet::new();
        let mut count = 0;
        for c in statement.chars() {
            match c {
                '"' => {}
                '?' => {
                    let name = format!("p{count}");
                    named.push(':');
                    named.push_str(&name);
                    names.insert(name);
                    count += 1;
                }
                _ => named.push(c),
            }
        }
        if count != parameters.positional.len() {
            return Err(Refusal::not_covered(
                "DynamoDB placeholder count differs from the parameter count",
            ));
        }
        let denied = BTreeSet::new();
        let scope = munarium_matrix_core::partiql::Scope {
            table: &self.config.table,
            attributes: &attributes,
            denied: &denied,
            parameters: &names,
            partition_key: &self.config.key[0],
            allow_scan: true,
        };
        let compiled = munarium_matrix_core::partiql::compile(&named, &scope)?;
        if compiled.sql != statement {
            return Err(Refusal::not_covered(
                "DynamoDB requires a verified canonical PartiQL statement",
            ));
        }
        let names = schema
            .columns
            .iter()
            .map(|c| format!("\"{}\"", c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let query = statement
            .strip_prefix(munarium_matrix_core::partiql::ALLOW_SCAN_ANNOTATION)
            .unwrap_or(statement);
        if !query.starts_with(&format!("SELECT {names} FROM ")) {
            return Err(Refusal::schema_drift(
                "DynamoDB query projection differs from its declared result",
            ));
        }
        for column in &schema.columns {
            let source = self
                .config
                .projection
                .iter()
                .find(|a| a.column.name == column.name)
                .ok_or_else(|| {
                    Refusal::schema_drift(
                        "DynamoDB result column is not in the declared source projection",
                    )
                })?;
            if source.column.ty != column.ty
                || source.column.scale != column.scale
                || source.column.element_type != column.element_type
                || (source.column.nullable && !column.nullable)
            {
                return Err(Refusal::schema_drift(format!(
                    "DynamoDB declared type differs for '{}'",
                    column.name
                )));
            }
        }
        Ok(())
    }

    pub(crate) async fn execute_partiql(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        limits: Limits,
        schema: &ResultSchema,
    ) -> Result<ExecutedResult> {
        self.check_partiql(statement, parameters, schema)?;
        let mut pages = Pagination::new(limits.max_rows, limits.max_bytes)?;
        let started_at = chrono::Utc::now();
        self.describe().await?;
        let credentials = self.transport.credentials().await?;
        let values = parameters
            .positional
            .iter()
            .map(crate::partiql_parameter)
            .collect::<Result<Vec<_>>>()?;
        let query = statement
            .strip_prefix(munarium_matrix_core::partiql::ALLOW_SCAN_ANNOTATION)
            .unwrap_or(statement);
        let mut request =
            json!({"Statement": query, "ConsistentRead": self.config.consistent_read, "Limit": 1});
        if !values.is_empty() {
            request["Parameters"] = json!(values);
        }
        let mut rows = Vec::new();
        loop {
            if let Some(token) = pages.next_request()? {
                request["NextToken"] = json!(token);
            }
            let (page, bytes): (Page, usize) = self
                .transport
                .call(
                    Operation::ExecuteStatement,
                    &request,
                    &credentials,
                    usize::try_from(limits.max_bytes).unwrap_or(usize::MAX),
                )
                .await?;
            let done = pages.accept_page(
                page.items.len(),
                bytes,
                page.next_token,
                page.last_evaluated_key
                    .as_ref()
                    .is_some_and(|key| !key.is_empty()),
            )?;
            for item in page.items {
                let cells = schema
                    .columns
                    .iter()
                    .map(|column| {
                        self.config
                            .projection
                            .iter()
                            .find(|a| a.column.name == column.name)
                            .expect("validated projection")
                            .decode(&item)
                    })
                    .collect::<Result<Vec<_>>>()?;
                rows.push(Row::new(cells));
            }
            if done {
                break;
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
                if self.config.consistent_read {
                    "strongly consistent item reads; no snapshot isolation"
                } else {
                    "eventually consistent item reads; no snapshot isolation"
                }
                .into(),
            ),
            engine: Some("DynamoDB PartiQL".into()),
            statement_id: None,
            started_at,
            ended_at: chrono::Utc::now(),
        })
    }
}
