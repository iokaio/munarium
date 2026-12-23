// SPDX-License-Identifier: Apache-2.0
//! Prepare a query-document section for the ordinary Mode B execution path.

use munarium_matrix_core::{ColumnType, Refusal};
use munarium_matrix_types::assets::{
    QueryDocumentBinding, QueryDocumentDoc, QueryDocumentSectionSpec,
};
use munarium_matrix_types::contract::{
    AuthorizationSnapshot, IntentKind, IntentLimits, QueryIntent, SealPolicy, TypedValueDto,
};
use munarium_matrix_types::QueryContractDoc;
use std::collections::BTreeMap;

/// Resolve exactly the named class; a source-native fallback is not an
/// explicit declaration and must never authorize document publication.
pub fn select_source_class(
    authorization: &munarium_matrix_types::assets::AuthorizationSpec,
    name: &str,
    document: &munarium_matrix_types::assets::QueryDocumentClass,
    session: &AuthorizationSnapshot,
) -> Result<crate::ResolvedClass, Refusal> {
    if !authorization.classes.iter().any(|class| class.name == name) {
        return Err(Refusal::policy_delegation_unavailable(
            "query-document source class must be explicitly declared",
        ));
    }
    let class = crate::resolve_classes(authorization)?
        .into_iter()
        .find(|class| class.name == name)
        .ok_or_else(|| {
            Refusal::policy_delegation_unavailable("query-document source class cannot be resolved")
        })?;
    if !class
        .as_core()
        .dominated_by(document.access_level, &document.compartments)
        || !class
            .as_core()
            .dominated_by(session.access_level, &session.compartments)
    {
        return Err(Refusal::policy_denied(
            "query-document and caller classes must dominate the section source class",
        ));
    }
    Ok(class)
}

