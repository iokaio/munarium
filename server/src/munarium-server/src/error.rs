// SPDX-License-Identifier: Apache-2.0
//! Central error mapping: one kernel error surface -> problem+json (REST)
//! and tonic::Status (gRPC). Registry: docs/api/errors.md.
//!
//! gRPC statuses carry structured details in `grpc-status-details-bin`
//! (google.rpc.Status with a google.rpc.ErrorInfo detail): `reason` is the
//! problem slug, `domain` is "mmp.ioka.io", and `metadata` carries the same
//! extension member NAMES as the REST problem+json (expected/actual on
//! head-conflict, gate_findings on policy-rejection, shape_ref on
//! shape-violation, kind/id on not-found) — clients never parse English
//! error text.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use munarium_api_conv::{convert, Convert};
use munarium_api_types::Problem;
use munarium_core::KernelError;
use tonic_types::{ErrorDetails, StatusExt};

const BASE: &str = "https://munarium.ioka.io/problems";

/// ClearView R11: typed retry guidance, keyed by problem slug
/// and carried identically as the REST `retryable`/`retry_action` members and
/// the gRPC `ErrorInfo` metadata keys of the same names.
///
/// - `repeat` (`retryable: true`): the server rejected the request before
///   any handler ran, so the identical request may be repeated after any
///   `Retry-After`. Load shedding and an explicit minute quota refusal
///   provide that guarantee. The quota slug by itself never does.
/// - `retry_later`: the condition is transient, but this response does not
///   prove the request had no effect. Repeat only a safe read or a request
///   under a documented idempotency key; otherwise decide again later.
/// - `reread`: read current state and make a new decision; never replay.
/// - `inspect_outcome`: the outcome is unknown. Inspect the recorded outcome
///   before authorizing anything new; never replay automatically.
///
/// Every other slug carries no guidance, and an absent or unrecognized action
/// authorizes no automated replay. `retryable` is never `true` without
/// `repeat`.
pub(crate) fn retry_hint(slug: &str) -> Option<(bool, &'static str)> {
    match slug {
        "overloaded" => Some((true, "repeat")),
        "quota-exceeded"
        | "rate-limited"
        | "extraction-deferred"
        | "daily-cap-reached"
        | "run-locked"
        | "issuer-keys-unavailable"
        | "originals-paused"
        | "database-busy"
        | "datastore-unavailable"
        | "inference-stage-unavailable"
        | "compute-unavailable"
        | "compute-timeout"
        | "mcp-audit-unavailable"
        | "mcp-allowance-exhausted"
        | "mcp-accounting-unavailable" => Some((false, "retry_later")),
        "head-conflict" | "inference-not-qualified" => Some((false, "reread")),
        "command-unresolved" => Some((false, "inspect_outcome")),
        _ => None,
    }
}

/// A search Server without a free place refuses inside an operation that may
/// have paid for something before. Only at admission is a repeat free.
fn kernel_retry_hint(e: &KernelError) -> Option<(bool, &'static str)> {
    match e {
        KernelError::Overloaded(_) => Some((false, "retry_later")),
        _ => retry_hint(slug(e)),
    }
}

