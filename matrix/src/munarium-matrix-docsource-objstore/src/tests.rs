// SPDX-License-Identifier: Apache-2.0

use std::{collections::BTreeMap, time::Duration};

use chrono::Utc;
use munarium_matrix_docsource::testkit::{
    assert_conformance, ConnectorFixture, FakeHttp, RecordedRequest, Scenario, ScriptedResponse,
};
use munarium_matrix_docsource::{KnownDocument, MAX_CURSOR_BYTES};
use reqwest::{header, Method, StatusCode};

use super::*;

mod class_upload;
mod emulator;
mod identities;

const BUCKET: &str = "matrix-documents";
const PREFIX: &str = "exports/";
const DATE: &str = "Thu, 03 Dec 2026 17:00:00 GMT";
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 32,
    timeout: Duration::from_secs(8),
};
const MARKER: &str = "fictional-sensitive-marker";
const OPAQUE_TOKEN: &str = "https://example.com/next?Page=abc%2F+=&Opaque=#z";
const KINDS: [Kind; 3] = [Kind::AzBlob, Kind::S3, Kind::Gcs];

fn open(
    kind: Kind,
    endpoint: &Url,
    hosts: &[&str],
    google: Option<GoogleToken>,
    aws_imds: Option<&Url>,
    azure_msi: Option<&Url>,
) -> ObjectDocumentSource {
    let root = endpoint.as_str().trim_end_matches('/').to_owned();
    let data = auth::url(&format!("{root}/{BUCKET}")).unwrap();
    let retry = RetryConfig {
        max_retries: 0,
        ..Default::default()
    };
    let (auth, factory): (_, Box<OpenStore>) = match kind {
        Kind::AzBlob => {
            let builder = MicrosoftAzureBuilder::new()
                .with_account("matrixfixture")
                .with_container_name(BUCKET)
                .with_endpoint(root)
                .with_retry(retry);
            let tokens = azure_msi.map(|endpoint| AzureToken::Managed {
                endpoint: endpoint.clone(),
                client_id: None,
                identity_header: None,
            });
            (
                tokens.as_ref().map_or(AuthRoute::None, AzureToken::route),
                Box::new(move |wire| {
                    let builder = builder.clone().with_http_connector(wire.clone());
                    let builder = match tokens.as_ref() {
                        Some(tokens) => {
                            builder.with_credentials(Credentials::new(wire, tokens.clone()))
                        }
                        None => builder.with_skip_signature(true),
                    };
                    Ok(Arc::new(builder.build()?))
                }),
            )
        }
        Kind::S3 => {
            let mut builder = AmazonS3Builder::new()
                .with_bucket_name(BUCKET)
                .with_region("us-east-1")
                .with_endpoint(root)
                .with_allow_http(true)
                .with_retry(retry);
            let route = if let Some(metadata) = aws_imds {
                builder = builder.with_metadata_endpoint(metadata.as_str().trim_end_matches('/'));
                AuthRoute::AwsImds(metadata.clone())
            } else {
                builder = builder.with_skip_signature(true);
                AuthRoute::None
            };
            (
                route,
                Box::new(move |wire| {
                    Ok(Arc::new(builder.clone().with_http_connector(wire).build()?))
                }),
            )
        }
        Kind::Gcs => {
            let builder = GoogleCloudStorageBuilder::new()
                .with_bucket_name(BUCKET)
                .with_base_url(&root)
                .with_retry(retry);
            let route = google.as_ref().map_or(AuthRoute::None, GoogleToken::route);
            (
                route,
                Box::new(move |wire| {
                    let mut builder = builder.clone().with_http_connector(wire.clone());
                    if let Some(token) = google.clone() {
                        builder = builder.with_credentials(Credentials::new(wire, token));
                    } else {
                        builder = builder
                            .with_credentials(Arc::new(
                                object_store::client::StaticCredentialProvider::new(
                                    object_store::gcp::GcpCredential {
                                        bearer: String::new(),
                                    },
                                ),
                            ))
                            .with_skip_signature(true);
                    }
                    Ok(Arc::new(builder.build()?))
                }),
            )
        }
    };
    ObjectDocumentSource::open(
        kind,
        data,
        auth,
        "tenant-fixture/source-fixture".into(),
        PREFIX.into(),
        hosts.iter().map(|host| (*host).into()).collect(),
        "curated".into(),
        factory,
    )
    .unwrap()
}

fn source(kind: Kind, fake: &FakeHttp) -> ObjectDocumentSource {
    open(kind, &fake.base_url, &["127.0.0.1"], None, None, None)
}

fn xml(status: StatusCode, body: impl Into<String>) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(status, body.into());
    response.headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/xml"),
    );
    response
}

fn listing(kind: Kind, objects: &[(&str, &str, u64)], next: Option<&str>) -> ScriptedResponse {
    listing_fields(kind, objects, next, false)
}

fn sparse_listing(
    kind: Kind,
    objects: &[(&str, &str, u64)],
    next: Option<&str>,
) -> ScriptedResponse {
    listing_fields(kind, objects, next, true)
}

fn listing_fields(
    kind: Kind,
    objects: &[(&str, &str, u64)],
    next: Option<&str>,
    sparse: bool,
) -> ScriptedResponse {
    let next = next.map(quick_xml::escape::escape);
    let mut entries = String::new();
    for (name, tag, size) in objects {
        let name = quick_xml::escape::escape(*name);
        if kind == Kind::AzBlob {
            let media = if sparse {
                ""
            } else {
                "<Content-Type>text/plain</Content-Type>"
            };
            entries.push_str(&format!(
                "<Blob><Name>{PREFIX}{name}</Name><Properties><Last-Modified>{DATE}</Last-Modified><Etag>{tag}</Etag><Content-Length>{size}</Content-Length>{media}</Properties></Blob>"
            ));
        } else {
            let modified = if sparse {
                ""
            } else {
                "<LastModified>2026-12-03T17:00:00.000Z</LastModified>"
            };
            let generation = if kind == Kind::Gcs {
                format!("<Generation>{}</Generation>", generation_for(tag))
            } else {
                String::new()
            };
            entries.push_str(&format!(
                "<Contents><Key>{PREFIX}{name}</Key>{generation}{modified}<ETag>\"{tag}\"</ETag><Size>{size}</Size><StorageClass>STANDARD</StorageClass></Contents>"
            ));
        }
    }
    if kind == Kind::AzBlob {
        return xml(StatusCode::OK, format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"https://matrixfixture.blob.core.windows.net/\" ContainerName=\"{BUCKET}\"><Prefix>{PREFIX}</Prefix><Blobs>{entries}</Blobs><NextMarker>{}</NextMarker></EnumerationResults>",
            next.as_deref().unwrap_or_default()
        ));
    }
    let namespace = if kind == Kind::S3 {
        "http://s3.amazonaws.com/doc/2006-03-01/"
    } else {
        "http://doc.s3.amazonaws.com/2006-03-01"
    };
    let token = next.as_deref().map_or_else(String::new, |value| {
        format!("<NextContinuationToken>{value}</NextContinuationToken>")
    });
    xml(StatusCode::OK, format!(
        "<ListBucketResult xmlns=\"{namespace}\"><Name>{BUCKET}</Name><Prefix>{PREFIX}</Prefix><KeyCount>{}</KeyCount><MaxKeys>32</MaxKeys><IsTruncated>{}</IsTruncated>{token}{entries}</ListBucketResult>",
        objects.len(), next.is_some()
    ))
}

fn tag(kind: Kind, version: u8) -> &'static str {
    match (kind, version) {
        (Kind::AzBlob, 1) => "0x8CB171DBEAD6A6B",
        (Kind::AzBlob, _) => "0x8CB171DBEAD6A6C",
        (_, 1) => "881f7881ac1bc144a2672e45babb8839",
        (_, _) => "2281880ef78388266ecd7d4c1b472a0e",
    }
}

fn generation_for(etag: &str) -> &'static str {
    if etag == tag(Kind::Gcs, 2) {
        "1360887759327001"
    } else {
        "1360887759327000"
    }
}

