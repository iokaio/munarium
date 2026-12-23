// SPDX-License-Identifier: Apache-2.0
use munarium_matrix_types::dto::IntrospectResponse;
use munarium_matrix_types::validate::Finding;
use serde_json::{json, Value};
use serde_saphyr::Spanned;
use std::fmt::Write;

/// Seed the source allowlist from introspection. The author supplies the
/// statement, parameters, result schema and verified questions.
pub(crate) fn seed_contract(report: &IntrospectResponse) -> String {
    let mut yaml = String::from(
        "apiVersion: munarium.ioka.io/v1\nkind: QueryContract\nmetadata:\n  name: change-me\n  version: 1\nspec:\n",
    );
    writeln!(yaml, "  source: {}", json!(report.source)).unwrap();
    yaml.push_str(
        "  description: >-\n    CHANGE-ME: what this answers, and what its words mean.\n  parameters: {}\n",
    );
    yaml.push_str("  statementByDialect: {}\n    # CHANGE-ME: one SELECT per dialect, :named parameters only.\n");
    let tables: Vec<_> = report.tables.iter().map(|table| &table.name).collect();
    writeln!(yaml, "  reads:\n    tables: {}", json!(tables)).unwrap();
    let mut columns = String::new();
    let mut has_columns = false;
    for table in &report.tables {
        for column in &table.columns {
            let name = format!(
                "{}.{}",
                table.name.escape_debug(),
                column.name.escape_debug()
            );
            match &column.logical_type {
                None => writeln!(
                    columns,
                    "      # {name} — source type {} maps to no canon@1 type; it cannot be read",
                    column.source_type.escape_debug()
                ),
                Some(logical_type) => {
                    has_columns = true;
                    writeln!(
                        columns,
                        "      - {}  # {name} {}",
                        json!(column.name),
                        logical_type.escape_debug()
                    )
                }
            }
            .unwrap();
        }
    }
    yaml.push_str(if has_columns {
        "    columns:\n"
    } else {
        "    columns: []\n"
    });
    yaml.push_str(&columns);
    yaml.push_str("  result:\n    columns: {}\n    columnOrder: []\n    orderBy: []\n");
    yaml.push_str("  policy:\n    authorization: source_native\n");
    yaml
}

/// Resolve the two authoring findings to their YAML values. The parser
/// handles inline mappings, quoted keys and aliases, so comments and example
/// text cannot be mistaken for a field.
pub(crate) fn locate_contract_findings(yaml: &str, findings: &mut [Finding]) {
    if !findings.iter().any(|f| {
        matches!(
            f.code.as_str(),
            "contract.no-statement" | "result.not-identifiable"
        )
    }) {
        return;
    }
    #[derive(serde::Deserialize)]
    struct Document {
        spec: Spec,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Spec {
        statement_by_dialect: Option<Spanned<Value>>,
        result: ResultFields,
    }
    #[derive(serde::Deserialize)]
    struct ResultFields {
        columns: Spanned<Value>,
    }
    let Ok(doc) = serde_saphyr::from_str_with_options::<Document>(
        yaml,
        serde_saphyr::options! {
            merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
            with_snippet: false,
        },
    ) else {
        return;
    };
    for finding in findings {
        finding.line = match finding.code.as_str() {
            "contract.no-statement" => doc
                .spec
                .statement_by_dialect
                .as_ref()
                .map(|s| s.referenced.line()),
            "result.not-identifiable"
                if doc
                    .spec
                    .result
                    .columns
                    .value
                    .as_object()
                    .is_some_and(|c| c.is_empty()) =>
            {
                Some(doc.spec.result.columns.referenced.line())
            }
            _ => continue,
        }
        .filter(|&line| line > 0);
    }
}