/// Add the R11 members to a REST problem.
fn with_retry_hint(hint: Option<(bool, &'static str)>, mut problem: Problem) -> Problem {
    if let Some((retryable, action)) = hint {
        problem.retryable = Some(retryable);
        problem.retry_action = Some(action.to_string());
    }
    problem
}

/// Add the R11 keys to gRPC `ErrorInfo` metadata.
fn insert_retry_hint(
    hint: Option<(bool, &'static str)>,
    metadata: &mut std::collections::HashMap<String, String>,
) {
    if let Some((retryable, action)) = hint {
        metadata.insert("retryable".into(), retryable.to_string());
        metadata.insert("retry_action".into(), action.to_string());
    }
}
/// The ErrorInfo domain for every munarium-emitted gRPC error detail.
const ERROR_DOMAIN: &str = "mmp.ioka.io";

#[derive(Debug, Clone)]
pub enum ApiError {
    Mesh(KernelError),
    /// platform: server-emitted problems that are not kernel errors (uid contract,
    /// token lifecycle, override policy). Same registry, own slugs.
    Custom(CustomError),
}

impl From<KernelError> for ApiError {
    fn from(e: KernelError) -> Self {
        Self::Mesh(e)
    }
}

/// The text of an error as a CLIENT may see it inside a 200 response (a
/// per-item ingest result, a bulk file's `error` column). A storage error's
/// message is the driver's — table, column and constraint names — and is
/// logged here instead; every other class is written for the caller.
pub(crate) fn client_facing_error(e: &ApiError) -> String {
    match e {
        ApiError::Mesh(KernelError::Storage(_)) => {
            tracing::warn!(error = %e, "storage error behind a per-item result");
            "storage error; see the server log".to_string()
        }
        other => other.to_string(),
    }
}

impl From<CustomError> for ApiError {
    fn from(e: CustomError) -> Self {
        Self::Custom(e)
    }
}

/// A problem outside the KernelError surface. `slug` is registered in
/// docs/api/errors.md exactly like the kernel slugs; gRPC carries it as the
/// ErrorInfo `reason` with the same domain.
#[derive(Debug, Clone)]
pub struct CustomError {
    pub slug: &'static str,
    pub status: StatusCode,
    pub code: tonic::Code,
    pub title: &'static str,
    pub detail: String,
}

impl CustomError {
    pub fn uid_required() -> Self {
        Self {
            slug: "uid-required",
            status: StatusCode::BAD_REQUEST,
            code: tonic::Code::InvalidArgument,
            title: "uid required",
            detail: "X-Munarium-Uid header (REST) / munarium-uid metadata (gRPC) is required on every /v1 request".into(),
        }
    }

    pub fn uid_mismatch(header_uid: &str, token_sub: &str) -> Self {
        Self {
            slug: "uid-mismatch",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "uid mismatch",
            detail: format!(
                "asserted uid '{header_uid}' does not match the access token subject '{token_sub}'"
            ),
        }
    }

    pub fn token_expired() -> Self {
        Self {
            slug: "token-expired",
            status: StatusCode::UNAUTHORIZED,
            code: tonic::Code::Unauthenticated,
            title: "access token expired",
            detail: "the access token has expired; request a new one from the management plane"
                .into(),
        }
    }

    pub fn token_revoked() -> Self {
        Self {
            slug: "token-revoked",
            status: StatusCode::UNAUTHORIZED,
            code: tonic::Code::Unauthenticated,
            title: "access token revoked",
            detail: "the access token has been revoked".into(),
        }
    }

    pub fn override_not_allowed(provider: &str, runbook_ref: &str) -> Self {
        Self {
            slug: "override-not-allowed",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "model override not allowed",
            detail: format!(
                "runbook '{runbook_ref}' does not permit overriding to provider '{provider}' (models.allowOverrides)"
            ),
        }
    }

    pub fn authoring_draft_invalid(detail: String) -> Self {
        Self {
            slug: "authoring-draft-invalid",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "authoring draft invalid",
            detail,
        }
    }

    pub fn removal_not_confirmed(detail: String) -> Self {
        Self {
            slug: "removal-not-confirmed",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "removal requires the double-pass confirmation",
            detail,
        }
    }

    pub fn runbook_removed(runbook_ref: &str) -> Self {
        Self {
            slug: "runbook-removed",
            status: StatusCode::GONE,
            code: tonic::Code::NotFound,
            title: "runbook removed",
            detail: format!(
                "runbook '{runbook_ref}' has been removed (soft; its data is retained)"
            ),
        }
    }

    // ---- the sealed evidence plane ------------------------------

    /// 403: the caller does not dominate the artifact's authorization class.
    ///
    /// The detail deliberately says nothing about WHAT the artifact is — not
    /// its source, not its class, not even that the class is higher rather
    /// than differently-compartmented. An under-cleared caller learning "this
    /// exists and is above you" is a disclosure; the point of the class is
    /// that the artifact is invisible, not merely unreadable.
    pub fn evidence_forbidden() -> Self {
        Self {
            slug: "evidence-forbidden",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "evidence not accessible",
            detail: "this session does not dominate the artifact's authorization class".into(),
        }
    }

    /// 410: retention purged the bytes. The metadata row survives precisely so
    /// this is distinguishable from `not-found` — a citation to expired
    /// evidence is an honest statement about a retention policy, whereas a 404
    /// reads as though the citation had been fabricated.
    pub fn evidence_expired(evidence_id: &str) -> Self {
        Self {
            slug: "evidence-expired",
            status: StatusCode::GONE,
            code: tonic::Code::NotFound,
            title: "evidence expired",
            detail: format!(
                "evidence '{evidence_id}' was purged under its retention policy; \
                 its manifest is retained but its rows are gone"
            ),
        }
    }

    pub fn evidence_delete_retry() -> Self {
        Self{
            slug:"evidence-delete-retry",
            status:StatusCode::CONFLICT,
            code:tonic::Code::FailedPrecondition,
            title:"evidence deletion requires a retry",
            detail:"The bytes are still present. Repeat DELETE after the operator retires the old copies.".into(),
        }
    }

    /// 409: the artifact is under legal hold and cannot be deleted.
    ///
    /// The refusal that makes a hold mean something. Distinct from
    /// `evidence-expired`: that one says the bytes are already gone, this one
    /// says they are deliberately being kept.
    pub fn evidence_on_hold(evidence_id: &str) -> Self {
        Self {
            slug: "evidence-on-hold",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "evidence on legal hold",
            detail: format!(
                "evidence '{evidence_id}' is under legal hold and cannot be purged; \
                 lift the hold first if the hold no longer applies"
            ),
        }
    }

    /// 409: the artifact exists but its bytes were never committed. A pending
    /// artifact is not evidence yet, and saying so beats returning an empty
    /// result that reads like a complete one.
    pub fn evidence_not_committed(evidence_id: &str) -> Self {
        Self {
            slug: "evidence-not-committed",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "evidence not committed",
            detail: format!(
                "evidence '{evidence_id}' has a manifest but no committed bytes; \
                 complete the grant flow before resolving it"
            ),
        }
    }

    /// 409: the committed bytes do not hash to what the manifest declared.
    /// Fails closed — nothing is stored, because an artifact whose bytes are
    /// not the bytes it claims is worse than no artifact.
    pub fn evidence_hash_mismatch(detail: String) -> Self {
        Self {
            slug: "evidence-hash-mismatch",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "evidence hash mismatch",
            detail,
        }
    }

    /// 422: a sealed CSV artifact cannot be decoded into rows under its
    /// manifest schema (invalid UTF-8, malformed CSV syntax, missing header,
    /// header or row width mismatch, or duplicate manifest column names).
    pub fn evidence_malformed(detail: String) -> Self {
        Self {
            slug: "evidence-malformed",
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: tonic::Code::InvalidArgument,
            title: "evidence malformed",
            detail,
        }
    }

    /// 403: the upload grant is unknown, expired, already spent, or belongs to
    /// a different artifact. One slug for all four on purpose — distinguishing
    /// them would let a caller probe for valid grant ids.
    pub fn evidence_grant_invalid() -> Self {
        Self {
            slug: "evidence-grant-invalid",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "evidence grant invalid",
            detail: "the upload grant is unknown, expired, already used, or not for this artifact"
                .into(),
        }
    }

    /// 413: the artifact is larger than the inline path accepts. Names the
    /// grant flow, so the caller is told what to do rather than only what
    /// failed.
    pub fn evidence_too_large(bytes: usize, cap: usize) -> Self {
        Self {
            slug: "result-too-large",
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: tonic::Code::ResourceExhausted,
            title: "result too large",
            detail: format!(
                "{}; direct Server callers can use the grant flow (POST /v1/evidence without bytes, PUT .../bytes, then POST .../commit)",
                munarium_limits::Limit::SealBytes.refusal(cap as u64, Some(bytes as u64))
            ),
        }
    }

    pub fn scope_missing(scope: &str) -> Self {
        Self {
            slug: "scope-missing",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "scope missing",
            detail: format!("the access token does not carry the '{scope}' scope"),
        }
    }

    /// 403: the token's `mcp_sets` claim does not grant entry to the requested
    /// MCP tool set. Constant detail so callers without the grant cannot tell
    /// whether a set exists.
    pub fn mcp_set_not_granted() -> Self {
        Self {
            slug: "mcp-set-not-granted",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "MCP tool set not granted",
            detail: "the access token does not grant entry to this MCP tool set".into(),
        }
    }

    /// 404: the token grants the MCP tool set, but the set is not currently
    /// served (unknown, disabled, retired, empty, over the tool limit, or the
    /// disallowed `/mcp/research` alias). Constant detail; the server log and
    /// metric label carry the specific cause.
    pub fn mcp_set_unavailable() -> Self {
        Self {
            slug: "mcp-set-unavailable",
            status: StatusCode::NOT_FOUND,
            code: tonic::Code::NotFound,
            title: "MCP tool set unavailable",
            detail: "this MCP tool set is not available".into(),
        }
    }

    /// 409: a turn (or other lifecycle action) against a session that is no
    /// longer open (2026-08-17, with the close-session endpoint — §13 entry
    /// 11). The extensions carry the actual state so clients can
    /// distinguish closed from expired without parsing text.
    pub fn session_not_open(state: &str) -> Self {
        Self {
            slug: "session-not-open",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "session is not open",
            detail: format!("session is {state}; open a new session to continue"),
        }
    }

    /// 424: a REQUIRED evidence layer produced nothing, so the turn refuses
    /// rather than answering from an incomplete hierarchy.
    ///
    /// The detail names the LAYER and its refusal code, never the layer's
    /// sources. A caller who cannot see a source must not learn it exists
    /// from the shape of a refusal — the hidden-required-layer rule. A layer
    /// name is the runbook author's word, and safe; a source name may be a
    /// customer table the caller has no clearance for.
    pub fn required_layer_unavailable(layer: &str, refusal_code: &str) -> Self {
        Self {
            slug: "required-evidence-unavailable",
            status: StatusCode::FAILED_DEPENDENCY,
            code: tonic::Code::FailedPrecondition,
            title: "required evidence unavailable",
            detail: format!(
                "the '{layer}' evidence layer is required for this profile and did not                  produce evidence ({refusal_code}); refusing rather than answering                  from an incomplete hierarchy"
            ),
        }
    }

    /// 424 under an explicit ClearView C1 availability policy: the answer
    /// requires evidence from a member collection that could not be searched
    /// (`require`, or no member completed under `report`). Same slug as a
    /// required hierarchy layer, because the caller's recovery is the same.
    /// The collection is one the session can see; a hidden collection is
    /// never searched, so it can never be named here.
    pub fn required_collection_unavailable(collection: &str, reason: &str) -> Self {
        Self {
            slug: "required-evidence-unavailable",
            status: StatusCode::FAILED_DEPENDENCY,
            code: tonic::Code::FailedPrecondition,
            title: "required evidence unavailable",
            detail: format!(
                "collection '{collection}' was unavailable ({reason}) and this read \
                 requires its evidence; refusing rather than answering from a partial read"
            ),
        }
    }

    /// 400: the turn named a research profile the pinned runbook does not
    /// declare. Fails closed — silently falling back to the document path
    /// would answer a different question than the caller asked.
    pub fn unknown_research_profile(profile: &str) -> Self {
        Self {
            slug: "unknown-research-profile",
            status: StatusCode::BAD_REQUEST,
            code: tonic::Code::InvalidArgument,
            title: "unknown research profile",
            detail: format!("this session's runbook declares no research profile '{profile}'"),
        }
    }

    /// MCP (A6): the durable admission record was not confirmed, so the
    /// tool did not run. Content-free on purpose.
    pub fn mcp_audit_unavailable() -> Self {
        Self {
            slug: "mcp-audit-unavailable",
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: tonic::Code::Unavailable,
            title: "MCP audit admission unavailable",
            detail: "the durable audit admission for this tool call was not confirmed, so the \
                     tool did not run; a keyed call may be recovered with the same key"
                .into(),
        }
    }

    /// MCP: the tool or argument form is not offered to this caller on this
    /// deployment (paid tools disabled, recovery-only mode).
    pub fn mcp_tool_unavailable(detail: &str) -> Self {
        Self {
            slug: "mcp-tool-unavailable",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "MCP tool form unavailable",
            detail: detail.into(),
        }
    }

    /// MCP §5.3: the operation key was already used for different arguments.
    pub fn mcp_operation_conflict() -> Self {
        Self {
            slug: "mcp-operation-conflict",
            status: StatusCode::CONFLICT,
            code: tonic::Code::FailedPrecondition,
            title: "operation key reused with different arguments",
            detail: "this operation key already identifies a call with different arguments; \
                     recover it with the key alone, or choose a new key for new work"
                .into(),
        }
    }

    /// MCP §5.3: the operation key cannot admit new work (expired, beyond the
    /// validity window, or too short for the work deadline).
    pub fn mcp_operation_key_invalid(detail: &str) -> Self {
        Self {
            slug: "mcp-operation-key-invalid",
            status: StatusCode::BAD_REQUEST,
            code: tonic::Code::InvalidArgument,
            title: "operation key cannot admit work",
            detail: detail.into(),
        }
    }

    /// 413: the largest reply of this read does not fit into the request
    /// memory of one Server, so waiting does not help.
    pub fn reply_above_memory(pool: u64, size: usize, smaller: &str) -> Self {
        Self::mcp_result_too_large(format!(
            "the reply may need {size} bytes of memory: {}. {smaller}, or raise {}",
            munarium_limits::Limit::RequestMemory.refusal(pool, Some(size as u64)),
            crate::settings::REQUEST_MEMORY_BYTES.name,
        ))
    }

    /// MCP: a tool result over `MUNARIUM_MCP_RESULT_MAX_BYTES`.
    pub fn mcp_result_too_large(detail: String) -> Self {
        Self {
            slug: "result-too-large",
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: tonic::Code::ResourceExhausted,
            title: "result too large",
            detail,
        }
    }

    /// 503 load shed: the instance is at MUNARIUM_MAX_CONCURRENCY. Registered
    /// in errors.md since the milestone as "reserved: not yet emitted" — emitted for
    /// real since 2026-08-17. REST responses also carry `Retry-After: 1`.
    pub fn at_capacity(limit: munarium_limits::Limit, bound: usize) -> Self {
        let mut error = Self::overloaded();
        error.detail = format!(
            "{}. Retry after a short delay.",
            limit.refusal(bound as u64, None)
        );
        error
    }

    pub fn overloaded() -> Self {
        Self {
            slug: "overloaded",
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: tonic::Code::ResourceExhausted,
            title: "server overloaded",
            detail: "the instance is at its concurrency limit; retry after a short delay".into(),
        }
    }

    pub fn to_problem(&self) -> (StatusCode, Problem) {
        (
            self.status,
            with_retry_hint(
                retry_hint(self.slug),
                Problem {
                    problem_type: format!("{BASE}/{}", self.slug),
                    title: self.title.to_string(),
                    status: self.status.as_u16(),
                    detail: Some(self.detail.clone()),
                    gate_findings: None,
                    policy_citation: None,
                    expected: None,
                    actual: None,
                    shape_ref: None,
                    kind: None,
                    id: None,
                    retryable: None,
                    retry_action: None,
                },
            ),
        )
    }

    pub fn to_status(&self) -> tonic::Status {
        let mut details = ErrorDetails::new();
        let mut metadata = std::collections::HashMap::<String, String>::new();
        tracing::info!(target: "munarium_refusals",
            {event.name = crate::logging::PROBLEM,
            error.code = self.slug},
            "RPC refused"
        );
        insert_retry_hint(retry_hint(self.slug), &mut metadata);
        details.set_error_info(self.slug, ERROR_DOMAIN, metadata);
        set_retry_info(&mut details, retry_after(self.slug));
        tonic::Status::with_error_details(self.code, self.detail.clone(), details)
    }
}

/// Sentinel prefix for the lease of a run (2026-08-17): op-layer code speaks
/// KernelError only, so a run that another Server executes surfaces as
/// InvalidInput carrying this prefix, and the two transport converters below
/// promote it to the `run-locked` slug at 409/ABORTED — the same
/// promote-at-the-boundary pattern the token-lifecycle sentinels use
/// (state.rs).
pub const RUN_LOCKED_PREFIX: &str = munarium_store_pg::run_leases::LOCKED_PREFIX;

pub const COMMAND_UNRESOLVED_PREFIX: &str = "command-unresolved: ";

fn command_unresolved(e: &KernelError) -> Option<CustomError> {
    let KernelError::InvalidInput(message) = e else {
        return None;
    };
    Some(CustomError {
        slug: "command-unresolved",
        status: StatusCode::CONFLICT,
        // ABORTED can be interpreted as a retryable head conflict by older
        // clients. An ambiguous effect must never encourage automatic retry.
        code: tonic::Code::FailedPrecondition,
        title: "command outcome is unresolved",
        detail: message.strip_prefix(COMMAND_UNRESOLVED_PREFIX)?.into(),
    })
}

/// The MCP generation sentinels (ClearView A2/A8, `mcp_generation`): raised
/// only under an MCP tool dispatch, promoted here like `daily-cap`.
fn mcp_generation_error(e: &KernelError) -> Option<CustomError> {
    use crate::mcp_generation::{ACCOUNTING_PREFIX, ALLOWANCE_PREFIX, NOT_AUTHORIZED_PREFIX};
    match e {
        KernelError::Forbidden(m) => Some(CustomError {
            slug: "mcp-generation-not-authorized",
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "MCP generation is not authorized",
            detail: m.strip_prefix(NOT_AUTHORIZED_PREFIX)?.into(),
        }),
        KernelError::RateLimited(m) => Some(CustomError {
            slug: "mcp-allowance-exhausted",
            status: StatusCode::TOO_MANY_REQUESTS,
            code: tonic::Code::ResourceExhausted,
            title: "MCP token allowance exhausted",
            detail: m.strip_prefix(ALLOWANCE_PREFIX)?.into(),
        }),
        KernelError::Storage(m) => Some(CustomError {
            slug: "mcp-accounting-unavailable",
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: tonic::Code::Unavailable,
            title: "MCP generation accounting unavailable",
            detail: m.strip_prefix(ACCOUNTING_PREFIX)?.into(),
        }),
        _ => None,
    }
}

/// No connection became free in time. The Server and the database work, they
/// only have more to do than the pool allows.
fn database_busy(e: &KernelError) -> Option<CustomError> {
    let KernelError::Storage(message) = e else {
        return None;
    };
    message
        .contains("pool timed out while waiting for an open connection")
        .then(|| CustomError {
            slug: "database-busy",
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: tonic::Code::Unavailable,
            title: "no database connection became free in time",
            detail: "every database connection of this Server was in use for too long; \
                     repeat later, or raise MUNARIUM_DB_MAX_CONNS or add Servers"
                .into(),
        })
}

fn source_denied(e: &KernelError) -> Option<CustomError> {
    let KernelError::InvalidInput(message) = e else {
        return None;
    };
    Some(CustomError {
        slug: "source-denied",
        status: StatusCode::GONE,
        code: tonic::Code::FailedPrecondition,
        title: "source content is unavailable",
        detail: message
            .strip_prefix(munarium_store_pg::source_retention::DENIED_PREFIX)?
            .into(),
    })
}

/// Turns that the retention has removed are not shown as an empty session.
fn turns_removed(e: &KernelError) -> Option<CustomError> {
    let KernelError::InvalidInput(message) = e else {
        return None;
    };
    Some(CustomError {
        slug: "session-turns-removed",
        status: StatusCode::GONE,
        code: tonic::Code::FailedPrecondition,
        title: "the turns of the session are removed",
        detail: message
            .strip_prefix(munarium_store_pg::session_removal::REMOVED_PREFIX)?
            .into(),
    })
}

/// ClearView I1: a governed read refused because a required inference stage
/// could not run (`munarium_core::inference::refusal`).
fn inference_refusal(e: &KernelError) -> Option<CustomError> {
    Some(CustomError {
        slug: "inference-stage-unavailable",
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: tonic::Code::Unavailable,
        title: "a required inference stage is unavailable",
        detail: munarium_core::inference::refusal_detail(e)?.into(),
    })
}

/// ClearView IR-4: an inference management operation whose precondition
/// (probe, budget, built index, state) is not met.
fn inference_not_qualified(e: &KernelError) -> Option<CustomError> {
    let KernelError::InvalidInput(message) = e else {
        return None;
    };
    Some(CustomError {
        slug: "inference-not-qualified",
        status: StatusCode::CONFLICT,
        code: tonic::Code::FailedPrecondition,
        title: "inference precondition not met",
        detail: message
            .strip_prefix(crate::inference::NOT_QUALIFIED_PREFIX)?
            .into(),
    })
}

fn run_locked_detail(e: &KernelError) -> Option<&str> {
    match e {
        KernelError::InvalidInput(msg) => msg.strip_prefix(RUN_LOCKED_PREFIX),
        _ => None,
    }
}

/// Sentinel promoting a `RateLimited` into the `daily-cap-reached` problem
/// type (spending caps) — same promote-at-the-boundary pattern as run-locked.
/// A daily cap refusal is a 429 like a rate limit, but the client's recovery
/// differs (wait for midnight UTC or drop a tier, not retry in a minute), so
/// it earns its own slug.
pub const DAILY_CAP_PREFIX: &str = "daily-cap: ";

fn daily_cap_detail(e: &KernelError) -> Option<&str> {
    match e {
        KernelError::RateLimited(msg) => msg.strip_prefix(DAILY_CAP_PREFIX),
        _ => None,
    }
}

/// Both transports use the same admission and budget windows. The bridge
/// copies the actual header so crossing a clock tick cannot change the delay.
fn retry_after(slug: &str) -> Option<u64> {
    match slug {
        "overloaded" => Some(1),
        "database-busy" | "originals-paused" => Some(5),
        "daily-cap-reached" => Some(seconds_to_next_utc_midnight(chrono::Utc::now())),
        "rate-limited" | "extraction-deferred" | "mcp-allowance-exhausted" => Some(60),
        _ => None,
    }
}

pub(crate) fn set_retry_info(details: &mut ErrorDetails, seconds: Option<u64>) {
    if let Some(seconds) = seconds {
        details.set_retry_info(Some(std::time::Duration::from_secs(seconds)));
    }
}

/// Seconds from `now` to the next UTC midnight, at least 1. The date
/// arithmetic is checked: on chrono's last representable day there is no
/// next midnight, and the answer is the rest of that day rather than a panic
/// from `date + Days(1)` (P15/R32).
fn seconds_to_next_utc_midnight(now: chrono::DateTime<chrono::Utc>) -> u64 {
    use chrono::Timelike as _;
    let rest_of_day = 86_400 - i64::from(now.num_seconds_from_midnight());
    let seconds = now
        .date_naive()
        .checked_add_days(chrono::Days::new(1))
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map_or(rest_of_day, |midnight| {
            (midnight.and_utc() - now).num_seconds()
        });
    seconds.max(1) as u64
}

/// Serialize a DTO or record to JSON for a response or a stored column.
/// Serializing these types does not fail in practice; if it ever did, the
/// caller reports a storage error (a 500) instead of panicking a request
/// worker or persisting a `null` that reads as "no value" (P15/R32).
pub fn to_json<T: serde::Serialize + ?Sized>(
    value: &T,
    what: &str,
) -> std::result::Result<serde_json::Value, KernelError> {
    serde_json::to_value(value)
        .map_err(|e| KernelError::Storage(format!("{what} did not serialize: {e}")))
}

/// The problem slug — the one cross-transport error key (docs/api/errors.md).
pub fn slug(e: &KernelError) -> &'static str {
    match e {
        KernelError::HeadConflict { .. } => "head-conflict",
        KernelError::PolicyRejection { .. } => "policy-rejection",
        KernelError::ShapeViolation { .. } => "shape-violation",
        KernelError::IdempotencyMismatch => "idempotency-mismatch",
        KernelError::NotFound { .. } => "not-found",
        KernelError::InvalidInput(_) => "invalid-input",
        KernelError::Unauthenticated(_) => "unauthenticated",
        KernelError::Forbidden(_) => "forbidden",
        KernelError::RateLimited(_) => "rate-limited",
        KernelError::ExtractionDeferred(_) => "extraction-deferred",
        KernelError::Storage(_) => "storage-error",
        KernelError::DatastoreUnavailable(reason)
            if reason == munarium_store_pg::original_writers::PAUSED =>
        {
            "originals-paused"
        }
        KernelError::DatastoreUnavailable(_) => "datastore-unavailable",
        KernelError::Overloaded(_) => "overloaded",
        KernelError::ArtifactBlocked(_) => "artifact-blocked",
        KernelError::Provider(_) => "provider-error",
    }
}

/// The slug `to_problem` gives `e`, in the same order of precedence, without
/// building the problem (or logging a storage error's text). The console
/// names it and links it to the registry (ClearView U11).
pub(crate) fn problem_slug(e: &KernelError) -> &'static str {
    mcp_generation_error(e)
        .or_else(|| command_unresolved(e))
        .or_else(|| inference_refusal(e))
        .or_else(|| inference_not_qualified(e))
        .or_else(|| source_denied(e))
        .or_else(|| turns_removed(e))
        .or_else(|| database_busy(e))
        .map(|c| c.slug)
        .or_else(|| run_locked_detail(e).map(|_| "run-locked"))
        .or_else(|| daily_cap_detail(e).map(|_| "daily-cap-reached"))
        .unwrap_or_else(|| slug(e))
}