fn object(kind: Kind, tag: &str, size: u64, body: &'static str) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(StatusCode::OK, body);
    response
        .headers
        .insert(header::LAST_MODIFIED, DATE.parse().unwrap());
    response
        .headers
        .insert(header::ETAG, format!("\"{tag}\"").parse().unwrap());
    if kind == Kind::Gcs {
        response
            .headers
            .insert("x-goog-generation", generation_for(tag).parse().unwrap());
    }
    response.headers.insert(
        header::CONTENT_TYPE,
        "text/plain; charset=utf-8".parse().unwrap(),
    );
    response
        .headers
        .insert(header::CONTENT_LENGTH, size.to_string().parse().unwrap());
    response
}

fn vendor_error(kind: Kind, status: StatusCode, code: &str) -> ScriptedResponse {
    let code = match (kind, code) {
        (Kind::AzBlob, "PreconditionFailed") => "ConditionNotMet",
        (Kind::AzBlob, "NoSuchKey") => "BlobNotFound",
        (Kind::AzBlob, "InternalError") => "OperationTimedOut",
        (Kind::AzBlob, "AccessDenied") => "AuthorizationFailure",
        (Kind::Gcs, "ServerBusy") => "ServiceUnavailable",
        (Kind::Gcs, "PermissionDenied") => "AccessDenied",
        _ => code,
    };
    let mut response = xml(
        status,
        format!(
            "<?xml version=\"1.0\"?><Error><Code>{code}</Code><Message>{MARKER}</Message></Error>"
        ),
    );
    if kind == Kind::AzBlob {
        response
            .headers
            .insert("x-ms-error-code", code.parse().unwrap());
    }
    response
}

fn head_error(kind: Kind, status: StatusCode, code: &str) -> ScriptedResponse {
    let mut response = vendor_error(kind, status, code);
    response.body = axum::body::Body::empty();
    response
}

fn upsert(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected an upsert");
    };
    item
}

fn position(request: &RecordedRequest, kind: Kind) -> Option<String> {
    let url = Url::parse(&format!("http://127.0.0.1{}", request.path_and_query)).unwrap();
    let query: BTreeMap<_, _> = url
        .query_pairs()
        .map(|(key, value)| (key.to_ascii_lowercase(), value))
        .collect();
    assert_eq!(request.method, Method::GET);
    let path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8()
        .unwrap();
    assert_eq!(path.trim_end_matches('/'), format!("/{BUCKET}"));
    assert_eq!(query["prefix"], PREFIX);
    if kind == Kind::AzBlob {
        assert_eq!(query["comp"], "list");
        assert_eq!(query["restype"], "container");
        assert!(query.contains_key("maxresults"));
        query.get("marker").map(ToString::to_string)
    } else {
        assert_eq!(query["list-type"], "2");
        assert!(query.contains_key("max-keys"));
        query.get("continuation-token").map(ToString::to_string)
    }
}

fn assert_pinned(request: &RecordedRequest, method: Method, item: &DocumentRef) {
    assert_eq!(request.method, method);
    if item.scope.starts_with("gcs:") {
        assert_eq!(request.headers[wire::GCS_GENERATION_MATCH], item.version);
        assert!(!request.headers.contains_key(header::IF_MATCH));
    } else {
        assert_eq!(request.headers[header::IF_MATCH], item.version);
    }
    let path = percent_encoding::percent_decode_str(&request.path_and_query)
        .decode_utf8()
        .unwrap();
    assert_eq!(path, format!("/{BUCKET}/{PREFIX}{}", item.path.as_str()));
    assert!(request.body.is_empty());
}

#[tokio::test]
async fn pages_resume_from_opaque_tokens_and_never_send_a_write() {
    for kind in KINDS {
        let v = tag(kind, 1);
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("a & b.txt", v, 3)], Some(OPAQUE_TOKEN)),
            object(kind, v, 3, ""),
            sparse_listing(kind, &[("next.txt", v, 3)], Some("token/two")),
            object(kind, v, 3, ""),
            sparse_listing(kind, &[("last.txt", v, 3)], None),
            object(kind, v, 3, ""),
        ])
        .await;
        let mut cursor = None;
        for (index, name) in ["a & b.txt", "next.txt", "last.txt"]
            .into_iter()
            .enumerate()
        {
            let connector = source(kind, &fake);
            let page = connector
                .list_changes(cursor.as_ref(), LIMITS)
                .await
                .unwrap();
            let item = upsert(&page);
            assert_eq!(item.path.as_str(), name);
            assert_eq!(item.media_type, "text/plain");
            assert!(item.read_principals.is_empty() && item.export_media_type.is_none());
            assert!(page.skipped.is_empty());
            assert_eq!(page.more, index < 2);
            page.validate(cursor.as_ref(), LIMITS.max_items).unwrap();
            let stored = serde_json::from_str::<serde_json::Value>(
                page.next_cursor.as_ref().unwrap().as_str(),
            )
            .unwrap();
            let token = [Some(OPAQUE_TOKEN), Some("token/two"), None][index];
            assert_eq!(
                stored,
                serde_json::json!({
                    "schema": CURSOR_SCHEMA,
                    "scope": connector.scope,
                    "token": token,
                })
            );
            let calls = fake.requests();
            assert_eq!(
                position(&calls[index * 2], kind).as_deref(),
                [None, Some(OPAQUE_TOKEN), Some("token/two")][index]
            );
            assert_pinned(&calls[index * 2 + 1], Method::HEAD, item);
            cursor =
                serde_json::from_str(&serde_json::to_string(&page.next_cursor).unwrap()).unwrap();
        }
        assert_eq!(fake.remaining(), 0);
        assert!(fake
            .requests()
            .iter()
            .all(|call| matches!(call.method, Method::GET | Method::HEAD)));
    }
}

#[tokio::test]
async fn failed_page_replays_from_the_same_position() {
    for kind in KINDS {
        let v = tag(kind, 1);
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("old.txt", v, 3)], None),
            object(kind, v, 3, ""),
            sparse_listing(kind, &[("first.txt", v, 3)], Some("next")),
            object(kind, v, 3, ""),
            sparse_listing(kind, &[("second.txt", v, 3), ("third.txt", v, 3)], None),
            object(kind, v, 3, ""),
            head_error(kind, StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
            head_error(kind, StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
            head_error(kind, StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
            sparse_listing(kind, &[("second.txt", v, 3), ("third.txt", v, 3)], None),
            object(kind, v, 3, ""),
            object(kind, v, 3, ""),
        ])
        .await;
        let connector = source(kind, &fake);
        let first = connector.list_changes(None, LIMITS).await.unwrap();
        let next = connector
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert_eq!(next.changes.len(), 1);
        assert!(next.more);
        assert_eq!(
            connector
                .list_changes(next.next_cursor.as_ref(), LIMITS)
                .await,
            Err(DocError::Unavailable)
        );
        let result = source(kind, &fake)
            .list_changes(next.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert_eq!(result.changes.len(), 2);
        assert!(!result.more);
        assert!(
            matches!(&result.changes[0], DocChange::Upsert { item } if item.id == "second.txt")
        );
        assert!(matches!(&result.changes[1], DocChange::Upsert { item } if item.id == "third.txt"));
        let calls = fake.requests();
        assert_eq!(position(&calls[4], kind).as_deref(), Some("next"));
        assert_eq!(position(&calls[9], kind).as_deref(), Some("next"));
    }
}

#[tokio::test]
async fn terminal_positions_restart_and_emit_only_current_keys() {
    for kind in KINDS {
        let v = tag(kind, 1);
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("old/report.txt", v, 3)], None),
            object(kind, v, 3, ""),
            sparse_listing(kind, &[("new/report.txt", v, 3)], None),
            object(kind, v, 3, ""),
            sparse_listing(kind, &[("new/report.txt", v, 3)], None),
            object(kind, v, 3, ""),
            listing(kind, &[], None),
        ])
        .await;
        let connector = source(kind, &fake);
        assert_eq!(
            connector.capabilities().change_detection,
            ChangeDetection::FullEnumeration
        );
        let limits = DocLimits {
            max_items: 1,
            ..LIMITS
        };
        let initial = connector.list_changes(None, limits).await.unwrap();
        let first = upsert(&initial);
        let renamed = connector
            .list_changes(initial.next_cursor.as_ref(), limits)
            .await
            .unwrap();
        let second = upsert(&renamed);
        assert_ne!(first.id, second.id);
        assert_eq!(second.path.as_str(), "new/report.txt");
        assert!(!renamed.more);
        assert_eq!(renamed.changes.len(), 1);
        assert_eq!(initial.next_cursor, renamed.next_cursor);
        let same = source(kind, &fake)
            .list_changes(renamed.next_cursor.as_ref(), limits)
            .await
            .unwrap();
        assert_eq!(same.changes, renamed.changes);
        assert!(!same.more);
        let empty = connector
            .list_changes(same.next_cursor.as_ref(), limits)
            .await
            .unwrap();
        assert!(empty.changes.is_empty());
        assert!(!empty.more);
        let calls = fake.requests();
        for index in [0, 2, 4, 6] {
            assert_eq!(position(&calls[index], kind), None);
        }
    }
}

