// SPDX-License-Identifier: Apache-2.0
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use chrono::Utc;
use munarium_matrix_docsource::{
    testkit::{assert_conformance, ConnectorFixture, FakeHttp, Scenario, ScriptedResponse},
    DocChange, LogicalPath, PrincipalKind,
};
use reqwest::{header, Method, StatusCode};
use serde_json::{json, Value};

use super::*;
use crate::auth::SCOPES;

const MARKER: &str = "fictional-confluence-redaction-marker";
const DATE: &str = "2026-12-01T05:06:07Z";
const SEARCH: &[(&str, &str)] = &[
    ("cql", "watermark"),
    (
        "cqlcontext",
        r#"{"contentStatuses":["current","archived"]}"#,
    ),
    ("limit", "10"),
];
const FULL_PARENTS: &[(&str, &str)] = &[
    ("space-id", "42"),
    ("status", "current"),
    ("sort", "modified-date"),
    ("limit", "32"),
];
const PAGE_SEARCH_STATUS: &[(&str, &str)] = &[
    ("status", "current"),
    ("status", "archived"),
    ("status", "trashed"),
    ("status", "deleted"),
];
const BLOG_SEARCH_STATUS: &[(&str, &str)] = &[
    ("status", "current"),
    ("status", "trashed"),
    ("status", "deleted"),
];
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 1_048_576,
    timeout: Duration::from_secs(10),
};

fn space() -> Value {
    json!({"id":"42", "key":"DOC", "status":"current"})
}
fn version(number: u64) -> Value {
    json!({"number":number,"createdAt":DATE})
}
fn content(id: &str, title: &str, number: u64) -> Value {
    json!({"id":id,"spaceId":"42","title":title,"status":"current","parentId":null,"version":version(number)})
}
fn attachment(title: &str, number: u64) -> Value {
    json!({"id":"att81","pageId":"51","title":title,"status":"current","mediaType":"text/plain","fileSize":3,"version":version(number)})
}
fn grant(kind: &str, id: &str) -> Value {
    json!({"id":format!("permission-{id}"),"principal":{"type":kind,"id":id},"operation":{"key":"read","targetType":"space"}})
}
fn direct(operation: &str, kind: &str, id: &str) -> Value {
    json!({"operation":operation,"principal":{"principalType":kind,"principalId":id},"createdAt":DATE})
}
fn envelope(rows: Vec<Value>) -> Value {
    json!({"results":rows,"_links":{}})
}
fn problem(status: StatusCode) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(
        status,
        json!({"statusCode":status.as_u16(),"message":MARKER}).to_string(),
    );
    response
        .headers
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    response
}

#[derive(Default)]
struct Script {
    calls: Vec<Call>,
    replies: Vec<ScriptedResponse>,
}

struct Call {
    path: String,
    query: BTreeMap<String, Vec<String>>,
    auth: ExpectedAuth,
}

