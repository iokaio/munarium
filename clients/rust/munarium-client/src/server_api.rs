// SPDX-License-Identifier: Apache-2.0
//! Complete named Server API over either transport. Calls send once. Request
//! bodies retain the normative JSON/YAML/binary representation and precision.
use crate::{MunariumClientOptions, MunariumError, Result};
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use std::collections::HashMap;

#[path = "server_api_generated.rs"]
#[rustfmt::skip]
mod generated;

const MAX_BYTES: usize = 256 * 1024 * 1024;
pub type ApiStream = BoxStream<'static, Result<ApiResponse>>;
#[derive(Clone, Debug, Default)]
pub struct ApiRequest {
    pub path: HashMap<String, String>,
    pub query: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub content_type: String,
    pub source_headers: HashMap<String, String>,
    pub idempotency_key: Option<String>,
}
impl ApiRequest {
    pub fn json(value: &impl serde::Serialize) -> Result<Self> {
        Ok(Self {
            body: serde_json::to_vec(value).map_err(|_| invalid("invalid JSON request"))?,
            content_type: "application/json".into(),
            ..Self::default()
        })
    }
    /// Replace just the report page, preserving filters and order for REST and gRPC.
    pub fn with_report_page(mut self, limit: u32, cursor: Option<&str>) -> Self {
        self.query
            .retain(|(key, _)| key != "limit" && key != "cursor");
        self.query.push(("limit".into(), limit.to_string()));
        if let Some(cursor) = cursor {
            self.query.push(("cursor".into(), cursor.into()));
        }
        self
    }
    pub fn with_path(mut self, name: &str, value: &str) -> Self {
        self.path.insert(name.into(), value.into());
        self
    }
}
#[derive(Clone, Debug)]
pub struct ApiResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}
impl ApiResponse {
    /// None means the last page or an older Server without continuations.
    pub fn next_report_cursor(&self) -> Result<Option<String>> {
        #[derive(serde::Deserialize)]
        struct Continuation {
            next_cursor: Option<String>,
        }
        Ok(self.json::<Continuation>()?.next_cursor)
    }
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|_| invalid("invalid JSON response"))
    }
}
/// Compare only after a clean transport EOF. A transport error ends the
/// stream immediately and cannot be followed by a successful verification.
fn verify_original(
    stream: ApiStream,
    pin: String,
    partial: bool,
    digest: Option<String>,
    length: Option<u64>,
) -> ApiStream {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut count = 0u64;
    let mut done = false;
    let mut stream = stream;
    Box::pin(futures_util::stream::poll_fn(move |cx| {
        use std::task::Poll;
        if done {
            return Poll::Ready(None);
        }
        let item = match std::task::ready!(stream.as_mut().poll_next(cx)) {
            Some(Ok(part)) if part.status == if partial { 206 } else { 200 } => {
                count = count.saturating_add(part.body.len() as u64);
                hash.update(&part.body);
                return Poll::Ready(Some(Ok(part)));
            }
            Some(Ok(_)) => Some(Err(transport("unexpected original response"))),
            Some(Err(e)) => Some(Err(e)),
            None => {
                let actual = hex::encode(hash.clone().finalize());
                if length != Some(count)
                    || digest.as_ref() != Some(&actual)
                    || (partial && count == 0)
                    || (!partial && actual != pin)
                {
                    Some(Err(transport("incomplete original or SHA-256 mismatch")))
                } else {
                    None
                }
            }
        };
        done = true;
        Poll::Ready(item)
    }))
}