pub fn to_problem(e: &KernelError) -> (StatusCode, Problem) {
    if let Some(error) = mcp_generation_error(e) {
        return error.to_problem();
    }
    if let Some(error) = command_unresolved(e) {
        return error.to_problem();
    }
    if let Some(error) = inference_refusal(e).or_else(|| inference_not_qualified(e)) {
        return error.to_problem();
    }
    if let Some(error) = source_denied(e)
        .or_else(|| turns_removed(e))
        .or_else(|| database_busy(e))
    {
        return error.to_problem();
    }
    if let Some(detail) = run_locked_detail(e) {
        return CustomError {
            slug: "run-locked",
            status: StatusCode::CONFLICT,
            code: tonic::Code::Aborted,
            title: "run is executing elsewhere",
            detail: detail.to_string(),
        }
        .to_problem();
    }
    if let Some(detail) = daily_cap_detail(e) {
        return CustomError {
            slug: "daily-cap-reached",
            status: StatusCode::TOO_MANY_REQUESTS,
            code: tonic::Code::ResourceExhausted,
            title: "daily token cap reached",
            detail: detail.to_string(),
        }
        .to_problem();
    }
    let (status, title) = match e {
        KernelError::HeadConflict { .. } => (StatusCode::CONFLICT, "optimistic head conflict"),
        KernelError::PolicyRejection { .. } => {
            (StatusCode::UNPROCESSABLE_ENTITY, "policy rejection")
        }
        KernelError::ShapeViolation { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "shape violation"),
        KernelError::IdempotencyMismatch => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency key replayed with a different request",
        ),
        KernelError::NotFound { .. } => (StatusCode::NOT_FOUND, "not found"),
        KernelError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid input"),
        KernelError::Unauthenticated(_) => (StatusCode::UNAUTHORIZED, "unauthenticated"),
        KernelError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
        KernelError::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, "rate limited"),
        KernelError::ExtractionDeferred(_) => {
            (StatusCode::TOO_MANY_REQUESTS, "extraction deferred")
        }
        KernelError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage error"),
        // 503, not 500: the scope is temporarily unservable and retrying can
        // help (a warming replica, a re-verified artifact) -- and rollback to
        // PostgreSQL is an operator action, deliberately not a request-path
        // one.
        KernelError::DatastoreUnavailable(reason)
            if reason == munarium_store_pg::original_writers::PAUSED =>
        {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "original and evidence writes paused",
            )
        }
        KernelError::DatastoreUnavailable(_) => {
            (StatusCode::SERVICE_UNAVAILABLE, "datastore unavailable")
        }
        KernelError::Overloaded(_) => (StatusCode::SERVICE_UNAVAILABLE, "server overloaded"),
        // 409, not 503: the artifact's state, a fleet block, refuses the
        // operation, and waiting does not change it. Only a verified ART2
        // repair clears the block, so the slug carries no R11 retry hint.
        KernelError::ArtifactBlocked(_) => (StatusCode::CONFLICT, "artifact blocked"),
        KernelError::Provider(_) => (StatusCode::BAD_GATEWAY, "provider error"),
    };
    // A storage error's text is the driver's — table, column and constraint
    // names, occasionally connection detail — and belongs in the log with the
    // request id, not in the response body. Every other class carries a
    // message written for the caller.
    let detail = match e {
        KernelError::Storage(_) => {
            tracing::error!(error = %e, "storage error");
            "storage error; see the server log for this request id".to_string()
        }
        _ => e.to_string(),
    };
    let mut problem = Problem {
        problem_type: format!("{BASE}/{}", slug(e)),
        title: title.to_string(),
        status: status.as_u16(),
        detail: Some(detail),
        gate_findings: None,
        policy_citation: None,
        expected: None,
        actual: None,
        shape_ref: None,
        kind: None,
        id: None,
        retryable: None,
        retry_action: None,
    };
    match e {
        KernelError::HeadConflict { expected, actual } => {
            problem.expected = Some(*expected);
            problem.actual = Some(*actual);
        }
        KernelError::PolicyRejection { findings } => {
            problem.gate_findings = Some(findings.iter().map(convert).collect());
        }
        KernelError::ShapeViolation { shape_ref, .. } => {
            problem.shape_ref = Some(shape_ref.clone());
        }
        KernelError::NotFound { kind, id } => {
            problem.kind = Some((*kind).to_string());
            problem.id = Some(id.clone());
        }
        _ => {}
    }
    (status, with_retry_hint(kernel_retry_hint(e), problem))
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, problem) = match &self {
            ApiError::Mesh(e) => to_problem(e),
            ApiError::Custom(c) => c.to_problem(),
        };
        if let Some(code) = problem.problem_type.rsplit('/').next() {
            tracing::info!(target: "munarium_refusals",
                {event.name = crate::logging::PROBLEM,
                error.code = code},
                "request refused"
            );
        }
        let retry_after = problem
            .problem_type
            .rsplit('/')
            .next()
            .and_then(retry_after);
        let mut resp = (status, Json(problem)).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/problem+json"),
        );
        if let Some(secs) = retry_after {
            if let Ok(v) = axum::http::HeaderValue::from_str(&secs.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, v);
            }
        }
        resp
    }
}

