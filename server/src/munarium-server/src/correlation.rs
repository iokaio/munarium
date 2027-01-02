// SPDX-License-Identifier: Apache-2.0
//! Start correlation before admission, including the ops and console routers.
use axum::{extract::Request, middleware::Next, response::Response};
use munarium_providers::request_context::{self, Context};
use std::time::{Duration, Instant};
use tracing::Instrument;

pub(crate) fn incoming(headers: &axum::http::HeaderMap) -> Context {
    // The ServerApiService bridge re-enters the REST router on this task.
    request_context::current().unwrap_or_else(|| Context::read(headers, trust_inbound()))
}

fn span(context: &Context) -> tracing::Span {
    tracing::info_span!("request",request_id=%context.request_id,
        trace_id=%context.trace_id,span_id=%context.span_id,link.trace_id=context.link.as_deref())
}

pub(crate) async fn http(req: Request, next: Next) -> Response {
    let context = incoming(req.headers());
    run(context, req, next).await
}

pub(crate) async fn run(mut context: Context, mut req: Request, next: Next) -> Response {
    context.write(req.headers_mut());
    let scope = span(&context);
    let run = request_context::scope(context.clone(), next.run(req).instrument(scope));
    let (mut response, notices) = crate::limit_notice::scope(run).await;
    crate::limit_notice::write(response.headers_mut(), notices);
    // Console actions mint a durable UUID after admission. It has priority
    // over a caller's correlation ID and is also returned as x-request-id.
    if let Some(action) = response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
    {
        context.request_id = action.to_owned();
    }
    context.write(response.headers_mut());
    if !response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .is_some_and(|v| v == "application/problem+json")
    {
        tracing::debug!(target: "munarium_requests", {request_id=%context.request_id,trace_id=%context.trace_id,span_id=%context.span_id,
            link.trace_id=context.link.as_deref(),status=response.status().as_u16()},"HTTP request completed");
    }
    response
}

/// Attach the context outside admission so trailers-only refusals have it too.
#[derive(Clone)]
pub struct Grpc<S>(pub(crate) S);

impl<S, B, R> tower::Service<axum::http::Request<B>> for Grpc<S>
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
        let context = incoming(req.headers());
        context.write(req.headers_mut());
        let deadline = grpc_timeout(req.headers()).and_then(|t| Instant::now().checked_add(t));
        let call = self.0.call(req);
        Box::pin(async move {
            let run = request_context::scope(context.clone(), call.instrument(span(&context)));
            let run = async move {
                match deadline {
                    // The caller's deadline ends the search statements too.
                    Some(deadline) => {
                        munarium_store_pg::search_deadline::within(deadline, run).await
                    }
                    None => run.await,
                }
            };
            let (response, notices) = crate::limit_notice::scope(run).await;
            let mut response = response?;
            crate::limit_notice::write(response.headers_mut(), notices);
            context.write(response.headers_mut());
            tracing::debug!(target: "munarium_requests", {request_id=%context.request_id,trace_id=%context.trace_id,span_id=%context.span_id,
                link.trace_id=context.link.as_deref()},"RPC dispatched");
            Ok(response)
        })
    }
}

/// The deadline that a gRPC caller sent: up to eight digits and a unit.
fn grpc_timeout(headers: &axum::http::HeaderMap) -> Option<Duration> {
    let value = headers.get("grpc-timeout")?.to_str().ok()?;
    let (digits, unit) = value.split_at_checked(value.len().checked_sub(1)?)?;
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number: u64 = digits.parse().ok()?;
    match unit {
        "H" => Some(Duration::from_secs(number * 3600)),
        "M" => Some(Duration::from_secs(number * 60)),
        "S" => Some(Duration::from_secs(number)),
        "m" => Some(Duration::from_millis(number)),
        "u" => Some(Duration::from_micros(number)),
        "n" => Some(Duration::from_nanos(number)),
        _ => None,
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

    #[test]
    fn a_grpc_caller_deadline_is_read_with_its_unit() {
        let read = |value: &str| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert("grpc-timeout", value.parse().unwrap());
            grpc_timeout(&headers)
        };
        assert_eq!(read("5S"), Some(Duration::from_secs(5)));
        assert_eq!(read("250m"), Some(Duration::from_millis(250)));
        assert_eq!(read("1M"), Some(Duration::from_secs(60)));
        for refused in ["", "S", "-1S", "123456789S", "5x"] {
            assert_eq!(read(refused), None, "{refused}");
        }
    }
}