enum Backend {
    #[cfg(feature = "rest")]
    Rest {
        client: reqwest::Client,
        base: std::result::Result<String, &'static str>,
    },
    #[cfg(feature = "grpc")]
    Grpc(tonic::transport::Channel),
}
pub struct ServerApiClient {
    options: MunariumClientOptions,
    backend: Backend,
}
fn invalid(detail: &str) -> MunariumError {
    MunariumError::InvalidInput {
        detail: detail.into(),
    }
}
fn transport(error: impl std::fmt::Display) -> MunariumError {
    MunariumError::Transport {
        detail: error.to_string(),
        may_have_reached_server: true,
    }
}
#[cfg(feature = "rest")]
fn unsent(error: reqwest::Error) -> MunariumError {
    transport(crate::error::request_detail(error))
}
#[cfg(feature = "grpc")]
fn unconnected(error: tonic::transport::Error) -> MunariumError {
    transport(crate::error::wire_detail("connect", &error))
}
#[cfg(feature = "rest")]
fn component(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
#[cfg(feature = "rest")]
fn uri(template: &str, input: &ApiRequest) -> Result<String> {
    let mut result = template.to_string();
    for (key, value) in &input.path {
        let marker = format!("{{{key}}}");
        if !result.contains(&marker) || matches!(value.as_str(), "" | "." | "..") {
            return Err(invalid("invalid path parameter"));
        }
        result = result.replace(&marker, &component(value));
    }
    if result.contains('{') {
        return Err(invalid("missing path parameter"));
    }
    for (i, (key, value)) in input.query.iter().enumerate() {
        result.push(if i == 0 { '?' } else { '&' });
        result.push_str(&format!("{}={}", component(key), component(value)));
    }
    Ok(result)
}
fn record_route(path: &str) -> bool {
    matches!(
        path,
        "/v1/answer-feedback"
            | "/v1/vocabulary-proposals"
            | "/v1/reviews"
            | "/v1/reviews/{id}"
            | "/v1/certified-answers"
            | "/v1/certified-answers/{id}"
            | "/v1/certified-answers/{id}/withdraw"
            | "/v1.2/collections/{id}/certified-answers"
    )
}

fn missing_route(path: &str, status: Option<u16>) -> MunariumError {
    MunariumError::Unexpected {
        status,
        detail: format!("Server does not provide this route: {path}"),
        retryable: None,
        retry_action: None,
    }
}

impl ServerApiClient {
    /// Use an application-configured HTTP transport, including a private CA and
    /// client certificate. Keep certificate validation enabled and redirects disabled.
    /// An invalid endpoint is reported on the first request.
    #[cfg(feature = "rest")]
    pub fn rest_with_client(options: MunariumClientOptions, client: reqwest::Client) -> Self {
        let base = crate::normalize_endpoint(&options.endpoint);
        Self {
            options,
            backend: Backend::Rest { client, base },
        }
    }
    /// Use an authenticated channel configured with tonic's ClientTlsConfig.
    #[cfg(feature = "grpc")]
    pub fn grpc_with_channel(
        options: MunariumClientOptions,
        channel: tonic::transport::Channel,
    ) -> Self {
        Self {
            options,
            backend: Backend::Grpc(channel),
        }
    }
    #[cfg(feature = "rest")]
    pub fn rest(connection: impl Into<crate::ClientConnectionOptions>) -> Result<Self> {
        let connection = connection.into().normalize()?;
        let client = connection
            .rest_builder(&connection.rest_roots()?)
            .build()
            .map_err(unsent)?;
        Ok(Self {
            backend: Backend::Rest {
                client,
                base: Ok(connection.options.endpoint.clone()),
            },
            options: connection.options,
        })
    }
    #[cfg(feature = "grpc")]
    pub async fn grpc(connection: impl Into<crate::ClientConnectionOptions>) -> Result<Self> {
        let connection = connection.into().normalize()?;
        let channel = connection
            .grpc_endpoint()?
            .connect()
            .await
            .map_err(unconnected)?;
        Ok(Self {
            options: connection.options,
            backend: Backend::Grpc(channel),
        })
    }
    #[cfg(feature = "grpc")]
    fn request(
        &self,
        input: ApiRequest,
        method: &str,
    ) -> Result<tonic::Request<munarium_proto::mmp::v1::ServerApiRequest>> {
        use munarium_proto::mmp::v1 as pb;
        let idem = input
            .idempotency_key
            .or_else(|| (method != "GET").then(crate::new_idem_key));
        let mut request = tonic::Request::new(pb::ServerApiRequest {
            path_parameters: input.path,
            query_parameters: input
                .query
                .into_iter()
                .map(|(name, value)| pb::ServerApiParameter { name, value })
                .collect(),
            body: input.body,
            content_type: input.content_type,
            source_headers: input.source_headers,
        });
        for (name, value) in [
            (
                "authorization",
                self.options.token.as_ref().map(|v| format!("Bearer {v}")),
            ),
            ("munarium-uid", self.options.uid.clone()),
            ("idempotency-key", idem),
        ] {
            if let Some(value) = value {
                request.metadata_mut().insert(
                    name,
                    value
                        .parse()
                        .map_err(|_| invalid("invalid request metadata"))?,
                );
            }
        }
        if method == "GET" {
            request.set_timeout(self.options.request_timeout);
        }
        Ok(request)
    }
    #[cfg(feature = "rest")]
    async fn http(
        &self,
        client: &reqwest::Client,
        base: &str,
        method: &str,
        path: &str,
        media: &str,
        input: ApiRequest,
    ) -> Result<reqwest::Response> {
        let url = base.trim_end_matches('/').to_string() + &uri(path, &input)?;
        let mut request = client.request(method.parse().map_err(transport)?, url);
        if let Some(token) = &self.options.token {
            request = request.bearer_auth(token);
        }
        if let Some(uid) = &self.options.uid {
            request = request.header("x-munarium-uid", uid);
        }
        if let Some(idem) = input
            .idempotency_key
            .or_else(|| (method != "GET").then(crate::new_idem_key))
        {
            request = request.header("idempotency-key", idem);
        }
        for (name, value) in input.source_headers {
            if ![
                "x-filename",
                "x-content-sha256",
                "x-shape-ref",
                "x-document-date",
            ]
            .contains(&name.as_str())
            {
                return Err(invalid("unsupported source header"));
            }
            request = request.header(name, value);
        }
        if method == "GET" {
            request = request.timeout(self.options.request_timeout);
        }
        let response = request
            .header(
                "content-type",
                if input.content_type.is_empty() {
                    media
                } else {
                    &input.content_type
                },
            )
            .body(input.body)
            .send()
            .await
            .map_err(unsent)?;
        if response.status().is_client_error() || response.status().is_server_error() {
            let status = response.status().as_u16();
            let delay = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| crate::rest::parse_retry_after(v.to_str().ok()?));
            let body = response
                .bytes()
                .await
                .map_err(|e| crate::error::body_error(Some(status), e))?;
            if path.contains("/originals/") && status == 404 && body.is_empty() {
                return Err(transport(
                    "original download unavailable on this older Server",
                ));
            }
            if status == 404 && body.is_empty() && record_route(path) {
                return Err(missing_route(path, Some(status)));
            }
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            return Err(MunariumError::from_problem(status, delay, &body));
        }
        Ok(response)
    }
    async fn call(
        &self,
        rpc: &'static str,
        method: &str,
        path: &str,
        media: &str,
        input: ApiRequest,
    ) -> Result<ApiResponse> {
        #[cfg(not(feature = "grpc"))]
        let _ = rpc;
        #[cfg(not(feature = "rest"))]
        let _ = (path, media);
        if input.body.len() > MAX_BYTES {
            return Err(invalid("request exceeds payload budget"));
        }
        match &self.backend {
            #[cfg(feature = "rest")]
            Backend::Rest { client, base } => {
                let base = base.as_deref().map_err(|detail| invalid(detail))?;
                let response = self.http(client, base, method, path, media, input).await?;
                let status = response.status().as_u16();
                let content_type = response
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let mut stream = response.bytes_stream();
                let mut body = Vec::new();
                while let Some(part) = stream.next().await {
                    let part = part.map_err(|e| crate::error::body_error(Some(status), e))?;
                    if body.len() + part.len() > MAX_BYTES {
                        return Err(transport("response exceeds payload budget"));
                    }
                    body.extend_from_slice(&part);
                }
                Ok(ApiResponse {
                    status,
                    content_type,
                    body,
                })
            }
            #[cfg(feature = "grpc")]
            Backend::Grpc(channel) => {
                let mut client = tonic::client::Grpc::new(channel.clone())
                    .max_decoding_message_size(MAX_BYTES + 65536)
                    .max_encoding_message_size(MAX_BYTES + 65536);
                client.ready().await.map_err(unconnected)?;
                let route = format!("/mmp.v1.ServerApiService/{rpc}")
                    .parse()
                    .map_err(transport)?;
                let response: tonic::Response<munarium_proto::mmp::v1::ServerApiResponse> = client
                    .unary(
                        self.request(input, method)?,
                        route,
                        tonic::codec::ProstCodec::default(),
                    )
                    .await
                    .map_err(|status| {
                        if status.code() == tonic::Code::Unimplemented && record_route(path) {
                            missing_route(path, None)
                        } else {
                            crate::error::from_status(status)
                        }
                    })?;
                let response = response.into_inner();
                Ok(ApiResponse {
                    status: response.status as u16,
                    content_type: response.content_type,
                    body: response.body,
                })
            }
        }
    }
    async fn stream(
        &self,
        rpc: &'static str,
        method: &str,
        path: &str,
        media: &str,
        input: ApiRequest,
    ) -> Result<ApiStream> {
        if input.body.len() > MAX_BYTES {
            return Err(invalid("request exceeds payload budget"));
        }
        let pin = (rpc == "DownloadOriginal")
            .then(|| input.path.get("sha256").cloned().unwrap_or_default());
        let partial = input.query.iter().any(|(k, _)| k == "range");
        #[cfg(not(feature = "rest"))]
        let _ = (path, media);
        match &self.backend {
            #[cfg(feature = "rest")]
            Backend::Rest { client, base } => {
                let base = base.as_deref().map_err(|detail| invalid(detail))?;
                let response = self.http(client, base, method, path, media, input).await?;
                let status = response.status().as_u16();
                let content_type = response
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let digest = response
                    .headers()
                    .get("x-content-sha256")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let len = response.content_length();
                let stream: ApiStream = Box::pin(response.bytes_stream().map(move |p| {
                    p.map(|p| ApiResponse {
                        status,
                        content_type: content_type.clone(),
                        body: p.to_vec(),
                    })
                    .map_err(|e| crate::error::body_error(Some(status), e))
                }));
                Ok(match pin {
                    Some(pin) => verify_original(stream, pin, partial, digest, len),
                    None => stream,
                })
            }
            #[cfg(feature = "grpc")]
            Backend::Grpc(channel) => {
                let mut client = tonic::client::Grpc::new(channel.clone())
                    .max_decoding_message_size(MAX_BYTES + 65536)
                    .max_encoding_message_size(MAX_BYTES + 65536);
                client.ready().await.map_err(unconnected)?;
                let route = format!("/mmp.v1.ServerApiService/{rpc}")
                    .parse()
                    .map_err(transport)?;
                let response: tonic::Response<
                    tonic::Streaming<munarium_proto::mmp::v1::ServerApiResponse>,
                > = client
                    .server_streaming(
                        self.request(input, method)?,
                        route,
                        tonic::codec::ProstCodec::default(),
                    )
                    .await
                    .map_err(|e| {
                        if pin.is_some() && e.code() == tonic::Code::Unimplemented {
                            transport("original download unavailable on this older Server")
                        } else {
                            crate::error::from_status(e)
                        }
                    })?;
                let meta = |name: &str| {
                    response
                        .metadata()
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned)
                };
                let digest = meta("x-content-sha256");
                let len = meta("x-content-length").and_then(|n| n.parse().ok());
                let original = pin.is_some();
                let stream: ApiStream = Box::pin(response.into_inner().map(move |p| {
                    p.map(|p| ApiResponse {
                        status: p.status as u16,
                        content_type: p.content_type,
                        body: p.body,
                    })
                    .map_err(|e| {
                        if original && e.code() == tonic::Code::Unimplemented {
                            transport("original download unavailable on this older Server")
                        } else {
                            crate::error::from_status(e)
                        }
                    })
                }));
                Ok(match pin {
                    Some(pin) => verify_original(stream, pin, partial, digest, len),
                    None => stream,
                })
            }
        }
    }
}

