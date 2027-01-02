// SPDX-License-Identifier: Apache-2.0
//! The platform's cross-cutting layers: the uid contract + interaction capture.
//!
//! REST: one axum middleware buffers request/response bodies (capped for
//! capture; pass-through unchanged), enforces X-Munarium-Uid on /v1, stamps a
//! request id, opens the tracing span, and records the interaction.
//! Event streams and successful original downloads pass through frame by
//! frame. A body wrapper records the interaction at the end of the stream,
//! without retaining file bytes. Event handlers use the
//! [`StreamOutcome`] slot to supply the attribution meta and the real
//! terminal status the stream carried inside its last event.
//!
//! gRPC: a tower layer over the tonic routes enforces munarium-uid metadata on
//! /mmp.v1.* calls and records the interaction envelope (method, uid,
//! tenant, latency). Proto bodies are not captured — the REST plane is the
//! full-body audit surface; gRPC rows carry the envelope only.

use crate::error::{ApiError, CustomError};
use crate::interactions::{self, InteractionMeta, InteractionRecord};
use crate::state::{AppState, Principal};
use axum::body::Body;
use axum::response::IntoResponse;
use std::sync::Arc;
use std::time::Instant;
use tracing::Instrument;

/// Request-id extension available to handlers (also echoed as
/// `x-munarium-request-id` on every response). The field is read by future
/// handler consumers; the extension itself is the contract.
#[derive(Debug, Clone)]
pub struct RequestId(#[allow(dead_code)] pub String);

/// The uid the request acts as (header-asserted, mismatch-checked against
/// JWT `sub` here so handlers can trust it).
#[derive(Debug, Clone)]
pub struct Uid(pub String);

/// The attribution contract for STREAMING handlers (`text/event-stream`).
/// A unary handler attaches an [`InteractionMeta`] to its finished response;
/// a stream has no finished response when its head goes out, so the handler
/// instead inserts a shared [`StreamOutcomeSlot`] into the response
/// extensions and fills it when the outcome is known (before it ends the
/// stream). The capture middleware reads the slot at end-of-stream — the
/// session/runbook attribution lands on the row exactly as on the unary
/// plane, and `status` lets the row record the REAL outcome (the HTTP
/// status of a stream is always 200; the failure rides its terminal
/// `error` event). A handler that streams without inserting a slot is still
/// recorded — generic meta, HTTP status — never silently dropped.
#[derive(Debug, Clone, Default)]
pub struct StreamOutcome {
    pub meta: InteractionMeta,
    /// The outcome the stream's terminal event carried: 200 for `done`,
    /// the problem status for `error`. None until the handler fills it.
    pub status: Option<u16>,
}

#[derive(Clone, Default)]
pub struct StreamOutcomeSlot(Arc<std::sync::Mutex<StreamOutcome>>);

impl StreamOutcomeSlot {
    // A complete value is built before taking this lock. Recovering poison can
    // therefore expose only the previous complete outcome, never partial meta.
    fn lock(&self) -> std::sync::MutexGuard<'_, StreamOutcome> {
        self.0.lock().unwrap_or_else(|poison| {
            tracing::warn!("recovering poisoned stream outcome bookkeeping");
            poison.into_inner()
        })
    }

    pub fn publish(&self, outcome: StreamOutcome) {
        *self.lock() = outcome;
    }

    fn snapshot(&self) -> StreamOutcome {
        self.lock().clone()
    }
}

pub fn new_stream_outcome_slot() -> StreamOutcomeSlot {
    StreamOutcomeSlot::default()
}

/// The acting uid, or the `anonymous` sentinel — the ONE place the fallback
/// lives. The capture middleware always inserts the `Uid` extension on every
/// /v1 request, so `None` only occurs on a route added outside the middleware.
pub fn uid_or_anonymous(uid: Option<&axum::Extension<Uid>>) -> String {
    uid.map(|axum::Extension(u)| u.0.clone())
        .unwrap_or_else(|| "anonymous".to_string())
}

pub fn new_request_id() -> String {
    munarium_providers::request_context::current()
        .map(|context| context.request_id)
        .unwrap_or_else(|| format!("req-{}", uuid::Uuid::now_v7().simple()))
}

