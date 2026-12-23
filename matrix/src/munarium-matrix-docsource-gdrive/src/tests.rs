// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::Engine;
use munarium_matrix_docsource::testkit::{
    assert_conformance, ConnectorFixture, FakeHttp, RecordedRequest, Scenario, ScriptedResponse,
};
use munarium_matrix_docsource::{principal_digest, DocChange, KnownDocument, MAX_CURSOR_BYTES};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER},
    Method, StatusCode, Url,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tracing::instrument::WithSubscriber;

use super::*;
use crate::http::TOKEN_PATH;

const MARKER: &str = "fictional-drive-redaction-marker";
const IDENTITY: &str = "fictional-reader";
const ROOT: &str = "folder-root";
const SHARED: &str = "drive-fictional";
const DOC: &str = "file-report";
const TEXT: &str = "text/plain";
const FIRST: &str = "first report";
const SECOND: &str = "revised report";
const FILE_NEXT: &str = "https://example.com/opaque?Continue=A%2FB+C%25";
const FILE_LAST: &str = "/vendor/path?PAGE_token=Ab/=+%25";
const ACL_NEXT: &str = "acl%2F+=&mixedCase=1";
const FEED_NEXT: &str = "https://example.com/another/path?PaGeToKeN=a%20b+";
const READER_ACCOUNT: &str = "reader@example.iam.gserviceaccount.com";
const FEDERATED_AUDIENCE: &str =
    "//iam.googleapis.com/projects/1234567890123/locations/global/workloadIdentityPools/example-pool/providers/example-provider";
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 1024 * 1024,
    timeout: Duration::from_secs(10),
};

impl GoogleDrive {
    async fn advance(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        deadline: Instant,
        now: chrono::DateTime<Utc>,
        known: Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<DocumentListing> {
        let (listing, _) = self
            .advance_with_pass(cursor, max_items, deadline, now, known)
            .await?;
        Ok(listing)
    }
}

#[derive(Default)]
struct Script {
    responses: Vec<ScriptedResponse>,
    requests: Vec<Expected>,
    shared: bool,
    bearer: Option<&'static str>,
}

struct Expected {
    method: Method,
    path: String,
    query: Vec<(&'static str, String)>,
    bearer: Option<&'static str>,
}

impl Script {
    fn push(&mut self, path: &str, query: &[(&'static str, &str)], response: ScriptedResponse) {
        self.requests.push(Expected {
            method: Method::GET,
            path: path.into(),
            query: query
                .iter()
                .map(|(key, value)| (*key, (*value).to_owned()))
                .collect(),
            bearer: self.bearer,
        });
        self.responses.push(response);
    }

    fn root_id(&self) -> &'static str {
        if self.shared {
            SHARED
        } else {
            ROOT
        }
    }

    fn token(&mut self, token: &'static str) {
        self.token_with_identity(token, IDENTITY);
    }

    fn token_with_identity(&mut self, token: &'static str, identity: &'static str) {
        self.bearer = None;
        self.push(
            TOKEN_PATH,
            &[
                ("enforce_scopes", "true"),
                ("scopes", DriveAccess::Content.scope()),
            ],
            metadata_token(token),
        );
        self.about(token, identity);
    }

    fn about(&mut self, token: &'static str, identity: &'static str) {
        self.bearer = Some(token);
        self.push(
            "/drive/v3/about",
            &[("fields", "user(permissionId)")],
            ScriptedResponse::json(json!({"user":{"permissionId":identity}})),
        );
    }

    fn iam_token(&mut self, from: &'static str, to: &'static str) {
        self.bearer = Some(from);
        self.post(
            &format!("/v1/projects/-/serviceAccounts/{READER_ACCOUNT}:generateAccessToken"),
            ScriptedResponse::json(json!({"accessToken":to,"expireTime":"2099-01-01T00:00:00Z"})),
        );
    }

    fn post(&mut self, path: &str, response: ScriptedResponse) {
        self.push(path, &[], response);
        self.requests.last_mut().unwrap().method = Method::POST;
    }

    fn start_token(&mut self, response: ScriptedResponse) {
        let mut query = vec![("supportsAllDrives", "true")];
        if self.shared {
            query.push(("driveId", SHARED));
        }
        self.push("/drive/v3/changes/startPageToken", &query, response);
    }

    fn start_position(&mut self) {
        self.start_token(ScriptedResponse::json(json!({"startPageToken":"change-1"})));
    }

    fn root(&mut self) {
        let mut root = folder(self.root_id(), "Root", &[]);
        if self.shared {
            root["driveId"] = json!(SHARED);
        }
        self.metadata(self.root_id(), root);
    }

    fn metadata(&mut self, id: &str, file: Value) {
        self.push(
            &format!("/drive/v3/files/{id}"),
            &[("supportsAllDrives", "true"), ("fields", FILE_FIELDS)],
            ScriptedResponse::json(file),
        );
    }

    fn snapshot(
        &mut self,
        parent: &str,
        incoming: Option<&str>,
        outgoing: Option<&str>,
        files: Vec<Value>,
    ) {
        let filter = format!("'{parent}' in parents and trashed = false");
        let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
        let mut query = vec![
            ("supportsAllDrives", "true"),
            (
                "includeItemsFromAllDrives",
                if self.shared { "true" } else { "false" },
            ),
            ("corpora", if self.shared { "drive" } else { "user" }),
            ("spaces", "drive"),
            ("pageSize", "32"),
            ("orderBy", "name"),
            ("q", &filter),
            ("fields", &fields),
        ];
        if self.shared {
            query.push(("driveId", SHARED));
        }
        if let Some(token) = incoming {
            query.push(("pageToken", token));
        }
        let mut response =
            json!({"kind":"drive#fileList", "incompleteSearch":false, "files":files});
        if let Some(token) = outgoing {
            response["nextPageToken"] = json!(token);
        }
        self.push("/drive/v3/files", &query, ScriptedResponse::json(response));
    }

    fn change(&mut self, from: &str, to: &str, more: bool, changes: Vec<Value>) {
        let mut body = json!({"kind":"drive#changeList", "changes":changes});
        body[if more {
            "nextPageToken"
        } else {
            "newStartPageToken"
        }] = json!(to);
        self.feed_response(from, ScriptedResponse::json(body));
    }

    fn feed_response(&mut self, token: &str, response: ScriptedResponse) {
        let fields = format!("nextPageToken,newStartPageToken,changes(changeType,fileId,driveId,removed,file({FILE_FIELDS}))");
        let mut query = vec![
            ("pageToken", token),
            ("pageSize", "32"),
            ("fields", &fields),
            ("supportsAllDrives", "true"),
            (
                "includeItemsFromAllDrives",
                if self.shared { "true" } else { "false" },
            ),
            ("includeRemoved", "true"),
            ("includeCorpusRemovals", "true"),
            ("spaces", "drive"),
        ];
        if self.shared {
            query.push(("driveId", SHARED));
        }
        self.push("/drive/v3/changes", &query, response);
    }

    fn permissions(&mut self, id: &str, grants: Vec<Value>) {
        self.permission_page(id, None, None, grants);
    }

    fn permission_page(
        &mut self,
        id: &str,
        incoming: Option<&str>,
        outgoing: Option<&str>,
        permissions: Vec<Value>,
    ) {
        let mut body = json!({"kind":"drive#permissionList","permissions":permissions});
        if let Some(token) = outgoing {
            body["nextPageToken"] = json!(token);
        }
        let mut query = vec![
            ("fields", PERMISSION_FIELDS),
            ("supportsAllDrives", "true"),
            ("pageSize", "100"),
        ];
        if let Some(token) = incoming {
            query.push(("pageToken", token));
        }
        self.push(
            &format!("/drive/v3/files/{id}/permissions"),
            &query,
            ScriptedResponse::json(body),
        );
    }

    fn direct_document(&mut self, file: Value, grants: Vec<Value>) {
        let id = file["id"].as_str().unwrap().to_owned();
        self.root();
        self.snapshot(self.root_id(), None, None, vec![file]);
        self.root();
        self.permissions(&id, grants);
    }

    fn media(&mut self, body: &'static str) {
        self.push(
            &format!("/drive/v3/files/{DOC}"),
            &[("alt", "media"), ("supportsAllDrives", "true")],
            content(TEXT, body),
        );
    }

    fn export(&mut self, media: &str, response: ScriptedResponse) {
        self.push(
            &format!("/drive/v3/files/{DOC}/export"),
            &[("mimeType", media)],
            response,
        );
    }

    fn fetch(&mut self, file: Value, body: &'static str) {
        self.metadata(DOC, file.clone());
        self.root();
        self.media(body);
        self.metadata(DOC, file);
        self.root();
    }
}

fn endpoints(fake: &FakeHttp) -> Endpoints {
    Endpoints {
        drive: fake.base_url.join("drive/v3/").unwrap(),
        metadata: fake.base_url.join(TOKEN_PATH).unwrap(),
        metadata_fallback: fake.base_url.join(TOKEN_PATH).unwrap(),
        cloud_run_metadata: fake.base_url.join(TOKEN_PATH).unwrap(),
        oauth: fake.base_url.join("token").unwrap(),
        iam: fake.base_url.join("v1/").unwrap(),
        sts: fake.base_url.join("v1/token").unwrap(),
    }
}

fn source(fake: &FakeHttp, shared: bool, allow: bool) -> GoogleDrive {
    let root = if shared {
        DriveRoot::SharedDrive {
            drive_id: SHARED.into(),
        }
    } else {
        DriveRoot::MyDriveFolder {
            folder_id: ROOT.into(),
        }
    };
    GoogleDrive::with_endpoints(
        DriveConfig {
            root,
            expected_permission_id: IDENTITY.into(),
            access: DriveAccess::Content,
            auth: DriveAuth::ComputeMetadata,
            allow_hosts: if allow {
                vec!["127.0.0.1".into()]
            } else {
                vec!["example.com".into()]
            },
        },
        endpoints(fake),
    )
    .unwrap()
}

fn metadata_token(token: &str) -> ScriptedResponse {
    ScriptedResponse::json(json!({"access_token":token,"expires_in":3600,"token_type":"Bearer"}))
}

fn content(media: &str, bytes: &'static str) -> ScriptedResponse {
    let mut reply = ScriptedResponse::new(StatusCode::OK, bytes);
    reply.headers.insert(CONTENT_TYPE, media.parse().unwrap());
    reply
}

fn error(status: StatusCode, reason: &str) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(
        status,
        json!({
            "error":{"code":status.as_u16(), "message":MARKER,
                "errors":[{"domain":"usageLimits","reason":reason,"message":MARKER}]}
        })
        .to_string(),
    );
    response
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn folder(id: &str, name: &str, parents: &[&str]) -> Value {
    json!({"id":id, "name":name, "mimeType":FOLDER, "parents":parents, "trashed":false})
}

fn file(id: &str, name: &str, parent: &str, version: &str, contents: &str) -> Value {
    json!({"id":id,"name":name,"parents":[parent],"mimeType":TEXT,"trashed":false,
        "version":version,"headRevisionId":format!("revision-{version}"),
        "size": contents.len().to_string(), "modifiedTime":"2026-12-01T10:00:00Z",
        "md5Checksum":hex::encode(md5::Md5::digest(contents)),
        "capabilities":{"canDownload":true}})
}

fn report(parent: &str, version: &str, body: &str) -> Value {
    file(DOC, "report.txt", parent, version, body)
}

fn native_file(kind: &str, version: &str) -> Value {
    let mut file = report(ROOT, version, FIRST);
    file["mimeType"] = json!(format!("application/vnd.google-apps.{kind}"));
    let fields = file.as_object_mut().unwrap();
    fields.remove("headRevisionId");
    fields.remove("md5Checksum");
    file
}

fn grant(id: &str, kind: &str) -> Value {
    json!({"id":id,"type":kind,"role":"reader"})
}

fn entry(file: Value) -> Value {
    json!({"kind":"drive#change", "changeType":"file","fileId":file["id"],"removed":false, "file":file})
}

fn assert_requests(fake: &FakeHttp, expected: &[Expected]) -> Vec<RecordedRequest> {
    let records = fake.requests();
    assert_eq!(records.len(), expected.len());
    assert_eq!(fake.remaining(), 0);
    for (record, expected) in records.iter().zip(expected) {
        let url = fake.base_url.join(&record.path_and_query).unwrap();
        assert_eq!(record.method, expected.method);
        assert_eq!(url.path(), expected.path);
        let query: BTreeMap<_, _> = url
            .query_pairs()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.into_owned()))
            .collect();
        for (key, value) in &expected.query {
            assert_eq!(
                query.get(&key.to_ascii_lowercase()),
                Some(value),
                "{key} in {}",
                url.path()
            );
        }
        assert_eq!(url.query_pairs().count(), query.len());
        assert_eq!(query.len(), expected.query.len());
        if let Some(token) = expected.bearer {
            assert!(record
                .headers
                .get(AUTHORIZATION)
                .is_some_and(|header| header == &format!("Bearer {token}")));
        } else {
            assert!(!record.headers.contains_key(AUTHORIZATION));
        }
        if url.path() == TOKEN_PATH {
            assert_eq!(record.headers["Metadata-Flavor"], "Google");
        }
        if expected.method == Method::GET {
            assert!(record.body.is_empty());
        }
    }
    records
}

#[derive(Default)]
struct Fixture {
    http: Option<FakeHttp>,
    expected: Vec<Expected>,
    during: Option<Scenario>,
}

#[derive(Default)]
struct AppliedItems(BTreeMap<String, KnownDocument>);

impl AppliedItems {
    fn apply(&mut self, page: &ChangePage) {
        for change in &page.changes {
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
    }
}

#[async_trait]
impl KnownDocumentLookup for AppliedItems {
    async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.0.get(id).cloned())
    }
}

