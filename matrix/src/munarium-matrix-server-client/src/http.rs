// SPDX-License-Identifier: Apache-2.0
//! The real HTTP client.
//!
//! One pooled client with HTTP/2 enabled, rustls only. The bearer token is
//! resolved once at construction from a secret reference and never logged; the
//! `Debug` impl below exists to make that structural rather than a habit.

use crate::transport::OutboundTls;
use crate::*;
use munarium_matrix_types::contract::EvidenceManifest;
use std::time::Duration;

fn is_https(url: &str) -> bool {
    url.trim()
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
}

/// Largest canonical CSV that this deployment sends in an inline seal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InlineSealBytes(usize);

impl Default for InlineSealBytes {
    fn default() -> Self {
        Self(1_048_576)
    }
}

impl std::str::FromStr for InlineSealBytes {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.parse::<usize>() {
            Ok(bytes @ 1_048_576..=8_388_608) => Ok(Self(bytes)),
            _ => Err("expected 1048576 to 8388608 bytes (1 to 8 MiB)"),
        }
    }
}

pub struct HttpServerClient {
    inline_seal_bytes: InlineSealBytes,
    base_url: String,
    token: String,
    tenant_header: Option<String>,
    client: reqwest::Client,
}

impl std::fmt::Debug for HttpServerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The token is deliberately absent. A struct that derives Debug with a
        // secret in it will print the secret the first time someone adds a
        // `?self` to a tracing call.
        f.debug_struct("HttpServerClient")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl HttpServerClient {
    /// The default client: HTTP/2. Over `https://` the protocol is chosen by
    /// ALPN in the handshake (the listener offers `h2` and `http/1.1`); over
    /// an `http://` address that `transport` accepts, it assumes HTTP/2 by
    /// prior knowledge, as it always has, to skip the upgrade round trip.
    ///
    /// `transport` decides whether the address's scheme is allowed and which
    /// authorities are trusted; see [`OutboundTls`].
    pub fn new(
        base_url: &str,
        token: &str,
        timeout: Duration,
        transport: &OutboundTls,
    ) -> Result<Self> {
        transport
            .check_url("MUNARIUM_MATRIX_SERVER_URL", base_url)
            .map_err(ServerError::Transport)?;
        let mut builder = transport.client_builder().timeout(timeout);
        if !is_https(base_url) {
            builder = builder.http2_prior_knowledge();
        }
        Self::with_client(base_url, token, builder)
    }

    /// A client that negotiates rather than assuming h2 — needed when the peer
    /// is behind an ingress that only speaks HTTP/1.1. Same transport rules
    /// as [`Self::new`].
    pub fn new_http1(
        base_url: &str,
        token: &str,
        timeout: Duration,
        transport: &OutboundTls,
    ) -> Result<Self> {
        transport
            .check_url("MUNARIUM_MATRIX_SERVER_URL", base_url)
            .map_err(ServerError::Transport)?;
        Self::with_client(base_url, token, transport.client_builder().timeout(timeout))
    }

    fn with_client(base_url: &str, token: &str, builder: reqwest::ClientBuilder) -> Result<Self> {
        let client = builder
            .build()
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        Ok(Self {
            inline_seal_bytes: InlineSealBytes::default(),
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            // The server's uid contract requires a uid on EVERY /v1 call; leaving
            // this None was a defect the mock never surfaced (2026-08-28).
            tenant_header: Some("matrix".to_string()),
            client,
        })
    }

    /// Set the startup-validated inline limit. Other clients keep the 1 MiB default.
    pub fn with_inline_seal_bytes(mut self, limit: InlineSealBytes) -> Self {
        self.inline_seal_bytes = limit;
        self
    }

    pub fn with_uid(mut self, uid: &str) -> Self {
        self.tenant_header = Some(uid.to_string());
        self
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self
            .client
            .request(method, self.url(path))
            .bearer_auth(&self.token);
        // The server's uid contract: every /v1 call asserts one.
        if let Some(uid) = &self.tenant_header {
            r = r.header("X-Munarium-Uid", uid);
        }
        r
    }

    /// Turn a non-2xx response into a `Problem`, preferring the server's
    /// problem+json slug over its English text.
    async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let (slug, detail) = match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(v) => (
                v.get("type")
                    .and_then(|t| t.as_str())
                    .and_then(|t| t.rsplit('/').next())
                    .unwrap_or("unknown")
                    .to_string(),
                v.get("detail")
                    .and_then(|d| d.as_str())
                    .unwrap_or(&body)
                    .to_string(),
            ),
            Err(_) => ("unknown".to_string(), body),
        };
        Err(ServerError::Problem {
            status,
            slug,
            detail,
        })
    }

    async fn json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
        let text = resp
            .text()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        serde_json::from_str(&text).map_err(|e| ServerError::Malformed(format!("{e}: {text:.200}")))
    }
}