fn header_uid(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("x-munarium-uid")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// RED metrics for one served REST request. `route` is the matched-path
/// TEMPLATE, never the raw path (metrics.rs cardinality rules).
fn record_http_metrics(state: &AppState, route: &str, method: &str, status: u16, seconds: f64) {
    state.metrics.inc(
        "munarium_http_requests_total",
        crate::metrics::labels(&[
            ("plane", "rest"),
            ("route", route),
            ("method", method),
            ("status_class", crate::metrics::status_class(status)),
        ]),
    );
    state.metrics.observe(
        "munarium_http_request_duration_seconds",
        crate::metrics::labels(&[("plane", "rest"), ("route", route)]),
        seconds,
    );
}

/// The metrics label and route stand-in for a path that matched no route.
const UNMATCHED_ROUTE: &str = "(unmatched)";

/// The REST capture middleware. Applied to the whole router; only /v1 paths
/// are subject to the uid contract and recorded (meta routes — health,
/// version, docs, openapi, healthai — stay exempt from CAPTURE, but every
/// route including meta is counted in the RED metrics).
pub async fn capture(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let http_method = req.method().to_string();
    // The route TEMPLATE (`/v1/versions/{version_id}/facts`) — bounded
    // cardinality for the metrics labels; unmatched paths (404s) fall back
    // to the literal "(unmatched)" so junk paths cannot mint series.
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| UNMATCHED_ROUTE.to_string());
    let started = Instant::now();
    if !path.starts_with("/v1/") && !path.starts_with("/v1.2/") {
        let response = next.run(req).await;
        record_http_metrics(
            &state,
            &route,
            &http_method,
            response.status().as_u16(),
            started.elapsed().as_secs_f64(),
        );
        return response;
    }

    // Bodyless operations preserve existing admission precedence. A missing
    // length is never evidence that the body is empty.
    let declared = crate::body_budget::declared(req.headers(), req.body());
    let has_body = !http_body::Body::is_end_stream(req.body()) || !matches!(declared, Ok(Some(0)));
    // A bridged or MCP request already holds its whole body in memory.
    let document = http_method == "PUT"
        && route == "/v1/sources"
        && req.extensions().get::<crate::mcp::McpInner>().is_none()
        && req
            .extensions()
            .get::<crate::grpc_api::BridgeAdmission>()
            .is_none()
        && crate::evidence_api::upload::document::threshold(&state).is_some();
    let (limit, body_cap) = if document {
        (
            munarium_limits::Limit::DocumentBytes,
            state.document_limit() as usize,
        )
    } else if path.starts_with("/v1/platform/") {
        (
            munarium_limits::Limit::RequestBytes,
            match route.as_str() {
                "/v1/platform/{tenant}/records" => 16 * 1024 * 1024 + 131072,
                "/v1/platform/{tenant}/activation" => 131072,
                _ => crate::rest::DEFAULT_BODY_LIMIT,
            },
        )
    } else {
        let id = crate::rest::body_limit_for_route(&route);
        (id, id.max() as usize)
    };
    let exchange = matches!(
        crate::body_access::rule(&http_method, &route),
        Some(crate::body_access::Rule::Exchange)
    );
    let mut req = req;
    let early = |r: axum::response::Response| {
        record_http_metrics(
            &state,
            &route,
            &http_method,
            r.status().as_u16(),
            started.elapsed().as_secs_f64(),
        );
        r
    };
    // An in-process dispatch from an admitted MCP tool call (`McpInner`, set
    // only by crate::mcp_tools, never from the wire) already holds its R7
    // slot, and its heavy token when the route is heavy, and is recorded once
    // on the `mcp` plane: it is neither admitted nor recorded again here.
    let mcp_inner = req.extensions().get::<crate::mcp::McpInner>().is_some();
    let bridge = req
        .extensions()
        .get::<crate::grpc_api::BridgeAdmission>()
        .is_some();
    let native_upload = !bridge
        && !mcp_inner
        && http_method == "PUT"
        && route == "/v1/evidence/{evidence_id}/bytes";
    let mut incoming = None;
    let mut platform_tenant = None;
    let count = state.quotas.counting()
        && crate::quotas::counted(&http_method, &route)
        && crate::body_access::rule(&http_method, &route).is_some();
    // A confirmed empty, unmetered request has no frames to stage. Keep
    // its ordinary slot check ahead of query extraction as before.
    if (has_body || count) && route != UNMATCHED_ROUTE {
        use axum::{
            extract::{Path, Query},
            RequestPartsExt,
        };
        let (mut parts, body) = req.into_parts();
        if path.starts_with("/v1/platform/") {
            let tenant = match parts.extract::<Path<String>>().await {
                Ok(Path(tenant)) => tenant,
                Err(e) => return early(e.into_response()),
            };
            if let Err(e) = crate::body_access::platform(
                &state,
                parts.extensions.get(),
                &tenant,
                &route,
                &http_method,
            ) {
                return early(e.into_response());
            }
            platform_tenant = Some(tenant);
        } else if !exchange {
            let uid = match crate::body_access::uid(&state, &parts.headers, "x-munarium-uid") {
                Ok(u) => u,
                Err(e) => return early(e.into_response()),
            };
            if let Err(e) =
                crate::body_access::route(&state, &parts.headers, &uid, &http_method, &route).await
            {
                return early(e.into_response());
            }
            if route == "/v1/evidence/{evidence_id}/bytes" {
                let id = match parts.extract::<Path<String>>().await {
                    Ok(Path(id)) => id,
                    Err(e) => return early(e.into_response()),
                };
                let query =
                    match Query::<crate::evidence_routes::GrantParams>::try_from_uri(&parts.uri) {
                        Ok(Query(q)) => q,
                        Err(e) => return early(e.into_response()),
                    };
                let access = match crate::evidence_api::evidence_access(
                    &state,
                    &parts.headers,
                    &uid,
                )
                .await
                {
                    Ok(a) => a,
                    Err(e) => return early(e.into_response()),
                };
                match crate::evidence_api::preflight_upload(&state, &access, &id, &query.grant)
                    .await
                {
                    Ok(manifest) if native_upload => incoming = Some(manifest),
                    Ok(_) => {}
                    Err(e) => return early(e.into_response()),
                }
            }
        }
        req = axum::extract::Request::from_parts(parts, body);
    }
    let received = match declared {
        Ok(n) => n,
        Err(e) => return early(ApiError::Custom(e).into_response()),
    };
    if let Err(e) = crate::body_budget::check_length(received, limit, body_cap) {
        return early(ApiError::Custom(e).into_response());
    }

    let class = crate::admission::rest_class(&http_method, &route);
    if count && !mcp_inner && !bridge {
        let decision = match platform_tenant {
            Some(tenant) => state.quotas.charge(&tenant, "").await,
            None => crate::quotas::principal(&state, req.headers()).await,
        };
        if let Err(e) = decision {
            return early(e.into_response());
        }
    }
    let _permit = if mcp_inner || bridge {
        None
    } else {
        match state.admission.rest.admit(&state.metrics, class, |need| {
            crate::admission::authorized(&state, crate::rest::bearer(req.headers()), need)
        }) {
            Ok(p) => Some(p),
            Err(error) => {
                let r = ApiError::Custom(error).into_response();
                record_http_metrics(
                    &state,
                    &route,
                    &http_method,
                    r.status().as_u16(),
                    started.elapsed().as_secs_f64(),
                );
                return r;
            }
        }
    };

    // The bridge moves its already charged, contiguous Vec into Body.
    // Its frame reservation lives through the response.
    let read = |body| async {
        if bridge || mcp_inner {
            // MCP arguments have already passed the public MCP input limit.
            // Internal dispatch occurs after the durable invocation record.
            axum::body::to_bytes(body, body_cap).await.map_err(|_| {
                crate::body_budget::too_large(limit.refusal(body_cap as u64, received))
            })
        } else {
            crate::body_budget::collect(
                &state.memory,
                body,
                received,
                limit,
                body_cap,
                state.request_idle,
            )
            .await
        }
    };
    if path.starts_with("/v1/platform/") {
        // mTLS admission supplies identity; signed authority receipts retain attribution.
        // Preserve the normal concurrency ceiling without capturing signed assertions.
        let (parts, body) = req.into_parts();
        let bytes = match read(body).await {
            Ok(bytes) => bytes,
            Err(e) => return early(crate::body_budget::response(e)),
        };
        let _decoded = match state.memory.reserve(bytes.len()) {
            Ok(guard) => guard,
            Err(e) => return early(crate::body_budget::response(e)),
        };
        let req = axum::extract::Request::from_parts(parts, Body::from(bytes));
        let response = next.run(req).await;
        record_http_metrics(
            &state,
            &route,
            &http_method,
            response.status().as_u16(),
            started.elapsed().as_secs_f64(),
        );
        let (mut parts, body) = response.into_parts();
        let room = parts.extensions.remove();
        return axum::response::Response::from_parts(
            parts,
            crate::body_budget::finished(&state.memory, room, body, 0)
                .await
                .into_body(),
        );
    }

    // Attribution sniff (authorization itself stays in the handlers) + the
    // one middleware-owned authz rule: a JWT's sub must match the asserted uid.
    let bearer = crate::rest::bearer(req.headers()).map(String::from);
    let authenticated = state.authenticate_principal(bearer.as_deref());
    let principal = authenticated.as_ref().ok().cloned();
    let uid = match header_uid(req.headers()) {
        Some(u) => u,
        // No header: with a capability JWT present, its `sub` IS the caller's
        // uid — use it so the require_uid=false rollout bridge works on the
        // JWT path (a missing header there is not ambiguous). Otherwise fall
        // back per policy.
        None if exchange => "application-exchange".into(),
        None => match (&principal, authenticated) {
            (Some(Principal::Access(a)), _) => a.uid.clone(),
            // A bearer that FAILED authentication (expired, invalid) with no
            // uid header: the caller's real problem is the credential, and
            // answering `uid-required` (400) would send them to add a header
            // and only then learn the token is dead. Every /v1 handler
            // rejects this case anyway; this just says so first.
            (_, Err(e)) if bearer.is_some() => {
                let r = crate::rest::promote_auth_error(e).into_response();
                record_http_metrics(
                    &state,
                    &route,
                    &http_method,
                    r.status().as_u16(),
                    started.elapsed().as_secs_f64(),
                );
                return r;
            }
            _ if state.config.require_uid => {
                let r = ApiError::Custom(CustomError::uid_required()).into_response();
                record_http_metrics(
                    &state,
                    &route,
                    &http_method,
                    r.status().as_u16(),
                    started.elapsed().as_secs_f64(),
                );
                return r;
            }
            _ => "anonymous".to_string(),
        },
    };
    if let Some(Principal::Access(a)) = &principal {
        if a.uid != uid {
            let r = ApiError::Custom(CustomError::uid_mismatch(&uid, &a.uid)).into_response();
            record_http_metrics(
                &state,
                &route,
                &http_method,
                r.status().as_u16(),
                started.elapsed().as_secs_f64(),
            );
            return r;
        }
    }
    let tenant_id = principal
        .as_ref()
        .map(|p| p.tenant_id().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let token_jti = principal
        .as_ref()
        .and_then(|p| p.token_jti())
        .map(String::from);

    let (mut parts, body) = req.into_parts();
    // A conflicting declaration cannot produce a valid artifact. Reject it
    // before reserving either upload quota or temporary disk space.
    let expected = incoming.as_ref().map(|m| m.bytes_len as u64);
    if let Some((size, declared)) = expected.zip(received).filter(|(a, b)| a != b) {
        let error = CustomError::evidence_hash_mismatch(format!(
            "manifest declares bytes_len {size} but the request declares {declared} bytes (Content-Length or exact body size)"
        ));
        return early(ApiError::Custom(error).into_response());
    }
    let mut upload =
        if count && !bridge && !mcp_inner && crate::quotas::bytes::route(&http_method, &route) {
            // Without a wire length, hold the whole manifest until publication.
            match crate::quotas::bytes::Upload::open(&state, &parts.headers, received.or(expected))
                .await
            {
                Ok(upload) => Some(upload),
                Err(e) => return early(e.into_response()),
            }
        } else {
            None
        };
    // A verified file stays outside the request. Its summary replaces the body.
    let mut file_summary = None;
    let req_bytes = if incoming.is_some() || upload.is_some() || document {
        let collected = match incoming {
            Some(manifest) => {
                crate::evidence_api::upload::receive(&state, body, received, &manifest)
                    .await
                    .map(|received| {
                        parts.extensions.insert(received.marker);
                        file_summary = received.summary;
                        received.body
                    })
            }
            None if document => crate::evidence_api::upload::document::receive(
                &state,
                body,
                received,
                upload.as_mut(),
            )
            .await
            .map(|received| {
                parts.extensions.insert(received.marker);
                file_summary = received.summary;
                received.body
            }),
            None => {
                crate::body_budget::collect_upload(
                    &state.memory,
                    body,
                    received,
                    limit,
                    body_cap,
                    state.request_idle,
                    upload.as_mut(),
                )
                .await
            }
        };
        match collected {
            Ok(bytes) => bytes,
            Err(e) => {
                if let Some(upload) = upload.take() {
                    upload.finish().await;
                }
                return early(e.into_response());
            }
        }
    } else {
        match read(body).await {
            Ok(b) => b,
            Err(e) => return early(crate::body_budget::response(e)),
        }
    };
    // JSON uploads retain the parsed object, a decoded file and the
    // storage copy. A base64 file decodes to at most 3/4 of the body.
    // Raw uploads charge the storage copy in the handler.
    let size = req_bytes.len();
    let extra = match route.as_str() {
        "/v1/sources" | "/v1/evidence/{evidence_id}/bytes" => 0,
        p if p.starts_with("/v1/ingest") || p == "/v1/evidence" => size + 2 * size.div_ceil(4) * 3,
        _ => size,
    };
    let extra = if size <= crate::body_budget::SMALL {
        0
    } else {
        extra
    };
    let _decoded = if mcp_inner {
        state.memory.reply(extra)
    } else {
        match state.memory.reserve(extra) {
            Ok(reservation) => reservation,
            Err(e) => return early(crate::body_budget::response(e)),
        }
    };

    let request_id = new_request_id();
    parts.extensions.insert(RequestId(request_id.clone()));
    parts.extensions.insert(Uid(uid.clone()));
    let req = axum::extract::Request::from_parts(parts, Body::from(req_bytes.clone()));

    // Only the outer transport owns admission. A request already handled
    // by the MCP dispatcher must not pay for a second interaction.
    let read = matches!(http_method.as_str(), "GET" | "HEAD" | "OPTIONS");
    let ticket = if !mcp_inner && state.pg_pool().is_some() {
        // Original downloads still require admission before the first byte.
        let admission = !read || route == crate::original_api::ROUTE;
        let row = InteractionRecord {
            captured: [false; 2],
            tenant_id: tenant_id.clone(),
            uid: uid.clone(),
            session_id: None,
            request_id: request_id.clone(),
            plane: "rest",
            method: format!("{http_method} {path}"),
            route_template: None,
            runbook_ref: None,
            collection_ids: None,
            token_jti: None,
            owner: None,
            request: None,
            response: None,
            status: None,
            latency_ms: 0,
        };
        match interactions::Ticket::begin(&state.interactions_tx, row, admission).await {
            Ok(t) => Some(t),
            Err(e) => {
                if let Some(upload) = upload {
                    upload.finish().await;
                }
                return early(crate::body_budget::response(e));
            }
        }
    } else {
        None
    };
    let durable = ticket.is_some();
    let effect = if read {
        None
    } else {
        ticket.as_ref().and_then(interactions::Ticket::effect)
    };
    let dispatch = async move {
        let _decoded_reservation = _decoded;
        // latency_ms measures from middleware entry (auth sniff + body buffering
        // included) — the caller-observed latency, and the same clock the RED
        // histogram uses.
        let tenant = principal
            .as_ref()
            .and_then(|p| crate::logging::tenant(p.tenant_id()));
        let span = tracing::info_span!("http", %request_id, tenant_id = tenant.as_deref(), method = %http_method, path = %route);
        let call = next.run(req).instrument(span);
        let response = match upload {
            Some(upload) => Some(upload.run(call).await),
            None if read => interactions::client::read(call).await,
            None => Some(call.await),
        };
        let response = if interactions::client::cancelled() {
            axum::http::StatusCode::from_u16(499)
                .unwrap_or(axum::http::StatusCode::REQUEST_TIMEOUT)
                .into_response()
        } else {
            response.unwrap_or_else(|| audit_failure(read))
        };
        let cap = state.config.interaction_body_max;
        let owner = interactions::client::owner(token_jti.as_deref(), &uid);

        // SSE and verified originals are never buffered: a `to_bytes` here would
        // hold every event until the handler finished and hand the client the
        // whole sequence in one burst — which is exactly what happened between
        // the streaming turn route landing and this branch (dev-guide §13
        // entry 16, 2026-08-23). The head goes out now with its request id;
        // the body is wrapped so the interaction row and the RED metrics are
        // recorded at END of stream with the handler's StreamOutcome (real
        // status + attribution) — the gRPC plane's trailer-capture shape.
        if is_event_stream(&response)
            || (route == crate::original_api::ROUTE && response.status().is_success())
        {
            let slot = response.extensions().get::<StreamOutcomeSlot>().cloned();
            let (mut res_parts, res_body) = response.into_parts();
            res_parts.headers.insert(
                "x-munarium-request-id",
                axum::http::HeaderValue::from_str(&request_id)
                    .unwrap_or(axum::http::HeaderValue::from_static("req-invalid")),
            );
            let mut verbatim = false;
            let record = (!mcp_inner).then(|| InteractionRecord {
                tenant_id,
                uid,
                session_id: None,
                request_id,
                plane: "rest",
                method: format!("{http_method} {path}"),
                route_template: route_template(&http_method, &route),
                runbook_ref: None,
                collection_ids: None,
                token_jti,
                owner,
                request: interactions::capture(&req_bytes, cap, &mut verbatim),
                captured: [verbatim, false],
                response: None, // filled at end of stream: streamed marker + byte count
                status: Some(res_parts.status.as_u16() as i32),
                latency_ms: 0, // measured at stream end by the wrapper
            });
            let mut stream = StreamCapture {
                media_type: res_parts
                    .headers
                    .get("content-type")
                    .and_then(|h| h.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
                inner: res_body,
                state: state.clone(),
                record,
                route,
                http_method,
                started,
                slot,
                bytes_len: 0,
                _permit,
            };
            let wrapped = match ticket {
                Some(ticket) if read => {
                    // A status cannot be replaced once the head is sent.
                    // Verified originals already know their selected length.
                    // Keep the permit on the body until the transfer ends.
                    let length = res_parts
                        .headers
                        .get("content-length")
                        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
                    let Some(mut row) = stream.finish() else {
                        return audit_failure(read);
                    };
                    row.response = Some(serde_json::json!({
                        "streamed": true, "content_type": stream.media_type, "bytes_selected": length,
                    }));
                    if !ticket.complete(row).await {
                        return audit_failure(read);
                    }
                    Body::new(stream)
                }
                Some(ticket) => stream.durable(ticket),
                None => Body::new(stream),
            };
            return axum::response::Response::from_parts(res_parts, wrapped);
        }

        let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;

        let meta = response
            .extensions()
            .get::<InteractionMeta>()
            .cloned()
            .unwrap_or_default();
        let (mut res_parts, res_body) = response.into_parts();
        res_parts.headers.insert(
            "x-munarium-request-id",
            axum::http::HeaderValue::from_str(&request_id)
                .unwrap_or(axum::http::HeaderValue::from_static("req-invalid")),
        );

        let (tenant_id, uid, token_jti, owner) =
            match res_parts.extensions.get::<crate::applications::Issuance>() {
                Some(issued) => (
                    issued.tenant.clone(),
                    issued.uid.clone(),
                    Some(issued.jti.clone()),
                    Some(issued.owner.clone()),
                ),
                None => (tenant_id, uid, token_jti, owner),
            };
        let credentials = matches!(
            route.as_str(),
            "/v1/applications" | "/v1/application-tokens" | "/v1/application-grants"
        );
        // These bodies contain tenant-authored text, including on failed requests.
        // Keep attribution, route, outcome and latency without a second content copy.
        let private = matches!(
            route.as_str(),
            "/v1/certified-answers"
                | "/v1/certified-answers/{id}"
                | "/v1/certified-answers/{id}/withdraw"
                | "/v1/answer-feedback"
                | "/v1/vocabulary-proposals"
                | "/v1/reviews"
                | "/v1/reviews/{id}"
        );
        let redact = private || credentials || meta.redact_response;
        // Arm the interaction before the first await after dispatch, so a
        // cancelled response read still records the completed operation.
        let mut verbatim = false;
        let mut audit = CompletedInteraction {
            state: &state,
            record: (!mcp_inner).then(|| InteractionRecord {
                tenant_id,
                uid,
                session_id: meta.session_id,
                request_id,
                plane: "rest",
                method: format!("{http_method} {path}"),
                route_template: route_template(&http_method, &route),
                runbook_ref: meta.runbook_ref,
                collection_ids: meta.collection_ids,
                token_jti,
                owner,
                request: if credentials {
                    None
                } else if private {
                    Some(interactions::redacted())
                } else {
                    file_summary.or_else(|| interactions::capture(&req_bytes, cap, &mut verbatim))
                },
                captured: [verbatim, false],
                response: None,
                status: Some(res_parts.status.as_u16() as i32),
                latency_ms,
            }),
        };

        let room = res_parts.extensions.remove();
        // A tool call holds the memory for its result while it reads this one.
        let covered = if mcp_inner {
            state.mcp.settings.reserved()
        } else {
            0
        };
        let reply = crate::body_budget::finished(&state.memory, room, res_body, covered).await;
        if let Some(record) = &mut audit.record {
            record.response = if res_parts
                .extensions
                .get::<crate::capabilities::OmitReportBody>()
                .is_some()
            {
                None
            } else if redact {
                Some(interactions::redacted())
            } else {
                interactions::reply_json(&reply, cap, &mut record.captured[1])
            };
        }
        record_http_metrics(
            &state,
            &route,
            &http_method,
            res_parts.status.as_u16(),
            started.elapsed().as_secs_f64(),
        );
        if let (Some(ticket), Some(row)) = (ticket, audit.record.take_if(|_| durable)) {
            if !ticket.complete(row).await {
                return audit_failure(read);
            }
        }
        axum::response::Response::from_parts(res_parts, reply.into_body())
    };
    if durable {
        // The task owns admission and capture even after a client disconnect.
        let (client, watcher) = interactions::client::channel();
        let response = tokio::spawn(dispatch_task(watcher.with_effect(effect).scope(dispatch)))
            .await
            .unwrap_or_else(|_| audit_failure(read));
        if is_event_stream(&response) {
            use tokio_stream::StreamExt;
            // Keep the client alive for the lifetime of the returned body.
            response.map(|body| {
                Body::from_stream(body.into_data_stream().map(move |chunk| {
                    let _ = &client;
                    chunk
                }))
            })
        } else {
            response
        }
    } else {
        dispatch.await
    }
}

// Once dispatch has started, a failed commit does not imply that the
// operation failed. Do not invite an automatic retry of a possible effect.
fn audit_failure(read: bool) -> axum::response::Response {
    if read {
        return crate::body_budget::response(interactions::unavailable());
    }
    ApiError::Mesh(munarium_core::KernelError::Storage(
        "audit outcome unknown".into(),
    ))
    .into_response()
}

struct CompletedInteraction<'a> {
    state: &'a AppState,
    record: Option<InteractionRecord>,
}
impl Drop for CompletedInteraction<'_> {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            self.state.interactions_tx.record(record);
        }
    }
}