impl Fixture {
    fn script(scenario: Scenario) -> Script {
        let mut s = Script::default();
        if scenario == Scenario::WrongHost {
            return s;
        }
        s.token(MARKER);
        match scenario {
            Scenario::Throttled => {
                for _ in 0..3 {
                    let mut reply = error(StatusCode::TOO_MANY_REQUESTS, "rateLimitExceeded");
                    reply
                        .headers
                        .insert(RETRY_AFTER, HeaderValue::from_static("3"));
                    s.start_token(reply);
                }
                return s;
            }
            Scenario::TokenRefresh => {
                s.start_token(error(StatusCode::UNAUTHORIZED, "authError"));
                s.token("fictional-replacement-token");
            }
            Scenario::Redaction => {
                s.start_token(error(StatusCode::FORBIDDEN, "insufficientFilePermissions"));
                return s;
            }
            _ => {}
        }
        s.start_position();
        let initial = report(ROOT, "1", FIRST);
        let reader = grant("reader-one", "user");
        let group = grant("group-one", "group");
        match scenario {
            Scenario::Pagination => {
                // All pages share the connector and its cached token.
                for (i, (incoming, outgoing)) in [
                    (None, Some(FILE_NEXT)),
                    (Some(FILE_NEXT), Some(FILE_LAST)),
                    (Some(FILE_LAST), None),
                ]
                .into_iter()
                .enumerate()
                {
                    let id = format!("item-{i}");
                    s.root();
                    s.snapshot(
                        ROOT,
                        incoming,
                        outgoing,
                        vec![file(&id, "report.txt", ROOT, "1", FIRST)],
                    );
                    s.root();
                    s.permissions(&id, vec![reader.clone()]);
                }
            }
            Scenario::MidPageFailure => {
                s.direct_document(initial, vec![reader.clone()]);
                let entries = vec![
                    entry(report(ROOT, "2", SECOND)),
                    entry(file("file-next", "next.txt", ROOT, "1", FIRST)),
                ];
                for replay in [false, true] {
                    if replay {
                        s.token(MARKER);
                    }
                    s.change("change-1", "change-2", false, entries.clone());
                    s.root();
                    s.permissions(DOC, vec![reader.clone()]);
                    s.root();
                    if replay {
                        s.permissions("file-next", vec![reader.clone()]);
                    } else {
                        let mut response = error(StatusCode::SERVICE_UNAVAILABLE, "backendError");
                        response
                            .headers
                            .insert(RETRY_AFTER, HeaderValue::from_static("11"));
                        s.push(
                            "/drive/v3/files/file-next/permissions",
                            &[
                                ("fields", PERMISSION_FIELDS),
                                ("supportsAllDrives", "true"),
                                ("pageSize", "100"),
                            ],
                            response,
                        );
                    }
                }
            }
            Scenario::TokenRefresh => {
                s.direct_document(initial, vec![reader]);
                s.feed_response("change-1", error(StatusCode::UNAUTHORIZED, "authError"));
                s.token("fictional-rejected-token");
                s.feed_response("change-1", error(StatusCode::UNAUTHORIZED, "authError"));
            }
            Scenario::Rename => {
                let old = folder("folder-old", "old", &[ROOT]);
                s.root();
                s.snapshot(ROOT, None, None, vec![old.clone()]);
                s.metadata("folder-old", old.clone());
                s.root();
                s.snapshot(
                    "folder-old",
                    None,
                    None,
                    vec![report("folder-old", "1", FIRST)],
                );
                s.metadata("folder-old", old);
                s.root();
                s.permissions(DOC, vec![reader.clone()]);
                let mut renamed = report("folder-new", "1", FIRST);
                renamed["version"] = json!("2");
                s.change("change-1", "change-2", false, vec![entry(renamed)]);
                s.metadata("folder-new", folder("folder-new", "new", &[ROOT]));
                s.root();
                s.permissions(DOC, vec![reader]);
            }
            Scenario::Replacement => {
                s.direct_document(initial.clone(), vec![reader.clone()]);
                s.fetch(initial, FIRST);
                let second = report(ROOT, "2", SECOND);
                s.change("change-1", "change-2", false, vec![entry(second.clone())]);
                s.root();
                s.permissions(DOC, vec![reader]);
                s.fetch(second, SECOND);
            }
            Scenario::VersionRace => {
                s.direct_document(initial, vec![reader]);
                s.metadata(DOC, report(ROOT, "2", SECOND));
            }
            Scenario::Deletion => {
                s.direct_document(initial, vec![reader]);
                s.change(
                    "change-1",
                    "change-2",
                    false,
                    vec![json!({
                        "kind":"drive#change","changeType":"file","fileId":DOC,"removed":true
                    })],
                );
            }
            Scenario::AclRemoval => {
                s.direct_document(initial.clone(), vec![reader.clone(), group]);
                s.change("change-1", "change-2", false, vec![entry(initial)]);
                s.root();
                s.permissions(DOC, vec![reader]);
            }
            Scenario::WrongScope | Scenario::Oversize => s.direct_document(initial, vec![reader]),
            Scenario::UnsupportedMedia | Scenario::InvalidPath => {
                let mut file = initial;
                if scenario == Scenario::InvalidPath {
                    file["name"] = json!("../report");
                } else {
                    file["mimeType"] = json!("application/vnd.google-apps.shortcut");
                }
                s.root();
                s.snapshot(ROOT, None, None, vec![file]);
                s.root();
            }
            Scenario::WrongHost | Scenario::Redaction | Scenario::Throttled => unreachable!(),
        }
        s
    }
}

#[async_trait]
impl ConnectorFixture for Fixture {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        let script = Self::script(scenario);
        self.http = Some(FakeHttp::start(script.responses).await);
        self.expected = script.requests;
        self.during = Some(scenario);
        self.reopen().await
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        Box::new(source(
            self.http.as_ref().unwrap(),
            false,
            self.during != Some(Scenario::WrongHost),
        ))
    }

    fn verify_requests(&self, scenario: Scenario) {
        let records = assert_requests(self.http.as_ref().unwrap(), &self.expected);
        assert!(records.iter().all(|record| record.method == Method::GET));
        if scenario == Scenario::Throttled {
            let lists = &records[2..];
            for window in lists.windows(2) {
                assert!(
                    window[1].received_at.duration_since(window[0].received_at)
                        >= Duration::from_secs(3)
                );
            }
        }
    }

    fn redaction_marker(&self) -> &str {
        MARKER
    }
}

#[tokio::test]
async fn runs_the_foundation_conformance_suite() {
    assert_conformance(&mut Fixture::default()).await;
}

fn first_item(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected upsert");
    };
    item
}

