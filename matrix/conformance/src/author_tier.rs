// SPDX-License-Identifier: Apache-2.0
//! The author loop over the live REST API, using the PostgreSQL CRM fixture.

#![cfg(test)]

use munarium_matrix_types::dto::{
    ApplyResponse, DriftReport, JournalListResponse, ValidateResponse,
};
use munarium_matrix_types::{parse_asset, Asset};
use reqwest::StatusCode;
use serde_json::Value;

#[tokio::test]
#[ignore = "needs the HTTP tier with the PostgreSQL CRM fixture"]
async fn author_seed_validate_and_apply_over_http() {
    let crate::Tier::Http { url, token, .. } = crate::tier() else {
        println!("SKIPPED: MUNARIUM_MATRIX_TEST_HTTP is not set.");
        return;
    };
    let rw = token.unwrap_or_else(|| "mxdev".into());
    let mgmt = std::env::var("MUNARIUM_MATRIX_TEST_MGMT_TOKEN").unwrap_or_else(|_| "mxmgmt".into());
    let host = std::env::var("MUNARIUM_MATRIX_TEST_AUTHOR_SOURCE_HOST")
        .unwrap_or_else(|_| "postgres".into());
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let source = format!("author-source-{run}");
    let asset = format!("author-contract-{run}");
    let datasource = include_str!("../../fixtures/assets/valid/datasource.crm.yaml")
        .replace("name: crm", &format!("name: {source}"))
        .replace("crm.internal.example.com", &host)
        .replace("database: crm", "database: matrix\n    schema: crm")
        .replace("sslmode: verify-full", "sslmode: disable");
    let client = crate::transport::http_client();
    let apply_url = format!("{url}/v1/assets");
    client
        .post(&apply_url)
        .bearer_auth(&rw)
        .body(datasource)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let principal: Value = client
        .get(format!("{url}/v1/whoami"))
        .bearer_auth(&rw)
        .header("x-munarium-console-session", "legacy")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let probe: Value = client
        .post(format!("{url}/v1/datasources/{source}/probe"))
        .bearer_auth(&rw)
        .header("x-munarium-console-session", "legacy")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["principal"], principal);
    let introspect = format!("{url}/v1/datasources/{source}/introspect");
    let seed = format!("{introspect}?draft=contract");
    let report: Value = client
        .post(&introspect)
        .bearer_auth(&rw)
        .header("x-munarium-console-session", "legacy")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(report.get("draft_contract_yaml").is_none());
    assert_eq!(report["principal"], principal);
    let mut seeded: Value = client
        .post(&seed)
        .bearer_auth(&rw)
        .header("x-munarium-console-session", "legacy")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let draft = seeded
        .as_object_mut()
        .unwrap()
        .remove("draft_contract_yaml")
        .expect("draft field");
    assert_eq!(
        seeded, report,
        "requesting a draft only adds the YAML field"
    );
    let draft = draft.as_str().unwrap();
    assert!(
        matches!(parse_asset(draft).unwrap(), Asset::QueryContract(contract) if contract.spec.source == source)
    );
    let refused = client.post(&seed).bearer_auth(&mgmt).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let refusal: Value = refused.json().await.unwrap();
    assert!(refusal.get("draft_contract_yaml").is_none());
    if let Ok(other_rw) = std::env::var("MUNARIUM_MATRIX_TEST_AUTHOR_OTHER_TOKEN") {
        let response = client
            .post(&seed)
            .bearer_auth(other_rw)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let problem: Value = response.json().await.unwrap();
        assert!(problem.get("draft_contract_yaml").is_none());
        assert_eq!(problem["refusal"]["code"], "not_covered");
    }

    let validate = |yaml: String| {
        let request = client
            .post(format!("{url}/v1/assets/validate"))
            .bearer_auth(&rw)
            .body(yaml);
        async move {
            request
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<ValidateResponse>()
                .await
                .unwrap()
        }
    };
    let result = validate(draft.to_owned()).await;
    assert!(!result.valid);
    let findings: Vec<_> = result
        .findings
        .iter()
        .map(|finding| {
            let line = finding.line.expect("the finding must point to a YAML line");
            (
                finding.code.as_str(),
                draft.lines().nth(line as usize - 1).unwrap().trim(),
            )
        })
        .collect();
    assert_eq!(
        findings,
        [
            ("contract.no-statement", "statementByDialect: {}"),
            ("result.not-identifiable", "columns: {}"),
        ]
    );
    let complete = draft
        .replace(
            "statementByDialect: {}",
            "statementByDialect:\n    postgres:\n      inline: SELECT id FROM opportunities",
        )
        .replace(
            "columns: {}",
            "columns:\n      id: {type: int64, key: true}",
        );
    let result = validate(complete.clone()).await;
    assert!(result.valid, "{:?}", result.findings);
    assert!(result.findings.is_empty());

    let complete = complete.replace("name: change-me", &format!("name: {asset}"));
    let apply = || {
        client
            .post(&apply_url)
            .bearer_auth(&rw)
            .body(complete.clone())
    };
    let decision = format!("author-decision-{run}");
    let console_apply: ApplyResponse = apply()
        .header("x-munarium-expected-asset-version", "absent")
        .header("x-munarium-console-session", "legacy")
        .header("x-munarium-request-id", &decision)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!console_apply.unchanged);
    let journal: Value = client
        .get(format!("{url}/v1/journal"))
        .query(&[("request_id", &decision)])
        .bearer_auth(&mgmt)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{journal}");
    assert_eq!(entries[0]["asset_ref"], console_apply.asset_ref);
    assert_eq!(entries[0]["via"], "server-console-shared");
    assert_eq!(entries[0]["request_id"], decision);

    let drift = || {
        let request = client
            .get(format!("{url}/v1/reports/drift"))
            .bearer_auth(&mgmt);
        async move {
            request
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<DriftReport>()
                .await
                .unwrap()
        }
    };
    let report = drift().await;
    let row = report
        .assets
        .iter()
        .find(|row| row.asset_ref == console_apply.asset_ref)
        .expect("console apply raises drift");
    assert_eq!(row.request_id.as_deref(), Some(decision.as_str()));
    let rejected = apply()
        .header("x-munarium-expected-asset-version", "absent")
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::CONFLICT);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["refusal"]["code"],
        "stale_review"
    );
    assert_eq!(
        drift()
            .await
            .assets
            .iter()
            .find(|entry| entry.asset_ref == console_apply.asset_ref),
        Some(row),
        "a stale apply leaves the reviewed asset's drift entry unchanged",
    );

    let request = format!("author-request-{run}");
    let audited: ApplyResponse = apply()
        .header("x-munarium-expected-asset-version", "1")
        .header("x-munarium-console-session", "legacy")
        .header("x-munarium-request-id", &request)
        .header("x-munarium-decision-id", &decision)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audited.unchanged);
    let journal: JournalListResponse = client
        .get(format!("{url}/v1/journal"))
        .bearer_auth(&mgmt)
        .query(&[("request_id", request.as_str())])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(journal.entries.len(), 1);
    let entry = &journal.entries[0];
    assert_eq!(entry.kind, "apply");
    assert_eq!(
        entry.asset_ref.as_deref(),
        Some(console_apply.asset_ref.as_str())
    );
    assert_eq!(entry.request_id.as_deref(), Some(request.as_str()));
    assert_eq!(entry.decision_id.as_deref(), Some(decision.as_str()));
    let report = drift().await;
    let row = report
        .assets
        .iter()
        .find(|row| row.asset_ref == audited.asset_ref)
        .expect("correlated console apply preserves drift");
    assert_eq!(row.request_id.as_deref(), Some(request.as_str()));
    assert_eq!(row.decision_id.as_deref(), Some(decision.as_str()));

    let api_apply: ApplyResponse = apply()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(api_apply.unchanged);
    assert_eq!(api_apply.asset_ref, console_apply.asset_ref);
    assert!(!drift()
        .await
        .assets
        .iter()
        .any(|row| row.asset_ref == api_apply.asset_ref));
}