/// The interaction row's route template: `METHOD /v1/path/{param}` for a
/// matched route, `None` for an unmatched one (the endpoints report then
/// falls back to the literal `method`, as for rows written before 0095).
fn route_template(http_method: &str, route: &str) -> Option<String> {
    (route != UNMATCHED_ROUTE).then(|| format!("{http_method} {route}"))
}

fn is_event_stream(response: &axum::response::Response) -> bool {
    response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
        .unwrap_or(false)
}

/// Pass-through body for streaming REST responses. Frames are forwarded the
/// moment the handler yields them (no buffering, no exact size hint, so
/// hyper uses chunked transfer — a `Content-Length` on a `text/event-stream`
/// response is the tell that buffering crept back). At end of stream —
/// normal completion, transport error, or a peer that vanished, all of
/// which reach `Drop` — the interaction row and the RED metrics are
/// recorded with the real elapsed time, the byte count of what was sent,
/// and, when the handler filled its [`StreamOutcome`] slot, the terminal
/// status and session/runbook attribution the stream actually carried.
struct StreamCapture {
    media_type: String,
    inner: Body,
    state: Arc<AppState>,
    record: Option<InteractionRecord>,
    route: String,
    http_method: String,
    started: Instant,
    slot: Option<StreamOutcomeSlot>,
    bytes_len: usize,
    /// The load-shed permit, held until the STREAM ends rather than until
    /// the response head goes out. The streaming turn is the most expensive
    /// request the server serves — retrieval fan-out, expansion, completion,
    /// corrective retries — and releasing the permit with the head would
    /// leave exactly that work outside `MUNARIUM_MAX_CONCURRENCY`.
    _permit: Option<crate::admission::AdmissionPermit>,
}