#[tokio::test]
async fn shared_drive_uses_drive_corpus_and_preserves_effective_permission_kinds() {
    let mut s = Script {
        shared: true,
        ..Script::default()
    };
    s.token(MARKER);
    s.start_position();
    let mut file = report(SHARED, "1", FIRST);
    file["driveId"] = json!(SHARED);
    file["sha256Checksum"] = json!(hex::encode(Sha256::digest(FIRST)));
    file["md5Checksum"] = json!("intentionally-unused");
    let mut inherited = grant("user-one", "user");
    inherited["permissionDetails"] = json!([
        {"inherited":true,"inheritedFrom":SHARED,"permissionType":"member","role":"reader"},
        {"inherited":false,"permissionType":"file","role":"writer"}
    ]);
    s.root();
    s.snapshot(SHARED, None, None, vec![file.clone()]);
    s.root();
    s.permission_page(DOC, None, Some(ACL_NEXT), vec![
        inherited, grant("group-one", "group"),
        json!({"id":"public","type":"anyone","role":"reader","allowFileDiscovery":true}),
        json!({"id":"published","type":"anyone","role":"reader","allowFileDiscovery":true,"view":"published"}),
    ]);
    s.permission_page(DOC, Some(ACL_NEXT), None, vec![
        json!({"id":"org.link","type":"domain","domain":"example.com","role":"reader"}),
        json!({"id":"public-link","type":"anyone","role":"reader","allowFileDiscovery":false}),
        json!({"id":"old-account","type":"user","role":"reader","deleted":true}),
        json!({"id":"old-grant","type":"user","role":"reader","expirationTime":"2000-01-01T00:00:00Z"}),
    ]);
    s.fetch(file.clone(), FIRST);
    s.change("change-1", FEED_NEXT, true, vec![]);
    file["trashed"] = json!(true);
    s.token(MARKER);
    s.change(FEED_NEXT, "change-final", false, vec![entry(file)]);
    let fake = FakeHttp::start(s.responses).await;
    let mut inventory = AppliedItems::default();
    let drive = source(&fake, true, true);
    let initial = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    let pass = initial.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    let initial = initial.page;
    inventory.apply(&initial);
    let item = first_item(&initial);
    use munarium_matrix_docsource::PrincipalKind::*;
    for (kind, id) in [
        (User, "user-one"),
        (Group, "group-one"),
        (Anyone, "public"),
        (Link, "anyone:public-link"),
        (Link, "domain:example.com"),
    ] {
        assert!(item.read_principals.contains(&ReadPrincipal {
            kind,
            id: id.into()
        }));
    }
    assert_eq!(item.read_principals.len(), 5);
    assert_eq!(
        drive.fetch(item, LIMITS).await.unwrap().bytes,
        FIRST.as_bytes()
    );
    let next = drive
        .list_page(initial.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert!(next.enumeration.is_none());
    let next = next.page;
    assert!(next.more);
    let reopened = source(&fake, true, true);
    let wrong_scope = source(&fake, false, true);
    assert_eq!(
        wrong_scope
            .list_changes(next.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::OutOfScope)
    );
    let terminal = reopened
        .list_page(next.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert!(terminal.enumeration.is_none());
    let terminal = terminal.page;
    assert!(!terminal.more);
    assert_eq!(
        terminal.changes,
        vec![DocChange::Delete {
            id: DOC.into(),
            scope: item.scope.clone()
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn removed_folder_starts_an_enumeration_without_synthesizing_deletions() {
    let mut s = Script::default();
    let folder_id = "child-folder";
    let child = folder(folder_id, "child", &[ROOT]);
    let descendant = report(folder_id, "1", FIRST);
    let surviving = file("surviving-file", "consent.txt", ROOT, "1", FIRST);
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, None, vec![surviving.clone(), child.clone()]);
    s.root();
    s.permissions("surviving-file", vec![]);
    s.token(MARKER);
    s.metadata(folder_id, child.clone());
    s.root();
    s.snapshot(folder_id, None, None, vec![descendant]);
    s.metadata(folder_id, child.clone());
    s.root();
    s.permissions(DOC, vec![grant("reader-one", "user")]);
    s.change(
        "change-1",
        "change-2",
        false,
        vec![json!({
            "changeType":"file","fileId":folder_id,"removed":true,"file":child
        })],
    );
    s.root();
    s.root();
    s.snapshot(ROOT, None, None, vec![surviving]);
    s.root();
    s.permissions("surviving-file", vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let mut inventory = AppliedItems::default();
    let drive = source(&fake, false, true);
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    let first_pass = first.enumeration.unwrap();
    assert!(first.page.more && first_pass.first && !first_pass.complete);
    assert_eq!(first_pass.scope, drive.scope);
    inventory.apply(&first.page);
    let reopened = source(&fake, false, true);
    let descendant = reopened
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let resumed_pass = descendant.enumeration.unwrap();
    assert!(!resumed_pass.first && resumed_pass.complete && !descendant.page.more);
    assert_eq!(resumed_pass.id, first_pass.id);
    assert_eq!(first_item(&descendant.page).id, DOC);
    inventory.apply(&descendant.page);
    let trigger = reopened
        .list_page(descendant.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert!(trigger.enumeration.is_none());
    assert!(trigger.page.more && trigger.page.changes.is_empty());
    let scan = reopened
        .list_page(trigger.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let pass = scan.enumeration.unwrap();
    assert!(pass.first && pass.complete && !scan.page.more);
    assert_ne!(pass.id, first_pass.id);
    assert!(scan.page.changes.is_empty());
    assert_eq!(pass.seen, ["surviving-file"]);
    assert!(inventory.lookup(DOC).await.unwrap().is_some());
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn feed_ignores_unknown_removals_and_folders_outside_the_scope() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    let mut removed = entry(file("unknown-file", "other.txt", "unrelated", "1", FIRST));
    removed["removed"] = json!(true);
    s.change(
        "change-1",
        "change-2",
        false,
        vec![
            removed,
            json!({"changeType":"file","fileId":"unknown-removal","removed":true}),
            entry(folder("unrelated-folder", "Unrelated", &["other-parent"])),
        ],
    );
    s.metadata("other-parent", folder("other-parent", "Another tree", &[]));
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let baseline = drive.list_changes(None, LIMITS).await.unwrap();
    let page = drive
        .list_changes(baseline.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!page.more && page.changes.is_empty() && page.skipped.is_empty());
    assert_requests(&fake, &s.requests);
}

fn folder_move_reconciliation_fixture(surviving_grants: Vec<Value>) -> Script {
    let mut s = Script::default();
    let folder_id = "moved-folder";
    let child = folder(folder_id, "Moved", &[ROOT]);
    let surviving = file("surviving-file", "keep.txt", ROOT, "1", FIRST);
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, None, vec![surviving.clone(), child.clone()]);
    s.root();
    s.permissions("surviving-file", vec![]);
    s.metadata(folder_id, child.clone());
    s.root();
    s.snapshot(
        folder_id,
        None,
        None,
        vec![
            report(folder_id, "1", FIRST),
            file("second-descendant", "second.txt", folder_id, "1", SECOND),
        ],
    );
    for id in [DOC, "second-descendant"] {
        s.metadata(folder_id, child.clone());
        s.root();
        s.permissions(id, vec![]);
    }
    s.change(
        "change-1",
        "after-move",
        false,
        vec![entry(folder(folder_id, "Moved", &["other-parent"]))],
    );
    s.metadata("other-parent", folder("other-parent", "Outside", &[]));
    s.token(MARKER);
    s.change("after-move", "after-reconciliation", false, vec![]);
    s.direct_document(surviving, surviving_grants);
    s
}

#[tokio::test]
async fn my_drive_reconciles_at_the_configured_interval_after_a_folder_move() {
    let s = folder_move_reconciliation_fixture(vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(drive.reconciliation_interval, TimeDelta::hours(24));
    let interval = Duration::from_secs(300);
    let drive = drive.with_reconciliation_interval(interval).unwrap();
    let start = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let due = start + TimeDelta::from_std(interval).unwrap();
    let deadline = Instant::now() + LIMITS.timeout;
    let mut inventory = AppliedItems::default();
    let first = drive
        .advance(
            None,
            LIMITS.max_items,
            deadline,
            start,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    inventory.apply(&first.page);
    let second = drive
        .advance(
            first.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due - TimeDelta::seconds(2),
            Some(&mut inventory),
        )
        .await
        .unwrap();
    inventory.apply(&second.page);
    assert!(second.enumeration.unwrap().complete);
    assert_eq!(inventory.0.len(), 3);
    let moved = drive
        .advance(
            second.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due - TimeDelta::seconds(1),
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert!(moved.enumeration.is_none() && !moved.page.more);
    assert!(moved.page.changes.is_empty());
    let reopened = source(&fake, false, true)
        .with_reconciliation_interval(interval)
        .unwrap();
    let scheduled = reopened
        .advance(
            moved.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert!(scheduled.enumeration.is_none() && scheduled.page.more);
    assert!(scheduled.page.changes.is_empty());
    let reconciled = reopened
        .advance(
            scheduled.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    let pass = reconciled.enumeration.unwrap();
    assert!(pass.first && pass.complete && !reconciled.page.more);
    assert_eq!(pass.seen, ["surviving-file"]);
    assert!(reconciled.page.changes.is_empty() && reconciled.page.skipped.is_empty());
    let resume: Value =
        serde_json::from_str(reconciled.page.next_cursor.as_ref().unwrap().as_str()).unwrap();
    assert_eq!(resume["feed"], "after-reconciliation");
    assert_eq!(resume["last_scan_started_at"], json!(due));
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn shared_drive_reconciles_an_id_only_folder_removal() {
    let mut s = Script {
        shared: true,
        ..Script::default()
    };
    let id = "removed-folder";
    let mut container = folder(id, "Removed", &[SHARED]);
    container["driveId"] = json!(SHARED);
    let mut item = report(id, "1", FIRST);
    item["driveId"] = json!(SHARED);
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(SHARED, None, None, vec![container.clone()]);
    s.metadata(id, container.clone());
    s.root();
    s.snapshot(id, None, None, vec![item]);
    s.metadata(id, container);
    s.root();
    s.permissions(DOC, vec![]);
    s.change(
        "change-1",
        "after-removal",
        false,
        vec![json!({
            "changeType":"file","fileId":id,"removed":true,
        })],
    );
    s.change("after-removal", "after-reconciliation", false, vec![]);
    s.root();
    s.snapshot(SHARED, None, None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, true, true);
    let start = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let due = start + TimeDelta::hours(24);
    let deadline = Instant::now() + LIMITS.timeout;
    let mut inventory = AppliedItems::default();
    let first = drive
        .advance(
            None,
            LIMITS.max_items,
            deadline,
            start,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert!(first.enumeration.unwrap().complete);
    assert_eq!(first_item(&first.page).id, DOC);
    inventory.apply(&first.page);
    let removed = drive
        .advance(
            first.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due - TimeDelta::seconds(1),
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert!(!removed.page.more && removed.enumeration.is_none() && removed.page.changes.is_empty());
    let scheduled = drive
        .advance(
            removed.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert!(scheduled.page.more && scheduled.enumeration.is_none());
    let reconciled = drive
        .advance(
            scheduled.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            due,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    let pass = reconciled.enumeration.unwrap();
    assert!(pass.first && pass.complete && !reconciled.page.more);
    assert!(
        pass.seen.is_empty()
            && reconciled.page.changes.is_empty()
            && reconciled.page.skipped.is_empty()
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn reconciliation_interval_must_be_positive_and_representable() {
    let fake = FakeHttp::start(vec![]).await;
    for interval in [Duration::ZERO, Duration::MAX] {
        assert_eq!(
            source(&fake, false, true)
                .with_reconciliation_interval(interval)
                .unwrap_err(),
            DocError::Invalid
        );
    }
    assert_requests(&fake, &[]);
}

fn worker_asset(name: &str, scope: &str) -> Box<munarium_matrix_types::DocumentSourceDoc> {
    use munarium_matrix_types::{parse_asset, Asset};

    let Asset::DocumentSource(asset) = parse_asset(&json!({
        "apiVersion":"munarium.ioka.io/v1","kind":"DocumentSource",
        "metadata":{"name":name,"version":1},
        "spec":{
            "connector":"gdrive","connection":{"settings":{}},
            "egress":{"allowHosts":["example.com"]},
            "scope":{"id":scope,"mediaTypes":[TEXT]},
            "maxBytes":2 * 1024 * 1024,
            "serverTargets":{"readers":{"label":"manuals","pathPrefix":"uploads/readers","principal":"loader","credentialRef":"env:TEST_DRIVE_INGEST"}},
            "aclMapping":{"group:reader-group":"readers"},"unmapped":"skip"
        }
    }).to_string()).unwrap() else { panic!("expected document-source asset") };
    asset
}

async fn worker_store() -> munarium_matrix_store::MatrixStore {
    static MIGRATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL")
        .expect("set MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL to an owned disposable database");
    let store = munarium_matrix_store::MatrixStore::connect(&url, 2)
        .await
        .unwrap();
    let _migration = MIGRATION_LOCK.lock().await;
    store.migrate().await.unwrap();
    store
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn scheduled_drive_reconciliation_commits_moved_descendant_deletions() {
    use munarium_matrix_docsource::PrincipalKind;
    use munarium_matrix_store::{document_sources::DocumentSourceKey, new_id};
    use munarium_matrix_workers::document_sync::run_document_sync;
    use std::sync::atomic::AtomicBool;

    let store = worker_store().await;
    let key = DocumentSourceKey {
        tenant: new_id("gdrive-test"),
        asset_ref: "reconcile@1".into(),
    };
    let s = folder_move_reconciliation_fixture(vec![json!({
        "id":"reader-group", "type":"group", "role":"reader"
    })]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let asset = worker_asset("reconcile", &drive.scope);
    let cancel = AtomicBool::new(false);
    let clients = BTreeMap::new();
    let first = run_document_sync(&store, &key, &drive, &asset.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(first.pages, 2);
    assert_eq!(first.meter.items, 3);
    // Seed bindings for previously uploaded items. The worker queues Server
    // denials only when an observed item actually had an upload to retire.
    let mut tx = store.begin_document_page(&key).await.unwrap();
    let mut uploaded = BTreeMap::new();
    let grants = [ReadPrincipal {
        id: "reader-group".into(),
        kind: PrincipalKind::Group,
    }];
    for (id, bytes) in [
        (DOC, FIRST),
        ("second-descendant", SECOND),
        ("surviving-file", FIRST),
    ] {
        let mut item = tx.item(id).await.unwrap().unwrap();
        assert!(item.present);
        item.principal_digest = Some(principal_digest(&grants));
        item.content_hash = Some(hex::encode(Sha256::digest(bytes)));
        item.mapped_class = Some("readers".into());
        item.server_path = Some(format!("uploads/readers/{id}.txt"));
        uploaded.insert(id.into(), item);
    }
    let cursor = tx.cursor().unwrap().to_owned();
    tx.commit(Some(&cursor), &uploaded, &[], &Default::default())
        .await
        .unwrap();

    let pre_due = run_document_sync(&store, &key, &drive, &asset.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(pre_due.pages, 1);
    assert!(store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap()
        .is_empty());

    let mut tx = store.begin_document_page(&key).await.unwrap();
    for id in [DOC, "second-descendant", "surviving-file"] {
        assert!(tx.item(id).await.unwrap().unwrap().present);
    }
    // Age the durable schedule without waiting for a day in the database test.
    let mut saved: Value = serde_json::from_str(tx.cursor().unwrap()).unwrap();
    saved["last_scan_started_at"] = json!(Utc::now() - TimeDelta::days(2));
    tx.commit(
        Some(&saved.to_string()),
        &BTreeMap::new(),
        &[],
        &Default::default(),
    )
    .await
    .unwrap();

    let reopened = source(&fake, false, true);
    let reconciled = run_document_sync(&store, &key, &reopened, &asset.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(reconciled.pages, 2);
    let denials = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(denials.len(), 2);
    assert!(denials.iter().all(|event| event.reason == "deleted"));
    assert_eq!(
        denials
            .iter()
            .map(|event| (event.item_id.as_str(), event.server_path.as_deref()))
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            (DOC, Some("uploads/readers/file-report.txt")),
            (
                "second-descendant",
                Some("uploads/readers/second-descendant.txt")
            ),
        ])
    );
    let mut tx = store.begin_document_page(&key).await.unwrap();
    for id in [DOC, "second-descendant"] {
        assert!(!tx.item(id).await.unwrap().unwrap().present);
    }
    let surviving = tx.item("surviving-file").await.unwrap().unwrap();
    assert!(surviving.present);
    assert_eq!(
        surviving.server_path.as_deref(),
        Some("uploads/readers/surviving-file.txt")
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn rejected_folder_token_can_supersede_the_pass_on_the_next_worker_run() {
    use munarium_matrix_store::{document_sources::DocumentSourceKey, new_id};
    use munarium_matrix_workers::document_sync::run_document_sync;
    use std::sync::atomic::AtomicBool;

    let store = worker_store().await;
    let key = DocumentSourceKey {
        tenant: new_id("gdrive-test"),
        asset_ref: "restart@1".into(),
    };
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, Some(FILE_NEXT), vec![report(ROOT, "1", FIRST)]);
    s.root();
    s.permissions(DOC, vec![]);
    for _ in 0..2 {
        s.root();
        s.snapshot(ROOT, Some(FILE_NEXT), None, vec![]);
        *s.responses.last_mut().unwrap() = error(StatusCode::GONE, "invalidPageToken");
        s.root();
        s.snapshot(ROOT, None, None, vec![]);
    }
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let asset = worker_asset("restart", &drive.scope);
    let clients = BTreeMap::new();
    let cancel = AtomicBool::new(false);

    let refused = run_document_sync(&store, &key, &drive, &asset.spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "invalid_asset");
    let mut pending = store.begin_document_page(&key).await.unwrap();
    let saved: Value = serde_json::from_str(pending.cursor().unwrap()).unwrap();
    assert_eq!(
        pending.enumeration_id(),
        saved["phase"]["Scan"]["pass_id"].as_str()
    );
    assert!(pending.enumeration_id().is_some());
    assert_eq!(saved["phase"]["Scan"]["stack"][0]["page"], FILE_NEXT);
    assert!(pending.item(DOC).await.unwrap().unwrap().present);
    drop(pending);

    let recovered = run_document_sync(&store, &key, &drive, &asset.spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(recovered.pages, 1);
    let mut finished = store.begin_document_page(&key).await.unwrap();
    assert!(finished.enumeration_id().is_none());
    let saved: Value = serde_json::from_str(finished.cursor().unwrap()).unwrap();
    assert_eq!(saved["feed"], "change-1");
    assert_eq!(saved["phase"], "Feed");
    assert!(!finished.item(DOC).await.unwrap().unwrap().present);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn expired_change_tokens_obtain_a_fresh_baseline() {
    for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        s.direct_document(report(ROOT, "1", FIRST), vec![]);
        s.feed_response("change-1", error(status, "notFound"));
        s.start_token(ScriptedResponse::json(json!({"startPageToken":FEED_NEXT})));
        s.direct_document(report(ROOT, "2", SECOND), vec![]);
        s.change(FEED_NEXT, "change-final", false, vec![]);
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let mut inventory = AppliedItems::default();
        let baseline = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
        inventory.apply(&baseline.page);
        let reset = drive
            .list_page(baseline.page.next_cursor.as_ref(), LIMITS, &mut inventory)
            .await
            .unwrap();
        assert!(reset.enumeration.is_none());
        assert!(reset.page.more && reset.page.changes.is_empty());
        let scan = drive
            .list_page(reset.page.next_cursor.as_ref(), LIMITS, &mut inventory)
            .await
            .unwrap();
        let pass = scan.enumeration.unwrap();
        assert!(pass.first && pass.complete && !scan.page.more);
        assert_ne!(pass.id, baseline.enumeration.unwrap().id);
        assert_ne!(
            first_item(&scan.page).version,
            first_item(&baseline.page).version
        );
        let feed = drive
            .list_page(scan.page.next_cursor.as_ref(), LIMITS, &mut inventory)
            .await
            .unwrap();
        assert!(feed.enumeration.is_none() && feed.page.changes.is_empty());
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
async fn unchanged_items_count_against_the_enumeration_page_budget() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(
        ROOT,
        None,
        Some(FILE_NEXT),
        vec![file("opening-item", "opening.txt", ROOT, "1", FIRST)],
    );
    s.root();
    s.permissions("opening-item", vec![]);
    s.root();
    let unchanged = report(ROOT, "1", FIRST);
    let refresh = file("legacy-item", "legacy.txt", ROOT, "1", FIRST);
    let rows = vec![unchanged.clone(), refresh.clone()];
    s.snapshot(ROOT, Some(FILE_NEXT), None, rows.clone());
    s.root();
    let reader = grant("reader-one", "user");
    s.permissions(DOC, vec![reader]);
    s.root();
    s.snapshot(ROOT, Some(FILE_NEXT), None, rows);
    s.root();
    s.permissions("legacy-item", vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    for (row, name, id, digest) in [
        (
            unchanged,
            "report.txt",
            DOC,
            Some(principal_digest(&[ReadPrincipal {
                kind: munarium_matrix_docsource::PrincipalKind::User,
                id: "reader-one".into(),
            }])),
        ),
        (refresh, "legacy.txt", "legacy-item", None),
    ] {
        let file = serde_json::from_value::<File>(row).unwrap();
        inventory.0.insert(
            id.into(),
            KnownDocument {
                path: LogicalPath::new(name).unwrap(),
                version: file.version().unwrap(),
                principal_digest: digest,
            },
        );
    }
    let opening = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    inventory.apply(&opening.page);
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let first = drive
        .list_page(opening.page.next_cursor.as_ref(), limits, &mut inventory)
        .await
        .unwrap();
    assert!(first.page.more && first.page.changes.is_empty());
    assert_eq!(first.enumeration.unwrap().seen, [DOC]);
    let next = drive
        .list_page(first.page.next_cursor.as_ref(), limits, &mut inventory)
        .await
        .unwrap();
    assert!(!next.page.more);
    assert!(next.enumeration.unwrap().complete);
    assert_eq!(first_item(&next.page).id, "legacy-item");
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn reordered_parent_page_restarts_without_missing_the_live_sibling() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let first = report(ROOT, "1", FIRST);
    let child = folder("subfolder", "subfolder", &[ROOT]);
    let mut sibling = file("live-sibling", "zulu.txt", ROOT, "1", FIRST);
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![first.clone(), child.clone(), sibling.clone()],
    );
    s.root();
    s.permissions(DOC, vec![]);
    s.metadata("subfolder", child.clone());
    s.root();
    s.snapshot("subfolder", None, None, vec![]);
    sibling["name"] = json!("alpha.txt");
    let reordered = vec![sibling, first, child.clone()];
    for _ in 0..2 {
        s.root();
        s.snapshot(ROOT, None, None, reordered.clone());
    }
    s.root();
    s.permissions("live-sibling", vec![]);
    s.root();
    s.permissions(DOC, vec![]);
    s.metadata("subfolder", child);
    s.root();
    s.snapshot("subfolder", None, None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let opening = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    let pass = opening.enumeration.unwrap();
    assert!(pass.first && !pass.complete && opening.page.more);
    inventory.apply(&opening.page);
    let restarted = drive
        .list_sync_page(opening.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert_eq!(restarted.superseded_pass_id(), Some(pass.id.as_str()));
    let restarted = restarted.listing.listing;
    let replacement = restarted.enumeration.unwrap();
    assert!(replacement.first && !replacement.complete && restarted.page.more);
    assert_ne!(replacement.id, pass.id);
    assert_eq!(replacement.seen, [DOC]);
    assert_eq!(first_item(&restarted.page).id, "live-sibling");
    inventory.apply(&restarted.page);
    let terminal = drive
        .list_sync_page(restarted.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert_eq!(terminal.superseded_pass_id(), None);
    let terminal = terminal.listing.listing;
    let terminal_pass = terminal.enumeration.unwrap();
    assert_eq!(terminal_pass.id, replacement.id);
    assert!(!terminal_pass.first && terminal_pass.complete && !terminal.page.more);
    assert!(terminal.page.changes.is_empty());
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn rejected_folder_page_token_starts_a_fresh_pass() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, Some(FILE_NEXT), vec![report(ROOT, "1", FIRST)]);
    s.root();
    s.permissions(DOC, vec![]);
    s.root();
    s.snapshot(ROOT, Some(FILE_NEXT), None, vec![]);
    *s.responses.last_mut().unwrap() = error(StatusCode::BAD_REQUEST, "invalidPageToken");
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    inventory.apply(&first.page);
    let restarted = drive
        .list_sync_page(first.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let old_pass = first.enumeration.unwrap();
    assert_eq!(restarted.superseded_pass_id(), Some(old_pass.id.as_str()));
    let restarted = restarted.listing.listing;
    let pass = restarted.enumeration.unwrap();
    assert!(pass.first && pass.complete && !restarted.page.more);
    assert_ne!(pass.id, old_pass.id);
    assert_eq!(pass.seen, [DOC]);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn a_changed_parent_page_cannot_restart_the_same_scan_twice() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut left = file(DOC, "alpha.txt", ROOT, "1", FIRST);
    let mut right = file("other-child", "zulu.txt", ROOT, "1", SECOND);
    let folder_id = "child-folder";
    let child = folder(folder_id, "middle", &[ROOT]);
    let original = vec![left.clone(), child.clone(), right.clone()];
    left["name"] = json!("zulu.txt");
    right["name"] = json!("alpha.txt");
    let changed = vec![right, child.clone(), left];
    s.root();
    s.snapshot(ROOT, None, None, original.clone());
    s.root();
    s.permissions(DOC, vec![]);
    s.metadata(folder_id, child.clone());
    s.root();
    s.snapshot(folder_id, None, None, vec![]);
    for _ in 0..2 {
        s.root();
        s.snapshot(ROOT, None, None, changed.clone());
    }
    s.root();
    s.permissions("other-child", vec![]);
    s.token(MARKER);
    s.metadata(folder_id, child);
    s.root();
    s.snapshot(folder_id, None, None, vec![]);
    s.root();
    s.snapshot(ROOT, None, None, original);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    inventory.apply(&first.page);
    let replacement = drive
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert!(replacement.enumeration.unwrap().first && replacement.page.more);
    let reopened = source(&fake, false, true);
    assert_eq!(
        reopened
            .list_page(
                replacement.page.next_cursor.as_ref(),
                LIMITS,
                &mut inventory
            )
            .await,
        Err(DocError::Unavailable)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn distinct_rejected_pages_share_a_restart_budget_across_calls() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    for token in [FILE_NEXT, FILE_LAST, "third-token"] {
        s.root();
        s.snapshot(ROOT, None, Some(token), vec![report(ROOT, "1", FIRST)]);
        s.root();
        s.permissions(DOC, vec![]);
        s.root();
        s.snapshot(ROOT, Some(token), None, vec![]);
        *s.responses.last_mut().unwrap() = error(StatusCode::GONE, "invalidPageToken");
    }
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let mut cursor = None;
    let mut ids = BTreeSet::new();
    for _ in 0..3 {
        let listing = drive
            .list_page(cursor.as_ref(), LIMITS, &mut inventory)
            .await
            .unwrap();
        let pass = listing.enumeration.unwrap();
        assert!(pass.first && !pass.complete && listing.page.more);
        assert!(ids.insert(pass.id));
        inventory.apply(&listing.page);
        cursor = listing.page.next_cursor;
    }
    assert_eq!(
        drive
            .list_page(cursor.as_ref(), LIMITS, &mut inventory)
            .await,
        Err(DocError::Unavailable)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn old_scan_cursors_restart_while_preserving_the_feed_token() {
    let mut s = Script::default();
    s.token(MARKER);
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    s.change(FEED_NEXT, "new-feed-position", false, vec![]);
    s.change(FEED_NEXT, "new-feed-position", false, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let old_cursor = |phase: Value| {
        Cursor::try_new(
            json!({
                "format": 4, "scope": drive.scope, "feed": FEED_NEXT, "phase": phase,
            })
            .to_string(),
        )
        .unwrap()
    };
    let old_scan = old_cursor(json!({"Scan":{
        "pass_id":"old-pass", "page_size":32, "stack":[{"id":ROOT,"depth":1,
        "page":FILE_NEXT,"offset":1,"after_id":DOC}]
    }}));
    let deadline = Instant::now() + LIMITS.timeout;
    let mut inventory = AppliedItems::default();
    let fresh = drive
        .list_sync_page(Some(&old_scan), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert_eq!(fresh.superseded_pass_id(), Some("old-pass"));
    let fresh = fresh.listing.listing;
    let pass = fresh.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    assert_ne!(pass.id, "old-pass");
    let unopened = old_cursor(json!({"Scan":{
        "pass_id":"unopened-pass", "page_size":32, "stack":[{"id":ROOT,"depth":1,
        "page":null,"offset":0,"after_id":null}]
    }}));
    let first = drive
        .list_sync_page(Some(&unopened), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert_eq!(first.superseded_pass_id(), None);
    let first = first.listing.listing.enumeration.unwrap();
    assert!(first.first && first.complete);
    let checkpoint: Value =
        serde_json::from_str(fresh.page.next_cursor.as_ref().unwrap().as_str()).unwrap();
    let now = serde_json::from_value(checkpoint["last_scan_started_at"].clone()).unwrap();
    let resumed = drive
        .advance(
            fresh.page.next_cursor.as_ref(),
            LIMITS.max_items,
            deadline,
            now,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert!(resumed.enumeration.is_none());
    let directly_from_feed = drive
        .advance(
            Some(&old_cursor(json!("Feed"))),
            LIMITS.max_items,
            deadline,
            now,
            Some(&mut inventory),
        )
        .await
        .unwrap();
    assert_eq!(resumed, directly_from_feed);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn rejects_inconsistent_scan_positions_before_contacts() {
    let fake = FakeHttp::start(vec![]).await;
    let drive = source(&fake, false, true);
    let root = json!({"id":ROOT,"depth":1,"page":null,"offset":0,"page_digest":null});
    let mut dangling = root.clone();
    dangling["page_digest"] = json!("unpaired-offset");
    let mut out_of_order = root.clone();
    out_of_order["id"] = json!("another-folder");
    for stack in [vec![dangling], vec![root, out_of_order]] {
        let cursor = Cursor::try_new(
            json!({
                "format": 5, "scope": drive.scope, "feed":"start",
                "phase":{"Scan":{"pass_id":"invalid-position","stack":stack,"page_size":32}}
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            drive
                .list_page(Some(&cursor), LIMITS, &mut AppliedItems::default())
                .await,
            Err(DocError::Invalid)
        );
    }
    assert_requests(&fake, &[]);
}

#[tokio::test]
async fn refuses_malformed_checkpoint_envelopes_and_frames_before_contacts() {
    let fake = FakeHttp::start(vec![]).await;
    let drive = source(&fake, false, true);
    let valid = json!({
        "format":5, "scope":drive.scope, "feed":"start",
        "phase":{"Scan":{"pass_id":"invalid-position","page_size":32,"stack":[
            {"id":ROOT,"depth":1,"page":null,"offset":0,"page_digest":null}
        ]}}
    });
    let mut invalid = Vec::new();
    for (name, value) in [
        ("page", json!("")),
        ("id", json!("other-folder")),
        ("depth", json!(2)),
    ] {
        let mut fixture = valid.clone();
        fixture["phase"]["Scan"]["stack"][0][name] = value;
        invalid.push(fixture);
    }
    for (offset, digest) in [
        (32, "a".repeat(64)),
        (1, "bad-digest".into()),
        (1, "A".repeat(64)),
    ] {
        let mut fixture = valid.clone();
        fixture["phase"]["Scan"]["stack"][0]["offset"] = json!(offset);
        fixture["phase"]["Scan"]["stack"][0]["page_digest"] = json!(digest);
        invalid.push(fixture);
    }
    for id in [ROOT, "bad id"] {
        let mut fixture = valid.clone();
        fixture["phase"]["Scan"]["stack"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":id,"depth":2,"page":null,"offset":0,"page_digest":null}));
        invalid.push(fixture);
    }
    let mut repeated = valid.clone();
    repeated["phase"]["Scan"]["stack"]
        .as_array_mut()
        .unwrap()
        .extend([2, 3].map(|depth| {
            json!({"id":"repeated-folder","depth":depth,
            "page":null,"offset":0,"page_digest":null})
        }));
    invalid.push(repeated);
    for restarts in [
        vec!["invalid".into()],
        vec!["a".repeat(64), "a".repeat(64)],
        vec!["a".repeat(64), "b".repeat(64), "c".repeat(64)],
    ] {
        let mut fixture = valid.clone();
        fixture["phase"]["Scan"]["restarted_pages"] = json!(restarts);
        invalid.push(fixture);
    }
    let mut unknown = valid.clone();
    unknown["phase"]["Scan"]["items"] = json!({});
    invalid.push(unknown);
    invalid.push(json!({"format":5,"scope":drive.scope,"feed":"","phase":"Feed"}));
    invalid.push(
        json!({"format":4,"scope":drive.scope,"feed":"start","phase":{"Scan":{},"Feed":null}}),
    );
    invalid.push(json!({"format":4,"scope":drive.scope,"feed":"start","phase":{"Scan":true}}));
    for fixture in invalid {
        let cursor = Cursor::try_new(fixture.to_string()).unwrap();
        assert_eq!(
            drive
                .list_page(Some(&cursor), LIMITS, &mut AppliedItems::default())
                .await,
            Err(DocError::Invalid),
            "fixture {fixture}"
        );
    }
    assert_requests(&fake, &[]);
}

#[tokio::test]
async fn anonymous_records_cannot_complete_an_authoritative_pass() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    let mut item = report(ROOT, "1", FIRST);
    item.as_object_mut().unwrap().remove("id");
    s.snapshot(ROOT, None, None, vec![item]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive
            .list_page(None, LIMITS, &mut AppliedItems::default())
            .await,
        Err(DocError::Invalid)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn shared_drive_feed_rescans_its_drive_and_reports_lost_membership() {
    let mut s = Script {
        shared: true,
        ..Script::default()
    };
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(SHARED, None, None, vec![]);
    s.change(
        "change-1",
        "change-2",
        false,
        vec![json!({"changeType":"drive","driveId":"other-drive","removed":false})],
    );
    s.change(
        "change-2",
        "change-3",
        false,
        vec![json!({"changeType":"drive","driveId":SHARED,"removed":false})],
    );
    s.root();
    s.snapshot(SHARED, None, None, vec![]);
    s.change(
        "change-3",
        "change-4",
        false,
        vec![json!({"changeType":"drive","driveId":SHARED,"removed":true})],
    );
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, true, true);
    let baseline = drive.list_changes(None, LIMITS).await.unwrap();
    let other = drive
        .list_changes(baseline.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!other.more && other.changes.is_empty());
    let same = drive
        .list_changes(other.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(same.more && same.changes.is_empty());
    let scan = drive
        .list_changes(same.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!scan.more);
    let removed = drive
        .list_changes(scan.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!removed.more && removed.changes.is_empty());
    assert_eq!(removed.next_cursor, scan.next_cursor);
    assert_eq!(
        removed.skipped,
        vec![munarium_matrix_docsource::DocSkip {
            id: Some(SHARED.into()),
            reason: DocError::Denied,
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn shared_drive_folder_corpus_removal_rebaselines_even_with_new_ancestry() {
    let mut s = Script {
        shared: true,
        ..Script::default()
    };
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(SHARED, None, None, vec![]);
    let mut moved = folder("moved-folder", "Moved", &["outside-root"]);
    moved["driveId"] = json!("other-drive");
    let mut removed = entry(moved);
    removed["removed"] = json!(true);
    s.change("change-1", "change-2", false, vec![removed]);
    s.root();
    s.snapshot(SHARED, None, None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, true, true);
    let mut inventory = AppliedItems::default();
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    let feed = drive
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert!(feed.page.more && feed.page.changes.is_empty() && feed.enumeration.is_none());
    let baseline = drive
        .list_page(feed.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let pass = baseline.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    assert_ne!(pass.id, first.enumeration.unwrap().id);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn limited_access_folders_and_denied_permissions_report_coverage_gaps() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut locked = folder("locked-folder", "Limited", &[ROOT]);
    locked["inheritedPermissionsDisabled"] = json!(true);
    locked["capabilities"] = json!({"canListChildren":false});
    s.root();
    s.snapshot(ROOT, None, None, vec![locked, report(ROOT, "1", FIRST)]);
    s.root();
    s.permissions(DOC, vec![]);
    *s.responses.last_mut().unwrap() = error(StatusCode::FORBIDDEN, "insufficientFilePermissions");
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let listing = drive
        .list_page(None, LIMITS, &mut AppliedItems::default())
        .await
        .unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && !pass.complete);
    let page = listing.page;
    assert!(page.changes.is_empty());
    assert!(!page.more && page.next_cursor.is_none());
    for (skip, id) in page.skipped.iter().zip(["locked-folder", DOC]) {
        assert_eq!(skip.id.as_deref(), Some(id));
        assert_eq!(skip.reason, DocError::Denied);
    }
    assert_eq!(page.skipped.len(), 2);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn denied_middle_page_keeps_the_checkpoint_until_coverage_is_restored() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, Some(FILE_NEXT), vec![report(ROOT, "1", FIRST)]);
    s.root();
    s.permissions(DOC, vec![]);
    let mut locked = folder("locked-folder", "Limited", &[ROOT]);
    locked["capabilities"] = json!({"canListChildren":false});
    s.root();
    s.snapshot(ROOT, Some(FILE_NEXT), Some(FILE_LAST), vec![locked.clone()]);
    locked["capabilities"] = json!({"canListChildren":true});
    s.root();
    s.snapshot(ROOT, Some(FILE_NEXT), Some(FILE_LAST), vec![locked.clone()]);
    s.metadata("locked-folder", locked);
    s.root();
    s.snapshot("locked-folder", None, None, vec![]);
    s.root();
    s.snapshot(ROOT, Some(FILE_LAST), None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    let pass_id = first.enumeration.unwrap().id;
    let checkpoint = first.page.next_cursor;
    let blocked = drive
        .list_page(checkpoint.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert_eq!(blocked.enumeration.unwrap().id, pass_id);
    assert_eq!(blocked.page.next_cursor, checkpoint);
    assert!(!blocked.page.more);
    assert_eq!(
        blocked.page.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some("locked-folder".into()),
            reason: DocError::Denied,
        }]
    );
    let retry = drive
        .list_page(checkpoint.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let pass = retry.enumeration.unwrap();
    assert_eq!(pass.id, pass_id);
    assert!(pass.complete && !pass.first && !retry.page.more);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn denied_baseline_does_not_advance_list_changes() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut root = folder(ROOT, "Limited", &[]);
    root["capabilities"] = json!({"canListChildren":false});
    s.metadata(ROOT, root);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert!(!page.more && page.next_cursor.is_none() && page.changes.is_empty());
    assert_eq!(
        page.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some(ROOT.into()),
            reason: DocError::Denied,
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn denied_feed_permissions_hold_the_checkpoint_on_both_listing_apis() {
    for use_worker_lookup in [false, true] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        s.direct_document(report(ROOT, "1", FIRST), vec![]);
        s.change(
            "change-1",
            "next",
            true,
            vec![entry(report(ROOT, "2", SECOND))],
        );
        s.root();
        s.permissions(DOC, vec![]);
        *s.responses.last_mut().unwrap() =
            error(StatusCode::FORBIDDEN, "insufficientFilePermissions");
        s.change(
            "change-1",
            "next",
            false,
            vec![entry(report(ROOT, "2", SECOND))],
        );
        s.root();
        s.permissions(DOC, vec![]);
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let first = drive.list_changes(None, LIMITS).await.unwrap();
        let blocked = if use_worker_lookup {
            let mut inventory = AppliedItems::default();
            inventory.apply(&first);
            let result = drive
                .list_page(first.next_cursor.as_ref(), LIMITS, &mut inventory)
                .await
                .unwrap();
            assert!(result.enumeration.is_none());
            result.page
        } else {
            drive
                .list_changes(first.next_cursor.as_ref(), LIMITS)
                .await
                .unwrap()
        };
        assert_eq!(blocked.next_cursor, first.next_cursor);
        assert!(!blocked.more && blocked.changes.is_empty());
        assert_eq!(
            blocked.skipped,
            [munarium_matrix_docsource::DocSkip {
                id: Some(DOC.into()),
                reason: DocError::Denied,
            }]
        );
        let allowed = drive
            .list_changes(blocked.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert!(!allowed.more && allowed.next_cursor != blocked.next_cursor);
        assert_eq!(first_item(&allowed).id, DOC);
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
async fn probe_refuses_a_visible_root_with_denied_listing() {
    let mut s = Script::default();
    s.token(MARKER);
    let mut root = folder(ROOT, "Limited", &[]);
    root["capabilities"] = json!({"canListChildren":false});
    s.metadata(ROOT, root);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(drive.probe().await, Err(DocError::Denied));
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn lists_usable_permission_identities_only() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.direct_document(report(ROOT,"1",FIRST),vec![
        json!({"id":"person.opaque:/1","type":"user","role":"reader","emailAddress":"Reader@Example.com"}),
        json!({"id":"group.opaque","type":"group","role":"reader","emailAddress":"Editors@Example.com"}),
        json!({"type":"user","role":"reader","emailAddress":"Reader@Example.com"}),
        json!({"id":"fallback:/id.1","type":"group","role":"reader"}),
        json!({"id":"viewer-pending","type":"user","role":"writer","pendingOwner":true}),
        json!({"id":"link-grant","type":"domain","role":"reader","domain":"Example.com"}),
    ]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    let ids: Vec<_> = first_item(&page)
        .read_principals
        .iter()
        .map(|principal| principal.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "domain:example.com",
            "editors@example.com",
            "fallback:/id.1",
            "reader@example.com",
            "viewer-pending"
        ]
    );
    assert_requests(&fake, &s.requests);
}

#[derive(Clone, Default)]
struct TraceOutput(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for TraceOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl TraceOutput {
    fn subscriber(&self) -> impl tracing::Subscriber {
        let output = self.clone();
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || output.clone())
            .finish()
    }

    fn fields(&self) -> Vec<Value> {
        let buffer = self.0.lock().unwrap();
        std::str::from_utf8(&buffer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].clone())
            .collect()
    }
}

#[tokio::test]
async fn incomplete_grants_cannot_authorize_an_item_and_each_gap_is_counted() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let item = report(ROOT, "1", FIRST);
    s.direct_document(item.clone(), vec![grant("valid-user", "user")]);
    s.change("change-1", "change-2", false, vec![entry(item)]);
    s.root();
    s.permission_page(DOC, None, Some(ACL_NEXT), vec![grant("valid-user", "user")]);
    s.permission_page(DOC, Some(ACL_NEXT), None, vec![
        json!({"id":"domain-grant","type":"domain","domain":"example.com","role":"reader","allowFileDiscovery":true}),
        json!({"id":"bad-pending","type":"user","role":"owner","pendingOwner":true}),
        json!({"id":"unsafe-blank id","type":"user","role":"reader"}),
        json!({"id":"unrecognized-principal","type":"unexpected","role":"reader"}),
        json!({"type":"user","role":"reader"}),
        json!({"id":"unknown-role","type":"user"}),
        json!({"id":"bad-expiry","type":"user","role":"reader","expirationTime":"invalid time"}),
    ]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let baseline = drive
        .list_page(None, LIMITS, &mut inventory)
        .await
        .unwrap()
        .page;
    assert_eq!(first_item(&baseline).read_principals[0].id, "valid-user");
    inventory.apply(&baseline);
    let trace = TraceOutput::default();
    let page = drive
        .list_page(baseline.next_cursor.as_ref(), LIMITS, &mut inventory)
        .with_subscriber(trace.subscriber())
        .await
        .unwrap()
        .page;
    let [DocChange::AccessChanged { item }] = page.changes.as_slice() else {
        panic!("incomplete grant evidence must retire the former grant set");
    };
    assert!(item.read_principals.is_empty());
    let events: Vec<_> = trace
        .fields()
        .into_iter()
        .filter(|event| event["message"] == "Unusable Drive permission row")
        .collect();
    let count = |reason: &str| {
        events
            .iter()
            .filter(|event| event["reason"] == reason && event["skipped_permission_rows"] == 1)
            .count()
    };
    assert_eq!(count(DocError::UnsupportedMedia.reason()), 1);
    assert_eq!(count(DocError::Invalid.reason()), 6);
    assert_eq!(events.len(), 7);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn multi_parent_feed_record_is_a_coverage_gap_without_an_inferred_delete() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut item = report(ROOT, "1", FIRST);
    s.direct_document(item.clone(), vec![]);
    item["parents"] = json!([ROOT, "other-parent"]);
    s.change("change-1", "change-2", false, vec![entry(item)]);
    let fake = FakeHttp::start(s.responses).await;
    let mut inventory = AppliedItems::default();
    let drive = source(&fake, false, true);
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    inventory.apply(&first.page);
    let page = drive
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap()
        .page;
    assert!(page.changes.is_empty());
    assert_eq!(
        page.skipped,
        vec![munarium_matrix_docsource::DocSkip {
            id: Some(DOC.into()),
            reason: DocError::Invalid
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn multi_parent_document_is_a_named_skip_in_a_complete_baseline() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut legacy = file("multi-parent-file", "shared.txt", ROOT, "1", FIRST);
    legacy["parents"] = json!([ROOT, "other-parent"]);
    s.root();
    s.snapshot(ROOT, None, None, vec![legacy, report(ROOT, "1", FIRST)]);
    s.root();
    s.permissions(DOC, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let listing = drive
        .list_page(None, LIMITS, &mut AppliedItems::default())
        .await
        .unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    assert_eq!(first_item(&listing.page).id, DOC);
    assert_eq!(
        listing.page.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some("multi-parent-file".into()),
            reason: DocError::Invalid,
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn multi_parent_folder_prevents_an_authoritative_baseline() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![folder(
            "ambiguous-folder",
            "Folder",
            &[ROOT, "other-parent"],
        )],
    );
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive
            .list_page(None, LIMITS, &mut AppliedItems::default())
            .await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn tree_depth_limit_refuses_an_incomplete_enumeration() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, Some(FILE_NEXT), vec![]);
    let id = |depth| {
        if depth == 1 {
            ROOT.into()
        } else {
            format!("folder-{depth}")
        }
    };
    for depth in 1..=32 {
        for ancestor in (2..=depth).rev() {
            s.metadata(
                &id(ancestor),
                folder(&id(ancestor), "Child", &[&id(ancestor - 1)]),
            );
        }
        s.root();
        s.snapshot(
            &id(depth),
            (depth == 1).then_some(FILE_NEXT),
            None,
            vec![
                folder(&id(depth + 1), "Child", &[&id(depth)]),
                folder(&format!("sibling-{depth}"), "Sibling", &[&id(depth)]),
            ],
        );
    }
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let first = drive.list_page(None, LIMITS, &mut inventory).await.unwrap();
    let next = drive
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let position = next.page.next_cursor.unwrap();
    let value: Value = serde_json::from_str(position.as_str()).unwrap();
    assert_eq!(
        value["phase"]["Scan"]["stack"].as_array().unwrap().len(),
        32
    );
    assert!(position.as_str().len() <= MAX_CURSOR_BYTES);
    assert_eq!(
        drive
            .list_page(Some(&position), LIMITS, &mut inventory)
            .await,
        Err(DocError::TooLarge)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn five_thousand_siblings_fit_in_a_depth_first_cursor() {
    use axum::{
        extract::{OriginalUri, State},
        Json, Router,
    };
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    const WIDTH: usize = 5_000;
    #[derive(Default)]
    struct Observed {
        children: BTreeSet<String>,
        root_page_reads: usize,
    }
    type Seen = StdArc<StdMutex<Observed>>;

    async fn route(State(seen): State<Seen>, OriginalUri(uri): OriginalUri) -> Json<Value> {
        let path = uri.path();
        if path == TOKEN_PATH {
            return Json(json!({"access_token":MARKER,"expires_in":3600,"token_type":"Bearer"}));
        }
        if path == "/drive/v3/about" {
            return Json(json!({"user":{"permissionId":IDENTITY}}));
        }
        if path == "/drive/v3/changes/startPageToken" {
            return Json(json!({"startPageToken":"wide-baseline"}));
        }
        if let Some(id) = path.strip_prefix("/drive/v3/files/") {
            return Json(if id == ROOT {
                folder(id, "Root", &[])
            } else {
                assert!(id.starts_with("wide-"));
                folder(id, "Child", &[ROOT])
            });
        }
        assert_eq!(path, "/drive/v3/files");
        let mut url = Url::parse("https://example.com/").unwrap();
        url.set_query(uri.query());
        let query: BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(query["orderBy"], "name");
        let parent = query["q"].split('\'').nth(1).unwrap();
        if parent != ROOT {
            assert!(parent.starts_with("wide-"));
            assert!(seen.lock().unwrap().children.insert(parent.to_owned()));
            return Json(json!({"files":[]}));
        }
        seen.lock().unwrap().root_page_reads += 1;
        let offset = query
            .get("pageToken")
            .map_or(0, |token| token.parse().unwrap());
        let size = query["pageSize"].parse::<usize>().unwrap();
        let end = (offset + size).min(WIDTH);
        let result: Vec<_> = (offset..end)
            .map(|i| folder(&format!("wide-{i}"), "Child", &[ROOT]))
            .collect();
        let mut page = json!({"files":result});
        if end < WIDTH {
            page["nextPageToken"] = json!(end.to_string());
        }
        Json(page)
    }

    let seen: Seen = StdArc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let router = Router::new().fallback(route).with_state(seen.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut endpoints = Endpoints::google();
    endpoints.drive = base.join("drive/v3/").unwrap();
    endpoints.metadata = base.join(TOKEN_PATH).unwrap();
    let drive = GoogleDrive::with_endpoints(
        DriveConfig {
            root: DriveRoot::MyDriveFolder {
                folder_id: ROOT.into(),
            },
            expected_permission_id: IDENTITY.into(),
            access: DriveAccess::Content,
            auth: DriveAuth::ComputeMetadata,
            allow_hosts: vec!["127.0.0.1".into()],
        },
        endpoints,
    )
    .unwrap();
    let limits = DocLimits {
        max_items: 100,
        timeout: Duration::from_secs(60),
        ..LIMITS
    };
    let mut cursor = None;
    let mut max_cursor = 0;
    let mut completed = false;
    let mut pass_id = None;
    let mut inventory = AppliedItems::default();
    for _ in 0..1000 {
        let listing = drive
            .list_page(cursor.as_ref(), limits, &mut inventory)
            .await
            .unwrap();
        let pass = listing.enumeration.unwrap();
        let page = listing.page;
        assert_eq!(pass.scope, drive.scope);
        assert_eq!(pass.complete, !page.more);
        assert_eq!(pass.first, pass_id.is_none());
        assert_eq!(&pass.id, pass_id.get_or_insert_with(|| pass.id.clone()));
        assert!(pass.seen.is_empty());
        assert!(page.changes.is_empty() && page.skipped.is_empty());
        cursor = page.next_cursor;
        let encoded = cursor.as_ref().unwrap().as_str();
        max_cursor = max_cursor.max(encoded.len());
        if !page.more {
            completed = true;
            break;
        }
        let state: Value = serde_json::from_str(encoded).unwrap();
        assert!(state["phase"]["Scan"]["stack"].as_array().unwrap().len() <= 2);
    }
    server.abort();
    assert!(completed);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.children.len(), WIDTH);
    assert!(seen.root_page_reads < WIDTH / 2);
    assert!(max_cursor < MAX_CURSOR_BYTES);
}

#[tokio::test]
async fn bytes_with_the_wrong_digest_are_never_returned() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let file = report(ROOT, "1", FIRST);
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file);
    s.root();
    s.media(SECOND);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        drive.fetch(first_item(&page), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn enforces_the_binary_stream_limit_without_content_length() {
    use axum::body::{Body, Bytes};
    let chunks = tokio_stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"first ")),
        Ok(Bytes::from_static(b"report, extra bytes")),
    ]);
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut file = report(ROOT, "1", FIRST);
    file.as_object_mut().unwrap().remove("size");
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file);
    s.root();
    let mut media = ScriptedResponse::new(StatusCode::OK, Body::from_stream(chunks));
    media
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static(TEXT));
    s.push(
        &format!("/drive/v3/files/{DOC}"),
        &[("alt", "media"), ("supportsAllDrives", "true")],
        media,
    );
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let initial = drive.list_changes(None, LIMITS).await.unwrap();
    let limits = DocLimits {
        max_bytes: FIRST.len() as u64,
        ..LIMITS
    };
    assert_eq!(
        drive.fetch(first_item(&initial), limits).await,
        Err(DocError::TooLarge)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn checks_live_ancestry_and_does_not_turn_an_egress_refusal_into_a_delete() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let file = report(ROOT, "1", FIRST);
    s.direct_document(file.clone(), vec![]);
    let moved = report("other-folder", "1", FIRST);
    s.metadata(DOC, moved.clone());
    s.metadata("other-folder", folder("other-folder", "Other tree", &[]));
    s.change("change-1", "change-2", false, vec![entry(moved)]);
    let mut redirect = ScriptedResponse::new(StatusCode::FOUND, "");
    redirect.headers.insert(
        "location",
        HeaderValue::from_static("https://example.com/other-folder"),
    );
    s.push(
        "/drive/v3/files/other-folder",
        &[("supportsAllDrives", "true"), ("fields", FILE_FIELDS)],
        redirect,
    );
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let first = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        drive.fetch(first_item(&first), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(
        drive.list_changes(first.next_cursor.as_ref(), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn permission_removal_and_replacement_survive_a_one_item_page_and_restart() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let first = report(ROOT, "1", FIRST);
    s.direct_document(first, vec![grant("reader-one", "user")]);
    let second = report(ROOT, "2", SECOND);
    s.change("change-1", "change-2", false, vec![entry(second)]);
    let size = s
        .requests
        .last_mut()
        .unwrap()
        .query
        .iter_mut()
        .find(|(key, _)| *key == "pageSize")
        .unwrap();
    size.1 = "1".into();
    s.root();
    s.permissions(DOC, vec![]);
    s.token(MARKER);
    s.change("change-2", "change-3", false, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let mut inventory = AppliedItems::default();
    let drive = source(&fake, false, true);
    let first = drive
        .list_page(None, LIMITS, &mut inventory)
        .await
        .unwrap()
        .page;
    inventory.apply(&first);
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let acl = drive
        .list_page(first.next_cursor.as_ref(), limits, &mut inventory)
        .await
        .unwrap()
        .page;
    let [DocChange::AccessChanged { item }] = acl.changes.as_slice() else {
        panic!("expected one complete access change");
    };
    assert!(item.read_principals.is_empty());
    assert_ne!(first_item(&first).version, item.version);
    let encoded = acl.next_cursor.as_ref().unwrap().as_str();
    assert!(
        !encoded.contains("reader-one")
            && !encoded.contains("report.txt")
            && !encoded.contains(DOC)
    );
    assert!(!acl.more);
    inventory.apply(&acl);
    let reopened = source(&fake, false, true);
    let follow_up = reopened
        .list_page(acl.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap()
        .page;
    assert!(follow_up.changes.is_empty());
    assert!(!follow_up.more);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn native_exports_record_the_office_format_and_enforce_the_vendor_limit() {
    for (native, target, byte_count) in [
        ("document", "wordprocessingml.document", 32),
        ("spreadsheet", "spreadsheetml.sheet", 128),
        ("presentation", "presentationml.presentation", 10_485_760),
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        let file = native_file(native, "1");
        s.direct_document(file.clone(), vec![]);
        s.metadata(DOC, file.clone());
        s.root();
        let target = format!("application/vnd.openxmlformats-officedocument.{target}");
        s.export(
            &target,
            ScriptedResponse::new(StatusCode::OK, vec![b'x'; byte_count]),
        );
        s.metadata(DOC, file);
        s.root();
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let listed = drive
            .list_page_with_provenance(None, LIMITS, &mut AppliedItems::default())
            .await
            .unwrap();
        listed.validate(None, LIMITS.max_items).unwrap();
        let page = listed.listing.page;
        let item = first_item(&page);
        assert_eq!(listed.provenance.len(), 1);
        assert_eq!(
            listed.provenance[&0],
            munarium_matrix_docsource::DocumentProvenance {
                source_item_id: DOC.into(),
                source_version: "1".into(),
                source_media_type: format!("application/vnd.google-apps.{native}"),
                export_media_type: target.clone(),
                exporter_version: drive.connector_version().into(),
                attributes: BTreeMap::new(),
            }
        );
        assert_eq!(item.export_media_type.as_deref(), Some(target.as_str()));
        assert_eq!(item.size, None);
        let limits = DocLimits {
            max_bytes: EXPORT_LIMIT * 2,
            ..LIMITS
        };
        let (fetched, provenance) = drive.fetch_with_provenance(item, limits).await.unwrap();
        fetched.validate(item, limits.max_bytes).unwrap();
        assert_eq!(fetched.bytes.len(), byte_count);
        assert!(fetched.bytes.iter().all(|byte| *byte == b'x'));
        assert_eq!(
            provenance.unwrap(),
            DriveExportProvenance {
                file_id: DOC.into(),
                version: "1".into(),
                source_media_type: format!("application/vnd.google-apps.{native}"),
                media_type: target,
            }
        );
        assert!(drive.capabilities().native_export);
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
async fn trait_fetch_records_verified_native_export_provenance() {
    const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let file = native_file("document", "4");
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file.clone());
    s.root();
    s.export(
        DOCX,
        ScriptedResponse::new(StatusCode::OK, FIRST.as_bytes()),
    );
    s.metadata(DOC, file);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    let trace = TraceOutput::default();
    let fetched = (&drive as &dyn DocumentSource)
        .fetch(first_item(&page), LIMITS)
        .with_subscriber(trace.subscriber())
        .await
        .unwrap();
    assert_eq!(fetched.bytes, FIRST.as_bytes());
    let events = trace.fields();
    let event = events
        .iter()
        .find(|event| event["message"] == "Verified Drive native export")
        .unwrap();
    assert_eq!(event["source_item_id"], DOC);
    assert_eq!(event["source_version"], "4");
    assert_eq!(
        event["source_media_type"],
        "application/vnd.google-apps.document"
    );
    assert_eq!(event["export_media_type"], DOCX);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn worker_listing_attributes_native_moves_and_access_changes_by_event_index() {
    let binary_id = "binary-file";
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let native = native_file("document", "4");
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![
            file(binary_id, "other.txt", ROOT, "1", FIRST),
            native.clone(),
        ],
    );
    s.root();
    s.permissions(binary_id, vec![]);
    s.root();
    let grant = json!({
        "id":"reader", "type":"user", "role":"reader", "emailAddress":"reader@example.com"
    });
    s.permissions(DOC, vec![grant.clone()]);
    let mut renamed = native;
    renamed["name"] = json!("Renamed");
    let native_change = json!({"changeType":"file","fileId":DOC,"file":renamed});
    s.change(
        "change-1",
        FEED_NEXT,
        true,
        vec![
            json!({"changeType":"file","fileId":binary_id,"removed":true}),
            native_change.clone(),
        ],
    );
    s.root();
    s.permissions(DOC, vec![grant]);
    s.change(FEED_NEXT, "change-2", false, vec![native_change]);
    s.root();
    s.permissions(DOC, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let mut inventory = AppliedItems::default();
    let baseline = drive
        .list_sync_page(None, LIMITS, &mut inventory)
        .await
        .unwrap();
    assert_eq!(
        baseline
            .listing
            .provenance
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        [1]
    );
    let expected = &baseline.listing.provenance[&1];
    let baseline = &baseline.listing.listing.page;
    inventory.apply(baseline);
    let moved = drive
        .list_sync_page(baseline.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    let page = &moved.listing.listing.page;
    assert!(matches!(
        page.changes.as_slice(),
        [DocChange::Delete { id, .. }, DocChange::Moved { item, .. }]
            if id == binary_id && item.id == DOC
    ));
    assert_eq!(
        moved.listing.provenance,
        BTreeMap::from([(1, expected.clone())])
    );
    inventory.apply(page);
    let access = drive
        .list_sync_page(page.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap();
    assert!(matches!(
        access.listing.listing.page.changes.as_slice(),
        [DocChange::AccessChanged { item }] if item.id == DOC && item.read_principals.is_empty()
    ));
    assert_eq!(
        access.listing.provenance,
        BTreeMap::from([(0, expected.clone())])
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn native_files_with_oversized_provenance_leave_other_observations_in_the_pass() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut oversized = native_file("document", "4");
    oversized["id"] = json!("oversized-provenance");
    oversized["headRevisionId"] = json!("r".repeat(256));
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![oversized, native_file("spreadsheet", "5")],
    );
    s.root();
    s.root();
    s.permissions(DOC, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let listed = drive
        .list_sync_page(None, LIMITS, &mut AppliedItems::default())
        .await
        .unwrap();
    let listing = &listed.listing.listing;
    assert!(listing.enumeration.as_ref().unwrap().complete);
    assert_eq!(first_item(&listing.page).id, DOC);
    assert_eq!(listed.listing.provenance[&0].source_version, "5");
    assert_eq!(
        listing.page.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some("oversized-provenance".into()),
            reason: DocError::TooLarge,
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn worker_listing_skips_secret_shaped_native_provenance() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let id = "sk-fictional-drive-file";
    let mut unsafe_native = native_file("document", "4");
    unsafe_native["id"] = json!(id);
    unsafe_native["name"] = json!("supplement");
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![native_file("spreadsheet", "5"), unsafe_native],
    );
    s.root();
    s.permissions(DOC, vec![]);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let listed = drive
        .list_sync_page(None, LIMITS, &mut AppliedItems::default())
        .await
        .unwrap();
    listed.validate(None, LIMITS.max_items).unwrap();
    let listing = &listed.listing.listing;
    assert!(listing.enumeration.as_ref().unwrap().complete && !listing.page.more);
    let [DocChange::Upsert { item }] = listing.page.changes.as_slice() else {
        panic!("expected one valid native item");
    };
    assert_eq!(item.id, DOC);
    assert_eq!(listed.listing.provenance.len(), 1);
    assert_eq!(listed.listing.provenance[&0].source_item_id, DOC);
    assert_eq!(
        listing.page.skipped,
        [munarium_matrix_docsource::DocSkip {
            id: Some(id.into()),
            reason: DocError::Invalid,
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn native_exports_refuse_secret_shaped_provenance_before_export() {
    let mut s = Script::default();
    s.token(MARKER);
    let id = "sk-fictional-drive-file";
    let mut file = native_file("document", "4");
    file["id"] = json!(id);
    s.metadata(id, file.clone());
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let path = LogicalPath::new(file["name"].as_str().unwrap()).unwrap();
    let file: File = serde_json::from_value(file).unwrap();
    assert_eq!(drive.make_ref(&file, path.clone()), Err(DocError::Invalid));

    let item = DocumentRef {
        id: id.into(),
        scope: drive.scope.clone(),
        path,
        version: "4".into(),
        size: None,
        media_type: file.mime_type.clone(),
        modified_at: file.modified_time.unwrap(),
        read_principals: Vec::new(),
        export_media_type: export_type(&file.mime_type).unwrap().map(str::to_owned),
    };
    assert_eq!(drive.fetch(&item, LIMITS).await, Err(DocError::Invalid));
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn native_export_refuses_oversize_and_versions_that_move() {
    const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    for (response, version_after, expected) in [
        (
            error(StatusCode::FORBIDDEN, "exportSizeLimitExceeded"),
            None,
            DocError::TooLarge,
        ),
        (
            ScriptedResponse::new(StatusCode::OK, vec![b'x'; 10_485_761]),
            None,
            DocError::TooLarge,
        ),
        (
            error(StatusCode::PRECONDITION_FAILED, "conditionNotMet"),
            None,
            DocError::Invalid,
        ),
        (content(DOCX, FIRST), Some("2"), DocError::VersionChanged),
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        let file = native_file("document", "1");
        s.direct_document(file.clone(), vec![]);
        s.metadata(DOC, file);
        s.root();
        s.export(DOCX, response);
        if let Some(version) = version_after {
            s.metadata(DOC, native_file("document", version));
        }
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let page = drive.list_changes(None, LIMITS).await.unwrap();
        let limits = DocLimits {
            max_bytes: 2 * EXPORT_LIMIT,
            ..LIMITS
        };
        assert_eq!(drive.fetch(first_item(&page), limits).await, Err(expected));
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
async fn native_files_with_known_oversize_are_skipped_before_export() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let file = native_file("spreadsheet", "1");
    let mut large = file.clone();
    large["size"] = json!("10485761");
    large["id"] = json!("large-file");
    s.root();
    s.snapshot(ROOT, None, None, vec![large.clone(), file]);
    s.root();
    s.root();
    s.permissions(DOC, vec![]);
    large["id"] = json!(DOC);
    s.metadata(DOC, large);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        page.skipped,
        vec![munarium_matrix_docsource::DocSkip {
            id: Some("large-file".into()),
            reason: DocError::TooLarge
        }]
    );
    assert_eq!(
        drive.fetch(first_item(&page), LIMITS).await,
        Err(DocError::TooLarge)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn native_export_checks_an_available_revision_before_downloading() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut file = native_file("document", "1");
    file["headRevisionId"] = json!("revision.one");
    s.direct_document(file.clone(), vec![]);
    file["headRevisionId"] = json!("revision.two");
    s.metadata(DOC, file);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        drive.fetch(first_item(&page), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn binary_download_survives_metadata_only_versions() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut file = report(ROOT, "1", FIRST);
    file["headRevisionId"] = json!("opaque.revision/one");
    s.direct_document(file.clone(), vec![]);
    file["version"] = json!("2");
    s.metadata(DOC, file.clone());
    s.root();
    s.media(FIRST);
    file["version"] = json!("3");
    s.metadata(DOC, file);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    let item = first_item(&page);
    let fetched = drive.fetch(item, LIMITS).await.unwrap();
    assert_eq!(fetched.version, item.version);
    assert_eq!(fetched.bytes, FIRST.as_bytes());
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn retries_google_rate_limit_reasons_with_exponential_backoff() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_token(ScriptedResponse::new(
        StatusCode::FORBIDDEN,
        json!({
            "error":{"code":403,"errors":[{},{"reason":"rateLimitExceeded"}]}
        })
        .to_string(),
    ));
    s.start_token(error(StatusCode::FORBIDDEN, "userRateLimitExceeded"));
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(first_item(&page).id, DOC);
    let records = assert_requests(&fake, &s.requests);
    assert!(
        records[3]
            .received_at
            .duration_since(records[2].received_at)
            >= Duration::from_secs(1)
    );
    assert!(
        records[4]
            .received_at
            .duration_since(records[3].received_at)
            >= Duration::from_secs(2)
    );
}

#[tokio::test]
async fn retries_the_documented_server_statuses_and_respects_retry_after() {
    for status in [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        let mut response = error(status, "backendError");
        let delay = if status == StatusCode::SERVICE_UNAVAILABLE {
            response
                .headers
                .insert(RETRY_AFTER, HeaderValue::from_static("2"));
            Duration::from_secs(2)
        } else {
            Duration::from_secs(1)
        };
        s.start_token(response);
        s.start_position();
        s.direct_document(report(ROOT, "1", FIRST), vec![]);
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        assert_eq!(
            first_item(&drive.list_changes(None, LIMITS).await.unwrap()).id,
            DOC
        );
        let requests = assert_requests(&fake, &s.requests);
        assert!(
            requests[3]
                .received_at
                .duration_since(requests[2].received_at)
                >= delay
        );
    }
    let mut s = Script::default();
    s.token(MARKER);
    let mut response = error(StatusCode::TOO_MANY_REQUESTS, "rateLimitExceeded");
    let then = std::time::SystemTime::now() + Duration::from_secs(60);
    response
        .headers
        .insert(RETRY_AFTER, httpdate::fmt_http_date(then).parse().unwrap());
    s.start_token(response);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert!(matches!(drive.list_changes(None, LIMITS).await,
        Err(DocError::Throttled { retry_after }) if retry_after > LIMITS.timeout));
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn token_identity_mismatch_and_blocked_oauth_egress_fail_before_drive_reads() {
    let mut s = Script::default();
    s.token_with_identity(MARKER, "different-user");
    let fake = FakeHttp::start(s.responses).await;
    let mut drive = source(&fake, false, true);
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
    drive.config.auth = DriveAuth::ServiceAccount {
        client_email: "service@example.com".into(),
        private_key_ref: MARKER.into(),
        delegated_subject: None,
    };
    drive.endpoints.oauth = Url::parse("https://example.com/token").unwrap();
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
    assert!(!format!("{drive:?} {:?}", drive.config.auth).contains(MARKER));
}

#[tokio::test]
async fn metadata_uses_the_ipv4_fallback_when_the_primary_connection_fails() {
    let mut s = Script::default();
    s.token(MARKER);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let mut drive = source(&fake, false, true);
    drive.endpoints.metadata = Url::parse(&format!("http://127.0.0.1:0{TOKEN_PATH}")).unwrap();
    drive.probe().await.unwrap();
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn refreshes_a_cached_token_before_the_final_minute() {
    let mut s = Script::default();
    s.token(MARKER);
    s.responses[0] = ScriptedResponse::json(json!({
        "access_token":MARKER,"expires_in":59,"token_type":"Bearer"
    }));
    s.root();
    s.token("fictional-refreshed-token");
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    drive.probe().await.unwrap();
    drive.list_changes(None, LIMITS).await.unwrap();
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn gke_and_cloud_run_exchange_metadata_tokens_for_the_requested_drive_scope() {
    for cloud_run in [false, true] {
        let mut s = Script::default();
        s.push(TOKEN_PATH, &[], metadata_token("fictional-platform-token"));
        s.iam_token("fictional-platform-token", MARKER);
        s.about(MARKER, IDENTITY);
        s.root();
        let fake = FakeHttp::start(s.responses).await;
        let mut drive = source(&fake, false, true);
        let unused = Url::parse("https://example.com/token").unwrap();
        drive.config.auth = if cloud_run {
            drive.endpoints.metadata = unused;
            DriveAuth::CloudRunMetadata {
                service_account: READER_ACCOUNT.into(),
            }
        } else {
            drive.endpoints.cloud_run_metadata = unused;
            DriveAuth::GkeMetadata {
                service_account: READER_ACCOUNT.into(),
            }
        };
        drive.config.access = DriveAccess::MetadataOnly;
        let posture = drive.probe().await.unwrap();
        assert!(posture.read_only_proven);
        assert_eq!(
            posture.granted_scopes,
            vec![DriveAccess::MetadataOnly.scope()]
        );
        let records = assert_requests(&fake, &s.requests);
        assert_eq!(
            serde_json::from_slice::<Value>(&records[1].body).unwrap(),
            json!({"scope":[DriveAccess::MetadataOnly.scope()]})
        );
        let item = drive
            .make_ref(
                &serde_json::from_value(report(ROOT, "1", FIRST)).unwrap(),
                LogicalPath::new("report.txt").unwrap(),
            )
            .unwrap();
        assert_eq!(drive.fetch(&item, LIMITS).await, Err(DocError::Denied));
        assert_requests(&fake, &s.requests);
    }
}

async fn projected_token_file() -> (tempfile::TempDir, std::path::PathBuf) {
    tokio::task::spawn_blocking(|| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::tempdir_in(root).unwrap();
        let path = directory.path().join("token");
        std::fs::write(&path, "fictional.jwt.initial\n").unwrap();
        (directory, path)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn workload_identity_rereads_the_projected_token_on_refresh() {
    let mut s = Script::default();
    for (i, federated, drive_token) in [
        (0, "fictional-sts-first", MARKER),
        (1, "fictional-sts-second", "fictional-drive-second"),
    ] {
        s.bearer = None;
        s.post("/v1/token", ScriptedResponse::json(json!({
            "access_token":federated,"issued_token_type":"urn:ietf:params:oauth:token-type:access_token",
            "token_type":"Bearer","expires_in":3600
        })));
        s.iam_token(federated, drive_token);
        s.about(drive_token, IDENTITY);
        if i == 0 {
            s.root();
            s.start_token(error(StatusCode::UNAUTHORIZED, "authError"));
        }
    }
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let mut drive = source(&fake, false, true);
    let (directory, path) = projected_token_file().await;
    drive.config.auth = DriveAuth::WorkloadIdentity {
        audience: FEDERATED_AUDIENCE.into(),
        subject_token_ref: format!("file:{}", path.display()),
        service_account: READER_ACCOUNT.into(),
    };
    drive.probe().await.unwrap();
    tokio::task::spawn_blocking(move || std::fs::write(path, "fictional.jwt.rotated\n").unwrap())
        .await
        .unwrap();
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(first_item(&page).id, DOC);
    let records = assert_requests(&fake, &s.requests);
    for (index, subject) in [(0, "fictional.jwt.initial"), (5, "fictional.jwt.rotated")] {
        assert_eq!(
            serde_json::from_slice::<Value>(&records[index].body).unwrap(),
            json!({
                "grantType":"urn:ietf:params:oauth:grant-type:token-exchange",
                "audience":FEDERATED_AUDIENCE,
                "scope":"https://www.googleapis.com/auth/iam",
                "requestedTokenType":"urn:ietf:params:oauth:token-type:access_token",
                "subjectToken":subject,"subjectTokenType":"urn:ietf:params:oauth:token-type:jwt"
            })
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&records[index + 1].body).unwrap(),
            json!({"scope":[DriveAccess::Content.scope()]})
        );
    }
    tokio::task::spawn_blocking(move || directory.close().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn every_token_endpoint_requires_its_host_to_be_allowed() {
    let fake = FakeHttp::start([]).await;
    let blocked = Url::parse("https://example.com/token").unwrap();
    for blocked_endpoint in ["oauth", "compute", "gke", "run", "iam", "sts"] {
        let mut drive = source(&fake, false, true);
        let account = READER_ACCOUNT.to_owned();
        drive.config.auth = match blocked_endpoint {
            "oauth" => {
                drive.endpoints.oauth = blocked.clone();
                DriveAuth::ServiceAccount {
                    client_email: account,
                    private_key_ref: MARKER.into(),
                    delegated_subject: None,
                }
            }
            "compute" => {
                drive.endpoints.metadata = blocked.clone();
                DriveAuth::ComputeMetadata
            }
            "gke" => {
                drive.endpoints.metadata = blocked.clone();
                DriveAuth::GkeMetadata {
                    service_account: account,
                }
            }
            "run" => {
                drive.endpoints.cloud_run_metadata = blocked.clone();
                DriveAuth::CloudRunMetadata {
                    service_account: account,
                }
            }
            "iam" => {
                drive.endpoints.iam = blocked.clone();
                DriveAuth::GkeMetadata {
                    service_account: account,
                }
            }
            "sts" => {
                drive.endpoints.sts = blocked.clone();
                DriveAuth::WorkloadIdentity {
                    audience: FEDERATED_AUDIENCE.into(),
                    subject_token_ref: MARKER.into(),
                    service_account: account,
                }
            }
            _ => unreachable!(),
        };
        assert_eq!(
            drive.probe().await,
            Err(DocError::OutOfScope),
            "{blocked_endpoint}"
        );
    }
    assert!(fake.requests().is_empty());
    let production = Endpoints::google();
    for (url, host) in [
        (&production.metadata, crate::http::METADATA_HOST),
        (&production.metadata_fallback, crate::http::METADATA_IP),
        (&production.cloud_run_metadata, crate::http::METADATA_HOST),
    ] {
        let allowed = Http::new(vec![host.into()]).unwrap();
        assert_eq!(allowed.check(url, true), Ok(()));
        assert_eq!(allowed.check(url, false), Err(DocError::OutOfScope));
        assert_eq!(
            Http::new(vec![]).unwrap().check(url, true),
            Err(DocError::OutOfScope)
        );
    }
}

#[tokio::test]
async fn refuses_unproved_token_responses_and_missing_secrets() {
    let missing_kind = ScriptedResponse::json(json!({
        "access_token":MARKER,"expires_in":3600
    }));
    let mut zero_lifetime = ScriptedResponse::json(json!({
        "access_token":MARKER,"expires_in":0,"token_type":"Bearer"
    }));
    zero_lifetime
        .headers
        .insert("Metadata-Flavor", HeaderValue::from_static("Google"));
    for response in [
        missing_kind,
        zero_lifetime,
        error(StatusCode::BAD_REQUEST, "invalid_request"),
    ] {
        let fake = FakeHttp::start([response]).await;
        let drive = source(&fake, false, true);
        assert_eq!(drive.probe().await, Err(DocError::Denied));
        assert_eq!(fake.requests().len(), 1);
    }
    let fake = FakeHttp::start([]).await;
    let mut drive = source(&fake, false, true);
    drive.config.auth = DriveAuth::ServiceAccount {
        client_email: READER_ACCOUNT.into(),
        private_key_ref: format!("file:{MARKER}/missing.pem"),
        delegated_subject: None,
    };
    let error = drive.probe().await.unwrap_err();
    assert_eq!(error, DocError::Denied);
    assert!(!format!("{error:?} {error} {:?}", drive.config.auth).contains(MARKER));
    drive.config.auth = DriveAuth::WorkloadIdentity {
        audience: "https://example.com/not-a-provider".into(),
        subject_token_ref: MARKER.into(),
        service_account: READER_ACCOUNT.into(),
    };
    assert_eq!(drive.probe().await, Err(DocError::Invalid));
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn rejected_or_ambiguous_positions_do_not_advance_the_cursor() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    s.change("change-1", "change-1", true, vec![]);
    s.feed_response("change-1", error(StatusCode::BAD_REQUEST, "invalid"));
    s.change(
        "change-1",
        "change-2",
        false,
        vec![json!({
            "changeType":"file","fileId":DOC,"removed":false,
            "file":report(ROOT,"2",SECOND),
        })],
    );
    s.root();
    s.permission_page(DOC, None, Some("acl-stalled"), vec![]);
    s.permission_page(DOC, Some("acl-stalled"), Some("acl-stalled"), vec![]);
    s.change(
        "change-1",
        "change-2",
        false,
        vec![entry(report(ROOT, "2", SECOND))],
    );
    s.root();
    s.permissions(DOC, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive
            .list_changes(Some(&Cursor::new("invalid cursor")), LIMITS)
            .await,
        Err(DocError::Invalid)
    );
    assert_eq!(
        drive
            .list_changes(Some(&Cursor::new("x".repeat(MAX_CURSOR_BYTES + 1))), LIMITS)
            .await,
        Err(DocError::TooLarge)
    );
    assert_eq!(
        drive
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
    for cursor in [
        json!({"format":1,"scope":drive.scope,"feed":"change-1","phase":"Feed"}),
        json!({"format":5,"scope":drive.scope,"feed":"change-1","phase":"Feed","items":{}}),
    ] {
        assert_eq!(
            drive
                .list_changes(Some(&Cursor::new(cursor.to_string())), LIMITS)
                .await,
            Err(DocError::Invalid)
        );
    }
    let first = drive.list_changes(None, LIMITS).await.unwrap();
    for _ in 0..3 {
        assert_eq!(
            drive.list_changes(first.next_cursor.as_ref(), LIMITS).await,
            Err(DocError::Invalid)
        );
    }
    let next = drive
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_ne!(first_item(&first).version, first_item(&next).version);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn refuses_an_outgoing_cursor_over_the_byte_limit() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_token(ScriptedResponse::json(json!({
        "startPageToken": "x".repeat(MAX_CURSOR_BYTES)
    })));
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive.capabilities().change_detection,
        ChangeDetection::FullEnumeration
    );
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::TooLarge)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn incomplete_snapshot_refuses_the_page() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    *s.responses.last_mut().unwrap() = ScriptedResponse::json(json!({"incompleteSearch":true}));
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::Unavailable)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn sparse_or_malformed_records_keep_other_files_changes_and_permissions() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut first = report(ROOT, "1", FIRST);
    first.as_object_mut().unwrap().remove("trashed");
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![
            json!({"id":"bad-date","modifiedTime":"invalid time","parents":[ROOT]}),
            json!({"name":"missing file ID"}),
            file(
                "other-file",
                "off-scope.txt",
                "different-parent",
                "1",
                FIRST,
            ),
            first.clone(),
        ],
    );
    s.root();
    s.permissions(DOC, vec![grant("valid-user", "user")]);
    first.as_object_mut().unwrap().remove("parents");
    let valid = file("next-file", "next.txt", ROOT, "2", SECOND);
    s.change("change-1", "change-2", false, vec![
        entry(first),
        json!({"changeType":"file","fileId":"missing-resource"}),
        json!({"changeType":"file","fileId":"malformed-resource","file":{"id":"malformed-resource","parents":4}}),
        entry(valid),
    ]);
    s.root();
    s.permissions("next-file", vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let mut inventory = AppliedItems::default();
    let drive = source(&fake, false, true);
    let baseline = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(baseline.skipped.len(), 3);
    assert!(baseline
        .skipped
        .iter()
        .any(|skip| skip.reason == DocError::OutOfScope && skip.id.is_none()));
    let item = first_item(&baseline);
    assert_eq!(item.read_principals.len(), 1);
    assert_eq!(item.read_principals[0].id, "valid-user");
    inventory.apply(&baseline);
    let page = drive
        .list_page(baseline.next_cursor.as_ref(), LIMITS, &mut inventory)
        .await
        .unwrap()
        .page;
    assert_eq!(page.skipped.len(), 3);
    assert!(page
        .skipped
        .iter()
        .any(|skip| skip.id.as_deref() == Some(DOC)));
    assert_eq!(page.changes.len(), 1);
    assert_eq!(first_item(&page).id, "next-file");
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn verifies_a_blob_without_content_type_or_optional_download_capability() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut file = report(ROOT, "1", FIRST);
    file["capabilities"] = json!({});
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file.clone());
    s.root();
    s.media(FIRST);
    *s.responses.last_mut().unwrap() = ScriptedResponse::new(StatusCode::OK, FIRST);
    s.metadata(DOC, file);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let initial = drive.list_changes(None, LIMITS).await.unwrap();
    let fetched = drive.fetch(first_item(&initial), LIMITS).await.unwrap();
    assert_eq!(fetched.bytes, FIRST.as_bytes());
    assert_eq!(fetched.media_type, TEXT);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn fetch_refuses_download_restrictions_media_mismatch_and_post_read_revision_changes() {
    for (bad_media, denied, expected) in [
        (false, true, DocError::Denied),
        (true, false, DocError::UnsupportedMedia),
        (false, false, DocError::VersionChanged),
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        let listed = report(ROOT, "1", FIRST);
        s.direct_document(listed.clone(), vec![]);
        let mut before = listed;
        before["capabilities"]["canDownload"] = json!(!denied);
        if bad_media {
            before["mimeType"] = json!("text/html");
        }
        s.metadata(DOC, before);
        s.root();
        if !denied && !bad_media {
            s.media(FIRST);
            s.metadata(DOC, report(ROOT, "2", SECOND));
        }
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let page = drive.list_changes(None, LIMITS).await.unwrap();
        assert_eq!(drive.fetch(first_item(&page), LIMITS).await, Err(expected));
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
async fn service_account_posts_a_signed_assertion_with_optional_delegation() {
    use rand::{rngs::StdRng, SeedableRng};
    use rsa::{
        pkcs1::EncodeRsaPublicKey,
        pkcs8::{EncodePrivateKey, LineEnding},
        RsaPrivateKey,
    };

    let (directory, path, public) = tokio::task::spawn_blocking(|| {
        // Deterministic local fixture material with no external account.
        let mut rng = StdRng::from_seed([42; 32]);
        let private = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let public = private
            .to_public_key()
            .to_pkcs1_der()
            .unwrap()
            .as_bytes()
            .to_vec();
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&target).unwrap();
        let directory = tempfile::tempdir_in(target).unwrap();
        let path = directory.path().join("fixture");
        let pem = private.to_pkcs8_pem(LineEnding::LF).unwrap();
        std::fs::write(&path, pem.as_bytes()).unwrap();
        (directory, path, public)
    })
    .await
    .unwrap();
    for subject in [None, Some("delegated@example.com")] {
        let mut s = Script::default();
        s.push(
            "/token",
            &[],
            ScriptedResponse::json(json!({
                "access_token":MARKER,"expires_in":3600,"token_type":"Bearer"
            })),
        );
        s.requests.last_mut().unwrap().method = Method::POST;
        s.bearer = Some(MARKER);
        s.push(
            "/drive/v3/about",
            &[("fields", "user(permissionId)")],
            ScriptedResponse::json(json!({"user":{"permissionId":IDENTITY}})),
        );
        s.root();
        let fake = FakeHttp::start(s.responses).await;
        let mut drive = source(&fake, false, true);
        drive.config.auth = DriveAuth::ServiceAccount {
            client_email: "service@example.com".into(),
            private_key_ref: format!("file:{}", path.display()),
            delegated_subject: subject.map(str::to_owned),
        };
        drive.probe().await.unwrap();
        let records = assert_requests(&fake, &s.requests);
        let form: BTreeMap<_, _> = url_form(&records[0].body).collect();
        assert_eq!(
            form["grant_type"],
            "urn:ietf:params:oauth:grant-type:jwt-bearer"
        );
        let (input, signature) = form["assertion"].rsplit_once('.').unwrap();
        let (header, claims) = input.split_once('.').unwrap();
        let decode = |value| {
            serde_json::from_slice::<Value>(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(value)
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(decode(header), json!({"alg":"RS256","typ":"JWT"}));
        let claims = decode(claims);
        assert_eq!(claims["scope"], DriveAccess::Content.scope());
        assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(claims["iss"], "service@example.com");
        assert_eq!(claims.get("sub").and_then(Value::as_str), subject);
        assert_eq!(
            claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
            3600
        );
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature)
            .unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            &public,
        )
        .verify(input.as_bytes(), &signature)
        .unwrap();
    }
    tokio::task::spawn_blocking(move || directory.close().unwrap())
        .await
        .unwrap();
}

fn url_form(body: &[u8]) -> impl Iterator<Item = (String, String)> {
    let mut url = Url::parse("http://example.com/").unwrap();
    url.set_query(Some(std::str::from_utf8(body).unwrap()));
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect::<Vec<_>>()
        .into_iter()
}
