// SPDX-License-Identifier: Apache-2.0
//! Tonic reserves the length in the five-byte gRPC frame header. Check it
//! before forwarding the header, including when split across HTTP/2 frames.
use crate::{
    body_access,
    body_budget::{self, Reservation},
    error::ApiError,
    grpc_api, rest,
    state::AppState,
};
use axum::http::{header, HeaderMap, Request};
use bytes::Bytes;
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::{sleep, Sleep};
use tonic::{body::BoxBody, Status};

pub type Hold = Arc<Mutex<Reservation>>;

pub fn limit(path: &str) -> usize {
    if path.starts_with("/munarium.search.v1.") {
        return crate::search_servers::REQUEST_BYTES;
    }
    if !path.starts_with("/mmp.v1.") {
        return body_budget::PUBLIC;
    }
    if let Some((_, route)) = grpc_api::route(path) {
        if !route.starts_with("/v1")
            || matches!(route, "/v1/application-tokens" | "/v1/application-grants")
        {
            return body_budget::PUBLIC;
        }
        let cap = match route {
            "/v1/platform/{tenant}/records" => 16 * 1024 * 1024 + 131072,
            "/v1/platform/{tenant}/activation" => 131072,
            _ => rest::body_limit_for_route(route).max() as usize,
        };
        cap + 65536
    } else if path.starts_with("/mmp.v1.IngestService/") {
        rest::MAX_SOURCE_BYTES
    } else {
        4 * 1024 * 1024
    }
}

fn oversize(len: u64, limit: usize, bridge: bool) -> Status {
    if bridge
        && limit > body_budget::PUBLIC
        && len <= (rest::MAX_SOURCE_BYTES + body_budget::PUBLIC) as u64
    {
        let cap = limit.saturating_sub(body_budget::PUBLIC);
        let id = if cap as u64 == munarium_limits::Limit::SealRequest.max() {
            munarium_limits::Limit::SealRequest
        } else {
            munarium_limits::Limit::RequestBytes
        };
        let error = body_budget::too_large(id.refusal(cap as u64, None));
        return grpc_api::refusal(error.into());
    }
    Status::out_of_range(format!(
        "Error, decoded message length too large: found {len} bytes, the limit is: {limit} bytes"
    ))
}

fn streaming(path: &str) -> bool {
    path == "/mmp.v1.IngestService/PutSource" || path.starts_with("/grpc.reflection.")
}

pub fn length(req: &Request<BoxBody>) -> Result<Option<u64>, Status> {
    let n = match req.headers().get(header::CONTENT_LENGTH) {
        None => req.body().size_hint().exact(),
        Some(s) => Some(
            s.to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| Status::invalid_argument("invalid Content-Length"))?,
        ),
    };
    let path = req.uri().path();
    let cap = limit(path);
    if let Some(n) = n {
        if !streaming(path) && n > cap as u64 + 5 {
            return Err(oversize(n - 5, cap, grpc_api::route(path).is_some()));
        }
    }
    Ok(n)
}

