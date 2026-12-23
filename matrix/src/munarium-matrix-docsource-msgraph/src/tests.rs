// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use munarium_matrix_docsource::{
    principal_digest,
    testkit::{assert_conformance, ConnectorFixture, FakeHttp, Scenario, ScriptedResponse},
    DocChange, PrincipalKind, MAX_CURSOR_BYTES,
};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

use super::*;

const TENANT: Uuid = Uuid::from_u128(1);
const CLIENT: Uuid = Uuid::from_u128(2);
const DELTA: &str = "/v1.0/drives/drive/root/delta";
const CHILDREN: &str = "/v1.0/drives/drive/items/parent/children";
const SITE: &str = "contoso.sharepoint.com,00000000-0000-0000-0000-000000000003,00000000-0000-0000-0000-000000000004";
const IMDS: &str = "/metadata/identity/oauth2/token";
const MARKER: &str = "fictional-sensitive-marker";
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 1024 * 1024,
    timeout: Duration::from_secs(10),
};

fn drive_scope() -> Scope {
    Scope::Drive {
        drive_id: "drive".into(),
        folder_id: None,
    }
}

fn open(
    fake: &FakeHttp,
    kind: Kind,
    scope: Scope,
    auth: Auth,
    allow_hosts: Vec<String>,
) -> GraphSource {
    open_with_retry(
        fake,
        kind,
        scope,
        auth,
        allow_hosts,
        RetryPolicy {
            max_retries: 1,
            initial_backoff: Duration::ZERO,
            max_backoff: Duration::from_secs(4),
        },
    )
}

fn open_with_retry(
    fake: &FakeHttp,
    kind: Kind,
    scope: Scope,
    auth: Auth,
    allow_hosts: Vec<String>,
    retry: RetryPolicy,
) -> GraphSource {
    GraphSource::open(
        Config {
            kind,
            tenant_id: TENANT,
            scope,
            auth,
            allow_hosts,
        },
        Endpoints {
            graph: fake.base_url.clone(),
            authority: fake.base_url.clone(),
            imds: fake.base_url.join(IMDS).unwrap(),
            hosted: HostedIdentitySource::Fixture {
                endpoint: None,
                header: None,
            },
        },
        retry,
    )
    .unwrap()
}

fn managed(fake: &FakeHttp, scope: Scope) -> GraphSource {
    let kind = if matches!(scope, Scope::Site { .. }) {
        Kind::SharePoint
    } else {
        Kind::OneDrive
    };
    open(
        fake,
        kind,
        scope,
        Auth::ManagedIdentity {
            client_id: Some(CLIENT),
        },
        vec!["127.0.0.1".into()],
    )
}

fn jwt(tenant: Uuid, marker: &str) -> String {
    format!(
        "{}.{}.{marker}",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#),
        URL_SAFE_NO_PAD.encode(json!({"tid": tenant}).to_string())
    )
}

fn feed(id: &str) -> Value {
    json!({"id": id, "file": {}})
}

fn tagged(id: &str, parent: &str, name: &str, tag: &str) -> Value {
    json!({"id": id, "name": name, "eTag": tag, "cTag": format!("\"content-{id}\""),
        "size": 3, "lastModifiedDateTime": "2026-12-03T10:00:00Z", "file": { "mimeType": "text/plain" },
        "parentReference": {"driveId": "drive", "id": parent} })
}

fn folder(id: &str, name: &str, parent: Option<&str>) -> Value {
    let mut value = json!({"id": id, "name": name, "folder": {"childCount": 1},
        "parentReference": {"driveId": "drive", "id": parent}});
    if parent.is_none() {
        value["root"] = json!({});
    }
    value
}

fn grant(id: &str) -> Value {
    json!({"id": id, "roles": ["read"], "grantedToV2": {"user": {"id": id}}})
}

fn error(status: StatusCode, code: &str) -> ScriptedResponse {
    let mut response = ScriptedResponse::json(json!({"error": {"code": code, "message": MARKER,
        "innerError": {"request-id": "00000000-0000-0000-0000-000000000011", "date": "2026-12-03T10:00:00Z"}}}));
    response.status = status;
    response
}

fn with_header(
    mut response: ScriptedResponse,
    name: &'static str,
    value: &str,
) -> ScriptedResponse {
    response.headers.insert(name, value.parse().unwrap());
    response
}

struct Expected {
    path: String,
    auth: Option<String>,
}

struct Script {
    fake: FakeHttp,
    expected: Vec<Expected>,
    token: String,
}

impl Script {
    async fn start() -> Self {
        Self {
            fake: FakeHttp::start([]).await,
            expected: Vec::new(),
            token: String::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        self.fake.base_url.join(path).unwrap().into()
    }

    fn source(&self) -> GraphSource {
        managed(&self.fake, drive_scope())
    }

    fn response(&mut self, path: &str, auth: Option<String>, response: ScriptedResponse) {
        self.expected.push(Expected {
            path: path.into(),
            auth,
        });
        self.fake.push(response);
    }

    fn token(&mut self, marker: &str) {
        self.token_for(TENANT, marker);
    }

    fn token_for(&mut self, tenant: Uuid, marker: &str) {
        self.token_value(&jwt(tenant, marker));
    }

    fn token_value(&mut self, token: &str) {
        self.token = token.to_owned();
        self.response(
            IMDS,
            None,
            ScriptedResponse::json(json!({"access_token": self.token, "token_type": "Bearer",
            "expires_in": "3600", "resource": "https://graph.microsoft.com/"})),
        );
    }

    fn graph(&mut self, path: &str, response: ScriptedResponse) {
        self.response(path, Some(format!("Bearer {}", self.token)), response);
    }

    fn json(&mut self, path: &str, value: Value) {
        self.graph(path, ScriptedResponse::json(value));
    }

    fn page(&mut self, request: &str, values: Vec<Value>, next: &str, more: bool) {
        let key = if more {
            "@odata.nextLink"
        } else {
            "@odata.deltaLink"
        };
        self.json(request, json!({"value": values, key: self.url(next)}));
    }

    fn item(&mut self, value: Value) {
        let id = value["id"].as_str().unwrap();
        let drive = value["parentReference"]["driveId"].as_str().unwrap();
        self.json(&format!("/v1.0/drives/{drive}/items/{id}"), value);
    }

    fn acl(&mut self, id: &str, grants: Vec<Value>) {
        self.json(
            &format!("/v1.0/drives/drive/items/{id}/permissions"),
            json!({"value": grants}),
        );
    }

    fn report(&mut self, id: &str, grants: Vec<Value>) {
        self.item(tagged(id, "root-id", "report.txt", "\"first\""));
        self.item(folder("root-id", "root", None));
        self.acl(id, grants);
    }

    fn first(&mut self, id: &str, grants: Vec<Value>) {
        self.page(DELTA, vec![feed(id)], &format!("{DELTA}?token=poll"), false);
        self.report(id, grants);
    }

    fn content(
        &mut self,
        metadata: Value,
        version: Option<&str>,
        mime: &str,
        body: impl Into<axum::body::Body>,
    ) {
        let id = metadata["id"].as_str().unwrap().to_owned();
        self.item(metadata);
        let download = "/download?tempauth=fictional-download-marker";
        self.graph(
            &format!("/v1.0/drives/drive/items/{id}/content"),
            with_header(
                ScriptedResponse::new(StatusCode::FOUND, ""),
                "location",
                &self.url(download),
            ),
        );
        let mut response = with_header(
            ScriptedResponse::new(StatusCode::OK, body),
            "content-type",
            mime,
        );
        if let Some(version) = version {
            response = with_header(response, "etag", version);
        }
        self.response(download, None, response);
    }

    fn verify(&self) {
        assert_eq!(self.fake.remaining(), 0, "script had unused responses");
        let records = self.fake.requests();
        assert_eq!(records.len(), self.expected.len());
        for (call, expected) in records.iter().zip(&self.expected) {
            assert_eq!(call.method, Method::GET);
            assert_eq!(call.headers["user-agent"], http::USER_AGENT);
            let actual = self.fake.base_url.join(&call.path_and_query).unwrap();
            let wanted = self.fake.base_url.join(&expected.path).unwrap();
            assert_eq!(actual.path(), wanted.path());
            let params: BTreeMap<_, _> = actual.query_pairs().into_owned().collect();
            if actual.path() == IMDS {
                assert_eq!(call.headers.get("metadata").unwrap(), "true");
                assert_eq!(params.len(), 3);
                assert_eq!(params["api-version"], "2018-02-01");
                assert_eq!(params["resource"], "https://graph.microsoft.com/");
                assert_eq!(params["client_id"], CLIENT.to_string());
            } else if wanted.query().is_some() {
                assert_eq!(actual.query(), wanted.query());
            } else if actual.path().ends_with("/root/delta") || actual.path().ends_with("/children")
            {
                assert_eq!(params.len(), 2);
                assert_eq!(params["$top"], "100");
                assert_eq!(
                    params["$select"],
                    "id,file,folder,root,deleted,remoteItem,package,eTag,cTag,parentReference,name"
                );
            } else if actual.path().contains("/items/")
                && !actual.path().ends_with("/permissions")
                && !actual.path().ends_with("/content")
            {
                assert_eq!(params.len(), 1);
                assert!(params["$select"].split(',').any(|field| field == "eTag"));
            } else {
                assert!(params.is_empty());
            }
            let authorization = call
                .headers
                .get("authorization")
                .and_then(|header| header.to_str().ok());
            assert!(
                authorization == expected.auth.as_deref(),
                "unexpected authorization at {}",
                actual.path()
            );
            assert!(
                call.headers.get("prefer").is_none(),
                "sharing delta requires FullControl"
            );
            assert!(call.body.is_empty());
        }
    }
}

#[derive(Default)]
struct Fixture {
    script: Option<Script>,
}

#[async_trait]
impl ConnectorFixture for Fixture {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        use Scenario::*;
        let mut s = Script::start().await;
        s.token(if scenario == Redaction {
            MARKER
        } else {
            "initial"
        });
        let poll = format!("{DELTA}?token=poll");
        let next = format!("{DELTA}?$skipToken=next");
        let done = format!("{DELTA}?token=done");
        match scenario {
            Pagination => {
                let final_page = "/v1.0/drives('drive')/root/microsoft.graph.delta(token='final')?$top=100&$select=id,file&vendorHint=opaque";
                s.page(DELTA, vec![feed("a")], &next, true);
                s.report("a", vec![]);
                s.page(&next, vec![feed("b")], final_page, true);
                s.report("b", vec![]);
                s.page(final_page, vec![feed("c")], &poll, false);
                s.report("c", vec![]);
            }
            MidPageFailure => {
                s.page(DELTA, vec![feed("a")], &next, true);
                s.report("a", vec![]);
                for failing in [true, false] {
                    if !failing { s.token("reopened"); }
                    s.page(&next, vec![feed("b"), feed("c")], &done, false);
                    s.report("b", vec![]);
                    s.item(tagged("c", "root-id", "other.txt", "\"first\""));
                    if failing {
                        for _ in 0..2 { s.graph("/v1.0/drives/drive/items/c/permissions", error(StatusCode::INTERNAL_SERVER_ERROR, "generalException")); }
                    } else { s.acl("c", vec![]); }
                }
            }
            Throttled => {
                for delay in ["0", "3"] {
                    s.graph(DELTA, with_header(error(StatusCode::TOO_MANY_REQUESTS, "tooManyRequests"), "retry-after", delay));
                }
            }
            TokenRefresh => {
                s.graph(DELTA, error(StatusCode::UNAUTHORIZED, "InvalidAuthenticationToken"));
                s.token("replacement");
                s.first("a", vec![]);
                s.graph(&poll, error(StatusCode::UNAUTHORIZED, "InvalidAuthenticationToken"));
                s.token("rejected");
                s.graph(&poll, error(StatusCode::UNAUTHORIZED, "InvalidAuthenticationToken"));
            }
            Rename => {
                s.page(DELTA, vec![feed("a")], &poll, false);
                s.item(tagged("a", "parent", "report.txt", "\"first\""));
                s.item(folder("parent", "old", Some("root-id")));
                s.item(folder("root-id", "root", None));
                s.acl("a", vec![]);
                s.page(&poll, vec![json!({"id": "parent", "folder": {"childCount": 1}})], &done, false);
                s.json(CHILDREN, json!({"value": [feed("a")]}));
                s.item(tagged("a", "parent", "report.txt", "\"first\""));
                s.item(folder("parent", "new", Some("root-id")));
                s.item(folder("root-id", "root", None));
                s.acl("a", vec![]);
            }
            VersionRace | Replacement => {
                s.first("a", vec![]);
                let before = tagged("a", "root-id", "report.txt", "\"first\"");
                s.content(before.clone(), None, "text/plain", "one");
                let mut after = before;
                if scenario == VersionRace { after["eTag"] = json!("\"raced\""); }
                s.item(after);
                if scenario == Replacement {
                    s.page(&poll, vec![feed("a")], &done, false);
                    let mut newer = tagged("a", "root-id", "report.txt", "\"second\"");
                    newer["cTag"] = json!("\"new-content\"");
                    s.item(newer.clone());
                    s.item(folder("root-id", "root", None));
                    s.acl("a", vec![]);
                    s.content(newer.clone(), Some("\"new-content\""), "application/octet-stream", "two");
                    s.item(newer);
                }
            }
            Deletion => {
                s.first("a", vec![]);
                s.page(&poll, vec![json!({"id": "a", "deleted": {"state": "deleted"}})], &done, false);
                s.graph("/v1.0/drives/drive/items/a", error(StatusCode::NOT_FOUND, "itemNotFound"));
            }
            AclRemoval => {
                s.first("a", vec![grant("person-a"), grant("person-b")]);
                s.page(&poll, vec![feed("a")], &done, false);
                s.report("a", vec![grant("person-b")]);
            }
            WrongScope | Oversize => s.first("a", vec![]),
            UnsupportedMedia | InvalidPath => {
                s.page(DELTA, vec![feed("a")], &poll, false);
                let mut metadata = tagged("a", "root-id", "report.txt", "\"first\"");
                if scenario == UnsupportedMedia { metadata["package"] = json!({"type": "oneNote"}); }
                else { metadata["name"] = json!("invalid/name.txt"); }
                s.item(metadata);
                s.item(folder("root-id", "root", None));
            }
            WrongHost => s.json(DELTA, json!({"value": [], "@odata.nextLink": format!("https://unapproved.example{next}")})),
            Redaction => s.graph(DELTA, error(StatusCode::FORBIDDEN, "accessDenied")),
        }
        let source = s.source();
        self.script = Some(s);
        Box::new(source)
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        Box::new(self.script.as_ref().unwrap().source())
    }

    fn verify_requests(&self, _scenario: Scenario) {
        self.script.as_ref().unwrap().verify();
    }

    fn redaction_marker(&self) -> &str {
        MARKER
    }
}

#[tokio::test]
async fn document_source_conformance() {
    assert_conformance(&mut Fixture::default()).await;
}

fn upsert(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected an upsert")
    };
    item
}

#[derive(Default)]
struct WorkerState {
    items: BTreeMap<String, KnownDocument>,
    active_pass: Option<String>,
    visits: BTreeSet<String>,
}

#[async_trait]
impl KnownDocumentLookup for WorkerState {
    async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.items.get(id).cloned())
    }

    async fn visited_in_active_pass(&mut self, id: &str) -> Result<bool> {
        Ok(self.active_pass.is_some() && self.visits.contains(id) && self.items.contains_key(id))
    }
}

impl WorkerState {
    async fn list(
        &mut self,
        source: &GraphSource,
        cursor: Option<&Cursor>,
        limits: DocLimits,
    ) -> Result<DocumentListing> {
        Ok(self.sync(source, cursor, limits).await?.listing.listing)
    }

    async fn sync(
        &mut self,
        source: &GraphSource,
        cursor: Option<&Cursor>,
        limits: DocLimits,
    ) -> Result<DocumentSyncPage> {
        self.sync_in_run(source, cursor, limits, &mut false).await
    }

