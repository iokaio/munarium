// SPDX-License-Identifier: Apache-2.0
//! Complete named RPC surface. Dispatch is in-process through the same bounded,
//! authorized and audited handlers as REST; no network request or alternate
//! service credential is involved. Clients cannot choose an arbitrary URI.
use crate::{body_budget::SMALL, rest, state::AppState};
use axum::{body::Body, http};
use munarium_proto::mmp::v1 as pb;
use std::{collections::HashMap, pin::Pin, sync::Arc};
use tokio_stream::{Stream, StreamExt};
use tonic::{Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt};
use tower::ServiceExt;

#[path = "grpc_api_generated.rs"]
#[rustfmt::skip]
mod generated;

/// Set only by the outer service after taking the REST permit.
#[derive(Clone)]
pub(crate) struct BridgeAdmission(pub(crate) crate::grpc_body::Hold);

pub(crate) fn route(path: &str) -> Option<(&'static str, &'static str)> {
    generated::route(path.strip_prefix("/mmp.v1.ServerApiService/")?)
}

pub(crate) fn refusal(error: crate::error::ApiError) -> Status {
    let (status, problem) = match error {
        crate::error::ApiError::Mesh(e) => crate::error::to_problem(&e),
        crate::error::ApiError::Custom(c) => c.to_problem(),
    };
    problem_status(
        status.as_u16(),
        &serde_json::to_vec(&problem).unwrap_or_default(),
        (problem.problem_type.ends_with("/overloaded")).then_some(1),
    )
}