impl ApiError {
    /// The gRPC mapping for either arm — used by the platform gRPC twins
    /// (grpc_platform.rs / grpc_data.rs, 2026-08-18).
    pub fn into_status(self) -> tonic::Status {
        match self {
            ApiError::Mesh(e) => to_status(&e),
            ApiError::Custom(c) => c.to_status(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Mesh(e) => write!(f, "{e}"),
            ApiError::Custom(c) => write!(f, "{}: {}", c.slug, c.detail),
        }
    }
}

pub fn to_status(e: &KernelError) -> tonic::Status {
    if let Some(error) = mcp_generation_error(e) {
        return error.to_status();
    }
    if let Some(error) = source_denied(e)
        .or_else(|| turns_removed(e))
        .or_else(|| database_busy(e))
    {
        return error.to_status();
    }
    use tonic::Code;
    if let Some(error) = command_unresolved(e) {
        return error.to_status();
    }
    if let Some(error) = inference_refusal(e).or_else(|| inference_not_qualified(e)) {
        return error.to_status();
    }
    if let Some(detail) = run_locked_detail(e) {
        return CustomError {
            slug: "run-locked",
            status: StatusCode::CONFLICT,
            code: Code::Aborted,
            title: "run is executing elsewhere",
            detail: detail.to_string(),
        }
        .to_status();
    }
    if let Some(detail) = daily_cap_detail(e) {
        return CustomError {
            slug: "daily-cap-reached",
            status: StatusCode::TOO_MANY_REQUESTS,
            code: Code::ResourceExhausted,
            title: "daily token cap reached",
            detail: detail.to_string(),
        }
        .to_status();
    }
    let code = match e {
        KernelError::HeadConflict { .. } => Code::Aborted,
        KernelError::PolicyRejection { .. }
        | KernelError::ShapeViolation { .. }
        | KernelError::ArtifactBlocked(_) => Code::FailedPrecondition,
        KernelError::IdempotencyMismatch | KernelError::InvalidInput(_) => Code::InvalidArgument,
        KernelError::Unauthenticated(_) => Code::Unauthenticated,
        KernelError::Forbidden(_) => Code::PermissionDenied,
        KernelError::RateLimited(_)
        | KernelError::ExtractionDeferred(_)
        | KernelError::Overloaded(_) => Code::ResourceExhausted,
        KernelError::NotFound { .. } => Code::NotFound,
        KernelError::Storage(_) => Code::Internal,
        KernelError::DatastoreUnavailable(_) => Code::Unavailable,
        KernelError::Provider(_) => Code::Unavailable,
    };

    // Metadata keys use the SAME names as the REST problem+json extension
    // members (expected, actual, gate_findings, shape_ref, kind, id) so a
    // client's error mapping is one table across both transports.
    let mut metadata: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    match e {
        KernelError::HeadConflict { expected, actual } => {
            metadata.insert("expected".into(), expected.to_string());
            metadata.insert("actual".into(), actual.to_string());
        }
        KernelError::PolicyRejection { findings } => {
            // gate_findings is a JSON array of GateFindingDto — identical
            // shape to the REST member. The details ride an HTTP/2 trailer
            // and peers enforce a max header-list size (commonly 8–16 KiB).
            // The trailer carries the BASE64 of the encoded Status (~4/3
            // inflation) plus the other metadata, so budget the raw JSON at
            // 4 KiB; findings_total always carries the real count and
            // findings_truncated marks a capped list.
            const FINDINGS_BYTE_BUDGET: usize = 4 * 1024;
            let mut kept: Vec<munarium_api_types::GateFindingDto> = Vec::new();
            let mut json = String::from("[]");
            for f in findings {
                kept.push(f.convert());
                match serde_json::to_string(&kept) {
                    Ok(candidate) if candidate.len() <= FINDINGS_BYTE_BUDGET => json = candidate,
                    _ => {
                        kept.pop();
                        break;
                    }
                }
            }
            metadata.insert("findings_total".into(), findings.len().to_string());
            if kept.len() < findings.len() {
                metadata.insert("findings_truncated".into(), "true".into());
            }
            metadata.insert("gate_findings".into(), json);
        }
        KernelError::ShapeViolation { shape_ref, .. } => {
            metadata.insert("shape_ref".into(), shape_ref.clone());
        }
        KernelError::NotFound { kind, id } => {
            metadata.insert("kind".into(), (*kind).to_string());
            metadata.insert("id".into(), id.clone());
        }
        _ => {}
    }

    tracing::info!(target: "munarium_refusals",
        {event.name = crate::logging::PROBLEM,
        error.code = slug(e)},
        "RPC refused"
    );
    insert_retry_hint(kernel_retry_hint(e), &mut metadata);
    let mut details = ErrorDetails::new();
    details.set_error_info(slug(e), ERROR_DOMAIN, metadata);
    set_retry_info(&mut details, retry_after(slug(e)));
    tonic::Status::with_error_details(code, e.to_string(), details)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The store passes the text of sqlx on, so this also finds a new text.
    #[test]
    fn a_pool_without_a_free_connection_is_busy_and_not_broken() {
        let busy = KernelError::Storage(sqlx::Error::PoolTimedOut.to_string());
        let (status, problem) = to_problem(&busy);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            problem.problem_type.ends_with("database-busy"),
            "{}",
            problem.problem_type
        );
        assert_eq!(to_status(&busy).code(), tonic::Code::Unavailable);
        assert_eq!(
            problem_slug(&KernelError::Storage("other".into())),
            "storage-error"
        );
    }

