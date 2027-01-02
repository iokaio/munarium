// SPDX-License-Identifier: Apache-2.0
//! One check over the whole limits table. Each row either sends a value at its
//! bound and one beyond it to the code that enforces it, or names the test that
//! does. A new row does not compile until it is placed here.

use crate::config::{AuthMode, StaticRole};
use crate::providers_api::usage_tests::{test_config, test_state_with_auth};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use munarium_limits::{Limit, OutOfRange};
use serde_json::{json, Value};
use std::{fs, path::Path, sync::Arc};
use tower::ServiceExt;

enum Proof {
    /// A request that carries the value.
    Send(fn(u64) -> Sent),
    /// The parser or validator that a setting, runbook or policy goes through.
    Check(fn(u64) -> Result<(), String>),
    /// Another test crosses this bound, for example with a large file.
    Test(&'static str, &'static str),
    /// No caller sends this value, and the reason why no test crosses it.
    Internal(&'static str),
}

struct Sent {
    method: &'static str,
    path: String,
    body: Option<Value>,
}

fn get(path: impl Into<String>) -> Sent {
    Sent {
        method: "GET",
        path: path.into(),
        body: None,
    }
}

fn send(method: &'static str, path: &str, body: Value) -> Sent {
    Sent {
        method,
        path: path.into(),
        body: Some(body),
    }
}

/// The errors of a runbook whose `spec` has this block.
fn runbook(block: &str) -> Result<(), String> {
    use munarium_runbooks::validate::{validate_runbook, Severity};
    let yaml = format!(
        "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {{ name: table, version: 1 }}\nspec:\n  collections: [{{ name: a, shape: article@1 }}]\n{block}\n  steps: [{{ buildIndex: {{}} }}]\n"
    );
    let doc = munarium_runbooks::parse_runbook(&yaml).map_err(|e| e.to_string())?;
    let errors: Vec<_> = validate_runbook(&doc)
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .map(|f| f.message)
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn mcp(setting: &str, value: u64) -> Result<(), String> {
    crate::mcp::McpSettings::from_lookup(|name| (name == setting).then(|| value.to_string()))
        .map(drop)
}

fn budget(field: &str, value: u64) -> Result<(), String> {
    let mut budgets = serde_json::to_value(crate::max_tokens_api::MaxTokensBudgets::default())
        .map_err(|e| e.to_string())?;
    budgets[field] = value.into();
    let budgets = serde_json::from_value(budgets).map_err(|e| e.to_string())?;
    crate::max_tokens_api::validate(&budgets)
}

fn governance(field: &str, value: u64) -> Result<(), String> {
    let mut policy = serde_json::to_value(crate::governance_api::CollectionGovernance::default())
        .map_err(|e| e.to_string())?;
    policy["query"][field] = value.into();
    let policy = serde_json::from_value(policy).map_err(|e| e.to_string())?;
    crate::governance_api::validate(&policy, None).map_err(|e| e.to_string())
}

fn answer(sources: u64, bytes: u64, citations: u64, reply: u64) -> Result<(), String> {
    crate::answers_api::AnswerLimits::checked(sources, bytes, citations, reply)
        .map(drop)
        .map_err(|e| e.to_string())
}

fn mcp_page(rows: u64, limit: Limit) -> Result<(), String> {
    let args = json!({"limit": rows});
    crate::mcp_tools::page_limit(args.as_object().unwrap(), limit)
        .map(drop)
        .map_err(|e| e.detail.to_string())
}

fn vocabulary(documents: u64, characters: u64, groups: u64) -> Sent {
    send(
        "PUT",
        "/v1.2/vocabulary-settings",
        json!({"auto_generate": false, "provider": "", "max_groups": groups, "sampling": {
            "document_count": documents, "characters_per_document": characters}}),
    )
}

fn proof(limit: Limit) -> Proof {
    use Limit::*;
    use Proof::{Check, Internal, Send, Test};
    match limit {
        DownloadDisk => Test(
            "server/src/original_api/body.rs",
            "download_disk_default_floor_and_competing_readers",
        ),
        QuotaDay | QuotaStored => Test(
            "server/src/quota_tests.rs",
            "quota_byte_holds_cover_mismatches_duplicates_replacements_and_cleanup",
        ),
        QuotaRequests => Test(
            "server/src/quota_tests.rs",
            "minute_quota_refuses_the_request_above_the_value",
        ),
        RequestMemory => Test(
            "server/src/body_budget_tests.rs",
            "exhausted_upload_pool_allows_health_and_ordinary_bodies",
        ),
        AuditMemory => Test(
            "server/src/body_budget_tests.rs",
            "audit_memory_is_a_pool_of_its_own_that_refuses_when_full",
        ),
        SmallBody => Test(
            "server/src/reply_tests.rs",
            "application_key_routes_use_the_public_allowance",
        ),
        WorkingBytes => Test(
            "server/src/body_budget_tests.rs",
            "console_checks_session_before_forms_and_bounds_public_login",
        ),
        UploadBytes => Test(
            "server/src/body_budget_tests.rs",
            "exact_budget_growth_disconnect_error_and_unwind",
        ),
        DocumentBytes => Test(
            "server/src/evidence_routes/tests/document_upload.rs",
            "the_document_limit_is_checked_before_the_body",
        ),
        RequestBytes => Test(
            "server/src/limits_tests.rs",
            "limits_table_reports_the_body_limit_the_handler_enforces",
        ),
        BatchFiles => Send(|n| {
            let file = json!({"filename": "", "media_type": "", "content_base64": ""});
            send(
                "POST",
                "/v1/ingest/batch",
                json!({"files": vec![file; n as usize]}),
            )
        }),
        BulkDocuments | BulkSessionDocuments => Test(
            "server/src/ingest_api/manifest_tests.rs",
            "per_request_and_multipart_limits_are_distinct",
        ),
        PdfMemory | PdfCpu | PdfWall => {
            Test("extract/src/isolated/tests.rs", "each_budget_is_classified")
        }
        PdfOutput => Test(
            "extract/src/isolated/tests.rs",
            "pdf_output_at_256_mib_and_one_byte_over",
        ),
        PdfWorkers => Check(|n| {
            let mut limits = munarium_extract::IsolatedPdfLimits::DEFAULT_PROFILE;
            limits.max_concurrent = n as usize;
            limits.validate()
        }),
        OcrPages => Test("extract/src/ocr.rs", "local_ocr_limit_and_extra_page"),
        WorkbookCells => Test(
            "extract/src/located.rs",
            "eager_cells_keep_the_measured_refusal_at_the_first_excess_cell",
        ),
        WorkbookText => Test(
            "extract/src/located.rs",
            "table_text_refusal_names_its_independent_byte_bound",
        ),
        XlsBytes => Test("extract/src/located.rs", "large_workbook_xls_file_boundary"),
        WorkbookArchive => Test("extract/src/located.rs", "large_workbook_archive_boundary"),
        DocxXml => Test(
            "extract/src/docx.rs",
            "word_body_at_512_mib_and_one_more_byte",
        ),
        CacheText => Test(
            "retrieval-pg/src/extraction_cache.rs",
            "larger_cache_text_boundary",
        ),
        CacheCoordinates => Test(
            "retrieval-pg/src/extraction_cache.rs",
            "larger_cache_coordinates_boundary",
        ),
        DocIntel => Test(
            "docintel-az/src/lib.rs",
            "an_oversized_document_is_refused_before_the_call",
        ),
        BuildSources => Check(|n| {
            let memory = (n as usize * 4096).max(4096);
            munarium_retrieval::direct::DirectSpoolLimits::new(n as usize, memory, 1)
                .map(drop)
                .map_err(|e| e.to_string())
        }),
        BuildMemory => Check(|n| {
            munarium_retrieval::direct::DirectSpoolLimits::new(1, n as usize, 1)
                .map(drop)
                .map_err(|e| e.to_string())
        }),
        BuildDisk => Check(|n| {
            munarium_retrieval::direct::DirectSpoolLimits::new(1, 4096, n)
                .map(drop)
                .map_err(|e| e.to_string())
        }),
        VocabularyGroups | VocabularyPhrases => Test(
            "server/src/vocabulary_api/index_tests.rs",
            "both_maxima_and_named_refusals",
        ),
        VocabularyBytes => Test(
            "server/src/vocabulary_api/index_tests.rs",
            "phrase_text_counts_utf8_bytes_at_the_collection_boundary",
        ),
        VocabularyAdditions => Test(
            "server/src/vocabulary_api/index_tests.rs",
            "shared_budget_counts_additions_after_deduplication",
        ),
        GeneratedGroups => Send(|n| vocabulary(1, 4_000, n)),
        SampleDocuments => Send(|n| vocabulary(n, 256, 1)),
        SampleDocumentChars => Send(|n| vocabulary(1, n, 1)),
        // 100 documents, the most that one sample may have.
        SampleCharacters => Send(|n| vocabulary(100, n.div_ceil(100), 1)),
        EmbeddingCache => Test(
            "server/src/limits_table_tests.rs",
            "embedding_cache_keeps_the_latest_answers_within_its_bytes",
        ),
        EvidenceCache => Test(
            "server/src/evidence_routes/tests/shared_loads.rs",
            "the_evidence_cache_keeps_tables_within_its_bytes",
        ),
        ValidationCache => Test(
            "server/src/validation_cache.rs",
            "validation_results_stay_within_the_cache_bytes",
        ),
        IndexMemory => Test(
            "retrieval/tests/index_in_parts.rs",
            "a_new_version_keeps_the_unchanged_part",
        ),
        QuestionBytes => Send(|n| {
            send(
                "POST",
                "/v1.2/query",
                json!({"question": "q".repeat(n as usize), "collections": ["a"]}),
            )
        }),
        QueryCollections => Send(|n| {
            send(
                "POST",
                "/v1.2/query",
                json!({"question": "q", "collections": vec!["a"; n as usize]}),
            )
        }),
        ComparisonBytes | ComparisonQuote => Test(
            "server/src/multi_collection/tests.rs",
            "multi_collection_limits_and_plain_answer",
        ),
        ComparisonPairs => Test(
            "server/src/multi_collection/tests.rs",
            "frozen_multi_collection_answers",
        ),
        ContextChars => Check(|n| {
            runbook(&format!(
                "  completion: {{ promptTemplate: \"{{query}}\", contextCharBudget: {n} }}"
            ))
        }),
        // A runbook. `requests_outside_a_limit_get_one_notice` has the request.
        TopK => Check(|n| runbook(&format!("  retrieval: {{ topK: {n} }}"))),
        CandidateN => Check(|n| runbook(&format!("  retrieval: {{ candidateN: {n} }}"))),
        ProbeCandidates => Check(|n| {
            runbook(&format!(
                "  retrieval: {{ collectionSelection: {{ maxCollections: 1, probeCandidateN: {n} }} }}"
            ))
        }),
        CandidatePool => Check(|n| {
            runbook(&format!(
                "  retrieval: {{ collectionSelection: {{ maxCollections: 1, candidatePoolPerCollection: {n} }} }}"
            ))
        }),
        SelectedCollections => Check(|n| {
            runbook(&format!(
                "  retrieval: {{ collectionSelection: {{ maxCollections: {n} }} }}"
            ))
        }),
        SearchConcurrency => {
            Check(|n| runbook(&format!("  retrieval: {{ searchConcurrency: {n} }}")))
        }
        LayerDeadline => Check(|n| {
            runbook(&format!(
                "  retrieval: {{ researchProfiles: [{{ name: p, layers: [{{ name: l, sources: [a], deadlineMs: {n} }}] }}] }}"
            ))
        }),
        VerificationRetries => Test(
            "runbooks/src/validate.rs",
            "more_verification_retries_than_are_used_is_a_warning",
        ),
        SearchTopK | TokenTtl | EvidenceAccess | EvidenceRows | ReportRows | EndpointRows => {
            Send(match limit {
                SearchTopK => |n| {
                    send(
                        "POST",
                        "/v1/search",
                        json!({"query": "q", "shape_ref": "article@1", "top_k": n}),
                    )
                },
                TokenTtl => |n| {
                    send(
                        "POST",
                        "/v1/access-tokens",
                        json!({"uid": "pat", "access_level": 0, "scopes": ["query"], "ttl_secs": n}),
                    )
                },
                EvidenceAccess => |n| get(format!("/v1/evidence/ev-none/accesses?limit={n}")),
                EvidenceRows => |n| get(format!("/v1/evidence/ev-none/rows?limit={n}")),
                ReportRows => |n| get(format!("/v1/reports/audit?limit={n}")),
                _ => |n| get(format!("/v1/reports/endpoints?limit={n}")),
            })
        }
        QueryPassages => Check(|n| governance("max_passages", n)),
        QueryChars => Check(|n| governance("max_context_characters", n)),
        QueryCandidates => Check(|n| governance("candidates_per_index", n)),
        QueryParallel => Check(|n| governance("retrieval_concurrency", n)),
        QueryTokens => Check(|n| governance("max_output_tokens", n)),
        AnswerSources | AnswerSourceBytes | AnswerCitations | AnswerBytes => Check(match limit {
            AnswerSources => |n| answer(n, 1, 1, 1),
            AnswerSourceBytes => |n| answer(1, n, 1, 1),
            AnswerCitations => |n| answer(1, 1, n, 1),
            _ => |n| answer(1, 1, 1, n),
        }),
        TurnTokens => Check(|n| budget("turn_completion", n)),
        ExpansionTokens => Check(|n| budget("query_expansion", n)),
        CompleteTokens => Check(|n| budget("complete_default", n)),
        HealthTokens => Check(|n| budget("healthai_probe", n)),
        ClassifierTokens => Check(|n| budget("hierarchy_classifier", n)),
        IntentTokens => Check(|n| budget("hierarchy_intent", n)),
        AdvisoryTokens => Check(|n| budget("runbook_advisory", n)),
        AuthoringTokens => Check(|n| budget("authoring_assist", n)),
        CompleteRequestTokens => Test(
            "server/src/limits_table_tests.rs",
            "requests_outside_a_limit_get_one_notice",
        ),
        RerankCandidates => Check(|n| crate::inference::check_rerank_limits(n, 1_024)),
        RerankBytes => Check(|n| crate::inference::check_rerank_limits(2, n)),
        InferenceCalls => Check(|n| {
            crate::inference::InferenceSettings::parse(None, Some(&n.to_string())).map(drop)
        }),
        SealRequest => Test(
            "server/src/evidence_routes.rs",
            "larger_seal_one_byte_short_of_the_budget_commits_nothing",
        ),
        SealBytes => Test(
            "server/src/evidence_routes.rs",
            "an_oversized_inline_seal_names_the_grant_flow",
        ),
        ArtifactBytes => Test(
            "core/src/evidence.rs",
            "a_manifest_above_the_artifact_limit_is_refused",
        ),
        UploadGrant => Test(
            "server/src/evidence_routes.rs",
            "expired_grant_is_rejected_before_verification",
        ),
        RequestIdle => Test(
            "server/src/body_budget_tests.rs",
            "a_stalled_body_ends_and_gives_back_its_place_and_memory",
        ),
        UploadIdle => Test(
            "server/src/evidence_routes/tests/streaming_upload.rs",
            "silence_releases_disk_without_spending_a_grant",
        ),
        UploadTime => Test(
            "server/src/quota_tests.rs",
            "evidence_deadlines_release_the_quota_and_preserve_the_grant",
        ),
        McpOutput => Check(|n| mcp("MUNARIUM_MCP_RESULT_MAX_BYTES", n)),
        McpInput => Check(|n| mcp("MUNARIUM_MCP_INPUT_MAX_BYTES", n)),
        McpRequests => Check(|n| mcp("MUNARIUM_MCP_MAX_CONCURRENCY", n)),
        WholeTableTimeout => Check(|n| mcp("MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS", n)),
        McpCollections => Test(
            "server/src/mcp_tools.rs",
            "ask_accepts_larger_scopes_and_counts_utf8_bytes",
        ),
        McpList => Check(|n| mcp_page(n, McpList)),
        EvidenceToolRows => Check(|n| mcp_page(n, EvidenceToolRows)),
        CodeProgram => Test(
            "server/src/mcp_compute/contract_tests.rs",
            "strict_fields_and_utf8_byte_limits",
        ),
        CodeRows | CodeBytes => Test(
            "server/src/mcp_compute/contract_tests.rs",
            "the_table_decides_between_the_standard_and_the_large_limits",
        ),
        CodeOutput => Test("compute-wire/tests/protocol.rs", "output_and_diagnostics"),
        CodeConnections => Test(
            "server/src/mcp_compute/queue_settings.rs",
            "explicit_queue_and_connection_budget",
        ),
        CodeWaiting | CodeTenant | CodeToken | CodeWaitMs => Test(
            "server/src/mcp_compute/queue_settings.rs",
            "queue_lengths_follow_replica_and_request_budgets",
        ),
        McpTurns => Check(|n| mcp_page(n, McpTurns)),
        WholeTableQueries => Internal("the console starts these queries one at a time"),
        AuditBytes => Test(
            "server/src/report_pages_tests.rs",
            "audit_bodies_count_the_exact_json_and_keep_metadata_independent",
        ),
        UsageRows => Send(|n| get(format!("/v1/reports/usage?limit={n}"))),
        ReportList => Send(|n| get(format!("/v1/reports/budgets?limit={n}"))),
        ConsoleList => Send(|n| get(format!("/v1/reports/console-actions?limit={n}"))),
        ConsoleBrowse => Send(|n| get(format!("/admin/tokens?limit={n}"))),
        ConsoleAudit => Send(|n| get(format!("/admin/audit?limit={n}"))),
        OrdinaryRequests | ControlReserve | HeavyRequests => Test(
            "server/src/limits_tests.rs",
            "changed_admission_bounds_move_the_report_and_the_refusal_together",
        ),
        PlaneRequests => {
            Check(|n| crate::admission::AdmissionConfig::new(n as usize, 0, 0).map(drop))
        }
        FilterValues => Check(|n| crate::metadata_filter::check_limits(n as usize, 1).map(drop)),
        FilterValueBytes => {
            Check(|n| crate::metadata_filter::check_limits(1, n as usize).map(drop))
        }
        CertifiedRecords => Check(|n| crate::curation::check_limits(n, 1, 1, 1)),
        CurationRecords => Check(|n| crate::curation::check_limits(1, n, 1, 1)),
        CurationText => Check(|n| crate::curation::check_limits(1, 1, n, CurationRecord.max())),
        CurationRecord => Check(|n| crate::curation::check_limits(1, 1, 1, n)),
        CertifiedBytes => Test(
            "server/src/certified_cases.rs",
            "candidate_contents_stay_within_the_stored_size",
        ),
        EvaluationQuestions => Check(|n| EvaluationQuestions.check(n)),
        EvaluationPage => Send(|n| get(format!("/v1/evaluations?limit={n}"))),
        ReviewPage | ReviewReason => Test(
            "server/src/curation/tests.rs",
            "review_console_identity_and_limits",
        ),
        DatabaseConnections => Check(|n| crate::config::check_db_max_conns(n as u32)),
        FindingRead => Internal("Server logs a warning, and a duplicate finding may be stored"),
        RegateAttempts => Internal("only simultaneous writes use up the attempts"),
    }
}

/// Status, limit notices and body of one answer.
async fn answered(app: &axum::Router, sent: Sent) -> (StatusCode, Vec<String>, String) {
    let management = [
        "/v1/reports",
        "/v1/access-tokens",
        "/v1/evaluations",
        "/admin",
    ];
    let management = sent.path.ends_with("/accesses")
        || sent.path.contains("/accesses?")
        || management.iter().any(|p| sent.path.starts_with(p));
    let request = Request::builder()
        .method(sent.method)
        .uri(&sent.path)
        .header(
            "authorization",
            if management { "Bearer m" } else { "Bearer w" },
        )
        .header("x-munarium-uid", "pat")
        .header("content-type", "application/json")
        .body(
            sent.body
                .map_or_else(Body::empty, |b| Body::from(b.to_string())),
        )
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let notices = response
        .headers()
        .get_all(crate::limit_notice::HEADER)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4 << 20).await.unwrap();
    (status, notices, String::from_utf8_lossy(&body).into_owned())
}

async fn state() -> Option<Arc<crate::state::AppState>> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("limits table test NOT RUN. MUNARIUM_TEST_DATABASE_URL is unset.");
        return None;
    };
    let tenant = format!("limits-{}", uuid::Uuid::new_v4().simple());
    let auth = AuthMode::Static(vec![
        ("m".into(), tenant.clone(), StaticRole::Mgmt),
        ("w".into(), tenant, StaticRole::Rw),
    ]);
    let mut config = test_config(Some(url), auth, false);
    config.token_secret = Some("limits-table-fixture-secret-0123456789".into());
    Some(crate::state::AppState::new(config).await.unwrap())
}