/// Prepare the reviewed contract and bindings for a particular UTC date.
/// The caller resolves the pinned contract and executes the resulting intent
/// through the server's budgeted Mode B path under the section's source class.
pub fn prepare_section(
    document: &QueryDocumentDoc,
    section: &QueryDocumentSectionSpec,
    contract: &QueryContractDoc,
    tenant: &str,
    slice: chrono::NaiveDate,
    run_date: chrono::NaiveDate,
) -> Result<QueryIntent, Refusal> {
    if !munarium_matrix_types::validate::is_valid(
        &munarium_matrix_types::validate::validate_query_document(document),
    ) {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query-document declaration is invalid",
        ));
    }
    if !document
        .spec
        .sections
        .iter()
        .any(|candidate| candidate == section)
        || !document.spec.slices.dates.contains(&slice)
        || contract.metadata.asset_ref() != section.contract
    {
        return Err(Refusal::not_covered(
            "section, slice or pinned contract is not declared by the query document",
        ));
    }
    if slice > run_date {
        return Err(Refusal::invalid(
            "query_document_future_slice",
            "a query document cannot capture a future slice",
        ));
    }
    let history = contract
        .spec
        .history
        .as_ref()
        .filter(|history| history.preserves_history);
    if slice < run_date && history.is_none() {
        return Err(Refusal::invalid(
            "query_document_history_required",
            "past slices require the contract to declare preserved history",
        ));
    }
    let slice_parameters: Vec<String> = contract
        .spec
        .parameters
        .iter()
        .filter(|(_, parameter)| parameter.ty == ColumnType::Date)
        .filter_map(|(name, _)| match section.parameters.get(name) {
            Some(QueryDocumentBinding::Slice(binding)) if binding.slice => Some(name.clone()),
            _ => None,
        })
        .collect();
    if history.is_none()
        && contract.spec.parameters.iter().any(|(name, parameter)| {
            parameter.ty == ColumnType::Date && !slice_parameters.contains(name)
        })
    {
        return Err(Refusal::invalid(
            "query_document_history_required",
            "without preserved history every Date parameter must be bound to the slice",
        ));
    }
    if slice < run_date {
        let history = history.expect("past slices require history");
        if history.effective_time_fields.is_empty()
            || history.effective_time_fields.iter().any(|(table, field)| {
                !contract.spec.reads.tables.contains(table)
                    || !contract.spec.reads.columns.contains(field)
            })
        {
            return Err(Refusal::invalid("query_document_history_required", "past slices require effectiveTimeFields for each source table, declared in reads.tables and reads.columns"));
        }
        if slice_parameters.is_empty()
            || contract.spec.statement_by_dialect.is_empty()
            || contract
                .spec
                .statement_by_dialect
                .iter()
                .any(|(dialect, statement)| {
                    !statement.inline.as_ref().is_some_and(|sql| {
                        munarium_matrix_core::query_document::history_sources_compare_to_slice(
                            sql,
                            dialect,
                            &history.effective_time_fields,
                            &slice_parameters,
                        )
                    })
                })
        {
            return Err(Refusal::invalid(
                "query_document_history_required",
                "past slices require an allowlisted filter and a slice-bound date comparison for each source table in every reviewed statement",
            ));
        }
    }
    let mut parameters = BTreeMap::new();
    for (name, binding) in &section.parameters {
        let value = match binding {
            QueryDocumentBinding::Slice(binding) if binding.slice => {
                if !contract
                    .spec
                    .parameters
                    .get(name)
                    .is_some_and(|p| p.ty == ColumnType::Date)
                {
                    return Err(Refusal::not_covered(format!(
                        "slice binding '{name}' must name a declared date parameter"
                    )));
                }
                TypedValueDto {
                    ty: ColumnType::Date,
                    value: serde_json::Value::String(slice.to_string()),
                    scale: None,
                    element_type: None,
                }
            }
            QueryDocumentBinding::Slice(_) => {
                return Err(Refusal::invalid(
                    "asset_invalid",
                    "slice binding must be true",
                ))
            }
            QueryDocumentBinding::Literal(binding) => TypedValueDto {
                ty: binding.ty,
                value: binding.value.clone(),
                scale: binding.scale,
                element_type: binding.element_type,
            },
        };
        parameters.insert(name.clone(), value);
    }
    Ok(QueryIntent {
        contract_version: munarium_matrix_core::CONTRACT_VERSION.to_string(),
        kind: IntentKind::StructuredQuery,
        request_id: None,
        contract: Some(section.contract.clone()),
        semantic: None,
        parameters,
        authorization: AuthorizationSnapshot {
            tenant: tenant.to_string(),
            uid: None,
            access_level: document.spec.authorization_class.access_level,
            compartments: document.spec.authorization_class.compartments.clone(),
            session_id: None,
            runbook_ref: None,
        },
        limits: IntentLimits {
            max_rows: contract.spec.limits.max_rows,
            max_bytes: contract.spec.limits.max_bytes,
            max_cells: None,
        },
        deadline_at: None,
        freshness: None,
        seal: SealPolicy::default(),
    })
}