impl http_body::Body for StreamCapture {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let poll = std::pin::Pin::new(&mut this.inner).poll_frame(cx);
        if let std::task::Poll::Ready(Some(Ok(frame))) = &poll {
            if let Some(data) = frame.data_ref() {
                this.bytes_len = this.bytes_len.saturating_add(data.len());
            }
        }
        poll
    }

    fn is_end_stream(&self) -> bool {
        http_body::Body::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        // Deliberately the inner hint (unbounded for a stream): never claim
        // an exact length for a body we are forwarding live.
        http_body::Body::size_hint(&self.inner)
    }
}

impl StreamCapture {
    fn finish(&mut self) -> Option<InteractionRecord> {
        let mut record = self.record.take()?;
        record.latency_ms = self.started.elapsed().as_millis().min(i32::MAX as u128) as i32;
        let mut outcome_status: Option<u16> = None;
        if let Some(slot) = &self.slot {
            let outcome = slot.snapshot();
            record.session_id = outcome.meta.session_id;
            record.runbook_ref = outcome.meta.runbook_ref;
            record.collection_ids = outcome.meta.collection_ids;
            outcome_status = outcome.status;
        }
        // The terminal event's status is the final word (a `done` is 200,
        // an `error` carries its problem status); a stream that ended
        // before the handler filled the slot keeps the HTTP status it
        // opened with.
        if let Some(s) = outcome_status {
            record.status = Some(s as i32);
        }
        record.response = Some(serde_json::json!({
            "streamed": true,
            "content_type": self.media_type,
            "bytes_len": self.bytes_len,
        }));
        let status = record.status.unwrap_or(0).max(0) as u16;
        record_http_metrics(
            &self.state,
            &self.route,
            &self.http_method,
            status,
            self.started.elapsed().as_secs_f64(),
        );
        Some(record)
    }

    fn durable(mut self, ticket: interactions::Ticket) -> Body {
        use tokio_stream::StreamExt;
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(1);
        tokio::spawn(async move {
            let sse = self.media_type.starts_with("text/event-stream");
            let mut body = std::mem::replace(&mut self.inner, Body::empty()).into_data_stream();
            let mut last = None;
            let mut failed = false;
            while let Some(frame) = body.next().await {
                let Ok(data) = frame else {
                    failed = true;
                    break;
                };
                self.bytes_len = self.bytes_len.saturating_add(data.len());
                if sse {
                    // Axum sends each Event as one complete frame. Keep progress
                    // live. Only the terminal event waits for the commit.
                    if data.starts_with(b"event: done") || data.starts_with(b"event: error") {
                        last = Some(data);
                        break;
                    }
                    let _ = tx.send(Ok(data)).await;
                } else if let Some(previous) = last.replace(data) {
                    // Hold back the final file frame, including for a caller
                    // that stops reading at Content-Length.
                    if tx.send(Ok(previous)).await.is_err() {
                        failed = true;
                        break;
                    }
                }
            }
            // A transport failure does not erase the handler's known
            // outcome or the HTTP status already sent with the head.
            let Some(row) = self.finish() else { return };
            if !ticket.complete(row).await || failed {
                let _ = tx
                    .send(Err(std::io::Error::other("audit stream outcome unknown")))
                    .await;
            } else if let Some(data) = last {
                let _ = tx.send(Ok(data)).await;
            }
        });
        Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
    }
}