enum ExpectedAuth {
    Basic,
    Bearer(&'static str),
    Token(&'static str),
    None,
}

impl Script {
    fn expect_v2_page_limit_from(&mut self, start: usize, limit: &str) {
        for call in &mut self.calls[start..] {
            if matches!(
                call.path.as_str(),
                "/wiki/api/v2/pages" | "/wiki/api/v2/blogposts"
            ) || call.path.ends_with("/attachments")
            {
                if let Some(value) = call.query.get_mut("limit") {
                    *value = vec![limit.to_owned()];
                }
            }
        }
    }

    fn call(&mut self, path: &str, query: &[(&str, &str)], reply: ScriptedResponse) {
        let mut expected = BTreeMap::<_, Vec<_>>::new();
        for &(key, value) in query {
            expected
                .entry(key.to_owned())
                .or_default()
                .push(value.to_owned());
        }
        self.calls.push(Call {
            path: path.into(),
            query: expected,
            auth: ExpectedAuth::Basic,
        });
        self.replies.push(reply);
    }
    fn json(&mut self, path: &str, query: &[(&str, &str)], body: Value) {
        self.call(path, query, ScriptedResponse::json(body));
    }
    fn scope(&mut self) {
        self.json("/wiki/api/v2/spaces/42", &[], space());
    }
    fn grants(&mut self, rows: Vec<Value>) {
        self.json(
            "/wiki/api/v2/spaces/42/permissions",
            &[("limit", "100")],
            envelope(rows),
        );
    }
    fn begin(&mut self, rows: Vec<Value>) {
        self.scope();
        self.grants(rows);
    }
    fn parents(&mut self, kind: &str, cursor: Option<&str>, rows: Vec<Value>, next: Option<&str>) {
        let path = format!("/wiki/api/v2/{kind}");
        let continuation = cursor.map(|cursor| [("cursor", cursor)]);
        let query = continuation
            .as_ref()
            .map_or(FULL_PARENTS, |query| &query[..]);
        let mut body = envelope(rows);
        if let Some(next) = next {
            body["_links"]["next"] = json!(format!("{path}?cursor={next}"));
        }
        self.json(&path, query, body);
    }
    fn blogs(&mut self) {
        self.parents("blogposts", None, vec![], None);
    }
    fn restriction(&mut self, kind: &str, id: &str, state: &str) {
        self.json(
            &format!("/wiki/api/v2/{kind}/{id}/restriction-state"),
            &[],
            json!({"state":state}),
        );
    }
    fn children(&mut self, kind: &str, id: &str, rows: Vec<Value>) {
        self.children_with_status(kind, id, rows, false);
    }
    fn children_with_status(&mut self, kind: &str, id: &str, rows: Vec<Value>, incremental: bool) {
        let mut query = vec![
            ("status", "current"),
            ("sort", "modified-date"),
            ("limit", "32"),
        ];
        if incremental {
            query.extend([("status", "archived"), ("status", "trashed")]);
        }
        self.json(
            &format!("/wiki/api/v2/{kind}/{id}/attachments"),
            &query,
            envelope(rows),
        );
    }
    fn parent(
        &mut self,
        id: &str,
        title: &str,
        rows: Vec<Value>,
        seen: Option<&str>,
        next: Option<&str>,
    ) {
        self.parents("pages", seen, vec![content(id, title, 1)], next);
        self.restriction("pages", id, "OPEN");
        self.children("pages", id, rows);
        if next.is_none() {
            self.blogs();
        }
    }
    fn fetch_attachment(&mut self, number: &str, bytes: &'static str, redirect: &str) {
        self.scope();
        self.json(
            "/wiki/api/v2/attachments/81",
            &[],
            attachment("report.txt", number.parse().unwrap()),
        );
        self.json("/wiki/api/v2/pages/51", &[], content("51", "old", 1));
        self.json(
            "/wiki/api/v2/attachments/81",
            &[("version", number)],
            attachment("report.txt", number.parse().unwrap()),
        );
        let mut response = ScriptedResponse::new(StatusCode::FOUND, "");
        response
            .headers
            .insert(header::LOCATION, redirect.parse().unwrap());
        self.call(
            "/wiki/rest/api/content/51/child/attachment/att81/download",
            &[("version", number)],
            response,
        );
        if redirect == "/binary" {
            let mut response = ScriptedResponse::new(StatusCode::OK, bytes);
            response.headers.insert(
                header::CONTENT_TYPE,
                "text/plain; charset=UTF-8".parse().unwrap(),
            );
            self.call("/binary", &[], response);
            self.calls.last_mut().unwrap().auth = ExpectedAuth::None;
        }
    }
    fn refresh(&mut self, previous: &'static str, access: &str, refresh: &str, scopes: &str) {
        self.json(
            "/oauth/token",
            &[],
            json!({"access_token":access,"refresh_token":refresh,"expires_in":3600,"scope":scopes}),
        );
        self.calls.last_mut().unwrap().auth = ExpectedAuth::Token(previous);
    }
    fn resources(&mut self, access: &'static str, cloud_id: uuid::Uuid) {
        self.json(
            "/oauth/token/accessible-resources",
            &[],
            json!([{"id":cloud_id,"scopes":SCOPES,"url":"https://example.com"}]),
        );
        self.calls.last_mut().unwrap().auth = ExpectedAuth::Bearer(access);
    }
    fn bearer_from(&mut self, start: usize, token: &'static str) {
        for call in &mut self.calls[start..] {
            call.auth = ExpectedAuth::Bearer(token);
        }
    }

    async fn start(self) -> TestSite {
        TestSite {
            fake: FakeHttp::start(self.replies).await,
            calls: self.calls,
        }
    }
}

struct TestSite {
    fake: FakeHttp,
    calls: Vec<Call>,
}

impl TestSite {
    fn open(
        &self,
        oauth: Option<Arc<TokenStore>>,
        allow: bool,
        full: Duration,
    ) -> Result<Confluence> {
        self.open_config(
            oauth,
            allow,
            full,
            SpaceSelector::Id(42),
            "fictional-identity",
        )
    }

    fn open_config(
        &self,
        oauth: Option<Arc<TokenStore>>,
        allow: bool,
        full: Duration,
        space: SpaceSelector,
        identity: &str,
    ) -> Result<Confluence> {
        // These variables exist only in this test process and contain fictional values.
        static SET_ENV: std::sync::Once = std::sync::Once::new();
        SET_ENV.call_once(|| {
            std::env::set_var("MATRIX_TEST_CONFLUENCE_EMAIL", "reader@example.com");
            std::env::set_var("MATRIX_TEST_CONFLUENCE_TOKEN", MARKER);
        });
        let token = SecretRef::Env("MATRIX_TEST_CONFLUENCE_TOKEN".into());
        let auth = match oauth {
            Some(refresh_tokens) => Authentication::OAuth {
                client_id: "fictional-client".into(),
                client_secret: token,
                refresh_tokens,
            },
            None => Authentication::ApiToken {
                email: SecretRef::Env("MATRIX_TEST_CONFLUENCE_EMAIL".into()),
                token,
            },
        };
        Confluence::open(
            Config {
                site: Site::Cloud(uuid::Uuid::nil()),
                space,
                credential_identity: identity.into(),
                allow_hosts: vec![if allow {
                    "127.0.0.1".into()
                } else {
                    "example.com".into()
                }],
                auth,
                full_scan_interval: full,
                retry: RetryPolicy {
                    max_retries: 0,
                    ..RetryPolicy::default()
                },
            },
            self.fake.base_url.join("wiki/").unwrap(),
            self.fake.base_url.join("oauth/token").unwrap(),
        )
    }

    fn verify(&self) {
        let actual = self.fake.requests();
        assert_eq!(
            actual.len(),
            self.calls.len(),
            "routes: {:?}",
            actual
                .iter()
                .map(|call| &call.path_and_query)
                .collect::<Vec<_>>()
        );
        assert_eq!(self.fake.remaining(), 0);
        for (actual, expected) in actual.iter().zip(&self.calls) {
            let url = self.fake.base_url.join(&actual.path_and_query).unwrap();
            assert_eq!(url.path(), expected.path);
            let mut query = BTreeMap::<String, Vec<String>>::new();
            for (k, v) in url.query_pairs().into_owned() {
                query.entry(k).or_default().push(v);
            }
            let mut expected_query = expected.query.clone();
            if expected_query
                .get("cql")
                .is_some_and(|value| value == &["watermark"])
            {
                let cql = query.remove("cql").expect("CQL query");
                assert_eq!(cql.len(), 1);
                expected_query.remove("cql");
                let date = cql[0].strip_prefix("space = \"DOC\" AND type IN (page, blogpost, attachment) AND lastmodified >= \"")
                    .and_then(|rest| rest.strip_suffix("\" ORDER BY lastmodified ASC")).expect("documented CQL filter and sort");
                let date = chrono::NaiveDateTime::parse_from_str(date, "%Y-%m-%d %H:%M")
                    .unwrap()
                    .and_utc();
                let queried_utc = date + chrono::TimeDelta::hours(12);
                assert!(queried_utc < Utc::now() - chrono::TimeDelta::hours(12));
                assert!((1454..=1457).contains(&(Utc::now() - date).num_minutes()));
            }
            assert_eq!(query, expected_query, "query for {}", expected.path);
            let authorization = actual
                .headers
                .get(header::AUTHORIZATION)
                .map(|value| value.to_str().unwrap());
            let expected_method = match expected.auth {
                ExpectedAuth::Basic => {
                    use base64::{engine::general_purpose::STANDARD, Engine};
                    assert!(
                        authorization
                            == Some(&format!(
                                "Basic {}",
                                STANDARD.encode(format!("reader@example.com:{MARKER}"))
                            ))
                    );
                    Method::GET
                }
                ExpectedAuth::Bearer(token) => {
                    assert!(authorization == Some(&format!("Bearer {token}")));
                    Method::GET
                }
                ExpectedAuth::None => {
                    assert!(authorization.is_none());
                    Method::GET
                }
                ExpectedAuth::Token(previous) => {
                    assert!(authorization.is_none());
                    assert_eq!(actual.headers[header::CONTENT_TYPE], "application/json");
                    let body: Value = serde_json::from_slice(&actual.body).unwrap();
                    assert!(
                        body == json!({"grant_type":"refresh_token","client_id":"fictional-client","client_secret":MARKER,"refresh_token":previous})
                    );
                    Method::POST
                }
            };
            assert_eq!(actual.method, expected_method);
            if expected.path == "/oauth/token/accessible-resources" {
                assert_eq!(actual.headers[header::ACCEPT], "application/json");
            } else if expected.path.ends_with("/download") {
                assert_ne!(
                    actual
                        .headers
                        .get(header::ACCEPT)
                        .and_then(|value| value.to_str().ok()),
                    Some("application/json")
                );
            }
            if actual.method == Method::GET {
                assert!(actual.body.is_empty());
            }
        }
    }
}

struct TokenStore(tokio::sync::Mutex<(zeroize::Zeroizing<String>, i64, Option<OAuthAccess>)>);

impl TokenStore {
    fn new(initial: &str) -> Self {
        Self(tokio::sync::Mutex::new((
            initial.to_owned().into(),
            0,
            None,
        )))
    }
}

#[async_trait]
impl OAuthRefreshStore for TokenStore {
    async fn refresh(
        &self,
        rejected_generation: Option<i64>,
        exchange: RefreshExchange,
    ) -> Result<OAuthSession> {
        let mut row = self.0.lock().await;
        if let Some(access) = row
            .2
            .as_ref()
            .filter(|access| Some(row.1) != rejected_generation && access.reusable())
        {
            return Ok(OAuthSession {
                generation: row.1,
                access: access.clone(),
                reused: true,
            });
        }
        let rotation = exchange(row.0.clone()).await?;
        row.0 = rotation.refresh_token;
        row.1 += 1;
        row.2 = rotation.access;
        let access = row.2.clone().ok_or(DocError::Denied)?;
        Ok(OAuthSession {
            generation: row.1,
            access,
            reused: false,
        })
    }
}

#[derive(Default)]
struct Fixture {
    site: Option<TestSite>,
    oauth: Option<Arc<TokenStore>>,
    wrong_host: bool,
    rename: bool,
}

#[async_trait]
impl ConnectorFixture for Fixture {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        use Scenario::*;
        let mut s = Script::default();
        self.oauth = None;
        self.wrong_host = scenario == WrongHost;
        self.rename = scenario == Rename;
        match scenario {
            Pagination => {
                for (id, current, next) in [
                    ("51", None, Some("page-2")),
                    ("52", Some("page-2"), Some("page-3")),
                    ("53", Some("page-3"), None),
                ] {
                    s.begin(vec![]);
                    s.parent(id, id, vec![], current, next);
                }
            }
            MidPageFailure => {
                s.begin(vec![]);
                s.parent("51", "First", vec![], None, Some("page-2"));
                s.begin(vec![]);
                s.parents(
                    "pages",
                    Some("page-2"),
                    vec![content("52", "Second", 1)],
                    None,
                );
                s.restriction("pages", "52", "OPEN");
                s.call(
                    "/wiki/api/v2/pages/52/attachments",
                    &[
                        ("status", "current"),
                        ("sort", "modified-date"),
                        ("limit", "32"),
                    ],
                    problem(StatusCode::SERVICE_UNAVAILABLE),
                );
                s.begin(vec![]);
                s.parent("52", "Second", vec![], Some("page-2"), None);
            }
            Throttled => {
                let mut response = problem(StatusCode::TOO_MANY_REQUESTS);
                for (name, value) in [
                    ("retry-after", "3"),
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-nearlimit", "true"),
                    ("ratelimit-reason", "conf-tenant-based"),
                ] {
                    response.headers.insert(name, value.parse().unwrap());
                }
                s.call("/wiki/api/v2/spaces/42", &[], response);
            }
            TokenRefresh => {
                self.oauth = Some(Arc::new(TokenStore::new("refresh-a")));
                let scopes = SCOPES.join(" ");
                s.refresh("refresh-a", "access-a", "refresh-b", &scopes);
                s.resources("access-a", uuid::Uuid::nil());
                s.call(
                    "/wiki/api/v2/spaces/42",
                    &[],
                    problem(StatusCode::UNAUTHORIZED),
                );
                s.bearer_from(2, "access-a");
                s.refresh("refresh-b", "access-b", "refresh-c", &scopes);
                s.resources("access-b", uuid::Uuid::nil());
                s.begin(vec![]);
                s.parent("51", "First", vec![], None, None);
                s.call(
                    "/wiki/api/v2/spaces/42",
                    &[],
                    problem(StatusCode::UNAUTHORIZED),
                );
                s.bearer_from(5, "access-b");
                let start = s.calls.len();
                s.refresh("refresh-c", "access-c", "refresh-d", &scopes);
                s.resources("access-c", uuid::Uuid::nil());
                s.call(
                    "/wiki/api/v2/spaces/42",
                    &[],
                    problem(StatusCode::UNAUTHORIZED),
                );
                s.bearer_from(start + 2, "access-c");
            }
            Rename | Replacement => {
                s.begin(vec![]);
                s.parent("51", "old", vec![attachment("report.txt", 1)], None, None);
                if scenario == Replacement {
                    s.fetch_attachment("1", "old", "/binary");
                }
                s.begin(vec![]);
                if scenario == Rename {
                    s.parent("51", "new", vec![attachment("report.txt", 1)], None, None);
                } else {
                    s.parent("51", "old", vec![attachment("report.txt", 2)], None, None);
                    s.fetch_attachment("2", "new", "/binary");
                }
            }
            Deletion => {
                s.begin(vec![]);
                s.parent("51", "First", vec![], None, None);
                s.begin(vec![]);
                s.parents("pages", None, vec![], None);
                s.blogs();
            }
            AclRemoval => {
                s.begin(vec![grant("user", "reader"), grant("group", "readers")]);
                s.parent("51", "First", vec![], None, None);
                s.begin(vec![grant("user", "reader"), grant("group", "readers")]);
                s.parents("pages", None, vec![content("51", "First", 1)], None);
                s.restriction("pages", "51", "VIEW_RESTRICTED");
                s.json(
                    "/wiki/api/v2/pages/51/permissions",
                    &[("limit", "100")],
                    envelope(vec![direct("update", "user", "reader")]),
                );
                s.children("pages", "51", vec![]);
                s.blogs();
            }
            WrongScope | VersionRace | Oversize => {
                s.begin(vec![]);
                let children = if scenario == Oversize {
                    vec![attachment("report.txt", 1)]
                } else {
                    vec![]
                };
                s.parent("51", "First", children, None, None);
                if scenario != WrongScope {
                    s.scope();
                }
                if scenario == VersionRace {
                    s.json("/wiki/api/v2/pages/51", &[], content("51", "First", 2));
                    s.json(
                        "/wiki/api/v2/pages/51",
                        &[("body-format", "atlas_doc_format"), ("version", "1")],
                        content("51", "First", 2),
                    );
                }
            }
            UnsupportedMedia | InvalidPath => {
                s.begin(vec![]);
                let mut unrecognized = attachment("report.txt", 1);
                unrecognized["mediaType"] = json!("inode/directory");
                let attachments = if scenario == UnsupportedMedia {
                    vec![unrecognized]
                } else {
                    vec![]
                };
                s.parent("51", "..", attachments, None, None);
            }
            WrongHost => {}
            Redaction => s.call(
                "/wiki/api/v2/spaces/42",
                &[],
                problem(StatusCode::FORBIDDEN),
            ),
        }
        self.site = Some(s.start().await);
        self.reopen().await
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        if self.wrong_host {
            // The constructor refuses an unsafe configured host before a trait object can be opened.
            let result = self
                .site
                .as_ref()
                .unwrap()
                .open(None, false, Duration::ZERO);
            return Box::new(Refused(result.unwrap_err()));
        }
        let source = self
            .site
            .as_ref()
            .unwrap()
            .open(self.oauth.clone(), true, Duration::ZERO)
            .unwrap();
        if self.rename {
            Box::new(RenameFixture(source))
        } else {
            Box::new(source)
        }
    }

    fn verify_requests(&self, scenario: Scenario) {
        self.site.as_ref().unwrap().verify();
        if scenario == Scenario::TokenRefresh {
            assert!(
                self.oauth
                    .as_ref()
                    .unwrap()
                    .0
                    .try_lock()
                    .unwrap()
                    .0
                    .as_str()
                    == "refresh-d"
            );
        }
    }

    fn redaction_marker(&self) -> &str {
        MARKER
    }
}

// The shared Rename scenario hardcodes the fixture's old and new paths.
// Assert the real connector paths before translating them for the runner.
struct RenameFixture(Confluence);

const RENAME_PATHS: [(&str, &str); 2] = [
    ("pages/51/attachments/81/old/report.txt", "old/report.txt"),
    ("pages/51/attachments/81/new/report.txt", "new/report.txt"),
];

fn rename_fixture_path(path: &LogicalPath, to_runner: bool) -> LogicalPath {
    let name = RENAME_PATHS
        .iter()
        .find_map(|&(actual, fixture)| {
            let (from, to) = if to_runner {
                (actual, fixture)
            } else {
                (fixture, actual)
            };
            (path.as_str() == from).then_some(to)
        })
        .unwrap_or_else(|| panic!("unexpected rename path: {path:?}"));
    LogicalPath::new(name).unwrap()
}

struct RenameLookup<'a>(&'a mut dyn KnownDocumentLookup);

#[async_trait]
impl KnownDocumentLookup for RenameLookup<'_> {
    async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.0.lookup(id).await?.map(|mut known| {
            if id == "attachments:81" {
                known.path = rename_fixture_path(&known.path, false);
            }
            known
        }))
    }
}