/// The report, the code that enforces each row and the answer must agree at
/// the maximum and one above it.
#[tokio::test]
async fn every_row_says_what_happens_outside_its_range() {
    let Some(state) = state().await else {
        return;
    };
    let app = crate::rest::router(state);
    let rows = {
        let (_, _, body) = answered(&app, get("/v1/limits")).await;
        serde_json::from_str::<Value>(&body).unwrap()["limits"].clone()
    };
    for (limit, row) in Limit::ALL.iter().copied().zip(rows.as_array().unwrap()) {
        let name = limit.definition().name;
        assert_eq!(row["name"], name);
        assert_eq!(row["out_of_range"], limit.out_of_range().text(), "{name}");
        let (most, over) = (limit.max(), limit.max().saturating_add(1));
        let bounded = limit.definition().maximum.is_some();
        match proof(limit) {
            Proof::Check(check) => {
                let low = limit.definition().minimum;
                check(low.max(1)).unwrap();
                if low > 0 {
                    assert!(check(low - 1).is_err(), "{name} below its minimum");
                }
                if bounded {
                    check(most).unwrap();
                    let refusal = check(over).unwrap_err();
                    assert!(refusal.contains(name), "{name}: {refusal}");
                }
            }
            Proof::Send(request) => {
                let (allowed, notices, body) = answered(&app, request(most)).await;
                assert!(notices.is_empty(), "{name}: {notices:?}");
                assert!(!body.contains(name), "{name}: {body}");
                let (status, notices, body) = answered(&app, request(over)).await;
                let notice =
                    |used| format!("limit={name}; requested={over}; used={used}; refused-from=1.8");
                match limit.out_of_range() {
                    OutOfRange::Refused => {
                        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
                        assert!(body.contains(name), "{name}: {body}");
                        assert!(notices.is_empty(), "{name}: {notices:?}");
                    }
                    OutOfRange::AdjustedUntilNext => {
                        assert_eq!(status, allowed, "{name}: {body}");
                        assert_eq!(notices, [notice(most)], "{name}: {status} {body}");
                    }
                    OutOfRange::AcceptedUntilNext => {
                        assert_eq!(status, allowed, "{name}: {body}");
                        assert_eq!(notices, [notice(over)], "{name}: {status} {body}");
                    }
                    OutOfRange::Adjusted => {
                        assert_eq!(status, StatusCode::OK, "{name}: {body}");
                        assert!(body.contains(name), "{name}: {body}");
                        assert!(notices.is_empty(), "{name}: {notices:?}");
                    }
                    OutOfRange::Capped => panic!("{name}: a caller sends this value"),
                }
            }
            Proof::Test(file, test) => {
                let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
                let source = fs::read_to_string(root.join(format!("munarium-{file}"))).unwrap();
                assert!(
                    source.contains(&format!("fn {test}(")),
                    "{name}: {file} has no {test}"
                );
            }
            Proof::Internal(reason) => assert!(!reason.is_empty(), "{name}"),
        }
    }
}