    async fn sync_in_run(
        &mut self,
        source: &GraphSource,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        opened_pass: &mut bool,
    ) -> Result<DocumentSyncPage> {
        let sync = source.list_sync_page(cursor, limits, self).await?;
        sync.validate(cursor, limits.max_items)?;
        if *opened_pass && sync.superseded_pass_id().is_some() {
            return Err(DocError::Invalid);
        }
        let listing = &sync.listing.listing;
        match &listing.enumeration {
            Some(pass) if pass.first => {
                assert_eq!(sync.superseded_pass_id(), self.active_pass.as_deref());
                self.active_pass = Some(pass.id.clone());
                self.visits.clear();
                *opened_pass = true;
            }
            Some(pass) => {
                assert_eq!(sync.superseded_pass_id(), None);
                assert_eq!(self.active_pass.as_deref(), Some(pass.id.as_str()));
            }
            None => {
                assert_eq!(sync.superseded_pass_id(), None);
                assert!(self.active_pass.is_none());
            }
        }
        if let Some(pass) = &listing.enumeration {
            self.visits.extend(pass.seen.iter().cloned());
            self.visits.extend(
                listing
                    .page
                    .skipped
                    .iter()
                    .filter_map(|skip| skip.id.clone()),
            );
        }
        for change in &listing.page.changes {
            match change {
                DocChange::Upsert { item }
                | DocChange::Moved { item, .. }
                | DocChange::AccessChanged { item } => {
                    if listing.enumeration.is_some() {
                        self.visits.insert(item.id.clone());
                    }
                    self.items.insert(
                        item.id.clone(),
                        KnownDocument {
                            path: item.path.clone(),
                            version: item.version.clone(),
                            principal_digest: Some(principal_digest(&item.read_principals)),
                        },
                    );
                }
                DocChange::Delete { id, .. } => {
                    self.items.remove(id);
                }
            }
        }
        if !listing.page.more {
            self.active_pass = None;
            self.visits.clear();
        }
        Ok(sync)
    }
}