#[async_trait]
impl DocumentSource for RenameFixture {
    fn kind(&self) -> &'static str {
        self.0.kind()
    }
    fn connector_version(&self) -> &'static str {
        self.0.connector_version()
    }
    fn capabilities(&self) -> DocCapabilities {
        self.0.capabilities()
    }
    fn stable_identity_across_renames(&self) -> bool {
        self.0.stable_identity_across_renames()
    }
    async fn probe(&self) -> Result<DocPosture> {
        self.0.probe().await
    }
    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        Ok(self
            .list_page(cursor, limits, &mut NoKnownDocuments)
            .await?
            .page)
    }
    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        let mut listing = self
            .0
            .list_page(cursor, limits, &mut RenameLookup(known))
            .await?;
        for change in &mut listing.page.changes {
            match change {
                DocChange::Upsert { item } if item.id == "attachments:81" => {
                    item.path = rename_fixture_path(&item.path, true);
                }
                DocChange::Moved { item, old_path } if item.id == "attachments:81" => {
                    item.path = rename_fixture_path(&item.path, true);
                    *old_path = rename_fixture_path(old_path, true);
                }
                _ => {}
            }
        }
        Ok(listing)
    }
    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        let mut actual = item.clone();
        if item.id == "attachments:81" {
            actual.path = rename_fixture_path(&item.path, false);
        }
        self.0.fetch(&actual, limits).await
    }
}

struct Refused(DocError);

#[async_trait]
impl DocumentSource for Refused {
    fn kind(&self) -> &'static str {
        "confluence"
    }
    fn connector_version(&self) -> &'static str {
        "confluence@1"
    }
    fn capabilities(&self) -> DocCapabilities {
        unreachable!()
    }
    async fn probe(&self) -> Result<DocPosture> {
        Err(self.0)
    }
    async fn list_changes(&self, _: Option<&Cursor>, _: DocLimits) -> Result<ChangePage> {
        Err(self.0)
    }
    async fn fetch(&self, _: &DocumentRef, _: DocLimits) -> Result<FetchedDocument> {
        Err(self.0)
    }
}

#[tokio::test]
async fn foundation_conformance() {
    assert_conformance(&mut Fixture::default()).await;
}

fn upsert(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected upsert");
    };
    item
}

#[tokio::test]
async fn incremental_search_pins_space_and_follows_cursor_for_blog_and_attachment() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![], None, None);
    s.begin(vec![]);
    s.json("/wiki/rest/api/search", SEARCH,
        json!({"results":[{"content":{"id":"61","type":"blogpost","status":"current"}}],"_links":{"next":"/rest/api/search?cursor=search-2"}}));
    s.json(
        "/wiki/api/v2/blogposts/61",
        BLOG_SEARCH_STATUS,
        content("61", "News", 1),
    );
    s.restriction("blogposts", "61", "OPEN");
    let mut child = attachment("release.txt", 1);
    child.as_object_mut().unwrap().remove("pageId");
    child["blogPostId"] = json!("61");
    s.children_with_status("blogposts", "61", vec![child.clone()], true);
    s.begin(vec![]);
    s.json(
        "/wiki/rest/api/search",
        &[("cursor", "search-2")],
        envelope(vec![
            json!({"content":{"id":"att81","type":"attachment","status":"current"}}),
        ]),
    );
    child["version"] = version(2);
    s.json("/wiki/api/v2/attachments/81", &[], child);
    s.json(
        "/wiki/api/v2/blogposts/61",
        BLOG_SEARCH_STATUS,
        content("61", "News", 1),
    );
    s.restriction("blogposts", "61", "OPEN");
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let first = source
        .list_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    let baseline = first.enumeration.unwrap();
    assert!(baseline.first && baseline.complete && !first.page.more);
    let second = source
        .list_page(
            first.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(second.page.changes.len(), 2);
    assert_eq!(
        upsert(&second.page).path.as_str(),
        "blogposts/61/attachments/81/News/release.txt"
    );
    assert!(second.page.more && second.enumeration.is_none());
    let third = source
        .list_page(
            second.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(third.page.changes.len(), 1);
    assert_eq!(upsert(&third.page).version, "2");
    assert!(!third.page.more && third.enumeration.is_none());
    site.verify();
}

#[tokio::test]
async fn full_scan_replays_failed_page_and_leaves_purge_comparison_to_worker() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![attachment("report.txt", 1)], None, None);
    s.begin(vec![]);
    s.parents("pages", None, vec![], None);
    s.call(
        "/wiki/api/v2/blogposts",
        FULL_PARENTS,
        problem(StatusCode::SERVICE_UNAVAILABLE),
    );
    s.begin(vec![]);
    s.parents("pages", None, vec![], None);
    s.blogs();
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let initial = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(initial.changes.len(), 2);
    assert_eq!(
        source
            .list_changes(initial.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Unavailable)
    );
    let completed = source
        .list_changes(initial.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(completed.changes.is_empty() && !completed.more);
    assert!(!initial.next_cursor.unwrap().as_str().contains("report.txt"));
    site.verify();
}

#[tokio::test]
async fn archived_parent_is_deleted_and_attachment_permissions_inherit() {
    let mut s = Script::default();
    let grants = vec![
        grant("user", "survives"),
        grant("group", "readers"),
        grant("user", "removed"),
    ];
    s.begin(grants.clone());
    let mut page = content("51", "First", 1);
    page["parentId"] = json!("50");
    s.parents("pages", None, vec![page.clone()], None);
    s.restriction("pages", "51", "VIEW_RESTRICTED");
    s.json(
        "/wiki/api/v2/pages/51/permissions",
        &[("limit", "100")],
        envelope(vec![
            direct("read", "user", "survives"),
            direct("read", "group", "readers"),
        ]),
    );
    s.json(
        "/wiki/api/v2/pages/51/ancestors",
        &[("limit", "100")],
        envelope(vec![json!({"type":"folder","id":"50"})]),
    );
    s.restriction("folders", "50", "VIEW_RESTRICTED");
    let mut cursor = envelope(vec![direct("read", "user", "removed")]);
    cursor["_links"]["next"] = json!("/wiki/api/v2/folders/50/permissions?cursor=acl-next");
    s.json(
        "/wiki/api/v2/folders/50/permissions",
        &[("limit", "100")],
        cursor,
    );
    s.json(
        "/wiki/api/v2/folders/50/permissions",
        &[("cursor", "acl-next")],
        envelope(vec![direct("update", "user", "survives")]),
    );
    s.children("pages", "51", vec![attachment("report.txt", 1)]);
    s.blogs();
    s.begin(grants);
    s.json(
        "/wiki/rest/api/search",
        SEARCH,
        envelope(vec![
            json!({"content":{"id":"51","type":"page","status":"archived"}}),
        ]),
    );
    page["status"] = json!("archived");
    s.json("/wiki/api/v2/pages/51", PAGE_SEARCH_STATUS, page);
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(page.changes.len(), 2);
    for event in &page.changes {
        let DocChange::Upsert { item } = event else {
            panic!("expected upsert");
        };
        assert_eq!(item.read_principals.len(), 1);
        assert_eq!(item.read_principals[0].kind, PrincipalKind::User);
        assert_eq!(item.read_principals[0].id, "survives");
    }
    let archived = source
        .list_page(page.next_cursor.as_ref(), LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert!(archived.enumeration.is_none());
    assert_eq!(
        archived.page.changes,
        vec![DocChange::Delete {
            id: "pages:51".into(),
            scope: upsert(&page).scope.clone(),
        }]
    );
    site.verify();
}

#[tokio::test]
async fn pinned_page_preserves_heading_paragraph_and_table() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![], None, None);
    s.scope();
    s.json("/wiki/api/v2/pages/51", &[], content("51", "First", 2));
    let mut pinned = content("51", "First", 1);
    pinned["status"] = json!("historical");
    pinned["title"] = Value::Null;
    fn paragraph(text: &str) -> Value {
        json!({"type":"paragraph","content":[{"type":"text","text":text}]})
    }
    fn cell(kind: &str, text: &str, columns: usize) -> Value {
        json!({"type":kind,"attrs":{"colspan":columns},"content":[paragraph(text)]})
    }
    let adf = json!({"type":"doc","version":1,"content":[
        {"type":"heading","attrs":{"level":2},"content":[{"type":"text","text":"Heading"}]},
        paragraph("First paragraph"), paragraph("Second paragraph"),
        {"type":"table","content":[
            {"type":"tableRow","content":[cell("tableHeader","Name",1),cell("tableHeader","Value",1)]},
            {"type":"tableRow","content":[cell("tableCell","One | two",2)]}
        ]}
    ]});
    pinned["body"] =
        json!({"atlas_doc_format":{"representation":"atlas_doc_format","value":adf.to_string()}});
    s.json(
        "/wiki/api/v2/pages/51",
        &[("body-format", "atlas_doc_format"), ("version", "1")],
        pinned,
    );
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let exported = source.fetch(upsert(&page), LIMITS).await.unwrap();
    assert_eq!(exported.media_type, "text/markdown");
    assert_eq!(exported.version, "1");
    assert_eq!(exported.bytes,b"## Heading\n\nFirst paragraph\n\nSecond paragraph\n\n| Name | Value |\n| --- | --- |\n| One \\| two |  |\n");
    assert_eq!(
        markdown::render(&adf.to_string(), 16),
        Err(DocError::TooLarge)
    );
    site.verify();
}

#[tokio::test]
async fn wrong_space_and_foreign_tenant_pagination_are_refused() {
    let mut s = Script::default();
    s.begin(vec![]);
    let mut outside = content("51", "Outside", 1);
    outside["spaceId"] = json!("52");
    s.parents("pages", None, vec![outside], None);
    s.begin(vec![]);
    let mut reply = ScriptedResponse::json(envelope(vec![]));
    reply.headers.insert(
        header::LINK,
        "<https://example.com/wiki/api/v2/pages?cursor=evil>; rel=\"next\""
            .parse()
            .unwrap(),
    );
    s.call("/wiki/api/v2/pages", FULL_PARENTS, reply);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    for _ in 0..2 {
        assert_eq!(
            source.list_changes(None, LIMITS).await,
            Err(DocError::OutOfScope)
        );
    }
    site.verify();
}

#[tokio::test]
async fn key_resolution_and_cursor_credential_binding() {
    let mut s = Script::default();
    s.json(
        "/wiki/api/v2/spaces",
        &[("keys", "DOC"), ("limit", "2")],
        envelope(vec![space()]),
    );
    s.grants(vec![]);
    s.parent("51", "First", vec![], None, None);
    let site = s.start().await;
    let old = site
        .open_config(
            None,
            true,
            Duration::ZERO,
            SpaceSelector::Key("DOC".into()),
            "reader-one",
        )
        .unwrap();
    let page = old.list_changes(None, LIMITS).await.unwrap();
    let new = site
        .open_config(
            None,
            true,
            Duration::ZERO,
            SpaceSelector::Key("DOC".into()),
            "reader-two",
        )
        .unwrap();
    assert_eq!(
        new.list_changes(page.next_cursor.as_ref(), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    site.verify();
}

#[tokio::test]
async fn quota_reset_delays_next_read_and_retry_after_is_authoritative() {
    let mut s = Script::default();
    let mut response = ScriptedResponse::json(space());
    response
        .headers
        .insert("x-ratelimit-remaining", "0".parse().unwrap());
    response.headers.insert(
        "x-ratelimit-reset",
        (Utc::now() + chrono::TimeDelta::seconds(15))
            .to_rfc3339()
            .parse()
            .unwrap(),
    );
    s.call("/wiki/api/v2/spaces/42", &[], response);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    assert!(
        matches!(source.list_changes(None,LIMITS).await,Err(DocError::Throttled { retry_after }) if retry_after > Duration::ZERO && retry_after <= Duration::from_secs(15))
    );
    site.verify();
}

#[tokio::test]
async fn unlisted_download_and_credentials_are_never_forwarded() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "old", vec![attachment("report.txt", 1)], None, None);
    s.fetch_attachment(
        "1",
        "old",
        &format!("https://example.com/bytes?token={MARKER}"),
    );
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let list = source.list_changes(None, LIMITS).await.unwrap();
    let error = source.fetch(upsert(&list), LIMITS).await.unwrap_err();
    assert_eq!(error, DocError::OutOfScope);
    assert!(!format!("{source:?} {error:?} {error}").contains(MARKER));
    site.verify();
}

