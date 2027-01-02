// SPDX-License-Identifier: Apache-2.0
//! One typed error surface keyed on the problem-slug registry
//! (server/docs/api/errors.md). REST decodes `application/problem+json`;
//! gRPC decodes the `google.rpc.ErrorInfo` detail in
//! `grpc-status-details-bin`. **No English message text is ever parsed.**

use munarium_api_types::GateFindingDto;
use std::time::Duration;

/// Errors a client call can surface. The first group mirrors the server's
/// problem registry one-to-one; the last three are client-side conditions.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MunariumError {
    /// Optimistic `expected_head` mismatch — normal and retryable: re-read
    /// head, re-decide, retry (or use `MunariumClient::propose_claim_with_retry`).
    /// `actual == 0` means the server did not carry structured details
    /// (e.g. an intermediary stripped them) — re-read the head yourself.
    #[error("head conflict: expected seq {expected}, actual {actual}")]
    HeadConflict {
        expected: u64,
        actual: u64,
        retryable: Option<bool>,
        retry_action: Option<String>,
    },

    /// Block-severity gate findings on a non-claim path. NOTE: a gated
    /// `propose_claim`/`append_events` does NOT error — the claim is recorded
    /// `disputed` and returned with findings (success, invariant #1).
    /// On gRPC the findings list is size-capped by the server to fit the
    /// HTTP/2 trailer: `findings_total` is the real count and
    /// `findings_truncated` marks a capped list.
    #[error("policy rejection: {} finding(s)", findings.len())]
    PolicyRejection {
        findings: Vec<GateFindingDto>,
        findings_total: u64,
        findings_truncated: bool,
    },

    #[error("shape violation ({shape_ref}): {detail}")]
    ShapeViolation { shape_ref: String, detail: String },

    #[error("idempotency key replayed with a different request")]
    IdempotencyMismatch,

    #[error("not found: {kind} {id}")]
    NotFound { kind: String, id: String },

    #[error("invalid input: {detail}")]
    InvalidInput { detail: String },

    #[error("unauthenticated: {detail}")]
    Unauthenticated { detail: String },

    #[error("forbidden: {detail}")]
    Forbidden { detail: String },

    /// Per-tenant limits or provider budget exhausted. `retry_after` carries
    /// the REST Retry-After or gRPC RetryInfo delay. Deliberately
    /// NOT auto-retried — honor the hint in your own pacing.
    #[error("rate limited: {detail}")]
    RateLimited {
        detail: String,
        retry_after: Option<Duration>,
        retryable: Option<bool>,
        retry_action: Option<String>,
    },

    /// A tenant or application quota refused the request before execution.
    #[error("quota exceeded: {detail}")]
    QuotaExceeded {
        quota: String,
        detail: String,
        retry_after: Option<Duration>,
        retryable: Option<bool>,
        retry_action: Option<String>,
    },

    /// Load-shed / graceful drain (503 / `overloaded`) — transient, retried
    /// automatically on read paths.
    #[error("server overloaded: {detail}")]
    Overloaded {
        detail: String,
        retryable: Option<bool>,
        retry_action: Option<String>,
    },

    /// Another run holds this runbook's run lock (409 / gRPC ABORTED with
    /// reason `run-locked`, 2026-08-17). The server rejected the request
    /// BEFORE executing anything, and the lock clears when the holding run
    /// finishes — retryable in YOUR OWN pacing, like `RateLimited`, and for
    /// the same reason deliberately NOT in the transient class: a run lock
    /// is held for a whole run (minutes), so sub-second auto-retry would be
    /// futile churn that masks the typed signal.
    #[error("run locked: {detail}")]
    RunLocked {
        detail: String,
        retryable: Option<bool>,
        retry_action: Option<String>,
    },

    #[error("server storage error: {detail}")]
    Storage { detail: String },

    #[error("provider error: {detail}")]
    Provider { detail: String },

    /// The operation has no RPC/route on the transport this client was built
    /// with (e.g. index builds are REST-only today).
    #[error("unsupported on this transport: {detail}")]
    Unsupported { detail: String },

    /// Connection-level failure (DNS, refused, reset, timeout) — the request
    /// may never have reached the server.
    #[error("transport error: {detail}")]
    Transport {
        detail: String,
        /// True when the request may already have reached the server (an
        /// established connection that then timed out or dropped). The
        /// server records an idempotency key only AFTER a command finishes,
        /// so a command that fails this way is NOT auto-retried: a retry
        /// could overtake an in-flight attempt and execute twice. Reads are
        /// retried regardless. `false` means the request provably never
        /// left (connect-phase failure) and is always safe to re-send.
        may_have_reached_server: bool,
    },

    /// A daily cap, extraction deferral or exhausted MCP allowance.
    #[error("{source}")]
    WithProblemDetails {
        slug: Option<&'static str>,
        retry_after: Option<Duration>,
        source: Box<MunariumError>,
    },

    /// An error response that did not match the registry.
    #[error("unexpected server error (status {status:?}): {detail}")]
    Unexpected {
        status: Option<u16>,
        detail: String,
        retryable: Option<bool>,
        retry_action: Option<String>,
    },
}