pub type ApiStream = Pin<Box<dyn Stream<Item = Result<pb::ServerApiResponse, Status>> + Send>>;
pub struct ServerApiSvc {
    router: axum::Router,
    state: Arc<AppState>,
}
impl ServerApiSvc {
    #[cfg(test)]
    pub(crate) fn with_router(state: Arc<AppState>, router: axum::Router) -> Self {
        Self { router, state }
    }

    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            router: rest::router(state.clone()),
            state,
        }
    }

    async fn dispatch(
        &self,
        request: Request<pb::ServerApiRequest>,
        method: &str,
        template: &str,
        content_type: &str,
    ) -> Result<http::Response<Body>, Status> {
        let peer = crate::platform_tls::grpc_peer(&self.state, &request)?;
        let (metadata, extensions, input) = request.into_parts();
        let uri = request_uri(template, &input)?;
        let mut request = http::Request::builder()
            .method(method)
            .uri(uri)
            .extension(crate::curation::GrpcRequest);
        if let Some(admitted) = extensions.get::<BridgeAdmission>() {
            // The decoder gives small bodies room for protobuf parameters.
            // Once separated, charge the exact body if it crosses SMALL.
            admitted
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .grow_to(input.body.len())
                .map_err(|e| refusal(e.into()))?;
            request = request.extension(admitted.clone());
        }
        if let Some(peer) = peer {
            request = request.extension(peer);
        }
        // Forward only contract metadata. No caller-controlled Host, proxy
        // identity, tenant header or authorization override can enter here.
        for (from, to) in [
            ("authorization", "authorization"),
            ("munarium-uid", "x-munarium-uid"),
            ("idempotency-key", "idempotency-key"),
        ] {
            if let Some(value) = metadata.get(from) {
                request = request.header(
                    to,
                    value
                        .to_str()
                        .map_err(|_| Status::invalid_argument("invalid request metadata"))?,
                );
            }
        }
        for (name, value) in &input.source_headers {
            if ![
                "x-filename",
                "x-content-sha256",
                "x-shape-ref",
                "x-document-date",
            ]
            .contains(&name.as_str())
            {
                return Err(Status::invalid_argument("unsupported source header"));
            }
            request = request.header(name, value);
        }
        let media = if input.content_type.is_empty() {
            content_type
        } else {
            &input.content_type
        };
        let request = request
            .header("content-type", media)
            .body(Body::from(input.body))
            .map_err(|_| Status::invalid_argument("invalid request"))?;
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .map_err(|_| Status::internal("request dispatch failed"))?;
        if response.status().is_client_error() || response.status().is_server_error() {
            return Err(response_status(response).await);
        }
        Ok(response)
    }

    async fn unary(
        &self,
        request: Request<pb::ServerApiRequest>,
        method: &str,
        template: &str,
        media: &str,
    ) -> Result<Response<pb::ServerApiResponse>, Status> {
        let admission = request.extensions().get::<BridgeAdmission>().cloned();
        let response = self.dispatch(request, method, template, media).await?;
        let status = response.status().as_u16().into();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        // Dispatch has dropped the input. Reuse its charge for the Vec
        // and the encoded reply. The outer layer holds it through delivery.
        let charge = |size: usize, copies: usize| {
            if let Some(admitted) = admission.as_ref().filter(|_| size > SMALL) {
                admitted
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .grow_reply(size.saturating_mul(copies));
            }
        };
        // A reply in pieces is joined, so the block for it is counted first.
        let known = http_body::Body::size_hint(response.body()).lower();
        charge(usize::try_from(known).unwrap_or(usize::MAX), 1);
        let body = axum::body::to_bytes(response.into_body(), rest::MAX_SOURCE_BYTES)
            .await
            .map_err(|_| Status::resource_exhausted("response exceeds unary payload budget"))?;
        // The handler's reply is counted until it is copied, and only then
        // does the encoded reply need its room.
        charge(body.len(), 1);
        let body = Vec::from(body);
        charge(body.len(), 2);
        Ok(Response::new(pb::ServerApiResponse {
            status,
            content_type,
            body,
        }))
    }

    async fn stream(
        &self,
        request: Request<pb::ServerApiRequest>,
        method: &str,
        template: &str,
        media: &str,
    ) -> Result<Response<ApiStream>, Status> {
        let response = self.dispatch(request, method, template, media).await?;
        let status = response.status().as_u16().into();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let mut metadata = tonic::metadata::MetadataMap::new();
        if template == crate::original_api::ROUTE {
            for (http, rpc) in [
                ("x-content-sha256", "x-content-sha256"),
                ("content-length", "x-content-length"),
                ("content-range", "x-content-range"),
            ] {
                if let Some(value) = response.headers().get(http) {
                    metadata.insert(
                        rpc,
                        value
                            .to_str()
                            .ok()
                            .and_then(|s| s.parse().ok())
                            .ok_or_else(|| Status::internal("invalid original metadata"))?,
                    );
                }
            }
        }
        // Body fragments are polled on demand. Dropping the gRPC stream drops
        // the handler body, preserving its normal cancellation behavior.
        let stream = response.into_body().into_data_stream().map(move |part| {
            part.map(|body| pb::ServerApiResponse {
                status,
                content_type: content_type.clone(),
                body: body.to_vec(),
            })
            .map_err(|_| Status::internal("response stream interrupted"))
        });
        Ok(Response::from_parts(
            metadata,
            Box::pin(stream) as ApiStream,
            Default::default(),
        ))
    }
}

pub(crate) fn component(value: &str) -> String {
    let mut result = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            result.push(b as char);
        } else {
            result.push_str(&format!("%{b:02X}"));
        }
    }
    result
}

fn request_uri(template: &str, input: &pb::ServerApiRequest) -> Result<String, Status> {
    let mut uri = template.to_string();
    for (key, value) in &input.path_parameters {
        let marker = format!("{{{key}}}");
        if !uri.contains(&marker) || value.is_empty() || value == "." || value == ".." {
            return Err(Status::invalid_argument("invalid path parameter"));
        }
        uri = uri.replace(&marker, &component(value));
    }
    if uri.contains('{') {
        return Err(Status::invalid_argument("missing path parameter"));
    }
    for (i, p) in input.query_parameters.iter().enumerate() {
        uri.push(if i == 0 { '?' } else { '&' });
        uri.push_str(&component(&p.name));
        uri.push('=');
        uri.push_str(&component(&p.value));
    }
    if uri.len() > 65536 {
        return Err(Status::invalid_argument("request parameters too large"));
    }
    Ok(uri)
}

