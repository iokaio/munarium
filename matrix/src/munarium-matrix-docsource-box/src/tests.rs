// SPDX-License-Identifier: Apache-2.0
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use axum::body::{Body, Bytes};
use munarium_matrix_docsource::{
    principal_digest,
    testkit::{assert_conformance, ConnectorFixture, FakeHttp, Scenario, ScriptedResponse},
    DocChange, DocSkip, PrincipalKind, ReadPrincipal, MAX_CURSOR_BYTES,
};
use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use serde_json::{json, Value};

use super::*;

const ROOT: &str = "100";
const MARKER: &str = "fictional-value-to-redact";
const CONTENT: &str = "old bytes";
const FILE_FIELDS: &str = "id,type,name,size,modified_at,file_version,sha1,owned_by,shared_link,path_collection,item_status,trashed_at,is_accessible_via_shared_link";
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 1024 * 1024,
    timeout: Duration::from_secs(10),
};

struct Exchange {
    method: Method,
    path: String,
    query: Vec<(&'static str, String)>,
    bearer: Option<usize>,
    token_number: Option<usize>,
}

struct Script {
    fake: FakeHttp,
    expected: Vec<Exchange>,
    bearer: usize,
    tokens: usize,
    subject: BoxSubject,
    resolved: Arc<AtomicUsize>,
    cached_folders: Vec<String>,
}

impl Script {
    async fn new() -> Self {
        Self {
            fake: FakeHttp::start([]).await,
            expected: Vec::new(),
            bearer: 0,
            tokens: 0,
            subject: BoxSubject::ServiceAccount,
            resolved: Arc::new(AtomicUsize::new(0)),
            cached_folders: Vec::new(),
        }
    }

    fn config(&self) -> BoxConfig {
        BoxConfig {
            client_id: "fictional-box-client".into(),
            client_secret_ref: format!("env:{MARKER}"),
            enterprise_id: "91".into(),
            user_id: "92".into(),
            subject: self.subject,
            folder_ids: vec![ROOT.into()],
            allow_hosts: vec!["127.0.0.1".into()],
        }
    }

    fn open(&self) -> BoxSource {
        self.open_with(self.config(), Duration::ZERO, 0)
    }

    fn open_with(&self, config: BoxConfig, interval: Duration, max_retries: u8) -> BoxSource {
        let resolved = self.resolved.clone();
        let runtime_thread = std::thread::current().id();
        BoxSource::open(
            config,
            Arc::new(move |reference| {
                assert_ne!(std::thread::current().id(), runtime_thread);
                assert!(reference == format!("env:{MARKER}"));
                let generation = resolved.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(format!("{MARKER}-{generation}"))
            }),
            self.fake.base_url.clone(),
            RetryPolicy {
                max_retries,
                ..RetryPolicy::default()
            },
            interval,
        )
        .unwrap()
    }

    fn token_response(&mut self, response: ScriptedResponse) {
        self.cached_folders.clear();
        self.tokens += 1;
        self.bearer = self.tokens;
        self.token_attempt(response);
    }

    fn token_attempt(&mut self, response: ScriptedResponse) {
        self.expected.push(Exchange {
            method: Method::POST,
            path: "/oauth2/token".into(),
            query: Vec::new(),
            bearer: None,
            token_number: Some(self.tokens),
        });
        self.fake.push(response);
    }

    fn login_as(&mut self, enterprise: &str, user: &str) {
        self.token_response(ScriptedResponse::json(json!({
            "access_token":format!("{MARKER}-token-{}", self.tokens + 1),
            "expires_in":3600, "token_type":"bearer", "restricted_to":[]
        })));
        self.get(
            "/2.0/users/me",
            &[("fields", "id,enterprise")],
            json!({
                "id": user, "type":"user", "enterprise":{"id":enterprise, "type":"enterprise"}
            }),
        );
    }

    fn login(&mut self) {
        self.login_as("91", "92");
    }