pub async fn typed(state: &Arc<AppState>, headers: &HeaderMap, path: &str) -> Result<(), ApiError> {
    let uid = body_access::uid(state, headers, "munarium-uid")?;
    let method = path.rsplit('/').next().unwrap_or("");
    match method {
        "IngestFiles" => {
            rest::data_plane_access(state, headers, &uid, munarium_access::SCOPE_INGEST).await?;
        }
        "CreateSession" | "Turn" => {
            rest::data_plane_access(state, headers, &uid, munarium_access::SCOPE_QUERY).await?;
        }
        "HybridSearch" => {
            // Native requests can carry the same collection filter as REST.
            body_access::route(state, headers, &uid, "POST", "/v1/search").await?;
        }
        "GetSession" | "CloseSession" => {
            body_access::route(
                state,
                headers,
                &uid,
                if method == "GetSession" {
                    "GET"
                } else {
                    "POST"
                },
                if method == "GetSession" {
                    "/v1/sessions/{id}"
                } else {
                    "/v1/sessions/{id}/close"
                },
            )
            .await?
        }
        _ => {
            let ctx = rest::auth_ctx(state, headers)?;
            match method {
                "IssueAccessToken" | "ListAccessTokens" | "RevokeAccessToken" => {
                    ctx.require_mgmt()?
                }
                "ProviderHealth" if state.config.managed_provider_diagnostics => {
                    ctx.require_mgmt()?
                }
                "PutSource"
                | "RecordIngest"
                | "CreateCollection"
                | "ApplyShape"
                | "ApplyRunbook"
                | "RunRunbook"
                | "ApproveStep"
                | "ValidateRunbook"
                | "RequestRemoval"
                | "ConfirmRemoval"
                | "ApplyProviderConfig"
                | "Complete"
                | "Embed" => ctx.require_rw()?,
                _ if path.starts_with("/mmp.v1.CommandService/") => ctx.require_rw()?,
                _ => (),
            }
        }
    }
    Ok(())
}

pub fn guard(
    state: &AppState,
    req: Request<BoxBody>,
    declared: Option<u64>,
    prefix: Bytes,
) -> Result<(Request<BoxBody>, Hold), Status> {
    let path = req.uri().path();
    let bridge = grpc_api::route(path).is_some();
    let cap = limit(path);
    let stream = streaming(path);
    let bytes = declared.unwrap_or(0).saturating_sub(5).min(cap as u64) as usize;
    let refusal = |e: crate::error::CustomError| {
        if bridge {
            grpc_api::refusal(e.into())
        } else {
            e.to_status()
        }
    };
    // Tonic's receive buffer and prost's owned fields can coexist. Drop the
    // wire reservation with the decoder. Keep the decoded one for the RPC.
    let bytes = charge_size(bridge, bytes);
    let wire = state.memory.reserve(bytes).map_err(refusal)?;
    let charge = state.memory.reserve(bytes).map_err(refusal)?;
    let hold = Arc::new(Mutex::new(charge));
    let req = req.map(|body| {
        BoxBody::new(Checked {
            body,
            prefix,
            wire,
            hold: hold.clone(),
            bridge,
            cap,
            stream,
            declared,
            total: 0,
            header: [0; 5],
            used: 0,
            remaining: 0,
            messages: 0,
        })
    });
    Ok((req, hold))
}

fn charge_size(bridge: bool, bytes: usize) -> usize {
    // An ordinary body plus the bounded path/query envelope stays protected.
    if bridge && bytes <= body_budget::SMALL + body_budget::PUBLIC {
        0
    } else {
        bytes
    }
}