pub(crate) async fn response_status(response: http::Response<Body>) -> Status {
    let code = response.status().as_u16();
    let seconds = response
        .headers()
        .get(http::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.parse().ok());
    match axum::body::to_bytes(response.into_body(), crate::body_budget::SMALL).await {
        Ok(body) => problem_status(code, &body, seconds),
        Err(_) => Status::internal("invalid error response"),
    }
}

fn problem_status(status: u16, body: &[u8], seconds: Option<u64>) -> Status {
    let value = serde_json::from_slice::<munarium_api_types::json::LiteralValue>(body)
        .map(|value| value.0)
        .unwrap_or_default();
    let slug = value["type"]
        .as_str()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let detail = value["detail"].as_str().unwrap_or("request failed");
    let code = match status {
        400 | 422 => tonic::Code::InvalidArgument,
        416 => tonic::Code::OutOfRange,
        401 => tonic::Code::Unauthenticated,
        403 => tonic::Code::PermissionDenied,
        404 => tonic::Code::NotFound,
        // ABORTED reads as a retryable conflict to older clients. Neither an
        // unresolved command nor a fleet-blocked artifact may invite a retry.
        409 if slug == "command-unresolved" || slug == "artifact-blocked" => {
            tonic::Code::FailedPrecondition
        }
        409 => tonic::Code::Aborted,
        410 | 412 => tonic::Code::FailedPrecondition,
        413 | 429 => tonic::Code::ResourceExhausted,
        501 => tonic::Code::Unimplemented,
        502..=504 => tonic::Code::Unavailable,
        _ => tonic::Code::Internal,
    };
    // Rich errors travel in HTTP/2 trailers, whose normal limit is 8 KiB.
    // Leave room for protobuf/base64 framing and the escaped status message.
    const METADATA_BUDGET: usize = 3500;
    let mut metadata = HashMap::new();
    let mut remaining = METADATA_BUDGET;
    let mut truncated = false;
    if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            if !["type", "title", "status", "detail", "instance"].contains(&key.as_str()) {
                let mut encoded = value
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| value.to_string());
                if key == "gate_findings" {
                    if let Some(findings) = value.as_array() {
                        let mut kept = Vec::new();
                        encoded = "[]".into();
                        for finding in findings {
                            kept.push(finding);
                            // Rendering JSON values cannot fail; if it did,
                            // keep the findings encoded so far (P15/R32).
                            let Ok(candidate) = serde_json::to_string(&kept) else {
                                kept.pop();
                                break;
                            };
                            if candidate.len() + key.len() + 160 > remaining {
                                kept.pop();
                                break;
                            }
                            encoded = candidate;
                        }
                        metadata.insert("findings_total".into(), findings.len().to_string());
                        if kept.len() < findings.len() {
                            metadata.insert("findings_truncated".into(), "true".into());
                        }
                        remaining = remaining.saturating_sub(120);
                    }
                }
                let size = key.len() + encoded.len() + 16;
                if size <= remaining {
                    remaining -= size;
                    metadata.insert(key.clone(), encoded);
                } else {
                    truncated = true;
                }
            }
        }
    }
    if truncated {
        metadata.insert("metadata_truncated".into(), "true".into());
    }
    if detail.len() > 512 {
        metadata.insert("detail_truncated".into(), "true".into());
    }
    let mut details = ErrorDetails::new();
    details.set_error_info(utf8_prefix(slug, 128), "mmp.ioka.io", metadata);
    crate::error::set_retry_info(&mut details, seconds);
    Status::with_error_details(code, utf8_prefix(detail, 512), details)
}