#[tokio::test]
async fn rejects_oauth_write_scope_and_a_different_cloud() {
    let mut s = Script::default();
    s.refresh(
        "refresh-a",
        "access-a",
        "refresh-b",
        &format!("{} write:page:confluence", SCOPES.join(" ")),
    );
    s.refresh("refresh-b", "access-b", "refresh-c", &SCOPES.join(" "));
    s.resources("access-b", uuid::Uuid::from_u128(1));
    let site = s.start().await;
    let tokens = Arc::new(TokenStore::new("refresh-a"));
    let source = site.open(Some(tokens), true, Duration::ZERO).unwrap();
    assert_eq!(source.probe().await, Err(DocError::Denied));
    assert_eq!(source.probe().await, Err(DocError::OutOfScope));
    site.verify();
}

#[tokio::test]
async fn cached_oauth_unauthorized_retries_accessible_resources_only_once() {
    let mut script = Script::default();
    script.refresh("refresh-a", "access-a", "refresh-b", &SCOPES.join(" "));
    script.resources("access-a", uuid::Uuid::nil());
    script.scope();
    script.bearer_from(1, "access-a");
    let unauthorized = problem(StatusCode::UNAUTHORIZED);
    script.call("/oauth/token/accessible-resources", &[], unauthorized);
    script.calls.last_mut().unwrap().auth = ExpectedAuth::Bearer("access-a");
    script.refresh("refresh-b", "access-b", "refresh-c", &SCOPES.join(" "));
    script.call(
        "/oauth/token/accessible-resources",
        &[],
        problem(StatusCode::UNAUTHORIZED),
    );
    script.calls.last_mut().unwrap().auth = ExpectedAuth::Bearer("access-b");
    let site = script.start().await;
    let tokens = Arc::new(TokenStore::new("refresh-a"));
    let first = site
        .open(Some(tokens.clone()), true, Duration::ZERO)
        .unwrap();
    first.probe().await.unwrap();
    let next = site.open(Some(tokens), true, Duration::ZERO).unwrap();
    assert_eq!(next.probe().await, Err(DocError::Denied));
    site.verify();
}

#[tokio::test]
async fn oauth_does_not_retry_cached_forbidden_or_fresh_unauthorized() {
    for (status, reused) in [
        (StatusCode::FORBIDDEN, true),
        (StatusCode::UNAUTHORIZED, false),
    ] {
        let mut script = Script::default();
        script.refresh("refresh-a", "access-a", "refresh-b", &SCOPES.join(" "));
        if reused {
            script.resources("access-a", uuid::Uuid::nil());
            script.scope();
        }
        script.call("/oauth/token/accessible-resources", &[], problem(status));
        script.bearer_from(1, "access-a");
        let site = script.start().await;
        let tokens = Arc::new(TokenStore::new("refresh-a"));
        if reused {
            let first = site
                .open(Some(tokens.clone()), true, Duration::ZERO)
                .unwrap();
            first.probe().await.unwrap();
        }
        let source = site.open(Some(tokens), true, Duration::ZERO).unwrap();
        assert_eq!(source.probe().await, Err(DocError::Denied));
        site.verify();
    }
}

#[tokio::test]
async fn oauth_accepts_documented_blog_scope_and_implied_read_scopes() {
    let required = [
        "read:space:confluence",
        "read:page:confluence",
        "read:attachment:confluence",
        "read:content-details:confluence",
        "read:content.metadata:confluence",
        "read:folder:confluence",
        "read:whiteboard:confluence",
        "read:database:confluence",
    ];
    let mut s = Script::default();
    let granted = [
        required.as_slice(),
        &["read:content.permission:confluence", "search:confluence"],
    ]
    .concat();
    let token_scopes = [granted.as_slice(), &["offline_access", "search:confluence"]].concat();
    let resource_scopes = [granted.as_slice(), &["read:group:confluence"]].concat();
    s.refresh(
        "refresh-a",
        "access-a",
        "refresh-b",
        &token_scopes.join(" "),
    );
    s.json(
        "/oauth/token/accessible-resources",
        &[],
        json!([
            {"id":uuid::Uuid::nil(),"scopes":resource_scopes}
        ]),
    );
    s.scope();
    s.bearer_from(1, "access-a");
    let site = s.start().await;
    let tokens = Arc::new(TokenStore::new("refresh-a"));
    let result = site
        .open(Some(tokens), true, Duration::ZERO)
        .unwrap()
        .probe()
        .await
        .unwrap();
    assert!(result.read_only_proven);
    let mut expected = granted;
    expected.sort_unstable();
    assert_eq!(result.granted_scopes, expected);
    site.verify();
}

#[tokio::test]
async fn oauth_can_read_flat_spaces_without_optional_ancestor_scopes() {
    let required = [
        "read:space:confluence",
        "read:page:confluence",
        "read:attachment:confluence",
        "read:content-details:confluence",
        "read:content.metadata:confluence",
    ];
    let mut s = Script::default();
    s.refresh("refresh-a", "access-a", "refresh-b", &required.join(" "));
    s.json(
        "/oauth/token/accessible-resources",
        &[],
        json!([{"id":uuid::Uuid::nil(),"scopes":required}]),
    );
    s.begin(vec![grant("user", "reader")]);
    s.parent("51", "Flat page", vec![], None, None);
    s.begin(vec![grant("user", "reader")]);
    let mut nested = content("52", "Nested page", 1);
    nested["parentId"] = json!("50");
    s.parents("pages", None, vec![nested], None);
    s.restriction("pages", "52", "OPEN");
    s.json(
        "/wiki/api/v2/pages/52/ancestors",
        &[("limit", "100")],
        json!({"results":[{"id":"50","type":"folder"}]}),
    );
    s.call(
        "/wiki/api/v2/folders/50/restriction-state",
        &[],
        problem(StatusCode::FORBIDDEN),
    );
    s.children("pages", "52", vec![]);
    s.blogs();
    s.bearer_from(1, "access-a");
    let site = s.start().await;
    let tokens = Arc::new(TokenStore::new("refresh-a"));
    let source = site.open(Some(tokens), true, Duration::ZERO).unwrap();
    let flat = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(upsert(&flat).read_principals.len(), 1);
    let nested = source
        .list_changes(flat.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(upsert(&nested).read_principals.is_empty());
    site.verify();
}

#[tokio::test]
async fn pagination_reads_multi_link_headers_and_prefers_body_on_gateway() {
    let mut s = Script::default();
    s.begin(vec![]);
    let mut first = ScriptedResponse::json(envelope(vec![content("51", "First", 1)]));
    first.headers.insert(
        header::LINK,
        r#"</wiki/api/v2/pages?cursor=header>; rel="next", </wiki/api/v2/pages>; rel="base""#
            .parse()
            .unwrap(),
    );
    s.call("/wiki/api/v2/pages", FULL_PARENTS, first);
    s.restriction("pages", "51", "OPEN");
    s.children("pages", "51", vec![]);
    s.begin(vec![]);
    let mut second = ScriptedResponse::json(json!({
        "results":[content("52", "Second", 1)],
        "_links":{"next":"/wiki/api/v2/pages?marker=a%2fb&cursor=body"}
    }));
    second.headers.insert(
        header::LINK,
        r#"<https://tenant.atlassian.net/wiki/api/v2/pages?cursor=body&marker=a%2Fb>; rel="next""#
            .parse()
            .unwrap(),
    );
    s.call("/wiki/api/v2/pages", &[("cursor", "header")], second);
    s.restriction("pages", "52", "OPEN");
    s.children("pages", "52", vec![]);
    s.begin(vec![]);
    s.json(
        "/wiki/api/v2/pages",
        &[("marker", "a/b"), ("cursor", "body")],
        envelope(vec![content("53", "Third", 1)]),
    );
    s.restriction("pages", "53", "OPEN");
    s.children("pages", "53", vec![]);
    s.blogs();
    let gateway = "/ex/confluence/00000000-0000-0000-0000-000000000001";
    for call in &mut s.calls {
        call.path.insert_str(0, gateway);
    }
    let site = s.start().await;
    let mut source = site.open(None, true, Duration::ZERO).unwrap();
    source.base = site
        .fake
        .base_url
        .join(&format!("{gateway}/wiki/"))
        .unwrap();
    let mut cursor = None;
    for (id, more) in [("pages:51", true), ("pages:52", true), ("pages:53", false)] {
        let page = source.list_changes(cursor.as_ref(), LIMITS).await.unwrap();
        assert_eq!(upsert(&page).id, id);
        assert_eq!(page.more, more);
        cursor = page.next_cursor;
    }
    assert!(site.fake.requests().iter().any(|request| request
        .path_and_query
        .ends_with("?marker=a%2fb&cursor=body")));
    site.verify();
}

#[tokio::test]
async fn legacy_cursor_offsets_restart_with_a_fresh_full_pass() {
    for format in [3, 4, 5] {
        let mut s = Script::default();
        s.begin(vec![]);
        s.parent("51", "First", vec![], None, Some("old-query"));
        s.begin(vec![]);
        s.parent("52", "Fresh", vec![], None, None);
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let first = source
            .list_page(None, LIMITS, &mut NoKnownDocuments)
            .await
            .unwrap();
        assert!(first.page.more);
        let old_id = first.enumeration.unwrap().id;
        let mut saved: Value =
            serde_json::from_str(first.page.next_cursor.unwrap().as_str()).unwrap();
        saved["format"] = json!(format);
        let pass = saved["pass"].as_object_mut().unwrap();
        pass.remove("incomplete");
        pass.insert("unidentified".into(), json!(false));
        let last = source
            .list_sync_page(
                Some(&Cursor::new(saved.to_string())),
                LIMITS,
                &mut NoKnownDocuments,
            )
            .await
            .unwrap();
        assert_eq!(last.superseded_pass_id(), Some(old_id.as_str()));
        let last = last.listing.listing;
        let pass = last.enumeration.unwrap();
        assert!(pass.first && pass.complete);
        assert_ne!(pass.id, old_id);
        assert_eq!(upsert(&last.page).id, "pages:52");
        site.verify();
    }
}

#[tokio::test]
async fn masked_acl_denials_withdraw_grants_without_aborting_enumeration() {
    use munarium_matrix_docsource::{principal_digest, LogicalPath, ReadPrincipal};

    for (denied, status) in [
        ("space", StatusCode::NOT_FOUND),
        ("restriction", StatusCode::NOT_FOUND),
        ("restriction", StatusCode::FORBIDDEN),
        ("permissions", StatusCode::NOT_FOUND),
        ("ancestors", StatusCode::NOT_FOUND),
    ] {
        let mut s = Script::default();
        s.scope();
        if denied == "space" {
            s.call(
                "/wiki/api/v2/spaces/42/permissions",
                &[("limit", "100")],
                problem(status),
            );
        } else {
            s.grants(vec![grant("user", "reader")]);
        }
        let mut parent = content("51", "First", 1);
        if denied == "ancestors" {
            parent["parentId"] = json!("50");
        }
        s.parents("pages", None, vec![parent], None);
        match denied {
            "restriction" => s.call(
                "/wiki/api/v2/pages/51/restriction-state",
                &[],
                problem(status),
            ),
            "permissions" => {
                s.restriction("pages", "51", "VIEW_RESTRICTED");
                s.call(
                    "/wiki/api/v2/pages/51/permissions",
                    &[("limit", "100")],
                    problem(status),
                );
            }
            "ancestors" => {
                s.restriction("pages", "51", "OPEN");
                s.call(
                    "/wiki/api/v2/pages/51/ancestors",
                    &[("limit", "100")],
                    problem(status),
                );
            }
            _ => s.restriction("pages", "51", "OPEN"),
        }
        s.children("pages", "51", vec![]);
        s.blogs();
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let mut known = KnownFixture(BTreeMap::from([(
            "pages:51".into(),
            KnownDocument {
                path: LogicalPath::new("pages/51/First.md").unwrap(),
                version: "1".into(),
                principal_digest: Some(principal_digest(&[ReadPrincipal {
                    kind: PrincipalKind::User,
                    id: "reader".into(),
                }])),
            },
        )]));
        let listing = source.list_page(None, LIMITS, &mut known).await.unwrap();
        assert!(listing.enumeration.unwrap().complete);
        assert!(
            matches!(&listing.page.changes[..], [DocChange::AccessChanged { item }] if item.read_principals.is_empty()),
            "{denied}"
        );
        site.verify();
    }
}

#[tokio::test]
async fn truncated_ancestor_chain_reads_the_highest_ancestor_segment() {
    let mut s = Script::default();
    s.begin(vec![grant("user", "reader")]);
    let mut page = content("151", "Nested", 1);
    page["parentId"] = json!("150");
    s.parents("pages", None, vec![page], None);
    s.restriction("pages", "151", "OPEN");
    let closest: Vec<_> = (51..=150)
        .map(|id| json!({"id":id.to_string(),"type":"page"}))
        .collect();
    s.json(
        "/wiki/api/v2/pages/151/ancestors",
        &[("limit", "100")],
        json!({"results":closest}),
    );
    for id in 51..=150 {
        s.restriction("pages", &id.to_string(), "OPEN");
    }
    s.json(
        "/wiki/api/v2/pages/51/ancestors",
        &[("limit", "100")],
        json!({"results":[{"id":"50","type":"page"}]}),
    );
    s.restriction("pages", "50", "VIEW_RESTRICTED");
    s.json(
        "/wiki/api/v2/pages/50/permissions",
        &[("limit", "100")],
        envelope(vec![direct("read", "user", "other")]),
    );
    s.children("pages", "151", vec![]);
    s.blogs();
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert!(upsert(&page).read_principals.is_empty());
    site.verify();
}

#[tokio::test]
async fn incremental_attachment_skips_an_unresolvable_parent_and_keeps_reading() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![], None, None);
    s.begin(vec![]);
    s.json(
        "/wiki/rest/api/search",
        SEARCH,
        envelope(vec![
            json!({"content":{"id":"att81","type":"attachment","status":"current"}}),
            json!({"content":{"id":"52","type":"page","status":"current"}}),
        ]),
    );
    s.json(
        "/wiki/api/v2/attachments/81",
        &[],
        attachment("report.txt", 1),
    );
    s.call(
        "/wiki/api/v2/pages/51",
        PAGE_SEARCH_STATUS,
        problem(StatusCode::NOT_FOUND),
    );
    s.json(
        "/wiki/api/v2/pages/52",
        PAGE_SEARCH_STATUS,
        content("52", "Later", 1),
    );
    s.restriction("pages", "52", "OPEN");
    s.children_with_status("pages", "52", vec![], true);
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let later = source
        .list_page(first.next_cursor.as_ref(), LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert!(later.enumeration.is_none() && !later.page.more);
    assert_eq!(upsert(&later.page).id, "pages:52");
    assert_eq!(
        later.page.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some("attachments:81".into()),
            reason: DocError::Invalid
        }]
    );
    site.verify();
}