    fn request(
        &mut self,
        path: &str,
        query: &[(&'static str, &str)],
        response: ScriptedResponse,
        authenticated: bool,
    ) {
        self.expected.push(Exchange {
            method: Method::GET,
            path: path.into(),
            query: query.iter().map(|(k, v)| (*k, (*v).to_owned())).collect(),
            bearer: authenticated.then_some(self.bearer),
            token_number: None,
        });
        self.fake.push(response);
    }

    fn get(&mut self, path: &str, query: &[(&'static str, &str)], json: Value) {
        self.request(path, query, ScriptedResponse::json(json), true);
    }

    fn event_request(&mut self, from: &str, response: ScriptedResponse) {
        self.event_request_with_limit(from, if from == "now" { "100" } else { "32" }, response);
    }

    fn event_request_with_limit(&mut self, from: &str, limit: &str, response: ScriptedResponse) {
        self.cached_folders.clear();
        self.request(
            "/2.0/events",
            &[
                ("stream_type", "changes"),
                ("stream_position", from),
                ("limit", limit),
            ],
            response,
            true,
        );
    }

    fn events(&mut self, from: &str, next: &str, types: &[&str]) {
        self.events_with_limit(from, if from == "now" { "100" } else { "32" }, next, types);
    }

    fn events_with_limit(&mut self, from: &str, limit: &str, next: &str, types: &[&str]) {
        let entries: Vec<_> = types
            .iter()
            .map(|event| {
                json!({
                    "type":"event", "event_type":event, "event_id":"fictional-event",
                    "source":{"id":"201", "type":"file", "name":"report.txt"}
                })
            })
            .collect();
        self.event_request_with_limit(
            from,
            limit,
            ScriptedResponse::json(json!({
                "chunk_size":entries.len(), "entries":entries, "next_stream_position":next
            })),
        );
        if !types.is_empty() && from != "now" {
            self.events("now", next, &[]);
        }
    }

    fn folder_info(&mut self, id: &str, parents: &[(&str, &str)], link: Value) {
        self.get(&format!("/2.0/folders/{id}"), &[("fields", "id,type,shared_link,path_collection,item_status,trashed_at")],
            json!({"type":"folder", "id":id, "etag":"1", "item_status":"active", "path_collection":path(parents), "shared_link":link}));
    }

    fn folder_page(&mut self, frame: FolderFixture<'_>, entries: Vec<Value>) {
        let chain = &frame.chain[1..];
        let shared = chain
            .iter()
            .zip(&self.cached_folders)
            .take_while(|((id, _), cached)| id == cached)
            .count();
        for (index, (id, _)) in frame.chain.iter().enumerate().skip(1 + shared) {
            self.folder_info(id, &frame.chain[..index], Value::Null);
            self.collabs("folder", id, Vec::new());
        }
        self.cached_folders = chain.iter().map(|(id, _)| (*id).to_owned()).collect();
        self.items(frame, entries);
    }

    fn items(&mut self, frame: FolderFixture<'_>, entries: Vec<Value>) {
        let id = frame.chain.last().unwrap().0;
        let mut query = vec![
            ("usemarker", "true"),
            ("limit", frame.limit),
            ("fields", FILE_FIELDS),
        ];
        if let Some(marker) = frame.marker {
            query.push(("marker", marker));
        }
        self.get(
            &format!("/2.0/folders/{id}/items"),
            &query,
            marker_page(frame.limit.parse().unwrap(), entries, frame.next),
        );
    }

    fn collabs(&mut self, kind: &str, id: &str, entries: Vec<Value>) {
        self.collaboration_page(
            kind,
            id,
            None,
            ScriptedResponse::json(marker_page(1000, entries, None)),
        );
    }

    fn collaboration_page(
        &mut self,
        kind: &str,
        id: &str,
        marker: Option<&str>,
        response: ScriptedResponse,
    ) {
        let mut query = vec![
            ("fields", "item,accessible_by,role,status,expires_at"),
            ("limit", "1000"),
        ];
        if let Some(marker) = marker {
            query.push(("marker", marker));
        }
        self.request(
            &format!("/2.0/{kind}s/{id}/collaborations"),
            &query,
            response,
            true,
        );
    }

    fn root_file(&mut self, id: &str, version: &str, content: &str, acl: Vec<Value>) {
        self.folder_page(
            root(None, None),
            vec![file(id, version, content, "report.txt", ROOT_PATH)],
        );
        self.collabs("file", id, acl);
    }

    fn file_scope(&mut self, id: &str, parents: &[(&str, &str)]) {
        self.get(
            &format!("/2.0/files/{id}"),
            &[("fields", "id,type,path_collection,item_status,trashed_at")],
            json!({"type":"file","id":id,"etag":"1","item_status":"active","path_collection":path(parents)}),
        );
    }

    fn content_request(&mut self, version: &str, response: ScriptedResponse) {
        self.request(
            "/2.0/files/201/content",
            &[("version", version)],
            response,
            true,
        );
    }

    fn download(&mut self, version: &str, content: &'static str, success: bool) {
        self.file_scope("201", ROOT_PATH);
        let locator = self
            .fake
            .base_url
            .join(&format!("storage/content?download={MARKER}"))
            .unwrap();
        self.content_request(version, redirect(locator.as_str()));
        self.request(
            "/storage/content",
            &[("download", MARKER)],
            binary(Body::from(content)),
            false,
        );
        if success {
            self.file_scope("201", ROOT_PATH);
        }
    }

    fn verify(&self) {
        let requests = self.fake.requests();
        assert_eq!(requests.len(), self.expected.len());
        assert_eq!(self.resolved.load(Ordering::SeqCst), self.tokens);
        for (call, expected) in requests.iter().zip(&self.expected) {
            assert_eq!(call.method, expected.method);
            let url = self.fake.base_url.join(&call.path_and_query).unwrap();
            assert_eq!(url.path(), expected.path);
            assert!(url.query_pairs().count() == expected.query.len());
            assert!(
                url.query_pairs()
                    .map(|(key, value)| (key.to_ascii_lowercase(), value.into_owned()))
                    .collect::<BTreeMap<_, _>>()
                    == expected
                        .query
                        .iter()
                        .map(|(key, value)| (key.to_ascii_lowercase(), value.clone()))
                        .collect()
            );
            let auth = call
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok());
            assert!(
                auth == expected
                    .bearer
                    .map(|number| format!("Bearer {MARKER}-token-{number}"))
                    .as_deref()
            );
            assert!(!call.headers.contains_key("boxapi"));
            if let Some(number) = expected.token_number {
                let (subject, id) = if self.subject == BoxSubject::ServiceAccount {
                    ("enterprise", "91")
                } else {
                    ("user", "92")
                };
                assert_eq!(url.path(), "/oauth2/token");
                assert_eq!(
                    call.headers["content-type"],
                    "application/x-www-form-urlencoded"
                );
                let payload = Url::parse(&format!(
                    "https://example.com/?{}",
                    std::str::from_utf8(&call.body).unwrap()
                ))
                .unwrap();
                let expected_form = BTreeMap::from([
                    ("grant_type", "client_credentials".to_owned()),
                    ("client_id", "fictional-box-client".to_owned()),
                    ("client_secret", format!("{MARKER}-{number}")),
                    ("box_subject_type", subject.to_owned()),
                    ("box_subject_id", id.to_owned()),
                ]);
                assert!(payload.query_pairs().count() == expected_form.len());
                assert!(
                    payload.query_pairs().collect::<BTreeMap<_, _>>()
                        == expected_form
                            .into_iter()
                            .map(|(k, v)| (k.into(), v.into()))
                            .collect()
                );
            } else {
                assert_eq!(call.method, Method::GET);
                assert!(call.body.is_empty());
            }
        }
    }
}

const ROOT_PATH: &[(&str, &str)] = &[("0", "All Files"), (ROOT, "Projects")];

struct FolderFixture<'a> {
    chain: &'a [(&'a str, &'a str)],
    marker: Option<&'a str>,
    next: Option<&'a str>,
    limit: &'a str,
}

fn root<'a>(marker: Option<&'a str>, next: Option<&'a str>) -> FolderFixture<'a> {
    FolderFixture {
        chain: ROOT_PATH,
        marker,
        next,
        limit: "32",
    }
}

fn path(parents: &[(&str, &str)]) -> Value {
    let entries: Vec<_> = parents
        .iter()
        .map(|(id, name)| json!({"type":"folder","id":id,"name":name}))
        .collect();
    json!({"total_count":entries.len(), "entries":entries})
}

fn file(id: &str, version: &str, content: &str, name: &str, parents: &[(&str, &str)]) -> Value {
    let sha1 = hex::encode(Sha1::digest(content.as_bytes()));
    json!({
        "type":"file", "id":id, "etag":"1", "name":name, "item_status":"active", "size":content.len(),
        "modified_at":"2026-12-01T12:00:00Z", "file_version":{"type":"file_version","id":version,"sha1":sha1},
        "sha1":sha1, "owned_by":{"type":"user","id":"301","login":"user-301@example.com"}, "shared_link":null,
        "is_accessible_via_shared_link":false, "path_collection":path(parents)
    })
}

fn folder(id: &str, name: &str, parents: &[(&str, &str)]) -> Value {
    json!({"type":"folder","id":id,"etag":"1","name":name,"item_status":"active","path_collection":path(parents)})
}

fn collab(kind: &str, id: &str, grantee: (&str, &str), role: &str, status: &str) -> Value {
    let item = (status == "accepted").then(|| json!({"type":kind,"id":id}));
    json!({
        "type":"collaboration", "id":grantee.1, "item":item,
        "accessible_by":{"type":grantee.0,"id":grantee.1,"login":format!("user-{}@example.com",grantee.1)}, "role":role, "status":status,"expires_at":null
    })
}

fn marker_page(limit: usize, entries: Vec<Value>, next: Option<&str>) -> Value {
    json!({"limit":limit, "entries":entries, "next_marker":next})
}

fn binary(body: Body) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(StatusCode::OK, body);
    response
        .headers
        .insert(CONTENT_TYPE, BOX_BINARY.parse().unwrap());
    response
}

fn redirect(location: &str) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(StatusCode::FOUND, Body::empty());
    response.headers.insert(LOCATION, location.parse().unwrap());
    response
}

fn failure(status: StatusCode, code: &str) -> ScriptedResponse {
    let mut response = ScriptedResponse::json(json!({
        "type":"error", "status":status.as_u16(), "code":code,
        "message":MARKER, "request_id":"fictional-request"
    }));
    response.status = status;
    if status == StatusCode::UNAUTHORIZED {
        response.headers.insert(
            "www-authenticate",
            r#"Bearer realm="Service", error="invalid_token""#.parse().unwrap(),
        );
    }
    response
}

fn invalid_parameter(name: &str) -> ScriptedResponse {
    let mut response = ScriptedResponse::json(json!({
        "type":"error", "status":400, "code":"invalid_parameter",
        "context_info":{"errors":[{"reason":"invalid_parameter","name":name,"message":"Invalid value"}]},
        "message":"Invalid request", "request_id":"fictional-request"
    }));
    response.status = StatusCode::BAD_REQUEST;
    response
}

fn throttle(seconds: &str) -> ScriptedResponse {
    let mut response = failure(StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded");
    response
        .headers
        .insert(RETRY_AFTER, seconds.parse().unwrap());
    response
}

fn listed(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected Box upsert")
    };
    item
}

#[derive(Default)]
struct KnownBoxItems(BTreeMap<String, KnownDocument>);

#[async_trait]
impl KnownDocumentLookup for KnownBoxItems {
    async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.0.get(id).cloned())
    }
}

impl KnownBoxItems {
    async fn list(
        &mut self,
        source: &BoxSource,
        cursor: Option<&Cursor>,
        limits: DocLimits,
    ) -> Result<DocumentListing> {
        let listing = source.list_page(cursor, limits, self).await?;
        for change in &listing.page.changes {
            match change {
                DocChange::Upsert { item }
                | DocChange::Moved { item, .. }
                | DocChange::AccessChanged { item } => {
                    self.0.insert(
                        item.id.clone(),
                        KnownDocument {
                            path: item.path.clone(),
                            version: item.version.clone(),
                            principal_digest: Some(principal_digest(&item.read_principals)),
                        },
                    );
                }
                DocChange::Delete { id, .. } => {
                    self.0.remove(id);
                }
            }
        }
        Ok(listing)
    }
}

fn nested(script: &mut Script, name: &str) {
    let parents = &[("0", "All Files"), (ROOT, "Projects"), ("101", name)];
    script.folder_page(root(None, None), vec![folder("101", name, ROOT_PATH)]);
    script.folder_page(
        FolderFixture {
            chain: parents,
            marker: None,
            next: None,
            limit: "32",
        },
        vec![file("201", "601", CONTENT, "report.txt", parents)],
    );
    script.collabs("file", "201", Vec::new());
}

#[derive(Default)]
struct Fixture(Option<Script>);