#[tokio::test]
async fn metadata_pin_replacement_and_byte_budget_are_enforced() {
    for kind in KINDS {
        let a = tag(kind, 1);
        let b = tag(kind, 2);
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("item.txt", a, 3)], None),
            object(kind, a, 3, ""),
            object(kind, a, 3, "old"),
            vendor_error(kind, StatusCode::PRECONDITION_FAILED, "PreconditionFailed"),
            sparse_listing(kind, &[("item.txt", b, 3)], None),
            object(kind, b, 3, ""),
            object(kind, b, 3, "new"),
            object(kind, a, 3, "bad"),
        ])
        .await;
        let connector = source(kind, &fake);
        let first = connector.list_changes(None, LIMITS).await.unwrap();
        let old = upsert(&first);
        assert_eq!(
            connector
                .fetch(
                    old,
                    DocLimits {
                        max_bytes: 2,
                        ..LIMITS
                    }
                )
                .await,
            Err(DocError::TooLarge)
        );
        assert_eq!(connector.fetch(old, LIMITS).await.unwrap().bytes, b"old");
        assert_eq!(
            connector.fetch(old, LIMITS).await,
            Err(DocError::VersionChanged)
        );
        let new = connector
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        let item = upsert(&new);
        assert_eq!(item.id, old.id);
        assert_ne!(item.version, old.version);
        assert_eq!(connector.fetch(item, LIMITS).await.unwrap().bytes, b"new");
        assert_eq!(
            connector.fetch(item, LIMITS).await,
            Err(DocError::VersionChanged)
        );
        let requests = fake.requests();
        assert_pinned(&requests[2], Method::GET, old);
        assert_pinned(&requests[6], Method::GET, item);
        if kind == Kind::Gcs {
            assert_eq!(requests[6].headers[header::ACCEPT_ENCODING], "gzip");
        }
    }
}

#[tokio::test]
async fn chunked_download_checks_every_byte_against_the_budget() {
    use axum::body::{Body, Bytes};
    use futures_util::stream;

    let kind = Kind::Gcs;
    let tag = tag(kind, 1);
    let chunked = |chunks: [&'static [u8]; 2]| {
        let mut response = object(kind, tag, 3, "");
        response.headers.remove(header::CONTENT_LENGTH);
        response.body = Body::from_stream(stream::iter(
            chunks.map(|chunk| Ok::<_, std::io::Error>(Bytes::from_static(chunk))),
        ));
        response
    };
    let fake = FakeHttp::start([
        sparse_listing(kind, &[("item.txt", tag, 3)], None),
        object(kind, tag, 3, ""),
        chunked([b"o", b"ld"]),
        chunked([b"ov", b"er"]),
    ])
    .await;
    let connector = source(kind, &fake);
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    let item = upsert(&page);
    let limits = DocLimits {
        max_bytes: 3,
        ..LIMITS
    };
    assert_eq!(connector.fetch(item, limits).await.unwrap().bytes, b"old");
    assert_eq!(connector.fetch(item, limits).await, Err(DocError::TooLarge));
}

#[tokio::test]
async fn downloads_binary_bytes_with_the_declared_media_type() {
    use axum::body::Body;

    const BINARY: &[u8] = b"%PDF-1.7\0\xFF";
    for kind in KINDS {
        let version = tag(kind, 1);
        let size = BINARY.len() as u64;
        let mut head = object(kind, version, size, "");
        head.headers
            .insert(header::CONTENT_TYPE, "application/pdf".parse().unwrap());
        let mut download = object(kind, version, size, "");
        download.headers = head.headers.clone();
        download.body = Body::from(BINARY);
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("report.pdf", version, size)], None),
            head,
            download,
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        let item = upsert(&page);
        let result = connector.fetch(item, LIMITS).await.unwrap();
        assert_eq!(result.bytes, BINARY);
        assert_eq!(result.media_type, "application/pdf");
        assert_eq!(item.export_media_type, None);
        assert_pinned(&fake.requests()[2], Method::GET, item);
    }
}

#[tokio::test]
async fn conditional_success_proves_version_with_optional_response_headers_absent() {
    for kind in KINDS {
        let version = tag(kind, 1);
        let omit_optional = |mut response: ScriptedResponse| {
            response.headers.remove(header::ETAG);
            response.headers.remove(header::LAST_MODIFIED);
            response
        };
        let mut wrong_type = object(kind, version, 3, "old");
        wrong_type
            .headers
            .insert(header::CONTENT_TYPE, "application/pdf".parse().unwrap());
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("report.txt", version, 3)], None),
            object(kind, version, 3, ""),
            omit_optional(object(kind, version, 3, "old")),
            wrong_type,
            object(kind, version, 2, "ol"),
            vendor_error(kind, StatusCode::NOT_FOUND, "NoSuchKey"),
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        let item = upsert(&page);
        let fetch = connector.fetch(item, LIMITS).await.unwrap();
        assert_eq!(fetch.bytes, b"old");
        assert_eq!(fetch.version, item.version);
        let calls = fake.requests();
        assert_pinned(&calls[1], Method::HEAD, item);
        assert_pinned(&calls[2], Method::GET, item);
        for reason in [
            DocError::UnsupportedMedia,
            DocError::VersionChanged,
            DocError::VersionChanged,
        ] {
            assert_eq!(connector.fetch(item, LIMITS).await, Err(reason));
        }
        assert_eq!(fake.remaining(), 0);
    }
}

#[tokio::test]
async fn malformed_cursors_limits_and_unpinnable_refs_stop_before_data_requests() {
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        sparse_listing(kind, &[("report.txt", tag(kind, 1), 3)], None),
        object(kind, tag(kind, 1), 3, ""),
    ])
    .await;
    let connector = source(kind, &fake);
    assert_eq!(
        connector
            .list_changes(Some(&Cursor::new("{")), LIMITS)
            .await,
        Err(DocError::Invalid)
    );
    assert_eq!(
        connector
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
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    let mut item = upsert(&page).clone();
    item.version = "*".into();
    assert_eq!(
        connector.fetch(&item, LIMITS).await,
        Err(DocError::VersionChanged)
    );
    item = upsert(&page).clone();
    item.export_media_type = Some("application/pdf".into());
    assert_eq!(
        connector.fetch(&item, LIMITS).await,
        Err(DocError::UnsupportedMedia)
    );
    item = upsert(&page).clone();
    item.size = None;
    assert_eq!(connector.fetch(&item, LIMITS).await, Err(DocError::Invalid));
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test]
async fn listing_cannot_return_a_sibling_prefix_and_redirects_are_never_followed() {
    let kind = Kind::S3;
    let tag = tag(kind, 1);
    let sibling = xml(
        StatusCode::OK,
        format!("<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>exports-other/document.txt</Key><LastModified>2026-12-03T17:00:00.000Z</LastModified><ETag>\"{tag}\"</ETag><Size>3</Size></Contents></ListBucketResult>"),
    );
    let mut redirect = ScriptedResponse::new(StatusCode::TEMPORARY_REDIRECT, "");
    redirect.headers.insert(
        header::LOCATION,
        "https://example.com/fictional".parse().unwrap(),
    );
    let fake = FakeHttp::start([sibling, redirect]).await;
    let connector = source(kind, &fake);
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::Unavailable)
    );
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test]
async fn scope_and_allow_hosts_fail_before_network_activity() {
    for kind in KINDS {
        let v = tag(kind, 1);
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("item.txt", v, 3)], None),
            object(kind, v, 3, ""),
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        let mut item = upsert(&page).clone();
        item.scope.push_str("-other-tenant");
        assert_eq!(
            connector.fetch(&item, LIMITS).await,
            Err(DocError::OutOfScope)
        );
        let mut item = upsert(&page).clone();
        item.id = "other.txt".into();
        assert_eq!(
            connector.fetch(&item, LIMITS).await,
            Err(DocError::OutOfScope)
        );
        let other = open(kind, &fake.base_url, &["example.com"], None, None, None);
        assert_eq!(
            other.list_changes(None, LIMITS).await,
            Err(DocError::OutOfScope)
        );
        let tampered = page
            .next_cursor
            .unwrap()
            .as_str()
            .replace(&connector.scope, "different-scope");
        assert_eq!(
            connector
                .list_changes(Some(&Cursor::new(tampered)), LIMITS)
                .await,
            Err(DocError::OutOfScope)
        );
        assert_eq!(fake.requests().len(), 2);
    }
}