/// Requests whose field is not a page size, in both directions.
#[tokio::test]
async fn requests_outside_a_limit_get_one_notice() {
    let Some(state) = state().await else {
        return;
    };
    let app = crate::rest::router(state.clone());
    let turn = |k: u64| {
        let body = json!({"query": "q", "top_k": k});
        send("POST", "/v1/sessions/no-session/turns", body)
    };
    let before = Limit::TopK.notices();
    for (k, used) in [
        (0, Some(10)),
        (1, None),
        (100, None),
        (101, Some(101)),
        (5_000, Some(5_000)),
    ] {
        let (_, notices, _) = answered(&app, turn(k)).await;
        let expected: Vec<String> = used
            .map(|used| {
                format!("limit=session.top_k; requested={k}; used={used}; refused-from=1.8")
            })
            .into_iter()
            .collect();
        assert_eq!(notices, expected, "{k}");
    }
    assert!(Limit::TopK.notices() >= before + 3);
    let search = |k: u64| {
        let body = json!({"query": "q", "shape_ref": "article@1", "top_k": k});
        send("POST", "/v1/search", body)
    };
    let (_, notices, _) = answered(&app, search(0)).await;
    assert_eq!(
        notices,
        ["limit=search.top_k; requested=0; used=10; refused-from=1.8"]
    );
    let yaml = "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {name: absent}\nspec: {provider: ollama, endpoint: \"http://127.0.0.1:1\", models: {complete: [fixture]}}\n";
    let AuthMode::Static(tokens) = &state.config.auth else {
        unreachable!()
    };
    let tenant = tokens[0].1.clone();
    state.providers.apply(&tenant, yaml).await.unwrap();
    // Nothing answers at this address. The notice belongs to the request.
    for (asked, expected) in [
        (
            0,
            vec!["limit=tokens.complete_request; requested=0; used=1; refused-from=1.8"],
        ),
        (1, vec![]),
    ] {
        let complete = json!({"prompt": "q", "model": "fixture", "max_tokens": asked});
        let (_, notices, body) = answered(
            &app,
            send("POST", "/v1/providers/absent/complete", complete),
        )
        .await;
        assert_eq!(notices, expected, "{body}");
    }
    let metrics = crate::metrics::render(&state);
    assert!(metrics.contains("munarium_limit_notices_total{limit=\"session.top_k\"}"));
}