impl Drop for StreamCapture {
    fn drop(&mut self) {
        if let Some(record) = self.finish() {
            self.state.interactions_tx.record(record);
        }
    }
}

// ---------------------------------------------------------------------------
// gRPC plane
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct GrpcCaptureLayer {
    pub state: Arc<AppState>,
}

impl<S> tower::Layer<S> for GrpcCaptureLayer {
    type Service = crate::correlation::Grpc<GrpcCapture<S>>;

    fn layer(&self, inner: S) -> Self::Service {
        crate::correlation::Grpc(GrpcCapture {
            inner,
            state: self.state.clone(),
        })
    }
}

#[derive(Clone)]
pub struct GrpcCapture<S> {
    inner: S,
    state: Arc<AppState>,
}

/// Trailers-only gRPC rejection carrying the same ErrorInfo details as a
/// handler-emitted Status.
fn grpc_reject(custom: CustomError) -> axum::http::Response<tonic::body::BoxBody> {
    custom.to_status().into_http()
}

// Detached dispatch must see the caller's limit notices and any ticket
// held by a gRPC upload crossing the REST bridge.
fn dispatch_task<F: std::future::Future>(
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    use munarium_store_pg::quota;
    let upload = quota::current();
    let future = munarium_store_pg::search_deadline::inherit(future);
    let run = async move {
        match upload {
            Some(id) => quota::UPLOAD.scope(id, future).await,
            None => future.await,
        }
    };
    munarium_providers::request_context::inherit(crate::limit_notice::inherit(run))
}

// ServerApi bridges through REST, including both response streams.
// These are the native read RPCs. Budgeted provider calls, runbook steps
// and new operations take the admission path by default.
fn grpc_read(path: &str) -> bool {
    matches!(
        path,
        "/mmp.v1.AdminService/ListAccessTokens"
            | "/mmp.v1.QueryService/GetHead"
            | "/mmp.v1.QueryService/GetClaim"
            | "/mmp.v1.QueryService/SliceFacts"
            | "/mmp.v1.QueryService/GetLineage"
            | "/mmp.v1.QueryService/ListAnchors"
            | "/mmp.v1.QueryService/ListPromises"
            | "/mmp.v1.QueryService/ComposeContext"
            | "/mmp.v1.QueryService/CounterTotals"
            | "/mmp.v1.QueryService/ListDigests"
            | "/mmp.v1.RetrievalService/GetIndexVersion"
            | "/mmp.v1.RetrievalService/ListCollections"
            | "/mmp.v1.RetrievalService/GetCollection"
            | "/mmp.v1.RunbookService/GetRun"
            | "/mmp.v1.RunbookService/ListRunbooks"
            | "/mmp.v1.RunbookService/GetRunbookInfo"
            | "/mmp.v1.SessionService/GetSession"
    )
}

fn grpc_audit_failure(read: bool) -> tonic::Status {
    if read {
        let mut error = interactions::unavailable();
        error.code = tonic::Code::Unavailable;
        error.to_status()
    } else {
        tonic::Status::internal("audit outcome unknown")
    }
}

impl<S> tower::Service<axum::http::Request<tonic::body::BoxBody>> for GrpcCapture<S>
where
    S: tower::Service<
            axum::http::Request<tonic::body::BoxBody>,
            Response = axum::http::Response<tonic::body::BoxBody>,
        > + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: axum::http::Request<tonic::body::BoxBody>) -> Self::Future {
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let state = self.state.clone();
        let path = req.uri().path().to_string();

        if path.starts_with("/mmp.v1.") && !crate::platform_tls::legacy_rpc_allowed(&state, &req) {
            return Box::pin(async move {
                Ok(grpc_reject(CustomError {
                    slug: "forbidden",
                    status: axum::http::StatusCode::FORBIDDEN,
                    code: tonic::Code::PermissionDenied,
                    title: "platform authority required",
                    detail: "platform profile refuses this peer or legacy operation".into(),
                }))
            });
        }

        // These legacy stubs have no operation or credential. Preserve
        // their unimplemented status without decoding an unused request.
        let stub = match path.as_str() {
            "/mmp.v1.AdminService/CreateTenant" | "/mmp.v1.AdminService/ListTenants" => {
                Some(crate::grpc_platform::TENANT_LIFECYCLE)
            }
            "/mmp.v1.AdminService/Usage" => Some(crate::grpc_platform::TENANT_USAGE),
            _ => None,
        };
        if let Some(reason) = stub {
            return Box::pin(async move { Ok(tonic::Status::unimplemented(reason).into_http()) });
        }
        if !path.starts_with("/mmp.v1.") {
            return Box::pin(crate::grpc_body::counted(state, req, inner));
        }
        let req = crate::grpc_body::timed(req, state.request_idle);
        if let Some((method, template)) = crate::grpc_api::route(&path) {
            return Box::pin(async move {
                let (req, hold, permit) =
                    match crate::grpc_body::bridge(&state, req, method, template).await {
                        Ok(checked) => checked,
                        Err(e) => return Ok(e.into_http()),
                    };
                let response =
                    if state.quotas.counting() && crate::quotas::bytes::route(method, template) {
                        use crate::quotas::wire::{wrap, Payload};
                        let (req, upload) = match wrap(&state, req, Payload::Bridge).await {
                            Ok(pair) => pair,
                            Err(e) => return Ok(e.into_http()),
                        };
                        upload.run(inner.call(req)).await?
                    } else {
                        inner.call(req).await?
                    };
                Ok(response.map(|body| crate::grpc_body::retain(body, hold, permit)))
            });
        }

        let uid = req
            .headers()
            .get("munarium-uid")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let bearer = crate::rest::bearer(req.headers()).map(String::from);

        Box::pin(async move {
            let count = state.quotas.counting() && path != "/mmp.v1.ProviderService/ProviderHealth";
            if count
                || !http_body::Body::is_end_stream(req.body())
                || req.headers().contains_key("content-length")
            {
                if let Err(e) = crate::grpc_body::typed(&state, req.headers(), &path).await {
                    return Ok(e.into_status().into_http());
                }
            }
            if count {
                if let Err(e) = crate::quotas::principal(&state, req.headers()).await {
                    return Ok(e.status().await.into_http());
                }
            }
            let declared = match crate::grpc_body::length(&req) {
                Ok(n) => n,
                Err(e) => return Ok(e.into_http()),
            };
            let class = crate::admission::grpc_class(&path);
            let _permit = match state.admission.grpc.admit(&state.metrics, class, |need| {
                crate::admission::authorized(&state, bearer.as_deref(), need)
            }) {
                Ok(p) => p,
                Err(error) => return Ok(grpc_reject(error)),
            };
            let (req, hold) =
                match crate::grpc_body::guard(&state, req, declared, bytes::Bytes::new()) {
                    Ok(pair) => pair,
                    Err(e) => return Ok(e.into_http()),
                };
            let principal = state.authenticate_principal(bearer.as_deref()).ok();
            let uid = match uid {
                Some(u) => u,
                // Mirror the REST arm: a JWT's sub is the uid when no header
                // is present, so the require_uid=false bridge works on gRPC too.
                None => match &principal {
                    Some(Principal::Access(a)) => a.uid.clone(),
                    _ if state.config.require_uid => {
                        return Ok(grpc_reject(CustomError::uid_required()));
                    }
                    _ => "anonymous".to_string(),
                },
            };
            if let Some(Principal::Access(a)) = &principal {
                if a.uid != uid {
                    return Ok(grpc_reject(CustomError::uid_mismatch(&uid, &a.uid)));
                }
            }
            let tenant_id = principal
                .as_ref()
                .map(|p| p.tenant_id().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let token_jti = principal
                .as_ref()
                .and_then(|p| p.token_jti())
                .map(String::from);

            let request_id = new_request_id();
            let started = Instant::now();
            // Before dispatch, the RPC path may contain arbitrary caller text.
            let tenant = principal
                .as_ref()
                .and_then(|p| crate::logging::tenant(p.tenant_id()));
            // The published descriptor gives us a bounded name before the final
            // status is available. Omit the field for an unknown method.
            let method = crate::audit_export::known_grpc(&path).then_some(path.as_str());
            let span =
                tracing::info_span!("grpc", %request_id, tenant_id = tenant.as_deref(), method);
            use crate::quotas::wire::{wrap, Payload};
            let mode = match path.as_str() {
                "/mmp.v1.IngestService/IngestFiles" => Some(Payload::Files),
                "/mmp.v1.IngestService/PutSource" => Some(Payload::Source),
                _ => None,
            };
            let (req, upload) = if let Some(mode) = mode.filter(|_| count) {
                match wrap(&state, req, mode).await {
                    Ok((req, upload)) => (req, Some(upload)),
                    Err(e) => return Ok(e.into_http()),
                }
            } else {
                (req, None)
            };
            let read = grpc_read(&path);
            let ticket = if state.pg_pool().is_some()
                && method.is_some()
                && path != "/mmp.v1.ProviderService/ProviderHealth"
            {
                let row = InteractionRecord {
                    captured: [false; 2],
                    tenant_id: tenant_id.clone(),
                    uid: uid.clone(),
                    request_id: request_id.clone(),
                    plane: "grpc",
                    method: path.clone(),
                    session_id: None,
                    route_template: None,
                    runbook_ref: None,
                    collection_ids: None,
                    token_jti: None,
                    owner: None,
                    request: None,
                    response: None,
                    status: None,
                    latency_ms: 0,
                };
                match interactions::Ticket::begin(&state.interactions_tx, row, !read).await {
                    Ok(ticket) => Some(ticket),
                    Err(e) => {
                        if let Some(upload) = upload {
                            upload.finish().await;
                        }
                        return Ok(grpc_reject(e));
                    }
                }
            } else {
                None
            };
            let durable = ticket.is_some();
            let effect = if read {
                None
            } else {
                ticket.as_ref().and_then(interactions::Ticket::effect)
            };
            let dispatch = async move {
                let _admission = _permit;
                let call = inner.call(req).instrument(span);
                let response = match upload {
                    Some(upload) => Some(upload.run(call).await?),
                    None if read => interactions::client::read(call).await.transpose()?,
                    None => Some(call.await?),
                };
                let response = if interactions::client::cancelled() {
                    tonic::Status::cancelled("client disconnected").into_http()
                } else {
                    response
                        .unwrap_or_else(|| tonic::Status::internal("missing response").into_http())
                };
                // Session/runbook attribution rides the response extensions —
                // the same channel the REST handlers use (the gRPC session
                // twins insert an InteractionMeta; everything else defaults).
                let meta = response
                    .extensions()
                    .get::<InteractionMeta>()
                    .cloned()
                    .unwrap_or_default();

                // Trailers-only errors surface grpc-status in the response
                // HEADERS; a successful unary call carries status 0 in the
                // TRAILERS, which only arrive at end-of-stream. Since
                // 2026-08-18 the body wrapper below awaits them, so the
                // interaction row records the REAL final status (through
                // v0.1.2 this layer recorded NULL for every completed stream —
                // the documented caveat, now retired).
                let header_status = response
                    .headers()
                    .get("grpc-status")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i32>().ok());

                let owner = interactions::client::owner(token_jti.as_deref(), &uid);
                let record = InteractionRecord {
                    captured: [false; 2],
                    tenant_id,
                    uid,
                    session_id: meta.session_id,
                    request_id,
                    plane: "grpc",
                    method: path.clone(),
                    route_template: None,
                    runbook_ref: meta.runbook_ref,
                    collection_ids: meta.collection_ids,
                    token_jti,
                    owner,
                    request: meta
                        .filter
                        .map(|filter| serde_json::json!({"filter":filter})),
                    response: None,
                    status: header_status,
                    latency_ms: 0, // measured at stream end by the wrapper
                };
                let (mut parts, inner) = response.into_parts();
                let capture = GrpcStatusCapture {
                    room: parts.extensions.remove(),
                    inner,
                    state,
                    record: Some(record),
                    route: path,
                    started,
                    trailer_status: None,
                    _hold: hold,
                };
                let body = match ticket {
                    Some(ticket) => match capture.committed(ticket, read).await {
                        Ok(body) => body,
                        Err(error) => return Ok(error.into_http()),
                    },
                    None => tonic::body::BoxBody::new(capture),
                };
                Ok(axum::http::Response::from_parts(parts, body))
            };
            if durable {
                let (_client, watcher) = interactions::client::channel();
                tokio::spawn(dispatch_task(watcher.with_effect(effect).scope(dispatch)))
                    .await
                    .unwrap_or_else(|_| Ok(grpc_audit_failure(read).into_http()))
            } else {
                dispatch.await
            }
        })
    }
}