#[tokio::test]
async fn missing_attachment_waits_for_authoritative_enumeration() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent(
        "51",
        "Parent",
        vec![attachment("report.txt", 1)],
        None,
        None,
    );
    s.begin(vec![]);
    s.json(
        "/wiki/rest/api/search",
        SEARCH,
        envelope(vec![
            json!({"content":{"id":"att81","type":"attachment","status":"current"}}),
        ]),
    );
    s.call(
        "/wiki/api/v2/attachments/81",
        &[],
        problem(StatusCode::NOT_FOUND),
    );
    s.begin(vec![]);
    s.parent("51", "Parent", vec![], None, None);
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let baseline = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(upsert(&baseline).id, "attachments:81");
    let lookup = &mut NoKnownDocuments;
    let feed = source
        .list_page(baseline.next_cursor.as_ref(), LIMITS, lookup)
        .await
        .unwrap();
    assert!(feed.enumeration.is_none() && feed.page.changes.is_empty());
    assert_eq!(feed.page.skipped.len(), 1);
    assert_eq!(feed.page.skipped[0].id.as_deref(), Some("attachments:81"));
    let full = site
        .open(None, true, Duration::ZERO)
        .unwrap()
        .list_page(feed.page.next_cursor.as_ref(), LIMITS, lookup)
        .await
        .unwrap();
    assert!(full.enumeration.unwrap().complete);
    assert_eq!(full.page.changes.len(), 1);
    assert_eq!(upsert(&full.page).id, "pages:51");
    site.verify();
}

#[tokio::test]
async fn incremental_search_skips_custom_content_attachments_and_keeps_reading() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "Parent", vec![], None, None);
    s.begin(vec![]);
    s.json(
        "/wiki/rest/api/search",
        SEARCH,
        envelope(vec![
            json!({"content":{"id":"att81","type":"attachment","status":"current"}}),
            json!({"content":{"id":"52","type":"page","status":"current"}}),
        ]),
    );
    let mut custom = attachment("custom.txt", 1);
    custom["pageId"] = Value::Null;
    custom["customContentId"] = json!("91");
    s.json("/wiki/api/v2/attachments/81", &[], custom);
    s.json(
        "/wiki/api/v2/pages/52",
        PAGE_SEARCH_STATUS,
        content("52", "Later", 1),
    );
    s.restriction("pages", "52", "OPEN");
    s.children_with_status("pages", "52", vec![], true);
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let later = source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(upsert(&later).id, "pages:52");
    assert_eq!(
        later.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some("attachments:81".into()),
            reason: DocError::UnsupportedMedia,
        }]
    );
    assert!(!later.more);
    site.verify();
}

