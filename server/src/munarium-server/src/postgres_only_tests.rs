// SPDX-License-Identifier: Apache-2.0
//! Calls every route of the OpenAPI document on the memory store, with the
//! smallest request that its schema allows. A route that asks for PostgreSQL
//! and is not listed fails here, and so does a listed route that answers.
//!
//! Four limits. It does not see a route that is missing from the document. It
//! sends no optional fields. It takes "not found" for an answer, so a route
//! that looks up a record of the memory store first needs a request in
//! `exact`. And it knows a refusal only by its status or its error event.

use super::*;
use crate::config::{AuthMode, StaticRole};
use axum::{body::Body, http::Request};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tower::ServiceExt;

const SHAPE: &str = include_str!("../../../runbooks/shapes/case-filings.yaml");
const RUNBOOK: &str = include_str!("../../../runbooks/applications/customer-support.yaml");

/// Routes that refuse the sample request before they ask for any store. Read
/// by hand: each has a memory store or needs none. The platform routes want a
/// peer certificate. The change of a quota wants an operator, and Server does
/// not start with one on the memory store.
const CHECKED_FIRST: &[&str] = &[
    "GET /v1/capabilities",
    "POST /v1/budgets/{id}/adjustments",
    "POST /v1/chronology-rules",
    "POST /v1/evidence",
    "POST /v1/platform/{tenant}/activation",
    "GET /v1/platform/{tenant}/authority",
    "POST /v1/platform/{tenant}/authority",
    "POST /v1/platform/{tenant}/records",
    "POST /v1/versions/{version_id}/findings",
    "POST /v1/versions/{version_id}/ingests",
    "PUT /v1/evidence/{evidence_id}/bytes",
    "PUT /v1/quotas",
];

/// The smallest value that satisfies `schema`.
fn sample(spec: &Value, schema: &Value) -> Value {
    if let Some(name) = schema["$ref"].as_str() {
        return sample(spec, spec.pointer(&name[1..]).expect("schema"));
    }
    if let Some(value) = schema["enum"].get(0) {
        return value.clone();
    }
    if let Some(parts) = schema["allOf"].as_array() {
        let mut all = serde_json::Map::new();
        for part in parts {
            if let Value::Object(fields) = sample(spec, part) {
                all.extend(fields);
            }
        }
        return all.into();
    }
    for choice in ["oneOf", "anyOf"] {
        if let Some(parts) = schema[choice].as_array() {
            let part = parts.iter().find(|p| p["type"] != "null").unwrap();
            return sample(spec, part);
        }
    }
    let kind = match &schema["type"] {
        Value::Array(kinds) => kinds.iter().find(|k| *k != "null").unwrap(),
        kind => kind,
    };
    match kind.as_str() {
        Some("array") => json!([]),
        Some("integer" | "number") => json!(1),
        Some("boolean") => json!(false),
        Some("string") => match schema["format"].as_str() {
            Some("date-time") => json!("2026-01-01T00:00:00Z"),
            Some("date") => json!("2026-01-01"),
            _ => json!("a"),
        },
        _ => {
            let required = schema["required"].as_array();
            let fields = required.into_iter().flatten().filter_map(|name| {
                let name = name.as_str()?;
                Some((name.to_owned(), sample(spec, &schema["properties"][name])))
            });
            Value::Object(fields.collect())
        }
    }
}