pub type Result<T> = std::result::Result<T, MunariumError>;

impl MunariumError {
    /// Delay retained for rate limits and the three WithProblemDetails reasons.
    /// Overloaded keeps its original fields. Only the retry loop sees its delay.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::WithProblemDetails { retry_after, .. }
            | Self::QuotaExceeded { retry_after, .. }
            | Self::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// The original typed error, including when it carries a delay.
    pub fn problem(&self) -> &Self {
        match self {
            Self::WithProblemDetails { source, .. } => source.problem(),
            _ => self,
        }
    }

    /// The server's explicit guidance about repeating the same request.
    /// Older servers and responses without structured details return `None`.
    pub fn retryable(&self) -> Option<bool> {
        self.retry_guidance().0
    }

    /// The server's recommended recovery action, if present.
    pub fn retry_action(&self) -> Option<&str> {
        self.retry_guidance().1
    }

    fn retry_guidance(&self) -> (Option<bool>, Option<&str>) {
        match self.problem() {
            Self::HeadConflict {
                retryable,
                retry_action,
                ..
            }
            | Self::RateLimited {
                retryable,
                retry_action,
                ..
            }
            | Self::QuotaExceeded {
                retryable,
                retry_action,
                ..
            }
            | Self::Overloaded {
                retryable,
                retry_action,
                ..
            }
            | Self::RunLocked {
                retryable,
                retry_action,
                ..
            }
            | Self::Unexpected {
                retryable,
                retry_action,
                ..
            } => (*retryable, retry_action.as_deref()),
            _ => (None, None),
        }
    }

    /// Registry slug for this error, when it maps to one.
    pub fn slug(&self) -> Option<&'static str> {
        Some(match self {
            Self::WithProblemDetails { slug, .. } => return *slug,
            MunariumError::HeadConflict { .. } => "head-conflict",
            MunariumError::PolicyRejection { .. } => "policy-rejection",
            MunariumError::ShapeViolation { .. } => "shape-violation",
            MunariumError::IdempotencyMismatch => "idempotency-mismatch",
            MunariumError::NotFound { .. } => "not-found",
            MunariumError::InvalidInput { .. } => "invalid-input",
            MunariumError::Unauthenticated { .. } => "unauthenticated",
            MunariumError::Forbidden { .. } => "forbidden",
            MunariumError::RateLimited { .. } => "rate-limited",
            Self::QuotaExceeded { .. } => "quota-exceeded",
            MunariumError::Overloaded { .. } => "overloaded",
            MunariumError::RunLocked { .. } => "run-locked",
            MunariumError::Storage { .. } => "storage-error",
            MunariumError::Provider { .. } => "provider-error",
            _ => return None,
        })
    }

    /// True when re-sending the SAME command (same idempotency key) cannot
    /// double-execute: the request provably never reached the server, or the
    /// server shed it before executing. Strictly narrower than
    /// `is_transient` — see the `Transport::may_have_reached_server` note.
    pub fn is_command_retry_safe(&self) -> bool {
        self.retry_minute_quota()
            || matches!(
                self.problem(),
                MunariumError::Transport {
                    may_have_reached_server: false,
                    ..
                } | MunariumError::Overloaded { .. }
            )
    }

    fn retry_minute_quota(&self) -> bool {
        matches!(self.problem(), Self::QuotaExceeded{quota, retry_after: Some(delay), ..}
            if quota == "requests_per_minute" && !delay.is_zero() && *delay <= Duration::from_secs(60))
    }

    /// Head conflicts are retryable too but need a REBUILT request — see
    /// `propose_claim_with_retry`. Rate limits are NOT transient: honor
    /// `retry_after` in your own pacing.
    pub fn is_transient(&self) -> bool {
        self.retry_minute_quota()
            || matches!(
                self.problem(),
                MunariumError::Transport { .. }
                    | MunariumError::Overloaded { .. }
                    | MunariumError::Unexpected {
                        status: Some(502..=504),
                        ..
                    }
            )
    }

    /// Decode a REST error response (problem+json) into a typed error.
    /// `retry_after` is the parsed Retry-After header, when present.
    pub fn from_problem(
        status: u16,
        retry_after: Option<Duration>,
        body: &serde_json::Value,
    ) -> MunariumError {
        let slug = body["type"]
            .as_str()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let detail = body["detail"].as_str().unwrap_or_default().to_string();
        from_parts(
            &slug,
            detail,
            Some(status),
            retry_after,
            ProblemExt::from_json(body),
        )
    }
}

