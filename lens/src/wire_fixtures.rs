// SPDX-License-Identifier: Apache-2.0

//! Replays the versioned wire fixtures in `fixtures/wire-v1/` against the real
//! router. Each case holds a request and the exact reply this service gives, so
//! a wire change fails here before a consumer meets it.
//!
//! The replies are produced, never typed: set `LENS_WIRE_FIXTURES_OUT` to a
//! directory and a failing replay writes the document it observed there. Nothing
//! is written into the source tree. See `fixtures/wire-v1/README.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use reference::{ReferenceEmbedding, ReferenceReranking};

/// Replaces the running release in a ready `/readyz` body, so that a release
/// alone does not change the fixtures.
const VERSION_MARKER: &str = "0.0.0-fixture";
/// The cases this set must hold, kept by hand. No tool updates this list, so a
/// case cannot be dropped without an edit that shows here.
const REQUIRED_CASES: &str = include_str!("wire_fixtures_cases.txt");
/// The reply headers that belong to the profile. Others are transport detail.
const REPLY_HEADERS: [&str; 5] = [
    "allow",
    "cache-control",
    "content-type",
    "retry-after",
    "www-authenticate",
];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    services: BTreeMap<String, Service>,
    cases: Vec<Case>,
}

/// How to set up the service a case runs against.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    /// The state of both stages.
    embedding: StageSetup,
    reranking: StageSetup,
    dimensions: usize,
    max_body_bytes: usize,
    max_items: usize,
    max_input_tokens: usize,
    max_batch_tokens: usize,
    /// Whether a service bearer is configured.
    bearer: bool,
    capacity: Capacity,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StageSetup {
    /// The deterministic reference backend.
    Reference,
    Disabled,
    /// Configured, but it did not load or failed its startup probe.
    Failed,
    /// Ready, but the backend reports that it cannot run the work.
    Unavailable,
    /// Ready, but the backend returns one result too many.
    WrongCount,
    /// Ready, but the backend returns vectors of another dimension.
    WrongDimension,
    /// Ready, but the backend returns a value that is not finite.
    Nonfinite,
    /// Ready, but the backend panics.
    Panics,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Capacity {
    Free,
    /// Every execution slot is held and the queue has no place.
    QueueFull,
    /// Every execution slot is held and the queue wait runs out.
    QueueTimeout,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    service: String,
    request: WireRequest,
    response: WireResponse,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    method: String,
    path: String,
    authorization: Authorization,
    headers: BTreeMap<String, String>,
    /// The exact body, or null for none.
    body: Option<String>,
}

/// The state of the caller's bearer. The fixtures hold no credential.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Authorization {
    None,
    Valid,
    Wrong,
    Repeated,
    /// The valid token under a scheme other than `Bearer`.
    OtherScheme,
}

#[derive(Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    /// The exact body. A string keeps member order and number spelling.
    body: String,
}

/// A backend with the reference identity that fails in one way.
struct Broken {
    identity: ServedIdentity,
    setup: StageSetup,
}

impl Broken {
    fn results<T: Clone>(
        &self,
        count: usize,
        valid: T,
        nonfinite: T,
    ) -> Result<Vec<T>, BackendError> {
        match self.setup {
            StageSetup::Unavailable => Err(BackendError::Unavailable),
            StageSetup::WrongCount => Ok(vec![valid; count + 1]),
            StageSetup::Nonfinite => Ok(vec![nonfinite; count]),
            StageSetup::Panics => panic!("this fixture backend panics by design"),
            _ => Ok(vec![valid; count]),
        }
    }
}

impl EmbeddingBackend for Broken {
    fn identity(&self) -> &ServedIdentity {
        &self.identity
    }
    fn count_tokens(&self, _: &str) -> usize {
        1
    }
    fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, BackendError> {
        let served = self.identity.dimensions.unwrap();
        let dimensions = match self.setup {
            StageSetup::WrongDimension => served + 1,
            _ => served,
        };
        self.results(
            inputs.len(),
            vec![0.5; dimensions],
            vec![f32::INFINITY; dimensions],
        )
    }
}

impl RerankingBackend for Broken {
    fn identity(&self) -> &ServedIdentity {
        &self.identity
    }
    fn count_pair_tokens(&self, _: &str, _: &str) -> usize {
        1
    }
    fn score(&self, _: &str, documents: &[String]) -> Result<Vec<f32>, BackendError> {
        assert!(
            self.setup != StageSetup::WrongDimension,
            "a rerank score has no dimension"
        );
        self.results(documents.len(), 0.5, f32::NAN)
    }
}

