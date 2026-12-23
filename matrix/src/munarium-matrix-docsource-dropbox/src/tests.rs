// SPDX-License-Identifier: Apache-2.0

use std::{collections::BTreeMap, time::Duration};

use munarium_matrix_docsource::{
    principal_digest,
    testkit::{
        assert_conformance, ConnectorFixture, FakeHttp, RecordedRequest, Scenario, ScriptedResponse,
    },
    DocChange, KnownDocument, PrincipalKind, ReadPrincipal,
};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use super::*;
use crate::changes::{Observation, Scan};

const TOKEN: &str = "fictional-redaction-marker";
const OLD: &str = "111111111abc";
const NEW: &str = "222222222abc";
const ABC_HASH: &str = "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358";
const ID: &str = "id:report";
const PATH: &str = "/old/report.txt";
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 1024,
    timeout: Duration::from_secs(10),
};

fn config() -> DropboxConfig {
    DropboxConfig {
        credentials: DropboxCredentials {
            app_key: SecretRef::Fixture("fictional-app".into()),
            app_secret: SecretRef::Fixture(format!("{TOKEN}-app")),
            refresh_token: SecretRef::Fixture(format!("{TOKEN}-refresh")),
        },
        account_id: "dbid:operator".into(),
        team_id: None,
        selection: None,
        root: DropboxRoot::Home("12345".into()),
        folder_path: String::new(),
        allow_hosts: vec!["127.0.0.1".into()],
    }
}

fn source(fake: &FakeHttp, config: DropboxConfig) -> Result<DropboxSource> {
    DropboxSource::with_endpoints(
        config,
        Endpoints {
            rpc: fake.base_url.clone(),
            content: fake.base_url.clone(),
        },
    )
}

fn asset_fixture() -> DocumentSourceDoc {
    serde_json::from_value(json!({
        "apiVersion": "matrix.ioka.io/v1", "kind": "DocumentSource",
        "metadata": {"name": "dropbox-fixture", "version": 1},
        "spec": {
            "connector": "dropbox",
            "connection": {
                "settings": {"accountId": "dbid:operator", "teamId": "dbtid:fixture",
                    "selectAdmin": "dbmid:operator", "rootMode": "namespace_id",
                    "namespaceId": "12345", "folderPath": "/Projects"},
                "credentialRefs": {"appKey": "env:FIXTURE_APP_KEY", "appSecret": "file:/fixture/app-secret",
                    "refreshToken": "env:FIXTURE_REFRESH_TOKEN"}
            },
            "egress": {"allowHosts": ["api.dropboxapi.com", "content.dropboxapi.com"]},
            "scope": {"id": "pending", "mediaTypes": ["text/plain"]}, "maxBytes": 1024,
            "serverTargets": {}, "unmapped": "skip"
        }
    })).unwrap()
}

#[test]
fn asset_settings_bind_the_connector_to_its_scope_and_credential_references() {
    let mut asset = asset_fixture();
    let config = DropboxConfig::from_asset(&asset).unwrap();
    assert!(
        matches!(config.selection, Some(DropboxSelection::Admin(ref id)) if id == "dbmid:operator")
    );
    assert!(matches!(config.root, DropboxRoot::Namespace(ref id) if id == "12345"));
    let source = DropboxSource::new(config).unwrap();
    asset.spec.scope.id =
        "dropbox:399ce24df255962d64f16bd128b2ef3571a5c48585354bd8fba8d7a29b901e9c".into();
    assert_eq!(source.scope_id(), asset.spec.scope.id);
    let opened = DropboxSource::from_asset(&asset).unwrap();
    assert_eq!(opened.scope_id(), source.scope_id());
    assert_eq!(opened.folder_path, "/projects");
    assert!(!format!("{opened:?}").contains("FIXTURE_APP_KEY"));
    let mut bad = asset.clone();
    bad.spec.scope.id = "another-scope".into();
    assert_eq!(
        DropboxSource::from_asset(&bad).unwrap_err(),
        DocError::OutOfScope
    );
    let mut bad = asset.clone();
    bad.spec
        .egress
        .allow_hosts
        .retain(|host| host != "content.dropboxapi.com");
    assert_eq!(
        DropboxSource::from_asset(&bad).unwrap_err(),
        DocError::OutOfScope
    );
    let mut bad = asset.clone();
    bad.spec
        .connection
        .settings
        .insert("selectUser".into(), "dbmid:operator".into());
    assert_eq!(
        DropboxSource::from_asset(&bad).unwrap_err(),
        DocError::Invalid
    );
    let mut bad = asset.clone();
    bad.spec
        .connection
        .credential_refs
        .insert("refreshToken".into(), "fixture-refresh".into());
    assert_eq!(
        DropboxSource::from_asset(&bad).unwrap().scope_id(),
        source.scope_id()
    );
    bad.spec
        .connection
        .credential_refs
        .insert("refreshToken".into(), "literal:fixture".into());
    assert_eq!(
        DropboxSource::from_asset(&bad).unwrap_err(),
        DocError::Invalid
    );
    asset.spec.connection.credential_refs.remove("refreshToken");
    assert_eq!(
        DropboxSource::from_asset(&asset).unwrap_err(),
        DocError::Denied
    );
}

#[test]
fn asset_rejects_unknown_settings_and_credential_keys() {
    let mut typo = asset_fixture();
    typo.spec.connection.settings.remove("folderPath");
    typo.spec
        .connection
        .settings
        .insert("folder_path".into(), "/Projects".into());
    assert_eq!(
        DropboxConfig::from_asset(&typo).unwrap_err(),
        DocError::Invalid
    );

    let mut typo = asset_fixture();
    typo.spec
        .connection
        .credential_refs
        .insert("refresh_token".into(), "env:FIXTURE_TOKEN".into());
    assert_eq!(
        DropboxConfig::from_asset(&typo).unwrap_err(),
        DocError::Invalid
    );
}

#[test]
fn secret_references_use_matrix_environment_names() {
    assert!(matches!(SecretRef::parse(" fixture-refresh "),
        Ok(SecretRef::Env(name)) if name == "MUNARIUM_MATRIX_SECRET_FIXTURE_REFRESH"));
    assert!(matches!(SecretRef::parse("env:FIXTURE_REFRESH"),
        Ok(SecretRef::Env(name)) if name == "FIXTURE_REFRESH"));
    assert!(matches!(SecretRef::parse("file:/fixture/refresh"),
        Ok(SecretRef::File(path)) if path == std::path::Path::new("/fixture/refresh")));
    for reference in [
        "",
        "env:",
        "file:",
        "other:fixture",
        "env:NAME=value",
        "bad ref",
        "eyJ-fictional",
        "env:sk-fictional",
        &"a".repeat(129),
        &format!("env:{}", "A".repeat(129)),
        "file:/fixture/refresh=value",
        "file:/fixture/refresh?value",
        "file:/fixture/refresh#value",
        "file:/fixture/refresh\nvalue",
        "file:/fixture/refresh\rvalue",
        "file:/fixture/refresh\0value",
    ] {
        assert!(
            matches!(SecretRef::parse(reference), Err(DocError::Invalid)),
            "accepted invalid reference {reference:?}"
        );
    }
}

fn oauth(token: &str, team: bool) -> ScriptedResponse {
    let scope = if team {
        "files.metadata.read team_data.member sharing.read account_info.read files.content.read"
    } else {
        "files.metadata.read account_info.read files.content.read sharing.read"
    };
    ScriptedResponse::json(
        json!({"access_token": token, "expires_in": 14400, "token_type": "bearer", "scope": scope}),
    )
}

fn account(id: &str, team: bool) -> ScriptedResponse {
    let root = if team {
        json!({".tag": "team", "root_namespace_id": "67890", "home_namespace_id": "12345", "home_path": "/Fixture"})
    } else {
        json!({".tag": "user", "root_namespace_id": "12345", "home_namespace_id": "12345"})
    };
    let mut value = json!({
        "account_id": id, "root_info": root, "email": "operator@example.com",
        "name": {"given_name": "Fixture", "surname": "Operator", "familiar_name": "Fixture",
            "display_name": "Fixture Operator", "abbreviated_name": "FO"},
        "email_verified": true, "disabled": false, "locale": "en",
        "referral_link": "https://example.com/referral", "is_paired": false,
        "account_type": {".tag": if team {"business"} else {"basic"}},
    });
    if team {
        value["team"] = json!({"id": "dbtid:fixture", "name": "Fixture Team"});
        value["team_member_id"] = json!("dbmid:operator");
    }
    ScriptedResponse::json(value)
}

fn auth(token: &str) -> Vec<ScriptedResponse> {
    vec![oauth(token, false), account("dbid:operator", false)]
}

fn file(id: &str, path: &str, rev: &str) -> Value {
    json!({".tag": "file", "id": id, "path_lower": path, "path_display": path,
        "name": path.rsplit('/').next().unwrap(), "rev": rev, "size": 3,
        "server_modified": "2025-05-02T07:08:09Z", "client_modified": "2025-05-02T07:08:08Z",
        "is_downloadable": true})
}

fn deleted(path: &str) -> Value {
    json!({".tag": "deleted", "path_lower": path, "path_display": path, "name": path.rsplit('/').next().unwrap()})
}

fn list(entries: Vec<Value>, cursor: &str, more: bool) -> ScriptedResponse {
    ScriptedResponse::json(json!({"entries": entries, "cursor": cursor, "has_more": more}))
}

fn user(id: &str, inherited: bool, access: &str) -> Value {
    json!({"access_type": {".tag": access}, "is_inherited": inherited, "permissions": [],
        "user": {"account_id": id, "email": "reader@example.com", "display_name": "Fixture Reader",
            "same_team": true}})
}

fn groups(id: &str) -> Value {
    json!({"access_type": {".tag": "viewer"}, "is_inherited": true, "permissions": [],
        "group": {"group_id": id, "group_name": "Fixture Group", "group_management_type": {".tag": "user_managed"},
            "group_type": {".tag": "user_managed"}, "member_count": 1, "is_member": false, "is_owner": false, "same_team": true}})
}

fn members(users: Vec<Value>, groups: Vec<Value>, cursor: Option<&str>) -> ScriptedResponse {
    let mut value = json!({"users": users, "groups": groups, "invitees": []});
    if let Some(cursor) = cursor {
        value["cursor"] = json!(cursor);
    }
    ScriptedResponse::json(value)
}

fn links(links: Vec<Value>) -> ScriptedResponse {
    ScriptedResponse::json(json!({"links": links, "has_more": false}))
}

fn acl(readers: &[&str]) -> Vec<ScriptedResponse> {
    vec![
        members(
            readers.iter().map(|id| user(id, false, "viewer")).collect(),
            vec![],
            None,
        ),
        links(vec![]),
    ]
}

fn ok_file(
    responses: &mut Vec<ScriptedResponse>,
    id: &str,
    path: &str,
    rev: &str,
    cursor: &str,
    more: bool,
) {
    responses.push(list(vec![file(id, path, rev)], cursor, more));
    responses.extend(acl(&["dbid:reader"]));
}

fn content_response(metadata: Value, bytes: impl Into<axum::body::Body>) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(StatusCode::OK, bytes);
    response
        .headers
        .insert("dropbox-api-result", metadata.to_string().parse().unwrap());
    response
        .headers
        .insert("content-type", "application/octet-stream".parse().unwrap());
    response
}