#[tokio::test]
async fn expired_delta_waits_for_complete_rescan_before_set_difference() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let restart = "/v1.0/drives/drive/root/microsoft.graph.delta()?$deltatoken=";
    let next = format!("{DELTA}?$skiptoken=resume");
    let done = format!("{DELTA}?(token='new-poll')&$top=100&$select=id,file");
    s.token("initial");
    s.page(
        DELTA,
        vec![feed("0"), feed("a"), feed("c"), feed("d")],
        &poll,
        false,
    );
    s.item(tagged("0", "root-id", "b.txt", "\"first\""));
    s.item(folder("root-id", "root", None));
    s.acl("0", vec![]);
    s.item(tagged("a", "root-id", "report.txt", "\"first\""));
    s.acl("a", vec![]);
    s.item(tagged("c", "root-id", "c.txt", "\"first\""));
    s.acl("c", vec![]);
    s.item(tagged("d", "root-id", "d.txt", "\"first\""));
    s.acl("d", vec![]);
    let mut expired = ScriptedResponse::json(
        json!({"error":{"code":"resyncRequired","innererror":{"code":"resyncApplyDifferences"}}}),
    );
    expired.status = StatusCode::GONE;
    s.graph(&poll, with_header(expired, "location", &s.url(restart)));
    s.page(
        restart,
        vec![
            feed("a"),
            json!({"id":"0","deleted":{"state":"deleted"}}),
            feed("d"),
        ],
        &next,
        true,
    );
    s.report("a", vec![]);
    s.item(tagged("d", "root-id", "d.txt", "\"first\""));
    s.acl("d", vec![]);
    for _ in 0..2 {
        s.graph(
            &next,
            error(StatusCode::SERVICE_UNAVAILABLE, "serviceNotAvailable"),
        );
    }
    s.token("reopen");
    s.page(&next, vec![], &done, false);
    s.page(&done, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let initial = known.list(&source, None, LIMITS).await.unwrap();
    assert!(initial.enumeration.unwrap().complete);
    known.items.get_mut("drive:d").unwrap().principal_digest = None;
    let first = known
        .list(&source, initial.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = first.enumeration.unwrap();
    assert!(pass.first && !pass.complete && first.page.more);
    assert_eq!(pass.seen, ["drive:a"]);
    assert_eq!(upsert(&first.page).id, "drive:d");
    assert_eq!(
        known
            .list(&source, first.page.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Unavailable)
    );
    let source = s.source();
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let complete = second.enumeration.unwrap();
    assert_eq!(complete.id, pass.id);
    assert_eq!(complete.scope, pass.scope);
    assert!(!complete.first && complete.complete && !second.page.more);
    assert!(second.page.changes.is_empty() && complete.seen.is_empty());
    // Matrix derives both omitted IDs from the committed pass. The Graph
    // tombstone for 0 and omission of c never produce an explicit pass delete.
    assert_eq!(
        known
            .items
            .keys()
            .filter(|id| !pass.seen.contains(id) && **id != "drive:d")
            .collect::<Vec<_>>(),
        ["drive:0", "drive:c"]
    );
    let resumed = known
        .list(&source, second.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(resumed.enumeration.is_none() && resumed.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn late_file_and_folder_tombstones_replace_incomplete_passes() {
    for resync in [false, true] {
        let mut s = Script::start().await;
        let poll = format!("{DELTA}?token=old");
        let late = format!("{DELTA}?$skipToken=late");
        let discarded = format!("{DELTA}?token=discarded");
        let fresh = format!("{DELTA}?token=fresh");
        s.token("initial");
        if resync {
            s.page(DELTA, vec![feed("a")], &poll, false);
            s.report("a", vec![]);
            s.graph(&poll, error(StatusCode::GONE, "resyncRequired"));
        }
        s.page(DELTA, vec![feed("a")], &late, true);
        if resync {
            s.item(tagged("a", "parent", "report.txt", "\"first\""));
            s.item(folder("parent", "Folder", Some("root-id")));
            s.item(folder("root-id", "root", None));
            s.acl("a", vec![]);
            s.page(
                &late,
                vec![json!({"id":"parent","folder":{},"deleted":{}})],
                &discarded,
                false,
            );
            s.graph(
                "/v1.0/drives/drive/items/parent",
                error(StatusCode::NOT_FOUND, "itemNotFound"),
            );
        } else {
            s.report("a", vec![]);
            s.page(
                &late,
                vec![json!({"id":"a","file":{},"deleted":{}})],
                &discarded,
                false,
            );
            s.graph(
                "/v1.0/drives/drive/items/a",
                error(StatusCode::NOT_FOUND, "itemNotFound"),
            );
        }
        s.page(DELTA, vec![feed("b")], &fresh, false);
        s.report("b", vec![]);
        s.page(&fresh, vec![], &fresh, false);

        let source = s.source();
        let mut known = WorkerState::default();
        let initial = if resync {
            known
                .list(&source, None, LIMITS)
                .await
                .unwrap()
                .page
                .next_cursor
        } else {
            None
        };
        let first = known.sync(&source, initial.as_ref(), LIMITS).await.unwrap();
        assert_eq!(first.superseded_pass_id(), None);
        let first = first.listing.listing;
        let pass = first.enumeration.unwrap();
        assert!(pass.first && !pass.complete && first.page.more);
        assert_eq!(known.items.keys().collect::<Vec<_>>(), ["drive:a"]);
        let replacement = known
            .sync(&source, first.page.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert_eq!(replacement.superseded_pass_id(), Some(pass.id.as_str()));
        let replacement = replacement.listing.listing;
        let complete = replacement.enumeration.unwrap();
        assert_ne!(complete.id, pass.id);
        assert_eq!(complete.scope, pass.scope);
        assert!(complete.first && complete.complete && !replacement.page.more);
        assert!(complete.seen.is_empty() && replacement.page.skipped.is_empty());
        assert_eq!(upsert(&replacement.page).id, "drive:b");
        let next = known
            .sync(&source, replacement.page.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert_eq!(next.superseded_pass_id(), None);
        let next = next.listing.listing;
        assert!(next.enumeration.is_none() && next.page.changes.is_empty());
        s.verify();
    }
}

#[tokio::test]
async fn a_tombstone_after_opening_page_observations_restarts_the_pass() {
    let mut s = Script::start().await;
    let discarded = format!("{DELTA}?token=discarded");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(
        DELTA,
        vec![feed("a"), json!({"id":"parent","folder":{},"deleted":{}})],
        &discarded,
        false,
    );
    s.item(tagged("a", "parent", "report.txt", "\"first\""));
    s.item(folder("parent", "Folder", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.graph(
        "/v1.0/drives/drive/items/parent",
        error(StatusCode::NOT_FOUND, "itemNotFound"),
    );
    s.page(DELTA, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.sync(&source, None, LIMITS).await.unwrap();
    assert_eq!(first.superseded_pass_id(), None);
    let first = first.listing.listing;
    let replacement = first.enumeration.unwrap();
    assert!(replacement.first && !replacement.complete && first.page.more);
    assert!(replacement.seen.is_empty() && first.page.changes.is_empty());
    let last = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = last.enumeration.unwrap();
    assert!(!pass.first && pass.complete && !last.page.more);
    assert_eq!(pass.id, replacement.id);
    assert!(known.items.is_empty());
    s.verify();
}

#[tokio::test]
async fn repeated_page_two_tombstone_completes_the_replacement_pass() {
    let mut s = Script::start().await;
    let second = format!("{DELTA}?$skipToken=second");
    let done = format!("{DELTA}?token=done");
    let tombstone = || vec![json!({"id":"a","file":{},"deleted":{}})];
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &second, true);
    s.report("a", vec![]);
    s.page(&second, tombstone(), &done, false);
    s.graph(
        "/v1.0/drives/drive/items/a",
        error(StatusCode::NOT_FOUND, "itemNotFound"),
    );
    s.page(DELTA, vec![feed("b")], &second, true);
    s.report("b", vec![]);
    s.page(&second, tombstone(), &done, false);
    s.page(&done, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.sync(&source, None, LIMITS).await.unwrap();
    assert_eq!(first.superseded_pass_id(), None);
    let first = first.listing.listing;
    let original = first.enumeration.unwrap();
    let next = known
        .sync(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(next.superseded_pass_id(), Some(original.id.as_str()));
    let next = next.listing.listing;
    let replacement = next.enumeration.unwrap();
    assert!(original.first && replacement.first && !replacement.complete);
    assert_ne!(original.id, replacement.id);
    assert_eq!(upsert(&next.page).id, "drive:b");
    let last = known
        .sync(&source, next.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(last.superseded_pass_id(), None);
    let last = last.listing.listing;
    let complete = last.enumeration.unwrap();
    assert_eq!(complete.id, replacement.id);
    assert!(complete.complete && !complete.first && !last.page.more);
    assert!(complete.seen.is_empty() && last.page.changes.is_empty());
    let cursor = last.page.next_cursor.as_ref().unwrap();
    let state: Value = serde_json::from_str(cursor.as_str()).unwrap();
    assert_eq!(state["recovery"]["restarts"], 0);
    assert_eq!(state["recovery"]["confirmed_gone"], json!([]));
    let resumed = known.list(&source, Some(cursor), LIMITS).await.unwrap();
    assert!(resumed.enumeration.is_none());
    s.verify();
}

#[tokio::test]
async fn an_expired_replacement_can_be_superseded_from_its_saved_cursor_in_the_next_run() {
    let mut s = Script::start().await;
    let earlier_next = format!("{DELTA}?$skipToken=earlier");
    let replacement_next = format!("{DELTA}?$skipToken=replacement");
    let uncommitted = format!("{DELTA}?$skipToken=uncommitted");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![], &earlier_next, true);
    s.graph(&earlier_next, error(StatusCode::GONE, "resyncRequired"));
    s.page(DELTA, vec![], &replacement_next, true);
    s.graph(&replacement_next, error(StatusCode::GONE, "resyncRequired"));
    s.page(DELTA, vec![], &uncommitted, true);
    // The worker rejects the preceding page before committing it. The next
    // run reads the previously committed replacement cursor again.
    s.graph(&replacement_next, error(StatusCode::GONE, "resyncRequired"));
    s.page(DELTA, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let earlier = known.list(&source, None, LIMITS).await.unwrap();
    let earlier_pass = earlier.enumeration.unwrap();
    let mut opened_pass = false;
    let replacement = known
        .sync_in_run(
            &source,
            earlier.page.next_cursor.as_ref(),
            LIMITS,
            &mut opened_pass,
        )
        .await
        .unwrap();
    assert_eq!(
        replacement.superseded_pass_id(),
        Some(earlier_pass.id.as_str())
    );
    let replacement = replacement.listing.listing;
    let replacement_pass = replacement.enumeration.unwrap();
    assert!(opened_pass && replacement_pass.first && !replacement_pass.complete);
    let saved = replacement.page.next_cursor.as_ref();
    assert_eq!(
        known
            .sync_in_run(&source, saved, LIMITS, &mut opened_pass)
            .await,
        Err(DocError::Invalid)
    );
    assert_eq!(
        known.active_pass.as_deref(),
        Some(replacement_pass.id.as_str())
    );
    let retry = known.sync(&source, saved, LIMITS).await.unwrap();
    assert_eq!(
        retry.superseded_pass_id(),
        Some(replacement_pass.id.as_str())
    );
    let final_page = retry.listing.listing;
    let completed = final_page.enumeration.unwrap();
    assert!(completed.first && completed.complete && !final_page.page.more);
    assert!(completed.seen.is_empty() && final_page.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn distinct_confirmed_tombstones_exhaust_the_restart_budget() {
    let mut s = Script::start().await;
    let done = format!("{DELTA}?token=discarded");
    s.token("initial");
    for index in 0..=3 {
        let second = format!("{DELTA}?$skipToken=pass-{index}");
        let id = format!("folder-{index}");
        s.page(DELTA, vec![], &second, true);
        s.page(
            &second,
            vec![json!({"id":id,"folder":{},"deleted":{}})],
            &done,
            false,
        );
        s.graph(
            &format!("/v1.0/drives/drive/items/{id}"),
            error(StatusCode::NOT_FOUND, "itemNotFound"),
        );
    }

    let source = s.source();
    let mut known = WorkerState::default();
    let mut cursor = None;
    for _ in 0..=3 {
        let listed = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
        assert!(listed.page.more && !listed.enumeration.unwrap().complete);
        cursor = listed.page.next_cursor;
    }
    assert_eq!(
        known.list(&source, cursor.as_ref(), LIMITS).await,
        Err(DocError::Unavailable)
    );
    s.verify();
}

#[tokio::test]
async fn a_confirmed_restoration_allows_the_same_id_to_trigger_recovery_again() {
    let mut s = Script::start().await;
    let second = format!("{DELTA}?$skipToken=second");
    let done = format!("{DELTA}?token=done");
    let tombstone = || vec![json!({"id":"a","file":{},"deleted":{}})];
    s.token("initial");
    for _ in 0..2 {
        s.page(DELTA, vec![feed("a")], &second, true);
        s.report("a", vec![]);
        s.page(&second, tombstone(), &done, false);
        s.graph(
            "/v1.0/drives/drive/items/a",
            error(StatusCode::NOT_FOUND, "itemNotFound"),
        );
    }
    s.page(DELTA, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let restored = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let current = restored.enumeration.unwrap();
    assert!(current.first && !current.complete && restored.page.more);
    assert_eq!(current.seen, ["drive:a"]);
    let last = known
        .list(&source, restored.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = last.enumeration.unwrap();
    assert!(pass.first && pass.complete && !last.page.more);
    assert_ne!(pass.id, current.id);
    assert!(pass.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn a_folder_restored_as_an_ancestor_can_be_deleted_again() {
    let mut s = Script::start().await;
    let second = format!("{DELTA}?$skipToken=second");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    for _ in 0..2 {
        // Delta returns the child first. Only the ancestry lookup observes
        // the parent as live before its next tombstone arrives.
        s.page(DELTA, vec![feed("a")], &second, true);
        s.item(tagged("a", "parent", "report.txt", "\"first\""));
        s.item(folder("parent", "Parent", Some("root-id")));
        s.item(folder("root-id", "root", None));
        s.acl("a", vec![]);
        s.page(
            &second,
            vec![json!({"id":"parent","folder":{},"deleted":{}})],
            &done,
            false,
        );
        s.graph(
            "/v1.0/drives/drive/items/parent",
            error(StatusCode::NOT_FOUND, "itemNotFound"),
        );
    }
    s.page(DELTA, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let restored = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let active = restored.enumeration.unwrap();
    assert!(active.first && !active.complete && restored.page.more);
    assert_eq!(active.seen, ["drive:a"]);
    let last = known
        .list(&source, restored.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let replacement = last.enumeration.unwrap();
    assert!(replacement.first && replacement.complete && !last.page.more);
    assert_ne!(replacement.id, active.id);
    assert!(replacement.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn known_files_with_unusable_metadata_are_skipped_on_feed_pages() {
    let mut s = Script::start().await;
    s.token("initial");
    s.first("a", vec![]);
    let cases = [
        DocError::VersionChanged,
        DocError::Invalid,
        DocError::UnsupportedMedia,
    ];
    let mut position = format!("{DELTA}?token=poll");
    for (index, reason) in cases.iter().enumerate() {
        let next = format!("{DELTA}?token=case-{index}");
        s.page(&position, vec![feed("a")], &next, false);
        position = next;
        let mut metadata = tagged("a", "root-id", "report.txt", "\"first\"");
        match reason {
            DocError::VersionChanged => {
                let object = metadata.as_object_mut().unwrap();
                object.remove("eTag");
                object.remove("cTag");
            }
            DocError::Invalid => metadata["name"] = json!("invalid/name.txt"),
            DocError::UnsupportedMedia => metadata["file"] = json!({}),
            _ => unreachable!(),
        }
        s.item(metadata);
        s.item(folder("root-id", "root", None));
    }

    let source = s.source();
    let mut known = WorkerState::default();
    let mut cursor = known
        .list(&source, None, LIMITS)
        .await
        .unwrap()
        .page
        .next_cursor;
    for reason in cases {
        let listed = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
        assert!(listed.enumeration.is_none() && listed.page.changes.is_empty());
        assert!(
            matches!(&listed.page.skipped[..], [skip] if skip.id.as_deref() == Some("drive:a") && skip.reason == reason)
        );
        assert!(known.items.contains_key("drive:a"));
        cursor = listed.page.next_cursor;
    }
    s.verify();
}

#[tokio::test]
async fn folder_feed_deletes_only_known_file_tombstones() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &poll, false);
    s.item(tagged("a", "selected", "report.txt", "\"first\""));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(
        &poll,
        vec![
            json!({"id":"a","file":{},"deleted":{}}),
            json!({"id":"outside","file":{},"deleted":{}}),
        ],
        &done,
        false,
    );
    s.graph(
        "/v1.0/drives/drive/items/a",
        error(StatusCode::NOT_FOUND, "itemNotFound"),
    );

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let removed = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(removed.enumeration.is_none() && removed.page.skipped.is_empty());
    assert!(
        matches!(&removed.page.changes[..], [DocChange::Delete { id, scope }] if id == "drive:a" && scope == source.scope_id())
    );
    s.verify();
}

#[tokio::test]
async fn facetless_tombstone_for_selected_folder_ancestor_restarts() {
    let mut s = Script::start().await;
    s.token("initial");
    s.page(
        DELTA,
        vec![feed("a")],
        &format!("{DELTA}?token=poll"),
        false,
    );
    s.item(tagged("a", "selected", "report.txt", "\"first\""));
    s.item(folder("selected", "Selected", Some("parent")));
    s.item(folder("parent", "Parent", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    verify_folder_tombstone_recovery(
        s,
        "report.txt",
        json!({"id":"parent","name":"Parent","deleted":{},
            "parentReference":{"driveId":"drive","id":"root-id"}}),
    )
    .await;
}

#[tokio::test]
async fn facetless_tombstone_for_moved_then_deleted_subfolder_restarts() {
    for remote_archive in [false, true] {
        let mut s = Script::start().await;
        s.token("initial");
        let mut initial = vec![feed("a")];
        if remote_archive {
            let mut archive = folder("archive", "Archive", Some("root-id"));
            archive["remoteItem"] = json!({"id":"shortcut-target"});
            initial.push(archive);
        }
        s.page(DELTA, initial, &format!("{DELTA}?token=poll"), false);
        s.item(tagged("a", "sub", "report.txt", "\"first\""));
        s.item(folder("sub", "Sub", Some("selected")));
        s.item(folder("selected", "Selected", Some("root-id")));
        s.item(folder("root-id", "root", None));
        s.acl("a", vec![]);
        if remote_archive {
            let mut archive = folder("archive", "Archive", Some("root-id"));
            archive["remoteItem"] = json!({"id":"shortcut-target"});
            s.item(archive);
        }
        verify_folder_tombstone_recovery(
            s,
            "Sub/report.txt",
            json!({"id":"sub","name":"Sub","deleted":{},
                "parentReference":{"driveId":"drive","id":"archive"}}),
        )
        .await;
    }
}

async fn verify_folder_tombstone_recovery(mut s: Script, known_path: &str, tombstone: Value) {
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    let id = tombstone["id"].as_str().unwrap().to_owned();
    s.page(&poll, vec![tombstone], &done, false);
    s.graph(
        &format!("/v1.0/drives/drive/items/{id}"),
        error(StatusCode::NOT_FOUND, "itemNotFound"),
    );
    s.page(DELTA, vec![], &done, false);
    s.page(&done, vec![], &done, false);

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let initial = first.enumeration.unwrap();
    assert_eq!(upsert(&first.page).path.as_str(), known_path);
    let listed = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = listed
        .enumeration
        .expect("tombstone must start a replacement pass");
    assert_ne!(pass.id, initial.id);
    assert!(pass.first && pass.complete && !listed.page.more);
    assert!(
        pass.seen.is_empty() && listed.page.changes.is_empty() && listed.page.skipped.is_empty()
    );
    let resumed = known
        .list(&source, listed.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(resumed.enumeration.is_none());
    s.verify();
}

#[tokio::test]
async fn site_pages_libraries_and_checks_their_membership_on_fetch() {
    let mut s = Script::start().await;
    let libraries = format!("/v1.0/sites/{SITE}/drives");
    let encoded_site = SITE.to_ascii_uppercase().replace(',', "%2C");
    let next_library = format!("/v1.0/sites/{encoded_site}/drives/?$skipToken=library-2");
    let second = "/v1.0/drives/second/root/delta";
    s.token("initial");
    s.json(&libraries, json!({"value": [{"id": "drive", "name": "Documents", "driveType":"documentLibrary"}], "@odata.nextLink":s.url(&next_library)}));
    s.json(
        &next_library,
        json!({"value": [{"id": "second", "name": "Records", "driveType":"documentLibrary"}]}),
    );
    s.first("a", vec![]);
    s.page(
        second,
        vec![feed("a")],
        &format!("{second}?token=poll"),
        false,
    );
    let mut file = tagged("a", "root-id", "report.txt", "\"first\"");
    file["parentReference"]["driveId"] = json!("second");
    s.item(file);
    let mut root = folder("root-id", "root", None);
    root["parentReference"]["driveId"] = json!("second");
    s.item(root);
    s.json(
        "/v1.0/drives/second/items/a/permissions",
        json!({"value":[]}),
    );
    s.json(&libraries, json!({"value":[{"id":"drive"}]}));
    s.json(&libraries, json!({"value":[{"id":"drive"}]}));
    s.first("a", vec![]);
    let source = managed(
        &s.fake,
        Scope::Site {
            site_id: SITE.into(),
        },
    );
    assert_eq!(source.kind(), "sharepoint");
    let mut known = WorkerState::default();
    let inventory = known.list(&source, None, LIMITS).await.unwrap();
    let pass = inventory.enumeration.unwrap();
    assert!(
        pass.first && !pass.complete && inventory.page.more && inventory.page.changes.is_empty()
    );
    let first = known
        .list(&source, inventory.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(first.enumeration.as_ref().unwrap().id, pass.id);
    assert!(!first.enumeration.as_ref().unwrap().complete);
    assert_eq!(second.enumeration.as_ref().unwrap().id, pass.id);
    assert!(second.enumeration.as_ref().unwrap().complete);
    let (first, second) = (first.page, second.page);
    let cursor = second.next_cursor.as_ref().unwrap();
    assert!(first.more && !second.more);
    let (first, second) = (upsert(&first), upsert(&second));
    assert_ne!(first.id, second.id);
    assert_eq!(first.path.as_str(), "drive/report.txt");
    assert_eq!(second.path.as_str(), "second/report.txt");
    assert_eq!(
        source.fetch(second, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    let replacement = known.list(&source, Some(cursor), LIMITS).await.unwrap();
    let new_pass = replacement.enumeration.unwrap();
    assert!(new_pass.first && new_pass.complete && !replacement.page.more);
    assert_ne!(new_pass.id, pass.id);
    assert_eq!(new_pass.seen, std::slice::from_ref(&first.id));
    assert!(replacement.page.changes.is_empty());
    assert!(!new_pass.seen.contains(&second.id));
    s.verify();
}

#[tokio::test]
async fn contradictory_cursor_phases_are_refused_before_a_graph_request() {
    let mut s = Script::start().await;
    let libraries = format!("/v1.0/sites/{SITE}/drives");
    let next = format!("{libraries}?$skipToken=next");
    s.token("initial");
    s.json(
        &libraries,
        json!({"value":[{"id":"drive"}], "@odata.nextLink":s.url(&next)}),
    );
    let source = managed(
        &s.fake,
        Scope::Site {
            site_id: SITE.into(),
        },
    );
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let raw = first.next_cursor.unwrap();
    let state: Value = serde_json::from_str(raw.as_str()).unwrap();
    let mut drive_work = json!({
        "drive":"drive","position":{"index":0,"fingerprint":null},"folders":[],
        "cycle":{"anchor":"","span":0,"limit":0}
    });
    let mut contradictory = state.clone();
    contradictory["links"] = json!({"drive":null});
    contradictory["work"] = drive_work.clone();
    let cursor = Cursor::try_new(contradictory.to_string()).unwrap();
    assert_eq!(
        source.list_changes(Some(&cursor), LIMITS).await,
        Err(DocError::Invalid)
    );
    drive_work["folders"] = json!([{
        "id":"parent","next":null,"offset":{"index":0,"fingerprint":null},
        "cycle":{"anchor":"","span":0,"limit":0}
    }]);
    let mut contradictory = state;
    contradictory["inventory"] = Value::Null;
    contradictory["links"] = json!({"drive":null});
    contradictory["work"] = drive_work;
    let cursor = Cursor::try_new(contradictory.to_string()).unwrap();
    assert_eq!(
        source.list_changes(Some(&cursor), LIMITS).await,
        Err(DocError::Invalid)
    );
    s.verify();
}

#[tokio::test]
async fn inconsistent_restart_recovery_is_refused_before_a_graph_request() {
    let mut s = Script::start().await;
    s.token("initial");
    s.page(DELTA, vec![], &format!("{DELTA}?token=poll"), false);
    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let original: Value = serde_json::from_str(first.next_cursor.unwrap().as_str()).unwrap();
    let active = json!(Uuid::from_u128(42));
    let markers: Vec<_> = (0..4).map(|index| format!("{index:064x}")).collect();
    let cases = [
        (Value::Null, json!({"restarts":1,"confirmed_gone":[]})),
        (
            Value::Null,
            json!({"restarts":0,"confirmed_gone":[markers[0]]}),
        ),
        (active.clone(), json!({"restarts":4,"confirmed_gone":[]})),
        (
            active.clone(),
            json!({"restarts":1,"confirmed_gone":[markers[0],markers[1]]}),
        ),
        (
            active.clone(),
            json!({"restarts":1,"confirmed_gone":[],"moved_out":[markers[0],markers[1]]}),
        ),
        (
            active.clone(),
            json!({"restarts":1,"confirmed_gone":[markers[0]],"moved_out":[markers[1]]}),
        ),
        (active, json!({"restarts":3,"confirmed_gone":markers})),
    ];
    for (pass, recovery) in cases {
        let mut invalid = original.clone();
        invalid["pass"] = pass;
        invalid["recovery"] = recovery;
        let cursor = Cursor::try_new(invalid.to_string()).unwrap();
        assert_eq!(
            source.list_changes(Some(&cursor), LIMITS).await,
            Err(DocError::Invalid)
        );
    }
    s.verify();
}

#[tokio::test]
async fn inspecting_move_requires_an_active_folder_scoped_pass_and_a_stack() {
    for folder_id in [None, Some("selected".into())] {
        let folder_scoped = folder_id.is_some();
        let mut s = Script::start().await;
        s.token("initial");
        s.page(DELTA, vec![], &format!("{DELTA}?$skipToken=next"), true);
        let source = managed(
            &s.fake,
            Scope::Drive {
                drive_id: "drive".into(),
                folder_id,
            },
        );
        let first = source.list_changes(None, LIMITS).await.unwrap();
        let mut state: Value = serde_json::from_str(first.next_cursor.unwrap().as_str()).unwrap();
        state["work"]["inspecting_move"] = json!(true);
        let stack = json!([{
            "id":"branch","next":null,"offset":{"index":0,"fingerprint":null},
            "cycle":{"anchor":"","span":0,"limit":0}
        }]);
        let invalid_states = if folder_scoped {
            vec![(state["pass"].clone(), json!([])), (Value::Null, stack)]
        } else {
            vec![(state["pass"].clone(), stack)]
        };
        for (pass, folders) in invalid_states {
            state["pass"] = pass;
            state["work"]["folders"] = folders;
            let cursor = Cursor::try_new(state.to_string()).unwrap();
            assert_eq!(
                source.list_changes(Some(&cursor), LIMITS).await,
                Err(DocError::Invalid)
            );
        }
        s.verify();
    }
}

#[tokio::test]
async fn an_enumeration_restarts_when_a_known_file_moves_out() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &next, true);
    s.item(tagged("a", "selected", "report.txt", "\"first\""));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(&next, vec![feed("a")], &done, false);
    s.item(tagged("a", "root-id", "report.txt", "\"second\""));
    s.item(folder("root-id", "root", None));
    s.page(DELTA, vec![], &next, true);
    s.page(&next, vec![feed("a")], &done, false);
    s.item(tagged("a", "root-id", "report.txt", "\"second\""));
    s.item(folder("root-id", "root", None));

    verify_move_out_recovery(s, "report.txt", false).await;
}

#[tokio::test]
async fn a_file_that_moves_back_into_scope_can_move_out_again() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    for _ in 0..2 {
        s.page(DELTA, vec![feed("a")], &next, true);
        s.item(tagged("a", "selected", "report.txt", "\"first\""));
        s.item(folder("selected", "Selected", Some("root-id")));
        s.item(folder("root-id", "root", None));
        s.acl("a", vec![]);
        s.page(&next, vec![feed("a")], &done, false);
        s.item(tagged("a", "root-id", "report.txt", "\"second\""));
        s.item(folder("root-id", "root", None));
    }
    s.page(DELTA, vec![], &done, false);

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let original = first.enumeration.unwrap();
    let restored = known
        .sync(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(restored.superseded_pass_id(), Some(original.id.as_str()));
    let listing = restored.listing.listing;
    let replacement = listing.enumeration.unwrap();
    assert!(replacement.first && !replacement.complete);
    assert_eq!(replacement.seen, ["drive:a"]);
    let removed = known
        .sync(&source, listing.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(removed.superseded_pass_id(), Some(replacement.id.as_str()));
    let last = removed.listing.listing;
    let complete = last.enumeration.unwrap();
    assert!(complete.first && complete.complete && !last.page.more);
    assert!(complete.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn an_enumeration_restarts_when_a_folder_moves_out() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    let children = "/v1.0/drives/drive/items/branch/children";
    let more_children = format!("{children}?$skipToken=children-2");
    let moved = folder("branch", "Branch", Some("root-id"));
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &next, true);
    s.item(tagged("a", "branch", "report.txt", "\"first\""));
    s.item(folder("branch", "Branch", Some("selected")));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(&next, vec![moved.clone()], &done, false);
    s.item(moved.clone());
    s.item(folder("root-id", "root", None));
    let unknown: Vec<_> = (0..31)
        .map(|index| feed(&format!("unknown-{index}")))
        .collect();
    s.page(children, unknown, &more_children, true);
    s.page(&next, vec![moved.clone()], &done, false);
    s.json(&more_children, json!({"value":[feed("a")]}));
    s.item(tagged("a", "branch", "report.txt", "\"first\""));
    s.item(moved.clone());
    s.item(folder("root-id", "root", None));
    s.page(DELTA, vec![], &next, true);
    s.page(&next, vec![feed("a"), moved.clone()], &done, false);
    s.item(tagged("a", "branch", "report.txt", "\"first\""));
    s.item(moved.clone());
    s.item(folder("root-id", "root", None));
    s.item(moved);

    verify_move_out_recovery(s, "Branch/report.txt", true).await;
}

#[tokio::test]
async fn a_folder_that_moves_back_into_scope_can_move_out_again() {
    verify_folder_reentry(true).await;
}

#[tokio::test]
async fn a_folder_seen_via_a_descendant_can_move_out_of_scope_again() {
    verify_folder_reentry(false).await;
}

async fn verify_folder_reentry(restore_via_folder: bool) {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let revisit = format!("{DELTA}?$skipToken=revisit");
    let again = format!("{DELTA}?$skipToken=again");
    let done = format!("{DELTA}?token=done");
    let inside = folder("branch", "Branch", Some("selected"));
    let outside = folder("branch", "Branch", Some("root-id"));
    let report = tagged("a", "branch", "report.txt", "\"first\"");
    let observe_inside = |s: &mut Script| {
        s.item(report.clone());
        s.item(inside.clone());
        s.item(folder("selected", "Selected", Some("root-id")));
        s.item(folder("root-id", "root", None));
        s.acl("a", vec![]);
    };
    let confirm_move_out = |s: &mut Script, page: &str| {
        s.page(page, vec![outside.clone()], &done, false);
        s.item(outside.clone());
        s.item(folder("root-id", "root", None));
        s.json(
            "/v1.0/drives/drive/items/branch/children",
            json!({"value":[feed("a")]}),
        );
        s.item(report.clone());
        s.item(outside.clone());
    };
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &next, true);
    observe_inside(&mut s);
    confirm_move_out(&mut s, &next);
    s.page(DELTA, vec![], &next, true);
    if restore_via_folder {
        s.page(&next, vec![inside.clone()], &revisit, true);
        s.item(inside.clone());
        s.item(folder("selected", "Selected", Some("root-id")));
        s.item(folder("root-id", "root", None));
        s.page(&revisit, vec![feed("a")], &again, true);
    } else {
        s.page(&next, vec![feed("a")], &again, true);
    }
    observe_inside(&mut s);
    confirm_move_out(&mut s, &again);

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let removed = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let replacement = removed.enumeration.unwrap();
    assert!(replacement.first && !replacement.complete);
    let empty = known
        .list(&source, removed.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let restored = known
        .list(&source, empty.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let cursor = restored.page.next_cursor.as_ref().unwrap();
    let state: Value = serde_json::from_str(cursor.as_str()).unwrap();
    assert_eq!(state["recovery"], json!({"restarts":1,"confirmed_gone":[]}));
    let visited = if restore_via_folder {
        known.list(&source, Some(cursor), LIMITS).await.unwrap()
    } else {
        restored
    };
    assert_eq!(visited.enumeration.unwrap().seen, ["drive:a"]);
    let removed_again = known
        .sync(&source, visited.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(
        removed_again.superseded_pass_id(),
        Some(replacement.id.as_str())
    );
    let second = removed_again.listing.listing;
    assert!(second.enumeration.unwrap().first && second.page.more);
    assert!(second.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn a_folder_move_out_discards_a_file_observed_in_the_same_call() {
    let mut s = Script::start().await;
    let done = format!("{DELTA}?token=done");
    let moved = folder("branch", "Branch", Some("root-id"));
    let report = tagged("a", "branch", "report.txt", "\"first\"");
    s.token("initial");
    s.page(DELTA, vec![feed("a"), moved.clone()], &done, false);
    s.item(report.clone());
    s.item(folder("branch", "Branch", Some("selected")));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.item(moved.clone());
    s.json(
        "/v1.0/drives/drive/items/branch/children",
        json!({"value":[feed("a")]}),
    );
    s.item(report.clone());
    s.item(moved.clone());
    s.page(DELTA, vec![feed("a"), moved.clone()], &done, false);
    s.item(report);
    s.item(moved.clone());
    s.item(folder("root-id", "root", None));
    s.item(moved);

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let replacement = known.list(&source, None, LIMITS).await.unwrap();
    let pass = replacement.enumeration.unwrap();
    assert!(pass.first && !pass.complete && replacement.page.more);
    assert!(pass.seen.is_empty() && replacement.page.changes.is_empty());
    assert!(known.items.is_empty());
    let complete = known
        .list(&source, replacement.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let finished = complete.enumeration.unwrap();
    assert_eq!(finished.id, pass.id);
    assert!(finished.complete && !complete.page.more);
    assert!(finished.seen.is_empty() && complete.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn an_outside_file_observed_in_the_same_call_does_not_mark_a_visit() {
    let mut s = Script::start().await;
    let done = format!("{DELTA}?token=done");
    let outside = folder("branch", "Branch", Some("root-id"));
    s.token("initial");
    s.page(DELTA, vec![feed("a"), outside.clone()], &done, false);
    s.item(tagged("a", "branch", "report.txt", "\"first\""));
    s.item(outside.clone());
    s.item(folder("root-id", "root", None));
    s.item(outside);
    s.json(
        "/v1.0/drives/drive/items/branch/children",
        json!({"value":[feed("a")]}),
    );

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let listed = WorkerState::default()
        .list(&source, None, LIMITS)
        .await
        .unwrap();
    let pass = listed.enumeration.unwrap();
    assert!(pass.first && pass.complete && !listed.page.more);
    assert!(pass.seen.is_empty() && listed.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn an_unrelated_outside_folder_does_not_restart_the_pass() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    let outside = folder("outside", "Outside", Some("root-id"));
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &next, true);
    s.item(tagged("a", "selected", "report.txt", "\"first\""));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(&next, vec![outside.clone()], &done, false);
    s.item(outside);
    s.item(folder("root-id", "root", None));
    s.json(
        "/v1.0/drives/drive/items/outside/children",
        json!({"value":[feed("unknown")]}),
    );

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let previous = first.enumeration.unwrap();
    let last = known
        .sync(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(last.superseded_pass_id(), None);
    let listed = last.listing.listing;
    let pass = listed.enumeration.unwrap();
    assert_eq!(pass.id, previous.id);
    assert!(!pass.first && pass.complete && !listed.page.more);
    assert!(listed.page.changes.is_empty());
    s.verify();
}

async fn verify_move_out_recovery(s: Script, initial_path: &str, deferred: bool) {
    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert_eq!(upsert(&first.page).path.as_str(), initial_path);
    let old = first.enumeration.unwrap();
    assert!(old.first && !old.complete);
    let mut cursor = first.page.next_cursor;
    if deferred {
        let inspecting = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
        let pass = inspecting.enumeration.unwrap();
        assert_eq!(pass.id, old.id);
        assert!(!pass.first && !pass.complete && inspecting.page.more);
        assert!(pass.seen.is_empty() && inspecting.page.changes.is_empty());
        cursor = inspecting.page.next_cursor;
    }
    let restarted = known.sync(&source, cursor.as_ref(), LIMITS).await.unwrap();
    assert_eq!(restarted.superseded_pass_id(), Some(old.id.as_str()));
    let mut replacement = restarted.listing.listing;
    let new = replacement.enumeration.as_ref().unwrap();
    assert_ne!(new.id, old.id);
    assert!(new.first && !new.complete && replacement.page.more);
    assert!(new.seen.is_empty() && replacement.page.changes.is_empty());
    let new_pass = new.id.clone();
    if deferred {
        replacement = known
            .list(&source, replacement.page.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        let continued = replacement.enumeration.as_ref().unwrap();
        assert_eq!(continued.id, new_pass);
        assert!(!continued.first && !continued.complete && replacement.page.more);
        assert!(continued.seen.is_empty() && replacement.page.changes.is_empty());
    }
    let last = known
        .list(&source, replacement.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let complete = last.enumeration.unwrap();
    assert_eq!(complete.id, new_pass);
    assert!(complete.complete && !complete.first && !last.page.more);
    assert!(complete.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn a_replacement_pass_omits_a_moved_folder_and_its_nested_files() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    let before = folder("parent", "Parent", Some("selected"));
    let outside = folder("parent", "Parent", Some("root-id"));
    let sub1 = folder("sub1", "Subfolder", Some("parent"));
    let sub2 = folder("sub2", "Nested", Some("sub1"));
    let files: Vec<_> = [("a", "parent"), ("b", "sub1"), ("c", "sub2"), ("d", "sub2")]
        .into_iter()
        .map(|(id, parent)| tagged(id, parent, "report.txt", "\"first\""))
        .collect();
    s.token("initial");
    s.page(DELTA, files.clone(), &next, true);
    for file in &files {
        s.item(file.clone());
        let id = file["id"].as_str().unwrap();
        match id {
            "a" => {
                s.item(before.clone());
                s.item(folder("selected", "Selected", Some("root-id")));
                s.item(folder("root-id", "root", None));
            }
            "b" => s.item(sub1.clone()),
            "c" => s.item(sub2.clone()),
            _ => {}
        }
        s.acl(id, vec![]);
    }
    s.page(&next, vec![outside.clone()], &done, false);
    s.item(outside.clone());
    s.item(folder("root-id", "root", None));
    s.json(CHILDREN, json!({"value":[feed("a"), sub1.clone()]}));
    s.item(files[0].clone());
    s.item(outside.clone());

    s.page(DELTA, vec![], &next, true);
    let mut replacement_items = files.clone();
    replacement_items.extend([outside.clone(), sub1.clone(), sub2.clone()]);
    s.page(&next, replacement_items, &done, false);
    s.item(files[0].clone());
    s.item(outside.clone());
    s.item(folder("root-id", "root", None));
    s.item(files[1].clone());
    s.item(sub1.clone());
    s.item(files[2].clone());
    s.item(sub2.clone());
    s.item(files[3].clone());
    s.item(outside);
    s.item(sub1);
    s.item(sub2);

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let original = first.enumeration.unwrap();
    assert_eq!(known.visits.len(), files.len());
    let moved = known
        .sync(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(moved.superseded_pass_id(), Some(original.id.as_str()));
    let opening = moved.listing.listing;
    let replacement = opening.enumeration.unwrap();
    assert!(replacement.first && !replacement.complete);
    assert!(known.visits.is_empty());
    assert_eq!(known.items.len(), files.len());
    let flat = known
        .list(&source, opening.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let done = known
        .sync(&source, flat.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(done.superseded_pass_id(), None);
    let done = done.listing.listing;
    let complete = done.enumeration.unwrap();
    assert_eq!(complete.id, replacement.id);
    assert!(complete.complete && !done.page.more);
    assert!(complete.seen.is_empty() && done.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn a_gone_rescan_completes_when_previously_known_files_are_already_outside() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    let ids = ["a", "b", "c", "d"];
    let entries: Vec<_> = ids.iter().map(|id| feed(id)).collect();
    s.token("initial");
    s.page(DELTA, entries.clone(), &poll, false);
    for id in ids {
        s.item(tagged(id, "selected", "report.txt", "\"first\""));
        if id == "a" {
            s.item(folder("selected", "Selected", Some("root-id")));
            s.item(folder("root-id", "root", None));
        }
        s.acl(id, vec![]);
    }
    s.graph(&poll, error(StatusCode::GONE, "resyncRequired"));
    s.page(DELTA, vec![], &next, true);
    s.page(&next, entries, &done, false);
    for id in ids {
        s.item(tagged(id, "root-id", "report.txt", "\"second\""));
        if id == "a" {
            s.item(folder("root-id", "root", None));
        }
    }

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert!(first.enumeration.unwrap().complete);
    let opened = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let rescan = opened.enumeration.unwrap();
    assert!(rescan.first && !rescan.complete && opened.page.more);
    assert_eq!(known.items.len(), ids.len());
    assert!(known.visits.is_empty());
    let last = known
        .sync(&source, opened.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(last.superseded_pass_id(), None);
    let last = last.listing.listing;
    let complete = last.enumeration.unwrap();
    assert_eq!(complete.id, rescan.id);
    assert!(complete.complete && !last.page.more);
    assert!(complete.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn a_replacement_opening_page_ignores_prior_pass_visits_before_it_commits() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    let report = tagged("a", "parent", "report.txt", "\"first\"");
    let outside = folder("parent", "Parent", Some("root-id"));
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &next, true);
    s.item(report.clone());
    s.item(folder("parent", "Parent", Some("selected")));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.graph(&next, error(StatusCode::GONE, "resyncRequired"));
    s.page(DELTA, vec![feed("a"), outside.clone()], &done, false);
    s.item(report);
    s.item(outside.clone());
    s.item(folder("root-id", "root", None));
    s.item(outside);
    s.json(CHILDREN, json!({"value":[feed("a")]}));

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let previous = first.enumeration.unwrap();
    assert!(known.visits.contains("drive:a"));
    let last = known
        .sync(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(last.superseded_pass_id(), Some(previous.id.as_str()));
    let last = last.listing.listing;
    let replacement = last.enumeration.unwrap();
    assert!(replacement.first && replacement.complete && !last.page.more);
    assert!(replacement.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn unavailable_visit_lookup_refuses_the_page_and_preserves_the_checkpoint() {
    struct ItemLookup(KnownDocument);

    #[async_trait]
    impl KnownDocumentLookup for ItemLookup {
        async fn lookup(&mut self, item_id: &str) -> Result<Option<KnownDocument>> {
            Ok((item_id == "drive:a").then(|| self.0.clone()))
        }
    }

    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &next, true);
    s.item(tagged("a", "selected", "report.txt", "\"first\""));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    // More consecutive lookup failures than the enumeration restart budget.
    let failed_attempts = 4;
    for _ in 0..=failed_attempts {
        s.page(&next, vec![feed("a")], &done, false);
        s.item(tagged("a", "root-id", "report.txt", "\"second\""));
        s.item(folder("root-id", "root", None));
    }
    s.page(DELTA, vec![], &done, false);

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let pass = first.enumeration.unwrap();
    let cursor = first.page.next_cursor.as_ref();
    let mut without_visits = ItemLookup(known.items["drive:a"].clone());
    for _ in 0..failed_attempts {
        assert_eq!(
            source
                .list_sync_page(cursor, LIMITS, &mut without_visits)
                .await,
            Err(DocError::Unavailable)
        );
    }
    let retry = known.sync(&source, cursor, LIMITS).await.unwrap();
    assert_eq!(retry.superseded_pass_id(), Some(pass.id.as_str()));
    let complete = retry.listing.listing.enumeration.unwrap();
    assert!(complete.first && complete.complete && complete.seen.is_empty());
    s.verify();
}

#[tokio::test]
async fn unavailable_visit_lookup_does_not_wedge_a_pass_for_absent_items() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![], &next, true);
    s.page(&next, vec![feed("outside")], &done, false);
    s.item(tagged("outside", "root-id", "report.txt", "\"first\""));
    s.item(folder("root-id", "root", None));

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let first = source
        .list_sync_page(None, LIMITS, &mut UnknownDocuments)
        .await
        .unwrap()
        .listing
        .listing;
    let pass = first.enumeration.unwrap();
    assert!(pass.first && !pass.complete);
    let last = source
        .list_sync_page(
            first.page.next_cursor.as_ref(),
            LIMITS,
            &mut UnknownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(last.superseded_pass_id(), None);
    let last = last.listing.listing;
    let completed = last.enumeration.unwrap();
    assert_eq!(completed.id, pass.id);
    assert!(completed.complete && !last.page.more);
    assert!(completed.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn folder_moves_into_and_out_of_scope_refresh_descendants_without_outside_permissions() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let moved = format!("{DELTA}?token=moved");
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &poll, false);
    let item = tagged("a", "branch", "report.txt", "\"first\"");
    s.item(item.clone());
    s.item(folder("branch", "Branch", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.page(
        &poll,
        vec![json!({"id":"branch","folder":{"childCount": 1}})],
        &moved,
        false,
    );
    s.json(
        "/v1.0/drives/drive/items/branch/children",
        json!({"value":[feed("a")]}),
    );
    s.item(item.clone());
    s.item(folder("branch", "Branch", Some("selected")));
    s.item(folder("selected", "Selected", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.item(item.clone());
    s.item(folder("branch", "Branch", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.page(
        &moved,
        vec![json!({"id":"branch","folder":{"childCount": 1}})],
        &format!("{DELTA}?token=outside"),
        false,
    );
    s.json(
        "/v1.0/drives/drive/items/branch/children",
        json!({"value":[feed("a")]}),
    );
    s.item(item);
    s.item(folder("branch", "Branch", Some("root-id")));
    s.item(folder("root-id", "root", None));

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    assert!(first.page.changes.is_empty() && first.enumeration.unwrap().complete);
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let listed = upsert(&second.page);
    assert_eq!(listed.path.as_str(), "Branch/report.txt");
    assert_eq!(
        source.fetch(listed, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    let outside = known
        .list(&source, second.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(outside.enumeration.is_none() && !outside.page.more);
    assert!(
        matches!(&outside.page.changes[..], [DocChange::Delete { id, .. }] if id == &listed.id)
    );
    s.verify();
}

#[tokio::test]
async fn folder_refresh_resumes_nested_children_and_binds_the_next_link() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    let nested = "/v1.0/drives/drive/items/nested/children";
    let next = "/v1.0/drives('drive')/items('parent')/children/?$skipToken=next".to_owned();
    let folder_delta = || vec![json!({"id":"parent","folder":{"childCount":2}})];
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &poll, false);
    s.item(tagged("a", "nested", "report.txt", "\"first\""));
    s.item(folder("nested", "Nested", Some("parent")));
    s.item(folder("parent", "Old", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(&poll, folder_delta(), &done, false);
    s.json(
        CHILDREN,
        json!({"value":[{"id":"nested","folder":{}}], "@odata.nextLink":s.url(&next)}),
    );
    s.json(nested, json!({"value":[feed("a")]}));
    s.item(tagged("a", "nested", "report.txt", "\"first\""));
    s.item(folder("nested", "Nested", Some("parent")));
    s.item(folder("parent", "New", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.token("reopened");
    s.page(&poll, folder_delta(), &done, false);
    s.json(&next, json!({"value":[feed("b")]}));
    s.item(tagged("b", "parent", "other.txt", "\"first\""));
    s.item(folder("parent", "New", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("b", vec![]);
    s.page(&done, folder_delta(), &poll, false);
    s.json(
        CHILDREN,
        json!({"value": [], "@odata.nextLink": s.url(nested)}),
    );

    let source = s.source();
    let mut known = WorkerState::default();
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let first = known.list(&source, None, limits).await.unwrap().page;
    let second = known
        .list(&source, first.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    let [DocChange::Moved { item, old_path }] = second.page.changes.as_slice() else {
        panic!("expected a nested file move");
    };
    assert_eq!(
        (item.id.as_str(), old_path.as_str(), item.path.as_str()),
        ("drive:a", "Old/Nested/report.txt", "New/Nested/report.txt")
    );
    assert!(second.enumeration.is_none() && second.page.more);
    let source = s.source();
    let third = known
        .list(&source, second.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert!(third.enumeration.is_none() && !third.page.more);
    assert_eq!(upsert(&third.page).id, "drive:b");
    assert_eq!(
        known
            .list(&source, third.page.next_cursor.as_ref(), limits)
            .await,
        Err(DocError::OutOfScope)
    );
    s.verify();
}

#[tokio::test]
async fn a_drifting_vendor_page_restarts_the_pass_without_skipping_new_items() {
    let mut s = Script::start().await;
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![feed("b"), feed("c")], &done, false);
    s.report("b", vec![]);
    s.page(DELTA, vec![feed("a"), feed("b")], &done, false);
    s.page(DELTA, vec![feed("a"), feed("b")], &done, false);
    s.report("a", vec![]);
    s.page(DELTA, vec![feed("a"), feed("b")], &done, false);
    s.report("b", vec![]);

    let source = s.source();
    let mut known = WorkerState::default();
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let old_cursor = Cursor::try_new(
        json!({
            "version": 2, "binding": source.cursor_binding, "drives":{"drive":{"link":"old"}}
        })
        .to_string(),
    )
    .unwrap();
    let first = known
        .list(&source, Some(&old_cursor), limits)
        .await
        .unwrap();
    let original = first.enumeration.unwrap();
    assert!(original.first && !original.complete);
    assert_eq!(upsert(&first.page).id, "drive:b");
    let second = known
        .list(&source, first.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    let replacement = second.enumeration.unwrap();
    assert_ne!(replacement.id, original.id);
    assert!(replacement.first && !replacement.complete && second.page.changes.is_empty());
    let third = known
        .list(&source, second.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert_eq!(third.enumeration.unwrap().id, replacement.id);
    assert_eq!(upsert(&third.page).id, "drive:a");
    let last = known
        .list(&source, third.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert!(last.page.changes.is_empty() && !last.page.more);
    let completed = last.enumeration.unwrap();
    assert_eq!(completed.id, replacement.id);
    assert!(!completed.first && completed.complete);
    assert_eq!(completed.seen, ["drive:b"]);
    s.verify();
}

#[tokio::test]
async fn a_folder_tombstone_enumerates_omitted_descendants() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.page(DELTA, vec![feed("a")], &poll, false);
    s.item(tagged("a", "parent", "report.txt", "\"first\""));
    s.item(folder("parent", "Old", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(
        &poll,
        vec![json!({"id":"parent","deleted":{"state":"deleted"}})],
        &done,
        false,
    );
    s.graph(
        "/v1.0/drives/drive/items/parent",
        error(StatusCode::NOT_FOUND, "itemNotFound"),
    );
    s.page(DELTA, vec![], &done, false);

    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let removed = known
        .list(&source, first.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let pass = removed.enumeration.unwrap();
    assert!(pass.first && pass.complete && !removed.page.more);
    assert!(removed.page.changes.is_empty() && pass.seen.is_empty());
    assert_eq!(known.items.keys().collect::<Vec<_>>(), ["drive:a"]);
    s.verify();
}

#[tokio::test]
async fn deep_incremental_folder_refresh_falls_back_to_a_flat_pass() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    let changed = || vec![json!({"id":"nested-0","folder":{}})];
    s.token("initial");
    s.page(DELTA, vec![], &poll, false);
    s.page(&poll, changed(), &done, false);
    for depth in 0..128 {
        if depth > 0 && (depth + 1) % 32 == 0 {
            s.page(&poll, changed(), &done, false);
        }
        let next = format!("nested-{}", depth + 1);
        s.json(
            &format!("/v1.0/drives/drive/items/nested-{depth}/children"),
            json!({"value":[{"id":next,"folder":{}}]}),
        );
    }
    s.first("a", vec![]);

    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap();
    let mut cursor = first.page.next_cursor;
    for _ in 0..4 {
        let feed = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
        assert!(feed.enumeration.is_none() && feed.page.more);
        assert!(feed.page.changes.is_empty());
        cursor = feed.page.next_cursor;
    }
    let fallback = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
    let pass = fallback.enumeration.unwrap();
    assert!(pass.first && !pass.complete && fallback.page.more);
    let cursor = fallback.page.next_cursor.as_ref().unwrap();
    let state: Value = serde_json::from_str(cursor.as_str()).unwrap();
    assert_eq!(state["recovery"]["restarts"], 1);
    assert_eq!(state["work"]["folders"], json!([]));
    assert!(!fallback
        .page
        .next_cursor
        .as_ref()
        .unwrap()
        .as_str()
        .contains("nested-"));
    let flat = known
        .list(&source, fallback.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(upsert(&flat.page).id, "drive:a");
    let complete = flat.enumeration.unwrap();
    assert!(complete.complete && !complete.first && !flat.page.more);
    assert_eq!(complete.id, pass.id);
    s.verify();
}

#[tokio::test]
async fn oversized_folder_stack_falls_back_without_publishing_partial_moves() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    let huge = format!("{CHILDREN}?$skipToken={}", "x".repeat(MAX_CURSOR_BYTES));
    s.token("initial");
    s.first("a", vec![]);
    s.page(
        &poll,
        vec![json!({"id":"parent","folder":{}})],
        &done,
        false,
    );
    s.json(
        CHILDREN,
        json!({"value":[feed("a")],"@odata.nextLink":s.url(&huge)}),
    );
    s.item(tagged("a", "parent", "report.txt", "\"first\""));
    s.item(folder("parent", "New", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.page(DELTA, vec![feed("a")], &done, false);
    s.item(tagged("a", "parent", "report.txt", "\"first\""));
    s.item(folder("parent", "New", Some("root-id")));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);

    let source = s.source();
    let mut known = WorkerState::default();
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let first = known.list(&source, None, limits).await.unwrap();
    let fallback = known
        .list(&source, first.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    let pass = fallback.enumeration.unwrap();
    assert!(pass.first && !pass.complete && fallback.page.more);
    assert!(fallback.page.changes.is_empty() && fallback.page.skipped.is_empty());
    assert!(fallback.page.next_cursor.as_ref().unwrap().as_str().len() < 512);
    let flat = known
        .list(&source, fallback.page.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    let complete = flat.enumeration.unwrap();
    assert!(complete.complete && !complete.first && !flat.page.more);
    assert_eq!(complete.id, pass.id);
    assert!(
        matches!(&flat.page.changes[..], [DocChange::Moved { item, old_path }] if item.id == "drive:a" && old_path.as_str() == "report.txt" && item.path.as_str() == "New/report.txt")
    );
    s.verify();
}

#[tokio::test]
async fn oversized_outside_folder_inspection_skips_the_same_folder_on_replacement() {
    verify_outside_folder_fallback(false).await;
}

#[tokio::test]
async fn deep_outside_folder_inspection_skips_the_same_folder_on_replacement() {
    verify_outside_folder_fallback(true).await;
}

async fn verify_outside_folder_fallback(at_depth_limit: bool) {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skipToken=next");
    let done = format!("{DELTA}?token=done");
    let wrapper = folder("wrapper", "Wrapper", Some("root-id"));
    let outside_folder = |depth: usize| {
        let parent = if depth == 0 {
            "wrapper".into()
        } else {
            format!("outside-{}", depth - 1)
        };
        let id = format!("outside-{depth}");
        folder(&id, &id, Some(&parent))
    };
    let outside = outside_folder(0);
    s.token("initial");
    s.page(DELTA, vec![], &next, true);
    s.page(&next, vec![outside.clone()], &done, false);
    s.item(outside.clone());
    s.item(wrapper.clone());
    s.item(folder("root-id", "root", None));
    if at_depth_limit {
        for depth in 0..128 {
            if (depth + 1) % 32 == 0 {
                s.page(&next, vec![outside.clone()], &done, false);
            }
            s.json(
                &format!("/v1.0/drives/drive/items/outside-{depth}/children"),
                json!({"value":[outside_folder(depth + 1)]}),
            );
        }
    } else {
        for depth in 0..4 {
            s.json(
                &format!("/v1.0/drives/drive/items/outside-{depth}/children"),
                json!({"value":[outside_folder(depth + 1)]}),
            );
        }
        let children = "/v1.0/drives/drive/items/outside-4/children";
        let huge = format!("{children}?$skipToken={}", "x".repeat(MAX_CURSOR_BYTES));
        let unknown: Vec<_> = (0..27)
            .map(|index| feed(&format!("unknown-{index}")))
            .collect();
        s.page(children, unknown, &huge, true);
    }
    s.page(DELTA, vec![], &next, true);
    // Delta repeats the independently listed descendants and their parent.
    // Neither route should inspect the outside subtree again.
    let mut replacement: Vec<_> = (0..=4).map(outside_folder).collect();
    replacement.push(wrapper.clone());
    s.page(&next, replacement, &done, false);
    s.item(outside.clone());
    s.item(wrapper.clone());
    s.item(folder("root-id", "root", None));
    for depth in 1..=4 {
        s.item(outside_folder(depth));
        s.item(outside_folder(depth - 1));
    }
    s.item(wrapper);
    s.json(
        "/v1.0/drives/drive/items/wrapper/children",
        json!({"value":[outside]}),
    );

    let source = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "drive".into(),
            folder_id: Some("selected".into()),
        },
    );
    let mut known = WorkerState::default();
    let opening = known.list(&source, None, LIMITS).await.unwrap();
    let original = opening.enumeration.unwrap();
    let mut cursor = opening.page.next_cursor;
    if at_depth_limit {
        for _ in 0..4 {
            let page = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
            let pass = page.enumeration.unwrap();
            assert_eq!(pass.id, original.id);
            assert!(!pass.first && !pass.complete && page.page.more);
            cursor = page.page.next_cursor;
        }
    }
    let fallback = known.sync(&source, cursor.as_ref(), LIMITS).await.unwrap();
    assert_eq!(fallback.superseded_pass_id(), Some(original.id.as_str()));
    let opening = fallback.listing.listing;
    let replacement = opening.enumeration.unwrap();
    assert!(replacement.first && !replacement.complete && opening.page.more);
    let cursor = opening.page.next_cursor.as_ref().unwrap();
    let state: Value = serde_json::from_str(cursor.as_str()).unwrap();
    assert_eq!(
        state["recovery"],
        json!({
            "restarts":1,
            "confirmed_gone":[],
            "moved_out":[fingerprint(&("drive", "outside-0")).unwrap()],
        }),
        "depth limit: {at_depth_limit}"
    );
    assert_eq!(state["work"]["folders"], json!([]));
    let flat = known.list(&source, Some(cursor), LIMITS).await.unwrap();
    let last = known
        .list(&source, flat.page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let complete = last.enumeration.unwrap();
    assert_eq!(complete.id, replacement.id);
    assert!(complete.complete && !last.page.more);
    assert!(complete.seen.is_empty() && last.page.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn an_oversized_vendor_position_cannot_be_returned_as_a_cursor() {
    let mut s = Script::start().await;
    s.token("initial");
    let next = format!("{DELTA}?$skiptoken={}", "x".repeat(MAX_CURSOR_BYTES));
    s.page(DELTA, vec![], &next, true);
    let source = s.source();
    let mut known = WorkerState::default();
    assert_eq!(
        known.list(&source, None, LIMITS).await,
        Err(DocError::TooLarge)
    );
    assert!(known.items.is_empty());
    s.verify();
}

#[tokio::test]
async fn permission_pages_preserve_source_principal_kinds_and_exclude_restricted_links() {
    let mut s = Script::start().await;
    s.token("initial");
    s.page(
        DELTA,
        vec![feed("a")],
        &format!("{DELTA}?token=poll"),
        false,
    );
    s.item(tagged("a", "root-id", "report.txt", "\"first\""));
    s.item(folder("root-id", "root", None));
    let acl = "/v1.0/drives/drive/items/a/permissions";
    let next = "/v1.0/drives/drive/items('a')/permissions/?$skipToken=permissions-2".to_owned();
    s.json(acl, json!({"value": [
        {"id":"group-permission", "roles":["write"], "grantedToV2":{"group":{"id":"group-id"}},
            "expirationDateTime":"0001-01-01T00:00:00Z"},
        {"id":"anon", "roles":["read"], "link":{"scope":"anonymous", "type":"view", "webUrl":"https://example.com/fictional-link"}},
        {"id":"org", "roles":["write"], "link":{"scope":"organization", "type":"edit"}}
    ], "@odata.nextLink":s.url(&next)}));
    s.json(&next, json!({"value": [
        grant("person"), grant("person"),
        {"id":"site-person", "roles":["read"], "grantedToV2":{"siteUser":{"id":"7"}}},
        {"id":"modern-site-group", "roles":["read"], "grantedToV2":{"sharePointGroup":{"id":"sharepoint-group-id"},"siteGroup":{"id":"6"}}},
        {"id":"sitegroup", "roles":["owner"], "grantedToV2":{"siteGroup":{"id":"5"}}},
        {"id":"expired", "roles":["read"], "expirationDateTime":"2000-01-01T00:00:00Z","grantedToV2":{"user":{"id":"expired-user"}}},
        {"id":"link-existing-access", "roles":["read"], "link":{"scope":"existingAccess", "type":"view"}},
        {"id":"view-only", "roles":["read"], "link":{"scope":"organization", "type":"view", "preventsDownload":true}},
        {"id":"app", "roles":["read"], "grantedToV2":{"application":{"id":"app-owner"}}}
    ]}));

    let source = s.source();
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let principals = &upsert(&page).read_principals;
    let actual: Vec<_> = principals.iter().map(|p| (p.kind, p.id.as_str())).collect();
    assert_eq!(
        actual,
        [
            (PrincipalKind::User, "person"),
            (PrincipalKind::User, "site-user:drive:7"),
            (PrincipalKind::Group, "group-id"),
            (PrincipalKind::Group, "sharepoint-group-id"),
            (PrincipalKind::Group, "site-group:drive:5"),
            (PrincipalKind::Link, "anonymous:drive:a:anon"),
            (PrincipalKind::Link, "organization:drive:a:org"),
        ]
    );
    assert!(!page
        .next_cursor
        .unwrap()
        .as_str()
        .contains("fictional-link"));
    s.verify();
}

#[tokio::test]
async fn retry_after_on_503_waits_and_over_budget_509_delay_is_returned() {
    let mut s = Script::start().await;
    s.token("initial");
    s.graph(
        DELTA,
        with_header(
            error(StatusCode::SERVICE_UNAVAILABLE, "serviceNotAvailable"),
            "retry-after",
            "1",
        ),
    );
    let poll = format!("{DELTA}?token=poll");
    s.page(DELTA, vec![], &poll, false);
    s.graph(
        &poll,
        with_header(
            error(StatusCode::from_u16(509).unwrap(), "bandwidthLimitExceeded"),
            "retry-after",
            "20",
        ),
    );
    for _ in 0..2 {
        s.graph(
            &poll,
            with_header(
                error(StatusCode::from_u16(509).unwrap(), "bandwidthLimitExceeded"),
                "retry-after",
                "invalid",
            ),
        );
    }
    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(20)
        })
    );
    assert_eq!(
        source
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Throttled {
            retry_after: Duration::ZERO
        })
    );
    assert!(
        s.fake.requests()[2].received_at - s.fake.requests()[1].received_at
            >= Duration::from_secs(1)
    );
    s.verify();
}

#[tokio::test]
async fn missing_download_etag_is_accepted_and_streaming_overflow_is_refused() {
    let mut s = Script::start().await;
    s.token("initial");
    s.first("a", vec![]);
    let metadata = tagged("a", "root-id", "report.txt", "\"first\"");
    s.content(metadata.clone(), None, "text/plain", "one");
    s.item(metadata.clone());
    let chunks = tokio_stream::iter([Ok::<_, std::io::Error>("12345"), Ok("67890")]);
    s.content(
        metadata,
        Some("\"first\""),
        "text/plain",
        axum::body::Body::from_stream(chunks),
    );
    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let item = upsert(&first);
    assert_eq!(source.fetch(item, LIMITS).await.unwrap().bytes, b"one");
    assert_eq!(
        source
            .fetch(
                item,
                DocLimits {
                    max_bytes: 6,
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::TooLarge)
    );
    s.verify();
}

#[tokio::test]
async fn managed_wrong_tenant_and_disallowed_host_stop_before_graph() {
    let mut s = Script::start().await;
    let source = open(
        &s.fake,
        Kind::SharePoint,
        drive_scope(),
        Auth::ManagedIdentity {
            client_id: Some(CLIENT),
        },
        vec![],
    );
    assert_eq!(
        source.list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    s.token_for(Uuid::from_u128(4), MARKER);
    assert_eq!(
        s.source().list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert!(!format!("{:?}", s.source()).contains(MARKER));
    s.verify();
}

struct CredentialFile(PathBuf);

impl CredentialFile {
    fn new(content: impl AsRef<[u8]>) -> Self {
        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&target).unwrap();
        let path = target.join(format!("msgraph-test-{}.fixture", Uuid::new_v4()));
        std::fs::write(&path, content).unwrap();
        Self(path)
    }
}

impl Drop for CredentialFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).unwrap();
    }
}

fn oauth_source(fake: &FakeHttp, auth: Auth) -> GraphSource {
    open(
        fake,
        Kind::SharePoint,
        drive_scope(),
        auth,
        vec!["127.0.0.1".into()],
    )
}

fn oauth_token(fake: &FakeHttp, value: &str) {
    fake.push(ScriptedResponse::json(
        json!({ "token_type":"Bearer", "expires_in": 3599,
        "ext_expires_in":3599, "access_token":value }),
    ));
}

fn empty_delta(fake: &FakeHttp) {
    let link = fake.base_url.join(&format!("{DELTA}?token=poll")).unwrap();
    fake.push(ScriptedResponse::json(
        json!({"value":[], "@odata.deltaLink": link.as_str()}),
    ));
}

fn oauth_form(fake: &FakeHttp, index: usize) -> BTreeMap<String, String> {
    let records = fake.requests();
    let request = &records[index];
    assert_eq!(request.method, Method::POST);
    assert_eq!(
        request.path_and_query,
        format!("/{TENANT}/oauth2/v2.0/token")
    );
    assert_eq!(
        request.headers.get("content-type").unwrap(),
        "application/x-www-form-urlencoded"
    );
    assert!(request.headers.get("authorization").is_none());
    let mut form = fake.base_url.clone();
    form.set_query(Some(std::str::from_utf8(&request.body).unwrap()));
    let mut form: BTreeMap<_, _> = form.query_pairs().into_owned().collect();
    assert_eq!(
        form.remove("client_id").as_deref(),
        Some(CLIENT.to_string().as_str())
    );
    assert_eq!(
        form.remove("grant_type").as_deref(),
        Some("client_credentials")
    );
    assert_eq!(
        form.remove("scope").as_deref(),
        Some("https://graph.microsoft.com/.default")
    );
    form
}

fn graph_get(fake: &FakeHttp, index: usize, expected: &str) {
    let records = fake.requests();
    assert_eq!(records[index].method, Method::GET);
    assert!(records[index].path_and_query.starts_with(DELTA));
    assert!(records[index].body.is_empty());
    assert_eq!(
        records[index].headers.get("authorization").unwrap(),
        format!("Bearer {expected}").as_str()
    );
}

#[tokio::test]
async fn client_secret_exchange_is_read_only_and_redacts_invalid_client() {
    let file = CredentialFile::new(b"fictional&credential\n");
    let fake = FakeHttp::start([]).await;
    oauth_token(&fake, "first-fictional-token");
    empty_delta(&fake);
    fake.push(error(
        StatusCode::UNAUTHORIZED,
        "InvalidAuthenticationToken",
    ));
    let mut denied =
        ScriptedResponse::json(json!({"error":"invalid_client","error_description":MARKER}));
    denied.status = StatusCode::BAD_REQUEST;
    fake.push(denied);

    let auth = Auth::ClientSecret {
        client_id: CLIENT,
        secret: SecretRef::File(file.0.clone()),
    };
    assert!(!format!("{auth:?}").contains(file.0.to_str().unwrap()));
    let source = oauth_source(&fake, auth);
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let denied = source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap_err();
    assert_eq!(denied, DocError::Denied);
    assert!(!format!("{denied:?} {denied}").contains(MARKER));
    for index in [0, 3] {
        let fields = oauth_form(&fake, index);
        assert!(
            fields.len() == 1
                && fields
                    .get("client_secret")
                    .is_some_and(|value| value == "fictional&credential")
        );
    }
    graph_get(&fake, 1, "first-fictional-token");
    graph_get(&fake, 2, "first-fictional-token");
    assert_eq!(fake.requests().len(), 4);
}

#[tokio::test]
async fn workload_identity_rereads_its_federated_assertion_on_refresh() {
    let file = CredentialFile::new(b"fictional-federated-assertion-one\r\n");
    let fake = FakeHttp::start([]).await;
    oauth_token(&fake, "first-fictional-token");
    empty_delta(&fake);
    fake.push(error(
        StatusCode::UNAUTHORIZED,
        "InvalidAuthenticationToken",
    ));
    oauth_token(&fake, "rotated-fictional-token");
    empty_delta(&fake);

    let source = oauth_source(
        &fake,
        Auth::WorkloadIdentity {
            client_id: CLIENT,
            assertion: SecretRef::File(file.0.clone()),
        },
    );
    let first = source.list_changes(None, LIMITS).await.unwrap();
    std::fs::write(&file.0, b"fictional-federated-assertion-two").unwrap();
    source
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    for (index, expected) in [
        (0, "fictional-federated-assertion-one"),
        (3, "fictional-federated-assertion-two"),
    ] {
        let fields = oauth_form(&fake, index);
        assert_eq!(fields.len(), 2);
        assert!(fields["client_assertion"] == expected);
        assert_eq!(
            fields["client_assertion_type"],
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
        );
    }
    graph_get(&fake, 1, "first-fictional-token");
    graph_get(&fake, 2, "first-fictional-token");
    graph_get(&fake, 4, "rotated-fictional-token");
    assert_eq!(fake.requests().len(), 5);
}

#[tokio::test]
async fn certificate_exchange_uses_a_signed_ps256_assertion_for_the_tenant_endpoint() {
    use rsa::{
        pkcs1::EncodeRsaPublicKey, pkcs8::EncodePrivateKey, rand_core::OsRng, RsaPrivateKey,
    };

    // Generate an ephemeral key so no private key is checked into a fixture.
    let key = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let pkcs8 = key.to_pkcs8_der().unwrap();
    let private = CredentialFile::new(pkcs8.as_bytes());
    // The fake authority needs the certificate bytes only for the thumbprint.
    let certificate_bytes = b"fictional certificate thumbprint input";
    let certificate = CredentialFile::new(certificate_bytes);
    let fake = FakeHttp::start([]).await;
    oauth_token(&fake, "certificate-fictional-token");
    empty_delta(&fake);

    let source = oauth_source(
        &fake,
        Auth::Certificate {
            client_id: CLIENT,
            certificate_der: certificate.0.clone(),
            private_key_pkcs8_der: private.0.clone(),
        },
    );
    source.list_changes(None, LIMITS).await.unwrap();
    let fields = oauth_form(&fake, 0);
    assert_eq!(fields.len(), 2);
    assert_eq!(
        fields["client_assertion_type"],
        "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
    );
    let (message, signature) = fields["client_assertion"].rsplit_once('.').unwrap();
    let (header, claims) = message.split_once('.').unwrap();
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
    assert_eq!(header["alg"], "PS256");
    assert_eq!(
        header["x5t#S256"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(certificate_bytes))
    );
    assert_eq!(
        claims["aud"],
        fake.base_url
            .join(&format!("{TENANT}/oauth2/v2.0/token"))
            .unwrap()
            .as_str()
    );
    assert_eq!(claims["iss"], CLIENT.to_string());
    assert_eq!(claims["sub"], CLIENT.to_string());
    assert!(Uuid::parse_str(claims["jti"].as_str().unwrap()).is_ok());
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["nbf"].as_i64().unwrap(),
        300
    );
    let key_der = key.to_public_key().to_pkcs1_der().unwrap();
    ring::signature::UnparsedPublicKey::new(
        &ring::signature::RSA_PSS_2048_8192_SHA256,
        key_der.as_bytes(),
    )
    .verify(
        message.as_bytes(),
        &URL_SAFE_NO_PAD.decode(signature).unwrap(),
    )
    .unwrap();
    graph_get(&fake, 1, "certificate-fictional-token");
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test]
async fn latest_delta_occurrence_cancels_an_earlier_tombstone() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let next = format!("{DELTA}?$skiptoken=next");
    s.token("initial");
    s.first("a", vec![]);
    s.page(
        &poll,
        vec![json!({"id":"a","deleted":{"state":"deleted"}})],
        &next,
        true,
    );
    s.item(tagged("a", "root-id", "report.txt", "\"first\""));
    s.page(
        &next,
        vec![json!({"id":"a","deleted":{"state":"deleted"}}), feed("a")],
        &format!("{DELTA}?token=done"),
        false,
    );
    s.report("a", vec![]);
    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap().page;
    let second = known
        .list(&source, first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .page;
    assert!(second.more && second.changes.is_empty());
    let third = known
        .list(&source, second.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .page;
    assert!(!third.more && third.changes.is_empty());
    s.verify();
}

#[tokio::test]
async fn root_probe_accepts_documented_root_without_parent_and_does_not_claim_read_only_proof() {
    let mut s = Script::start().await;
    s.token("initial");
    let mut root = folder("root-id", "OneDrive", None);
    root.as_object_mut().unwrap().remove("parentReference");
    s.json("/v1.0/drives/drive/root", root);
    let source = s.source();
    let posture = source.probe().await.unwrap();
    assert!(
        !posture.read_only_proven && posture.granted_scopes.is_empty() && posture.warning.is_some()
    );
    assert_eq!(posture.identity, CLIENT.to_string());
    s.verify();
}

#[tokio::test]
async fn office_content_is_unchanged_and_download_redirect_must_pass_egress() {
    let mut s = Script::start().await;
    let mime = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    let mut docx = tagged("a", "root-id", "report.docx", "\"first\"");
    docx["file"]["mimeType"] = json!(mime);
    s.token("initial");
    s.page(
        DELTA,
        vec![feed("a")],
        &format!("{DELTA}?token=poll"),
        false,
    );
    s.item(docx.clone());
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    s.content(docx.clone(), Some("\"first\""), mime, &b"PK\0"[..]);
    s.item(docx.clone());
    s.item(docx);
    s.graph(
        "/v1.0/drives/drive/items/a/content",
        with_header(
            ScriptedResponse::new(StatusCode::FOUND, ""),
            "location",
            "https://unapproved.example/content?tempauth=fictional-download-marker",
        ),
    );
    let source = s.source();
    let first = source
        .list_sync_page(None, LIMITS, &mut WorkerState::default())
        .await
        .unwrap();
    assert!(first.listing.provenance.is_empty());
    let document = upsert(&first.listing.listing.page);
    assert_eq!(document.export_media_type, None);
    let outcome = source.fetch(document, LIMITS).await.unwrap();
    assert_eq!(outcome.bytes, b"PK\0");
    assert_eq!(outcome.media_type, mime);
    assert_eq!(
        source.fetch(document, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    s.verify();
}

#[tokio::test]
async fn cursor_cannot_be_reused_for_another_scope_or_follow_another_drive() {
    let mut s = Script::start().await;
    s.token("initial");
    s.first("a", vec![]);
    s.page(
        &format!("{DELTA}?token=poll"),
        vec![],
        "/v1.0/drives/other/root/delta?token=elsewhere",
        true,
    );
    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    let cursor = first.next_cursor.as_ref();
    let other = managed(
        &s.fake,
        Scope::Drive {
            drive_id: "other".into(),
            folder_id: None,
        },
    );
    assert_eq!(
        other.list_changes(cursor, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(
        source.list_changes(cursor, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    s.verify();
}

#[tokio::test]
async fn first_sync_checkpoints_unread_ids_in_a_large_graph_page() {
    let mut s = Script::start().await;
    let next = format!("{DELTA}?$skiptoken=page-2");
    let done = format!("{DELTA}?token=complete");
    let ids: Vec<_> = (0..42).map(|index| format!("item-{index:02}")).collect();
    s.token("initial");
    let limits = DocLimits {
        max_items: 13,
        ..LIMITS
    };
    for (index, batch) in ids[..40].chunks(limits.max_items).enumerate() {
        if index == 1 {
            s.token("reopened");
        }
        s.page(
            DELTA,
            ids[..40].iter().map(|id| feed(id)).collect(),
            &next,
            true,
        );
        for (offset, id) in batch.iter().enumerate() {
            s.item(tagged(id, "root-id", &format!("{id}.txt"), "\"first\""));
            if offset == 0 {
                s.item(folder("root-id", "root", None));
            }
            s.acl(id, vec![]);
        }
    }
    s.page(
        &next,
        ids[40..].iter().map(|id| feed(id)).collect(),
        &done,
        false,
    );
    s.report(&ids[40], vec![]);
    s.item(tagged(&ids[41], "root-id", "last.txt", "\"first\""));
    s.acl(&ids[41], vec![]);

    let mut source = s.source();
    let mut cursor = None;
    let mut listed = Vec::new();
    let mut known = WorkerState::default();
    let mut pass_id = None;
    for (index, expected_count) in [13, 13, 13, 1, 2].into_iter().enumerate() {
        let listing = known.list(&source, cursor.as_ref(), limits).await.unwrap();
        let pass = listing.enumeration.unwrap();
        assert_eq!(pass.first, index == 0);
        assert_eq!(pass.complete, index == 4);
        assert_eq!(&pass.id, pass_id.get_or_insert_with(|| pass.id.clone()));
        let page = listing.page;
        let value = page.next_cursor.as_ref().unwrap().as_str();
        assert!(value.len() < 512 && !value.contains("item-"));
        assert_eq!(page.changes.len(), expected_count);
        assert_eq!(page.more, index < 4);
        page.validate(cursor.as_ref(), limits.max_items).unwrap();
        for change in page.changes {
            let DocChange::Upsert { item } = change else {
                panic!("initial scan must list files")
            };
            listed.push(item.id);
        }
        let persisted = serde_json::to_string(&page.next_cursor).unwrap();
        cursor = serde_json::from_str(&persisted).unwrap();
        if index == 0 {
            source = s.source();
        }
    }
    assert_eq!(
        listed,
        ids.iter()
            .map(|id| format!("drive:{id}"))
            .collect::<Vec<_>>()
    );
    s.verify();
}

fn hosted_source(
    fake: &FakeHttp,
    endpoint: Option<String>,
    identity_header: Option<String>,
    hosts: Vec<String>,
) -> GraphSource {
    GraphSource::open(
        Config {
            kind: Kind::OneDrive,
            tenant_id: TENANT,
            scope: drive_scope(),
            auth: Auth::ManagedIdentity {
                client_id: Some(CLIENT),
            },
            allow_hosts: hosts,
        },
        Endpoints {
            graph: fake.base_url.clone(),
            authority: fake.base_url.clone(),
            imds: fake.base_url.join(IMDS).unwrap(),
            hosted: HostedIdentitySource::Fixture {
                endpoint,
                header: identity_header,
            },
        },
        RetryPolicy::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn hosted_identity_uses_azure_local_token_protocol_and_keeps_header_off_graph() {
    let graph = FakeHttp::start([]).await;
    let platform = FakeHttp::start([]).await;
    let token = jwt(TENANT, "hosted-identity");
    for path in ["/MSI/token", "/identity/token"] {
        platform.push(ScriptedResponse::json(
            json!({"access_token": token, "expires_on": (Utc::now().timestamp() + 3600).to_string(),
            "resource":"https://graph.microsoft.com/", "token_type":"Bearer", "client_id":CLIENT}),
        ));
        empty_delta(&graph);
        let source = hosted_source(
            &graph,
            Some(platform.base_url.join(path).unwrap().into()),
            Some(MARKER.into()),
            vec!["127.0.0.1".into()],
        );
        source.list_changes(None, LIMITS).await.unwrap();
    }
    assert_eq!(platform.requests().len(), 2);
    assert_eq!(graph.requests().len(), 2);
    for (index, path) in ["/MSI/token", "/identity/token"].into_iter().enumerate() {
        let call = &platform.requests()[index];
        let url = platform.base_url.join(&call.path_and_query).unwrap();
        let params: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(call.method, Method::GET);
        assert_eq!(url.path(), path);
        assert_eq!(params.len(), 3);
        assert_eq!(params["api-version"], "2019-08-01");
        assert_eq!(params["resource"], "https://graph.microsoft.com/");
        assert_eq!(params["client_id"], CLIENT.to_string());
        assert!(call.headers["x-identity-header"] == MARKER);
        assert!(!call.headers.contains_key("metadata"));
        assert!(!call.headers.contains_key("authorization"));
        assert!(call.body.is_empty());
        graph_get(&graph, index, &token);
        assert!(!graph.requests()[index]
            .headers
            .contains_key("x-identity-header"));
    }
}

#[tokio::test]
async fn hosted_identity_configuration_denials_precede_any_credential_request() {
    let graph = FakeHttp::start([]).await;
    let local = graph.base_url.join("/MSI/token").unwrap().to_string();
    let mut unapproved = graph.base_url.join("/MSI/token").unwrap();
    unapproved.set_host(Some("localhost")).unwrap();
    let mut credential_url = graph.base_url.join("/MSI/token").unwrap();
    credential_url.set_username("fictional").unwrap();
    for (endpoint, header, expected) in [
        (Some(local.clone()), None, DocError::Denied),
        (None, Some(MARKER), DocError::Denied),
        (Some(local.clone()), Some("\r\ninvalid"), DocError::Denied),
        (Some("not a URL".into()), Some(MARKER), DocError::Invalid),
        (Some(unapproved.into()), Some(MARKER), DocError::OutOfScope),
        (
            Some(credential_url.into()),
            Some(MARKER),
            DocError::OutOfScope,
        ),
        (
            Some(format!("{local}?resource=other")),
            Some(MARKER),
            DocError::OutOfScope,
        ),
        (
            Some("https://example.com/token".into()),
            Some(MARKER),
            DocError::OutOfScope,
        ),
    ] {
        let source = hosted_source(
            &graph,
            endpoint,
            header.map(str::to_owned),
            vec!["127.0.0.1".into(), "example.com".into()],
        );
        let error = source.list_changes(None, LIMITS).await.unwrap_err();
        assert_eq!(error, expected);
        assert!(!format!("{error} {error:?} {source:?}").contains(MARKER));
    }
    assert!(graph.requests().is_empty());
}

#[tokio::test]
async fn unusable_hosted_tokens_and_redirects_are_refused_before_graph() {
    let graph = FakeHttp::start([]).await;
    let platform = FakeHttp::start([]).await;
    let token = jwt(TENANT, "hosted-identity");
    let expiry = (Utc::now().timestamp() + 3600).to_string();
    let endpoint = platform.base_url.join("/MSI/token").unwrap().to_string();
    let mut cases = vec![
        (
            json!({"access_token":token,"token_type":"Bearer","expires_on":"1"}),
            DocError::Denied,
        ),
        (
            json!({"access_token":token,"token_type":"Bearer","expires_on":"invalid"}),
            DocError::Denied,
        ),
        (
            json!({"access_token":token,"token_type":"Bearer"}),
            DocError::Denied,
        ),
        (
            json!({"access_token":token,"token_type":"Other","expires_on":expiry}),
            DocError::Denied,
        ),
    ]
    .into_iter()
    .map(|(body, reason)| (ScriptedResponse::json(body), reason))
    .collect::<Vec<_>>();
    cases.push((
        with_header(
            ScriptedResponse::new(StatusCode::FOUND, ""),
            "location",
            graph.base_url.as_str(),
        ),
        DocError::Invalid,
    ));
    for (reply, expected) in cases {
        platform.push(reply);
        let source = hosted_source(
            &graph,
            Some(endpoint.clone()),
            Some(MARKER.into()),
            vec!["127.0.0.1".into()],
        );
        assert_eq!(source.list_changes(None, LIMITS).await, Err(expected));
    }
    assert!(graph.requests().is_empty());
    assert_eq!(platform.requests().len(), 5);
}

#[tokio::test]
async fn invalid_configuration_limits_and_cursors_do_not_issue_requests() {
    let s = Script::start().await;
    for (kind, tenant_id, scope) in [
        (Kind::OneDrive, Uuid::nil(), drive_scope()),
        (
            Kind::OneDrive,
            TENANT,
            Scope::Site {
                site_id: SITE.into(),
            },
        ),
        (
            Kind::SharePoint,
            TENANT,
            Scope::Site {
                site_id: "root".into(),
            },
        ),
        (
            Kind::SharePoint,
            TENANT,
            Scope::Drive {
                drive_id: "../other".into(),
                folder_id: None,
            },
        ),
        (
            Kind::SharePoint,
            TENANT,
            Scope::Drive {
                drive_id: "drive".into(),
                folder_id: Some("..".into()),
            },
        ),
    ] {
        assert!(matches!(
            GraphSource::new(Config {
                kind,
                tenant_id,
                scope,
                auth: Auth::ManagedIdentity { client_id: None },
                allow_hosts: vec![]
            }),
            Err(DocError::Invalid)
        ));
    }
    let source = s.source();
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new("{broken")), LIMITS)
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
    assert_eq!(
        source
            .list_changes(
                None,
                DocLimits {
                    timeout: Duration::ZERO,
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::Unavailable)
    );
    s.verify();
}

#[tokio::test]
async fn invalid_delta_and_resync_links_never_advance_coverage() {
    let mut s = Script::start().await;
    s.token("initial");
    let next = format!("{DELTA}?$skiptoken=first");
    let mut first_page = s.fake.base_url.join(DELTA).unwrap();
    first_page
        .query_pairs_mut()
        .append_pair("$top", "100")
        .append_pair(
            "$select",
            "id,file,folder,root,deleted,remoteItem,package,eTag,cTag,parentReference,name",
        );
    let done = format!("{DELTA}?token=done");
    let bad_restart = s.url("/v1.0/drives/other/root/delta?token=restart");
    let cases = vec![
        (
            ScriptedResponse::new(StatusCode::OK, "broken-json"),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(json!({"value":[]})),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(
                json!({"value":[], "@odata.nextLink":s.url(&next), "@odata.deltaLink":s.url(&done)}),
            ),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(
                json!({"value":[{"id":"../other"}], "@odata.deltaLink":s.url(&done)}),
            ),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(json!({"value":[], "@odata.nextLink":first_page.as_str()})),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(
                json!({"value":[], "@odata.deltaLink":s.url(&format!("{DELTA}?token=latest"))}),
            ),
            DocError::OutOfScope,
        ),
        (
            ScriptedResponse::json(
                json!({"value":[], "@odata.deltaLink":s.url(&format!("{DELTA}?access_token={MARKER}"))}),
            ),
            DocError::OutOfScope,
        ),
        (
            with_header(
                error(StatusCode::GONE, "resyncChangesApplyDifferences"),
                "location",
                &bad_restart,
            ),
            DocError::OutOfScope,
        ),
    ];
    let mut expected = Vec::new();
    for (response, reason) in cases {
        s.graph(DELTA, response);
        expected.push(reason);
    }
    for _ in 0..2 {
        s.graph(DELTA, error(StatusCode::GONE, "resyncRequired"));
    }
    expected.push(DocError::Unavailable);
    let source = s.source();
    for reason in expected {
        assert_eq!(source.list_changes(None, LIMITS).await, Err(reason));
    }
    s.verify();
}

#[tokio::test]
async fn inconsistent_metadata_and_acl_paging_refuse_the_page() {
    let mut s = Script::start().await;
    s.token("initial");
    let poll = format!("{DELTA}?token=poll");
    let item_path = "/v1.0/drives/drive/items/a";
    let acl = "/v1.0/drives/drive/items/a/permissions";
    for attempt in 0..5 {
        s.page(DELTA, vec![feed("a")], &poll, false);
        match attempt {
            0 => s.graph(item_path, error(StatusCode::NOT_FOUND, "itemNotFound")),
            1 => {
                let mut metadata = tagged("a", "root-id", "report.txt", "\"first\"");
                metadata["parentReference"]["driveId"] = json!("other");
                s.json(item_path, metadata);
            }
            2 => s.item(tagged("a", "a", "report.txt", "\"first\"")),
            3 => {
                s.item(tagged("a", "root-id", "report.txt", "\"first\""));
                s.item(folder("root-id", "root", None));
                s.json(
                    acl,
                    json!({"value":[grant("person")], "@odata.nextLink":s.url(acl)}),
                );
            }
            _ => {
                let mut metadata = tagged("a", "root-id", "report.txt", "\"first\"");
                metadata.as_object_mut().unwrap().remove("eTag");
                metadata.as_object_mut().unwrap().remove("cTag");
                s.item(metadata);
                s.item(folder("root-id", "root", None));
            }
        }
    }
    let source = s.source();
    for reason in [
        DocError::Unavailable,
        DocError::OutOfScope,
        DocError::Invalid,
        DocError::Invalid,
    ] {
        assert_eq!(source.list_changes(None, LIMITS).await, Err(reason));
    }
    let missed = source.list_changes(None, LIMITS).await.unwrap();
    assert!(missed.changes.is_empty());
    assert_eq!(
        missed.skipped.as_slice(),
        [munarium_matrix_docsource::DocSkip {
            id: Some("drive:a".into()),
            reason: DocError::VersionChanged
        }]
    );
    s.verify();
}

#[tokio::test]
async fn fetch_refuses_partial_wrong_media_wrong_length_and_failed_preconditions() {
    let mut s = Script::start().await;
    s.token("initial");
    s.first("a", vec![]);
    let metadata = tagged("a", "root-id", "report.txt", "\"first\"");
    let bytes_response = |status, body| {
        with_header(
            with_header(
                ScriptedResponse::new(status, body),
                "content-type",
                "text/plain",
            ),
            "etag",
            "\"first\"",
        )
    };
    let expected = [
        (
            ScriptedResponse::new(StatusCode::FOUND, ""),
            DocError::Invalid,
        ),
        (
            error(StatusCode::NOT_FOUND, "itemNotFound"),
            DocError::VersionChanged,
        ),
        (
            error(StatusCode::PRECONDITION_FAILED, "preconditionFailed"),
            DocError::VersionChanged,
        ),
        (
            error(StatusCode::PAYLOAD_TOO_LARGE, "requestBodyTooLarge"),
            DocError::TooLarge,
        ),
        (
            bytes_response(StatusCode::PARTIAL_CONTENT, "one"),
            DocError::Invalid,
        ),
        (
            with_header(
                bytes_response(StatusCode::OK, "one"),
                "content-encoding",
                "gzip",
            ),
            DocError::UnsupportedMedia,
        ),
        (
            with_header(
                bytes_response(StatusCode::OK, "one"),
                "content-type",
                "application/pdf",
            ),
            DocError::UnsupportedMedia,
        ),
        (
            bytes_response(StatusCode::OK, "x"),
            DocError::VersionChanged,
        ),
    ];
    let mut reasons = Vec::new();
    for (response, reason) in expected {
        s.item(metadata.clone());
        s.graph("/v1.0/drives/drive/items/a/content", response);
        reasons.push(reason);
    }
    s.graph(
        "/v1.0/drives/drive/items/a",
        error(StatusCode::NOT_FOUND, "itemNotFound"),
    );
    reasons.push(DocError::VersionChanged);
    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    for reason in reasons {
        assert_eq!(source.fetch(upsert(&first), LIMITS).await, Err(reason));
    }
    s.verify();
}

#[tokio::test]
async fn unreadable_and_oversized_credential_files_never_reach_the_token_endpoint() {
    let fake = FakeHttp::start([]).await;
    let empty = CredentialFile::new([]);
    let not_text = CredentialFile::new([0xff]);
    let too_large = CredentialFile::new(vec![b'x'; 64 * 1024 + 1]);
    let missing = empty.0.with_extension("missing");
    for path in [
        empty.0.clone(),
        not_text.0.clone(),
        too_large.0.clone(),
        missing,
    ] {
        let source = oauth_source(
            &fake,
            Auth::WorkloadIdentity {
                client_id: CLIENT,
                assertion: SecretRef::File(path),
            },
        );
        assert_eq!(
            source.list_changes(None, LIMITS).await,
            Err(DocError::Denied)
        );
    }
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn matching_download_ctag_cannot_hide_an_etag_change() {
    let mut s = Script::start().await;
    s.token("initial");
    s.first("a", vec![]);
    let before = tagged("a", "root-id", "report.txt", "\"first\"");
    s.content(before.clone(), before["cTag"].as_str(), "text/plain", "two");
    let mut after = before;
    after["eTag"] = json!("\"changed-during-download\"");
    s.item(after);

    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        source.fetch(upsert(&first), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    s.verify();
}

#[tokio::test]
async fn feed_move_carries_version_and_acl_at_one_item_per_page() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let done = format!("{DELTA}?token=done");
    s.token("initial");
    s.first("a", vec![grant("user-removed-from-item")]);
    s.page(&poll, vec![feed("a")], &done, false);
    s.item(tagged("a", "root-id", "moved.txt", "\"second\""));
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);

    let source = s.source();
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let mut known = WorkerState::default();
    let first = known.list(&source, None, limits).await.unwrap().page;
    let cursor = first.next_cursor.as_ref().unwrap().as_str();
    for not_persisted in [
        "drive:a",
        "report.txt",
        "user-removed-from-item",
        "first",
        "text/plain",
    ] {
        assert!(!cursor.contains(not_persisted));
    }
    let moved = known
        .list(&source, first.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    assert!(moved.enumeration.is_none() && !moved.page.more);
    let [DocChange::Moved { old_path, item }] = moved.page.changes.as_slice() else {
        panic!("expected one complete move observation");
    };
    assert_eq!(old_path.as_str(), "report.txt");
    assert_eq!(item.path.as_str(), "moved.txt");
    assert_eq!(item.version, "\"second\"");
    assert!(item.read_principals.is_empty());
    s.verify();
}

#[tokio::test]
async fn large_inventory_completes_without_growing_the_cursor_and_rejects_oversized_input() {
    let mut s = Script::start().await;
    s.token("initial");
    let source = s.source();
    let cap = MAX_CURSOR_BYTES;
    assert_eq!(
        source
            .list_changes(Some(&Cursor::new("é".repeat(cap / 2 + 1))), LIMITS)
            .await,
        Err(DocError::TooLarge)
    );
    assert!(s.fake.requests().is_empty());

    let mut cursor: Option<Cursor> = None;
    let mut listed = 0;
    let mut known = WorkerState::default();
    for page in 0..16 {
        let request = if page == 0 {
            DELTA.into()
        } else {
            format!("{DELTA}?$skiptoken={page}")
        };
        let next = format!("{DELTA}?$skiptoken={}", page + 1);
        let ids: Vec<_> = (0..32)
            .map(|index| {
                format!(
                    "fictional-drive-item-{page:02}-{index:02}-{}",
                    "x".repeat(48)
                )
            })
            .collect();
        s.page(
            &request,
            ids.iter().map(|id| feed(id)).collect(),
            &next,
            page < 15,
        );
        for (index, id) in ids.iter().enumerate() {
            s.item(tagged(
                id,
                "root-id",
                &format!("report-{page:02}-{index:02}.txt"),
                "\"first\"",
            ));
            if index == 0 {
                s.item(folder("root-id", "root", None));
            }
            s.acl(id, vec![]);
        }
        let listing = known.list(&source, cursor.as_ref(), LIMITS).await.unwrap();
        assert_eq!(listing.page.changes.len(), 32);
        assert_eq!(listing.enumeration.unwrap().complete, page == 15);
        cursor = listing.page.next_cursor;
        assert!(cursor.as_ref().unwrap().as_str().len() < 512);
        listed += listing.page.changes.len();
    }
    assert_eq!(listed, 512);
    assert_eq!(known.items.len(), 512);
    s.verify();
}

#[test]
fn continuations_preserve_opaque_routes_without_accepting_latest_or_other_origins() {
    let source = GraphSource::new(Config {
        kind: Kind::OneDrive,
        tenant_id: TENANT,
        scope: drive_scope(),
        auth: Auth::ManagedIdentity { client_id: None },
        allow_hosts: vec!["graph.microsoft.com".into()],
    })
    .unwrap();
    let drive = Continuation::DriveDelta("drive");
    let opaque = "https://graph.microsoft.com/v1.0/drives('drive')/root/microsoft.graph.delta()?(token='old')&$top=100&vendorHint=%2F";
    let parsed = Url::parse(opaque).unwrap();
    assert_eq!(source.continuation(opaque, drive).unwrap(), parsed);
    for link in [
        "http://graph.microsoft.com/v1.0/drives/drive/delta?token=old",
        "https://example.com/v1.0/drives/drive/delta?token=old",
        "https://graph.microsoft.com:444/v1.0/drives/drive/delta?token=old",
        "https://graph.microsoft.com/beta/drives/drive/delta?token=old",
        "https://graph.microsoft.com/v1.0/drives/other/delta?token=old",
        "https://graph.microsoft.com/v1.0/drives('other')/delta()?token=old",
        "https://graph.microsoft.com/v1.0/drives/other/../drive/delta?token=old",
        "https://graph.microsoft.com/v1.0/drives/drive/root/%2e%2E/delta?token=old",
        "https://graph.microsoft.com/v1.0/drives/drive/root/./delta?token=old",
        "https://fictional-user@graph.microsoft.com/v1.0/drives/drive/delta?token=old",
        "https://:fictional-password@graph.microsoft.com/v1.0/drives/drive/delta?token=old",
        "https://@graph.microsoft.com/v1.0/drives/drive/delta?token=old",
        "https://graph.microsoft.com/v1.0/drives/drive/delta?$DeltaToken=Latest",
        "https://graph.microsoft.com/v1.0/drives/drive/delta(token='latest')",
        "https://graph.microsoft.com/v1.0/drives/drive/delta?(Token='latest')&$top=100",
    ] {
        assert_eq!(source.continuation(link, drive), Err(DocError::OutOfScope));
    }
}

#[tokio::test]
async fn library_and_permission_pages_refuse_links_outside_their_collection() {
    let mut s = Script::start().await;
    let libraries = format!("/v1.0/sites/{SITE}/drives");
    s.token("site");
    for path in [
        format!(
            "/v1.0/sites/{}/drives?token=next",
            SITE.replace("contoso", "other")
        ),
        format!("/v1.0/sites/{SITE}/lists?token=next"),
        format!("/v1.0/sites/{SITE}/lists/%2e%2e/drives?token=next"),
    ] {
        let link = format!("{}{path}", s.fake.base_url.as_str().trim_end_matches('/'));
        s.json(
            &libraries,
            json!({"value":[{"id":"drive"}], "@odata.nextLink":link}),
        );
    }
    let site = managed(
        &s.fake,
        Scope::Site {
            site_id: SITE.into(),
        },
    );
    for _ in 0..3 {
        assert_eq!(
            site.list_changes(None, LIMITS).await,
            Err(DocError::OutOfScope)
        );
    }

    s.token("drive");
    let permissions = "/v1.0/drives/drive/items/a/permissions";
    let outside_permissions = [
        "/v1.0/drives/drive/items/b/permissions?$skipToken=next",
        "/v1.0/drives('drive')/items/b/permissions?$skipToken=next",
        "/v1.0/drives('drive')/items('b')/permissions?$skipToken=next",
        "/v1.0/drives/drive/items/a/children?$skipToken=next",
    ];
    for path in outside_permissions {
        s.page(
            DELTA,
            vec![feed("a")],
            &format!("{DELTA}?token=poll"),
            false,
        );
        s.item(tagged("a", "root-id", "report.txt", "\"first\""));
        s.item(folder("root-id", "root", None));
        s.page(permissions, vec![grant("person")], path, true);
    }
    let drive = s.source();
    for _ in outside_permissions {
        assert_eq!(
            drive.list_changes(None, LIMITS).await,
            Err(DocError::OutOfScope)
        );
    }
    s.verify();
}

#[tokio::test]
async fn incomplete_links_remain_unclassified_and_opaque_permission_ids_are_preserved() {
    let mut s = Script::start().await;
    s.token("initial");
    s.first("a", vec![
        json!({"id":"missing-scope","roles":["read"],"link":{"type":"view"}}),
        json!({"id":"missing-type","roles":["read"],"link":{"scope":"organization"}}),
        json!({"id":"opaque+//==","roles":["read"],"link":{"scope":"organization","type":"view","preventsDownload":null}}),
        json!({"id":"missing-role","link":{"scope":"anonymous","type":"view"}}),
    ]);
    let page = s.source().list_changes(None, LIMITS).await.unwrap();
    let principals = &upsert(&page).read_principals;
    assert_eq!(principals.len(), 3);
    assert!(principals.iter().all(|p| p.kind == PrincipalKind::Link));
    assert_eq!(principals[0].id, "organization:drive:a:opaque+//==");
    assert!(principals[1..]
        .iter()
        .all(|p| p.id.starts_with("unclassified:drive:a:")));
    assert_ne!(principals[1].id, principals[2].id);
    s.verify();
}

#[tokio::test]
async fn named_link_recipient_revocation_changes_acl_without_granting_direct_user_access() {
    let mut s = Script::start().await;
    s.token("initial");
    let poll = format!("{DELTA}?token=poll");
    let next = format!("{DELTA}?token=next");
    let done = format!("{DELTA}?token=done");
    let permission = |field: &str, users: &[&str]| {
        let identities: Vec<_> = users.iter().map(|id| json!({"user":{"id":id}})).collect();
        json!({"id":"same-link","roles":["read"],"link":{"scope":"users","type":"view"},field:identities})
    };
    s.first("a", vec![permission("grantedToIdentitiesV2", &["b", "a"])]);
    s.page(&poll, vec![feed("a")], &next, false);
    s.report("a", vec![permission("grantedToIdentities", &["a", "b"])]);
    s.page(&next, vec![feed("a")], &done, false);
    s.report("a", vec![permission("grantedToIdentitiesV2", &["a"])]);
    let source = s.source();
    let mut known = WorkerState::default();
    let first = known.list(&source, None, LIMITS).await.unwrap().page;
    let reorder = known
        .list(&source, first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .page;
    assert!(reorder.changes.is_empty());
    let revoked = known
        .list(&source, reorder.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap()
        .page;
    let [DocChange::AccessChanged { item }] = revoked.changes.as_slice() else {
        panic!("expected recipient removal")
    };
    assert_eq!(item.read_principals.len(), 1);
    assert_eq!(item.read_principals[0].kind, PrincipalKind::Link);
    assert!(item.read_principals[0].id.starts_with("users:drive:a:"));
    assert!(item.read_principals[0].id.ends_with(":same-link"));
    assert_ne!(upsert(&first).read_principals, item.read_principals);
    s.verify();
}

#[tokio::test]
async fn download_checks_graph_hashes_and_recognizable_strong_tags() {
    let mut s = Script::start().await;
    s.token("initial");
    s.page(
        DELTA,
        vec![feed("a")],
        &format!("{DELTA}?token=poll"),
        false,
    );
    let mut metadata = tagged(
        "a",
        "root-id",
        "report.txt",
        "\"{86EB4C8E-D20D-46B9-AD41-23B8868DDA8A},1\"",
    );
    metadata["file"]["hashes"] = json!({"quickXorHash":"b3BDGQAAAAAAAAAAAwAAAAAAAAA=", "sha256Hash":"7692C3AD3540BB803C020B3AEE66CD8887123234EA0C6E7143C0ADD73FF431ED"});
    s.item(metadata.clone());
    s.item(folder("root-id", "root", None));
    s.acl("a", vec![]);
    for tag in [
        Some("\"{86eb4c8e-d20d-46b9-ad41-23b8868dda8a},1\""),
        Some("\"cdn-specific-marker\""),
        None,
    ] {
        s.content(metadata.clone(), tag, "text/plain", "one");
        s.item(metadata.clone());
    }
    s.content(
        metadata.clone(),
        Some("\"{86eb4c8e-d20d-46b9-ad41-23b8868dda8a},2\""),
        "text/plain",
        "one",
    );
    for (key, wrong) in [
        ("quickXorHash", "AAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned()),
        ("sha256Hash", "00".repeat(32)),
    ] {
        let mut changed_hash = metadata.clone();
        changed_hash["file"]["hashes"][key] = json!(wrong);
        s.content(metadata.clone(), None, "text/plain", "one");
        s.item(changed_hash);
    }
    s.content(metadata.clone(), None, "text/plain", "two");
    s.item(metadata);
    let source = s.source();
    let first = source.list_changes(None, LIMITS).await.unwrap();
    for _ in 0..3 {
        assert_eq!(
            source.fetch(upsert(&first), LIMITS).await.unwrap().bytes,
            b"one"
        );
    }
    for _ in 0..4 {
        assert_eq!(
            source.fetch(upsert(&first), LIMITS).await,
            Err(DocError::VersionChanged)
        );
    }
    s.verify();
}

#[tokio::test]
async fn managed_identity_passes_opaque_and_claimless_tokens_to_graph() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    let no_tid = format!(
        "{}.{}.fictional-signature",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#),
        URL_SAFE_NO_PAD.encode("{}")
    );
    for token in ["opaque-fictional-token", no_tid.as_str()] {
        s.token_value(token);
        s.page(DELTA, vec![], &poll, false);
        s.source().list_changes(None, LIMITS).await.unwrap();
    }
    s.verify();
}

#[tokio::test]
async fn imds_retries_transient_statuses_and_exhausted_update_statuses_are_unavailable() {
    let mut s = Script::start().await;
    let poll = format!("{DELTA}?token=poll");
    for status in [
        StatusCode::NOT_FOUND,
        StatusCode::GONE,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        s.response(
            IMDS,
            None,
            with_header(error(status, "temporarilyUnavailable"), "retry-after", "0"),
        );
        s.token("replacement");
        s.page(DELTA, vec![], &poll, false);
        s.source().list_changes(None, LIMITS).await.unwrap();
    }
    for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
        for _ in 0..2 {
            s.response(IMDS, None, error(status, "updating"));
        }
        assert_eq!(
            s.source().list_changes(None, LIMITS).await,
            Err(DocError::Unavailable)
        );
    }
    let requests = s.fake.requests();
    for (first, second) in [(0, 1), (3, 4), (6, 7), (9, 10), (12, 13), (14, 15)] {
        assert!(
            requests[second].received_at - requests[first].received_at >= Duration::from_secs(1)
        );
    }
    s.response(IMDS, None, error(StatusCode::GONE, "updating"));
    let short = DocLimits {
        timeout: Duration::from_millis(800),
        ..LIMITS
    };
    assert_eq!(
        s.source().list_changes(None, short).await,
        Err(DocError::Unavailable)
    );
    s.verify();
}

#[tokio::test]
async fn imds_retries_body_timeouts_without_spending_the_entire_operation_deadline() {
    let mut s = Script::start().await;
    let (_sender, receiver) =
        tokio::sync::mpsc::channel::<std::result::Result<&'static str, std::io::Error>>(1);
    s.response(
        IMDS,
        None,
        ScriptedResponse::new(
            StatusCode::OK,
            axum::body::Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver)),
        ),
    );
    s.token("after-timeout");
    s.page(DELTA, vec![], &format!("{DELTA}?token=poll"), false);
    let started = Instant::now();
    s.source().list_changes(None, LIMITS).await.unwrap();
    // The client timer starts before the fake records the first request.
    assert!(started.elapsed() >= Duration::from_secs(3));
    s.verify();
}

#[tokio::test]
async fn imds_retry_floor_respects_a_lower_configured_maximum() {
    let mut s = Script::start().await;
    let max_backoff = Duration::from_millis(100);
    s.response(IMDS, None, error(StatusCode::GONE, "updating"));
    s.token("replacement");
    s.page(DELTA, vec![], &format!("{DELTA}?token=poll"), false);
    let source = open_with_retry(
        &s.fake,
        Kind::OneDrive,
        drive_scope(),
        Auth::ManagedIdentity {
            client_id: Some(CLIENT),
        },
        vec!["127.0.0.1".into()],
        RetryPolicy {
            max_retries: 1,
            initial_backoff: Duration::ZERO,
            max_backoff,
        },
    );
    let started = Instant::now();
    source
        .list_changes(
            None,
            DocLimits {
                // Leave scheduling headroom while keeping the full operation
                // below the one-second delay this configuration must cap.
                timeout: Duration::from_millis(900),
                ..LIMITS
            },
        )
        .await
        .unwrap();
    assert!(started.elapsed() >= max_backoff);
    s.verify();
}