struct Checked {
    body: BoxBody,
    wire: Reservation,
    prefix: Bytes,
    hold: Hold,
    bridge: bool,
    cap: usize,
    stream: bool,
    declared: Option<u64>,
    total: u64,
    header: [u8; 5],
    used: usize,
    remaining: usize,
    messages: usize,
}
impl Checked {
    fn inspect(&mut self, mut data: &[u8]) -> Result<(), Status> {
        self.total = self.total.saturating_add(data.len() as u64);
        if self.declared.is_some_and(|n| self.total > n) {
            return Err(Status::invalid_argument(
                "body length differs from Content-Length",
            ));
        }
        while !data.is_empty() {
            if self.remaining > 0 {
                let n = data.len().min(self.remaining);
                self.remaining -= n;
                data = &data[n..];
                continue;
            }
            let n = data.len().min(5 - self.used);
            self.header[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used == 5 {
                self.used = 0;
                self.messages += 1;
                if !self.stream && self.messages > 1 {
                    return Err(Status::invalid_argument("expected one unary message"));
                }
                let [_, a, b, c, d] = self.header;
                let len = u32::from_be_bytes([a, b, c, d]) as usize;
                if len > self.cap {
                    return Err(oversize(len as u64, self.cap, self.bridge));
                }
                let offset = self.total - data.len() as u64;
                if self.declared.is_some_and(|n| offset + len as u64 > n) {
                    return Err(Status::invalid_argument("frame exceeds Content-Length"));
                }
                let size = charge_size(self.bridge, len);
                self.wire.grow_to(size).map_err(|e| {
                    if self.bridge {
                        grpc_api::refusal(e.into())
                    } else {
                        e.to_status()
                    }
                })?;
                self.hold
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .grow_to(size)
                    .map_err(|e| {
                        if self.bridge {
                            grpc_api::refusal(e.into())
                        } else {
                            e.to_status()
                        }
                    })?;
                self.remaining = len;
            }
        }
        Ok(())
    }
}
impl Body for Checked {
    type Data = Bytes;
    type Error = Status;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let frame = if !self.prefix.is_empty() {
            Frame::data(std::mem::take(&mut self.prefix))
        } else {
            match std::task::ready!(Pin::new(&mut self.body).poll_frame(cx)) {
                Some(Ok(frame)) => frame,
                None if self.declared.is_some_and(|n| n != self.total) => {
                    return Poll::Ready(Some(Err(Status::invalid_argument(
                        "body length differs from Content-Length",
                    ))))
                }
                other => return Poll::Ready(other),
            }
        };
        if let Some(data) = frame.data_ref() {
            if let Err(e) = self.inspect(data) {
                return Poll::Ready(Some(Err(e)));
            }
        }
        Poll::Ready(Some(Ok(frame)))
    }
}

/// Ends a call whose body stops arriving, before anything reads from it.
/// A reflection stream holds no slot and may stay open between questions.
pub fn timed(req: Request<BoxBody>, idle: Duration) -> Request<BoxBody> {
    let path = req.uri().path();
    if path.starts_with("/grpc.reflection.") {
        return req;
    }
    let bridge = grpc_api::route(path).is_some();
    req.map(|body| {
        BoxBody::new(Timed {
            body,
            bridge,
            idle,
            wait: None,
        })
    })
}