/// Extension members carried beside the slug — same names on both transports.
pub(crate) struct ProblemExt {
    pub quota: Option<String>,
    pub expected: Option<u64>,
    pub actual: Option<u64>,
    pub gate_findings: Vec<GateFindingDto>,
    pub findings_total: Option<u64>,
    pub findings_truncated: bool,
    pub shape_ref: Option<String>,
    pub kind: Option<String>,
    pub id: Option<String>,
    pub retryable: Option<bool>,
    pub retry_action: Option<String>,
}

impl ProblemExt {
    fn from_json(body: &serde_json::Value) -> Self {
        let gate_findings = body
            .get("gate_findings")
            .and_then(crate::response::problem_findings)
            .unwrap_or_default();
        Self {
            quota: body["quota"].as_str().map(String::from),
            expected: body["expected"].as_u64(),
            actual: body["actual"].as_u64(),
            findings_total: Some(gate_findings.len() as u64),
            findings_truncated: false, // REST bodies carry the full list
            gate_findings,
            shape_ref: body["shape_ref"].as_str().map(String::from),
            kind: body["kind"].as_str().map(String::from),
            id: body["id"].as_str().map(String::from),
            retryable: body["retryable"].as_bool(),
            retry_action: body["retry_action"].as_str().map(String::from),
        }
    }

    #[cfg(feature = "grpc")]
    pub(crate) fn from_metadata(md: &std::collections::HashMap<String, String>) -> Self {
        let gate_findings = md
            .get("gate_findings")
            .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
            .as_ref()
            .and_then(crate::response::problem_findings)
            .unwrap_or_default();
        Self {
            quota: md.get("quota").cloned(),
            expected: md.get("expected").and_then(|v| v.parse().ok()),
            actual: md.get("actual").and_then(|v| v.parse().ok()),
            findings_total: md.get("findings_total").and_then(|v| v.parse().ok()),
            findings_truncated: md.get("findings_truncated").map(String::as_str) == Some("true"),
            gate_findings,
            shape_ref: md.get("shape_ref").cloned(),
            kind: md.get("kind").cloned(),
            id: md.get("id").cloned(),
            retryable: md.get("retryable").and_then(|v| v.parse().ok()),
            retry_action: md.get("retry_action").cloned(),
        }
    }
}

pub(crate) fn from_parts(
    slug: &str,
    detail: String,
    status: Option<u16>,
    retry_after: Option<Duration>,
    ext: ProblemExt,
) -> MunariumError {
    let retry_after = crate::retry::usable_delay(retry_after);
    let ProblemExt {
        retryable,
        retry_action,
        ..
    } = ext;
    let error = match slug {
        "head-conflict" => MunariumError::HeadConflict {
            expected: ext.expected.unwrap_or(0),
            actual: ext.actual.unwrap_or(0),
            retryable,
            retry_action,
        },
        "policy-rejection" => MunariumError::PolicyRejection {
            findings_total: ext.findings_total.unwrap_or(ext.gate_findings.len() as u64),
            findings_truncated: ext.findings_truncated,
            findings: ext.gate_findings,
        },
        "shape-violation" => MunariumError::ShapeViolation {
            shape_ref: ext.shape_ref.unwrap_or_default(),
            detail,
        },
        "idempotency-mismatch" => MunariumError::IdempotencyMismatch,
        "not-found" => MunariumError::NotFound {
            kind: ext.kind.unwrap_or_else(|| "resource".into()),
            id: ext.id.unwrap_or(detail),
        },
        "invalid-input" => MunariumError::InvalidInput { detail },
        "unauthenticated" => MunariumError::Unauthenticated { detail },
        "forbidden" => MunariumError::Forbidden { detail },
        "rate-limited" => {
            return MunariumError::RateLimited {
                detail,
                retry_after,
                retryable,
                retry_action,
            }
        }
        "quota-exceeded" => MunariumError::QuotaExceeded {
            detail,
            quota: ext.quota.unwrap_or_default(),
            retry_after,
            retryable,
            retry_action,
        },
        "overloaded" => MunariumError::Overloaded {
            detail,
            retryable,
            retry_action,
        },
        "storage-error" => MunariumError::Storage { detail },
        "provider-error" => MunariumError::Provider { detail },
        // platform identity/lifecycle slugs — mapped to the existing kinds by
        // status class so re-auth/permission logic keeps working; the token
        // lifecycle (expired/revoked) is Unauthenticated so a caller can
        // refresh, and runbook-removed is a 410 (gone) surfaced as NotFound.
        "uid-required" => MunariumError::InvalidInput { detail },
        "token-expired" | "token-revoked" => MunariumError::Unauthenticated { detail },
        "uid-mismatch" | "scope-missing" | "override-not-allowed" => {
            MunariumError::Forbidden { detail }
        }
        "removal-not-confirmed" => MunariumError::InvalidInput { detail },
        // 2026-08-17/19 lifecycle slugs (sessions, run lock, authoring).
        // session-not-open / authoring-draft-invalid follow the same
        // status-class convention as removal-not-confirmed; run-locked is
        // its own kind because its RETRYABILITY is semantic — before this
        // mapping it decoded as Unexpected, hiding that a later re-run
        // succeeds once the holding run finishes.
        "session-not-open" | "authoring-draft-invalid" => MunariumError::InvalidInput { detail },
        "run-locked" => MunariumError::RunLocked {
            detail,
            retryable,
            retry_action,
        },
        "runbook-removed" => MunariumError::NotFound {
            kind: ext.kind.unwrap_or_else(|| "runbook".into()),
            id: ext.id.unwrap_or(detail),
        },
        _ => MunariumError::Unexpected {
            status,
            detail,
            retryable,
            retry_action,
        },
    };
    // These slugs previously fell through to Unexpected. Keep that error
    // available via problem(), even if the Server omits its delay.
    let reason = match slug {
        "daily-cap-reached" => Some("daily-cap-reached"),
        "extraction-deferred" => Some("extraction-deferred"),
        "mcp-allowance-exhausted" => Some("mcp-allowance-exhausted"),
        _ => return error,
    };
    MunariumError::WithProblemDetails {
        source: Box::new(error),
        slug: reason,
        retry_after,
    }
}