/// The gRPC bridge runs the REST route on the same task. The notice goes once
/// to the plane that the caller used.
#[tokio::test]
async fn grpc_callers_get_the_notice_of_the_rest_route_once() {
    let Some(state) = state().await else {
        return;
    };
    let app = crate::rest::router(state);
    let bridge = tower::service_fn(move |_: Request<Body>| {
        let app = app.clone();
        async move {
            let body = json!({"query": "q", "shape_ref": "article@1", "top_k": 101});
            let (_, inner, _) = answered(&app, send("POST", "/v1/search", body)).await;
            assert!(inner.is_empty(), "{inner:?}");
            Ok::<_, std::convert::Infallible>(axum::http::Response::new(Body::empty()))
        }
    });
    let call = crate::correlation::Grpc(bridge).oneshot(Request::new(Body::empty()));
    let response = call.await.unwrap();
    let notices: Vec<_> = response
        .headers()
        .get_all(crate::limit_notice::HEADER)
        .iter()
        .collect();
    assert_eq!(
        notices,
        ["limit=search.top_k; requested=101; used=100; refused-from=1.8"]
    );
}

#[test]
fn embedding_cache_keeps_the_latest_answers_within_its_bytes() {
    const VECTOR: usize = 256 * 1024;
    let answer = |n: usize| munarium_core::provider::EmbeddingResponse {
        vectors: vec![vec![n as f32; VECTOR]; 4],
        dimensions: VECTOR,
        request_hash: n.to_string(),
    };
    // Each answer takes 4 MiB, so 16 MiB hold three of them with their names.
    let most = 16 * 1024 * 1024;
    let providers =
        crate::providers_api::ProviderRegistry::new(crate::providers_api::RegistrySettings {
            pool: None,
            refresh_secs: 0,
            outbound: munarium_providers::outbound::OutboundPolicy::required(),
            cache_bytes: most,
        });
    for n in 0..8 {
        providers.cache_embedding("t", &n.to_string(), &answer(n));
        assert!(providers.cached_embeddings().1 <= most);
        // The first answer stays in use all the time.
        assert!(providers.cached_embedding("t", "0").is_some(), "{n}");
    }
    let kept: Vec<_> = (0..8)
        .filter(|n| providers.cached_embedding("t", &n.to_string()).is_some())
        .collect();
    assert_eq!(kept, [0, 6, 7]);
    let found = providers.cached_embedding("t", "7").unwrap();
    assert_eq!(
        (found.request_hash.as_str(), found.vectors[3][9]),
        ("7", 7.0)
    );
    assert!(providers.cached_embedding("other", "7").is_none());
}