#[async_trait]
impl ConnectorFixture for Fixture {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        use Scenario::*;
        let mut script = Script::new().await;
        match scenario {
            Redaction => {
                let mut response = ScriptedResponse::json(
                    json!({"error":"invalid_client","error_description":MARKER}),
                );
                response.status = StatusCode::BAD_REQUEST;
                script.token_response(response);
            }
            WrongHost => {
                script.login();
                script.event_request("now", redirect("https://outside.example.com/2.0/events"));
            }
            Throttled => {
                script.login();
                script.event_request("now", throttle("3"));
            }
            TokenRefresh => {
                script.login();
                script.event_request("now", failure(StatusCode::UNAUTHORIZED, "invalid_token"));
                script.login();
                script.events("now", "10", &[]);
                script.root_file("201", "601", CONTENT, Vec::new());
                script.event_request("10", failure(StatusCode::UNAUTHORIZED, "invalid_token"));
                script.login();
                script.event_request("10", failure(StatusCode::UNAUTHORIZED, "invalid_token"));
            }
            _ => {
                script.login();
                script.events("now", "10", &[]);
                match scenario {
                    Pagination => {
                        // All pages share the same connector and cached token.
                        for (id, marker, next) in [
                            ("201", None, Some("page+2=")),
                            ("202", Some("page+2="), Some("page/3=")),
                            ("203", Some("page/3="), None),
                        ] {
                            script.folder_page(
                                root(marker, next),
                                vec![file(
                                    id,
                                    "601",
                                    CONTENT,
                                    &format!("report-{id}.txt"),
                                    ROOT_PATH,
                                )],
                            );
                            script.collabs("file", id, Vec::new());
                        }
                    }
                    MidPageFailure => {
                        script.folder_page(
                            root(None, Some("second")),
                            vec![file("201", "601", CONTENT, "first.txt", ROOT_PATH)],
                        );
                        script.collabs("file", "201", Vec::new());
                        for replay in [false, true] {
                            if replay {
                                script.login();
                            }
                            script.folder_page(
                                root(Some("second"), None),
                                vec![
                                    file("202", "602", CONTENT, "second.txt", ROOT_PATH),
                                    file("203", "603", CONTENT, "third.txt", ROOT_PATH),
                                ],
                            );
                            script.collabs("file", "202", Vec::new());
                            if replay {
                                script.collabs("file", "203", Vec::new());
                            } else {
                                script.collaboration_page(
                                    "file",
                                    "203",
                                    None,
                                    failure(StatusCode::SERVICE_UNAVAILABLE, "service_unavailable"),
                                );
                            }
                        }
                    }
                    Rename => {
                        nested(&mut script, "old");
                        script.events("10", "11", &["ITEM_RENAME", "ITEM_RENAME"]);
                        nested(&mut script, "new");
                    }
                    Replacement => {
                        script.root_file("201", "601", CONTENT, Vec::new());
                        script.download("601", CONTENT, true);
                        script.events("10", "11", &["ITEM_UPLOAD"]);
                        script.root_file("201", "602", "replacement bytes", Vec::new());
                        script.download("602", "replacement bytes", true);
                    }
                    Deletion => {
                        script.root_file("201", "601", CONTENT, Vec::new());
                        script.events("10", "10", &[]);
                        script.folder_page(root(None, None), Vec::new());
                    }
                    AclRemoval => {
                        script.root_file(
                            "201",
                            "601",
                            CONTENT,
                            vec![collab(
                                "file",
                                "201",
                                ("group", "401"),
                                "viewer",
                                "accepted",
                            )],
                        );
                        script.events("10", "11", &["COLLAB_REMOVE_COLLABORATOR"]);
                        script.root_file("201", "601", CONTENT, Vec::new());
                    }
                    WrongScope | Oversize | VersionRace => {
                        script.root_file("201", "601", CONTENT, Vec::new());
                        if scenario == VersionRace {
                            script.download("601", "new bytes", false);
                        }
                    }
                    UnsupportedMedia | InvalidPath => {
                        let name = if scenario == UnsupportedMedia {
                            "notes.boxnote"
                        } else {
                            "a\\unsafe.txt"
                        };
                        script.folder_page(
                            root(None, None),
                            vec![file("201", "601", CONTENT, name, ROOT_PATH)],
                        );
                    }
                    _ => unreachable!(),
                }
            }
        }
        let source = script.open();
        self.0 = Some(script);
        Box::new(source)
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        Box::new(self.0.as_ref().unwrap().open())
    }

    fn verify_requests(&self, _: Scenario) {
        self.0.as_ref().unwrap().verify();
    }

    fn redaction_marker(&self) -> &str {
        MARKER
    }
}

#[tokio::test]
async fn foundation_conformance() {
    assert_conformance(&mut Fixture::default()).await;
}

#[tokio::test]
async fn verifies_managed_identity_and_reports_unattested_app_scopes() {
    let mut script = Script::new().await;
    script.subject = BoxSubject::ManagedUser;
    script.login();
    let config = script.config();
    let source = script.open();
    let posture = source.probe().await.unwrap();
    assert_eq!(posture.identity, "box:91:92");
    assert!(!posture.read_only_proven && posture.granted_scopes.is_empty());
    assert!(posture.warning.unwrap().contains("root_readonly"));
    assert!(!format!("{source:?} {config:?}").contains(MARKER));
    script.verify();
}

#[tokio::test]
async fn checks_tenant_again_after_token_rotation() {
    let mut script = Script::new().await;
    script.login();
    script.event_request("now", failure(StatusCode::UNAUTHORIZED, "invalid_token"));
    script.login_as("199", "92");
    assert_eq!(
        script.open().list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    script.verify();
}

#[tokio::test]
async fn refuses_a_reported_write_scope() {
    let mut script = Script::new().await;
    script.token_response(ScriptedResponse::json(json!({
        "access_token":MARKER, "expires_in":3600, "token_type":"bearer",
        "restricted_to":[{"scope":"item_upload","object":{"type":"folder","id":ROOT}}]
    })));
    assert_eq!(
        script.open().list_changes(None, LIMITS).await,
        Err(DocError::Denied)
    );
    script.verify();
}

#[tokio::test]
async fn probe_reports_box_download_scope_and_viewer_control() {
    let mut script = Script::new().await;
    script.token_response(ScriptedResponse::json(json!({
        "access_token":format!("{MARKER}-token-1"), "expires_in":3600, "token_type":"bearer",
        "restricted_to":[{"scope":"root_readwrite"}, {"scope":"item_read","object":{"type":"folder","id":ROOT}}]
    })));
    script.get(
        "/2.0/users/me",
        &[("fields", "id,enterprise")],
        json!({"id":"92","enterprise":{"id":"91"}}),
    );
    let posture = script.open().probe().await.unwrap();
    assert!(!posture.read_only_proven);
    assert_eq!(posture.granted_scopes, ["root_readwrite", "item_read"]);
    let warning = posture.warning.unwrap();
    assert!(warning.contains("write-capable") && warning.contains("only Viewer"));
    assert_eq!(
        auth::refresh_after(Duration::from_secs(3600)),
        Duration::from_secs(3540)
    );
    assert_eq!(
        auth::refresh_after(Duration::from_secs(20)),
        Duration::from_secs(10)
    );
    script.verify();
}

#[tokio::test]
async fn retains_an_exact_integer_event_position_and_catches_up_to_the_tip() {
    let mut script = Script::new().await;
    script.login();
    script.event_request(
        "now",
        ScriptedResponse::json(json!({
            "next_stream_position": 1152922976252290886_i64, "entries":[]
        })),
    );
    script.folder_page(root(None, None), Vec::new());
    script.event_request(
        "1152922976252290886",
        ScriptedResponse::json(json!({
            "entries":[{"event_type":"ITEM_UPLOAD"}], "next_stream_position":1152922976252290887_i64
        })),
    );
    script.events("now", "opaque-tip+/?a=%", &[]);
    script.folder_page(root(None, None), Vec::new());
    script.events("opaque-tip+/?a=%", "opaque-tip+/?a=%", &[]);
    let source = script.open_with(script.config(), Duration::from_secs(900), 0);
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let next = source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!next.more);
    assert!(source
        .list_changes(next.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .changes
        .is_empty());
    script.verify();
}

#[tokio::test]
async fn restarts_the_affected_folder_after_box_rejects_its_marker() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        root(None, Some("expired")),
        vec![file("201", "601", CONTENT, "first.txt", ROOT_PATH)],
    );
    script.collabs("file", "201", Vec::new());
    script.request(
        "/2.0/folders/100/items",
        &[
            ("usemarker", "true"),
            ("limit", "32"),
            ("fields", FILE_FIELDS),
            ("marker", "expired"),
        ],
        invalid_parameter("marker"),
        true,
    );
    script.items(
        root(None, None),
        vec![file("202", "602", CONTENT, "second.txt", ROOT_PATH)],
    );
    script.collabs("file", "202", Vec::new());
    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let recovered = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&recovered.page).id, "202");
    assert_eq!(recovered.page.changes.len(), 1);
    assert!(!recovered.page.more);
    let original = first.enumeration.unwrap();
    let interrupted = recovered.enumeration.unwrap();
    assert_eq!(interrupted.id, original.id);
    assert!(!interrupted.first && !interrupted.complete);
    script.verify();
}

#[tokio::test]
async fn repeated_marker_rejections_end_the_pass_and_enter_backoff() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    for (index, marker) in ["stale-one", "stale-two"].into_iter().enumerate() {
        let entry = file("201", "601", CONTENT, "report.txt", ROOT_PATH);
        if index == 0 {
            script.folder_page(root(None, Some(marker)), vec![entry]);
        } else {
            script.items(root(None, Some(marker)), vec![entry]);
        }
        script.collabs("file", "201", Vec::new());
        script.request(
            "/2.0/folders/100/items",
            &[
                ("usemarker", "true"),
                ("limit", "32"),
                ("fields", FILE_FIELDS),
                ("marker", marker),
            ],
            invalid_parameter("marker"),
            true,
        );
    }
    let source = script.open_with(script.config(), Duration::from_secs(900), 0);
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert!(first.page.more && first.enumeration.as_ref().unwrap().first);
    let restarted = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(restarted.page.more);
    assert_eq!(restarted.enumeration.as_ref().unwrap().seen, ["201"]);
    let ended = known
        .list(&source, restarted.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = ended.enumeration.unwrap();
    assert_eq!(pass.id, first.enumeration.unwrap().id);
    assert!(!pass.first && !pass.complete && !ended.page.more);
    assert!(ended.page.changes.is_empty());
    let idle = known
        .list(&source, ended.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(idle.enumeration.is_none() && !idle.page.more && idle.page.changes.is_empty());
    assert_eq!(idle.page.next_cursor, ended.page.next_cursor);
    script.verify();
}

#[tokio::test]
async fn a_marker_rejection_also_consumes_the_size_restart_budget() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let entry = file("201", "601", CONTENT, "report.txt", ROOT_PATH);
    script.folder_page(root(None, Some("stale")), vec![entry.clone()]);
    script.collabs("file", "201", Vec::new());
    script.request(
        "/2.0/folders/100/items",
        &[
            ("usemarker", "true"),
            ("limit", "32"),
            ("fields", FILE_FIELDS),
            ("marker", "stale"),
        ],
        invalid_parameter("marker"),
        true,
    );
    let overlong = "a".repeat(8192);
    script.items(root(None, Some(&overlong)), vec![entry]);
    script.collabs("file", "201", Vec::new());
    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let ended = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = ended.enumeration.unwrap();
    assert_eq!(pass.id, first.enumeration.unwrap().id);
    assert_eq!(pass.seen, ["201"]);
    assert!(!pass.complete && !ended.page.more && ended.page.changes.is_empty());
    script.verify();
}