/// Why the Server's certificate was refused, or `None` for any other failure.
///
/// The reason comes from the typed rustls value. When the chain holds none
/// (a caller's own TLS backend), text that mentions a certificate still
/// identifies the failure but not its reason. Library text is never copied:
/// it can quote the names on the certificate.
#[cfg(any(feature = "rest", feature = "grpc"))]
pub(crate) fn certificate_failure(
    error: &(dyn std::error::Error + 'static),
) -> Option<&'static str> {
    use rustls::{CertificateError as Certificate, Error as Tls};
    const FAILED: &str = "server certificate verification failed";
    let mut mentioned = false;
    for error in causes(error) {
        match error.downcast_ref::<Tls>() {
            Some(Tls::InvalidCertificate(Certificate::UnknownIssuer)) => {
                return Some(
                    "server certificate verification failed: \
                     the authority is untrusted",
                )
            }
            Some(Tls::InvalidCertificate(
                Certificate::NotValidForName | Certificate::NotValidForNameContext { .. },
            )) => {
                return Some(
                    "server certificate verification failed: \
                     the host name does not match",
                )
            }
            Some(Tls::InvalidCertificate(_) | Tls::NoCertificatesPresented) => return Some(FAILED),
            Some(_) => return None,
            None => {
                let text = error.to_string().to_ascii_lowercase();
                // An alert is the Server refusing this client's certificate.
                if text.contains("alert") {
                    return None;
                }
                mentioned |= text.contains("certificate");
            }
        }
    }
    mentioned.then_some(FAILED)
}

/// The error and everything beneath it. `io::Error::source` skips the error
/// it wraps, and that is where the TLS layer puts its own.
#[cfg(any(feature = "rest", feature = "grpc"))]
fn causes<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |error| {
        match error
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
        {
            Some(inner) => Some(inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        }
    })
}

/// The detail of a connection-level failure: the certificate sentence, or
/// `context` with the innermost cause unless that quotes a URL.
#[cfg(any(feature = "rest", feature = "grpc"))]
pub(crate) fn wire_detail(context: &str, error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(detail) = certificate_failure(error) {
        return detail.into();
    }
    let cause = causes(error).last().unwrap_or(error).to_string();
    if cause == context || cause.contains("://") {
        context.into()
    } else {
        format!("{context}: {cause}")
    }
}

/// `wire_detail` for a request that got no response, without its URL.
#[cfg(feature = "rest")]
pub(crate) fn request_detail(error: reqwest::Error) -> String {
    let error = error.without_url();
    wire_detail(&error.to_string(), &error)
}

/// A response body that could not be read to its end. The Server answered, so
/// it had the request.
#[cfg(feature = "rest")]
pub(crate) fn body_error(status: Option<u16>, error: reqwest::Error) -> MunariumError {
    let status = status.map(|code| format!(" (HTTP {code})"));
    MunariumError::Transport {
        detail: wire_detail(
            &format!("incomplete response body{}", status.unwrap_or_default()),
            &error.without_url(),
        ),
        may_have_reached_server: true,
    }
}

/// Decode a tonic Status into a typed error via the ErrorInfo detail.
/// Falls back to code-based mapping when no structured details are present
/// (e.g. errors minted by intermediaries).
#[cfg(feature = "grpc")]
pub(crate) fn from_status(status: tonic::Status) -> MunariumError {
    status_error(status).error
}