#[tokio::test]
async fn invalid_paths_and_content_encodings_do_not_alias_documents() {
    for kind in KINDS {
        let v = tag(kind, 1);
        let mut encoded = object(kind, v, 3, "");
        encoded
            .headers
            .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("directory/", v, 0), ("encoded.txt", v, 3)], None),
            encoded,
        ])
        .await;
        let page = source(kind, &fake)
            .list_changes(None, LIMITS)
            .await
            .unwrap();
        assert!(page.changes.is_empty());
        assert_eq!(
            page.skipped,
            [
                DocSkip {
                    id: Some("directory/".into()),
                    reason: DocError::Invalid
                },
                DocSkip {
                    id: Some("encoded.txt".into()),
                    reason: DocError::UnsupportedMedia
                },
            ]
        );
        assert_eq!(fake.requests().len(), 2);
    }
}

#[tokio::test]
async fn optional_listing_fields_do_not_hide_other_records_or_the_next_position() {
    for kind in KINDS {
        let version = tag(kind, 1);
        let body = if kind == Kind::AzBlob {
            format!("<EnumerationResults><Blobs><Blob><Name>{PREFIX}incomplete.txt</Name></Blob><Blob><Name>{PREFIX}good.txt</Name><Properties><Last-Modified>{DATE}</Last-Modified><Content-Type>text/plain</Content-Type><Content-Length>3</Content-Length><Etag>{version}</Etag></Properties></Blob></Blobs><NextMarker>opaque-next</NextMarker></EnumerationResults>")
        } else {
            let generation = if kind == Kind::Gcs {
                format!("<Generation>{}</Generation>", generation_for(version))
            } else {
                String::new()
            };
            format!("<ListBucketResult><IsTruncated>true</IsTruncated><KeyCount>2</KeyCount><NextContinuationToken>opaque-next</NextContinuationToken><Contents><Key>{PREFIX}incomplete.txt</Key></Contents><Contents><Key>{PREFIX}good.txt</Key>{generation}<LastModified>2026-12-03T17:00:00Z</LastModified><Size>3</Size><ETag>\"{version}\"</ETag></Contents></ListBucketResult>")
        };
        let fake = FakeHttp::start([
            xml(StatusCode::OK, body),
            object(kind, version, 3, ""),
            listing(kind, &[], None),
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        assert_eq!(page.changes.len(), 2);
        assert!(
            matches!(&page.changes[0], DocChange::Upsert { item } if item.id == "incomplete.txt")
        );
        assert!(matches!(&page.changes[1], DocChange::Upsert { item } if item.id == "good.txt"));
        assert!(page.skipped.is_empty());
        assert!(page.more);
        let terminal = connector
            .list_changes(page.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert!(!terminal.more);
        let requests = fake.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].method, Method::HEAD);
        let path = fake.base_url.join(&requests[1].path_and_query).unwrap();
        assert!(percent_encoding::percent_decode_str(path.path())
            .decode_utf8()
            .unwrap()
            .ends_with("incomplete.txt"));
        assert_eq!(position(&requests[2], kind).as_deref(), Some("opaque-next"));
    }
}

#[test]
fn names_follow_provider_rules() {
    for (kind, valid, invalid) in [
        (
            Kind::AzBlob,
            &["reports", "fi-xture", "$root"][..],
            &["Aaa", "aa", "a--b", "a.b", "a_b", "-ab", "ab-"][..],
        ),
        (
            Kind::S3,
            &["reports", "fixture.example.com", "bucket-2"][..],
            &[
                "Aaa",
                "a_b",
                "abc..def",
                "127.0.0.1",
                "xn--fixture",
                "sthree-fixture",
                "amzn-s3-demo-fixture",
                "fixture-s3alias",
                "fixture--ol-s3",
                "fixture.mrap",
                "fixture--x-s3",
                "fixture--table-s3",
            ][..],
        ),
        (
            Kind::Gcs,
            &["foo_bar.example.com", "fixture", "a-b"][..],
            &[
                "aa",
                "_name",
                "Aaa",
                "127.0.0.1",
                "goog-fixture",
                "my-google-fixture",
                "my-g00gle-fixture",
                "a..bc",
            ][..],
        ),
    ] {
        for name in valid {
            assert_eq!(validate_name(kind, name), Ok(()), "{}: {name}", kind.name());
        }
        for name in invalid {
            assert_eq!(
                validate_name(kind, name),
                Err(DocError::Invalid),
                "{}: {name}",
                kind.name()
            );
        }
        assert_eq!(validate_name(kind, &"a".repeat(64)), Err(DocError::Invalid));
    }
}

#[tokio::test]
async fn complete_listing_needs_no_head_and_s3_multipart_etags_stay_opaque() {
    let multipart = "881f7881ac1bc144a2672e45babb8839-4";
    for kind in KINDS {
        let v = if kind == Kind::S3 {
            multipart
        } else {
            tag(kind, 1)
        };
        let fake = FakeHttp::start([
            listing(kind, &[("report.txt", v, 3)], None),
            object(kind, v, 3, "old"),
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        let item = upsert(&page);
        assert_eq!(item.size, Some(3));
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(connector.fetch(item, LIMITS).await.unwrap().bytes, b"old");
        let calls = fake.requests();
        assert_pinned(&calls[1], Method::GET, item);
        if kind == Kind::S3 {
            assert_eq!(item.version, format!("\"{multipart}\""));
        }
    }
}

#[tokio::test]
async fn gcs_fetch_requires_the_served_generation_even_if_etag_matches() {
    let kind = Kind::Gcs;
    let v = tag(kind, 1);
    let mut other = object(kind, v, 3, "new");
    other.headers.insert(
        "x-goog-generation",
        generation_for(tag(kind, 2)).parse().unwrap(),
    );
    let mut missing = object(kind, v, 3, "old");
    missing.headers.remove("x-goog-generation");
    let fake = FakeHttp::start([
        listing(kind, &[("report.txt", v, 3)], None),
        other,
        missing,
        object(kind, "changed-metadata-etag", 3, "old"),
    ])
    .await;
    let connector = source(kind, &fake);
    let page = connector.list_changes(None, LIMITS).await.unwrap();
    let item = upsert(&page);
    assert_eq!(item.version, generation_for(v));
    assert_eq!(
        connector.fetch(item, LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_eq!(
        connector.fetch(item, LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_eq!(connector.fetch(item, LIMITS).await.unwrap().bytes, b"old");
    for request in &fake.requests()[1..] {
        assert_pinned(request, Method::GET, item);
    }
}

#[tokio::test]
async fn missing_store_and_missing_object_have_distinct_outcomes() {
    for (kind, missing_store) in [
        (Kind::AzBlob, "ContainerNotFound"),
        (Kind::Gcs, "NoSuchBucket"),
        (Kind::S3, "NoSuchBucket"),
    ] {
        let v = tag(kind, 1);
        let fake = FakeHttp::start([
            listing(kind, &[("report.txt", v, 3)], None),
            vendor_error(kind, StatusCode::NOT_FOUND, missing_store),
            vendor_error(kind, StatusCode::NOT_FOUND, "NoSuchKey"),
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        let item = upsert(&page);
        assert_eq!(
            connector.fetch(item, LIMITS).await,
            Err(DocError::Unavailable)
        );
        assert_eq!(
            connector.fetch(item, LIMITS).await,
            Err(DocError::VersionChanged)
        );
    }
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        sparse_listing(kind, &[("report.txt", v, 3)], None),
        head_error(kind, StatusCode::NOT_FOUND, "NoSuchKey"),
        vendor_error(kind, StatusCode::NOT_FOUND, "NoSuchBucket"),
        sparse_listing(kind, &[("report.txt", v, 3)], None),
        head_error(kind, StatusCode::NOT_FOUND, "NoSuchKey"),
        listing(kind, &[], None),
    ])
    .await;
    let connector = source(kind, &fake);
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::Unavailable)
    );
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::VersionChanged)
    );
}

#[test]
fn constructor_validates_provider_addresses() {
    for account in ["ab", "Aaa", "has-hyphen", "abcdefghijklmnopqrstuvwxyz"] {
        let result = ObjectDocumentSource::new(Config {
            store: Store::Azure {
                account: account.into(),
                container: BUCKET.into(),
            },
            source_namespace: "fixture".into(),
            prefix: PREFIX.into(),
            allow_hosts: Vec::new(),
            authorization_class: "curated".into(),
        });
        assert_eq!(result.err(), Some(DocError::Invalid), "{account}");
    }
    for region in ["cn-north-1", "us-gov-west-1", "eusc-de-east-1"] {
        let result = ObjectDocumentSource::new(Config {
            store: Store::S3 {
                bucket: BUCKET.into(),
                region: region.into(),
            },
            source_namespace: "fixture".into(),
            prefix: PREFIX.into(),
            allow_hosts: Vec::new(),
            authorization_class: "curated".into(),
        });
        assert_eq!(result.err(), Some(DocError::Invalid), "{region}");
    }
    let (endpoint, data, virtual_hosted) = s3_endpoint(BUCKET, "us-east-1").unwrap();
    assert_eq!(
        endpoint,
        "https://matrix-documents.s3.us-east-1.amazonaws.com"
    );
    assert_eq!(
        data.as_str(),
        "https://matrix-documents.s3.us-east-1.amazonaws.com/"
    );
    assert!(virtual_hosted);
    let (endpoint, data, virtual_hosted) = s3_endpoint("bucket.example.com", "us-east-1").unwrap();
    assert_eq!(endpoint, "https://s3.us-east-1.amazonaws.com");
    assert_eq!(
        data.as_str(),
        "https://s3.us-east-1.amazonaws.com/bucket.example.com"
    );
    assert!(!virtual_hosted);
}

#[tokio::test]
async fn sparse_s3_metadata_ignores_unknown_generation_and_keeps_etag_pin() {
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        xml(StatusCode::OK, format!("<ListBucketResult><IsTruncated>false</IsTruncated><KeyCount>1</KeyCount><Contents><Key>{PREFIX}report.txt</Key><ETag>\"{v}\"</ETag><Size>3</Size><Generation>1234</Generation></Contents></ListBucketResult>")),
        object(kind, v, 3, ""),
    ]).await;
    let source = source(kind, &fake);
    let page = source.list_changes(None, LIMITS).await.unwrap();
    let calls = fake.requests();
    assert_pinned(&calls[1], Method::HEAD, upsert(&page));
    assert!(!calls[1].headers.contains_key(wire::GCS_GENERATION_MATCH));
}

#[tokio::test]
async fn stale_head_fails_the_pass_before_reading_more_objects() {
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        sparse_listing(kind, &[("stale.txt", v, 3), ("later.txt", v, 3)], None),
        head_error(kind, StatusCode::PRECONDITION_FAILED, "PreconditionFailed"),
        object(kind, v, 3, ""),
    ])
    .await;
    let source = source(kind, &fake);
    assert_eq!(
        source
            .list_page(None, LIMITS, &mut KnownItems::default())
            .await,
        Err(DocError::VersionChanged)
    );
    assert_eq!(fake.requests().len(), 2);
    assert_eq!(fake.remaining(), 1);
}

