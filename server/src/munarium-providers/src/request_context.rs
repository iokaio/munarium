// SPDX-License-Identifier: Apache-2.0
//! Request correlation without a collector. Parse the W3C Trace Context
//! headers independently of authentication. Never log tracestate.
use reqwest::header::{HeaderMap, HeaderValue};
use ring::rand::{SecureRandom, SystemRandom};

pub const ID: &str = "x-munarium-request-id";
const PARENT: &str = "traceparent";
const STATE: &str = "tracestate";

#[derive(Clone)]
pub struct Context {
    pub request_id: String,
    pub trace_id: String,
    pub span_id: String,
    pub link: Option<String>,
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
    pub fn read(headers: &HeaderMap, trust: bool) -> Self {
        let request_id = one(headers, ID)
            .filter(|v| {
                (1..=128).contains(&v.len())
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("req-{}", uuid::Uuid::now_v7().simple()));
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

    pub fn parent(&self) -> String {
        format!(
            "00-{}-{}-0{}",
            self.trace_id,
            self.span_id,
            u8::from(self.sampled)
        )
    }

    pub fn write(&self, headers: &mut HeaderMap) {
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

tokio::task_local! { static ACTIVE: Context; }

pub fn current() -> Option<Context> {
    ACTIVE.try_with(Clone::clone).ok()
}

pub async fn scope<F: std::future::Future>(context: Context, future: F) -> F::Output {
    ACTIVE.scope(context, future).await
}

/// Capture on the parent task, before Tokio starts polling the child.
pub fn inherit<F: std::future::Future>(future: F) -> impl std::future::Future<Output = F::Output> {
    let context = current();
    async move { resume(context, future).await }
}

pub async fn resume<F: std::future::Future>(context: Option<Context>, future: F) -> F::Output {
    match context {
        Some(context) if current().is_none() => scope(context, future).await,
        _ => future.await,
    }
}

/// Only Matrix and the configured Lens-compatible inference transport use
/// this method. A management action's audit UUID takes precedence.
pub fn outgoing(request: reqwest::RequestBuilder, action: Option<&str>) -> reqwest::RequestBuilder {
    let mut headers = HeaderMap::new();
    let mut context = current().unwrap_or_else(|| Context::read(&headers, false));
    if let Some(id) = action {
        context.request_id = id.to_owned();
    }
    context.write(&mut headers);
    request.headers(headers)
}

#[cfg(test)]
#[tokio::test]
async fn telemetry_profile_overlapping_requests() {
    async fn run(id: &str) {
        let mut context = Context::read(&HeaderMap::new(), false);
        context.request_id = id.to_owned();
        let parent = context.parent();
        scope(context, async {
            tokio::task::yield_now().await;
            let client = reqwest::Client::new();
            let request = || client.get("http://127.0.0.1/");
            let sent = outgoing(request(), None).build().unwrap();
            assert_eq!(sent.headers()[ID], id);
            assert_eq!(sent.headers()[PARENT], parent);
            assert_eq!(
                outgoing(request(), Some("audit"))
                    .build()
                    .unwrap()
                    .headers()[ID],
                "audit"
            );
            assert!(!request().build().unwrap().headers().contains_key(PARENT));
            assert_eq!(current().unwrap().request_id, id);
            let child = tokio::spawn(inherit(async { current().unwrap().request_id }));
            assert_eq!(child.await.unwrap(), id);
        })
        .await;
    }
    tokio::join!(run("first"), run("second"));
    assert!(current().is_none());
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
    #[tokio::test]
    async fn telemetry_profile_untrusted_headers_stop_at_ingress() {
        let context = Context::read(&headers(), false);
        let fresh_parent = context.parent();
        assert!(!fresh_parent.contains(&W3C[3..35]));
        assert!(fresh_parent.ends_with("-00"));
        scope(context, async {
            let client = reqwest::Client::new();
            // The Matrix management call passes its ID explicitly. Lens and
            // Matrix data calls inherit it from the request.
            for action in [None, Some("req-profile-upstream")] {
                let sent = outgoing(client.get("http://127.0.0.1/"), action)
                    .build()
                    .unwrap();
                assert_eq!(sent.headers()[ID], "req-profile-upstream");
                assert_eq!(sent.headers()[PARENT], fresh_parent);
                assert!(!sent.headers().contains_key(STATE));
            }
        })
        .await;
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