#[tokio::test]
async fn successful_quota_responses_support_structured_and_legacy_reset_formats() {
    let reset = Utc::now() + chrono::TimeDelta::minutes(2);
    for (headers, max_delay) in [
        (
            vec![(
                "ratelimit",
                format!(r#""tenant-app-quota";r=0;t={}"#, u64::MAX),
            )],
            900,
        ),
        (
            vec![(
                "ratelimit",
                r#""global-app-quota";r=4;t=600, "tenant-app-quota";t=15;r=0"#.to_owned(),
            )],
            15,
        ),
        (
            vec![
                ("x-ratelimit-remaining", "0".into()),
                (
                    "x-ratelimit-reset",
                    reset.format("%Y-%m-%dT%H:%MZ").to_string(),
                ),
            ],
            120,
        ),
        (
            vec![
                ("x-ratelimit-remaining", "0".into()),
                ("x-ratelimit-reset", reset.timestamp().to_string()),
            ],
            120,
        ),
    ] {
        let mut s = Script::default();
        let mut response = ScriptedResponse::json(space());
        for (header, value) in headers {
            response.headers.insert(header, value.parse().unwrap());
        }
        s.call("/wiki/api/v2/spaces/42", &[], response);
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        assert!(
            matches!(source.list_changes(None, LIMITS).await, Err(DocError::Throttled { retry_after }) if retry_after > Duration::ZERO && retry_after <= Duration::from_secs(max_delay))
        );
        site.verify();
    }
}

#[tokio::test]
async fn hostile_quota_delays_are_bounded_on_success_and_error() {
    for success in [true, false] {
        let mut s = Script::default();
        let mut response = if success {
            ScriptedResponse::json(space())
        } else {
            problem(StatusCode::TOO_MANY_REQUESTS)
        };
        response
            .headers
            .insert("ratelimit", r#""tenant";r=0;t=2592000"#.parse().unwrap());
        response
            .headers
            .insert("x-ratelimit-remaining", "0".parse().unwrap());
        response
            .headers
            .insert("x-ratelimit-reset", "2090-01-01T00:00:00Z".parse().unwrap());
        response
            .headers
            .insert(header::RETRY_AFTER, "2592000".parse().unwrap());
        s.call("/wiki/api/v2/spaces/42", &[], response);
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let result = source.list_changes(None, LIMITS).await;
        assert!(
            matches!(result, Err(DocError::Throttled { retry_after }) if retry_after > Duration::ZERO && retry_after <= Duration::from_secs(900)),
            "{result:?}"
        );
        if success {
            let stored = source.quota_reset.lock().await.unwrap();
            assert!(stored <= Instant::now() + Duration::from_secs(900));
        }
        site.verify();
    }
}

#[tokio::test]
async fn changed_parent_page_cannot_complete_a_deletion_pass() {
    let mut s = Script::default();
    let first = content("51", "First", 1);
    let second = content("52", "Second", 1);
    s.begin(vec![]);
    s.parents("pages", None, vec![first.clone(), second.clone()], None);
    s.restriction("pages", "51", "OPEN");
    s.children("pages", "51", vec![attachment("child.txt", 1)]);
    s.expect_v2_page_limit_from(0, "2");
    let resume = s.calls.len();
    s.begin(vec![]);
    s.parents("pages", None, vec![second.clone()], None);
    s.expect_v2_page_limit_from(resume, "2");
    s.begin(vec![]);
    s.parents("pages", None, vec![second], None);
    s.restriction("pages", "52", "OPEN");
    s.children("pages", "52", vec![]);
    s.blogs();
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let mut known = NoKnownDocuments;
    let limits = DocLimits {
        max_items: 2,
        ..LIMITS
    };
    let opening = source.list_page(None, limits, &mut known).await.unwrap();
    assert_eq!(opening.page.changes.len(), 2);
    assert!(
        matches!(&opening.page.changes[1], DocChange::Upsert { item } if item.id == "pages:51")
    );
    let interrupted = source
        .list_page(opening.page.next_cursor.as_ref(), limits, &mut known)
        .await
        .unwrap();
    let interrupted_pass = interrupted.enumeration.unwrap();
    assert_eq!(interrupted_pass.id, opening.enumeration.unwrap().id);
    assert!(!interrupted_pass.complete && !interrupted.page.more);
    assert!(interrupted.page.changes.is_empty());
    let replay = source
        .list_page(interrupted.page.next_cursor.as_ref(), LIMITS, &mut known)
        .await
        .unwrap();
    assert_eq!(upsert(&replay.page).id, "pages:52");
    let replay_pass = replay.enumeration.unwrap();
    assert!(replay_pass.first && replay_pass.complete);
    assert_ne!(interrupted_pass.id, replay_pass.id);
    site.verify();
}

#[tokio::test]
async fn reordered_attachments_cannot_complete_a_deletion_pass() {
    let mut s = Script::default();
    let first = attachment("first.txt", 1);
    let mut second = attachment("second.txt", 1);
    second["id"] = json!("att82");
    let parents = vec![content("50", "Earlier", 1), content("51", "Parent", 1)];
    for (step, rows) in [vec![first.clone(), second.clone()], vec![second, first]]
        .into_iter()
        .enumerate()
    {
        s.begin(vec![]);
        s.parents("pages", None, parents.clone(), None);
        if step == 0 {
            s.restriction("pages", "50", "OPEN");
            s.children("pages", "50", vec![]);
        }
        s.restriction("pages", "51", "OPEN");
        s.children("pages", "51", rows);
    }
    s.expect_v2_page_limit_from(0, "2");
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let limits = DocLimits {
        max_items: 2,
        ..LIMITS
    };
    let opening = source.list_changes(None, limits).await.unwrap();
    assert_eq!(opening.changes.len(), 2);
    assert!(
        matches!(&opening.changes[1], DocChange::Upsert { item } if item.id == "attachments:81")
    );
    let next = source
        .list_page(opening.next_cursor.as_ref(), limits, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert!(!next.enumeration.unwrap().complete && !next.page.more);
    assert!(next.page.changes.is_empty());
    site.verify();
}

#[tokio::test]
async fn attachment_paths_identify_parent_kind_parent_and_attachment() {
    let mut s = Script::default();
    let first = attachment("same.txt", 1);
    let mut second = first.clone();
    second["id"] = json!("att82");
    let mut third = attachment("same.txt", 1);
    third["id"] = json!("att83");
    third.as_object_mut().unwrap().remove("pageId");
    third["blogPostId"] = json!("52");
    s.begin(vec![]);
    s.parents("pages", None, vec![content("51", "pages", 1)], None);
    s.restriction("pages", "51", "OPEN");
    s.children("pages", "51", vec![first, second]);
    s.parents("blogposts", None, vec![content("52", "pages", 1)], None);
    s.restriction("blogposts", "52", "OPEN");
    s.children("blogposts", "52", vec![third]);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let paths: Vec<_> = page
        .changes
        .iter()
        .filter_map(|change| match change {
            DocChange::Upsert { item } if item.id.starts_with("attachments:") => {
                Some(item.path.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        paths,
        [
            "pages/51/attachments/81/pages/same.txt",
            "pages/51/attachments/82/pages/same.txt",
            "blogposts/52/attachments/83/pages/same.txt"
        ]
    );
    site.verify();
}

#[tokio::test]
async fn ambiguous_space_assignments_prove_no_read_grants() {
    let mut s = Script::default();
    let assignment = |id: &str, key: &str, target: &str| json!({"id":id,"principal":{"type":"user","id":id},"operation":{"key":key,"targetType":target}});
    s.begin(vec![
        assignment("reader", "read", "space"),
        assignment("unverified", "use", "page"),
        assignment("other", "use", "space"),
    ]);
    s.parent("51", "First", vec![], None, None);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let principals = &upsert(&page).read_principals;
    assert_eq!(principals.len(), 1);
    assert_eq!(principals[0].id, "reader");
    site.verify();
}

#[tokio::test]
async fn attachment_pages_resume_at_item_limit_and_keep_vendor_query_intact() {
    let mut s = Script::default();
    let mut next_child = attachment("Second.txt", 1);
    next_child["id"] = json!("att82");
    let mut last_child = attachment("Third.txt", 1);
    last_child["id"] = json!("att83");
    let query = "position=a%2Fb+%7E&flags=red&flags=blue";
    let parents = vec![content("50", "Earlier", 1), content("51", "Parent", 1)];
    for step in 0..3 {
        s.begin(vec![]);
        s.parents("pages", None, parents.clone(), None);
        if step == 0 {
            s.restriction("pages", "50", "OPEN");
            s.children("pages", "50", vec![]);
        }
        s.restriction("pages", "51", "OPEN");
        if step < 2 {
            let mut body = envelope(vec![attachment("First.txt", 1), next_child.clone()]);
            body["_links"]["next"] = json!(format!("/wiki/api/v2/pages/51/attachments?{query}"));
            s.json(
                "/wiki/api/v2/pages/51/attachments",
                &[
                    ("status", "current"),
                    ("sort", "modified-date"),
                    ("limit", "2"),
                ],
                body,
            );
        } else {
            s.json(
                "/wiki/api/v2/pages/51/attachments",
                &[("position", "a/b ~"), ("flags", "red"), ("flags", "blue")],
                envelope(vec![last_child.clone()]),
            );
        }
    }
    s.expect_v2_page_limit_from(0, "2");
    s.begin(vec![]);
    s.blogs();
    let site = s.start().await;
    let mut previous = None;
    let mut pass_id = None;
    for expected in [
        &["pages:50", "attachments:81"][..],
        &["attachments:82"],
        &["attachments:83", "pages:51"],
    ] {
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let listing = source
            .list_page(
                previous.as_ref(),
                DocLimits {
                    max_items: 2,
                    ..LIMITS
                },
                &mut NoKnownDocuments,
            )
            .await
            .unwrap();
        let pass = listing.enumeration.unwrap();
        let page = listing.page;
        assert_eq!(page.changes.len(), expected.len());
        for (change, expected_id) in page.changes.iter().zip(expected) {
            assert!(matches!(change, DocChange::Upsert { item } if item.id == *expected_id));
        }
        assert_eq!(pass.scope, upsert(&page).scope);
        assert!(page.more && !pass.complete && pass.seen.is_empty());
        assert_eq!(pass.first, previous.is_none());
        assert_eq!(&pass.id, pass_id.get_or_insert_with(|| pass.id.clone()));
        let cursor = page.next_cursor.unwrap();
        assert!(cursor.as_str().len() < 1024 && !cursor.as_str().contains("First.txt"));
        previous = Some(cursor);
    }
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let final_page = source
        .list_page(previous.as_ref(), LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    let final_pass = final_page.enumeration.unwrap();
    assert!(final_page.page.changes.is_empty() && !final_page.page.more);
    assert!(final_pass.complete && !final_pass.first);
    assert_eq!(Some(final_pass.id), pass_id);
    assert!(site
        .fake
        .requests()
        .iter()
        .any(|request| request.path_and_query.ends_with(query)));
    site.verify();
}

struct KnownFixture(BTreeMap<String, KnownDocument>);

#[async_trait]
impl KnownDocumentLookup for KnownFixture {
    async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.0.get(id).cloned())
    }
}

#[tokio::test]
async fn worker_lookup_distinguishes_unchanged_from_missing_acl_digest() {
    use munarium_matrix_docsource::{principal_digest, LogicalPath, ReadPrincipal};

    let mut s = Script::default();
    let grants = vec![grant("user", "reader"), grant("group", "readers")];
    s.begin(grants.clone());
    s.parent("51", "Known", vec![], None, Some("next"));
    s.expect_v2_page_limit_from(0, "1");
    s.begin(grants);
    s.parent("52", "Learn", vec![], Some("next"), None);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let group = ReadPrincipal {
        kind: PrincipalKind::Group,
        id: "readers".into(),
    };
    let user = ReadPrincipal {
        kind: PrincipalKind::User,
        id: "reader".into(),
    };
    let mut known = KnownFixture(BTreeMap::from([
        (
            "pages:51".into(),
            KnownDocument {
                path: LogicalPath::new("pages/51/Known.md").unwrap(),
                version: "1".into(),
                principal_digest: Some(principal_digest(&[group.clone(), user, group])),
            },
        ),
        (
            "pages:52".into(),
            KnownDocument {
                path: LogicalPath::new("pages/52/Learn.md").unwrap(),
                version: "1".into(),
                principal_digest: None,
            },
        ),
    ]));
    let first = source
        .list_page(
            None,
            DocLimits {
                max_items: 1,
                ..LIMITS
            },
            &mut known,
        )
        .await
        .unwrap();
    assert!(first.page.changes.is_empty() && first.page.more);
    let baseline = first.enumeration.unwrap();
    assert_eq!(baseline.seen, ["pages:51"]);
    let last = source
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut known)
        .await
        .unwrap();
    assert_eq!(upsert(&last.page).id, "pages:52");
    let final_pass = last.enumeration.unwrap();
    assert_eq!(final_pass.id, baseline.id);
    assert!(final_pass.complete && final_pass.seen.is_empty());
    site.verify();
}

#[tokio::test]
async fn unidentified_items_cannot_complete_a_pass_even_after_reopening() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parents(
        "pages",
        None,
        vec![json!({"title":"Missing ID"}), content("51", "Known", 1)],
        Some("next"),
    );
    s.restriction("pages", "51", "OPEN");
    s.children("pages", "51", vec![]);
    s.begin(vec![]);
    s.parent("52", "Later", vec![], Some("next"), None);
    s.begin(vec![]);
    s.parents("pages", None, vec![], None);
    s.blogs();
    let site = s.start().await;
    let source = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let first = source
        .list_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert_eq!(upsert(&first.page).id, "pages:51");
    assert!(first.page.more);
    let pass = first.enumeration.unwrap();
    let reopened = site.open(None, true, Duration::from_secs(3600)).unwrap();
    let terminal = reopened
        .list_page(
            first.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(upsert(&terminal.page).id, "pages:52");
    assert!(!terminal.page.more);
    let incomplete = terminal.enumeration.unwrap();
    assert_eq!(incomplete.id, pass.id);
    assert!(!incomplete.first && !incomplete.complete);
    let replacement = reopened
        .list_page(
            terminal.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap()
        .enumeration
        .unwrap();
    assert_ne!(replacement.id, pass.id);
    assert!(replacement.first && replacement.complete);
    site.verify();
}

#[tokio::test]
async fn archiving_a_space_supersedes_earlier_visit_marks() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "Previously visible", vec![], None, Some("next"));
    let mut archived = space();
    archived["status"] = json!("archived");
    s.json("/wiki/api/v2/spaces/42", &[], archived);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let first = source
        .list_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert!(first.page.more);
    let earlier = first.enumeration.unwrap();
    let archived = source
        .list_sync_page(
            first.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(archived.superseded_pass_id(), Some(earlier.id.as_str()));
    let archived = archived.listing.listing;
    assert!(archived.page.changes.is_empty() && !archived.page.more);
    let empty = archived.enumeration.unwrap();
    assert_eq!(empty.scope, earlier.scope);
    assert_ne!(empty.id, earlier.id);
    assert!(empty.first && empty.complete && empty.seen.is_empty());
    site.verify();
}

#[tokio::test]
async fn retirement_requires_a_verified_item_with_a_known_invalid_path_or_media() {
    let mut s = Script::default();
    s.begin(vec![]);
    let mut malformed = content("50", "Unverified", 1);
    malformed["title"] = json!({"unexpected":true});
    let parent = content("51", "Parent", 1);
    s.parents(
        "pages",
        None,
        vec![malformed, parent, content("52", ".", 1)],
        None,
    );
    s.restriction("pages", "51", "OPEN");
    let mut unsupported = attachment("unsupported.txt", 1);
    unsupported["mediaType"] = json!("invalid");
    let mut missing_version = attachment("unversioned.txt", 1);
    missing_version["id"] = json!("att82");
    missing_version["version"] = Value::Null;
    s.children("pages", "51", vec![unsupported, missing_version]);
    s.restriction("pages", "52", "OPEN");
    s.children("pages", "52", vec![]);
    s.blogs();
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let result = source
        .list_sync_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    result.validate(None, LIMITS.max_items).unwrap();
    let pass = result.listing.listing.enumeration.as_ref().unwrap();
    assert!(!pass.complete && !result.listing.listing.page.more);
    let skips = &result.listing.listing.page.skipped;
    assert_eq!(
        skips
            .iter()
            .map(|skip| skip.id.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("pages:50"),
            Some("attachments:81"),
            Some("attachments:82"),
            Some("pages:52")
        ]
    );
    assert_eq!(
        result.skip_retirements(),
        &BTreeMap::from([(1, pass.scope.clone()), (3, pass.scope.clone())])
    );
    site.verify();
}

#[tokio::test]
async fn markdown_provenance_follows_upserts_moves_and_acl_changes() {
    use munarium_matrix_docsource::principal_digest;

    let mut s = Script::default();
    s.begin(vec![grant("user", "reader")]);
    s.parents(
        "pages",
        None,
        vec![content("51", "Page", 1), content("52", "New", 3)],
        None,
    );
    s.restriction("pages", "51", "OPEN");
    s.children("pages", "51", vec![attachment("report.txt", 1)]);
    s.restriction("pages", "52", "OPEN");
    s.children("pages", "52", vec![]);
    s.parents("blogposts", None, vec![content("61", "Blog", 2)], None);
    s.restriction("blogposts", "61", "OPEN");
    s.children("blogposts", "61", vec![]);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let mut known = KnownFixture(BTreeMap::from([
        (
            "pages:51".into(),
            KnownDocument {
                path: LogicalPath::new("pages/51/Old.md").unwrap(),
                version: "1".into(),
                principal_digest: None,
            },
        ),
        (
            "blogposts:61".into(),
            KnownDocument {
                path: LogicalPath::new("blogposts/61/Blog.md").unwrap(),
                version: "2".into(),
                principal_digest: Some(principal_digest(&[])),
            },
        ),
    ]));
    let listed = source
        .list_page_with_provenance(None, LIMITS, &mut known)
        .await
        .unwrap();
    listed.validate(None, LIMITS.max_items).unwrap();
    assert!(matches!(
        &listed.listing.page.changes[..],
        [
            DocChange::Upsert { .. },
            DocChange::Moved { .. },
            DocChange::Upsert { .. },
            DocChange::AccessChanged { .. }
        ]
    ));
    assert_eq!(
        listed.provenance.keys().copied().collect::<Vec<_>>(),
        [1, 2, 3]
    );
    for (index, id, version) in [
        (1, "pages:51", "1"),
        (2, "pages:52", "3"),
        (3, "blogposts:61", "2"),
    ] {
        let provenance = &listed.provenance[&index];
        assert_eq!(provenance.source_item_id, id);
        assert_eq!(provenance.source_version, version);
        assert_eq!(provenance.source_media_type, "application/json");
        assert_eq!(provenance.export_media_type, "text/markdown");
        assert_eq!(provenance.exporter_version, "confluence-adf-markdown@1");
    }
    site.verify();
}

#[tokio::test]
async fn bad_acl_request_is_not_a_masked_permission_denial() {
    let mut s = Script::default();
    s.begin(vec![grant("user", "reader")]);
    s.parents("pages", None, vec![content("51", "Page", 1)], None);
    s.call(
        "/wiki/api/v2/pages/51/restriction-state",
        &[],
        problem(StatusCode::BAD_REQUEST),
    );
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    assert_eq!(
        source.list_changes(None, LIMITS).await,
        Err(DocError::Invalid)
    );
    site.verify();
}

#[tokio::test]
async fn malformed_items_are_skipped_and_missing_ancestry_never_widens_access() {
    let mut s = Script::default();
    s.begin(vec![
        json!({"id":"unresolved","principal":null}),
        grant("user", "reader"),
    ]);
    let mut malformed = content("50", "Invalid", 1);
    malformed["version"]["createdAt"] = json!("invalid-timestamp");
    let mut historical = content("53", "Old", 1);
    historical["status"] = json!("historical");
    let mut unknown_parent = content("51", "First", 1);
    unknown_parent.as_object_mut().unwrap().remove("parentId");
    s.parents(
        "pages",
        None,
        vec![
            malformed,
            historical,
            unknown_parent,
            content("52", "Second", 1),
        ],
        None,
    );
    for id in ["51", "52"] {
        s.restriction("pages", id, "OPEN");
        s.children("pages", id, vec![]);
    }
    s.blogs();
    let site = s.start().await;
    let page = site
        .open(None, true, Duration::ZERO)
        .unwrap()
        .list_changes(None, LIMITS)
        .await
        .unwrap();
    assert_eq!(
        page.skipped,
        ["pages:50", "pages:53"].map(|id| munarium_matrix_docsource::DocSkip {
            id: Some(id.into()),
            reason: DocError::Invalid
        })
    );
    assert!(upsert(&page).read_principals.is_empty());
    assert!(
        matches!(&page.changes[1], DocChange::Upsert { item } if item.read_principals.len() == 1)
    );
    site.verify();
}

#[tokio::test]
async fn unversioned_parent_still_exposes_children_and_unknown_status_never_deletes() {
    let mut s = Script::default();
    s.begin(vec![]);
    let mut no_version = content("51", "First", 1);
    no_version["version"]["number"] = Value::Null;
    let mut rows = vec![no_version];
    for (id, status) in [("52", "draft"), ("53", "any"), ("54", "unknown")] {
        let mut item = content(id, "Other", 1);
        item["status"] = json!(status);
        rows.push(item);
    }
    s.parents("pages", None, rows, None);
    s.restriction("pages", "51", "OPEN");
    s.children("pages", "51", vec![attachment("report.txt", 1)]);
    s.blogs();
    let site = s.start().await;
    let listing = site
        .open(None, true, Duration::ZERO)
        .unwrap()
        .list_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert!(!listing.enumeration.unwrap().complete);
    assert_eq!(listing.page.changes.len(), 1);
    assert_eq!(upsert(&listing.page).id, "attachments:81");
    assert_eq!(
        listing.page.skipped,
        ["pages:51", "pages:52", "pages:53", "pages:54"].map(|id| {
            munarium_matrix_docsource::DocSkip {
                id: Some(id.into()),
                reason: DocError::Invalid,
            }
        })
    );
    site.verify();
}

#[tokio::test]
async fn skipped_parent_with_live_attachments_cannot_authorize_deletions() {
    for (field, invalid) in [
        ("title", json!({"unexpected":"object"})),
        ("status", json!("unknown")),
        ("parentId", json!("invalid")),
    ] {
        let mut s = Script::default();
        s.begin(vec![]);
        s.parent("51", "Parent", vec![attachment("live.txt", 1)], None, None);
        s.begin(vec![]);
        let mut parent = content("51", "Parent", 1);
        parent[field] = invalid;
        s.parents("pages", None, vec![parent], Some("later"));
        s.begin(vec![]);
        s.parent("52", "Readable", vec![], Some("later"), None);
        let site = s.start().await;
        let mut known = NoKnownDocuments;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let initial = source.list_page(None, LIMITS, &mut known).await.unwrap();
        assert!(initial.enumeration.unwrap().complete);
        assert_eq!(upsert(&initial.page).id, "attachments:81");
        let skipped = source
            .list_page(initial.page.next_cursor.as_ref(), LIMITS, &mut known)
            .await
            .unwrap();
        let skipped_pass = skipped.enumeration.unwrap();
        assert!(skipped_pass.first && !skipped_pass.complete && skipped.page.more);
        assert_eq!(skipped.page.skipped[0].id.as_deref(), Some("pages:51"));
        assert!(skipped.page.changes.is_empty());
        let reopened = site.open(None, true, Duration::ZERO).unwrap();
        let tail = reopened
            .list_page(skipped.page.next_cursor.as_ref(), LIMITS, &mut known)
            .await
            .unwrap();
        let tail_pass = tail.enumeration.unwrap();
        assert_eq!(tail_pass.id, skipped_pass.id);
        assert!(
            !tail_pass.complete && !tail.page.more,
            "{field} skip must withhold deletion comparison"
        );
        assert_eq!(tail.page.changes.len(), 1);
        assert_eq!(upsert(&tail.page).id, "pages:52");
        site.verify();
    }
}

#[tokio::test]
async fn zero_interval_scans_fully_even_if_checkpoint_is_in_the_future() {
    let mut s = Script::default();
    for _ in 0..2 {
        s.begin(vec![]);
        s.parent("51", "Parent", vec![], None, None);
    }
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let mut state: Value = serde_json::from_str(first.next_cursor.unwrap().as_str()).unwrap();
    state["full_at"] = json!(Utc::now() + chrono::TimeDelta::hours(1));
    let cursor = Cursor::try_new(state.to_string()).unwrap();
    let next = source
        .list_page(Some(&cursor), LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert!(next.enumeration.unwrap().complete);
    site.verify();
}

#[tokio::test]
async fn v2_parent_and_child_page_limits_are_clamped_to_the_worker_budget() {
    for (max_items, limit) in [(2, "2"), (200, "100")] {
        let mut s = Script::default();
        s.begin(vec![]);
        s.parent("51", "Parent", vec![], None, None);
        s.expect_v2_page_limit_from(0, limit);
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let result = source
            .list_page(
                None,
                DocLimits {
                    max_items,
                    ..LIMITS
                },
                &mut NoKnownDocuments,
            )
            .await
            .unwrap();
        assert!(result.enumeration.unwrap().complete);
        assert_eq!(upsert(&result.page).id, "pages:51");
        site.verify();
    }
}

#[tokio::test]
async fn retries_429_and_503_and_preserves_retry_after_when_out_of_time() {
    let mut s = Script::default();
    for (status, delay) in [
        (StatusCode::SERVICE_UNAVAILABLE, "0"),
        (StatusCode::TOO_MANY_REQUESTS, "0"),
    ] {
        let mut response = problem(status);
        response
            .headers
            .insert(header::RETRY_AFTER, delay.parse().unwrap());
        s.call("/wiki/api/v2/spaces/42", &[], response);
    }
    s.scope();
    let mut response = problem(StatusCode::TOO_MANY_REQUESTS);
    response
        .headers
        .insert(header::RETRY_AFTER, "3".parse().unwrap());
    s.call("/wiki/api/v2/spaces/42", &[], response);
    let site = s.start().await;
    let mut source = site.open(None, true, Duration::ZERO).unwrap();
    source.http = HttpClient::new(
        EgressPolicy::new(vec!["127.0.0.1".into()]),
        RetryPolicy::default(),
    )
    .unwrap();
    assert!(!source.probe().await.unwrap().read_only_proven);
    assert_eq!(
        source
            .list_changes(
                None,
                DocLimits {
                    timeout: Duration::from_secs(1),
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(3)
        })
    );
    site.verify();
}

#[tokio::test]
async fn refuses_an_oversized_or_malformed_checkpoint_without_network() {
    let site = Script::default().start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new("x".repeat(64 * 1024 + 1))), LIMITS)
            .await,
        Err(DocError::TooLarge)
    );
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new("not-a-valid-cursor")), LIMITS)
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
    site.verify();
}