#[tokio::test]
async fn reopens_and_resumes_siblings_by_replaying_a_box_page_at_the_original_limit() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let siblings = vec![
        folder("101", "first", ROOT_PATH),
        folder("102", "second", ROOT_PATH),
    ];
    script.folder_page(root(None, None), siblings.clone());
    let first_path = &[("0", "All Files"), (ROOT, "Projects"), ("101", "first")];
    script.folder_page(
        FolderFixture {
            chain: first_path,
            marker: None,
            next: None,
            limit: "32",
        },
        vec![file("201", "601", CONTENT, "report.txt", first_path)],
    );
    script.collabs("file", "201", Vec::new());
    script.login();
    script.folder_page(root(None, None), siblings);
    let second_path = &[("0", "All Files"), (ROOT, "Projects"), ("102", "second")];
    script.folder_page(
        FolderFixture {
            chain: second_path,
            marker: None,
            next: None,
            limit: "1",
        },
        vec![file("202", "602", CONTENT, "report.txt", second_path)],
    );
    script.collabs("file", "202", Vec::new());
    let source = script.open();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert!(first.more);
    assert_eq!(listed(&first).id, "201");
    let second = script
        .open()
        .list_changes(
            first.next_cursor.as_ref(),
            DocLimits {
                max_items: 1,
                ..LIMITS
            },
        )
        .await
        .unwrap();
    assert_eq!(listed(&second).id, "202");
    assert!(!second.more);
    script.verify();
}

#[tokio::test]
async fn buffers_the_unconsumed_portion_of_a_large_box_page() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let ids = 200..264;
    let entries = ids
        .clone()
        .map(|id| {
            file(
                &id.to_string(),
                "601",
                CONTENT,
                &format!("{id}.txt"),
                ROOT_PATH,
            )
        })
        .collect();
    script.folder_page(
        FolderFixture {
            limit: "64",
            ..root(None, None)
        },
        entries,
    );
    for id in ids {
        script.collabs("file", &id.to_string(), Vec::new());
    }

    let source = script.open();
    let limits = DocLimits {
        max_items: 64,
        ..LIMITS
    };
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, limits).await.unwrap();
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert_eq!(first.page.changes.len(), 32);
    assert_eq!(second.page.changes.len(), 32);
    assert_eq!(known.0.len(), 64);
    assert!(first.page.more && !second.page.more);
    let before = first.enumeration.unwrap();
    let after = second.enumeration.unwrap();
    assert!(before.first && !before.complete && !after.first && after.complete);
    assert_eq!(before.id, after.id);
    script.verify();
}

#[tokio::test]
async fn restarts_the_folder_when_a_replayed_box_page_has_changed() {
    let mut script = Script::new().await;
    let child = |id, name| [ROOT_PATH[0], ROOT_PATH[1], (id, name)];
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        root(None, None),
        vec![
            folder("101", "first", ROOT_PATH),
            folder("102", "second", ROOT_PATH),
        ],
    );
    let first_path = child("101", "first");
    let second_path = child("102", "second");
    let replacement = child("103", "replacement");
    script.folder_page(
        FolderFixture {
            chain: &first_path,
            ..root(None, None)
        },
        vec![file("201", "601", CONTENT, "report.txt", &first_path)],
    );
    script.collabs("file", "201", Vec::new());
    script.login();
    script.folder_page(
        root(None, None),
        vec![
            folder("103", "replacement", ROOT_PATH),
            folder("102", "second", ROOT_PATH),
        ],
    );
    for (id, chain) in [("203", &replacement[..]), ("202", &second_path[..])] {
        script.folder_page(
            FolderFixture {
                chain,
                ..root(None, None)
            },
            vec![file(id, "601", CONTENT, "report.txt", chain)],
        );
        script.collabs("file", id, Vec::new());
    }

    let mut known = KnownBoxItems::default();
    let first = known.list(&script.open(), None, LIMITS).await.unwrap();
    assert_eq!(listed(&first.page).id, "201");
    let reopened = script.open();
    let second = known
        .list(&reopened, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&second.page).id, "203");
    assert!(second.page.more);
    let third = known
        .list(&reopened, second.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&third.page).id, "202");
    assert!(!third.page.more);
    let interrupted = third.enumeration.unwrap();
    assert_eq!(interrupted.id, first.enumeration.unwrap().id);
    assert!(!interrupted.first && !interrupted.complete);
    script.verify();
}

#[tokio::test]
async fn repeatedly_changed_listing_signatures_end_the_pass_after_reopen() {
    let mut script = Script::new().await;
    for (index, (child_id, child_name, file_id)) in [
        ("101", "first", "201"),
        ("103", "replacement", "203"),
        ("104", "revised", "204"),
    ]
    .into_iter()
    .enumerate()
    {
        script.login();
        if index == 0 {
            script.events("now", "10", &[]);
        }
        script.folder_page(
            root(None, None),
            vec![
                folder(child_id, child_name, ROOT_PATH),
                folder("102", "sibling", ROOT_PATH),
            ],
        );
        if index < 2 {
            let chain = &[ROOT_PATH[0], ROOT_PATH[1], (child_id, child_name)];
            script.folder_page(
                FolderFixture {
                    chain,
                    ..root(None, None)
                },
                vec![file(file_id, "601", CONTENT, "report.txt", chain)],
            );
            script.collabs("file", file_id, Vec::new());
        }
    }
    let mut known = KnownBoxItems::default();
    let first = known.list(&script.open(), None, LIMITS).await.unwrap();
    assert!(first.page.more);
    assert_eq!(listed(&first.page).id, "201");
    let restarted = known
        .list(&script.open(), first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(restarted.page.more);
    assert_eq!(listed(&restarted.page).id, "203");
    let ended = known
        .list(&script.open(), restarted.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = ended.enumeration.unwrap();
    assert_eq!(pass.id, first.enumeration.unwrap().id);
    assert!(!pass.first && !pass.complete && !ended.page.more);
    assert!(ended.page.changes.is_empty());
    script.verify();
}

#[tokio::test]
async fn requests_boxs_largest_listing_page_when_the_caller_allows_it() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        FolderFixture {
            limit: "1000",
            ..root(None, None)
        },
        Vec::new(),
    );
    let page = script
        .open()
        .list_changes(
            None,
            DocLimits {
                max_items: 1001,
                ..LIMITS
            },
        )
        .await
        .unwrap();
    assert!(!page.more);
    script.verify();
}

#[tokio::test]
async fn honors_http_date_on_a_box_server_error() {
    let mut script = Script::new().await;
    script.login();
    let mut busy = failure(StatusCode::BAD_GATEWAY, "bad_gateway");
    let date = httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(2));
    busy.headers.insert(RETRY_AFTER, date.parse().unwrap());
    script.event_request("now", busy);
    script.events("now", "10", &[]);
    script.folder_page(root(None, None), Vec::new());
    let source = script.open_with(script.config(), Duration::ZERO, 1);
    assert!(!source.list_changes(None, LIMITS).await.unwrap().more);
    let calls = script.fake.requests();
    assert!(calls[3].received_at - calls[2].received_at >= Duration::from_millis(500));
    script.verify();
}

#[tokio::test]
async fn retries_unready_download_with_a_malformed_retry_header() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    let mut waiting = ScriptedResponse::new(StatusCode::ACCEPTED, Body::empty());
    waiting
        .headers
        .insert(RETRY_AFTER, "ask-later".parse().unwrap());
    script.content_request("601", waiting);
    script.file_scope("201", ROOT_PATH);
    script.content_request("601", binary(Body::from(CONTENT)));
    script.file_scope("201", ROOT_PATH);
    let source = script.open_with(script.config(), Duration::ZERO, 1);
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(listed(&page), LIMITS).await.unwrap().bytes,
        CONTENT.as_bytes()
    );
    script.verify();
}

#[tokio::test]
async fn checks_configured_api_egress_before_credentials() {
    let script = Script::new().await;
    let mut config = script.config();
    config.allow_hosts = vec!["example.com".into()];
    let opened = BoxSource::open(
        config,
        Arc::new(|_| panic!("credential resolution outside egress policy")),
        script.fake.base_url.clone(),
        RetryPolicy::default(),
        Duration::ZERO,
    );
    assert_eq!(opened.unwrap_err(), DocError::OutOfScope);
    script.verify();
}

fn shared_link(name: &str, access: &str, permission: &str) -> Value {
    json!({
        "url":format!("https://app.box.com/s/{MARKER}/{name}"), "access":"open",
        "effective_access":access, "effective_permission":permission,
        "is_password_enabled":false, "unshared_at":null, "one_time_passcode":{"mode":"none"}
    })
}