struct Timed {
    body: BoxBody,
    bridge: bool,
    idle: Duration,
    /// Runs while a reader waits for data, not while the call works.
    wait: Option<Pin<Box<Sleep>>>,
}
impl Timed {
    fn stopped(&mut self, cx: &mut Context<'_>) -> Poll<Status> {
        let (idle, bridge) = (self.idle, self.bridge);
        let wait = self.wait.get_or_insert_with(|| Box::pin(sleep(idle)));
        wait.as_mut().poll(cx).map(|()| {
            let limit = munarium_limits::Limit::RequestIdle;
            let error = body_budget::timed_out(limit, idle.as_secs());
            if bridge {
                grpc_api::refusal(error.into())
            } else {
                error.to_status()
            }
        })
    }
}
impl Body for Timed {
    type Data = Bytes;
    type Error = Status;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let frame = match Pin::new(&mut self.body).poll_frame(cx) {
            Poll::Pending => return self.stopped(cx).map(|e| Some(Err(e))),
            Poll::Ready(frame) => frame,
        };
        // An empty part is not progress.
        let empty = |f: &Frame<Bytes>| f.data_ref().is_some_and(Bytes::is_empty);
        if !matches!(&frame, Some(Ok(f)) if empty(f)) {
            self.wait = None;
        } else if let Poll::Ready(e) = self.stopped(cx) {
            return Poll::Ready(Some(Err(e)));
        }
        Poll::Ready(frame)
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

// ServerApiRequest fields 1 and 2 carry path and query parameters. Read
// only the bounded envelope before field 3, never materialize the file to
// discover its grant. The normal handler checks the decoded parameters again.
pub async fn parameters(
    body: &mut BoxBody,
    cap: usize,
) -> Result<(munarium_proto::mmp::v1::ServerApiRequest, Bytes), Status> {
    use prost::Message;
    let invalid = || Status::invalid_argument("expected path and query parameters before the body");
    let mut prefix = Vec::new();
    let mut pos = 5usize;
    let mut tail = Bytes::new();
    loop {
        if prefix.len() >= 5 {
            let n = u32::from_be_bytes([prefix[1], prefix[2], prefix[3], prefix[4]]) as usize;
            if n > cap {
                return Err(oversize(n as u64, cap, true));
            }
            while pos <= prefix.len() {
                if pos == n + 5 || prefix.get(pos) == Some(&26) {
                    let args = munarium_proto::mmp::v1::ServerApiRequest::decode(&prefix[5..pos])
                        .map_err(|_| invalid())?;
                    if !tail.is_empty() {
                        let rest = std::mem::replace(body, tonic::body::empty_body());
                        let frames = tokio_stream::once(Ok(Frame::data(tail)));
                        use tokio_stream::StreamExt;
                        *body = BoxBody::new(http_body_util::StreamBody::new(
                            frames.chain(http_body_util::BodyStream::new(rest)),
                        ));
                    }
                    return Ok((args, prefix.into()));
                }
                let mut remaining = &prefix[pos..];
                let Ok(key) = prost::encoding::decode_varint(&mut remaining) else {
                    break;
                };
                if key & 7 != 2 || key >> 3 == 3 {
                    return Err(invalid());
                }
                let Ok(len) = prost::encoding::decode_varint(&mut remaining) else {
                    break;
                };
                if len > 65536 {
                    return Err(invalid());
                }
                pos = prefix.len() - remaining.len() + len as usize;
                if pos > body_budget::PUBLIC + 5 || pos > n + 5 {
                    return Err(invalid());
                }
            }
        }
        if prefix.len() > body_budget::PUBLIC + 5 {
            return Err(invalid());
        }
        while tail.is_empty() {
            let frame = body.frame().await.ok_or_else(invalid)??;
            tail = frame.into_data().map_err(|_| invalid())?;
        }
        // Copy exactly the current parameter, or one more varint byte.
        // The transport may supply a whole upload in the same frame.
        let n = tail.len().min(pos.saturating_sub(prefix.len()).max(1));
        prefix.extend_from_slice(&tail.split_to(n));
    }
}

type Permit = Option<crate::admission::AdmissionPermit>;

pub async fn bridge(
    state: &Arc<AppState>,
    mut req: Request<BoxBody>,
    method: &str,
    route: &str,
) -> Result<(Request<BoxBody>, Hold, Permit), Status> {
    let mut prefix = Bytes::new();
    let platform = route.starts_with("/v1/platform/");
    let peer = if state.config.platform.is_some() {
        let tls=req.extensions().get::<tonic::transport::server::TlsConnectInfo<tonic::transport::server::TcpConnectInfo>>();
        let certs = tls.and_then(|info| info.peer_certs());
        let peer = certs
            .as_ref()
            .and_then(|c| c.first())
            .and_then(|cert| state.config.platform.as_ref()?.peer(cert.as_ref()).ok())
            .ok_or_else(|| Status::permission_denied("platform peer required"))?;
        Some(peer)
    } else {
        None
    };
    if platform && peer.is_none() {
        return Err(Status::permission_denied("platform peer required"));
    }
    if !platform
        && !matches!(route, "/v1/application-tokens" | "/v1/application-grants")
        && (route.starts_with("/v1") || route == "/healthai")
    {
        let uid = if route.starts_with("/v1") {
            body_access::uid(state, req.headers(), "munarium-uid").map_err(grpc_api::refusal)?
        } else {
            // Unversioned diagnostics require the bearer but no uid.
            String::new()
        };
        body_access::route(state, req.headers(), &uid, method, route)
            .await
            .map_err(grpc_api::refusal)?;
        if let Some(peer) = &peer {
            let principal = state
                .authenticate_principal(rest::bearer(req.headers()))
                .map_err(|e| grpc_api::refusal(e.into()))?;
            let read = method == "GET";
            if !peer.0.tenants.contains(principal.tenant_id())
                || (!read && !crate::platform_tls::ordinary_write(route))
                || !peer.0.scopes.contains(if read { "read" } else { "record" })
            {
                return Err(Status::permission_denied("platform authority required"));
            }
        }
    }
    if !platform && crate::quotas::counted(method, route) {
        if let Err(e) = crate::quotas::principal(state, req.headers()).await {
            return Err(e.status().await);
        }
    }
    let declared = length(&req)?;
    if platform || (method == "PUT" && route == "/v1/evidence/{evidence_id}/bytes") {
        let cap = limit(req.uri().path());
        let (args, bytes) = parameters(req.body_mut(), cap).await?;
        prefix = bytes;
        if platform {
            let tenant = args
                .path_parameters
                .get("tenant")
                .ok_or_else(|| Status::invalid_argument("missing tenant"))?;
            body_access::platform(state, peer.as_ref(), tenant, route, method)
                .map_err(grpc_api::refusal)?;
            if let Err(e) = state.quotas.charge(tenant, "").await {
                return Err(e.status().await);
            }
        } else {
            let uid = body_access::uid(state, req.headers(), "munarium-uid")
                .map_err(grpc_api::refusal)?;
            let access = crate::evidence_api::evidence_access(state, req.headers(), &uid)
                .await
                .map_err(grpc_api::refusal)?;
            let id = args
                .path_parameters
                .get("evidence_id")
                .ok_or_else(|| Status::invalid_argument("missing evidence id"))?;
            let grant = args
                .query_parameters
                .iter()
                .find(|p| p.name == "grant")
                .ok_or_else(|| Status::invalid_argument("missing grant"))?;
            crate::evidence_api::preflight_upload(state, &access, id, &grant.value)
                .await
                .map_err(grpc_api::refusal)?;
        }
    }
    let permit = if route.starts_with("/v1") {
        let class = crate::admission::rest_class(method, route);
        let p = state
            .admission
            .rest
            .admit(&state.metrics, class, |need| {
                crate::admission::authorized(state, rest::bearer(req.headers()), need)
            })
            .map_err(|e| grpc_api::refusal(e.into()))?;
        Some(p)
    } else {
        None
    };
    let (mut req, hold) = guard(state, req, declared, prefix)?;
    req.extensions_mut()
        .insert(grpc_api::BridgeAdmission(hold.clone()));
    Ok((req, hold, permit))
}

// Encoded bytes can outlive the service body, for example in the HTTP/2
// send queue. Keep the bridge reservation attached to those bytes too.
struct Encoded {
    bytes: Bytes,
    _hold: Hold,
}
impl AsRef<[u8]> for Encoded {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// A call that needs no check but the one of its bytes, in both directions.
pub async fn counted<S>(
    state: Arc<AppState>,
    req: Request<BoxBody>,
    mut inner: S,
) -> Result<axum::http::Response<BoxBody>, S::Error>
where
    S: tower::Service<Request<BoxBody>, Response = axum::http::Response<BoxBody>>,
{
    let req = timed(req, state.request_idle);
    let checked = length(&req).and_then(|declared| guard(&state, req, declared, Bytes::new()));
    let (req, hold) = match checked {
        Ok(pair) => pair,
        Err(e) => return Ok(e.into_http()),
    };
    let response = inner.call(req).await?;
    Ok(response.map(|body| retain(body, hold, None)))
}

pub fn retain(body: BoxBody, hold: Hold, permit: Permit) -> BoxBody {
    BoxBody::new(body.map_frame(move |frame| {
        let _keep = &permit;
        frame.map_data(|bytes| {
            if bytes.len() <= body_budget::SMALL {
                return bytes;
            }
            hold.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .grow_reply(bytes.len());
            Bytes::from_owner(Encoded {
                bytes,
                _hold: hold.clone(),
            })
        })
    }))
}