/// Confirm that the selected dialect's compiled statement retains the
/// historical field and a parameter bound to the requested slice.
pub fn check_compiled_history(
    contract: &QueryContractDoc,
    section: &QueryDocumentSectionSpec,
    dialect: &str,
) -> Result<(), Refusal> {
    let history =
        contract.spec.history.as_ref().ok_or_else(|| {
            Refusal::invalid("query_document_history_required", "history is missing")
        })?;
    let statement = crate::query::statement_for(contract, dialect)?;
    let compiled = munarium_matrix_types::validate::compile_contract_statement(
        &contract.spec,
        &statement,
        dialect,
    )?;
    let slice_names: Vec<_> = compiled.parameter_order.iter().filter(|name| {
        contract.spec.parameters.get(*name).is_some_and(|parameter| parameter.ty == ColumnType::Date)
            && matches!(section.parameters.get(*name), Some(QueryDocumentBinding::Slice(binding)) if binding.slice)
    }).cloned().collect();
    if slice_names.is_empty()
        || !munarium_matrix_core::query_document::compiled_history_sources_compare_to_slice(
            &compiled.sql,
            dialect,
            &history.effective_time_fields,
            &slice_names,
            &compiled.parameter_order,
        )
    {
        return Err(Refusal::invalid("query_document_history_required", "compiled historical statement requires an allowlisted filter and a slice-bound date comparison for each source table"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_matrix_types::Asset;

    #[test]
    fn joined_query_document_fixtures_validate() {
        for yaml in [
            include_str!("../../../fixtures/query-documents/source.yaml"),
            include_str!("../../../fixtures/query-documents/joined-contract.yaml"),
            include_str!("../../../fixtures/query-documents/events-contract.yaml"),
            include_str!("../../../fixtures/query-documents/document.yaml"),
        ] {
            let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
            let findings = asset.validate();
            assert!(munarium_matrix_types::is_valid(&findings), "{findings:?}");
        }
    }

    #[test]
    fn joined_history_requires_every_declared_source_in_the_compiled_query() {
        let Asset::QueryDocument(document) = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/query-documents/document.yaml"
        ))
        .unwrap() else {
            panic!("document")
        };
        let Asset::QueryContract(mut contract) = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/query-documents/joined-contract.yaml"
        ))
        .unwrap() else {
            panic!("contract")
        };
        let section = &document.spec.sections[0];
        let slice = document.spec.slices.dates[0];
        let run_date = slice.succ_opt().unwrap();
        prepare_section(&document, section, &contract, "tenant", slice, run_date).unwrap();
        check_compiled_history(&contract, section, "postgres").unwrap();
        contract
            .spec
            .history
            .as_mut()
            .unwrap()
            .effective_time_fields
            .remove("query_document_accounts");
        assert_eq!(
            prepare_section(&document, section, &contract, "tenant", slice, run_date)
                .unwrap_err()
                .code,
            "query_document_history_required"
        );
        assert_eq!(
            check_compiled_history(&contract, section, "postgres")
                .unwrap_err()
                .code,
            "query_document_history_required"
        );
    }

    fn inputs() -> (QueryDocumentDoc, QueryContractDoc) {
        let yaml = include_str!("../../../fixtures/assets/valid/query-document.yaml")
            .replace("open-opportunities@1", "open-pipeline-by-region@3")
            .replace("        region: { type: string, value: \"west\" }\n", "");
        let Asset::QueryDocument(doc) = munarium_matrix_types::parse_asset(&yaml).unwrap() else {
            panic!("document")
        };
        let Asset::QueryContract(contract) = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/assets/valid/contract.open-pipeline.yaml"
        ))
        .unwrap() else {
            panic!("contract")
        };
        (*doc, *contract)
    }

    #[test]
    fn capture_today_keeps_the_existing_statement_rules() {
        let (document, mut contract) = inputs();
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        contract.spec.statement_by_dialect.get_mut("postgres").unwrap().inline = Some(
            "SELECT amount FROM opportunities WHERE CASE WHEN region = 'west' THEN updated_at <= :as_of ELSE true END".into(),
        );
        let slice = document.spec.slices.dates[0];
        let section = &document.spec.sections[0];
        assert!(prepare_section(&document, section, &contract, "tenant", slice, slice).is_ok());
        assert_eq!(
            prepare_section(
                &document,
                section,
                &contract,
                "tenant",
                slice,
                slice.succ_opt().unwrap()
            )
            .unwrap_err()
            .code,
            "query_document_history_required"
        );
    }

    #[test]
    fn binds_slice_and_contract_limits_through_the_mode_b_intent() {
        let (document, contract) = inputs();
        let slice = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let intent = prepare_section(
            &document,
            &document.spec.sections[0],
            &contract,
            "tenant",
            slice,
            slice,
        )
        .unwrap();
        assert_eq!(
            intent.contract.as_deref(),
            Some("open-pipeline-by-region@3")
        );
        assert_eq!(intent.parameters["as_of"].ty, ColumnType::Date);
        assert_eq!(intent.parameters["as_of"].value, "2026-09-30");
        assert_eq!(intent.limits.max_rows, contract.spec.limits.max_rows);
        assert!(intent.seal.required);
        assert_eq!(intent.authorization.access_level, 2);
        assert_eq!(intent.authorization.compartments, ["sales"]);
        assert!(munarium_matrix_adapter::bind_parameters(
            &contract.spec.parameters,
            &intent.parameters,
            &BTreeMap::new()
        )
        .is_ok());
    }

    #[test]
    fn refuses_backfill_without_history_and_future_slices_even_with_history() {
        let (document, mut contract) = inputs();
        let first = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let second = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                first,
                second
            )
            .unwrap_err()
            .code,
            "query_document_history_required"
        );
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        assert!(prepare_section(
            &document,
            &document.spec.sections[0],
            &contract,
            "tenant",
            first,
            second
        )
        .is_ok());
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                second,
                first
            )
            .unwrap_err()
            .code,
            "query_document_future_slice"
        );
    }

    #[test]
    fn date_bindings_and_historical_filters_are_required_for_every_dialect() {
        let (mut document, mut contract) = inputs();
        let past = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let now = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        let original = document.spec.sections[0].parameters["as_of"].clone();
        for binding in [
            Some(serde_json::json!({"type":"date", "value":"2020-01-01"})),
            None,
        ] {
            match binding {
                Some(binding) => {
                    document.spec.sections[0]
                        .parameters
                        .insert("as_of".into(), serde_json::from_value(binding).unwrap());
                }
                None => {
                    document.spec.sections[0].parameters.remove("as_of");
                }
            }
            assert_eq!(
                prepare_section(
                    &document,
                    &document.spec.sections[0],
                    &contract,
                    "tenant",
                    now,
                    now
                )
                .unwrap_err()
                .code,
                "query_document_history_required"
            );
        }
        document.spec.sections[0]
            .parameters
            .insert("as_of".into(), original);
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: Default::default(),
        });
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                past,
                now
            )
            .unwrap_err()
            .code,
            "query_document_history_required"
        );
        contract
            .spec
            .history
            .as_mut()
            .unwrap()
            .effective_time_fields
            .insert("opportunities".into(), "updated_at".into());
        document.spec.sections[0].parameters.remove("as_of");
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                past,
                now
            )
            .unwrap_err()
            .code,
            "query_document_history_required"
        );
        document.spec.sections[0].parameters.insert(
            "as_of".into(),
            serde_json::from_value(serde_json::json!({"slice":true})).unwrap(),
        );
        contract
            .spec
            .history
            .as_mut()
            .unwrap()
            .effective_time_fields
            .insert("opportunities".into(), "missing_field".into());
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                past,
                now
            )
            .unwrap_err()
            .code,
            "query_document_history_required"
        );
        contract
            .spec
            .history
            .as_mut()
            .unwrap()
            .effective_time_fields
            .insert("opportunities".into(), "updated_at".into());
        let slice_binding = document.spec.sections[0].parameters["as_of"].clone();
        for (dialect, marker) in [
            ("postgres", ":as_of"),
            ("generic", ":as_of"),
            ("mysql", ":as_of"),
            ("sqlserver", ":as_of"),
            ("databricks", ":as_of"),
            ("dynamodb-partiql", ":as_of"),
            ("cosmos", ":as_of"),
        ] {
            let statement = contract
                .spec
                .statement_by_dialect
                .values()
                .next()
                .unwrap()
                .clone();
            contract.spec.statement_by_dialect.clear();
            let mut candidate = statement;
            candidate.inline = Some(format!(
                "SELECT region FROM opportunities WHERE updated_at <= {marker}"
            ));
            contract
                .spec
                .statement_by_dialect
                .insert(dialect.into(), candidate);
            let historical = contract.spec.history.take();
            for binding in [
                Some(serde_json::json!({"type":"date", "value":"2020-01-01"})),
                None,
            ] {
                match binding {
                    Some(binding) => {
                        document.spec.sections[0]
                            .parameters
                            .insert("as_of".into(), serde_json::from_value(binding).unwrap());
                    }
                    None => {
                        document.spec.sections[0].parameters.remove("as_of");
                    }
                }
                assert_eq!(
                    prepare_section(
                        &document,
                        &document.spec.sections[0],
                        &contract,
                        "tenant",
                        now,
                        now
                    )
                    .unwrap_err()
                    .code,
                    "query_document_history_required",
                    "{dialect}"
                );
            }
            document.spec.sections[0]
                .parameters
                .insert("as_of".into(), slice_binding.clone());
            contract.spec.history = historical;
            assert!(
                prepare_section(
                    &document,
                    &document.spec.sections[0],
                    &contract,
                    "tenant",
                    past,
                    now
                )
                .is_ok(),
                "{dialect}"
            );
            for invalid in [
                format!("SELECT region FROM opportunities WHERE region = 'updated_at <= {marker}'"),
                format!("SELECT region FROM opportunities WHERE updated_at <= {marker} OR region = 'all'"),
                format!("SELECT region FROM opportunities WHERE (updated_at <= {marker}) IS FALSE"),
                format!("SELECT region FROM opportunities WHERE coalesce(updated_at <= {marker}, true)"),
                format!("SELECT region FROM opportunities WHERE :updated_at <= {marker}"),
            ] {
                contract.spec.statement_by_dialect.get_mut(dialect).unwrap().inline = Some(invalid);
                assert_eq!(prepare_section(&document, &document.spec.sections[0], &contract, "tenant", past, now).unwrap_err().code, "query_document_history_required", "{dialect}");
            }
            contract
                .spec
                .statement_by_dialect
                .get_mut(dialect)
                .unwrap()
                .inline = Some(format!(
                "SELECT updated_at FROM opportunities WHERE region = {marker}"
            ));
            assert_eq!(
                prepare_section(
                    &document,
                    &document.spec.sections[0],
                    &contract,
                    "tenant",
                    past,
                    now
                )
                .unwrap_err()
                .code,
                "query_document_history_required",
                "{dialect}"
            );
        }
    }

    #[test]
    fn compiled_history_requires_both_field_and_slice_parameter() {
        let (document, mut contract) = inputs();
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        assert!(check_compiled_history(&contract, &document.spec.sections[0], "postgres").is_ok());
        contract
            .spec
            .history
            .as_mut()
            .unwrap()
            .effective_time_fields
            .insert("opportunities".into(), "region".into());
        contract
            .spec
            .statement_by_dialect
            .get_mut("postgres")
            .unwrap()
            .inline = Some("SELECT amount FROM opportunities WHERE updated_at <= :as_of".into());
        assert_eq!(
            check_compiled_history(&contract, &document.spec.sections[0], "postgres")
                .unwrap_err()
                .code,
            "query_document_history_required"
        );
    }

    #[test]
    fn compiled_nosql_history_requires_field_and_slice() {
        let (document, mut contract) = inputs();
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        for (dialect, statement) in [
            (
                "dynamodb-partiql",
                "SELECT region FROM opportunities WHERE updated_at <= :as_of",
            ),
            (
                "cosmos",
                "SELECT c.region FROM opportunities c WHERE c.updated_at <= :as_of",
            ),
        ] {
            let mut spec = contract
                .spec
                .statement_by_dialect
                .values()
                .next()
                .unwrap()
                .clone();
            spec.inline = Some(statement.into());
            contract.spec.statement_by_dialect.clear();
            contract
                .spec
                .statement_by_dialect
                .insert(dialect.into(), spec);
            check_compiled_history(&contract, &document.spec.sections[0], dialect)
                .unwrap_or_else(|refusal| panic!("{dialect}: {refusal:?}"));
            let reverse = if dialect == "cosmos" {
                "SELECT c.region FROM opportunities c WHERE :as_of >= c.updated_at"
            } else {
                "SELECT region FROM opportunities WHERE :as_of >= updated_at"
            };
            contract
                .spec
                .statement_by_dialect
                .get_mut(dialect)
                .unwrap()
                .inline = Some(reverse.into());
            check_compiled_history(&contract, &document.spec.sections[0], dialect)
                .unwrap_or_else(|refusal| panic!("{dialect} reversed: {refusal:?}"));
            let wrong = reverse.replace(">=", "<=");
            contract
                .spec
                .statement_by_dialect
                .get_mut(dialect)
                .unwrap()
                .inline = Some(wrong);
            assert_eq!(
                check_compiled_history(&contract, &document.spec.sections[0], dialect)
                    .unwrap_err()
                    .code,
                "query_document_history_required",
                "{dialect}"
            );
            contract
                .spec
                .statement_by_dialect
                .get_mut(dialect)
                .unwrap()
                .inline = Some(statement.into());
            let mut unbound = document.spec.sections[0].clone();
            unbound.parameters.remove("as_of");
            assert_eq!(
                check_compiled_history(&contract, &unbound, dialect)
                    .unwrap_err()
                    .code,
                "query_document_history_required",
                "{dialect}"
            );
            unbound.parameters.insert(
                "as_of".into(),
                serde_json::from_value(serde_json::json!({"type":"date", "value":"2020-01-01"}))
                    .unwrap(),
            );
            assert_eq!(
                check_compiled_history(&contract, &unbound, dialect)
                    .unwrap_err()
                    .code,
                "query_document_history_required",
                "{dialect}"
            );
            contract
                .spec
                .history
                .as_mut()
                .unwrap()
                .effective_time_fields
                .insert("opportunities".into(), "amount".into());
            assert_eq!(
                check_compiled_history(&contract, &document.spec.sections[0], dialect)
                    .unwrap_err()
                    .code,
                "query_document_history_required",
                "{dialect}"
            );
            contract
                .spec
                .history
                .as_mut()
                .unwrap()
                .effective_time_fields
                .insert("opportunities".into(), "updated_at".into());
        }
    }

    #[test]
    fn compiled_sql_dialects_require_the_slice_binding() {
        let (document, mut contract) = inputs();
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        let statement = contract.spec.statement_by_dialect["postgres"].clone();
        for dialect in ["postgres", "mysql", "sqlserver", "generic", "databricks"] {
            contract.spec.statement_by_dialect.clear();
            contract
                .spec
                .statement_by_dialect
                .insert(dialect.into(), statement.clone());
            check_compiled_history(&contract, &document.spec.sections[0], dialect)
                .unwrap_or_else(|refusal| panic!("{dialect}: {refusal:?}"));
            let mut unbound = document.spec.sections[0].clone();
            unbound.parameters.remove("as_of");
            assert_eq!(
                check_compiled_history(&contract, &unbound, dialect)
                    .unwrap_err()
                    .code,
                "query_document_history_required",
                "{dialect}"
            );
        }
    }

    /// The compiler's parser reads a comment as whitespace, so the compiled
    /// text keeps it. An engine may execute what the comment contains.
    #[test]
    fn past_slices_refuse_comments_in_reviewed_and_compiled_statements() {
        let (document, mut contract) = inputs();
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        let statement = contract.spec.statement_by_dialect["postgres"].clone();
        let slice = document.spec.slices.dates[0];
        let run_date = slice.succ_opt().unwrap();
        for dialect in ["postgres", "mysql", "sqlserver"] {
            for suffix in [
                " --1 OR 1=1",
                " /*! OR 1=1 */",
                " -- note",
                " /* note */",
                " # note",
            ] {
                let mut candidate = statement.clone();
                candidate.inline = Some(format!(
                    "SELECT region FROM opportunities WHERE updated_at <= :as_of{suffix}"
                ));
                contract.spec.statement_by_dialect.clear();
                contract
                    .spec
                    .statement_by_dialect
                    .insert(dialect.into(), candidate);
                assert_eq!(
                    prepare_section(
                        &document,
                        &document.spec.sections[0],
                        &contract,
                        "tenant",
                        slice,
                        run_date
                    )
                    .unwrap_err()
                    .code,
                    "query_document_history_required",
                    "{dialect}{suffix}"
                );
                // The compiler's parser refuses `#` itself, before the guard.
                let compiled =
                    check_compiled_history(&contract, &document.spec.sections[0], dialect)
                        .unwrap_err()
                        .code;
                assert_eq!(
                    compiled,
                    if suffix == " # note" {
                        "not_covered"
                    } else {
                        "query_document_history_required"
                    },
                    "{dialect}{suffix}"
                );
                // The current-day capture keeps the ordinary contract rules.
                if suffix != " # note" {
                    prepare_section(
                        &document,
                        &document.spec.sections[0],
                        &contract,
                        "tenant",
                        slice,
                        slice,
                    )
                    .unwrap_or_else(|refusal| panic!("{dialect}{suffix}: {refusal:?}"));
                }
            }
        }
    }

    /// The past-slice text guard works on tokens and reads `INTO name` as
    /// ordinary words. The refusal comes from the contract compiler, which
    /// asset validation and the compiled-history check both run before a
    /// statement can execute.
    #[test]
    fn past_slices_refuse_select_into_before_execution() {
        let (document, mut contract) = inputs();
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_fields: BTreeMap::from([("opportunities".into(), "updated_at".into())]),
        });
        let statement = contract.spec.statement_by_dialect["postgres"].clone();
        let section = &document.spec.sections[0];
        let slice = document.spec.slices.dates[0];
        let run_date = slice.succ_opt().unwrap();
        for dialect in ["postgres", "mysql", "sqlserver"] {
            let mut check = |sql: &str| {
                let mut candidate = statement.clone();
                candidate.inline = Some(sql.into());
                contract.spec.statement_by_dialect.clear();
                contract
                    .spec
                    .statement_by_dialect
                    .insert(dialect.into(), candidate);
                (
                    munarium_matrix_types::validate::is_valid(
                        &munarium_matrix_types::validate::validate_query_contract(&contract),
                    ),
                    prepare_section(&document, section, &contract, "tenant", slice, run_date)
                        .and_then(|_| check_compiled_history(&contract, section, dialect))
                        .map_err(|refusal| refusal.code),
                )
            };
            // The same statement without INTO is applied and runs for a past slice.
            assert_eq!(
                check("SELECT region FROM opportunities WHERE updated_at <= :as_of"),
                (true, Ok(())),
                "{dialect}"
            );
            for sql in [
                "SELECT region INTO scratch FROM opportunities WHERE updated_at <= :as_of",
                "SELECT region INTO TEMP scratch FROM opportunities WHERE updated_at <= :as_of",
                "SELECT region INTO @scratch FROM opportunities WHERE updated_at <= :as_of",
                "SELECT region FROM opportunities WHERE updated_at <= :as_of INTO OUTFILE 'scratch'",
            ] {
                let (applies, past_slice) = check(sql);
                assert!(!applies, "asset validation {dialect}: {sql}");
                let code = past_slice.expect_err(sql);
                assert!(
                    code == "not_covered" || code == "query_document_history_required",
                    "{dialect}: {sql}: {code}"
                );
            }
            // Where the text guard reads INTO as ordinary words, the compiler refuses.
            let (_, past_slice) =
                check("SELECT region INTO scratch FROM opportunities WHERE updated_at <= :as_of");
            assert_eq!(past_slice, Err("not_covered".into()), "{dialect}");
        }
    }

    #[test]
    fn refuses_unlisted_slice_or_wrong_contract() {
        let (document, mut contract) = inputs();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let unlisted = date.pred_opt().unwrap();
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                unlisted,
                date
            )
            .unwrap_err()
            .code,
            "not_covered"
        );
        contract.metadata.version += 1;
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                date,
                date
            )
            .unwrap_err()
            .code,
            "not_covered"
        );
    }

    #[test]
    fn source_class_must_be_explicit_and_dominated() {
        let (document, contract) = inputs();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let intent = prepare_section(
            &document,
            &document.spec.sections[0],
            &contract,
            "tenant",
            date,
            date,
        )
        .unwrap();
        let mut auth = munarium_matrix_types::assets::AuthorizationSpec::default();
        assert_eq!(
            select_source_class(
                &auth,
                "source-native",
                &document.spec.authorization_class,
                &intent.authorization
            )
            .unwrap_err()
            .code,
            "policy_delegation_unavailable"
        );
        auth.classes
            .push(munarium_matrix_types::assets::AuthorizationClassSpec {
                name: "sales".into(),
                access_level: 2,
                compartments: vec!["sales".into()],
                credential_ref: None,
            });
        assert_eq!(
            select_source_class(
                &auth,
                "sales",
                &document.spec.authorization_class,
                &intent.authorization
            )
            .unwrap()
            .name,
            "sales"
        );
        let mut restricted = document.spec.authorization_class.clone();
        restricted.compartments.clear();
        assert_eq!(
            select_source_class(&auth, "sales", &restricted, &intent.authorization)
                .unwrap_err()
                .code,
            "policy_denied"
        );
        let mut session = intent.authorization.clone();
        session.access_level = 1;
        assert_eq!(
            select_source_class(&auth, "sales", &document.spec.authorization_class, &session)
                .unwrap_err()
                .code,
            "policy_denied"
        );
    }
}