/// The cache sizes come from their settings, and every report shows them.
#[tokio::test]
async fn cache_sizes_are_in_the_limits_and_in_the_scale_report() {
    let state = test_state_with_auth(None, AuthMode::Disabled).await;
    let report = crate::settings::limits::report(&state, "t").await.unwrap();
    let plan = crate::memory_plan::MemoryPlan::of(&state);
    let audit = report
        .limits
        .iter()
        .find(|row| row.name == "audit.memory_bytes");
    assert_eq!(audit.unwrap().value, Some(state.audit_memory.limit));
    assert_eq!(audit.unwrap().default, Some(state.audit_memory.default));
    assert_eq!(plan.audit_bytes, state.audit_memory.limit);
    for (name, cache, size) in [
        (
            "embedding.cache_bytes",
            "embedding",
            state.cache_sizes.embeddings,
        ),
        (
            "validation.cache_bytes",
            "validation",
            state.cache_sizes.validations,
        ),
        (
            "evidence.cache_bytes",
            "evidence",
            state.cache_sizes.evidence,
        ),
    ] {
        let row = report.limits.iter().find(|row| row.name == name).unwrap();
        assert_eq!(
            (row.value, row.default),
            (Some(size.limit), Some(size.default))
        );
        assert_eq!(row.source, size.source);
        let shown = plan.caches.iter().find(|c| c.cache == cache).unwrap();
        assert_eq!((shown.limit_bytes, shown.used_bytes), (size.limit, 0));
    }
    // Open indexes take memory only on a Server that reads artifacts.
    let name = "datastore.open_index_bytes";
    let row = report.limits.iter().find(|row| row.name == name).unwrap();
    assert_eq!((row.value, row.source.as_str()), (None, "inactive"));
    let open = munarium_retrieval::executor::L0Cache::new(1);
    let with = crate::memory_plan::MemoryPlan::with_indexes(&state, Some(&open));
    let indexes = state.cache_sizes.indexes.limit;
    assert_eq!(with.planned_bytes, plan.planned_bytes + indexes);
}