#[tokio::test]
async fn paginates_effective_acls_and_removes_inherited_collaborations_and_links() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let child = &[("0", "All Files"), (ROOT, "Projects"), ("101", "current")];
    let root_link = shared_link("root", "company", "can_download");
    let group = collab(
        "folder",
        ROOT,
        ("group", "401"),
        "viewer uploader",
        "accepted",
    );
    script.folder_info(ROOT, &ROOT_PATH[..1], root_link);
    script.collabs("folder", ROOT, vec![group]);
    script.items(root(None, None), vec![folder("101", "current", ROOT_PATH)]);
    script.folder_info(
        "101",
        ROOT_PATH,
        shared_link("child", "open", "can_download"),
    );
    script.collabs(
        "folder",
        "101",
        vec![collab(
            "folder",
            "101",
            ("user", "403"),
            "previewer",
            "accepted",
        )],
    );
    let mut entry = file("201", "601", CONTENT, "report.txt", child);
    entry["is_accessible_via_shared_link"] = true.into();
    entry["shared_link"] = shared_link("file", "collaborators", "can_download");
    script.items(
        FolderFixture {
            chain: child,
            marker: None,
            next: None,
            limit: "32",
        },
        vec![entry.clone()],
    );
    script.collaboration_page(
        "file",
        "201",
        None,
        ScriptedResponse::json(marker_page(
            1000,
            vec![collab("file", "201", ("user", "402"), "editor", "accepted")],
            Some("acl+2="),
        )),
    );
    let mut expired = collab("file", "201", ("user", "404"), "viewer", "accepted");
    expired["expires_at"] = json!("2020-01-01T00:00:00Z");
    let mut inactive = collab("file", "201", ("user", "407"), "viewer", "accepted");
    inactive["accessible_by"]["is_active"] = false.into();
    script.collaboration_page(
        "file",
        "201",
        Some("acl+2="),
        ScriptedResponse::json(marker_page(
            1000,
            vec![
                expired,
                inactive,
                collab("file", "201", ("user", "405"), "viewer", "pending"),
                collab("file", "201", ("user", "406"), "uploader", "accepted"),
            ],
            None,
        )),
    );

    script.events("10", "10", &[]);
    script.folder_page(root(None, None), vec![folder("101", "current", ROOT_PATH)]);
    entry["shared_link"] = shared_link("file", "collaborators", "can_preview");
    script.folder_page(
        FolderFixture {
            chain: child,
            marker: None,
            next: None,
            limit: "32",
        },
        vec![entry],
    );
    script.collabs(
        "file",
        "201",
        vec![collab("file", "201", ("user", "402"), "editor", "accepted")],
    );

    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap().page;
    let grants = &listed(&first).read_principals;
    assert_eq!(grants.len(), 6);
    for (kind, id) in [
        (PrincipalKind::User, "user-301@example.com"),
        (PrincipalKind::User, "user-402@example.com"),
        (PrincipalKind::Group, "401"),
    ] {
        assert!(grants.contains(&ReadPrincipal {
            kind,
            id: id.into()
        }));
    }
    for access in ["company", "open", "collaborators"] {
        assert!(grants.iter().any(|grant| grant.kind == PrincipalKind::Link
            && grant.id.starts_with(&format!("box:{access}:"))));
    }
    assert!(!first
        .next_cursor
        .as_ref()
        .unwrap()
        .as_str()
        .contains(MARKER));
    assert!(!format!("{first:?}").contains(MARKER));
    let second = known
        .list(&source, first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .page;
    let [DocChange::AccessChanged { item }] = second.changes.as_slice() else {
        panic!("expected ACL removal")
    };
    assert_eq!(item.read_principals, grants[..2]);
    script.verify();
}

#[tokio::test]
async fn missing_or_rejected_events_are_reconciled_without_admin_scopes() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.events("10", "10", &[]);
    script.event_request("10", invalid_parameter("limit"));
    script.event_request("10", invalid_parameter("stream_position"));
    script.events("now", "20", &[]);
    script.folder_page(root(None, None), Vec::new());
    let source = script.open_with(script.config(), Duration::from_secs(900), 0);
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let idle = source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(idle.changes.is_empty() && !idle.more);
    assert_eq!(
        source.list_changes(idle.next_cursor.as_ref(), LIMITS).await,
        Err(DocError::Invalid)
    );
    let recovery = KnownBoxItems::default()
        .list(&source, idle.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(recovery.page.changes.is_empty());
    let pass = recovery.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    assert_eq!(pass.scope, listed(&first).scope);
    assert!(pass.seen.is_empty());
    script.verify();
}

#[tokio::test]
async fn incomplete_scans_do_not_emit_deletes_or_advance_a_failed_page() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.events("10", "10", &[]);
    script.folder_page(root(None, Some("second")), Vec::new());
    script.request(
        "/2.0/folders/100/items",
        &[
            ("usemarker", "true"),
            ("limit", "32"),
            ("fields", FILE_FIELDS),
            ("marker", "second"),
        ],
        failure(
            StatusCode::FORBIDDEN,
            "access_denied_insufficient_permissions",
        ),
        true,
    );
    script.events("10", "10", &[]);
    script.folder_page(root(None, Some("second")), Vec::new());
    script.folder_page(root(Some("second"), None), Vec::new());
    let source = script.open();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Denied)
    );
    let recovered = KnownBoxItems::default()
        .list(&source, first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(recovered.page.changes.is_empty());
    assert!(recovered.enumeration.unwrap().complete);
    script.verify();
}

#[tokio::test]
async fn does_not_forward_bearer_or_accept_content_from_moved_files() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.download("601", CONTENT, false);
    script.file_scope("201", &[("0", "All Files"), ("999", "Outside")]);
    let source = script.open();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(listed(&page), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    script.verify();
}

#[tokio::test]
async fn refuses_content_for_out_of_scope_id_and_redirect() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("777", &[("0", "All Files"), ("999", "Outside")]);
    script.file_scope("201", ROOT_PATH);
    script.content_request("601", redirect("https://outside.example.com/signed"));
    let source = script.open();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let mut forged = listed(&page).clone();
    forged.id = "777".into();
    assert_eq!(
        source.fetch(&forged, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(
        source.fetch(listed(&page), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    script.verify();
}

#[tokio::test]
async fn respects_absent_length_and_read_only_download_denial() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    script.content_request(
        "601",
        failure(
            StatusCode::FORBIDDEN,
            "access_denied_insufficient_permissions",
        ),
    );
    script.file_scope("201", ROOT_PATH);
    let chunks = tokio_stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(CONTENT.as_bytes())),
        Ok(Bytes::from_static(b" extra bytes")),
    ]);
    script.content_request("601", binary(Body::from_stream(chunks)));
    let source = script.open();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let item = listed(&page);
    assert_eq!(source.fetch(item, LIMITS).await, Err(DocError::Denied));
    assert_eq!(
        source
            .fetch(
                item,
                DocLimits {
                    max_bytes: CONTENT.len() as u64,
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::TooLarge)
    );
    script.verify();
}

#[tokio::test]
async fn honours_retry_after_and_reports_an_unready_download() {
    let mut script = Script::new().await;
    script.login();
    script.event_request("now", throttle("1"));
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    let mut waiting = ScriptedResponse::new(StatusCode::ACCEPTED, Body::empty());
    waiting.headers.insert(RETRY_AFTER, "12".parse().unwrap());
    script.content_request("601", waiting);
    let source = script.open_with(script.config(), Duration::ZERO, 1);
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(listed(&page), LIMITS).await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(12)
        })
    );
    let requests = script.fake.requests();
    assert!(requests[3].received_at - requests[2].received_at >= Duration::from_secs(1));
    script.verify();
}