#[cfg(feature = "grpc")]
pub(crate) fn status_error(status: tonic::Status) -> crate::retry::AttemptError {
    use prost::Message;
    use tonic_types::RpcStatusExt;
    let detail_text = status.message().to_string();
    // Decode details independently. A bad RetryInfo must never erase ErrorInfo.
    if let Ok(details) = tonic_types::Status::decode(status.details()) {
        if let Some(info) = details
            .get_details_error_info()
            .filter(|i| i.domain == "mmp.ioka.io")
        {
            let ext = ProblemExt::from_metadata(&info.metadata);
            let retry_after = details.details.iter().find_map(|any| {
                if any.type_url != tonic_types::RetryInfo::TYPE_URL {
                    return None;
                }
                // Check the raw fields before protobuf Duration normalizes them.
                let d = tonic_types::pb::RetryInfo::decode(any.value.as_slice())
                    .ok()?
                    .retry_delay?;
                if d.seconds < 0 || !(0..1_000_000_000).contains(&d.nanos) {
                    return None;
                }
                Some(Duration::new(d.seconds as u64, d.nanos as u32))
            });
            return crate::retry::AttemptError {
                error: from_parts(&info.reason, detail_text, None, retry_after, ext),
                delay: retry_after,
            };
        }
    }
    status_without_details(status, detail_text).into()
}