fn registry_review_fixture() -> Option<(reqwest::Client, String, String, String, String)> {
    let crate::Tier::Http { url, token, .. } = crate::tier() else {
        println!("SKIPPED: MUNARIUM_MATRIX_TEST_HTTP is not set.");
        return None;
    };
    let rw = token.unwrap_or_else(|| "mxdev".into());
    let mgmt = std::env::var("MUNARIUM_MATRIX_TEST_MGMT_TOKEN").unwrap_or_else(|_| "mxmgmt".into());
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("registry-review-{run}");
    let yaml = include_str!("../../fixtures/assets/valid/datasource.crm.yaml")
        .replace("name: crm", &format!("name: {name}"));
    Some((crate::transport::http_client(), url, rw, mgmt, yaml))
}

#[tokio::test]
#[ignore = "needs the live Matrix HTTP tier"]
async fn journal_api_apply_records_console_via_and_reason() {
    let Some((client, url, rw, mgmt, yaml)) = registry_review_fixture() else {
        return;
    };
    let request_id = parse_asset(&yaml).unwrap().metadata().asset_ref();
    let applied: ApplyResponse = client
        .post(format!("{url}/v1/assets"))
        .bearer_auth(&rw)
        .header("x-munarium-console-session", "legacy")
        .header("x-munarium-request-id", &request_id)
        .header("x-munarium-decision-id", "REVIEW")
        .header("x-munarium-decision-reason", "Record the reviewed source")
        .body(yaml)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let journal: JournalListResponse = client
        .get(format!("{url}/v1/journal"))
        .bearer_auth(mgmt)
        .query(&[("request_id", &request_id)])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(journal.entries.len(), 1);
    let entry = &journal.entries[0];
    assert_eq!(entry.outcome, "ok");
    assert_eq!(entry.asset_ref.as_deref(), Some(applied.asset_ref.as_str()));
    assert_eq!(entry.via.as_deref(), Some("server-console-shared"));
    assert_eq!(entry.request_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(entry.decision_id.as_deref(), Some("REVIEW"));
    assert_eq!(entry.reason.as_deref(), Some("Record the reviewed source"));
}

#[tokio::test]
#[ignore = "needs the live Matrix HTTP tier"]
async fn registry_console_apply_sets_drift_and_bundle_apply_clears_it() {
    let Some((client, url, rw, mgmt, yaml)) = registry_review_fixture() else {
        return;
    };
    let apply = || {
        client
            .post(format!("{url}/v1/assets"))
            .bearer_auth(&rw)
            .body(yaml.clone())
    };
    let drift = || {
        client
            .get(format!("{url}/v1/reports/drift"))
            .bearer_auth(&mgmt)
    };
    let applied: ApplyResponse = apply()
        .header("x-munarium-console-session", "legacy")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let report: DriftReport = drift()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(report
        .assets
        .iter()
        .any(|row| row.asset_ref == applied.asset_ref));
    let repeated: ApplyResponse = apply()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(repeated.unchanged);
    assert_eq!(repeated.asset_ref, applied.asset_ref);
    let report: DriftReport = drift()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(report
        .assets
        .iter()
        .all(|row| row.asset_ref != applied.asset_ref));
}