#[tokio::test]
async fn leaves_omission_deletions_to_the_worker_after_the_terminal_marker() {
    let mut script = Script::new().await;
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let page = |marker, next| FolderFixture {
        limit: "1",
        ..root(marker, next)
    };
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        page(None, Some("initial-next")),
        vec![file("201", "601", CONTENT, "first.txt", ROOT_PATH)],
    );
    script.collabs("file", "201", Vec::new());
    script.folder_page(
        page(Some("initial-next"), None),
        vec![file("202", "602", CONTENT, "second.txt", ROOT_PATH)],
    );
    script.collabs("file", "202", Vec::new());
    script.events_with_limit("10", "1", "10", &[]);
    script.folder_page(
        page(None, Some("later-next")),
        vec![file("203", "603", CONTENT, "third.txt", ROOT_PATH)],
    );
    script.collabs("file", "203", Vec::new());
    script.folder_page(page(Some("later-next"), None), Vec::new());
    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, limits).await.unwrap();
    assert!(first.page.more);
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert!(!second.page.more);
    let initial = first.enumeration.unwrap();
    let baseline = second.enumeration.unwrap();
    assert!(initial.first && !initial.complete && !baseline.first && baseline.complete);
    assert_eq!(initial.id, baseline.id);
    let third = known
        .list(&source, second.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert_eq!(third.page.changes.len(), 1);
    assert_eq!(listed(&third.page).id, "203");
    assert!(third.page.more);
    let fourth = known
        .list(&source, third.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert!(!fourth.page.more);
    assert!(fourth.page.changes.is_empty());
    assert!(third.page.skipped.is_empty() && fourth.page.skipped.is_empty());
    let opening = third.enumeration.unwrap();
    let final_pass = fourth.enumeration.unwrap();
    assert_ne!(opening.id, initial.id);
    assert_eq!(opening.id, final_pass.id);
    assert!(opening.first && !opening.complete && !final_pass.first && final_pass.complete);
    assert!(opening.seen.is_empty() && final_pass.seen.is_empty());
    script.verify();
}

#[tokio::test]
async fn a_verified_file_with_a_reserved_path_keeps_omission_detection_and_events_live() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    for first in [true, false] {
        let reserved = folder("101", "evidence", ROOT_PATH);
        let entries = if first {
            vec![
                reserved,
                file("201", "601", CONTENT, "report.txt", ROOT_PATH),
            ]
        } else {
            script.events("10", "11", &["ITEM_UPLOAD"]);
            vec![reserved]
        };
        script.folder_page(root(None, None), entries);
        let chain = &[ROOT_PATH[0], ROOT_PATH[1], ("101", "evidence")];
        script.folder_page(
            FolderFixture {
                chain,
                ..root(None, None)
            },
            vec![file("202", "601", CONTENT, "report.txt", chain)],
        );
        if first {
            script.collabs("file", "201", Vec::new());
        }
    }
    script.events("11", "12", &[]);

    let source = script.open_with(script.config(), Duration::from_secs(900), 0);
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert!(first.page.more);
    assert_eq!(
        first.page.skipped,
        [DocSkip {
            id: Some("202".into()),
            reason: DocError::Invalid
        }]
    );
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&second.page).id, "201");
    let complete = second.enumeration.unwrap();
    assert_eq!(complete.id, first.enumeration.unwrap().id);
    assert!(!complete.first && complete.complete && !second.page.more);

    let fresh = known
        .list(&source, second.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = fresh.enumeration.unwrap();
    assert!(pass.first && pass.complete && !fresh.page.more);
    assert_ne!(pass.id, complete.id);
    assert!(fresh.page.changes.is_empty() && pass.seen.is_empty());
    assert_eq!(fresh.page.skipped, first.page.skipped);
    let idle = known
        .list(&source, fresh.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(idle.enumeration.is_none() && idle.page.changes.is_empty() && !idle.page.more);
    script.verify();
}

#[tokio::test]
async fn a_known_verified_invalid_file_requests_retirement_at_its_skip_index() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.events("10", "11", &["ITEM_MOVE"]);
    script.folder_page(root(None, None), vec![folder("101", "evidence", ROOT_PATH)]);
    let chain = &[ROOT_PATH[0], ROOT_PATH[1], ("101", "evidence")];
    let malformed = json!({"type":"file", "id":"202", "modified_at":42});
    script.folder_page(
        FolderFixture {
            chain,
            ..root(None, None)
        },
        vec![malformed, file("201", "601", CONTENT, "report.txt", chain)],
    );
    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let previous = listed(&first.page);
    assert_eq!(previous.id, "201");
    assert!(!previous.read_principals.is_empty());
    assert!(known.0.contains_key("201"));
    let sync_page = source
        .list_sync_page(first.page.next_cursor.as_ref(), LIMITS, &mut known)
        .await
        .unwrap();
    sync_page
        .validate(first.page.next_cursor.as_ref(), LIMITS.max_items)
        .unwrap();
    let listed = &sync_page.listing.listing;
    assert!(listed.page.changes.is_empty() && !listed.page.more);
    let pass = listed.enumeration.as_ref().unwrap();
    assert!(pass.first && !pass.complete);
    assert_eq!(pass.scope, previous.scope);
    assert_eq!(
        listed.page.skipped,
        [
            DocSkip {
                id: Some("202".into()),
                reason: DocError::Invalid
            },
            DocSkip {
                id: Some("201".into()),
                reason: DocError::Invalid
            },
        ]
    );
    assert_eq!(
        sync_page.skip_retirements(),
        &BTreeMap::from([(1, previous.scope.clone())])
    );
    assert!(sync_page.superseded_pass_id().is_none() && sync_page.listing.provenance.is_empty());
    script.verify();
}

#[tokio::test]
async fn invalid_non_file_entries_cannot_mask_a_file_with_the_same_id() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let mut inactive = folder("201", "old", ROOT_PATH);
    inactive["item_status"] = "trashed".into();
    let malformed = json!({"id":"201", "type":"web_link", "modified_at":42});
    let future = json!({"id":"201", "type":"unknown"});
    script.folder_page(
        root(None, None),
        vec![
            inactive,
            file("201", "601", CONTENT, "report.txt", ROOT_PATH),
            malformed,
            future,
        ],
    );
    script.collabs("file", "201", Vec::new());
    let source = script.open();
    let listing = KnownBoxItems::default()
        .list(&source, None, LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&listing.page).id, "201");
    assert_eq!(
        listing.page.skipped,
        [
            DocSkip {
                id: Some("folder:201".into()),
                reason: DocError::Invalid
            },
            DocSkip {
                id: Some("web_link:201".into()),
                reason: DocError::Invalid
            },
        ]
    );
    assert!(!listing.enumeration.unwrap().complete);
    script.verify();
}

#[tokio::test]
async fn confirms_known_trash_events_before_opening_the_next_pass() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let file_ids = ["201", "202", "203"];
    let files = |ids: &[&str]| {
        ids.iter()
            .map(|id| file(id, "601", CONTENT, &format!("report-{id}.txt"), ROOT_PATH))
            .collect()
    };
    script.folder_page(root(None, None), files(&file_ids));
    for id in file_ids {
        script.collabs("file", id, Vec::new());
    }
    let events: Vec<_> = [
        ("201", "file"),
        ("201", "file"),
        ("202", "file"),
        ("203", "file"),
        ("999", "file"),
        ("100", "folder"),
    ]
    .into_iter()
    .map(|(id, kind)| {
        json!({"type":"event", "event_id":format!("trash-{id}"),
            "event_type":"ITEM_TRASH", "source":{"id":id,"type":kind}})
    })
    .collect();
    script.event_request(
        "10",
        ScriptedResponse::json(json!({
            "chunk_size":events.len(), "entries":events, "next_stream_position":11
        })),
    );
    let fields = &[("fields", "id,type,item_status")];
    script.get(
        "/2.0/files/201/trash",
        fields,
        json!({"id":"201", "type":"file", "item_status":"trashed"}),
    );
    script.request(
        "/2.0/files/202/trash",
        fields,
        failure(StatusCode::NOT_FOUND, "not_found"),
        true,
    );
    script.request(
        "/2.0/files/203/trash",
        fields,
        failure(
            StatusCode::FORBIDDEN,
            "access_denied_insufficient_permissions",
        ),
        true,
    );
    script.events("now", "12", &[]);
    script.folder_page(root(None, None), files(&file_ids[1..]));
    for id in &file_ids[1..] {
        script.collabs("file", id, Vec::new());
    }

    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    known.0.get_mut("202").unwrap().principal_digest = None;
    let events = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(events.enumeration.is_none() && events.page.more);
    assert!(
        matches!(events.page.changes.as_slice(), [DocChange::Delete { id, scope }]
        if id == "201" && scope == &first.enumeration.as_ref().unwrap().scope)
    );
    let scan = known
        .list(&source, events.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = scan.enumeration.unwrap();
    assert!(pass.first && pass.complete && !scan.page.more);
    assert_eq!(pass.seen, ["203"]);
    assert_eq!(scan.page.changes.len(), 1);
    assert_eq!(listed(&scan.page).id, "202");
    script.verify();
}

#[tokio::test]
async fn enumerates_a_wide_tree_without_growing_the_cursor_with_inventory() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let mut marker = None;
    for sibling in 0..1100 {
        let folder_id = (1000 + sibling).to_string();
        let name = format!("folder-{sibling}");
        let next = (sibling < 1099).then(|| format!("next+{sibling}="));
        script.folder_page(
            root(marker.as_deref(), next.as_deref()),
            vec![folder(&folder_id, &name, ROOT_PATH)],
        );
        marker = next;
        let chain = &[ROOT_PATH[0], ROOT_PATH[1], (&folder_id, &name)];
        let ids: Vec<_> = (0..5)
            .map(|index| (10000 + sibling * 5 + index).to_string())
            .collect();
        script.folder_page(
            FolderFixture {
                chain,
                marker: None,
                next: None,
                limit: "32",
            },
            ids.iter()
                .map(|id| file(id, "601", CONTENT, &format!("report-{id}.txt"), chain))
                .collect(),
        );
        for id in ids {
            script.collabs("file", &id, Vec::new());
        }
    }

    let source = script.open();
    let mut known = KnownBoxItems::default();
    let mut cursor = None;
    let mut pass_id = None;
    for page_index in 0..1100 {
        let listing = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
        let pass = listing.enumeration.unwrap();
        assert_eq!(pass.first, page_index == 0);
        assert_eq!(&pass.id, pass_id.get_or_insert(pass.id.clone()));
        assert_eq!(pass.complete, page_index == 1099);
        assert_eq!(listing.page.more, !pass.complete);
        assert_eq!(listing.page.changes.len(), 5);
        assert!(listing.page.skipped.is_empty() && pass.seen.is_empty());
        let next = listing.page.next_cursor.unwrap();
        assert!(next.as_str().len() <= MAX_CURSOR_BYTES);
        let persisted = serde_json::to_string(&next).unwrap();
        cursor = Some(serde_json::from_str(&persisted).unwrap());
    }
    assert_eq!(known.0.len(), 5500);
    script.verify();
}