fn result_file(mut value: Value) -> Value {
    value.as_object_mut().unwrap().remove(".tag");
    value
}

fn error(status: StatusCode, value: Value) -> ScriptedResponse {
    let mut response = ScriptedResponse::json(value);
    response.status = status;
    response
}

fn unauthorized() -> ScriptedResponse {
    error(
        StatusCode::UNAUTHORIZED,
        json!({
            "error_summary": "expired_access_token/...", "error": {".tag": "expired_access_token"}
        }),
    )
}

fn rate_limited(seconds: u64) -> ScriptedResponse {
    let mut response = error(
        StatusCode::TOO_MANY_REQUESTS,
        json!({
            "error_summary": "too_many_requests/",
            "error": {"reason": {".tag": "too_many_requests"}, "retry_after": seconds}
        }),
    );
    response
        .headers
        .insert("retry-after", seconds.to_string().parse().unwrap());
    response
}

fn conflict(tag: &str) -> ScriptedResponse {
    error(
        StatusCode::CONFLICT,
        json!({"error_summary": format!("{tag}/..."), "error": {".tag": tag}}),
    )
}

fn nested_conflict(tag: &str, detail: &str) -> ScriptedResponse {
    error(
        StatusCode::CONFLICT,
        json!({
            "error_summary": format!("{tag}/{detail}/"), "error": {".tag": tag, (tag): {".tag": detail}}
        }),
    )
}

fn body(request: &RecordedRequest) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

fn header_json(request: &RecordedRequest, field: &str) -> Value {
    serde_json::from_slice(request.headers[field].as_bytes()).unwrap()
}

fn read_only(requests: &[RecordedRequest], team: bool) {
    const RPC: &[&str] = &[
        "/2/users/get_current_account",
        "/2/files/list_folder",
        "/2/files/list_folder/continue",
        "/2/files/get_metadata",
        "/2/sharing/list_file_members",
        "/2/sharing/list_file_members/continue",
        "/2/sharing/list_folder_members",
        "/2/sharing/list_folder_members/continue",
        "/2/sharing/list_shared_links",
    ];
    for request in requests {
        assert_eq!(request.method, Method::POST);
        let path = request.path_and_query.as_str();
        if path == "/oauth2/token" {
            assert!(request.headers["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/x-www-form-urlencoded"));
            assert!(request.headers.get("authorization").is_none());
            let form = reqwest::Url::parse(&format!(
                "http://example.com/?{}",
                std::str::from_utf8(&request.body).unwrap()
            ))
            .unwrap();
            let form: BTreeMap<_, _> = form.query_pairs().collect();
            assert_eq!(form.len(), 5);
            assert_eq!(form["grant_type"], "refresh_token");
            assert_eq!(form["client_id"], "fictional-app");
            assert_eq!(form["client_secret"], format!("{TOKEN}-app"));
            assert_eq!(form["refresh_token"], format!("{TOKEN}-refresh"));
            let mut scopes: Vec<_> = form["scope"].split_whitespace().collect();
            scopes.sort_unstable();
            let mut expected = vec![
                "account_info.read",
                "files.content.read",
                "files.metadata.read",
                "sharing.read",
            ];
            if team {
                expected.push("team_data.member");
            }
            assert_eq!(scopes, expected);
        } else {
            assert!(request.headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("Bearer "));
            assert_eq!(
                request.headers.get("dropbox-api-path-root").is_some(),
                path != "/2/users/get_current_account"
            );
            if matches!(path, "/2/files/download" | "/2/files/export") {
                assert!(request.body.is_empty());
                assert!(header_json(request, "dropbox-api-arg")["path"].is_string());
            } else if path == "/2/users/get_current_account" {
                assert!(request.body.is_empty());
            } else {
                assert!(RPC.contains(&path), "unexpected Dropbox route {path}");
                assert_eq!(request.headers["content-type"], "application/json");
            }
        }
    }
}

struct Refused;

#[async_trait]
impl DocumentSource for Refused {
    fn kind(&self) -> &'static str {
        "dropbox"
    }
    fn connector_version(&self) -> &'static str {
        "1"
    }
    fn capabilities(&self) -> DocCapabilities {
        unreachable!()
    }
    async fn probe(&self) -> Result<DocPosture> {
        Err(DocError::OutOfScope)
    }
    async fn list_changes(&self, _: Option<&Cursor>, _: DocLimits) -> Result<ChangePage> {
        Err(DocError::OutOfScope)
    }
    async fn fetch(&self, _: &DocumentRef, _: DocLimits) -> Result<FetchedDocument> {
        Err(DocError::OutOfScope)
    }
}

#[derive(Default)]
struct Fixture(Option<FakeHttp>);

#[async_trait]
impl ConnectorFixture for Fixture {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        use Scenario::*;
        let mut responses = if scenario == WrongHost {
            vec![]
        } else {
            auth(TOKEN)
        };
        match scenario {
            Pagination => {
                ok_file(&mut responses, ID, PATH, OLD, "position-1", true);
                ok_file(
                    &mut responses,
                    "id:second",
                    "/second.txt",
                    OLD,
                    "position-2",
                    true,
                );
                // Dropbox can return more than the requested limit. Replay
                // the same provider page to process the unconsumed suffix.
                let mut split = vec![file("id:third", "/third.txt", OLD)];
                split.extend((0..31).map(|index| {
                    json!({
                        ".tag": "folder",
                        "id": format!("id:folder-{index}"),
                        "name": format!("folder-{index}"),
                        "path_lower": format!("/folder-{index}"),
                    })
                }));
                split.push(file("id:fourth", "/fourth.txt", OLD));
                responses.push(list(split.clone(), "position-3", true));
                responses.extend(acl(&["dbid:reader"]));
                responses.push(list(split, "replayed-position", true));
                responses.extend(acl(&["dbid:reader"]));
                ok_file(
                    &mut responses,
                    "id:fifth",
                    "/fifth.txt",
                    OLD,
                    "position-4",
                    false,
                );
            }
            MidPageFailure => {
                ok_file(&mut responses, ID, PATH, OLD, "position-1", true);
                let next = file("id:second", "/second.txt", NEW);
                responses.push(list(vec![next.clone()], "position-2", false));
                for _ in 0..3 {
                    responses.push(ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, ""));
                }
                responses.extend(auth(TOKEN));
                responses.push(list(vec![next], "position-2", false));
                responses.extend(acl(&[]));
            }
            Throttled => {
                responses.extend([rate_limited(1), rate_limited(1), rate_limited(3)]);
            }
            TokenRefresh => {
                responses.push(unauthorized());
                responses.extend(auth("fictional-refreshed"));
                ok_file(&mut responses, ID, PATH, OLD, "position-1", false);
                responses.push(unauthorized());
                responses.extend(auth("fictional-final"));
                responses.push(unauthorized());
            }
            Rename => {
                ok_file(&mut responses, ID, PATH, OLD, "position-1", false);
                responses.push(list(
                    vec![deleted(PATH), file(ID, "/new/report.txt", NEW)],
                    "position-2",
                    false,
                ));
                responses.push(ScriptedResponse::json(file(ID, "/new/report.txt", NEW)));
                responses.extend(acl(&[]));
            }
            VersionRace => {
                ok_file(&mut responses, ID, PATH, OLD, "position-1", false);
                responses.push(ScriptedResponse::json(file(ID, PATH, NEW)));
                responses.push(content_response(result_file(file(ID, PATH, NEW)), "new"));
            }
            Replacement => {
                // The conformance inventory must close this incomplete pass
                // before the next sync can start a fresh one.
                responses.push(list(
                    vec![
                        file(ID, PATH, OLD),
                        json!({".tag": "file", "path_lower": "/unidentified.txt"}),
                    ],
                    "position-1",
                    false,
                ));
                responses.extend(acl(&["dbid:reader"]));
                responses.push(ScriptedResponse::json(file(ID, PATH, OLD)));
                responses.push(content_response(result_file(file(ID, PATH, OLD)), "old"));
                responses.push(ScriptedResponse::json(file(ID, PATH, OLD)));
                ok_file(&mut responses, ID, PATH, NEW, "position-2", false);
                responses.push(ScriptedResponse::json(file(ID, PATH, NEW)));
                responses.push(content_response(result_file(file(ID, PATH, NEW)), "new"));
                responses.push(ScriptedResponse::json(file(ID, PATH, NEW)));
            }
            Deletion => {
                ok_file(&mut responses, ID, PATH, OLD, "position-1", false);
                responses.push(list(vec![deleted(PATH)], "position-2", false));
                responses.push(nested_conflict("path", "not_found"));
            }
            AclRemoval => {
                // A concurrent deletion ends the pass without deletion
                // evidence. The next traversal must still be accepted.
                responses.push(list(
                    vec![file(ID, PATH, OLD), deleted("/old/other.txt")],
                    "position-1",
                    false,
                ));
                responses.extend(acl(&["dbid:reader"]));
                responses.push(list(vec![file(ID, PATH, OLD)], "rescan", false));
                responses.extend(acl(&[]));
            }
            WrongScope | Oversize => ok_file(&mut responses, ID, PATH, OLD, "position-1", false),
            UnsupportedMedia => {
                let mut native = file(ID, "/old/report.paper", OLD);
                native["is_downloadable"] = json!(false);
                native["export_info"] =
                    json!({"export_as":"md","export_options":["html","plain_text"]});
                responses.push(list(vec![native], "position-1", false));
            }
            InvalidPath => responses.push(list(
                vec![file(ID, "/old/../report.txt", OLD)],
                "position-1",
                false,
            )),
            WrongHost => {}
            Redaction => {
                responses.push(error(StatusCode::CONFLICT, json!({
                    "error_summary": TOKEN, "error": {".tag": "path", "path": {".tag": "malformed_path", "malformed_path": TOKEN}}
                })));
            }
        }
        self.0 = Some(FakeHttp::start(responses).await);
        if scenario == WrongHost {
            let mut config = config();
            config.allow_hosts = vec!["example.com".into()];
            assert_eq!(
                source(self.0.as_ref().unwrap(), config).unwrap_err(),
                DocError::OutOfScope
            );
            return Box::new(Refused);
        }
        self.reopen().await
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        Box::new(source(self.0.as_ref().unwrap(), config()).unwrap())
    }

    fn verify_requests(&self, scenario: Scenario) {
        let fake = self.0.as_ref().unwrap();
        let requests = fake.requests();
        assert_eq!(fake.remaining(), 0);
        read_only(&requests, false);
        let listings: Vec<_> = requests
            .iter()
            .filter(|r| r.path_and_query == "/2/files/list_folder")
            .collect();
        for request in &listings {
            assert_eq!(
                body(request),
                json!({"path": "", "recursive": true, "include_deleted": false,
                "include_non_downloadable_files": true, "include_mounted_folders": true, "limit": 32})
            );
            assert_eq!(
                header_json(request, "dropbox-api-path-root"),
                json!({".tag": "namespace_id", "namespace_id": "12345"})
            );
        }
        let continuations: Vec<_> = requests
            .iter()
            .filter(|r| r.path_and_query == "/2/files/list_folder/continue")
            .collect();
        let positions: Vec<_> = continuations
            .iter()
            .map(|r| body(r)["cursor"].as_str().unwrap().to_owned())
            .collect();
        use Scenario::*;
        assert_eq!(
            positions,
            match scenario {
                Pagination => vec![
                    "position-1",
                    "position-2",
                    "position-2",
                    "replayed-position"
                ],
                MidPageFailure | TokenRefresh => vec!["position-1", "position-1"],
                Rename | Deletion => vec!["position-1"],
                _ => vec![],
            }
        );
        if scenario == Pagination {
            assert_eq!(listings.len(), 1);
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| request.path_and_query == "/oauth2/token")
                    .count(),
                1
            );
        }
        if scenario == TokenRefresh {
            assert_eq!(listings.len(), 2);
            assert_eq!(
                listings[0].headers["authorization"],
                format!("Bearer {TOKEN}")
            );
            assert_eq!(
                listings[1].headers["authorization"],
                "Bearer fictional-refreshed"
            );
            assert_eq!(
                continuations[1].headers["authorization"],
                "Bearer fictional-final"
            );
        }
        if matches!(scenario, Rename | Deletion) {
            assert_eq!(listings.len(), 1);
            let metadata = requests
                .iter()
                .find(|r| r.path_and_query == "/2/files/get_metadata")
                .unwrap();
            assert_eq!(body(metadata), json!({"path": ID}));
        }
        if scenario == Throttled {
            assert_eq!(listings.len(), 3);
            for pair in listings.windows(2) {
                assert!(
                    pair[1].received_at.duration_since(pair[0].received_at)
                        >= Duration::from_secs(1)
                );
            }
        }
        let downloads: Vec<_> = requests
            .iter()
            .filter(|r| r.path_and_query == "/2/files/download")
            .map(|r| header_json(r, "dropbox-api-arg"))
            .collect();
        assert_eq!(
            downloads,
            match scenario {
                VersionRace => vec![json!({"path": format!("rev:{OLD}")})],
                Replacement => vec![
                    json!({"path": format!("rev:{OLD}")}),
                    json!({"path": format!("rev:{NEW}")})
                ],
                _ => vec![],
            }
        );
        assert!(!format!("{requests:?}").contains(TOKEN));
    }

    fn redaction_marker(&self) -> &str {
        TOKEN
    }
}