fn directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/wire-v1")
}

fn stage<B: ?Sized>(setup: StageSetup, backend: Arc<B>, capacity: Capacity) -> StageState<B> {
    match setup {
        StageSetup::Disabled => StageState::Disabled,
        StageSetup::Failed => StageState::Failed,
        _ => StageState::Ready {
            backend,
            admission: match capacity {
                Capacity::Free => Admission::new(1, 1, Duration::from_secs(30)),
                Capacity::QueueFull => Admission::new(1, 0, Duration::from_secs(30)),
                Capacity::QueueTimeout => Admission::new(1, 1, Duration::from_millis(1)),
            },
        },
    }
}

impl Service {
    fn state(&self) -> Arc<AppState> {
        let embedding = ReferenceEmbedding::new(self.dimensions);
        let embedding: Arc<dyn EmbeddingBackend> = match self.embedding {
            StageSetup::Reference => Arc::new(embedding),
            setup => Arc::new(Broken {
                identity: embedding.identity().clone(),
                setup,
            }),
        };
        let reranking = ReferenceReranking::new();
        let reranking: Arc<dyn RerankingBackend> = match self.reranking {
            StageSetup::Reference => Arc::new(reranking),
            setup => Arc::new(Broken {
                identity: reranking.identity().clone(),
                setup,
            }),
        };
        Arc::new(AppState {
            embedding: stage(self.embedding, embedding, self.capacity),
            reranking: stage(self.reranking, reranking, self.capacity),
            limits: Limits {
                max_body_bytes: self.max_body_bytes,
                max_items: self.max_items,
                max_input_tokens: self.max_input_tokens,
                max_batch_tokens: self.max_batch_tokens,
                ..Limits::default()
            },
        })
    }
}