#[tokio::test]
async fn reports_a_combined_move_replacement_and_acl_change_in_one_observation() {
    let mut script = Script::new().await;
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let page = || FolderFixture {
        limit: "1",
        ..root(None, None)
    };
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        page(),
        vec![file("201", "601", CONTENT, "before.txt", ROOT_PATH)],
    );
    script.collabs(
        "file",
        "201",
        vec![collab("file", "201", ("user", "401"), "viewer", "accepted")],
    );
    script.events_with_limit("10", "1", "11", &["ITEM_RENAME"]);
    script.folder_page(
        page(),
        vec![file("201", "602", "replacement", "after.txt", ROOT_PATH)],
    );
    script.collabs("file", "201", Vec::new());
    let source = script.open();
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, limits).await.unwrap().page;
    let second = known
        .list(&source, first.next_cursor.as_ref(), limits)
        .await
        .unwrap()
        .page;
    let [DocChange::Moved { item, old_path }] = second.changes.as_slice() else {
        panic!("expected a single move observation");
    };
    assert_eq!(old_path.as_str(), "before.txt");
    assert_eq!(item.path.as_str(), "after.txt");
    assert!(item.version.starts_with("602:"));
    assert!(item.read_principals.len() < listed(&first).read_principals.len());
    assert!(!second.more);
    let mut other = script.config();
    other.folder_ids = vec!["999".into()];
    let other = script.open_with(other, Duration::ZERO, 0);
    assert_eq!(
        other
            .list_changes(second.next_cursor.as_ref(), limits)
            .await,
        Err(DocError::OutOfScope)
    );
    script.verify();
}

#[tokio::test]
async fn reports_unsupported_items_as_seen_skips_and_refuses_a_missing_version() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    script.content_request("601", failure(StatusCode::NOT_FOUND, "not_found"));
    script.events("10", "11", &["ITEM_RENAME"]);
    script.folder_page(
        root(None, None),
        vec![file("201", "601", CONTENT, "notes.boxnote", ROOT_PATH)],
    );
    let source = script.open();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(listed(&first), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    let second = KnownBoxItems::default()
        .list(&source, first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(second.page.changes.is_empty());
    assert_eq!(second.page.skipped[0].id.as_deref(), Some("201"));
    assert_eq!(second.page.skipped[0].reason, DocError::UnsupportedMedia);
    assert!(!second.page.more);
    let pass = second.enumeration.unwrap();
    assert!(pass.complete && pass.seen.is_empty());
    script.verify();
}

#[tokio::test]
async fn refuses_an_offset_response_that_would_truncate_the_acl() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        root(None, None),
        vec![file("201", "601", CONTENT, "report.txt", ROOT_PATH)],
    );
    script.collaboration_page(
        "file",
        "201",
        None,
        ScriptedResponse::json(json!({
            "total_count": 1001, "offset": 0, "limit": 1000,
            "entries": [collab("file", "201", ("user", "402"), "viewer", "accepted")]
        })),
    );
    assert_eq!(
        script.open().list_changes(None, LIMITS).await,
        Err(DocError::Invalid)
    );
    script.verify();
}

#[tokio::test]
async fn returns_retry_after_when_previous_requests_used_the_wait_budget() {
    let mut script = Script::new().await;
    script.login();
    script.event_request("now", throttle("2"));
    script.events("now", "10", &[]);
    script.request(
        "/2.0/folders/100",
        &[(
            "fields",
            "id,type,shared_link,path_collection,item_status,trashed_at",
        )],
        throttle("2"),
        true,
    );
    let source = script.open_with(script.config(), Duration::ZERO, 1);
    let limits = DocLimits {
        timeout: Duration::from_millis(3500),
        ..LIMITS
    };
    assert_eq!(
        source.list_changes(None, limits).await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(2)
        })
    );
    script.verify();
}

#[tokio::test]
async fn checks_token_endpoint_egress_before_resolving_the_secret() {
    let script = Script::new().await;
    let egress = EgressPolicy::new(script.config().allow_hosts);
    let provider = Credentials::new(
        Transport::new(egress, RetryPolicy::default()).unwrap(),
        "https://outside.example.com/".parse().unwrap(),
        script.config(),
        Arc::new(|_| panic!("resolved a secret for a disallowed token origin")),
    );
    assert_eq!(
        provider
            .token(None, deadline(LIMITS.timeout).unwrap())
            .await
            .unwrap_err(),
        DocError::OutOfScope
    );
    script.verify();
}

#[tokio::test]
async fn checkpoints_a_first_sync_larger_than_the_requested_page() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    for (ids, marker, next) in [
        (200..232, None, Some("remaining")),
        (232..233, Some("remaining"), None),
    ] {
        let entries = ids
            .clone()
            .map(|id| {
                file(
                    &id.to_string(),
                    "601",
                    CONTENT,
                    &format!("{id}.txt"),
                    ROOT_PATH,
                )
            })
            .collect();
        script.folder_page(root(marker, next), entries);
        for id in ids {
            script.collabs("file", &id.to_string(), Vec::new());
        }
    }
    let source = script.open();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(first.changes.len(), 32);
    assert!(first.more);
    let second = source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&second).id, "232");
    assert!(!second.more);
    script.verify();
}

#[tokio::test]
async fn refuses_repeated_markers_instead_of_establishing_coverage() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.folder_page(
        root(None, Some("repeat")),
        vec![file("201", "601", CONTENT, "report.txt", ROOT_PATH)],
    );
    script.collabs("file", "201", Vec::new());
    script.folder_page(root(Some("repeat"), Some("repeat")), Vec::new());
    let source = script.open();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert!(first.more);
    assert_eq!(
        source
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Invalid)
    );
    script.verify();
}

#[tokio::test]
async fn refuses_malformed_references_and_non_document_content() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    let mut response = ScriptedResponse::new(StatusCode::OK, "<html>maintenance</html>");
    response
        .headers
        .insert(CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
    script.content_request("601", response);
    let source = script.open();
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new("broken cursor")), LIMITS)
            .await,
        Err(DocError::Invalid)
    );
    assert_eq!(
        source
            .list_changes(
                None,
                DocLimits {
                    max_items: 0,
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::Invalid)
    );
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let mut item = listed(&page).clone();
    item.version = "601".into();
    assert_eq!(source.fetch(&item, LIMITS).await, Err(DocError::Invalid));
    item = listed(&page).clone();
    item.media_type = "text/html".into();
    assert_eq!(
        source.fetch(&item, LIMITS).await,
        Err(DocError::UnsupportedMedia)
    );
    assert_eq!(
        source.fetch(listed(&page), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    script.verify();
}

#[test]
fn refuses_to_record_password_protected_and_expired_links() {
    let mut password = shared_link("protected", "open", "can_download");
    password["is_password_enabled"] = true.into();
    let mut expired = shared_link("expired", "open", "can_download");
    expired["unshared_at"] = "2020-01-01T00:00:00Z".into();
    for link in [
        password,
        expired,
        shared_link("denied", "open", "no_access"),
    ] {
        assert!(serde_json::from_value::<acl::SharedLink>(link)
            .unwrap()
            .principal()
            .is_none());
    }
    for mode in ["open", "allowlist", "future-otp-mode"] {
        let mut link = shared_link("otp", "open", "can_download");
        link["one_time_passcode"]["mode"] = mode.into();
        assert!(serde_json::from_value::<acl::SharedLink>(link)
            .unwrap()
            .principal()
            .is_none());
    }
}

#[tokio::test]
async fn uses_the_version_checksum_and_keeps_web_links_out_of_the_file_namespace() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    let mut entry = file("201", "601", CONTENT, "report.txt", ROOT_PATH);
    let sha = entry.as_object_mut().unwrap().remove("sha1").unwrap();
    let web_link = json!({
        "id":"201", "type":"web_link", "name":"Reference", "item_status":"active",
        "path_collection":path(ROOT_PATH)
    });
    script.folder_page(root(None, None), vec![entry.clone(), web_link]);
    script.collabs("file", "201", Vec::new());
    script.events("10", "11", &["ITEM_UPLOAD"]);
    entry["sha1"] = json!("0000000000000000000000000000000000000000");
    script.folder_page(root(None, None), vec![entry]);
    let source = script.open();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        listed(&first).version,
        format!("601:{}", sha.as_str().unwrap())
    );
    assert_eq!(first.skipped[0].id.as_deref(), Some("web_link:201"));
    assert_eq!(first.skipped[0].reason, DocError::UnsupportedMedia);
    let second = source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(second.changes.is_empty());
    assert_eq!(second.skipped[0].id.as_deref(), Some("201"));
    assert_eq!(second.skipped[0].reason, DocError::Invalid);
    script.verify();
}

#[tokio::test]
async fn retries_box_auth_and_unready_downloads_without_requiring_binary_headers() {
    let mut script = Script::new().await;
    script.token_response(throttle("0"));
    script.token_attempt(ScriptedResponse::json(
        json!({"access_token":format!("{MARKER}-token-1")}),
    ));
    script.get(
        "/2.0/users/me",
        &[("fields", "id,enterprise")],
        json!({"id":"92", "enterprise":{"id":"91"}}),
    );
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    let mut waiting = ScriptedResponse::new(StatusCode::ACCEPTED, Body::empty());
    waiting.headers.insert(RETRY_AFTER, "0.05".parse().unwrap());
    script.content_request("601", waiting);
    script.file_scope("201", ROOT_PATH);
    let signed_path = "unstructured/%7Bpath%7D?SiG=Ab%2f%2B%25%3D";
    let locator = script.fake.base_url.join(signed_path).unwrap();
    script.content_request("601", redirect(locator.as_str()));
    script.request(
        "/unstructured/%7Bpath%7D",
        &[("sig", "Ab/+%=")],
        ScriptedResponse::new(StatusCode::OK, CONTENT),
        false,
    );
    script.file_scope("201", ROOT_PATH);
    let source = script.open_with(script.config(), Duration::ZERO, 1);
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let fetched = source.fetch(listed(&page), LIMITS).await.unwrap();
    assert_eq!(fetched.bytes, CONTENT.as_bytes());
    let requests = script.fake.requests();
    let pinned: Vec<_> = requests
        .iter()
        .filter(|call| call.path_and_query.contains("/content?"))
        .collect();
    assert_eq!(pinned.len(), 2);
    assert!(pinned[1].received_at - pinned[0].received_at >= Duration::from_millis(50));
    assert!(requests
        .iter()
        .any(|call| call.path_and_query == format!("/{signed_path}")));
    script.verify();
}