fn utf8_prefix(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retry_delays_match_rest_on_both_grpc_surfaces() {
        use crate::error::{ApiError, CustomError, DAILY_CAP_PREFIX, RUN_LOCKED_PREFIX};
        use axum::response::IntoResponse;
        use munarium_core::KernelError;
        use tonic::Code;

        for (error, slug, typed, bridge) in [
            (
                ApiError::Mesh(KernelError::NotFound {
                    kind: "collection",
                    id: "c".into(),
                }),
                "not-found",
                Code::NotFound,
                Code::NotFound,
            ),
            (
                ApiError::Mesh(KernelError::InvalidInput(format!("{RUN_LOCKED_PREFIX}r"))),
                "run-locked",
                Code::Aborted,
                Code::Aborted,
            ),
            (
                ApiError::Mesh(KernelError::RateLimited("rpm".into())),
                "rate-limited",
                Code::ResourceExhausted,
                Code::ResourceExhausted,
            ),
            (
                ApiError::Mesh(KernelError::RateLimited(format!("{DAILY_CAP_PREFIX}cap"))),
                "daily-cap-reached",
                Code::ResourceExhausted,
                Code::ResourceExhausted,
            ),
            (
                ApiError::Mesh(KernelError::ExtractionDeferred("busy".into())),
                "extraction-deferred",
                Code::ResourceExhausted,
                Code::ResourceExhausted,
            ),
            (
                ApiError::Custom(CustomError::overloaded()),
                "overloaded",
                Code::ResourceExhausted,
                Code::Unavailable,
            ),
        ] {
            let before = chrono::Utc::now().timestamp();
            let native = match &error {
                ApiError::Mesh(e) => crate::error::to_status(e),
                ApiError::Custom(e) => e.to_status(),
            };
            let response = error.into_response();
            let after = chrono::Utc::now().timestamp();
            let seconds = response
                .headers()
                .get(http::header::RETRY_AFTER)
                .map(|v| v.to_str().unwrap().parse::<u64>().unwrap());
            match slug {
                "not-found" => assert_eq!(seconds, None),
                "run-locked" => {
                    assert_eq!(response.status(), 409);
                    assert_eq!(seconds, None);
                }
                "overloaded" => assert_eq!(seconds, Some(1)),
                "daily-cap-reached" => assert!(matches!(seconds, Some(1..=86_400))),
                _ => assert_eq!(seconds, Some(60)),
            }
            let bridged = response_status(response).await;
            for (status, expected_code, same_response) in
                [(native, typed, false), (bridged, bridge, true)]
            {
                assert_eq!(status.code(), expected_code);
                let details = status.get_error_details();
                assert_eq!(details.error_info().unwrap().reason, slug);
                assert_eq!(details.error_info().unwrap().domain, "mmp.ioka.io");
                let delay = details.retry_info().and_then(|r| r.retry_delay);
                // The two independently rendered responses can straddle a second.
                if slug == "daily-cap-reached" && before != after && !same_response {
                    assert!(matches!(delay.map(|d| d.as_secs()), Some(1..=86_400)));
                } else {
                    assert_eq!(delay, seconds.map(std::time::Duration::from_secs), "{slug}");
                }
                assert!(status.details().len() < 4096);
            }
        }
    }

    #[test]
    fn native_error_findings_keep_literal_json_members() {
        let detail = serde_json::json!({
            "$serde_json::private::RawValue": "ordinary text",
            "watermark": u64::MAX,
        });
        let body = serde_json::to_vec(&serde_json::json!({
            "type": "https://errors.example.invalid/policy-rejection",
            "gate_findings": [{"rule_id":"fixture","severity":"warn","message":"fixture","detail":detail}]
        }))
        .unwrap();
        let status = problem_status(422, &body, None);
        let errors = status.get_error_details();
        let info = errors.error_info().unwrap();
        let findings = serde_json::from_str::<munarium_api_types::json::LiteralValue>(
            &info.metadata["gate_findings"],
        )
        .unwrap();
        let decoded: Vec<munarium_api_types::GateFindingDto> =
            serde_json::from_value(findings.0).unwrap();
        assert_eq!(decoded[0].detail, Some(detail));
    }

    #[tokio::test]
    async fn bridge_copies_the_header_even_for_large_errors() {
        let body = serde_json::json!({
            "type": "https://errors.example.invalid/daily-cap-reached",
            "detail": "説明".repeat(4000),
            "extension": "x".repeat(3400)
        });
        let response = http::Response::builder()
            .status(429)
            .header(http::header::RETRY_AFTER, "43210")
            .body(Body::from(body.to_string()))
            .unwrap();
        let status = response_status(response).await;
        assert_eq!(
            status.get_error_details().retry_info().unwrap().retry_delay,
            Some(std::time::Duration::from_secs(43210))
        );
        assert!(status.details().len() < 4096);
        let size: usize = status
            .into_http()
            .headers()
            .iter()
            .map(|(k, v)| k.as_str().len() + v.len() + 32)
            .sum();
        assert!(size < 8192, "{size}");
    }

    #[test]
    fn rich_errors_fit_trailers_without_changing_their_category() {
        let body = serde_json::to_vec(&serde_json::json!({
            "type": "https://errors.example.invalid/policy-rejection",
            "detail": "説明".repeat(4000),
            "gate_findings": (0..100).map(|i| serde_json::json!({
                "code": format!("finding-{i}"), "detail": "x".repeat(200)
            })).collect::<Vec<_>>(),
            "large_extension": "x".repeat(10000)
        }))
        .unwrap();
        let status = problem_status(422, &body, None);
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
        assert!(status.message().len() <= 512);
        assert!(status.details().len() < 4096);
        let info = status.get_error_details().error_info().unwrap().clone();
        assert_eq!(info.reason, "policy-rejection");
        assert_eq!(info.metadata["findings_total"], "100");
        assert_eq!(info.metadata["findings_truncated"], "true");
        assert_eq!(info.metadata["detail_truncated"], "true");
        assert_eq!(info.metadata["metadata_truncated"], "true");
        let findings: Vec<serde_json::Value> =
            serde_json::from_str(&info.metadata["gate_findings"]).unwrap();
        assert!(!findings.is_empty());
        assert!(findings.len() < 100);
    }

    /// The proxied rebuild route's blocked-artifact refusal keeps the
    /// native mapping's `FAILED_PRECONDITION` and carries no retry hint,
    /// while an ordinary 409 stays `ABORTED`.
    #[test]
    fn a_blocked_artifact_is_a_failed_precondition_without_a_retry_hint() {
        let (status, problem) = crate::error::to_problem(
            &munarium_core::KernelError::ArtifactBlocked("artifact a1".into()),
        );
        let body = serde_json::to_vec(&problem).unwrap();
        let grpc = problem_status(status.as_u16(), &body, None);
        assert_eq!(grpc.code(), tonic::Code::FailedPrecondition);
        let info = grpc.get_error_details().error_info().unwrap().clone();
        assert_eq!(info.reason, "artifact-blocked");
        assert!(!info.metadata.contains_key("retryable"));
        assert!(!info.metadata.contains_key("retry_action"));
        let conflict = serde_json::to_vec(&serde_json::json!({
            "type": "https://munarium.ioka.io/problems/head-conflict"
        }))
        .unwrap();
        assert_eq!(
            problem_status(409, &conflict, None).code(),
            tonic::Code::Aborted
        );
    }

    #[test]
    fn path_values_cannot_change_the_selected_operation() {
        let mut request = pb::ServerApiRequest::default();
        request
            .path_parameters
            .insert("id".into(), "a/b?c=d&admin=true".into());
        assert_eq!(
            request_uri("/v1/sources/{id}", &request).unwrap(),
            "/v1/sources/a%2Fb%3Fc%3Dd%26admin%3Dtrue"
        );
        assert!(request_uri("/v1/sources", &request).is_err());
        request.path_parameters.insert("id".into(), "..".into());
        assert!(request_uri("/v1/sources/{id}", &request).is_err());
    }
}