/// A list that Server cuts says so, and the same list at its length does not.
#[tokio::test]
async fn a_cut_list_says_so() {
    use munarium_proto::mmp::v1::{self as pb, admin_service_server::AdminService};
    let Some(state) = state().await else {
        return;
    };
    let pool = state.pg_pool().unwrap().clone();
    let AuthMode::Static(tokens) = &state.config.auth else {
        unreachable!()
    };
    let tenant = tokens[0].1.clone();
    let app = crate::rest::router(state.clone());
    let store = state.store_for(&tenant).await.unwrap();
    let memory = store.create_version(None, None).await.unwrap();
    let memory: &str = &memory;
    for (insert, remove, path, rows, most) in [
        (
            "INSERT INTO access_tokens (tenant_id, jti, uid, access_level, scopes, issued_by, expires_at)
             SELECT $1, 'tok-' || n, $2, 0, '{query}', 'test', now() FROM generate_series(1, 501) n",
            "DELETE FROM access_tokens WHERE tenant_id = $1 AND jti = 'tok-1'",
            "/v1/access-tokens".to_string(),
            "tokens",
            500,
        ),
        (
            "INSERT INTO index_build_jobs (tenant_id, job_id, kind, index_version_id, requested_by)
             SELECT $1, 'job-' || n, 'rebuild', 'index-' || n, $2 FROM generate_series(1, 51) n",
            "DELETE FROM index_build_jobs WHERE tenant_id = $1 AND job_id = 'job-1'",
            "/v1/index-build-jobs".to_string(),
            "jobs",
            50,
        ),
        (
            "INSERT INTO evidence_access (tenant_id, evidence_id, uid, kind, outcome, at)
             SELECT $1, 'ev-1', $2, 'rows', 'ok', to_timestamp(n) FROM generate_series(1, 3) n",
            "DELETE FROM evidence_access WHERE tenant_id = $1 AND at = to_timestamp(1)",
            "/v1/evidence/ev-1/accesses?limit=2".to_string(),
            "accesses",
            2,
        ),
        (
            "INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message)
             SELECT $1, $2, 1, 'rule-' || n, 'warn', 'm' FROM generate_series(1, 1001) n",
            "DELETE FROM gate_findings WHERE tenant_id = $1 AND rule_id = 'rule-1'",
            format!("/v1/versions/{memory}/findings"),
            "findings",
            1_000,
        ),
    ] {
        sqlx::query(insert)
            .bind(&tenant)
            .bind(memory)
            .execute(&pool)
            .await
            .unwrap();
        for cut in [true, false] {
            let (status, _, body) = answered(&app, get(path.clone())).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body[rows].as_array().unwrap().len(), most, "{path}");
            assert_eq!(body.get("truncated"), cut.then_some(&json!(true)), "{path}");
            if rows == "tokens" {
                let admin = crate::grpc_platform::AdminSvc {
                    state: state.clone(),
                };
                let mut all = tonic::Request::new(pb::ListAccessTokensRequest::default());
                let bearer = "Bearer m".parse().unwrap();
                all.metadata_mut().insert("authorization", bearer);
                let list = admin.list_access_tokens(all).await.unwrap().into_inner();
                assert_eq!((list.tokens.len(), list.truncated), (most, cut));
            }
            sqlx::query(remove)
                .bind(&tenant)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