#[test]
fn invalid_configuration_is_refused_before_network_requests() {
    let config = |site, space, allow: &str, auth| Config {
        site,
        space,
        auth,
        credential_identity: "fictional-identity".into(),
        allow_hosts: vec![allow.into()],
        full_scan_interval: Duration::ZERO,
        retry: RetryPolicy::default(),
    };
    let basic = || Authentication::ApiToken {
        email: SecretRef::Env("EMAIL_REF".into()),
        token: SecretRef::Env("TOKEN_REF".into()),
    };
    let cloud = || Site::Cloud(uuid::Uuid::from_u128(1));
    let valid_space = || SpaceSelector::Id(42);
    for (config, error) in [
        (
            config(
                cloud(),
                SpaceSelector::Key("invalid key".into()),
                "api.atlassian.com",
                basic(),
            ),
            DocError::Invalid,
        ),
        (
            config(
                Site::Cloud(uuid::Uuid::nil()),
                valid_space(),
                "api.atlassian.com",
                basic(),
            ),
            DocError::Invalid,
        ),
        (
            config(
                Site::Classic("tenant.atlassian.net".into()),
                valid_space(),
                "tenant.atlassian.net",
                Authentication::OAuth {
                    client_id: "client".into(),
                    client_secret: SecretRef::Env("SECRET_REF".into()),
                    refresh_tokens: Arc::new(TokenStore::new("")),
                },
            ),
            DocError::Invalid,
        ),
        (
            config(cloud(), valid_space(), "example.com", basic()),
            DocError::OutOfScope,
        ),
    ] {
        assert_eq!(Confluence::new(config).unwrap_err(), error);
    }
    assert_eq!(
        Confluence::open(
            config(cloud(), valid_space(), "example.com", basic()),
            "http://example.com/wiki/".parse().unwrap(),
            "https://auth.atlassian.com/oauth/token".parse().unwrap()
        )
        .unwrap_err(),
        DocError::OutOfScope
    );
}

