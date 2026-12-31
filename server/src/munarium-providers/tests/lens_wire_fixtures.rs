// SPDX-License-Identifier: Apache-2.0
//! Server provider consumer checks against the vendored Munarium Lens
//! candidate wire fixtures in `tests/fixtures/lens-wire-v1/`.
//!
//! Reads only files inside `server/` — never across the tree boundary into
//! `lens/`. The vendored directory is produced by `lens/scripts/wire_fixtures.py --out`
//! and never edited by hand.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::Response;
use axum::Router;
use munarium_core::inference::{
    permute_prefix, EmbedCall, FailureKind, InferenceEndpoint, InferenceFailure, RerankCall,
};
use munarium_providers::openai_compatible::{check_discovery, OpenAiCompatibleEndpoint};
use munarium_providers::outbound::OutboundPolicy;
use munarium_providers::{parse_provider_config, CredentialRef};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

mod lens_wire_cases;

const EXPECTED_FILES: [&str; 4] = [
    "VERSION",
    "consumer-replies.json",
    "refusals.json",
    "routes.json",
];
const LOCK_FILE: &str = "fixtures.lock";
const EXPECTED_BUNDLE: &str = "munarium-lens-wire-fixtures";
const EXPECTED_STATUS: &str = "candidate";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lens-wire-v1")
}

fn lock_problems(dir: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let lock_path = dir.join(LOCK_FILE);
    let Ok(lock_bytes) = std::fs::read(&lock_path) else {
        problems.push(format!("MISSING {LOCK_FILE}"));
        return problems;
    };
    let Ok(lock) = serde_json::from_slice::<Value>(&lock_bytes) else {
        problems.push(format!("INVALID_JSON {LOCK_FILE}"));
        return problems;
    };
    let Some(lock_obj) = lock.as_object() else {
        problems.push(format!("NOT_OBJECT {LOCK_FILE}"));
        return problems;
    };
    let keys: BTreeSet<&str> = lock_obj.keys().map(String::as_str).collect();
    let expected_keys: BTreeSet<&str> = ["bundle", "digest", "files", "status", "version"]
        .into_iter()
        .collect();
    if keys != expected_keys {
        problems.push(format!("UNEXPECTED_KEYS {keys:?}"));
        return problems;
    }
    if lock["bundle"].as_str() != Some(EXPECTED_BUNDLE) {
        problems.push(format!("UNEXPECTED_BUNDLE {}", lock["bundle"]));
    }
    if lock["status"].as_str() != Some(EXPECTED_STATUS) {
        problems.push(format!("UNEXPECTED_STATUS {}", lock["status"]));
    }
    let Some(files_obj) = lock["files"].as_object() else {
        problems.push("MISSING_FILES_MAP".to_string());
        return problems;
    };
    let listed: BTreeMap<String, String> = files_obj
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect();
    let listed_names: BTreeSet<&str> = listed.keys().map(String::as_str).collect();
    let expected_names: BTreeSet<&str> = EXPECTED_FILES.into_iter().collect();
    if listed_names != expected_names {
        problems.push(format!("UNEXPECTED_FILE_LIST {listed_names:?}"));
    }

    let mut on_disk = BTreeSet::new();
    match std::fs::read_dir(dir) {
        Err(error) => {
            problems.push(format!("READ_DIR_ERROR {error}"));
            return problems;
        }
        Ok(entries) => {
            for entry in entries {
                let entry = entry.expect("dir entry");
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if name == LOCK_FILE || name == "__pycache__" {
                    continue;
                }
                if !path.is_file() {
                    problems.push(format!("UNLISTED_NON_FILE {name}"));
                    continue;
                }
                on_disk.insert(name);
            }
        }
    }

    for (name, expected_hash) in &listed {
        match std::fs::read(dir.join(name)) {
            Err(error) => problems.push(format!("MISSING {name}: {error}")),
            Ok(bytes) => {
                if bytes.contains(&b'\r') {
                    problems.push(format!("CR_LINE_ENDING {name}"));
                }
                let actual = hex::encode(Sha256::digest(&bytes));
                if &actual != expected_hash {
                    problems.push(format!("MODIFIED {name}"));
                }
            }
        }
        on_disk.remove(name);
    }
    for extra in on_disk {
        problems.push(format!("UNLISTED {extra}"));
    }

    if let Ok(version_text) = std::fs::read_to_string(dir.join("VERSION")) {
        if Some(version_text.trim()) != lock["version"].as_str() {
            problems.push("VERSION_MISMATCH".to_string());
        }
    }

    let mut listing = String::new();
    for (name, hash) in &listed {
        listing.push_str(&format!("{hash}  {name}\n"));
    }
    let expected_digest = hex::encode(Sha256::digest(listing.as_bytes()));
    if lock["digest"].as_str() != Some(expected_digest.as_str()) {
        problems.push("DIGEST_MISMATCH".to_string());
    }

    problems
}