#[cfg(all(test, feature = "rest"))]
mod tests {
    use super::*;

    #[cfg(all(feature = "rest", feature = "grpc"))]
    #[test]
    fn report_pages_preserve_filters_on_both_transports() {
        let res = ApiResponse {
            status: 200,
            content_type: "application/json".into(),
            body: br#"{"next_cursor":"a_B-2"}"#.to_vec(),
        };
        let cursor = res.next_report_cursor().unwrap().unwrap();
        let req = ApiRequest {
            query: vec![("window".into(), "1h".into())],
            ..Default::default()
        }
        .with_report_page(1, Some("old"))
        .with_report_page(1000, Some(&cursor));
        assert_eq!(
            uri("/v1/reports/endpoints", &req).unwrap(),
            "/v1/reports/endpoints?window=1h&limit=1000&cursor=a_B-2"
        );
        let client =
            ServerApiClient::rest(MunariumClientOptions::new("http://127.0.0.1:1")).unwrap();
        let wire = client.request(req.clone(), "GET").unwrap().into_inner();
        assert_eq!(
            wire.query_parameters
                .into_iter()
                .map(|p| (p.name, p.value))
                .collect::<Vec<_>>(),
            req.query
        );
        assert_eq!(req.with_report_page(20, None).query.len(), 2);
        assert!(ApiResponse {
            body: b"{}".to_vec(),
            ..res
        }
        .next_report_cursor()
        .unwrap()
        .is_none());
    }