/// A bearer made for this run. The file is removed as soon as it is read.
fn bearer() -> (service_auth::Bearer, String) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let secret = format!("{:064x}", std::process::id());
    let path = std::env::temp_dir().join(format!(
        "lens-wire-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, &secret).unwrap();
    let bearer = service_auth::Bearer::read(&path);
    std::fs::remove_file(&path).unwrap();
    (bearer.unwrap(), secret)
}

async fn exchange(addr: SocketAddr, request: &WireRequest, secret: &str) -> WireResponse {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n",
        request.method, request.path
    );
    let valid = format!("Authorization: Bearer {secret}\r\n");
    match request.authorization {
        Authorization::None => {}
        Authorization::Valid => head.push_str(&valid),
        Authorization::Wrong => {
            head.push_str(&format!("Authorization: Bearer {}\r\n", "f".repeat(64)));
        }
        Authorization::Repeated => head.push_str(&valid.repeat(2)),
        Authorization::OtherScheme => {
            head.push_str(&format!("Authorization: Basic {secret}\r\n"));
        }
    }
    for (name, value) in &request.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let body = request.body.as_deref().unwrap_or_default();
    if request.body.is_some() {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("{head}\r\n{body}").as_bytes())
        .await
        .unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    let reply = String::from_utf8(reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let status = lines.next().unwrap().split(' ').nth(1).unwrap();
    let mut headers = BTreeMap::new();
    for (name, value) in lines.filter_map(|line| line.split_once(": ")) {
        let name = name.to_ascii_lowercase();
        if REPLY_HEADERS.contains(&name.as_str()) {
            let earlier = headers.insert(name.clone(), value.to_owned());
            assert!(earlier.is_none(), "the reply repeats its {name} header");
        }
    }
    WireResponse {
        status: status.parse().unwrap(),
        headers,
        body: body.replace(
            &format!(r#""version":"{}""#, env!("CARGO_PKG_VERSION")),
            &format!(r#""version":"{VERSION_MARKER}""#),
        ),
    }
}

/// Send every case's request and return the document with the observed replies.
async fn observe(document: &Document) -> Document {
    let mut cases = Vec::new();
    for case in &document.cases {
        let service = document
            .services
            .get(&case.service)
            .unwrap_or_else(|| panic!("{}: unknown service {}", case.id, case.service));
        let state = service.state();
        let mut held = Vec::new();
        if service.capacity != Capacity::Free {
            if let StageState::Ready { admission, .. } = &state.embedding {
                held.push(admission.admit().await.ok().unwrap());
            }
            if let StageState::Ready { admission, .. } = &state.reranking {
                held.push(admission.admit().await.ok().unwrap());
            }
        }
        let (bearer, secret) = bearer();
        let app = router(state, service.bearer.then_some(bearer), false);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let response = exchange(addr, &case.request, &secret).await;
        server.abort();
        drop(held);
        cases.push(Case {
            id: case.id.clone(),
            service: case.service.clone(),
            request: WireRequest {
                method: case.request.method.clone(),
                path: case.request.path.clone(),
                authorization: case.request.authorization,
                headers: case.request.headers.clone(),
                body: case.request.body.clone(),
            },
            response,
        });
    }
    Document {
        services: serde_json::from_value(serde_json::to_value(&document.services).unwrap())
            .unwrap(),
        cases,
    }
}

/// Read `name`, replay it and require the file to be exactly what was observed.
async fn replay(name: &str) -> Document {
    let path = directory().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let document: Document =
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name}: {error}"));
    let mut ids = BTreeSet::new();
    for case in &document.cases {
        assert!(ids.insert(&case.id), "{name}: {} is listed twice", case.id);
    }
    let observed = observe(&document).await;
    let rendered = serde_json::to_string_pretty(&observed).unwrap() + "\n";
    if rendered != text {
        if let Some(out) = std::env::var_os("LENS_WIRE_FIXTURES_OUT") {
            std::fs::write(Path::new(&out).join(name), &rendered).unwrap();
        }
        let changed: Vec<String> = document
            .cases
            .iter()
            .zip(&observed.cases)
            .filter(|(fixture, observed)| fixture.response != observed.response)
            .map(|(fixture, observed)| {
                format!(
                    "{}\n  fixture:  {:?}\n  observed: {:?}",
                    fixture.id, fixture.response, observed.response
                )
            })
            .collect();
        panic!(
            "{name} is not what this service sends ({} of {} replies differ; none means the \
             file's formatting differs)\n{}",
            changed.len(),
            document.cases.len(),
            changed.join("\n")
        );
    }
    document
}

/// One line per case in the fixture files: file, id, status and refusal code, `-`
/// for a reply without one.
fn held_cases() -> Vec<String> {
    let mut held = Vec::new();
    for name in ["routes.json", "refusals.json", "consumer-replies.json"] {
        let text = std::fs::read_to_string(directory().join(name)).unwrap();
        let document: serde_json::Value = serde_json::from_str(&text).unwrap();
        for case in document["cases"].as_array().unwrap() {
            let reply = &case["response"];
            let body: serde_json::Value =
                serde_json::from_str(reply["body"].as_str().unwrap()).unwrap_or_default();
            held.push(format!(
                "{name} {} {} {}",
                case["id"].as_str().unwrap(),
                reply["status"],
                body["code"].as_str().unwrap_or("-")
            ));
        }
    }
    held
}

#[test]
fn the_set_holds_exactly_the_required_cases() {
    let required: Vec<&str> = REQUIRED_CASES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let held = held_cases();
    let missing: Vec<_> = required
        .iter()
        .filter(|line| !held.iter().any(|case| case == *line))
        .collect();
    let unlisted: Vec<_> = held
        .iter()
        .filter(|case| !required.contains(&case.as_str()))
        .collect();
    assert!(
        missing.is_empty() && unlisted.is_empty() && held.len() == required.len(),
        "the fixtures and src/wire_fixtures_cases.txt differ\nmissing cases: {missing:#?}\n\
         cases the list does not name: {unlisted:#?}"
    );
}

/// The routes named in the endpoint profile's tables.
fn documented_routes() -> BTreeSet<String> {
    let profile = include_str!("../docs/reference/endpoint-profile.md");
    profile
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|line| line.split_once('`'))
        .map(|(cell, _)| cell)
        .filter(|cell| cell.starts_with("GET /") || cell.starts_with("POST /"))
        .map(str::to_owned)
        .collect()
}

/// The `(status, code)` refusal pairs in the endpoint profile's ordered refusal
/// table, plus readiness `503 backend_not_ready`.
fn documented_refusals() -> BTreeSet<(u16, String)> {
    let profile = include_str!("../docs/reference/endpoint-profile.md");
    let mut pairs = BTreeSet::new();
    for line in profile.lines() {
        let mut cells = line.split('|').map(str::trim);
        let _leading = cells.next();
        let Some(order) = cells.next() else { continue };
        if order.parse::<usize>().is_err() {
            continue;
        }
        let Some(status_and_code) = cells.next() else {
            continue;
        };
        let Some((status_text, rest)) = status_and_code.split_once(' ') else {
            continue;
        };
        let Ok(status) = status_text.parse::<u16>() else {
            continue;
        };
        let Some(after_open) = rest.strip_prefix('`') else {
            continue;
        };
        let Some((code, _)) = after_open.split_once('`') else {
            continue;
        };
        pairs.insert((status, code.to_owned()));
    }
    assert_eq!(pairs.len(), 11, "expected 11 refusal table rows: {pairs:?}");
    assert!(
        profile.contains(r#"503 `{"code":"backend_not_ready"}`"#),
        "endpoint profile must document 503 backend_not_ready"
    );
    pairs.insert((503, "backend_not_ready".to_owned()));
    pairs
}

#[tokio::test]
async fn every_documented_route_replays_its_success_fixtures() {
    let documented = documented_routes();
    assert_eq!(documented.len(), 5, "{documented:?}");
    let document = replay("routes.json").await;
    let covered: BTreeSet<String> = document
        .cases
        .iter()
        .filter(|case| (200..300).contains(&case.response.status))
        .map(|case| format!("{} {}", case.request.method, case.request.path))
        .collect();
    assert_eq!(covered, documented);
}

#[tokio::test]
async fn every_documented_refusal_replays_for_both_stages() {
    let documented = documented_refusals();
    let document = replay("refusals.json").await;
    let mut covered = BTreeSet::new();
    let mut stages_by_pair: BTreeMap<(u16, String), BTreeSet<String>> = BTreeMap::new();
    let mut auth_paths = BTreeSet::new();

    for case in &document.cases {
        assert!(
            !(200..300).contains(&case.response.status),
            "{}: refusal fixture returned success status {}",
            case.id,
            case.response.status
        );
        if case.response.body.is_empty() {
            continue;
        }
        let body: serde_json::Value = serde_json::from_str(&case.response.body)
            .unwrap_or_else(|error| panic!("{}: body is not JSON: {error}", case.id));
        let code = body["code"]
            .as_str()
            .unwrap_or_else(|| panic!("{}: refusal body missing string `code`", case.id))
            .to_owned();
        let pair = (case.response.status, code.clone());
        covered.insert(pair.clone());
        if let Some(stage) = body.get("stage").and_then(serde_json::Value::as_str) {
            stages_by_pair
                .entry(pair)
                .or_default()
                .insert(stage.to_owned());
        }
        if code == "service_auth_required" {
            assert!(
                body.get("stage").is_none(),
                "{}: service_auth_required omits stage",
                case.id
            );
            assert_eq!(
                case.response
                    .headers
                    .get("www-authenticate")
                    .map(String::as_str),
                Some("Bearer"),
                "{}: missing WWW-Authenticate: Bearer",
                case.id
            );
            auth_paths.insert(case.request.path.clone());
        } else if code == "backend_not_ready" {
            assert!(
                body.get("stage").is_none(),
                "{}: backend_not_ready omits stage",
                case.id
            );
        } else if code == "overloaded" {
            assert_eq!(
                case.response.headers.get("retry-after").map(String::as_str),
                Some("1"),
                "{}: overloaded must send Retry-After: 1",
                case.id
            );
        }
    }

    assert_eq!(
        covered, documented,
        "refusals.json (status, code) set must match endpoint-profile.md"
    );

    let both_stages: BTreeSet<String> = ["embedding", "reranking"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for pair in &documented {
        if matches!(
            pair.1.as_str(),
            "service_auth_required" | "backend_not_ready"
        ) {
            continue;
        }
        let observed = stages_by_pair.get(pair).cloned().unwrap_or_default();
        assert_eq!(
            observed, both_stages,
            "stage-scoped refusal {pair:?} must cover both stages"
        );
    }

    let protected_paths: BTreeSet<String> =
        ["/readyz", "/v1/models", "/v1/embeddings", "/v1/rerank"]
            .into_iter()
            .map(str::to_owned)
            .collect();
    assert_eq!(
        auth_paths, protected_paths,
        "service_auth_required must cover every bearer-protected route"
    );
}