struct TempCopy(PathBuf);

impl TempCopy {
    fn from(source: &Path, label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "munarium-lens-wire-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp copy dir");
        for entry in std::fs::read_dir(source).expect("read source fixtures") {
            let path = entry.expect("entry").path();
            if path.is_file() {
                let name = path.file_name().expect("file name");
                std::fs::copy(&path, dir.join(name)).expect("copy fixture");
            }
        }
        Self(dir)
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_vendored_lens_fixtures_match_their_lock() {
    let dir = fixtures_dir();
    let problems = lock_problems(&dir);
    assert!(
        problems.is_empty(),
        "vendored Lens fixtures do not match {LOCK_FILE}; re-cut with lens/scripts/wire_fixtures.py --out\n{}",
        problems.join("\n")
    );

    // Negative controls on isolated copies.
    let modified = TempCopy::from(&dir, "modified");
    let mut bytes = std::fs::read(modified.0.join("routes.json")).unwrap();
    bytes.push(b' ');
    std::fs::write(modified.0.join("routes.json"), bytes).unwrap();
    assert!(
        lock_problems(&modified.0)
            .iter()
            .any(|p| p == "MODIFIED routes.json"),
        "modified file must fail lock verification"
    );

    let missing = TempCopy::from(&dir, "missing");
    std::fs::remove_file(missing.0.join("refusals.json")).unwrap();
    assert!(
        lock_problems(&missing.0)
            .iter()
            .any(|p| p.starts_with("MISSING refusals.json")),
        "missing file must fail lock verification"
    );

    let unlisted = TempCopy::from(&dir, "unlisted");
    std::fs::write(unlisted.0.join("extra.json"), "{}\n").unwrap();
    assert!(
        lock_problems(&unlisted.0)
            .iter()
            .any(|p| p == "UNLISTED extra.json"),
        "unlisted file must fail lock verification"
    );

    let bad_digest = TempCopy::from(&dir, "digest");
    let mut lock: Value =
        serde_json::from_slice(&std::fs::read(bad_digest.0.join(LOCK_FILE)).unwrap()).unwrap();
    lock["digest"] = Value::String("0".repeat(64));
    std::fs::write(
        bad_digest.0.join(LOCK_FILE),
        serde_json::to_string_pretty(&lock).unwrap() + "\n",
    )
    .unwrap();
    assert!(
        lock_problems(&bad_digest.0)
            .iter()
            .any(|p| p == "DIGEST_MISMATCH"),
        "changed aggregate digest must fail lock verification"
    );

    let no_lock = TempCopy::from(&dir, "nolock");
    std::fs::remove_file(no_lock.0.join(LOCK_FILE)).unwrap();
    assert!(
        lock_problems(&no_lock.0)
            .iter()
            .any(|p| p == "MISSING fixtures.lock"),
        "missing lock must fail verification"
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProducedDocument {
    #[allow(dead_code)]
    services: BTreeMap<String, Value>,
    cases: Vec<ProducedCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProducedCase {
    id: String,
    #[allow(dead_code)]
    service: String,
    request: ProducedRequest,
    response: WireResponse,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProducedRequest {
    method: String,
    path: String,
    authorization: String,
    #[allow(dead_code)]
    headers: BTreeMap<String, String>,
    body: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumerDocument {
    cases: Vec<ConsumerCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumerCase {
    id: String,
    operation: String,
    request: Option<String>,
    response: WireResponse,
    accept: bool,
    #[allow(dead_code)]
    rule: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Operation {
    Healthz,
    Readyz,
    Models,
    Embeddings,
    Rerank,
    Undocumented,
}

struct ReplayCase {
    file: &'static str,
    id: String,
    operation: Operation,
    needs_bearer: bool,
    request_body: Option<String>,
    response: WireResponse,
    /// Whether the profile lets a consumer use the reply.
    accept: bool,
}

fn operation_for_route(method: &str, path: &str) -> Operation {
    match (method, path) {
        ("GET", "/healthz") => Operation::Healthz,
        ("GET", "/readyz") => Operation::Readyz,
        ("GET", "/v1/models") => Operation::Models,
        ("POST", "/v1/embeddings") => Operation::Embeddings,
        ("POST", "/v1/rerank") => Operation::Rerank,
        _ => Operation::Undocumented,
    }
}

fn load_all_cases(dir: &Path) -> Vec<ReplayCase> {
    let mut out = Vec::new();
    for file in ["routes.json", "refusals.json"] {
        let doc: ProducedDocument =
            serde_json::from_str(&std::fs::read_to_string(dir.join(file)).unwrap())
                .unwrap_or_else(|e| panic!("{file}: {e}"));
        for case in doc.cases {
            let operation = operation_for_route(&case.request.method, &case.request.path);
            out.push(ReplayCase {
                file,
                id: case.id,
                operation,
                needs_bearer: case.request.authorization == "valid",
                request_body: case.request.body,
                accept: (200..300).contains(&case.response.status),
                response: case.response,
            });
        }
    }
    let consumer: ConsumerDocument =
        serde_json::from_str(&std::fs::read_to_string(dir.join("consumer-replies.json")).unwrap())
            .expect("consumer-replies.json");
    for case in consumer.cases {
        let operation = match case.operation.as_str() {
            "readyz" => Operation::Readyz,
            "models" => Operation::Models,
            "embeddings" => Operation::Embeddings,
            "rerank" => Operation::Rerank,
            other => panic!("{}: unknown operation {other}", case.id),
        };
        out.push(ReplayCase {
            file: "consumer-replies.json",
            id: case.id,
            operation,
            needs_bearer: false,
            request_body: case.request,
            response: case.response,
            accept: case.accept,
        });
    }
    out
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

#[derive(Default)]
struct StubState {
    next_response: Option<WireResponse>,
    captured: Option<CapturedRequest>,
}

async fn stub_handler(
    State(state): State<Arc<Mutex<StubState>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut guard = state.lock().unwrap();
    let captured_headers = headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
        })
        .collect();
    guard.captured = Some(CapturedRequest {
        method: method.as_str().to_owned(),
        path: uri.path().to_owned(),
        headers: captured_headers,
        body: String::from_utf8(body.to_vec()).unwrap(),
    });
    let fixture = guard
        .next_response
        .take()
        .expect("stub response must be staged before call");
    drop(guard);

    let mut builder = Response::builder().status(StatusCode::from_u16(fixture.status).unwrap());
    for (name, value) in &fixture.headers {
        builder = builder.header(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    builder.body(axum::body::Body::from(fixture.body)).unwrap()
}

fn build_endpoint(base: &str, with_bearer: bool) -> OpenAiCompatibleEndpoint {
    let yaml = format!(
        "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: lens-fixture}}\n\
         spec:\n  provider: openai-compatible\n  endpoint: {base}\n  models:\n    embed: [lens-reference/embedding-v1-8d]\n    rerank: [lens-reference/rerank-v1]\n  \
         inference: {{embedDimensions: 8, allowTestBackend: true}}\n  budgets: {{dailyTotalTokens: 10000}}\n"
    );
    let mut doc = parse_provider_config(&yaml).unwrap();
    if with_bearer {
        std::env::set_var("MUNARIUM_TEST_LENS_FIXTURE_BEARER", "fixture-test-bearer");
        doc.spec.credential_ref = Some(CredentialRef::Env {
            env: "MUNARIUM_TEST_LENS_FIXTURE_BEARER".into(),
        });
    }
    OpenAiCompatibleEndpoint::new(&doc.spec, &OutboundPolicy::plaintext_allowed()).unwrap()
}

/// A discovery entry: id, stage, `retrieval_model`, dimensions.
type Listed = (
    &'static str,
    Option<&'static str>,
    Option<bool>,
    Option<u64>,
);

/// What Server does with a reply. Server owns these; the fixtures do not.
#[derive(Clone, Copy)]
enum ExpectedOutcome {
    /// Route or method that `OpenAiCompatibleEndpoint` does not call
    /// (`/healthz`, `/readyz`, or undocumented route/method refusals).
    /// `munarium-server` reads `/readyz`; its inference tests replay those.
    NotCalledByProviderClient,
    /// `GET /v1/models` succeeds and returns exactly these entries.
    Models(&'static [Listed]),
    /// `GET /v1/models` succeeds and `check_discovery`, asked for the 8-dimension
    /// reference embedding model as a retrieval model, refuses with this reason.
    DiscoveryRefused(&'static str),
    /// `POST /v1/embeddings` succeeds with these vectors and reported tokens.
    EmbedOk(&'static [&'static [f32]], Option<u64>),
    /// `POST /v1/rerank` succeeds with this order and these reported tokens.
    RerankOk(&'static [usize], Option<u64>),
    /// The call fails with the exact typed `InferenceFailure` and retryability.
    Failure(FailureKind, &'static str, bool),
}

use ExpectedOutcome::*;

/// Every refusal Lens sends on the routes this client calls, and what Server
/// makes of it. The last flag records whether the failure kind and reason
/// allow another attempt. The retry deadline and headers can still stop it.
const REFUSALS: [(u16, &str, ExpectedOutcome); 11] = [
    (
        401,
        "service_auth_required",
        Failure(FailureKind::Unavailable, "service_auth_required", false),
    ),
    (
        415,
        "unsupported_media_type",
        Failure(FailureKind::Unavailable, "rejected_request", false),
    ),
    (
        413,
        "body_too_large",
        Failure(FailureKind::InputTooLarge, "endpoint_limit", false),
    ),
    (
        400,
        "invalid_request",
        Failure(FailureKind::Unavailable, "rejected_request", false),
    ),
    (
        503,
        "inference_unavailable",
        Failure(FailureKind::Unavailable, "inference_unavailable", false),
    ),
    (
        404,
        "model_not_found",
        Failure(FailureKind::Unconfigured, "unknown_model", false),
    ),
    (
        413,
        "too_many_items",
        Failure(FailureKind::InputTooLarge, "endpoint_limit", false),
    ),
    (
        413,
        "input_too_long",
        Failure(FailureKind::InputTooLarge, "endpoint_limit", false),
    ),
    (
        413,
        "batch_too_large",
        Failure(FailureKind::InputTooLarge, "endpoint_limit", false),
    ),
    (
        503,
        "overloaded",
        Failure(FailureKind::Unavailable, "overloaded", true),
    ),
    (
        500,
        "inference_failed",
        Failure(FailureKind::Unavailable, "inference_failed", false),
    ),
];

const EMBED_ENTRY: Listed = (
    "lens-reference/embedding-v1-8d",
    Some("embedding"),
    Some(false),
    Some(8),
);
const RERANK_ENTRY: Listed = (
    "lens-reference/rerank-v1",
    Some("reranking"),
    Some(false),
    None,
);
/// The reference vectors for "a" and for an input without a token.
const A: &[f32] = &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
const EMPTY: &[f32] = &[0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0];
/// The reference vector for the one long word that fills a body to its limit.
const X: &[f32] = &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];

const fn invalid(reason: &'static str) -> ExpectedOutcome {
    Failure(FailureKind::InvalidResponse, reason, false)
}

/// What Server does with each case of routes.json and consumer-replies.json on
/// a route this client calls, by case id.
const BY_ID: &[(&str, ExpectedOutcome)] = &[
    // routes.json
    ("models_both_stages", Models(&[EMBED_ENTRY, RERANK_ENTRY])),
    ("models_authenticated", Models(&[EMBED_ENTRY, RERANK_ENTRY])),
    ("models_embedding_only", Models(&[EMBED_ENTRY])),
    ("models_empty_when_none_ready", Models(&[])),
    (
        "embeddings_basic_with_empty_input",
        EmbedOk(&[A, EMPTY], Some(2)),
    ),
    (
        "embeddings_fractional_values",
        EmbedOk(
            &[
                &[0.0, 0.0, 0.0, 0.0, 0.70710677, 0.70710677, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 0.0, 0.8944272, 0.4472136, 0.0, 0.0],
            ],
            Some(5),
        ),
    ),
    ("embeddings_authenticated", EmbedOk(&[A], Some(1))),
    ("embeddings_at_exact_limits", EmbedOk(&[A, A, A], Some(10))),
    ("embeddings_body_at_exact_limit", EmbedOk(&[X], Some(1))),
    // Server always sends a deadline it can still meet. Lens ignores the header.
    ("embeddings_spent_deadline_ignored", EmbedOk(&[A], Some(1))),
    (
        "embeddings_unreadable_deadline_ignored",
        EmbedOk(&[A], Some(1)),
    ),
    (
        "rerank_ties_at_exact_limits_and_deadline",
        RerankOk(&[1, 0, 2], Some(10)),
    ),
    ("rerank_body_at_exact_limit", RerankOk(&[0], Some(2))),
    ("rerank_spent_deadline_ignored", RerankOk(&[0], Some(2))),
    (
        "rerank_unreadable_deadline_ignored",
        RerankOk(&[0], Some(2)),
    ),
    (
        "rerank_authenticated_with_empty_document",
        RerankOk(&[1, 0], Some(3)),
    ),
    // consumer-replies.json: embeddings
    (
        "embed_reversed_rows_restored",
        EmbedOk(&[A, EMPTY], Some(2)),
    ),
    ("embed_omitted_model_and_usage", EmbedOk(&[A], None)),
    (
        "embed_count_mismatch_missing_index",
        invalid("count_mismatch"),
    ),
    ("embed_duplicate_index", invalid("duplicate_index")),
    ("embed_index_out_of_range", invalid("index_out_of_range")),
    ("embed_negative_index", invalid("index_out_of_range")),
    ("embed_dimension_mismatch", invalid("dimension_mismatch")),
    ("embed_overflow_f32_nonfinite", invalid("nonfinite")),
    ("embed_non_numeric_value", invalid("nonfinite")),
    ("embed_model_mismatch", invalid("model_mismatch")),
    ("embed_missing_data", invalid("missing_data")),
    ("embed_missing_index", invalid("missing_index")),
    ("embed_missing_embedding", invalid("missing_embedding")),
    ("embed_malformed_json", invalid("malformed_json")),
    (
        "embed_unknown_refusal_code_503",
        Failure(FailureKind::Unavailable, "status_503", true),
    ),
    (
        "embed_unknown_refusal_code_401",
        Failure(FailureKind::Unavailable, "unauthorized", false),
    ),
    (
        "embed_non_lens_code_deadline_exceeded",
        Failure(FailureKind::DeadlineExceeded, "endpoint_deadline", false),
    ),
    (
        "embed_non_lens_code_unknown_profile",
        Failure(FailureKind::Unconfigured, "unknown_model", false),
    ),
    (
        "embed_non_lens_code_unknown_model",
        Failure(FailureKind::Unconfigured, "unknown_model", false),
    ),
    (
        "embed_non_lens_code_unauthorized",
        Failure(FailureKind::Unavailable, "unauthorized", false),
    ),
    (
        "embed_non_lens_code_forbidden",
        Failure(FailureKind::Unavailable, "unauthorized", false),
    ),
    // consumer-replies.json: rerank
    (
        "rerank_scrambled_ties_and_ignored_document",
        RerankOk(&[1, 0, 2], Some(10)),
    ),
    ("rerank_negative_zero_tie", RerankOk(&[0, 1], Some(4))),
    (
        "rerank_count_mismatch_missing_index",
        invalid("count_mismatch"),
    ),
    ("rerank_duplicate_index", invalid("duplicate_index")),
    ("rerank_index_out_of_range", invalid("index_out_of_range")),
    ("rerank_negative_index", invalid("index_out_of_range")),
    ("rerank_non_numeric_score", invalid("nonfinite")),
    ("rerank_model_mismatch", invalid("model_mismatch")),
    ("rerank_missing_results", invalid("missing_results")),
    ("rerank_missing_index", invalid("missing_index")),
    ("rerank_reply_malformed_json", invalid("malformed_json")),
    ("rerank_omitted_model_and_usage", RerankOk(&[0], None)),
    (
        "rerank_unknown_refusal_code_429",
        Failure(FailureKind::Unavailable, "status_429", true),
    ),
    // consumer-replies.json: discovery
    (
        "models_minimal_non_lens_entry",
        Models(&[("external-embed", None, None, None)]),
    ),
    (
        "models_retrieval_model_false",
        DiscoveryRefused("not_a_retrieval_model"),
    ),
    ("models_wrong_stage", DiscoveryRefused("stage_mismatch")),
    (
        "models_wrong_dimensions",
        DiscoveryRefused("dimension_mismatch"),
    ),
    ("models_missing_data", invalid("missing_data")),
    ("models_missing_model_id", invalid("missing_model_id")),
    ("models_malformed_json", invalid("malformed_json")),
];

/// The expected outcome of `case`, or `None` when Server has not decided one.
fn expected_outcome(case: &ReplayCase) -> Option<ExpectedOutcome> {
    if matches!(
        case.operation,
        Operation::Healthz | Operation::Readyz | Operation::Undocumented
    ) {
        return Some(NotCalledByProviderClient);
    }
    if case.file == "refusals.json" {
        let body: Value = serde_json::from_str(&case.response.body).ok()?;
        return REFUSALS
            .iter()
            .find(|(status, code, _)| *status == case.response.status && body["code"] == *code)
            .map(|(_, _, outcome)| *outcome);
    }
    BY_ID
        .iter()
        .find(|(id, _)| *id == case.id)
        .map(|(_, outcome)| *outcome)
}

fn parse_embed_call(request_body: Option<&str>) -> (String, Vec<String>) {
    let default = || {
        (
            "lens-reference/embedding-v1-8d".to_owned(),
            vec!["a".to_owned()],
        )
    };
    let Some(raw) = request_body else {
        return default();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return default();
    };
    let Some(model) = map.get("model").and_then(Value::as_str) else {
        return default();
    };
    let Some(inputs) = map
        .get("input")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()
        })
        .filter(|inputs| !inputs.is_empty())
    else {
        return default();
    };
    (model.to_owned(), inputs)
}

fn parse_rerank_call(request_body: Option<&str>) -> (String, String, Vec<String>) {
    let default = || {
        (
            "lens-reference/rerank-v1".to_owned(),
            "alpha".to_owned(),
            vec!["first".to_owned()],
        )
    };
    let Some(raw) = request_body else {
        return default();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return default();
    };
    let Some(model) = map.get("model").and_then(Value::as_str) else {
        return default();
    };
    let Some(query) = map.get("query").and_then(Value::as_str) else {
        return default();
    };
    let Some(documents) = map
        .get("documents")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()
        })
        .filter(|docs| !docs.is_empty())
    else {
        return default();
    };
    (model.to_owned(), query.to_owned(), documents)
}

/// The parts every request shares: route, deadline and credential.
fn assert_captured_request(
    case: &ReplayCase,
    captured: &CapturedRequest,
    method: &str,
    path: &str,
) {
    assert_eq!(captured.method, method, "{}: method", case.id);
    assert_eq!(captured.path, path, "{}: path", case.id);
    let deadline_ms = captured
        .headers
        .get("x-munarium-deadline-ms")
        .and_then(|v| v.parse::<u64>().ok());
    assert!(
        deadline_ms.is_some_and(|ms| ms > 0),
        "{}: expected positive x-munarium-deadline-ms header",
        case.id
    );
    let bearer = case.needs_bearer.then_some("Bearer fixture-test-bearer");
    assert_eq!(
        captured.headers.get("authorization").map(String::as_str),
        bearer,
        "{}: authorization header",
        case.id
    );
}

fn assert_captured_post_request(case: &ReplayCase, captured: &CapturedRequest, path: &str) {
    assert_captured_request(case, captured, "POST", path);
    assert_eq!(
        captured.headers.get("content-type").map(String::as_str),
        Some("application/json"),
        "{}: content-type header",
        case.id
    );
    let expected_json: Value = serde_json::from_str(
        case.request_body
            .as_deref()
            .expect("accepted POST fixture must carry request JSON"),
    )
    .expect("fixture request JSON");
    let actual_json: Value = serde_json::from_str(&captured.body).expect("client request JSON");
    assert_eq!(
        actual_json, expected_json,
        "{}: Server outbound request JSON must match fixture request",
        case.id
    );
}

#[tokio::test]
async fn every_vendored_fixture_case_has_an_explicit_server_outcome() {
    let dir = fixtures_dir();
    lens_wire_cases::assert_exact(&dir);
    let cases = load_all_cases(&dir);

    let ids: BTreeSet<&str> = cases.iter().map(|case| case.id.as_str()).collect();
    assert_eq!(ids.len(), cases.len(), "fixture ids must be unique");
    let missing: Vec<&str> = cases
        .iter()
        .filter(|case| expected_outcome(case).is_none())
        .map(|case| case.id.as_str())
        .collect();
    assert!(
        missing.is_empty(),
        "decide what Server does with these fixture cases: {missing:#?}"
    );
    let unused: Vec<&str> = BY_ID
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| !ids.contains(id))
        .collect();
    assert!(unused.is_empty(), "no such fixture case: {unused:#?}");
    for (status, code, _) in REFUSALS {
        let body = format!(r#""code":"{code}""#);
        assert!(
            cases
                .iter()
                .any(|case| case.response.status == status && case.response.body.contains(&body)),
            "no fixture case sends {status} {code}"
        );
    }

    let stub = Arc::new(Mutex::new(StubState::default()));
    let app = Router::new()
        .fallback(stub_handler)
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base = format!("http://{addr}/v1");
    let plain_client = build_endpoint(&base, false);
    let auth_client = build_endpoint(&base, true);
    let deadline = || Instant::now() + Duration::from_secs(5);

    for case in &cases {
        let expected = expected_outcome(case).unwrap();
        if matches!(expected, NotCalledByProviderClient) {
            continue;
        }
        assert_eq!(
            matches!(expected, Models(_) | EmbedOk(..) | RerankOk(..)),
            case.accept,
            "{}: Server and the profile disagree on whether the reply is usable",
            case.id
        );

        {
            let mut guard = stub.lock().unwrap();
            guard.captured = None;
            guard.next_response = Some(case.response.clone());
        }
        let client = if case.needs_bearer {
            &auth_client
        } else {
            &plain_client
        };

        match (case.operation, expected) {
            (Operation::Models, Models(entries)) => {
                let discovered = client
                    .models(deadline())
                    .await
                    .unwrap_or_else(|e| panic!("{}: expected models Ok, got {e:?}", case.id));
                let actual: Vec<_> = discovered
                    .iter()
                    .map(|m| {
                        (
                            m.id.as_str(),
                            m.stage.as_deref(),
                            m.retrieval_model,
                            m.dimensions,
                        )
                    })
                    .collect();
                assert_eq!(actual, entries, "{}: discovered models", case.id);
                let captured = stub.lock().unwrap().captured.clone();
                let captured = captured.expect("captured models request");
                assert_captured_request(case, &captured, "GET", "/v1/models");
            }
            (Operation::Models, DiscoveryRefused(reason)) => {
                let discovered = client
                    .models(deadline())
                    .await
                    .unwrap_or_else(|e| panic!("{}: expected models Ok, got {e:?}", case.id));
                let actual =
                    check_discovery(&discovered, EMBED_ENTRY.0, "embedding", Some(8), false);
                assert_eq!(actual, Err(reason), "{}: discovery check", case.id);
            }
            (Operation::Models, Failure(kind, reason, retryable)) => {
                let err = client
                    .models(deadline())
                    .await
                    .expect_err(&format!("{}: expected models failure", case.id));
                assert_eq!(
                    err,
                    InferenceFailure::new(kind, reason),
                    "{}: failure classification",
                    case.id
                );
                assert_eq!(err.retryable(), retryable, "{}: retryable", case.id);
            }
            (Operation::Embeddings, EmbedOk(expected_vectors, usage_tokens)) => {
                let (model, inputs) = parse_embed_call(case.request_body.as_deref());
                let reply = client
                    .embed(EmbedCall {
                        model: &model,
                        inputs: &inputs,
                        dimensions: 8,
                        deadline: deadline(),
                    })
                    .await
                    .unwrap_or_else(|e| panic!("{}: expected embed Ok, got {e:?}", case.id));
                assert_eq!(
                    reply.vectors.len(),
                    expected_vectors.len(),
                    "{}: vector count",
                    case.id
                );
                for (i, (actual, expected_vec)) in reply
                    .vectors
                    .iter()
                    .zip(expected_vectors.iter())
                    .enumerate()
                {
                    assert_eq!(actual.as_slice(), *expected_vec, "{}: vector {i}", case.id);
                }
                assert_eq!(
                    reply.usage.input_tokens, usage_tokens,
                    "{}: usage tokens",
                    case.id
                );
                let captured = stub
                    .lock()
                    .unwrap()
                    .captured
                    .clone()
                    .expect("captured embed request");
                assert_captured_post_request(case, &captured, "/v1/embeddings");
            }
            (Operation::Embeddings, Failure(kind, reason, retryable)) => {
                let (model, inputs) = parse_embed_call(case.request_body.as_deref());
                let err = client
                    .embed(EmbedCall {
                        model: &model,
                        inputs: &inputs,
                        dimensions: 8,
                        deadline: deadline(),
                    })
                    .await
                    .expect_err(&format!("{}: expected embed failure", case.id));
                assert_eq!(
                    err,
                    InferenceFailure::new(kind, reason),
                    "{}: failure classification",
                    case.id
                );
                assert_eq!(err.retryable(), retryable, "{}: retryable", case.id);
            }
            (Operation::Rerank, RerankOk(expected_order, usage_tokens)) => {
                let (model, query, documents) = parse_rerank_call(case.request_body.as_deref());
                let reply = client
                    .rerank(RerankCall {
                        model: &model,
                        query: &query,
                        documents: &documents,
                        deadline: deadline(),
                    })
                    .await
                    .unwrap_or_else(|e| panic!("{}: expected rerank Ok, got {e:?}", case.id));
                assert_eq!(reply.order, expected_order, "{}: rerank order", case.id);
                let body: serde_json::Value = serde_json::from_str(&case.response.body).unwrap();
                assert_eq!(reply.scores.len(), documents.len());
                for row in body["results"].as_array().unwrap() {
                    let i = row["index"].as_u64().unwrap() as usize;
                    assert_eq!(
                        reply.scores[i],
                        row["relevance_score"].as_f64().unwrap(),
                        "{}",
                        case.id
                    );
                }
                assert_eq!(
                    reply.usage.input_tokens, usage_tokens,
                    "{}: usage tokens",
                    case.id
                );
                // Confirm citation and original passage identity are preserved
                // through `permute_prefix` regardless of any extra response fields.
                let tagged: Vec<(String, String)> = documents
                    .iter()
                    .enumerate()
                    .map(|(i, text)| (format!("cit-{i}"), text.clone()))
                    .collect();
                let reordered =
                    permute_prefix(tagged.clone(), &reply.order).expect("valid rerank permutation");
                let expected_tagged: Vec<(String, String)> =
                    expected_order.iter().map(|&i| tagged[i].clone()).collect();
                assert_eq!(
                    reordered, expected_tagged,
                    "{}: citation identity must follow permutation without altering text",
                    case.id
                );
                let captured = stub
                    .lock()
                    .unwrap()
                    .captured
                    .clone()
                    .expect("captured rerank request");
                assert_captured_post_request(case, &captured, "/v1/rerank");
            }
            (Operation::Rerank, Failure(kind, reason, retryable)) => {
                let (model, query, documents) = parse_rerank_call(case.request_body.as_deref());
                let err = client
                    .rerank(RerankCall {
                        model: &model,
                        query: &query,
                        documents: &documents,
                        deadline: deadline(),
                    })
                    .await
                    .expect_err(&format!("{}: expected rerank failure", case.id));
                assert_eq!(
                    err,
                    InferenceFailure::new(kind, reason),
                    "{}: failure classification",
                    case.id
                );
                assert_eq!(err.retryable(), retryable, "{}: retryable", case.id);
            }
            (op, _) => panic!("{}: {op:?} cannot have this outcome", case.id),
        }
    }

    server.abort();
}
