// SPDX-License-Identifier: Apache-2.0
//! Header-only route checks shared by REST and the named RPC bridge.
//! Handlers repeat the checks after the read and own all resource decisions.
use crate::{
    error::{ApiError, CustomError},
    rest,
    state::{AppState, Principal},
};
use axum::http::HeaderMap;
use munarium_access::{SCOPE_FINDINGS, SCOPE_INGEST, SCOPE_QUERY, SCOPE_VOCABULARY};
use munarium_core::KernelError;
use std::sync::Arc;

pub fn uid(state: &AppState, headers: &HeaderMap, name: &str) -> Result<String, ApiError> {
    let bearer = rest::bearer(headers);
    let principal = state.authenticate_principal(bearer);
    let asserted = headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Ok(Principal::Access(a)) = &principal {
        if let Some(uid) = asserted {
            if uid != a.uid {
                return Err(CustomError::uid_mismatch(uid, &a.uid).into());
            }
        }
        return Ok(a.uid.clone());
    }
    if asserted.is_none() {
        if bearer.is_some() {
            principal.map_err(rest::promote_auth_error)?;
        }
        if state.config.require_uid {
            return Err(CustomError::uid_required().into());
        }
    }
    Ok(asserted.unwrap_or("anonymous").to_owned())
}

pub(crate) enum Rule {
    Read,
    Write,
    Management,
    Health,
    Data(&'static str),
    Exchange,
    Audit,
    Review,
    Feedback,
    Proposal,
    EvidenceWrite,
    EvidenceRead,
    Mixed,
    Platform,
}

/// Method and matched template are both required. No default permission
/// exists for a newly registered operation.
pub(crate) fn rule(method: &str, path: &str) -> Option<Rule> {
    use Rule::*;
    let method = if method == "HEAD" { "GET" } else { method };
    Some(match (method, path) {
        ("GET", "/v1/audit/sessions/{session_id}/turns/{ordinal}") => Audit,
        ("POST", "/v1/applications") | ("GET" | "PUT", "/v1/quotas") => Management,
        ("POST", "/v1/application-tokens" | "/v1/application-grants") => Exchange,
        ("GET", "/healthai") | ("GET", "/v1/providers/{name}/health") => Health,
        ("POST", "/v1.2/answers")
        | ("GET", "/v1.2/collections/{id}/originals/{source_id}/{sha256}")
        | ("GET", "/v1.2/collections/{id}/publications/{publication_id}")
        | ("GET", "/v1.2/collections/{id}/vocabulary/revision")
        | ("POST", "/v1.2/query")
        | ("POST", "/v1.2/search")
        | ("POST", "/v1/runbooks/{name}/sessions")
        | ("POST", "/v1/sessions/{id}/turns")
        | ("POST", "/v1/sessions/{id}/turns/stream") => Data(SCOPE_QUERY),
        ("PUT", "/v1.2/collections/{id}/certified-answers")
        | ("GET", "/v1.2/collections/{id}/governance")
        | ("PUT", "/v1.2/collections/{id}/governance")
        | ("PUT", "/v1.2/vocabulary-settings")
        | ("POST", "/v1/authoring/drafts")
        | ("DELETE", "/v1/authoring/drafts/{draft_id}")
        | ("PUT", "/v1/authoring/drafts/{draft_id}/answers")
        | ("POST", "/v1/authoring/drafts/{draft_id}/apply")
        | ("POST", "/v1/authoring/drafts/{draft_id}/assist")
        | ("POST", "/v1/authoring/drafts/{draft_id}/export")
        | ("POST", "/v1/authoring/drafts/{draft_id}/validate")
        | ("POST", "/v1/chronology-rules")
        | ("POST", "/v1/collections")
        | ("POST", "/v1/collections/{collection_id}/activate-index")
        | ("POST", "/v1/index-artifacts/backfill")
        | ("POST", "/v1/index-artifacts/{index_version_id}/bind")
        | ("POST", "/v1/index-artifacts/{index_version_id}/promote")
        | ("POST", "/v1/index-artifacts/{index_version_id}/rebuild")
        | ("POST", "/v1/index-artifacts/{index_version_id}/verify")
        | ("POST", "/v1/index-build-jobs")
        | ("POST", "/v1/index-build-jobs/{job_id}/cancel")
        | ("POST", "/v1/indexes/{shape_ref}/build")
        | ("POST", "/v1/max-tokens")
        | ("POST", "/v1/providers")
        | ("POST", "/v1/providers/{name}/complete")
        | ("POST", "/v1/providers/{name}/embed")
        | ("PUT", "/v1/retrieval-rollout")
        | ("POST", "/v1/runbooks")
        | ("POST", "/v1/runbooks/validate")
        | ("POST", "/v1/runbooks/{name}/remove-confirm")
        | ("POST", "/v1/runbooks/{name}/remove-request")
        | ("POST", "/v1/runbooks/{name}/runs")
        | ("POST", "/v1/runs/{run_id}/steps/{ordinal}/approve")
        | ("POST", "/v1/shapes")
        | ("PUT", "/v1/sources")
        | ("POST", "/v1/versions")
        | ("POST", "/v1/versions/{version_id}/anchors")
        | ("POST", "/v1/versions/{version_id}/claims")
        | ("POST", "/v1/versions/{version_id}/counters")
        | ("PUT", "/v1/versions/{version_id}/digests")
        | ("POST", "/v1/versions/{version_id}/events")
        | ("POST", "/v1/versions/{version_id}/ingests")
        | ("POST", "/v1/versions/{version_id}/promises")
        | ("POST", "/v1/versions/{version_id}/promises/{key}/fulfill") => Write,
        ("GET", "/v1.2/collections/{id}/vocabulary")
        | ("PATCH", "/v1.2/collections/{id}/vocabulary")
        | ("PUT", "/v1.2/collections/{id}/vocabulary")
        | ("POST", "/v1.2/collections/{id}/vocabulary/refresh") => Data(SCOPE_VOCABULARY),
        ("GET", "/v1.2/vocabulary-settings")
        | ("GET", "/v1/authoring/drafts")
        | ("GET", "/v1/authoring/drafts/{draft_id}")
        | ("GET", "/v1/authoring/patterns")
        | ("GET", "/v1/authoring/patterns/{id}")
        | ("GET", "/v1/chronology-rules/{name}")
        | ("GET", "/v1/claims/{claim_id}")
        | ("GET", "/v1/collections")
        | ("GET", "/v1/collections/{id}")
        | ("GET", "/v1/index-artifacts/{index_version_id}")
        | ("GET", "/v1/index-build-jobs")
        | ("GET", "/v1/index-build-jobs/{job_id}")
        | ("GET", "/v1/index-build-jobs/{job_id}/events")
        | ("GET", "/v1/index-build-jobs/{job_id}/progress")
        | ("GET", "/v1/index-build-jobs/{job_id}/versions")
        | ("GET", "/v1/indexes/{shape_ref}")
        | ("GET", "/v1/limits")
        | ("GET", "/v1/max-tokens")
        | ("GET", "/v1/providers")
        | ("GET", "/v1/retrieval-rollout/{scope_kind}/{scope_id}")
        | ("GET", "/v1/runbooks")
        | ("GET", "/v1/runbooks/{name}")
        | ("GET", "/v1/runs/{run_id}")
        | ("GET", "/v1/sources/{source_id}")
        | ("GET", "/v1/versions/{version_id}/anchors")
        | ("GET", "/v1/versions/{version_id}/context")
        | ("GET", "/v1/versions/{version_id}/counters")
        | ("GET", "/v1/versions/{version_id}/digests")
        | ("GET", "/v1/versions/{version_id}/facts")
        | ("GET", "/v1/versions/{version_id}/head")
        | ("GET", "/v1/versions/{version_id}/lineage")
        | ("GET", "/v1/versions/{version_id}/promises") => Read,
        ("GET", "/v1/access-tokens")
        | ("POST", "/v1/access-tokens")
        | ("POST", "/v1/access-tokens/{jti}/revoke")
        | ("GET", "/v1/budgets/{id}/adjustments")
        | ("POST", "/v1/budgets/{id}/adjustments")
        | ("GET", "/v1/budgets/{id}/evidence")
        | ("GET", "/v1/collections/{id}/inference")
        | ("PUT", "/v1/collections/{id}/inference")
        | ("POST", "/v1/collections/{id}/inference/enroll")
        | ("POST", "/v1/collections/{id}/inference/rollback")
        | ("GET", "/v1/command-recovery")
        | ("POST", "/v1/command-recovery")
        | ("GET", "/v1/command-recovery/receipt")
        | ("GET", "/v1/evaluations")
        | ("GET", "/v1/evaluations/{id}")
        | ("DELETE", "/v1/evidence/{evidence_id}")
        | ("GET", "/v1/evidence/{evidence_id}/accesses")
        | ("POST", "/v1/evidence/{evidence_id}/legal-hold")
        | ("POST", "/v1/monetary/observations")
        | ("GET", "/v1/monetary/prices")
        | ("POST", "/v1/monetary/prices")
        | ("GET", "/v1/providers/{name}/diagnostics")
        | ("POST", "/v1/providers/{name}/inference-probe")
        | ("GET", "/v1/providers/{name}/inference-status")
        | ("GET", "/v1/reports/audit")
        | ("GET", "/v1/reports/budget-usage")
        | ("GET", "/v1/reports/budgets")
        | ("GET", "/v1/reports/console-actions")
        | ("GET", "/v1/reports/cost")
        | ("GET", "/v1/reports/endpoints")
        | ("GET", "/v1/reports/evidence")
        | ("GET", "/v1/reports/inference")
        | ("GET", "/v1/reports/matrix")
        | ("GET", "/v1/reports/money")
        | ("GET", "/v1/reports/runbooks")
        | ("GET", "/v1/reports/scale")
        | ("GET", "/v1/reports/sessions")
        | ("GET", "/v1/reports/timeseries")
        | ("GET", "/v1/reports/usage")
        | ("GET", "/v1/session-holds")
        | ("POST", "/v1/session-holds")
        | ("GET", "/v1/source-retention")
        | ("POST", "/v1/source-retention") => Management,
        ("GET", "/v1/certified-answers")
        | ("POST", "/v1/certified-answers")
        | ("GET", "/v1/certified-answers/{id}")
        | ("POST", "/v1/certified-answers/{id}/withdraw")
        | ("GET", "/v1/reviews")
        | ("GET", "/v1/reviews/{id}")
        | ("POST", "/v1/reviews/{id}") => Review,
        ("GET", "/v1/answer-feedback") | ("POST", "/v1/answer-feedback") => Feedback,
        ("GET", "/v1/capabilities") => Data(munarium_access::SCOPE_CAPABILITIES_READ),
        ("POST", "/v1/evidence")
        | ("PUT", "/v1/evidence/{evidence_id}/bytes")
        | ("POST", "/v1/evidence/{evidence_id}/commit") => EvidenceWrite,
        ("GET", "/v1/evidence/{evidence_id}") | ("GET", "/v1/evidence/{evidence_id}/rows") => {
            EvidenceRead
        }
        ("POST", "/v1/ingest")
        | ("POST", "/v1/ingest/batch")
        | ("POST", "/v1/ingest/bulk")
        | ("POST", "/v1/ingest/bulk/manifest")
        | ("POST", "/v1/ingest/bulk/{bulk_id}/parts")
        | ("POST", "/v1/ingest/bulk/{bulk_id}/seal")
        | ("POST", "/v1/ingest/bulk/{bulk_id}/cancel")
        | ("GET", "/v1/ingest/bulk/{bulk_id}/needed")
        | ("GET", "/v1/ingest/bulk/{bulk_id}")
        | ("POST", "/v1/ingest/bulk/{bulk_id}/chunk")
        | ("POST", "/v1/ingest/bulk/{bulk_id}/complete") => Data(SCOPE_INGEST),
        ("POST", "/v1/platform/{tenant}/activation")
        | ("GET", "/v1/platform/{tenant}/authority")
        | ("POST", "/v1/platform/{tenant}/authority")
        | ("POST", "/v1/platform/{tenant}/records") => Platform,
        ("POST", "/v1/search")
        | ("GET", "/v1/sessions/{id}")
        | ("POST", "/v1/sessions/{id}/close")
        | ("GET", "/v1/versions/{version_id}/findings")
        | ("POST", "/v1/versions/{version_id}/findings") => Mixed,
        ("GET", "/v1/vocabulary-proposals") | ("POST", "/v1/vocabulary-proposals") => Proposal,
        _ => return None,
    })
}

pub async fn route(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    uid: &str,
    method: &str,
    path: &str,
) -> Result<(), ApiError> {
    let read = matches!(method, "GET" | "HEAD");
    let static_ctx = || rest::auth_ctx(state, headers);
    match rule(method, path) {
        // Only the exchange handler can authenticate an application key.
        Some(Rule::Exchange) => (),
        Some(Rule::Review) => {
            crate::curation::review::Reviewer::resolve(state, headers, uid).await?;
        }
        Some(Rule::Audit) => {
            crate::audit::trace_access(state, headers, uid).await?;
        }
        Some(Rule::Data(scope)) => {
            rest::data_plane_access(state, headers, uid, scope).await?;
        }
        Some(r @ (Rule::Feedback | Rule::Proposal)) => {
            let scope = if matches!(r, Rule::Feedback) {
                SCOPE_QUERY
            } else {
                SCOPE_VOCABULARY
            };
            crate::curation::caller(
                state,
                headers,
                &crate::middleware::Uid(uid.to_owned()),
                scope,
            )
            .await?;
        }
        Some(Rule::EvidenceWrite) => {
            crate::evidence_api::evidence_access(state, headers, uid).await?;
        }
        Some(Rule::EvidenceRead) => {
            crate::evidence_api::evidence_read_access(state, headers, uid).await?;
        }
        // Search filters and the requested session select the final
        // authority in the handler, after a bounded parameter read.
        Some(Rule::Mixed) => {
            let findings = path.ends_with("/findings");
            match state
                .authenticate_principal(rest::bearer(headers))
                .map_err(rest::promote_auth_error)?
            {
                Principal::Access(_) if findings && read => {
                    static_ctx()?;
                }
                Principal::Access(_) => {
                    rest::data_plane_access(
                        state,
                        headers,
                        uid,
                        if findings {
                            SCOPE_FINDINGS
                        } else {
                            SCOPE_QUERY
                        },
                    )
                    .await?;
                }
                Principal::Static(ctx) if findings && !read => ctx.require_rw()?,
                Principal::Static(ctx)
                    if path.ends_with("/close") && ctx.role == crate::config::ServerRole::Ro =>
                {
                    return Err(KernelError::Forbidden(
                        "role 'ro' cannot close sessions (a close is a write)".into(),
                    )
                    .into())
                }
                _ => (),
            }
        }
        Some(Rule::Health) if state.config.managed_provider_diagnostics => {
            static_ctx()?.require_mgmt()?
        }
        Some(Rule::Health | Rule::Read) => {
            static_ctx()?;
        }
        Some(Rule::Write) => static_ctx()?.require_rw()?,
        Some(Rule::Management) => static_ctx()?.require_mgmt()?,
        Some(Rule::Platform) | None => {
            return Err(
                KernelError::Forbidden("no body permission for this operation".into()).into(),
            )
        }
    }
    Ok(())
}

pub fn platform(
    state: &AppState,
    peer: Option<&crate::platform_api::AuthenticatedPeer>,
    tenant: &str,
    path: &str,
    method: &str,
) -> Result<(), ApiError> {
    let denied =
        || KernelError::Forbidden("platform authority unavailable or restore-fenced".into());
    if !matches!(rule(method, path), Some(Rule::Platform)) {
        return Err(denied().into());
    }
    let runtime = state.platform.as_ref().ok_or_else(denied)?;
    let peer = peer.ok_or_else(denied)?;
    // The operation and delegation are fields of the signed record. Check
    // eligibility for the route here and the exact operation in its handler.
    let scope = match path {
        "/v1/platform/{tenant}/authority" if method == "POST" => "govern",
        "/v1/platform/{tenant}/records" if peer.0.scopes.contains("record") => "record",
        _ => "read",
    };
    runtime.tenant(peer, tenant, scope)?;
    Ok(())
}