/// Requests for the routes that check more than their schema says.
fn exact(route: &str) -> Option<Value> {
    let hash = "a".repeat(64);
    let file = json!({
        "filename": "a.txt", "sha256": hash, "bytes_len": 1, "media_type": "text/plain"
    });
    Some(match route {
        "POST /v1.2/answers" => json!({"question": "q", "sources": [{
            "id": "s", "collection": "c", "index_version": "v", "source_id": "s",
            "source_path": "a.txt", "source_content_hash": hash, "text": "t"
        }]}),
        "POST /v1.2/query" => json!({"question": "q", "collections": ["c"]}),
        "POST /v1/access-tokens" => {
            json!({"uid": "u", "access_level": 0, "scopes": ["query"]})
        }
        "POST /v1/collections" => json!({"name": "c", "shape_ref": "case-filings@1"}),
        "POST /v1/command-recovery" => json!({"mode": "guarded-v1"}),
        "POST /v1/index-artifacts/{index_version_id}/bind" => {
            json!({"slot": "staged", "artifact_id": "a"})
        }
        "POST /v1/ingest/batch" | "POST /v1/ingest/bulk/{bulk_id}/chunk" => json!({"files": [
            {"filename": "a.txt", "media_type": "text/plain", "content_base64": "YQ=="}
        ]}),
        "POST /v1/ingest/bulk" => json!({"files": [file]}),
        "POST /v1/ingest/bulk/{bulk_id}/parts" => json!({"part": 1, "files": [file]}),
        "POST /v1/max-tokens" => {
            serde_json::to_value(munarium_api_types::MaxTokensBudgets::default()).unwrap()
        }
        "POST /v1/providers" => "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\n\
             metadata: {name: local}\nspec:\n  provider: ollama\n  endpoint: http://127.0.0.1:9\n  \
             models: {fast: m, capable: m}\n"
            .into(),
        "POST /v1/runbooks" => RUNBOOK.into(),
        "POST /v1/shapes" => SHAPE.into(),
        _ => return None,
    })
}

fn uri(route: &str, path: &str, operation: &Value, spec: &Value) -> String {
    let parameters = operation["parameters"].as_array().into_iter().flatten();
    let mut query = Vec::new();
    for p in parameters.clone() {
        if p["in"] == "query" && p["required"] == true {
            let value = match (route, p["name"].as_str().unwrap()) {
                ("GET /v1/reports/budget-usage", "day") => "2026-01-01".into(),
                ("GET /v1/reports/money", _) => "2026-01-01T00:00:00Z".into(),
                _ => sample(spec, &p["schema"]),
            };
            let value = value.as_str().map_or(value.to_string(), str::to_owned);
            query.push(format!("{}={value}", p["name"].as_str().unwrap()));
        }
    }
    let path: Vec<_> = path
        .split('/')
        .map(|part| match part {
            // The removal of a runbook asks for an exact version.
            "{name}" if route.ends_with("remove-request") => "a@1",
            part if part.starts_with('{') => {
                let name = part.trim_matches(['{', '}']);
                let mut numbers = parameters
                    .clone()
                    .filter(|p| p["schema"]["type"] == "integer");
                match numbers.any(|p| p["in"] == "path" && p["name"] == name) {
                    true => "1",
                    false => "a",
                }
            }
            part => part,
        })
        .collect();
    format!("{}?{}", path.join("/"), query.join("&"))
}

async fn memory_state() -> Arc<AppState> {
    let auth = AuthMode::Static(vec![
        ("w".into(), "t".into(), StaticRole::Rw),
        ("m".into(), "t".into(), StaticRole::Mgmt),
    ]);
    let mut config = crate::providers_api::usage_tests::test_config(None, auth, false);
    config.token_secret = Some(vec![47; 32]);
    AppState::new(config).await.unwrap()
}

