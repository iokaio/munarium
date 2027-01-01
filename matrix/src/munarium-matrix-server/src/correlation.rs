// SPDX-License-Identifier: Apache-2.0
//! Request correlation without a collector. Parse the W3C Trace Context
//! headers independently of authentication. Never log tracestate.
use axum::http::{HeaderMap, HeaderValue};
use ring::rand::{SecureRandom, SystemRandom};

pub(crate) const ID: &str = "x-munarium-request-id";
const PARENT: &str = "traceparent";
const STATE: &str = "tracestate";

#[derive(Clone)]
pub(crate) struct Context {
    pub(crate) request_id: String,
    pub(crate) trace_id: String,
    pub(crate) span_id: String,
    pub(crate) link: Option<String>,
    state: Option<String>,
    sampled: bool,
}

fn one<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut all = headers.get_all(key).iter();
    let value = all.next()?.to_str().ok()?;
    all.next().is_none().then_some(value)
}

fn parent(value: &str) -> Option<(&str, bool)> {
    let mut fields = value.split('-');
    let (version, trace, span, flags) = (
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    let hex = |v: &str, n| {
        v.len() == n
            && v.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    };
    if version == "ff"
        || !hex(version, 2)
        || (version == "00" && fields.next().is_some())
        || !hex(trace, 32)
        || trace.bytes().all(|b| b == b'0')
        || !hex(span, 16)
        || span.bytes().all(|b| b == b'0')
        || !hex(flags, 2)
    {
        return None;
    }
    Some((trace, u8::from_str_radix(flags, 16).ok()? & 1 != 0))
}

fn state(headers: &HeaderMap) -> Option<String> {
    let mut result = String::new();
    let mut keys = std::collections::HashSet::new();
    let valid = |s: &str, n, tenant: bool| {
        s.len() <= n
            && s.as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_lowercase() || (tenant && b.is_ascii_digit()))
            && s.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'_' | b'-' | b'*' | b'/')
            })
    };
    for line in headers.get_all(STATE) {
        let line = line.to_str().ok()?;
        for member in line.split(',').map(str::trim).filter(|v| !v.is_empty()) {
            let (key, value) = member.split_once('=')?;
            let key_ok = match key.split_once('@') {
                Some((tenant, system)) => valid(tenant, 241, true) && valid(system, 14, false),
                None => valid(key, 256, false),
            };
            if !key_ok
                || value.is_empty()
                || value.len() > 256
                || !value.bytes().all(|b| (32..=126).contains(&b) && b != b'=')
                || keys.len() == 32
                || !keys.insert(key)
            {
                return None;
            }
            if !result.is_empty() {
                result.push(',');
            }
            if result.len() + member.len() > 512 {
                return None;
            }
            result.push_str(member);
        }
    }
    (!result.is_empty()).then_some(result)
}

// These are correlation identifiers only. Keep serving even if the OS
// cannot supply randomness, using a process-local sequence in that case.
fn fresh() -> u128 {
    let mut bytes = [0; 16];
    if SystemRandom::new().fill(&mut bytes).is_ok() && bytes[8..].iter().any(|&b| b != 0) {
        return u128::from_be_bytes(bytes);
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (time.as_nanos() << 64) | u128::from(NEXT.fetch_add(1, Ordering::Relaxed).max(1))
}

impl Context {
    pub(crate) fn read(headers: &HeaderMap, trust: bool) -> Self {
        let request_id = one(headers, ID)
            .filter(|v| {
                (1..=128).contains(&v.len())
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("req-{:032x}", fresh()));
        let incoming = one(headers, PARENT).and_then(parent);
        let followed = incoming.filter(|_| trust);
        Self {
            request_id,
            trace_id: followed
                .map(|(id, _)| id.to_owned())
                .unwrap_or_else(|| format!("{:032x}", fresh())),
            span_id: format!("{:016x}", fresh() as u64),
            link: incoming.filter(|_| !trust).map(|(id, _)| id.to_owned()),
            sampled: followed.is_some_and(|(_, sampled)| sampled),
            state: followed.and_then(|_| state(headers)),
        }
    }

    pub(crate) fn parent(&self) -> String {
        format!(
            "00-{}-{}-0{}",
            self.trace_id,
            self.span_id,
            u8::from(self.sampled)
        )
    }

    pub(crate) fn write(&self, headers: &mut HeaderMap) {
        for (key, value) in [
            (ID, Some(&self.request_id)),
            (PARENT, Some(&self.parent())),
            (STATE, self.state.as_ref()),
        ] {
            headers.remove(key);
            if let Some(v) = value.and_then(|s| s.parse::<HeaderValue>().ok()) {
                headers.insert(key, v);
            }
        }
    }
}

use axum::{extract::Request, middleware::Next, response::Response};
use tracing::Instrument;

impl Context {
    fn span(&self) -> tracing::Span {
        tracing::info_span!("request",request_id=%self.request_id,trace_id=%self.trace_id,
            span_id=%self.span_id,link.trace_id=self.link.as_deref())
    }
}

pub(crate) async fn http(req: Request, next: Next) -> Response {
    run(trust_inbound(), req, next).await
}

pub(crate) async fn run(trust: bool, mut req: Request, next: Next) -> Response {
    let context = Context::read(req.headers(), trust);
    context.write(req.headers_mut());
    let mut response = async {
        let response = next.run(req).await;
        // ApiError emits the problem event with the same request context.
        if !response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .is_some_and(|v| v == "application/problem+json")
        {
            tracing::debug!(target: "munarium_requests",
                status = response.status().as_u16(),
                "HTTP request completed"
            );
        }
        response
    }
    .instrument(context.span())
    .await;
    context.write(response.headers_mut());
    response
}

#[derive(Clone)]
pub(crate) struct RpcLayer(pub bool);

impl<S> tower::Layer<S> for RpcLayer {
    type Service = Rpc<S>;
    fn layer(&self, inner: S) -> Self::Service {
        Rpc(inner, self.0)
    }
}

#[derive(Clone)]
pub(crate) struct Rpc<S>(S, bool);

impl<S, B, R> tower::Service<axum::http::Request<B>> for Rpc<S>
where
    S: tower::Service<axum::http::Request<B>, Response = axum::http::Response<R>>,
    S::Future: Send + 'static,
    S::Error: 'static,
    R: 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;
    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }
    fn call(&mut self, mut req: axum::http::Request<B>) -> Self::Future {
        let context = Context::read(req.headers(), self.1);
        context.write(req.headers_mut());
        let span = context.span();
        let call = self.0.call(req);
        Box::pin(
            async move {
                let mut response = call.await?;
                context.write(response.headers_mut());
                tracing::debug!(target: "munarium_requests", "RPC dispatched");
                Ok(response)
            }
            .instrument(span),
        )
    }
}