/// Awaits the response stream to its end so the interaction row and the RED
/// metrics carry the REAL final gRPC status: trailers-only errors already
/// sat in the headers, but a success's `grpc-status: 0` rides the trailers.
/// Durable capture drains the unary body before delivery. Drop covers
/// legacy calls, including clients that leave before the trailers.
struct GrpcStatusCapture {
    _hold: crate::grpc_body::Hold,
    /// Reserved for the reply before it was encoded.
    room: Option<crate::body_budget::Room>,
    inner: tonic::body::BoxBody,
    state: Arc<AppState>,
    record: Option<InteractionRecord>,
    route: String,
    started: Instant,
    trailer_status: Option<i32>,
}

impl http_body::Body for GrpcStatusCapture {
    type Data = bytes::Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let poll = std::pin::Pin::new(&mut this.inner).poll_frame(cx);
        if let std::task::Poll::Ready(Some(Ok(frame))) = &poll {
            if let Some(trailers) = frame.trailers_ref() {
                this.trailer_status = trailers
                    .get("grpc-status")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i32>().ok())
                    // An absent grpc-status trailer on a completed stream
                    // means OK per the wire contract.
                    .or(Some(0));
            }
        }
        poll.map(|frame| {
            frame.map(|result| {
                result.map(|frame| {
                    frame.map_data(|bytes| {
                        crate::body_budget::delivered(&this.state.memory, this.room.take(), bytes)
                    })
                })
            })
        })
    }

    // Both MUST delegate: a trailers-only error response (grpc-status in
    // the HEADERS, empty body) relies on is_end_stream() to get the
    // END_STREAM flag onto the headers frame. The default (false) made h2
    // close the stream without trailers, breaking EVERY error response —
    // caught live by the 2026-08-18 grpcurl probe.
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

impl GrpcStatusCapture {
    // Native methods have unary responses, including client-streaming
    // uploads. Keep the charged frames and trailers until the commit.
    async fn committed(
        mut self,
        ticket: interactions::Ticket,
        read: bool,
    ) -> Result<tonic::body::BoxBody, tonic::Status> {
        use http_body_util::BodyExt;
        let mut frames = Vec::new();
        while let Some(frame) = self.frame().await {
            match frame {
                Ok(frame) => frames.push(Ok(frame)),
                Err(status) => {
                    self.trailer_status = Some(status.code() as i32);
                    frames.push(Err(status));
                    break;
                }
            }
        }
        if let Some(row) = self.finish() {
            if !ticket.complete(row).await {
                return Err(grpc_audit_failure(read));
            }
        }
        if frames.is_empty() {
            return Ok(tonic::body::empty_body());
        }
        Ok(tonic::body::BoxBody::new(http_body_util::StreamBody::new(
            tokio_stream::iter(frames),
        )))
    }

    fn finish(&mut self) -> Option<InteractionRecord> {
        let mut record = self.record.take()?;
        record.latency_ms = self.started.elapsed().as_millis().min(i32::MAX as u128) as i32;
        // Trailer status wins (it is the final word); header status covers
        // trailers-only rejections; a stream dropped before its trailers
        // keeps NULL, which now genuinely means "never completed".
        record.status = self.trailer_status.or(record.status);
        let class = match record.status {
            Some(0) => "ok",
            Some(_) => "error",
            None => "incomplete",
        };
        // UNIMPLEMENTED (12) is tonic's answer for a method that does not
        // exist. The path was minted by the caller — any `/mmp.v1.*` string
        // reaches this layer, authenticated or not — so it is labelled the
        // way the REST arm labels a 404 rather than becoming a metrics series
        // and an interaction row per junk path. (The metrics maps are never
        // pruned; a scanner would grow them without bound.)
        let unmatched = record.status == Some(tonic::Code::Unimplemented as i32);
        let route = if unmatched {
            UNMATCHED_ROUTE
        } else {
            self.route.as_str()
        };
        self.state.metrics.inc(
            "munarium_http_requests_total",
            crate::metrics::labels(&[
                ("plane", "grpc"),
                ("route", route),
                ("method", "rpc"),
                ("status_class", class),
            ]),
        );
        self.state.metrics.observe(
            "munarium_http_request_duration_seconds",
            crate::metrics::labels(&[("plane", "grpc"), ("route", route)]),
            record.latency_ms as f64 / 1e3,
        );
        (!unmatched || crate::audit_export::known_grpc(&self.route)).then_some(record)
    }
}