    /// A value whose serialization fails, standing in for a future DTO whose
    /// Serialize impl can refuse (a map with non-string keys, say).
    struct Unserializable;

    impl serde::Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("refused"))
        }
    }

    #[test]
    fn to_json_reports_a_serialization_failure_as_a_storage_error() {
        // P15/R32: `to_value(..).unwrap_or_default()` stored and returned
        // `null` for this, which reads as "no value", and `.expect(..)`
        // panicked a request worker.
        match to_json(&Unserializable, "turn hits") {
            Err(KernelError::Storage(m)) => assert!(m.contains("turn hits"), "{m}"),
            other => panic!("expected a storage error, got {other:?}"),
        }
        assert_eq!(
            to_json(&serde_json::json!({"a": [1, 2]}), "x").unwrap(),
            serde_json::json!({"a": [1, 2]})
        );
    }

    #[test]
    fn seconds_to_midnight_is_positive_and_does_not_panic_at_the_calendar_end() {
        use chrono::TimeZone as _;
        let at = |y, m, d, h, mi, s| chrono::Utc.with_ymd_and_hms(y, m, d, h, mi, s).unwrap();
        assert_eq!(
            seconds_to_next_utc_midnight(at(2026, 9, 25, 23, 0, 0)),
            3600
        );
        assert_eq!(
            seconds_to_next_utc_midnight(at(2026, 9, 25, 0, 0, 0)),
            86_400
        );
        assert_eq!(seconds_to_next_utc_midnight(at(2026, 9, 25, 23, 59, 59)), 1);
        // chrono's last day has no next midnight: the rest of the day, not a
        // panic from `date + Days(1)`.
        let last = chrono::NaiveDate::MAX
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();
        assert_eq!(seconds_to_next_utc_midnight(last), 43_200);
    }

    /// The console's slug is the one the API returns for the same error,
    /// including the promoted slugs a sentinel prefix selects.
    #[test]
    fn problem_slug_matches_the_problem_type() {
        use crate::mcp_generation::{ACCOUNTING_PREFIX, ALLOWANCE_PREFIX, NOT_AUTHORIZED_PREFIX};
        let cases = [
            KernelError::NotFound {
                kind: "run",
                id: "x".into(),
            },
            KernelError::InvalidInput("bad".into()),
            KernelError::Storage("driver text".into()),
            KernelError::Forbidden("no".into()),
            KernelError::RateLimited("slow".into()),
            KernelError::InvalidInput(format!("{RUN_LOCKED_PREFIX}run-1")),
            KernelError::InvalidInput(format!("{COMMAND_UNRESOLVED_PREFIX}cmd")),
            KernelError::InvalidInput(format!(
                "{}gone",
                munarium_store_pg::source_retention::DENIED_PREFIX
            )),
            KernelError::InvalidInput(format!("{}probe", crate::inference::NOT_QUALIFIED_PREFIX)),
            KernelError::RateLimited(format!("{DAILY_CAP_PREFIX}cap")),
            KernelError::Forbidden(format!("{NOT_AUTHORIZED_PREFIX}x")),
            KernelError::RateLimited(format!("{ALLOWANCE_PREFIX}x")),
            KernelError::Storage(format!("{ACCOUNTING_PREFIX}x")),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for e in &cases {
            let (_, problem) = to_problem(e);
            let api = problem.problem_type.rsplit('/').next().unwrap().to_string();
            assert_eq!(problem_slug(e), api, "{e:?}");
            seen.insert(api);
        }
        // Each case reached a different slug: every promotion was taken.
        assert_eq!(seen.len(), cases.len(), "{seen:?}");
    }
}

#[cfg(test)]
#[path = "clearview_r11_tests.rs"]
mod clearview_r11_tests;