#[cfg(test)]
#[tokio::test]
async fn telemetry_profile_rpc_refusal() {
    use tower::{Layer, ServiceExt};
    let parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    for trust in [true, false] {
        let inner = tower::service_fn(
            move |req: axum::http::Request<tonic::body::BoxBody>| async move {
                assert_eq!(req.headers()[ID], "req-rpc");
                assert_eq!(req.headers().contains_key(STATE), trust);
                assert_eq!(
                    req.headers()[PARENT]
                        .to_str()
                        .unwrap()
                        .contains(&parent[3..35]),
                    trust
                );
                Ok::<_, std::convert::Infallible>(
                    tonic::Status::permission_denied("refused").into_http(),
                )
            },
        );
        let request = axum::http::Request::post("/fictional")
            .header(ID, "req-rpc")
            .header(PARENT, parent)
            .header(STATE, "fixture=one")
            .body(tonic::body::empty_body())
            .unwrap();
        let response = RpcLayer(trust).layer(inner).oneshot(request).await.unwrap();
        assert_eq!(response.headers()["grpc-status"], "7");
        assert_eq!(response.headers()[ID], "req-rpc");
        assert_eq!(response.headers().contains_key(STATE), trust);
        assert_eq!(
            response.headers()[PARENT]
                .to_str()
                .unwrap()
                .contains(&parent[3..35]),
            trust
        );
    }
}

static TRUST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub(crate) fn configure() -> Result<(), &'static str> {
    let value = match std::env::var("MUNARIUM_TRACE_TRUST_INBOUND").as_deref() {
        Ok("true") => true,
        Ok("false") | Err(std::env::VarError::NotPresent) => false,
        _ => return Err("MUNARIUM_TRACE_TRUST_INBOUND must be true or false"),
    };
    let _ = TRUST.set(value);
    Ok(())
}

pub(crate) fn trust_inbound() -> bool {
    TRUST.get().copied().unwrap_or(false)
}
#[cfg(test)]
mod tests {
    use super::*;

    const W3C: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    fn headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(ID, "req-profile-upstream".parse().unwrap());
        headers.insert(PARENT, W3C.parse().unwrap());
        headers.insert(STATE, "fixture=one".parse().unwrap());
        headers
    }
    #[test]
    fn telemetry_profile_trust_boundary() {
        let mut input = headers();
        let outer = Context::read(&input, false);
        assert_eq!(outer.request_id, "req-profile-upstream");
        assert_ne!(outer.trace_id, &W3C[3..35]);
        assert_eq!(outer.link.as_deref(), Some(&W3C[3..35]));
        assert!(outer.state.is_none());
        assert!(outer.parent().ends_with("-00"));
        let inner = Context::read(&input, true);
        assert_eq!(inner.trace_id, &W3C[3..35]);
        assert_ne!(inner.span_id, &W3C[36..52]);
        assert!(inner.link.is_none());
        assert_eq!(inner.state.as_deref(), Some("fixture=one"));
        assert!(inner.parent().ends_with("-01"));
        input.append(STATE, "other=two".parse().unwrap());
        assert_eq!(
            Context::read(&input, true).state.as_deref(),
            Some("fixture=one,other=two")
        );
        for state in ["invalid", "A=bad", "bad=one=two", "x=1,x=2", "x="] {
            input.insert(STATE, state.parse().unwrap());
            let context = Context::read(&input, true);
            assert!(context.state.is_none());
            assert_eq!(context.trace_id, &W3C[3..35]);
        }
        for parent in [
            "",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
        ] {
            let mut input = headers();
            input.insert(PARENT, parent.parse().unwrap());
            let context = Context::read(&input, true);
            assert!(context.link.is_none() && context.state.is_none());
            assert_ne!(context.trace_id, &W3C[3..35]);
        }
        let mut input = headers();
        input.append(ID, "second".parse().unwrap());
        input.append(PARENT, W3C.parse().unwrap());
        let context = Context::read(&input, true);
        assert_ne!(context.request_id, "req-profile-upstream");
        assert!(context.state.is_none() && context.link.is_none());
        for id in ["", "not an id", "a,b", &"a".repeat(129)] {
            input.insert(ID, id.parse().unwrap());
            assert_ne!(Context::read(&input, true).request_id, id);
        }
        input.insert(ID, "a".repeat(128).parse().unwrap());
        assert_eq!(Context::read(&input, true).request_id, "a".repeat(128));
    }
}