#[tokio::test]
async fn omitted_azure_marker_ends_the_pass_and_inconsistent_key_count_refuses_the_page() {
    let fake = FakeHttp::start([xml(
        StatusCode::OK,
        "<EnumerationResults><Blobs/></EnumerationResults>",
    )])
    .await;
    assert!(
        !source(Kind::AzBlob, &fake)
            .list_changes(None, LIMITS)
            .await
            .unwrap()
            .more
    );
    for kind in [Kind::S3, Kind::Gcs] {
        let fake = FakeHttp::start([xml(StatusCode::OK, "<ListBucketResult><KeyCount>1</KeyCount><IsTruncated>false</IsTruncated></ListBucketResult>")]).await;
        assert_eq!(
            source(kind, &fake).list_changes(None, LIMITS).await,
            Err(DocError::Invalid)
        );
    }
}

#[tokio::test]
async fn s3_empty_head_503_throttles_and_request_timeout_retries() {
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        vendor_error(kind, StatusCode::BAD_REQUEST, "RequestTimeout"),
        sparse_listing(kind, &[("report.txt", v, 3)], None),
        head_error(kind, StatusCode::SERVICE_UNAVAILABLE, "SlowDown"),
        head_error(kind, StatusCode::SERVICE_UNAVAILABLE, "SlowDown"),
        head_error(kind, StatusCode::SERVICE_UNAVAILABLE, "SlowDown"),
    ])
    .await;
    let connector = source(kind, &fake);
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(1)
        })
    );
    let calls = fake.requests();
    assert_eq!(calls.len(), 5);
    assert!(calls[2..]
        .iter()
        .all(|request| request.method == Method::HEAD));
}

#[tokio::test]
async fn retry_after_is_capped_at_five_minutes() {
    let kind = Kind::S3;
    let mut busy = vendor_error(kind, StatusCode::SERVICE_UNAVAILABLE, "SlowDown");
    busy.headers
        .insert(header::RETRY_AFTER, "654321".parse().unwrap());
    let fake = FakeHttp::start([busy]).await;
    let connector = source(kind, &fake);
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::Throttled {
            retry_after: Duration::from_secs(300)
        })
    );
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn gcs_retry_without_server_delay_waits_at_least_one_second() {
    let kind = Kind::Gcs;
    let fake = FakeHttp::start([
        vendor_error(kind, StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable"),
        listing(kind, &[], None),
    ])
    .await;
    source(kind, &fake)
        .list_changes(None, LIMITS)
        .await
        .unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].received_at.duration_since(calls[0].received_at) >= Duration::from_secs(1));
}