#[tokio::test]
async fn fetch_refuses_current_replacement_and_a_trashed_page() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![], None, None);
    s.scope();
    s.json("/wiki/api/v2/pages/51", &[], content("51", "Edited", 2));
    s.json(
        "/wiki/api/v2/pages/51",
        &[("body-format", "atlas_doc_format"), ("version", "1")],
        content("51", "Edited", 2),
    );
    s.scope();
    let mut trashed = content("51", "First", 1);
    trashed["status"] = json!("trashed");
    s.json("/wiki/api/v2/pages/51", &[], trashed);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            source.fetch(upsert(&page), LIMITS).await,
            Err(DocError::VersionChanged)
        );
    }
    site.verify();
}

#[tokio::test]
async fn attachment_download_preserves_typed_throttling_and_outages_on_each_hop() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![attachment("report.txt", 1)], None, None);
    for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY] {
        for first_hop in [true, false] {
            s.fetch_attachment("1", "old", "/binary");
            if first_hop {
                s.calls.pop();
                s.replies.pop();
            }
            let mut response = problem(status);
            if status == StatusCode::TOO_MANY_REQUESTS {
                response
                    .headers
                    .insert(header::RETRY_AFTER, "3600".parse().unwrap());
            }
            *s.replies.last_mut().unwrap() = response;
        }
    }
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            source.fetch(upsert(&page), LIMITS).await,
            Err(DocError::Throttled {
                retry_after: Duration::from_secs(900)
            })
        );
    }
    for _ in 0..2 {
        assert_eq!(
            source.fetch(upsert(&page), LIMITS).await,
            Err(DocError::Unavailable)
        );
    }
    site.verify();
}

#[tokio::test]
async fn first_download_hop_accepts_redirects_and_checks_the_destination() {
    for status in [
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::FOUND,
        StatusCode::SEE_OTHER,
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::PERMANENT_REDIRECT,
    ] {
        let mut s = Script::default();
        s.begin(vec![]);
        s.parent(
            "51",
            "Parent",
            vec![attachment("report.txt", 1)],
            None,
            None,
        );
        s.fetch_attachment("1", "abc", "/binary");
        let redirect = s.replies.len() - 2;
        s.replies[redirect].status = status;
        s.fetch_attachment("1", "abc", "https://example.com/blocked");
        s.replies.last_mut().unwrap().status = status;
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let page = source.list_changes(None, LIMITS).await.unwrap();
        let item = upsert(&page);
        assert_eq!(source.fetch(item, LIMITS).await.unwrap().bytes, b"abc");
        assert_eq!(source.fetch(item, LIMITS).await, Err(DocError::OutOfScope));
        site.verify();
    }
}

#[tokio::test]
async fn download_ignores_location_on_304_at_either_hop() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent(
        "51",
        "Parent",
        vec![attachment("report.txt", 1)],
        None,
        None,
    );
    s.fetch_attachment("1", "", "/ignored");
    s.replies.last_mut().unwrap().status = StatusCode::NOT_MODIFIED;
    s.fetch_attachment("1", "", "/chain");
    let mut response = ScriptedResponse::new(StatusCode::NOT_MODIFIED, "");
    response
        .headers
        .insert(header::LOCATION, "/ignored".parse().unwrap());
    s.call("/chain", &[], response);
    s.calls.last_mut().unwrap().auth = ExpectedAuth::None;
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            source.fetch(upsert(&page), LIMITS).await,
            Err(DocError::VersionChanged)
        );
    }
    site.verify();
}

#[tokio::test]
async fn shared_client_honors_quota_hints_and_retry_after_precedence_on_429() {
    let reset = (Utc::now() + chrono::TimeDelta::minutes(5))
        .timestamp()
        .to_string();
    for (retry_after, rate, legacy, expected) in [
        (None, Some(r#""tenant";r=0;t=19"#), None, 19..=19),
        (None, None, Some(reset.as_str()), 290..=300),
        (
            Some("3"),
            Some(r#""tenant";r=0;t=999999"#),
            Some(reset.as_str()),
            3..=3,
        ),
        (None, Some(r#""tenant";r=0;t=999999"#), None, 900..=900),
    ] {
        let mut s = Script::default();
        let mut response = problem(StatusCode::TOO_MANY_REQUESTS);
        for (name, value) in [
            ("retry-after", retry_after),
            ("ratelimit", rate),
            ("x-ratelimit-reset", legacy),
        ] {
            if let Some(value) = value {
                response.headers.insert(name, value.parse().unwrap());
            }
        }
        s.call("/wiki/api/v2/spaces/42", &[], response);
        let site = s.start().await;
        let source = site.open(None, true, Duration::ZERO).unwrap();
        let result = source.probe().await;
        assert!(
            matches!(result, Err(DocError::Throttled { retry_after }) if expected.contains(&retry_after.as_secs())),
            "{result:?}"
        );
        site.verify();
    }
}

#[tokio::test]
async fn rejects_a_truncated_attachment_and_an_unexpected_response_media_type() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "old", vec![attachment("report.txt", 1)], None, None);
    s.fetch_attachment("1", "no", "/binary");
    s.fetch_attachment("1", "old", "/binary");
    s.replies
        .last_mut()
        .unwrap()
        .headers
        .insert(header::CONTENT_TYPE, "text/html".parse().unwrap());
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(upsert(&page), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_eq!(
        source.fetch(upsert(&page), LIMITS).await,
        Err(DocError::UnsupportedMedia)
    );
    site.verify();
}

#[tokio::test]
async fn untyped_binary_requires_and_matches_versioned_metadata() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "old", vec![attachment("report.txt", 1)], None, None);
    s.fetch_attachment("1", "old", "/binary");
    s.replies
        .last_mut()
        .unwrap()
        .headers
        .remove(header::CONTENT_TYPE);
    s.fetch_attachment("1", "old", "/binary");
    s.replies
        .last_mut()
        .unwrap()
        .headers
        .remove(header::CONTENT_TYPE);
    let versioned_metadata = s.replies.len() - 3;
    let mut no_size = attachment("report.txt", 1);
    no_size["fileSize"] = Value::Null;
    s.replies[versioned_metadata] = ScriptedResponse::json(no_size);
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let item = upsert(&page);
    let fetched = source.fetch(item, LIMITS).await.unwrap();
    assert_eq!(&fetched.bytes, b"old");
    assert_eq!(fetched.media_type, "text/plain");
    assert_eq!(
        source.fetch(item, LIMITS).await,
        Err(DocError::UnsupportedMedia)
    );
    site.verify();
}

#[test]
fn adf_tolerates_nulls_and_opaque_attributes_and_preserves_code_and_emoji() {
    let document = json!({"type":"doc","attrs":null,"content":[
        {"type":"extension","attrs":{"level":"macro","rowspan":{"irrelevant":true}},"content":null},
        {"type":"paragraph","attrs":null,"content":[
            {"type":"text","attrs":null,"content":null,"text":null},
            {"type":"emoji","attrs":{"shortName":":wave:"}}
        ]},
        {"type":"codeBlock","content":[
            {"type":"text","text":"first\n```\nfoo(a * b)"}
        ]}
    ]});
    let rendered = markdown::render(&document.to_string(), 1024).unwrap();
    assert_eq!(rendered, b":wave:\n\n````\nfirst\n```\nfoo(a * b)\n````\n");
}

#[tokio::test]
async fn storage_only_pages_and_unverifiable_versions_refuse_fetch() {
    let mut s = Script::default();
    s.begin(vec![]);
    s.parent("51", "First", vec![], None, None);
    for missing_version in [false, true] {
        s.scope();
        s.json("/wiki/api/v2/pages/51", &[], content("51", "First", 1));
        let mut pinned = content("51", "First", 1);
        pinned["body"] = json!({"atlas_doc_format":{},"storage":{"value":"<p>Legacy</p>","representation":"storage"}});
        if missing_version {
            pinned["version"]["number"] = Value::Null;
        }
        s.json(
            "/wiki/api/v2/pages/51",
            &[("body-format", "atlas_doc_format"), ("version", "1")],
            pinned,
        );
    }
    let site = s.start().await;
    let source = site.open(None, true, Duration::ZERO).unwrap();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let item = upsert(&page);
    assert_eq!(
        source.fetch(item, LIMITS).await,
        Err(DocError::UnsupportedMedia)
    );
    assert_eq!(
        source.fetch(item, LIMITS).await,
        Err(DocError::VersionChanged)
    );
    site.verify();
}

#[tokio::test]
async fn revoking_refresh_grant_is_denied_without_replaying_the_token_request() {
    for status in [StatusCode::BAD_REQUEST, StatusCode::FORBIDDEN] {
        let mut s = Script::default();
        let mut response = ScriptedResponse::new(
            status,
            json!({"error":"invalid_grant","error_description":MARKER}).to_string(),
        );
        response
            .headers
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        s.call("/oauth/token", &[], response);
        s.calls.last_mut().unwrap().auth = ExpectedAuth::Token("refresh-a");
        let site = s.start().await;
        let tokens = Arc::new(TokenStore::new("refresh-a"));
        let source = site
            .open(Some(tokens.clone()), true, Duration::ZERO)
            .unwrap();
        let error = source.probe().await.unwrap_err();
        assert_eq!(error, DocError::Denied);
        assert!(!format!("{source:?} {error:?} {error}").contains(MARKER));
        assert!(tokens.0.lock().await.0.as_str() == "refresh-a");
        site.verify();
    }
}