#[async_trait]
impl ServerClient for HttpServerClient {
    async fn server_version(&self) -> Result<String> {
        let resp = self
            .request(reqwest::Method::GET, "/version")
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let v: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        v.get("version")
            .and_then(|s| s.as_str())
            .map(String::from)
            .ok_or_else(|| ServerError::Malformed("no `version` field".into()))
    }

    async fn seal_evidence(
        &self,
        manifest: &EvidenceManifest,
        bytes: &[u8],
        idempotency_key: Option<&str>,
    ) -> Result<String> {
        let limit = self.inline_seal_bytes.0;
        if bytes.len() > limit {
            return Err(ServerError::Problem {
                status: 413,
                slug: "result-too-large".into(),
                detail: format!(
                    "Canonical CSV is {} bytes. MUNARIUM_MATRIX_SERVER_INLINE_SEAL_BYTES allows {limit} bytes.",
                    bytes.len()
                ),
            });
        }
        let body = serde_json::json!({
            "manifest": manifest,
            "bytes_base64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
        });
        let mut req = self
            .request(reqwest::Method::POST, "/v1/evidence")
            .json(&body);
        if let Some(k) = idempotency_key {
            req = req.header("Idempotency-Key", k);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let v: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        v.get("evidence_id")
            .and_then(|s| s.as_str())
            .map(String::from)
            .ok_or_else(|| ServerError::Malformed("no `evidence_id` in seal response".into()))
    }

    async fn get_evidence(&self, evidence_id: &str) -> Result<EvidenceManifest> {
        let resp = self
            .request(reqwest::Method::GET, &format!("/v1/evidence/{evidence_id}"))
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        Self::json(Self::check(resp).await?).await
    }

    async fn bulk_upload(
        &self,
        label: &str,
        documents: &[UploadDocument],
    ) -> Result<UploadOutcome> {
        // Open a session with the manifest; the server diffs it against what it
        // already holds and answers with the work that is actually needed. That
        // diff is the reason mode A uses this plane rather than streaming
        // ingest: a re-sync of an unchanged corpus uploads nothing.
        let manifest: Vec<serde_json::Value> = documents
            .iter()
            .map(|d| {
                serde_json::json!({
                    "filename": d.path,
                    "sha256": d.content_hash(),
                    "bytes_len": d.bytes.len(),
                    "media_type": d.media_type,
                })
            })
            .collect();
        let resp = self
            .request(reqwest::Method::POST, "/v1/ingest/bulk")
            .json(&serde_json::json!({ "label": label, "files": manifest }))
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let open: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        let bulk_id = open
            .get("bulk_id")
            .and_then(|s| s.as_str())
            .ok_or_else(|| ServerError::Malformed("no `bulk_id`".into()))?
            .to_string();
        let needed: std::collections::BTreeSet<String> = open
            .get("needed")
            .and_then(|n| n.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| {
                        v.as_str().map(String::from).or_else(|| {
                            v.get("filename").and_then(|f| f.as_str()).map(String::from)
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Chunks of at most 500 files, the server's documented ceiling.
        let to_send: Vec<&UploadDocument> = documents
            .iter()
            .filter(|d| needed.contains(&d.path))
            .collect();
        for chunk in to_send.chunks(500) {
            let files: Vec<serde_json::Value> = chunk
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "filename": d.path,
                        "media_type": d.media_type,
                        "content_base64": base64::Engine::encode(
                            &base64::engine::general_purpose::STANDARD, &d.bytes),
                        "metadata": d.metadata.iter().cloned().collect::<std::collections::BTreeMap<_,_>>(),
                    })
                })
                .collect();
            let resp = self
                .request(
                    reqwest::Method::POST,
                    &format!("/v1/ingest/bulk/{bulk_id}/chunk"),
                )
                .json(&serde_json::json!({ "files": files }))
                .send()
                .await
                .map_err(|e| ServerError::Transport(e.to_string()))?;
            Self::check(resp).await?;
        }

        let resp = self
            .request(
                reqwest::Method::POST,
                &format!("/v1/ingest/bulk/{bulk_id}/complete"),
            )
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let completed: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        if completed.get("status").and_then(|value| value.as_str()) != Some("completed") {
            return Err(ServerError::Malformed(
                "bulk session did not complete".into(),
            ));
        }
        // Chunk counts are cumulative and already include the existing
        // entries found by Open. Use the verified totals from Complete.
        let stored = completed.get("stored").and_then(|value| value.as_u64());
        let skipped = completed
            .get("skipped_existing")
            .and_then(|value| value.as_u64());
        match (stored, skipped) {
            (Some(stored), Some(skipped_existing))
                if stored.checked_add(skipped_existing) == Some(documents.len() as u64) =>
            {
                Ok(UploadOutcome {
                    stored,
                    skipped_existing,
                    failed: 0,
                })
            }
            _ => Err(ServerError::Malformed(
                "bulk session totals do not match the manifest".into(),
            )),
        }
    }

    async fn slice_facts(
        &self,
        version_id: &str,
        as_of_seq: Option<u64>,
    ) -> Result<Vec<LedgerFact>> {
        let mut path = format!("/v1/versions/{version_id}/facts");
        if let Some(seq) = as_of_seq {
            path.push_str(&format!("?as_of_seq={seq}"));
        }
        let resp = self
            .request(reqwest::Method::GET, &path)
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let v: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        let facts = v
            .get("facts")
            .and_then(|f| f.as_array())
            .ok_or_else(|| ServerError::Malformed("no `facts` array".into()))?;
        Ok(facts
            .iter()
            .filter_map(|f| {
                Some(LedgerFact {
                    // The server returns full ClaimDto rows, whose id field is
                    // `id`. Reading `claim_id` here was a latent parity bug
                    // the mock could not catch: it builds LedgerFact directly.
                    // Found the day the real server's DTO was read.
                    claim_id: f
                        .get("id")
                        .or_else(|| f.get("claim_id"))
                        .and_then(|s| s.as_str())
                        .map(String::from),
                    subject: f.get("subject")?.as_str()?.to_string(),
                    key: f.get("key")?.as_str()?.to_string(),
                    value: f.get("value")?.as_str()?.to_string(),
                    seq: f.get("seq").and_then(|s| s.as_u64()).unwrap_or(0),
                    status: f.get("status").and_then(|s| s.as_str()).map(String::from),
                    provenance: f
                        .get("provenance")
                        .and_then(|s| s.as_str())
                        .map(String::from),
                    origin_kind: f
                        .get("origin")
                        .and_then(|o| o.get("kind"))
                        .and_then(|s| s.as_str())
                        .map(String::from),
                })
            })
            .collect())
    }

    async fn head_seq(&self, version_id: &str) -> Result<u64> {
        let resp = self
            .request(
                reqwest::Method::GET,
                &format!("/v1/versions/{version_id}/head"),
            )
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let v: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        Ok(v.get("head_seq").and_then(|s| s.as_u64()).unwrap_or(0))
    }

    async fn file_finding(&self, req: &FindingRequest) -> Result<String> {
        let resp = self
            .request(
                reqwest::Method::POST,
                &format!("/v1/versions/{}/findings", req.version_id),
            )
            // The route takes a batch and is idempotent by CONTENT:
            // identity is (rule_id, detail.evidence_ref, detail.claim_id), so a
            // replayed reconciliation files nothing twice. No Idempotency-Key.
            .json(&serde_json::json!({
                "findings": [{
                    "rule_id": req.rule_id,
                    "severity": req.severity,
                    "message": req.message,
                    "scope_path": req.scope_path,
                    "detail": req.detail,
                }]
            }))
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let v: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        // The server returns counts, not an id; the seq it stamped is the
        // finding's identity for a pinned read, so that is what comes back.
        let seq = v.get("seq").and_then(|s| s.as_u64()).unwrap_or(0);
        let recorded = v.get("recorded").and_then(|s| s.as_u64()).unwrap_or(0);
        Ok(format!(
            "seq-{seq}:{}",
            if recorded > 0 {
                "recorded"
            } else {
                "duplicate"
            }
        ))
    }

    async fn propose_claim(
        &self,
        req: &crate::ProposeClaimRequest,
        idempotency_key: &str,
    ) -> Result<crate::ProposeOutcome> {
        let resp = self
            .request(
                reqwest::Method::POST,
                &format!("/v1/versions/{}/claims", req.version_id),
            )
            .header("idempotency-key", idempotency_key)
            .json(&serde_json::json!({
                "claim_type": req.claim_type,
                "subject": req.subject,
                "key": req.key,
                "value": req.value,
                "scope_path": req.scope_path,
                "supersedes_id": req.supersedes_id,
                "evidence": req.evidence,
                "origin": req.origin,
            }))
            .send()
            .await
            .map_err(|e| ServerError::Transport(e.to_string()))?;
        let v: serde_json::Value = Self::json(Self::check(resp).await?).await?;
        let claim = v
            .get("claim")
            .ok_or_else(|| ServerError::Malformed("no `claim` in propose response".into()))?;
        Ok(crate::ProposeOutcome {
            claim_id: claim
                .get("id")
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
            status: claim
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or("accepted")
                .to_string(),
            head_seq: v.get("head_seq").and_then(|s| s.as_u64()).unwrap_or(0),
            findings: v
                .get("findings")
                .and_then(|f| f.as_array())
                .map(|fs| {
                    fs.iter()
                        .filter_map(|f| f.get("rule_id").and_then(|r| r.as_str()))
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_the_token() {
        let c = HttpServerClient::new(
            "http://localhost:8080",
            "super-secret-token",
            Duration::from_secs(5),
            &OutboundTls::optional(),
        )
        .unwrap();
        let printed = format!("{c:?}");
        assert!(!printed.contains("super-secret-token"), "{printed}");
        assert!(printed.contains("redacted"));
    }

    /// With the default outbound rule, a plaintext Server address is refused
    /// when the client is built, before any connection could carry the token.
    #[test]
    fn required_transport_refuses_a_plaintext_server_address() {
        for build in [HttpServerClient::new, HttpServerClient::new_http1] {
            let err = build(
                "http://server.example:8080",
                "super-secret-token",
                Duration::from_secs(5),
                &OutboundTls::required(),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("MUNARIUM_MATRIX_OUTBOUND_TLS"), "{err}");
            assert!(!err.contains("super-secret-token"), "{err}");
        }
    }

    #[test]
    fn server_failures_map_to_the_right_refusal_class() {
        use munarium_matrix_core::RefusalClass;
        let denied = ServerError::Problem {
            status: 403,
            slug: "forbidden".into(),
            detail: "no".into(),
        };
        assert_eq!(denied.to_refusal().class, RefusalClass::Denied);
        assert!(!denied.to_refusal().class.retryable());

        let down = ServerError::Transport("connection refused".into());
        assert_eq!(down.to_refusal().class, RefusalClass::Unavailable);
        assert!(down.to_refusal().class.retryable());

        let bad = ServerError::Problem {
            status: 422,
            slug: "invalid".into(),
            detail: "no".into(),
        };
        assert_eq!(bad.to_refusal().class, RefusalClass::Invalid);
    }
}

#[cfg(test)]
mod bulk_tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use serde_json::{json, Value};

    #[tokio::test]
    async fn a_success_status_with_an_incomplete_session_does_not_verify_the_upload() {
        let routes = Router::new()
            .route(
                "/v1/ingest/bulk",
                post(|| async {
                    Json(json!({"bulk_id": "fixture", "needed": [{"filename": "manual.txt"}]}))
                }),
            )
            .route(
                "/v1/ingest/bulk/fixture/chunk",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["files"][0]["content_base64"], "aGVsbG8=");
                    Json(json!({"stored": 1, "failed": 0, "skipped_existing": 0}))
                }),
            )
            .route(
                "/v1/ingest/bulk/fixture/complete",
                post(|| async { Json(json!({"status": "incomplete", "mismatched_count": 1})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = HttpServerClient::new_http1(
            &url,
            "fixture-ingest-token",
            Duration::from_secs(5),
            // The stub is plain HTTP, so the test opts out explicitly.
            &OutboundTls::optional(),
        )
        .unwrap();
        let result = client
            .bulk_upload(
                "manuals",
                &[UploadDocument {
                    path: "manual.txt".into(),
                    bytes: b"hello".to_vec(),
                    media_type: "text/plain".into(),
                    metadata: Vec::new(),
                }],
            )
            .await;
        task.abort();
        assert_eq!(
            result,
            Err(ServerError::Malformed(
                "bulk session did not complete".into()
            ))
        );
    }
}

#[cfg(test)]
mod seal_tests {
    use super::*;
    use axum::{extract::DefaultBodyLimit, http::StatusCode, routing::post, Json, Router};
    use base64::Engine;
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    async fn server(
        limit: usize,
    ) -> (
        HttpServerClient,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new()
            .route(
                "/v1/evidence",
                post(move |Json(body): Json<Value>| async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    let raw = base64::engine::general_purpose::STANDARD
                        .decode(body["bytes_base64"].as_str().unwrap())
                        .unwrap();
                    if raw.len() > limit {
                        (
                            StatusCode::PAYLOAD_TOO_LARGE,
                            Json(json!({
                                "type": "https://example.org/problems/result-too-large",
                                "detail": "evidence.seal_bytes limit 1048576 bytes"
                            })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"evidence_id": format!("sealed-{}",raw.len())})),
                        )
                    }
                }),
            )
            .layer(DefaultBodyLimit::max(13_281_964));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = HttpServerClient::new_http1(
            &url,
            "fixture",
            Duration::from_secs(10),
            &OutboundTls::optional(),
        )
        .unwrap();
        (client, calls, task)
    }

    fn manifest() -> EvidenceManifest {
        serde_json::from_str(include_str!(
            "../../../contract/examples/evidence-manifest.table.json"
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn inline_seal_accepts_exact_limit_and_refuses_one_more_before_posting() {
        for limit in [1_048_576, 8_388_608] {
            let (client, calls, task) = server(limit).await;
            let client = if limit == 1_048_576 {
                client
            } else {
                client.with_inline_seal_bytes(limit.to_string().parse().unwrap())
            };
            assert_eq!(
                client
                    .seal_evidence(&manifest(), &vec![b'a'; limit], None)
                    .await
                    .unwrap(),
                format!("sealed-{limit}")
            );
            let error = client
                .seal_evidence(&manifest(), &vec![b'a'; limit + 1], None)
                .await
                .unwrap_err();
            let refusal = error.to_refusal();
            assert!(!refusal.class.retryable());
            assert!(refusal.message.contains("inline seal refused"));
            let ServerError::Problem {
                status: 413,
                detail,
                ..
            } = error
            else {
                panic!("{error}")
            };
            assert!(
                detail.contains("MUNARIUM_MATRIX_SERVER_INLINE_SEAL_BYTES"),
                "{detail}"
            );
            assert!(detail.contains(&limit.to_string()));
            assert!(detail.contains(&(limit + 1).to_string()));
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            task.abort();
        }
    }

    #[tokio::test]
    async fn inline_seal_passes_on_old_server_size_refusal_once_without_an_id() {
        let (client, calls, task) = server(1_048_576).await;
        let client = client.with_inline_seal_bytes("8388608".parse().unwrap());
        let refusal = client
            .seal_evidence(&manifest(), &vec![b'b'; 1_048_577], Some("fixture"))
            .await
            .unwrap_err()
            .to_refusal();
        assert!(
            refusal
                .message
                .contains("evidence.seal_bytes limit 1048576 bytes"),
            "{}",
            refusal.message
        );
        assert!(!refusal.class.retryable());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        task.abort();
    }
}