#[tokio::test]
async fn retries_preserve_the_position_and_wait_for_the_vendor_delay() {
    for kind in KINDS {
        let mut busy = vendor_error(
            kind,
            StatusCode::SERVICE_UNAVAILABLE,
            if kind == Kind::S3 {
                "SlowDown"
            } else {
                "ServerBusy"
            },
        );
        let delay = if kind == Kind::AzBlob {
            busy.headers
                .insert("x-ms-retry-after-ms", "80".parse().unwrap());
            Duration::from_millis(80)
        } else {
            busy.headers
                .insert(header::RETRY_AFTER, "1".parse().unwrap());
            Duration::from_secs(1)
        };
        let fake = FakeHttp::start([
            listing(kind, &[], Some(OPAQUE_TOKEN)),
            busy,
            listing(kind, &[], None),
        ])
        .await;
        let connector = source(kind, &fake);
        let page = connector.list_changes(None, LIMITS).await.unwrap();
        let next = connector
            .list_changes(page.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert!(!next.more);
        let calls = fake.requests();
        assert_eq!(calls.len(), 3);
        assert_eq!(position(&calls[1], kind).as_deref(), Some(OPAQUE_TOKEN));
        assert_eq!(calls[1].path_and_query, calls[2].path_and_query);
        assert!(calls[2].received_at.duration_since(calls[1].received_at) >= delay);
    }
}

#[tokio::test]
async fn throttles_and_denials_return_only_typed_diagnostics() {
    for kind in KINDS {
        let mut busy = match kind {
            Kind::AzBlob => vendor_error(kind, StatusCode::SERVICE_UNAVAILABLE, "ServerBusy"),
            Kind::S3 => vendor_error(kind, StatusCode::SERVICE_UNAVAILABLE, "SlowDown"),
            Kind::Gcs => vendor_error(kind, StatusCode::TOO_MANY_REQUESTS, "TooManyRequests"),
        };
        busy.headers
            .insert(header::RETRY_AFTER, "3".parse().unwrap());
        let fake = FakeHttp::start([
            busy,
            vendor_error(kind, StatusCode::FORBIDDEN, "AccessDenied"),
        ])
        .await;
        let connector = source(kind, &fake);
        assert_eq!(
            connector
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
        let error = connector.list_changes(None, LIMITS).await.unwrap_err();
        assert_eq!(error, DocError::Denied);
        assert!(!format!(
            "{error} {error:?} {:?} {connector:?} {:?}",
            error.to_refusal(),
            fake.requests()
        )
        .contains(MARKER));
    }
}

fn google_token(bearer: &str) -> ScriptedResponse {
    ScriptedResponse::json(
        serde_json::json!({ "access_token": bearer, "expires_in": 3600, "token_type": "Bearer" }),
    )
}

#[tokio::test]
async fn gcs_refreshes_once_after_rejection_and_keeps_auth_on_its_route() {
    let kind = Kind::Gcs;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        google_token("fictional-old-token"),
        vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationRequired"),
        google_token("fictional-new-token"),
        sparse_listing(kind, &[("new.txt", v, 3)], None),
        object(kind, v, 3, ""),
        vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationRequired"),
        google_token(MARKER),
        vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationRequired"),
    ])
    .await;
    let metadata = fake
        .base_url
        .join("computeMetadata/v1/instance/service-accounts/default/token")
        .unwrap();
    let connector = open(
        kind,
        &fake.base_url,
        &["127.0.0.1"],
        Some(GoogleToken::Metadata(metadata.clone())),
        None,
        None,
    );
    let result = connector.list_changes(None, LIMITS).await.unwrap();
    let error = connector
        .list_changes(result.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap_err();
    assert_eq!(error, DocError::Denied);
    let calls = fake.requests();
    for index in [0, 2, 6] {
        assert_eq!(calls[index].method, Method::GET);
        let endpoint = fake.base_url.join(&calls[index].path_and_query).unwrap();
        assert_eq!(endpoint.path(), metadata.path());
        assert_eq!(
            endpoint.query_pairs().collect::<Vec<_>>(),
            [
                (
                    "scopes".into(),
                    "https://www.googleapis.com/auth/devstorage.read_only".into()
                ),
                ("enforce_scopes".into(), "true".into()),
            ]
        );
        assert_eq!(calls[index].headers["metadata-flavor"], "Google");
        assert!(!calls[index].headers.contains_key(header::AUTHORIZATION));
    }
    assert_eq!(
        calls[1].headers[header::AUTHORIZATION],
        "Bearer fictional-old-token"
    );
    assert_eq!(
        calls[3].headers[header::AUTHORIZATION],
        "Bearer fictional-new-token"
    );
    assert_eq!(
        calls[4].headers[header::AUTHORIZATION],
        "Bearer fictional-new-token"
    );
    assert_eq!(
        calls[7].headers[header::AUTHORIZATION],
        format!("Bearer {MARKER}")
    );
    assert!(!format!("{connector:?} {calls:?} {error}").contains(MARKER));
}

#[tokio::test]
async fn azure_managed_identity_gets_storage_token_and_probe_does_not_claim_permissions() {
    let kind = Kind::AzBlob;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "access_token": MARKER, "expires_on": (Utc::now() + chrono::Duration::hours(1)).timestamp().to_string(),
            "resource": "https://storage.azure.com/", "token_type": "Bearer",
        })),
        listing(kind, &[], None),
    ]).await;
    let metadata = fake
        .base_url
        .join("metadata/identity/oauth2/token")
        .unwrap();
    let connector = open(
        kind,
        &fake.base_url,
        &["127.0.0.1"],
        None,
        None,
        Some(&metadata),
    );
    let posture = connector.probe().await.unwrap();
    assert_eq!(connector.authorization_class(), "curated");
    assert_eq!(connector.capabilities().acl_support, AclSupport::None);
    assert!(
        !posture.read_only_proven && posture.granted_scopes.is_empty() && posture.warning.is_some()
    );
    let calls = fake.requests();
    let token_url = fake.base_url.join(&calls[0].path_and_query).unwrap();
    assert_eq!(token_url.path(), metadata.path());
    let query: BTreeMap<_, _> = token_url.query_pairs().collect();
    assert_eq!(
        query["resource"].trim_end_matches('/'),
        "https://storage.azure.com"
    );
    assert_eq!(calls[0].headers["metadata"], "true");
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers[header::AUTHORIZATION],
        format!("Bearer {MARKER}")
    );
    assert!(calls.iter().all(|call| call.method == Method::GET));
}