#[tokio::test]
async fn checks_current_scope_before_retrying_an_unready_download() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.file_scope("201", ROOT_PATH);
    let mut waiting = ScriptedResponse::new(StatusCode::ACCEPTED, Body::empty());
    waiting.headers.insert(RETRY_AFTER, "0".parse().unwrap());
    script.content_request("601", waiting);
    script.file_scope("201", &[("0", "All Files"), ("999", "Outside")]);
    let source = script.open_with(script.config(), Duration::ZERO, 1);
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(listed(&page), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    script.verify();
}

#[tokio::test]
async fn refuses_unproved_active_status_and_ignores_unrelated_download_errors() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    let metadata = json!({"id":"201","type":"file","etag":"1","path_collection":path(ROOT_PATH)});
    script.get(
        "/2.0/files/201",
        &[("fields", "id,type,path_collection,item_status,trashed_at")],
        metadata.clone(),
    );
    let mut trashed = metadata;
    trashed["item_status"] = "active".into();
    trashed["trashed_at"] = "2026-12-01T12:30:00Z".into();
    script.get(
        "/2.0/files/201",
        &[("fields", "id,type,path_collection,item_status,trashed_at")],
        trashed,
    );
    script.file_scope("201", ROOT_PATH);
    script.content_request("601", invalid_parameter("range"));
    let source = script.open();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let item = listed(&page);
    assert_eq!(source.fetch(item, LIMITS).await, Err(DocError::OutOfScope));
    assert_eq!(source.fetch(item, LIMITS).await, Err(DocError::OutOfScope));
    assert_eq!(source.fetch(item, LIMITS).await, Err(DocError::Invalid));
    script.verify();
}

#[tokio::test]
async fn preserves_opaque_continuations_and_reconciles_valid_records_on_an_incomplete_pass() {
    let mut script = Script::new().await;
    let stream = "opaque /?Stream_Position=+%&";
    let marker = "page://opaque?Marker=a+b%2F&other=value";
    script.login();
    script.event_request(
        "now",
        ScriptedResponse::json(json!({"next_stream_position":stream})),
    );
    script.folder_page(
        root(None, Some(marker)),
        vec![file("201", "601", CONTENT, "first.txt", ROOT_PATH)],
    );
    script.collabs("file", "201", Vec::new());
    script.folder_page(
        root(Some(marker), None),
        vec![file("202", "602", CONTENT, "second.txt", ROOT_PATH)],
    );
    script.collabs("file", "202", Vec::new());

    script.event_request(
        stream,
        ScriptedResponse::json(json!({"entries":[{"type":"event"}]})),
    );
    script.events("now", stream, &[]);
    let mut optional = file("203", "603", CONTENT, "third.txt", ROOT_PATH);
    for field in ["size", "owned_by", "shared_link", "path_collection"] {
        optional.as_object_mut().unwrap().remove(field);
    }
    let malformed = json!({"type":"file","id":"201","modified_at":42});
    script.folder_page(root(None, None), vec![malformed, optional.clone()]);
    script.collabs(
        "file",
        "203",
        vec![
            json!({"role":"viewer","status":"accepted","accessible_by":{"type":"user"}}),
            collab("file", "203", ("user", "401"), "viewer", "accepted"),
        ],
    );

    script.events("now", "20", &[]);
    script.folder_page(root(None, None), vec![optional]);
    script.collabs(
        "file",
        "203",
        vec![collab("file", "203", ("user", "401"), "viewer", "accepted")],
    );
    let source = script.open_with(script.config(), Duration::from_secs(900), 0);
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap().page;
    assert!(first.more);
    let second = known
        .list(&source, first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .page;
    assert!(!second.more);
    let incomplete = known
        .list(&source, second.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(incomplete.page.changes.len(), 1);
    assert_eq!(listed(&incomplete.page).id, "203");
    assert_eq!(listed(&incomplete.page).size, None);
    assert_eq!(
        listed(&incomplete.page).read_principals,
        vec![ReadPrincipal {
            kind: PrincipalKind::User,
            id: "user-401@example.com".into()
        }]
    );
    assert_eq!(incomplete.page.skipped[0].id.as_deref(), Some("201"));
    assert!(!incomplete.page.more);
    let abandoned = incomplete.enumeration.unwrap();
    assert!(abandoned.first && !abandoned.complete);
    let checkpoint = incomplete.page.next_cursor.unwrap();
    for _ in 0..2 {
        let idle = known
            .list(&source, Some(&checkpoint), LIMITS)
            .await
            .unwrap();
        assert!(idle.enumeration.is_none() && !idle.page.more);
        assert!(idle.page.changes.is_empty() && idle.page.skipped.is_empty());
        assert_eq!(idle.page.next_cursor.as_ref(), Some(&checkpoint));
    }
    let expired = past_reconciliation_interval(&checkpoint);
    let complete = known.list(&source, Some(&expired), LIMITS).await.unwrap();
    assert!(complete.page.changes.is_empty() && complete.page.skipped.is_empty());
    let pass = complete.enumeration.unwrap();
    assert_ne!(pass.id, abandoned.id);
    assert!(pass.first && pass.complete);
    assert_eq!(pass.seen, ["203"]);
    script.verify();
}

#[tokio::test]
async fn checks_the_incoming_cursor_limit_in_bytes_before_authentication() {
    let script = Script::new().await;
    let source = script.open();
    let boundary = " ".repeat(MAX_CURSOR_BYTES);
    let over_limit = "é".repeat(MAX_CURSOR_BYTES / 2 + 1);
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new(boundary)), LIMITS)
            .await,
        Err(DocError::Invalid)
    );
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new(over_limit)), LIMITS)
            .await,
        Err(DocError::TooLarge)
    );
    script.verify();
}

fn past_reconciliation_interval(checkpoint: &Cursor) -> Cursor {
    let mut expired: Value = serde_json::from_str(checkpoint.as_str()).unwrap();
    expired["reconciled_at"] = json!(chrono::Utc::now() - chrono::Duration::seconds(901));
    Cursor::try_new(expired.to_string()).unwrap()
}

#[tokio::test]
async fn drops_an_oversized_advisory_position_without_losing_the_baseline() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", &"1".repeat(MAX_CURSOR_BYTES), &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    script.events("now", "20", &[]);
    script.root_file("201", "601", CONTENT, Vec::new());
    let source = script.open_with(script.config(), Duration::from_secs(900), 0);
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert_eq!(listed(&first.page).id, "201");
    assert!(first.enumeration.unwrap().complete);
    let cursor = first.page.next_cursor.unwrap();
    assert!(cursor.as_str().len() <= MAX_CURSOR_BYTES);
    let idle = known.list(&source, Some(&cursor), LIMITS).await.unwrap();
    assert!(idle.enumeration.is_none() && idle.page.changes.is_empty() && !idle.page.more);
    let expired = past_reconciliation_interval(&cursor);
    let next = known.list(&source, Some(&expired), LIMITS).await.unwrap();
    let pass = next.enumeration.unwrap();
    assert!(pass.first && pass.complete && !next.page.more);
    assert_eq!(pass.seen, ["201"]);
    script.verify();
}

#[tokio::test]
async fn restarts_an_overlong_folder_marker_once_then_continues_to_other_roots() {
    let mut script = Script::new().await;
    script.login();
    script.events("now", "10", &[]);
    // The UTF-8 bytes fit the per-marker budget, but JSON escaping does not.
    let oversized = "\u{1}".repeat(1500);
    for _ in 0..2 {
        script.folder_page(
            root(None, Some(&oversized)),
            vec![file("201", "601", CONTENT, "report.txt", ROOT_PATH)],
        );
        script.collabs("file", "201", Vec::new());
    }
    let next_root = &[ROOT_PATH[0], ("104", "Other")];
    script.folder_page(
        FolderFixture {
            chain: next_root,
            ..root(None, None)
        },
        vec![file("208", "601", CONTENT, "other.txt", next_root)],
    );
    script.collabs("file", "208", Vec::new());
    let mut config = script.config();
    config.folder_ids.push("104".into());
    let source = script.open_with(config, Duration::from_secs(900), 0);
    let mut known = KnownBoxItems::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert_eq!(listed(&first.page).id, "201");
    assert!(first.page.more && !first.enumeration.unwrap().complete);
    let cursor = first.page.next_cursor.unwrap();
    assert!(cursor.as_str().len() <= MAX_CURSOR_BYTES);
    let second = known.list(&source, Some(&cursor), LIMITS).await.unwrap();
    assert_eq!(second.enumeration.unwrap().seen, ["201"]);
    assert!(second.page.more && second.page.changes.is_empty());
    let third = known
        .list(&source, second.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(listed(&third.page).id, "208");
    assert!(!third.page.more && !third.enumeration.unwrap().complete);
    script.verify();
}