    #[tokio::test]
    async fn original_requires_a_complete_verified_stream() {
        use sha2::{Digest, Sha256};
        let expected = hex::encode(Sha256::digest(b"abcdef"));
        for (last, length, ok) in [
            (b"def".as_slice(), 6, true),
            (b"d", 6, false),
            (b"deg", 6, false),
            (b"def", 8, false),
        ] {
            let chunks = [b"abc".to_vec(), last.to_vec()].into_iter().map(|body| {
                Ok(ApiResponse {
                    status: 200,
                    body,
                    content_type: String::new(),
                })
            });
            let mut stream = verify_original(
                Box::pin(futures_util::stream::iter(chunks)),
                expected.clone(),
                false,
                Some(expected.clone()),
                Some(length),
            );
            assert_eq!(stream.next().await.unwrap().unwrap().body, b"abc");
            assert_eq!(stream.next().await.unwrap().unwrap().body, last);
            assert_eq!(stream.next().await.transpose().is_ok(), ok);
            assert!(stream.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn original_rest_checks_the_range_and_reports_an_older_server() {
        use sha2::{Digest, Sha256};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let digest = hex::encode(Sha256::digest(b"ab"));
        for (status, body) in [
            ("206 Partial Content", "ab"),
            ("206 Partial Content", "ac"),
            ("404 Not Found", ""),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nX-Content-Sha256: {digest}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 2048];
                let mut read = 0;
                while !buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf[read..]).await.unwrap();
                    assert!(n > 0);
                    read += n;
                }
                socket.write_all(response.as_bytes()).await.unwrap();
            });
            let api = ServerApiClient::rest(MunariumClientOptions::new(endpoint)).unwrap();
            let mut request = ApiRequest::default()
                .with_path("id", "manual")
                .with_path("source_id", "src-1")
                .with_path("sha256", &hex::encode(Sha256::digest(b"abc")));
            request.query = vec![
                ("index_version".into(), "iv-1".into()),
                ("range".into(), "bytes=0-1".into()),
            ];
            let result = api.download_original(request).await;
            server.await.unwrap();
            if body.is_empty() {
                assert!(result.err().unwrap().to_string().contains("older Server"));
            } else {
                use futures_util::TryStreamExt;
                let collected = result.unwrap().try_collect::<Vec<_>>().await;
                assert_eq!(collected.is_ok(), body == "ab");
            }
        }
    }

    #[tokio::test]
    async fn missing_review_route_is_not_a_missing_item() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", socket.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut conn, _) = socket.accept().await.unwrap();
            let mut buf = [0; 2048];
            let n = conn.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /v1/reviews/flag-1 "));
            conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let client = ServerApiClient::rest(MunariumClientOptions::new(endpoint)).unwrap();
        let result = client
            .get_review(ApiRequest::default().with_path("id", "flag-1"))
            .await;
        task.await.unwrap();
        assert!(
            matches!(result, Err(MunariumError::Unexpected{status:Some(404),detail,..})
            if detail.contains("Server does not provide this route"))
        );
    }

    #[tokio::test]
    async fn older_server_has_no_feedback_route() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", socket.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut conn, _) = socket.accept().await.unwrap();
            let mut buf = [0; 2048];
            let n = conn.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /v1/answer-feedback "));
            conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let client = ServerApiClient::rest(MunariumClientOptions::new(endpoint)).unwrap();
        let result = client.list_answer_feedback(ApiRequest::default()).await;
        task.await.unwrap();
        assert!(
            matches!(result, Err(MunariumError::Unexpected{status:Some(404),detail,..})
            if detail.contains("Server does not provide this route"))
        );
    }

    #[tokio::test]
    async fn borrowed_rest_client_normalizes_the_endpoint() {
        let http = reqwest::Client::new();
        for (input, expected) in [
            ("fixture.test:8080", "https://fixture.test:8080"),
            ("HTTPS://fixture.test:8080", "https://fixture.test:8080"),
            ("HTTP://fixture.test:8080", "http://fixture.test:8080"),
        ] {
            let api =
                ServerApiClient::rest_with_client(MunariumClientOptions::new(input), http.clone());
            match api.backend {
                Backend::Rest { base, .. } => assert_eq!(base.unwrap(), expected),
                #[cfg(feature = "grpc")]
                Backend::Grpc(_) => panic!("expected REST"),
            }
        }

        let invalid =
            ServerApiClient::rest_with_client(MunariumClientOptions::new("//fixture.test"), http);
        assert!(matches!(
            invalid.version_info(ApiRequest::default()).await,
            Err(MunariumError::InvalidInput { .. })
        ));
    }
}