#[tokio::test]
async fn foundation_conformance() {
    assert_conformance(&mut Fixture::default()).await;
}

#[tokio::test]
async fn transient_responses_back_off_and_preserve_retry_after_beyond_the_deadline() {
    let mut replies = auth(TOKEN);
    replies.push(ScriptedResponse::new(StatusCode::INTERNAL_SERVER_ERROR, ""));
    let mut unavailable = ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, "");
    unavailable.headers.insert(
        "Retry-After"
            .parse::<reqwest::header::HeaderName>()
            .unwrap(),
        "1".parse().unwrap(),
    );
    replies.push(unavailable);
    ok_file(&mut replies, ID, PATH, OLD, "position", false);
    let mut body_delay = rate_limited(1);
    body_delay.headers.remove("retry-after");
    replies.push(body_delay);
    ok_file(&mut replies, ID, PATH, NEW, "delta", false);
    replies.push(rate_limited(60));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(item(&page).id, ID);
    let delta = connector
        .list_changes(page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(item(&delta).version, NEW);
    assert_eq!(
        connector
            .list_changes(delta.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(60)
        })
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 12);
    assert_eq!(body(&requests[2]), body(&requests[3]));
    assert_eq!(body(&requests[3]), body(&requests[4]));
    assert!(
        requests[3]
            .received_at
            .duration_since(requests[2].received_at)
            >= Duration::from_millis(250)
    );
    assert!(
        requests[4]
            .received_at
            .duration_since(requests[3].received_at)
            >= Duration::from_secs(1)
    );
    assert_eq!(body(&requests[7]), json!({"cursor": "position"}));
    assert_eq!(body(&requests[8]), body(&requests[7]));
    assert!(
        requests[8]
            .received_at
            .duration_since(requests[7].received_at)
            >= Duration::from_secs(1)
    );
    read_only(&requests, false);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn zero_retry_after_backs_off_and_reports_a_nonzero_delay() {
    let mut replies = auth(TOKEN);
    for _ in 0..3 {
        let mut response = error(
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "error": {"reason": {".tag": "too_many_write_operations"}, "retry_after": 0}
            }),
        );
        response.headers.insert("retry-after", "0".parse().unwrap());
        replies.push(response);
    }
    let fake = FakeHttp::start(replies).await;
    let result = source(&fake, config())
        .unwrap()
        .list_changes(None, LIMITS)
        .await;
    assert!(matches!(result, Err(DocError::Throttled { retry_after })
        if (Duration::from_secs(1)..=Duration::from_millis(1124)).contains(&retry_after)));
    let requests = fake.requests();
    for (pair, minimum) in requests[2..].windows(2).zip([250, 500]) {
        assert!(
            pair[1].received_at.duration_since(pair[0].received_at)
                >= Duration::from_millis(minimum)
        );
    }
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn http_date_retry_after_is_used_when_it_exceeds_the_deadline() {
    let date = chrono::Utc::now() + chrono::TimeDelta::seconds(120);
    let mut retry = ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, "");
    retry.headers.insert(
        "retry-after",
        date.format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string()
            .parse()
            .unwrap(),
    );
    let fake = FakeHttp::start(auth(TOKEN).into_iter().chain([retry])).await;
    let result = source(&fake, config())
        .unwrap()
        .list_changes(None, LIMITS)
        .await;
    assert!(matches!(result, Err(DocError::Throttled { retry_after })
        if (Duration::from_secs(100)..=Duration::from_secs(120)).contains(&retry_after)));
    assert_eq!(fake.requests().len(), 3);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn excessive_retry_delays_are_capped_without_reissuing_the_request() {
    let mut overflow = rate_limited(0);
    overflow
        .headers
        .insert("retry-after", "184467440737095516150".parse().unwrap());
    let mut body = rate_limited(u64::MAX);
    body.headers.remove("retry-after");
    for retry in [rate_limited(u64::MAX), overflow, body] {
        let fake = FakeHttp::start(auth(TOKEN).into_iter().chain([retry])).await;
        let long_budget = DocLimits {
            timeout: Duration::from_secs(7200),
            ..LIMITS
        };
        let connector = source(&fake, config()).unwrap();
        let result =
            tokio::time::timeout(LIMITS.timeout, connector.list_changes(None, long_budget))
                .await
                .unwrap();
        assert_eq!(
            result,
            Err(DocError::Throttled {
                retry_after: Duration::from_secs(3600)
            })
        );
        assert_eq!(fake.requests().len(), 3);
        assert_eq!(fake.remaining(), 0);
    }
}