#[tokio::test]
async fn s3_uses_imdsv2_then_signs_only_the_data_read() {
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        ScriptedResponse::new(StatusCode::OK, MARKER),
        ScriptedResponse::new(StatusCode::OK, "matrix-reader"),
        ScriptedResponse::json(serde_json::json!({
            "Code": "Success", "AccessKeyId": "fictional-key-id", "SecretAccessKey": "fixture-example-only",
            "Token": "fictional-session-credential",
            "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        listing(kind, &[], None),
    ]).await;
    let connector = open(
        kind,
        &fake.base_url,
        &["127.0.0.1"],
        None,
        Some(&fake.base_url),
        None,
    );
    assert!(connector
        .list_changes(None, LIMITS)
        .await
        .unwrap()
        .changes
        .is_empty());
    let calls = fake.requests();
    assert_eq!(calls[0].method, Method::PUT);
    assert_eq!(calls[0].path_and_query, "/latest/api/token");
    assert!(calls[0]
        .headers
        .contains_key("x-aws-ec2-metadata-token-ttl-seconds"));
    assert_eq!(
        calls[1].path_and_query,
        "/latest/meta-data/iam/security-credentials/"
    );
    assert_eq!(
        calls[2].path_and_query,
        "/latest/meta-data/iam/security-credentials/matrix-reader"
    );
    for call in &calls[1..=2] {
        assert_eq!(call.method, Method::GET);
        assert_eq!(call.headers["x-aws-ec2-metadata-token"], MARKER);
    }
    position(&calls[3], kind);
    assert!(calls[3].headers[header::AUTHORIZATION]
        .to_str()
        .unwrap()
        .starts_with("AWS4-HMAC-SHA256 Credential=fictional-key-id/"));
    assert_eq!(
        calls[3].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert!(!calls[3].headers.contains_key("x-aws-ec2-metadata-token"));
}

#[tokio::test]
async fn incomplete_or_repeated_continuation_refuses_the_page() {
    for kind in KINDS {
        let v = tag(kind, 1);
        let invalid = if kind == Kind::AzBlob {
            "<EnumerationResults><NextMarker/></EnumerationResults>"
        } else {
            "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>"
        };
        let fake = FakeHttp::start([
            sparse_listing(kind, &[("item.txt", v, 3)], None),
            object(kind, v, 3, ""),
            xml(StatusCode::OK, invalid),
            listing(kind, &[], Some("repeat")),
            listing(kind, &[], Some("repeat")),
            listing(kind, &[], None),
        ])
        .await;
        let connector = source(kind, &fake);
        let first = connector.list_changes(None, LIMITS).await.unwrap();
        assert_eq!(
            connector
                .list_changes(first.next_cursor.as_ref(), LIMITS)
                .await,
            Err(DocError::Invalid)
        );
        let next = connector
            .list_changes(first.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert!(next.more && next.changes.is_empty());
        assert_eq!(
            connector
                .list_changes(next.next_cursor.as_ref(), LIMITS)
                .await,
            Err(DocError::Invalid)
        );
        let complete = connector
            .list_changes(next.next_cursor.as_ref(), LIMITS)
            .await
            .unwrap();
        assert!(complete.changes.is_empty());
        assert!(!complete.more);
    }
}

#[tokio::test]
async fn incoming_and_outgoing_positions_are_capped_at_64_kib() {
    for kind in KINDS {
        let token = "é".repeat(MAX_CURSOR_BYTES / 2);
        let fake = FakeHttp::start([listing(
            kind,
            &[("item.txt", tag(kind, 1), 3)],
            Some(&token),
        )])
        .await;
        let connector = source(kind, &fake);
        let encode = |token| {
            CursorPosition {
                schema: CURSOR_SCHEMA,
                scope: connector.scope.clone(),
                token: Some(token),
                pass_id: Some("fixture-pass".into()),
            }
            .into_cursor()
        };
        let overhead = encode("x".into()).unwrap().as_str().len() - 1;
        let exact = "x".repeat(MAX_CURSOR_BYTES - overhead);
        let cursor = encode(exact.clone()).unwrap();
        assert_eq!(cursor.as_str().len(), MAX_CURSOR_BYTES);
        assert_eq!(
            connector.decode_position(Some(&cursor)).unwrap().token,
            Some(exact)
        );
        let oversized = Cursor::new(format!("{} ", cursor.as_str()));
        let mut known = KnownItems::default();
        assert_eq!(
            connector
                .list_page(Some(&oversized), LIMITS, &mut known)
                .await,
            Err(DocError::TooLarge)
        );
        assert!(fake.requests().is_empty());
        assert_eq!(
            connector.list_page(None, LIMITS, &mut known).await,
            Err(DocError::TooLarge)
        );
        assert_eq!(fake.requests().len(), 1);
    }
}

#[tokio::test]
async fn rejects_a_cursor_with_legacy_inventory() {
    let fake = FakeHttp::start([]).await;
    let connector = source(Kind::S3, &fake);
    let legacy = Cursor::new(
        serde_json::json!({
            "schema": 1,
            "scope": connector.scope,
            "previous": {"removed.txt": null},
            "current": {},
            "next": null,
            "seen_tokens": [],
            "deletes": ["removed.txt"],
        })
        .to_string(),
    );
    assert_eq!(
        connector.list_changes(Some(&legacy), LIMITS).await,
        Err(DocError::Invalid)
    );
    assert!(fake.requests().is_empty());
}

#[derive(Default)]
struct KnownItems(BTreeMap<String, KnownDocument>);

#[async_trait]
impl KnownDocumentLookup for KnownItems {
    async fn lookup(&mut self, item_id: &str) -> Result<Option<KnownDocument>> {
        Ok(self.0.get(item_id).cloned())
    }
}

#[tokio::test]
async fn enumeration_resumes_the_same_pass_and_reports_only_additional_seen_ids() {
    for kind in KINDS {
        let old = tag(kind, 1);
        let new = tag(kind, 2);
        let fake = FakeHttp::start([
            listing(kind, &[("same.txt", old, 3)], Some(OPAQUE_TOKEN)),
            listing(kind, &[("replace.txt", new, 3)], Some("tail")),
            listing(kind, &[("unsafe/", old, 0)], None),
            listing(kind, &[], None),
        ])
        .await;
        let connector = source(kind, &fake);
        let old_version = if kind == Kind::Gcs {
            generation_for(old).to_owned()
        } else {
            format!("\"{old}\"")
        };
        let mut known = KnownItems::default();
        for key in ["same.txt", "replace.txt"] {
            known.0.insert(
                key.into(),
                KnownDocument {
                    path: logical_path(key).unwrap(),
                    version: old_version.clone(),
                    principal_digest: Some(principal_digest(&[])),
                },
            );
        }
        let limits = DocLimits {
            max_items: 1,
            ..LIMITS
        };
        let first = connector.list_page(None, limits, &mut known).await.unwrap();
        let opening = first.enumeration.unwrap();
        assert!(opening.first && !opening.complete);
        assert_eq!(opening.scope, connector.scope);
        assert_eq!(opening.seen, ["same.txt"]);
        assert!(first.page.changes.is_empty() && first.page.skipped.is_empty());
        let cursor = first.page.next_cursor.unwrap();
        let state: serde_json::Value = serde_json::from_str(cursor.as_str()).unwrap();
        assert_eq!(
            state,
            serde_json::json!({
                "schema": CURSOR_SCHEMA, "scope": opening.scope,
                "pass_id": opening.id, "token": OPAQUE_TOKEN,
            })
        );

        let reopened = source(kind, &fake);
        let resumed = reopened
            .list_sync_page(Some(&cursor), limits, &mut known)
            .await
            .unwrap();
        resumed.validate(Some(&cursor), limits.max_items).unwrap();
        assert_eq!(resumed.superseded_pass_id(), None);
        assert!(resumed.listing.provenance.is_empty());
        let second = resumed.listing.listing;
        let middle = second.enumeration.unwrap();
        assert_eq!((&middle.id, &middle.scope), (&opening.id, &opening.scope));
        assert!(!middle.first && !middle.complete && middle.seen.is_empty());
        assert_eq!(upsert(&second.page).id, "replace.txt");
        let third = reopened
            .list_page(second.page.next_cursor.as_ref(), limits, &mut known)
            .await
            .unwrap();
        let closing = third.enumeration.unwrap();
        assert!(!closing.first && closing.complete && closing.seen.is_empty());
        assert_eq!((&closing.id, &closing.scope), (&opening.id, &opening.scope));
        assert!(!third.page.more && third.page.changes.is_empty());
        assert_eq!(
            third.page.skipped,
            [DocSkip {
                id: Some("unsafe/".into()),
                reason: DocError::Invalid
            }]
        );

        let next = reopened
            .list_page(third.page.next_cursor.as_ref(), limits, &mut known)
            .await
            .unwrap();
        let next = next.enumeration.unwrap();
        assert!(next.first && next.complete);
        assert_ne!(opening.id, next.id);
        let calls = fake.requests();
        assert_eq!(calls.len(), 4);
        assert_eq!(position(&calls[1], kind).as_deref(), Some(OPAQUE_TOKEN));
        assert_eq!(position(&calls[2], kind).as_deref(), Some("tail"));
        assert_eq!(position(&calls[3], kind), None);
    }
}

#[tokio::test]
async fn enumeration_reobserves_missing_or_different_principal_digests_and_restarts_legacy_cursors()
{
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([listing(
        kind,
        &[("legacy.txt", v, 3), ("changed.txt", v, 3)],
        None,
    )])
    .await;
    let connector = source(kind, &fake);
    let mut known = KnownItems::default();
    for (key, digest) in [
        ("legacy.txt", None),
        ("changed.txt", Some("previous-digest".into())),
    ] {
        known.0.insert(
            key.into(),
            KnownDocument {
                path: logical_path(key).unwrap(),
                version: format!("\"{v}\""),
                principal_digest: digest,
            },
        );
    }
    let legacy_cursor = Cursor::try_new(
        serde_json::json!({
            "schema": CURSOR_SCHEMA, "scope": connector.scope, "token": "old-mid-prefix",
        })
        .to_string(),
    )
    .unwrap();
    let listing = connector
        .list_page(Some(&legacy_cursor), LIMITS, &mut known)
        .await
        .unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && pass.complete && pass.seen.is_empty());
    assert_eq!(listing.page.changes.len(), 2);
    assert_eq!(position(&fake.requests()[0], kind), None);
}

#[tokio::test]
async fn enumeration_refuses_a_page_with_an_unidentifiable_object() {
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        xml(StatusCode::OK, "<ListBucketResult><KeyCount>1</KeyCount><IsTruncated>false</IsTruncated><Contents/></ListBucketResult>"),
        listing(kind, &[], None),
    ]).await;
    let connector = source(kind, &fake);
    let mut known = KnownItems::default();
    assert_eq!(
        connector.list_page(None, LIMITS, &mut known).await,
        Err(DocError::Invalid)
    );
    let retry = connector
        .list_page(None, LIMITS, &mut known)
        .await
        .unwrap()
        .enumeration
        .unwrap();
    assert!(retry.first && retry.complete);
}

struct Foundation {
    kind: Kind,
    fake: Option<FakeHttp>,
    scenario: Scenario,
}