/// The status and text of every documented route on the memory store.
async fn answers() -> BTreeMap<String, (u16, String)> {
    let state = memory_state().await;
    let app = crate::rest::router(state);
    let spec = serde_json::to_value(crate::openapi::doc()).unwrap();
    let mut routes: Vec<(String, &String, &Value)> = Vec::new();
    for (path, methods) in spec["paths"].as_object().unwrap() {
        for (method, operation) in methods.as_object().unwrap() {
            if operation.is_object() && operation.get("responses").is_some() {
                let route = format!("{} {path}", method.to_uppercase());
                routes.push((route, path, operation));
            }
        }
    }
    // A collection needs its shape.
    routes.sort_by_key(|(route, ..)| (route != "POST /v1/shapes", route.clone()));
    let mut out = BTreeMap::new();
    for (route, path, operation) in routes {
        let method = route.split(' ').next().unwrap();
        let content = operation["requestBody"]["content"].as_object();
        let (media, body) = match content.and_then(|c| c.iter().next()) {
            Some((media, content)) => {
                let body = exact(&route).unwrap_or_else(|| sample(&spec, &content["schema"]));
                let text = match body {
                    Value::String(text) if !media.contains("json") => text,
                    body => body.to_string(),
                };
                (media.as_str(), text)
            }
            None => ("application/json", String::new()),
        };
        let mut answer = (0, String::new());
        // The last one has the form of an application key.
        for token in ["w", "m", "key-a.secret"] {
            let request = Request::builder()
                .method(method)
                .uri(uri(&route, path, operation, &spec))
                .header("authorization", format!("Bearer {token}"))
                .header("x-munarium-uid", "tester")
                .header("idempotency-key", route.replace(' ', "-"))
                .header("content-type", media)
                .body(Body::from(body.clone()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 8 << 20)
                .await
                .unwrap();
            answer = (status, String::from_utf8_lossy(&bytes).into_owned());
            if !matches!(status, 401 | 403) {
                break;
            }
        }
        out.insert(route, answer);
    }
    out
}

/// Every difference between the real answers and a list of features.
fn differences(answers: &BTreeMap<String, (u16, String)>, features: &[&Feature]) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut listed = BTreeSet::new();
    for feature in features {
        for route in feature.routes {
            if !listed.insert(*route) {
                wrong.push(format!("{route}: listed twice"));
            }
            let Some((status, text)) = answers.get(*route) else {
                wrong.push(format!("{route}: not a route"));
                continue;
            };
            let holds = match feature.memory {
                // A stream reports its refusal after the status 200.
                StoreSupport::Refused => text.contains(feature.error),
                _ => *status == 200,
            };
            if !holds {
                wrong.push(format!(
                    "{route}: {:?}, but {status} {text}",
                    feature.memory
                ));
            }
        }
    }
    for (route, (status, text)) in answers {
        if listed.contains(route.as_str()) {
            continue;
        }
        let refuses = *status >= 400 || text.contains("event: error");
        let asks = refuses && (text.contains("postgres store") || text.contains("PostgreSQL"));
        let first = CHECKED_FIRST.contains(&route.as_str());
        if asks || (!matches!(status, 200..=299 | 404) && !first) {
            wrong.push(format!("{route}: not listed, but {status} {text}"));
        }
    }
    wrong
}

#[tokio::test]
async fn the_list_names_every_route_that_needs_postgresql() {
    let answers = answers().await;
    assert!(answers.len() > 170, "only {} routes", answers.len());
    let wrong = differences(&answers, FEATURES);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // A route that is missing from the list, and one that does not belong in it.
    for (i, feature) in FEATURES.iter().enumerate() {
        if feature.memory == StoreSupport::Refused && !feature.routes.is_empty() {
            let mut fewer = FEATURES.to_vec();
            fewer.remove(i);
            let missed = differences(&answers, &fewer);
            assert_eq!(missed.len(), feature.routes.len(), "{}", feature.id);
        }
    }
    const WORKS: Feature = refused("works", "", ENDPOINT, &["GET /v1/reviews"]);
    let mut more = FEATURES.to_vec();
    more.push(&WORKS);
    assert_eq!(differences(&answers, &more).len(), 1);
}

#[test]
fn the_error_texts_stand_only_in_the_list() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let list = root.join("postgres_only.rs");
    let source = std::fs::read_to_string(&list).unwrap();
    assert!(source.contains(ENDPOINT));
    for file in crate::test_support::rust_sources::production_files(&root.join("lib.rs")) {
        if file == list {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for feature in FEATURES.iter().filter(|f| f.error.contains("require")) {
            let quoted = format!("\"{}\"", feature.error);
            assert!(!text.contains(&quoted), "{}: {quoted}", file.display());
        }
    }
}

#[test]
fn the_report_and_its_page_show_the_list() {
    let ids: BTreeSet<_> = FEATURES.iter().map(|f| f.id).collect();
    assert_eq!(ids.len(), FEATURES.len());
    assert!(report(true)
        .iter()
        .all(|f| f.support == StoreSupport::Stored));
    let rows: Vec<_> = report(false)
        .iter()
        .map(|f| {
            let support = serde_json::to_value(f.support).unwrap();
            let support = support.as_str().unwrap();
            format!("| `{}` | `{support}` | {} |", f.id, f.description)
        })
        .collect();
    let page = include_str!("../../../docs/api/capabilities.md");
    let published: Vec<_> = page
        .lines()
        .skip_while(|line| *line != "| Feature | On the memory store | Covers |")
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .collect();
    assert_eq!(published, rows);
}