#[cfg(feature = "grpc")]
fn status_without_details(status: tonic::Status, detail_text: String) -> MunariumError {
    // tonic attaches a source only to a status it made itself. A certificate
    // refused on a reconnect is one. So is a connection lost inside a reply,
    // which it reports as UNKNOWN or INTERNAL like a Server failure.
    if let Some(source) = std::error::Error::source(&status) {
        let certificate = certificate_failure(source);
        if certificate.is_some()
            || matches!(status.code(), tonic::Code::Unknown | tonic::Code::Internal)
        {
            return MunariumError::Transport {
                detail: certificate.map_or(detail_text, Into::into),
                may_have_reached_server: true,
            };
        }
    }
    match status.code() {
        // ABORTED is the head-conflict code (grpc.md: "the two you must
        // handle in write loops"). Without details the seqs are unknown —
        // 0/0 tells the write loop to re-read the head itself.
        tonic::Code::Aborted => MunariumError::HeadConflict {
            expected: 0,
            actual: 0,
            retryable: None,
            retry_action: None,
        },
        tonic::Code::NotFound => MunariumError::NotFound {
            kind: "resource".into(),
            id: detail_text,
        },
        tonic::Code::InvalidArgument => MunariumError::InvalidInput {
            detail: detail_text,
        },
        tonic::Code::Unauthenticated => MunariumError::Unauthenticated {
            detail: detail_text,
        },
        tonic::Code::PermissionDenied => MunariumError::Forbidden {
            detail: detail_text,
        },
        tonic::Code::ResourceExhausted => MunariumError::RateLimited {
            detail: detail_text,
            retry_after: None,
            retryable: None,
            retry_action: None,
        },
        // UNAVAILABLE, and both spellings of deadline expiry (tonic's
        // client-side timeout layer reports CANCELLED "Timeout expired";
        // a server-side expiry is DEADLINE_EXCEEDED). All three are
        // transport faults, and all three may have reached the server.
        tonic::Code::Unavailable | tonic::Code::Cancelled | tonic::Code::DeadlineExceeded => {
            MunariumError::Transport {
                detail: detail_text,
                may_have_reached_server: true,
            }
        }
        tonic::Code::Internal => MunariumError::Storage {
            detail: detail_text,
        },
        code => MunariumError::Unexpected {
            status: None,
            detail: format!("{code:?}: {detail_text}"),
            retryable: None,
            retry_action: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_retry_guidance_is_optional_and_preserves_false() {
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/daily-cap-reached",
            "retryable": false,
            "retry_action": "retry_later"
        });
        let err = MunariumError::from_problem(429, None, &body);
        assert_eq!(err.retryable(), Some(false));
        assert_eq!(err.retry_action(), Some("retry_later"));
        assert!(!err.is_command_retry_safe());
        let old = MunariumError::from_problem(
            429,
            None,
            &serde_json::json!({
                "type": "https://munarium.ioka.io/problems/rate-limited"
            }),
        );
        assert_eq!(old.retryable(), None);
        assert_eq!(old.retry_action(), None);
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn malformed_delay_keeps_the_grpc_reason_and_retry_policy() {
        use prost::Message;
        use tonic_types::{ErrorDetails, StatusExt};
        let mut details = ErrorDetails::with_error_info(
            "overloaded",
            "mmp.ioka.io",
            std::collections::HashMap::new(),
        );
        details.set_retry_info(Some(Duration::from_secs(1)));
        let status =
            tonic::Status::with_error_details(tonic::Code::ResourceExhausted, "busy", details);
        let mut raw = tonic_types::Status::decode(status.details()).unwrap();
        let encoded = raw
            .details
            .iter()
            .find(|a| a.type_url == tonic_types::RetryInfo::TYPE_URL)
            .unwrap();
        let mut negative = tonic_types::pb::RetryInfo::decode(encoded.value.as_slice()).unwrap();
        negative.retry_delay.as_mut().unwrap().seconds = -1;
        for bytes in [vec![0xff], negative.encode_to_vec()] {
            let hint = raw
                .details
                .iter_mut()
                .find(|a| a.type_url == tonic_types::RetryInfo::TYPE_URL)
                .unwrap();
            hint.value = bytes;
            let failure = status_error(tonic::Status::with_details(
                status.code(),
                "busy",
                raw.encode_to_vec().into(),
            ));
            assert_eq!(failure.delay, None);
            let error = failure.error;
            assert_eq!(error.slug(), Some("overloaded"));
            assert_eq!(error.retry_after(), None);
            assert!(error.is_command_retry_safe());
        }
    }

    #[test]
    fn a_delay_does_not_reclassify_other_problems() {
        let decode = |slug| {
            MunariumError::from_problem(
                503,
                Some(Duration::from_secs(1)),
                &serde_json::json!({"type": slug}),
            )
        };
        assert!(matches!(
            decode("run-locked"),
            MunariumError::RunLocked { .. }
        ));
        assert!(matches!(
            decode("unknown"),
            MunariumError::Unexpected { .. }
        ));
    }

    #[test]
    fn deferred_problems_keep_their_slug_and_never_replay() {
        for slug in [
            "daily-cap-reached",
            "extraction-deferred",
            "mcp-allowance-exhausted",
        ] {
            for delay in [None, Some(Duration::from_secs(86400))] {
                let error =
                    MunariumError::from_problem(429, delay, &serde_json::json!({"type": slug}));
                assert!(matches!(error, MunariumError::WithProblemDetails { .. }));
                assert_eq!(error.slug(), Some(slug));
                assert!(matches!(error.problem(), MunariumError::Unexpected { .. }));
                assert_eq!(error.retry_after(), delay);
                assert!(!error.is_transient());
                assert!(!error.is_command_retry_safe());
            }
        }
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn grpc_retains_rate_limit_delay() {
        use tonic_types::{ErrorDetails, StatusExt};
        let mut details = ErrorDetails::new();
        details
            .set_error_info(
                "rate-limited",
                "mmp.ioka.io",
                std::collections::HashMap::new(),
            )
            .set_retry_info(Some(Duration::from_secs(60)));
        let error = from_status(tonic::Status::with_error_details(
            tonic::Code::ResourceExhausted,
            "busy",
            details,
        ));
        assert!(
            matches!(error, MunariumError::RateLimited { retry_after: Some(d), .. }
            if d == Duration::from_secs(60))
        );
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn grpc_retry_guidance_decodes_on_typed_errors() {
        use tonic_types::{ErrorDetails, StatusExt};
        let details = ErrorDetails::with_error_info(
            "head-conflict",
            "mmp.ioka.io",
            std::collections::HashMap::from([
                ("retryable".into(), "false".into()),
                ("retry_action".into(), "reread".into()),
            ]),
        );
        let err = from_status(tonic::Status::with_error_details(
            tonic::Code::Aborted,
            "head conflict",
            details,
        ));
        assert!(matches!(err, MunariumError::HeadConflict { .. }));
        assert_eq!(err.retryable(), Some(false));
        assert_eq!(err.retry_action(), Some("reread"));
    }

    #[test]
    fn problem_head_conflict_decodes_extensions() {
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/head-conflict",
            "title": "optimistic head conflict",
            "status": 409,
            "detail": "head conflict: expected seq 3, actual 7",
            "expected": 3,
            "actual": 7,
        });
        match MunariumError::from_problem(409, None, &body) {
            MunariumError::HeadConflict {
                expected: 3,
                actual: 7,
                ..
            } => {}
            other => panic!("expected HeadConflict, got {other:?}"),
        }
    }

    #[test]
    fn problem_policy_rejection_carries_findings() {
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/policy-rejection",
            "title": "policy rejection", "status": 422,
            "gate_findings": [
                {"rule_id": "gate.ledger-conflict", "severity": "block", "message": "boom"}
            ],
        });
        match MunariumError::from_problem(422, None, &body) {
            MunariumError::PolicyRejection {
                findings,
                findings_total,
                findings_truncated,
            } => {
                assert_eq!(findings.len(), 1);
                assert_eq!(findings[0].rule_id, "gate.ledger-conflict");
                assert_eq!(findings_total, 1);
                assert!(!findings_truncated);
            }
            other => panic!("expected PolicyRejection, got {other:?}"),
        }
    }

    #[test]
    fn problem_auth_slugs_map_to_typed_errors() {
        for (slug, status) in [("unauthenticated", 401u16), ("forbidden", 403)] {
            let body = serde_json::json!({
                "type": format!("https://munarium.ioka.io/problems/{slug}"),
                "title": slug, "status": status, "detail": "nope",
            });
            let err = MunariumError::from_problem(status, None, &body);
            assert_eq!(err.slug(), Some(slug), "{err:?}");
        }
    }

    #[test]
    fn m7_identity_slugs_map_by_status_class() {
        let cases = [
            ("uid-required", 400u16, "invalid-input"),
            ("uid-mismatch", 403, "forbidden"),
            ("token-expired", 401, "unauthenticated"),
            ("token-revoked", 401, "unauthenticated"),
            ("scope-missing", 403, "forbidden"),
            ("override-not-allowed", 403, "forbidden"),
            ("removal-not-confirmed", 409, "invalid-input"),
            ("runbook-removed", 410, "not-found"),
            ("session-not-open", 409, "invalid-input"),
            ("authoring-draft-invalid", 409, "invalid-input"),
        ];
        for (slug, status, expected_kind) in cases {
            let body = serde_json::json!({
                "type": format!("https://munarium.ioka.io/problems/{slug}"),
                "title": slug, "status": status, "detail": "d",
            });
            let err = MunariumError::from_problem(status, None, &body);
            assert_eq!(
                err.slug(),
                Some(expected_kind),
                "{slug} should map to {expected_kind}, got {err:?}"
            );
        }
    }

    #[test]
    fn problem_not_found_uses_kind_and_id() {
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/not-found",
            "title": "not found", "status": 404,
            "detail": "not found: claim c-1", "kind": "claim", "id": "c-1",
        });
        match MunariumError::from_problem(404, None, &body) {
            MunariumError::NotFound { kind, id } => {
                assert_eq!((kind.as_str(), id.as_str()), ("claim", "c-1"));
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn only_minute_quota_with_a_delay_allows_repeating_a_command() {
        for (quota, delay, repeats) in [
            ("requests_per_minute", Some(3), true),
            ("requests_per_minute", None, false),
            ("ingested_bytes_per_day", Some(1), false),
            ("stored_bytes", Some(2), false),
            ("unknown", Some(1), false),
        ] {
            let body = serde_json::json!({"type":"quota-exceeded","quota":quota});
            let delay = delay.map(Duration::from_secs);
            let err = MunariumError::from_problem(429, delay, &body);
            assert_eq!(err.slug(), Some("quota-exceeded"));
            assert_eq!(err.retry_after(), delay);
            assert_eq!(err.is_transient(), repeats);
            assert_eq!(err.is_command_retry_safe(), repeats);
        }
    }

    #[test]
    fn overloaded_is_typed_and_transient() {
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/overloaded",
            "title": "overloaded", "status": 503, "detail": "drain",
        });
        let err = MunariumError::from_problem(503, None, &body);
        assert!(matches!(err, MunariumError::Overloaded { .. }), "{err:?}");
        assert!(err.is_transient());
        // An unknown slug on a 5xx gateway status is also transient.
        let raw = serde_json::json!({"type": "x", "status": 503});
        assert!(MunariumError::from_problem(503, None, &raw).is_transient());
    }

    #[test]
    fn rate_limited_carries_retry_after() {
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/rate-limited",
            "title": "rate limited", "status": 429, "detail": "tpm cap",
        });
        match MunariumError::from_problem(429, Some(Duration::from_secs(7)), &body) {
            MunariumError::RateLimited {
                retry_after: Some(d),
                ..
            } => assert_eq!(d, Duration::from_secs(7)),
            other => panic!("expected RateLimited with retry_after, got {other:?}"),
        }
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn grpc_error_info_round_trip() {
        use tonic_types::{ErrorDetails, StatusExt};
        let mut details = ErrorDetails::new();
        let mut md = std::collections::HashMap::new();
        md.insert("expected".to_string(), "3".to_string());
        md.insert("actual".to_string(), "7".to_string());
        details.set_error_info("head-conflict", "mmp.ioka.io", md);
        let status = tonic::Status::with_error_details(
            tonic::Code::Aborted,
            "head conflict: expected seq 3, actual 7",
            details,
        );
        match from_status(status) {
            MunariumError::HeadConflict {
                expected: 3,
                actual: 7,
                ..
            } => {}
            other => panic!("expected HeadConflict from ErrorInfo, got {other:?}"),
        }
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn grpc_future_severity_keeps_known_findings_and_truncation() {
        use crate::dto::SeverityDto;
        let mut metadata = std::collections::HashMap::from([
            (
                "gate_findings".to_owned(),
                serde_json::json!([
                    {"rule_id":"a", "severity":"warn", "message":"first"},
                    {"rule_id":"b", "severity":"future", "message":"second", "extra":true}
                ])
                .to_string(),
            ),
            ("findings_total".to_owned(), "7".to_owned()),
            ("findings_truncated".to_owned(), "true".to_owned()),
        ]);
        let problem = ProblemExt::from_metadata(&metadata);
        assert_eq!(problem.findings_total, Some(7));
        assert!(problem.findings_truncated);
        assert_eq!(problem.gate_findings.len(), 2);
        assert_eq!(problem.gate_findings[0].severity, SeverityDto::Warn);
        assert_eq!(problem.gate_findings[1].severity, SeverityDto::Block);

        metadata.insert(
            "gate_findings".to_owned(),
            r#"[{"rule_id":"b","severity":true,"message":"invalid"}]"#.to_owned(),
        );
        assert!(ProblemExt::from_metadata(&metadata)
            .gate_findings
            .is_empty());
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn grpc_truncated_findings_are_marked() {
        use tonic_types::{ErrorDetails, StatusExt};
        let mut details = ErrorDetails::new();
        let mut md = std::collections::HashMap::new();
        md.insert(
            "gate_findings".to_string(),
            r#"[{"rule_id":"gate.ledger-conflict","severity":"block","message":"m"}]"#.to_string(),
        );
        md.insert("findings_total".to_string(), "40".to_string());
        md.insert("findings_truncated".to_string(), "true".to_string());
        details.set_error_info("policy-rejection", "mmp.ioka.io", md);
        let status = tonic::Status::with_error_details(
            tonic::Code::FailedPrecondition,
            "policy rejection: 40 finding(s)",
            details,
        );
        match from_status(status) {
            MunariumError::PolicyRejection {
                findings,
                findings_total: 40,
                findings_truncated: true,
            } => assert_eq!(findings.len(), 1),
            other => panic!("expected truncated PolicyRejection, got {other:?}"),
        }
    }

    #[cfg(feature = "grpc")]
    #[test]
    fn grpc_aborted_without_details_is_still_a_head_conflict() {
        let status = tonic::Status::new(tonic::Code::Aborted, "conflict via intermediary");
        match from_status(status) {
            MunariumError::HeadConflict {
                expected: 0,
                actual: 0,
                ..
            } => {}
            other => panic!("expected HeadConflict fallback, got {other:?}"),
        }
    }

    #[test]
    fn run_locked_is_typed_and_transient_but_never_command_safe() {
        // Before this slug was mapped it decoded as Unexpected — hiding
        // that the request was rejected pre-execution and a later re-run
        // succeeds once the lock clears.
        let body = serde_json::json!({
            "type": "https://munarium.ioka.io/problems/run-locked",
            "title": "run locked", "status": 409,
            "detail": "run run-1 holds the lock",
        });
        let err = MunariumError::from_problem(409, None, &body);
        assert!(matches!(err, MunariumError::RunLocked { .. }), "{err:?}");
        assert_eq!(err.slug(), Some("run-locked"));
        assert!(
            !err.is_transient(),
            "a run lock is held for a whole run — pace yourself, like RateLimited; \
             auto-retry with sub-second jitter would be futile churn"
        );
        assert!(
            !err.is_command_retry_safe(),
            "no command draws run-locked; keep it out of the command class"
        );
    }

    #[test]
    fn a_possibly_delivered_command_is_not_retry_safe() {
        // The server records an idempotency key only AFTER the command
        // completes, so re-sending could execute it twice.
        let delivered = MunariumError::Transport {
            detail: "read timeout".into(),
            may_have_reached_server: true,
        };
        assert!(delivered.is_transient(), "reads still retry it");
        assert!(!delivered.is_command_retry_safe());

        let never_left = MunariumError::Transport {
            detail: "connection refused".into(),
            may_have_reached_server: false,
        };
        assert!(never_left.is_command_retry_safe());

        // Load-shed happens BEFORE execution, so it is safe either way.
        assert!(MunariumError::Overloaded {
            detail: "shed".into(),
            retryable: None,
            retry_action: None,
        }
        .is_command_retry_safe());
    }

    #[test]
    fn deadline_expiry_decodes_as_transport_on_both_spellings() {
        for code in [
            tonic::Code::Cancelled,
            tonic::Code::DeadlineExceeded,
            tonic::Code::Unavailable,
        ] {
            let err = from_status(tonic::Status::new(code, "timeout expired"));
            assert!(
                matches!(err, MunariumError::Transport { .. }),
                "{code:?} must classify as transport, not unexpected"
            );
            assert!(err.is_transient(), "{code:?} must be retryable for reads");
            assert!(
                !err.is_command_retry_safe(),
                "{code:?} may have reached the server"
            );
        }
    }

    #[test]
    fn retry_after_accepts_both_wire_forms() {
        assert_eq!(
            crate::rest::parse_retry_after("30"),
            Some(std::time::Duration::from_secs(30))
        );
        // The HTTP-date form is what an intermediary emits; a past date
        // yields zero rather than being discarded.
        assert_eq!(
            crate::rest::parse_retry_after("Wed, 21 Oct 1998 07:28:00 GMT"),
            Some(std::time::Duration::ZERO)
        );
        assert_eq!(crate::rest::parse_retry_after("soon"), None);
    }
}