#[async_trait]
impl ConnectorFixture for Foundation {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        let kind = self.kind;
        let v = tag(kind, 1);
        let w = tag(kind, 2);
        let replies = match scenario {
            Scenario::Pagination => vec![
                sparse_listing(kind, &[("one.txt", v, 3)], Some("one")),
                object(kind, v, 3, ""),
                sparse_listing(kind, &[("two.txt", v, 3)], Some("two")),
                object(kind, v, 3, ""),
                sparse_listing(kind, &[("three.txt", v, 3)], None),
                object(kind, v, 3, ""),
            ],
            Scenario::MidPageFailure => vec![
                sparse_listing(kind, &[("one.txt", v, 3)], Some("one")),
                object(kind, v, 3, ""),
                sparse_listing(kind, &[("two.txt", v, 3)], None),
                head_error(kind, StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
                head_error(kind, StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
                head_error(kind, StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
                sparse_listing(kind, &[("two.txt", v, 3)], None),
                object(kind, v, 3, ""),
            ],
            Scenario::Throttled => (0..3)
                .map(|_| {
                    let mut throttled = match kind {
                        Kind::AzBlob => {
                            vendor_error(kind, StatusCode::SERVICE_UNAVAILABLE, "ServerBusy")
                        }
                        Kind::S3 => vendor_error(kind, StatusCode::SERVICE_UNAVAILABLE, "SlowDown"),
                        Kind::Gcs => {
                            vendor_error(kind, StatusCode::TOO_MANY_REQUESTS, "TooManyRequests")
                        }
                    };
                    throttled
                        .headers
                        .insert(header::RETRY_AFTER, "3".parse().unwrap());
                    throttled
                })
                .collect(),
            Scenario::TokenRefresh => vec![
                foundation_token(kind, "fictional-first"),
                foundation_auth_error(kind),
                foundation_token(kind, "fictional-second"),
                sparse_listing(kind, &[("item.txt", v, 3)], None),
                object(kind, v, 3, ""),
                foundation_auth_error(kind),
                foundation_token(kind, MARKER),
                foundation_auth_error(kind),
            ],
            Scenario::Rename => vec![
                sparse_listing(kind, &[("old/report.txt", v, 3)], None),
                object(kind, v, 3, ""),
                object(kind, v, 3, "old"),
                sparse_listing(kind, &[("new/report.txt", v, 3)], None),
                object(kind, v, 3, ""),
                object(kind, v, 3, "old"),
            ],
            Scenario::VersionRace => vec![
                sparse_listing(kind, &[("item.txt", v, 3)], None),
                object(kind, v, 3, ""),
                vendor_error(kind, StatusCode::PRECONDITION_FAILED, "PreconditionFailed"),
            ],
            Scenario::Replacement => vec![
                sparse_listing(kind, &[("item.txt", v, 3)], None),
                object(kind, v, 3, ""),
                object(kind, v, 3, "old"),
                sparse_listing(kind, &[("item.txt", w, 3)], None),
                object(kind, w, 3, ""),
                object(kind, w, 3, "new"),
            ],
            Scenario::Deletion => vec![
                sparse_listing(kind, &[("item.txt", v, 3)], None),
                object(kind, v, 3, ""),
                listing(kind, &[], None),
            ],
            Scenario::AclRemoval => vec![
                sparse_listing(kind, &[("item.txt", v, 3)], None),
                object(kind, v, 3, ""),
                sparse_listing(kind, &[("item.txt", v, 3)], None),
                object(kind, v, 3, ""),
            ],
            Scenario::WrongScope | Scenario::Oversize => {
                vec![
                    sparse_listing(kind, &[("item.txt", v, 3)], None),
                    object(kind, v, 3, ""),
                ]
            }
            Scenario::UnsupportedMedia => {
                let mut encoded = object(kind, v, 3, "");
                encoded
                    .headers
                    .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
                vec![sparse_listing(kind, &[("item.txt", v, 3)], None), encoded]
            }
            Scenario::InvalidPath => vec![sparse_listing(kind, &[("directory/", v, 0)], None)],
            Scenario::WrongHost => vec![],
            Scenario::Redaction => vec![vendor_error(kind, StatusCode::FORBIDDEN, "AccessDenied")],
        };
        self.fake = Some(FakeHttp::start(replies).await);
        self.scenario = scenario;
        self.reopen().await
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        let fake = self.fake.as_ref().unwrap();
        let token_refresh = self.scenario == Scenario::TokenRefresh;
        if self.kind == Kind::S3 && token_refresh {
            return Box::new(identities::aws_source(
                fake,
                AwsIdentity::Container {
                    endpoint: fake.base_url.join("v2/credentials/fixture").unwrap(),
                    authorization: None,
                },
            ));
        }
        let google = (self.kind == Kind::Gcs && token_refresh).then(|| {
            GoogleToken::Metadata(
                fake.base_url
                    .join("computeMetadata/v1/instance/service-accounts/default/token")
                    .unwrap(),
            )
        });
        let azure = (self.kind == Kind::AzBlob && token_refresh).then(|| {
            fake.base_url
                .join("metadata/identity/oauth2/token")
                .unwrap()
        });
        let hosts = if self.scenario == Scenario::WrongHost {
            ["example.com"]
        } else {
            ["127.0.0.1"]
        };
        Box::new(open(
            self.kind,
            &fake.base_url,
            &hosts,
            google,
            None,
            azure.as_ref(),
        ))
    }

    fn verify_requests(&self, scenario: Scenario) {
        let fake = self.fake.as_ref().unwrap();
        let calls = fake.requests();
        assert_eq!(fake.remaining(), 0);
        assert!(calls
            .iter()
            .all(|call| matches!(call.method, Method::GET | Method::HEAD)));
        match scenario {
            Scenario::Pagination | Scenario::MidPageFailure => {
                let (index, last) = if scenario == Scenario::Pagination {
                    (4, "two")
                } else {
                    (6, "one")
                };
                let positions = [0, 2, index].map(|index| position(&calls[index], self.kind));
                assert_eq!(positions, [None, Some("one".into()), Some(last.into())]);
            }
            Scenario::TokenRefresh => {
                for (index, credential) in
                    [(1, "fictional-first"), (3, "fictional-second"), (7, MARKER)]
                {
                    if self.kind == Kind::S3 {
                        assert_eq!(calls[index].headers["x-amz-security-token"], credential);
                    } else {
                        assert_eq!(
                            calls[index].headers[header::AUTHORIZATION],
                            format!("Bearer {credential}")
                        );
                    }
                }
            }
            Scenario::Replacement | Scenario::VersionRace => {
                assert_foundation_download(&calls[2], self.kind);
            }
            Scenario::Rename => {
                assert_foundation_download(&calls[2], self.kind);
                assert_foundation_download(&calls[5], self.kind);
                assert_ne!(calls[2].path_and_query, calls[5].path_and_query);
            }
            _ => (),
        }
    }

    fn redaction_marker(&self) -> &str {
        MARKER
    }
}

fn foundation_token(kind: Kind, credential: &str) -> ScriptedResponse {
    match kind {
        Kind::AzBlob => ScriptedResponse::json(serde_json::json!({
            "access_token": credential, "expires_on": (Utc::now() + chrono::Duration::hours(1)).timestamp(),
            "token_type": "Bearer",
        })),
        Kind::S3 => ScriptedResponse::json(serde_json::json!({
            "AccessKeyId": "fixture-access-id", "SecretAccessKey": "fixture-example-only",
            "Token": credential, "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        Kind::Gcs => google_token(credential),
    }
}

fn foundation_auth_error(kind: Kind) -> ScriptedResponse {
    match kind {
        Kind::AzBlob => vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationFailed"),
        Kind::S3 => vendor_error(kind, StatusCode::BAD_REQUEST, "TokenRefreshRequired"),
        Kind::Gcs => vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationRequired"),
    }
}

fn assert_foundation_download(call: &RecordedRequest, kind: Kind) {
    let version = tag(kind, 1);
    assert_eq!(call.method, Method::GET);
    if kind == Kind::Gcs {
        assert_eq!(
            call.headers[wire::GCS_GENERATION_MATCH],
            generation_for(version)
        );
    } else {
        assert_eq!(call.headers[header::IF_MATCH], format!("\"{version}\""));
    }
}

#[tokio::test]
async fn foundation_conformance_azure_blob() {
    foundation_conformance(Kind::AzBlob).await;
}

#[tokio::test]
async fn foundation_conformance_s3() {
    foundation_conformance(Kind::S3).await;
}

#[tokio::test]
async fn foundation_conformance_gcs() {
    foundation_conformance(Kind::Gcs).await;
}

async fn foundation_conformance(kind: Kind) {
    assert_conformance(&mut Foundation {
        kind,
        fake: None,
        scenario: Scenario::Pagination,
    })
    .await;
}