impl Drop for GrpcStatusCapture {
    fn drop(&mut self) {
        if let Some(row) = self.finish() {
            self.state.interactions_tx.record(row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_stream_outcome_preserves_attribution_and_accepts_terminal_failure() {
        let slot = new_stream_outcome_slot();
        let poisoned = slot.clone();
        assert!(std::thread::spawn(move || {
            let _guard = poisoned.0.lock().unwrap();
            panic!("fixture bookkeeping panic");
        })
        .join()
        .is_err());
        assert_eq!(slot.snapshot().status, None);
        slot.publish(StreamOutcome {
            meta: InteractionMeta {
                session_id: Some("fictional-session".into()),
                ..Default::default()
            },
            status: Some(403),
        });
        assert_eq!(slot.snapshot().status, Some(403));
        assert_eq!(
            slot.snapshot().meta.session_id.as_deref(),
            Some("fictional-session")
        );
    }
    use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StoreKind};
    use axum::response::sse::{Event, Sse};
    use axum::routing::get;
    use axum::Router;
    use std::time::Duration;
    use tokio_stream::StreamExt;
    use tower::ServiceExt;

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn audit_bodies_unrepresentable_in_jsonb() {
        let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        let app = Router::new()
            .route(
                "/v1/sessions/{id}/turns",
                axum::routing::post(|body: bytes::Bytes| async move { body }),
            )
            .layer(axum::middleware::from_fn_with_state(state.clone(), capture));
        let bodies: [&'static [u8]; 3] = [
            br#"{"text":"before"}"#,
            br#"{"text":["a\u0000b"]}"#,
            br#"{"text":"\\u0000"}"#,
        ];
        let send = |body| {
            app.clone().oneshot(
                axum::http::Request::post("/v1/sessions/check/turns")
                    .header("x-munarium-uid", "capture-test")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
        };
        let (a, b, c) = tokio::join!(send(bodies[0]), send(bodies[1]), send(bodies[2]));
        for (i, result) in [a, b, c].into_iter().enumerate() {
            let reply = result.unwrap();
            assert_eq!(reply.status(), 200);
            let id = reply.headers()["x-munarium-request-id"]
                .to_str()
                .unwrap()
                .to_owned();
            let bytes = axum::body::to_bytes(reply.into_body(), 1024).await.unwrap();
            assert_eq!(bytes.as_ref(), bodies[i]);
            let (request, response): (serde_json::Value,serde_json::Value) = sqlx::query_as(
                "SELECT request,response FROM interactions WHERE uid='capture-test' AND request_id=$1 AND status=200",
            ).bind(id).fetch_one(state.pg_pool().unwrap()).await.unwrap();
            let expected = if i == 1 {
                serde_json::json!({"sha256": crate::state::request_hash(bodies[i]), "bytes_len":bodies[i].len()})
            } else {
                serde_json::from_slice(bodies[i]).unwrap()
            };
            assert_eq!(request, expected);
            assert_eq!(response, expected);
        }
        let key = br#"{"\u0000":1}"#;
        assert_eq!(
            interactions::body_json(key, 1024).unwrap()["sha256"],
            crate::state::request_hash(key)
        );
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn rest_commits_audit_before_reply_and_admits_before_effect() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        let pool = state.pg_pool().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let read_db = pool.clone();
        let write_db = pool.clone();
        let read = move || async move {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM interaction_admissions")
                .fetch_one(&read_db)
                .await
                .unwrap();
            assert_eq!(n, 0);
            "read"
        };
        let effect = move || async move {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit_interactions
                 WHERE status IS NULL AND method='POST /v1/audit-check' AND uid='audit-reader'",
            )
            .fetch_one(&write_db)
            .await
            .unwrap();
            assert_eq!(n, 1);
            observed.fetch_add(1, Ordering::Relaxed);
            "effect"
        };
        let app = Router::new()
            .route("/v1/audit-check", get(read).post(effect))
            .layer(axum::middleware::from_fn_with_state(state.clone(), capture));
        let send = |method: &str| {
            app.clone().oneshot(
                axum::http::Request::builder()
                    .method(method)
                    .uri("/v1/audit-check")
                    .header("x-munarium-uid", "audit-reader")
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        for (method, expected) in [("GET", 1_i64), ("POST", 2_i64)] {
            let response = send(method).await.unwrap();
            assert_eq!(response.status(), 200);
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM interactions WHERE uid='audit-reader' AND status=200",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(n, expected);
        }
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM interaction_admissions")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
        // Disconnect before the terminal event. The task that owns the
        // reservation must still consume it and commit the real status.
        let gate = Arc::new(tokio::sync::Notify::new());
        let rx = gate.clone();
        let stream = move || async move {
            let slot = new_stream_outcome_slot();
            let outcome = slot.clone();
            let (events, stream) = tokio::sync::mpsc::channel(1);
            tokio::spawn(async move {
                rx.notified().await;
                outcome.publish(StreamOutcome {
                    status: Some(403),
                    ..Default::default()
                });
                let _ = events
                    .send(Ok::<_, std::convert::Infallible>(
                        Event::default().event("error").data("end"),
                    ))
                    .await;
            });
            let mut response =
                Sse::new(tokio_stream::wrappers::ReceiverStream::new(stream)).into_response();
            response.extensions_mut().insert(slot);
            response
        };
        let response = Router::new()
            .route("/v1/stream-check", axum::routing::post(stream))
            .layer(axum::middleware::from_fn_with_state(state.clone(), capture))
            .oneshot(
                axum::http::Request::post("/v1/stream-check")
                    .header("x-munarium-uid", "audit-reader")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        drop(response);
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let found: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM interactions WHERE uid='audit-reader'
                     AND method='POST /v1/stream-check' AND status=403)",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                if found {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let memory = &state.audit_memory;
        let _full = memory
            .reserve_exact((memory.limit - memory.current.load(Ordering::Relaxed)) as usize)
            .unwrap();
        let refusal = send("POST").await.unwrap();
        assert_eq!(refusal.status(), 503);
        assert_eq!(refusal.headers()["retry-after"], "1");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop(_full);

        // Lose the writer after admission. Retrying could duplicate the effect.
        let handler = state.clone();
        let response = Router::new()
            .route(
                "/v1/audit-check",
                axum::routing::post(move || async move {
                    handler.interactions_tx.flush().await;
                    "effect"
                }),
            )
            .layer(axum::middleware::from_fn_with_state(state.clone(), capture))
            .oneshot(
                axum::http::Request::post("/v1/audit-check")
                    .header("x-munarium-uid", "audit-reader")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 500);
        assert!(!response.headers().contains_key("retry-after"));
        let unknown: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_interactions WHERE uid='audit-reader' AND status IS NULL",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(unknown, 1);
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn grpc_audit_commits_before_unary_delivery() {
        use http_body_util::BodyExt;
        let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        let pool = state.pg_pool().unwrap();
        let db = pool.clone();
        let svc = tower::service_fn(move |_: axum::http::Request<tonic::body::BoxBody>| {
            let db = db.clone();
            async move {
                let n: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM interaction_admissions
                    WHERE uid='rpc-audit' AND plane='grpc'",
                )
                .fetch_one(&db)
                .await
                .unwrap();
                assert_eq!(n, 1);
                crate::limit_notice::search_top_k(Some(0));
                let mut trailers = axum::http::HeaderMap::new();
                trailers.insert("grpc-status", "0".parse().unwrap());
                let frames = tokio_stream::iter([
                    Ok(http_body::Frame::data(bytes::Bytes::from_static(b"answer"))),
                    Ok(http_body::Frame::trailers(trailers)),
                ]);
                let body = tonic::body::BoxBody::new(http_body_util::StreamBody::new(frames));
                Ok::<_, std::convert::Infallible>(axum::http::Response::new(body))
            }
        });
        let layer = GrpcCaptureLayer {
            state: state.clone(),
        };
        let invoke = || {
            tower::Layer::layer(&layer, svc.clone()).oneshot(
                axum::http::Request::post("/mmp.v1.CommandService/CreateVersion")
                    .header("munarium-uid", "rpc-audit")
                    .header("content-type", "application/grpc")
                    .body(tonic::body::empty_body())
                    .unwrap(),
            )
        };
        let response = invoke().await.unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM interactions WHERE plane='grpc'
            AND uid='rpc-audit' AND status=0",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(n, 1);
        assert!(response.headers().contains_key(crate::limit_notice::HEADER));
        let data = response.into_body().collect().await.unwrap();
        assert_eq!(data.trailers().unwrap()["grpc-status"], "0");
        assert_eq!(&data.to_bytes()[..], b"answer");
        let budget = &state.audit_memory;
        let _busy = budget
            .reserve_exact(
                (budget.limit - budget.current.load(std::sync::atomic::Ordering::Relaxed)) as usize,
            )
            .unwrap();
        let refusal = invoke().await.unwrap();
        assert_eq!(refusal.headers()["grpc-status"], "8");
        drop(_busy);
        let handler = state.clone();
        let read = tower::service_fn(move |_: axum::http::Request<tonic::body::BoxBody>| {
            let state = handler.clone();
            async move {
                state.interactions_tx.flush().await;
                Ok::<_, std::convert::Infallible>(axum::http::Response::new(
                    tonic::body::empty_body(),
                ))
            }
        });
        let response = tower::Layer::layer(&layer, read)
            .oneshot(
                axum::http::Request::post("/mmp.v1.QueryService/GetHead")
                    .header("munarium-uid", "rpc-audit")
                    .header("content-type", "application/grpc")
                    .body(tonic::body::empty_body())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()["grpc-status"], "14");
    }

    fn test_config() -> Config {
        Config {
            http_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            ops_addr: "127.0.0.1:0".into(),
            store: StoreKind::Memory,
            database_url: None,
            platform: None,
            auth: AuthMode::Disabled,
            shutdown_grace_secs: 1,
            token_keys: Default::default(),
            token_secret: None,
            token_ttl_secs: 3600,
            require_uid: false,
            interaction_body_max: 32768,
            token_revocation_check: false,
            matrix_base_url: None,
            matrix_management: Default::default(),
            matrix_admin_url: None,
            outbound: munarium_providers::outbound::OutboundPolicy::required(),
            max_concurrency: 4,
            db_max_conns: 2,
            idempotency_ttl_secs: 86_400,
            replica_count: 1,
            registry_ttl_secs: 15,
            session_idle_ttl_secs: 0,
            evidence_purge_interval_secs: 0,
            managed_provider_diagnostics: false,
            max_tokens: munarium_api_types::MaxTokensBudgets::default(),
            instance_id: "test-instance".into(),
            source_store: SourceStoreConfig::Mem,
            doc_intel: DocIntelConfig::None,
        }
    }

    /// Regression for dev-guide §13 entry 16 (2026-08-23): a `text/event-stream`
    /// response must reach the client frame by frame. The handler sends one
    /// event, then WAITS for the test to acknowledge it before sending the
    /// second and ending the stream. A middleware that buffers the body can
    /// never deliver the first frame (the handler is waiting on us), so the
    /// regression fails by timeout rather than by timing luck.
    #[tokio::test]
    async fn event_stream_passes_through_unbuffered() {
        let state = AppState::new(test_config()).await.expect("state");
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate_h = gate.clone();
        let handler = move || {
            let gate = gate_h.clone();
            async move {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<
                    Result<Event, std::convert::Infallible>,
                >();
                tokio::spawn(async move {
                    let _ = tx.send(Ok(Event::default().event("progress").data("first")));
                    gate.notified().await;
                    let _ = tx.send(Ok(Event::default().event("done").data("last")));
                });
                Sse::new(tokio_stream::wrappers::UnboundedReceiverStream::new(rx))
            }
        };
        let app = Router::new()
            .route("/v1/stream-test", get(handler))
            .layer(axum::middleware::from_fn_with_state(state.clone(), capture));

        // The head must come back while the handler is still parked on the
        // gate: a buffering middleware awaits the whole body first and this
        // oneshot never returns, so the timeout is the failure path.
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            app.oneshot(
                axum::http::Request::get("/v1/stream-test")
                    .header("x-munarium-uid", "tester")
                    .body(Body::empty())
                    .unwrap(),
            ),
        )
        .await
        .expect(
            "response head must arrive before the stream ends — the middleware buffered the stream",
        )
        .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(
            resp.headers().get("x-munarium-request-id").is_some(),
            "the request id rides the stream head like every other response"
        );
        assert!(
            http_body::Body::size_hint(resp.body()).exact().is_none(),
            "a streamed body must not advertise an exact length — that is the \
             Content-Length tell of a buffered stream"
        );

        let mut data = resp.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(5), data.next())
            .await
            .expect("first frame must arrive BEFORE the handler finishes — the middleware buffered the stream")
            .expect("stream ended before its first frame")
            .expect("body error");
        assert!(
            String::from_utf8_lossy(&first).contains("event: progress"),
            "first frame was {:?}",
            String::from_utf8_lossy(&first)
        );

        // Release the handler; the rest of the stream must follow and end.
        gate.notify_one();
        let mut rest = Vec::new();
        while let Some(chunk) = data.next().await {
            rest.extend_from_slice(&chunk.expect("body error"));
        }
        assert!(String::from_utf8_lossy(&rest).contains("event: done"));
    }

    /// The real route through the real router: the turn stream on a memory
    /// store opens (200, text/event-stream, no exact length), carries its
    /// refusal as the terminal `error` event, and — once the body is drained
    /// — the capture wrapper has recorded the outcome the handler's
    /// StreamOutcome slot reported (4xx), not the 200 the stream opened with.
    #[tokio::test]
    async fn turn_stream_route_streams_and_records_terminal_status() {
        let state = AppState::new(test_config()).await.expect("state");
        let app = crate::rest::router(state.clone());
        let resp = app
            .oneshot(
                axum::http::Request::post("/v1/sessions/ses-0000/turns/stream")
                    .header("x-munarium-uid", "tester")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"query":"x"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let ct = resp
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(ct.starts_with("text/event-stream"), "content-type was {ct}");
        assert!(http_body::Body::size_hint(resp.body()).exact().is_none());

        let mut data = resp.into_body().into_data_stream();
        let mut body = Vec::new();
        while let Some(chunk) = data.next().await {
            body.extend_from_slice(&chunk.expect("body error"));
        }
        drop(data); // end of stream → the wrapper records the interaction + metrics
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("event: error"), "body was {text}");
        assert!(
            text.contains("requires the postgres store"),
            "the refusal rides the terminal event: {text}"
        );

        let rendered = crate::metrics::render(&state);
        assert!(
            rendered.contains(
                r#"route="/v1/sessions/{id}/turns/stream",method="POST",status_class="4xx""#
            ),
            "the recorded outcome must be the terminal event's status, not the 200 \
             the stream opened with; metrics were:\n{rendered}"
        );
    }

    /// S-03 (F2): the capture middleware records the matched route template
    /// beside the literal request line, and none for an unmatched path. Runs
    /// on the memory store through the test tap on the record queue.
    #[tokio::test]
    async fn interaction_rows_carry_the_route_template_and_the_literal_method() {
        let state = AppState::new(test_config()).await.expect("state");
        let uid = "s03-route-template-tester";
        for path in [
            "/v1/sessions/ses-s03-a",
            "/v1/sessions/ses-s03-b",
            "/v1/no-such-route/x",
        ] {
            crate::rest::router(state.clone())
                .oneshot(
                    axum::http::Request::get(path)
                        .header("x-munarium-uid", uid)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
        }
        // `record` runs before the response is returned, so the tap is full.
        let got: Vec<(String, Option<String>)> = crate::interactions::TEST_TAP
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, _, _)| u == uid)
            .map(|(_, m, t)| (m.clone(), t.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "GET /v1/sessions/ses-s03-a".to_string(),
                    Some("GET /v1/sessions/{id}".to_string())
                ),
                (
                    "GET /v1/sessions/ses-s03-b".to_string(),
                    Some("GET /v1/sessions/{id}".to_string())
                ),
                ("GET /v1/no-such-route/x".to_string(), None),
            ]
        );
    }
}