#[tokio::test]
async fn tombstones_during_enumeration_preserve_observations_without_completing_the_pass() {
    let mut replies = auth(TOKEN);
    ok_file(&mut replies, ID, PATH, OLD, "first", true);
    replies.push(list(
        vec![deleted(PATH), file("id:healthy", "/healthy.txt", OLD)],
        "second",
        true,
    ));
    replies.extend(acl(&[]));
    ok_file(&mut replies, "id:last", "/last.txt", OLD, "third", false);
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let first = connector
        .list_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    let first_pass = first.enumeration.unwrap();
    assert!(first_pass.first && !first_pass.complete);
    let second = connector
        .list_page(
            first.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(item(&second.page).id, "id:healthy");
    assert!(second.page.more && second.page.skipped.is_empty() && second.page.changes.len() == 1);
    let second_pass = second.enumeration.unwrap();
    assert_eq!(second_pass.id, first_pass.id);
    assert!(!second_pass.first && !second_pass.complete);
    let third = connector
        .list_page(
            second.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(item(&third.page).id, "id:last");
    assert!(!third.page.more);
    let third_pass = third.enumeration.unwrap();
    assert_eq!(third_pass.id, first_pass.id);
    assert!(!third_pass.first && !third_pass.complete);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn unusual_records_preserve_other_files_and_anonymous_skips_withhold_deletion_evidence() {
    const OPAQUE: &str = "/opaque?CuRsOr=+%2f&unknown=1#tail";
    let mut replies = auth(TOKEN);
    let mut good = file(ID, PATH, OLD);
    for field in ["is_downloadable", "path_display"] {
        good.as_object_mut().unwrap().remove(field);
    }
    let mut malformed = file("id:malformed", "/bad.txt", OLD);
    malformed["size"] = json!("three");
    replies.push(list(
        vec![
            good,
            malformed,
            json!({".tag":"folder","id":"id:unmounted","name":"Unmounted"}),
        ],
        OPAQUE,
        true,
    ));
    replies.extend(acl(&[]));
    replies.push(list(
        vec![Value::Null, file("id:second", "/second.txt", OLD)],
        "middle",
        true,
    ));
    replies.extend(acl(&[]));
    replies.extend(auth(TOKEN));
    ok_file(&mut replies, "id:last", "/last.txt", OLD, "end", false);
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let first = connector
        .list_page(None, LIMITS, &mut NoKnownDocuments)
        .await
        .unwrap();
    assert_eq!(item(&first.page).id, ID);
    let pass = first.enumeration.unwrap();
    assert!(pass.first && !pass.complete);
    assert_eq!(first.page.skipped[0].id.as_deref(), Some("id:malformed"));
    assert_eq!(first.page.skipped[0].reason, DocError::Invalid);
    let second = connector
        .list_page(
            first.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(item(&second.page).id, "id:second");
    assert!(second.page.skipped.is_empty() && second.page.more);
    let second_pass = second.enumeration.unwrap();
    assert_eq!(second_pass.id, pass.id);
    assert!(!second_pass.first && !second_pass.complete);
    let reopened = source(&fake, config()).unwrap();
    let third = reopened
        .list_page(
            second.page.next_cursor.as_ref(),
            LIMITS,
            &mut NoKnownDocuments,
        )
        .await
        .unwrap();
    assert_eq!(item(&third.page).id, "id:last");
    assert!(!third.page.more);
    let third_pass = third.enumeration.unwrap();
    assert_eq!(third_pass.id, pass.id);
    assert!(!third_pass.first && !third_pass.complete);
    let continued: Vec<_> = fake
        .requests()
        .iter()
        .filter(|request| request.path_and_query == "/2/files/list_folder/continue")
        .map(body)
        .collect();
    assert_eq!(
        continued,
        [json!({"cursor": OPAQUE}), json!({"cursor": "middle"})]
    );
    assert_eq!(fake.remaining(), 0);
}

fn item(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected an upsert");
    };
    item
}

#[tokio::test]
async fn expired_cursor_requires_a_fresh_enumeration() {
    let mut replies = auth(TOKEN);
    replies.push(list(
        vec![file(ID, PATH, OLD), file("id:other", "/other.txt", OLD)],
        "before",
        false,
    ));
    replies.extend(acl(&[]));
    replies.extend(acl(&[]));
    replies.push(conflict("reset"));
    replies.push(list(vec![], "rebuild-first", true));
    replies.push(list(
        vec![file(ID, "/new/report.txt", OLD)],
        "rebuild-final",
        false,
    ));
    replies.extend(acl(&[]));
    let fake = FakeHttp::start(replies).await;
    let source = source(&fake, config()).unwrap();
    let deadline = Instant::now() + LIMITS.timeout;
    let Scan::Page {
        next, more: false, ..
    } = source
        .scan(None, 32, &mut NoKnownDocuments, deadline)
        .await
        .unwrap()
    else {
        panic!("expected first listing");
    };
    assert!(matches!(
        source
            .scan(Some(&next), 32, &mut NoKnownDocuments, deadline)
            .await,
        Ok(Scan::Reset(None))
    ));
    let Scan::Page {
        next,
        more: true,
        observations,
        enumeration: Some(pass),
        ..
    } = source
        .scan(None, 32, &mut NoKnownDocuments, deadline)
        .await
        .unwrap()
    else {
        panic!("expected restarted listing");
    };
    assert!(observations.is_empty());
    assert!(pass.first && !pass.complete);
    let Scan::Page {
        more: false,
        observations,
        enumeration: Some(complete),
        ..
    } = source
        .scan(Some(&next), 32, &mut NoKnownDocuments, deadline)
        .await
        .unwrap()
    else {
        panic!("expected terminal listing");
    };
    assert!(matches!(&observations[..], [Observation::File(item)]
        if item.id == ID && item.path.as_str() == "new/report.txt"));
    assert!(complete.complete && !complete.first);
    assert_eq!(pass.id, complete.id);
    let requests = fake.requests();
    assert_eq!(requests[7].path_and_query, "/2/files/list_folder/continue");
    assert_eq!(body(&requests[7]), json!({"cursor": "before"}));
    assert_eq!(requests[8].path_and_query, "/2/files/list_folder");
    assert_eq!(body(&requests[9]), json!({"cursor": "rebuild-first"}));
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn approximate_page_limit_and_path_tombstone_survive_reopening() {
    let mut replies = auth(TOKEN);
    let entry_batch = vec![file(ID, PATH, OLD), file("id:other", "/other.txt", OLD)];
    replies.push(list(entry_batch.clone(), "initial", false));
    replies.extend(acl(&[]));
    replies.extend(auth(TOKEN));
    replies.push(list(entry_batch, "first", false));
    replies.extend(acl(&[]));
    replies.push(list(vec![deleted("/old")], "second", true));
    replies.push(list(vec![file(ID, "/new/report.txt", OLD)], "third", true));
    replies.extend(acl(&[]));
    let fake = FakeHttp::start(replies).await;
    let deadline = Instant::now() + LIMITS.timeout;
    let Scan::Page {
        next,
        more: true,
        observations,
        enumeration: Some(pass),
        ..
    } = source(&fake, config())
        .unwrap()
        .scan(None, 1, &mut NoKnownDocuments, deadline)
        .await
        .unwrap()
    else {
        panic!("expected first split page");
    };
    assert!(matches!(&observations[..], [Observation::File(item)] if item.id == ID));
    assert!(!next.as_str().contains(ID));
    let source = source(&fake, config()).unwrap();
    let Scan::Page {
        next,
        more: false,
        observations,
        enumeration: Some(complete),
        ..
    } = source
        .scan(Some(&next), 1, &mut NoKnownDocuments, deadline)
        .await
        .unwrap()
    else {
        panic!("expected tail of split page");
    };
    assert!(matches!(&observations[..], [Observation::File(item)] if item.id == "id:other"));
    assert!(pass.first && !pass.complete);
    assert!(!complete.first && complete.complete);
    assert_eq!(pass.id, complete.id);
    assert!(matches!(
        source
            .scan(Some(&next), 1, &mut NoKnownDocuments, deadline)
            .await,
        Ok(Scan::Reset(None))
    ));
    let Scan::Page {
        more: true,
        observations,
        ..
    } = source
        .scan(None, 1, &mut NoKnownDocuments, deadline)
        .await
        .unwrap()
    else {
        panic!("expected moved file page");
    };
    assert!(matches!(&observations[..], [Observation::File(item)]
        if item.id == ID && item.path.as_str() == "new/report.txt"));
    let continuations: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|r| r.path_and_query == "/2/files/list_folder/continue")
        .map(|request| body(&request))
        .collect();
    assert_eq!(continuations, vec![json!({"cursor": "first"})]);
    assert_eq!(fake.remaining(), 0);
}

// The foundation testkit's scenarios own their run boundaries. Drive the same
// page validation and pass transitions here with Dropbox-specific schedules.
#[derive(Default)]
struct EnumerationRunFixture {
    cursor: Option<Cursor>,
    active_pass: Option<String>,
}

impl EnumerationRunFixture {
    async fn run(&mut self, source: &DropboxSource, limits: DocLimits) -> Result<DocumentListing> {
        let mut opened_pass = false;
        for _ in 0..8 {
            let page = source
                .list_sync_page(self.cursor.as_ref(), limits, &mut NoKnownDocuments)
                .await?;
            page.validate(self.cursor.as_ref(), limits.max_items)?;
            let listing = &page.listing.listing;
            let pass = listing.enumeration.as_ref().expect("enumeration page");
            assert_eq!(pass.scope, source.scope_id());
            if pass.first {
                let superseded = page.superseded_pass_id();
                if self.active_pass.as_deref() != superseded
                    || (opened_pass && superseded.is_some())
                {
                    return Err(DocError::Invalid);
                }
                opened_pass = true;
            } else if self.active_pass.as_deref() != Some(&pass.id) {
                return Err(DocError::Invalid);
            }
            self.active_pass = listing.page.more.then(|| pass.id.clone());
            self.cursor = listing.page.next_cursor.clone();
            if !listing.page.more {
                return Ok(page.listing.listing);
            }
        }
        panic!("fixture run did not terminate");
    }
}

async fn assert_fresh_pass_restart_is_deferred(split_page: bool) {
    let mut replies = auth(TOKEN);
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let folder = |name: &str| {
        json!({".tag": "folder", "id": format!("id:{name}"), "name": name,
            "path_lower": format!("/{name}")})
    };
    let invalidation = || {
        if split_page {
            list(
                vec![folder("changed"), folder("tail")],
                "changed-prefix",
                false,
            )
        } else {
            conflict("reset")
        }
    };
    if split_page {
        replies.push(list(vec![folder("first"), folder("tail")], "split", false));
    } else {
        replies.push(list(vec![], "first", true));
    }
    replies.push(invalidation());
    let fake = FakeHttp::start(replies).await;
    let mut checkpoint = EnumerationRunFixture::default();
    let first_run = source(&fake, config()).unwrap();

    assert_eq!(
        checkpoint.run(&first_run, limits).await,
        Err(DocError::Unavailable)
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 4, "the failed run must not re-list");
    let failed = &requests[3];
    assert_eq!(
        failed.path_and_query,
        if split_page {
            "/2/files/list_folder"
        } else {
            "/2/files/list_folder/continue"
        }
    );
    let saved = checkpoint.cursor.clone().expect("first page committed");
    let original_pass = checkpoint.active_pass.clone().expect("initial pass");

    let mut replies = auth(TOKEN);
    replies.push(invalidation());
    ok_file(&mut replies, ID, PATH, NEW, "replacement", false);
    for response in replies {
        fake.push(response);
    }
    let next_run = source(&fake, config()).unwrap();

    let listing = checkpoint.run(&next_run, limits).await.unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    assert_ne!(pass.id, original_pass);
    assert_eq!(item(&listing.page).version, NEW);
    assert_eq!(checkpoint.active_pass, None);
    assert_ne!(checkpoint.cursor.as_ref(), Some(&saved));
    let requests = fake.requests();
    assert_eq!(requests.len(), 10);
    assert_eq!(requests[6].path_and_query, failed.path_and_query);
    assert_eq!(body(&requests[6]), body(failed));
    assert_eq!(requests[7].path_and_query, "/2/files/list_folder");
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn a_cursor_reset_in_a_fresh_pass_is_deferred_to_the_next_run() {
    assert_fresh_pass_restart_is_deferred(false).await;
}

#[tokio::test]
async fn a_split_page_mismatch_in_a_fresh_pass_is_deferred_to_the_next_run() {
    assert_fresh_pass_restart_is_deferred(true).await;
}

#[tokio::test]
async fn an_intermediate_page_does_not_allow_a_second_supersession_in_one_run() {
    let mut replies = auth(TOKEN);
    replies.push(list(vec![], "first", true));
    replies.push(rate_limited(60));
    replies.extend(auth(TOKEN));
    replies.push(conflict("reset"));
    replies.push(list(vec![], "replacement", true));
    replies.push(list(vec![], "normal", true));
    replies.push(conflict("reset"));
    let fake = FakeHttp::start(replies).await;
    let mut checkpoint = EnumerationRunFixture::default();
    let first_run = source(&fake, config()).unwrap();

    assert_eq!(
        checkpoint.run(&first_run, LIMITS).await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(60)
        })
    );
    let original_pass = checkpoint.active_pass.clone().expect("initial pass");

    let next_run = source(&fake, config()).unwrap();
    assert_eq!(
        checkpoint.run(&next_run, LIMITS).await,
        Err(DocError::Unavailable)
    );
    let replacement = checkpoint.active_pass.clone().expect("replacement pass");
    assert_ne!(replacement, original_pass);
    let saved = checkpoint.cursor.clone().expect("middle page committed");
    let requests = fake.requests();
    assert_eq!(requests.len(), 10, "the second reset must not re-list");
    assert_eq!(requests[6].path_and_query, "/2/files/list_folder/continue");
    assert_eq!(body(&requests[6]), json!({"cursor": "first"}));
    assert_eq!(requests[7].path_and_query, "/2/files/list_folder");
    assert_eq!(body(&requests[8]), json!({"cursor": "replacement"}));
    assert_eq!(body(&requests[9]), json!({"cursor": "normal"}));

    for response in auth(TOKEN) {
        fake.push(response);
    }
    fake.push(list(vec![], "completed", false));
    let resumed_run = source(&fake, config()).unwrap();
    let listing = checkpoint.run(&resumed_run, LIMITS).await.unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(!pass.first && pass.complete);
    assert_eq!(pass.id, replacement);
    assert_eq!(checkpoint.active_pass, None);
    assert_ne!(checkpoint.cursor.as_ref(), Some(&saved));
    let requests = fake.requests();
    assert_eq!(requests.len(), 13);
    assert_eq!(requests[12].path_and_query, "/2/files/list_folder/continue");
    assert_eq!(body(&requests[12]), json!({"cursor": "normal"}));
    assert_eq!(fake.remaining(), 0);
}

struct TombstoneInventory(KnownDocument);

#[async_trait]
impl KnownDocumentLookup for TombstoneInventory {
    async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
        Ok((id == ID).then(|| self.0.clone()))
    }
    async fn lookup_path(&mut self, path: &LogicalPath) -> Result<Option<(String, KnownDocument)>> {
        Ok((&self.0.path == path).then(|| (ID.into(), self.0.clone())))
    }

    async fn has_present_descendants(&mut self, path: &LogicalPath) -> Result<bool> {
        Ok(self
            .0
            .path
            .as_str()
            .strip_prefix(path.as_str())
            .is_some_and(|suffix| suffix.starts_with('/')))
    }
}

fn prior_file(path: &str) -> TombstoneInventory {
    TombstoneInventory(KnownDocument {
        path: LogicalPath::new(path.trim_start_matches('/')).unwrap(),
        version: OLD.into(),
        principal_digest: Some(principal_digest(&[])),
    })
}

fn feed_position(connector: &DropboxSource) -> Cursor {
    crate::position::Position::start(connector.scope_id(), LIMITS.max_items)
        .advance("before".into(), false, &[()], 1)
        .unwrap()
        .0
}

#[tokio::test]
async fn a_scope_folder_tombstone_relists_the_folder_and_reports_it_missing() {
    let folder = "/projects";
    let mut replies = auth(TOKEN);
    replies.push(list(vec![deleted(folder)], "tombstone", false));
    replies.push(nested_conflict("path", "not_found"));
    let fake = FakeHttp::start(replies).await;
    let mut settings = config();
    settings.folder_path = folder.into();
    let connector = source(&fake, settings).unwrap();
    let cursor = feed_position(&connector);
    assert_eq!(
        connector
            .list_page(Some(&cursor), LIMITS, &mut NoKnownDocuments)
            .await,
        Err(DocError::Unavailable)
    );
    let requests = fake.requests();
    assert_eq!(requests[2].path_and_query, "/2/files/list_folder/continue");
    assert_eq!(requests[3].path_and_query, "/2/files/list_folder");
    assert_eq!(body(&requests[3])["path"], folder);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn file_tombstones_emit_scoped_deletes_and_unknown_paths_are_ignored() {
    let mut replies = auth(TOKEN);
    replies.push(list(vec![deleted("/ol")], "unknown", true));
    replies.push(list(
        vec![deleted(PATH), deleted(PATH), deleted("/ol")],
        "after",
        false,
    ));
    replies.push(error(StatusCode::CONFLICT, json!({
        "error_summary": "path/not_found/", "error": {".tag": "path", "path": {".tag": "not_found"}}
    })));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let cursor = feed_position(&connector);
    let unknown = connector
        .list_page(Some(&cursor), LIMITS, &mut prior_file(PATH))
        .await
        .unwrap();
    assert!(unknown.enumeration.is_none() && unknown.page.more);
    assert!(unknown.page.changes.is_empty() && unknown.page.skipped.is_empty());
    let listing = connector
        .list_page(
            unknown.page.next_cursor.as_ref(),
            LIMITS,
            &mut prior_file(PATH),
        )
        .await
        .unwrap();
    assert!(listing.enumeration.is_none() && listing.page.skipped.is_empty());
    assert_eq!(
        listing.page.changes,
        [DocChange::Delete {
            id: ID.into(),
            scope: connector.scope_id().into()
        }]
    );
    let requests = fake.requests();
    assert_eq!(
        requests.last().unwrap().path_and_query,
        "/2/files/get_metadata"
    );
    assert_eq!(body(requests.last().unwrap()), json!({"path": ID}));
    read_only(&requests, false);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn tombstoned_folder_with_known_descendants_starts_a_new_pass() {
    let mut replies = auth(TOKEN);
    replies.push(list(vec![deleted("/old")], "delta", false));
    replies.push(list(vec![], "rebaseline", false));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let cursor = feed_position(&connector);
    let listing = connector
        .list_page(Some(&cursor), LIMITS, &mut prior_file(PATH))
        .await
        .unwrap();
    assert!(listing.page.changes.is_empty() && listing.page.skipped.is_empty());
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    assert_eq!(pass.scope, connector.scope_id());
    assert_eq!(
        fake.requests().last().unwrap().path_and_query,
        "/2/files/list_folder"
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn an_ambiguous_tombstone_starts_a_fresh_pass() {
    struct Ambiguous;

    #[async_trait]
    impl KnownDocumentLookup for Ambiguous {
        async fn lookup(&mut self, _id: &str) -> Result<Option<KnownDocument>> {
            Ok(None)
        }

        async fn lookup_path(
            &mut self,
            _path: &LogicalPath,
        ) -> Result<Option<(String, KnownDocument)>> {
            Err(DocError::Invalid)
        }
    }

    let mut replies = auth(TOKEN);
    replies.push(list(vec![deleted(PATH)], "delta", false));
    replies.push(list(vec![], "fresh", false));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let cursor = feed_position(&connector);
    let listing = connector
        .list_page(Some(&cursor), LIMITS, &mut Ambiguous)
        .await
        .unwrap();
    assert!(listing.page.changes.is_empty());
    assert!(matches!(listing.enumeration, Some(pass) if pass.first && pass.complete));
    assert_eq!(
        fake.requests().last().unwrap().path_and_query,
        "/2/files/list_folder"
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn a_rename_across_provider_pages_emits_only_the_move() {
    let mut replies = auth(TOKEN);
    replies.push(list(vec![deleted(PATH)], "next", true));
    replies.push(ScriptedResponse::json(file(ID, "/new/report.txt", NEW)));
    replies.push(list(vec![file(ID, "/new/report.txt", NEW)], "after", false));
    replies.extend(acl(&["dbid:reader"]));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let cursor = feed_position(&connector);
    let mut known = prior_file(PATH);
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let first = connector
        .list_page(Some(&cursor), limits, &mut known)
        .await
        .unwrap();
    assert!(first.enumeration.is_none() && first.page.more && first.page.changes.is_empty());
    let cursor = first.page.next_cursor.unwrap();
    assert!(!cursor.as_str().contains(ID));
    let second = connector
        .list_page(Some(&cursor), limits, &mut known)
        .await
        .unwrap();
    assert!(second.enumeration.is_none());
    assert!(
        matches!(second.page.changes.as_slice(), [DocChange::Moved { item, old_path }]
        if item.id == ID && item.path.as_str() == "new/report.txt" && item.version == NEW
        && old_path.as_str() == "old/report.txt")
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn tombstone_verification_checks_the_live_id_and_scope() {
    let folder =
        json!({".tag": "folder", "id": "id:report", "path_lower": "/old/folder", "name": "folder"});
    let mut missing_path = file(ID, PATH, OLD);
    missing_path.as_object_mut().unwrap().remove("path_lower");
    for (metadata, expected_error) in [
        (folder, Some(DocError::Invalid)),
        (file("id:other", PATH, NEW), Some(DocError::OutOfScope)),
        (file(ID, "/other/report.txt", NEW), None),
        (missing_path, None),
    ] {
        let needs_pass = metadata.get("path_lower").is_none();
        let mut replies = auth(TOKEN);
        replies.push(list(vec![deleted(PATH)], "next", false));
        replies.push(ScriptedResponse::json(metadata));
        if needs_pass {
            replies.push(list(vec![], "rebaseline", false));
        }
        let fake = FakeHttp::start(replies).await;
        let mut settings = config();
        settings.folder_path = "/old".into();
        let connector = source(&fake, settings).unwrap();
        let cursor = feed_position(&connector);
        let result = connector
            .list_page(Some(&cursor), LIMITS, &mut prior_file("report.txt"))
            .await;
        if let Some(expected) = expected_error {
            assert_eq!(result, Err(expected));
        } else if needs_pass {
            let listing = result.unwrap();
            assert!(listing.page.changes.is_empty());
            assert!(listing.enumeration.unwrap().complete);
        } else {
            let listing = result.unwrap();
            assert!(listing.enumeration.is_none());
            assert!(
                matches!(listing.page.changes.as_slice(), [DocChange::Delete { id, .. }] if id == ID)
            );
        }
        assert_eq!(fake.remaining(), 0);
    }
}

#[tokio::test]
async fn a_nonempty_delta_schedules_a_full_pass_and_records_unchanged_items() {
    struct Known(Option<KnownDocument>);

    #[async_trait]
    impl KnownDocumentLookup for Known {
        async fn lookup(&mut self, id: &str) -> Result<Option<KnownDocument>> {
            assert_eq!(id, ID);
            Ok(self.0.clone())
        }
    }

    let mut replies = auth(TOKEN);
    ok_file(&mut replies, ID, PATH, OLD, "first", false);
    ok_file(&mut replies, ID, PATH, NEW, "delta", false);
    let current = file(ID, PATH, NEW);
    replies.push(list(
        vec![current.clone(), current.clone()],
        "refreshed",
        false,
    ));
    replies.extend(acl(&["dbid:reader"]));
    replies.extend(acl(&["dbid:reader"]));
    replies.push(list(vec![], "empty-delta", false));
    let mut malformed = current.clone();
    malformed["size"] = json!("invalid");
    replies.push(list(vec![current, malformed], "refreshed-with-skip", false));
    replies.extend(acl(&["dbid:reader"]));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let mut known = Known(None);
    let first = connector.list_page(None, LIMITS, &mut known).await.unwrap();
    let original = item(&first.page);
    assert_eq!(original.scope, connector.scope_id());
    known.0 = Some(KnownDocument {
        path: original.path.clone(),
        version: original.version.clone(),
        principal_digest: Some(principal_digest(&original.read_principals)),
    });
    let delta = connector
        .list_page(first.page.next_cursor.as_ref(), LIMITS, &mut known)
        .await
        .unwrap();
    assert!(delta.enumeration.is_none());
    assert_eq!(item(&delta.page).version, NEW);
    known.0.as_mut().unwrap().version = NEW.into();
    let refreshed = connector
        .list_page(delta.page.next_cursor.as_ref(), LIMITS, &mut known)
        .await
        .unwrap();
    assert!(refreshed.page.changes.is_empty());
    let pass = refreshed.enumeration.unwrap();
    assert_eq!(pass.scope, connector.scope_id());
    assert!(pass.first && pass.complete);
    assert_eq!(pass.seen, [ID]);
    let skipped = connector
        .list_page(refreshed.page.next_cursor.as_ref(), LIMITS, &mut known)
        .await
        .unwrap();
    assert!(skipped.page.changes.is_empty());
    assert_eq!(skipped.page.skipped[0].id.as_deref(), Some(ID));
    assert!(skipped.enumeration.unwrap().seen.is_empty());
    let requests = fake.requests();
    let listings: Vec<_> = requests
        .iter()
        .filter(|request| request.path_and_query.starts_with("/2/files/list_folder"))
        .map(|request| request.path_and_query.as_str())
        .collect();
    assert_eq!(
        listings,
        [
            "/2/files/list_folder",
            "/2/files/list_folder/continue",
            "/2/files/list_folder",
            "/2/files/list_folder/continue",
            "/2/files/list_folder"
        ]
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn team_modes_pin_identity_namespace_and_path() {
    for (selection, root, header, root_json) in [
        (
            DropboxSelection::User("dbmid:operator".into()),
            DropboxRoot::Root("67890".into()),
            "dropbox-api-select-user",
            json!({".tag": "root", "root": "67890"}),
        ),
        (
            DropboxSelection::Admin("dbmid:operator".into()),
            DropboxRoot::Namespace("33333".into()),
            "dropbox-api-select-admin",
            json!({".tag": "namespace_id", "namespace_id": "33333"}),
        ),
    ] {
        let mut replies = vec![
            oauth(TOKEN, true),
            account("dbid:operator", true),
            list(vec![], "probe", false),
        ];
        ok_file(
            &mut replies,
            ID,
            "/projects/report.txt",
            OLD,
            "team-position",
            false,
        );
        let fake = FakeHttp::start(replies).await;
        let mut settings = config();
        settings.selection = Some(selection);
        settings.team_id = Some("dbtid:fixture".into());
        settings.root = root;
        settings.folder_path = "/Projects".into();
        let connector = source(&fake, settings.clone()).unwrap();
        let posture = connector.probe().await.unwrap();
        assert!(posture.read_only_proven);
        assert_eq!(posture.identity, "dbid:operator");
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        assert_eq!(item(&page).path.as_str(), "report.txt");
        let requests = fake.requests();
        read_only(&requests, true);
        assert!(requests[1].body.is_empty());
        for request in &requests[1..] {
            assert_eq!(request.headers[header], "dbmid:operator");
            if request.path_and_query != "/2/users/get_current_account" {
                assert_eq!(header_json(request, "dropbox-api-path-root"), root_json);
            }
        }
        assert_eq!(body(&requests[3])["path"], "/projects");
        assert_eq!(fake.remaining(), 0);
        settings.folder_path = "/projects-other".into();
        let other = source(&fake, settings).unwrap();
        assert_eq!(
            other.list_changes(page.next_cursor.as_ref(), LIMITS).await,
            Err(DocError::OutOfScope)
        );
        assert_eq!(fake.requests().len(), requests.len());
    }
}

#[tokio::test]
async fn scoped_paths_preserve_valid_folder_names_and_refuse_sibling_paths() {
    let mut replies = auth(TOKEN);
    ok_file(
        &mut replies,
        ID,
        "/evidence/report.txt",
        OLD,
        "position",
        false,
    );
    replies.push(list(
        vec![file("id:sibling", "/evidence-other/report.txt", OLD)],
        "position-2",
        false,
    ));
    let fake = FakeHttp::start(replies).await;
    let mut settings = config();
    settings.folder_path = "/evidence".into();
    let connector = source(&fake, settings).unwrap();
    let first = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(item(&first).path.as_str(), "report.txt");
    assert_eq!(
        connector
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(fake.remaining(), 0);
    assert_eq!(fake.requests().len(), 6);
}

#[tokio::test]
async fn invalid_page_limits_and_cursors_are_refused_before_network_access() {
    let fake = FakeHttp::start([]).await;
    let connector = source(&fake, config()).unwrap();
    let zero = DocLimits {
        max_items: 0,
        ..LIMITS
    };
    assert_eq!(
        connector.list_changes(None, zero).await,
        Err(DocError::Invalid)
    );
    let cursor = Cursor::new("x".repeat(64 * 1024 + 1));
    assert_eq!(
        connector.list_changes(Some(&cursor), LIMITS).await,
        Err(DocError::TooLarge)
    );
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn an_oversized_vendor_cursor_refuses_the_page_without_advancing() {
    let mut replies = auth(TOKEN);
    let too_large = "x".repeat(munarium_matrix_docsource::MAX_CURSOR_BYTES);
    replies.extend([
        list(vec![], &too_large, false),
        list(vec![], &too_large, false),
    ]);
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let cursor = feed_position(&connector);
    for _ in 0..2 {
        assert_eq!(
            connector
                .list_page(Some(&cursor), LIMITS, &mut NoKnownDocuments)
                .await,
            Err(DocError::TooLarge)
        );
    }
    let requests = fake.requests();
    for request in &requests[2..] {
        assert_eq!(request.path_and_query, "/2/files/list_folder/continue");
        assert_eq!(body(request), json!({"cursor": "before"}));
    }
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn wrong_refresh_identity_and_unexpected_write_scope_are_refused() {
    let fake = FakeHttp::start([oauth(TOKEN, false), account("dbid:someone-else", false)]).await;
    assert_eq!(
        source(&fake, config())
            .unwrap()
            .list_changes(None, LIMITS)
            .await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(fake.requests().len(), 2);

    let response = ScriptedResponse::json(json!({
        "access_token": TOKEN, "token_type": "bearer", "expires_in": 100,
        "scope": "account_info.read files.content.read files.content.write files.metadata.read sharing.read"
    }));
    let fake = FakeHttp::start([response]).await;
    let connector = source(&fake, config()).unwrap();
    assert!(!format!("{connector:?} {:?}", config()).contains(TOKEN));
    assert_eq!(connector.probe().await, Err(DocError::Denied));
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn null_oauth_scope_is_denied_without_an_account_request() {
    let fake = FakeHttp::start([ScriptedResponse::json(json!({
        "access_token": TOKEN, "token_type": "bearer", "expires_in": 60, "scope": null
    }))])
    .await;
    assert_eq!(
        source(&fake, config()).unwrap().probe().await,
        Err(DocError::Denied)
    );
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn short_tokens_refresh_before_expiry_with_a_clamped_margin() {
    let mut replies = vec![
        ScriptedResponse::json(json!({
            "access_token": TOKEN, "token_type": "bearer", "expires_in": 4,
            "scope": "files.metadata.read account_info.read files.content.read sharing.read"
        })),
        account("dbid:operator", false),
    ];
    replies.extend([list(vec![], "first", false), list(vec![], "second", false)]);
    replies.extend(auth("fictional-refreshed"));
    replies.push(list(vec![], "third", false));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    connector.probe().await.unwrap();
    connector.probe().await.unwrap();
    tokio::time::sleep(Duration::from_millis(2200)).await;
    connector.probe().await.unwrap();
    let requests = fake.requests();
    assert_eq!(
        requests[3].headers["authorization"],
        format!("Bearer {TOKEN}")
    );
    assert_eq!(
        requests[6].headers["authorization"],
        "Bearer fictional-refreshed"
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn documented_namespace_characters_are_pinned_in_the_header() {
    let fake = FakeHttp::start(
        auth(TOKEN)
            .into_iter()
            .chain([list(vec![], "position", false)]),
    )
    .await;
    let mut settings = config();
    settings.root = DropboxRoot::Namespace("A-z_0:1".into());
    source(&fake, settings.clone())
        .unwrap()
        .probe()
        .await
        .unwrap();
    assert_eq!(
        header_json(&fake.requests()[2], "dropbox-api-path-root"),
        json!({".tag": "namespace_id", "namespace_id": "A-z_0:1"})
    );
    settings.root = DropboxRoot::Namespace("invalid/namespace".into());
    assert_eq!(source(&fake, settings).unwrap_err(), DocError::Invalid);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn file_ids_use_the_documented_opaque_suffix() {
    let opaque_id = "id:fixture+opaque=";
    let mut replies = auth(TOKEN);
    ok_file(&mut replies, opaque_id, PATH, OLD, "position", false);
    let metadata = file(opaque_id, PATH, OLD);
    replies.push(ScriptedResponse::json(metadata.clone()));
    replies.push(content_response(result_file(metadata.clone()), "abc"));
    replies.push(ScriptedResponse::json(metadata));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(item(&page).id, opaque_id);
    assert_eq!(
        connector.fetch(item(&page), LIMITS).await.unwrap().bytes,
        b"abc"
    );
    assert!(fake.remaining() == 0);
}

#[tokio::test]
async fn root_refusal_and_wrong_content_host_do_not_fall_back() {
    let mut replies = auth(TOKEN);
    replies.push(error(StatusCode::UNPROCESSABLE_ENTITY, json!({
        "error_summary":"invalid_root/...", "error": {".tag":"invalid_root", "invalid_root":
            {".tag":"team", "root_namespace_id":"67890", "home_namespace_id":"12345", "home_path":"/Fixture"}}
    })));
    let fake = FakeHttp::start(replies).await;
    assert_eq!(
        source(&fake, config())
            .unwrap()
            .list_changes(None, LIMITS)
            .await,
        Err(DocError::OutOfScope)
    );
    let result = DropboxSource::with_endpoints(
        config(),
        Endpoints {
            rpc: fake.base_url.clone(),
            content: "https://example.com/".parse().unwrap(),
        },
    );
    assert_eq!(result.unwrap_err(), DocError::OutOfScope);
    let result = DropboxSource::with_endpoints(
        config(),
        Endpoints {
            rpc: "https://example.com/".parse().unwrap(),
            content: fake.base_url.clone(),
        },
    );
    assert_eq!(result.unwrap_err(), DocError::OutOfScope);
    assert_eq!(fake.requests().len(), 3);
}

#[tokio::test]
async fn credential_files_resolve_asynchronously_and_errors_are_redacted() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let reference = SecretRef::parse(&format!("file:{}", manifest.display())).unwrap();
    assert!(reference
        .resolve()
        .await
        .unwrap()
        .starts_with("# SPDX-License-Identifier:"));
    let missing = SecretRef::File(manifest.with_file_name(format!("{TOKEN}.missing")));
    let error = missing.resolve().await.unwrap_err();
    assert_eq!(error, DocError::Denied);
    assert!(!format!("{missing:?} {error}").contains(TOKEN));
    assert!(matches!(
        SecretRef::parse(&format!("literal:{TOKEN}")),
        Err(DocError::Invalid)
    ));
}

#[tokio::test]
async fn invalid_grant_and_redirect_do_not_send_credentials_elsewhere() {
    let rejected = error(
        StatusCode::BAD_REQUEST,
        json!({"error": "invalid_grant", "error_description": TOKEN}),
    );
    let fake = FakeHttp::start([rejected]).await;
    let connector = source(&fake, config()).unwrap();
    let denied = connector.list_changes(None, LIMITS).await.unwrap_err();
    assert_eq!(denied, DocError::Denied);
    assert!(!format!("{denied} {denied:?}").contains(TOKEN));
    assert_eq!(fake.requests().len(), 1);

    let destination = FakeHttp::start([]).await;
    let mut redirect = ScriptedResponse::new(StatusCode::TEMPORARY_REDIRECT, "");
    redirect
        .headers
        .insert("location", destination.base_url.as_str().parse().unwrap());
    let mut replies = auth(TOKEN);
    replies.push(redirect);
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::Invalid)
    );
    assert_eq!(fake.requests().len(), 3);
    assert!(destination.requests().is_empty());
}

fn shared_link(label: &str, visibility: Option<&str>, audience: Option<&str>) -> Value {
    let mut link = json!({
        ".tag": "file", "url": format!("https://example.com/s/{TOKEN}-{label}"), "name": "report.txt", "id": ID,
        "link_permissions": {"allow_download": true, "can_revoke": false, "visibility_policies": [],
            "can_set_expiry": false, "can_remove_expiry": false, "can_allow_download": false,
            "can_disallow_download": false, "require_password": false},
        "client_modified": "2025-05-02T07:08:08Z", "server_modified": "2025-05-02T07:08:09Z", "rev": OLD, "size": 3
    });
    if let Some(visibility) = visibility {
        link["link_permissions"]["resolved_visibility"] = json!({".tag": visibility});
    }
    if let Some(audience) = audience {
        link["link_permissions"]["effective_audience"] = json!({".tag": audience});
    }
    link
}

#[tokio::test]
async fn acl_pages_corroborate_inheritance_and_keep_link_audiences_distinct() {
    const FOLDER_CURSOR: &str = "members?CuRsOr=%2B/+=#tail";
    let mut replies = auth(TOKEN);
    let mut shared = file(ID, PATH, OLD);
    shared["sharing_info"] = json!({"parent_shared_folder_id": "99887", "read_only": true});
    replies.push(list(vec![shared], "position", false));
    replies.push(members(
        vec![user("dbid:folder-only", false, "viewer")],
        vec![],
        Some(FOLDER_CURSOR),
    ));
    replies.push(members(vec![], vec![groups("g:inherited")], None));
    replies.push(members(
        vec![
            user("dbid:reader", false, "viewer"),
            user("dbid:traverse", false, "traverse"),
        ],
        vec![],
        Some("file-members-2"),
    ));
    replies.push(members(vec![], vec![groups("g:inherited")], None));
    let mut password = shared_link("password", Some("public"), None);
    password["link_permissions"]["require_password"] = json!(true);
    let mut expired = shared_link("expired", Some("public"), None);
    expired["expires"] = json!("2000-01-01T00:00:00Z");
    let mut no_download = shared_link("no-download", Some("public"), None);
    no_download["link_permissions"]["allow_download"] = json!(false);
    let public = shared_link("public", Some("public"), None);
    let mut team = shared_link("team", None, Some("team"));
    team[".tag"] = json!("folder");
    let signed_in = shared_link("signed-in", None, Some("public_logged_in_only"));
    let mut link_ids: Vec<_> = [
        (&public, "public"),
        (&no_download, "public"),
        (&signed_in, "signed_in"),
        (&team, "team"),
    ]
    .into_iter()
    .map(|(link, audience)| {
        let url = link["url"].as_str().unwrap();
        format!(
            "dropbox:{audience}:{}",
            hex::encode(Sha256::digest(url.as_bytes()))
        )
    })
    .collect();
    link_ids.sort();
    replies.push(links(vec![
        password,
        expired,
        public,
        no_download,
        team,
        signed_in,
        shared_link("marker", None, Some("no_one")),
    ]));
    let fake = FakeHttp::start(replies).await;
    let page = source(&fake, config())
        .unwrap()
        .list_changes(None, LIMITS)
        .await
        .unwrap();
    let grants = &item(&page).read_principals;
    assert_eq!(grants.len(), 6);
    assert_eq!(
        (grants[0].kind, grants[0].id.as_str()),
        (PrincipalKind::User, "dbid:reader")
    );
    assert_eq!(
        (grants[1].kind, grants[1].id.as_str()),
        (PrincipalKind::Group, "g:inherited")
    );
    assert_eq!(
        grants[2..]
            .iter()
            .map(|grant| (grant.kind, grant.id.as_str()))
            .collect::<Vec<_>>(),
        link_ids
            .iter()
            .map(|id| (PrincipalKind::Link, id.as_str()))
            .collect::<Vec<_>>()
    );
    assert!(!format!("{grants:?}").contains(TOKEN));
    assert!(!page.next_cursor.unwrap().as_str().contains(TOKEN));
    let requests = fake.requests();
    read_only(&requests, false);
    assert_eq!(
        requests[3..]
            .iter()
            .map(|r| (r.path_and_query.as_str(), body(r)))
            .collect::<Vec<_>>(),
        vec![
            (
                "/2/sharing/list_folder_members",
                json!({"shared_folder_id": "99887", "path": "/old"})
            ),
            (
                "/2/sharing/list_folder_members/continue",
                json!({"cursor": FOLDER_CURSOR})
            ),
            (
                "/2/sharing/list_file_members",
                json!({"file": PATH, "include_inherited": true})
            ),
            (
                "/2/sharing/list_file_members/continue",
                json!({"cursor": "file-members-2"})
            ),
            (
                "/2/sharing/list_shared_links",
                json!({"path": PATH, "direct_only": false})
            ),
        ]
    );
}

#[tokio::test]
async fn uncorroborated_inheritance_withholds_every_grant_for_that_item() {
    let mut replies = auth(TOKEN);
    let mut shared = file(ID, PATH, OLD);
    shared["sharing_info"] = json!({"parent_shared_folder_id": "99887"});
    replies.push(list(
        vec![shared, file("id:healthy", "/healthy.txt", OLD)],
        "position",
        false,
    ));
    replies.push(members(vec![], vec![groups("g:corroborated")], None));
    replies.push(members(
        vec![
            user("dbid:direct", false, "viewer"),
            user("dbid:uncorroborated", true, "viewer"),
        ],
        vec![groups("g:corroborated")],
        None,
    ));
    replies.extend(acl(&["dbid:healthy"]));
    let fake = FakeHttp::start(replies).await;
    let page = source(&fake, config())
        .unwrap()
        .list_changes(None, LIMITS)
        .await
        .unwrap();
    assert!(matches!(page.changes.as_slice(),
        [DocChange::Upsert { item: denied }, DocChange::Upsert { item: healthy }]
        if denied.id == ID && denied.read_principals.is_empty()
         && healthy.id == "id:healthy" && healthy.read_principals.len() == 1
            && healthy.read_principals[0].id == "dbid:healthy"));
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn unrecognised_acl_members_and_links_withhold_other_grants() {
    let mut unrecognised_link = shared_link("new-kind", None, Some("no_one"));
    unrecognised_link[".tag"] = json!("unknown_kind");
    let cases = [
        (
            vec![
                json!({"user": {"email": "unknown@example.com"}, "access_type": {".tag": "viewer"}}),
            ],
            vec![],
            vec![],
        ),
        (vec![user("dbid:bad/id", false, "viewer")], vec![], vec![]),
        (
            vec![user("dbid:unknown", false, "unknown_role")],
            vec![],
            vec![],
        ),
        (
            vec![],
            vec![json!({"group": {}, "access_type": {".tag": "viewer"}})],
            vec![],
        ),
        (vec![], vec![groups("g:bad/id")], vec![]),
        (
            vec![],
            vec![],
            vec![json!({".tag": "file", "name": "Unknown", "link_permissions": {}})],
        ),
        (
            vec![],
            vec![],
            vec![shared_link("unknown-audience", None, Some("unknown"))],
        ),
        (
            vec![],
            vec![],
            vec![shared_link("unknown-visibility", Some("unknown"), None)],
        ),
        (
            vec![],
            vec![],
            vec![shared_link("missing-audience", None, None)],
        ),
        (vec![], vec![], vec![unrecognised_link]),
    ];
    for (users, groups, shared_links) in cases {
        let mut replies = auth(TOKEN);
        let invalid_membership = !users.is_empty() || !groups.is_empty();
        // An earlier page carries the direct grant that must be withheld.
        replies.push(members(
            vec![user("dbid:direct", false, "viewer")],
            vec![],
            Some("page-2"),
        ));
        replies.push(members(users, groups, None));
        replies.push(links(shared_links));
        let fake = FakeHttp::start(replies).await;
        let connector = source(&fake, config()).unwrap();
        let grants = connector
            .read_acl(PATH, None, Instant::now() + LIMITS.timeout)
            .await
            .unwrap();
        assert!(
            grants.is_empty(),
            "an unverified ACL retained a direct grant"
        );
        assert_eq!(fake.remaining(), usize::from(invalid_membership));
    }
}

#[tokio::test]
async fn acl_budget_is_shared_across_folder_and_file_pages() {
    let mut replies = auth(TOKEN);
    for page in 1..=32 {
        let next = format!("folder-{page}");
        replies.push(members(
            vec![],
            vec![],
            (page < 32).then_some(next.as_str()),
        ));
    }
    for page in 1..=33 {
        let next = format!("file-{page}");
        replies.push(members(
            vec![user("dbid:direct", false, "viewer")],
            vec![],
            (page < 33).then_some(next.as_str()),
        ));
    }
    replies.push(links(vec![]));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let grants = connector
        .read_acl(PATH, Some("99887"), Instant::now() + LIMITS.timeout)
        .await
        .unwrap();
    assert!(grants.is_empty());
    assert_eq!(fake.requests().len(), 2 + 64);
    assert_eq!(fake.remaining(), 2);
}

#[tokio::test]
async fn unavailable_inheritance_denies_the_item_even_when_direct_grants_exist() {
    for (tag, continuing) in [
        ("not_a_member", false),
        ("not_a_member", true),
        ("unmounted", false),
        ("unmounted", true),
    ] {
        let mut replies = auth(TOKEN);
        let mut shared = file(ID, PATH, OLD);
        shared["sharing_info"] = json!({"parent_shared_folder_id": "99887", "read_only": true});
        replies.push(list(
            vec![shared, file("id:healthy", "/healthy.txt", OLD)],
            "position",
            false,
        ));
        if continuing {
            replies.push(members(vec![], vec![], Some("folder-cursor")));
            replies.push(nested_conflict("access_error", tag));
        } else {
            replies.push(conflict(tag));
        }
        replies.extend(acl(&["dbid:reader"]));
        let fake = FakeHttp::start(replies).await;
        let connector = source(&fake, config()).unwrap();
        let mut known = prior_file(PATH);
        known.0.principal_digest = Some(principal_digest(&[ReadPrincipal {
            kind: PrincipalKind::User,
            id: "dbid:direct".into(),
        }]));
        let listing = connector.list_page(None, LIMITS, &mut known).await.unwrap();
        assert!(matches!(listing.page.changes.as_slice(),
            [DocChange::AccessChanged { item: denied }, DocChange::Upsert { item: healthy }]
            if denied.id == ID && denied.read_principals.is_empty() && healthy.id == "id:healthy" && healthy.read_principals.len() == 1));
        assert!(listing.enumeration.unwrap().complete);
        assert_eq!(fake.remaining(), 0);
    }
}

#[tokio::test]
async fn an_unavailable_parent_folder_withholds_even_a_direct_only_file_acl() {
    for (tag, continuation) in [
        ("no_permission", true),
        ("not_a_member", false),
        ("unmounted", false),
        ("invalid_file", true),
    ] {
        let mut replies = auth(TOKEN);
        if continuation {
            replies.push(members(vec![], vec![], Some("folder-cursor")));
            replies.push(nested_conflict("access_error", tag));
        } else {
            replies.push(conflict(tag));
        }
        replies.extend(acl(&["dbid:direct"]));
        let fake = FakeHttp::start(replies).await;
        let connector = source(&fake, config()).unwrap();
        let grants = connector
            .read_acl(PATH, Some("99887"), Instant::now() + LIMITS.timeout)
            .await
            .unwrap();
        assert!(grants.is_empty(), "{tag} left a direct file grant");
        assert_eq!(fake.remaining(), 2);
    }
}

#[tokio::test]
async fn link_conflicts_never_leave_a_partial_acl_or_drop_path_scope() {
    let direct_member = || members(vec![user("dbid:reader", false, "viewer")], vec![], None);
    for (link_replies, expected) in [
        (vec![conflict("permission_denied")], 0),
        (vec![nested_conflict("path", "not_found")], 0),
        (vec![conflict("reset"), conflict("reset")], 0),
        (vec![conflict("reset"), links(vec![])], 1),
        (
            vec![ScriptedResponse::json(
                json!({"links": [], "has_more": true}),
            )],
            0,
        ),
    ] {
        let mut replies = auth(TOKEN);
        replies.push(list(vec![file(ID, PATH, OLD)], "position", false));
        replies.push(direct_member());
        replies.extend(link_replies);
        let fake = FakeHttp::start(replies).await;
        let page = source(&fake, config())
            .unwrap()
            .list_changes(None, LIMITS)
            .await
            .unwrap();
        assert_eq!(item(&page).read_principals.len(), expected);
        for request in fake
            .requests()
            .iter()
            .filter(|r| r.path_and_query == "/2/sharing/list_shared_links")
        {
            assert_eq!(body(request), json!({"path": PATH, "direct_only": false}));
        }
        assert_eq!(fake.remaining(), 0);
    }
}

#[tokio::test]
async fn file_member_conflicts_handle_missing_files_and_link_only_content() {
    for (tag, continuing) in [
        ("inside_osx_package", false),
        ("inside_osx_package", true),
        ("invalid_file", false),
        ("invalid_file", true),
        ("no_permission", false),
        ("inside_public_folder", false),
    ] {
        let link_only = matches!(tag, "inside_osx_package" | "inside_public_folder");
        let mut replies = auth(TOKEN);
        replies.push(list(vec![file(ID, PATH, OLD)], "position", false));
        if continuing {
            replies.push(members(
                vec![user("dbid:partial", false, "viewer")],
                vec![],
                Some("file-cursor"),
            ));
        }
        replies.push(nested_conflict("access_error", tag));
        if link_only {
            replies.push(links(vec![shared_link("viewer", Some("public"), None)]));
        }
        let fake = FakeHttp::start(replies).await;
        let page = source(&fake, config())
            .unwrap()
            .list_changes(None, LIMITS)
            .await
            .unwrap();
        let grants = &item(&page).read_principals;
        if link_only {
            assert!(
                matches!(grants.as_slice(), [principal] if principal.kind == PrincipalKind::Link)
            );
        } else {
            assert!(grants.is_empty());
        }
        assert_eq!(fake.remaining(), 0);
    }
}

fn native_file(path: &str, default: &str, options: &[&str]) -> Value {
    let mut native = file(ID, path, OLD);
    native["is_downloadable"] = json!(false);
    native["export_info"] = json!({"export_as": default, "export_options": options});
    native
}

fn export(file: Value, name: &str, paper_rev: Option<i64>) -> ScriptedResponse {
    let mut metadata = json!({"name": name, "size": 3, "export_hash": ABC_HASH});
    if let Some(rev) = paper_rev {
        metadata["paper_revision"] = json!(rev);
    }
    content_response(
        json!({"file_metadata": result_file(file), "export_metadata": metadata}),
        "abc",
    )
}

#[tokio::test]
async fn export_uses_advertised_office_format_and_pins_the_returned_revision() {
    let path = "/café.gsheet";
    let document = native_file(path, "xlsx", &[]);
    let rpc = FakeHttp::start([
        oauth(TOKEN, false),
        account("dbid:operator", false),
        list(vec![document.clone()], "position", false),
        members(vec![], vec![], None),
        links(vec![]),
        ScriptedResponse::json(document.clone()),
    ])
    .await;
    let content = FakeHttp::start([export(document, "café.xlsx", None)]).await;
    let connector = DropboxSource::with_endpoints(
        config(),
        Endpoints {
            rpc: rpc.base_url.clone(),
            content: content.base_url.clone(),
        },
    )
    .unwrap();
    let first = connector.list_changes(None, LIMITS).await.unwrap();
    let listed = item(&first);
    assert_eq!(
        listed.export_media_type.as_deref(),
        Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
    );
    assert_eq!(listed.size, None);
    let fetched = connector.fetch(listed, LIMITS).await.unwrap();
    assert_eq!(
        (
            fetched.media_type.as_str(),
            fetched.version.as_str(),
            fetched.bytes.as_slice()
        ),
        (listed.fetch_media_type(), OLD, b"abc".as_slice())
    );
    let requests = content.requests();
    assert_eq!(requests[0].path_and_query, "/2/files/export");
    assert_eq!(
        header_json(&requests[0], "dropbox-api-arg"),
        json!({"path": path})
    );
    assert!(requests[0].headers["dropbox-api-arg"]
        .to_str()
        .unwrap()
        .contains(r"\u00e9"));
    read_only(&requests, false);
    assert_eq!(rpc.remaining() + content.remaining(), 0);
}

#[tokio::test]
async fn paper_with_advertised_pdf_refuses_a_live_revision_race() {
    let path = "/notes.paper";
    let doc = native_file(path, "md", &["md", "pdf"]);
    let mut replies = auth(TOKEN);
    replies.push(list(vec![doc.clone()], "position", false));
    replies.push(export(doc.clone(), "notes.pdf", Some(77)));
    replies.extend(acl(&[]));
    replies.push(ScriptedResponse::json(doc.clone()));
    replies.push(export(doc, "notes.pdf", Some(78)));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let first = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(item(&first).version, format!("{OLD}:paper:77"));
    assert_eq!(
        connector.fetch(item(&first), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    let requests: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|r| r.path_and_query == "/2/files/export")
        .collect();
    assert_eq!(requests.len(), 2);
    for r in &requests {
        assert_eq!(
            header_json(r, "dropbox-api-arg"),
            json!({"path": path, "export_format": "pdf"})
        );
    }
}

#[tokio::test]
async fn export_errors_and_format_mismatches_have_typed_refusals() {
    let doc = native_file("/report.gdoc", "docx", &[]);
    let mut replies = auth(TOKEN);
    replies.push(list(vec![doc.clone()], "position", false));
    replies.extend(acl(&[]));
    for tag in ["retry_error", "invalid_export_format"] {
        replies.push(ScriptedResponse::json(doc.clone()));
        replies.push(conflict(tag));
    }
    replies.push(ScriptedResponse::json(doc.clone()));
    replies.push(error(StatusCode::CONFLICT, json!({
        "error_summary":"path/not_found/...", "error":{".tag":"path","path":{".tag":"not_found"}}
    })));
    replies.push(ScriptedResponse::json(doc.clone()));
    replies.push(export(doc, "report.html", None));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let first = connector.list_changes(None, LIMITS).await.unwrap();
    for reason in [
        DocError::Unavailable,
        DocError::UnsupportedMedia,
        DocError::VersionChanged,
        DocError::UnsupportedMedia,
    ] {
        assert_eq!(connector.fetch(item(&first), LIMITS).await, Err(reason));
    }
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn content_lookup_conflicts_have_typed_refusals_on_both_routes() {
    for document in [
        file(ID, PATH, OLD),
        native_file("/report.gdoc", "docx", &[]),
    ] {
        let mut replies = auth(TOKEN);
        replies.push(list(vec![document.clone()], "position", false));
        replies.extend(acl(&[]));
        for tag in ["restricted_content", "unsupported_content_type"] {
            replies.push(ScriptedResponse::json(document.clone()));
            replies.push(nested_conflict("path", tag));
        }
        let fake = FakeHttp::start(replies).await;
        let connector = source(&fake, config()).unwrap();
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        assert_eq!(
            connector.fetch(item(&page), LIMITS).await,
            Err(DocError::Denied)
        );
        assert_eq!(
            connector.fetch(item(&page), LIMITS).await,
            Err(DocError::UnsupportedMedia)
        );
        assert_eq!(fake.remaining(), 0);
    }
}

#[tokio::test]
async fn stream_without_content_length_enforces_the_byte_limit() {
    let mut replies = auth(TOKEN);
    let doc = native_file("/report.gdoc", "docx", &[]);
    replies.push(list(vec![doc.clone()], "position", false));
    replies.extend(acl(&[]));
    replies.push(ScriptedResponse::json(doc.clone()));
    let stream = tokio_stream::iter([
        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"abc")),
        Ok(axum::body::Bytes::from_static(b"too long")),
    ]);
    replies.push(content_response(
        json!({
            "file_metadata": result_file(doc), "export_metadata": {"name":"report.docx", "size": 3}
        }),
        axum::body::Body::from_stream(stream),
    ));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let first = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        connector
            .fetch(
                item(&first),
                DocLimits {
                    max_bytes: 3,
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::TooLarge)
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn historical_download_checks_current_path_and_response_identity() {
    let mut replies = auth(TOKEN);
    ok_file(&mut replies, ID, PATH, OLD, "position", false);
    replies.push(ScriptedResponse::json(file(ID, PATH, NEW)));
    replies.push(content_response(result_file(file(ID, PATH, OLD)), "old"));
    replies.push(ScriptedResponse::json(file(ID, PATH, NEW)));
    replies.push(ScriptedResponse::json(file(ID, PATH, NEW)));
    replies.push(content_response(
        result_file(file("id:other", PATH, OLD)),
        "bad",
    ));
    replies.push(ScriptedResponse::json(file(ID, PATH, NEW)));
    replies.push(content_response(result_file(file(ID, PATH, OLD)), "old"));
    replies.push(error(StatusCode::CONFLICT, json!({
        "error_summary":"path/not_found/...", "error":{".tag":"path","path":{".tag":"not_found"}}
    })));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let first = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        connector.fetch(item(&first), LIMITS).await.unwrap().bytes,
        b"old"
    );
    assert_eq!(
        connector.fetch(item(&first), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(
        connector.fetch(item(&first), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn fetch_refuses_a_missing_or_replaced_path_before_downloading() {
    let mut replies = auth(TOKEN);
    ok_file(&mut replies, ID, PATH, OLD, "position", false);
    replies.push(nested_conflict("path", "not_found"));
    replies.push(ScriptedResponse::json(file("id:replacement", PATH, NEW)));
    replies.push(ScriptedResponse::json(file(ID, "/other/report.txt", OLD)));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    for reason in [
        DocError::VersionChanged,
        DocError::VersionChanged,
        DocError::OutOfScope,
    ] {
        assert_eq!(connector.fetch(item(&page), LIMITS).await, Err(reason));
    }
    assert!(fake
        .requests()
        .iter()
        .all(|r| r.path_and_query != "/2/files/download"));
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn restricted_file_metadata_is_denied_before_content_access() {
    let mut replies = auth(TOKEN);
    ok_file(&mut replies, ID, PATH, OLD, "position", false);
    replies.push(nested_conflict("path", "restricted_content"));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        connector.fetch(item(&page), LIMITS).await,
        Err(DocError::Denied)
    );
    assert_eq!(
        fake.requests().last().unwrap().path_and_query,
        "/2/files/get_metadata"
    );
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn scoped_download_uses_documented_result_metadata_and_checks_optional_hashes() {
    let mut replies = auth(TOKEN);
    ok_file(&mut replies, ID, PATH, OLD, "position", false);
    let mut meta = file(ID, PATH, OLD);
    meta.as_object_mut().unwrap().remove("path_lower");
    meta["content_hash"] = json!(ABC_HASH);
    replies.push(ScriptedResponse::json(meta.clone()));
    let mut download = content_response(result_file(meta.clone()), "abc");
    download.headers.remove("content-type");
    replies.push(download);
    replies.push(ScriptedResponse::json(meta.clone()));
    replies.push(ScriptedResponse::json(meta.clone()));
    let mut response_meta = result_file(meta.clone());
    response_meta
        .as_object_mut()
        .unwrap()
        .remove("content_hash");
    replies.push(content_response(response_meta, "bad"));
    // A post-fetch lookup would succeed if the hash check were bypassed.
    replies.push(ScriptedResponse::json(meta));
    let fake = FakeHttp::start(replies).await;
    let connector = source(&fake, config()).unwrap();
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        connector.fetch(item(&page), LIMITS).await.unwrap().bytes,
        b"abc"
    );
    assert_eq!(
        connector.fetch(item(&page), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_eq!(fake.remaining(), 1);
}
